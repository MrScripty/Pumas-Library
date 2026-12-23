//! The serve flow shared by every runtime that serves one model per owned
//! server process behind its own HTTP API (Strata, Basalt and the Tier 1
//! OpenAI-compatible servers, vLLM and SGLang).
//!
//! Each runtime supplies only what is its own: how it is prepared, how its
//! server says a model is ready, and its messages. Launching the profile for
//! the model, the refusals a launch maps to, waiting for readiness while the
//! owned process runs, stopping a process that never became ready, and
//! recording the served model are done here, once.

use std::time::Duration;

use pumas_library::{
    models::{
        ModelServeErrorCode, RuntimeDeviceSettings, RuntimeLifecycleState, RuntimeProfileId,
        RuntimeProviderId, ServeModelRequest, ServeModelResponse, ServedModelLoadState,
        ServedModelStatus,
    },
    runtime_profiles::{
        OwnedRuntimeProfileLaunchReceipt, OwnedRuntimeProfileObservation,
        RuntimeProfileLaunchOverrides,
    },
    serving::ServingLoadOperation,
};
use serde_json::Value;

use super::serving::{
    decorate_serving_snapshot, effective_gateway_alias_from_config, non_critical_failure_response,
    serving_error,
};
use crate::server::AppState;

/// The device and context a serve request asks its profile's launch for.
pub(super) fn launch_overrides(request: &ServeModelRequest) -> RuntimeProfileLaunchOverrides {
    RuntimeProfileLaunchOverrides {
        device: Some(RuntimeDeviceSettings {
            mode: request.config.device_mode,
            device_id: request.config.device_id.clone(),
            gpu_layers: None,
            tensor_split: None,
            cpu_moe_layers: None,
            fit_target_mib: None,
            fit_min_context: None,
            ubatch_size: None,
        }),
        context_size: request.config.context_size,
    }
}

/// Why `name` has no version to serve with.
pub(super) fn missing_runtime_message(
    name: &str,
    reason: super::ProfileRuntimeVersionRefusal,
) -> String {
    match reason {
        super::ProfileRuntimeVersionRefusal::NoActiveVersion => {
            format!("Install and activate a {name} version first")
        }
        super::ProfileRuntimeVersionRefusal::NotInstalled(message) => message,
    }
}

/// The owned process a profile launch for a serve started, or the refusal
/// response to return (`Ok(Err(response))`): a launch that did not succeed,
/// a device that is not available, invalid parameters, or a launch that
/// established no process ownership.
pub(super) async fn owned_from_launch(
    state: &AppState,
    request: &ServeModelRequest,
    name: &str,
    launch: pumas_library::Result<OwnedRuntimeProfileLaunchReceipt>,
) -> pumas_library::Result<std::result::Result<OwnedRuntimeProfileObservation, Value>> {
    let refuse = |code, message: String| {
        non_critical_failure_response(state, serving_error(code, message, request))
    };
    let owned = match launch {
        Ok(receipt) if receipt.response.success => receipt.observation,
        Ok(receipt) => {
            let message = receipt
                .response
                .error
                .unwrap_or_else(|| format!("Could not start the {name} profile"));
            return Ok(Err(refuse(
                ModelServeErrorCode::ProviderLoadFailed,
                message,
            )
            .await?));
        }
        Err(pumas_library::PumasError::DeviceNotAvailable { device }) => {
            return Ok(Err(
                refuse(ModelServeErrorCode::DeviceUnavailable, device).await?
            ));
        }
        Err(pumas_library::PumasError::InvalidParams { message }) => {
            return Ok(Err(refuse(
                ModelServeErrorCode::ProviderLoadFailed,
                message,
            )
            .await?));
        }
        Err(error) => return Err(error),
    };
    match owned {
        Some(owned) => Ok(Ok(owned)),
        None => Ok(Err(refuse(
            ModelServeErrorCode::ProviderLoadFailed,
            format!("{name} launch did not establish process ownership"),
        )
        .await?)),
    }
}

/// Wait, while the owned process `owned` runs, for `probe` to report the
/// model ready; it is asked once the process listens, every `interval`.
/// `Ok(None)`: the process stopped, or another replaced it, first.
pub(super) async fn wait_until_ready<T, F, Fut>(
    state: &AppState,
    profile: &RuntimeProfileId,
    owned: &OwnedRuntimeProfileObservation,
    interval: Duration,
    mut probe: F,
) -> pumas_library::Result<Option<T>>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = pumas_library::Result<Option<T>>>,
{
    loop {
        let current = state.api.observe_owned_runtime_profile(profile)?;
        if current.as_ref() != Some(owned) || owned.state != RuntimeLifecycleState::Running {
            return Ok(None);
        }
        if state
            .api
            .owned_runtime_profile_has_listener(profile, owned)?
        {
            if let Some(ready) = probe().await? {
                return Ok(Some(ready));
            }
        }
        tokio::time::sleep(interval).await;
    }
}

/// Stop the process a serve launched and that never became ready; only that
/// generation, so a process a later serve started keeps running.
pub(super) async fn stop_unready(
    state: &AppState,
    profile: &RuntimeProfileId,
    owned: &OwnedRuntimeProfileObservation,
    name: &str,
) {
    let stopped = state
        .api
        .stop_runtime_profile_if_generation(profile.clone(), owned.generation)
        .await;
    if let Err(error) = stopped {
        tracing::warn!(%error, "Could not finish cleanup after {name} readiness failure");
    }
}

/// The status of `request`'s model, loaded by `provider` in `owned`.
pub(super) fn loaded_status(
    request: &ServeModelRequest,
    provider: RuntimeProviderId,
    owned: &OwnedRuntimeProfileObservation,
    context_size: Option<u32>,
) -> ServedModelStatus {
    ServedModelStatus {
        model_id: request.model_id.clone(),
        model_alias: Some(effective_gateway_alias_from_config(request)),
        provider,
        profile_id: request.config.profile_id.clone(),
        load_state: ServedModelLoadState::Loaded,
        device_mode: request.config.device_mode,
        device_id: request.config.device_id.clone(),
        gpu_layers: None,
        tensor_split: None,
        context_size,
        keep_loaded: request.config.keep_loaded,
        endpoint_url: Some(owned.endpoint_url.clone()),
        memory_bytes: None,
        loaded_at: None,
        last_error: None,
        tool_calls: None,
        reasoning: None,
    }
}

/// Record `status` as served by `owned` for `operation`, and answer the
/// serve. A record that fails stops the process, so nothing serves a model
/// Pumas does not list.
pub(super) async fn publish_loaded(
    state: &AppState,
    operation: &ServingLoadOperation,
    status: ServedModelStatus,
    owned: &OwnedRuntimeProfileObservation,
) -> pumas_library::Result<Value> {
    let mut snapshot = match state
        .api
        .record_served_model_for_operation_and_owned_profile(operation, status.clone(), owned)
    {
        Ok(snapshot) => snapshot,
        Err(error) => {
            state
                .api
                .stop_runtime_profile_if_generation(status.profile_id.clone(), owned.generation)
                .await?;
            return Err(error);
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
