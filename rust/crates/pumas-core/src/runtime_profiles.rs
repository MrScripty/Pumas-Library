//! Provider-neutral runtime profile service contracts.

#[path = "runtime_profiles/default_seed.rs"]
mod default_seed;
pub use default_seed::{DeviceModeSupport, InstalledRuntime};
#[path = "runtime_profiles/launch_specs.rs"]
mod launch_specs;
pub(crate) use launch_specs::{hide_gpus_for_cpu, CPU_HIDDEN_DEVICE_VARIABLES};
#[path = "runtime_profiles/launch_strategy.rs"]
mod launch_strategy;
pub(crate) mod llama_cpp_placement;
pub(crate) use launch_specs::{
    llama_cpp_cpu_moe_layers_arg, llama_cpp_device_selection_args, llama_cpp_gpu_layers_arg,
};
#[path = "runtime_profiles/mmproj.rs"]
pub(crate) mod mmproj;
#[path = "runtime_profiles/process_owner.rs"]
mod process_owner;
#[path = "runtime_profiles/router_model_operation.rs"]
mod router_model_operation;
#[path = "runtime_profiles/router_observer.rs"]
pub(crate) mod router_observer;
pub use router_model_operation::OwnedRouterModelOperation;
pub use router_observer::ROUTER_OBSERVATION_RETRY_AFTER;
#[path = "runtime_profiles/route_config.rs"]
mod route_config;
#[path = "runtime_profiles/torch_sidecar.rs"]
pub mod torch_sidecar;
pub(crate) use process_owner::RuntimeProfileProcessOwner;
pub use process_owner::{OwnedRuntimeProfileLaunchReceipt, OwnedRuntimeProfileObservation};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use crate::index::ModelRecord;
use crate::metadata::atomic_write_json;
use crate::model_library::ModelLibrary;
use crate::models::{
    ModelRuntimeRoute, RuntimeDeviceMode, RuntimeDeviceSettings, RuntimeEndpointUrl,
    RuntimeLifecycleState, RuntimeManagementMode, RuntimePort, RuntimeProfileConfig,
    RuntimeProfileEvent, RuntimeProfileEventKind, RuntimeProfileId, RuntimeProfileMutationResponse,
    RuntimeProfileStatus, RuntimeProfileUpdateFeed, RuntimeProfileUpdateFeedResponse,
    RuntimeProfilesConfigFile, RuntimeProfilesSnapshot, RuntimeProfilesSnapshotResponse,
    RuntimeProviderId, RuntimeProviderMode,
};
use crate::providers::{ExecutableArtifactFormat, ProviderBehavior, ProviderRegistry};
use crate::{PumasError, Result};
use tokio::sync::broadcast;

use launch_specs::derive_managed_profile_launch_specs;
#[cfg(feature = "onnx-runtime")]
pub(crate) use launch_specs::onnx_host_executable;
pub use launch_specs::{
    generated_artifacts_dir, managed_runtime_dir, new_generated_artifact_id, onnx_device_mode_arg,
    parse_onnx_device_mode, register_onnx_host_executable, torch_api_token,
    GENERATED_ARTIFACTS_DIR_NAME, GENERATED_ARTIFACTS_STAGING_DIR_NAME, TORCH_API_TOKEN_HEADER,
    TORCH_OUTPUT_ROOT_ENV,
};
pub(crate) use launch_specs::{torch_model_roots, TORCH_MODEL_ROOTS_ENV};
pub use launch_strategy::{
    RuntimeProfileBinaryLaunchKind, RuntimeProfileInProcessRuntimeKind,
    RuntimeProfileLaunchStrategy,
};
use route_config::{load_or_initialize_config, validate_model_route};
pub use torch_sidecar::{
    materialize_torch_sidecar_async, prepare_torch_sidecar, prepare_torch_sidecar_blocking,
    torch_sidecar_dir, torch_sidecar_entry,
};

const RUNTIME_PROFILE_EVENT_RETAIN_LIMIT: usize = 256;
const RUNTIME_PROFILE_UPDATE_CHANNEL_CAPACITY: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct RuntimeProviderCapabilities {
    pub provider: RuntimeProviderId,
    pub provider_modes: Vec<RuntimeProviderMode>,
    pub device_modes: Vec<RuntimeDeviceMode>,
    pub supports_managed_profiles: bool,
    pub supports_external_profiles: bool,
    pub supports_model_catalog: bool,
    pub supports_dedicated_model_processes: bool,
}

impl RuntimeProviderCapabilities {
    pub fn from_behavior(behavior: &ProviderBehavior) -> Self {
        Self {
            provider: behavior.provider,
            provider_modes: behavior.provider_modes.clone(),
            device_modes: behavior.device_modes.clone(),
            supports_managed_profiles: behavior.supports_managed_profiles,
            supports_external_profiles: behavior.supports_external_profiles,
            supports_model_catalog: behavior.supports_model_catalog,
            supports_dedicated_model_processes: behavior.supports_dedicated_model_processes,
        }
    }

    pub fn ollama() -> Self {
        Self::from_behavior(&ProviderBehavior::ollama())
    }

    pub fn llama_cpp() -> Self {
        Self::from_behavior(&ProviderBehavior::llama_cpp())
    }
}

#[async_trait]
pub trait RuntimeProviderAdapter: Send + Sync {
    fn provider(&self) -> RuntimeProviderId;
    fn capabilities(&self) -> RuntimeProviderCapabilities;
    async fn validate_profile(&self, profile: &RuntimeProfileConfig) -> Result<()>;
}

#[derive(Clone)]
pub struct RuntimeProviderAdapters {
    adapters: Arc<HashMap<RuntimeProviderId, Arc<dyn RuntimeProviderAdapter>>>,
}

/// One provider's adapter as ADR 0014 phase 1 derives it: capabilities from
/// the provider's projected behavior (its manifest), and the profile refusals
/// it keeps as code, keyed by the plugin id, with unchanged messages, until a
/// generic access rule covers them.
struct DerivedRuntimeProviderAdapter {
    capabilities: RuntimeProviderCapabilities,
    provider: RuntimeProviderId,
    refusals: Arc<dyn RuntimeProviderAdapter>,
}

#[async_trait]
impl RuntimeProviderAdapter for DerivedRuntimeProviderAdapter {
    fn provider(&self) -> RuntimeProviderId {
        self.provider
    }

    fn capabilities(&self) -> RuntimeProviderCapabilities {
        self.capabilities.clone()
    }

    async fn validate_profile(&self, profile: &RuntimeProfileConfig) -> Result<()> {
        self.refusals.validate_profile(profile).await
    }
}

/// The `validate_profile` refusals each plugin keeps as code, keyed by its
/// plugin id.
fn profile_refusals(plugin: &crate::plugins::PluginId) -> Option<Arc<dyn RuntimeProviderAdapter>> {
    Some(match plugin.as_str() {
        "ollama" => Arc::new(OllamaRuntimeProviderAdapter),
        "llama_cpp" => Arc::new(LlamaCppRuntimeProviderAdapter),
        "onnx_runtime" => Arc::new(OnnxRuntimeProviderAdapter),
        "torch" => Arc::new(TorchRuntimeProviderAdapter),
        "trellis_cpp" => Arc::new(TrellisCppRuntimeProviderAdapter),
        "sd_cpp" => Arc::new(SdCppRuntimeProviderAdapter),
        "strata" => Arc::new(StrataRuntimeProviderAdapter),
        "basalt" => Arc::new(BasaltRuntimeProviderAdapter),
        _ => return None,
    })
}

impl RuntimeProviderAdapters {
    /// The adapter of each provider in `providers` (the projection of the
    /// plugin registry): its capabilities from its behavior, its profile
    /// refusals from code keyed by plugin id. A provider without such code is
    /// left out and its profiles are refused as unsupported.
    pub fn for_providers(providers: &crate::providers::ProviderRegistry) -> Self {
        Self::from_adapters(providers.providers().into_iter().filter_map(|behavior| {
            let plugin = crate::plugins::PluginId::from(behavior.provider);
            let refusals = profile_refusals(&plugin).or_else(|| {
                // Tier 1 servers share one refusal set, from their behavior.
                (behavior.serving_adapter_kind
                    == crate::providers::ProviderServingAdapterKind::OpenAiCompatible)
                    .then(|| {
                        Arc::new(OpenAiServerProviderAdapter {
                            behavior: behavior.clone(),
                        }) as Arc<dyn RuntimeProviderAdapter>
                    })
            })?;
            Some(Arc::new(DerivedRuntimeProviderAdapter {
                capabilities: RuntimeProviderCapabilities::from_behavior(behavior),
                provider: behavior.provider,
                refusals,
            }) as Arc<dyn RuntimeProviderAdapter>)
        }))
    }

    /// Deprecated (ADR 0014): use [`Self::for_providers`] with the projected
    /// plugin registry. Kept for library consumers until phase 5.
    pub fn builtin() -> Self {
        let mut adapters: Vec<Arc<dyn RuntimeProviderAdapter>> = vec![
            Arc::new(OllamaRuntimeProviderAdapter),
            Arc::new(LlamaCppRuntimeProviderAdapter),
            Arc::new(OnnxRuntimeProviderAdapter),
            Arc::new(TorchRuntimeProviderAdapter),
            Arc::new(TrellisCppRuntimeProviderAdapter),
            Arc::new(SdCppRuntimeProviderAdapter),
            Arc::new(StrataRuntimeProviderAdapter),
        ];
        if crate::basalt_distribution::available() {
            adapters.push(Arc::new(BasaltRuntimeProviderAdapter));
        }
        Self::from_adapters(adapters)
    }

    pub fn from_adapters(
        adapters: impl IntoIterator<Item = Arc<dyn RuntimeProviderAdapter>>,
    ) -> Self {
        let adapters = adapters
            .into_iter()
            .map(|adapter| (adapter.provider(), adapter))
            .collect();
        Self {
            adapters: Arc::new(adapters),
        }
    }

    async fn validate_profile(&self, profile: &RuntimeProfileConfig) -> Result<()> {
        let Some(adapter) = self.adapters.get(&profile.provider) else {
            return Err(PumasError::InvalidParams {
                message: "runtime profile provider adapter is not registered".to_string(),
            });
        };
        adapter.validate_profile(profile).await
    }
}

impl fmt::Debug for RuntimeProviderAdapters {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RuntimeProviderAdapters")
            .field("providers", &self.adapters.keys().collect::<Vec<_>>())
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct LlamaCppRouterCatalog {
    pub entries: Vec<LlamaCppRouterCatalogEntry>,
    pub preset_ini: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct LlamaCppRouterCatalogEntry {
    pub model_id: String,
    pub alias: String,
    pub model_type: String,
    pub model_path: PathBuf,
}

impl LlamaCppRouterCatalog {
    fn from_entries(mut entries: Vec<LlamaCppRouterCatalogEntry>) -> Result<Self> {
        entries.sort_by(|left, right| {
            left.model_id
                .cmp(&right.model_id)
                .then_with(|| left.model_path.cmp(&right.model_path))
        });
        let preset_ini = build_llama_cpp_router_preset_ini(&entries)?;
        Ok(Self {
            entries,
            preset_ini,
        })
    }
}

pub async fn generate_llama_cpp_router_catalog(
    library: Arc<ModelLibrary>,
) -> Result<LlamaCppRouterCatalog> {
    let records = library.list_models().await?;
    tokio::task::spawn_blocking(move || {
        let mut entries = Vec::new();
        for record in records {
            if let Some(entry) = llama_cpp_router_catalog_entry_for_record(&library, &record) {
                entries.push(entry);
            }
        }
        LlamaCppRouterCatalog::from_entries(entries)
    })
    .await
    .map_err(|err| {
        PumasError::Other(format!(
            "Failed to join llama.cpp router catalog generation task: {err}"
        ))
    })?
}

fn llama_cpp_router_catalog_entry_for_record(
    library: &ModelLibrary,
    record: &ModelRecord,
) -> Option<LlamaCppRouterCatalogEntry> {
    if record.id.is_empty()
        || record.id == "*"
        || record.id.trim() != record.id
        || record.id.contains(['[', ']', '\r', '\n'])
    {
        return None;
    }
    let (format, model_path) = executable_artifact_for_record(library, record)?;
    if format != ExecutableArtifactFormat::Gguf {
        return None;
    }
    if model_path.to_string_lossy().contains(['\r', '\n']) {
        return None;
    }

    Some(LlamaCppRouterCatalogEntry {
        model_id: record.id.clone(),
        alias: record.id.clone(),
        model_type: record.model_type.clone(),
        model_path,
    })
}

fn executable_artifact_for_record(
    library: &ModelLibrary,
    record: &ModelRecord,
) -> Option<(ExecutableArtifactFormat, PathBuf)> {
    let model_path = library.get_primary_model_file(&record.id)?;
    let format = ExecutableArtifactFormat::from_path(&model_path)?;
    Some((format, model_path))
}

/// The model's weights have one local multimodal projector beside them, the
/// file llama.cpp derives image, audio and video input from.
pub fn llama_cpp_model_has_projector(model_path: &Path) -> bool {
    matches!(mmproj::resolve_sibling_mmproj(model_path), Ok(Some(_)))
}

/// How llama.cpp must serve a model, derived from its library model type and
/// GGUF facts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LlamaCppServingMode {
    Generation,
    Embedding,
    Reranking,
    /// A non-causal decision model (Laya, ModernBERT). llama.cpp enables its
    /// pooled embedding path itself; Pumas only sizes the micro-batch.
    PooledDecision,
}

/// Pooled-session input length used when the profile serves no explicit
/// context. It is a startup default, not a request limit: a served context
/// replaces it. The trained context cannot be the default, because llama.cpp
/// reserves compute memory for the whole micro-batch at startup and current
/// embedders train on 256K tokens (a 202 GB reservation for a 4B model).
const LLAMA_CPP_DEFAULT_POOLED_INPUT_TOKENS: u64 = 8192;

/// Tokens one pooled (non-causal) input may span. llama.cpp evaluates a whole
/// embedding, reranking or non-causal decision input inside one micro-batch,
/// so the micro-batch must hold the longest input the session accepts: the
/// served context when one is set, otherwise the default above, never more
/// than the model's trained context from its GGUF header. A longer input is
/// refused by llama.cpp with a reason that reaches the caller.
fn pooled_batch_tokens(model_path: &Path, served_context: Option<u32>) -> u64 {
    let wanted = served_context
        .map(u64::from)
        .filter(|tokens| *tokens > 0)
        .unwrap_or(LLAMA_CPP_DEFAULT_POOLED_INPUT_TOKENS);
    crate::model_library::gguf_serving_facts(model_path)
        .and_then(|facts| facts.context_length)
        .map_or(wanted, |trained| wanted.min(trained))
}

impl LlamaCppServingMode {
    /// Causal decision models (Kev) span micro-batches like any causal model,
    /// so only non-causal ones need the pooled sizing.
    pub(crate) fn for_model(model_type: &str, model_path: &Path) -> Self {
        if model_type.eq_ignore_ascii_case("embedding") {
            Self::Embedding
        } else if model_type.eq_ignore_ascii_case("reranker") {
            Self::Reranking
        } else if model_type.eq_ignore_ascii_case("decision")
            && crate::model_library::gguf_serving_facts(model_path)
                .is_some_and(|facts| facts.non_causal)
        {
            Self::PooledDecision
        } else {
            Self::Generation
        }
    }

    /// `(option, value)` pairs, written as `--option value` on the command
    /// line or `option = value` in a router preset.
    pub(crate) fn options(
        self,
        model_path: &Path,
        served_context: Option<u32>,
    ) -> Vec<(&'static str, String)> {
        let mode = match self {
            Self::Generation => return Vec::new(),
            Self::Embedding => Some("embedding"),
            Self::Reranking => Some("reranking"),
            Self::PooledDecision => None,
        };
        let tokens = pooled_batch_tokens(model_path, served_context).to_string();
        mode.map(|mode| (mode, "true".to_owned()))
            .into_iter()
            .chain([("batch-size", tokens.clone()), ("ubatch-size", tokens)])
            .collect()
    }

    pub(crate) fn cli_args(self, model_path: &Path, served_context: Option<u32>) -> Vec<String> {
        self.options(model_path, served_context)
            .into_iter()
            .flat_map(|(option, value)| match value.as_str() {
                "true" => vec![format!("--{option}")],
                _ => vec![format!("--{option}"), value],
            })
            .collect()
    }
}

fn build_llama_cpp_router_preset_ini(entries: &[LlamaCppRouterCatalogEntry]) -> Result<String> {
    // The router gets the plain form of each path: a canonical Windows path is
    // verbatim (`\\?\`), which llama-server need not accept.
    let plain = |path: &Path| {
        crate::platform::child_process_path(path)
            .to_string_lossy()
            .into_owned()
    };
    let mut output = String::from("version = 1\n\n[*]\nload-on-startup = false\n\n");
    for entry in entries {
        output.push('[');
        output.push_str(&sanitize_llama_cpp_preset_section(&entry.model_id));
        output.push_str("]\nmodel = ");
        output.push_str(&sanitize_llama_cpp_preset_value(&plain(&entry.model_path)));
        if let Some(projector) = mmproj::resolve_sibling_mmproj(&entry.model_path)? {
            output.push_str("\nmmproj = ");
            output.push_str(&sanitize_llama_cpp_preset_value(&plain(&projector)));
        }
        output.push_str("\nalias = ");
        output.push_str(&sanitize_llama_cpp_preset_value(&entry.alias));
        for (option, value) in LlamaCppServingMode::for_model(&entry.model_type, &entry.model_path)
            .options(&entry.model_path, None)
        {
            output.push_str(&format!("\n{option} = {value}"));
        }
        output.push_str("\n\n");
    }
    Ok(output)
}

fn sanitize_llama_cpp_preset_section(value: &str) -> String {
    value
        .chars()
        .map(|ch| match ch {
            '[' | ']' | '\r' | '\n' => '_',
            other => other,
        })
        .collect()
}

fn sanitize_llama_cpp_preset_value(value: &str) -> String {
    value.replace(['\r', '\n'], " ")
}

pub struct OllamaRuntimeProviderAdapter;

#[async_trait]
impl RuntimeProviderAdapter for OllamaRuntimeProviderAdapter {
    fn provider(&self) -> RuntimeProviderId {
        RuntimeProviderId::Ollama
    }

    fn capabilities(&self) -> RuntimeProviderCapabilities {
        RuntimeProviderCapabilities::ollama()
    }

    async fn validate_profile(&self, profile: &RuntimeProfileConfig) -> Result<()> {
        if profile.provider != RuntimeProviderId::Ollama {
            return Err(PumasError::InvalidParams {
                message: "Ollama adapter received a non-Ollama profile".to_string(),
            });
        }
        if profile.provider_mode != RuntimeProviderMode::OllamaServe {
            return Err(PumasError::InvalidParams {
                message: "Ollama profiles must use provider_mode=ollama_serve".to_string(),
            });
        }
        if profile.management_mode == RuntimeManagementMode::External
            && profile.endpoint_url.is_none()
        {
            return Err(PumasError::InvalidParams {
                message: "external Ollama profiles require endpoint_url".to_string(),
            });
        }
        Ok(())
    }
}

pub struct LlamaCppRuntimeProviderAdapter;

#[async_trait]
impl RuntimeProviderAdapter for LlamaCppRuntimeProviderAdapter {
    fn provider(&self) -> RuntimeProviderId {
        RuntimeProviderId::LlamaCpp
    }

    fn capabilities(&self) -> RuntimeProviderCapabilities {
        RuntimeProviderCapabilities::llama_cpp()
    }

    async fn validate_profile(&self, profile: &RuntimeProfileConfig) -> Result<()> {
        if profile.provider != RuntimeProviderId::LlamaCpp {
            return Err(PumasError::InvalidParams {
                message: "llama.cpp adapter received a non-llama.cpp profile".to_string(),
            });
        }
        match profile.provider_mode {
            RuntimeProviderMode::LlamaCppRouter | RuntimeProviderMode::LlamaCppDedicated => {}
            _ => {
                return Err(PumasError::InvalidParams {
                    message: "llama.cpp provider mode does not match provider".to_string(),
                });
            }
        }
        if profile.management_mode == RuntimeManagementMode::External
            && profile.endpoint_url.is_none()
        {
            return Err(PumasError::InvalidParams {
                message: "external llama.cpp profiles require endpoint_url".to_string(),
            });
        }
        Ok(())
    }
}

pub struct TorchRuntimeProviderAdapter;

#[async_trait]
impl RuntimeProviderAdapter for TorchRuntimeProviderAdapter {
    fn provider(&self) -> RuntimeProviderId {
        RuntimeProviderId::Torch
    }
    fn capabilities(&self) -> RuntimeProviderCapabilities {
        RuntimeProviderCapabilities::from_behavior(&ProviderBehavior::torch())
    }
    async fn validate_profile(&self, profile: &RuntimeProfileConfig) -> Result<()> {
        if profile.provider != RuntimeProviderId::Torch
            || profile.provider_mode != RuntimeProviderMode::TorchServe
            || profile.management_mode != RuntimeManagementMode::Managed
        {
            return Err(PumasError::InvalidParams {
                message: "Torch requires a managed torch_serve profile".to_string(),
            });
        }
        Ok(())
    }
}

pub struct TrellisCppRuntimeProviderAdapter;

#[async_trait]
impl RuntimeProviderAdapter for TrellisCppRuntimeProviderAdapter {
    fn provider(&self) -> RuntimeProviderId {
        RuntimeProviderId::TrellisCpp
    }
    fn capabilities(&self) -> RuntimeProviderCapabilities {
        RuntimeProviderCapabilities::from_behavior(&ProviderBehavior::trellis_cpp())
    }
    async fn validate_profile(&self, profile: &RuntimeProfileConfig) -> Result<()> {
        if profile.provider != RuntimeProviderId::TrellisCpp
            || profile.provider_mode != RuntimeProviderMode::TrellisServe
            || profile.management_mode != RuntimeManagementMode::Managed
        {
            return Err(PumasError::InvalidParams {
                message: "trellis.cpp requires a managed trellis_serve profile".to_string(),
            });
        }
        Ok(())
    }
}

pub struct SdCppRuntimeProviderAdapter;

#[async_trait]
impl RuntimeProviderAdapter for SdCppRuntimeProviderAdapter {
    fn provider(&self) -> RuntimeProviderId {
        RuntimeProviderId::SdCpp
    }
    fn capabilities(&self) -> RuntimeProviderCapabilities {
        RuntimeProviderCapabilities::from_behavior(&ProviderBehavior::sd_cpp())
    }
    async fn validate_profile(&self, profile: &RuntimeProfileConfig) -> Result<()> {
        if profile.provider != RuntimeProviderId::SdCpp
            || profile.provider_mode != RuntimeProviderMode::SdServe
            || profile.management_mode != RuntimeManagementMode::Managed
        {
            return Err(PumasError::InvalidParams {
                message: "stable-diffusion.cpp requires a managed sd_serve profile".to_string(),
            });
        }
        Ok(())
    }
}

/// The profile refusals every Tier 1 OpenAI-compatible server shares (ADR
/// 0014 section 4): a managed profile in one of its modes, on a device mode
/// its manifest declares. Which installed build runs it is checked at launch.
pub struct OpenAiServerProviderAdapter {
    behavior: ProviderBehavior,
}

#[async_trait]
impl RuntimeProviderAdapter for OpenAiServerProviderAdapter {
    fn provider(&self) -> RuntimeProviderId {
        self.behavior.provider
    }
    fn capabilities(&self) -> RuntimeProviderCapabilities {
        RuntimeProviderCapabilities::from_behavior(&self.behavior)
    }
    async fn validate_profile(&self, profile: &RuntimeProfileConfig) -> Result<()> {
        let name = &self.behavior.display_name;
        if profile.provider != self.behavior.provider
            || !self
                .behavior
                .provider_modes
                .contains(&profile.provider_mode)
            || profile.management_mode != RuntimeManagementMode::Managed
        {
            return Err(PumasError::InvalidParams {
                message: format!(
                    "{name} requires a managed profile in one of its modes {:?}",
                    self.behavior.provider_modes
                ),
            });
        }
        let modes = &self.behavior.device_modes;
        let mode = profile.device.mode;
        if mode != RuntimeDeviceMode::Auto && !modes.contains(&mode) {
            return Err(PumasError::InvalidParams {
                message: format!(
                    "{name} cannot run a profile with device mode {mode:?}; use one of {modes:?}"
                ),
            });
        }
        Ok(())
    }
}

pub struct StrataRuntimeProviderAdapter;

#[async_trait]
impl RuntimeProviderAdapter for StrataRuntimeProviderAdapter {
    fn provider(&self) -> RuntimeProviderId {
        RuntimeProviderId::Strata
    }
    fn capabilities(&self) -> RuntimeProviderCapabilities {
        RuntimeProviderCapabilities::from_behavior(&ProviderBehavior::strata())
    }
    async fn validate_profile(&self, profile: &RuntimeProfileConfig) -> Result<()> {
        if profile.provider != RuntimeProviderId::Strata
            || profile.provider_mode != RuntimeProviderMode::StrataServe
            || profile.management_mode != RuntimeManagementMode::Managed
        {
            return Err(PumasError::InvalidParams {
                message: "Strata requires a managed strata_serve profile".to_string(),
            });
        }
        // Strata's engines run on a GPU; Auto means its default GPU.
        let modes = ProviderBehavior::strata().device_modes;
        let mode = profile.device.mode;
        if mode != RuntimeDeviceMode::Auto && !modes.contains(&mode) {
            return Err(PumasError::InvalidParams {
                message: format!(
                    "Strata's engines run on a GPU, so a profile cannot use device mode {mode:?}; \
                     use one of {modes:?}"
                ),
            });
        }
        Ok(())
    }
}

pub struct OnnxRuntimeProviderAdapter;

#[async_trait]
impl RuntimeProviderAdapter for OnnxRuntimeProviderAdapter {
    fn provider(&self) -> RuntimeProviderId {
        RuntimeProviderId::OnnxRuntime
    }

    fn capabilities(&self) -> RuntimeProviderCapabilities {
        RuntimeProviderCapabilities::from_behavior(&ProviderBehavior::onnx_runtime())
    }

    async fn validate_profile(&self, profile: &RuntimeProfileConfig) -> Result<()> {
        if profile.provider != RuntimeProviderId::OnnxRuntime {
            return Err(PumasError::InvalidParams {
                message: "ONNX Runtime adapter received a non-ONNX Runtime profile".to_string(),
            });
        }
        if profile.provider_mode != RuntimeProviderMode::OnnxServe {
            return Err(PumasError::InvalidParams {
                message: "ONNX Runtime profiles must use provider_mode=onnx_serve".to_string(),
            });
        }
        if profile.management_mode != RuntimeManagementMode::Managed {
            return Err(PumasError::InvalidParams {
                message: "ONNX Runtime profiles must use managed in-process lifecycle".to_string(),
            });
        }
        Ok(())
    }
}

#[derive(Debug)]
struct BasaltRuntimeProviderAdapter;

#[async_trait]
impl RuntimeProviderAdapter for BasaltRuntimeProviderAdapter {
    fn provider(&self) -> RuntimeProviderId {
        RuntimeProviderId::Basalt
    }

    fn capabilities(&self) -> RuntimeProviderCapabilities {
        RuntimeProviderCapabilities::from_behavior(&ProviderBehavior::basalt())
    }

    async fn validate_profile(&self, profile: &RuntimeProfileConfig) -> Result<()> {
        if let Some(endpoint) = &profile.endpoint_url {
            let url =
                url::Url::parse(endpoint.as_str()).map_err(|_| PumasError::InvalidParams {
                    message: "Basalt requires a loopback HTTP runtime endpoint".into(),
                })?;
            if url.scheme() != "http"
                || url.host_str() != Some("127.0.0.1")
                || url.path() != "/"
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
            {
                return Err(PumasError::InvalidParams {
                    message: "Basalt requires a loopback HTTP runtime endpoint on 127.0.0.1".into(),
                });
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct RuntimeProfileService {
    store_lifetime: crate::platform::store_lifetime::StoreLifetime,
    launcher_root: PathBuf,
    config_path: PathBuf,
    write_lock: Arc<RwLock<()>>,
    event_journal: Arc<RwLock<RuntimeProfileEventJournal>>,
    updates: broadcast::Sender<RuntimeProfileUpdateFeed>,
    operation_locks: Arc<Mutex<HashSet<RuntimeProfileId>>>,
    pub(crate) process_owner: Arc<process_owner::RuntimeProfileProcessOwner>,
    provider_registry: ProviderRegistry,
    provider_adapters: RuntimeProviderAdapters,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RuntimeProfileLaunchSpec {
    pub profile_id: RuntimeProfileId,
    pub provider: RuntimeProviderId,
    pub provider_mode: RuntimeProviderMode,
    pub launch_strategy: RuntimeProfileLaunchStrategy,
    pub endpoint_url: RuntimeEndpointUrl,
    pub port: RuntimePort,
    pub extra_args: Vec<String>,
    pub env_vars: HashMap<String, String>,
    /// Requests the runtime serves at once per model, as launched (see
    /// `serving::parallel_requests`); `None` where Pumas does not set them.
    pub parallel_requests: Option<u32>,
    pub runtime_dir: PathBuf,
    pub pid_file: PathBuf,
    pub log_file: PathBuf,
    pub health_check_url: RuntimeEndpointUrl,
    /// The profile's device placement the arguments were built from.
    pub device: RuntimeDeviceSettings,
    /// No preset option chose where the weights live, so the runtime
    /// adapter's automatic placement applies (`preset_options`).
    pub automatic_placement: bool,
    /// Component slots the preset's options run on the CPU from host
    /// memory; the automatic placement leaves them out of what it fits in
    /// GPU memory.
    pub host_slots: Vec<String>,
    /// The value each of the preset's choice options takes, by option id
    /// (`preset_options`).
    pub preset_choices: std::collections::BTreeMap<String, String>,
    /// The output parsers a Tier 1 server launch chose for its model, set
    /// while the launch is prepared.
    pub output_parsers: Option<crate::models::ServedOutputParsers>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RuntimeProfileLaunchOverrides {
    pub device: Option<RuntimeDeviceSettings>,
    pub context_size: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedRuntimeProfileEndpoint {
    profile_id: RuntimeProfileId,
    endpoint_url: RuntimeEndpointUrl,
    management_mode: RuntimeManagementMode,
}

#[derive(Debug)]
pub struct RuntimeProfileOperationGuard {
    profile_id: RuntimeProfileId,
    operation_locks: Arc<Mutex<HashSet<RuntimeProfileId>>>,
}

impl Drop for RuntimeProfileOperationGuard {
    fn drop(&mut self) {
        if let Ok(mut operation_locks) = self.operation_locks.lock() {
            operation_locks.remove(&self.profile_id);
        }
    }
}

impl RuntimeProfileService {
    /// The launcher root this service derives runtime paths from.
    pub(crate) fn launcher_root(&self) -> &Path {
        &self.launcher_root
    }

    pub fn with_provider_registry_and_adapters(
        launcher_root: impl AsRef<Path>,
        provider_registry: ProviderRegistry,
        provider_adapters: RuntimeProviderAdapters,
    ) -> Self {
        let launcher_root = launcher_root.as_ref().to_path_buf();
        Self {
            store_lifetime: Default::default(),
            config_path: launcher_root
                .join("launcher-data")
                .join("metadata")
                .join("runtime-profiles.json"),
            launcher_root,
            write_lock: Arc::new(RwLock::new(())),
            event_journal: Arc::new(RwLock::new(RuntimeProfileEventJournal::default())),
            updates: broadcast::channel(RUNTIME_PROFILE_UPDATE_CHANNEL_CAPACITY).0,
            operation_locks: Arc::new(Mutex::new(HashSet::new())),
            process_owner: Arc::new(process_owner::RuntimeProfileProcessOwner::default()),
            provider_registry,
            provider_adapters,
        }
        .with_owned_status_publication()
    }

    /// Owned sessions publish their own status transitions, including an exit
    /// nobody asked for, through this service's journal and update stream.
    fn with_owned_status_publication(mut self) -> Self {
        self.process_owner = Arc::new(
            process_owner::RuntimeProfileProcessOwner::with_store_lifetime(
                self.store_lifetime.clone(),
            )
            .with_status_publisher(self.status_publisher()),
        );
        self
    }

    fn status_publisher(&self) -> RuntimeProfileStatusPublisher {
        RuntimeProfileStatusPublisher {
            journal: self.event_journal.clone(),
            updates: self.updates.clone(),
        }
    }

    pub(crate) fn with_store_lifetime(
        mut self,
        lifetime: crate::platform::store_lifetime::StoreLifetime,
    ) -> Self {
        self.store_lifetime = lifetime;
        self.with_owned_status_publication()
    }

    pub async fn snapshot(&self) -> Result<RuntimeProfilesSnapshotResponse> {
        let config_path = self.config_path.clone();
        let write_lock = self.write_lock.clone();
        let config = self
            .store_lifetime
            .spawn_blocking(move || {
                let _guard = write_lock.write().map_err(|_| {
                    PumasError::Other("Failed to acquire runtime profile config lock".to_string())
                })?;
                load_or_initialize_config(&config_path)
            })
            .await
            .map_err(|err| {
                PumasError::Other(format!(
                    "Failed to join runtime profile snapshot task: {err}"
                ))
            })??;

        let snapshot = self.apply_runtime_statuses(config.snapshot())?;

        Ok(RuntimeProfilesSnapshotResponse {
            success: true,
            error: None,
            snapshot,
        })
    }

    pub async fn list_updates_since(
        &self,
        cursor: Option<&str>,
    ) -> Result<RuntimeProfileUpdateFeedResponse> {
        let config_path = self.config_path.clone();
        let write_lock = self.write_lock.clone();
        let requested_cursor = cursor.map(ToOwned::to_owned);
        let config_cursor = self
            .store_lifetime
            .spawn_blocking(move || {
                let _guard = write_lock.write().map_err(|_| {
                    PumasError::Other("Failed to acquire runtime profile config lock".to_string())
                })?;
                let config = load_or_initialize_config(&config_path)?;
                Ok::<_, PumasError>(config.cursor)
            })
            .await
            .map_err(|err| {
                PumasError::Other(format!(
                    "Failed to join runtime profile update-feed task: {err}"
                ))
            })??;
        let feed = self.build_update_feed(requested_cursor.as_deref(), &config_cursor)?;

        Ok(RuntimeProfileUpdateFeedResponse {
            success: true,
            error: None,
            feed,
        })
    }

    pub fn subscribe_updates(&self) -> broadcast::Receiver<RuntimeProfileUpdateFeed> {
        self.updates.subscribe()
    }

    pub async fn record_default_ollama_status(
        &self,
        is_running: bool,
    ) -> Result<Option<RuntimeProfileEvent>> {
        let config_path = self.config_path.clone();
        let write_lock = self.write_lock.clone();
        let default_status = self
            .store_lifetime
            .spawn_blocking(move || -> Result<Option<RuntimeProfileStatus>> {
                let _guard = write_lock.write().map_err(|_| {
                    PumasError::Other("Failed to acquire runtime profile config lock".to_string())
                })?;
                let config = load_or_initialize_config(&config_path)?;
                let Some(default_profile_id) = config.default_profile_id.clone() else {
                    return Ok(None);
                };
                let Some(profile) = config
                    .profiles
                    .iter()
                    .find(|profile| profile.profile_id == default_profile_id)
                else {
                    return Ok(None);
                };
                if profile.provider != RuntimeProviderId::Ollama {
                    return Ok(None);
                }

                Ok(Some(RuntimeProfileStatus {
                    profile_id: profile.profile_id.clone(),
                    state: if is_running {
                        RuntimeLifecycleState::Running
                    } else {
                        RuntimeLifecycleState::Stopped
                    },
                    endpoint_url: profile.endpoint_url.clone(),
                    pid: None,
                    log_path: None,
                    last_error: None,
                    runtime_version: None,
                }))
            })
            .await
            .map_err(|err| {
                PumasError::Other(format!(
                    "Failed to join default Ollama status refresh task: {err}"
                ))
            })??;

        let Some(status) = default_status else {
            return Ok(None);
        };
        self.record_profile_status(status)
    }

    pub async fn list_managed_profile_launch_specs(&self) -> Result<Vec<RuntimeProfileLaunchSpec>> {
        let config_path = self.config_path.clone();
        let write_lock = self.write_lock.clone();
        let launcher_root = self.launcher_root.clone();
        let provider_registry = self.provider_registry.clone();
        self.store_lifetime
            .spawn_blocking(move || {
                let _guard = write_lock.write().map_err(|_| {
                    PumasError::Other("Failed to acquire runtime profile config lock".to_string())
                })?;
                let config = load_or_initialize_config(&config_path)?;
                derive_managed_profile_launch_specs(&launcher_root, &config, &provider_registry)
            })
            .await
            .map_err(|err| {
                PumasError::Other(format!(
                    "Failed to join runtime profile launch-spec task: {err}"
                ))
            })?
    }

    pub async fn managed_profile_launch_spec(
        &self,
        profile_id: RuntimeProfileId,
    ) -> Result<RuntimeProfileLaunchSpec> {
        let specs = self.list_managed_profile_launch_specs().await?;
        specs
            .into_iter()
            .find(|spec| spec.profile_id == profile_id)
            .ok_or_else(|| PumasError::InvalidParams {
                message: format!("managed runtime profile not found: {}", profile_id.as_str()),
            })
    }

    pub fn begin_profile_operation(
        &self,
        profile_id: RuntimeProfileId,
    ) -> Result<RuntimeProfileOperationGuard> {
        let mut operation_locks = self.operation_locks.lock().map_err(|_| {
            PumasError::Other("Failed to acquire runtime profile operation lock".to_string())
        })?;
        if !operation_locks.insert(profile_id.clone()) {
            return Err(PumasError::InvalidParams {
                message: format!(
                    "runtime profile operation already in progress: {}",
                    profile_id.as_str()
                ),
            });
        }
        Ok(RuntimeProfileOperationGuard {
            profile_id,
            operation_locks: self.operation_locks.clone(),
        })
    }

    pub fn record_profile_lifecycle_status(
        &self,
        status: RuntimeProfileStatus,
    ) -> Result<Option<RuntimeProfileEvent>> {
        self.record_profile_status(status)
    }

    pub async fn upsert_profile(
        &self,
        profile: RuntimeProfileConfig,
    ) -> Result<RuntimeProfileMutationResponse> {
        let operation_guard = self.begin_profile_operation(profile.profile_id.clone())?;
        self.process_owner.ensure_inactive(&profile.profile_id)?;
        validate_profile_config(&profile, &self.provider_registry, &self.provider_adapters).await?;
        let profile_id = profile.profile_id.clone();
        let launcher_root = self.launcher_root.clone();
        let provider_registry = self.provider_registry.clone();
        self.mutate_config(move |config| {
            let _guard = operation_guard;
            if let Some(existing) = config
                .profiles
                .iter_mut()
                .find(|existing| existing.profile_id == profile.profile_id)
            {
                *existing = profile;
            } else {
                config.profiles.push(profile);
            }
            derive_managed_profile_launch_specs(&launcher_root, config, &provider_registry)?;
            Ok(RuntimeProfileMutationResponse::success(Some(profile_id)))
        })
        .await
    }

    pub async fn delete_profile(
        &self,
        profile_id: RuntimeProfileId,
    ) -> Result<RuntimeProfileMutationResponse> {
        let operation_guard = self.begin_profile_operation(profile_id.clone())?;
        self.process_owner.ensure_inactive(&profile_id)?;
        self.mutate_config(move |config| {
            let _guard = operation_guard;
            config
                .profiles
                .retain(|profile| profile.profile_id != profile_id);
            config.routes.retain(|route| {
                route
                    .profile_id
                    .as_ref()
                    .map(|route_profile_id| route_profile_id != &profile_id)
                    .unwrap_or(true)
            });
            if config.default_profile_id.as_ref() == Some(&profile_id) {
                config.default_profile_id = config
                    .profiles
                    .first()
                    .map(|profile| profile.profile_id.clone());
            }
            Ok(RuntimeProfileMutationResponse::success(Some(profile_id)))
        })
        .await
    }

    pub async fn set_model_route(
        &self,
        route: ModelRuntimeRoute,
    ) -> Result<RuntimeProfileMutationResponse> {
        validate_model_route(&route)?;
        self.mutate_config(move |config| {
            if let Some(profile_id) = &route.profile_id {
                if !config
                    .profiles
                    .iter()
                    .any(|profile| &profile.profile_id == profile_id)
                {
                    return Err(PumasError::InvalidParams {
                        message: format!("runtime profile not found: {}", profile_id.as_str()),
                    });
                }
            }
            if let Some(existing) = config.routes.iter_mut().find(|existing| {
                existing.provider == route.provider && existing.model_id == route.model_id
            }) {
                *existing = route;
            } else {
                config.routes.push(route);
            }
            Ok(RuntimeProfileMutationResponse::success(None))
        })
        .await
    }

    /// The library relocated `old_model_id` to `new_model_id`: every route that
    /// named the old identity names the new one. A route the new identity
    /// already has for the same provider is kept and the old one dropped.
    pub async fn remap_model_routes(
        &self,
        old_model_id: String,
        new_model_id: String,
    ) -> Result<RuntimeProfileMutationResponse> {
        self.mutate_config(move |config| {
            let existing: Vec<RuntimeProviderId> = config
                .routes
                .iter()
                .filter(|route| route.model_id == new_model_id)
                .map(|route| route.provider)
                .collect();
            config.routes.retain(|route| {
                !(route.model_id == old_model_id && existing.contains(&route.provider))
            });
            for route in &mut config.routes {
                if route.model_id == old_model_id {
                    route.model_id = new_model_id.clone();
                }
            }
            Ok(RuntimeProfileMutationResponse::success(None))
        })
        .await
    }

    pub async fn clear_model_route(
        &self,
        provider: RuntimeProviderId,
        model_id: String,
    ) -> Result<RuntimeProfileMutationResponse> {
        let model_id = model_id.trim().to_string();
        if model_id.is_empty() {
            return Err(PumasError::InvalidParams {
                message: "model_id is required".to_string(),
            });
        }
        self.mutate_config(move |config| {
            config
                .routes
                .retain(|route| !(route.provider == provider && route.model_id == model_id));
            Ok(RuntimeProfileMutationResponse::success(None))
        })
        .await
    }

    pub async fn resolve_profile_endpoint(
        &self,
        provider: RuntimeProviderId,
        profile_id: Option<RuntimeProfileId>,
    ) -> Result<RuntimeEndpointUrl> {
        Ok(self
            .resolve_profile_endpoint_detail(provider, profile_id)
            .await?
            .endpoint_url)
    }

    pub async fn resolve_profile_endpoint_for_operation(
        &self,
        provider: RuntimeProviderId,
        profile_id: Option<RuntimeProfileId>,
    ) -> Result<RuntimeEndpointUrl> {
        let resolved = self
            .resolve_profile_endpoint_detail(provider, profile_id)
            .await?;
        self.ensure_profile_available_for_operation(&resolved)?;
        Ok(resolved.endpoint_url)
    }

    async fn resolve_profile_endpoint_detail(
        &self,
        provider: RuntimeProviderId,
        profile_id: Option<RuntimeProfileId>,
    ) -> Result<ResolvedRuntimeProfileEndpoint> {
        let config_path = self.config_path.clone();
        let write_lock = self.write_lock.clone();
        let launcher_root = self.launcher_root.clone();
        let provider_registry = self.provider_registry.clone();
        self.store_lifetime
            .spawn_blocking(move || {
                let _guard = write_lock.write().map_err(|_| {
                    PumasError::Other("Failed to acquire runtime profile config lock".to_string())
                })?;
                let config = load_or_initialize_config(&config_path)?;
                let selected_profile_id = profile_id
                    .or_else(|| config.default_profile_id.clone())
                    .ok_or_else(|| PumasError::InvalidParams {
                        message: "runtime profile id is required".to_string(),
                    })?;
                resolve_config_profile_endpoint(
                    &launcher_root,
                    &config,
                    &provider_registry,
                    provider,
                    selected_profile_id,
                )
            })
            .await
            .map_err(|err| {
                PumasError::Other(format!(
                    "Failed to join runtime profile endpoint resolution task: {err}"
                ))
            })?
    }

    pub async fn resolve_model_endpoint(
        &self,
        provider: RuntimeProviderId,
        model_id: &str,
        explicit_profile_id: Option<RuntimeProfileId>,
    ) -> Result<RuntimeEndpointUrl> {
        Ok(self
            .resolve_model_endpoint_detail(provider, model_id, explicit_profile_id)
            .await?
            .endpoint_url)
    }

    pub async fn resolve_model_endpoint_for_operation(
        &self,
        provider: RuntimeProviderId,
        model_id: &str,
        explicit_profile_id: Option<RuntimeProfileId>,
    ) -> Result<RuntimeEndpointUrl> {
        let resolved = self
            .resolve_model_endpoint_detail(provider, model_id, explicit_profile_id)
            .await?;
        self.ensure_profile_available_for_operation(&resolved)?;
        Ok(resolved.endpoint_url)
    }

    async fn resolve_model_endpoint_detail(
        &self,
        provider: RuntimeProviderId,
        model_id: &str,
        explicit_profile_id: Option<RuntimeProfileId>,
    ) -> Result<ResolvedRuntimeProfileEndpoint> {
        let model_id = model_id.trim().to_string();
        if model_id.is_empty() {
            return Err(PumasError::InvalidParams {
                message: "model_id is required".to_string(),
            });
        }

        let config_path = self.config_path.clone();
        let write_lock = self.write_lock.clone();
        let launcher_root = self.launcher_root.clone();
        let provider_registry = self.provider_registry.clone();
        self.store_lifetime
            .spawn_blocking(move || {
                let _guard = write_lock.write().map_err(|_| {
                    PumasError::Other("Failed to acquire runtime profile config lock".to_string())
                })?;
                let config = load_or_initialize_config(&config_path)?;
                let supports_default_profile_fallback = provider_registry
                    .get(provider)
                    .map(|behavior| behavior.supports_default_profile_fallback)
                    .unwrap_or(false);
                let routed_profile_id = explicit_profile_id
                    .or_else(|| {
                        config
                            .routes
                            .iter()
                            .find(|route| route.provider == provider && route.model_id == model_id)
                            .and_then(|route| route.profile_id.clone())
                    })
                    .or_else(|| {
                        supports_default_profile_fallback
                            .then(|| config.default_profile_id.clone())
                            .flatten()
                    })
                    .ok_or_else(|| PumasError::InvalidParams {
                        message: "runtime profile id is required".to_string(),
                    })?;
                resolve_config_profile_endpoint(
                    &launcher_root,
                    &config,
                    &provider_registry,
                    provider,
                    routed_profile_id,
                )
            })
            .await
            .map_err(|err| {
                PumasError::Other(format!(
                    "Failed to join model runtime profile endpoint resolution task: {err}"
                ))
            })?
    }

    pub async fn model_route_auto_load(
        &self,
        provider: RuntimeProviderId,
        model_id: &str,
    ) -> Result<Option<bool>> {
        let model_id = model_id.trim().to_string();
        if model_id.is_empty() {
            return Err(PumasError::InvalidParams {
                message: "model_id is required".to_string(),
            });
        }

        let config_path = self.config_path.clone();
        let write_lock = self.write_lock.clone();
        self.store_lifetime
            .spawn_blocking(move || {
                let _guard = write_lock.write().map_err(|_| {
                    PumasError::Other("Failed to acquire runtime profile config lock".to_string())
                })?;
                let config = load_or_initialize_config(&config_path)?;
                Ok(config
                    .routes
                    .iter()
                    .find(|route| route.provider == provider && route.model_id == model_id)
                    .map(|route| route.auto_load))
            })
            .await
            .map_err(|err| {
                PumasError::Other(format!(
                    "Failed to join model runtime route auto-load task: {err}"
                ))
            })?
    }

    fn ensure_profile_available_for_operation(
        &self,
        resolved: &ResolvedRuntimeProfileEndpoint,
    ) -> Result<()> {
        if resolved.management_mode == RuntimeManagementMode::External {
            return Ok(());
        }

        if let Some(owned) = self.process_owner.snapshot(&resolved.profile_id)? {
            return if owned.state == RuntimeLifecycleState::Running {
                Ok(())
            } else {
                Err(PumasError::InvalidParams {
                    message: format!("Managed runtime is not running (state={:?})", owned.state),
                })
            };
        }
        let journal = self.event_journal.read().map_err(|_| {
            PumasError::Other("Failed to acquire runtime profile event journal lock".to_string())
        })?;
        let state = journal
            .status_for(&resolved.profile_id)
            .map(|status| status.state)
            .unwrap_or(RuntimeLifecycleState::Stopped);
        if state == RuntimeLifecycleState::Running {
            return Ok(());
        }

        Err(PumasError::InvalidParams {
            message: format!(
                "runtime profile {} is not running (state={:?})",
                resolved.profile_id.as_str(),
                state
            ),
        })
    }

    async fn mutate_config<F>(&self, mutate: F) -> Result<RuntimeProfileMutationResponse>
    where
        F: FnOnce(&mut RuntimeProfilesConfigFile) -> Result<RuntimeProfileMutationResponse>
            + Send
            + 'static,
    {
        let config_path = self.config_path.clone();
        let write_lock = self.write_lock.clone();
        let (response, cursor) = self
            .store_lifetime
            .spawn_blocking(move || {
                let _guard = write_lock.write().map_err(|_| {
                    PumasError::Other("Failed to acquire runtime profile config lock".to_string())
                })?;
                let mut config = load_or_initialize_config(&config_path)?;
                let response = mutate(&mut config)?;
                bump_cursor(&mut config);
                let cursor = config.cursor.clone();
                atomic_write_json(&config_path, &config, true)?;
                Ok::<_, PumasError>((response, cursor))
            })
            .await
            .map_err(|err| {
                PumasError::Other(format!(
                    "Failed to join runtime profile mutation task: {err}"
                ))
            })??;
        self.publish_feed(RuntimeProfileUpdateFeed::snapshot_required(cursor));
        Ok(response)
    }

    fn apply_runtime_statuses(
        &self,
        mut snapshot: RuntimeProfilesSnapshot,
    ) -> Result<RuntimeProfilesSnapshot> {
        let mut journal = self.event_journal.write().map_err(|_| {
            PumasError::Other("Failed to acquire runtime profile event journal lock".to_string())
        })?;
        journal.ensure_cursor_at_least(&snapshot.cursor);
        snapshot.cursor = journal.current_cursor();
        for status in &mut snapshot.statuses {
            if let Some(runtime_status) = journal.status_for(&status.profile_id) {
                *status = runtime_status;
            }
        }
        for owned in self.process_owner.statuses()? {
            if let Some(status) = snapshot
                .statuses
                .iter_mut()
                .find(|status| status.profile_id == owned.profile_id)
            {
                *status = owned;
            }
        }
        Ok(snapshot)
    }

    fn build_update_feed(
        &self,
        requested_cursor: Option<&str>,
        config_cursor: &str,
    ) -> Result<RuntimeProfileUpdateFeed> {
        let mut journal = self.event_journal.write().map_err(|_| {
            PumasError::Other("Failed to acquire runtime profile event journal lock".to_string())
        })?;
        journal.ensure_cursor_at_least(config_cursor);
        let current_cursor = journal.current_cursor();
        let config_cursor_number =
            parse_runtime_profile_cursor(config_cursor).ok_or_else(|| {
                PumasError::InvalidParams {
                    message: format!("invalid runtime profile cursor: {config_cursor}"),
                }
            })?;

        let Some(requested_cursor) = requested_cursor else {
            return Ok(RuntimeProfileUpdateFeed::snapshot_required(current_cursor));
        };
        let Some(requested_cursor_number) = parse_runtime_profile_cursor(requested_cursor) else {
            return Ok(RuntimeProfileUpdateFeed::snapshot_required(current_cursor));
        };
        if requested_cursor_number < config_cursor_number {
            return Ok(RuntimeProfileUpdateFeed::snapshot_required(current_cursor));
        }
        if requested_cursor_number == journal.cursor {
            return Ok(RuntimeProfileUpdateFeed::empty(Some(&current_cursor)));
        }

        if let Some(events) = journal.events_after(requested_cursor_number) {
            if !events.is_empty() {
                return Ok(RuntimeProfileUpdateFeed {
                    cursor: current_cursor,
                    events,
                    stale_cursor: false,
                    snapshot_required: false,
                });
            }
        }

        Ok(RuntimeProfileUpdateFeed::snapshot_required(current_cursor))
    }

    fn record_profile_status(
        &self,
        status: RuntimeProfileStatus,
    ) -> Result<Option<RuntimeProfileEvent>> {
        self.status_publisher().publish(status)
    }

    fn publish_feed(&self, feed: RuntimeProfileUpdateFeed) {
        let _ = self.updates.send(feed);
    }
}

/// Records a runtime profile status in the event journal and pushes the
/// resulting `StatusChanged` event on the update stream. An unchanged status
/// records nothing and pushes nothing.
#[derive(Debug, Clone)]
pub(crate) struct RuntimeProfileStatusPublisher {
    journal: Arc<RwLock<RuntimeProfileEventJournal>>,
    updates: broadcast::Sender<RuntimeProfileUpdateFeed>,
}

impl RuntimeProfileStatusPublisher {
    pub(crate) fn publish(
        &self,
        status: RuntimeProfileStatus,
    ) -> Result<Option<RuntimeProfileEvent>> {
        // The send stays under the journal lock so pushed cursors keep journal
        // order; a broadcast send never blocks.
        let mut journal = self.journal.write().map_err(|_| {
            PumasError::Other("Failed to acquire runtime profile event journal lock".to_string())
        })?;
        let event = journal.record_status(status);
        if let Some(event) = event.clone() {
            // A send fails only when no subscriber exists; the journal keeps
            // the event for the next `list_runtime_profile_updates_since`.
            let _ = self.updates.send(RuntimeProfileUpdateFeed {
                cursor: event.cursor.clone(),
                events: vec![event],
                stale_cursor: false,
                snapshot_required: false,
            });
        }
        Ok(event)
    }
}

#[derive(Debug, Default)]
struct RuntimeProfileEventJournal {
    cursor: u64,
    events: VecDeque<RuntimeProfileEvent>,
    statuses: HashMap<RuntimeProfileId, RuntimeProfileStatus>,
}

impl RuntimeProfileEventJournal {
    fn ensure_cursor_at_least(&mut self, cursor: &str) {
        if let Some(cursor) = parse_runtime_profile_cursor(cursor) {
            self.cursor = self.cursor.max(cursor);
        }
    }

    fn current_cursor(&self) -> String {
        format_runtime_profile_cursor(self.cursor)
    }

    fn status_for(&self, profile_id: &RuntimeProfileId) -> Option<RuntimeProfileStatus> {
        self.statuses.get(profile_id).cloned()
    }

    fn events_after(&self, requested_cursor: u64) -> Option<Vec<RuntimeProfileEvent>> {
        if let Some(first_event) = self.events.front() {
            let first_event_cursor = parse_runtime_profile_cursor(&first_event.cursor)?;
            if requested_cursor.saturating_add(1) < first_event_cursor {
                return None;
            }
        } else if requested_cursor < self.cursor {
            return None;
        }

        Some(
            self.events
                .iter()
                .filter(|event| {
                    parse_runtime_profile_cursor(&event.cursor)
                        .map(|cursor| cursor > requested_cursor)
                        .unwrap_or(false)
                })
                .cloned()
                .collect(),
        )
    }

    fn record_status(&mut self, status: RuntimeProfileStatus) -> Option<RuntimeProfileEvent> {
        let status_changed = self
            .statuses
            .get(&status.profile_id)
            .map(|existing| existing != &status)
            .unwrap_or(status.state != RuntimeLifecycleState::Stopped);
        self.statuses
            .insert(status.profile_id.clone(), status.clone());

        if !status_changed {
            return None;
        }

        self.cursor = self.cursor.saturating_add(1);
        let event = RuntimeProfileEvent {
            cursor: self.current_cursor(),
            event_kind: RuntimeProfileEventKind::StatusChanged,
            profile_id: Some(status.profile_id),
            provider: None,
            model_id: None,
            producer_revision: Some("runtime-profile-status".to_string()),
        };
        self.events.push_back(event.clone());
        while self.events.len() > RUNTIME_PROFILE_EVENT_RETAIN_LIMIT {
            self.events.pop_front();
        }
        Some(event)
    }
}

fn resolve_config_profile_endpoint(
    launcher_root: &Path,
    config: &RuntimeProfilesConfigFile,
    provider_registry: &ProviderRegistry,
    provider: RuntimeProviderId,
    profile_id: RuntimeProfileId,
) -> Result<ResolvedRuntimeProfileEndpoint> {
    let profile = config
        .profiles
        .iter()
        .find(|profile| profile.profile_id == profile_id)
        .ok_or_else(|| PumasError::InvalidParams {
            message: format!("runtime profile not found: {}", profile_id.as_str()),
        })?;
    if profile.provider != provider {
        return Err(PumasError::InvalidParams {
            message: format!(
                "runtime profile {} does not use provider {:?}",
                profile_id.as_str(),
                provider
            ),
        });
    }
    let endpoint_url = match &profile.endpoint_url {
        Some(endpoint_url) => endpoint_url.clone(),
        None if profile.management_mode == RuntimeManagementMode::Managed => {
            derive_managed_profile_launch_specs(launcher_root, config, provider_registry)?
                .into_iter()
                .find(|spec| spec.profile_id == profile_id)
                .map(|spec| spec.endpoint_url)
                .ok_or_else(|| PumasError::InvalidParams {
                    message: format!(
                        "managed runtime profile endpoint could not be derived: {}",
                        profile_id.as_str()
                    ),
                })?
        }
        None => {
            return Err(PumasError::InvalidParams {
                message: format!(
                    "runtime profile {} does not define endpoint_url",
                    profile_id.as_str()
                ),
            });
        }
    };
    Ok(ResolvedRuntimeProfileEndpoint {
        profile_id,
        endpoint_url,
        management_mode: profile.management_mode,
    })
}

fn bump_cursor(config: &mut RuntimeProfilesConfigFile) {
    let next = config
        .cursor
        .strip_prefix("runtime-profiles:")
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0)
        .saturating_add(1);
    config.cursor = format!("runtime-profiles:{next}");
}

fn parse_runtime_profile_cursor(cursor: &str) -> Option<u64> {
    cursor
        .strip_prefix("runtime-profiles:")
        .and_then(|value| value.parse::<u64>().ok())
}

fn format_runtime_profile_cursor(cursor: u64) -> String {
    format!("runtime-profiles:{cursor}")
}

async fn validate_profile_config(
    profile: &RuntimeProfileConfig,
    provider_registry: &ProviderRegistry,
    provider_adapters: &RuntimeProviderAdapters,
) -> Result<()> {
    if profile.name.trim().is_empty() {
        return Err(PumasError::InvalidParams {
            message: "runtime profile name is required".to_string(),
        });
    }

    validate_profile_provider_behavior(profile, provider_registry)?;
    validate_profile_runtime_version(profile)?;
    provider_adapters.validate_profile(profile).await
}

/// A pinned runtime version names one installed version directory of a managed
/// profile's runtime. Whether it is installed is checked where the version
/// manager is available (profile save and launch in the RPC host).
fn validate_profile_runtime_version(profile: &RuntimeProfileConfig) -> Result<()> {
    let Some(version) = profile.runtime_version.as_deref() else {
        return Ok(());
    };
    if profile.management_mode != RuntimeManagementMode::Managed {
        return Err(PumasError::InvalidParams {
            message: "runtime_version applies only to managed runtime profiles; an external \
                      profile does not launch a Pumas-installed runtime"
                .to_string(),
        });
    }
    let is_single_component = !version.is_empty()
        && version.trim() == version
        && version != "."
        && version != ".."
        && !version.contains(['/', '\\', '\0']);
    if !is_single_component {
        return Err(PumasError::InvalidParams {
            message: format!(
                "runtime_version {version:?} is not an installed version tag; choose one of the \
                 runtime's installed versions or leave it empty to follow the active version"
            ),
        });
    }
    Ok(())
}

fn validate_profile_provider_behavior(
    profile: &RuntimeProfileConfig,
    registry: &ProviderRegistry,
) -> Result<()> {
    let Some(behavior) = registry.get(profile.provider) else {
        return Err(PumasError::InvalidParams {
            message: "runtime profile provider is not registered".to_string(),
        });
    };

    if !behavior.supports_mode(profile.provider_mode) {
        return Err(PumasError::InvalidParams {
            message: "runtime profile provider does not support provider_mode".to_string(),
        });
    }

    if !behavior.supports_management_mode(profile.management_mode) {
        return Err(PumasError::InvalidParams {
            message: "runtime profile provider does not support management mode".to_string(),
        });
    }

    if !profile.options.is_empty() {
        if profile.management_mode != RuntimeManagementMode::Managed {
            return Err(PumasError::InvalidParams {
                message: "preset options apply only to managed runtime profiles; an external \
                          profile's runtime is launched outside Pumas"
                    .to_string(),
            });
        }
        if let Some(message) = crate::providers::preset_options::refusal(
            &behavior.preset_options,
            profile.provider_mode,
            profile.device.mode,
            &profile.options,
        ) {
            return Err(PumasError::InvalidParams { message });
        }
    }

    if let Some(slots) = profile.scheduler.parallel_requests {
        let runtime = crate::serving::parallel_requests::SlotRuntime::of_profile(
            profile,
            behavior.serving_adapter_kind,
        );
        if let Some(message) = crate::serving::parallel_requests::preset_refusal(runtime, slots) {
            return Err(PumasError::InvalidParams { message });
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{
        RuntimeDeviceSettings, RuntimeSchedulerSettings, RUNTIME_PROFILES_SCHEMA_VERSION,
    };
    use serde_json::Value;
    use std::time::Duration;

    #[test]
    fn provider_capabilities_separate_ollama_and_llama_cpp_modes() {
        let ollama = RuntimeProviderCapabilities::ollama();
        assert_eq!(ollama.provider, RuntimeProviderId::Ollama);
        assert_eq!(
            ollama.provider_modes,
            vec![RuntimeProviderMode::OllamaServe]
        );
        assert!(!ollama.supports_dedicated_model_processes);

        let llama_cpp = RuntimeProviderCapabilities::llama_cpp();
        assert_eq!(llama_cpp.provider, RuntimeProviderId::LlamaCpp);
        assert!(llama_cpp
            .provider_modes
            .contains(&RuntimeProviderMode::LlamaCppRouter));
        assert!(llama_cpp
            .provider_modes
            .contains(&RuntimeProviderMode::LlamaCppDedicated));
        assert!(llama_cpp.supports_dedicated_model_processes);
    }

    #[test]
    fn provider_capabilities_project_from_provider_behavior() {
        let registry = ProviderRegistry::builtin();
        let behavior = registry.get(RuntimeProviderId::LlamaCpp).unwrap();
        let capabilities = RuntimeProviderCapabilities::from_behavior(behavior);

        assert_eq!(capabilities.provider, behavior.provider);
        assert_eq!(capabilities.provider_modes, behavior.provider_modes);
        assert_eq!(capabilities.device_modes, behavior.device_modes);
        assert_eq!(
            capabilities.supports_dedicated_model_processes,
            behavior.supports_dedicated_model_processes
        );
    }

    #[test]
    fn provider_capabilities_contract_serializes_from_behavior() {
        let capabilities =
            RuntimeProviderCapabilities::from_behavior(&ProviderBehavior::llama_cpp());
        let encoded = serde_json::to_value(&capabilities).unwrap();

        assert_eq!(encoded["provider"], "llama_cpp");
        assert_eq!(encoded["provider_modes"][0], "llama_cpp_router");
        assert_eq!(encoded["device_modes"][0], "auto");
        assert_eq!(encoded["supports_managed_profiles"], true);
        assert_eq!(encoded["supports_external_profiles"], true);
        assert_eq!(encoded["supports_model_catalog"], true);
        assert_eq!(encoded["supports_dedicated_model_processes"], true);

        let decoded: RuntimeProviderCapabilities = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, capabilities);
    }

    #[tokio::test]
    async fn ollama_provider_adapter_rejects_invalid_modes() {
        let mut profile = RuntimeProfileConfig::default_ollama();
        profile.provider_mode = RuntimeProviderMode::LlamaCppRouter;

        let result = OllamaRuntimeProviderAdapter
            .validate_profile(&profile)
            .await;

        assert!(result.is_err());
    }

    #[tokio::test]
    async fn strata_profiles_refuse_device_modes_its_engine_cannot_run() {
        let mut profile = managed_llama_cpp_profile("strata-gpu");
        profile.provider = RuntimeProviderId::Strata;
        profile.provider_mode = RuntimeProviderMode::StrataServe;
        for mode in [
            RuntimeDeviceMode::Auto,
            RuntimeDeviceMode::Gpu,
            RuntimeDeviceMode::SpecificDevice,
        ] {
            profile.device.mode = mode;
            assert!(StrataRuntimeProviderAdapter
                .validate_profile(&profile)
                .await
                .is_ok());
        }
        for mode in [RuntimeDeviceMode::Cpu, RuntimeDeviceMode::Hybrid] {
            profile.device.mode = mode;
            let error = StrataRuntimeProviderAdapter
                .validate_profile(&profile)
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains("run on a GPU"), "{error}");
        }
    }

    fn managed_llama_cpp_profile(profile_id: &str) -> RuntimeProfileConfig {
        RuntimeProfileConfig {
            profile_id: RuntimeProfileId::parse(profile_id).unwrap(),
            provider: RuntimeProviderId::LlamaCpp,
            provider_mode: RuntimeProviderMode::LlamaCppRouter,
            management_mode: RuntimeManagementMode::Managed,
            name: "llama.cpp Router".to_string(),
            enabled: true,
            endpoint_url: RuntimeEndpointUrl::parse("http://127.0.0.1:18080").ok(),
            port: RuntimePort::parse(18080).ok(),
            device: RuntimeDeviceSettings::default(),
            scheduler: RuntimeSchedulerSettings::default(),
            runtime_version: None,
            options: Default::default(),
        }
    }

    fn managed_onnx_runtime_profile(profile_id: &str) -> RuntimeProfileConfig {
        RuntimeProfileConfig {
            profile_id: RuntimeProfileId::parse(profile_id).unwrap(),
            provider: RuntimeProviderId::OnnxRuntime,
            provider_mode: RuntimeProviderMode::OnnxServe,
            management_mode: RuntimeManagementMode::Managed,
            name: "ONNX Runtime".to_string(),
            enabled: true,
            endpoint_url: None,
            port: None,
            device: RuntimeDeviceSettings {
                mode: RuntimeDeviceMode::Cpu,
                ..RuntimeDeviceSettings::default()
            },
            scheduler: RuntimeSchedulerSettings::default(),
            runtime_version: None,
            options: Default::default(),
        }
    }

    async fn validate_builtin_profile_config(profile: &RuntimeProfileConfig) -> Result<()> {
        validate_profile_config(
            profile,
            &ProviderRegistry::builtin(),
            &RuntimeProviderAdapters::builtin(),
        )
        .await
    }

    fn runtime_profile_service(launcher_root: impl AsRef<Path>) -> RuntimeProfileService {
        RuntimeProfileService::with_provider_registry_and_adapters(
            launcher_root,
            ProviderRegistry::builtin(),
            RuntimeProviderAdapters::builtin(),
        )
    }

    #[tokio::test]
    async fn llama_cpp_provider_adapter_accepts_router_and_dedicated_modes() {
        let mut profile = managed_llama_cpp_profile("llama-router");
        LlamaCppRuntimeProviderAdapter
            .validate_profile(&profile)
            .await
            .unwrap();

        profile.profile_id = RuntimeProfileId::parse("llama-dedicated").unwrap();
        profile.provider_mode = RuntimeProviderMode::LlamaCppDedicated;
        LlamaCppRuntimeProviderAdapter
            .validate_profile(&profile)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn llama_cpp_provider_adapter_rejects_wrong_mode_and_external_missing_endpoint() {
        let mut profile = managed_llama_cpp_profile("llama-invalid");
        profile.provider_mode = RuntimeProviderMode::OllamaServe;
        let wrong_mode = LlamaCppRuntimeProviderAdapter
            .validate_profile(&profile)
            .await;
        assert!(wrong_mode
            .unwrap_err()
            .to_string()
            .contains("provider mode does not match"));

        profile.provider_mode = RuntimeProviderMode::LlamaCppRouter;
        profile.management_mode = RuntimeManagementMode::External;
        profile.endpoint_url = None;
        let missing_endpoint = LlamaCppRuntimeProviderAdapter
            .validate_profile(&profile)
            .await;
        assert!(missing_endpoint
            .unwrap_err()
            .to_string()
            .contains("endpoint_url"));
    }

    #[tokio::test]
    async fn onnx_runtime_provider_adapter_accepts_managed_in_process_profile() {
        OnnxRuntimeProviderAdapter
            .validate_profile(&managed_onnx_runtime_profile("onnx-managed"))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn derived_adapters_keep_each_plugins_capabilities_and_refusals() {
        let providers = crate::providers::ProviderRegistry::builtin();
        let derived = RuntimeProviderAdapters::for_providers(&providers);
        let builtin = RuntimeProviderAdapters::builtin();
        let ids = |adapters: &RuntimeProviderAdapters| {
            let mut ids: Vec<_> = adapters.adapters.keys().copied().collect();
            ids.sort_by_key(|id| format!("{id:?}"));
            ids
        };
        assert_eq!(ids(&derived), ids(&builtin));
        for (provider, adapter) in builtin.adapters.iter() {
            assert_eq!(
                derived.adapters[provider].capabilities(),
                adapter.capabilities(),
                "{provider:?}"
            );
        }
        // Refusals stay the plugin's own code, with unchanged messages.
        let mut profile = managed_onnx_runtime_profile("onnx-invalid");
        profile.management_mode = RuntimeManagementMode::External;
        let refusal = derived.validate_profile(&profile).await.unwrap_err();
        assert!(
            refusal.to_string().contains("managed in-process"),
            "{refusal}"
        );
    }

    #[tokio::test]
    async fn onnx_runtime_provider_adapter_rejects_external_or_wrong_modes() {
        let mut profile = managed_onnx_runtime_profile("onnx-invalid");
        profile.provider_mode = RuntimeProviderMode::LlamaCppRouter;
        let wrong_mode = OnnxRuntimeProviderAdapter.validate_profile(&profile).await;
        assert!(wrong_mode
            .unwrap_err()
            .to_string()
            .contains("provider_mode=onnx_serve"));

        profile.provider_mode = RuntimeProviderMode::OnnxServe;
        profile.management_mode = RuntimeManagementMode::External;
        let external = OnnxRuntimeProviderAdapter.validate_profile(&profile).await;
        assert!(external
            .unwrap_err()
            .to_string()
            .contains("managed in-process"));
    }

    #[tokio::test]
    async fn runtime_version_must_be_one_version_tag_of_a_managed_profile() {
        let mut profile = managed_llama_cpp_profile("llama-pinned");
        profile.runtime_version = Some("b9082+cuda-12".into());
        validate_builtin_profile_config(&profile).await.unwrap();

        for invalid in ["", " b9082", "../b9082", "b9082/x", "..", "a\\b"] {
            profile.runtime_version = Some(invalid.into());
            let error = validate_builtin_profile_config(&profile)
                .await
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("not an installed version tag"),
                "{invalid}: {error}"
            );
        }

        let mut external = RuntimeProfileConfig::default_ollama();
        external.management_mode = RuntimeManagementMode::External;
        external.endpoint_url = RuntimeEndpointUrl::parse("http://127.0.0.1:11434").ok();
        external.runtime_version = Some("v0.5.0".into());
        let error = validate_builtin_profile_config(&external)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("only to managed runtime profiles"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn validate_profile_config_accepts_builtin_provider_behavior() {
        validate_builtin_profile_config(&RuntimeProfileConfig::default_ollama())
            .await
            .unwrap();
        validate_builtin_profile_config(&managed_llama_cpp_profile("llama-router"))
            .await
            .unwrap();
        validate_builtin_profile_config(&managed_onnx_runtime_profile("onnx-managed"))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn validate_profile_config_rejects_mode_before_provider_adapter() {
        let mut profile = RuntimeProfileConfig::default_ollama();
        profile.provider_mode = RuntimeProviderMode::LlamaCppRouter;

        let error = validate_builtin_profile_config(&profile).await.unwrap_err();

        assert!(error
            .to_string()
            .contains("provider does not support provider_mode"));
    }

    #[tokio::test]
    async fn runtime_profile_service_validation_uses_composed_provider_registry() {
        let temp_dir = tempfile::tempdir().unwrap();
        let service = RuntimeProfileService::with_provider_registry_and_adapters(
            temp_dir.path(),
            ProviderRegistry::from_behaviors([ProviderBehavior::ollama()]),
            RuntimeProviderAdapters::builtin(),
        );

        let error = service
            .upsert_profile(managed_llama_cpp_profile("llama-router"))
            .await
            .unwrap_err();

        assert!(error
            .to_string()
            .contains("runtime profile provider is not registered"));
    }

    #[tokio::test]
    async fn runtime_profile_launch_specs_require_composed_provider_behavior() {
        let temp_dir = tempfile::tempdir().unwrap();
        let config_path = temp_dir
            .path()
            .join("launcher-data/metadata/runtime-profiles.json");
        std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
        let mut llama_profile = managed_llama_cpp_profile("llama-router");
        llama_profile.endpoint_url = RuntimeEndpointUrl::parse("http://127.0.0.1:18181").ok();
        llama_profile.port = RuntimePort::parse(18181).ok();
        let config = serde_json::json!({
            "schema_version": RUNTIME_PROFILES_SCHEMA_VERSION,
            "cursor": "runtime-profiles:1",
            "profiles": [llama_profile],
            "routes": [],
            "default_profile_id": null
        });
        std::fs::write(&config_path, serde_json::to_vec_pretty(&config).unwrap()).unwrap();
        let service = RuntimeProfileService::with_provider_registry_and_adapters(
            temp_dir.path(),
            ProviderRegistry::from_behaviors([ProviderBehavior::ollama()]),
            RuntimeProviderAdapters::builtin(),
        );

        let error = service
            .list_managed_profile_launch_specs()
            .await
            .unwrap_err()
            .to_string();

        assert!(error.contains("runtime profile provider is not registered"));
    }

    #[tokio::test]
    async fn runtime_profile_service_validation_uses_composed_provider_adapters() {
        let temp_dir = tempfile::tempdir().unwrap();
        let service = RuntimeProfileService::with_provider_registry_and_adapters(
            temp_dir.path(),
            ProviderRegistry::builtin(),
            RuntimeProviderAdapters::from_adapters(vec![
                Arc::new(OllamaRuntimeProviderAdapter) as Arc<dyn RuntimeProviderAdapter>
            ]),
        );

        let error = service
            .upsert_profile(managed_llama_cpp_profile("llama-router"))
            .await
            .unwrap_err();

        assert!(error
            .to_string()
            .contains("runtime profile provider adapter is not registered"));
    }

    #[tokio::test]
    async fn llama_cpp_router_catalog_loads_sibling_mmproj() {
        let root = tempfile::TempDir::new().unwrap();
        let library = Arc::new(ModelLibrary::new(root.path()).await.unwrap());
        let directory = library.build_model_path("vlm", "qwen", "model");
        std::fs::create_dir_all(&directory).unwrap();
        let model_path = directory.join("Qwen.gguf");
        let projector = directory.join("mmproj-BF16.gguf");
        std::fs::write(&model_path, b"GGUF model weights larger than projector").unwrap();
        std::fs::write(&projector, b"projector").unwrap();
        library
            .save_metadata(
                &directory,
                &crate::models::ModelMetadata {
                    model_id: Some("vlm/qwen/model".into()),
                    model_type: Some("vlm".into()),
                    family: Some("qwen".into()),
                    official_name: Some("model".into()),
                    cleaned_name: Some("model".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        library.index_model_dir(&directory).await.unwrap();
        let catalog = generate_llama_cpp_router_catalog(library.clone())
            .await
            .unwrap();
        // The library root is canonical, which on Windows is a verbatim
        // (`\\?\`) path; the preset gives llama-server the plain form.
        let plain = |path: &Path| crate::platform::child_process_path(path);
        assert!(
            catalog.preset_ini.contains(&format!(
                "\nmodel = {}\nmmproj = {}\n",
                plain(&model_path).display(),
                plain(&projector).display()
            )),
            "{}",
            catalog.preset_ini
        );
        assert!(!catalog.preset_ini.contains(r"\\?\"));
        std::fs::write(directory.join("mmproj-F16.gguf"), b"other").unwrap();
        assert!(generate_llama_cpp_router_catalog(library)
            .await
            .unwrap_err()
            .to_string()
            .contains("multiple mmproj"));
    }

    /// A GGUF header carrying only a trained context length.
    fn write_gguf_with_context(path: &Path, tokens: u64) {
        let key = b"gemma-embedding2.context_length";
        let mut bytes = b"GGUF".to_vec();
        bytes.extend_from_slice(&3_u32.to_le_bytes());
        bytes.extend_from_slice(&0_u64.to_le_bytes());
        bytes.extend_from_slice(&1_u64.to_le_bytes());
        bytes.extend_from_slice(&(key.len() as u64).to_le_bytes());
        bytes.extend_from_slice(key);
        bytes.extend_from_slice(&10_u32.to_le_bytes());
        bytes.extend_from_slice(&tokens.to_le_bytes());
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn pooled_batches_follow_the_served_and_trained_context() {
        let root = tempfile::TempDir::new().unwrap();
        let batch = |trained: Option<u64>, served| {
            let model = root.path().join(format!("{trained:?}-{served:?}.gguf"));
            if let Some(tokens) = trained {
                write_gguf_with_context(&model, tokens);
            }
            LlamaCppServingMode::Embedding
                .options(&model, served)
                .into_iter()
                .find(|(option, _)| *option == "ubatch-size")
                .map(|(_, value)| value)
                .unwrap()
        };
        // The served context sets the input length, capped by the trained context.
        assert_eq!(batch(Some(262_144), Some(32_768)), "32768");
        assert_eq!(batch(Some(2048), Some(32_768)), "2048");
        // Without one, the startup default applies; never the 256K trained
        // context, and never more than a short-context model was trained for.
        assert_eq!(batch(Some(262_144), None), "8192");
        assert_eq!(batch(Some(512), None), "512");
        assert_eq!(batch(None, Some(4096)), "4096");
        let unknown = root.path().join("missing.gguf");
        assert_eq!(
            LlamaCppServingMode::Reranking.cli_args(&unknown, None),
            [
                "--reranking",
                "--batch-size",
                "8192",
                "--ubatch-size",
                "8192"
            ]
        );
        assert!(LlamaCppServingMode::Generation
            .options(&unknown, None)
            .is_empty());
    }

    /// A GGUF header declaring attention causality and a trained context.
    fn write_gguf_with_causality(path: &Path, causal: bool, tokens: u64) {
        let mut bytes = b"GGUF".to_vec();
        bytes.extend_from_slice(&3_u32.to_le_bytes());
        bytes.extend_from_slice(&0_u64.to_le_bytes());
        bytes.extend_from_slice(&2_u64.to_le_bytes());
        for (key, value_type, value) in [
            (
                &b"modern-bert.attention.causal"[..],
                7_u32,
                vec![u8::from(causal)],
            ),
            (
                &b"modern-bert.context_length"[..],
                10,
                tokens.to_le_bytes().to_vec(),
            ),
        ] {
            bytes.extend_from_slice(&(key.len() as u64).to_le_bytes());
            bytes.extend_from_slice(key);
            bytes.extend_from_slice(&value_type.to_le_bytes());
            bytes.extend_from_slice(&value);
        }
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn non_causal_decision_models_get_a_pooled_micro_batch() {
        // Laya (ModernBERT) must fit its whole input in one micro-batch; Kev
        // is causal and keeps llama.cpp's own batching.
        let root = tempfile::TempDir::new().unwrap();
        let laya = root.path().join("laya.gguf");
        let kev = root.path().join("kev.gguf");
        write_gguf_with_causality(&laya, false, 8192);
        write_gguf_with_causality(&kev, true, 262_144);
        let laya_mode = LlamaCppServingMode::for_model("decision", &laya);
        assert_eq!(laya_mode, LlamaCppServingMode::PooledDecision);
        assert_eq!(
            laya_mode.cli_args(&laya, None),
            ["--batch-size", "8192", "--ubatch-size", "8192"]
        );
        assert_eq!(
            laya_mode.cli_args(&laya, Some(2048)),
            ["--batch-size", "2048", "--ubatch-size", "2048"]
        );
        assert_eq!(
            LlamaCppServingMode::for_model("decision", &kev),
            LlamaCppServingMode::Generation
        );
        // A non-causal model of another type is not reclassified by this rule.
        assert_eq!(
            LlamaCppServingMode::for_model("llm", &laya),
            LlamaCppServingMode::Generation
        );
        assert_eq!(
            LlamaCppServingMode::for_model("reranker", &kev),
            LlamaCppServingMode::Reranking
        );
    }

    #[test]
    fn llama_cpp_router_catalog_sorts_and_writes_preset_entries() {
        let root = tempfile::TempDir::new().unwrap();
        write_gguf_with_context(&root.path().join("embedding.gguf"), 2048);
        let catalog = LlamaCppRouterCatalog::from_entries(vec![
            LlamaCppRouterCatalogEntry {
                model_id: "llm/zeta/model".to_string(),
                alias: "llm/zeta/model".to_string(),
                model_type: "llm".to_string(),
                model_path: root.path().join("zeta.gguf"),
            },
            LlamaCppRouterCatalogEntry {
                model_id: "llm/alpha/model".to_string(),
                alias: "llm/alpha/model".to_string(),
                model_type: "llm".to_string(),
                model_path: root.path().join("alpha.gguf"),
            },
            LlamaCppRouterCatalogEntry {
                model_id: "embedding/qwen/model".to_string(),
                alias: "embedding/qwen/model".to_string(),
                model_type: "embedding".to_string(),
                model_path: root.path().join("embedding.gguf"),
            },
            LlamaCppRouterCatalogEntry {
                model_id: "reranker/qwen/model".to_string(),
                alias: "reranker/qwen/model".to_string(),
                model_type: "reranker".to_string(),
                model_path: root.path().join("reranker.gguf"),
            },
        ])
        .unwrap();
        let preset = catalog
            .preset_ini
            .replace(root.path().to_string_lossy().as_ref(), "/models")
            .replace('\\', "/");

        assert_eq!(catalog.entries[0].model_id, "embedding/qwen/model");
        assert_eq!(catalog.entries[1].model_id, "llm/alpha/model");
        assert_eq!(catalog.entries[3].model_id, "reranker/qwen/model");
        assert!(preset.contains("[*]\nload-on-startup = false"));
        assert!(
            catalog.preset_ini.find("[llm/alpha/model]").unwrap()
                < catalog.preset_ini.find("[llm/zeta/model]").unwrap()
        );
        assert!(preset.contains("model = /models/alpha.gguf"));
        assert!(preset.contains("alias = llm/zeta/model"));
        assert!(preset.contains(
            "[embedding/qwen/model]\nmodel = /models/embedding.gguf\nalias = embedding/qwen/model\nembedding = true\nbatch-size = 2048\nubatch-size = 2048\n"
        ));
        assert!(preset.contains(
            "[reranker/qwen/model]\nmodel = /models/reranker.gguf\nalias = reranker/qwen/model\nreranking = true\nbatch-size = 8192\nubatch-size = 8192"
        ));
    }

    #[tokio::test]
    async fn runtime_profile_service_seeds_and_persists_default_profile() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let service = runtime_profile_service(temp_dir.path());

        let snapshot = service.snapshot().await.unwrap();

        assert!(snapshot.success);
        assert_eq!(snapshot.snapshot.profiles.len(), 1);
        assert_eq!(
            snapshot
                .snapshot
                .default_profile_id
                .as_ref()
                .map(RuntimeProfileId::as_str),
            Some("ollama-default")
        );
        assert!(temp_dir
            .path()
            .join("launcher-data/metadata/runtime-profiles.json")
            .exists());
    }

    #[tokio::test]
    async fn runtime_profile_service_updates_routes_and_requires_known_profiles() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let service = runtime_profile_service(temp_dir.path());
        let route = ModelRuntimeRoute {
            provider: RuntimeProviderId::Ollama,
            model_id: "llm/test/model".to_string(),
            profile_id: Some(RuntimeProfileId::parse("ollama-default").unwrap()),
            auto_load: true,
        };

        service.set_model_route(route).await.unwrap();
        let snapshot = service.snapshot().await.unwrap();

        assert_eq!(snapshot.snapshot.routes.len(), 1);
        assert_eq!(
            snapshot.snapshot.routes[0].provider,
            RuntimeProviderId::Ollama
        );
        assert_eq!(snapshot.snapshot.routes[0].model_id, "llm/test/model");

        let invalid_route = ModelRuntimeRoute {
            provider: RuntimeProviderId::Ollama,
            model_id: "llm/test/model".to_string(),
            profile_id: Some(RuntimeProfileId::parse("missing-profile").unwrap()),
            auto_load: true,
        };
        assert!(service.set_model_route(invalid_route).await.is_err());
    }

    #[tokio::test]
    async fn routes_follow_a_relocated_model_without_duplicating_one() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let service = runtime_profile_service(temp_dir.path());
        let route = |provider, model_id: &str, auto_load| ModelRuntimeRoute {
            provider,
            model_id: model_id.to_string(),
            profile_id: None,
            auto_load,
        };
        for route in [
            route(RuntimeProviderId::Ollama, "audio/ltx/model", true),
            route(RuntimeProviderId::LlamaCpp, "audio/ltx/model", false),
            // The new identity already has its own llama.cpp route; it stays.
            route(RuntimeProviderId::LlamaCpp, "video/ltx/model", true),
            route(RuntimeProviderId::Ollama, "llm/other/model", false),
        ] {
            service.set_model_route(route).await.unwrap();
        }
        service
            .remap_model_routes("audio/ltx/model".into(), "video/ltx/model".into())
            .await
            .unwrap();
        let routes = service.snapshot().await.unwrap().snapshot.routes;
        assert_eq!(routes.len(), 3, "{routes:?}");
        for expected in [
            route(RuntimeProviderId::Ollama, "llm/other/model", false),
            route(RuntimeProviderId::Ollama, "video/ltx/model", true),
            route(RuntimeProviderId::LlamaCpp, "video/ltx/model", true),
        ] {
            assert!(routes.contains(&expected), "{expected:?} in {routes:?}");
        }
    }

    #[tokio::test]
    async fn runtime_profile_service_resolves_model_route_endpoint() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let service = runtime_profile_service(temp_dir.path());
        let mut profile = RuntimeProfileConfig::default_ollama();
        profile.profile_id = RuntimeProfileId::parse("ollama-route").unwrap();
        profile.name = "Ollama Route".to_string();
        profile.endpoint_url = RuntimeEndpointUrl::parse("http://127.0.0.1:12557").ok();
        profile.port = RuntimePort::parse(12557).ok();
        service.upsert_profile(profile).await.unwrap();
        service
            .set_model_route(ModelRuntimeRoute {
                provider: RuntimeProviderId::Ollama,
                model_id: "llm/test/model".to_string(),
                profile_id: Some(RuntimeProfileId::parse("ollama-route").unwrap()),
                auto_load: true,
            })
            .await
            .unwrap();

        let routed_endpoint = service
            .resolve_model_endpoint(RuntimeProviderId::Ollama, "llm/test/model", None)
            .await
            .unwrap();
        assert_eq!(routed_endpoint.as_str(), "http://127.0.0.1:12557/");

        let explicit_endpoint = service
            .resolve_model_endpoint(
                RuntimeProviderId::Ollama,
                "llm/test/model",
                Some(RuntimeProfileId::parse("ollama-default").unwrap()),
            )
            .await
            .unwrap();
        assert_eq!(explicit_endpoint.as_str(), "http://127.0.0.1:11434/");
    }

    #[tokio::test]
    async fn runtime_profile_service_does_not_default_onnx_model_endpoint_to_global_profile() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let service = runtime_profile_service(temp_dir.path());

        let ollama_endpoint = service
            .resolve_model_endpoint(RuntimeProviderId::Ollama, "unrouted/model", None)
            .await
            .unwrap();
        assert_eq!(ollama_endpoint.as_str(), "http://127.0.0.1:11434/");

        let onnx_error = service
            .resolve_model_endpoint(RuntimeProviderId::OnnxRuntime, "unrouted/model", None)
            .await
            .unwrap_err()
            .to_string();

        assert!(onnx_error.contains("runtime profile id is required"));
    }

    #[tokio::test]
    async fn runtime_profile_service_routes_same_model_id_by_provider() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let service = runtime_profile_service(temp_dir.path());

        let mut ollama = RuntimeProfileConfig::default_ollama();
        ollama.profile_id = RuntimeProfileId::parse("ollama-route").unwrap();
        ollama.name = "Ollama Route".to_string();
        ollama.endpoint_url = RuntimeEndpointUrl::parse("http://127.0.0.1:12557").ok();
        ollama.port = RuntimePort::parse(12557).ok();
        service.upsert_profile(ollama).await.unwrap();

        let mut llama = managed_llama_cpp_profile("llama-route");
        llama.endpoint_url = RuntimeEndpointUrl::parse("http://127.0.0.1:18088").ok();
        llama.port = RuntimePort::parse(18088).ok();
        service.upsert_profile(llama).await.unwrap();

        service
            .set_model_route(ModelRuntimeRoute {
                provider: RuntimeProviderId::Ollama,
                model_id: "shared/model".to_string(),
                profile_id: Some(RuntimeProfileId::parse("ollama-route").unwrap()),
                auto_load: true,
            })
            .await
            .unwrap();
        service
            .set_model_route(ModelRuntimeRoute {
                provider: RuntimeProviderId::LlamaCpp,
                model_id: "shared/model".to_string(),
                profile_id: Some(RuntimeProfileId::parse("llama-route").unwrap()),
                auto_load: false,
            })
            .await
            .unwrap();

        let ollama_endpoint = service
            .resolve_model_endpoint(RuntimeProviderId::Ollama, "shared/model", None)
            .await
            .unwrap();
        let llama_endpoint = service
            .resolve_model_endpoint(RuntimeProviderId::LlamaCpp, "shared/model", None)
            .await
            .unwrap();

        assert_eq!(ollama_endpoint.as_str(), "http://127.0.0.1:12557/");
        assert_eq!(llama_endpoint.as_str(), "http://127.0.0.1:18088/");
        assert_eq!(
            service
                .model_route_auto_load(RuntimeProviderId::Ollama, "shared/model")
                .await
                .unwrap(),
            Some(true)
        );
        assert_eq!(
            service
                .model_route_auto_load(RuntimeProviderId::LlamaCpp, "shared/model")
                .await
                .unwrap(),
            Some(false)
        );
    }

    #[tokio::test]
    async fn runtime_profile_service_reads_model_route_auto_load_policy() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let service = runtime_profile_service(temp_dir.path());

        assert_eq!(
            service
                .model_route_auto_load(RuntimeProviderId::Ollama, "llm/test/model")
                .await
                .unwrap(),
            None
        );
        service
            .set_model_route(ModelRuntimeRoute {
                provider: RuntimeProviderId::Ollama,
                model_id: "llm/test/model".to_string(),
                profile_id: Some(RuntimeProfileId::parse("ollama-default").unwrap()),
                auto_load: false,
            })
            .await
            .unwrap();

        assert_eq!(
            service
                .model_route_auto_load(RuntimeProviderId::Ollama, "llm/test/model")
                .await
                .unwrap(),
            Some(false)
        );
    }

    #[tokio::test]
    async fn runtime_profile_service_migrates_legacy_routes_to_provider_scope() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let config_path = temp_dir
            .path()
            .join("launcher-data/metadata/runtime-profiles.json");
        std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
        let legacy_config = serde_json::json!({
            "schema_version": 1,
            "cursor": "runtime-profiles:7",
            "profiles": [RuntimeProfileConfig::default_ollama()],
            "routes": [
                {
                    "model_id": "llm/test/model",
                    "profile_id": "ollama-default",
                    "auto_load": false
                },
                {
                    "model_id": "ambiguous/model",
                    "auto_load": true
                }
            ],
            "default_profile_id": "ollama-default"
        });
        std::fs::write(
            &config_path,
            serde_json::to_vec_pretty(&legacy_config).unwrap(),
        )
        .unwrap();

        let service = runtime_profile_service(temp_dir.path());
        let snapshot = service.snapshot().await.unwrap();

        assert_eq!(
            snapshot.snapshot.schema_version,
            RUNTIME_PROFILES_SCHEMA_VERSION
        );
        assert_eq!(snapshot.snapshot.routes.len(), 1);
        assert_eq!(
            snapshot.snapshot.routes[0].provider,
            RuntimeProviderId::Ollama
        );
        assert_eq!(snapshot.snapshot.routes[0].model_id, "llm/test/model");
        assert!(!snapshot.snapshot.routes[0].auto_load);

        let persisted: Value =
            serde_json::from_slice(&std::fs::read(config_path).unwrap()).unwrap();
        assert_eq!(persisted["schema_version"], RUNTIME_PROFILES_SCHEMA_VERSION);
        assert_eq!(persisted["routes"][0]["provider"], "ollama");
        assert_eq!(persisted["routes"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn runtime_profile_service_rejects_stopped_model_operation_routes() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let service = runtime_profile_service(temp_dir.path());

        let stopped = service
            .resolve_model_endpoint_for_operation(
                RuntimeProviderId::Ollama,
                "llm/test/model",
                Some(RuntimeProfileId::parse("ollama-default").unwrap()),
            )
            .await;
        assert!(stopped.unwrap_err().to_string().contains("is not running"));

        service
            .record_profile_lifecycle_status(RuntimeProfileStatus {
                profile_id: RuntimeProfileId::parse("ollama-default").unwrap(),
                state: RuntimeLifecycleState::Running,
                endpoint_url: RuntimeEndpointUrl::parse("http://127.0.0.1:11434").ok(),
                pid: Some(1234),
                log_path: None,
                last_error: None,
                runtime_version: None,
            })
            .unwrap();
        let running = service
            .resolve_model_endpoint_for_operation(
                RuntimeProviderId::Ollama,
                "llm/test/model",
                Some(RuntimeProfileId::parse("ollama-default").unwrap()),
            )
            .await
            .unwrap();
        assert_eq!(running.as_str(), "http://127.0.0.1:11434/");
    }

    #[tokio::test]
    async fn runtime_profile_service_allows_external_model_operation_routes() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let service = runtime_profile_service(temp_dir.path());
        let mut profile = RuntimeProfileConfig::default_ollama();
        profile.profile_id = RuntimeProfileId::parse("ollama-external").unwrap();
        profile.name = "External Ollama".to_string();
        profile.management_mode = RuntimeManagementMode::External;
        profile.endpoint_url = RuntimeEndpointUrl::parse("http://192.0.2.10:11434").ok();
        profile.port = RuntimePort::parse(11434).ok();
        service.upsert_profile(profile).await.unwrap();

        let endpoint = service
            .resolve_model_endpoint_for_operation(
                RuntimeProviderId::Ollama,
                "llm/test/model",
                Some(RuntimeProfileId::parse("ollama-external").unwrap()),
            )
            .await
            .unwrap();

        assert_eq!(endpoint.as_str(), "http://192.0.2.10:11434/");
    }

    #[tokio::test]
    async fn runtime_profile_service_resolves_default_ollama_endpoint() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let service = runtime_profile_service(temp_dir.path());

        let endpoint = service
            .resolve_profile_endpoint(RuntimeProviderId::Ollama, None)
            .await
            .unwrap();

        assert_eq!(endpoint.as_str(), "http://127.0.0.1:11434/");
    }

    #[tokio::test]
    async fn runtime_profile_service_derives_managed_launch_specs() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let service = runtime_profile_service(temp_dir.path());

        let mut gpu_profile = RuntimeProfileConfig::default_ollama();
        gpu_profile.profile_id = RuntimeProfileId::parse("ollama-gpu").unwrap();
        gpu_profile.name = "Ollama GPU".to_string();
        gpu_profile.endpoint_url = None;
        gpu_profile.port = None;
        gpu_profile.device.mode = RuntimeDeviceMode::Gpu;
        gpu_profile.device.device_id = Some("1".to_string());
        service.upsert_profile(gpu_profile).await.unwrap();

        let specs = service.list_managed_profile_launch_specs().await.unwrap();
        assert_eq!(specs.len(), 2);

        let default_spec = specs
            .iter()
            .find(|spec| spec.profile_id.as_str() == "ollama-default")
            .unwrap();
        assert_eq!(default_spec.port.value(), 11434);
        assert_eq!(
            default_spec.launch_strategy,
            RuntimeProfileLaunchStrategy::BinaryProcess(
                RuntimeProfileBinaryLaunchKind::OllamaServe
            )
        );
        assert_eq!(
            default_spec.endpoint_url.as_str(),
            "http://127.0.0.1:11434/"
        );
        assert_eq!(
            default_spec.env_vars.get("OLLAMA_HOST").map(String::as_str),
            Some("127.0.0.1:11434")
        );
        assert!(default_spec
            .pid_file
            .ends_with("runtime-profiles/ollama/ollama-default/runtime.pid"));
        assert!(default_spec
            .log_file
            .ends_with("runtime-profiles/ollama/ollama-default/runtime.log"));

        let gpu_spec = specs
            .iter()
            .find(|spec| spec.profile_id.as_str() == "ollama-gpu")
            .unwrap();
        assert_ne!(gpu_spec.port.value(), 11434);
        assert_eq!(
            gpu_spec.endpoint_url.as_str(),
            format!("http://127.0.0.1:{}/", gpu_spec.port.value())
        );
        assert_eq!(
            gpu_spec
                .env_vars
                .get("CUDA_VISIBLE_DEVICES")
                .map(String::as_str),
            Some("1")
        );
        // Device 1 is counted in PCI bus order, as nvidia-smi counts it.
        assert_eq!(
            gpu_spec
                .env_vars
                .get("CUDA_DEVICE_ORDER")
                .map(String::as_str),
            Some("PCI_BUS_ID")
        );
        assert_eq!(
            gpu_spec
                .env_vars
                .get("PUMAS_RUNTIME_PROFILE_ID")
                .map(String::as_str),
            Some("ollama-gpu")
        );
    }

    #[tokio::test]
    async fn runtime_profile_service_rejects_managed_port_collisions() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let service = runtime_profile_service(temp_dir.path());

        let mut duplicate_port_profile = RuntimeProfileConfig::default_ollama();
        duplicate_port_profile.profile_id = RuntimeProfileId::parse("ollama-duplicate").unwrap();
        duplicate_port_profile.name = "Ollama Duplicate".to_string();

        let result = service.upsert_profile(duplicate_port_profile).await;
        let error = result.unwrap_err().to_string();
        assert!(error.contains("runtime profile port collision: 11434"));
        assert!(error.contains("ollama-default"));
        assert!(error.contains("leave the port blank"));
    }

    #[tokio::test]
    async fn parallel_requests_are_refused_where_pumas_cannot_set_them() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let service = runtime_profile_service(temp_dir.path());

        let mut router = managed_llama_cpp_profile("llama-router");
        router.scheduler.parallel_requests = Some(0);
        let error = service.upsert_profile(router.clone()).await.unwrap_err();
        assert!(error.to_string().contains("at least 1"), "{error}");
        router.scheduler.parallel_requests = Some(6);
        service.upsert_profile(router).await.unwrap();

        // An ONNX host takes no slot setting from a preset.
        let mut onnx = managed_onnx_runtime_profile("onnx-slots");
        onnx.scheduler.parallel_requests = Some(2);
        let error = service.upsert_profile(onnx).await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("does not take a parallel-requests"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn runtime_profile_service_derives_cpu_visibility_env() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let service = runtime_profile_service(temp_dir.path());

        let mut cpu_profile = RuntimeProfileConfig::default_ollama();
        cpu_profile.profile_id = RuntimeProfileId::parse("ollama-cpu").unwrap();
        cpu_profile.name = "Ollama CPU".to_string();
        cpu_profile.endpoint_url = None;
        cpu_profile.port = None;
        cpu_profile.device.mode = RuntimeDeviceMode::Cpu;
        service.upsert_profile(cpu_profile).await.unwrap();

        let specs = service.list_managed_profile_launch_specs().await.unwrap();
        let cpu_spec = specs
            .iter()
            .find(|spec| spec.profile_id.as_str() == "ollama-cpu")
            .unwrap();

        assert_eq!(
            cpu_spec
                .env_vars
                .get("CUDA_VISIBLE_DEVICES")
                .map(String::as_str),
            Some("")
        );
        assert_eq!(
            cpu_spec
                .env_vars
                .get("HIP_VISIBLE_DEVICES")
                .map(String::as_str),
            Some("")
        );
        assert_eq!(
            cpu_spec
                .env_vars
                .get("ROCR_VISIBLE_DEVICES")
                .map(String::as_str),
            Some("")
        );
        // ggml's Vulkan backend: an empty list leaves it no device.
        assert_eq!(
            cpu_spec
                .env_vars
                .get("GGML_VK_VISIBLE_DEVICES")
                .map(String::as_str),
            Some("")
        );
    }

    #[tokio::test]
    async fn runtime_profile_service_derives_llama_cpp_router_launch_specs() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let service = runtime_profile_service(temp_dir.path());

        let mut profile = managed_llama_cpp_profile("llama-router-gpu");
        profile.name = "llama.cpp GPU Router".to_string();
        profile.endpoint_url = RuntimeEndpointUrl::parse("http://127.0.0.1:18080").ok();
        profile.port = RuntimePort::parse(18080).ok();
        profile.device.mode = RuntimeDeviceMode::Gpu;
        profile.device.device_id = Some("1".to_string());
        profile.device.gpu_layers = Some(35);
        profile.device.tensor_split = Some(vec![3.0, 1.0]);
        service.upsert_profile(profile).await.unwrap();

        let specs = service.list_managed_profile_launch_specs().await.unwrap();
        let spec = specs
            .iter()
            .find(|spec| spec.profile_id.as_str() == "llama-router-gpu")
            .unwrap();

        assert_eq!(spec.provider, RuntimeProviderId::LlamaCpp);
        assert_eq!(
            spec.launch_strategy,
            RuntimeProfileLaunchStrategy::BinaryProcess(
                RuntimeProfileBinaryLaunchKind::LlamaCppRouter
            )
        );
        assert_eq!(spec.port.value(), 18080);
        assert!(spec
            .runtime_dir
            .ends_with("runtime-profiles/llama-cpp/llama-router-gpu"));
        assert_eq!(
            spec.extra_args,
            vec![
                "--host".to_string(),
                "127.0.0.1".to_string(),
                "--port".to_string(),
                "18080".to_string(),
                "--models-dir".to_string(),
                temp_dir
                    .path()
                    .join("shared-resources")
                    .join("models")
                    .to_string_lossy()
                    .to_string(),
                "--n-gpu-layers".to_string(),
                "35".to_string(),
                "--tensor-split".to_string(),
                "3,1".to_string(),
                // The router's slots, explicit (see `serving::parallel_requests`).
                "--parallel".to_string(),
                "4".to_string(),
                "--kv-unified".to_string(),
            ]
        );
        assert_eq!(
            spec.env_vars
                .get("CUDA_VISIBLE_DEVICES")
                .map(String::as_str),
            Some("1")
        );
    }

    #[tokio::test]
    async fn runtime_profile_service_defaults_llama_cpp_gpu_to_full_offload() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let service = runtime_profile_service(temp_dir.path());

        let mut profile = managed_llama_cpp_profile("llama-router-gpu-default");
        profile.name = "llama.cpp GPU Default".to_string();
        profile.endpoint_url = RuntimeEndpointUrl::parse("http://127.0.0.1:18081").ok();
        profile.port = RuntimePort::parse(18081).ok();
        profile.device.mode = RuntimeDeviceMode::Gpu;
        profile.device.gpu_layers = None;
        service.upsert_profile(profile).await.unwrap();

        let specs = service.list_managed_profile_launch_specs().await.unwrap();
        let spec = specs
            .iter()
            .find(|spec| spec.profile_id.as_str() == "llama-router-gpu-default")
            .unwrap();

        assert!(spec
            .extra_args
            .windows(2)
            .any(|window| window == ["--n-gpu-layers", "-1"]));
    }

    #[tokio::test]
    async fn runtime_profile_service_resolves_implicit_managed_llama_cpp_endpoint() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let service = runtime_profile_service(temp_dir.path());

        let mut profile = managed_llama_cpp_profile("llama-router-auto-port");
        profile.endpoint_url = None;
        profile.port = None;
        service.upsert_profile(profile).await.unwrap();

        let spec = service
            .list_managed_profile_launch_specs()
            .await
            .unwrap()
            .into_iter()
            .find(|spec| spec.profile_id.as_str() == "llama-router-auto-port")
            .unwrap();
        let endpoint = service
            .resolve_model_endpoint(
                RuntimeProviderId::LlamaCpp,
                "embedding/qwen/model",
                Some(RuntimeProfileId::parse("llama-router-auto-port").unwrap()),
            )
            .await
            .unwrap();

        assert_eq!(endpoint, spec.endpoint_url);
    }

    #[test]
    fn runtime_profile_service_serializes_profile_operations() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let service = runtime_profile_service(temp_dir.path());
        let profile_id = RuntimeProfileId::parse("ollama-default").unwrap();

        let guard = service
            .begin_profile_operation(profile_id.clone())
            .expect("first profile operation should start");
        let overlapping = service.begin_profile_operation(profile_id.clone());
        assert!(overlapping.is_err());

        drop(guard);
        let next = service.begin_profile_operation(profile_id);
        assert!(next.is_ok());
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    async fn launch_sleeping_fixture(
        service: &RuntimeProfileService,
        root: &Path,
        profile_id: &RuntimeProfileId,
    ) -> u32 {
        let spec = service
            .managed_profile_launch_spec(profile_id.clone())
            .await
            .unwrap();
        let config = crate::process::BinaryLaunchConfig {
            tag: "fixture".into(),
            version_dir: root.to_path_buf(),
            binary_path: PathBuf::from("/bin/sh"),
            command: None,
            extra_args: vec!["-c".into(), "exec sleep 30".into()],
            env_vars: HashMap::new(),
            pid_file: spec.pid_file.clone(),
            log_file: Some(spec.log_file.clone()),
            ready_timeout: Duration::ZERO,
            health_check_url: None,
        };
        let guard = service.begin_profile_operation(profile_id.clone()).unwrap();
        let receipt = service
            .process_owner
            .launch(config, spec, None, None, guard)
            .await
            .unwrap();
        receipt.observation.unwrap().pid.unwrap()
    }

    /// The next pushed feed, which must be one `StatusChanged` for `profile_id`.
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    async fn next_status_change(
        updates: &mut broadcast::Receiver<RuntimeProfileUpdateFeed>,
        profile_id: &RuntimeProfileId,
    ) -> RuntimeProfileUpdateFeed {
        let feed = tokio::time::timeout(Duration::from_secs(10), updates.recv())
            .await
            .expect("a status change is pushed without a status read")
            .unwrap();
        assert_eq!(feed.events.len(), 1);
        assert_eq!(
            feed.events[0].event_kind,
            RuntimeProfileEventKind::StatusChanged
        );
        assert_eq!(feed.events[0].profile_id.as_ref(), Some(profile_id));
        feed
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    async fn profile_status(
        service: &RuntimeProfileService,
        profile_id: &RuntimeProfileId,
    ) -> RuntimeProfileStatus {
        service
            .snapshot()
            .await
            .unwrap()
            .snapshot
            .statuses
            .into_iter()
            .find(|status| &status.profile_id == profile_id)
            .unwrap()
    }

    /// Nothing else is pushed within a settle window.
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    async fn assert_no_further_push(updates: &mut broadcast::Receiver<RuntimeProfileUpdateFeed>) {
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(matches!(
            updates.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    fn kill_process(pid: u32) {
        let killed = std::process::Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status()
            .unwrap();
        assert!(killed.success());
    }

    /// SF-03: a managed child that dies without a stop request pushes its
    /// terminal state on the update stream; nobody has to read status first.
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn killed_managed_child_publishes_failed_terminal_state() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let service = runtime_profile_service(temp_dir.path());
        let profile_id = RuntimeProfileId::parse("ollama-default").unwrap();
        // Align the event journal with the seeded configuration's cursor.
        service.snapshot().await.unwrap();
        let mut updates = service.subscribe_updates();
        let pid = launch_sleeping_fixture(&service, temp_dir.path(), &profile_id).await;

        next_status_change(&mut updates, &profile_id).await;
        let running = service.snapshot().await.unwrap().snapshot;
        let status = profile_status(&service, &profile_id).await;
        assert_eq!(status.state, RuntimeLifecycleState::Running);
        assert_eq!(status.pid, Some(pid));

        kill_process(pid);

        // The push carries the cursor of the terminal state's journal entry.
        let terminal = next_status_change(&mut updates, &profile_id).await;
        let snapshot = service.snapshot().await.unwrap().snapshot;
        assert_eq!(snapshot.cursor, terminal.cursor);
        let status = profile_status(&service, &profile_id).await;
        assert_eq!(status.state, RuntimeLifecycleState::Failed);
        assert!(status
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("Managed runtime exited")));
        let feed = service
            .list_updates_since(Some(running.cursor.as_str()))
            .await
            .unwrap()
            .feed;
        assert_eq!(feed.events.len(), 1);
        assert_eq!(feed.cursor, terminal.cursor);
    }

    /// SF-03: a requested stop publishes exactly one terminal `Stopped`, with
    /// no error and no intermediate `Stopping` push.
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn requested_stop_publishes_exactly_one_stopped_state() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let service = runtime_profile_service(temp_dir.path());
        let profile_id = RuntimeProfileId::parse("ollama-default").unwrap();
        service.snapshot().await.unwrap();
        let mut updates = service.subscribe_updates();
        launch_sleeping_fixture(&service, temp_dir.path(), &profile_id).await;
        next_status_change(&mut updates, &profile_id).await;

        assert!(service.process_owner.stop(&profile_id).await.unwrap());

        let terminal = next_status_change(&mut updates, &profile_id).await;
        assert_no_further_push(&mut updates).await;
        let snapshot = service.snapshot().await.unwrap().snapshot;
        assert_eq!(snapshot.cursor, terminal.cursor);
        let status = profile_status(&service, &profile_id).await;
        assert_eq!(status.state, RuntimeLifecycleState::Stopped);
        assert_eq!(status.last_error, None);
        assert_eq!(status.pid, None);
    }

    /// SF-03: after a crash, a relaunch pushes in order Running, Failed,
    /// Running: the crashed session's terminal push always precedes the new
    /// session's, because a relaunch is admitted only after the old worker
    /// (and its final publish) has been joined.
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn crash_then_relaunch_publishes_running_failed_running_in_order() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let service = runtime_profile_service(temp_dir.path());
        let profile_id = RuntimeProfileId::parse("ollama-default").unwrap();
        service.snapshot().await.unwrap();
        let mut updates = service.subscribe_updates();
        let mut observed = Vec::new();

        let first = launch_sleeping_fixture(&service, temp_dir.path(), &profile_id).await;
        next_status_change(&mut updates, &profile_id).await;
        observed.push(profile_status(&service, &profile_id).await.state);

        kill_process(first);
        next_status_change(&mut updates, &profile_id).await;
        observed.push(profile_status(&service, &profile_id).await.state);

        // Draining the crashed session reports its failure and publishes
        // nothing new: the terminal state was already pushed.
        assert!(service.process_owner.stop(&profile_id).await.is_err());
        assert_no_further_push(&mut updates).await;

        let second = launch_sleeping_fixture(&service, temp_dir.path(), &profile_id).await;
        assert_ne!(second, first);
        next_status_change(&mut updates, &profile_id).await;
        let relaunched = profile_status(&service, &profile_id).await;
        observed.push(relaunched.state);
        assert_eq!(relaunched.pid, Some(second));
        assert_eq!(relaunched.last_error, None);

        assert_eq!(
            observed,
            vec![
                RuntimeLifecycleState::Running,
                RuntimeLifecycleState::Failed,
                RuntimeLifecycleState::Running,
            ]
        );
        assert_no_further_push(&mut updates).await;
        assert!(service.process_owner.stop(&profile_id).await.unwrap());
    }

    #[tokio::test]
    async fn runtime_profile_status_changes_emit_update_events() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let service = runtime_profile_service(temp_dir.path());
        let mut updates = service.subscribe_updates();
        let snapshot = service.snapshot().await.unwrap();
        let cursor = snapshot.snapshot.cursor.clone();

        let stopped_event = service.record_default_ollama_status(false).await.unwrap();
        assert!(stopped_event.is_none());

        let running_event = service.record_default_ollama_status(true).await.unwrap();
        assert_eq!(
            running_event.as_ref().map(|event| event.event_kind),
            Some(RuntimeProfileEventKind::StatusChanged)
        );
        let pushed_feed = tokio::time::timeout(Duration::from_secs(1), updates.recv())
            .await
            .expect("runtime profile update should be pushed")
            .expect("runtime profile update channel should remain open");
        assert_eq!(pushed_feed.events.len(), 1);
        assert_eq!(
            pushed_feed.events[0].event_kind,
            RuntimeProfileEventKind::StatusChanged
        );

        let feed = service
            .list_updates_since(Some(cursor.as_str()))
            .await
            .unwrap();
        assert!(feed.success);
        assert_eq!(feed.feed.events.len(), 1);
        assert_eq!(
            feed.feed.events[0]
                .profile_id
                .as_ref()
                .map(RuntimeProfileId::as_str),
            Some("ollama-default")
        );
        assert!(!feed.feed.snapshot_required);

        let snapshot = service.snapshot().await.unwrap();
        assert_eq!(
            snapshot.snapshot.statuses[0].state,
            RuntimeLifecycleState::Running
        );
        assert_eq!(snapshot.snapshot.cursor, feed.feed.cursor);
    }

    #[tokio::test]
    async fn runtime_profile_config_mutations_push_snapshot_required_update() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        let service = runtime_profile_service(temp_dir.path());
        let mut updates = service.subscribe_updates();
        let mut profile = RuntimeProfileConfig::default_ollama();
        profile.profile_id = RuntimeProfileId::parse("ollama-extra").unwrap();
        profile.name = "Ollama Extra".to_string();
        profile.endpoint_url = None;
        profile.port = None;

        service.upsert_profile(profile).await.unwrap();

        let pushed_feed = tokio::time::timeout(Duration::from_secs(1), updates.recv())
            .await
            .expect("runtime profile mutation should push an update")
            .expect("runtime profile update channel should remain open");
        assert!(pushed_feed.snapshot_required);
        assert!(pushed_feed.stale_cursor);
        assert!(pushed_feed.events.is_empty());
    }
}
