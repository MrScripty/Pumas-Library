//! trellis.cpp serving adapter (ADR 0010): one managed `trellis-server`
//! process per image-to-3D model.
//!
//! Serving resolves the model's directory from its library id at launch,
//! checks the host can run the installed build (operating system, NVIDIA
//! driver), launches the profile's process with `--models <dir>`, and publishes
//! the model as served only when the process is owned and listening, has
//! printed its ready line, answers `/health`, and the weight files trellis.cpp
//! loads are present. `/health` alone answers `ok` even without weights.
use super::serving::{
    current_serving_snapshot, decorate_serving_snapshot, effective_gateway_alias_from_config,
    non_critical_failure_response, serving_error,
};
use crate::server::AppState;
use pumas_library::models::{
    ModelServeErrorCode, ModelServingConfig, RuntimeLifecycleState, RuntimeProfileId,
    RuntimeProviderId, RuntimeProviderMode, ServeModelRequest, ServeModelResponse,
    ServedModelLoadState, ServedModelStatus, UnserveModelRequest, UnserveModelResponse,
};
use pumas_library::runtime_profiles::OwnedRuntimeProfileObservation;
use pumas_library::trellis_cpp_distribution as trellis;
use serde_json::Value;
use std::path::Path;
use std::time::Duration;

/// What `trellis-server` prints to its log once it accepts connections.
pub(crate) const READY_LINE: &str = "listening on http://";
/// How long a launched server may take to listen. It loads weights per
/// request, so listening is quick; the budget covers process start and the
/// GPU backend's initialization.
const READINESS_BUDGET: Duration = Duration::from_secs(60);
/// How long one `/health` request may take.
pub(crate) const HEALTH_TIMEOUT: Duration = Duration::from_secs(2);

pub(super) async fn serve_trellis_model(
    state: &AppState,
    request: ServeModelRequest,
    operation: &pumas_library::serving::ServingLoadOperation,
) -> pumas_library::Result<Value> {
    let refuse = |code, message: String| serving_error(code, message, &request);
    if let Some(reason) = trellis::host_unavailable_reason() {
        let error = refuse(ModelServeErrorCode::UnsupportedProvider, reason);
        return non_critical_failure_response(state, error).await;
    }
    let profile = state
        .api
        .get_runtime_profiles_snapshot()
        .await?
        .snapshot
        .profiles
        .into_iter()
        .find(|profile| profile.profile_id == request.config.profile_id);
    if profile.map(|profile| profile.provider_mode) != Some(RuntimeProviderMode::TrellisServe) {
        let error = refuse(
            ModelServeErrorCode::ProfileNotFound,
            "the selected profile is not a trellis.cpp (trellis_serve) profile".into(),
        );
        return non_critical_failure_response(state, error).await;
    }
    let record = state.api.get_model(&request.model_id).await?;
    let task = record
        .as_ref()
        .and_then(|record| super::model_operations::semantic_task_evidence(&record.metadata));
    if !task.is_some_and(super::model_operations::image_to_3d_task) {
        let error = refuse(
            ModelServeErrorCode::ModelNotExecutable,
            format!(
                "trellis.cpp serves image-to-3D models; this model's recorded task is {}",
                task.unwrap_or("unknown")
            ),
        );
        return non_critical_failure_response(state, error).await;
    }
    let endpoint = match state
        .api
        .resolve_model_runtime_profile_endpoint(
            RuntimeProviderId::TrellisCpp,
            &request.model_id,
            Some(request.config.profile_id.clone()),
        )
        .await
    {
        Ok(endpoint) => endpoint,
        Err(_) => {
            let error = refuse(
                ModelServeErrorCode::EndpointUnavailable,
                "the trellis.cpp profile has no serving endpoint".into(),
            );
            return non_critical_failure_response(state, error).await;
        }
    };
    let Some(version_manager) = super::get_version_manager(state, "trellis-cpp").await else {
        let error = refuse(
            ModelServeErrorCode::MissingRuntime,
            "trellis.cpp runtime versions are not available in this build".into(),
        );
        return non_critical_failure_response(state, error).await;
    };
    // Held until the launched process records its PID, so the version cannot
    // be removed in between.
    let lease = version_manager.lifecycle_lease().await;
    let (tag, version_dir) = match super::resolve_profile_runtime_version(
        state,
        &version_manager,
        &request.config.profile_id,
        None,
    )
    .await?
    {
        Ok(version) => version,
        Err(super::ProfileRuntimeVersionRefusal::NoActiveVersion) => {
            let error = refuse(
                ModelServeErrorCode::MissingRuntime,
                "No trellis.cpp runtime version is active; install one and select it, or set \
                 the profile's runtime version"
                    .into(),
            );
            return non_critical_failure_response(state, error).await;
        }
        Err(super::ProfileRuntimeVersionRefusal::NotInstalled(reason)) => {
            let error = refuse(ModelServeErrorCode::MissingRuntime, reason);
            return non_critical_failure_response(state, error).await;
        }
    };
    if let Some(reason) = host_driver_refusal(&version_dir).await {
        let error = refuse(ModelServeErrorCode::DeviceUnavailable, reason);
        return non_critical_failure_response(state, error).await;
    }
    let launched = state
        .api
        .launch_runtime_profile_for_model_with_receipt(
            request.config.profile_id.clone(),
            &tag,
            &version_dir,
            Some(&request.model_id),
            None,
        )
        .await;
    drop(lease);
    let owned = match launched {
        Ok(receipt) if receipt.response.success => receipt.observation,
        Ok(receipt) => {
            let message = receipt
                .response
                .error
                .unwrap_or_else(|| "trellis.cpp did not start for the selected model".into());
            let error = refuse(ModelServeErrorCode::ProviderLoadFailed, message);
            return non_critical_failure_response(state, error).await;
        }
        Err(error) => {
            let error = refuse(
                ModelServeErrorCode::ProviderLoadFailed,
                format!(
                    "trellis.cpp could not be launched for the selected model: {}",
                    crate::public_text::public_reason_within(&error.to_string(), 512)
                ),
            );
            return non_critical_failure_response(state, error).await;
        }
    };
    let owned =
        match await_readiness(state, &request.config.profile_id, owned.as_ref(), &endpoint).await {
            Ok(owned) => owned,
            Err(message) => {
                // A process that never became ready is not left running.
                let _ = state
                    .api
                    .stop_runtime_profile(request.config.profile_id.clone())
                    .await;
                let error = refuse(ModelServeErrorCode::ProviderLoadFailed, message);
                return non_critical_failure_response(state, error).await;
            }
        };
    let status = ServedModelStatus {
        model_id: request.model_id.clone(),
        model_alias: Some(effective_gateway_alias_from_config(&request)),
        provider: RuntimeProviderId::TrellisCpp,
        profile_id: request.config.profile_id.clone(),
        load_state: ServedModelLoadState::Loaded,
        device_mode: request.config.device_mode,
        device_id: request.config.device_id.clone(),
        gpu_layers: None,
        tensor_split: None,
        context_size: None,
        keep_loaded: request.config.keep_loaded,
        endpoint_url: Some(endpoint),
        memory_bytes: None,
        loaded_at: None,
        last_error: None,
        tool_calls: None,
        reasoning: None,
    };
    let mut snapshot = match state
        .api
        .record_served_model_for_operation_and_owned_profile(operation, status.clone(), owned)
    {
        Ok(snapshot) => snapshot,
        Err(_) => {
            let error = refuse(
                ModelServeErrorCode::ProviderLoadFailed,
                "trellis.cpp exited or changed before serving publication".into(),
            );
            return non_critical_failure_response(state, error).await;
        }
    };
    decorate_serving_snapshot(state, &mut snapshot);
    Ok(serde_json::to_value(ServeModelResponse {
        success: true,
        error: None,
        loaded: true,
        loaded_models_unchanged: false,
        status: Some(status),
        load_error: None,
        snapshot: Some(snapshot),
    })?)
}

/// Why the host's NVIDIA driver cannot run the installed build, if it cannot.
async fn host_driver_refusal(version_dir: &Path) -> Option<String> {
    let version_dir = version_dir.to_path_buf();
    tokio::task::spawn_blocking(move || {
        use pumas_library::platform::nvidia_driver;
        let required = trellis::installed_cuda_major(&version_dir)?;
        let driver = match nvidia_driver::probe() {
            nvidia_driver::NvidiaDriverStatus::Missing => None,
            nvidia_driver::NvidiaDriverStatus::Supports(version) => Some(version),
            // The driver loaded but did not say; the runtime reports its own
            // failure if it cannot initialize.
            nvidia_driver::NvidiaDriverStatus::Unreported => return None,
        };
        trellis::driver_refusal(
            "trellis.cpp",
            Some(required),
            driver,
            nvidia_driver::NVIDIA_DRIVER_DOWNLOAD_URL,
        )
    })
    .await
    .ok()
    .flatten()
}

async fn await_readiness<'a>(
    state: &AppState,
    profile_id: &RuntimeProfileId,
    owned: Option<&'a OwnedRuntimeProfileObservation>,
    endpoint: &pumas_library::models::RuntimeEndpointUrl,
) -> Result<&'a OwnedRuntimeProfileObservation, String> {
    let owned = owned.ok_or("trellis.cpp launch has no owned process")?;
    if owned.state != RuntimeLifecycleState::Running || owned.pid.is_none() {
        return Err("the trellis.cpp process is not running".into());
    }
    if &owned.endpoint_url != endpoint {
        return Err("the trellis.cpp endpoint changed during launch".into());
    }
    let models_dir = owned
        .model_path
        .clone()
        .ok_or("the trellis.cpp launch recorded no model directory")?;
    let log = log_path(state, profile_id).await;
    let deadline = tokio::time::Instant::now() + READINESS_BUDGET;
    loop {
        let current = state
            .api
            .observe_owned_runtime_profile(profile_id)
            .map_err(|_| "trellis.cpp process ownership could not be observed".to_string())?;
        if current.as_ref() != Some(owned) {
            let tail = match &log {
                Some(log) => log_tail(log).await,
                None => String::new(),
            };
            return Err(format!(
                "trellis.cpp exited during startup{}",
                if tail.is_empty() {
                    String::new()
                } else {
                    format!("; its log ends: {tail}")
                }
            ));
        }
        let listening = state
            .api
            .owned_runtime_profile_has_listener(profile_id, owned)
            .unwrap_or(false);
        let announced = match &log {
            Some(log) => tokio::fs::read(log)
                .await
                .map(|bytes| {
                    bytes
                        .windows(READY_LINE.len())
                        .any(|window| window == READY_LINE.as_bytes())
                })
                .unwrap_or(false),
            None => true,
        };
        if listening && announced && health_ok(state, owned.endpoint_url.as_str()).await {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("trellis.cpp did not start listening in time".into());
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let missing = {
        let dir = models_dir.clone();
        tokio::task::spawn_blocking(move || trellis::missing_model_files(&dir))
            .await
            .map_err(|_| "the model files could not be checked".to_string())?
    };
    if !missing.is_empty() {
        return Err(format!(
            "the model directory lacks files trellis.cpp loads: {}",
            missing.join(", ")
        ));
    }
    Ok(owned)
}

/// The log the profile's process writes its output to.
pub(crate) async fn log_path(
    state: &AppState,
    profile_id: &RuntimeProfileId,
) -> Option<std::path::PathBuf> {
    state
        .api
        .get_runtime_profiles_snapshot()
        .await
        .ok()?
        .snapshot
        .statuses
        .into_iter()
        .find(|status| &status.profile_id == profile_id)?
        .log_path
        .map(Into::into)
}

/// The last line of a startup log, bounded, for a refusal reason.
pub(crate) async fn log_tail(log: &Path) -> String {
    let bytes = tokio::fs::read(log).await.unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(4096)..]).into_owned();
    let last = text.lines().rev().find(|line| !line.trim().is_empty());
    crate::public_text::public_reason_within(last.unwrap_or_default().trim(), 512)
}

/// `GET /health` answers `ok`.
pub(crate) async fn health_ok(state: &AppState, endpoint: &str) -> bool {
    health_answer(state, endpoint).await == Some(true)
}

/// `None`: `/health` did not answer within [`HEALTH_TIMEOUT`]. `Some(ok)`: it
/// answered, `ok` when the answer is `ok`.
pub(crate) async fn health_answer(state: &AppState, endpoint: &str) -> Option<bool> {
    let url = format!("{}/health", endpoint.trim_end_matches('/'));
    let response = match state
        .trellis_runtimes
        .client(endpoint)
        .get(url)
        .timeout(HEALTH_TIMEOUT)
        .send()
        .await
    {
        Ok(response) => response,
        // Nothing listens there: an answer, not a busy server.
        Err(error) if error.is_connect() && !error.is_timeout() => return Some(false),
        Err(_) => return None,
    };
    if !response.status().is_success() {
        return Some(false);
    }
    let body = response.bytes().await.ok()?;
    Some(body.as_ref().trim_ascii() == b"ok")
}

pub(super) async fn unserve_trellis_model(
    state: &AppState,
    _request: UnserveModelRequest,
    profile_id: RuntimeProfileId,
    _model_alias: String,
) -> pumas_library::Result<Value> {
    let stopped = state.api.stop_runtime_profile(profile_id).await;
    Ok(serde_json::to_value(UnserveModelResponse {
        success: true,
        error: stopped
            .is_err()
            .then(|| "trellis.cpp runtime profile could not be stopped".to_string()),
        unloaded: stopped.is_ok(),
        force_also_stops: Vec::new(),
        snapshot: Some(current_serving_snapshot(state).await?),
    })?)
}

/// What a restart did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Restart {
    /// The process was stopped and the model served again.
    Restarted,
    /// The process the generation ran on was already stopped or replaced
    /// (a user's stop, serve or launch, or the process exiting), so nothing
    /// was stopped or served.
    Superseded,
}

/// Stop a served model's process and serve it again with the same settings.
/// The served row disappears while the process restarts.
///
/// The restart applies only to `generation`, the process the generation ran
/// on, and holds the profile's lifecycle for its stop and serve: a user's
/// stop that arrives meanwhile waits and then stops the new process, and a
/// stop or serve that came first leaves nothing for the restart to do.
pub(crate) async fn restart(
    state: &AppState,
    served: &ServedModelStatus,
    generation: u64,
) -> Result<Restart, String> {
    let _lifecycle = state.trellis_runtimes.lifecycle(&served.profile_id).await;
    let current = state
        .api
        .observe_owned_runtime_profile(&served.profile_id)
        .map_err(|error| format!("the trellis.cpp process could not be observed: {error}"))?;
    if !current.is_some_and(|owned| {
        owned.generation == generation && owned.state == RuntimeLifecycleState::Running
    }) {
        return Ok(Restart::Superseded);
    }
    let _restarting = state
        .trellis_runtimes
        .mark_restarting(&served.model_id, &served.profile_id);
    state
        .api
        .stop_runtime_profile_if_generation(served.profile_id.clone(), generation)
        .await
        .map_err(|error| format!("the trellis.cpp process could not be stopped: {error}"))?;
    let request = ServeModelRequest {
        model_id: served.model_id.clone(),
        config: ModelServingConfig {
            provider: RuntimeProviderId::TrellisCpp,
            profile_id: served.profile_id.clone(),
            device_mode: served.device_mode,
            device_id: served.device_id.clone(),
            gpu_layers: None,
            tensor_split: None,
            cpu_moe_layers: None,
            context_size: None,
            parallel_requests: None,
            keep_loaded: served.keep_loaded,
            model_alias: served.model_alias.clone(),
        },
    };
    let response: ServeModelResponse = serde_json::from_value(
        super::serving::serve_validated(state, request)
            .await
            .map_err(|error| format!("trellis.cpp could not be served again: {error}"))?,
    )
    .map_err(|error| format!("trellis.cpp serve response is invalid: {error}"))?;
    if response.loaded {
        Ok(Restart::Restarted)
    } else {
        Err(response
            .load_error
            .map(|error| error.message)
            .or(response.error)
            .unwrap_or_else(|| "trellis.cpp did not load again".into()))
    }
}
