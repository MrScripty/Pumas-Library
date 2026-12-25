//! Repository trees, model details and rate-limit cooldowns in the one
//! Hugging Face store. Policy (what may be stored, reused or replaced)
//! belongs to the callers in `hf::metadata`; this module keeps the rows.

use super::{HfSearchCache, RepoWrite};
use crate::error::Result;
use crate::model_library::types::HfSeenWith;
use chrono::{DateTime, Utc};
use rusqlite::{params, OptionalExtension, Transaction};

pub(super) const SCHEMA: &str = r#"
    -- Repository file trees, one per repository and revision ('main' for the
    -- branch, else the commit).
    CREATE TABLE IF NOT EXISTS repo_trees (
        repo_id TEXT NOT NULL,
        revision TEXT NOT NULL,
        tree TEXT NOT NULL,
        etag TEXT,
        seen_with TEXT,
        cached_at TEXT NOT NULL,
        PRIMARY KEY (repo_id, revision)
    );

    -- Model-detail observations: the versioned JSON envelope, keyed by the
    -- hash of its URL and access.
    CREATE TABLE IF NOT EXISTS model_details (
        record_key TEXT PRIMARY KEY,
        record TEXT NOT NULL,
        observed_at TEXT NOT NULL
    );

    -- Until when Hugging Face asked for no requests, per API and access. A
    -- handful of rows; not counted against the size bound.
    CREATE TABLE IF NOT EXISTS hf_cooldowns (
        source TEXT PRIMARY KEY,
        blocked_until TEXT NOT NULL
    );
"#;

/// A tree row's bytes against the size bound, as `SEARCH_ROW_BYTES`: the
/// stored values, the key again in its index, and entry bookkeeping.
pub(super) const TREE_ROW_BYTES: &str = "(2 * length(CAST(repo_id AS BLOB)) \
     + 2 * length(CAST(revision AS BLOB)) + length(CAST(tree AS BLOB)) \
     + COALESCE(length(CAST(etag AS BLOB)), 0) + COALESCE(length(CAST(seen_with AS BLOB)), 0) \
     + length(CAST(cached_at AS BLOB)) + 8 + 15 + 12)";

/// A detail row's bytes against the size bound, as for trees.
pub(super) const DETAIL_ROW_BYTES: &str = "(2 * length(CAST(record_key AS BLOB)) \
     + length(CAST(record AS BLOB)) + length(CAST(observed_at AS BLOB)) + 8 + 12 + 11)";

/// A stored tree: its JSON as written, and what was recorded about it.
#[derive(Debug, Clone)]
pub(crate) struct StoredTree {
    pub(crate) json: String,
    pub(crate) etag: Option<String>,
    pub(crate) seen_with: Option<HfSeenWith>,
}

/// A tree to store.
pub(crate) struct TreeWrite<'a> {
    pub(crate) repo_id: &'a str,
    pub(crate) revision: &'a str,
    pub(crate) json: &'a str,
    pub(crate) etag: Option<&'a str>,
    /// `None` only for a tree kept from before tags were recorded.
    pub(crate) seen_with: Option<HfSeenWith>,
    pub(crate) cached_at: DateTime<Utc>,
}

/// A record from an earlier build's cache file.
pub(crate) enum ImportRecord<'a> {
    Tree {
        tree: TreeWrite<'a>,
        repo: Option<RepoWrite<'a>>,
    },
    Detail {
        key: &'a str,
        record: &'a str,
        observed_at: DateTime<Utc>,
        repo: Option<RepoWrite<'a>>,
    },
}

impl HfSearchCache {
    /// Import earlier builds' records in one transaction. One the store has
    /// from the same time or later stays.
    pub(crate) fn import<'a>(&self, records: impl Iterator<Item = ImportRecord<'a>>) -> Result<()> {
        let stored_since = |at: Option<String>, observed: DateTime<Utc>| {
            at.and_then(|at| DateTime::parse_from_rfc3339(&at).ok())
                .is_some_and(|at| at >= observed)
        };
        let grown = self.write("import earlier cache files", |tx| {
            let mut grown = 0;
            for record in records {
                match record {
                    ImportRecord::Tree { tree, repo } => {
                        let at = tx
                            .query_row(
                                "SELECT cached_at FROM repo_trees \
                                 WHERE repo_id = ?1 AND revision = ?2",
                                params![tree.repo_id, tree.revision],
                                |row| row.get(0),
                            )
                            .optional()?;
                        if !stored_since(at, tree.cached_at) {
                            grown += put_tree(tx, &tree)?;
                        }
                        if let Some(repo) = repo {
                            grown += super::catalog::insert_unknown_repo(tx, &repo)?;
                        }
                    }
                    ImportRecord::Detail {
                        key,
                        record,
                        observed_at,
                        repo,
                    } => {
                        let at = tx
                            .query_row(
                                "SELECT observed_at FROM model_details WHERE record_key = ?1",
                                [key],
                                |row| row.get(0),
                            )
                            .optional()?;
                        if !stored_since(at, observed_at) {
                            grown += put_detail(tx, key, record, observed_at)?;
                        }
                        if let Some(repo) = repo {
                            let at = tx
                                .query_row(
                                    "SELECT cached_at FROM repo_details WHERE repo_id = ?1 \
                                     AND learned_from IS NOT 'tree'",
                                    [&repo.model.repo_id],
                                    |row| row.get(0),
                                )
                                .optional()?;
                            if !stored_since(at, repo.observed_at.unwrap_or(observed_at)) {
                                grown += super::catalog::put_repo(tx, &repo)?;
                            }
                        }
                    }
                }
            }
            Ok(grown)
        })?;
        self.record_growth(grown);
        Ok(())
    }

    pub(crate) fn read_tree(&self, repo_id: &str, revision: &str) -> Result<Option<StoredTree>> {
        self.read("read a repository tree", |conn| {
            conn.query_row(
                "SELECT tree, etag, seen_with FROM repo_trees WHERE repo_id = ?1 AND revision = ?2",
                params![repo_id, revision],
                |row| {
                    Ok(StoredTree {
                        json: row.get(0)?,
                        etag: row.get(1)?,
                        seen_with: row
                            .get::<_, Option<String>>(2)?
                            .as_deref()
                            .and_then(HfSeenWith::parse),
                    })
                },
            )
            .optional()
        })
    }

    /// Store a tree, and `repo` in the catalog when nothing is known about
    /// the repository yet.
    pub(crate) fn store_tree(&self, tree: &TreeWrite<'_>, repo: &RepoWrite<'_>) -> Result<()> {
        let grown = self.write("store a repository tree", |tx| {
            Ok(put_tree(tx, tree)? + super::catalog::insert_unknown_repo(tx, repo)?)
        })?;
        self.record_growth(grown);
        Ok(())
    }

    /// Store a detail record under `key`, and what it says about the
    /// repository in the catalog. `admit` sees the record it would replace
    /// and may refuse.
    pub(crate) fn store_detail(
        &self,
        key: &str,
        record: &str,
        repo: Option<&RepoWrite<'_>>,
        admit: impl FnOnce(Option<&str>) -> Result<()>,
    ) -> Result<()> {
        let mut admission = Ok(());
        let grown = self.write("store model details", |tx| {
            admission = admit(detail_text(tx, key)?.as_deref());
            if admission.is_err() {
                return Ok(0);
            }
            let mut grown = put_detail(tx, key, record, Utc::now())?;
            if let Some(repo) = repo {
                grown += super::catalog::put_repo(tx, repo)?;
            }
            Ok(grown)
        })?;
        admission?;
        self.record_growth(grown);
        Ok(())
    }

    pub(crate) fn read_detail(&self, key: &str) -> Result<Option<String>> {
        self.read("read model details", |conn| detail_text(conn, key))
    }

    /// Delete the record under `key`, and what `repo_id`'s catalog row holds
    /// for a lookup with the same `access`. `other_key` is the record of the
    /// other access. `admit` may refuse for a record that is there.
    pub(crate) fn remove_detail(
        &self,
        key: &str,
        repo_id: &str,
        access: HfSeenWith,
        other_key: &str,
        admit: impl FnOnce(&str) -> Result<()>,
    ) -> Result<()> {
        let mut admission = Ok(());
        self.write("remove model details", |tx| {
            if let Some(record) = detail_text(tx, key)? {
                admission = admit(&record);
                if admission.is_err() {
                    return Ok(());
                }
                tx.execute("DELETE FROM model_details WHERE record_key = ?1", [key])?;
            }
            super::catalog::forget_lookup(tx, repo_id, access, other_key)
        })?;
        admission
    }

    /// Write a detail record as it is, admitted or not.
    #[cfg(test)]
    pub(crate) fn put_test_detail(&self, key: &str, record: &str) {
        self.write("write a test record", |tx| {
            put_detail(tx, key, record, Utc::now()).map(|_| ())
        })
        .unwrap();
    }

    /// Remove a tree that is there.
    #[cfg(test)]
    pub(crate) fn remove_test_tree(&self, repo_id: &str, revision: &str) {
        let removed = self
            .write("remove a test tree", |tx| {
                tx.execute(
                    "DELETE FROM repo_trees WHERE repo_id = ?1 AND revision = ?2",
                    [repo_id, revision],
                )
            })
            .unwrap();
        assert_eq!(removed, 1);
    }

    /// Visit every detail record as `(key, record)`, one at a time.
    pub(crate) fn visit_details(&self, mut visit: impl FnMut(&str, &str)) -> Result<()> {
        self.read("list model details", |conn| {
            let mut statement =
                conn.prepare("SELECT record_key, record FROM model_details ORDER BY record_key")?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                visit(row.get_ref(0)?.as_str()?, row.get_ref(1)?.as_str()?);
            }
            Ok(())
        })
    }

    /// How many detail records there are, and their records' bytes.
    pub(crate) fn detail_usage(&self) -> Result<(usize, u64)> {
        self.read("measure model details", |conn| {
            conn.query_row(
                "SELECT COUNT(*), COALESCE(SUM(length(CAST(record AS BLOB))), 0) \
                 FROM model_details",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
        })
    }

    /// Until when `source` asked for no requests, if that is still ahead.
    pub(crate) fn cooldown(
        &self,
        source: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<DateTime<Utc>>> {
        let until: Option<String> = self.read("read a cooldown", |conn| {
            conn.query_row(
                "SELECT blocked_until FROM hf_cooldowns WHERE source = ?1",
                [source],
                |row| row.get(0),
            )
            .optional()
        })?;
        Ok(until
            .and_then(|until| DateTime::parse_from_rfc3339(&until).ok())
            .map(|until| until.with_timezone(&Utc))
            .filter(|until| *until > now))
    }

    /// Record until when `source` asked for no requests; `None` clears it.
    pub(crate) fn set_cooldown(&self, source: &str, until: Option<DateTime<Utc>>) -> Result<()> {
        self.write("record a cooldown", |tx| {
            match until {
                Some(until) => tx.execute(
                    "INSERT INTO hf_cooldowns (source, blocked_until) VALUES (?1, ?2) \
                     ON CONFLICT(source) DO UPDATE SET blocked_until = excluded.blocked_until",
                    params![source, until.to_rfc3339()],
                ),
                None => tx.execute("DELETE FROM hf_cooldowns WHERE source = ?1", [source]),
            }
            .map(|_| ())
        })
    }
}

fn detail_text(conn: &rusqlite::Connection, key: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT record FROM model_details WHERE record_key = ?1",
        [key],
        |row| row.get(0),
    )
    .optional()
}

/// Write a tree row; returns how many bytes it grew the store by.
pub(super) fn put_tree(tx: &Transaction<'_>, tree: &TreeWrite<'_>) -> rusqlite::Result<i64> {
    let bytes = || {
        tx.query_row(
            &format!(
                "SELECT COALESCE(SUM({TREE_ROW_BYTES}), 0) FROM repo_trees \
                 WHERE repo_id = ?1 AND revision = ?2"
            ),
            params![tree.repo_id, tree.revision],
            |row| row.get::<_, i64>(0),
        )
    };
    let replaced = bytes()?;
    tx.execute(
        "INSERT INTO repo_trees (repo_id, revision, tree, etag, seen_with, cached_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
         ON CONFLICT(repo_id, revision) DO UPDATE SET tree = excluded.tree, \
             etag = excluded.etag, seen_with = excluded.seen_with, cached_at = excluded.cached_at",
        params![
            tree.repo_id,
            tree.revision,
            tree.json,
            tree.etag,
            tree.seen_with.map(HfSeenWith::as_str),
            tree.cached_at.to_rfc3339(),
        ],
    )?;
    Ok(bytes()? - replaced)
}

/// Write a detail row; returns how many bytes it grew the store by.
pub(super) fn put_detail(
    tx: &Transaction<'_>,
    key: &str,
    record: &str,
    observed_at: DateTime<Utc>,
) -> rusqlite::Result<i64> {
    let bytes = || {
        tx.query_row(
            &format!(
                "SELECT COALESCE(SUM({DETAIL_ROW_BYTES}), 0) FROM model_details \
                 WHERE record_key = ?1"
            ),
            [key],
            |row| row.get::<_, i64>(0),
        )
    };
    let replaced = bytes()?;
    tx.execute(
        "INSERT INTO model_details (record_key, record, observed_at) VALUES (?1, ?2, ?3) \
         ON CONFLICT(record_key) DO UPDATE SET record = excluded.record, \
             observed_at = excluded.observed_at",
        params![key, record, observed_at.to_rfc3339()],
    )?;
    Ok(bytes()? - replaced)
}
