//! Desktop requests and replies for runtime profiles, serving, the
//! removed local Ollama, plugins and runtime versions.
//!
//! Each params type is the one its handler deserializes and each outcome the
//! one its handler serializes. The handlers sit behind `inference-plugins`;
//! these declarations do not, so the desktop contract export (built without
//! plugins) sees them. Params accept their legacy camelCase aliases; the
//! exported declaration names the canonical snake_case spelling.

use pumas_library::local_ollama::LocalOllamaRemoval;
use pumas_library::models::{
    ModelRuntimeRoute, RuntimeProfileConfig, RuntimeProfileId, RuntimeProviderId,
    ServeModelRequest, UnserveModelRequest,
};
use pumas_library::PluginConfig;
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Runtime profiles
// ---------------------------------------------------------------------------

/// `upsert_runtime_profile` request.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct UpsertRuntimeProfileParams {
    pub(crate) profile: RuntimeProfileConfig,
}

/// `delete_runtime_profile` request.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct DeleteRuntimeProfileParams {
    pub(crate) profile_id: RuntimeProfileId,
}

/// `set_model_runtime_route` request.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct SetModelRuntimeRouteParams {
    pub(crate) route: ModelRuntimeRoute,
}

/// `clear_model_runtime_route` request.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ClearModelRuntimeRouteParams {
    pub(crate) provider: RuntimeProviderId,
    pub(crate) model_id: String,
}

/// `launch_runtime_profile` request. `tag` overrides the profile's runtime
/// version; `model_id` names the model a dedicated runtime serves.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct LaunchRuntimeProfileParams {
    pub(crate) profile_id: RuntimeProfileId,
    #[serde(default)]
    pub(crate) tag: Option<String>,
    #[serde(default)]
    pub(crate) model_id: Option<String>,
}

/// `stop_runtime_profile` request.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct StopRuntimeProfileParams {
    pub(crate) profile_id: RuntimeProfileId,
}

/// `stop_runtime_profile` reply: whether a running profile was stopped.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RuntimeProfileStopOutcome {
    pub(crate) success: bool,
}

// ---------------------------------------------------------------------------
// User-directed serving
// ---------------------------------------------------------------------------

/// `validate_model_serving_config` request.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ValidateModelServingConfigParams {
    pub(crate) request: ServeModelRequest,
}

/// `serve_model` request.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ServeModelParams {
    pub(crate) request: ServeModelRequest,
}

/// `unserve_model` request.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct UnserveModelParams {
    pub(crate) request: UnserveModelRequest,
}

// ---------------------------------------------------------------------------
// The removed local Ollama
// ---------------------------------------------------------------------------

/// A request that takes no parameters.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NoParams {}

/// `get_local_ollama_removal` reply: what an install that used local Ollama
/// is told and offered.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct LocalOllamaRemovalOutcome {
    success: bool,
    removal: LocalOllamaRemoval,
}

impl LocalOllamaRemovalOutcome {
    pub(crate) fn new(removal: LocalOllamaRemoval) -> Self {
        Self {
            success: true,
            removal,
        }
    }
}

/// `accept_local_ollama_proposal` request.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct AcceptLocalOllamaProposalParams {
    #[serde(alias = "modelId")]
    pub(crate) model_id: String,
}

/// `remove_local_ollama_versions` request. It deletes the Ollama versions
/// Pumas installed, so `confirm` must be `true`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RemoveLocalOllamaVersionsParams {
    #[serde(default)]
    pub(crate) confirm: bool,
}

/// `remove_local_ollama_versions` reply.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct LocalOllamaVersionsRemovedOutcome {
    success: bool,
    freed_bytes: u64,
}

impl LocalOllamaVersionsRemovedOutcome {
    pub(crate) fn new(freed_bytes: u64) -> Self {
        Self {
            success: true,
            freed_bytes,
        }
    }
}

// ---------------------------------------------------------------------------
// Plugins
// ---------------------------------------------------------------------------

/// `get_plugins` reply: the enabled plugin manifests.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct PluginsOutcome {
    success: bool,
    plugins: Vec<PluginConfig>,
}

impl PluginsOutcome {
    pub(crate) fn new(plugins: Vec<PluginConfig>) -> Self {
        Self {
            success: true,
            plugins,
        }
    }
}

// ---------------------------------------------------------------------------
// Runtime versions
// ---------------------------------------------------------------------------

/// Request of a runtime-version method that names only its runtime app:
/// `get_installed_versions`, `get_active_version`, `get_default_version`,
/// `cancel_installation`, `get_installation_progress`, `get_version_status`,
/// `get_github_cache_status` and `open_active_install`.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RuntimeAppParams {
    #[serde(alias = "appId")]
    pub(crate) app_id: String,
}

/// `get_available_versions` request. `force_refresh` bypasses the cached
/// release list.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct GetAvailableVersionsParams {
    #[serde(alias = "appId")]
    pub(crate) app_id: String,
    #[serde(default, alias = "forceRefresh")]
    pub(crate) force_refresh: bool,
}

/// Request of a runtime-version method about one version: `remove_version`
/// and `get_version_info`.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RuntimeVersionParams {
    #[serde(alias = "appId")]
    pub(crate) app_id: String,
    pub(crate) tag: String,
}

/// `calculate_release_size` request. `archive_size` is the release archive's
/// size in bytes when known; `requirements` lists the release's Python
/// requirements to size.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct CalculateReleaseSizeParams {
    pub(crate) tag: String,
    #[serde(default, alias = "archiveSize")]
    pub(crate) archive_size: u64,
    #[serde(default)]
    pub(crate) requirements: Option<Vec<String>>,
}
