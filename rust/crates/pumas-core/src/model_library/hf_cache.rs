//! HuggingFace search cache using SQLite.
//!
//! Provides intelligent caching for HuggingFace model searches:
//! - Search results are reused until they are evicted; nothing expires by age
//! - Model detail caching with lastModified-based invalidation
//! - One size bound shared with the other HF cache stores, evicting the
//!   records observed longest ago first (`hf::cache_bound`)
//! - Graceful degradation when database unavailable
//!
//! See CACHING.md for detailed documentation.

use crate::error::{PumasError, Result};
use crate::model_library::hf::cache_bound::{oldest_first, BoundRecord};
use crate::model_library::types::HfSeenWith;
use crate::models::{DownloadOption, HuggingFaceModel};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::{Arc, Mutex};
use tracing::debug;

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
     + COALESCE(length(CAST(seen_with AS BLOB)), 0) + 16 + 41)";

/// A repository row's bytes against the size bound, as for searches: its
/// stored values, plus `repo_id`, `last_accessed` and `last_modified` again
/// in their indexes, plus a row id in each index, plus each b-tree entry's
/// bookkeeping as for searches (24 for the table, 11 per index).
const REPO_ROW_BYTES: &str = "(2 * length(CAST(repo_id AS BLOB)) \
     + 2 * COALESCE(length(CAST(last_modified AS BLOB)), 0) \
     + length(CAST(name AS BLOB)) + length(CAST(developer AS BLOB)) \
     + length(CAST(kind AS BLOB)) + length(CAST(formats AS BLOB)) \
     + length(CAST(quants AS BLOB)) + COALESCE(length(CAST(download_options AS BLOB)), 0) \
     + length(CAST(url AS BLOB)) + length(CAST(cached_at AS BLOB)) \
     + 2 * length(CAST(last_accessed AS BLOB)) + COALESCE(length(CAST(seen_with AS BLOB)), 0) \
     + 3 * 8 + 3 * 8 + 24 + 3 * 11)";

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
    /// Bytes this handle's writes grew the rows by (`SEARCH_ROW_BYTES`,
    /// `REPO_ROW_BYTES`), each write's new size less the old size of the
    /// rows it replaced, floored at 0. The size bound checks a write against
    /// this instead of reading every row.
    grown: std::sync::atomic::AtomicU64,
    /// Distinct per handle in this process, so a size-bound estimate made
    /// from one handle's `grown` is not applied to another's.
    handle_id: u64,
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
            handle_id: {
                static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            },
            #[cfg(test)]
            row_scans: std::sync::atomic::AtomicUsize::new(0),
        };

        cache.init_schema()?;
        cache.add_seen_with_columns()?;
        cache.init_config()?;
        cache.migrate_size_bound()?;
        cache.dedupe_search_rows()?;
        cache.invalidate_stale_extraction_cache()?;

        Ok(cache)
    }

    /// Initialize database schema.
    fn init_schema(&self) -> Result<()> {
        let conn = self.conn.lock().map_err(|e| PumasError::Database {
            message: format!("Failed to lock database: {}", e),
            source: None,
        })?;

        conn.execute_batch(
            r#"
            -- Search results cache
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

            -- Repository details cache
            CREATE TABLE IF NOT EXISTS repo_details (
                repo_id TEXT PRIMARY KEY,
                last_modified TEXT,
                name TEXT NOT NULL,
                developer TEXT NOT NULL,
                kind TEXT NOT NULL,
                formats TEXT NOT NULL,
                quants TEXT NOT NULL,
                download_options TEXT,
                url TEXT NOT NULL,
                downloads INTEGER,
                total_size_bytes INTEGER,
                cached_at TEXT NOT NULL,
                last_accessed TEXT NOT NULL,
                data_size_bytes INTEGER NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_repo_last_accessed
                ON repo_details(last_accessed);
            CREATE INDEX IF NOT EXISTS idx_repo_last_modified
                ON repo_details(last_modified);

            -- Configuration table
            CREATE TABLE IF NOT EXISTS cache_config (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            "#,
        )
        .map_err(|e| PumasError::Database {
            message: format!("Failed to initialize schema: {}", e),
            source: Some(e),
        })?;

        Ok(())
    }

    /// Add the nullable `seen_with` tag to both tables of an older database.
    /// Additive: existing rows keep `NULL` (not recorded), and older builds,
    /// which name their columns, keep working against the same file.
    fn add_seen_with_columns(&self) -> Result<()> {
        let conn = self.conn.lock().map_err(|e| PumasError::Database {
            message: format!("Failed to lock database: {}", e),
            source: None,
        })?;
        for table in ["search_cache", "repo_details"] {
            let has_column = conn
                .prepare(&format!(
                    "SELECT 1 FROM pragma_table_info('{table}') WHERE name = 'seen_with'"
                ))
                .and_then(|mut statement| statement.exists([]))
                .map_err(|e| PumasError::Database {
                    message: format!("Failed to inspect HF cache table {table}: {}", e),
                    source: Some(e),
                })?;
            if !has_column {
                match conn.execute(
                    &format!("ALTER TABLE {table} ADD COLUMN seen_with TEXT"),
                    [],
                ) {
                    Ok(_) => {}
                    // Another process opening the same older database added
                    // it between the check and the ALTER.
                    Err(e) if e.to_string().contains("duplicate column name") => {}
                    Err(e) => {
                        return Err(PumasError::Database {
                            message: format!(
                                "Failed to add seen_with to HF cache table {table}: {}",
                                e
                            ),
                            source: Some(e),
                        })
                    }
                }
            }
        }
        Ok(())
    }

    fn invalidate_stale_extraction_cache(&self) -> Result<()> {
        let conn = self.conn.lock().map_err(|e| PumasError::Database {
            message: format!("Failed to lock database: {}", e),
            source: None,
        })?;

        let current: Option<String> = conn
            .query_row(
                "SELECT value FROM cache_config WHERE key = ?1",
                params!["download_option_extraction_version"],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| PumasError::Database {
                message: format!("Failed to read HF cache extraction version: {}", e),
                source: Some(e),
            })?;

        if current.as_deref() != Some(&DOWNLOAD_OPTION_EXTRACTION_VERSION.to_string()) {
            conn.execute("DELETE FROM search_cache", [])
                .map_err(|e| PumasError::Database {
                    message: format!("Failed to clear stale HF search cache: {}", e),
                    source: Some(e),
                })?;
            conn.execute("DELETE FROM repo_details", [])
                .map_err(|e| PumasError::Database {
                    message: format!("Failed to clear stale HF repo details cache: {}", e),
                    source: Some(e),
                })?;
            conn.execute(
                "INSERT OR REPLACE INTO cache_config (key, value) VALUES (?1, ?2)",
                params![
                    "download_option_extraction_version",
                    DOWNLOAD_OPTION_EXTRACTION_VERSION.to_string()
                ],
            )
            .map_err(|e| PumasError::Database {
                message: format!("Failed to update HF cache extraction version: {}", e),
                source: Some(e),
            })?;
        }

        Ok(())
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
        let query_normalized = Self::normalize_query(query);

        let conn = self.conn.lock().map_err(|e| PumasError::Database {
            message: format!("Failed to lock database: {}", e),
            source: None,
        })?;

        // Check search cache
        let cached: Option<(String, String)> = conn
            .query_row(
                r#"
                SELECT result_repo_ids, searched_at
                FROM search_cache
                WHERE query_normalized = ?1
                  AND kind IS ?2
                  AND result_limit = ?3
                  AND result_offset = ?4
                ORDER BY searched_at DESC
                LIMIT 1
                "#,
                params![query_normalized, kind, limit as i64, offset as i64],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|e| PumasError::Database {
                message: format!("Failed to query search cache: {}", e),
                source: Some(e),
            })?;

        let (repo_ids_json, searched_at_str) = match cached {
            Some(c) => c,
            None => return Ok(None),
        };

        let searched_at = chrono::DateTime::parse_from_rfc3339(&searched_at_str)
            .map(|dt| dt.with_timezone(&chrono::Utc))
            .map_err(|_e| PumasError::Database {
                message: "Invalid searched_at timestamp".to_string(),
                source: None,
            })?;

        // Parse repo IDs
        let repo_ids: Vec<String> =
            serde_json::from_str(&repo_ids_json).map_err(|e| PumasError::Database {
                message: format!("Failed to parse repo IDs: {}", e),
                source: None,
            })?;

        // Get details for each repo
        let mut models = Vec::with_capacity(repo_ids.len());
        let now = chrono::Utc::now().to_rfc3339();

        for repo_id in &repo_ids {
            let Some(details) = self.get_repo_details_internal(&conn, repo_id, &now)? else {
                // Evicted since the search ran: ask Hugging Face again rather
                // than answer with part of the result.
                debug!(
                    "Search cache for '{}' lost repository '{}' to eviction",
                    query_normalized, repo_id
                );
                return Ok(None);
            };
            // A cached search result was observed when the search ran.
            models.push(HuggingFaceModel {
                observed_at: Some(searched_at.to_rfc3339()),
                cached: true,
                ..details.into()
            });
        }

        debug!(
            "Cache hit for search '{}': {} models",
            query_normalized,
            models.len()
        );

        Ok(Some(models))
    }

    /// Internal helper to get repo details without locking.
    fn get_repo_details_internal(
        &self,
        conn: &Connection,
        repo_id: &str,
        now: &str,
    ) -> Result<Option<CachedRepoDetails>> {
        let row: Option<RepoDetailsRow> = conn
            .query_row(
                r#"
                SELECT repo_id, last_modified, name, developer, kind,
                       formats, quants, download_options, url,
                       downloads, total_size_bytes, cached_at, seen_with
                FROM repo_details
                WHERE repo_id = ?1
                "#,
                params![repo_id],
                repo_details_row,
            )
            .optional()
            .map_err(|e| PumasError::Database {
                message: format!("Failed to query repo details: {}", e),
                source: Some(e),
            })?;

        let row = match row {
            Some(r) => r,
            None => return Ok(None),
        };

        // Update last_accessed. Timestamps vary in length, and the column is
        // counted twice (row and index), so record any growth.
        let previous: Option<i64> = conn
            .query_row(
                "SELECT length(CAST(last_accessed AS BLOB)) FROM repo_details WHERE repo_id = ?1",
                params![repo_id],
                |row| row.get(0),
            )
            .ok();
        if conn
            .execute(
                "UPDATE repo_details SET last_accessed = ?1 WHERE repo_id = ?2",
                params![now, repo_id],
            )
            .is_ok()
        {
            let now_len = i64::try_from(now.len()).unwrap_or(i64::MAX);
            self.record_growth(2 * (now_len - previous.unwrap_or(0)));
        }

        Ok(Some(repo_details_from_row(row)))
    }

    /// Every cached repository record without its download options, for
    /// offline browsing.
    ///
    /// Read-only: unlike a search hit, this does not touch `last_accessed`,
    /// so browsing the offline view does not reorder eviction. Download
    /// options are not read (they come back empty): the offline view never
    /// shows them, and they are most of each row.
    pub fn list_repo_summaries(&self) -> Result<Vec<CachedRepoDetails>> {
        let conn = self.conn.lock().map_err(|e| PumasError::Database {
            message: format!("Failed to lock database: {}", e),
            source: None,
        })?;
        let mut statement = conn
            .prepare(
                r#"
                SELECT repo_id, last_modified, name, developer, kind,
                       formats, quants, NULL AS download_options, url,
                       downloads, total_size_bytes, cached_at, seen_with
                FROM repo_details
                ORDER BY repo_id
                "#,
            )
            .map_err(|e| PumasError::Database {
                message: format!("Failed to prepare repo details listing: {}", e),
                source: Some(e),
            })?;
        let rows = statement
            .query_map([], repo_details_row)
            .map_err(|e| PumasError::Database {
                message: format!("Failed to list repo details: {}", e),
                source: Some(e),
            })?;
        rows.map(|row| {
            row.map(repo_details_from_row)
                .map_err(|e| PumasError::Database {
                    message: format!("Failed to read repo details row: {}", e),
                    source: Some(e),
                })
        })
        .collect()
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
        let conn = self.conn.lock().map_err(|e| PumasError::Database {
            message: format!("Failed to lock database: {}", e),
            source: None,
        })?;

        let now = chrono::Utc::now().to_rfc3339();
        self.get_repo_details_internal(&conn, repo_id, &now)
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
        let query_normalized = Self::normalize_query(query);
        let repo_ids_json = serde_json::to_string(repo_ids).map_err(|e| PumasError::Json {
            message: format!("Failed to serialize repo IDs: {}", e),
            source: None,
        })?;
        let now = chrono::Utc::now().to_rfc3339();

        let mut conn = self.conn.lock().map_err(|e| PumasError::Database {
            message: format!("Failed to lock database: {}", e),
            source: None,
        })?;
        let database_error = |e: rusqlite::Error| PumasError::Database {
            message: format!("Failed to cache search results: {}", e),
            source: Some(e),
        };

        // The key's `kind` is nullable and SQLite keeps NULLs distinct in a
        // primary key, so `INSERT OR REPLACE` alone would add a second row
        // for a search with no kind. Replace every row for the key instead,
        // keeping the newest row's tag when this write has none.
        // Immediate: the write lock is taken up front, waiting out the busy
        // timeout, rather than upgraded after the first read (which SQLite
        // refuses at once when another connection is writing).
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(database_error)?;
        let key_bytes = |tx: &rusqlite::Transaction<'_>| {
            tx.query_row(
                &format!(
                    "SELECT COALESCE(SUM({SEARCH_ROW_BYTES}), 0) FROM search_cache \
                     WHERE query_normalized = ?1 AND kind IS ?2 \
                     AND result_limit = ?3 AND result_offset = ?4"
                ),
                params![query_normalized, kind, limit as i64, offset as i64],
                |row| row.get::<_, i64>(0),
            )
        };
        let replaced = key_bytes(&tx).map_err(database_error)?;
        let kept_tag: Option<String> = tx
            .query_row(
                "SELECT seen_with FROM search_cache WHERE query_normalized = ?1 AND kind IS ?2 \
                 AND result_limit = ?3 AND result_offset = ?4 ORDER BY searched_at DESC LIMIT 1",
                params![query_normalized, kind, limit as i64, offset as i64],
                |row| row.get(0),
            )
            .optional()
            .map_err(database_error)?
            .flatten();
        tx.execute(
            "DELETE FROM search_cache WHERE query_normalized = ?1 AND kind IS ?2 \
             AND result_limit = ?3 AND result_offset = ?4",
            params![query_normalized, kind, limit as i64, offset as i64],
        )
        .map_err(database_error)?;
        tx.execute(
            r#"
            INSERT INTO search_cache
            (query_normalized, kind, result_limit, result_offset, result_repo_ids, searched_at,
             seen_with)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
            "#,
            params![
                query_normalized,
                kind,
                limit as i64,
                offset as i64,
                repo_ids_json,
                now,
                seen_with.map(HfSeenWith::as_str).or(kept_tag.as_deref())
            ],
        )
        .map_err(database_error)?;
        let written = key_bytes(&tx).map_err(database_error)?;
        tx.commit().map_err(database_error)?;
        self.record_growth(written - replaced);

        debug!(
            "Cached search '{}' with {} results",
            query_normalized,
            repo_ids.len()
        );

        Ok(())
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
        self.write_repo_details(model, download_options, seen_with, false)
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
        self.write_repo_details(model, &model.download_options, seen_with, true)
    }

    fn write_repo_details(
        &self,
        model: &HuggingFaceModel,
        download_options: &[DownloadOption],
        seen_with: Option<HfSeenWith>,
        keep_cached_at: bool,
    ) -> Result<()> {
        let formats_json = serde_json::to_string(&model.formats).unwrap_or_else(|_| "[]".into());
        let quants_json = serde_json::to_string(&model.quants).unwrap_or_else(|_| "[]".into());
        let download_options_json =
            serde_json::to_string(download_options).unwrap_or_else(|_| "[]".into());

        let now = chrono::Utc::now().to_rfc3339();

        // Estimate data size for LRU tracking
        let data_size = formats_json.len()
            + quants_json.len()
            + download_options_json.len()
            + model.repo_id.len()
            + model.name.len()
            + model.developer.len()
            + model.kind.len()
            + model.url.len()
            + 200; // Base overhead

        let mut conn = self.conn.lock().map_err(|e| PumasError::Database {
            message: format!("Failed to lock database: {}", e),
            source: None,
        })?;
        // One transaction: the sizes before and after are this write's, and
        // a failure records no growth for a write that did not happen.
        // Immediate, as for searches: take the write lock up front.
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| PumasError::Database {
                message: format!("Failed to cache repo details: {}", e),
                source: Some(e),
            })?;
        let row_bytes = |tx: &rusqlite::Transaction<'_>| {
            tx.query_row(
                &format!(
                    "SELECT COALESCE(SUM({REPO_ROW_BYTES}), 0) FROM repo_details \
                     WHERE repo_id = ?1"
                ),
                params![model.repo_id],
                |row| row.get::<_, i64>(0),
            )
            .map_err(|e| PumasError::Database {
                message: format!("Failed to size cached repo details: {}", e),
                source: Some(e),
            })
        };
        let replaced = row_bytes(&tx)?;

        tx.execute(
            r#"
            INSERT OR REPLACE INTO repo_details
            (repo_id, last_modified, name, developer, kind, formats, quants,
             download_options, url, downloads, total_size_bytes,
             cached_at, last_accessed, data_size_bytes, seen_with)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11,
                    CASE WHEN ?16 THEN COALESCE(
                        (SELECT cached_at FROM repo_details WHERE repo_id = ?1), ?12)
                    ELSE ?12 END,
                    ?13, ?14,
                    COALESCE(?15, (SELECT seen_with FROM repo_details WHERE repo_id = ?1)))
            "#,
            params![
                model.repo_id,
                model.release_date,
                model.name,
                model.developer,
                model.kind,
                formats_json,
                quants_json,
                download_options_json,
                model.url,
                model.downloads.map(|d| d as i64),
                model.total_size_bytes.map(|s| s as i64),
                now,
                now,
                data_size as i64,
                seen_with.map(HfSeenWith::as_str),
                keep_cached_at
            ],
        )
        .map_err(|e| PumasError::Database {
            message: format!("Failed to cache repo details: {}", e),
            source: Some(e),
        })?;

        let written = row_bytes(&tx)?;
        tx.commit().map_err(|e| PumasError::Database {
            message: format!("Failed to cache repo details: {}", e),
            source: Some(e),
        })?;
        self.record_growth(written - replaced);
        debug!("Cached repo details for '{}'", model.repo_id);

        // The caller enforces the size bound once per batch of writes, over
        // every HF cache store (`HuggingFaceClient::enforce_cache_bound`).
        Ok(())
    }

    /// Evict this store's records observed longest ago until it alone fits
    /// `max_size_bytes`. A `HuggingFaceClient` enforces the bound over all
    /// its cache stores instead; this serves a search cache used on its own.
    pub fn check_and_evict(&self) -> Result<usize> {
        let max_size_bytes = self.get_config()?.max_size_bytes;
        let victims = oldest_first(self.bound_records()?, max_size_bytes, |_| true);
        let keys: Vec<_> = victims.into_iter().map(|record| record.key).collect();
        self.remove_bound_records(&keys)
    }

    /// Every row as a record against the size bound, sized by its stored
    /// bytes and the copies its table's indexes keep (`SEARCH_ROW_BYTES`,
    /// `REPO_ROW_BYTES`). A row whose time cannot be read counts as the
    /// oldest.
    pub(crate) fn bound_records(&self) -> Result<Vec<BoundRecord<SearchCacheKey>>> {
        self.count_row_scan();
        let conn = self.conn.lock().map_err(|e| PumasError::Database {
            message: format!("Failed to lock database: {}", e),
            source: None,
        })?;
        let observed = |value: String| {
            chrono::DateTime::parse_from_rfc3339(&value)
                .map(|time| time.with_timezone(&chrono::Utc))
                .unwrap_or(chrono::DateTime::UNIX_EPOCH)
        };
        let database_error = |e: rusqlite::Error| PumasError::Database {
            message: format!("Failed to list HF cache rows for the size bound: {}", e),
            source: Some(e),
        };
        let mut records = Vec::new();
        let mut statement = conn
            .prepare(&format!(
                "SELECT query_normalized, kind, result_limit, result_offset, searched_at, \
                 {SEARCH_ROW_BYTES} FROM search_cache"
            ))
            .map_err(database_error)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    SearchCacheKey::Search {
                        query: row.get(0)?,
                        kind: row.get(1)?,
                        limit: row.get(2)?,
                        offset: row.get(3)?,
                        at: String::new(),
                    },
                    row.get::<_, String>(4)?,
                    row.get::<_, i64>(5)?,
                ))
            })
            .map_err(database_error)?;
        for row in rows {
            let (mut key, stored_at, bytes) = row.map_err(database_error)?;
            if let SearchCacheKey::Search { at, .. } = &mut key {
                at.clone_from(&stored_at);
            }
            records.push(BoundRecord {
                observed: observed(stored_at),
                bytes: u64::try_from(bytes).unwrap_or(0),
                key,
            });
        }
        drop(statement);
        let mut statement = conn
            .prepare(&format!(
                "SELECT repo_id, cached_at, {REPO_ROW_BYTES} FROM repo_details"
            ))
            .map_err(database_error)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .map_err(database_error)?;
        for row in rows {
            let (repo_id, at, bytes) = row.map_err(database_error)?;
            records.push(BoundRecord {
                observed: observed(at.clone()),
                bytes: u64::try_from(bytes).unwrap_or(0),
                key: SearchCacheKey::Repo { repo_id, at },
            });
        }
        Ok(records)
    }

    /// The bytes the search store counts against the size bound: every
    /// row's estimate (as `bound_records` gives it) plus the schema pages.
    /// Reads every row, so it runs when the stores are measured, not per
    /// write.
    pub(crate) fn store_bytes(&self) -> Result<u64> {
        self.count_row_scan();
        let conn = self.conn.lock().map_err(|e| PumasError::Database {
            message: format!("Failed to lock database: {}", e),
            source: None,
        })?;
        let rows: i64 = conn
            .query_row(
                &format!(
                    "SELECT (SELECT COALESCE(SUM({SEARCH_ROW_BYTES}), 0) FROM search_cache) \
                          + (SELECT COALESCE(SUM({REPO_ROW_BYTES}), 0) FROM repo_details)"
                ),
                [],
                |row| row.get(0),
            )
            .map_err(|e| PumasError::Database {
                message: format!("Failed to measure the HF search cache: {}", e),
                source: Some(e),
            })?;
        Ok(u64::try_from(rows)
            .unwrap_or(0)
            .saturating_add(Self::schema_bytes_of(&conn)?))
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

    /// This handle's id among the handles opened in this process.
    pub(crate) fn handle_id(&self) -> u64 {
        self.handle_id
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

    /// The pages every SQLite database holds whatever its rows: the header
    /// page and one root page per table and index. Counted against the
    /// bound, never evicted.
    pub(crate) fn schema_bytes(&self) -> Result<u64> {
        let conn = self.conn.lock().map_err(|e| PumasError::Database {
            message: format!("Failed to lock database: {}", e),
            source: None,
        })?;
        Self::schema_bytes_of(&conn)
    }

    fn schema_bytes_of(conn: &Connection) -> Result<u64> {
        let database_error = |e: rusqlite::Error| PumasError::Database {
            message: format!("Failed to read the HF search cache schema: {}", e),
            source: Some(e),
        };
        let trees: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE rootpage > 0",
                [],
                |row| row.get(0),
            )
            .map_err(database_error)?;
        let page_size: i64 = conn
            .query_row("PRAGMA page_size", [], |row| row.get(0))
            .map_err(database_error)?;
        Ok(u64::try_from(trees.saturating_add(1))
            .unwrap_or(0)
            .saturating_mul(u64::try_from(page_size).unwrap_or(0)))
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
    pub(crate) fn remove_bound_records(&self, keys: &[SearchCacheKey]) -> Result<usize> {
        if keys.is_empty() {
            return Ok(0);
        }
        let mut conn = self.conn.lock().map_err(|e| PumasError::Database {
            message: format!("Failed to lock database: {}", e),
            source: None,
        })?;
        let database_error = |e: rusqlite::Error| PumasError::Database {
            message: format!("Failed to evict HF cache rows: {}", e),
            source: Some(e),
        };
        let tx = conn.transaction().map_err(database_error)?;
        let mut removed = 0;
        for key in keys {
            removed += match key {
                SearchCacheKey::Search {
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
                SearchCacheKey::Repo { repo_id, at } => tx.execute(
                    "DELETE FROM repo_details WHERE repo_id = ?1 AND cached_at = ?2",
                    params![repo_id, at],
                ),
            }
            .map_err(database_error)?;
        }
        tx.commit().map_err(database_error)?;
        debug!("Evicted {removed} HF search cache rows");
        Ok(removed)
    }

    /// Get cache statistics.
    pub fn get_stats(&self) -> Result<CacheStats> {
        let conn = self.conn.lock().map_err(|e| PumasError::Database {
            message: format!("Failed to lock database: {}", e),
            source: None,
        })?;

        let search_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM search_cache", [], |row| row.get(0))
            .unwrap_or(0);

        let repo_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM repo_details", [], |row| row.get(0))
            .unwrap_or(0);

        drop(conn);
        let total_size = self
            .bound_records()?
            .iter()
            .fold(0_u64, |total, record| total.saturating_add(record.bytes));
        let config = self.get_config()?;

        Ok(CacheStats {
            search_count: search_count as usize,
            repo_count: repo_count as usize,
            total_size_bytes: total_size,
            max_size_bytes: config.max_size_bytes,
        })
    }

    /// Clear all cached data.
    pub fn clear(&self) -> Result<()> {
        let conn = self.conn.lock().map_err(|e| PumasError::Database {
            message: format!("Failed to lock database: {}", e),
            source: None,
        })?;

        conn.execute("DELETE FROM search_cache", [])
            .map_err(|e| PumasError::Database {
                message: format!("Failed to clear search cache: {}", e),
                source: Some(e),
            })?;

        conn.execute("DELETE FROM repo_details", [])
            .map_err(|e| PumasError::Database {
                message: format!("Failed to clear repo details: {}", e),
                source: Some(e),
            })?;

        debug!("Cleared all cache data");

        Ok(())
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

/// A search-cache row, as the size bound names it for eviction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SearchCacheKey {
    Search {
        query: String,
        kind: Option<String>,
        limit: i64,
        offset: i64,
        /// The row's stored `searched_at`: a row rewritten since it was
        /// measured is a newer observation and is not evicted.
        at: String,
    },
    Repo {
        repo_id: String,
        /// The row's stored `cached_at`, as for searches.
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
