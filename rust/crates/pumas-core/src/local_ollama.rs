//! What is left of the local Ollama Pumas installed, started and served
//! through until v0.9.0 (removed in v0.10.0, ADR 0018 section 11).
//!
//! Ollama's models now come from Ollama Cloud, a remote provider
//! ([`crate::remote_providers`]), and local GGUF files run on llama.cpp. This
//! module is what an upgraded install needs and nothing else:
//!
//! - one reason ([`REMOVED_REASON`]) for every refused call, profile and
//!   route that still names the retired `ollama` provider;
//! - stopping, once, an Ollama that an earlier Pumas launched and recorded
//!   ([`stop_recorded_processes`]); any other Ollama is left alone;
//! - what the install still holds: Pumas's own `ollama-versions` and where
//!   Ollama keeps its models, each with its size. Pumas removes neither by
//!   itself; [`remove_installed_versions`] runs only when a person asks;
//! - a llama.cpp proposal for each model that was served through Ollama,
//!   which the person accepts or declines.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use crate::metadata::{atomic_read_json, atomic_write_json};
use crate::models::{
    RuntimeEndpointUrl, RuntimeManagementMode, RuntimePort, RuntimeProfileConfig, RuntimeProfileId,
    RuntimeProviderId, RuntimeProviderMode,
};
use crate::platform::process_identity::{read_record, verify, IdentityCheck, PidRecord};
use crate::platform::{terminate_recorded_process, RecordedStop};
use crate::{PumasError, Result};

/// Why anything that names local Ollama is refused.
pub const REMOVED_REASON: &str = "Pumas no longer runs a local Ollama (removed in v0.10.0). Run \
     the model with another engine such as llama.cpp, or use Ollama Cloud under cloud models. \
     Your models and Ollama's own files were not changed.";

/// The app id local Ollama had.
pub const APP_ID: &str = "ollama";

const VERSIONS_DIR: &str = "ollama-versions";
const STOP_TIMEOUT_MS: u64 = 5000;

/// The refusal of a request that names local Ollama.
pub fn refusal() -> PumasError {
    PumasError::InvalidParams {
        message: REMOVED_REASON.to_string(),
    }
}

/// Files on disk Pumas reports and leaves alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct LocalOllamaFiles {
    pub path: String,
    /// Bytes of the files under `path`; symbolic links are not followed.
    pub bytes: u64,
    /// The installed versions, for Pumas's own folder; empty for Ollama's.
    pub versions: Vec<String>,
}

/// An Ollama process an earlier Pumas recorded, and what became of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct LocalOllamaProcess {
    pub pid: Option<u32>,
    pub stopped: bool,
    /// Why a process was left running; absent when it was stopped.
    pub reason: Option<String>,
}

/// What the person has seen and what the first start did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RemovalState {
    #[serde(default)]
    pub acknowledged: bool,
    #[serde(default)]
    pub processes: Vec<LocalOllamaProcess>,
}

impl RemovalState {
    fn path(launcher_root: &Path) -> PathBuf {
        launcher_root
            .join("launcher-data")
            .join("metadata")
            .join("local-ollama-removal.json")
    }

    pub(crate) fn load(launcher_root: &Path) -> Result<Self> {
        Ok(atomic_read_json(&Self::path(launcher_root))?.unwrap_or_default())
    }

    fn save(&self, launcher_root: &Path) -> Result<()> {
        atomic_write_json(&Self::path(launcher_root), self, false)
    }
}

/// Records that the person has read the notice.
pub(crate) fn acknowledge(launcher_root: &Path) -> Result<()> {
    let mut state = RemovalState::load(launcher_root)?;
    if state.acknowledged {
        return Ok(());
    }
    state.acknowledged = true;
    state.save(launcher_root)
}

/// The profile every install before v0.10.0 was given, Ollama used or not.
pub(crate) fn is_untouched_seed(profile: &RuntimeProfileConfig) -> bool {
    let Ok(profile_id) = RuntimeProfileId::parse("ollama-default") else {
        return false;
    };
    *profile
        == RuntimeProfileConfig {
            endpoint_url: RuntimeEndpointUrl::parse("http://127.0.0.1:11434").ok(),
            port: RuntimePort::parse(11434).ok(),
            ..RuntimeProfileConfig::managed(
                profile_id,
                RuntimeProviderId::Ollama,
                RuntimeProviderMode::OllamaServe,
                "Ollama Default",
            )
        }
}

/// The first profile that can still run something.
pub(crate) fn first_supported_profile(
    profiles: &[RuntimeProfileConfig],
) -> Option<RuntimeProfileId> {
    profiles
        .iter()
        .find(|profile| profile.provider != RuntimeProviderId::Ollama)
        .map(|profile| profile.profile_id.clone())
}

/// Every PID file an earlier Pumas could have recorded an Ollama in: one per
/// installed version, and one per managed profile.
fn pid_files(launcher_root: &Path) -> Vec<PathBuf> {
    let profiles = launcher_root
        .join("launcher-data")
        .join("runtime-profiles")
        .join(APP_ID);
    [
        (launcher_root.join(VERSIONS_DIR), "ollama.pid"),
        (profiles, "runtime.pid"),
    ]
    .into_iter()
    .flat_map(|(dir, file)| {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(move |entry| entry.path().join(file))
    })
    .collect()
}

/// Stops each Ollama an earlier Pumas launched and still runs, and records
/// it. Only a process whose recorded identity matches the live one is
/// signalled: an Ollama the person started, a reused PID or a PID file with
/// no identity is left running. No file is removed. Blocking.
pub(crate) fn stop_recorded_processes(launcher_root: &Path) -> Result<Vec<LocalOllamaProcess>> {
    let mut processes = Vec::new();
    for pid_file in pid_files(launcher_root) {
        let process = match read_record(&pid_file) {
            Ok(None) => continue,
            // Nothing proves whose PID this is, so it is neither signalled
            // nor reported: it is most likely left from an earlier boot.
            Ok(Some(PidRecord::Unverified { pid, reason })) => {
                tracing::info!(?pid_file, ?pid, %reason, "Left an unproven Ollama PID alone");
                continue;
            }
            Ok(Some(PidRecord::Verified(identity))) => {
                let left_running = |reason: String| LocalOllamaProcess {
                    pid: Some(identity.pid),
                    stopped: false,
                    reason: Some(reason),
                };
                match terminate_recorded_process(&identity, STOP_TIMEOUT_MS) {
                    Ok(RecordedStop::AlreadyGone { .. }) => continue,
                    Ok(RecordedStop::Stopped) => LocalOllamaProcess {
                        pid: Some(identity.pid),
                        stopped: true,
                        reason: None,
                    },
                    Ok(RecordedStop::Refused { reason }) => left_running(reason),
                    Err(error) => left_running(error.to_string()),
                }
            }
            Err(error) => {
                tracing::warn!(?pid_file, %error, "An Ollama PID record is unreadable");
                continue;
            }
        };
        tracing::info!(?process, "Local Ollama was removed from Pumas");
        processes.push(process);
    }
    if !processes.is_empty() {
        let mut state = RemovalState::load(launcher_root)?;
        state.processes = processes.clone();
        state.save(launcher_root)?;
    }
    Ok(processes)
}

/// Bytes of the regular files under `path`, without following links.
fn directory_bytes(path: &Path) -> u64 {
    WalkDir::new(path)
        .into_iter()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_file())
        .filter_map(|entry| entry.metadata().ok())
        .map(|metadata| metadata.len())
        .sum()
}

/// The Ollama versions Pumas installed, when any are left. Blocking.
pub(crate) fn installed_versions(launcher_root: &Path) -> Option<LocalOllamaFiles> {
    let path = launcher_root.join(VERSIONS_DIR);
    let mut versions: Vec<String> = std::fs::read_dir(&path)
        .ok()?
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    if versions.is_empty() {
        return None;
    }
    versions.sort();
    Some(LocalOllamaFiles {
        path: path.to_string_lossy().into_owned(),
        bytes: directory_bytes(&path),
        versions,
    })
}

/// Where Ollama keeps its models: `OLLAMA_MODELS`, else `~/.ollama/models`.
pub(crate) fn model_store_path(
    configured: Option<OsString>,
    home: Option<PathBuf>,
) -> Option<PathBuf> {
    configured
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.map(|home| home.join(".ollama").join("models")))
}

/// [`model_store_path`] of this process.
pub(crate) fn this_model_store_path() -> Option<PathBuf> {
    model_store_path(std::env::var_os("OLLAMA_MODELS"), dirs::home_dir())
}

/// Ollama's model store, when it exists. Blocking.
pub(crate) fn model_store(path: Option<PathBuf>) -> Option<LocalOllamaFiles> {
    let path = path.filter(|path| path.is_dir())?;
    Some(LocalOllamaFiles {
        bytes: directory_bytes(&path),
        path: path.to_string_lossy().into_owned(),
        versions: Vec::new(),
    })
}

/// Removes the Ollama versions Pumas installed, because the person asked.
/// Refused while one of them still runs, when the folder is a link, and when
/// Ollama's models are kept inside it. Returns the bytes freed. The
/// `.active-version` marker stays: it is llama.cpp's too. Blocking.
pub(crate) fn remove_installed_versions(
    launcher_root: &Path,
    model_store: Option<&Path>,
) -> Result<u64> {
    let refuse = |message: String| Err(PumasError::InvalidParams { message });
    let path = launcher_root.join(VERSIONS_DIR);
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(PumasError::io_with_path(error, &path)),
    };
    if !metadata.is_dir() {
        return refuse(format!(
            "{} is a link to another folder, so Pumas did not remove it; remove it yourself if \
             you no longer need it",
            path.display()
        ));
    }
    if let Some(store) = model_store {
        let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        if real(store).starts_with(real(&path)) {
            return refuse(format!(
                "Ollama keeps its models inside this folder ({}), so Pumas did not remove it",
                store.display()
            ));
        }
    }
    for pid_file in pid_files(launcher_root) {
        let Ok(Some(PidRecord::Verified(identity))) = read_record(&pid_file) else {
            continue;
        };
        if !matches!(verify(&identity), IdentityCheck::Gone { .. }) {
            return refuse(format!(
                "an Ollama from this folder is still running (process {}); stop it, then try \
                 again",
                identity.pid
            ));
        }
    }
    let bytes = directory_bytes(&path);
    std::fs::remove_dir_all(&path).map_err(|error| PumasError::io_with_path(error, &path))?;
    Ok(bytes)
}

/// An old Ollama profile. It is kept, refuses to start, and goes when the
/// person deletes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct RetiredOllamaProfile {
    pub profile_id: RuntimeProfileId,
    pub name: String,
    pub management_mode: RuntimeManagementMode,
    pub endpoint_url: Option<RuntimeEndpointUrl>,
}

/// Whether a model that was served through Ollama can move to llama.cpp.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum OllamaProposalState {
    /// llama.cpp is installed and runs the model.
    Ready,
    /// llama.cpp runs the model once it is installed.
    NeedsLlamaCpp,
    /// llama.cpp cannot run the model; `reason` says why.
    Unavailable,
}

/// One model that was served through Ollama, and the llama.cpp preset
/// proposed for it: the same device, the same scheduling settings and the
/// same name for clients. Nothing changes until it is accepted.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct OllamaServingProposal {
    pub model_id: String,
    pub model_name: String,
    /// The Ollama profile the model was served on, when it is still there.
    pub ollama_profile_id: Option<RuntimeProfileId>,
    /// The name clients called the model by, kept on llama.cpp.
    pub model_alias: String,
    pub state: OllamaProposalState,
    /// What stands in the way; absent when `state` is `ready`.
    pub reason: Option<String>,
    /// The llama.cpp preset accepting uses, an existing one that matches or
    /// a new one; absent when `state` is `unavailable`.
    pub llama_cpp_profile: Option<RuntimeProfileConfig>,
    /// Whether accepting adds `llama_cpp_profile`.
    pub creates_profile: bool,
    /// The names of the engines that can run the model.
    pub runnable_engines: Vec<String>,
}

/// Everything an upgraded install shows about the removal.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct LocalOllamaRemoval {
    /// Whether this install used local Ollama: a version is installed, a
    /// model was routed to it, or an Ollama profile was made or changed. The
    /// profile every install was given does not count.
    pub was_used: bool,
    /// Whether the person has dismissed the notice.
    pub acknowledged: bool,
    pub reason: String,
    pub profiles: Vec<RetiredOllamaProfile>,
    pub proposals: Vec<OllamaServingProposal>,
    /// The Ollama versions Pumas installed, which it offers to remove.
    pub installed_versions: Option<LocalOllamaFiles>,
    /// Ollama's own models, which Pumas never removes.
    pub model_store: Option<LocalOllamaFiles>,
    /// Ollama processes an earlier Pumas started, found at the first start.
    pub processes: Vec<LocalOllamaProcess>,
}

#[cfg(test)]
#[path = "local_ollama_tests.rs"]
mod tests;
