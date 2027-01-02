//! The one Hugging Face store: what Pumas has learned from Hugging Face, in
//! `search.sqlite`.
//!
//! - Searches, each the repositories Hugging Face listed for it
//! - The local catalog: every repository seen, with full-text search
//!   (`catalog`)
//! - Repository file trees, model details and rate-limit cooldowns
//!   (`records`)
//!
//! Nothing expires by age. One size bound covers it all; the records observed
//! longest ago go first (`hf::cache_bound`). Contract:
//! `docs/contracts/hf-model-detail-cache.md`.

use crate::error::{PumasError, Result};
use crate::model_library::hf::cache_bound::{oldest_first, BoundRecord};
use crate::model_library::types::HfSeenWith;
use crate::models::{DownloadOption, HuggingFaceModel};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::{Arc, Mutex};
use tracing::debug;

mod catalog;
mod records;

pub(crate) use catalog::{LearnedFrom, RepoFacts, RepoRow, RepoWrite};
pub(crate) use records::{ImportRecord, TreeWrite};
use records::{DETAIL_ROW_BYTES, TREE_ROW_BYTES};

/// Default size bound for the Hugging Face caches together: about 2 GB, a
/// rolling window the user can change (owner decision on #376).
pub const HF_CACHE_DEFAULT_MAX_BYTES: u64 = 2_000_000_000;
const DEFAULT_MAX_SIZE_BYTES: u64 = HF_CACHE_DEFAULT_MAX_BYTES;

/// The default this store saved before the bound covered every HF cache
/// store. A saved value equal to it was never chosen by a user (no setting
/// existed), so it is moved to the new default once.
const LEGACY_DEFAULT_MAX_SIZE_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// `cache_config` key recording that `max_size_bytes` bounds every HF cache
/// store, so the migration above runs once.
const SIZE_BOUND_SCOPE_KEY: &str = "max_size_bytes_scope";
const SIZE_BOUND_SCOPE: &str = "hf-cache-stores";

/// A search row's bytes against the size bound: its stored values, plus the
/// key columns again in the primary-key index and `searched_at` again in
/// `idx_search_cache_time`, plus a row id in each index, plus each b-tree
/// entry's bookkeeping (cell pointer, size and row-id varints, record
/// header: about 9 bytes and one per column, so 16 + 14 + 11 here). An
/// estimate of what SQLite stores, the same at every measurement, so
/// eviction and the figures agree; page fill, free pages and the unused
/// tail of overflow pages are not counted.
const SEARCH_ROW_BYTES: &str = "(2 * (length(CAST(query_normalized AS BLOB)) \
     + COALESCE(length(CAST(kind AS BLOB)), 0) + 16) \
     + length(CAST(result_repo_ids AS BLOB)) + 2 * length(CAST(searched_at AS BLOB)) \
     + COALESCE(length(CAST(seen_with AS BLOB)), 0) \
     + COALESCE(length(CAST(etag AS BLOB)), 0) \
     + COALESCE(length(CAST(source_url AS BLOB)), 0) + 16 + 43)";

/// Default search TTL (24 hours). No longer applied: kept for the
/// configuration's shape.
const DEFAULT_SEARCH_TTL_SECONDS: u64 = 24 * 60 * 60;

/// Default lastModified check threshold (24 hours). No longer applied: a
/// repository row is rechecked whenever a search reports a newer lastModified.
const DEFAULT_LAST_MODIFIED_CHECK_SECONDS: u64 = 24 * 60 * 60;

/// Default rate limit window (5 minutes).
const DEFAULT_RATE_LIMIT_WINDOW_SECONDS: u64 = 5 * 60;

/// Increment when cached `download_options` semantics change.
const DOWNLOAD_OPTION_EXTRACTION_VERSION: u32 = 2;

/// Configuration for the HuggingFace cache.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct HfCacheConfig {
    /// The size bound over every Hugging Face cache store together (search
    /// cache, repository trees, model details), in bytes (default: about
    /// 2 GB). The oldest records are evicted first when it is exceeded.
    pub max_size_bytes: u64,
    /// No longer applied: search results are reused until evicted.
    pub search_ttl_seconds: u64,
    /// No longer applied: a cached repository is refreshed when a search
    /// reports a newer `lastModified`, whatever its age.
    pub last_modified_check_threshold: u64,
    /// Whether background refresh is enabled (default: true).
    pub background_refresh_enabled: bool,
    /// Rate limit window in seconds (default: 5 minutes).
    pub rate_limit_window_seconds: u64,
}

impl Default for HfCacheConfig {
    fn default() -> Self {
        Self {
            max_size_bytes: DEFAULT_MAX_SIZE_BYTES,
            search_ttl_seconds: DEFAULT_SEARCH_TTL_SECONDS,
            last_modified_check_threshold: DEFAULT_LAST_MODIFIED_CHECK_SECONDS,
            background_refresh_enabled: true,
            rate_limit_window_seconds: DEFAULT_RATE_LIMIT_WINDOW_SECONDS,
        }
    }
}

/// Cached repository details.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedRepoDetails {
    /// Repository ID.
    pub repo_id: String,
    /// Last modified timestamp from HuggingFace.
    pub last_modified: Option<String>,
    /// Model name.
    pub name: String,
    /// Developer/organization.
    pub developer: String,
    /// Model kind (e.g., "text-generation").
    pub kind: String,
    /// Supported formats.
    pub formats: Vec<String>,
    /// Available quantizations.
    pub quants: Vec<String>,
    /// Download options with sizes.
    pub download_options: Vec<DownloadOption>,
    /// URL to model page.
    pub url: String,
    /// Download count.
    pub downloads: Option<u64>,
    /// Total size in bytes.
    pub total_size_bytes: Option<u64>,
    /// When this was cached.
    pub cached_at: chrono::DateTime<chrono::Utc>,
    /// How the most recent write learned this record. `None` for a row
    /// written before the tag was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen_with: Option<HfSeenWith>,
}

type RepoDetailsRow = (
    String,
    Option<String>,
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    String,
    Option<i64>,
    Option<i64>,
    String,
    Option<String>,
);

impl From<CachedRepoDetails> for HuggingFaceModel {
    fn from(cached: CachedRepoDetails) -> Self {
        // Compute compatible engines from formats
        let compatible_engines = crate::models::detect_compatible_engines(&cached.formats);

        HuggingFaceModel {
            repo_id: cached.repo_id,
            name: cached.name,
            developer: cached.developer,
            kind: cached.kind,
            formats: cached.formats,
            quants: cached.quants,
            download_options: cached.download_options,
            url: cached.url,
            release_date: cached.last_modified,
            model_card: None,
            license: None,
            downloads: cached.downloads,
            total_size_bytes: cached.total_size_bytes,
            quant_sizes: None, // Deprecated field
            compatible_engines,
            runtime_providers: Vec::new(),
            serving_task: None,
            observed_at: Some(cached.cached_at.to_rfc3339()),
            cached: true,
            seen_with: cached.seen_with,
        }
    }
}

/// SQLite-based cache for HuggingFace searches.
pub struct HfSearchCache {
    /// Database connection (wrapped for thread safety).
    conn: Arc<Mutex<Connection>>,
    /// Cache configuration.
    config: HfCacheConfig,
    _store_lifetime: crate::platform::store_lifetime::StoreLifetime,
    /// Bytes this handle's writes grew the rows by, each write's new size
    /// less the old size of the rows it replaced, floored at 0. The size
    /// bound checks a write against this instead of reading every row.
    grown: std::sync::atomic::AtomicU64,
    /// The size bound's figures from its last measurement, for this handle.
    pub(crate) bound_estimate: Mutex<Option<crate::model_library::hf::cache_bound::Estimate>>,
    /// Full row reads, for tests that a write did not read every row.
    #[cfg(test)]
    row_scans: std::sync::atomic::AtomicUsize,
}

impl HfSearchCache {
    /// Create a new cache at the specified path.
    ///
    /// Creates the database and tables if they don't exist.
    pub fn new(db_path: impl AsRef<Path>) -> Result<Self> {
        Self::with_config(db_path, HfCacheConfig::default())
    }

    /// Create a new cache with custom configuration.
    pub fn with_config(db_path: impl AsRef<Path>, config: HfCacheConfig) -> Result<Self> {
        Self::with_config_and_store_lifetime(db_path, config, Default::default())
    }

    pub(crate) fn with_config_and_store_lifetime(
        db_path: impl AsRef<Path>,
        config: HfCacheConfig,
        store_lifetime: crate::platform::store_lifetime::StoreLifetime,
    ) -> Result<Self> {
        let db_path = db_path.as_ref();

        // Create parent directory if needed
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| PumasError::Io {
                message: format!("Failed to create cache directory: {}", e),
                path: Some(parent.to_path_buf()),
                source: Some(e),
            })?;
        }

        let conn = Connection::open(db_path).map_err(|e| PumasError::Database {
            message: format!("Failed to open cache database: {}", e),
            source: Some(e),
        })?;

        let cache = Self {
            conn: Arc::new(Mutex::new(conn)),
            config,
            _store_lifetime: store_lifetime,
            grown: std::sync::atomic::AtomicU64::new(0),
            bound_estimate: Mutex::new(None),
            #[cfg(test)]
            row_scans: std::sync::atomic::AtomicUsize::new(0),
        };

        #[cfg(unix)]
        restrict_to_owner(db_path);
        cache.init_schema()?;
        cache.init_config()?;
        cache.migrate_size_bound()?;
        cache.dedupe_search_rows()?;
        cache.invalidate_stale_extraction_cache()?;

        Ok(cache)
    }

    /// Run a read against the store, naming it in a failure.
    fn read<T>(
        &self,
        what: &str,
        read: impl FnOnce(&Connection) -> rusqlite::Result<T>,
    ) -> Result<T> {
        let conn = self.conn.lock().map_err(|e| PumasError::Database {
            message: format!("Failed to lock database: {}", e),
            source: None,
        })?;
        read(&conn).map_err(|e| PumasError::Database {
            message: format!("Failed to {what} in the Hugging Face cache: {e}"),
            source: Some(e),
        })
    }

    /// Run a write in one transaction, naming it in a failure. Immediate: the
    /// write lock is taken up front, waiting out the busy timeout, rather
    /// than upgraded after the first read (which SQLite refuses at once when
    /// another connection is writing).
    fn write<T>(
        &self,
        what: &str,
        write: impl FnOnce(&rusqlite::Transaction<'_>) -> rusqlite::Result<T>,
    ) -> Result<T> {
        let database_error = |e: rusqlite::Error| PumasError::Database {
            message: format!("Failed to {what} in the Hugging Face cache: {e}"),
            source: Some(e),
        };
        let mut conn = self.conn.lock().map_err(|e| PumasError::Database {
            message: format!("Failed to lock database: {}", e),
            source: None,
        })?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(database_error)?;
        let value = write(&tx).map_err(database_error)?;
        tx.commit().map_err(database_error)?;
        Ok(value)
    }

    /// Create the store, or bring an earlier build's to this shape, in one
    /// transaction: interrupted, it stays as it was. Additive: an earlier
    /// build still works on the result, as it names its columns.
    fn init_schema(&self) -> Result<()> {
        self.write("prepare the tables", |tx| {
            tx.execute_batch(
                r#"
                CREATE TABLE IF NOT EXISTS search_cache (
                    query_normalized TEXT NOT NULL,
                    kind TEXT,
                    result_limit INTEGER NOT NULL,
                    result_offset INTEGER NOT NULL,
                    result_repo_ids TEXT NOT NULL,
                    searched_at TEXT NOT NULL,
                    PRIMARY KEY (query_normalized, kind, result_limit, result_offset)
                );
                CREATE INDEX IF NOT EXISTS idx_search_cache_time
                    ON search_cache(searched_at);

                CREATE TABLE IF NOT EXISTS cache_config (
                    key TEXT PRIMARY KEY,
                    value TEXT NOT NULL
                );
                "#,
            )?;
            tx.execute_batch(records::SCHEMA)?;
            // `seen_with`: `anonymous`, `token`, or NULL for a row written
            // before it was recorded. `etag` and `source_url`: the validator
            // of an anonymous search and the request it belongs to.
            for (table, column) in [
                ("search_cache", "seen_with"),
                ("search_cache", "etag"),
                ("search_cache", "source_url"),
                ("repo_details", "seen_with"),
            ] {
                let missing: bool = tx.query_row(
                    "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1) \
                        AND NOT EXISTS (SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
                    [table, column],
                    |row| row.get(0),
                )?;
                if missing {
                    tx.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} TEXT"))?;
                }
            }
            catalog::upgrade(tx)
        })
    }

    /// Drop download choices extracted by an earlier version of the
    /// extraction. The repositories and searches themselves stay.
    fn invalidate_stale_extraction_cache(&self) -> Result<()> {
        const KEY: &str = "download_option_extraction_version";
        self.write("check the extraction version", |tx| {
            let current: Option<String> = tx
                .query_row(
                    "SELECT value FROM cache_config WHERE key = ?1",
                    [KEY],
                    |row| row.get(0),
                )
                .optional()?;
            let version = DOWNLOAD_OPTION_EXTRACTION_VERSION.to_string();
            if current.as_deref() != Some(&version) {
                tx.execute("UPDATE repo_details SET download_options = '[]'", [])?;
                tx.execute(
                    "INSERT OR REPLACE INTO cache_config (key, value) VALUES (?1, ?2)",
                    [KEY, version.as_str()],
                )?;
            }
            Ok(())
        })
    }

    /// Initialize default configuration values.
    fn init_config(&self) -> Result<()> {
        let conn = self.conn.lock().map_err(|e| PumasError::Database {
            message: format!("Failed to lock database: {}", e),
            source: None,
        })?;

        let defaults = [
            ("max_size_bytes", self.config.max_size_bytes.to_string()),
            (
                "search_ttl_seconds",
                self.config.search_ttl_seconds.to_string(),
            ),
            (
                "last_modified_check_threshold",
                self.config.last_modified_check_threshold.to_string(),
            ),
            (
                "background_refresh_enabled",
                self.config.background_refresh_enabled.to_string(),
            ),
            (
                "rate_limit_window_seconds",
                self.config.rate_limit_window_seconds.to_string(),
            ),
        ];

        for (key, value) in defaults {
            conn.execute(
                "INSERT OR IGNORE INTO cache_config (key, value) VALUES (?1, ?2)",
                params![key, value],
            )
            .map_err(|e| PumasError::Database {
                message: format!("Failed to set config {}: {}", key, e),
                source: Some(e),
            })?;
        }

        Ok(())
    }

    /// Keep one row per search key: the newest.
    ///
    /// The key's `kind` is nullable and SQLite keeps NULLs distinct in a
    /// primary key, so earlier builds added a row for each repeat of a
    /// search with no kind instead of replacing it. Writes now replace every
    /// row for the key; this removes the duplicates already stored, keeping
    /// a token tag that any of them carried.
    fn dedupe_search_rows(&self) -> Result<()> {
        const SAME_KEY: &str = "d.query_normalized = search_cache.query_normalized \
             AND d.kind IS search_cache.kind AND d.result_limit = search_cache.result_limit \
             AND d.result_offset = search_cache.result_offset AND d.rowid != search_cache.rowid";
        let mut conn = self.conn.lock().map_err(|e| PumasError::Database {
            message: format!("Failed to lock database: {}", e),
            source: None,
        })?;
        let database_error = |e: rusqlite::Error| PumasError::Database {
            message: format!("Failed to remove duplicate HF search rows: {}", e),
            source: Some(e),
        };
        let tx = conn.transaction().map_err(database_error)?;
        tx.execute(
            &format!(
                "UPDATE search_cache SET seen_with = 'token' WHERE seen_with IS NOT 'token' \
                 AND EXISTS (SELECT 1 FROM search_cache d WHERE {SAME_KEY} \
                             AND d.seen_with = 'token')"
            ),
            [],
        )
        .map_err(database_error)?;
        let removed = tx
            .execute(
                &format!(
                    "DELETE FROM search_cache WHERE EXISTS (SELECT 1 FROM search_cache d \
                     WHERE {SAME_KEY} AND (d.searched_at > search_cache.searched_at \
                     OR (d.searched_at = search_cache.searched_at \
                         AND d.rowid > search_cache.rowid)))"
                ),
                [],
            )
            .map_err(database_error)?;
        tx.commit().map_err(database_error)?;
        if removed > 0 {
            debug!("Removed {removed} duplicate HF search cache rows");
        }
        Ok(())
    }

    /// Move a saved legacy default (4 GiB, this store only) to the bound over
    /// every HF cache store, once. A value a user could have chosen is kept.
    fn migrate_size_bound(&self) -> Result<()> {
        let mut conn = self.conn.lock().map_err(|e| PumasError::Database {
            message: format!("Failed to lock database: {}", e),
            source: None,
        })?;
        let tx = conn.transaction().map_err(|e| PumasError::Database {
            message: format!("Failed to begin HF cache bound migration: {}", e),
            source: Some(e),
        })?;
        let migrated = tx
            .query_row(
                "SELECT 1 FROM cache_config WHERE key = ?1",
                params![SIZE_BOUND_SCOPE_KEY],
                |_| Ok(()),
            )
            .optional()
            .map_err(|e| PumasError::Database {
                message: format!("Failed to read HF cache bound scope: {}", e),
                source: Some(e),
            })?
            .is_some();
        if !migrated {
            tx.execute(
                "UPDATE cache_config SET value = ?1 WHERE key = 'max_size_bytes' AND value = ?2",
                params![
                    self.config.max_size_bytes.to_string(),
                    LEGACY_DEFAULT_MAX_SIZE_BYTES.to_string()
                ],
            )
            .and_then(|_| {
                tx.execute(
                    "INSERT OR REPLACE INTO cache_config (key, value) VALUES (?1, ?2)",
                    params![SIZE_BOUND_SCOPE_KEY, SIZE_BOUND_SCOPE],
                )
            })
            .map_err(|e| PumasError::Database {
                message: format!("Failed to migrate HF cache bound: {}", e),
                source: Some(e),
            })?;
        }
        tx.commit().map_err(|e| PumasError::Database {
            message: format!("Failed to commit HF cache bound migration: {}", e),
            source: Some(e),
        })
    }

    /// Save the size bound over every HF cache store. Callers evict down to
    /// it (`HuggingFaceClient::set_cache_max_bytes` does both).
    pub fn set_max_size_bytes(&self, max_size_bytes: u64) -> Result<()> {
        let conn = self.conn.lock().map_err(|e| PumasError::Database {
            message: format!("Failed to lock database: {}", e),
            source: None,
        })?;
        conn.execute(
            "INSERT OR REPLACE INTO cache_config (key, value) VALUES ('max_size_bytes', ?1)",
            params![max_size_bytes.to_string()],
        )
        .map_err(|e| PumasError::Database {
            message: format!("Failed to save the HF cache size bound: {}", e),
            source: Some(e),
        })?;
        Ok(())
    }

    /// Get current configuration.
    pub fn get_config(&self) -> Result<HfCacheConfig> {
        let conn = self.conn.lock().map_err(|e| PumasError::Database {
            message: format!("Failed to lock database: {}", e),
            source: None,
        })?;

        let get_value = |key: &str, default: &str| -> String {
            conn.query_row(
                "SELECT value FROM cache_config WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .unwrap_or_else(|_| default.to_string())
        };

        Ok(HfCacheConfig {
            max_size_bytes: get_value("max_size_bytes", &DEFAULT_MAX_SIZE_BYTES.to_string())
                .parse()
                .unwrap_or(DEFAULT_MAX_SIZE_BYTES),
            search_ttl_seconds: get_value(
                "search_ttl_seconds",
                &DEFAULT_SEARCH_TTL_SECONDS.to_string(),
            )
            .parse()
            .unwrap_or(DEFAULT_SEARCH_TTL_SECONDS),
            last_modified_check_threshold: get_value(
                "last_modified_check_threshold",
                &DEFAULT_LAST_MODIFIED_CHECK_SECONDS.to_string(),
            )
            .parse()
            .unwrap_or(DEFAULT_LAST_MODIFIED_CHECK_SECONDS),
            background_refresh_enabled: get_value("background_refresh_enabled", "true")
                .parse()
                .unwrap_or(true),
            rate_limit_window_seconds: get_value(
                "rate_limit_window_seconds",
                &DEFAULT_RATE_LIMIT_WINDOW_SECONDS.to_string(),
            )
            .parse()
            .unwrap_or(DEFAULT_RATE_LIMIT_WINDOW_SECONDS),
        })
    }

    /// Update configuration.
    pub fn set_config(&self, config: &HfCacheConfig) -> Result<()> {
        let conn = self.conn.lock().map_err(|e| PumasError::Database {
            message: format!("Failed to lock database: {}", e),
            source: None,
        })?;

        let values = [
            ("max_size_bytes", config.max_size_bytes.to_string()),
            ("search_ttl_seconds", config.search_ttl_seconds.to_string()),
            (
                "last_modified_check_threshold",
                config.last_modified_check_threshold.to_string(),
            ),
            (
                "background_refresh_enabled",
                config.background_refresh_enabled.to_string(),
            ),
            (
                "rate_limit_window_seconds",
                config.rate_limit_window_seconds.to_string(),
            ),
        ];

        for (key, value) in values {
            conn.execute(
                "INSERT OR REPLACE INTO cache_config (key, value) VALUES (?1, ?2)",
                params![key, value],
            )
            .map_err(|e| PumasError::Database {
                message: format!("Failed to update config {}: {}", key, e),
                source: Some(e),
            })?;
        }

        Ok(())
    }

    /// Normalize a search query for cache lookup.
    pub fn normalize_query(query: &str) -> String {
        query.trim().to_lowercase()
    }

    /// Get cached search results. They are reused until evicted, whatever
    /// their age; a result whose repositories were evicted is a miss.
    pub fn get_search_results(
        &self,
        query: &str,
        kind: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<Option<Vec<HuggingFaceModel>>> {
        Ok(self
            .cached_search(query, kind, limit, offset)?
            .map(|search| search.models))
    }

    /// Hugging Face's own earlier answer to this search: the newest one that
    /// covers `limit` results from `offset`. A search that asked for more
    /// answers one that asks for fewer, and one that returned fewer than it
    /// asked for has them all.
    pub(crate) fn cached_search(
        &self,
        query: &str,
        kind: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<Option<CachedSearch>> {
        let query_normalized = Self::normalize_query(query);
        self.read("look up a search", |conn| {
            let mut searches = conn.prepare(
                "SELECT result_repo_ids, searched_at, result_limit, etag, source_url, seen_with \
                 FROM search_cache \
                 WHERE query_normalized = ?1 AND kind IS ?2 AND result_offset = ?3 \
                 ORDER BY searched_at DESC",
            )?;
            let mut rows = searches.query(params![query_normalized, kind, offset as i64])?;
            while let Some(row) = rows.next()? {
                let repo_ids: Vec<String> =
                    serde_json::from_str(row.get_ref(0)?.as_str()?).unwrap_or_default();
                let searched_at: String = row.get(1)?;
                let asked = usize::try_from(row.get::<_, i64>(2)?).unwrap_or(0);
                let covers = asked >= limit || repo_ids.len() < asked;
                let Ok(searched_at) = chrono::DateTime::parse_from_rfc3339(&searched_at) else {
                    continue;
                };
                if !covers {
                    continue;
                }
                let wanted = repo_ids.len().min(limit);
                let models = repo_ids
                    .iter()
                    .take(limit)
                    .map(|repo_id| catalog::row_of(conn, repo_id))
                    .collect::<rusqlite::Result<Vec<_>>>()?
                    .into_iter()
                    .flatten()
                    // A cached result was observed when the search ran.
                    .map(|row| HuggingFaceModel {
                        observed_at: Some(searched_at.to_rfc3339()),
                        cached: true,
                        ..row.into_model()
                    })
                    .collect::<Vec<_>>();
                if models.len() < wanted {
                    // Some were evicted since: an earlier search may still
                    // hold, else ask Hugging Face again rather than answer
                    // with part of the result.
                    continue;
                }
                return Ok(Some(CachedSearch {
                    models,
                    searched_at: searched_at.with_timezone(&chrono::Utc),
                    same_limit: asked == limit,
                    etag: row.get(3)?,
                    source_url: row.get(4)?,
                    seen_with: row
                        .get::<_, Option<String>>(5)?
                        .as_deref()
                        .and_then(HfSeenWith::parse),
                }));
            }
            Ok(None)
        })
    }

    /// Every cached repository record without its download options, for
    /// offline browsing. Read-only.
    pub fn list_repo_summaries(&self) -> Result<Vec<CachedRepoDetails>> {
        Ok(self
            .repo_rows()?
            .into_iter()
            .map(|row| CachedRepoDetails {
                download_options: Vec::new(),
                ..row.details
            })
            .collect())
    }

    /// Whether the cached repository row reports a Hugging Face
    /// `lastModified` later than `since`: evidence that a record about this
    /// repository learned at `since` (a tree or details) is out of date.
    /// Read-only; `false` without a row or a readable time.
    pub fn changed_upstream_since(
        &self,
        repo_id: &str,
        since: chrono::DateTime<chrono::Utc>,
    ) -> Result<bool> {
        let conn = self.conn.lock().map_err(|e| PumasError::Database {
            message: format!("Failed to lock database: {}", e),
            source: None,
        })?;
        let last_modified: Option<String> = conn
            .query_row(
                "SELECT last_modified FROM repo_details WHERE repo_id = ?1",
                params![repo_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| PumasError::Database {
                message: format!("Failed to read repository lastModified: {}", e),
                source: Some(e),
            })?
            .flatten();
        Ok(last_modified
            .and_then(|value| chrono::DateTime::parse_from_rfc3339(&value).ok())
            .is_some_and(|modified| modified.with_timezone(&chrono::Utc) > since))
    }

    /// Get cached repo details if available.
    pub fn get_repo_details(&self, repo_id: &str) -> Result<Option<CachedRepoDetails>> {
        Ok(self.repo_row(repo_id)?.map(|row| row.details))
    }

    /// Check if cached repo needs refresh based on lastModified.
    ///
    /// Returns true if:
    /// - No cache exists
    /// - The search result has a newer lastModified than the cached row
    ///
    /// Age alone never refreshes a row: it is reused until evicted.
    pub fn needs_refresh(&self, repo_id: &str, search_last_modified: Option<&str>) -> Result<bool> {
        let cached = self.get_repo_details(repo_id)?;

        let cached = match cached {
            Some(c) => c,
            None => return Ok(true), // No cache, needs fetch
        };

        // Compare lastModified timestamps
        match (cached.last_modified.as_ref(), search_last_modified) {
            (Some(cached_lm), Some(search_lm)) => {
                // Parse and compare
                let cached_dt = chrono::DateTime::parse_from_rfc3339(cached_lm).ok();
                let search_dt = chrono::DateTime::parse_from_rfc3339(search_lm).ok();

                match (cached_dt, search_dt) {
                    (Some(c), Some(s)) => Ok(s > c), // Refresh if search is newer
                    _ => Ok(true),                   // Can't compare, refresh to be safe
                }
            }
            (None, Some(_)) => Ok(true), // We have no lastModified, refresh
            _ => Ok(false),              // No new lastModified info, keep cache
        }
    }

    /// Cache search results without recording how they were seen.
    pub fn cache_search_results(
        &self,
        query: &str,
        kind: Option<&str>,
        limit: usize,
        offset: usize,
        repo_ids: &[String],
    ) -> Result<()> {
        self.cache_search_results_seen_with(query, kind, limit, offset, repo_ids, None)
    }

    /// Cache search results, tagged with how the search request was sent.
    ///
    /// `None` keeps the row's existing tag, as for repository details.
    pub fn cache_search_results_seen_with(
        &self,
        query: &str,
        kind: Option<&str>,
        limit: usize,
        offset: usize,
        repo_ids: &[String],
        seen_with: Option<HfSeenWith>,
    ) -> Result<()> {
        self.record_search(
            &SearchWrite {
                query,
                kind,
                limit,
                offset,
                repo_ids,
                seen_with,
                etag: None,
                source_url: None,
            },
            &[],
        )
    }

    /// Store a search and the repositories it listed, together: a search is
    /// never stored without them.
    pub(crate) fn record_search(
        &self,
        search: &SearchWrite<'_>,
        repos: &[RepoWrite<'_>],
    ) -> Result<()> {
        let query = Self::normalize_query(search.query);
        let repo_ids = serde_json::to_string(search.repo_ids).map_err(|e| PumasError::Json {
            message: format!("Failed to serialize repo IDs: {}", e),
            source: None,
        })?;
        let key = params![
            query,
            search.kind,
            search.limit as i64,
            search.offset as i64
        ];
        const KEY: &str = "query_normalized = ?1 AND kind IS ?2 AND result_limit = ?3 \
             AND result_offset = ?4";
        let grown = self.write("store a search", |tx| {
            let mut grown = 0;
            for repo in repos {
                grown += catalog::put_repo(tx, repo)?;
            }
            // The key's `kind` is nullable and SQLite keeps NULLs distinct in
            // a primary key, so `INSERT OR REPLACE` alone would add a second
            // row for a search with no kind. Replace every row for the key,
            // keeping the newest row's tag when this write has none.
            let bytes = || {
                tx.query_row(
                    &format!(
                        "SELECT COALESCE(SUM({SEARCH_ROW_BYTES}), 0) FROM search_cache WHERE {KEY}"
                    ),
                    key,
                    |row| row.get::<_, i64>(0),
                )
            };
            let replaced = bytes()?;
            let kept_tag: Option<String> = tx
                .query_row(
                    &format!(
                        "SELECT seen_with FROM search_cache WHERE {KEY} \
                         ORDER BY searched_at DESC LIMIT 1"
                    ),
                    key,
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            tx.execute(&format!("DELETE FROM search_cache WHERE {KEY}"), key)?;
            tx.execute(
                "INSERT INTO search_cache (query_normalized, kind, result_limit, result_offset, \
                     result_repo_ids, searched_at, seen_with, etag, source_url) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    query,
                    search.kind,
                    search.limit as i64,
                    search.offset as i64,
                    repo_ids,
                    chrono::Utc::now().to_rfc3339(),
                    search
                        .seen_with
                        .map(HfSeenWith::as_str)
                        .or(kept_tag.as_deref()),
                    search.etag,
                    search.source_url,
                ],
            )?;
            Ok(grown + bytes()? - replaced)
        })?;
        self.record_growth(grown);
        Ok(())
    }

    /// Hugging Face confirmed (304) that the search it answered at
    /// `searched_at` still stands: it, and the repositories it listed, were
    /// observed now.
    pub(crate) fn confirm_search(
        &self,
        source_url: &str,
        searched_at: chrono::DateTime<chrono::Utc>,
        repo_ids: &[String],
    ) -> Result<()> {
        self.write("confirm a search", |tx| {
            let now = chrono::Utc::now().to_rfc3339();
            tx.execute(
                "UPDATE search_cache SET searched_at = ?1 WHERE source_url = ?2 \
                 AND searched_at = ?3",
                params![now, source_url, searched_at.to_rfc3339()],
            )?;
            for repo_id in repo_ids {
                tx.execute(
                    "UPDATE repo_details SET cached_at = ?1 WHERE repo_id = ?2",
                    params![now, repo_id],
                )?;
            }
            Ok(())
        })
    }

    /// Cache repository details.
    pub fn cache_repo_details(&self, model: &HuggingFaceModel) -> Result<()> {
        self.cache_repo_details_with_options(model, &model.download_options)
    }

    /// Cache repository details with explicit download options, keeping the
    /// row's existing `seen_with` tag.
    pub fn cache_repo_details_with_options(
        &self,
        model: &HuggingFaceModel,
        download_options: &[DownloadOption],
    ) -> Result<()> {
        self.cache_repo_details_seen_with(model, download_options, None)
    }

    /// Cache repository details tagged with how they were learned.
    ///
    /// `None` keeps the row's existing tag: a rewrite that learned nothing
    /// new from Hugging Face must not relabel a token-seen record.
    pub fn cache_repo_details_seen_with(
        &self,
        model: &HuggingFaceModel,
        download_options: &[DownloadOption],
        seen_with: Option<HfSeenWith>,
    ) -> Result<()> {
        self.put_repo(&RepoWrite {
            model,
            download_options: Some(download_options),
            seen_with,
            facts: None,
            learned_from: LearnedFrom::Search,
            observed_at: Some(chrono::Utc::now()),
        })
    }

    /// Rewrite a repository row from data already held (a cache hit's
    /// re-enrichment), keeping its `cached_at`: nothing new was observed, so
    /// neither its observation time nor its place in the size bound's
    /// oldest-first order moves.
    pub(crate) fn rewrite_repo_details_unobserved(
        &self,
        model: &HuggingFaceModel,
        seen_with: Option<HfSeenWith>,
    ) -> Result<()> {
        self.put_repo(&RepoWrite {
            model,
            download_options: Some(&model.download_options),
            seen_with,
            facts: None,
            learned_from: LearnedFrom::Search,
            observed_at: None,
        })
    }

    fn put_repo(&self, repo: &RepoWrite<'_>) -> Result<()> {
        let grown = self.write("store a repository", |tx| catalog::put_repo(tx, repo))?;
        self.record_growth(grown);
        // The caller enforces the size bound once per batch of writes
        // (`HuggingFaceClient::enforce_cache_bound`).
        Ok(())
    }

    /// Evict the records observed longest ago until the store fits
    /// `max_size_bytes`. A `HuggingFaceClient` enforces the bound after its
    /// own writes; this serves a store used on its own.
    pub fn check_and_evict(&self) -> Result<usize> {
        let max_size_bytes = self.get_config()?.max_size_bytes;
        let victims = oldest_first(self.bound_records()?, max_size_bytes, |_| true);
        let keys: Vec<_> = victims.into_iter().map(|record| record.key).collect();
        self.remove_bound_records(&keys)
    }

    /// Every row as a record against the size bound, sized by its stored
    /// bytes and the copies its indexes keep. A row whose time cannot be read
    /// counts as the oldest.
    pub(crate) fn bound_records(&self) -> Result<Vec<BoundRecord<StoreKey>>> {
        self.count_row_scan();
        let repo_row_bytes = catalog::repo_row_bytes();
        self.read("list the records", |conn| {
            let mut records = Vec::new();
            let mut list =
                |sql: String,
                 key: &dyn Fn(&rusqlite::Row<'_>, String) -> rusqlite::Result<StoreKey>|
                 -> rusqlite::Result<()> {
                    let mut statement = conn.prepare(&sql)?;
                    let mut rows = statement.query([])?;
                    while let Some(row) = rows.next()? {
                        let at: String = row.get(0)?;
                        records.push(BoundRecord {
                            observed: chrono::DateTime::parse_from_rfc3339(&at)
                                .map(|time| time.with_timezone(&chrono::Utc))
                                .unwrap_or(chrono::DateTime::UNIX_EPOCH),
                            bytes: u64::try_from(row.get::<_, i64>(1)?).unwrap_or(0),
                            key: key(row, at)?,
                        });
                    }
                    Ok(())
                };
            list(
                format!(
                    "SELECT searched_at, {SEARCH_ROW_BYTES}, query_normalized, kind, \
                     result_limit, result_offset FROM search_cache"
                ),
                &|row, at| {
                    Ok(StoreKey::Search {
                        query: row.get(2)?,
                        kind: row.get(3)?,
                        limit: row.get(4)?,
                        offset: row.get(5)?,
                        at,
                    })
                },
            )?;
            list(
                format!("SELECT cached_at, {repo_row_bytes}, repo_id FROM repo_details"),
                &|row, at| {
                    Ok(StoreKey::Repo {
                        repo_id: row.get(2)?,
                        at,
                    })
                },
            )?;
            list(
                format!("SELECT cached_at, {TREE_ROW_BYTES}, repo_id, revision FROM repo_trees"),
                &|row, at| {
                    Ok(StoreKey::Tree {
                        repo_id: row.get(2)?,
                        revision: row.get(3)?,
                        at,
                    })
                },
            )?;
            list(
                format!("SELECT observed_at, {DETAIL_ROW_BYTES}, record_key FROM model_details"),
                &|row, at| {
                    Ok(StoreKey::Detail {
                        key: row.get(2)?,
                        at,
                    })
                },
            )?;
            Ok(records)
        })
    }

    /// The bytes each part of the store counts against the size bound: every
    /// row's estimate (as `bound_records` gives it), and the schema pages
    /// with the searches. Reads every row, so it runs when the store is
    /// measured, not per write.
    pub(crate) fn usage(&self) -> Result<StoreUsage> {
        self.count_row_scan();
        let repo_row_bytes = catalog::repo_row_bytes();
        self.read("measure the records", |conn| {
            let sum = |bytes: &str, table: &str| {
                conn.query_row(
                    &format!("SELECT COALESCE(SUM({bytes}), 0) FROM {table}"),
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .map(|bytes| u64::try_from(bytes).unwrap_or(0))
            };
            Ok(StoreUsage {
                search: sum(SEARCH_ROW_BYTES, "search_cache")?
                    .saturating_add(sum(&repo_row_bytes, "repo_details")?)
                    .saturating_add(schema_bytes_of(conn)?),
                tree: sum(TREE_ROW_BYTES, "repo_trees")?,
                detail: sum(DETAIL_ROW_BYTES, "model_details")?,
            })
        })
    }

    fn record_growth(&self, bytes: i64) {
        if let Ok(bytes) = u64::try_from(bytes) {
            self.grown
                .fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// The running total of how much this handle's writes grew the rows
    /// (see `grown`). Never understates this handle's growth; writes by
    /// other processes are not seen.
    pub(crate) fn grown_bytes(&self) -> u64 {
        self.grown.load(std::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn row_scans(&self) -> usize {
        self.row_scans.load(std::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(test)]
    fn count_row_scan(&self) {
        self.row_scans
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    #[cfg(not(test))]
    fn count_row_scan(&self) {}

    /// The pages the store holds whatever its rows: the header page and one
    /// root page per table and index. Counted against the bound, never
    /// evicted.
    pub(crate) fn schema_bytes(&self) -> Result<u64> {
        self.read("measure the schema", schema_bytes_of)
    }

    /// Return the database's free pages to the file system, after evictions
    /// the user asked for by lowering the bound. Ordinary writes reuse free
    /// pages, so the file does not grow past its largest size meanwhile.
    pub(crate) fn compact(&self) -> Result<()> {
        let conn = self.conn.lock().map_err(|e| PumasError::Database {
            message: format!("Failed to lock database: {}", e),
            source: None,
        })?;
        conn.execute_batch("VACUUM")
            .map_err(|e| PumasError::Database {
                message: format!("Failed to compact the HF search cache: {}", e),
                source: Some(e),
            })
    }

    /// Delete the given rows in one transaction, each only if it still
    /// holds the observation that was measured. Returns how many went.
    pub(crate) fn remove_bound_records(&self, keys: &[StoreKey]) -> Result<usize> {
        if keys.is_empty() {
            return Ok(0);
        }
        let removed = self.write("evict records", |tx| {
            let mut removed = 0;
            for key in keys {
                removed += match key {
                    StoreKey::Search {
                        query,
                        kind,
                        limit,
                        offset,
                        at,
                    } => tx.execute(
                        "DELETE FROM search_cache WHERE query_normalized = ?1 AND kind IS ?2 \
                         AND result_limit = ?3 AND result_offset = ?4 AND searched_at = ?5",
                        params![query, kind, limit, offset, at],
                    ),
                    StoreKey::Repo { repo_id, at } => tx.execute(
                        "DELETE FROM repo_details WHERE repo_id = ?1 AND cached_at = ?2",
                        params![repo_id, at],
                    ),
                    StoreKey::Tree {
                        repo_id,
                        revision,
                        at,
                    } => tx.execute(
                        "DELETE FROM repo_trees WHERE repo_id = ?1 AND revision = ?2 \
                         AND cached_at = ?3",
                        params![repo_id, revision, at],
                    ),
                    StoreKey::Detail { key, at } => tx.execute(
                        "DELETE FROM model_details WHERE record_key = ?1 AND observed_at = ?2",
                        params![key, at],
                    ),
                }?;
            }
            Ok(removed)
        })?;
        debug!("Evicted {removed} Hugging Face cache records");
        Ok(removed)
    }

    /// Get cache statistics.
    pub fn get_stats(&self) -> Result<CacheStats> {
        let count = |table: &str| {
            self.read("count the records", |conn| {
                conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get::<_, usize>(0)
                })
            })
        };
        Ok(CacheStats {
            search_count: count("search_cache")?,
            repo_count: count("repo_details")?,
            total_size_bytes: self
                .bound_records()?
                .iter()
                .fold(0_u64, |total, record| total.saturating_add(record.bytes)),
            max_size_bytes: self.get_config()?.max_size_bytes,
        })
    }

    /// Clear all cached data.
    pub fn clear(&self) -> Result<()> {
        self.write("clear the records", |tx| {
            for table in [
                "search_cache",
                "repo_details",
                "repo_trees",
                "model_details",
            ] {
                tx.execute(&format!("DELETE FROM {table}"), [])?;
            }
            Ok(())
        })?;
        debug!("Cleared all cache data");
        Ok(())
    }
}

/// The store holds what the user's token could see, including private and
/// gated repositories: keep it to this user, as the cache directory is.
#[cfg(unix)]
fn restrict_to_owner(db_path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Err(error) = std::fs::set_permissions(db_path, std::fs::Permissions::from_mode(0o600)) {
        tracing::warn!(
            path = %db_path.display(),
            %error,
            "Could not make the Hugging Face cache owner-only"
        );
    }
}

fn schema_bytes_of(conn: &Connection) -> rusqlite::Result<u64> {
    let trees: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE rootpage > 0",
        [],
        |row| row.get(0),
    )?;
    let page_size: i64 = conn.query_row("PRAGMA page_size", [], |row| row.get(0))?;
    Ok(u64::try_from(trees.saturating_add(1))
        .unwrap_or(0)
        .saturating_mul(u64::try_from(page_size).unwrap_or(0)))
}

/// Hugging Face's earlier answer to a search, from the store.
#[derive(Debug, Clone)]
pub(crate) struct CachedSearch {
    pub(crate) models: Vec<HuggingFaceModel>,
    pub(crate) searched_at: chrono::DateTime<chrono::Utc>,
    /// Whether that search asked for exactly this many results, so its
    /// validator belongs to the same request.
    pub(crate) same_limit: bool,
    pub(crate) etag: Option<String>,
    pub(crate) source_url: Option<String>,
    pub(crate) seen_with: Option<HfSeenWith>,
}

/// A search to store: Hugging Face's answer to it, in its order.
pub(crate) struct SearchWrite<'a> {
    pub(crate) query: &'a str,
    pub(crate) kind: Option<&'a str>,
    pub(crate) limit: usize,
    pub(crate) offset: usize,
    pub(crate) repo_ids: &'a [String],
    /// `None` keeps the stored tag.
    pub(crate) seen_with: Option<HfSeenWith>,
    pub(crate) etag: Option<&'a str>,
    pub(crate) source_url: Option<&'a str>,
}

/// Bytes each part of the store holds against the size bound.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StoreUsage {
    pub(crate) search: u64,
    pub(crate) tree: u64,
    pub(crate) detail: u64,
}

impl StoreUsage {
    pub(crate) fn total(self) -> u64 {
        self.search
            .saturating_add(self.tree)
            .saturating_add(self.detail)
    }
}

fn repo_details_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RepoDetailsRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
        row.get(8)?,
        row.get(9)?,
        row.get(10)?,
        row.get(11)?,
        row.get(12)?,
    ))
}

fn repo_details_from_row(row: RepoDetailsRow) -> CachedRepoDetails {
    let formats: Vec<String> = serde_json::from_str(&row.5).unwrap_or_default();
    let quants: Vec<String> = serde_json::from_str(&row.6).unwrap_or_default();
    let download_options: Vec<DownloadOption> = row
        .7
        .as_ref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();
    let cached_at = chrono::DateTime::parse_from_rfc3339(&row.11)
        .map(|dt| dt.with_timezone(&chrono::Utc))
        .unwrap_or_else(|_| chrono::Utc::now());
    CachedRepoDetails {
        repo_id: row.0,
        last_modified: row.1,
        name: row.2,
        developer: row.3,
        kind: row.4,
        formats,
        quants,
        download_options,
        url: row.8,
        downloads: row.9.map(|d| d as u64),
        total_size_bytes: row.10.map(|s| s as u64),
        cached_at,
        seen_with: row.12.as_deref().and_then(HfSeenWith::parse),
    }
}

/// Cache statistics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheStats {
    /// Number of cached searches.
    pub search_count: usize,
    /// Number of cached repositories.
    pub repo_count: usize,
    /// Bytes this store holds against the size bound (search and
    /// repository rows).
    pub total_size_bytes: u64,
    /// The size bound over every HF cache store together, in bytes.
    pub max_size_bytes: u64,
}

/// A record, as the size bound names it for eviction. `at` is its stored
/// observation time: a record rewritten since it was measured is a newer
/// observation and is not evicted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StoreKey {
    Search {
        query: String,
        kind: Option<String>,
        limit: i64,
        offset: i64,
        at: String,
    },
    Repo {
        repo_id: String,
        at: String,
    },
    Tree {
        repo_id: String,
        revision: String,
        at: String,
    },
    Detail {
        key: String,
        at: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn create_test_cache() -> (TempDir, HfSearchCache) {
        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir.path().join("test_cache.sqlite");
        let cache = HfSearchCache::new(&db_path).unwrap();
        (temp_dir, cache)
    }

    fn create_test_model(repo_id: &str) -> HuggingFaceModel {
        HuggingFaceModel {
            repo_id: repo_id.to_string(),
            name: "Test Model".to_string(),
            developer: "TestDev".to_string(),
            kind: "text-generation".to_string(),
            formats: vec!["gguf".to_string()],
            quants: vec!["Q4_K_M".to_string()],
            download_options: vec![DownloadOption {
                quant: "Q4_K_M".to_string(),
                size_bytes: Some(4_000_000_000),
                file_group: None,
                companion_size_bytes: None,
                library_model_ids: None,
            }],
            url: format!("https://huggingface.co/{}", repo_id),
            release_date: Some("2024-01-15T10:00:00Z".to_string()),
            model_card: None,
            license: None,
            downloads: Some(1000),
            total_size_bytes: Some(4_000_000_000),
            quant_sizes: None,
            compatible_engines: vec![],
            runtime_providers: Vec::new(),
            serving_task: None,
            observed_at: None,
            cached: false,
            seen_with: None,
        }
    }

    #[test]
    fn duplicate_rows_from_earlier_builds_reduce_to_the_newest_on_open() {
        let (dir, cache) = create_test_cache();
        let db = dir.path().join("test_cache.sqlite");
        {
            let conn = cache.conn.lock().unwrap();
            for (at, ids, tag) in [
                ("2026-01-01T00:00:00+00:00", "[\"acme/old\"]", Some("token")),
                ("2026-03-01T00:00:00+00:00", "[\"acme/new\"]", None),
                ("2026-02-01T00:00:00+00:00", "[\"acme/mid\"]", None),
            ] {
                conn.execute(
                    "INSERT INTO search_cache (query_normalized, kind, result_limit, \
                     result_offset, result_repo_ids, searched_at, seen_with) \
                     VALUES ('q', NULL, 10, 0, ?1, ?2, ?3)",
                    params![ids, at, tag],
                )
                .unwrap();
            }
            conn.execute(
                "INSERT INTO search_cache (query_normalized, kind, result_limit, \
                 result_offset, result_repo_ids, searched_at) \
                 VALUES ('q', 'llm', 10, 0, '[]', '2026-01-01T00:00:00+00:00')",
                [],
            )
            .unwrap();
        }
        drop(cache);
        let cache = HfSearchCache::new(&db).unwrap();
        let rows: Vec<(Option<String>, String, Option<String>)> = cache
            .conn
            .lock()
            .unwrap()
            .prepare("SELECT kind, result_repo_ids, seen_with FROM search_cache ORDER BY kind")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert_eq!(
            rows,
            [
                (
                    None,
                    "[\"acme/new\"]".to_string(),
                    Some("token".to_string())
                ),
                (Some("llm".to_string()), "[]".to_string(), None),
            ]
        );
    }

    #[test]
    fn rewriting_a_search_with_no_kind_replaces_its_row() {
        let (_dir, cache) = create_test_cache();
        cache
            .cache_search_results("q", None, 10, 0, &["acme/old".to_string()])
            .unwrap();
        cache
            .cache_search_results("q", None, 10, 0, &["acme/new".to_string()])
            .unwrap();
        let rows: i64 = cache
            .conn
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM search_cache", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 1);
        // Without its repository rows the search is a miss.
        assert!(cache
            .get_search_results("q", None, 10, 0)
            .unwrap()
            .is_none());
        cache
            .cache_repo_details(&create_test_model("acme/new"))
            .unwrap();
        let hit = cache.get_search_results("q", None, 10, 0).unwrap().unwrap();
        assert_eq!(hit[0].repo_id, "acme/new");
    }

    #[test]
    fn test_cache_creation() {
        let (_temp, cache) = create_test_cache();
        let config = cache.get_config().unwrap();
        assert_eq!(config.max_size_bytes, DEFAULT_MAX_SIZE_BYTES);
    }

    #[test]
    fn test_query_normalization() {
        assert_eq!(
            HfSearchCache::normalize_query("  Llama GGUF  "),
            "llama gguf"
        );
        assert_eq!(HfSearchCache::normalize_query("TEST"), "test");
    }

    #[test]
    fn test_cache_repo_details() {
        let (_temp, cache) = create_test_cache();
        let model = create_test_model("test/model");

        cache.cache_repo_details(&model).unwrap();

        let cached = cache.get_repo_details("test/model").unwrap();
        assert!(cached.is_some());
        let cached = cached.unwrap();
        assert_eq!(cached.name, "Test Model");
        assert_eq!(cached.download_options.len(), 1);
    }

    #[test]
    fn test_cache_search_results() {
        let (_temp, cache) = create_test_cache();

        // Cache some models first
        cache
            .cache_repo_details(&create_test_model("test/model1"))
            .unwrap();
        cache
            .cache_repo_details(&create_test_model("test/model2"))
            .unwrap();

        // Cache search results
        let repo_ids = vec!["test/model1".to_string(), "test/model2".to_string()];
        cache
            .cache_search_results("test query", None, 25, 0, &repo_ids)
            .unwrap();

        // Retrieve
        let results = cache.get_search_results("test query", None, 25, 0).unwrap();
        assert!(results.is_some());
        let results = results.unwrap();
        assert_eq!(results.len(), 2);

        // Cached results say so and carry the original search time.
        let searched_at: String = cache
            .conn
            .lock()
            .unwrap()
            .query_row("SELECT searched_at FROM search_cache", [], |row| row.get(0))
            .unwrap();
        let searched_at = chrono::DateTime::parse_from_rfc3339(&searched_at).unwrap();
        for model in &results {
            assert!(model.cached);
            let observed_at =
                chrono::DateTime::parse_from_rfc3339(model.observed_at.as_deref().unwrap())
                    .unwrap();
            assert_eq!(observed_at, searched_at);
        }
        let wire = serde_json::to_value(&results[0]).unwrap();
        assert_eq!(wire["cached"], true);
        assert!(wire["observedAt"].is_string());
    }

    #[test]
    fn test_needs_refresh() {
        let (_temp, cache) = create_test_cache();
        let model = create_test_model("test/model");
        cache.cache_repo_details(&model).unwrap();

        // Same lastModified should not need refresh
        let needs = cache
            .needs_refresh("test/model", Some("2024-01-15T10:00:00Z"))
            .unwrap();
        assert!(!needs);

        // Non-existent model needs refresh
        let needs = cache.needs_refresh("nonexistent", None).unwrap();
        assert!(needs);
    }

    #[test]
    fn test_config_update() {
        let (_temp, cache) = create_test_cache();

        let mut config = cache.get_config().unwrap();
        config.max_size_bytes = 1_000_000_000; // 1GB
        cache.set_config(&config).unwrap();

        let updated = cache.get_config().unwrap();
        assert_eq!(updated.max_size_bytes, 1_000_000_000);
    }
}
