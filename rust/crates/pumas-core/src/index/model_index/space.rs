//! Keep the index file about as large as its contents.
//!
//! SQLite never returns the pages of deleted rows to the disk by itself. When
//! more of the file is empty than in use, the file is rewritten without the
//! empty pages (`VACUUM`).
//!
//! It runs once the instance has started and after each full reconciliation,
//! as work the instance owns: a start never waits for it, and shutdown does.
//! It writes on the index's own connection, because a second writer would make
//! SQLite refuse writes that began by reading. Other work on the index waits
//! for the rewrite, as it does for any large write.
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
use std::sync::TryLockError;

/// A file smaller than this is left alone; shrinking it would free nothing
/// that matters.
const WORTH_SHRINKING_BYTES: u64 = 4 * 1024 * 1024;

/// Rows looked at per transaction that deletes. Other work on the index runs in
/// between, and the write-ahead log stays small.
const PRUNE_BATCH: i64 = 5_000;

/// Between two batches, so that whoever waits for the index gets it.
const PRUNE_PAUSE: std::time::Duration = std::time::Duration::from_millis(1);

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
    Postponed {
        reason: &'static str,
        detail: String,
        grew: String,
    },
}

/// Rows of one table that may go: those from `first` to `last` that are not in
/// the JSON array `keep`.
struct Superseded {
    first: i64,
    last: i64,
    keep: String,
}

/// Held by the one maintenance that runs: why the last one was postponed, so
/// that a reason is logged once.
pub(super) type LastPostponed = Mutex<Option<&'static str>>;

impl ModelIndex {
    /// The size of the index file and of its contents.
    pub fn space(&self) -> Result<IndexSpace> {
        IndexSpace::read(&*self.lock_conn()?)
    }

    /// What each table takes up, largest first.
    pub fn table_space(&self) -> Result<Vec<IndexTableSpace>> {
        table_space(&*self.lock_conn()?)
    }

    /// Give empty space back to the disk when there is enough of it to matter,
    /// and log what happened. Never fails: the index works at any size.
    pub(crate) fn keep_file_small(&self) {
        let mut last = match self.last_postponed.try_lock() {
            Ok(last) => last,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => return,
        };
        let worth_it = self
            .space()
            .is_ok_and(|space| space.file_bytes >= WORTH_SHRINKING_BYTES);
        if !worth_it {
            return;
        }
        let outcome = self
            .maintain_space()
            .unwrap_or_else(|error| IndexSpaceOutcome::Postponed {
                reason: "shrinking it failed",
                detail: error.to_string(),
                grew: String::new(),
            });
        *last = match outcome {
            IndexSpaceOutcome::NothingToDo => None,
            IndexSpaceOutcome::Shrunk {
                before,
                after,
                superseded_rows,
                grew,
            } => {
                tracing::warn!(
                    path = %self.db_path.display(),
                    before_bytes = before.file_bytes,
                    after_bytes = after.file_bytes,
                    superseded_rows,
                    grew,
                    "The library index was much larger than its contents; its empty space went \
                     back to the disk"
                );
                None
            }
            IndexSpaceOutcome::Postponed {
                reason,
                detail,
                grew,
            } => {
                if *last != Some(reason) {
                    tracing::warn!(
                        path = %self.db_path.display(),
                        reason,
                        detail,
                        grew,
                        "The library index stays larger than its contents; Pumas tries again at \
                         the next start or library rebuild"
                    );
                }
                Some(reason)
            }
        };
    }

    /// Remove superseded automatic rows, then rewrite the file when more of it
    /// is empty than in use.
    pub(crate) fn maintain_space(&self) -> Result<IndexSpaceOutcome> {
        let superseded_rows = self.remove_superseded_rows()?;
        let conn = self.lock_conn()?;
        let before = IndexSpace::read(&conn)?;
        if !before.mostly_empty() {
            return Ok(IndexSpaceOutcome::NothingToDo);
        }
        let grew = what_grew(&table_space(&conn)?);
        if let Some((reason, detail)) =
            self.no_room_to_shrink(before, |folder| fs2::available_space(folder))
        {
            return Ok(IndexSpaceOutcome::Postponed {
                reason,
                detail,
                grew,
            });
        }
        conn.execute_batch("VACUUM")?;
        // Something outside Pumas may hold the old contents open. The next
        // checkpoint then cuts the file instead.
        let _: i64 = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
        Ok(IndexSpaceOutcome::Shrunk {
            before,
            after: IndexSpace::read(&conn)?,
            superseded_rows,
            grew,
        })
    }

    /// Delete automatic rows that a newer row of the same kind replaced.
    /// Returns how many went. Writes nothing when there are none.
    fn remove_superseded_rows(&self) -> Result<usize> {
        let mut removed = 0;
        for (table, removable, keep) in SUPERSEDED {
            let Some(superseded) = self.find_superseded_rows(table, removable, keep)? else {
                continue;
            };
            let mut seen = superseded.first - 1;
            loop {
                {
                    let conn = self.lock_conn()?;
                    let end: Option<i64> = conn.query_row(
                        &format!(
                            "SELECT MAX(event_id) FROM
                               (SELECT event_id FROM {table}
                                WHERE event_id > ?1 AND event_id <= ?2
                                ORDER BY event_id LIMIT ?3)"
                        ),
                        params![seen, superseded.last, PRUNE_BATCH],
                        |row| row.get(0),
                    )?;
                    let Some(end) = end else {
                        break;
                    };
                    removed += conn.execute(
                        &format!(
                            "DELETE FROM {table}
                             WHERE event_id > ?1 AND event_id <= ?2 AND {removable}
                               AND event_id NOT IN (SELECT value FROM json_each(?3))"
                        ),
                        params![seen, end, superseded.keep],
                    )?;
                    seen = end;
                }
                std::thread::sleep(PRUNE_PAUSE);
            }
        }
        Ok(removed)
    }

    /// Reading a long history takes a while, so this uses a connection that
    /// only reads: nothing else on the index waits for it.
    fn find_superseded_rows(
        &self,
        table: &str,
        removable: &str,
        keep: &str,
    ) -> Result<Option<Superseded>> {
        let reader = Connection::open_with_flags(
            &self.db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        reader.busy_timeout(std::time::Duration::from_secs(30))?;
        let mut statement = reader.prepare(keep)?;
        let keep = statement
            .query_map([], |row| row.get::<_, Option<i64>>(0))?
            .filter_map(rusqlite::Result::transpose)
            .collect::<rusqlite::Result<Vec<i64>>>()?;
        let keep = serde_json::to_string(&keep)?;
        // Rows written after this read are newer and stay out of this round.
        let (first, last): (Option<i64>, Option<i64>) = reader.query_row(
            &format!(
                "SELECT MIN(event_id), MAX(event_id) FROM {table}
                 WHERE {removable} AND event_id NOT IN (SELECT value FROM json_each(?1))"
            ),
            params![keep],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Ok(first
            .zip(last)
            .map(|(first, last)| Superseded { first, last, keep }))
    }

    /// `VACUUM` builds the new contents in memory and writes them to the
    /// write-ahead log before the file is cut, so it needs both once.
    pub(super) fn no_room_to_shrink(
        &self,
        space: IndexSpace,
        available_space: impl Fn(&Path) -> std::io::Result<u64>,
    ) -> Option<(&'static str, String)> {
        // Frame headers, a checkpoint and other writers' pages on top.
        let needed = space.content_bytes.saturating_mul(2);
        let folder = self.db_path.parent().unwrap_or(Path::new("."));
        if let Ok(available) = available_space(folder) {
            if available < needed {
                return Some((
                    "there is too little free disk space to shrink it",
                    format!("needs {needed} bytes; {available} are free"),
                ));
            }
        }
        let mut system = sysinfo::System::new();
        system.refresh_memory();
        let memory = system.available_memory();
        // 0 is how an unsupported platform reports it.
        (memory > 0 && memory < needed).then(|| {
            (
                "there is too little free memory to shrink it",
                format!("needs {needed} bytes; {memory} are available"),
            )
        })
    }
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
