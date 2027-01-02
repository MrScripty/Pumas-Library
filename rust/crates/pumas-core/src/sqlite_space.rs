//! Give the empty space of a SQLite file back to the disk.
//!
//! SQLite never returns the pages of deleted rows to the disk by itself. When
//! more of a file is empty than in use, the file is rewritten without the
//! empty pages (`VACUUM`).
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

use rusqlite::Connection;
use serde::Serialize;
use std::path::Path;

/// A file smaller than this is left alone; shrinking it would free nothing
/// that matters.
pub(crate) const WORTH_SHRINKING_BYTES: u64 = 4 * 1024 * 1024;

/// How much of a SQLite file is content.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub struct FileSpace {
    pub file_bytes: u64,
    pub content_bytes: u64,
}

impl FileSpace {
    pub(crate) fn read(connection: &Connection) -> rusqlite::Result<Self> {
        let pragma = |name: &str| -> rusqlite::Result<u64> {
            connection.pragma_query_value(None, name, |row| row.get(0))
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
    pub(crate) fn mostly_empty(self) -> bool {
        self.file_bytes >= WORTH_SHRINKING_BYTES && self.file_bytes / 2 > self.content_bytes
    }

    /// Why a file in `folder` cannot be shrunk now: a reason, and its figures.
    /// `VACUUM` builds the new contents in memory and writes them to the
    /// write-ahead log before the file is cut, so it needs both once.
    pub(crate) fn no_room_to_shrink(
        self,
        folder: &Path,
        available_space: impl Fn(&Path) -> std::io::Result<u64>,
    ) -> Option<(&'static str, String)> {
        // Frame headers, a checkpoint and other writers' pages on top.
        let needed = self.content_bytes.saturating_mul(2);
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

/// Rewrite the file without its empty pages.
pub(crate) fn shrink(connection: &Connection) -> rusqlite::Result<()> {
    connection.execute_batch("VACUUM")?;
    // Something outside Pumas may hold the old contents open. The next
    // checkpoint then cuts the file instead.
    let _: i64 = connection.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
    Ok(())
}
