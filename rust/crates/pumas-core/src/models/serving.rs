//! User-directed model serving contract types.
//!
//! These DTOs describe the renderer/backend contract for loading a model into a
//! local serving endpoint. They intentionally contain no provider lifecycle or
//! memory scheduling behavior; serving services and provider adapters consume
//! these contracts in later implementation slices.

use serde::{Deserialize, Serialize};

use super::{RuntimeDeviceMode, RuntimeEndpointUrl, RuntimeProfileId, RuntimeProviderId};

const SERVING_CURSOR_ZERO: &str = "serving:0";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ServingEndpointMode {
    NotConfigured,
    ProviderEndpoint,
    PumasGateway,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ServedModelLoadState {
    Requested,
    Loading,
    Loaded,
    Unloading,
    Unloaded,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ModelServeErrorSeverity {
    NonCritical,
    Critical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ModelServeErrorCode {
    InvalidRequest,
    ModelNotFound,
    ModelNotExecutable,
    ProfileNotFound,
    ProfileStopped,
    UnsupportedProvider,
    UnsupportedPlacement,
    DeviceUnavailable,
    InsufficientMemory,
    ProviderLoadFailed,
    MissingRuntime,
    InvalidFormat,
    /// The provider does not serve the model's task (its category).
    UnsupportedTask,
    EndpointUnavailable,
    DuplicateModelAlias,
    AmbiguousModelRouting,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub struct ModelServeError {
    pub code: ModelServeErrorCode,
    pub severity: ModelServeErrorSeverity,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<RuntimeProfileId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<RuntimeProviderId>,
}

impl ModelServeError {
    pub fn non_critical(code: ModelServeErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            severity: ModelServeErrorSeverity::NonCritical,
            message: message.into(),
            model_id: None,
            profile_id: None,
            provider: None,
        }
    }

    pub fn for_model(mut self, model_id: impl Into<String>) -> Self {
        self.model_id = Some(model_id.into());
        self
    }

    pub fn for_profile(mut self, profile_id: RuntimeProfileId) -> Self {
        self.profile_id = Some(profile_id);
        self
    }

    pub fn for_provider(mut self, provider: RuntimeProviderId) -> Self {
        self.provider = Some(provider);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ModelServingConfig {
    pub provider: RuntimeProviderId,
    pub profile_id: RuntimeProfileId,
    pub device_mode: RuntimeDeviceMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_layers: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tensor_split: Option<Vec<f32>>,
    /// Layers of a mixture-of-experts model whose routed expert weights stay
    /// in system memory (llama.cpp `--n-cpu-moe`); unset lets Pumas choose
    /// from the model's tensors and the free GPU memory at launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_moe_layers: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_size: Option<u32>,
    /// Requests the runtime serves at once for this model (its slots), where
    /// the run may set them; unset lets Pumas choose (see
    /// `serving::parallel_requests`). A set `context_size` is then each
    /// request's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parallel_requests: Option<u32>,
    #[serde(default)]
    pub keep_loaded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_alias: Option<String>,
}

impl ModelServingConfig {
    pub fn validate_numeric_bounds(&self, model_id: &str) -> Vec<ModelServeError> {
        let mut errors = Vec::new();

        if self
            .device_id
            .as_ref()
            .is_some_and(|device_id| device_id.trim().is_empty())
        {
            errors.push(
                ModelServeError::non_critical(
                    ModelServeErrorCode::InvalidRequest,
                    "device_id cannot be empty when provided",
                )
                .for_model(model_id)
                .for_profile(self.profile_id.clone())
                .for_provider(self.provider),
            );
        }

        if self.gpu_layers.is_some_and(|gpu_layers| gpu_layers < -1) {
            errors.push(
                ModelServeError::non_critical(
                    ModelServeErrorCode::InvalidRequest,
                    "gpu_layers must be -1 or greater",
                )
                .for_model(model_id)
                .for_profile(self.profile_id.clone())
                .for_provider(self.provider),
            );
        }

        if let Some(tensor_split) = &self.tensor_split {
            if tensor_split.is_empty()
                || tensor_split
                    .iter()
                    .any(|value| !value.is_finite() || *value <= 0.0)
            {
                errors.push(
                    ModelServeError::non_critical(
                        ModelServeErrorCode::InvalidRequest,
                        "tensor_split values must be finite positive numbers",
                    )
                    .for_model(model_id)
                    .for_profile(self.profile_id.clone())
                    .for_provider(self.provider),
                );
            }
        }

        if self.context_size == Some(0) {
            errors.push(
                ModelServeError::non_critical(
                    ModelServeErrorCode::InvalidRequest,
                    "context_size must be greater than zero",
                )
                .for_model(model_id)
                .for_profile(self.profile_id.clone())
                .for_provider(self.provider),
            );
        }

        if self.parallel_requests == Some(0) {
            errors.push(
                ModelServeError::non_critical(
                    ModelServeErrorCode::InvalidRequest,
                    "parallel_requests must be at least 1",
                )
                .for_model(model_id)
                .for_profile(self.profile_id.clone())
                .for_provider(self.provider),
            );
        }

        if self
            .model_alias
            .as_ref()
            .is_some_and(|model_alias| model_alias.trim().is_empty())
        {
            errors.push(
                ModelServeError::non_critical(
                    ModelServeErrorCode::InvalidRequest,
                    "model_alias cannot be empty when provided",
                )
                .for_model(model_id)
                .for_profile(self.profile_id.clone())
                .for_provider(self.provider),
            );
        }

        errors
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ServeModelRequest {
    pub model_id: String,
    pub config: ModelServingConfig,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct UnserveModelRequest {
    pub model_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<RuntimeProviderId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<RuntimeProfileId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_alias: Option<String>,
    /// End the responses that run on the model instead of waiting for them, and
    /// its runtime process if that does not let go of the model. Also hurries an
    /// unload that waits already.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub force: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ModelServeValidationResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub valid: bool,
    pub errors: Vec<ModelServeError>,
    pub warnings: Vec<ModelServeError>,
}

impl ModelServeValidationResponse {
    pub fn from_errors(errors: Vec<ModelServeError>) -> Self {
        Self {
            success: true,
            error: None,
            valid: errors.is_empty(),
            errors,
            warnings: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub struct ServingEndpointStatus {
    pub endpoint_mode: ServingEndpointMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_url: Option<RuntimeEndpointUrl>,
    #[serde(default)]
    pub model_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl ServingEndpointStatus {
    pub fn not_configured() -> Self {
        Self {
            endpoint_mode: ServingEndpointMode::NotConfigured,
            endpoint_url: None,
            model_count: 0,
            message: Some("Serving endpoint is not configured".to_string()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub struct ServedModelStatus {
    pub model_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_alias: Option<String>,
    pub provider: RuntimeProviderId,
    pub profile_id: RuntimeProfileId,
    pub load_state: ServedModelLoadState,
    pub device_mode: RuntimeDeviceMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_layers: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tensor_split: Option<Vec<f32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_size: Option<u32>,
    #[serde(default)]
    pub keep_loaded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_url: Option<RuntimeEndpointUrl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loaded_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<ModelServeError>,
    /// Whether the serving's server turns the model's tool-call markup into
    /// OpenAI `tool_calls`, and why not when it does not. Absent where Pumas
    /// chooses no parser for the runtime.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<ServedOutputParsing>,
    /// Whether the serving's server returns the model's thinking apart from
    /// its answer, and why not when it does not. Absent where Pumas chooses
    /// no parser for the runtime.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<ServedOutputParsing>,
}

/// Whether a serving's server parses one kind of model output (tool calls,
/// reasoning) into its OpenAI fields: the parser it runs and what chose it,
/// or why it runs none. Tagged by `state`, as capability availability is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ServedOutputParsing {
    Available {
        /// The server's own name for the parser it runs (`hermes`).
        parser: String,
        /// What chose the parser.
        chosen_by: ParserChoiceSource,
    },
    Unavailable {
        /// Why the server runs no parser; callers branch on this.
        reason: ParserUnavailableReason,
        /// The reason in words, for people: what was read and what to do.
        detail: String,
    },
}

impl ServedOutputParsing {
    /// The server runs `parser`, chosen by `chosen_by`.
    pub fn selected(parser: impl Into<String>, chosen_by: ParserChoiceSource) -> Self {
        Self::Available {
            parser: parser.into(),
            chosen_by,
        }
    }

    /// The server runs no parser, for `reason`, explained by `detail`.
    pub fn unavailable(reason: ParserUnavailableReason, detail: impl Into<String>) -> Self {
        Self::Unavailable {
            reason,
            detail: detail.into(),
        }
    }

    /// Whether the server runs a parser.
    pub fn available(&self) -> bool {
        matches!(self, Self::Available { .. })
    }
}

/// Why a serving's server runs no parser of one kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ParserUnavailableReason {
    /// The plugin's rules match nothing in the model's files.
    NoMatchingRule,
    /// The serving preset turns the parser off.
    PresetOff,
    /// The plugin declares no parsers of this kind.
    NotDeclared,
}

/// What chose the parser a serving runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ParserChoiceSource {
    /// The plugin's rules, matched against the model's chat template and
    /// `config.json`.
    Model,
    /// The serving preset's option.
    Preset,
}

/// The parsers a Tier 1 server launch chose for its model.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ServedOutputParsers {
    pub tool_calls: Option<ServedOutputParsing>,
    pub reasoning: Option<ServedOutputParsing>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RouterObservationState {
    Connecting,
    Current,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RouterCatalogState {
    Current,
    Pending,
    Uncertain,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct RouterProfileSyncStatus {
    pub profile_id: RuntimeProfileId,
    pub generation: u64,
    pub observation_state: RouterObservationState,
    pub catalog_state: RouterCatalogState,
    pub pending_model_ids: Vec<String>,
    pub last_error: Option<String>,
}

impl RouterProfileSyncStatus {
    pub fn is_observation_current(&self) -> bool {
        self.observation_state == RouterObservationState::Current
            && self.catalog_state != RouterCatalogState::Uncertain
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub struct ServingStatusSnapshot {
    pub schema_version: u32,
    pub cursor: String,
    pub endpoint: ServingEndpointStatus,
    pub served_models: Vec<ServedModelStatus>,
    #[serde(default)]
    pub router_profiles: Vec<RouterProfileSyncStatus>,
    pub last_errors: Vec<ModelServeError>,
    /// The starts Pumas is busy with now.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub loads: Vec<LoadInProgress>,
    /// The unloads Pumas is busy with now.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unloads: Vec<UnloadInProgress>,
    /// Loaded models that the owner wanted to unload, and that stayed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_unloads: Vec<FailedUnload>,
}

/// A model start Pumas is busy with. It can take as long as the runtime says
/// that it goes on, so its age is shown and its owner can end it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub struct LoadInProgress {
    pub model_id: String,
    pub profile_id: RuntimeProfileId,
    /// RFC 3339.
    pub started_at: String,
    /// `unserve_model` ends it. A load that cannot be stopped has a time limit.
    pub can_be_stopped: bool,
}

/// An unload Pumas is busy with. The model takes no new requests, and those that
/// run on it finish first, unless the owner forces the unload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub struct UnloadInProgress {
    pub model_id: String,
    pub profile_id: RuntimeProfileId,
    /// RFC 3339.
    pub started_at: String,
    /// The responses it waits for.
    pub waits_for: u32,
    /// The other models in the same runtime process. They end too if the
    /// process has to be ended because it does not react to a forced unload.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also_stops: Vec<String>,
    /// The owner does not wait for its responses.
    pub forced: bool,
}

/// The owner's last unload of a model that is still loaded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub struct FailedUnload {
    pub model_id: String,
    pub profile_id: RuntimeProfileId,
    /// RFC 3339.
    pub failed_at: String,
    pub reason: String,
    /// A forced unload ends the runtime process, and these models with it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub force_also_stops: Vec<String>,
}

/// Where a served model's request capacity was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RequestCapacitySource {
    /// The runtime reported its slots just now (llama.cpp or Basalt `/slots`).
    Runtime,
    /// What Pumas launched the runtime with; the runtime was not asked.
    Launch,
    /// The runtime serves one request at a time by design (the Torch
    /// sidecar holds one lock per device).
    RuntimeDesign,
    /// Nobody Pumas can ask says: an external runtime without `/slots`.
    Unknown,
}

/// How many requests one served model's runtime serves at once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub struct ServedRequestCapacity {
    pub model_id: String,
    pub profile_id: RuntimeProfileId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_alias: Option<String>,
    /// Requests served at once; requests beyond them wait in the runtime.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slots: Option<u32>,
    /// Requests being served now, when the runtime reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub busy: Option<u32>,
    /// Tokens each request may hold, when Pumas set them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_per_request: Option<u32>,
    pub source: RequestCapacitySource,
}

impl ServingStatusSnapshot {
    pub fn empty() -> Self {
        Self {
            schema_version: 1,
            cursor: SERVING_CURSOR_ZERO.to_string(),
            endpoint: ServingEndpointStatus::not_configured(),
            served_models: Vec::new(),
            router_profiles: Vec::new(),
            last_errors: Vec::new(),
            loads: Vec::new(),
            unloads: Vec::new(),
            failed_unloads: Vec::new(),
        }
    }

    /// The models that the runtime process of this one holds besides it.
    pub fn others_in_runtime(&self, model_id: &str, profile_id: &RuntimeProfileId) -> Vec<String> {
        use ServedModelLoadState::{Failed, Unloaded};
        let rows = self.served_models.iter().filter(|row| {
            row.profile_id == *profile_id
                && row.model_id != model_id
                && match row.load_state {
                    Unloaded => false,
                    // What became of the load is not known.
                    Failed => (row.last_error.as_ref())
                        .is_some_and(|error| error.code == ModelServeErrorCode::Unknown),
                    _ => true,
                }
        });
        rows.map(|row| row.model_id.clone()).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub struct ServingStatusResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub snapshot: ServingStatusSnapshot,
    /// How many requests each served model's runtime takes at once, read when
    /// the status is requested (`get_serving_status`); update events and
    /// snapshots carry none.
    #[serde(default)]
    pub request_capacity: Vec<ServedRequestCapacity>,
}

impl ServingStatusResponse {
    pub fn empty_success() -> Self {
        Self {
            success: true,
            error: None,
            snapshot: ServingStatusSnapshot::empty(),
            request_capacity: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ServingStatusEventKind {
    ModelLoaded,
    ModelUnloaded,
    LoadFailed,
    SnapshotRequired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub struct ServingStatusEvent {
    pub cursor: String,
    pub event_kind: ServingStatusEventKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<RuntimeProfileId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<RuntimeProviderId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub struct ServingStatusUpdateFeed {
    pub cursor: String,
    pub events: Vec<ServingStatusEvent>,
    pub stale_cursor: bool,
    pub snapshot_required: bool,
}

impl ServingStatusUpdateFeed {
    pub fn empty(cursor: Option<&str>) -> Self {
        Self {
            cursor: cursor.unwrap_or(SERVING_CURSOR_ZERO).to_string(),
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ServingStatusUpdateFeedResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub feed: ServingStatusUpdateFeed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ServeModelResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub loaded: bool,
    pub loaded_models_unchanged: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<ServedModelStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_error: Option<ModelServeError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<ServingStatusSnapshot>,
}

impl ServeModelResponse {
    pub fn non_critical_failure(error: ModelServeError) -> Self {
        Self {
            success: true,
            error: None,
            loaded: false,
            loaded_models_unchanged: true,
            status: None,
            load_error: Some(error),
            snapshot: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct UnserveModelResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub unloaded: bool,
    /// The runtime did not let go of the model, and Pumas did not end it because
    /// of these other models in it. The same request with `force` ends them too.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub force_also_stops: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<ServingStatusSnapshot>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn serving_config() -> ModelServingConfig {
        ModelServingConfig {
            provider: RuntimeProviderId::LlamaCpp,
            profile_id: RuntimeProfileId::parse("llama-router").unwrap(),
            device_mode: RuntimeDeviceMode::Hybrid,
            device_id: Some("cuda:0".to_string()),
            gpu_layers: Some(32),
            tensor_split: Some(vec![1.0, 2.0]),
            cpu_moe_layers: None,
            context_size: Some(4096),
            parallel_requests: None,
            keep_loaded: true,
            model_alias: Some("local-model".to_string()),
        }
    }

    #[test]
    fn serving_contract_serializes_with_snake_case_fields() {
        let request = ServeModelRequest {
            model_id: "models/example".to_string(),
            config: serving_config(),
        };
        let encoded = serde_json::to_value(&request).unwrap();

        assert_eq!(encoded["model_id"], json!("models/example"));
        assert_eq!(encoded["config"]["provider"], json!("llama_cpp"));
        assert_eq!(encoded["config"]["profile_id"], json!("llama-router"));
        assert_eq!(encoded["config"]["device_mode"], json!("hybrid"));
        assert_eq!(encoded["config"]["gpu_layers"], json!(32));
        assert_eq!(encoded["config"]["tensor_split"], json!([1.0, 2.0]));
        assert_eq!(encoded["config"]["context_size"], json!(4096));
        assert_eq!(encoded["config"]["keep_loaded"], json!(true));
    }

    #[test]
    fn unserve_contract_serializes_provider_scoped_identity() {
        let request = UnserveModelRequest {
            model_id: "models/example".to_string(),
            provider: Some(RuntimeProviderId::LlamaCpp),
            profile_id: Some(RuntimeProfileId::parse("llama-router").unwrap()),
            model_alias: Some("local-model".to_string()),
            force: false,
        };
        let encoded = serde_json::to_value(&request).unwrap();

        // A client from before it can be forced says nothing of that.
        assert!(encoded.get("force").is_none());
        let old: UnserveModelRequest = serde_json::from_value(encoded.clone()).unwrap();
        assert!(!old.force);
        assert_eq!(encoded["model_id"], json!("models/example"));
        assert_eq!(encoded["provider"], json!("llama_cpp"));
        assert_eq!(encoded["profile_id"], json!("llama-router"));
        assert_eq!(encoded["model_alias"], json!("local-model"));
    }

    #[test]
    fn served_model_status_contract_serializes_provider_scoped_identity() {
        let status = ServedModelStatus {
            model_id: "models/example".to_string(),
            model_alias: Some("local-model".to_string()),
            provider: RuntimeProviderId::LlamaCpp,
            profile_id: RuntimeProfileId::parse("llama-router").unwrap(),
            load_state: ServedModelLoadState::Loaded,
            device_mode: RuntimeDeviceMode::Gpu,
            device_id: Some("cuda:0".to_string()),
            gpu_layers: Some(35),
            tensor_split: None,
            context_size: Some(4096),
            keep_loaded: true,
            endpoint_url: RuntimeEndpointUrl::parse("http://127.0.0.1:18080").ok(),
            memory_bytes: Some(1024),
            loaded_at: Some("2026-05-11T00:00:00Z".to_string()),
            last_error: None,
            tool_calls: None,
            reasoning: None,
        };
        let encoded = serde_json::to_value(&status).unwrap();

        assert_eq!(encoded["model_id"], json!("models/example"));
        assert_eq!(encoded["model_alias"], json!("local-model"));
        assert_eq!(encoded["provider"], json!("llama_cpp"));
        assert_eq!(encoded["profile_id"], json!("llama-router"));
        assert_eq!(encoded["load_state"], json!("loaded"));
        assert_eq!(encoded["device_mode"], json!("gpu"));
        assert_eq!(encoded["endpoint_url"], json!("http://127.0.0.1:18080/"));

        let decoded: ServedModelStatus = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, status);
    }

    #[test]
    fn serving_config_numeric_validation_returns_non_critical_errors() {
        let config = ModelServingConfig {
            gpu_layers: Some(-2),
            tensor_split: Some(vec![1.0, 0.0]),
            cpu_moe_layers: None,
            context_size: Some(0),
            parallel_requests: None,
            model_alias: Some("   ".to_string()),
            device_id: Some("".to_string()),
            ..serving_config()
        };

        let errors = config.validate_numeric_bounds("models/example");

        assert_eq!(errors.len(), 5);
        assert!(errors
            .iter()
            .all(|error| error.severity == ModelServeErrorSeverity::NonCritical));
        assert!(errors
            .iter()
            .all(|error| error.code == ModelServeErrorCode::InvalidRequest));
        assert!(errors
            .iter()
            .all(|error| error.model_id.as_deref() == Some("models/example")));
    }

    #[test]
    fn validation_response_marks_invalid_when_errors_exist() {
        let error = ModelServeError::non_critical(
            ModelServeErrorCode::ProfileStopped,
            "selected profile is not running",
        )
        .for_model("models/example")
        .for_profile(RuntimeProfileId::parse("llama-cpp-default").unwrap())
        .for_provider(RuntimeProviderId::LlamaCpp);

        let response = ModelServeValidationResponse::from_errors(vec![error.clone()]);
        let encoded = serde_json::to_value(&response).unwrap();

        assert!(response.success);
        assert!(!response.valid);
        assert_eq!(encoded["errors"][0]["severity"], json!("non_critical"));
        assert_eq!(encoded["errors"][0]["code"], json!("profile_stopped"));
        assert_eq!(
            encoded["errors"][0]["profile_id"],
            json!("llama-cpp-default")
        );
    }

    #[test]
    fn non_critical_load_failure_preserves_existing_models_by_default() {
        let response = ServeModelResponse::non_critical_failure(
            ModelServeError::non_critical(
                ModelServeErrorCode::InsufficientMemory,
                "selected placement does not fit available memory",
            )
            .for_model("models/example"),
        );
        let encoded = serde_json::to_value(&response).unwrap();

        assert!(response.success);
        assert!(!response.loaded);
        assert!(response.loaded_models_unchanged);
        assert_eq!(encoded["load_error"]["severity"], json!("non_critical"));
        assert_eq!(encoded["load_error"]["code"], json!("insufficient_memory"));
    }

    #[test]
    fn empty_serving_snapshot_reports_not_configured_endpoint() {
        let snapshot = ServingStatusSnapshot::empty();

        assert_eq!(snapshot.schema_version, 1);
        assert_eq!(snapshot.cursor, "serving:0");
        assert!(snapshot.served_models.is_empty());
        assert_eq!(
            snapshot.endpoint.endpoint_mode,
            ServingEndpointMode::NotConfigured
        );
    }
}

#[cfg(test)]
mod router_sync_tests {
    use super::*;

    #[test]
    fn router_sync_serializes_freshness_and_explicit_null_error() {
        let status = RouterProfileSyncStatus {
            profile_id: RuntimeProfileId::parse("synthetic-router").unwrap(),
            generation: 7,
            observation_state: RouterObservationState::Unavailable,
            catalog_state: RouterCatalogState::Uncertain,
            pending_model_ids: vec!["synthetic/model".into()],
            last_error: None,
        };
        let encoded = serde_json::to_value(&status).unwrap();
        assert_eq!(encoded["observation_state"], "unavailable");
        assert_eq!(encoded["catalog_state"], "uncertain");
        assert!(encoded.as_object().unwrap().contains_key("last_error"));
        assert!(encoded["last_error"].is_null());
        assert_eq!(
            serde_json::from_value::<RouterProfileSyncStatus>(encoded).unwrap(),
            status
        );
    }

    #[test]
    fn legacy_snapshot_defaults_router_profiles() {
        let mut encoded = serde_json::to_value(ServingStatusSnapshot::empty()).unwrap();
        encoded.as_object_mut().unwrap().remove("router_profiles");
        assert!(serde_json::from_value::<ServingStatusSnapshot>(encoded)
            .unwrap()
            .router_profiles
            .is_empty());
    }
}
