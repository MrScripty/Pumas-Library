//! Retention of generated artifacts: the age and size limits, read leases,
//! and the bounded record of what was evicted.
//!
//! The limits come from two environment settings, which is how Pumas takes
//! its other process settings (`PUMAS_HF_DOWNLOAD_*` in `pumas_library::config`);
//! there is no user-settings store. They are read where the store is built.
//! An unset limit takes the default policy below; a set but invalid one is
//! refused with a reason and that limit does not run until it is corrected.
//!
//! Eviction never removes an artifact a reader holds a lease on (a streamed
//! `GET /v1/artifacts/{id}`, or the artifact a publish just produced), and
//! never touches `.staging/`, which holds no artifacts.
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

/// Setting: the most bytes the published artifacts may hold together.
pub const MAX_BYTES_SETTING: &str = "PUMAS_GENERATED_ARTIFACTS_MAX_BYTES";
/// Setting: the oldest an artifact may be, in seconds since it was published.
pub const MAX_AGE_SETTING: &str = "PUMAS_GENERATED_ARTIFACTS_MAX_AGE_SECONDS";

/// Default size limit: one tenth of the total capacity of the volume that
/// holds the store. The store usually shares that volume with the model
/// library, which must keep the larger share; a tenth still holds many clips
/// on any volume large enough for a video model. Derived from the volume so
/// it scales with the machine instead of being a flat byte count.
pub const DEFAULT_MAX_BYTES_VOLUME_DIVISOR: u64 = 10;
/// Default age limit: thirty days. Artifacts are results a caller fetches
/// after its request; thirty days spans a monthly review, so a caller that
/// kept only the id can still read it, while forgotten outputs do not stay
/// on disk indefinitely.
pub const DEFAULT_MAX_AGE_SECONDS: u64 = 30 * 24 * 60 * 60;
/// How many evictions the record keeps, newest last in the file.
pub const EVICTION_RECORD_LIMIT: usize = 100;
/// The eviction record, one JSON object per line, in the store root.
pub(super) const EVICTION_RECORD: &str = "evictions.jsonl";

/// The two settings as given, before validation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RetentionSettings {
    pub max_bytes: Option<String>,
    pub max_age_seconds: Option<String>,
}

impl RetentionSettings {
    /// The settings from this process's environment.
    pub fn from_env() -> Self {
        let read = |name: &str| match std::env::var(name) {
            Ok(value) => Some(value),
            Err(std::env::VarError::NotPresent) => None,
            // Kept so validation refuses it with a reason.
            Err(std::env::VarError::NotUnicode(raw)) => Some(raw.to_string_lossy().into_owned()),
        };
        Self {
            max_bytes: read(MAX_BYTES_SETTING),
            max_age_seconds: read(MAX_AGE_SETTING),
        }
    }
}

/// Where an active limit came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitSource {
    Setting,
    Default,
}

/// One retention limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Limit {
    Active {
        value: u64,
        source: LimitSource,
    },
    /// The limit does not run, for this reason.
    Unavailable(String),
}

impl Limit {
    fn value(&self) -> Option<u64> {
        match self {
            Self::Active { value, .. } => Some(*value),
            Self::Unavailable(_) => None,
        }
    }
}

/// The limits in force for one eviction pass or listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetentionPolicy {
    pub max_bytes: Limit,
    pub max_age_seconds: Limit,
}

fn parse_setting(name: &str, raw: &str, unit: &str) -> Result<u64, String> {
    match raw.parse::<u64>() {
        Ok(0) => Err(format!(
            "{name}=0 is refused: the limit must be at least 1 {unit}"
        )),
        Ok(value) => Ok(value),
        Err(_) => Err(format!(
            "{name}={raw:?} is refused: it must be a whole number of {unit}"
        )),
    }
}

impl RetentionPolicy {
    /// Validate the settings; derive an unset size limit from the capacity
    /// of the store's volume, which `volume_total` reports.
    pub fn resolve(
        settings: &RetentionSettings,
        volume_total: impl FnOnce() -> Result<u64, String>,
    ) -> Self {
        let max_bytes = match &settings.max_bytes {
            Some(raw) => match parse_setting(MAX_BYTES_SETTING, raw, "bytes") {
                Ok(value) => Limit::Active {
                    value,
                    source: LimitSource::Setting,
                },
                Err(reason) => Limit::Unavailable(reason),
            },
            None => match volume_total() {
                Ok(total) if total / DEFAULT_MAX_BYTES_VOLUME_DIVISOR > 0 => Limit::Active {
                    value: total / DEFAULT_MAX_BYTES_VOLUME_DIVISOR,
                    source: LimitSource::Default,
                },
                Ok(total) => Limit::Unavailable(format!(
                    "the store's volume reports {total} bytes of capacity, \
                     too little to derive a size limit"
                )),
                Err(reason) => Limit::Unavailable(reason),
            },
        };
        let max_age_seconds = match &settings.max_age_seconds {
            Some(raw) => match parse_setting(MAX_AGE_SETTING, raw, "seconds") {
                Ok(value) => Limit::Active {
                    value,
                    source: LimitSource::Setting,
                },
                Err(reason) => Limit::Unavailable(reason),
            },
            None => Limit::Active {
                value: DEFAULT_MAX_AGE_SECONDS,
                source: LimitSource::Default,
            },
        };
        Self {
            max_bytes,
            max_age_seconds,
        }
    }

    /// Resolve against the volume that holds `root`.
    pub(super) async fn for_store(settings: &RetentionSettings, root: &Path) -> Self {
        let root = root.to_path_buf();
        let volume = tokio::task::spawn_blocking(move || {
            pumas_library::platform::filesystem::volume_total_bytes(&root)
        })
        .await;
        Self::resolve(settings, || match volume {
            Ok(Ok(total)) => Ok(total),
            Ok(Err(error)) => Err(format!(
                "the capacity of the generated-artifact store's volume could not be read: {}",
                error.kind()
            )),
            Err(_) => Err("the volume capacity query was interrupted".to_owned()),
        })
    }

    pub fn max_bytes(&self) -> Option<u64> {
        self.max_bytes.value()
    }
    pub fn max_age_seconds(&self) -> Option<u64> {
        self.max_age_seconds.value()
    }

    /// Log the limits in force; a refused or unavailable limit is a warning.
    pub(super) fn log(&self) {
        for (name, limit) in [
            ("max_bytes", &self.max_bytes),
            ("max_age_seconds", &self.max_age_seconds),
        ] {
            match limit {
                Limit::Active { value, source } => tracing::info!(
                    limit = name,
                    value,
                    source = ?source,
                    "generated-artifact retention limit"
                ),
                Limit::Unavailable(reason) => tracing::warn!(
                    limit = name,
                    reason,
                    "generated-artifact retention limit is not in force"
                ),
            }
        }
    }

    /// The `retention` object of `GET /v1/artifacts`.
    pub fn view(&self) -> RetentionView {
        let split = |limit: &Limit| match limit {
            Limit::Active { value, source } => (Some(*value), Some(*source), None),
            Limit::Unavailable(reason) => (None, None, Some(reason.clone())),
        };
        let (max_bytes, max_bytes_source, max_bytes_unavailable_reason) = split(&self.max_bytes);
        let (max_age_seconds, max_age_source, max_age_unavailable_reason) =
            split(&self.max_age_seconds);
        RetentionView {
            max_bytes,
            max_bytes_source,
            max_bytes_unavailable_reason,
            max_age_seconds,
            max_age_source,
            max_age_unavailable_reason,
        }
    }
}

/// The limits as `GET /v1/artifacts` reports them. A limit that is not in
/// force has a null value and source and says why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RetentionView {
    pub max_bytes: Option<u64>,
    pub max_bytes_source: Option<LimitSource>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_bytes_unavailable_reason: Option<String>,
    pub max_age_seconds: Option<u64>,
    pub max_age_source: Option<LimitSource>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_age_unavailable_reason: Option<String>,
}

/// Which limit removed an artifact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvictionReason {
    Age,
    Size,
}

/// One eviction, as logged and recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Eviction {
    pub id: String,
    pub media_type: String,
    pub bytes: u64,
    pub created_unix: u64,
    pub evicted_unix: u64,
    pub reason: EvictionReason,
}

/// What one eviction pass did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RetentionPass {
    pub evicted: Vec<Eviction>,
    /// Over a limit but leased; tried again on the next pass.
    pub kept_while_leased: Vec<String>,
}

/// Read the eviction record, newest first. A line that does not parse is
/// reported in the log and left out; the record is a bounded diagnostic, not
/// authoritative state.
pub(super) async fn read_record(root: &Path) -> std::io::Result<Vec<Eviction>> {
    let text = match tokio::fs::read_to_string(root.join(EVICTION_RECORD)).await {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut evictions: Vec<Eviction> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| match serde_json::from_str(line) {
            Ok(eviction) => Some(eviction),
            Err(error) => {
                tracing::warn!(%error, "generated-artifact eviction record line is unreadable");
                None
            }
        })
        .collect();
    evictions.reverse();
    Ok(evictions)
}

/// Append to the eviction record, keeping the newest
/// [`EVICTION_RECORD_LIMIT`]. The caller holds the store's removal lock, so
/// there is one writer; the file is replaced by one rename.
pub(super) async fn append_record(root: &Path, added: &[Eviction]) -> std::io::Result<()> {
    if added.is_empty() {
        return Ok(());
    }
    let mut all = read_record(root).await?;
    all.reverse();
    all.extend_from_slice(added);
    let keep = all.len().saturating_sub(EVICTION_RECORD_LIMIT);
    let mut text = String::new();
    for eviction in &all[keep..] {
        text.push_str(&serde_json::to_string(eviction).map_err(std::io::Error::other)?);
        text.push('\n');
    }
    let temporary = root.join(format!("{EVICTION_RECORD}.tmp"));
    tokio::fs::write(&temporary, text).await?;
    tokio::fs::rename(&temporary, root.join(EVICTION_RECORD)).await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LeaseState {
    /// This many readers hold the artifact; it is not evicted.
    Read(usize),
    /// An eviction is removing it; no new reader may start.
    Removing,
}

/// Coordination shared by every [`super::ArtifactStore`] handle on one root.
///
/// Handles are built per request from the launcher data directory, and the
/// startup pass runs before the server's `AppState` exists, so this state is
/// kept in a process-wide registry keyed by the store root rather than in
/// `AppState`. Entries are never removed: a process has one store root (tests
/// use one per temporary directory).
#[derive(Debug, Default)]
pub(super) struct StoreShared {
    leases: Mutex<HashMap<String, LeaseState>>,
    /// Held for a whole eviction pass and for each delete, so removals never
    /// overlap.
    pub(super) removal: tokio::sync::Mutex<()>,
}

impl StoreShared {
    pub(super) fn for_root(root: &Path) -> Arc<Self> {
        static STORES: OnceLock<Mutex<HashMap<PathBuf, Arc<StoreShared>>>> = OnceLock::new();
        let stores = STORES.get_or_init(Default::default);
        let mut stores = stores.lock().unwrap_or_else(PoisonError::into_inner);
        stores.entry(root.to_path_buf()).or_default().clone()
    }

    // Each critical section is one map update with no call out, so a
    // poisoned lock still guards a consistent map.
    fn leases(&self) -> MutexGuard<'_, HashMap<String, LeaseState>> {
        self.leases.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Start reading `id`. `None` while an eviction is removing it.
    pub(super) fn lease(self: &Arc<Self>, id: &str) -> Option<ArtifactLease> {
        let mut leases = self.leases();
        match leases.get(id).copied() {
            Some(LeaseState::Removing) => return None,
            Some(LeaseState::Read(readers)) => {
                leases.insert(id.to_owned(), LeaseState::Read(readers + 1));
            }
            None => {
                leases.insert(id.to_owned(), LeaseState::Read(1));
            }
        }
        Some(ArtifactLease {
            shared: self.clone(),
            id: id.to_owned(),
        })
    }

    /// Claim `id` for removal. `false` while any reader holds it.
    pub(super) fn claim_for_removal(&self, id: &str) -> bool {
        let mut leases = self.leases();
        if leases.contains_key(id) {
            return false;
        }
        leases.insert(id.to_owned(), LeaseState::Removing);
        true
    }

    pub(super) fn release_removal(&self, id: &str) {
        let mut leases = self.leases();
        if leases.get(id) == Some(&LeaseState::Removing) {
            leases.remove(id);
        }
    }

    #[cfg(test)]
    pub(super) fn is_leased(&self, id: &str) -> bool {
        matches!(self.leases().get(id), Some(LeaseState::Read(_)))
    }
}

/// A reader's hold on one artifact. Eviction skips the artifact until every
/// lease on it is dropped.
#[derive(Debug)]
pub struct ArtifactLease {
    shared: Arc<StoreShared>,
    id: String,
}

impl Drop for ArtifactLease {
    fn drop(&mut self) {
        let mut leases = self.shared.leases();
        match leases.get(&self.id).copied() {
            Some(LeaseState::Read(readers)) if readers > 1 => {
                leases.insert(self.id.clone(), LeaseState::Read(readers - 1));
            }
            Some(LeaseState::Read(_)) => {
                leases.remove(&self.id);
            }
            Some(LeaseState::Removing) | None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(max_bytes: Option<&str>, max_age: Option<&str>) -> RetentionSettings {
        RetentionSettings {
            max_bytes: max_bytes.map(str::to_owned),
            max_age_seconds: max_age.map(str::to_owned),
        }
    }

    #[test]
    fn unset_limits_take_the_derived_defaults_and_report_their_source() {
        let policy = RetentionPolicy::resolve(&settings(None, None), || Ok(1_000_000));
        assert_eq!(
            policy.max_bytes,
            Limit::Active {
                value: 1_000_000 / DEFAULT_MAX_BYTES_VOLUME_DIVISOR,
                source: LimitSource::Default
            }
        );
        assert_eq!(
            policy.max_age_seconds,
            Limit::Active {
                value: DEFAULT_MAX_AGE_SECONDS,
                source: LimitSource::Default
            }
        );
        let view = serde_json::to_value(policy.view()).unwrap();
        assert_eq!(
            view,
            serde_json::json!({
                "max_bytes": 100_000, "max_bytes_source": "default",
                "max_age_seconds": DEFAULT_MAX_AGE_SECONDS, "max_age_source": "default"
            })
        );
    }

    #[test]
    fn set_limits_are_used_and_the_volume_is_not_queried() {
        let policy = RetentionPolicy::resolve(&settings(Some("5000"), Some("60")), || {
            panic!("a set size limit needs no volume capacity")
        });
        assert_eq!(policy.max_bytes(), Some(5000));
        assert_eq!(policy.max_age_seconds(), Some(60));
        let view = policy.view();
        assert_eq!(view.max_bytes_source, Some(LimitSource::Setting));
        assert_eq!(view.max_age_source, Some(LimitSource::Setting));
    }

    #[test]
    fn invalid_settings_are_refused_with_a_reason_not_replaced() {
        for (bytes, age) in [("lots", "-5"), ("0", "0"), ("", " 60")] {
            let policy =
                RetentionPolicy::resolve(&settings(Some(bytes), Some(age)), || Ok(1 << 40));
            let Limit::Unavailable(reason) = &policy.max_bytes else {
                panic!("{bytes:?} was accepted: {policy:?}");
            };
            assert!(reason.contains(MAX_BYTES_SETTING), "{reason}");
            let Limit::Unavailable(reason) = &policy.max_age_seconds else {
                panic!("{age:?} was accepted: {policy:?}");
            };
            assert!(reason.contains(MAX_AGE_SETTING), "{reason}");
            let view = serde_json::to_value(policy.view()).unwrap();
            assert_eq!(view["max_bytes"], serde_json::Value::Null);
            assert_eq!(view["max_bytes_source"], serde_json::Value::Null);
            assert!(view["max_bytes_unavailable_reason"].is_string());
            assert!(view["max_age_unavailable_reason"].is_string());
        }
    }

    #[test]
    fn an_unknown_volume_capacity_leaves_the_size_limit_unavailable() {
        let policy = RetentionPolicy::resolve(&settings(None, None), || {
            Err("the volume could not be read".to_owned())
        });
        assert_eq!(
            policy.max_bytes,
            Limit::Unavailable("the volume could not be read".to_owned())
        );
        assert_eq!(policy.max_age_seconds(), Some(DEFAULT_MAX_AGE_SECONDS));
        let tiny = RetentionPolicy::resolve(&settings(None, None), || Ok(3));
        assert!(matches!(tiny.max_bytes, Limit::Unavailable(_)));
    }

    #[tokio::test]
    async fn the_default_size_limit_is_derived_from_the_stores_volume() {
        let root = tempfile::tempdir().unwrap();
        let store_root = root.path().join("generated-artifacts");
        let policy = RetentionPolicy::for_store(&settings(None, None), &store_root).await;
        let total = pumas_library::platform::filesystem::volume_total_bytes(root.path()).unwrap();
        assert_eq!(
            policy.max_bytes,
            Limit::Active {
                value: total / DEFAULT_MAX_BYTES_VOLUME_DIVISOR,
                source: LimitSource::Default
            }
        );
    }

    #[tokio::test]
    async fn the_eviction_record_keeps_only_the_newest_entries() {
        let root = tempfile::tempdir().unwrap();
        let eviction = |n: u64| Eviction {
            id: format!("{n:032x}"),
            media_type: "video/webm".into(),
            bytes: n,
            created_unix: n,
            evicted_unix: n + 1,
            reason: EvictionReason::Size,
        };
        let first: Vec<_> = (0..EVICTION_RECORD_LIMIT as u64).map(eviction).collect();
        append_record(root.path(), &first).await.unwrap();
        let more: Vec<_> = (0..5)
            .map(|n| eviction(EVICTION_RECORD_LIMIT as u64 + n))
            .collect();
        append_record(root.path(), &more).await.unwrap();
        let record = read_record(root.path()).await.unwrap();
        assert_eq!(record.len(), EVICTION_RECORD_LIMIT);
        assert_eq!(record[0], eviction(EVICTION_RECORD_LIMIT as u64 + 4));
        assert_eq!(record.last().unwrap(), &eviction(5));
    }

    #[test]
    fn a_leased_artifact_cannot_be_claimed_and_a_claimed_one_cannot_be_leased() {
        let shared = Arc::new(StoreShared::default());
        let first = shared.lease("a").unwrap();
        let second = shared.lease("a").unwrap();
        assert!(!shared.claim_for_removal("a"));
        drop(first);
        assert!(!shared.claim_for_removal("a"));
        drop(second);
        assert!(shared.claim_for_removal("a"));
        assert!(shared.lease("a").is_none());
        shared.release_removal("a");
        assert!(shared.lease("a").is_some());
    }
}
