//! Managed serving of a Tier 1 upstream OpenAI-compatible server (vLLM,
//! SGLang; ADR 0014 section 4).
//!
//! One server process runs per served model, from an installed build's
//! managed Python environment, as the plugin's manifest declares it. The
//! model is ready when the server answers its health path and its OpenAI
//! model list names the model's alias (the library model id). Chat and
//! completions go through the gateway to the server's own endpoints. No code
//! here names a plugin.

use std::time::Duration;

use pumas_library::{
    models::{
        ModelServeErrorCode, RuntimeDeviceSettings, RuntimeLifecycleState, ServeModelRequest,
        ServeModelResponse, ServedModelLoadState, ServedModelStatus,
    },
    providers::openai_server::OpenAiServerLaunch,
    runtime_profiles::{OwnedRuntimeProfileObservation, RuntimeProfileLaunchOverrides},
    serving::ServingLoadOperation,
};
use serde::Deserialize;
use serde_json::Value;

use super::serving::{
    decorate_serving_snapshot, effective_gateway_alias_from_config, non_critical_failure_response,
    serving_error,
};
use crate::{provider_clients::read_bounded, server::AppState};

/// One read of the server's health or model list. A server loading a model
/// still answers its HTTP routes; one that does not is not ready yet.
const PROBE_BUDGET: Duration = Duration::from_secs(5);
/// How often readiness is probed while the owned process runs.
const PROBE_INTERVAL: Duration = Duration::from_millis(500);

/// The OpenAI model list a Tier 1 server answers.
#[derive(Debug, Deserialize)]
struct ModelList {
    data: Vec<ListedModel>,
}

#[derive(Debug, Deserialize)]
struct ListedModel {
    id: String,
    /// The context the server loaded the model with (vLLM, SGLang).
    #[serde(default)]
    max_model_len: Option<u64>,
}

/// What a ready server reports about the served model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ServedFacts {
    pub(super) context_size: Option<u32>,
}

/// The facts of `alias` in a model-list body, when it lists it.
fn listed_facts(body: &[u8], alias: &str) -> Option<ServedFacts> {
    let list: ModelList = serde_json::from_slice(body).ok()?;
    let model = list.data.into_iter().find(|model| model.id == alias)?;
    Some(ServedFacts {
        context_size: model
            .max_model_len
            .and_then(|tokens| u32::try_from(tokens).ok())
            .filter(|tokens| *tokens > 0),
    })
}

fn url(owned: &OwnedRuntimeProfileObservation, path: &str) -> String {
    format!(
        "{}{path}",
        owned.endpoint_url.as_str().trim_end_matches('/')
    )
}

/// Whether the server answers its health path and lists `alias`.
pub(super) async fn probe_ready(
    state: &AppState,
    owned: &OwnedRuntimeProfileObservation,
    launch: &OpenAiServerLaunch,
    alias: &str,
) -> Option<ServedFacts> {
    let health = url(owned, &launch.health_path);
    let answered = state
        .gateway_http_client
        .for_url(&health)
        .get(&health)
        .timeout(PROBE_BUDGET)
        .send()
        .await
        .ok()?;
    if answered.status() != reqwest::StatusCode::OK {
        return None;
    }
    let models = url(owned, &launch.models_path);
    let response = state
        .gateway_http_client
        .for_url(&models)
        .get(&models)
        .timeout(PROBE_BUDGET)
        .send()
        .await
        .ok()?;
    if response.status() != reqwest::StatusCode::OK {
        return None;
    }
    let body = read_bounded(response, 1024 * 1024).await.ok()?;
    listed_facts(&body, alias)
}

/// [`serve_openai_server_model`]'s future, boxed in this function's own
/// frame so that the serve dispatch, which every serve uses, holds only the
/// box.
pub(super) fn boxed_serve_openai_server_model<'a>(
    state: &'a AppState,
    request: ServeModelRequest,
    operation: &'a ServingLoadOperation,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = pumas_library::Result<Value>> + Send + 'a>>
{
    Box::pin(serve_openai_server_model(state, request, operation))
}

async fn serve_openai_server_model(
    state: &AppState,
    request: ServeModelRequest,
    operation: &ServingLoadOperation,
) -> pumas_library::Result<Value> {
    let profile = &request.config.profile_id;
    let refusal = |code, message: String| serving_error(code, message, &request);
    let Some(behavior) = state
        .provider_registry
        .get(request.config.provider)
        .cloned()
    else {
        return non_critical_failure_response(
            state,
            refusal(
                ModelServeErrorCode::UnsupportedProvider,
                "selected serving provider is not registered".into(),
            ),
        )
        .await;
    };
    let name = behavior.display_name.clone();
    let Some(spec) = behavior.openai_server.clone() else {
        return non_critical_failure_response(
            state,
            refusal(
                ModelServeErrorCode::UnsupportedProvider,
                format!("{name} declares no OpenAI-compatible server launch"),
            ),
        )
        .await;
    };
    let Some(manager) = super::get_version_manager(state, &behavior.managed_runtime_app_id).await
    else {
        return non_critical_failure_response(
            state,
            refusal(
                ModelServeErrorCode::MissingRuntime,
                format!("{name} version manager is unavailable"),
            ),
        )
        .await;
    };
    let lease = manager.lifecycle_lease().await;
    let (tag, version_dir) =
        match super::resolve_profile_runtime_version(state, &manager, profile, None).await? {
            Ok(version) => version,
            Err(reason) => {
                let message = match reason {
                    super::ProfileRuntimeVersionRefusal::NoActiveVersion => {
                        format!("Install and activate a {name} version first")
                    }
                    super::ProfileRuntimeVersionRefusal::NotInstalled(message) => message,
                };
                return non_critical_failure_response(
                    state,
                    refusal(ModelServeErrorCode::MissingRuntime, message),
                )
                .await;
            }
        };
    let launch = state
        .api
        .launch_runtime_profile_for_model_with_receipt(
            profile.clone(),
            &tag,
            &version_dir,
            Some(&request.model_id),
            Some(RuntimeProfileLaunchOverrides {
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
            }),
        )
        .await;
    drop(lease);

    let owned = match launch {
        Ok(receipt) if receipt.response.success => receipt.observation,
        Ok(receipt) => {
            let message = receipt
                .response
                .error
                .unwrap_or_else(|| format!("Could not start the {name} profile"));
            return non_critical_failure_response(
                state,
                refusal(ModelServeErrorCode::ProviderLoadFailed, message),
            )
            .await;
        }
        Err(pumas_library::PumasError::DeviceNotAvailable { device }) => {
            return non_critical_failure_response(
                state,
                refusal(ModelServeErrorCode::DeviceUnavailable, device),
            )
            .await;
        }
        Err(pumas_library::PumasError::InvalidParams { message }) => {
            return non_critical_failure_response(
                state,
                refusal(ModelServeErrorCode::ProviderLoadFailed, message),
            )
            .await;
        }
        Err(pumas_library::PumasError::ModelNotFound { model_id }) => {
            return non_critical_failure_response(
                state,
                refusal(
                    ModelServeErrorCode::ModelNotFound,
                    format!("{model_id} is not in the library"),
                ),
            )
            .await;
        }
        Err(error) => return Err(error),
    };
    let Some(owned) = owned else {
        return non_critical_failure_response(
            state,
            refusal(
                ModelServeErrorCode::ProviderLoadFailed,
                format!("{name} launch did not establish process ownership"),
            ),
        )
        .await;
    };

    // Loading, compiling and capturing a model takes as long as its size and
    // the device make it: readiness is waited for while the owned process
    // runs, and ends when it stops.
    let ready = async {
        loop {
            let current = state.api.observe_owned_runtime_profile(profile)?;
            if current.as_ref() != Some(&owned) || owned.state != RuntimeLifecycleState::Running {
                return Ok::<_, pumas_library::PumasError>(None);
            }
            if state
                .api
                .owned_runtime_profile_has_listener(profile, &owned)?
            {
                if let Some(facts) =
                    probe_ready(state, &owned, &spec.launch, &request.model_id).await
                {
                    return Ok(Some(facts));
                }
            }
            tokio::time::sleep(PROBE_INTERVAL).await;
        }
    }
    .await;

    let facts = match ready {
        Ok(Some(facts)) => facts,
        failure => {
            let stopped = state
                .api
                .stop_runtime_profile_if_generation(profile.clone(), owned.generation)
                .await;
            if let Err(error) = stopped {
                tracing::warn!(%error, "Could not finish cleanup after {name} readiness failure");
            }
            failure?;
            return non_critical_failure_response(
                state,
                refusal(
                    ModelServeErrorCode::ProviderLoadFailed,
                    format!(
                        "The owned {name} server stopped before it loaded {}. Check its \
                         runtime log.",
                        request.model_id
                    ),
                ),
            )
            .await;
        }
    };
    let status = ServedModelStatus {
        model_id: request.model_id.clone(),
        model_alias: Some(effective_gateway_alias_from_config(&request)),
        provider: request.config.provider,
        profile_id: profile.clone(),
        load_state: ServedModelLoadState::Loaded,
        device_mode: request.config.device_mode,
        device_id: request.config.device_id.clone(),
        gpu_layers: None,
        tensor_split: None,
        context_size: facts.context_size.or(request.config.context_size),
        keep_loaded: request.config.keep_loaded,
        endpoint_url: Some(owned.endpoint_url.clone()),
        memory_bytes: None,
        loaded_at: None,
        last_error: None,
    };
    let mut snapshot = match state
        .api
        .record_served_model_for_operation_and_owned_profile(operation, status.clone(), &owned)
    {
        Ok(snapshot) => snapshot,
        Err(error) => {
            state
                .api
                .stop_runtime_profile_if_generation(profile.clone(), owned.generation)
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

#[cfg(test)]
#[path = "serving_openai_server_tests.rs"]
mod tests;
