//! User-directed model serving RPC handlers.

use super::ask_router;
use super::parse_params;
use super::serving_llama_cpp::{serve_llama_cpp_model, unserve_llama_cpp_model};
use super::serving_onnx::{serve_onnx_model, unserve_onnx_model};
use crate::contract::{ServeModelParams, UnserveModelParams, ValidateModelServingConfigParams};
use crate::server::AppState;
use pumas_library::models::{
    ModelServeError, ModelServeErrorCode, RuntimeProfileId, RuntimeProviderId, ServeModelRequest,
    ServeModelResponse, ServedModelStatus, ServingEndpointMode, ServingStatusResponse,
    ServingStatusSnapshot, UnserveModelRequest, UnserveModelResponse,
};
use pumas_library::{ProviderServingAdapterKind, ProviderUnloadBehavior};
use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Deserialize)]
struct ListServingStatusUpdatesSinceParams {
    cursor: Option<String>,
}

pub async fn get_serving_status(state: &AppState, _params: &Value) -> pumas_library::Result<Value> {
    let mut response =
        decorate_serving_status_response(state, state.api.get_serving_status().await?);
    // Read on request only: update events and the gateway's own snapshot
    // reads skip the runtimes' `/slots`. Capacity is extra detail: a status
    // read never fails on it.
    response.request_capacity = state
        .api
        .served_request_capacity(&response.snapshot.served_models)
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "Served request capacity is unreadable");
            Vec::new()
        });
    Ok(serde_json::to_value(response)?)
}

pub async fn list_serving_status_updates_since(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let command: ListServingStatusUpdatesSinceParams =
        parse_params("list_serving_status_updates_since", params)?;
    Ok(serde_json::to_value(
        state
            .api
            .list_serving_status_updates_since(command.cursor.as_deref())
            .await?,
    )?)
}

pub async fn validate_model_serving_config(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let command: ValidateModelServingConfigParams =
        parse_params("validate_model_serving_config", params)?;
    let request = request_with_effective_gateway_alias(state, command.request).await?;
    Ok(serde_json::to_value(
        state.api.validate_model_serving_config(request).await?,
    )?)
}

pub async fn serve_model(state: &AppState, params: &Value) -> pumas_library::Result<Value> {
    let command: ServeModelParams = parse_params("serve_model", params)?;
    let _start = state
        .request_scheduler
        .started_by_owner(
            &command.request.model_id,
            &command.request.config.profile_id,
        )
        .await;
    serve(state, command.request).await
}

/// Start the model, for whomever.
pub(crate) async fn serve(
    state: &AppState,
    request: ServeModelRequest,
) -> pumas_library::Result<Value> {
    // Ordered with an automatic trellis.cpp restart of the same profile; the
    // restart itself serves through `serve_validated` while holding it.
    let _lifecycle = state
        .trellis_runtimes
        .lifecycle(&request.config.profile_id)
        .await;
    serve_validated(state, request).await
}

pub(super) async fn serve_validated(
    state: &AppState,
    request: ServeModelRequest,
) -> pumas_library::Result<Value> {
    let request = request_with_effective_gateway_alias(state, request).await?;
    let validation = state
        .api
        .validate_model_serving_config(request.clone())
        .await?;
    if !validation.valid {
        let error = validation.errors.into_iter().next().unwrap_or_else(|| {
            serving_error(
                ModelServeErrorCode::InvalidRequest,
                "serving request is invalid",
                &request,
            )
        });
        state.api.record_serving_load_error(error.clone()).await?;
        return non_critical_failure_response(state, error).await;
    }

    // An earlier load of it keeps its name until its router tells what became of
    // it, which it may be able to by now. If not, the start is refused below.
    for row in unknown_outcomes(state, &request.model_id, None).await? {
        let here = row.profile_id == request.config.profile_id;
        let mut earlier = request.clone();
        earlier.config.profile_id = row.profile_id;
        let _ = ask_router(state, &earlier, here).await;
    }
    let began = std::time::Instant::now();
    let started = request.clone();
    let result = execute_serving_load(&state.api, request, async |request, operation| match state
        .provider_registry
        .get(request.config.provider)
        .map(|behavior| behavior.serving_adapter_kind)
    {
        Some(ProviderServingAdapterKind::LlamaCppRuntime) => {
            serve_llama_cpp_model(state, request, operation).await
        }
        Some(ProviderServingAdapterKind::TorchRuntime) => {
            super::serving_torch::serve_torch_model(state, request, operation).await
        }
        Some(ProviderServingAdapterKind::BasaltRuntime) => {
            super::serving_basalt::serve_basalt_model(state, request, operation).await
        }
        Some(ProviderServingAdapterKind::OnnxRuntime) => {
            serve_onnx_model(state, request, operation).await
        }
        Some(ProviderServingAdapterKind::TrellisCppRuntime) => {
            super::serving_trellis::serve_trellis_model(state, request, operation).await
        }
        Some(ProviderServingAdapterKind::SdCppRuntime) => {
            // Boxed where it is made: its future would otherwise grow every
            // serve's stack frame.
            super::serving_sd_cpp::boxed_serve_sd_cpp_model(state, request, operation).await
        }
        Some(ProviderServingAdapterKind::StrataRuntime) => {
            // Boxed where it is made: its future would otherwise grow every
            // serve's stack frame.
            super::serving_strata::boxed_serve_strata_model(state, request, operation).await
        }
        Some(ProviderServingAdapterKind::OpenAiCompatible) => {
            // Boxed where it is made: its future would otherwise grow every
            // serve's stack frame.
            super::serving_openai_server::boxed_serve_openai_server_model(state, request, operation)
                .await
        }
        None => {
            let error = serving_error(
                ModelServeErrorCode::UnsupportedProvider,
                "selected serving provider is not registered",
                &request,
            );
            non_critical_failure_response(state, error).await
        }
    })
    .await?;
    let mut response: ServeModelResponse = serde_json::from_value(result)?;
    if response.loaded && response.load_error.is_none() {
        state
            .request_scheduler
            .record_run(started, began.elapsed())
            .await;
    }
    if let Some(snapshot) = &mut response.snapshot {
        decorate_serving_snapshot(state, snapshot);
    }
    Ok(serde_json::to_value(response)?)
}

async fn execute_serving_load<F>(
    api: &pumas_library::PumasApi,
    request: ServeModelRequest,
    provider: F,
) -> pumas_library::Result<Value>
where
    F: AsyncFnOnce(
        ServeModelRequest,
        &pumas_library::serving::ServingLoadOperation,
    ) -> pumas_library::Result<Value>,
{
    let operation = match api.begin_serving_load(&request) {
        Ok(operation) => operation,
        Err(error) => {
            let mut response = ServeModelResponse::non_critical_failure(error);
            response.snapshot = Some(api.get_serving_status().await?.snapshot);
            return Ok(serde_json::to_value(response)?);
        }
    };
    let result = provider(request, &operation).await;
    let result = result?;
    let mut response: ServeModelResponse = serde_json::from_value(result)?;
    if let Some(error) = response.load_error.clone() {
        operation.finish_failure(error);
    }
    drop(operation);
    response.snapshot = Some(api.get_serving_status().await?.snapshot);
    Ok(serde_json::to_value(response)?)
}

#[cfg(test)]
#[path = "serving_operation_tests.rs"]
mod operation_tests;

/// Wait for what runs on the profile, to stop it or unload from it. Nobody waits
/// for llama.cpp: its loads take as long as they need, a stop is how the owner
/// ends one, and it has no restart that could undo the stop.
pub(super) async fn unless_llama_cpp(
    state: &AppState,
    profile_id: &RuntimeProfileId,
) -> pumas_library::Result<Option<tokio::sync::OwnedMutexGuard<()>>> {
    let profiles = state.api.get_runtime_profiles_snapshot().await?.snapshot;
    let llama_cpp = profiles.profiles.iter().any(|profile| {
        profile.profile_id == *profile_id && profile.provider == RuntimeProviderId::LlamaCpp
    });
    Ok(match llama_cpp {
        true => None,
        false => Some(state.trellis_runtimes.lifecycle(profile_id).await),
    })
}

/// The loads of the model of which nobody knows what became.
async fn unknown_outcomes(
    state: &AppState,
    model_id: &str,
    profile_id: Option<&RuntimeProfileId>,
) -> pumas_library::Result<Vec<ServedModelStatus>> {
    let mut served = state.api.get_serving_status().await?.snapshot.served_models;
    served.retain(|row| {
        row.model_id == model_id.trim()
            && profile_id.is_none_or(|id| *id == row.profile_id)
            && crate::request_scheduler::outcome_unknown(row)
    });
    Ok(served)
}

pub async fn unserve_model(state: &AppState, params: &Value) -> pumas_library::Result<Value> {
    let command: UnserveModelParams = parse_params("unserve_model", params)?;
    super::serving_unload::unserve_for_owner(state, command.request).await
}

/// How an unload ended.
pub(crate) struct Unserved {
    /// What the caller is told, an [`UnserveModelResponse`].
    pub(crate) told: Value,
    /// The runtime is at work and refused it for now.
    pub(crate) busy: bool,
}

impl From<Value> for Unserved {
    fn from(told: Value) -> Self {
        Self { told, busy: false }
    }
}

/// Have the runtime unload the model now, for whomever. A load that still runs is
/// ended only with `stops_loads`. A loaded one stays if `still_right` says no, which
/// is asked when nothing else happens on its profile any more.
pub(crate) async fn unserve(
    state: &AppState,
    request: UnserveModelRequest,
    stops_loads: bool,
    still_right: impl AsyncFnOnce() -> bool,
) -> pumas_library::Result<Unserved> {
    let command = UnserveModelParams { request };
    let find = || {
        state.api.find_served_model(
            &command.request.model_id,
            command.request.provider,
            command.request.profile_id.as_ref(),
        )
    };
    // Ordered with an automatic trellis.cpp restart of the profile, so an
    // unserve is not undone by a restart that serves the model again. While a
    // restart runs the model has no served row, so an unserve that names no
    // profile learns the restart's profile from the restart record.
    let mut lifecycle = match &command.request.profile_id {
        Some(profile_id) => unless_llama_cpp(state, profile_id).await?,
        None => None,
    };
    let restarts_before = state
        .trellis_runtimes
        .restarts_of(&command.request.model_id);
    let mut served = find().await?;
    if lifecycle.is_none() {
        let restarts_after = state
            .trellis_runtimes
            .restarts_of(&command.request.model_id);
        let profile_id = served
            .as_ref()
            .map(|served| served.profile_id.clone())
            .or_else(|| restarts_after.restarted_since(&restarts_before).cloned());
        if let Some(profile_id) = profile_id {
            lifecycle = unless_llama_cpp(state, &profile_id).await?;
            served = find().await?;
        }
    }
    let _lifecycle = lifecycle;
    let mut stopped = false;
    let mut unconfirmed = None;
    if served.is_none() && stops_loads {
        // It may still be loading.
        let UnserveModelRequest {
            model_id,
            profile_id,
            ..
        } = &command.request;
        let load = state.api.stop_serving_load(model_id, profile_id.as_ref());
        if load.await? {
            let unknown = unknown_outcomes(state, model_id, profile_id.as_ref());
            stopped = unknown.await?.is_empty();
            unconfirmed = (!stopped).then(|| {
                "Pumas stopped waiting for the load, but the llama.cpp router did not confirm that it ended. The model may still use memory".to_owned()
            });
        }
        // It can have ended well just before.
        served = find().await?;
    }
    let Some(served_status) = served else {
        return Ok(serde_json::to_value(UnserveModelResponse {
            success: true,
            error: unconfirmed,
            unloaded: stopped,
            force_also_stops: Vec::new(),
            snapshot: Some(current_serving_snapshot(state).await?),
        })?
        .into());
    };
    if !still_right().await {
        let told = UnserveModelResponse {
            success: true,
            error: Some("the model is needed after all".into()),
            unloaded: false,
            force_also_stops: Vec::new(),
            snapshot: None,
        };
        return Ok(serde_json::to_value(told)?.into());
    }
    let profile_id = command
        .request
        .profile_id
        .clone()
        .unwrap_or_else(|| served_status.profile_id.clone());
    let model_alias = command
        .request
        .model_alias
        .clone()
        .or_else(|| served_status.model_alias.clone())
        .unwrap_or_else(|| {
            let model_id = &command.request.model_id;
            pumas_library::serving::derive_model_alias(
                model_id.split('/').next_back().unwrap_or(model_id),
            )
        });

    let told = match state
        .provider_registry
        .get(served_status.provider)
        .map(|behavior| behavior.unload_behavior)
    {
        Some(ProviderUnloadBehavior::RouterPreset) => {
            // By hand it also ends a load.
            return unserve_llama_cpp_model(
                state,
                stops_loads,
                command.request,
                profile_id,
                model_alias,
            )
            .await;
        }
        Some(ProviderUnloadBehavior::TorchSlot) => {
            return super::serving_torch::unserve_torch_model(
                state,
                stops_loads,
                command.request,
                profile_id,
                model_alias,
            )
            .await;
        }
        // Basalt and trellis.cpp both run one dedicated process per model;
        // trellis.cpp owns its restart bookkeeping, so it unloads through its
        // own adapter.
        Some(ProviderUnloadBehavior::DedicatedProcess)
            if served_status.provider == RuntimeProviderId::TrellisCpp =>
        {
            super::serving_trellis::unserve_trellis_model(
                state,
                command.request,
                profile_id,
                model_alias,
            )
            .await
        }
        // stable-diffusion.cpp keeps the served process's facts, which its
        // own adapter forgets when it stops the process.
        Some(ProviderUnloadBehavior::DedicatedProcess)
            if served_status.provider == RuntimeProviderId::SdCpp =>
        {
            super::serving_sd_cpp::unserve_sd_cpp_model(
                state,
                command.request,
                profile_id,
                model_alias,
            )
            .await
        }
        Some(ProviderUnloadBehavior::DedicatedProcess) => {
            // Stop only the process launched for this model; a successor
            // started for another model after the lookup keeps running.
            let stopped = state
                .api
                .stop_runtime_profile_serving_model(profile_id, &served_status.model_id)
                .await;
            Ok(serde_json::to_value(UnserveModelResponse {
                success: true,
                error: stopped
                    .as_ref()
                    .err()
                    .map(|_| "The owned runtime profile could not be stopped".into()),
                unloaded: stopped.unwrap_or(false),
                force_also_stops: Vec::new(),
                snapshot: Some(current_serving_snapshot(state).await?),
            })?)
        }
        Some(ProviderUnloadBehavior::SessionManager) => {
            unserve_onnx_model(state, command.request, profile_id, model_alias).await
        }
        None => Ok(serde_json::to_value(UnserveModelResponse {
            success: true,
            error: Some("served model provider is not registered".to_string()),
            unloaded: false,
            force_also_stops: Vec::new(),
            snapshot: Some(current_serving_snapshot(state).await?),
        })?),
    };
    told.map(Unserved::from)
}

pub(crate) async fn request_with_effective_gateway_alias(
    state: &AppState,
    mut request: ServeModelRequest,
) -> pumas_library::Result<ServeModelRequest> {
    if let Some(model_alias) = request.config.model_alias.as_deref() {
        let trimmed = model_alias.trim();
        if trimmed.is_empty() {
            return Ok(request);
        }
        request.config.model_alias = Some(trimmed.to_string());
        return Ok(request);
    }

    let model_id = request.model_id.trim();
    if model_id.is_empty() {
        return Ok(request);
    }

    // The name the model's route keeps for clients, such as the one it had on
    // the local Ollama Pumas no longer runs; else the library id.
    let model_alias = state
        .api
        .model_runtime_route_alias(
            request.config.provider,
            model_id,
            &request.config.profile_id,
        )
        .await?
        .unwrap_or_else(|| model_id.to_string());
    request.config.model_alias = Some(model_alias);
    Ok(request)
}

pub(super) fn effective_gateway_alias_from_config(request: &ServeModelRequest) -> String {
    request
        .config
        .model_alias
        .as_deref()
        .map(str::trim)
        .filter(|model_alias| !model_alias.is_empty())
        .unwrap_or_else(|| request.model_id.trim())
        .to_string()
}

pub(super) async fn non_critical_failure_response(
    state: &AppState,
    error: ModelServeError,
) -> pumas_library::Result<Value> {
    let mut snapshot = state.api.get_serving_status().await?.snapshot;
    decorate_serving_snapshot(state, &mut snapshot);
    let mut response = ServeModelResponse::non_critical_failure(error);
    response.snapshot = Some(snapshot);
    Ok(serde_json::to_value(response)?)
}

pub(super) fn decorate_serving_snapshot(state: &AppState, snapshot: &mut ServingStatusSnapshot) {
    if snapshot.endpoint.endpoint_mode == ServingEndpointMode::PumasGateway {
        snapshot.endpoint.endpoint_url = Some(state.gateway_base_url.clone());
    }
}

pub(super) async fn current_serving_snapshot(
    state: &AppState,
) -> pumas_library::Result<ServingStatusSnapshot> {
    let mut snapshot = state.api.get_serving_status().await?.snapshot;
    decorate_serving_snapshot(state, &mut snapshot);
    Ok(snapshot)
}

fn decorate_serving_status_response(
    state: &AppState,
    mut response: ServingStatusResponse,
) -> ServingStatusResponse {
    decorate_serving_snapshot(state, &mut response.snapshot);
    response
}

pub(super) fn serving_error(
    code: ModelServeErrorCode,
    message: impl Into<String>,
    request: &ServeModelRequest,
) -> ModelServeError {
    ModelServeError::non_critical(code, message)
        .for_model(request.model_id.clone())
        .for_profile(request.config.profile_id.clone())
        .for_provider(request.config.provider)
}
