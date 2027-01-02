//! What the owner chose for the request scheduler, and the settings each model
//! last ran with. Both are files in the launcher data.

use crate::contract::RequestSchedulerSettings;
use crate::gateway_admission::INFERENCE_IN_FLIGHT;
use crate::saved_file::Saved;
use pumas_library::models::{ModelServingConfig, RuntimeProfilesSnapshot, ServeModelRequest};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// The default read timeout of the OpenAI clients.
const MAX_WAIT_SECONDS: u32 = 10 * 60;
/// An app that crashed holds its model no longer than this.
const LONGEST_LEASE_SECONDS: u32 = 15 * 60;
/// Half of the requests the gateway admits: the other half always finds room
/// for model lists and for models that are loaded.
pub(super) const MOST_PLACES: u32 = (INFERENCE_IN_FLIGHT / 2) as u32;

/// How many requests go ahead of one that needs a loaded model to go.
const MAY_GO_AHEAD: u32 = 8;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    version: u32,
    #[serde(default)]
    pub(super) enabled: bool,
    /// Absent: the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_wait_seconds: Option<u32>,
    /// Absent: as many as may.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    places: Option<u32>,
    #[serde(default)]
    keep_free_gpu_bytes: u64,
    #[serde(default)]
    keep_free_system_bytes: u64,
    /// The endpoint keys that may have models loaded.
    #[serde(default)]
    pub(super) keys_that_load: BTreeSet<String>,
    /// The endpoint keys whose requests may be interactive.
    #[serde(default)]
    pub(super) interactive_keys: BTreeSet<String>,
    /// Models that are never unloaded, by library id.
    #[serde(default)]
    pub(super) pinned_models: BTreeSet<String>,
    /// Models that the scheduler did not load may be unloaded too.
    #[serde(default)]
    unload_all: bool,
    /// Absent: idle models stay loaded until their memory is needed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unload_idle_seconds: Option<u32>,
    /// Absent: the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    longest_lease_seconds: Option<u32>,
    /// Absent: the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    may_go_ahead: Option<u32>,
    /// How many requests may run at once at a cloud provider, by its id.
    #[serde(default)]
    provider_limits: BTreeMap<String, u32>,
}

/// Half of what the network listener admits, in all and of one key: a request
/// that waits keeps its place there.
const NETWORK_PLACES: usize = crate::network_listener::IN_FLIGHT / 2;
const NETWORK_PLACES_PER_KEY: usize = crate::network_listener::IN_FLIGHT_PER_KEY / 2;

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: Self::VERSION,
            enabled: false,
            max_wait_seconds: None,
            places: None,
            keep_free_gpu_bytes: 0,
            keep_free_system_bytes: 0,
            keys_that_load: BTreeSet::new(),
            interactive_keys: BTreeSet::new(),
            pinned_models: BTreeSet::new(),
            unload_all: false,
            unload_idle_seconds: None,
            longest_lease_seconds: None,
            may_go_ahead: None,
            provider_limits: BTreeMap::new(),
        }
    }
}

impl Saved for Settings {
    const FILE: &'static str = "request_scheduler.json";
    const VERSION: u32 = 1;
    const NAME: &'static str = "the request scheduler's settings";

    fn version(&self) -> u32 {
        self.version
    }
}

impl Settings {
    /// What applies, defaults included.
    pub(super) fn chosen(&self) -> RequestSchedulerSettings {
        RequestSchedulerSettings {
            max_wait_seconds: self.max_wait_seconds.unwrap_or(MAX_WAIT_SECONDS),
            places: self.places.unwrap_or(MOST_PLACES).min(MOST_PLACES),
            keep_free_gpu_bytes: self.keep_free_gpu_bytes,
            keep_free_system_bytes: self.keep_free_system_bytes,
            unload_all: self.unload_all,
            unload_idle_seconds: self.unload_idle_seconds,
            longest_lease_seconds: self.longest_lease_seconds.unwrap_or(LONGEST_LEASE_SECONDS),
            may_go_ahead: self.may_go_ahead.unwrap_or(MAY_GO_AHEAD),
            provider_limits: self.provider_limits.clone(),
        }
    }

    pub(super) fn choose(&mut self, chosen: RequestSchedulerSettings) -> Result<(), String> {
        if chosen.max_wait_seconds == 0 {
            return Err("requests must be allowed to wait at least one second".into());
        }
        if !(1..=MOST_PLACES).contains(&chosen.places) {
            return Err(format!(
                "from 1 to {MOST_PLACES} requests can be allowed to wait; the gateway keeps the rest of its connections for requests that do not"
            ));
        }
        if chosen.unload_idle_seconds == Some(0) || chosen.longest_lease_seconds == 0 {
            return Err("these times must be at least one second".into());
        }
        if chosen.provider_limits.values().any(|limit| *limit == 0) {
            return Err(
                "a provider's limit must be at least one request; turn the provider off to send it none"
                    .into(),
            );
        }
        self.provider_limits = chosen.provider_limits;
        self.unload_all = chosen.unload_all;
        self.may_go_ahead = (chosen.may_go_ahead != MAY_GO_AHEAD).then_some(chosen.may_go_ahead);
        self.unload_idle_seconds = chosen.unload_idle_seconds;
        self.longest_lease_seconds = (chosen.longest_lease_seconds != LONGEST_LEASE_SECONDS)
            .then_some(chosen.longest_lease_seconds);
        self.max_wait_seconds =
            (chosen.max_wait_seconds != MAX_WAIT_SECONDS).then_some(chosen.max_wait_seconds);
        self.places = (chosen.places != MOST_PLACES).then_some(chosen.places);
        self.keep_free_gpu_bytes = chosen.keep_free_gpu_bytes;
        self.keep_free_system_bytes = chosen.keep_free_system_bytes;
        Ok(())
    }

    /// The keys that may have models loaded, while scheduling is on.
    pub(super) fn may_load(&self) -> Option<BTreeSet<String>> {
        self.enabled.then(|| self.keys_that_load.clone())
    }

    /// For the rules. When no key can have a model loaded, the owner need not
    /// leave places to anyone.
    pub(super) fn rules(&self) -> pumas_scheduler::Settings {
        let chosen = self.chosen();
        let places = chosen.places as usize;
        pumas_scheduler::Settings {
            max_wait: u64::from(chosen.max_wait_seconds) * 1000,
            places,
            places_per_caller: places.div_ceil(2),
            places_of_owner: match self.keys_that_load.is_empty() {
                true => places,
                false => places.div_ceil(2),
            },
            network_places: NETWORK_PLACES,
            network_places_per_caller: NETWORK_PLACES_PER_KEY,
            keep_free: pumas_scheduler::Memory {
                gpu: Some(chosen.keep_free_gpu_bytes),
                system: Some(chosen.keep_free_system_bytes),
            },
            pinned: self.pinned_models.clone(),
            unload_all: chosen.unload_all,
            unload_idle_after: chosen
                .unload_idle_seconds
                .filter(|_| self.enabled)
                .map(|seconds| u64::from(seconds) * 1000),
            longest_lease: u64::from(chosen.longest_lease_seconds) * 1000,
            may_go_ahead: chosen.may_go_ahead,
            provider_limits: (chosen.provider_limits.into_iter())
                .map(|(provider, limit)| (provider, limit as usize))
                .collect(),
        }
    }
}

/// A successful start.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Run {
    pub(super) model_id: String,
    pub(super) config: ModelServingConfig,
    /// RFC 3339.
    pub(super) started_at: String,
    pub(super) load_ms: u64,
}

/// The last successful start of each model on each runtime profile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Runs {
    version: u32,
    /// Latest first.
    runs: Vec<Run>,
}

impl Default for Runs {
    fn default() -> Self {
        Self {
            version: Self::VERSION,
            runs: Vec::new(),
        }
    }
}

impl Saved for Runs {
    const FILE: &'static str = "model_runs.json";
    const VERSION: u32 = 1;
    const NAME: &'static str = "the settings models last ran with";

    fn version(&self) -> u32 {
        self.version
    }
}

impl Runs {
    pub(super) fn all(&self) -> &[Run] {
        &self.runs
    }

    pub(super) fn record(&mut self, request: ServeModelRequest, load_ms: u64) {
        self.forget(&request.model_id, request.config.profile_id.as_str());
        let run = Run {
            model_id: request.model_id,
            config: request.config,
            started_at: chrono::Utc::now().to_rfc3339(),
            load_ms,
        };
        self.runs.insert(0, run);
    }

    /// Whether there was one.
    pub(super) fn forget(&mut self, model_id: &str, profile_id: &str) -> bool {
        let before = self.runs.len();
        self.runs.retain(|run| {
            (run.model_id.as_str(), run.config.profile_id.as_str()) != (model_id, profile_id)
        });
        self.runs.len() < before
    }

    /// The latest run of each model on a profile that still exists, and that is
    /// `profile` when one is given.
    pub(super) fn usable<'a>(
        &'a self,
        profiles: &'a RuntimeProfilesSnapshot,
        profile: Option<&'a str>,
    ) -> impl Iterator<Item = &'a Run> {
        let mut seen = BTreeSet::new();
        self.runs.iter().filter(move |run| {
            let config = &run.config;
            profile.is_none_or(|profile| config.profile_id.as_str() == profile)
                && profiles.profiles.iter().any(|profile| {
                    profile.profile_id == config.profile_id
                        && profile.provider == config.provider
                        && profile.enabled
                })
                && seen.insert(run.model_id.as_str())
        })
    }
}
