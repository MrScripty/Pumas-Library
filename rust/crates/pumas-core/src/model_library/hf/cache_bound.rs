//! One size bound over the Hugging Face cache stores (owner decision on #376).
//!
//! Three stores stay separate: the search cache (`search.sqlite`, its search
//! and repository rows), the repository tree files (`hf_<repo>_files.json`)
//! and the model-detail records (`hf_<sha256>_metadata_v1.json`). They count
//! against one bound together. Nothing expires by age; a record is reused
//! until it is evicted. When the stores exceed the bound, the records
//! observed longest ago go first, across all three stores, until the rest
//! fit: a rolling window.
//!
//! The bound is saved with the search cache's settings (`cache_config`
//! `max_size_bytes`). Without a search cache the default applies and cannot
//! be changed. Lowering it evicts at once.
//!
//! Measuring lists every file, so a write does not measure: it adds the
//! bytes it grew the files by to a running estimate per cache directory (in
//! this process), the search store is summed by one query, and the stores
//! are measured and evicted only when that total passes the bound, or before
//! any figure is known. A write-triggered eviction frees a further
//! `1 / WRITE_EVICTION_SHARE` of the bound, so writing at the bound measures
//! about once per that share of it rather than on every write.

use super::HuggingFaceClient;
use crate::model_library::hf_cache::{HfSearchCache, SearchCacheKey, HF_CACHE_DEFAULT_MAX_BYTES};
use crate::model_library::types::HfCacheBound;
use crate::{PumasError, Result};
use chrono::{DateTime, Utc};
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// A write-triggered eviction goes this fraction of the bound (one part in
/// this many) below it, so the next writes fit without measuring again.
/// Relative to the user's bound, not a size of its own.
const WRITE_EVICTION_SHARE: u64 = 16;

const UNSETTABLE: &str = "The Hugging Face cache size cannot be changed: the search cache \
                          database, which keeps the setting, is unavailable";

/// One record that counts against the bound.
#[derive(Debug, Clone)]
pub(crate) struct BoundRecord<K> {
    /// When the record was last learned from Hugging Face.
    pub(crate) observed: DateTime<Utc>,
    pub(crate) bytes: u64,
    pub(crate) key: K,
}

/// The records to remove so the rest fit `max_bytes`: observed longest ago
/// first, ties in the given order. `may_remove` is asked only about records
/// up for removal; one it refuses (a detail in a rate-limit cooldown, a file
/// this build cannot read) stays and still counts.
pub(crate) fn oldest_first<K>(
    mut records: Vec<BoundRecord<K>>,
    max_bytes: u64,
    mut may_remove: impl FnMut(&BoundRecord<K>) -> bool,
) -> Vec<BoundRecord<K>> {
    let mut total = records
        .iter()
        .fold(0_u64, |total, record| total.saturating_add(record.bytes));
    // Stable: equal times keep the given order.
    records.sort_by_key(|record| record.observed);
    let mut victims = Vec::new();
    for record in records {
        if total <= max_bytes {
            break;
        }
        if !may_remove(&record) {
            continue;
        }
        total = total.saturating_sub(record.bytes);
        victims.push(record);
    }
    victims
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Store {
    Search,
    RepoTree,
    ModelDetail,
}

#[derive(Debug, Clone)]
enum Key {
    Search(SearchCacheKey),
    /// The search database's header and table and index root pages, which
    /// it holds whatever its rows: counted, never removed.
    SearchOverhead,
    /// A file as measured: removed only if it is still that file.
    File {
        store: Store,
        name: OsString,
        identity: FileIdentity,
    },
}

impl Key {
    fn store(&self) -> Store {
        match self {
            Self::Search(_) | Self::SearchOverhead => Store::Search,
            Self::File { store, .. } => *store,
        }
    }
}

/// What tells a file apart from a later rewrite of it. Every cache write is
/// an atomic rename, so a rewrite is a new inode on Unix; length and
/// modification time also catch it where the inode is not available.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FileIdentity {
    bytes: u64,
    modified: Option<cap_std::time::SystemTime>,
    inode: Option<(u64, u64)>,
}

impl FileIdentity {
    fn of(metadata: &cap_std::fs::Metadata) -> Self {
        #[cfg(unix)]
        let inode = {
            use cap_std::fs::MetadataExt;
            Some((metadata.dev(), metadata.ino()))
        };
        #[cfg(not(unix))]
        let inode = None;
        Self {
            bytes: metadata.len(),
            modified: metadata.modified().ok(),
            inode,
        }
    }
}

fn file_store(name: &str) -> Option<Store> {
    if super::metadata::is_detail_file_name(name) {
        Some(Store::ModelDetail)
    } else if name.starts_with("hf_") && name.ends_with("_files.json") {
        Some(Store::RepoTree)
    } else {
        None
    }
}

/// Tree and detail files in the cache directory, timed by their last write
/// (each write is a fresh observation). Only regular files with these two
/// names count; download records and anything else are left alone.
fn file_records(cache_dir: &Path) -> Result<Vec<BoundRecord<Key>>> {
    let root = match crate::platform::capability_fs::open_directory(cache_dir) {
        Ok(root) => root,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(PumasError::io_with_path(error, cache_dir)),
    };
    let mut records = Vec::new();
    for entry in root
        .entries()
        .map_err(|e| PumasError::io_with_path(e, cache_dir))?
    {
        let entry = entry.map_err(|e| PumasError::io_with_path(e, cache_dir))?;
        let name = entry.file_name();
        let Some(store) = name.to_str().and_then(file_store) else {
            continue;
        };
        let metadata = match root.symlink_metadata(&name) {
            Ok(metadata) => metadata,
            // Replaced or removed since listing.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(PumasError::io_with_path(error, cache_dir)),
        };
        if !metadata.is_file() {
            continue;
        }
        let identity = FileIdentity::of(&metadata);
        let observed = identity
            .modified
            .map(|time| DateTime::<Utc>::from(time.into_std()))
            .unwrap_or(DateTime::UNIX_EPOCH);
        records.push(BoundRecord {
            observed,
            bytes: metadata.len(),
            key: Key::File {
                store,
                name,
                identity,
            },
        });
    }
    Ok(records)
}

#[derive(Default)]
struct Usage {
    search: u64,
    tree: u64,
    detail: u64,
}

impl Usage {
    fn slot(&mut self, store: Store) -> &mut u64 {
        match store {
            Store::Search => &mut self.search,
            Store::RepoTree => &mut self.tree,
            Store::ModelDetail => &mut self.detail,
        }
    }
}

fn max_bytes(search: Option<&HfSearchCache>) -> Result<u64> {
    Ok(match search {
        Some(cache) => cache.get_config()?.max_size_bytes,
        None => HF_CACHE_DEFAULT_MAX_BYTES,
    })
}

/// Per cache directory, in this process: the tree and detail files' size at
/// the last measurement and the bytes written to them since, and the search
/// store's size and its growth counter (`HfSearchCache::grown_bytes`) at
/// that measurement. A write is checked against these without listing or
/// reading anything: each search-store write records how much it grew the
/// rows, so the counter's rise since the measurement never understates this
/// handle's search growth. Writes by other processes are not seen.
#[derive(Debug, Default, Clone, Copy)]
struct Estimate {
    files: u64,
    written_since: u64,
    search: u64,
    search_grown: u64,
    /// The search-cache handle `search_grown` was read from; another handle
    /// (an API rebuilt for the same root) makes the estimate unknown.
    search_handle: Option<u64>,
    /// Bytes over the eviction target held by records the bound may not
    /// remove, at the last eviction. Left out of the check, so writes after
    /// it get the usual room instead of each measuring and evicting again.
    stuck: u64,
    #[cfg(test)]
    measurements: usize,
}

fn usage_estimates() -> &'static Mutex<HashMap<PathBuf, Estimate>> {
    static ESTIMATES: OnceLock<Mutex<HashMap<PathBuf, Estimate>>> = OnceLock::new();
    ESTIMATES.get_or_init(Default::default)
}

fn estimate(cache_dir: &Path) -> Option<Estimate> {
    usage_estimates()
        .lock()
        .ok()
        .and_then(|estimates| estimates.get(cache_dir).copied())
}

fn record_measurement(
    cache_dir: &Path,
    files: u64,
    search: u64,
    search_grown: u64,
    search_handle: Option<u64>,
    stuck: Option<u64>,
) {
    if let Ok(mut estimates) = usage_estimates().lock() {
        let entry = estimates.entry(cache_dir.to_path_buf()).or_default();
        entry.files = files;
        entry.written_since = 0;
        entry.search = search;
        entry.search_grown = search_grown;
        entry.search_handle = search_handle;
        // A plain read keeps the last eviction's figure, capped below.
        if let Some(stuck) = stuck {
            entry.stuck = stuck;
        }
        entry.stuck = entry.stuck.min(files.saturating_add(search));
        #[cfg(test)]
        {
            entry.measurements += 1;
        }
    }
}

fn record_write(cache_dir: &Path, written: u64) {
    if let Ok(mut estimates) = usage_estimates().lock() {
        if let Some(entry) = estimates.get_mut(cache_dir) {
            entry.written_since = entry.written_since.saturating_add(written);
        }
    }
}

struct Applied {
    bound: HfCacheBound,
    rows_removed: usize,
}

/// Remove `name` only if it is still the regular file that was measured: a
/// file rewritten since is a newer observation.
fn remove_if_unchanged(
    dir: &cap_std::fs::Dir,
    name: &OsString,
    identity: &FileIdentity,
) -> std::io::Result<bool> {
    let metadata = match dir.symlink_metadata(name) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if !metadata.is_file() || FileIdentity::of(&metadata) != *identity {
        return Ok(false);
    }
    match dir.remove_file(name) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// When the stores pass `over` bytes, remove the oldest records until the
/// rest fit `to`.
#[derive(Clone, Copy)]
struct Evict {
    over: u64,
    to: u64,
}

/// Measure every store and, with `evict`, remove the oldest records as it
/// says. Returns the bound as it stands afterwards.
fn apply(
    cache_dir: &Path,
    search: Option<&HfSearchCache>,
    evict: Option<Evict>,
) -> Result<Applied> {
    let max_bytes = max_bytes(search)?;
    // Read before the rows, so a write while they are read is counted again
    // at the next check rather than missed.
    let search_grown = search.map_or(0, HfSearchCache::grown_bytes);
    let mut records = Vec::new();
    if let Some(cache) = search {
        let rows = cache.bound_records()?;
        let overhead = cache.schema_bytes()?;
        records.extend(rows.into_iter().map(|record| BoundRecord {
            observed: record.observed,
            bytes: record.bytes,
            key: Key::Search(record.key),
        }));
        if overhead > 0 {
            records.push(BoundRecord {
                observed: DateTime::<Utc>::MAX_UTC,
                bytes: overhead,
                key: Key::SearchOverhead,
            });
        }
    }
    records.extend(file_records(cache_dir)?);
    let mut usage = Usage::default();
    for record in &records {
        let slot = usage.slot(record.key.store());
        *slot = slot.saturating_add(record.bytes);
    }
    let total = records
        .iter()
        .fold(0_u64, |total, record| total.saturating_add(record.bytes));
    let mut root = None;
    // The target of an eviction actually attempted.
    let mut refused_bytes = 0_u64;
    let attempted = evict
        .filter(|evict| total > evict.over)
        .map(|evict| evict.to);
    let victims = match evict {
        Some(Evict { over, to: target }) if total > over => {
            let dir = match crate::platform::capability_fs::open_directory(cache_dir) {
                Ok(dir) => Some(root.insert(dir)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(PumasError::io_with_path(error, cache_dir)),
            };
            // Only records up for removal are read to see whether they may go.
            oldest_first(records, target, |record| {
                let may_remove = match (&record.key, &dir) {
                    (
                        Key::File {
                            store: Store::ModelDetail,
                            name,
                            identity,
                        },
                        Some(dir),
                    ) => name.to_str().is_some_and(|name| {
                        super::metadata::detail_file_evictable(dir, name, identity.bytes)
                    }),
                    (Key::SearchOverhead, _) => false,
                    _ => true,
                };
                if !may_remove {
                    refused_bytes = refused_bytes.saturating_add(record.bytes);
                }
                may_remove
            })
        }
        _ => Vec::new(),
    };
    let mut rows = Vec::new();
    let mut row_bytes = 0_u64;
    let mut files_removed = 0;
    for victim in &victims {
        match &victim.key {
            Key::Search(key) => {
                rows.push(key.clone());
                row_bytes = row_bytes.saturating_add(victim.bytes);
            }
            Key::SearchOverhead => {}
            Key::File { name, identity, .. } => {
                let dir = match &root {
                    Some(dir) => dir,
                    None => root.insert(
                        crate::platform::capability_fs::open_directory(cache_dir)
                            .map_err(|e| PumasError::io_with_path(e, cache_dir))?,
                    ),
                };
                if remove_if_unchanged(dir, name, identity)
                    .map_err(|e| PumasError::io_with_path(e, cache_dir))?
                {
                    files_removed += 1;
                    let slot = usage.slot(victim.key.store());
                    *slot = slot.saturating_sub(victim.bytes);
                }
            }
        }
    }
    let rows_removed = match search {
        Some(cache) => cache.remove_bound_records(&rows)?,
        None => 0,
    };
    if let (Some(cache), true) = (search, rows_removed > 0) {
        // Rows rewritten since they were measured stay: count what is there.
        // The removal already happened, so a failed count falls back to the
        // measured share of the rows removed rather than failing.
        usage.search = match cache.store_bytes() {
            Ok(bytes) => bytes,
            Err(error) => {
                tracing::warn!(%error, "HF search cache not re-measured after eviction");
                let removed =
                    u128::from(row_bytes) * rows_removed as u128 / rows.len().max(1) as u128;
                usage
                    .search
                    .saturating_sub(u64::try_from(removed).unwrap_or(u64::MAX))
            }
        };
    }
    let evicted_records = files_removed + rows_removed;
    if evicted_records > 0 {
        tracing::debug!(
            evicted = evicted_records,
            max_bytes,
            "Evicted the oldest Hugging Face cache records"
        );
    }
    let used_bytes = usage
        .search
        .saturating_add(usage.tree)
        .saturating_add(usage.detail);
    // Records the bound may not remove (detail records in a cooldown,
    // unreadable files, the schema pages) can alone hold more than the
    // write-time eviction target. Their excess over it is left out of the
    // check, so the writes that follow get the usual room. Only the bytes the
    // eviction refused count: a record left because it was rewritten during
    // the eviction stays in the estimate. A plain read keeps the figure.
    let write_target = max_bytes.saturating_sub(max_bytes / WRITE_EVICTION_SHARE);
    let stuck = attempted.map(|_| used_bytes.saturating_sub(write_target).min(refused_bytes));
    record_measurement(
        cache_dir,
        usage.tree.saturating_add(usage.detail),
        usage.search,
        search_grown,
        search.map(HfSearchCache::handle_id),
        stuck,
    );
    Ok(Applied {
        bound: HfCacheBound {
            max_bytes,
            default_max_bytes: HF_CACHE_DEFAULT_MAX_BYTES,
            used_bytes,
            search_cache_bytes: usage.search,
            repo_tree_bytes: usage.tree,
            model_detail_bytes: usage.detail,
            evicted_records,
            max_bytes_settable: search.is_some(),
            max_bytes_unsettable_reason: search.is_none().then(|| UNSETTABLE.to_string()),
            eviction_error: None,
        },
        rows_removed,
    })
}

#[derive(Clone, Copy)]
enum Run {
    Measure,
    /// After a write of about `added` bytes.
    Enforce {
        added: u64,
    },
    Set(u64),
}

impl HuggingFaceClient {
    async fn run_cache_bound(&self, run: Run) -> Result<Option<HfCacheBound>> {
        // Serialized with model-detail writes, which hold the same directory
        // admission, so a detail record is never removed while it is being
        // replaced. Search rows and tree files can be rewritten meanwhile;
        // eviction then leaves the newer row or file in place.
        let guard = self.lock_model_detail_dir().await?;
        let cache_dir = self.cache_dir.clone();
        let search: Option<Arc<HfSearchCache>> = self.search_cache.clone();
        self.store_lifetime
            .spawn_blocking(move || {
                let _admission = guard;
                let search = search.as_deref();
                match run {
                    Run::Measure => apply(&cache_dir, search, None).map(|done| Some(done.bound)),
                    Run::Enforce { added } => {
                        let max_bytes = max_bytes(search)?;
                        let known = estimate(&cache_dir).filter(|known| {
                            known.search_handle == search.map(HfSearchCache::handle_id)
                        });
                        if let Some(known) = known {
                            let search_bytes = known.search.saturating_add(
                                search
                                    .map_or(0, HfSearchCache::grown_bytes)
                                    .saturating_sub(known.search_grown),
                            );
                            if known
                                .files
                                .saturating_add(known.written_since)
                                .saturating_add(added)
                                .saturating_add(search_bytes)
                                .saturating_sub(known.stuck)
                                <= max_bytes
                            {
                                record_write(&cache_dir, added);
                                return Ok(None);
                            }
                        }
                        // Over the bound (or not known): free a share of it
                        // beyond, so the next writes fit without measuring.
                        // When the estimate passed the bound, trim to that
                        // share even if the stores measure a little under
                        // it (the estimate overstates this process's own
                        // writes, never understates them),
                        // so the next writes do not measure again at once.
                        // With no estimate (first write after start), a
                        // cache within the bound is left as it is.
                        let to = max_bytes.saturating_sub(max_bytes / WRITE_EVICTION_SHARE);
                        let evict = Evict {
                            over: if known.is_some() { to } else { max_bytes },
                            to,
                        };
                        apply(&cache_dir, search, Some(evict)).map(|done| Some(done.bound))
                    }
                    Run::Set(max_bytes) => {
                        let Some(cache) = search else {
                            return Err(PumasError::Config {
                                message: UNSETTABLE.into(),
                            });
                        };
                        cache.set_max_size_bytes(max_bytes)?;
                        let evict = Evict {
                            over: max_bytes,
                            to: max_bytes,
                        };
                        match apply(&cache_dir, search, Some(evict)) {
                            Ok(done) => {
                                if done.rows_removed > 0 {
                                    // Return freed pages to the disk.
                                    if let Err(error) = cache.compact() {
                                        tracing::warn!(%error, "HF search cache not compacted");
                                    }
                                }
                                Ok(Some(done.bound))
                            }
                            // Saved, but not yet enforced: say so with the
                            // stores as they stand.
                            Err(error) => {
                                let saved = |detail: &PumasError| {
                                    format!(
                                        "The new size was saved and will be enforced on the next \
                                         write, but older records could not be removed yet: \
                                         {detail}"
                                    )
                                };
                                match apply(&cache_dir, search, None) {
                                    Ok(done) => {
                                        let mut bound = done.bound;
                                        bound.eviction_error = Some(saved(&error));
                                        Ok(Some(bound))
                                    }
                                    Err(_) => Err(PumasError::Other(saved(&error))),
                                }
                            }
                        }
                    }
                }
            })
            .await
            .map_err(|error| {
                PumasError::Other(format!("Failed to join HF cache bound task: {error}"))
            })?
    }

    /// The size bound over the Hugging Face caches and what each store holds
    /// now. Reads only.
    pub async fn cache_bound(&self) -> Result<HfCacheBound> {
        self.run_cache_bound(Run::Measure)
            .await?
            .ok_or_else(|| PumasError::Other("HF cache bound was not measured".into()))
    }

    /// Set the size bound over the Hugging Face caches, in bytes, and evict
    /// the oldest records at once until the stores fit it. Refused for 0 and
    /// when there is no search cache to keep the setting. When the size is
    /// saved but eviction fails, the result carries `eviction_error`.
    pub async fn set_cache_max_bytes(&self, max_bytes: u64) -> Result<HfCacheBound> {
        if max_bytes == 0 {
            return Err(PumasError::Validation {
                field: "max_bytes".into(),
                message: "The Hugging Face cache size must be at least 1 byte".into(),
            });
        }
        self.run_cache_bound(Run::Set(max_bytes))
            .await?
            .ok_or_else(|| PumasError::Other("HF cache bound was not measured".into()))
    }

    /// Keep the stores within the bound after a write that grew the tree or
    /// detail files by `added_bytes` (0 for search-cache writes, whose
    /// growth the search store records itself). A failure is logged, not returned: the write it follows
    /// already succeeded, and the next write enforces the bound again.
    pub(crate) async fn enforce_cache_bound(&self, added_bytes: u64) {
        if let Err(error) = self
            .run_cache_bound(Run::Enforce { added: added_bytes })
            .await
        {
            tracing::warn!(%error, "Hugging Face cache size bound not enforced");
        }
    }

    /// How many times this directory's stores were measured in this process.
    #[cfg(test)]
    pub(crate) fn cache_measurements(&self) -> usize {
        estimate(&self.cache_dir).map_or(0, |known| known.measurements)
    }

    /// Forget this directory's usage estimate, so the next write measures.
    #[cfg(test)]
    pub(crate) fn forget_cache_usage_estimate(&self) {
        if let Ok(mut estimates) = usage_estimates().lock() {
            estimates.remove(&self.cache_dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(seconds: i64, bytes: u64, key: &'static str) -> BoundRecord<&'static str> {
        BoundRecord {
            observed: DateTime::from_timestamp(seconds, 0).unwrap(),
            bytes,
            key,
        }
    }

    #[test]
    fn a_record_the_bound_may_not_remove_still_counts_and_is_skipped() {
        let records = vec![
            record(5, 10, "protected"),
            record(10, 10, "old"),
            record(20, 10, "new"),
        ];
        let mut asked = Vec::new();
        let victims: Vec<_> = oldest_first(records, 20, |record| {
            asked.push(record.key);
            record.key != "protected"
        })
        .into_iter()
        .map(|record| record.key)
        .collect();
        assert_eq!(victims, ["old"]);
        // Only records up for removal are asked about.
        assert_eq!(asked, ["protected", "old"]);
    }

    #[test]
    fn oldest_observed_go_first_until_the_rest_fit() {
        let records = vec![
            record(30, 10, "newest"),
            record(10, 10, "oldest"),
            record(20, 10, "middle"),
            record(20, 10, "middle-later"),
        ];
        let keys = |max| {
            oldest_first(records.clone(), max, |_| true)
                .into_iter()
                .map(|record| record.key)
                .collect::<Vec<_>>()
        };
        assert_eq!(keys(40), Vec::<&str>::new());
        assert_eq!(keys(39), ["oldest"]);
        assert_eq!(keys(20), ["oldest", "middle"]);
        assert_eq!(keys(10), ["oldest", "middle", "middle-later"]);
        assert_eq!(keys(0), ["oldest", "middle", "middle-later", "newest"]);
    }

    const DAY: u64 = 24 * 60 * 60;

    fn age_file(path: &Path, days: u64) {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(days * DAY))
            .unwrap();
    }

    fn write_aged(path: &Path, bytes: usize, days: u64) {
        std::fs::write(path, vec![b'x'; bytes]).unwrap();
        age_file(path, days);
    }

    fn rfc3339_days_ago(days: u64) -> String {
        (Utc::now() - chrono::TimeDelta::seconds((days * DAY) as i64)).to_rfc3339()
    }

    fn model(repo_id: &str) -> crate::models::HuggingFaceModel {
        crate::models::HuggingFaceModel {
            repo_id: repo_id.into(),
            name: repo_id.into(),
            developer: "acme".into(),
            kind: "text-generation".into(),
            formats: vec![],
            quants: vec![],
            download_options: vec![],
            url: String::new(),
            release_date: None,
            model_card: None,
            license: None,
            downloads: None,
            total_size_bytes: None,
            quant_sizes: None,
            compatible_engines: vec![],
            runtime_providers: Vec::new(),
            serving_task: None,
            observed_at: None,
            cached: false,
        }
    }

    struct Stores {
        _root: tempfile::TempDir,
        cache_dir: std::path::PathBuf,
        db: std::path::PathBuf,
        search: Arc<HfSearchCache>,
        client: HuggingFaceClient,
    }

    fn stores() -> Stores {
        let root = tempfile::tempdir().unwrap();
        let cache_dir = root.path().join("hf");
        let db = root.path().join("search.sqlite");
        let search = Arc::new(HfSearchCache::new(&db).unwrap());
        let mut client = HuggingFaceClient::new(&cache_dir).unwrap();
        client.set_search_cache(search.clone());
        Stores {
            _root: root,
            cache_dir,
            db,
            search,
            client,
        }
    }

    fn sql(db: &Path, statement: &str, value: &str) {
        rusqlite::Connection::open(db)
            .unwrap()
            .execute(statement, [value])
            .unwrap();
    }

    #[tokio::test]
    async fn one_bound_spans_all_three_stores_and_evicts_the_oldest_first() {
        let stores = stores();
        // Oldest first: a tree (50 days), a search row (40), a detail record
        // (30), a repository row (20) and a second tree (10). None expires.
        let old_tree = stores.cache_dir.join("hf_acme_old_files.json");
        write_aged(&old_tree, 1000, 50);
        stores
            .search
            .cache_search_results("q", None, 10, 0, &["acme/row".to_string()])
            .unwrap();
        sql(
            &stores.db,
            "UPDATE search_cache SET searched_at = ?1",
            &rfc3339_days_ago(40),
        );
        let detail = super::super::metadata::seed_test_detail_record(&stores.client, "acme/detail");
        age_file(&detail, 30);
        let detail_bytes = std::fs::metadata(&detail).unwrap().len();
        stores
            .search
            .cache_repo_details(&model("acme/row"))
            .unwrap();
        sql(
            &stores.db,
            "UPDATE repo_details SET cached_at = ?1",
            &rfc3339_days_ago(20),
        );
        let new_tree = stores.cache_dir.join("hf_acme_new_files.json");
        write_aged(&new_tree, 1000, 10);
        // Download records and other files are not cache records.
        let other = stores.cache_dir.join("download-record.json");
        std::fs::write(&other, vec![b'x'; 5000]).unwrap();

        let rows = stores.search.bound_records().unwrap();
        let row_bytes = |search_row: bool| {
            rows.iter()
                .find(|record| matches!(record.key, SearchCacheKey::Search { .. }) == search_row)
                .unwrap()
                .bytes
        };
        let (search_row, repo_row) = (row_bytes(true), row_bytes(false));
        // The database's own pages count too and are never evicted.
        let schema = stores.search.schema_bytes().unwrap();

        let before = stores.client.cache_bound().await.unwrap();
        assert_eq!(before.max_bytes, HF_CACHE_DEFAULT_MAX_BYTES);
        assert_eq!(before.repo_tree_bytes, 2000);
        assert_eq!(before.model_detail_bytes, detail_bytes);
        assert_eq!(before.search_cache_bytes, search_row + repo_row + schema);
        assert_eq!(
            before.used_bytes,
            2000 + detail_bytes + search_row + repo_row + schema
        );
        assert_eq!(before.evicted_records, 0);

        // Lowering the bound evicts at once: just enough for the two oldest,
        // a tree file and a search row, to go.
        let after = stores
            .client
            .set_cache_max_bytes(before.used_bytes - 1000 - search_row)
            .await
            .unwrap();
        assert_eq!(after.evicted_records, 2);
        assert!(!old_tree.exists());
        assert_eq!(stores.search.get_stats().unwrap().search_count, 0);
        assert!(detail.exists() && new_tree.exists());
        assert_eq!(stores.search.get_stats().unwrap().repo_count, 1);
        assert_eq!(after.used_bytes, 1000 + detail_bytes + repo_row + schema);
        assert_eq!(
            stores.search.get_config().unwrap().max_size_bytes,
            before.used_bytes - 1000 - search_row
        );

        // Lower again: the detail record and the repository row go next.
        let after = stores
            .client
            .set_cache_max_bytes(1000 + schema)
            .await
            .unwrap();
        assert_eq!(after.evicted_records, 2);
        assert!(!detail.exists());
        assert_eq!(stores.search.get_stats().unwrap().repo_count, 0);
        assert!(new_tree.exists());
        assert_eq!(after.used_bytes, 1000 + schema);
        assert_eq!(std::fs::metadata(&other).unwrap().len(), 5000);
    }

    #[tokio::test]
    async fn records_are_never_expired_by_age_and_writes_enforce_the_bound() {
        let stores = stores();
        // The database's own pages count too and cannot be evicted.
        let base = stores.search.schema_bytes().unwrap();
        // A year-old record of every kind stays while the stores fit.
        let tree = stores.cache_dir.join("hf_acme_year_files.json");
        write_aged(&tree, 5000, 365);
        let detail = super::super::metadata::seed_test_detail_record(&stores.client, "acme/year");
        age_file(&detail, 365);
        stores
            .search
            .cache_search_results("q", None, 10, 0, &["acme/row".to_string()])
            .unwrap();
        stores
            .search
            .cache_repo_details(&model("acme/row"))
            .unwrap();
        sql(
            &stores.db,
            "UPDATE search_cache SET searched_at = ?1",
            &rfc3339_days_ago(365),
        );
        sql(
            &stores.db,
            "UPDATE repo_details SET cached_at = ?1",
            &rfc3339_days_ago(365),
        );
        stores.client.enforce_cache_bound(0).await;
        assert!(tree.exists() && detail.exists());
        let cached = stores
            .search
            .get_search_results("q", None, 10, 0)
            .unwrap()
            .expect("a year-old search is still reused");
        assert_eq!(cached[0].repo_id, "acme/row");
        assert!(!stores.search.needs_refresh("acme/row", None).unwrap());

        // A bound below what is stored is enforced by the next write,
        // oldest first; the newest record stays.
        // Room for the new file and the schema after a write-triggered
        // eviction, which frees a share of the bound beyond it.
        let max = ((1000 + base) * WRITE_EVICTION_SHARE).div_ceil(WRITE_EVICTION_SHARE - 1) + 16;
        stores.search.set_max_size_bytes(max).unwrap();
        let fresh = stores.cache_dir.join("hf_acme_fresh_files.json");
        write_aged(&fresh, 1000, 0);
        stores.client.enforce_cache_bound(1000).await;
        assert!(fresh.exists());
        assert!(!tree.exists() && !detail.exists());
        let bound = stores.client.cache_bound().await.unwrap();
        assert_eq!(bound.repo_tree_bytes + bound.model_detail_bytes, 1000);
        assert!(bound.used_bytes <= bound.max_bytes, "{bound:?}");
        // Its repository row evicted, the search is a miss, not a partial hit.
        assert!(stores
            .search
            .get_search_results("q", None, 10, 0)
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn a_zero_bound_is_refused_with_a_reason_and_changes_nothing() {
        let stores = stores();
        let error = stores.client.set_cache_max_bytes(0).await.unwrap_err();
        assert!(error.to_string().contains("at least 1 byte"), "{error}");
        assert_eq!(
            stores.search.get_config().unwrap().max_size_bytes,
            HF_CACHE_DEFAULT_MAX_BYTES
        );
        let without_search = HuggingFaceClient::new(stores.cache_dir.join("other")).unwrap();
        let error = without_search.set_cache_max_bytes(10).await.unwrap_err();
        assert!(error.to_string().contains("cannot be changed"), "{error}");
        assert!(
            !without_search
                .cache_bound()
                .await
                .unwrap()
                .max_bytes_settable
        );
    }

    #[test]
    fn the_legacy_default_moves_to_the_shared_bound_once_and_a_chosen_bound_stays() {
        let root = tempfile::tempdir().unwrap();
        let db = root.path().join("search.sqlite");
        drop(HfSearchCache::new(&db).unwrap());
        // An install from before the shared bound: the old 4 GiB default
        // saved, no scope marker.
        let legacy = (4_u64 * 1024 * 1024 * 1024).to_string();
        sql(
            &db,
            "UPDATE cache_config SET value = ?1 WHERE key = 'max_size_bytes'",
            &legacy,
        );
        sql(
            &db,
            "DELETE FROM cache_config WHERE key = ?1",
            "max_size_bytes_scope",
        );
        let cache = HfSearchCache::new(&db).unwrap();
        assert_eq!(
            cache.get_config().unwrap().max_size_bytes,
            HF_CACHE_DEFAULT_MAX_BYTES
        );
        // Choosing the old value later is kept: the migration ran once.
        cache.set_max_size_bytes(4 * 1024 * 1024 * 1024).unwrap();
        drop(cache);
        let cache = HfSearchCache::new(&db).unwrap();
        assert_eq!(
            cache.get_config().unwrap().max_size_bytes,
            4 * 1024 * 1024 * 1024
        );
        drop(cache);
        // A value other than the old default is never migrated.
        let root2 = tempfile::tempdir().unwrap();
        let db2 = root2.path().join("search.sqlite");
        drop(HfSearchCache::new(&db2).unwrap());
        sql(
            &db2,
            "UPDATE cache_config SET value = ?1 WHERE key = 'max_size_bytes'",
            "123456",
        );
        sql(
            &db2,
            "DELETE FROM cache_config WHERE key = ?1",
            "max_size_bytes_scope",
        );
        assert_eq!(
            HfSearchCache::new(&db2)
                .unwrap()
                .get_config()
                .unwrap()
                .max_size_bytes,
            123456
        );
    }

    #[tokio::test]
    async fn a_row_or_file_rewritten_after_it_was_measured_is_not_evicted() {
        let stores = stores();
        stores
            .search
            .cache_search_results("q", None, 10, 0, &["acme/row".to_string()])
            .unwrap();
        let measured = stores.search.bound_records().unwrap();
        // The search is repeated before eviction acts on the measurement.
        sql(
            &stores.db,
            "UPDATE search_cache SET searched_at = ?1",
            &Utc::now().to_rfc3339(),
        );
        let keys: Vec<_> = measured.into_iter().map(|record| record.key).collect();
        assert_eq!(stores.search.remove_bound_records(&keys).unwrap(), 0);
        assert_eq!(stores.search.get_stats().unwrap().search_count, 1);

        let tree = stores.cache_dir.join("hf_acme_race_files.json");
        write_aged(&tree, 100, 3);
        let dir = crate::platform::capability_fs::open_directory(&stores.cache_dir).unwrap();
        let name = OsString::from("hf_acme_race_files.json");
        let measured = FileIdentity::of(&dir.symlink_metadata(&name).unwrap());
        // Rewritten with the same size: the time tells it apart.
        write_aged(&tree, 100, 0);
        assert!(!remove_if_unchanged(&dir, &name, &measured).unwrap());
        assert!(tree.exists());
        // Replaced by rename with the same size and time (a coarse clock):
        // a new inode tells it apart.
        let measured = FileIdentity::of(&dir.symlink_metadata(&name).unwrap());
        let replacement = stores.cache_dir.join("replacement.tmp");
        std::fs::write(&replacement, vec![b'y'; 100]).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&replacement)
            .unwrap()
            .set_modified(measured.modified.unwrap().into_std())
            .unwrap();
        std::fs::rename(&replacement, &tree).unwrap();
        #[cfg(unix)]
        assert!(!remove_if_unchanged(&dir, &name, &measured).unwrap());
        let measured = FileIdentity::of(&dir.symlink_metadata(&name).unwrap());
        assert!(remove_if_unchanged(&dir, &name, &measured).unwrap());
        assert!(!tree.exists());
    }

    #[tokio::test]
    async fn writes_within_the_estimate_do_not_measure_and_passing_it_does() {
        let stores = stores();
        let base = stores.search.store_bytes().unwrap();
        stores.search.set_max_size_bytes(base + 100_000).unwrap();
        let first = stores.cache_dir.join("hf_acme_first_files.json");
        write_aged(&first, 50_000, 3);
        stores.client.enforce_cache_bound(50_000).await;
        assert!(first.exists());
        // A file written behind this process's back is not seen while the
        // estimate says the stores fit...
        let second = stores.cache_dir.join("hf_acme_second_files.json");
        write_aged(&second, 200, 2);
        stores.client.enforce_cache_bound(10).await;
        assert!(first.exists() && second.exists());
        assert_eq!(stores.client.cache_measurements(), 1);
        // ...and a write that passes the estimate measures and evicts,
        // oldest first.
        let third = stores.cache_dir.join("hf_acme_third_files.json");
        write_aged(&third, 50_000, 0);
        stores.client.enforce_cache_bound(50_000).await;
        assert_eq!(stores.client.cache_measurements(), 2);
        assert!(!first.exists() && second.exists() && third.exists());
        // So does a write with no estimate known.
        write_aged(&first, 60_000, 4);
        stores.client.forget_cache_usage_estimate();
        stores.client.enforce_cache_bound(0).await;
        assert!(!first.exists() && second.exists() && third.exists());
    }

    #[tokio::test]
    async fn an_unsettable_bound_and_a_saved_but_unenforced_bound_carry_reasons() {
        let stores = stores();
        let without_search = HuggingFaceClient::new(stores.cache_dir.join("other")).unwrap();
        let bound = without_search.cache_bound().await.unwrap();
        assert!(!bound.max_bytes_settable);
        assert!(bound
            .max_bytes_unsettable_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("search cache database")));
        let bound = stores.client.cache_bound().await.unwrap();
        assert!(bound.max_bytes_settable && bound.max_bytes_unsettable_reason.is_none());
        assert!(bound.eviction_error.is_none());
    }

    #[tokio::test]
    async fn small_writes_at_the_bound_measure_once_per_a_share_of_it() {
        let stores = stores();
        let base = stores.search.store_bytes().unwrap();
        let max = base + 36_000;
        stores.search.set_max_size_bytes(max).unwrap();
        // Fill the bound exactly with 90-byte files, oldest first: without
        // the share freed beyond the bound, every later write would measure.
        for index in 0..400 {
            let tree = stores
                .cache_dir
                .join(format!("hf_acme_fill{index}_files.json"));
            write_aged(&tree, 90, 1000 - index);
        }
        stores.client.enforce_cache_bound(0).await;
        assert_eq!(stores.client.cache_measurements(), 1);
        let writes = 200_u64;
        for index in 0..writes {
            let tree = stores
                .cache_dir
                .join(format!("hf_acme_small{index}_files.json"));
            write_aged(&tree, 90, 0);
            stores.client.enforce_cache_bound(90).await;
            assert!(tree.exists());
        }
        let bound = stores.client.cache_bound().await.unwrap();
        assert!(bound.used_bytes <= bound.max_bytes, "{bound:?}");
        // One write-triggered measurement per share of the bound written,
        // not one per write, and the share does not shrink with use.
        let share = max / WRITE_EVICTION_SHARE;
        let expected = usize::try_from((writes * 90).div_ceil(share)).unwrap();
        // And the stores stay near the bound, not drained by the share.
        assert!(bound.used_bytes + 2 * share >= max, "{bound:?}");
        let measured = stores.client.cache_measurements() - 2;
        assert!(
            (1..=expected).contains(&measured),
            "{measured} measurements for {writes} writes (expected at most {expected})"
        );
    }

    #[tokio::test]
    async fn search_store_growth_is_checked_without_reading_its_rows() {
        let stores = stores();
        let search = |index: usize, ids: &[String]| {
            stores
                .search
                .cache_search_results(&format!("query {index}"), None, 50, 0, ids)
                .unwrap();
        };
        let ids: Vec<String> = (0..50)
            .map(|index| format!("acme/repo-{index:04}"))
            .collect();
        let one_row = {
            search(0, &ids);
            stores.search.store_bytes().unwrap() - stores.search.schema_bytes().unwrap()
        };
        // Room for ten such rows besides the schema.
        let max = stores.search.store_bytes().unwrap() + 9 * one_row;
        stores.search.set_max_size_bytes(max).unwrap();
        stores.client.enforce_cache_bound(0).await;
        assert_eq!(stores.client.cache_measurements(), 1);
        let scans = stores.search.row_scans();
        // Writes within the room, new rows and rewrites of the same key
        // alike, read no rows and do not measure.
        for index in 1..=8 {
            search(index, &ids);
            stores.client.enforce_cache_bound(0).await;
        }
        // A rewrite counts only what it added (timestamps vary by a few
        // bytes), not the whole row again.
        let grown = stores.search.grown_bytes();
        search(3, &ids);
        assert!(stores.search.grown_bytes() - grown < 64);
        stores
            .search
            .cache_repo_details(&model("acme/repo-0000"))
            .unwrap();
        let grown = stores.search.grown_bytes();
        stores
            .search
            .cache_repo_details(&model("acme/repo-0000"))
            .unwrap();
        // A repeated search hit touches the row.
        stores.search.get_repo_details("acme/repo-0000").unwrap();
        assert!(stores.search.grown_bytes() - grown < 64);
        stores.client.enforce_cache_bound(0).await;
        assert_eq!(stores.search.row_scans(), scans);
        assert_eq!(stores.client.cache_measurements(), 1);
        // Growth past the bound is seen at the next write: it measures and
        // evicts the oldest rows.
        for index in 9..=12 {
            search(index, &ids);
        }
        stores.client.enforce_cache_bound(0).await;
        assert_eq!(stores.client.cache_measurements(), 2);
        let after = stores.client.cache_bound().await.unwrap();
        assert!(after.used_bytes <= after.max_bytes, "{after:?}");
        assert!(stores
            .search
            .get_search_results("query 0", None, 50, 0)
            .unwrap()
            .is_none());
        // Rows written into the space eviction freed (no compaction, so the
        // database's pages need not grow) are still counted: writing past
        // the bound again measures again.
        for index in 13..=20 {
            search(index, &ids);
            stores.client.enforce_cache_bound(0).await;
        }
        // Measurements 1 and 2 above, 3 the figures read, then two more.
        assert_eq!(stores.client.cache_measurements(), 5);
        let after = stores.client.cache_bound().await.unwrap();
        assert!(after.used_bytes <= after.max_bytes, "{after:?}");
    }

    #[tokio::test]
    async fn records_the_bound_may_not_remove_do_not_make_every_write_measure() {
        let stores = stores();
        // A detail-named file this build cannot admit, which the bound may
        // not remove, alone larger than the bound.
        let detail = stores
            .cache_dir
            .join(format!("hf_{}_metadata_v1.json", "a".repeat(64)));
        let mut body = br#"{"version":999,"pad":""#.to_vec();
        body.extend(vec![b'x'; 4000]);
        body.extend(br#""}"#);
        std::fs::write(&detail, body).unwrap();
        let protected = std::fs::metadata(&detail).unwrap().len();
        let schema = stores.search.store_bytes().unwrap();
        stores
            .client
            .set_cache_max_bytes(schema + protected / 2)
            .await
            .unwrap();
        assert!(detail.exists());
        let measured = stores.client.cache_measurements();
        // Small writes after it: the record stays and nothing re-measures.
        for index in 0..5 {
            let tree = stores
                .cache_dir
                .join(format!("hf_acme_small{index}_files.json"));
            write_aged(&tree, 1, 0);
            stores.client.enforce_cache_bound(1).await;
        }
        assert!(detail.exists());
        for index in 0..5 {
            let tree = stores
                .cache_dir
                .join(format!("hf_acme_small{index}_files.json"));
            assert!(tree.exists(), "{tree:?} was evicted");
        }
        assert_eq!(stores.client.cache_measurements(), measured);
        // A plain read in between (the settings panel) keeps the room.
        stores.client.cache_bound().await.unwrap();
        let measured = stores.client.cache_measurements();
        let tree = stores.cache_dir.join("hf_acme_after_read_files.json");
        write_aged(&tree, 1, 0);
        stores.client.enforce_cache_bound(1).await;
        assert!(tree.exists());
        assert_eq!(stores.client.cache_measurements(), measured);
    }
}
