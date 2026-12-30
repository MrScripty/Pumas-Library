//! The request scheduler (ADR 0021): what `GET /scheduler/status` answers, and
//! the desktop's JSON-RPC methods.
//!
//! Every JSON-RPC answer has `success`, the `reason` of a refused change, and
//! the state after it. Nothing here holds a prompt or an answer.

use crate::contract::model_operations::ErrorCode;
use pumas_library::access::Principal;
use pumas_library::models::{RuntimeDeviceMode, RuntimeProviderId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Why a loaded model is not unloaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub(crate) enum Protection {
    /// The owner said it stays.
    Pinned,
    /// The scheduler did not load it, and the owner does not let it unload
    /// such models.
    StartedByOwner,
    InUse,
    Leased,
}

/// `GET /scheduler/status`, as its caller may see it.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct SchedulerStatus {
    pub(crate) enabled: bool,
    #[serde(flatten)]
    pub(crate) queue: SchedulerQueue,
}

/// The queue.
#[derive(Debug, Clone, Default, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct SchedulerQueue {
    /// In the order they arrived.
    pub(crate) waiting: Vec<WaitingRequest>,
    /// The model the scheduler loads now.
    pub(crate) loading: Option<LoadingModel>,
    /// The model the scheduler unloads now.
    pub(crate) unloading: Option<UnloadingModel>,
    pub(crate) loaded: Vec<LoadedModel>,
    /// The apps that asked to keep a model loaded.
    pub(crate) leases: Vec<ModelLease>,
    /// The last loads and unloads of the scheduler, latest first.
    pub(crate) changes: Vec<ModelChange>,
    /// The cloud providers with requests that run, or that asked to be left
    /// alone. Only the owner sees them.
    pub(crate) providers: Vec<ProviderQueue>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ProviderQueue {
    pub(crate) provider_id: String,
    /// Requests that run there now, shared ones too.
    pub(crate) running: u32,
    /// How many may, when the owner set a limit.
    pub(crate) limit: Option<u32>,
    /// How much longer it asked to be left alone.
    pub(crate) closed_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct WaitingRequest {
    /// Names it for `DELETE /scheduler/requests/{id}`.
    pub(crate) id: u64,
    /// `owner` or `endpoint_key:<key id>`.
    pub(crate) caller: Principal,
    /// What its app calls itself (`X-Pumas-App`).
    pub(crate) app: Option<String>,
    /// `X-Pumas-Group`.
    pub(crate) group: Option<String>,
    pub(crate) model_id: String,
    /// For a cloud model: its provider.
    pub(crate) profile_id: String,
    pub(crate) waited_ms: u64,
    /// How much longer it may wait.
    pub(crate) left_ms: u64,
    pub(crate) priority: RequestPriority,
    /// What it waits for, in words.
    pub(crate) reason: String,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct LoadingModel {
    pub(crate) model_id: String,
    pub(crate) profile_id: String,
    /// How long it has been loading.
    pub(crate) elapsed_ms: u64,
    /// How long it took the last time.
    pub(crate) usual_ms: Option<u64>,
    /// The owner can end it with `unserve_model`.
    pub(crate) can_be_stopped: bool,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct UnloadingModel {
    pub(crate) model_id: String,
    pub(crate) profile_id: String,
    pub(crate) elapsed_ms: u64,
    /// Why, in words.
    pub(crate) reason: String,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct LoadedModel {
    pub(crate) model_id: String,
    pub(crate) profile_id: String,
    /// The scheduler loaded it, not the owner.
    pub(crate) by_scheduler: bool,
    /// Requests that run on it now.
    pub(crate) requests: u32,
    /// How long no request used it.
    pub(crate) idle_ms: u64,
    /// Why it is not unloaded when its memory is needed.
    pub(crate) kept: Option<Protection>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub(crate) enum RequestPriority {
    Interactive,
    Normal,
    Background,
}

/// An app's wish to keep a model loaded, until its time is over.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ModelLease {
    /// Names it for `/scheduler/leases/{id}`.
    pub(crate) id: u64,
    pub(crate) caller: Principal,
    pub(crate) app: Option<String>,
    pub(crate) model_id: String,
    pub(crate) profile_id: String,
    pub(crate) left_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub(crate) enum ModelChangeKind {
    Loaded,
    LoadFailed,
    Unloaded,
    UnloadFailed,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ModelChange {
    /// RFC 3339.
    pub(crate) at: String,
    pub(crate) change: ModelChangeKind,
    pub(crate) model_id: String,
    pub(crate) profile_id: String,
    /// Why, in words.
    pub(crate) reason: String,
}

/// What `POST /scheduler/preview` and `POST /scheduler/leases` name.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NamedModel {
    pub(crate) model: String,
    #[serde(default)]
    pub(crate) profile: Option<String>,
    /// For a lease: how long. Absent: as long as the owner allows.
    #[serde(default)]
    pub(crate) seconds: Option<u32>,
    /// For the cost of a cloud model: the longest prompt and answer, in tokens.
    /// Absent: as long as the model allows.
    #[serde(default)]
    pub(crate) input_tokens: Option<u64>,
    #[serde(default)]
    pub(crate) max_tokens: Option<u64>,
}

/// `POST /scheduler/preview`: what a request would take now. Nothing is held
/// for it.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct SchedulePreview {
    pub(crate) model_id: String,
    pub(crate) profile_id: String,
    pub(crate) loaded: bool,
    /// The models that would be unloaded for it. `null` is one that this
    /// caller may not know of.
    pub(crate) unloads: Vec<Option<String>>,
    /// The models in use or leased that it would have to wait for.
    pub(crate) waits_for: Vec<Option<String>>,
    /// How long loading it took the last time.
    pub(crate) usual_load_ms: Option<u64>,
    /// Requests that wait already: of a key its own, for the owner all.
    pub(crate) waiting: u32,
    /// For a cloud model.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cloud: Option<CloudPreview>,
    /// Why it would be refused.
    pub(crate) refusal: Option<PreviewRefusal>,
}

/// What a request would take of its cloud provider and of the owner's money.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct CloudPreview {
    /// The most it can cost, as an amount in `currency`.
    pub(crate) most_cost: Option<String>,
    pub(crate) currency: String,
    /// Why that has no bound.
    pub(crate) cost_unknown: Option<String>,
    /// How much longer the provider asked to be left alone.
    pub(crate) closed_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct PreviewRefusal {
    pub(crate) code: ErrorCode,
    pub(crate) message: String,
}

/// The answer of each request scheduler method.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RequestSchedulerOutcome {
    pub(crate) success: bool,
    /// Why the change was refused; nothing changed then.
    pub(crate) reason: Option<String>,
    pub(crate) scheduler: RequestSchedulerState,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RequestSchedulerState {
    /// Whether the owner turned it on.
    pub(crate) enabled: bool,
    /// Why requests are not scheduled although it is on, or why it cannot be
    /// turned on.
    pub(crate) problem: Option<String>,
    pub(crate) settings: RequestSchedulerSettings,
    /// The most requests that may be allowed to wait.
    pub(crate) most_places: u32,
    /// The endpoint keys that may have models loaded, by id.
    pub(crate) keys_that_load: Vec<String>,
    /// The endpoint keys whose requests may be interactive, by id.
    pub(crate) interactive_keys: Vec<String>,
    /// The models that are never unloaded, by library id.
    pub(crate) pinned_models: Vec<String>,
    pub(crate) queue: SchedulerQueue,
    /// The settings each model was last started with, latest first.
    pub(crate) model_runs: Vec<ModelRun>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct RequestSchedulerSettings {
    /// The longest a request may wait, loading included.
    pub(crate) max_wait_seconds: u32,
    /// How many requests may wait at once.
    pub(crate) places: u32,
    /// GPU memory that is left to other programs.
    pub(crate) keep_free_gpu_bytes: u64,
    /// System memory that is left to other programs.
    pub(crate) keep_free_system_bytes: u64,
    /// The scheduler may unload every model, not only those it loaded.
    pub(crate) unload_all: bool,
    /// Unload a model the scheduler loaded that no request used for so long.
    /// Absent: it stays until its memory is needed.
    #[serde(default)]
    pub(crate) unload_idle_seconds: Option<u32>,
    /// How long an app can keep a model loaded without asking again.
    pub(crate) longest_lease_seconds: u32,
    /// How many requests may go ahead of one that needs a loaded model to go.
    pub(crate) may_go_ahead: u32,
    /// How many requests may run at once at a cloud provider, by its id. One
    /// that is not named has no limit.
    #[serde(default)]
    pub(crate) provider_limits: BTreeMap<String, u32>,
}

/// The settings a model was started with successfully.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ModelRun {
    pub(crate) model_id: String,
    pub(crate) profile_id: String,
    pub(crate) provider: RuntimeProviderId,
    /// The name clients use for it.
    pub(crate) model_alias: Option<String>,
    pub(crate) device_mode: RuntimeDeviceMode,
    pub(crate) context_size: Option<u32>,
    /// RFC 3339.
    pub(crate) started_at: String,
    /// How long it took to load.
    pub(crate) load_ms: u64,
}

/// `set_request_scheduler`: each field present replaces that setting.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct SetRequestSchedulerParams {
    #[serde(default)]
    pub(crate) enabled: Option<bool>,
    #[serde(default)]
    pub(crate) settings: Option<RequestSchedulerSettings>,
}

/// `set_key_may_load`: whether requests with an endpoint key may have a model
/// loaded.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct SetKeyMayLoadParams {
    pub(crate) key_id: String,
    pub(crate) may_load: bool,
}

/// `set_key_may_be_interactive`: whether requests with an endpoint key may go
/// ahead of normal ones.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct SetKeyMayBeInteractiveParams {
    pub(crate) key_id: String,
    pub(crate) may_be_interactive: bool,
}

/// `cancel_waiting_request`.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct CancelWaitingRequestParams {
    pub(crate) id: u64,
}

/// `forget_model_run`.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct ForgetModelRunParams {
    pub(crate) model_id: String,
    pub(crate) profile_id: String,
}

/// `set_model_pinned`: whether a model is never unloaded.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct SetModelPinnedParams {
    pub(crate) model_id: String,
    pub(crate) pinned: bool,
}

/// `end_model_lease`.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct EndModelLeaseParams {
    pub(crate) id: u64,
}
