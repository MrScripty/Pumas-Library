//! Keep the index file about as large as its contents.
//!
//! When more of the file is empty than in use, the file is rewritten without
//! the empty pages ([`crate::sqlite_space`]).
//!
//! It runs once the instance has started and after each full reconciliation,
//! as work the instance owns: a start never waits for it, and shutdown does.
//! It writes on the index's own connection, because a second writer would make
//! SQLite refuse writes that began by reading. Other work on the index waits
//! for the rewrite, as it does for any large write.
use super::*;
pub use crate::sqlite_space::FileSpace as IndexSpace;
use crate::sqlite_space::{shrink, WORTH_SHRINKING_BYTES};
use std::collections::HashSet;
use std::sync::TryLockError;

/// Rows looked at per step. Other work on the index runs in between, and the
/// write-ahead log stays small.
const PRUNE_BATCH: i64 = 5_000;

/// Automatic updates of an automatic binding. Its creation, and every row a
/// person caused, is not among them.
pub(super) const AUTOMATIC_BINDING_UPDATES: &str =
    "actor = 'model-runtime-autobind' AND action = 'binding_updated'";

/// Automatic records of which the newest row of a kind says everything the
/// older ones did.
struct Superseded {
    table: &'static str,
    /// The rows that may go at all.
    removable: &'static str,
    kind: &'static str,
    /// The oldest row says how far back the feed can answer.
    keeps_oldest: bool,
}

const SUPERSEDED: [Superseded; 2] = [
    Superseded {
        table: "model_library_update_events",
        removable: "1",
        kind: "json_array(model_id, change_kind, fact_family, refresh_scope,
                          selected_artifact_id)",
        keeps_oldest: true,
    },
    Superseded {
        table: "dependency_binding_history",
        removable: AUTOMATIC_BINDING_UPDATES,
        kind: "binding_id",
        keeps_oldest: false,
    },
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
    /// Left as it is, for this reason; the next start or full reconciliation tries again.
    Postponed {
        reason: &'static str,
        detail: String,
        grew: String,
    },
    /// The instance shuts down; the next start goes on.
    Stopped,
}

/// Held by the one maintenance that runs: why the last one was postponed, so
/// that a reason is logged once.
pub(super) type LastPostponed = Mutex<Option<&'static str>>;

impl ModelIndex {
    /// The size of the index file and of its contents.
    pub fn space(&self) -> Result<IndexSpace> {
        Ok(IndexSpace::read(&*self.lock_conn()?)?)
    }

    /// What each table takes up, largest first.
    pub fn table_space(&self) -> Result<Vec<IndexTableSpace>> {
        table_space(&*self.lock_conn()?)
    }

    /// Give empty space back to the disk when there is enough of it to matter,
    /// and log what happened. Never fails: the index works at any size.
    /// `stopping` is asked between steps, without the index being held.
    pub(crate) fn keep_file_small(&self, stopping: impl Fn() -> bool) {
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
        let outcome =
            self.maintain_space(stopping)
                .unwrap_or_else(|error| IndexSpaceOutcome::Postponed {
                    reason: "shrinking it failed",
                    detail: error.to_string(),
                    grew: String::new(),
                });
        *last = match outcome {
            IndexSpaceOutcome::NothingToDo => None,
            IndexSpaceOutcome::Stopped => return,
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
                         the next start or full reconciliation"
                    );
                }
                Some(reason)
            }
        };
    }

    /// Remove superseded automatic rows, then rewrite the file when more of it
    /// is empty than in use.
    pub(crate) fn maintain_space(&self, stopping: impl Fn() -> bool) -> Result<IndexSpaceOutcome> {
        let mut superseded_rows = 0;
        for records in SUPERSEDED {
            let Some(removed) = self.remove_superseded_rows(&records, &stopping)? else {
                return Ok(IndexSpaceOutcome::Stopped);
            };
            superseded_rows += removed;
        }
        let conn = self.lock_conn()?;
        let before = IndexSpace::read(&conn)?;
        if !before.mostly_empty() {
            return Ok(IndexSpaceOutcome::NothingToDo);
        }
        let grew = what_grew(&table_space(&conn)?);
        let folder = self.db_path.parent().unwrap_or(Path::new("."));
        if let Some((reason, detail)) =
            before.no_room_to_shrink(folder, |folder| fs2::available_space(folder))
        {
            return Ok(IndexSpaceOutcome::Postponed {
                reason,
                detail,
                grew,
            });
        }
        shrink(&conn)?;
        Ok(IndexSpaceOutcome::Shrunk {
            before,
            after: IndexSpace::read(&conn)?,
            superseded_rows,
            grew,
        })
    }

    /// Walk from the newest row to the oldest and delete every row of a kind
    /// already seen. Rows written meanwhile are newer than the walk, so it
    /// never meets them. Returns how many went, or `None` when it was stopped.
    fn remove_superseded_rows(
        &self,
        records: &Superseded,
        stopping: &impl Fn() -> bool,
    ) -> Result<Option<usize>> {
        let Superseded {
            table,
            removable,
            kind,
            keeps_oldest,
        } = records;
        let rows = format!(
            "SELECT event_id, CASE WHEN {removable} THEN {kind} END
             FROM {table} WHERE event_id < ?1
             ORDER BY event_id DESC LIMIT ?2"
        );
        let but_the_oldest = if *keeps_oldest {
            format!("AND event_id > (SELECT MIN(event_id) FROM {table})")
        } else {
            String::new()
        };
        let delete = format!(
            "DELETE FROM {table}
             WHERE event_id IN (SELECT value FROM json_each(?1)) {but_the_oldest}"
        );
        let mut kinds = HashSet::new();
        let mut removed = 0;
        let mut oldest_seen = i64::MAX;
        loop {
            let took = {
                let conn = self.lock_conn()?;
                let started = std::time::Instant::now();
                let step = conn
                    .prepare(&rows)?
                    .query_map(params![oldest_seen, PRUNE_BATCH], |row| {
                        Ok((row.get(0)?, row.get(1)?))
                    })?
                    .collect::<rusqlite::Result<Vec<(i64, Option<String>)>>>()?;
                let Some((oldest, _)) = step.last() else {
                    return Ok(Some(removed));
                };
                oldest_seen = *oldest;
                let superseded: Vec<i64> = step
                    .into_iter()
                    .filter_map(|(event_id, kind)| {
                        kind.is_some_and(|kind| !kinds.insert(kind))
                            .then_some(event_id)
                    })
                    .collect();
                if !superseded.is_empty() {
                    removed +=
                        conn.execute(&delete, params![serde_json::to_string(&superseded)?])?;
                }
                started.elapsed()
            };
            if stopping() {
                return Ok(None);
            }
            // Whoever waits for the index gets as much of it as this work.
            std::thread::sleep(took);
        }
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
