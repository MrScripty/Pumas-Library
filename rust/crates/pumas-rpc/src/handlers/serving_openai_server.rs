//! Managed serving of a Tier 1 upstream OpenAI-compatible server (vLLM,
//! SGLang; ADR 0014 section 4).
//!
//! One server process runs per served model, from an installed build's
//! managed Python environment, as the plugin's manifest declares it. The
//! model is ready when the server answers its health path and its OpenAI
//! model list names the model's alias (the library model id). Chat and
//! completions go through the gateway to the server's own endpoints. The
//! served-model record carries the tool-call and reasoning parsers the
//! launch chose for the model, or why it runs none. No code here names a
//! plugin.

use std::time::Duration;

use pumas_library::{
    models::{ModelServeErrorCode, ServeModelRequest},
    providers::openai_server::OpenAiServerLaunch,
    runtime_profiles::OwnedRuntimeProfileObservation,
    serving::ServingLoadOperation,
};
use serde::Deserialize;
use serde_json::Value;

use super::serving::{non_critical_failure_response, serving_error};
use super::serving_owned_server as owned_server;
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
                return non_critical_failure_response(
                    state,
                    refusal(
                        ModelServeErrorCode::MissingRuntime,
                        owned_server::missing_runtime_message(&name, reason),
                    ),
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
            Some(owned_server::launch_overrides(&request)),
        )
        .await;
    drop(lease);
    // The launch reads the model's package from the library; a model the
    // library does not have is that refusal, not a failed start.
    let launch = match launch {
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
        launch => launch,
    };
    // What the launch chose for the model's tool calls and reasoning, for
    // the served-model record.
    let parsers = launch
        .as_ref()
        .ok()
        .and_then(|receipt| receipt.output_parsers.clone())
        .unwrap_or_default();
    let owned = match owned_server::owned_from_launch(state, &request, &name, launch).await? {
        Ok(owned) => owned,
        Err(response) => return Ok(response),
    };

    // Loading, compiling and capturing a model takes as long as its size and
    // the device make it: readiness is waited for while the owned process
    // runs, and ends when it stops.
    let (session, alias, launch_spec) = (&owned, request.model_id.as_str(), &spec.launch);
    let ready = owned_server::wait_until_ready(
        state,
        profile,
        &owned,
        PROBE_INTERVAL,
        move || async move { Ok(probe_ready(state, session, launch_spec, alias).await) },
    )
    .await;
    let facts = match ready {
        Ok(Some(facts)) => facts,
        failure => {
            owned_server::stop_unready(state, profile, &owned, &name).await;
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
    let mut status = owned_server::loaded_status(
        &request,
        request.config.provider,
        &owned,
        facts.context_size.or(request.config.context_size),
    );
    status.tool_calls = parsers.tool_calls;
    status.reasoning = parsers.reasoning;
    owned_server::publish_loaded(state, operation, status, &owned).await
}

#[cfg(test)]
#[path = "serving_openai_server_tests.rs"]
mod tests;
