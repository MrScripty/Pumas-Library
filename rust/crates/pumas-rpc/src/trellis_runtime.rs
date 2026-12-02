//! The managed trellis.cpp runtimes this server owns (ADR 0010): request
//! serialization per runtime profile, and the restart policy for the server
//! process's memory growth.
//!
//! `trellis-server` serializes generations behind one lock and has no queue,
//! progress or cancel endpoint. Pumas admits one generation per profile and
//! refuses the next as busy instead of queueing it invisibly. A cancelled
//! generation cannot be stopped inside the server, so the adapter restarts the
//! process; the admission guard is held through that restart.
//!
//! A restart stops the process and serves the model again. It is tied to the
//! process the generation ran on, and it shares one per-profile lifecycle
//! lock with a user's serve, launch, stop and unserve of that profile, so a
//! user's stop that lands while a restart runs is applied after it, and a
//! restart that finds its process already replaced or stopped does nothing.
//!
//! The server's resident memory grew between identical requests in the
//! feasibility proof (6.6 GB to 9.2 GB), so after each generation Pumas reads
//! it and restarts the process when it exceeds a limit. The limit is the
//! setting [`MAX_RSS_SETTING`] (a positive whole number of bytes); unset, it is
//! [`DEFAULT_MEMORY_SHARE_DIVISOR`] of the host's physical memory. A set but
//! invalid value is refused with its reason and no limit runs until it is
//! corrected, as the artifact retention settings are.
use crate::artifacts::retention::{Limit, LimitSource};
use crate::provider_clients::ProviderHttp;
use pumas_library::models::RuntimeProfileId;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

/// Setting: the resident memory, in bytes, above which a trellis.cpp server is
/// restarted after the generation that took it there.
pub const MAX_RSS_SETTING: &str = "PUMAS_TRELLIS_MAX_RSS_BYTES";
/// Default limit: half of the host's physical memory. One image-to-3D server
/// legitimately peaks at several GB in host memory, and a model library or a
/// second runtime needs the other half; a limit derived from the machine
/// scales with it instead of being a flat byte count.
pub const DEFAULT_MEMORY_SHARE_DIVISOR: u64 = 2;

/// The restart policy in force for every trellis.cpp runtime of this process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestartPolicy {
    pub max_rss_bytes: Limit,
}

impl RestartPolicy {
    /// Validate the setting; derive an unset limit from `physical_memory`.
    pub fn resolve(
        setting: Option<&str>,
        physical_memory: impl FnOnce() -> Result<u64, String>,
    ) -> Self {
        let max_rss_bytes = match setting {
            Some(raw) => match raw.parse::<u64>() {
                Ok(0) => Limit::Unavailable(format!(
                    "{MAX_RSS_SETTING}=0 is refused: the limit must be at least 1 byte"
                )),
                Ok(value) => Limit::Active {
                    value,
                    source: LimitSource::Setting,
                },
                Err(_) => Limit::Unavailable(format!(
                    "{MAX_RSS_SETTING}={raw:?} is refused: it must be a whole number of bytes"
                )),
            },
            None => match physical_memory() {
                Ok(total) if total / DEFAULT_MEMORY_SHARE_DIVISOR > 0 => Limit::Active {
                    value: total / DEFAULT_MEMORY_SHARE_DIVISOR,
                    source: LimitSource::Default,
                },
                Ok(total) => Limit::Unavailable(format!(
                    "the host reports {total} bytes of memory, too little to derive a limit"
                )),
                Err(reason) => Limit::Unavailable(reason),
            },
        };
        Self { max_rss_bytes }
    }

    /// The policy from this process's environment and host.
    pub fn from_env() -> Self {
        let setting = match std::env::var(MAX_RSS_SETTING) {
            Ok(value) => Some(value),
            Err(std::env::VarError::NotPresent) => None,
            Err(std::env::VarError::NotUnicode(raw)) => Some(raw.to_string_lossy().into_owned()),
        };
        let policy = Self::resolve(setting.as_deref(), physical_memory_bytes);
        match &policy.max_rss_bytes {
            Limit::Active { value, source } => tracing::info!(
                max_rss_bytes = value,
                ?source,
                "trellis.cpp runtimes restart above this resident memory"
            ),
            Limit::Unavailable(reason) => tracing::warn!(
                reason = reason.as_str(),
                "trellis.cpp memory restart limit is not in force"
            ),
        }
        policy
    }

    /// Why a server with this resident memory must restart, if it must.
    pub fn restart_reason(&self, rss_bytes: Option<u64>) -> Option<String> {
        match (&self.max_rss_bytes, rss_bytes) {
            (Limit::Active { value, source }, Some(rss)) if rss > *value => Some(format!(
                "its resident memory is {rss} bytes, above the {} limit of {value} bytes",
                match source {
                    LimitSource::Setting => MAX_RSS_SETTING,
                    LimitSource::Default => "default",
                }
            )),
            _ => None,
        }
    }
}

/// Per-profile admission and the loopback client for the servers.
pub struct TrellisRuntimes {
    http: ProviderHttp,
    policy: RestartPolicy,
    slots: Mutex<HashMap<RuntimeProfileId, Arc<tokio::sync::Mutex<()>>>>,
    lifecycles: Mutex<HashMap<RuntimeProfileId, Arc<tokio::sync::Mutex<()>>>>,
    restarts: Mutex<HashMap<String, RestartRecord>>,
}

/// The restarts of one served model: how many began, whether one runs now,
/// and the profile of the latest.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestartRecord {
    pub started: u64,
    pub running: bool,
    pub profile: Option<RuntimeProfileId>,
}

impl RestartRecord {
    /// The profile of a restart that ran at some point between two reads of
    /// the record (`self` first), if one did.
    pub fn restarted_since(&self, earlier: &RestartRecord) -> Option<&RuntimeProfileId> {
        (earlier.running || self.running || earlier.started != self.started)
            .then_some(self.profile.as_ref())
            .flatten()
    }
}

/// Marks a model as restarting until dropped.
pub struct RestartMark<'a> {
    runtimes: &'a TrellisRuntimes,
    model_id: String,
}

impl Drop for RestartMark<'_> {
    fn drop(&mut self) {
        if let Some(record) = self
            .runtimes
            .restarts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_mut(&self.model_id)
        {
            record.running = false;
        }
    }
}

impl TrellisRuntimes {
    pub fn new(http: ProviderHttp, policy: RestartPolicy) -> Self {
        Self {
            http,
            policy,
            slots: Mutex::new(HashMap::new()),
            lifecycles: Mutex::new(HashMap::new()),
            restarts: Mutex::new(HashMap::new()),
        }
    }

    /// Hold a profile's lifecycle: a user's serve, launch, stop or unserve of
    /// the profile and the restart after a generation each hold it for their
    /// whole operation, so none of them interleaves with a restart's stop and
    /// serve. Held for any profile; only trellis.cpp profiles restart.
    pub async fn lifecycle(&self, profile: &RuntimeProfileId) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = self
            .lifecycles
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(profile.clone())
            .or_default()
            .clone();
        lock.lock_owned().await
    }

    /// Record that a model's restart on `profile` runs until the mark drops.
    /// While it runs the model has no served row, so an unserve that names
    /// no profile finds the restart here instead.
    pub fn mark_restarting(&self, model_id: &str, profile: &RuntimeProfileId) -> RestartMark<'_> {
        let mut restarts = self.restarts.lock().unwrap_or_else(PoisonError::into_inner);
        let record = restarts.entry(model_id.to_owned()).or_default();
        record.started += 1;
        record.running = true;
        record.profile = Some(profile.clone());
        RestartMark {
            runtimes: self,
            model_id: model_id.to_owned(),
        }
    }

    /// A model's restarts so far; compare two reads to learn whether one ran
    /// in between.
    pub fn restarts_of(&self, model_id: &str) -> RestartRecord {
        self.restarts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(model_id)
            .cloned()
            .unwrap_or_default()
    }

    /// The client for a server endpoint: no proxy, no redirects, and no
    /// total deadline (generation has none, per the generation lifetime).
    pub fn client(&self, endpoint: &str) -> &reqwest::Client {
        self.http.for_url(endpoint)
    }

    pub fn policy(&self) -> &RestartPolicy {
        &self.policy
    }

    /// Admit one generation on a profile's runtime, or `None` while another
    /// generation (or the restart after one) holds it.
    pub fn try_admit(
        &self,
        profile: &RuntimeProfileId,
    ) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        let slot = self
            .slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(profile.clone())
            .or_default()
            .clone();
        slot.try_lock_owned().ok()
    }
}

/// The resident memory of a process, in bytes, when the platform reports it.
pub fn process_rss_bytes(pid: u32) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        kibibytes_field(&status, "VmRSS:")
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

fn physical_memory_bytes() -> Result<u64, String> {
    #[cfg(target_os = "linux")]
    {
        let meminfo = std::fs::read_to_string("/proc/meminfo")
            .map_err(|error| format!("the host's memory size could not be read: {error}"))?;
        kibibytes_field(&meminfo, "MemTotal:")
            .ok_or_else(|| "the host's memory size is not reported".to_string())
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err("this platform's memory size is not read by Pumas".to_string())
    }
}

/// A `Name:   1234 kB` field of a procfs status file, in bytes.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn kibibytes_field(text: &str, name: &str) -> Option<u64> {
    let line = text.lines().find(|line| line.starts_with(name))?;
    let mut words = line[name.len()..].split_whitespace();
    let value: u64 = words.next()?.parse().ok()?;
    (words.next() == Some("kB")).then_some(())?;
    value.checked_mul(1024)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_limit_comes_from_the_setting_or_half_the_host_memory() {
        let default = RestartPolicy::resolve(None, || Ok(64 << 30));
        assert_eq!(
            default.max_rss_bytes,
            Limit::Active {
                value: 32 << 30,
                source: LimitSource::Default
            }
        );
        let set = RestartPolicy::resolve(Some("8000000000"), || unreachable!());
        assert_eq!(
            set.max_rss_bytes,
            Limit::Active {
                value: 8_000_000_000,
                source: LimitSource::Setting
            }
        );
        for bad in ["0", "-1", "8GB", ""] {
            let refused = RestartPolicy::resolve(Some(bad), || Ok(64 << 30));
            assert!(
                matches!(&refused.max_rss_bytes, Limit::Unavailable(reason) if reason.contains(MAX_RSS_SETTING)),
                "{bad}"
            );
            assert_eq!(refused.restart_reason(Some(u64::MAX)), None);
        }
        let unknown = RestartPolicy::resolve(None, || Err("no meminfo".into()));
        assert_eq!(
            unknown.max_rss_bytes,
            Limit::Unavailable("no meminfo".into())
        );
    }

    #[test]
    fn a_server_above_the_limit_restarts_with_the_reason() {
        let policy = RestartPolicy::resolve(Some("9000000000"), || unreachable!());
        assert_eq!(policy.restart_reason(Some(6_600_000_000)), None);
        let reason = policy.restart_reason(Some(9_200_000_000)).unwrap();
        assert!(reason.contains("9200000000") && reason.contains(MAX_RSS_SETTING));
        assert_eq!(policy.restart_reason(None), None);
    }

    #[test]
    fn procfs_fields_are_read_in_bytes() {
        let status = "Name:\ttrellis-server\nVmHWM:\t 9182608 kB\nVmRSS:\t 6568652 kB\n";
        assert_eq!(kibibytes_field(status, "VmRSS:"), Some(6_568_652 * 1024));
        assert_eq!(kibibytes_field(status, "VmSwap:"), None);
        assert_eq!(kibibytes_field("VmRSS: 12 pages", "VmRSS:"), None);
    }

    #[tokio::test]
    async fn one_generation_at_a_time_per_profile() {
        let runtimes = TrellisRuntimes::new(
            ProviderHttp::from(reqwest::Client::new()),
            RestartPolicy::resolve(None, || Ok(1 << 30)),
        );
        let first = RuntimeProfileId::parse("trellis-a").unwrap();
        let second = RuntimeProfileId::parse("trellis-b").unwrap();
        let held = runtimes.try_admit(&first).unwrap();
        assert!(runtimes.try_admit(&first).is_none());
        assert!(runtimes.try_admit(&second).is_some());
        drop(held);
        assert!(runtimes.try_admit(&first).is_some());
    }

    #[tokio::test]
    async fn a_profile_lifecycle_is_held_by_one_operation_at_a_time() {
        let runtimes = TrellisRuntimes::new(
            ProviderHttp::from(reqwest::Client::new()),
            RestartPolicy::resolve(None, || Ok(1 << 30)),
        );
        let first = RuntimeProfileId::parse("trellis-a").unwrap();
        let second = RuntimeProfileId::parse("trellis-b").unwrap();
        let restart = runtimes.lifecycle(&first).await;
        // A user's stop of the same profile waits for the restart.
        let waiting = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            runtimes.lifecycle(&first),
        )
        .await;
        assert!(waiting.is_err());
        // Another profile is independent.
        drop(runtimes.lifecycle(&second).await);
        drop(restart);
        drop(runtimes.lifecycle(&first).await);
    }

    #[test]
    fn a_restart_is_visible_while_it_runs_and_counted_after() {
        let runtimes = TrellisRuntimes::new(
            ProviderHttp::from(reqwest::Client::new()),
            RestartPolicy::resolve(None, || Ok(1 << 30)),
        );
        let profile = RuntimeProfileId::parse("trellis-a").unwrap();
        let before = runtimes.restarts_of("mesh/model");
        assert_eq!(before, RestartRecord::default());
        assert_eq!(before.restarted_since(&before), None);
        let mark = runtimes.mark_restarting("mesh/model", &profile);
        let during = runtimes.restarts_of("mesh/model");
        assert!(during.running);
        assert_eq!(during.restarted_since(&during), Some(&profile));
        drop(mark);
        let after = runtimes.restarts_of("mesh/model");
        assert!(!after.running);
        // Running at the first read, or begun and finished between the
        // reads: either way the restart's profile is found.
        assert_eq!(after.restarted_since(&during), Some(&profile));
        assert_eq!(after.restarted_since(&before), Some(&profile));
        assert_eq!(after.restarted_since(&after), None);
    }
}
