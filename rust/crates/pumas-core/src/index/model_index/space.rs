//! Keep the index file about as large as its contents.
//!
//! SQLite never returns the pages of deleted rows to the disk by itself. When
//! more of the file is empty than in use, the file is rewritten without the
//! empty pages (`VACUUM`), on a connection of its own, in the background.
//!
//! `VACUUM` rather than incremental auto-vacuum: an existing file would need a
//! full `VACUUM` first to enable that, every write would maintain extra
//! pointer pages, and it leaves the remaining pages scattered. The cost of a
//! `VACUUM` follows the live contents, which are megabytes even when the file
//! is gigabytes.
//!
//! A crash is safe at any moment: the new contents are one transaction in the
//! write-ahead log, and the file is cut only after that log is on the disk.
//! Until then the old file is whole.
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

/// A file smaller than this is left alone; shrinking it would free nothing
/// that matters.
const WORTH_SHRINKING_BYTES: u64 = 4 * 1024 * 1024;

/// Rows deleted per transaction, so other writers wait only a moment and the
/// write-ahead log stays small.
const PRUNE_BATCH: i64 = 20_000;

/// Automatic updates of an automatic binding. Its creation, and every row a
/// person caused, is not among them.
pub(super) const AUTOMATIC_BINDING_UPDATES: &str =
    "actor = 'model-runtime-autobind' AND action = 'binding_updated'";

/// Automatic records whose newer row says everything the older one did:
/// (table, rows that may go, rows of those to keep).
const SUPERSEDED: [(&str, &str, &str); 2] = [
    (
        "model_library_update_events",
        "1",
        "SELECT MAX(event_id) FROM model_library_update_events
         GROUP BY model_id, change_kind, fact_family, refresh_scope, selected_artifact_id
         UNION SELECT MIN(event_id) FROM model_library_update_events",
    ),
    (
        "dependency_binding_history",
        AUTOMATIC_BINDING_UPDATES,
        "SELECT MAX(event_id) FROM dependency_binding_history
         WHERE actor = 'model-runtime-autobind' AND action = 'binding_updated'
         GROUP BY binding_id",
    ),
];

/// What one table (with its indexes) takes up.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub struct IndexTableSpace {
    pub table: String,
    pub bytes: u64,
    pub rows: u64,
    /// Rows written since the library was created, for tables that count them.
    pub rows_ever_written: Option<u64>,
}

/// How much of the index file is content.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub struct IndexSpace {
    pub file_bytes: u64,
    pub content_bytes: u64,
}

impl IndexSpace {
    fn read(conn: &Connection) -> Result<Self> {
        let pragma = |name: &str| -> Result<u64> {
            Ok(conn.pragma_query_value(None, name, |row| row.get(0))?)
        };
        let page = pragma("page_size")?;
        let pages = pragma("page_count")?;
        let free = pragma("freelist_count")?;
        Ok(Self {
            file_bytes: pages * page,
            content_bytes: pages.saturating_sub(free) * page,
        })
    }

    /// More of the file is empty than in use.
    fn mostly_empty(self) -> bool {
        self.file_bytes >= WORTH_SHRINKING_BYTES && self.file_bytes / 2 > self.content_bytes
    }
}

/// What one round of maintenance did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum IndexSpaceOutcome {
    /// The file is about as large as its contents.
    NothingToDo,
    Shrunk {
        before: IndexSpace,
        after: IndexSpace,
        superseded_rows: usize,
        /// The table that filled the file, and with how many rows.
        grew: String,
    },
    /// Left as it is, for this reason; the next start or rebuild tries again.
    Postponed { reason: String, grew: String },
}

/// One maintenance at a time, and one log line per reason to postpone it.
#[derive(Default)]
pub(super) struct SpaceKeeper {
    running: AtomicBool,
    postponed: Mutex<Option<String>>,
}

impl ModelIndex {
    /// The size of the index file and of its contents.
    pub fn space(&self) -> Result<IndexSpace> {
        IndexSpace::read(&*self.lock_conn()?)
    }

    /// What each table takes up, largest first.
    pub fn table_space(&self) -> Result<Vec<IndexTableSpace>> {
        table_space(&*self.lock_conn()?)
    }

    /// Start maintenance in the background when the file is large enough to
    /// matter. Reads three numbers from the file header; never waits.
    pub(crate) fn keep_file_small(&self) {
        let worth_it = self
            .space()
            .is_ok_and(|space| space.file_bytes >= WORTH_SHRINKING_BYTES);
        if !worth_it || self.space_keeper.running.swap(true, Ordering::AcqRel) {
            return;
        }
        let index = self.clone();
        let task = move || {
            let outcome = index.maintain_space();
            index.space_keeper.running.store(false, Ordering::Release);
            index.report_maintenance(outcome);
        };
        if tokio::runtime::Handle::try_current().is_ok() {
            drop(self._store_lifetime.spawn_blocking(task));
        } else {
            task();
        }
    }
}

impl ModelIndex {
    fn report_maintenance(&self, outcome: Result<IndexSpaceOutcome>) {
        let outcome = outcome.unwrap_or_else(|error| IndexSpaceOutcome::Postponed {
            reason: format!("shrinking the index failed: {error}"),
            grew: String::new(),
        });
        let mut last = match self.space_keeper.postponed.lock() {
            Ok(last) => last,
            Err(poisoned) => poisoned.into_inner(),
        };
        match outcome {
            IndexSpaceOutcome::NothingToDo => *last = None,
            IndexSpaceOutcome::Shrunk {
                before,
                after,
                superseded_rows,
                grew,
            } => {
                *last = None;
                tracing::warn!(
                    path = %self.db_path.display(),
                    before_bytes = before.file_bytes,
                    after_bytes = after.file_bytes,
                    superseded_rows,
                    grew,
                    "The library index was much larger than its contents; its empty space went \
                     back to the disk"
                );
            }
            IndexSpaceOutcome::Postponed { reason, grew } => {
                if last.as_deref() != Some(reason.as_str()) {
                    tracing::warn!(
                        path = %self.db_path.display(),
                        reason,
                        grew,
                        "The library index stays larger than its contents; Pumas tries again at \
                         the next start or library rebuild"
                    );
                    *last = Some(reason);
                }
            }
        }
    }

    /// Remove superseded automatic rows, then rewrite the file when more of it
    /// is empty than in use. Runs on a connection of its own, so readers of
    /// this index never wait for it.
    pub(crate) fn maintain_space(&self) -> Result<IndexSpaceOutcome> {
        let mut conn = Connection::open_with_flags(
            &self.db_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        if conn.is_readonly(rusqlite::MAIN_DB)? {
            return Ok(IndexSpaceOutcome::Postponed {
                reason: "the index file is read-only".into(),
                grew: String::new(),
            });
        }
        Self::configure_connection(&conn)?;
        // Deleting a superseded row touches no other table.
        let superseded_rows = remove_superseded_rows(&mut conn)?;
        let before = IndexSpace::read(&conn)?;
        if !before.mostly_empty() {
            return Ok(IndexSpaceOutcome::NothingToDo);
        }
        let grew = what_grew(&table_space(&conn)?);
        if let Some(reason) = self.no_room_to_shrink(before, |folder| fs2::available_space(folder))
        {
            return Ok(IndexSpaceOutcome::Postponed { reason, grew });
        }
        conn.execute_batch("VACUUM")?;
        // Another reader may hold the old contents open. The next checkpoint
        // then cuts the file instead.
        let _: i64 = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
        Ok(IndexSpaceOutcome::Shrunk {
            before,
            after: IndexSpace::read(&conn)?,
            superseded_rows,
            grew,
        })
    }

    /// `VACUUM` builds the new contents in memory and writes them to the
    /// write-ahead log before the file is cut, so it needs both once.
    pub(super) fn no_room_to_shrink(
        &self,
        space: IndexSpace,
        available_space: impl Fn(&Path) -> std::io::Result<u64>,
    ) -> Option<String> {
        // Frame headers, a checkpoint and other writers' pages on top.
        let needed = space.content_bytes.saturating_mul(2);
        let folder = self.db_path.parent().unwrap_or(Path::new("."));
        if let Ok(available) = available_space(folder) {
            if available < needed {
                return Some(format!(
                    "shrinking the index needs {needed} bytes of free disk space; {available} \
                     are free"
                ));
            }
        }
        let mut system = sysinfo::System::new();
        system.refresh_memory();
        let memory = system.available_memory();
        // 0 is how an unsupported platform reports it.
        (memory > 0 && memory < needed).then(|| {
            format!("shrinking the index needs {needed} bytes of memory; {memory} are available")
        })
    }
}

/// Delete automatic rows that a newer row of the same kind replaced. Returns
/// how many went.
fn remove_superseded_rows(conn: &mut Connection) -> Result<usize> {
    let mut removed = 0;
    for (table, removable, keep) in SUPERSEDED {
        let (first, last): (Option<i64>, Option<i64>) = conn.query_row(
            &format!("SELECT MIN(event_id), MAX(event_id) FROM {table}"),
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let (Some(first), Some(last)) = (first, last) else {
            continue;
        };
        conn.execute_batch(&format!(
            "DROP TABLE IF EXISTS temp.newest_rows;
             CREATE TEMP TABLE newest_rows (event_id INTEGER PRIMARY KEY);
             INSERT INTO newest_rows {keep};"
        ))?;
        // Rows written meanwhile are past `last` and stay out of this round.
        let mut next = first;
        while next <= last {
            let end = next.saturating_add(PRUNE_BATCH).min(last.saturating_add(1));
            removed += conn.execute(
                &format!(
                    "DELETE FROM {table} WHERE event_id >= ?1 AND event_id < ?2 AND {removable}
                       AND event_id NOT IN (SELECT event_id FROM newest_rows)"
                ),
                params![next, end],
            )?;
            next = end;
        }
        conn.execute_batch("DROP TABLE temp.newest_rows")?;
    }
    Ok(removed)
}

fn table_space(conn: &Connection) -> Result<Vec<IndexTableSpace>> {
    let mut statement = conn.prepare(
        "SELECT s.tbl_name, SUM(d.pgsize) FROM dbstat d JOIN sqlite_schema s ON s.name = d.name
         WHERE d.aggregate = TRUE GROUP BY s.tbl_name ORDER BY 2 DESC, 1",
    )?;
    let sizes = statement
        .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<(String, u64)>>>()?;
    sizes
        .into_iter()
        .map(|(table, bytes)| {
            let quoted = table.replace('"', "\"\"");
            let rows =
                conn.query_row(&format!("SELECT COUNT(*) FROM \"{quoted}\""), [], |row| {
                    row.get(0)
                })?;
            let rows_ever_written = conn
                .query_row(
                    "SELECT seq FROM sqlite_sequence WHERE name = ?1",
                    params![table],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(IndexTableSpace {
                table,
                bytes,
                rows,
                rows_ever_written,
            })
        })
        .collect()
}

/// The table behind a file that is much larger than its contents: the one that
/// wrote the most rows it no longer has, else the largest one.
fn what_grew(tables: &[IndexTableSpace]) -> String {
    let gone = |table: &IndexTableSpace| {
        table
            .rows_ever_written
            .map_or(0, |written| written.saturating_sub(table.rows))
    };
    let Some(grew) = tables
        .iter()
        .rev()
        .max_by_key(|table| (gone(table), table.bytes))
    else {
        return String::new();
    };
    format!(
        "{} wrote {} rows that are gone and holds {} rows now ({} bytes)",
        grew.table,
        gone(grew),
        grew.rows,
        grew.bytes
    )
}
