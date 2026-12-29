//! The request scheduler (ADR 0021): what `GET /scheduler/status` answers, and
//! the desktop's JSON-RPC methods.
//!
//! Every JSON-RPC answer has `success`, the `reason` of a refused change, and
//! the state after it. Nothing here holds a prompt or an answer.

use pumas_library::access::Principal;
use pumas_library::models::{RuntimeDeviceMode, RuntimeProviderId};
use serde::{Deserialize, Serialize};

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
    /// The models requests run on now.
    pub(crate) running: Vec<RunningModel>,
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
    pub(crate) profile_id: String,
    pub(crate) waited_ms: u64,
    /// How much longer it may wait.
    pub(crate) left_ms: u64,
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
pub(crate) struct RunningModel {
    pub(crate) model_id: String,
    pub(crate) profile_id: String,
    pub(crate) requests: u32,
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
