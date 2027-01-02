//! Runtime profile contract types.
//!
//! These DTOs describe backend-owned local runtime profiles and model routes.
//! They intentionally contain no process lifecycle behavior; provider adapters
//! and services consume these contracts in later implementation slices.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

const RUNTIME_PROFILE_CURSOR_ZERO: &str = "runtime-profiles:0";
pub const RUNTIME_PROFILES_SCHEMA_VERSION: u32 = 2;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct RuntimeProfileId(String);

impl RuntimeProfileId {
    pub fn parse(value: impl AsRef<str>) -> std::result::Result<Self, String> {
        let trimmed = value.as_ref().trim();
        if trimmed.is_empty() {
            return Err("runtime profile id is required".to_string());
        }
        if !trimmed
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        {
            return Err(
                "runtime profile id may only contain ASCII letters, numbers, '.', '-', or '_'"
                    .to_string(),
            );
        }
        Ok(Self(trimmed.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct RuntimeEndpointUrl(String);

impl RuntimeEndpointUrl {
    pub fn parse(value: impl AsRef<str>) -> std::result::Result<Self, String> {
        let trimmed = value.as_ref().trim();
        if trimmed.is_empty() {
            return Err("runtime endpoint URL is required".to_string());
        }
        let parsed = url::Url::parse(trimmed)
            .map_err(|err| format!("runtime endpoint URL is invalid: {err}"))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err("runtime endpoint URL must use http or https".to_string());
        }
        if parsed.host().is_none() {
            return Err("runtime endpoint URL must include a host".to_string());
        }
        Ok(Self(parsed.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether the endpoint is on this machine (`localhost`, `*.localhost`,
    /// 127.0.0.0/8 or `::1`). External runtime profiles may also name a
    /// provider on another host.
    pub fn is_loopback(&self) -> bool {
        let Ok(url) = url::Url::parse(&self.0) else {
            return false;
        };
        match url.host() {
            Some(url::Host::Ipv4(address)) => address.is_loopback(),
            Some(url::Host::Ipv6(address)) => address.is_loopback(),
            Some(url::Host::Domain(name)) => {
                let name = name.trim_end_matches('.').to_ascii_lowercase();
                name == "localhost" || name.ends_with(".localhost")
            }
            None => false,
        }
    }

    /// A remote provider reached over plain `http`: prompts, images and
    /// outputs cross the network unencrypted.
    pub fn is_plaintext_remote(&self) -> bool {
        url::Url::parse(&self.0).is_ok_and(|url| url.scheme() == "http") && !self.is_loopback()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct RuntimePort(u16);

impl RuntimePort {
    pub fn parse(value: u16) -> std::result::Result<Self, String> {
        if value == 0 {
            return Err("runtime port must be greater than zero".to_string());
        }
        Ok(Self(value))
    }

    pub fn value(&self) -> u16 {
        self.0
    }
}

/// A provider's persisted id.
///
/// Deprecated (ADR 0014): [`crate::plugins::PluginId`] replaces this closed
/// enum and serializes identically; a plugin added by a manifest has no
/// variant here. Kept, with its conversions, until phase 5.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RuntimeProviderId {
    Torch,
    // Retired: Pumas ran a local Ollama until v0.9.0. Kept so profiles and
    // routes written then still load; see `local_ollama`. A plain comment
    // keeps the contract schema a single enum.
    Ollama,
    LlamaCpp,
    OnnxRuntime,
    Basalt,
    // trellis.cpp's `trellis-server`, one process per image-to-3D model. A
    // plain comment keeps the contract schema a single enum.
    TrellisCpp,
    // stable-diffusion.cpp's `sd-server`, one process per multi-component
    // image or video model (ADR 0011).
    SdCpp,
    // Strata from its official releases; one API server and engine per
    // model (ADR 0012).
    Strata,
    // vLLM's OpenAI-compatible server, one process per model, in a managed
    // Python environment (ADR 0014, Tier 1).
    Vllm,
    // SGLang's OpenAI-compatible server, one process per model, in a managed
    // Python environment (ADR 0014, Tier 1).
    Sglang,
}

/// A provider mode's persisted id.
///
/// Deprecated (ADR 0014): [`crate::plugins::PluginModeId`] replaces this
/// closed enum and serializes identically. Kept until phase 5.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RuntimeProviderMode {
    TorchServe,
    // Retired with `RuntimeProviderId::Ollama`.
    OllamaServe,
    LlamaCppRouter,
    LlamaCppDedicated,
    OnnxServe,
    BasaltServe,
    // One managed `trellis-server` process serving one model's weights.
    TrellisServe,
    // One managed `sd-server` process serving one model's declared components.
    SdServe,
    // One managed Strata API server and engine serving one model.
    StrataServe,
    // One managed vLLM server serving one model.
    VllmServe,
    // One managed SGLang server serving one model.
    SglangServe,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RuntimeManagementMode {
    Managed,
    External,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RuntimeDeviceMode {
    Auto,
    Cpu,
    Gpu,
    Hybrid,
    SpecificDevice,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum LlamaCppProfileMode {
    Router,
    Dedicated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RuntimeLifecycleState {
    Unknown,
    Stopped,
    Starting,
    Running,
    Stopping,
    Failed,
    External,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub struct RuntimeDeviceSettings {
    pub mode: RuntimeDeviceMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_layers: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tensor_split: Option<Vec<f32>>,
    /// Layers of a mixture-of-experts model whose routed expert weights
    /// llama.cpp keeps in system memory (`--n-cpu-moe`), with every layer on
    /// the GPU. Unset: for a GPU or hybrid placement without a layer count,
    /// Pumas chooses it at each launch from the model's tensors and the free
    /// GPU memory. `0` keeps every expert on the GPU.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_moe_layers: Option<u32>,
    /// Free memory, in MiB, llama.cpp's `--fit` leaves on each GPU, which
    /// Pumas also keeps free when it places a mixture-of-experts model.
    /// Unset: the installed llama.cpp build's own default. Passed to llama.cpp
    /// as `--fit-target` whenever Pumas places the experts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fit_target_mib: Option<u32>,
    /// The smallest context llama.cpp's `--fit` may set, which Pumas reserves
    /// a KV cache for when no context is requested. Unset: the build's own
    /// default. Passed as `--fit-ctx` whenever Pumas places the experts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fit_min_context: Option<u32>,
    /// The physical batch llama.cpp reserves compute buffers for. Unset: the
    /// build's own default. Passed as `--ubatch-size` whenever Pumas places
    /// the experts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ubatch_size: Option<u32>,
}

impl Default for RuntimeDeviceSettings {
    fn default() -> Self {
        Self {
            mode: RuntimeDeviceMode::Auto,
            device_id: None,
            gpu_layers: None,
            tensor_split: None,
            cpu_moe_layers: None,
            fit_target_mib: None,
            fit_min_context: None,
            ubatch_size: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub struct RuntimeSchedulerSettings {
    #[serde(default)]
    pub auto_load: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent_models: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_alive_seconds: Option<u64>,
    /// Requests the preset's runtime serves at once for each model (its
    /// slots), for runtimes that take them per process: the llama.cpp
    /// router and Basalt (`--parallel`). A dedicated llama.cpp run uses it when the run sets none. Unset lets
    /// Pumas choose (see `serving::parallel_requests`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parallel_requests: Option<u32>,
}

impl Default for RuntimeSchedulerSettings {
    fn default() -> Self {
        Self {
            auto_load: true,
            max_concurrent_models: None,
            keep_alive_seconds: None,
            parallel_requests: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub struct RuntimeProfileConfig {
    pub profile_id: RuntimeProfileId,
    pub provider: RuntimeProviderId,
    pub provider_mode: RuntimeProviderMode,
    pub management_mode: RuntimeManagementMode,
    pub name: String,
    #[serde(default = "default_profile_enabled")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_url: Option<RuntimeEndpointUrl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<RuntimePort>,
    #[serde(default)]
    pub device: RuntimeDeviceSettings,
    #[serde(default)]
    pub scheduler: RuntimeSchedulerSettings,
    /// Installed runtime version this managed profile launches, such as
    /// `b9082+cuda-12` for llama.cpp. `None` follows the runtime's active
    /// version at each launch. Profiles that name different versions run as
    /// separate processes at the same time; a running instance keeps the
    /// version it started with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_version: Option<String>,
    /// Values of the launch options the runtime's plugin declares for its
    /// presets (`get_runtime_providers` `preset_options`), keyed by option
    /// id. An unset option takes its declared default.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub options: BTreeMap<String, PresetOptionValue>,
}

/// The value of one preset launch option: on or off for a flag, the chosen
/// value's id for a choice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(untagged)]
pub enum PresetOptionValue {
    Flag(bool),
    Choice(String),
}

impl RuntimeProfileConfig {
    /// A profile whose process Pumas launches, on the default device and
    /// scheduling settings, following the runtime's active version, with its
    /// port chosen at launch.
    pub fn managed(
        profile_id: RuntimeProfileId,
        provider: RuntimeProviderId,
        provider_mode: RuntimeProviderMode,
        name: impl Into<String>,
    ) -> Self {
        Self {
            profile_id,
            provider,
            provider_mode,
            management_mode: RuntimeManagementMode::Managed,
            name: name.into(),
            enabled: true,
            endpoint_url: None,
            port: None,
            device: RuntimeDeviceSettings::default(),
            scheduler: RuntimeSchedulerSettings::default(),
            runtime_version: None,
            options: BTreeMap::new(),
        }
    }
}

fn default_profile_enabled() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub struct ModelRuntimeRoute {
    pub provider: RuntimeProviderId,
    pub model_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<RuntimeProfileId>,
    #[serde(default)]
    pub auto_load: bool,
    /// The name clients call the model by when it is served on this route and
    /// the serve request names no alias of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_alias: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub struct RuntimeProfileStatus {
    pub profile_id: RuntimeProfileId,
    pub state: RuntimeLifecycleState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_url: Option<RuntimeEndpointUrl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// Installed runtime version the running instance was launched from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub struct RuntimeProfilesSnapshot {
    pub schema_version: u32,
    pub cursor: String,
    pub profiles: Vec<RuntimeProfileConfig>,
    pub routes: Vec<ModelRuntimeRoute>,
    pub statuses: Vec<RuntimeProfileStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_profile_id: Option<RuntimeProfileId>,
}

impl RuntimeProfilesSnapshot {
    pub fn empty() -> Self {
        Self {
            schema_version: RUNTIME_PROFILES_SCHEMA_VERSION,
            cursor: RUNTIME_PROFILE_CURSOR_ZERO.to_string(),
            profiles: Vec::new(),
            routes: Vec::new(),
            statuses: Vec::new(),
            default_profile_id: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct RuntimeProfilesConfigFile {
    pub schema_version: u32,
    pub cursor: String,
    pub profiles: Vec<RuntimeProfileConfig>,
    pub routes: Vec<ModelRuntimeRoute>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_profile_id: Option<RuntimeProfileId>,
    /// Providers Pumas has already given a default profile after their
    /// runtime was installed. A provider listed here never gets another, so
    /// a default profile the user deleted stays deleted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub seeded_default_providers: Vec<RuntimeProviderId>,
}

impl RuntimeProfilesConfigFile {
    /// A new install's configuration: no profile until a runtime is installed
    /// (`RuntimeProfileService::seed_default_profiles`).
    pub fn default_seed() -> Self {
        Self {
            schema_version: RUNTIME_PROFILES_SCHEMA_VERSION,
            cursor: RUNTIME_PROFILE_CURSOR_ZERO.to_string(),
            default_profile_id: None,
            profiles: Vec::new(),
            routes: Vec::new(),
            seeded_default_providers: Vec::new(),
        }
    }

    pub fn snapshot(&self) -> RuntimeProfilesSnapshot {
        RuntimeProfilesSnapshot {
            schema_version: self.schema_version,
            cursor: self.cursor.clone(),
            profiles: self.profiles.clone(),
            routes: self.routes.clone(),
            statuses: self
                .profiles
                .iter()
                .map(|profile| {
                    let retired = profile.provider == RuntimeProviderId::Ollama;
                    RuntimeProfileStatus {
                        profile_id: profile.profile_id.clone(),
                        state: match profile.management_mode {
                            _ if retired => RuntimeLifecycleState::Stopped,
                            RuntimeManagementMode::Managed => RuntimeLifecycleState::Stopped,
                            RuntimeManagementMode::External => RuntimeLifecycleState::External,
                        },
                        endpoint_url: profile.endpoint_url.clone(),
                        pid: None,
                        log_path: None,
                        last_error: retired.then(|| crate::local_ollama::REMOVED_REASON.into()),
                        runtime_version: None,
                    }
                })
                .collect(),
            default_profile_id: self.default_profile_id.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RuntimeProfileEventKind {
    ProfileCreated,
    ProfileUpdated,
    ProfileDeleted,
    RouteUpdated,
    RouteDeleted,
    StatusChanged,
    SnapshotRequired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub struct RuntimeProfileEvent {
    pub cursor: String,
    pub event_kind: RuntimeProfileEventKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<RuntimeProfileId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<RuntimeProviderId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub producer_revision: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub struct RuntimeProfileUpdateFeed {
    pub cursor: String,
    pub events: Vec<RuntimeProfileEvent>,
    pub stale_cursor: bool,
    pub snapshot_required: bool,
}

impl RuntimeProfileUpdateFeed {
    pub fn empty(cursor: Option<&str>) -> Self {
        Self {
            cursor: cursor.unwrap_or(RUNTIME_PROFILE_CURSOR_ZERO).to_string(),
            events: Vec::new(),
            stale_cursor: false,
            snapshot_required: false,
        }
    }

    pub fn snapshot_required(cursor: String) -> Self {
        Self {
            cursor,
            events: Vec::new(),
            stale_cursor: true,
            snapshot_required: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub struct RuntimeProfilesSnapshotResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub snapshot: RuntimeProfilesSnapshot,
}

impl RuntimeProfilesSnapshotResponse {
    pub fn empty_success() -> Self {
        Self {
            success: true,
            error: None,
            snapshot: RuntimeProfilesSnapshot::empty(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct RuntimeProfileUpdateFeedResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub feed: RuntimeProfileUpdateFeed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct RuntimeProfileMutationResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<RuntimeProfileId>,
    #[serde(default)]
    pub snapshot_required: bool,
}

impl RuntimeProfileMutationResponse {
    pub fn success(profile_id: Option<RuntimeProfileId>) -> Self {
        Self {
            success: true,
            error: None,
            profile_id,
            snapshot_required: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn runtime_profile_id_rejects_empty_or_unsafe_values() {
        assert!(RuntimeProfileId::parse("llama-cpp-default").is_ok());
        assert!(RuntimeProfileId::parse("").is_err());
        assert!(RuntimeProfileId::parse("../torch").is_err());
        assert!(RuntimeProfileId::parse("torch default").is_err());
    }

    #[test]
    fn runtime_endpoint_url_accepts_http_urls_only() {
        let endpoint = RuntimeEndpointUrl::parse("http://127.0.0.1:11434").unwrap();
        assert_eq!(endpoint.as_str(), "http://127.0.0.1:11434/");
        assert!(RuntimeEndpointUrl::parse("https://runtime.example.test").is_ok());
        assert!(RuntimeEndpointUrl::parse("file:///tmp/socket").is_err());
    }

    #[test]
    fn remote_endpoints_are_accepted_and_plaintext_remote_is_identified() {
        let parse = |url| RuntimeEndpointUrl::parse(url).unwrap();
        for local in [
            "http://127.0.0.1:11434",
            "http://[::1]:1",
            "http://localhost:8080",
        ] {
            assert!(parse(local).is_loopback(), "{local}");
            assert!(!parse(local).is_plaintext_remote(), "{local}");
        }
        // External profiles keep accepting providers on other hosts.
        assert!(!parse("https://provider.example/v1").is_loopback());
        assert!(!parse("https://provider.example/v1").is_plaintext_remote());
        assert!(parse("http://192.0.2.10:11434").is_plaintext_remote());
    }

    #[test]
    fn runtime_contract_serializes_with_snake_case_fields() {
        let profile = RuntimeProfileConfig {
            endpoint_url: RuntimeEndpointUrl::parse("http://127.0.0.1:18080").ok(),
            port: RuntimePort::parse(18080).ok(),
            ..RuntimeProfileConfig::managed(
                RuntimeProfileId::parse("llama-cpp-default").unwrap(),
                RuntimeProviderId::LlamaCpp,
                RuntimeProviderMode::LlamaCppRouter,
                "llama.cpp Default",
            )
        };
        let encoded = serde_json::to_value(&profile).unwrap();

        assert_eq!(encoded["profile_id"], json!("llama-cpp-default"));
        assert_eq!(encoded["provider"], json!("llama_cpp"));
        assert_eq!(encoded["provider_mode"], json!("llama_cpp_router"));
        assert_eq!(encoded["management_mode"], json!("managed"));
        assert_eq!(encoded["endpoint_url"], json!("http://127.0.0.1:18080/"));
        assert_eq!(encoded["port"], json!(18080));
    }

    #[test]
    fn runtime_route_contract_requires_provider_scope() {
        let route = ModelRuntimeRoute {
            provider: RuntimeProviderId::LlamaCpp,
            model_id: "llm/example/model".to_string(),
            profile_id: Some(RuntimeProfileId::parse("llama-default").unwrap()),
            auto_load: true,
            model_alias: None,
        };
        let encoded = serde_json::to_value(&route).unwrap();

        assert_eq!(encoded["provider"], json!("llama_cpp"));
        assert_eq!(encoded["model_id"], json!("llm/example/model"));
        assert!(serde_json::from_value::<ModelRuntimeRoute>(json!({
            "model_id": "llm/example/model",
            "profile_id": "llama-default",
            "auto_load": true
        }))
        .is_err());
    }

    #[test]
    fn empty_runtime_update_feed_preserves_cursor() {
        let feed = RuntimeProfileUpdateFeed::empty(Some("runtime-profiles:42"));
        assert_eq!(feed.cursor, "runtime-profiles:42");
        assert!(feed.events.is_empty());
        assert!(!feed.stale_cursor);
        assert!(!feed.snapshot_required);
    }

    #[test]
    fn a_new_install_starts_without_a_profile_or_a_default() {
        let snapshot = RuntimeProfilesConfigFile::default_seed().snapshot();

        assert_eq!(snapshot.schema_version, RUNTIME_PROFILES_SCHEMA_VERSION);
        assert!(snapshot.profiles.is_empty());
        assert!(snapshot.statuses.is_empty());
        assert_eq!(snapshot.default_profile_id, None);
    }
}
