//! One size bound over the Hugging Face store (owner decision on #376).
//!
//! Searches, the local catalog, repository trees and model details share one
//! database (`model_library::hf_cache`) and one bound. Nothing expires by
//! age; a record is reused until it is evicted. When the store exceeds the
//! bound, the records observed longest ago go first, whatever their kind,
//! until the rest fit: a rolling window.
//!
//! The bound is saved in the store's settings (`cache_config`
//! `max_size_bytes`). Lowering it evicts at once.
//!
//! Measuring reads every row, so a write does not measure: the store counts
//! the bytes its writes add, and is measured and evicted only when that
//! passes the bound, or before any figure is known. A write-triggered
//! eviction frees a further `1 / WRITE_EVICTION_SHARE` of the bound, so
//! writing at the bound measures about once per that share of it rather than
//! on every write.

use super::HuggingFaceClient;
use crate::model_library::hf_cache::{
    HfSearchCache, StoreKey, StoreUsage, HF_CACHE_DEFAULT_MAX_BYTES,
};
use crate::model_library::types::HfCacheBound;
use crate::{PumasError, Result};
use chrono::{DateTime, Utc};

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
/// up for removal; one it refuses (a detail in a rate-limit cooldown, a
/// record this build cannot read) stays and still counts.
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

/// The store's size at its last measurement and its growth counter
/// (`HfSearchCache::grown_bytes`) then. A write is checked against these
/// without reading a row: each write records how much it grew the rows, so
/// the counter's rise never understates this handle's growth. Writes by
/// other processes are not seen.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Estimate {
    measured: u64,
    grown: u64,
    /// Bytes over the eviction target held by records the bound may not
    /// remove, at the last eviction. Left out of the check, so writes after
    /// it get the usual room instead of each measuring and evicting again.
    stuck: u64,
    #[cfg(test)]
    measurements: usize,
}

fn estimate(store: &HfSearchCache) -> Option<Estimate> {
    store.bound_estimate.lock().ok().and_then(|known| *known)
}

fn record_measurement(store: &HfSearchCache, measured: u64, grown: u64, stuck: Option<u64>) {
    if let Ok(mut known) = store.bound_estimate.lock() {
        let entry = known.get_or_insert_with(Default::default);
        entry.measured = measured;
        entry.grown = grown;
        // A plain read keeps the last eviction's figure, capped below.
        entry.stuck = stuck.unwrap_or(entry.stuck).min(measured);
        #[cfg(test)]
        {
            entry.measurements += 1;
        }
    }
}

/// When the store passes `over` bytes, remove the oldest records until the
/// rest fit `to`.
#[derive(Clone, Copy)]
struct Evict {
    over: u64,
    to: u64,
}

fn bound(max_bytes: u64, usage: StoreUsage, evicted_records: usize) -> HfCacheBound {
    HfCacheBound {
        max_bytes,
        default_max_bytes: HF_CACHE_DEFAULT_MAX_BYTES,
        used_bytes: usage.total(),
        search_cache_bytes: usage.search,
        repo_tree_bytes: usage.tree,
        model_detail_bytes: usage.detail,
        evicted_records,
        max_bytes_settable: true,
        max_bytes_unsettable_reason: None,
        eviction_error: None,
    }
}

/// Measure the store and, with `evict`, remove the oldest records as it
/// says. Returns the bound as it stands afterwards.
fn apply(store: &HfSearchCache, evict: Option<Evict>) -> Result<HfCacheBound> {
    let max_bytes = store.get_config()?.max_size_bytes;
    // Read before the rows, so a write while they are read is counted again
    // at the next check rather than missed.
    let grown = store.grown_bytes();
    let mut usage = store.usage()?;
    let mut evicted_records = 0;
    let mut stuck = None;
    if let Some(Evict { to, .. }) = evict.filter(|evict| usage.total() > evict.over) {
        // The database's own pages count and are never removed.
        let mut refused = store.schema_bytes()?;
        let records = store.bound_records()?;
        // Only records up for removal are read to see whether they may go.
        let victims = oldest_first(records, to.saturating_sub(refused), |record| {
            let may_remove = match &record.key {
                StoreKey::Detail { key, .. } => store
                    .read_detail(key)
                    .ok()
                    .flatten()
                    .is_some_and(|text| super::metadata::detail_record_evictable(key, &text)),
                _ => true,
            };
            if !may_remove {
                refused = refused.saturating_add(record.bytes);
            }
            may_remove
        });
        let mut freed = StoreUsage::default();
        let mut keys = Vec::with_capacity(victims.len());
        for victim in victims {
            let part = match victim.key {
                StoreKey::Search { .. } | StoreKey::Repo { .. } => &mut freed.search,
                StoreKey::Tree { .. } => &mut freed.tree,
                StoreKey::Detail { .. } => &mut freed.detail,
            };
            *part = part.saturating_add(victim.bytes);
            keys.push(victim.key);
        }
        evicted_records = store.remove_bound_records(&keys)?;
        if evicted_records > 0 {
            // Records rewritten since they were measured stay: count what is
            // there. The removal already happened, so a failed count falls
            // back to what was measured.
            usage = store.usage().unwrap_or_else(|error| {
                tracing::warn!(%error, "HF cache not re-measured after eviction");
                StoreUsage {
                    search: usage.search.saturating_sub(freed.search),
                    tree: usage.tree.saturating_sub(freed.tree),
                    detail: usage.detail.saturating_sub(freed.detail),
                }
            });
            tracing::debug!(
                evicted = evicted_records,
                max_bytes,
                "Evicted the oldest Hugging Face cache records"
            );
        }
        // Records the bound may not remove can alone hold more than the
        // write-time eviction target. Their excess over it is left out of
        // the check, so the writes that follow get the usual room. Only the
        // bytes the eviction refused count: a record left because it was
        // rewritten during the eviction stays in the estimate.
        stuck = Some(
            usage
                .total()
                .saturating_sub(write_target(max_bytes))
                .min(refused),
        );
    }
    record_measurement(store, usage.total(), grown, stuck);
    Ok(bound(max_bytes, usage, evicted_records))
}

fn write_target(max_bytes: u64) -> u64 {
    max_bytes.saturating_sub(max_bytes / WRITE_EVICTION_SHARE)
}

/// Keep the store within the bound after a write.
pub(super) fn enforce(store: &HfSearchCache) -> Result<()> {
    let max_bytes = store.get_config()?.max_size_bytes;
    let known = estimate(store);
    if known.is_some_and(|known| {
        known
            .measured
            .saturating_add(store.grown_bytes().saturating_sub(known.grown))
            .saturating_sub(known.stuck)
            <= max_bytes
    }) {
        return Ok(());
    }
    // Over the bound (or not known): free a share of it beyond, so the next
    // writes fit without measuring. When the estimate passed the bound, trim
    // to that share even if the store measures a little under it (the
    // estimate overstates this handle's own writes, never understates them),
    // so the next writes do not measure again at once. With no estimate
    // (first write after start), a cache within the bound is left as it is.
    let to = write_target(max_bytes);
    let over = if known.is_some() { to } else { max_bytes };
    apply(store, Some(Evict { over, to })).map(drop)
}

fn set_max(store: &HfSearchCache, max_bytes: u64) -> Result<HfCacheBound> {
    store.set_max_size_bytes(max_bytes)?;
    let evict = Evict {
        over: max_bytes,
        to: max_bytes,
    };
    match apply(store, Some(evict)) {
        Ok(bound) => {
            if bound.evicted_records > 0 {
                // Return freed pages to the disk.
                if let Err(error) = store.compact() {
                    tracing::warn!(%error, "HF search cache not compacted");
                }
            }
            Ok(bound)
        }
        // Saved, but not yet enforced: say so with the store as it stands.
        Err(error) => {
            let saved = format!(
                "The new size was saved and will be enforced on the next write, but older \
                 records could not be removed yet: {error}"
            );
            match apply(store, None) {
                Ok(bound) => Ok(HfCacheBound {
                    eviction_error: Some(saved),
                    ..bound
                }),
                Err(_) => Err(PumasError::Other(saved)),
            }
        }
    }
}

impl HuggingFaceClient {
    /// The size bound over the Hugging Face cache and what it holds now.
    /// Reads only.
    pub async fn cache_bound(&self) -> Result<HfCacheBound> {
        self.with_store(|store| apply(store, None))
            .await
            .unwrap_or_else(|| {
                Ok(HfCacheBound {
                    max_bytes_settable: false,
                    max_bytes_unsettable_reason: Some(UNSETTABLE.to_string()),
                    ..bound(HF_CACHE_DEFAULT_MAX_BYTES, StoreUsage::default(), 0)
                })
            })
    }

    /// Set the size bound over the Hugging Face cache, in bytes, and evict
    /// the oldest records at once until the store fits it. Refused for 0 and
    /// when there is no store to keep the setting. When the size is saved but
    /// eviction fails, the result carries `eviction_error`.
    pub async fn set_cache_max_bytes(&self, max_bytes: u64) -> Result<HfCacheBound> {
        if max_bytes == 0 {
            return Err(PumasError::Validation {
                field: "max_bytes".into(),
                message: "The Hugging Face cache size must be at least 1 byte".into(),
            });
        }
        self.with_store(move |store| set_max(store, max_bytes))
            .await
            .unwrap_or_else(|| {
                Err(PumasError::Config {
                    message: UNSETTABLE.into(),
                })
            })
    }

    /// Keep the store within the bound after a write. A failure is logged,
    /// not returned: the write it follows already succeeded, and the next
    /// write enforces the bound again.
    pub(crate) async fn enforce_cache_bound(&self) {
        if let Some(Err(error)) = self.with_store(enforce).await {
            tracing::warn!(%error, "Hugging Face cache size bound not enforced");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model_library::hf_cache::{LearnedFrom, RepoWrite, TreeWrite};
    use std::path::Path;
    use std::sync::Arc;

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

    fn days_ago(days: u64) -> DateTime<Utc> {
        Utc::now() - chrono::TimeDelta::seconds((days * DAY) as i64)
    }

    fn rfc3339_days_ago(days: u64) -> String {
        days_ago(days).to_rfc3339()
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
            seen_with: None,
        }
    }

    struct Stores {
        _root: tempfile::TempDir,
        db: std::path::PathBuf,
        search: Arc<HfSearchCache>,
        client: HuggingFaceClient,
    }

    fn stores() -> Stores {
        let root = tempfile::tempdir().unwrap();
        let db = root.path().join("search.sqlite");
        let search = Arc::new(HfSearchCache::new(&db).unwrap());
        let mut client = HuggingFaceClient::new(root.path().join("hf")).unwrap();
        client.set_search_cache(search.clone());
        Stores {
            _root: root,
            db,
            search,
            client,
        }
    }

    impl Stores {
        /// Store a tree of `bytes` in all, observed `days` ago. Its
        /// repository is known already, so only the tree is added.
        fn tree(&self, repo: &str, bytes: usize, days: u64) {
            let model = model("acme/row");
            // One time for both writes: its text is shorter when it ends in zeros.
            let at = days_ago(days);
            let write = |json: &str| {
                self.search
                    .store_tree(
                        &TreeWrite {
                            repo_id: repo,
                            revision: "main",
                            json,
                            etag: None,
                            seen_with: None,
                            cached_at: at,
                        },
                        &RepoWrite {
                            model: &model,
                            download_options: None,
                            seen_with: None,
                            facts: None,
                            learned_from: LearnedFrom::Tree,
                            observed_at: Some(at),
                        },
                    )
                    .unwrap();
            };
            write("");
            let empty = self.tree_bytes(repo).unwrap();
            write(&"x".repeat(bytes.saturating_sub(empty)));
        }

        fn tree_bytes(&self, repo: &str) -> Option<usize> {
            self.search
                .bound_records()
                .unwrap()
                .iter()
                .find(|record| matches!(&record.key, StoreKey::Tree { repo_id, .. } if repo_id == repo))
                .map(|record| usize::try_from(record.bytes).unwrap())
        }

        fn has_tree(&self, repo: &str) -> bool {
            self.search.read_tree(repo, "main").unwrap().is_some()
        }

        fn measurements(&self) -> usize {
            estimate(&self.search).map_or(0, |known| known.measurements)
        }

        fn used(&self) -> u64 {
            self.search.usage().unwrap().total()
        }
    }

    fn sql(db: &Path, statement: &str, value: &str) {
        rusqlite::Connection::open(db)
            .unwrap()
            .execute(statement, [value])
            .unwrap();
    }

    #[tokio::test]
    async fn one_bound_spans_every_kind_of_record_and_evicts_the_oldest_first() {
        let stores = stores();
        // Oldest first: a tree (50 days), a search (40), a detail (30), a
        // repository (20) and a second tree (10). None expires.
        stores
            .search
            .cache_repo_details(&model("acme/row"))
            .unwrap();
        sql(
            &stores.db,
            "UPDATE repo_details SET cached_at = ?1",
            &rfc3339_days_ago(20),
        );
        stores.tree("acme/old", 1000, 50);
        stores
            .search
            .cache_search_results("q", None, 10, 0, &["acme/row".to_string()])
            .unwrap();
        sql(
            &stores.db,
            "UPDATE search_cache SET searched_at = ?1",
            &rfc3339_days_ago(40),
        );
        let detail =
            super::super::metadata::seed_test_detail_record(&stores.client, "acme/detail").await;
        sql(
            &stores.db,
            "UPDATE model_details SET observed_at = ?1",
            &rfc3339_days_ago(30),
        );
        stores.tree("acme/new", 1000, 10);

        let rows = stores.search.bound_records().unwrap();
        let bytes = |wanted: fn(&StoreKey) -> bool| {
            rows.iter()
                .find(|record| wanted(&record.key))
                .unwrap()
                .bytes
        };
        let search_row = bytes(|key| matches!(key, StoreKey::Search { .. }));
        let repo_row = bytes(|key| matches!(key, StoreKey::Repo { .. }));
        let detail_row = bytes(|key| matches!(key, StoreKey::Detail { .. }));
        // The database's own pages count too and are never evicted.
        let schema = stores.search.schema_bytes().unwrap();

        let before = stores.client.cache_bound().await.unwrap();
        assert_eq!(before.max_bytes, HF_CACHE_DEFAULT_MAX_BYTES);
        assert_eq!(before.repo_tree_bytes, 2000);
        assert_eq!(before.model_detail_bytes, detail_row);
        assert_eq!(before.search_cache_bytes, search_row + repo_row + schema);
        assert_eq!(
            before.used_bytes,
            2000 + detail_row + search_row + repo_row + schema
        );
        assert_eq!(before.evicted_records, 0);

        // Lowering the bound evicts at once: just enough for the two oldest,
        // a tree and a search, to go.
        let after = stores
            .client
            .set_cache_max_bytes(before.used_bytes - 1000 - search_row)
            .await
            .unwrap();
        assert_eq!(after.evicted_records, 2);
        assert!(!stores.has_tree("acme/old") && stores.has_tree("acme/new"));
        assert_eq!(stores.search.get_stats().unwrap().search_count, 0);
        assert!(stores.search.read_detail(&detail).unwrap().is_some());
        assert_eq!(stores.search.get_stats().unwrap().repo_count, 1);
        assert_eq!(after.used_bytes, 1000 + detail_row + repo_row + schema);
        assert_eq!(
            stores.search.get_config().unwrap().max_size_bytes,
            before.used_bytes - 1000 - search_row
        );

        // Lower again: the detail and the repository go next.
        let after = stores
            .client
            .set_cache_max_bytes(1000 + schema)
            .await
            .unwrap();
        assert_eq!(after.evicted_records, 2);
        assert!(stores.search.read_detail(&detail).unwrap().is_none());
        assert_eq!(stores.search.get_stats().unwrap().repo_count, 0);
        assert!(stores.has_tree("acme/new"));
        assert_eq!(after.used_bytes, 1000 + schema);
    }

    #[tokio::test]
    async fn records_are_never_expired_by_age_and_writes_enforce_the_bound() {
        let stores = stores();
        // The database's own pages count too and cannot be evicted.
        let base = stores.search.schema_bytes().unwrap();
        // A year-old record of every kind stays while the store fits.
        stores
            .search
            .cache_repo_details(&model("acme/row"))
            .unwrap();
        stores.tree("acme/year", 5000, 365);
        let detail =
            super::super::metadata::seed_test_detail_record(&stores.client, "acme/year").await;
        stores
            .search
            .cache_search_results("q", None, 10, 0, &["acme/row".to_string()])
            .unwrap();
        for (table, column) in [
            ("model_details", "observed_at"),
            ("search_cache", "searched_at"),
            ("repo_details", "cached_at"),
        ] {
            sql(
                &stores.db,
                &format!("UPDATE {table} SET {column} = ?1"),
                &rfc3339_days_ago(365),
            );
        }
        stores.client.enforce_cache_bound().await;
        assert!(stores.has_tree("acme/year"));
        assert!(stores.search.read_detail(&detail).unwrap().is_some());
        let cached = stores
            .search
            .get_search_results("q", None, 10, 0)
            .unwrap()
            .expect("a year-old search is still reused");
        assert_eq!(cached[0].repo_id, "acme/row");
        assert!(!stores.search.needs_refresh("acme/row", None).unwrap());

        // A bound below what is stored is enforced by the next write, oldest
        // first; the newest record stays. Room for the new tree and the
        // schema after a write-triggered eviction, which frees a share of the
        // bound beyond it.
        let max = ((1000 + base) * WRITE_EVICTION_SHARE).div_ceil(WRITE_EVICTION_SHARE - 1) + 16;
        stores.search.set_max_size_bytes(max).unwrap();
        stores.tree("acme/fresh", 1000, 0);
        stores.client.enforce_cache_bound().await;
        assert!(stores.has_tree("acme/fresh") && !stores.has_tree("acme/year"));
        assert!(stores.search.read_detail(&detail).unwrap().is_none());
        let bound = stores.client.cache_bound().await.unwrap();
        assert_eq!(bound.repo_tree_bytes + bound.model_detail_bytes, 1000);
        assert!(bound.used_bytes <= bound.max_bytes, "{bound:?}");
        // Its repository evicted, the search is a miss, not a partial hit.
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
        let mut without_search = HuggingFaceClient::new(stores._root.path().join("other")).unwrap();
        without_search.disable_store();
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
    async fn a_record_rewritten_after_it_was_measured_is_not_evicted() {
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
    }

    #[tokio::test]
    async fn writes_within_the_estimate_do_not_measure_and_passing_it_does() {
        let stores = stores();
        stores
            .search
            .cache_repo_details(&model("acme/row"))
            .unwrap();
        let base = stores.used();
        stores.search.set_max_size_bytes(base + 100_000).unwrap();
        stores.tree("acme/first", 50_000, 3);
        stores.client.enforce_cache_bound().await;
        assert!(stores.has_tree("acme/first"));
        stores.tree("acme/second", 200, 2);
        stores.client.enforce_cache_bound().await;
        assert!(stores.has_tree("acme/first") && stores.has_tree("acme/second"));
        assert_eq!(stores.measurements(), 1);
        // A write that passes the estimate measures and evicts, oldest first.
        sql(
            &stores.db,
            "UPDATE repo_details SET cached_at = ?1",
            &rfc3339_days_ago(0),
        );
        stores.tree("acme/third", 50_000, 0);
        stores.client.enforce_cache_bound().await;
        assert_eq!(stores.measurements(), 2);
        assert!(!stores.has_tree("acme/first"));
        assert!(stores.has_tree("acme/second") && stores.has_tree("acme/third"));
        // So does a write with no estimate known.
        stores.tree("acme/first", 60_000, 4);
        *stores.search.bound_estimate.lock().unwrap() = None;
        stores.client.enforce_cache_bound().await;
        assert!(!stores.has_tree("acme/first"));
        assert!(stores.has_tree("acme/second") && stores.has_tree("acme/third"));
    }

    #[tokio::test]
    async fn an_unsettable_bound_and_a_saved_but_unenforced_bound_carry_reasons() {
        let stores = stores();
        let mut without_search = HuggingFaceClient::new(stores._root.path().join("other")).unwrap();
        without_search.disable_store();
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
        stores
            .search
            .cache_repo_details(&model("acme/row"))
            .unwrap();
        // Fill the bound exactly with 200-byte trees, oldest first: without
        // the share freed beyond the bound, every later write would measure.
        for index in 0..400 {
            stores.tree(&format!("acme/fill{index}"), 200, 1000 - index);
        }
        let max = stores.used();
        stores.search.set_max_size_bytes(max).unwrap();
        stores.client.enforce_cache_bound().await;
        assert_eq!(stores.measurements(), 1);
        let writes = 200_u64;
        for index in 0..writes {
            let repo = format!("acme/small{index}");
            stores.tree(&repo, 200, 0);
            stores.client.enforce_cache_bound().await;
            assert!(stores.has_tree(&repo));
        }
        let bound = stores.client.cache_bound().await.unwrap();
        assert!(bound.used_bytes <= bound.max_bytes, "{bound:?}");
        // One write-triggered measurement per share of the bound written,
        // not one per write, and the share does not shrink with use.
        let share = max / WRITE_EVICTION_SHARE;
        let expected = usize::try_from((writes * 200).div_ceil(share)).unwrap();
        // And the store stays near the bound, not drained by the share.
        assert!(bound.used_bytes + 2 * share >= max, "{bound:?}");
        let measured = stores.measurements() - 2;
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
            stores.used() - stores.search.schema_bytes().unwrap()
        };
        // Room for ten such rows besides the schema.
        let max = stores.used() + 9 * one_row;
        stores.search.set_max_size_bytes(max).unwrap();
        stores.client.enforce_cache_bound().await;
        assert_eq!(stores.measurements(), 1);
        let scans = stores.search.row_scans();
        // Writes within the room, new rows and rewrites of the same key
        // alike, read no rows and do not measure.
        for index in 1..=8 {
            search(index, &ids);
            stores.client.enforce_cache_bound().await;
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
        stores.client.enforce_cache_bound().await;
        assert_eq!(stores.search.row_scans(), scans);
        assert_eq!(stores.measurements(), 1);
        // Growth past the bound is seen at the next write: it measures and
        // evicts the oldest rows.
        for index in 9..=12 {
            search(index, &ids);
        }
        stores.client.enforce_cache_bound().await;
        assert_eq!(stores.measurements(), 2);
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
            stores.client.enforce_cache_bound().await;
        }
        // Measurements 1 and 2 above, 3 the figures read, then one or two
        // more: not one per write.
        assert!((4..=5).contains(&stores.measurements()));
        let after = stores.client.cache_bound().await.unwrap();
        assert!(after.used_bytes <= after.max_bytes, "{after:?}");
    }

    #[tokio::test]
    async fn records_the_bound_may_not_remove_do_not_make_every_write_measure() {
        let stores = stores();
        stores
            .search
            .cache_repo_details(&model("acme/row"))
            .unwrap();
        // A detail record this build cannot admit, which the bound may not
        // remove, alone larger than the bound.
        let detail = "a".repeat(64);
        let record = format!(r#"{{"version":999,"pad":"{}"}}"#, "x".repeat(4000));
        let before = stores.used();
        stores.search.put_test_detail(&detail, &record);
        let protected = stores.used() - before;
        let kept = |stores: &Stores| stores.search.read_detail(&detail).unwrap().is_some();
        stores
            .client
            .set_cache_max_bytes(before + protected / 2)
            .await
            .unwrap();
        assert!(kept(&stores));
        let measured = stores.measurements();
        // Small writes after it: the record stays and nothing re-measures.
        for index in 0..3 {
            stores.tree(&format!("acme/small{index}"), 1, 0);
            stores.client.enforce_cache_bound().await;
        }
        assert!(kept(&stores));
        for index in 0..3 {
            assert!(stores.has_tree(&format!("acme/small{index}")), "{index}");
        }
        assert_eq!(stores.measurements(), measured);
        // A plain read in between (the settings panel) keeps the room.
        stores.client.cache_bound().await.unwrap();
        let measured = stores.measurements();
        stores.tree("acme/after-read", 1, 0);
        stores.client.enforce_cache_bound().await;
        assert!(stores.has_tree("acme/after-read"));
        assert_eq!(stores.measurements(), measured);
    }
}
