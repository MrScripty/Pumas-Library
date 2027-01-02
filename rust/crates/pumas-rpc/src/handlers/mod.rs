//! JSON-RPC request handlers, split by domain.

#[cfg(feature = "inference-plugins")]
mod access;
#[cfg(feature = "inference-plugins")]
pub(crate) mod cloud_sharing;
#[cfg(feature = "inference-plugins")]
pub(crate) mod connectors;
mod conversion;
#[cfg(feature = "inference-plugins")]
mod engine_exit;
#[cfg(feature = "inference-plugins")]
mod gateway_stream;
mod intent;
pub(crate) mod links;
#[cfg(feature = "inference-plugins")]
mod local_ollama;
pub(crate) mod model_card_assets;
#[cfg(feature = "inference-plugins")]
mod model_operations;
mod models;
#[cfg(feature = "inference-plugins")]
mod network_endpoint;
#[cfg(feature = "inference-plugins")]
mod openai_gateway;
#[cfg(feature = "inference-plugins")]
mod openai_gateway_audio;
#[cfg(feature = "inference-plugins")]
mod openai_gateway_images;
mod openai_gateway_model_echo;
#[cfg(feature = "inference-plugins")]
mod openai_gateway_onnx;
#[cfg(feature = "inference-plugins")]
mod openai_gateway_torch_text;
#[cfg(feature = "inference-plugins")]
mod plugin_target;
#[cfg(feature = "inference-plugins")]
mod plugins;
mod process;
#[cfg(feature = "inference-plugins")]
pub(crate) mod remote_models;
#[cfg(feature = "inference-plugins")]
pub(crate) mod remote_providers;
#[cfg(feature = "inference-plugins")]
pub(crate) mod remote_requests;
#[cfg(feature = "inference-plugins")]
mod request_scheduler;
#[cfg(feature = "inference-plugins")]
pub(crate) mod runtime_probes;
#[cfg(feature = "inference-plugins")]
mod runtime_profiles;
#[cfg(feature = "inference-plugins")]
mod served_device;
#[cfg(feature = "inference-plugins")]
mod serving;
#[cfg(feature = "inference-plugins")]
mod serving_basalt;
#[cfg(feature = "inference-plugins")]
mod serving_llama_cpp;
#[cfg(feature = "inference-plugins")]
mod serving_llama_cpp_router;
#[cfg(feature = "inference-plugins")]
pub(crate) use serving_llama_cpp_router::{ask_router, RouterWord};
#[cfg(feature = "inference-plugins")]
mod serving_llama_cpp_shared;
#[cfg(feature = "inference-plugins")]
mod serving_onnx;
#[cfg(feature = "inference-plugins")]
mod serving_openai_server;
#[cfg(feature = "inference-plugins")]
mod serving_owned_server;
#[cfg(feature = "inference-plugins")]
mod serving_sd_cpp;
#[cfg(feature = "inference-plugins")]
mod serving_strata;
#[cfg(feature = "inference-plugins")]
mod serving_torch;
#[cfg(feature = "inference-plugins")]
mod serving_trellis;
#[cfg(feature = "inference-plugins")]
mod serving_unload;
mod shared;
mod status;
#[cfg(test)]
mod status_diagnostic_tests;
#[cfg(test)]
pub(crate) mod test_support;
#[cfg(feature = "inference-plugins")]
mod torch;
#[cfg(feature = "inference-plugins")]
mod usage;
#[cfg(feature = "inference-plugins")]
mod versions;
#[cfg(feature = "inference-plugins")]
pub(crate) use versions::seed_default_runtime_profiles;

use crate::contract::{
    AdmittedRpcRequest, GitHubTokenOutcome, HealthOutcome, HfAuthOutcome, PublicError, RpcCommand,
    RpcOutcome, ShutdownOutcome, SuccessOutcome,
};
use crate::server::AppState;
use crate::wrapper::wrap_response;
use axum::{
    body::Bytes,
    extract::{Query, State},
    http::StatusCode,
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    Json,
};
use futures::{
    stream::{self, BoxStream},
    StreamExt,
};
use pumas_library::models::{
    ModelDownloadUpdateNotification, ModelLibraryUpdateNotification,
    StatusTelemetryUpdateNotification,
};
#[cfg(feature = "inference-plugins")]
use pumas_library::models::{RuntimeProfileUpdateFeed, ServingStatusUpdateFeed};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::convert::Infallible;
use std::sync::Arc;
use tokio::sync::broadcast;
use tracing::{debug, error, warn, Instrument};

const MODEL_LIBRARY_UPDATE_STREAM_LIMIT: usize = 250;

#[cfg(feature = "inference-plugins")]
pub(crate) mod artifacts;
#[cfg(feature = "inference-plugins")]
pub use artifacts::{handle_delete_artifact, handle_get_artifact, handle_list_artifacts};
#[cfg(feature = "inference-plugins")]
pub(crate) use gateway_stream::ACTIVE_GENERATIONS;
#[cfg(all(test, feature = "inference-plugins"))]
pub(crate) use model_operations::samples;
#[cfg(feature = "inference-plugins")]
pub(crate) use model_operations::{
    capability_name, contract_refusal, enum_name, files_for, rewrite_files, status_for, FilesFor,
    Readers, Unread,
};
#[cfg(feature = "inference-plugins")]
pub use model_operations::{handle_capabilities, handle_model_operations, handle_served_models};
#[cfg(feature = "inference-plugins")]
pub use openai_gateway::{handle_openai_models, handle_openai_proxy};
#[cfg(feature = "inference-plugins")]
pub(crate) use openai_gateway::{
    openai_endpoint_name, openai_gateway_generates, provider_supports_openai_gateway_endpoint,
    served_model_list, wait_for_model,
};
#[cfg(feature = "inference-plugins")]
pub use openai_gateway_audio::{handle_audio_speech, handle_audio_transcriptions};
#[cfg(feature = "inference-plugins")]
pub(crate) use openai_gateway_images::check as check_image_request;
#[cfg(feature = "inference-plugins")]
pub(crate) use openai_gateway_model_echo::{echo_in_json, SseModelEcho};
#[cfg(feature = "inference-plugins")]
pub(crate) use remote_requests::NO_RETRY;
#[cfg(all(test, feature = "inference-plugins"))]
pub(crate) use serving::unserve_model;
#[cfg(feature = "inference-plugins")]
pub(crate) use serving::{request_with_effective_gateway_alias, serve, unserve};

/// Request declarations the desktop contract export projects.
#[cfg(feature = "export-contract")]
pub(crate) use models::ImportModelParams;
pub(crate) use shared::OptionalParam;
pub(crate) use shared::{
    detect_sandbox_environment, extract_safetensors_header, get_bool_param, get_i64_param,
    get_str_param, ignoring_malformed_optionals, parse_params, path_exists, require_str_param,
    validate_existing_local_directory_path, validate_existing_local_file_path,
    validate_existing_local_path, validate_external_url, validate_local_write_target_path,
    validate_non_empty,
};
#[cfg(feature = "inference-plugins")]
pub(crate) use shared::{
    get_version_manager, read_utf8_file, require_version_manager, resolve_profile_runtime_version,
    running_profile_runtime_version, ProfileRuntimeVersionRefusal,
};

// ============================================================================
// JSON-RPC types
// ============================================================================

/// JSON-RPC 2.0 response structure.
#[derive(Debug, Serialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
    pub id: Option<Value>,
}

/// JSON-RPC 2.0 error structure.
#[derive(Debug, Serialize)]
pub struct JsonRpcError {
    pub code: i32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl JsonRpcResponse {
    pub fn success(id: Option<Value>, result: Value) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            result: Some(result),
            error: None,
            id,
        }
    }

    pub fn error(id: Option<Value>, error: PublicError) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            result: None,
            error: Some(JsonRpcError {
                code: error.code,
                message: error.message.to_string(),
                data: Some(json!({ "class": error.class })),
            }),
            id,
        }
    }
}

// ============================================================================
// HTTP endpoints
// ============================================================================

/// Health check endpoint.
pub async fn handle_health() -> impl IntoResponse {
    Json(json!({"status": "ok"}))
}

/// Server-sent model-library update notification stream.
pub async fn handle_model_library_update_events(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ModelLibraryUpdateStreamQuery>,
) -> Response {
    let shutdown = state.shutdown_request.clone();
    let stream: BoxStream<'static, Result<Event, Infallible>> =
        match build_model_library_update_stream_state(state, query.cursor).await {
            Ok(stream_state) => {
                stream::unfold(stream_state, next_model_library_update_event).boxed()
            }
            Err(error) => {
                let public_error = PublicError::from(&error);
                warn!(
                    error_code = public_error.code,
                    error_class = public_error.class.as_str(),
                    "model-library update stream startup failed"
                );
                stream::once(async move {
                    Ok(Event::default()
                        .event("model-library-error")
                        .data(public_error_event(public_error)))
                })
                .boxed()
            }
        };

    Sse::new(stream.take_until(shutdown.requested()).boxed())
        .keep_alive(KeepAlive::default())
        .into_response()
}

#[derive(Debug, Default, Deserialize)]
pub struct ModelLibraryUpdateStreamQuery {
    pub cursor: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ModelDownloadUpdateStreamQuery {
    pub cursor: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[cfg(feature = "inference-plugins")]
pub struct RuntimeProfileUpdateStreamQuery {
    pub cursor: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[cfg(feature = "inference-plugins")]
pub struct ServingStatusUpdateStreamQuery {
    pub cursor: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct StatusTelemetryUpdateStreamQuery {
    pub cursor: Option<String>,
}

async fn build_model_library_update_stream_state(
    state: Arc<AppState>,
    cursor: Option<String>,
) -> pumas_library::Result<ModelLibraryUpdateStreamState> {
    let requested_cursor = match cursor {
        Some(cursor) if !cursor.trim().is_empty() => cursor,
        _ => {
            state
                .api
                .list_model_library_updates_since(None, MODEL_LIBRARY_UPDATE_STREAM_LIMIT)
                .await?
                .cursor
        }
    };
    let subscriber = state
        .api
        .subscribe_model_library_update_stream_since(&requested_cursor)
        .await?;
    let handshake = subscriber.handshake().clone();
    let cursor = handshake.cursor_after_recovery.clone();
    let pending_notification = if handshake.recovered_events.is_empty()
        && !handshake.stale_cursor
        && !handshake.snapshot_required
    {
        None
    } else {
        Some(ModelLibraryUpdateNotification {
            cursor: handshake.cursor_after_recovery,
            events: handshake.recovered_events,
            stale_cursor: handshake.stale_cursor,
            snapshot_required: handshake.snapshot_required,
        })
    };

    Ok(ModelLibraryUpdateStreamState {
        subscriber,
        cursor,
        pending_notification,
    })
}

/// Server-sent model download update notification stream.
pub async fn handle_model_download_update_events(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ModelDownloadUpdateStreamQuery>,
) -> Response {
    let shutdown = state.shutdown_request.clone();
    let stream: BoxStream<'static, Result<Event, Infallible>> =
        match build_model_download_update_stream_state(state, query.cursor).await {
            Ok(stream_state) => {
                stream::unfold(stream_state, next_model_download_update_event).boxed()
            }
            Err(error) => {
                let public_error = PublicError::from(&error);
                warn!(
                    error_code = public_error.code,
                    error_class = public_error.class.as_str(),
                    "model download update stream startup failed"
                );
                stream::once(async move {
                    Ok(Event::default()
                        .event("model-download-error")
                        .data(public_error_event(public_error)))
                })
                .boxed()
            }
        };

    Sse::new(stream.take_until(shutdown.requested()).boxed())
        .keep_alive(KeepAlive::default())
        .into_response()
}

async fn build_model_download_update_stream_state(
    state: Arc<AppState>,
    cursor: Option<String>,
) -> pumas_library::Result<ModelDownloadUpdateStreamState> {
    let receiver = state.api.subscribe_hf_download_updates().ok_or_else(|| {
        pumas_library::PumasError::Config {
            message: "HuggingFace client not initialized".to_string(),
        }
    })?;
    let pending_notification = Some(
        state
            .api
            .hf_download_notification_since(cursor.as_deref())
            .await,
    );

    Ok(ModelDownloadUpdateStreamState {
        state,
        receiver,
        pending_notification,
    })
}

/// Server-sent runtime-profile update notification stream.
#[cfg(feature = "inference-plugins")]
pub async fn handle_runtime_profile_update_events(
    State(state): State<Arc<AppState>>,
    Query(query): Query<RuntimeProfileUpdateStreamQuery>,
) -> Response {
    let shutdown = state.shutdown_request.clone();
    let stream_state = build_runtime_profile_update_stream_state(state, query.cursor).await;
    let stream = stream::unfold(stream_state, next_runtime_profile_update_event).boxed();

    Sse::new(stream.take_until(shutdown.requested()).boxed())
        .keep_alive(KeepAlive::default())
        .into_response()
}

#[cfg(feature = "inference-plugins")]
async fn build_runtime_profile_update_stream_state(
    state: Arc<AppState>,
    cursor: Option<String>,
) -> RuntimeProfileUpdateStreamState {
    let receiver = state.api.subscribe_runtime_profile_updates();
    let pending_feed = match state
        .api
        .list_runtime_profile_updates_since(cursor.as_deref())
        .await
    {
        Ok(response)
            if !response.feed.events.is_empty()
                || response.feed.stale_cursor
                || response.feed.snapshot_required =>
        {
            Some(response.feed)
        }
        Ok(_) => None,
        Err(error) => {
            let public_error = PublicError::from(&error);
            warn!(
                error_code = public_error.code,
                error_class = public_error.class.as_str(),
                "runtime-profile update stream startup recovery failed"
            );
            Some(RuntimeProfileUpdateFeed::snapshot_required(
                "runtime-profiles:0".to_string(),
            ))
        }
    };

    RuntimeProfileUpdateStreamState {
        receiver,
        pending_feed,
    }
}

/// Server-sent serving-status update notification stream.
#[cfg(feature = "inference-plugins")]
pub async fn handle_serving_status_update_events(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ServingStatusUpdateStreamQuery>,
) -> Response {
    let shutdown = state.shutdown_request.clone();
    let stream_state = build_serving_status_update_stream_state(state, query.cursor).await;
    let stream = stream::unfold(stream_state, next_serving_status_update_event).boxed();

    Sse::new(stream.take_until(shutdown.requested()).boxed())
        .keep_alive(KeepAlive::default())
        .into_response()
}

#[cfg(feature = "inference-plugins")]
async fn build_serving_status_update_stream_state(
    state: Arc<AppState>,
    cursor: Option<String>,
) -> ServingStatusUpdateStreamState {
    let receiver = state.api.subscribe_serving_status_updates();
    let pending_feed = match state
        .api
        .list_serving_status_updates_since(cursor.as_deref())
        .await
    {
        Ok(response)
            if !response.feed.events.is_empty()
                || response.feed.stale_cursor
                || response.feed.snapshot_required =>
        {
            Some(response.feed)
        }
        Ok(_) => None,
        Err(error) => {
            let public_error = PublicError::from(&error);
            warn!(
                error_code = public_error.code,
                error_class = public_error.class.as_str(),
                "serving-status update stream startup recovery failed"
            );
            Some(ServingStatusUpdateFeed::snapshot_required(
                "serving:0".to_string(),
            ))
        }
    };

    ServingStatusUpdateStreamState {
        receiver,
        pending_feed,
    }
}

/// Server-sent status/resource telemetry update stream.
pub async fn handle_status_telemetry_update_events(
    State(state): State<Arc<AppState>>,
    Query(query): Query<StatusTelemetryUpdateStreamQuery>,
) -> Response {
    let shutdown = state.shutdown_request.clone();
    let stream: BoxStream<'static, Result<Event, Infallible>> =
        match build_status_telemetry_update_stream_state(state, query.cursor).await {
            Ok(stream_state) => {
                stream::unfold(stream_state, next_status_telemetry_update_event).boxed()
            }
            Err(error) => {
                let public_error = PublicError::from(&error);
                warn!(
                    error_code = public_error.code,
                    error_class = public_error.class.as_str(),
                    "status telemetry update stream startup failed"
                );
                stream::once(async move {
                    Ok(Event::default()
                        .event("status-telemetry-error")
                        .data(public_error_event(public_error)))
                })
                .boxed()
            }
        };

    Sse::new(stream.take_until(shutdown.requested()).boxed())
        .keep_alive(KeepAlive::default())
        .into_response()
}

/// Main JSON-RPC handler, without a disconnect signal (unit tests).
#[cfg(test)]
pub async fn handle_rpc(State(state): State<Arc<AppState>>, body: Bytes) -> impl IntoResponse {
    rpc_call(state, None, body).await
}

/// The `/rpc` route: the JSON-RPC handler with the caller's disconnect
/// signal, which ends a long model operation when the desktop gives up.
pub async fn handle_rpc_route(
    State(state): State<Arc<AppState>>,
    disconnect: Option<axum::Extension<crate::http_transport::RequestDisconnect>>,
    body: Bytes,
) -> impl IntoResponse {
    rpc_call(state, disconnect, body).await
}

async fn rpc_call(
    state: Arc<AppState>,
    #[cfg_attr(not(feature = "inference-plugins"), allow(unused_variables))] disconnect: Option<
        axum::Extension<crate::http_transport::RequestDisconnect>,
    >,
    body: Bytes,
) -> (StatusCode, Json<JsonRpcResponse>) {
    let request = match AdmittedRpcRequest::decode(&body) {
        Ok(request) => request,
        Err(admission) => {
            warn!(
                error_code = admission.error.code,
                error_class = admission.error.class.as_str(),
                "RPC request admission failed"
            );
            return (
                StatusCode::OK,
                Json(JsonRpcResponse::error(admission.id, admission.error)),
            );
        }
    };
    let id = request.id;
    if state.shutdown_request.is_requested() && !matches!(request.command, RpcCommand::Shutdown) {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(JsonRpcResponse::error(
                id,
                PublicError::unavailable_because(
                    "Pumas is shutting down; only `shutdown` is still accepted.",
                ),
            )),
        );
    }
    let method = request.command.method().to_string();

    // Typed model operations over JSON-RPC: the same request and response
    // envelopes as `POST /v1/model-operations` and `GET /v1/served-models`.
    #[cfg(feature = "inference-plugins")]
    if let RpcCommand::Legacy {
        method: name,
        params,
    } = &request.command
    {
        if let Some(operation) = model_operations::rpc_operation(name) {
            let state = state.clone();
            let params = params.clone();
            return execute_rpc_call(
                id,
                &method,
                Box::pin(async move {
                    Ok(RpcOutcome::Legacy(
                        model_operations::rpc(state, disconnect, operation, &params).await,
                    ))
                }),
            )
            .await;
        }
    }

    execute_rpc_call(
        id,
        &method,
        Box::pin(dispatch_admitted_command(&state, request.command)),
    )
    .await
}

/// INFO spans correlate sanitized failure events even when caller string IDs
/// cannot be logged. IDs are process-local; they are not durable/global identity.
async fn execute_rpc_call(
    id: Option<Value>,
    method: &str,
    dispatch: std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<RpcOutcome, RpcDispatchError>> + Send + '_>,
    >,
) -> (StatusCode, Json<JsonRpcResponse>) {
    static NEXT_CALL_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let span = tracing::info_span!(
        "rpc_call",
        rpc_call_id = NEXT_CALL_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        rpc_method = diagnostic_method(method),
        request_id = ?diagnostic_request_id(id.as_ref()),
    );
    async {
        debug!(
            rpc_method = diagnostic_method(method),
            request_id = ?diagnostic_request_id(id.as_ref()),
            "RPC call received"
        );

        let result = dispatch.await;

        match result {
            Ok(outcome) => {
                let uses_response_wrapper = outcome.uses_response_wrapper();
                let value = match outcome.into_value() {
                    Ok(value) => value,
                    Err(public_error) => {
                        error!(
                            rpc_method = diagnostic_method(method),
                            request_id = ?diagnostic_request_id(id.as_ref()),
                            failure_stage = "serialization",
                            failure_category = "outcome_serialization",
                            error_code = public_error.code,
                            error_class = public_error.class.as_str(),
                            "RPC outcome serialization failed"
                        );
                        return (
                            StatusCode::OK,
                            Json(JsonRpcResponse::error(id, public_error)),
                        );
                    }
                };
                let value = if uses_response_wrapper {
                    wrap_response(method, value)
                } else {
                    value
                };
                (StatusCode::OK, Json(JsonRpcResponse::success(id, value)))
            }
            Err(error) => {
                let public_error = match error {
                    RpcDispatchError::Domain(error) => PublicError::from(&error),
                    RpcDispatchError::MethodNotFound => PublicError::method_not_found(),
                };
                error!(
                    rpc_method = diagnostic_method(method),
                    request_id = ?diagnostic_request_id(id.as_ref()),
                    error_code = public_error.code,
                    error_class = public_error.class.as_str(),
                    "RPC call failed"
                );
                (
                    StatusCode::OK,
                    Json(JsonRpcResponse::error(id, public_error)),
                )
            }
        }
    }
    .instrument(span)
    .await
}

enum RpcDispatchError {
    Domain(pumas_library::PumasError),
    MethodNotFound,
}

impl From<pumas_library::PumasError> for RpcDispatchError {
    fn from(error: pumas_library::PumasError) -> Self {
        Self::Domain(error)
    }
}

/// One dispatch arm's future, boxed where it is made.
type BoxedArm<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// Build one dispatch arm's future in this function's own frame and box it.
///
/// An unoptimized build gives each future an `async fn` builds its own stack
/// slots, and every poll of that function reserves all of them. The two
/// dispatchers below build one future per command, so their poll frames were
/// 875 KB and 606 KB, and every request held both: a Torch serve then needed
/// about 1995 KiB of a tokio worker's 2 MiB stack. Through this helper an arm
/// costs its dispatcher a closure and a box pointer. Optimized builds reuse
/// the slots, so this changes nothing there but one allocation per request.
fn boxed<'a, F>(make: impl FnOnce() -> F) -> BoxedArm<'a, F::Output>
where
    F: std::future::Future + Send + 'a,
{
    Box::pin(make())
}

/// A request's future, boxed where it is made.
type BoxedOutcome<'a> = std::pin::Pin<
    Box<dyn std::future::Future<Output = pumas_library::Result<RpcOutcome>> + Send + 'a>,
>;

/// A model's parts, with the recipes of the installed runtimes that load it
/// from parts.
async fn model_parts(
    state: &AppState,
    model_id: &str,
    scope: pumas_library::model_library::parts::PartsScope<'_>,
    #[cfg_attr(not(feature = "inference-plugins"), allow(unused_variables))] profile_id: Option<
        &str,
    >,
) -> pumas_library::Result<pumas_library::model_library::parts::ModelParts> {
    use pumas_library::model_library::parts::RecipeCatalog;
    let mut catalogs = std::collections::HashMap::new();
    for reads in state.api.model_part_recipe_runtimes(model_id).await? {
        if scope.runtime.is_some_and(|runtime| runtime != reads) {
            continue;
        }
        let catalog = match reads {
            #[cfg(feature = "inference-plugins")]
            pumas_library::sd_cpp_distribution::COMPONENTS_RUNTIME => {
                serving_sd_cpp::recipe_catalog(state, profile_id).await
            }
            _ => RecipeCatalog {
                recipes: Vec::new(),
                unavailable: Some("this build of Pumas does not run it.".into()),
            },
        };
        catalogs.insert(reads.to_string(), catalog);
    }
    state.api.get_model_parts(model_id, &catalogs, scope).await
}

/// The component-declaration commands (ADR 0011, ADR 0012). A plain function that
/// returns the boxed future: the future is built in this function's own
/// frame, so the dispatch frame, which every request uses, holds only the
/// box. (`Box::pin(async_fn(..))` would build it in the caller's frame first
/// in an unoptimized build.)
fn dispatch_components_command(state: &AppState, command: RpcCommand) -> BoxedOutcome<'_> {
    Box::pin(async move {
        match command {
            RpcCommand::SetModelComponents {
                model_id,
                components,
            } => state
                .api
                .set_model_components(&model_id, *components)
                .await
                .map(|components| {
                    Box::new(crate::contract::ModelComponentsOutcome::new(Some(
                        components,
                    )))
                })
                .map(RpcOutcome::ModelComponents),
            RpcCommand::ClearModelComponents { model_id } => state
                .api
                .clear_model_components(&model_id)
                .await
                .map(crate::contract::ClearedModelComponentsOutcome::new)
                .map(RpcOutcome::ClearedModelComponents),
            RpcCommand::GetModelComponents { model_id } => state
                .api
                .get_model_components(&model_id)
                .await
                .map(|components| {
                    Box::new(crate::contract::ModelComponentsOutcome::new(components))
                })
                .map(RpcOutcome::ModelComponents),
            RpcCommand::GetModelParts {
                model_id,
                runtime,
                recipe,
                profile_id,
                candidates,
            } => {
                let scope = pumas_library::model_library::parts::PartsScope {
                    runtime: runtime.as_deref(),
                    recipe: recipe.as_deref(),
                    candidates,
                };
                model_parts(state, &model_id, scope, profile_id.as_deref())
                    .await
                    .map(|parts| Box::new(crate::contract::ModelPartsOutcome::new(parts)))
                    .map(RpcOutcome::ModelParts)
            }
            other => Err(pumas_library::PumasError::Other(format!(
                "{} is not a component command",
                other.method()
            ))),
        }
    })
}

async fn dispatch_admitted_command(
    state: &AppState,
    command: RpcCommand,
) -> Result<RpcOutcome, RpcDispatchError> {
    let result: pumas_library::Result<RpcOutcome> = match command {
        RpcCommand::StartS3PrefixDiscovery { request } => {
            #[cfg(feature = "s3")]
            {
                state
                    .s3_imports
                    .start_discovery(request, None)
                    .map(RpcOutcome::S3Discovery)
            }
            #[cfg(not(feature = "s3"))]
            {
                let _ = request;
                Ok(RpcOutcome::S3Discovery(
                    crate::contract::S3DiscoveryOutcome::Unavailable,
                ))
            }
        }
        RpcCommand::StartAuthenticatedS3PrefixDiscovery { request } => {
            #[cfg(feature = "s3")]
            {
                state
                    .s3_imports
                    .start_discovery(request.source, Some(request.credentials))
                    .map(RpcOutcome::S3Discovery)
            }
            #[cfg(not(feature = "s3"))]
            {
                let _ = request;
                Ok(RpcOutcome::S3Discovery(
                    crate::contract::S3DiscoveryOutcome::Unavailable,
                ))
            }
        }
        RpcCommand::GetS3PrefixDiscovery { operation_id } => {
            #[cfg(feature = "s3")]
            {
                state
                    .s3_imports
                    .discovery_snapshot(operation_id.as_deref())
                    .map(RpcOutcome::S3Discovery)
            }
            #[cfg(not(feature = "s3"))]
            {
                let _ = operation_id;
                Ok(RpcOutcome::S3Discovery(
                    crate::contract::S3DiscoveryOutcome::Unavailable,
                ))
            }
        }
        RpcCommand::CancelS3PrefixDiscovery { operation_id } => {
            #[cfg(feature = "s3")]
            {
                state
                    .s3_imports
                    .cancel_discovery(&operation_id)
                    .map(RpcOutcome::S3Discovery)
            }
            #[cfg(not(feature = "s3"))]
            {
                let _ = operation_id;
                Ok(RpcOutcome::S3Discovery(
                    crate::contract::S3DiscoveryOutcome::Unavailable,
                ))
            }
        }
        RpcCommand::StartS3PrefixImport { request } => {
            #[cfg(feature = "s3")]
            {
                state
                    .s3_imports
                    .admit_prefix(*request)
                    .map(RpcOutcome::S3Import)
            }
            #[cfg(not(feature = "s3"))]
            {
                let _ = request;
                Ok(RpcOutcome::S3Import(
                    crate::contract::S3ImportOutcome::Unavailable,
                ))
            }
        }
        source_command @ (RpcCommand::ListS3Sources
        | RpcCommand::CreateS3Source { .. }
        | RpcCommand::UpdateS3Source { .. }
        | RpcCommand::DeleteS3Source { .. }) => {
            #[cfg(feature = "s3")]
            {
                Ok(RpcOutcome::S3Sources(
                    boxed(|| crate::s3_sources::dispatch(state, source_command)).await,
                ))
            }
            #[cfg(not(feature = "s3"))]
            {
                let _ = source_command;
                Ok(RpcOutcome::S3Sources(
                    crate::contract::S3SourcesOutcome::Unavailable,
                ))
            }
        }
        RpcCommand::StartS3SourceImport { request } => {
            #[cfg(feature = "s3")]
            {
                boxed(|| crate::s3_sources::start_import(state, *request))
                    .await
                    .map(RpcOutcome::S3Import)
            }
            #[cfg(not(feature = "s3"))]
            {
                let _ = request;
                Ok(RpcOutcome::S3Import(
                    crate::contract::S3ImportOutcome::Unavailable,
                ))
            }
        }
        RpcCommand::StartS3ModelBundleImport { request } => {
            #[cfg(feature = "s3")]
            {
                state
                    .s3_imports
                    .admit_bundle(request, None)
                    .map(RpcOutcome::S3Import)
            }
            #[cfg(not(feature = "s3"))]
            {
                let _ = request;
                Ok(RpcOutcome::S3Import(
                    crate::contract::S3ImportOutcome::Unavailable,
                ))
            }
        }
        RpcCommand::StartAuthenticatedS3ModelBundleImport { request } => {
            #[cfg(feature = "s3")]
            {
                state
                    .s3_imports
                    .admit_bundle(request.source, Some(request.credentials))
                    .map(RpcOutcome::S3Import)
            }
            #[cfg(not(feature = "s3"))]
            {
                let _ = request;
                Ok(RpcOutcome::S3Import(
                    crate::contract::S3ImportOutcome::Unavailable,
                ))
            }
        }
        RpcCommand::GetS3ModelBundleImport { operation_id } => {
            #[cfg(feature = "s3")]
            {
                state
                    .s3_imports
                    .bundle_snapshot(operation_id.as_deref())
                    .map(RpcOutcome::S3BundleImport)
            }
            #[cfg(not(feature = "s3"))]
            {
                let _ = operation_id;
                Ok(RpcOutcome::S3BundleImport(
                    crate::contract::S3BundleImportObservation {
                        outcome: crate::contract::S3ImportOutcome::Unavailable,
                        bundle_progress: None,
                    },
                ))
            }
        }
        RpcCommand::StartAuthenticatedS3ModelImport { request } => {
            #[cfg(feature = "s3")]
            {
                state
                    .s3_imports
                    .admit_authenticated(request)
                    .map(RpcOutcome::S3Import)
            }
            #[cfg(not(feature = "s3"))]
            {
                let _ = request;
                Ok(RpcOutcome::S3Import(
                    crate::contract::S3ImportOutcome::Unavailable,
                ))
            }
        }
        RpcCommand::StartS3ModelImport { request } => {
            #[cfg(feature = "s3")]
            {
                state.s3_imports.admit(request).map(RpcOutcome::S3Import)
            }
            #[cfg(not(feature = "s3"))]
            {
                let _ = request;
                Ok(RpcOutcome::S3Import(
                    crate::contract::S3ImportOutcome::Unavailable,
                ))
            }
        }
        RpcCommand::GetS3TransferRetry { operation_id } => {
            #[cfg(feature = "s3")]
            {
                state
                    .s3_imports
                    .retry_state(operation_id.as_deref())
                    .map(RpcOutcome::S3TransferRetry)
            }
            #[cfg(not(feature = "s3"))]
            {
                let _ = operation_id;
                Ok(RpcOutcome::S3TransferRetry(
                    crate::contract::S3TransferRetryState::Unavailable {
                        reason: crate::contract::S3TransferRetryReason::NoLiveCustody,
                    },
                ))
            }
        }
        RpcCommand::RetryS3ModelTransfer { request } => {
            #[cfg(feature = "s3")]
            {
                state.s3_imports.retry(request).map(RpcOutcome::S3Import)
            }
            #[cfg(not(feature = "s3"))]
            {
                let _ = request;
                Ok(RpcOutcome::S3Import(
                    crate::contract::S3ImportOutcome::Unavailable,
                ))
            }
        }
        RpcCommand::ListS3ImportLeftovers => {
            #[cfg(feature = "s3")]
            {
                boxed(|| state.s3_imports.leftovers(&state.api))
                    .await
                    .map(RpcOutcome::S3Leftovers)
            }
            #[cfg(not(feature = "s3"))]
            {
                Ok(RpcOutcome::S3Leftovers(
                    crate::contract::S3LeftoversOutcome::Unavailable,
                ))
            }
        }
        RpcCommand::DiscardS3Import { request } => {
            #[cfg(feature = "s3")]
            {
                boxed(|| state.s3_imports.discard(&state.api, request))
                    .await
                    .map(RpcOutcome::S3Discard)
            }
            #[cfg(not(feature = "s3"))]
            {
                let _ = request;
                Ok(RpcOutcome::S3Discard(
                    crate::contract::S3DiscardOutcomeWire::Unavailable,
                ))
            }
        }
        RpcCommand::InspectPersistedS3Imports => {
            #[cfg(feature = "s3")]
            {
                let value = boxed(|| state.api.inspect_persisted_s3_imports()).await;
                Ok(RpcOutcome::S3PersistedImports(
                    serde_json::from_value(
                        serde_json::to_value(value).map_err(pumas_library::PumasError::from)?,
                    )
                    .map_err(pumas_library::PumasError::from)?,
                ))
            }
            #[cfg(not(feature = "s3"))]
            {
                Ok(RpcOutcome::S3PersistedImports(
                    crate::contract::S3PersistedImportsWire::Unavailable,
                ))
            }
        }
        RpcCommand::GetS3ModelImport { operation_id } => {
            #[cfg(feature = "s3")]
            {
                state
                    .s3_imports
                    .snapshot(operation_id.as_deref())
                    .map(RpcOutcome::S3Import)
            }
            #[cfg(not(feature = "s3"))]
            {
                let _ = operation_id;
                Ok(RpcOutcome::S3Import(
                    crate::contract::S3ImportOutcome::Unavailable,
                ))
            }
        }
        RpcCommand::CancelS3ModelImport { operation_id } => {
            #[cfg(feature = "s3")]
            {
                state
                    .s3_imports
                    .cancel(&operation_id)
                    .map(RpcOutcome::S3ImportCancel)
            }
            #[cfg(not(feature = "s3"))]
            {
                let _ = operation_id;
                Ok(RpcOutcome::S3ImportCancel(
                    crate::contract::S3ImportCancelOutcome {
                        accepted: false,
                        outcome: crate::contract::S3ImportOutcome::Unavailable,
                    },
                ))
            }
        }
        RpcCommand::HealthCheck => Ok(RpcOutcome::Health(HealthOutcome::ok())),
        RpcCommand::Shutdown => shutdown_result(state),
        RpcCommand::GetStatus => boxed(|| status::get_status(state))
            .await
            .map(Box::new)
            .map(RpcOutcome::Status),
        RpcCommand::GetDiskSpace => boxed(|| status::get_disk_space(state))
            .await
            .map(Box::new)
            .map(RpcOutcome::DiskSpace),
        RpcCommand::GetSystemResources => boxed(|| status::get_system_resources(state))
            .await
            .map(Box::new)
            .map(RpcOutcome::SystemResources),
        RpcCommand::GetStatusTelemetrySnapshot => {
            boxed(|| status::get_status_telemetry_snapshot(state))
                .await
                .map(Box::new)
                .map(RpcOutcome::StatusTelemetry)
        }
        RpcCommand::GetLauncherVersion => boxed(|| status::get_launcher_version(state))
            .await
            .map(Box::new)
            .map(RpcOutcome::LauncherVersion),
        RpcCommand::CheckLauncherUpdates { force_refresh } => {
            boxed(|| status::check_launcher_updates(state, force_refresh))
                .await
                .map(Box::new)
                .map(RpcOutcome::LauncherUpdateCheck)
        }
        RpcCommand::ApplyLauncherUpdate => boxed(|| status::apply_launcher_update(state))
            .await
            .map(Box::new)
            .map(RpcOutcome::LauncherUpdateApply),
        RpcCommand::RestartLauncher => Ok(RpcOutcome::OperationStatus(
            boxed(|| status::restart_launcher(state)).await,
        )),
        RpcCommand::GetSandboxInfo => {
            Ok(RpcOutcome::Sandbox(boxed(status::get_sandbox_info).await))
        }
        RpcCommand::CheckGit => Ok(RpcOutcome::Git(Box::new(
            boxed(|| status::check_git(state)).await,
        ))),
        RpcCommand::GetNetworkStatus => Ok(RpcOutcome::Network(Box::new(
            boxed(|| status::get_network_status(state)).await,
        ))),
        RpcCommand::GetLibraryStatus => boxed(|| status::get_library_status(state))
            .await
            .map(Box::new)
            .map(RpcOutcome::Library),
        #[cfg(feature = "inference-plugins")]
        RpcCommand::GetAppStatus { app_id } => Ok(RpcOutcome::AppStatus(
            boxed(|| status::get_app_status(state, &app_id)).await,
        )),
        RpcCommand::SetHfToken { token } => {
            boxed(|| state.api.set_hf_token(token.expose())).await?;
            Ok(RpcOutcome::HfTokenMutation(SuccessOutcome::new()))
        }
        RpcCommand::ClearHfToken => {
            boxed(|| state.api.clear_hf_token()).await?;
            Ok(RpcOutcome::HfTokenMutation(SuccessOutcome::new()))
        }
        RpcCommand::SetGitHubToken { token } => {
            boxed(|| state.api.set_github_token(token.expose())).await?;
            Ok(RpcOutcome::GitHubTokenMutation(SuccessOutcome::new()))
        }
        RpcCommand::ClearGitHubToken => {
            boxed(|| state.api.clear_github_token()).await?;
            Ok(RpcOutcome::GitHubTokenMutation(SuccessOutcome::new()))
        }
        RpcCommand::GetGitHubTokenStatus => {
            let status = boxed(|| state.api.get_github_token_status()).await?;
            Ok(RpcOutcome::GitHubToken(GitHubTokenOutcome::from(status)))
        }
        RpcCommand::GetHfAuthStatus => {
            let status = boxed(|| state.api.get_hf_auth_status()).await?;
            Ok(RpcOutcome::HfAuth(Box::new(HfAuthOutcome::from(status))))
        }
        RpcCommand::GetLinkHealth { version_tag } => {
            boxed(|| links::get_link_health(state, version_tag.as_deref()))
                .await
                .map(Box::new)
                .map(RpcOutcome::LinkHealth)
        }
        RpcCommand::CleanBrokenLinks => boxed(|| links::clean_broken_links(state))
            .await
            .map(RpcOutcome::CleanBrokenLinks),
        RpcCommand::RemoveOrphanedLinks { version_tag } => {
            boxed(|| links::remove_orphaned_links(state, &version_tag))
                .await
                .map(RpcOutcome::RemoveOrphanedLinks)
        }
        RpcCommand::GetLinksForModel { model_id } => {
            boxed(|| links::get_links_for_model(state, &model_id))
                .await
                .map(Box::new)
                .map(RpcOutcome::LinksForModel)
        }
        RpcCommand::ResolveModelDeclarations { model_id, repo_id } => boxed(|| {
            state
                .api
                .resolve_model_declarations(&model_id, repo_id.as_deref())
        })
        .await
        .map(crate::contract::ModelDeclarationsOutcome::new)
        .map(RpcOutcome::ModelDeclarations),
        // One boxed helper: each arm here adds stack to every request's frame.
        command @ (RpcCommand::SetModelComponents { .. }
        | RpcCommand::ClearModelComponents { .. }
        | RpcCommand::GetModelComponents { .. }
        | RpcCommand::GetModelParts { .. }) => {
            boxed(|| dispatch_components_command(state, command)).await
        }
        RpcCommand::FinishRetainedImport { model_id } => {
            boxed(|| state.api.finish_retained_import(&model_id))
                .await
                .map(crate::contract::FinishRetainedImportOutcome::new)
                .map(RpcOutcome::FinishRetainedImport)
        }
        RpcCommand::DeleteModelWithCascade { model_id } => {
            boxed(|| links::delete_model_with_cascade(state, &model_id))
                .await
                .map(RpcOutcome::DeleteModel)
        }
        RpcCommand::GetFileLinkCount { file_path } => {
            boxed(|| links::get_file_link_count(file_path))
                .await
                .map(RpcOutcome::FileLinkCount)
        }
        RpcCommand::CheckFilesWritable { file_paths } => {
            boxed(|| links::check_files_writable(file_paths))
                .await
                .map(Box::new)
                .map(RpcOutcome::FilesWritable)
        }
        RpcCommand::SetModelLinkExclusion {
            model_id,
            app_id,
            excluded,
        } => boxed(|| links::set_model_link_exclusion(state, &model_id, &app_id, excluded))
            .await
            .map(RpcOutcome::LinkExclusionMutation),
        RpcCommand::GetLinkExclusions { app_id } => {
            boxed(|| links::get_link_exclusions(state, &app_id))
                .await
                .map(Box::new)
                .map(RpcOutcome::LinkExclusions)
        }
        RpcCommand::StartModelConversion { request } => {
            boxed(|| conversion::start_model_conversion(state, request))
                .await
                .map(RpcOutcome::ConversionStarted)
        }
        RpcCommand::GetConversionProgress { conversion_id } => {
            conversion::get_conversion_progress(state, &conversion_id)
                .map(Box::new)
                .map(RpcOutcome::ConversionProgress)
        }
        RpcCommand::CancelModelConversion { conversion_id } => {
            boxed(|| conversion::cancel_model_conversion(state, &conversion_id))
                .await
                .map(RpcOutcome::ConversionCancelled)
        }
        RpcCommand::ListModelConversions => conversion::list_model_conversions(state)
            .map(Box::new)
            .map(RpcOutcome::ConversionList),
        RpcCommand::CheckConversionEnvironment => {
            boxed(|| conversion::check_conversion_environment(state))
                .await
                .map(RpcOutcome::ConversionEnvironment)
        }
        RpcCommand::SetupConversionEnvironment => {
            boxed(|| conversion::setup_conversion_environment(state)).await?;
            Ok(RpcOutcome::ConversionMutation(SuccessOutcome::new()))
        }
        RpcCommand::StartConversionSetup {
            expected_previous_operation_id,
        } => boxed(|| {
            conversion::start_conversion_setup(state, expected_previous_operation_id.as_deref())
        })
        .await
        .map(RpcOutcome::ConversionSetupStarted),
        RpcCommand::GetConversionSetup => {
            conversion::get_conversion_setup(state).map(RpcOutcome::ConversionSetupStatus)
        }
        RpcCommand::StartBackendSetup {
            backend,
            expected_previous_operation_id,
        } => boxed(|| {
            conversion::start_backend_setup(
                state,
                backend,
                expected_previous_operation_id.as_deref(),
            )
        })
        .await
        .map(RpcOutcome::ConversionSetupStarted),
        RpcCommand::GetBackendSetup { backend } => {
            conversion::get_backend_setup(state, backend).map(RpcOutcome::ConversionSetupStatus)
        }
        RpcCommand::GetSupportedQuantTypes => {
            boxed(|| conversion::get_supported_quant_types(state))
                .await
                .map(Box::new)
                .map(RpcOutcome::SupportedQuantTypes)
        }
        RpcCommand::GetBackendStatus => boxed(|| conversion::get_backend_status(state))
            .await
            .map(Box::new)
            .map(RpcOutcome::BackendStatus),
        RpcCommand::SetupQuantizationBackend { backend } => {
            boxed(|| conversion::setup_quantization_backend(state, backend)).await?;
            Ok(RpcOutcome::ConversionMutation(SuccessOutcome::new()))
        }
        RpcCommand::OpenPath { path } => boxed(|| process::open_path(state, path))
            .await
            .map(RpcOutcome::OperationStatus),
        RpcCommand::OpenUrl { url } => boxed(|| process::open_url(state, url))
            .await
            .map(RpcOutcome::OperationStatus),
        RpcCommand::DownloadModelFromHf { request, volume_id } => {
            boxed(|| models::download_model_from_hf(state, request, volume_id))
                .await
                .map(RpcOutcome::DownloadStarted)
        }
        RpcCommand::StartModelDownloadFromHf { request, volume_id } => {
            boxed(|| models::start_model_download_from_hf(state, request, volume_id))
                .await
                .map(RpcOutcome::DownloadStarted)
        }
        RpcCommand::GetModelDownloadStatus { download_id } => {
            boxed(|| models::get_model_download_status(state, &download_id))
                .await
                .map(Box::new)
                .map(RpcOutcome::DownloadStatus)
        }
        RpcCommand::CancelModelDownload { download_id } => {
            boxed(|| models::cancel_model_download(state, &download_id))
                .await
                .map(RpcOutcome::DownloadMutation)
        }
        RpcCommand::PauseModelDownload { download_id } => {
            boxed(|| models::pause_model_download(state, &download_id))
                .await
                .map(RpcOutcome::DownloadMutation)
        }
        RpcCommand::ResumeModelDownload { download_id } => {
            boxed(|| models::resume_model_download(state, &download_id))
                .await
                .map(RpcOutcome::DownloadMutation)
        }
        RpcCommand::InspectRetainedDownload { download_id } => {
            boxed(|| state.api.inspect_retained_download(&download_id))
                .await
                .map(Box::new)
                .map(RpcOutcome::DownloadLocation)
        }
        RpcCommand::ResolveRetainedDownload { request } => {
            boxed(|| state.api.resolve_retained_download(request))
                .await
                .map(Box::new)
                .map(RpcOutcome::DownloadLocation)
        }
        RpcCommand::ListModelDownloads => boxed(|| models::list_model_downloads(state))
            .await
            .map(Box::new)
            .map(RpcOutcome::DownloadList),
        RpcCommand::ResumePartialDownload {
            model_id,
            recovery_token,
        } => boxed(|| models::resume_partial_download(state, &model_id, &recovery_token))
            .await
            .map(Box::new)
            .map(RpcOutcome::PartialDownload),
        RpcCommand::LookupModel { model_id } => boxed(|| models::lookup_model(state, &model_id))
            .await
            .map(RpcOutcome::ModelLookup),
        RpcCommand::GetModels => boxed(|| models::get_models(state))
            .await
            .map(Box::new)
            .map(RpcOutcome::Models),
        RpcCommand::SearchCatalog {
            query,
            limit,
            offset,
        } => boxed(|| models::search_models_fts(state, &query, limit, offset))
            .await
            .map(Box::new)
            .map(RpcOutcome::CatalogSearch),
        RpcCommand::RefreshModelIndex => boxed(|| models::refresh_model_index(state))
            .await
            .map(RpcOutcome::ModelIndexRefresh),
        RpcCommand::ListLibraryVolumes => boxed(|| state.api.list_library_volumes())
            .await
            .map(crate::contract::LibraryVolumesOutcome::new)
            .map(Box::new)
            .map(RpcOutcome::LibraryVolumes),
        RpcCommand::RegisterLibraryVolume {
            path,
            label,
            take_over,
        } => boxed(|| {
            state
                .api
                .register_library_volume(std::path::Path::new(&path), label, take_over)
        })
        .await
        .map(crate::contract::RegisterLibraryVolumeOutcome::new)
        .map(Box::new)
        .map(RpcOutcome::RegisterLibraryVolume),
        RpcCommand::CheckLibraryVolume { path } => {
            // It only reads, for as long as the drive takes; closing Pumas
            // does not wait for it.
            let shutdown = state.shutdown_request.clone();
            let checked = async {
                tokio::select! {
                    biased;
                    _ = shutdown.requested() => {
                        Ok(pumas_library::model_library::CheckVolumeOutcome::Refused {
                            code: pumas_library::model_library::VolumeRefusalCode::VolumeOffline,
                            reason: "Pumas is closing".into(),
                        })
                    }
                    checked = state.api.check_library_volume(std::path::Path::new(&path)) => checked,
                }
            };
            boxed(|| checked)
                .await
                .map(crate::contract::CheckLibraryVolumeOutcome::new)
                .map(RpcOutcome::CheckLibraryVolume)
        }
        RpcCommand::UnregisterLibraryVolume { volume_id } => {
            boxed(|| state.api.unregister_library_volume(&volume_id))
                .await
                .map(crate::contract::UnregisterLibraryVolumeOutcome::new)
                .map(RpcOutcome::UnregisterLibraryVolume)
        }
        RpcCommand::MoveModelToVolume {
            model_id,
            volume_id,
        } => boxed(|| state.api.move_model_to_volume(&model_id, &volume_id))
            .await
            .map(crate::contract::ModelMoveRequestOutcome::new)
            .map(Box::new)
            .map(RpcOutcome::ModelMove),
        RpcCommand::CancelModelMove { model_id } => {
            boxed(|| state.api.cancel_model_move(&model_id))
                .await
                .map(crate::contract::ModelMoveRequestOutcome::new)
                .map(Box::new)
                .map(RpcOutcome::ModelMove)
        }
        RpcCommand::FindLibraryVolumes => boxed(|| state.api.find_library_volumes())
            .await
            .map(crate::contract::LibraryVolumesOutcome::new)
            .map(Box::new)
            .map(RpcOutcome::LibraryVolumes),
        RpcCommand::OpenFoundLibraryVolume { found_id } => {
            // A drive that hangs may take minutes; closing Pumas does not
            // wait for it. Nothing is lost: the look only reads.
            let shutdown = state.shutdown_request.clone();
            let opened = async {
                tokio::select! {
                    biased;
                    _ = shutdown.requested() => {
                        Ok(pumas_library::model_library::OpenFoundVolumeOutcome::Refused {
                            code: pumas_library::model_library::FoundVolumeCode::SearchOff,
                            reason: "Pumas is closing".into(),
                        })
                    }
                    opened = state.api.open_found_library_volume(&found_id) => opened,
                }
            };
            boxed(|| opened)
                .await
                .map(crate::contract::OpenFoundLibraryVolumeOutcome::new)
                .map(Box::new)
                .map(RpcOutcome::OpenFoundLibraryVolume)
        }
        RpcCommand::ForgetLibraryVolume {
            volume_id,
            confirmation,
        } => boxed(|| state.api.forget_library_volume(&volume_id, confirmation))
            .await
            .map(crate::contract::ForgetLibraryVolumeOutcome::new)
            .map(RpcOutcome::ForgetLibraryVolume),
        RpcCommand::ChooseLibraryVolumeRecords { volume_id, keep } => {
            boxed(|| state.api.choose_library_volume_records(&volume_id, keep))
                .await
                .map(crate::contract::ChooseLibraryVolumeRecordsOutcome::new)
                .map(RpcOutcome::ChooseLibraryVolumeRecords)
        }
        RpcCommand::DismissFoundLibraryVolume {
            found_id,
            dismissed,
        } => boxed(|| state.api.dismiss_found_library_volume(&found_id, dismissed))
            .await
            .map(crate::contract::DismissFoundLibraryVolumeOutcome::new)
            .map(Box::new)
            .map(RpcOutcome::DismissFoundLibraryVolume),
        RpcCommand::CheckLibraryConsistency => boxed(|| state.api.check_library_consistency())
            .await
            .map(Box::new)
            .map(RpcOutcome::LibraryConsistency),
        RpcCommand::RepairLibraryConsistency { dry_run } => {
            boxed(|| state.api.repair_library_consistency(dry_run))
                .await
                .map(Box::new)
                .map(RpcOutcome::LibraryConsistency)
        }
        RpcCommand::IntentQueryModels { requirement } => {
            boxed(|| intent::query_models(state, &requirement))
                .await
                .map(Box::new)
                .map(RpcOutcome::IntentQueryModels)
        }
        RpcCommand::IntentGetModel { requirement } => {
            boxed(|| intent::get_model(state, &requirement))
                .await
                .map(Box::new)
                .map(RpcOutcome::IntentGetModel)
        }
        RpcCommand::IntentGetModelStatus { requirement } => {
            boxed(|| intent::get_model_status(state, &requirement))
                .await
                .map(Box::new)
                .map(RpcOutcome::IntentGetModelStatus)
        }
        RpcCommand::IntentEnsureModel { request } => {
            boxed(|| intent::ensure_model(state, &request))
                .await
                .map(Box::new)
                .map(RpcOutcome::IntentEnsureModel)
        }
        RpcCommand::IntentReleaseModel { reference } => {
            boxed(|| intent::release_model(state, &reference))
                .await
                .map(RpcOutcome::IntentReleaseModel)
        }
        RpcCommand::IntentGetEnsureStatus { reference } => {
            boxed(|| intent::get_ensure_status(state, &reference))
                .await
                .map(Box::new)
                .map(RpcOutcome::IntentGetEnsureStatus)
        }
        RpcCommand::IntentListDeclarations => boxed(|| intent::list_declarations(state))
            .await
            .map(Box::new)
            .map(RpcOutcome::IntentListDeclarations),
        RpcCommand::GetHfDownloadDetails { repo_id, quants } => {
            boxed(|| models::get_hf_download_details(state, &repo_id, &quants))
                .await
                .map(Box::new)
                .map(RpcOutcome::HfDownloadDetails)
        }
        RpcCommand::UpdateInferenceSettings { model_id, settings } => {
            boxed(|| models::update_inference_settings(state, &model_id, settings))
                .await
                .map(RpcOutcome::UpdateInferenceSettings)
        }
        #[cfg(feature = "inference-plugins")]
        RpcCommand::CheckVersionDependencies { app_id, tag } => {
            boxed(|| versions::check_version_dependencies(state, &app_id, &tag))
                .await
                .map(RpcOutcome::CheckVersionDependencies)
        }
        #[cfg(feature = "inference-plugins")]
        RpcCommand::GetReleaseDependencies { app_id, tag } => {
            boxed(|| versions::get_release_dependencies(state, &app_id, &tag))
                .await
                .map(RpcOutcome::GetReleaseDependencies)
        }
        #[cfg(feature = "inference-plugins")]
        RpcCommand::InstallVersionDependencies { app_id, tag } => {
            boxed(|| versions::install_version_dependencies(state, &app_id, &tag))
                .await
                .map(RpcOutcome::InstallVersionDependencies)
        }
        #[cfg(feature = "inference-plugins")]
        RpcCommand::InstallVersion {
            app_id,
            tag,
            preview_id,
        } => boxed(|| versions::install_version(state, &app_id, &tag, preview_id.as_deref()))
            .await
            .map(RpcOutcome::InstallVersion),
        #[cfg(feature = "inference-plugins")]
        RpcCommand::GetRuntimeProviders => Ok(RpcOutcome::RuntimeProviders(
            boxed(|| runtime_profiles::get_runtime_providers(state)).await,
        )),
        #[cfg(feature = "inference-plugins")]
        RpcCommand::ListRuntimeInstalls => boxed(|| versions::list_runtime_installs(state))
            .await
            .map(RpcOutcome::RuntimeInstalls),
        #[cfg(feature = "inference-plugins")]
        RpcCommand::DismissRuntimeInstallFailure { app_id, started_at } => {
            boxed(|| versions::dismiss_runtime_install_failure(state, &app_id, &started_at))
                .await
                .map(RpcOutcome::RuntimeInstallFailureDismissed)
        }
        #[cfg(feature = "inference-plugins")]
        RpcCommand::GetModelRunOptions { model_id, draft } => {
            boxed(|| state.api.get_model_run_options_for_draft(&model_id, draft))
                .await
                .map(|options| {
                    RpcOutcome::ModelRunOptions(Box::new(
                        crate::contract::ModelRunOptionsOutcome::new(options),
                    ))
                })
        }
        #[cfg(feature = "inference-plugins")]
        RpcCommand::GetTorchRuntimeOptions => {
            let vm = boxed(|| require_version_manager(state, "torch")).await?;
            let options = boxed(|| vm.torch_runtime_options()).await?;
            Ok(RpcOutcome::TorchRuntimeOptions(options.try_into()?))
        }
        #[cfg(feature = "inference-plugins")]
        RpcCommand::GetTorchReleaseOptions { tag } => {
            let vm = boxed(|| require_version_manager(state, "torch")).await?;
            let discovery = boxed(|| vm.discover_torch_release_options(&tag))
                .await
                .map_err(|error| {
                    warn!(%error, "Torch release-options discovery failed");
                    error
                })?;
            let outcome = discovery.try_into().map_err(|error| {
                warn!(%error, "Torch release-options contract projection failed");
                error
            })?;
            Ok(RpcOutcome::TorchReleaseOptions(outcome))
        }
        #[cfg(feature = "inference-plugins")]
        RpcCommand::PreviewTorchRuntime {
            tag,
            build,
            python,
            adapter,
            verified_versions,
        } => {
            let vm = boxed(|| require_version_manager(state, "torch")).await?;
            let preview = boxed(|| {
                vm.preview_torch_runtime_with_verified_versions(
                    &tag,
                    &build,
                    &python,
                    &adapter,
                    verified_versions,
                )
            })
            .await?;
            Ok(RpcOutcome::TorchRuntimePreview(preview.try_into()?))
        }
        #[cfg(feature = "inference-plugins")]
        RpcCommand::GetTorchRuntimeProbe { tag } => {
            let vm = boxed(|| require_version_manager(state, "torch")).await?;
            let report = boxed(|| vm.torch_installed_probe_report(&tag)).await?;
            Ok(RpcOutcome::TorchRuntimeProbe(report.into()))
        }
        #[cfg(feature = "inference-plugins")]
        RpcCommand::TrialTorchRuntime { tag, profile_id } => {
            boxed(|| versions::trial_torch_runtime(state, &tag, profile_id))
                .await
                .map(RpcOutcome::TorchRuntimeTrial)
        }
        #[cfg(feature = "inference-plugins")]
        RpcCommand::FindTorchAlternatives { tag, build, python } => {
            let vm = boxed(|| require_version_manager(state, "torch")).await?;
            let discovery = boxed(|| vm.discover_torch_alternatives(&tag, &build, &python)).await?;
            Ok(RpcOutcome::TorchAlternatives(discovery.try_into()?))
        }
        #[cfg(feature = "inference-plugins")]
        RpcCommand::StopRuntimeProfileIfGeneration {
            profile_id,
            generation,
        } => {
            let stopped = boxed(|| {
                state
                    .api
                    .stop_runtime_profile_if_generation(profile_id, generation)
            })
            .await?;
            Ok(RpcOutcome::RuntimeProfileGenerationStop(
                crate::contract::StopRuntimeProfileGenerationOutcome {
                    success: true,
                    stopped,
                },
            ))
        }
        #[cfg(feature = "inference-plugins")]
        RpcCommand::SetDefaultVersion { app_id, tag } => {
            boxed(|| versions::set_default_version(state, &app_id, tag.as_deref()))
                .await
                .map(RpcOutcome::SetDefaultVersion)
        }
        RpcCommand::UpdateModelNotes { model_id, notes } => {
            boxed(|| models::update_model_notes(state, &model_id, notes))
                .await
                .map(RpcOutcome::UpdateModelNotes)
        }
        RpcCommand::SetModelCategory { model_id, category } => {
            boxed(|| state.api.set_model_category(&model_id, category))
                .await
                .map(|recorded| {
                    RpcOutcome::ModelCategory(crate::contract::ModelCategoryOutcome::new(
                        &model_id, recorded,
                    ))
                })
        }
        #[cfg(feature = "inference-plugins")]
        RpcCommand::Legacy { method, params } if method == "get_version_status" => {
            boxed(|| versions::get_version_status(state, &params))
                .await
                .map(RpcOutcome::VersionStatus)
        }
        #[cfg(feature = "inference-plugins")]
        RpcCommand::Legacy { method, params } if method == "get_version_info" => {
            boxed(|| versions::get_version_info(state, &params))
                .await
                .map(RpcOutcome::VersionInfo)
        }
        #[cfg(feature = "inference-plugins")]
        RpcCommand::Legacy { method, params } if method == "cancel_installation" => {
            boxed(|| versions::cancel_installation(state, &params))
                .await
                .map(RpcOutcome::CancelInstallation)
        }
        #[cfg(feature = "inference-plugins")]
        RpcCommand::Legacy { method, params } if method == "remove_version" => {
            boxed(|| versions::remove_version(state, &params))
                .await
                .map(RpcOutcome::RemoveVersion)
        }
        #[cfg(feature = "inference-plugins")]
        RpcCommand::IsTorchRunning => boxed(|| process::is_torch_running(state))
            .await
            .map(RpcOutcome::RuntimeRunning),
        #[cfg(feature = "inference-plugins")]
        RpcCommand::StopTorch => boxed(|| process::stop_torch(state))
            .await
            .map(RpcOutcome::RuntimeStop),
        #[cfg(feature = "inference-plugins")]
        RpcCommand::LaunchTorch => boxed(|| process::launch_torch(state))
            .await
            .map(RpcOutcome::RuntimeLaunch),
        #[cfg(feature = "inference-plugins")]
        RpcCommand::SwitchVersion { app_id, tag } => {
            boxed(|| versions::switch_version(state, &app_id, &tag))
                .await
                .map(RpcOutcome::SwitchVersion)
        }
        #[cfg(feature = "inference-plugins")]
        RpcCommand::Legacy { method, params } if method == "get_installation_progress" => {
            boxed(|| versions::get_installation_progress(state, &params))
                .await
                .map(|value| RpcOutcome::InstallationProgress(Box::new(value)))
        }
        #[cfg(feature = "inference-plugins")]
        RpcCommand::Legacy { method, params } if method == "validate_installations" => {
            boxed(|| versions::validate_installations(state, &params))
                .await
                .map(RpcOutcome::ValidateInstallations)
        }
        #[cfg(feature = "inference-plugins")]
        RpcCommand::Legacy { method, params } if method == "get_available_versions" => {
            boxed(|| versions::get_available_versions(state, &params))
                .await
                .map(RpcOutcome::AvailableVersions)
        }
        #[cfg(feature = "inference-plugins")]
        RpcCommand::Legacy { method, params } if method == "get_github_cache_status" => {
            boxed(|| versions::get_github_cache_status(state, &params))
                .await
                .map(RpcOutcome::GithubCacheStatus)
        }
        #[cfg(feature = "inference-plugins")]
        RpcCommand::Legacy { method, params } if method == "get_installed_versions" => {
            boxed(|| versions::get_installed_versions(state, &params))
                .await
                .map(RpcOutcome::InstalledVersions)
        }
        #[cfg(feature = "inference-plugins")]
        RpcCommand::Legacy { method, params } if method == "get_active_version" => {
            boxed(|| versions::get_active_version(state, &params))
                .await
                .map(RpcOutcome::SelectedVersion)
        }
        #[cfg(feature = "inference-plugins")]
        RpcCommand::Legacy { method, params } if method == "get_default_version" => {
            boxed(|| versions::get_default_version(state, &params))
                .await
                .map(RpcOutcome::SelectedVersion)
        }
        RpcCommand::Legacy { method, params } if method == "get_library_model_metadata" => {
            boxed(|| models::get_library_model_metadata(state, &params))
                .await
                .map(Box::new)
                .map(RpcOutcome::LibraryModelMetadata)
        }
        RpcCommand::Legacy { method, params } if method == "get_inference_settings" => {
            boxed(|| models::get_inference_settings(state, &params))
                .await
                .map(Box::new)
                .map(RpcOutcome::InferenceSettings)
        }
        RpcCommand::Legacy { method, params } => {
            return boxed(|| dispatch_method(state, &method, &params))
                .await
                .map(RpcOutcome::Legacy);
        }
    };
    result.map_err(RpcDispatchError::Domain)
}

#[cfg(all(test, not(feature = "s3")))]
#[tokio::test]
async fn source_commands_report_unavailable_without_s3_feature() {
    let root = tempfile::TempDir::new().unwrap();
    let state = test_support::build_test_app_state(root.path()).await;
    let id = "c3f7d104-1234-4321-abcd-aaaaaaaaaaaa";
    let bundle = serde_json::json!({"operation_id":id,"endpoint":"https://source.invalid","region":"fixture-region","bucket":"fixture-bucket","addressing":"path","primary_logical_path":"weights.gguf","family":"fixture","official_name":"Fixture",
        "files":[{"key":"weights","version_id":"v1","logical_path":"weights.gguf","sha256":"a".repeat(64)}, {"key":"data","version_id":"v2","logical_path":"data.json","sha256":"b".repeat(64)}]});
    let observed = dispatch_admitted_command(
        &state,
        RpcCommand::GetS3ModelBundleImport { operation_id: None },
    )
    .await
    .ok()
    .unwrap()
    .into_value()
    .unwrap();
    assert_eq!(
        observed,
        serde_json::json!({"outcome":{"status":"unavailable"},"bundle_progress":null})
    );
    let discovery = serde_json::json!({"operation_id":id,"endpoint":"https://source.invalid","region":"fixture-region","bucket":"fixture-bucket","addressing":"path","prefix":"models/","timeout_ms":1000});
    for command in [
        RpcCommand::StartS3PrefixDiscovery { request: serde_json::from_value(discovery.clone()).unwrap() },
        RpcCommand::StartAuthenticatedS3PrefixDiscovery { request: serde_json::from_value(serde_json::json!({"source":discovery,"credentials":{"access_key_id":"synthetic-disabled-key","secret_access_key":"synthetic-disabled-secret","session_token":null}})).unwrap() },
        RpcCommand::GetS3PrefixDiscovery { operation_id: Some(id.into()) },
        RpcCommand::CancelS3PrefixDiscovery { operation_id: id.into() },
        RpcCommand::StartS3PrefixImport { request: Box::new(serde_json::from_value(serde_json::json!({"operation_id":id,"uri":"s3://fixture-bucket/models/","family":"fixture","official_name":"Fixture"})).unwrap()) },
        RpcCommand::StartS3SourceImport { request: Box::new(serde_json::from_value(serde_json::json!({"operation_id":id,"source_id":id,"family":"fixture","official_name":"Fixture"})).unwrap()) },
        RpcCommand::StartS3ModelBundleImport {request:serde_json::from_value(bundle.clone()).unwrap()},
        RpcCommand::StartAuthenticatedS3ModelBundleImport {request:serde_json::from_value(serde_json::json!({"source":bundle,"credentials":{"access_key_id":"synthetic-disabled-key","secret_access_key":"synthetic-disabled-secret"}})).unwrap()},

        RpcCommand::StartAuthenticatedS3ModelImport { request: serde_json::from_value(serde_json::json!({
            "source": {"operation_id": id, "endpoint":"https://source.invalid","region":"fixture-region","bucket":"fixture-bucket","addressing":"path","key":"models/weights.gguf","version_id":"desktop-v1","filename":"weights.gguf","sha256":"a".repeat(64),"family":"fixture","official_name":"Fixture"},
            "credentials":{"access_key_id":"synthetic-disabled-key","secret_access_key":"synthetic-disabled-secret","session_token":null}
        })).unwrap() },
        RpcCommand::GetS3ModelImport { operation_id: None },
        RpcCommand::CancelS3ModelImport { operation_id: id.into() },
        RpcCommand::StartS3ModelImport { request: serde_json::from_value(serde_json::json!({
            "operation_id": id, "endpoint": "https://source.invalid", "region": "fixture-region",
            "bucket": "fixture-bucket", "addressing": "path", "key": "models/weights.gguf",
            "version_id": "exact-version", "filename": "weights.gguf", "sha256": "a".repeat(64),
            "family": "fixture", "official_name": "Fixture GGUF"
        })).unwrap() },
    ] {
        let Ok(outcome) = dispatch_admitted_command(&state, command).await else {
            panic!("unsupported source command must return a typed outcome");
        };
        let result = outcome.into_value().unwrap();
        match result["outcome"].as_object() {
            Some(_) => {
                assert_eq!(result["accepted"], false);
                assert_eq!(result["outcome"]["status"], "unavailable");
            }
            None => assert_eq!(result["status"], "unavailable"),
        }
    }
    assert!(state
        .api
        .acquisition()
        .store()
        .acquisitions()
        .unwrap()
        .is_empty());
    state.api.shutdown_intent().await.unwrap();
    state.api.shutdown_downloads().await.unwrap();
    state.api.shutdown_acquisition().await.unwrap();
}

fn shutdown_result(state: &AppState) -> pumas_library::Result<RpcOutcome> {
    state.shutdown_request.request();
    Ok(RpcOutcome::Shutdown(ShutdownOutcome::acknowledged()))
}

fn diagnostic_method(method: &str) -> &'static str {
    match method {
        "get_model_download_status" => "get_model_download_status",
        "health_check" => "health_check",
        "shutdown" => "shutdown",
        "set_hf_token" => "set_hf_token",
        "set_github_token" => "set_github_token",
        "open_path" => "open_path",
        "open_url" => "open_url",
        _ => "other_or_unsupported",
    }
}

fn diagnostic_request_id(id: Option<&Value>) -> Option<u64> {
    id.and_then(Value::as_u64)
}

fn public_error_event(error: PublicError) -> String {
    json!({
        "error": error.message,
        "error_code": error.code,
        "error_class": error.class,
    })
    .to_string()
}

struct ModelLibraryUpdateStreamState {
    subscriber: pumas_library::model_library::ModelLibraryUpdateSubscriber,
    cursor: String,
    pending_notification: Option<ModelLibraryUpdateNotification>,
}

struct ModelDownloadUpdateStreamState {
    state: Arc<AppState>,
    receiver: broadcast::Receiver<ModelDownloadUpdateNotification>,
    pending_notification: Option<ModelDownloadUpdateNotification>,
}

async fn next_model_library_update_event(
    mut state: ModelLibraryUpdateStreamState,
) -> Option<(Result<Event, Infallible>, ModelLibraryUpdateStreamState)> {
    if let Some(notification) = state.pending_notification.take() {
        let event = model_library_update_sse_event(&notification);
        return Some((Ok(event), state));
    }

    match state.subscriber.next_event().await {
        Ok(update) => {
            state.cursor = update.cursor.clone();
            let notification = ModelLibraryUpdateNotification {
                cursor: update.cursor.clone(),
                events: vec![update],
                stale_cursor: false,
                snapshot_required: false,
            };
            let event = model_library_update_sse_event(&notification);
            Some((Ok(event), state))
        }
        Err(error) => {
            let public_error = PublicError::from(&error);
            warn!(
                cursor = %state.cursor,
                error_code = public_error.code,
                error_class = public_error.class.as_str(),
                "model-library update stream ended"
            );
            None
        }
    }
}

fn model_library_update_sse_event(notification: &ModelLibraryUpdateNotification) -> Event {
    match serde_json::to_string(notification) {
        Ok(payload) => Event::default().event("model-library-update").data(payload),
        Err(_) => Event::default()
            .event("model-library-error")
            .data(public_error_event(PublicError::internal())),
    }
}

async fn next_model_download_update_event(
    mut state: ModelDownloadUpdateStreamState,
) -> Option<(Result<Event, Infallible>, ModelDownloadUpdateStreamState)> {
    if let Some(notification) = state.pending_notification.take() {
        let event = model_download_update_sse_event(&notification);
        return Some((Ok(event), state));
    }

    match state.receiver.recv().await {
        Ok(notification) => {
            let event = model_download_update_sse_event(&notification);
            Some((Ok(event), state))
        }
        Err(broadcast::error::RecvError::Lagged(_)) => {
            let notification = state.state.api.hf_download_notification_since(None).await;
            let event = model_download_update_sse_event(&notification);
            Some((Ok(event), state))
        }
        Err(broadcast::error::RecvError::Closed) => None,
    }
}

fn model_download_update_sse_event(notification: &ModelDownloadUpdateNotification) -> Event {
    match crate::contract::project_download_notification(notification)
        .and_then(|outcome| serde_json::to_string(&outcome).map_err(Into::into))
    {
        Ok(payload) => Event::default()
            .event("model-download-update")
            .data(payload),
        Err(_) => Event::default()
            .event("model-download-error")
            .data(public_error_event(PublicError::internal())),
    }
}

#[cfg(feature = "inference-plugins")]
struct RuntimeProfileUpdateStreamState {
    receiver: broadcast::Receiver<RuntimeProfileUpdateFeed>,
    pending_feed: Option<RuntimeProfileUpdateFeed>,
}

#[cfg(feature = "inference-plugins")]
struct ServingStatusUpdateStreamState {
    receiver: broadcast::Receiver<ServingStatusUpdateFeed>,
    pending_feed: Option<ServingStatusUpdateFeed>,
}

struct StatusTelemetryUpdateStreamState {
    state: Arc<AppState>,
    receiver: broadcast::Receiver<StatusTelemetryUpdateNotification>,
    pending_notification: Option<StatusTelemetryUpdateNotification>,
}

async fn build_status_telemetry_update_stream_state(
    state: Arc<AppState>,
    cursor: Option<String>,
) -> pumas_library::Result<StatusTelemetryUpdateStreamState> {
    let receiver = state.api.subscribe_status_telemetry_updates();
    let snapshot = state.api.get_status_telemetry_snapshot().await?;
    let pending_notification = state
        .api
        .status_telemetry_notification_since(cursor.as_deref(), snapshot);

    Ok(StatusTelemetryUpdateStreamState {
        state,
        receiver,
        pending_notification,
    })
}

async fn next_status_telemetry_update_event(
    mut state: StatusTelemetryUpdateStreamState,
) -> Option<(Result<Event, Infallible>, StatusTelemetryUpdateStreamState)> {
    if let Some(notification) = state.pending_notification.take() {
        let event = status_telemetry_update_sse_event(&notification);
        return Some((Ok(event), state));
    }

    match state.receiver.recv().await {
        Ok(notification) => {
            let event = status_telemetry_update_sse_event(&notification);
            Some((Ok(event), state))
        }
        Err(broadcast::error::RecvError::Lagged(_)) => {
            match state.state.api.get_status_telemetry_snapshot().await {
                Ok(snapshot) => {
                    let notification = StatusTelemetryUpdateNotification {
                        cursor: snapshot.cursor.clone(),
                        snapshot,
                        stale_cursor: true,
                        snapshot_required: true,
                    };
                    let event = status_telemetry_update_sse_event(&notification);
                    Some((Ok(event), state))
                }
                Err(error) => {
                    let public_error = PublicError::from(&error);
                    warn!(
                        error_code = public_error.code,
                        error_class = public_error.class.as_str(),
                        "status telemetry refresh after lag failed"
                    );
                    None
                }
            }
        }
        Err(broadcast::error::RecvError::Closed) => None,
    }
}

fn status_telemetry_update_sse_event(notification: &StatusTelemetryUpdateNotification) -> Event {
    match serde_json::to_string(notification) {
        Ok(payload) => Event::default()
            .event("status-telemetry-update")
            .data(payload),
        Err(_) => Event::default()
            .event("status-telemetry-error")
            .data(public_error_event(PublicError::internal())),
    }
}

#[cfg(feature = "inference-plugins")]
async fn next_runtime_profile_update_event(
    mut state: RuntimeProfileUpdateStreamState,
) -> Option<(Result<Event, Infallible>, RuntimeProfileUpdateStreamState)> {
    if let Some(feed) = state.pending_feed.take() {
        let event = runtime_profile_update_sse_event(&feed);
        return Some((Ok(event), state));
    }

    match state.receiver.recv().await {
        Ok(feed) => {
            let event = runtime_profile_update_sse_event(&feed);
            Some((Ok(event), state))
        }
        Err(broadcast::error::RecvError::Lagged(_)) => {
            let feed =
                RuntimeProfileUpdateFeed::snapshot_required("runtime-profiles:0".to_string());
            let event = runtime_profile_update_sse_event(&feed);
            Some((Ok(event), state))
        }
        Err(broadcast::error::RecvError::Closed) => None,
    }
}

#[cfg(feature = "inference-plugins")]
fn runtime_profile_update_sse_event(feed: &RuntimeProfileUpdateFeed) -> Event {
    match serde_json::to_string(feed) {
        Ok(payload) => Event::default()
            .event("runtime-profile-update")
            .data(payload),
        Err(_) => Event::default()
            .event("runtime-profile-error")
            .data(public_error_event(PublicError::internal())),
    }
}

#[cfg(feature = "inference-plugins")]
async fn next_serving_status_update_event(
    mut state: ServingStatusUpdateStreamState,
) -> Option<(Result<Event, Infallible>, ServingStatusUpdateStreamState)> {
    if let Some(feed) = state.pending_feed.take() {
        let event = serving_status_update_sse_event(&feed);
        return Some((Ok(event), state));
    }

    match state.receiver.recv().await {
        Ok(feed) => {
            let event = serving_status_update_sse_event(&feed);
            Some((Ok(event), state))
        }
        Err(broadcast::error::RecvError::Lagged(_)) => {
            let feed = ServingStatusUpdateFeed::snapshot_required("serving:0".to_string());
            let event = serving_status_update_sse_event(&feed);
            Some((Ok(event), state))
        }
        Err(broadcast::error::RecvError::Closed) => None,
    }
}

#[cfg(feature = "inference-plugins")]
fn serving_status_update_sse_event(feed: &ServingStatusUpdateFeed) -> Event {
    match serde_json::to_string(feed) {
        Ok(payload) => Event::default()
            .event("serving-status-update")
            .data(payload),
        Err(_) => Event::default()
            .event("serving-status-error")
            .data(public_error_event(PublicError::internal())),
    }
}

// ============================================================================
// Method dispatcher
// ============================================================================

/// Dispatch a method call to the appropriate domain handler.
async fn dispatch_method(
    state: &AppState,
    method: &str,
    params: &Value,
) -> Result<Value, RpcDispatchError> {
    let result: pumas_library::Result<Value> = match method {
        // Local Runtime Profiles
        #[cfg(feature = "inference-plugins")]
        "get_runtime_profiles_snapshot" => {
            boxed(|| runtime_profiles::get_runtime_profiles_snapshot(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "list_runtime_profile_updates_since" => {
            boxed(|| runtime_profiles::list_runtime_profile_updates_since(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "upsert_runtime_profile" => {
            boxed(|| runtime_profiles::upsert_runtime_profile(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "delete_runtime_profile" => {
            boxed(|| runtime_profiles::delete_runtime_profile(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "set_model_runtime_route" => {
            boxed(|| runtime_profiles::set_model_runtime_route(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "clear_model_runtime_route" => {
            boxed(|| runtime_profiles::clear_model_runtime_route(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "launch_runtime_profile" => {
            boxed(|| runtime_profiles::launch_runtime_profile(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "stop_runtime_profile" => {
            boxed(|| runtime_profiles::stop_runtime_profile(state, params)).await
        }

        // User-Directed Serving
        #[cfg(feature = "inference-plugins")]
        "get_serving_status" => boxed(|| serving::get_serving_status(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "list_serving_status_updates_since" => {
            boxed(|| serving::list_serving_status_updates_since(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "validate_model_serving_config" => {
            boxed(|| serving::validate_model_serving_config(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "serve_model" => boxed(|| serving::serve_model(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "unserve_model" => boxed(|| serving::unserve_model(state, params)).await,

        // Version Management
        #[cfg(feature = "inference-plugins")]
        "get_release_size_info" => boxed(|| versions::get_release_size_info(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "get_release_size_breakdown" => {
            boxed(|| versions::get_release_size_breakdown(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "calculate_release_size" => boxed(|| versions::calculate_release_size(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "calculate_all_release_sizes" => {
            boxed(|| versions::calculate_all_release_sizes(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "has_background_fetch_completed" => {
            boxed(|| versions::has_background_fetch_completed(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "reset_background_fetch_flag" => {
            boxed(|| versions::reset_background_fetch_flag(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "get_version_repair" => boxed(|| versions::get_version_repair(state, params))
            .await
            .and_then(|outcome| Ok(serde_json::to_value(outcome)?)),
        #[cfg(feature = "inference-plugins")]
        "repair_version" => boxed(|| versions::repair_version(state, params))
            .await
            .and_then(|outcome| Ok(serde_json::to_value(outcome)?)),

        // Model Library
        "import_model" => boxed(|| models::import_model(state, params)).await,
        "search_hf_models" => boxed(|| models::search_hf_models(state, params)).await,
        "get_hf_cache_settings" => boxed(|| models::get_hf_cache_settings(state)).await,
        "set_hf_cache_settings" => boxed(|| models::set_hf_cache_settings(state, params)).await,
        "get_card_media_settings" => boxed(|| models::get_card_media_settings(state)).await,
        "set_card_media_settings" => boxed(|| models::set_card_media_settings(state, params)).await,
        "get_related_models" => boxed(|| models::get_related_models(state, params)).await,
        "import_batch" => boxed(|| models::import_batch(state, params)).await,
        "import_external_diffusers_directory" => {
            boxed(|| models::import_external_diffusers_directory(state, params)).await
        }
        "classify_model_import_paths" => {
            boxed(|| models::classify_model_import_paths(state, params)).await
        }
        "plan_model_import" => boxed(|| models::plan_model_import(state, params)).await,
        "start_source_import" => boxed(|| models::start_source_import(state, params)).await,
        "reidentify_imported_models" => {
            boxed(|| models::reidentify_imported_models(state, params)).await
        }
        "get_source_lookup_status" => {
            boxed(|| models::get_source_lookup_status(state, params)).await
        }
        "lookup_hf_metadata_for_file" => {
            boxed(|| models::lookup_hf_metadata_for_file(state, params)).await
        }
        "lookup_hf_metadata_for_bundle_directory" => {
            boxed(|| models::lookup_hf_metadata_for_bundle_directory(state, params)).await
        }
        "detect_sharded_sets" => boxed(|| models::detect_sharded_sets(state, params)).await,
        "validate_file_type" => boxed(|| models::validate_file_type(state, params)).await,
        "get_embedded_metadata" => boxed(|| models::get_embedded_metadata(state, params)).await,
        "resolve_model_execution_descriptor" => {
            boxed(|| models::resolve_model_execution_descriptor(state, params)).await
        }
        "resolve_model_artifact_load_target" => {
            boxed(|| models::resolve_model_artifact_load_target(state, params)).await
        }
        "resolve_model_package_facts" => {
            boxed(|| models::resolve_model_package_facts(state, params)).await
        }
        "list_model_library_updates_since" => {
            boxed(|| models::list_model_library_updates_since(state, params)).await
        }
        "resolve_model_package_facts_summary" => {
            boxed(|| models::resolve_model_package_facts_summary(state, params)).await
        }
        "model_package_facts_summary_snapshot" => {
            boxed(|| models::model_package_facts_summary_snapshot(state, params)).await
        }
        "resolve_pumas_model_ref" => boxed(|| models::resolve_pumas_model_ref(state, params)).await,
        "refetch_model_metadata_from_hf" => {
            boxed(|| models::refetch_model_metadata_from_hf(state, params)).await
        }
        "get_model_documents" => boxed(|| models::get_model_documents(state, params)).await,
        "get_model_prepared_files" => {
            boxed(|| models::get_model_prepared_files(state, params)).await
        }
        "remove_model_prepared_files" => {
            boxed(|| models::remove_model_prepared_files(state, params)).await
        }
        "backfill_model_companion_files" => {
            boxed(|| models::backfill_model_companion_files(state, params)).await
        }
        "backfill_library_companion_files" => {
            boxed(|| models::backfill_library_companion_files(state, params)).await
        }
        "adopt_orphan_models" => boxed(|| models::adopt_orphan_models(state, params)).await,
        "import_model_in_place" => boxed(|| models::import_model_in_place(state, params)).await,
        "scan_shared_storage" => boxed(|| models::scan_shared_storage(state, params)).await,

        // Inference Settings
        "resolve_model_dependency_requirements" => {
            boxed(|| models::resolve_model_dependency_requirements(state, params)).await
        }
        "audit_dependency_pin_compliance" => {
            boxed(|| models::audit_dependency_pin_compliance(state, params)).await
        }
        "list_models_needing_review" => {
            boxed(|| models::list_models_needing_review(state, params)).await
        }
        "submit_model_review" => boxed(|| models::submit_model_review(state, params)).await,
        "reset_model_review" => boxed(|| models::reset_model_review(state, params)).await,
        "generate_model_migration_dry_run_report" => {
            boxed(|| models::generate_model_migration_dry_run_report(state, params)).await
        }
        "execute_model_migration" => boxed(|| models::execute_model_migration(state, params)).await,
        "list_model_migration_reports" => {
            boxed(|| models::list_model_migration_reports(state, params)).await
        }
        "delete_model_migration_report" => {
            boxed(|| models::delete_model_migration_report(state, params)).await
        }
        "prune_model_migration_reports" => {
            boxed(|| models::prune_model_migration_reports(state, params)).await
        }

        // Process Management
        #[cfg(feature = "inference-plugins")]
        "open_active_install" => boxed(|| process::open_active_install(state, params)).await,

        // The removed local Ollama
        #[cfg(feature = "inference-plugins")]
        "get_local_ollama_removal" => {
            boxed(|| local_ollama::get_local_ollama_removal(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "accept_local_ollama_proposal" => {
            boxed(|| local_ollama::accept_local_ollama_proposal(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "acknowledge_local_ollama_removal" => {
            boxed(|| local_ollama::acknowledge_local_ollama_removal(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "remove_local_ollama_versions" => {
            boxed(|| local_ollama::remove_local_ollama_versions(state, params)).await
        }

        // Torch Inference Server
        #[cfg(feature = "inference-plugins")]
        "torch_list_slots" => boxed(|| torch::torch_list_slots(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "torch_load_model" => boxed(|| torch::torch_load_model(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "torch_unload_model" => boxed(|| torch::torch_unload_model(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "torch_get_status" => boxed(|| torch::torch_get_status(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "torch_list_devices" => boxed(|| torch::torch_list_devices(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "torch_configure" => boxed(|| torch::torch_configure(state, params)).await,

        // Plugins
        #[cfg(feature = "inference-plugins")]
        "get_plugins" => boxed(|| plugins::get_plugins(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "get_plugin" => boxed(|| plugins::get_plugin(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "get_usage_report" => boxed(|| usage::get_usage_report(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "set_usage_settings" => boxed(|| usage::set_usage_settings(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "clear_usage_records" => boxed(|| usage::clear_usage_records(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "get_budgets" => boxed(|| usage::get_budgets(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "set_budget" => boxed(|| usage::set_budget(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "remove_budget" => boxed(|| usage::remove_budget(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "get_access_policy" => boxed(|| access::get_access_policy(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "set_access_grant" => boxed(|| access::set_access_grant(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "remove_access_grant" => boxed(|| access::remove_access_grant(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "check_access" => boxed(|| access::check_access(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "set_access_settings" => boxed(|| access::set_access_settings(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "create_endpoint_key" => boxed(|| access::create_endpoint_key(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "rotate_endpoint_key" => boxed(|| access::rotate_endpoint_key(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "revoke_endpoint_key" => boxed(|| access::revoke_endpoint_key(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "get_network_endpoint" => {
            boxed(|| network_endpoint::get_network_endpoint(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "set_network_endpoint" => {
            boxed(|| network_endpoint::set_network_endpoint(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "create_network_certificate" => {
            boxed(|| network_endpoint::create_network_certificate(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "use_network_certificate" => {
            boxed(|| network_endpoint::use_network_certificate(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "get_request_scheduler" => {
            boxed(|| request_scheduler::get_request_scheduler(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "set_request_scheduler" => {
            boxed(|| request_scheduler::set_request_scheduler(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "set_key_may_load" => boxed(|| request_scheduler::set_key_may_load(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "set_key_may_be_interactive" => {
            boxed(|| request_scheduler::set_key_may_be_interactive(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "cancel_waiting_request" => {
            boxed(|| request_scheduler::cancel_waiting_request(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "forget_model_run" => boxed(|| request_scheduler::forget_model_run(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "set_model_pinned" => boxed(|| request_scheduler::set_model_pinned(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "end_model_lease" => boxed(|| request_scheduler::end_model_lease(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "get_connectors" => boxed(|| plugins::get_connectors(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "get_connector_status" => boxed(|| connectors::get_connector_status(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "install_connector" => boxed(|| connectors::install_connector(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "list_connector_cloud_models" => {
            boxed(|| connectors::list_connector_cloud_models(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "restore_connector_install" => {
            boxed(|| connectors::restore_connector_install(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "list_connector_versions" => {
            boxed(|| connectors::list_connector_versions(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "read_connector_enrollment_code" => {
            boxed(|| connectors::read_connector_enrollment_code(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "start_connector_enrollment" => {
            boxed(|| connectors::start_connector_enrollment(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "cancel_connector_enrollment" => {
            boxed(|| connectors::cancel_connector_enrollment(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "accept_connector_notice" => {
            boxed(|| connectors::accept_connector_notice(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "set_connector_sharing" => boxed(|| connectors::set_connector_sharing(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "set_connector_policy" => boxed(|| connectors::set_connector_policy(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "remove_connector_enrollment" => {
            boxed(|| connectors::remove_connector_enrollment(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "get_remote_providers" => boxed(|| remote_providers::get_remote_providers(state)).await,
        #[cfg(feature = "inference-plugins")]
        "set_remote_provider" => {
            boxed(|| remote_providers::set_remote_provider(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "get_remote_catalog" => boxed(|| remote_providers::get_remote_catalog(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "refresh_remote_catalog" => {
            boxed(|| remote_providers::refresh_remote_catalog(state, params)).await
        }
        #[cfg(feature = "inference-plugins")]
        "call_plugin_endpoint" => boxed(|| plugins::call_plugin_endpoint(state, params)).await,
        #[cfg(feature = "inference-plugins")]
        "check_plugin_health" => boxed(|| plugins::check_plugin_health(state, params)).await,

        // Unknown method
        _ => {
            warn!("Unsupported RPC method requested");
            return Err(RpcDispatchError::MethodNotFound);
        }
    };
    result.map_err(RpcDispatchError::Domain)
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// Typed admission explains each invalid-parameter rejection. Fixtures
    /// shared across many methods compare the stable code and class; the
    /// explanation is checked to be present and then set to the base sentence.
    fn invalid_params_without_reason(mut wire: Value) -> Value {
        if let Some(error) = wire
            .get_mut("error")
            .filter(|error| error["code"] == json!(-32602))
        {
            let message = error["message"].as_str().unwrap_or_default();
            assert!(
                message.starts_with("Request parameters are invalid: "),
                "the rejection must carry a reason: {message}"
            );
            error["message"] = json!(crate::contract::PublicError::invalid_params().message);
        }
        wire
    }

    /// Every request runs through both dispatchers, so their poll frames come
    /// out of the stack its handler has. In an unoptimized build they took
    /// 1.48 MB of a tokio worker's 2 MiB stack. An unknown method passes
    /// through both and stops; that must fit in a quarter of a worker stack,
    /// leaving the rest to handlers. (Overflowing aborts the test process
    /// with "thread 'rpc-dispatch-stack-budget' has overflowed its stack".)
    #[tokio::test]
    async fn rpc_dispatch_leaves_the_worker_stack_to_the_handler() {
        const DISPATCH_STACK_BUDGET: usize = 512 * 1024;
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        let request = Bytes::from(
            serde_json::to_vec(&json!({
                "jsonrpc": "2.0", "id": "stack-budget", "method": "no_such_method",
            }))
            .unwrap(),
        );
        // The last reference stays here, so the state drops on the runtime.
        let dispatched = state.clone();
        let wire = std::thread::Builder::new()
            .name("rpc-dispatch-stack-budget".into())
            .stack_size(DISPATCH_STACK_BUDGET)
            .spawn(move || {
                futures::executor::block_on(async move {
                    let response = handle_rpc(State(dispatched), request).await.into_response();
                    let body = axum::body::to_bytes(response.into_body(), 65_536)
                        .await
                        .unwrap();
                    serde_json::from_slice::<Value>(&body).unwrap()
                })
            })
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(wire["error"]["code"], json!(-32601), "{wire}");
        drop(state);
    }

    #[tokio::test]
    async fn selected_version_rpc_preserves_no_manager_and_feature_gate() {
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        for method in ["get_active_version", "get_default_version"] {
            let request = Bytes::from(
                serde_json::to_vec(&json!({
                    "jsonrpc":"2.0","id":"selected-version-fixture","method":method,
                    "params":{"app_id":"unregistered-runtime"},
                }))
                .unwrap(),
            );
            let response = handle_rpc(State(state.clone()), request)
                .await
                .into_response();
            assert_eq!(response.status(), StatusCode::OK);
            let body = axum::body::to_bytes(response.into_body(), 65_536)
                .await
                .unwrap();
            let wire: Value = serde_json::from_slice(&body).unwrap();
            #[cfg(feature = "inference-plugins")]
            assert_eq!(
                wire,
                json!({"jsonrpc":"2.0","id":"selected-version-fixture","result":{"success":true,"version":""}})
            );
            #[cfg(not(feature = "inference-plugins"))]
            assert_eq!(
                wire,
                json!({"jsonrpc":"2.0","id":"selected-version-fixture","error":{
                    "code":-32601,"message":"The requested method is not supported.","data":{"class":"not_found"},
                }})
            );
        }
    }

    #[tokio::test]
    async fn version_status_rpc_preserves_no_manager_and_feature_gate() {
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        let request = Bytes::from(
            serde_json::to_vec(&json!({
                "jsonrpc":"2.0","id":"version-status-fixture","method":"get_version_status",
                "params":{"app_id":"unregistered-runtime"},
            }))
            .unwrap(),
        );
        let response = handle_rpc(State(state), request).await.into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 65_536)
            .await
            .unwrap();
        let wire: Value = serde_json::from_slice(&body).unwrap();
        #[cfg(feature = "inference-plugins")]
        assert_eq!(
            wire,
            json!({"jsonrpc":"2.0","id":"version-status-fixture","result":{"success":true,"status":{"installedCount":0,"activeVersion":null,"defaultVersion":null,"versions":{}}}})
        );
        #[cfg(not(feature = "inference-plugins"))]
        assert_eq!(
            wire,
            json!({"jsonrpc":"2.0","id":"version-status-fixture","error":{
                "code":-32601,"message":"The requested method is not supported.","data":{"class":"not_found"},
            }})
        );
    }

    #[tokio::test]
    async fn switch_version_rpc_preserves_no_manager_and_feature_gate() {
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        let request = Bytes::from(
            serde_json::to_vec(&json!({
                "jsonrpc":"2.0","id":"switch-fixture","method":"switch_version",
                "params":{"app_id":"unregistered-runtime","tag":"fixture-version"},
            }))
            .unwrap(),
        );
        let response = handle_rpc(State(state), request).await.into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 65_536)
            .await
            .unwrap();
        let wire: Value = serde_json::from_slice(&body).unwrap();
        #[cfg(feature = "inference-plugins")]
        assert_eq!(
            wire,
            json!({"jsonrpc":"2.0","id":"switch-fixture","error":{
                "code":-32000,"message":"Configuration error: Version manager not initialized for app: unregistered-runtime","data":{"class":"unavailable"},
            }})
        );
        #[cfg(not(feature = "inference-plugins"))]
        assert_eq!(
            wire,
            json!({"jsonrpc":"2.0","id":"switch-fixture","error":{
                "code":-32601,"message":"The requested method is not supported.","data":{"class":"not_found"},
            }})
        );
    }

    #[tokio::test]
    async fn set_default_version_rpc_admits_before_manager_and_preserves_feature_gate() {
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        for (params, accepted) in crate::contract::set_default_version_requests() {
            let request = Bytes::from(serde_json::to_vec(&json!({
                "jsonrpc":"2.0", "id":"default-fixture", "method":"set_default_version", "params":params,
            })).unwrap());
            let response = handle_rpc(State(state.clone()), request)
                .await
                .into_response();
            assert_eq!(response.status(), StatusCode::OK);
            let body = axum::body::to_bytes(response.into_body(), 65_536)
                .await
                .unwrap();
            let wire = invalid_params_without_reason(serde_json::from_slice(&body).unwrap());
            #[cfg(feature = "inference-plugins")]
            let error = if accepted {
                crate::contract::PublicError::from(&pumas_library::PumasError::Config {
                    message: format!(
                        "Version manager not initialized for app: {}",
                        params
                            .get("app_id")
                            .or_else(|| params.get("appId"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                    ),
                })
            } else {
                crate::contract::PublicError::invalid_params()
            };
            #[cfg(not(feature = "inference-plugins"))]
            let error = {
                let _ = accepted;
                crate::contract::PublicError::method_not_found()
            };
            assert_eq!(
                wire,
                json!({"jsonrpc":"2.0", "id":"default-fixture", "error":{
                    "code":error.code,"message":error.message,"data":{"class":error.class.as_str()},
                }}),
                "{params}"
            );
        }
    }

    #[tokio::test]
    async fn check_version_dependencies_rpc_admission_and_errors() {
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        for (params, accepted) in crate::contract::install_version_requests() {
            let request = Bytes::from(serde_json::to_vec(&json!({
                "jsonrpc":"2.0", "id":"deps-fixture", "method":"check_version_dependencies", "params":params,
            })).unwrap());
            let response = handle_rpc(State(state.clone()), request)
                .await
                .into_response();
            assert_eq!(response.status(), StatusCode::OK);
            let body = axum::body::to_bytes(response.into_body(), 65_536)
                .await
                .unwrap();
            let wire = invalid_params_without_reason(serde_json::from_slice(&body).unwrap());
            #[cfg(feature = "inference-plugins")]
            let error = if accepted {
                crate::contract::PublicError::from(&pumas_library::PumasError::Config {
                    message: format!(
                        "Version manager not initialized for app: {}",
                        params
                            .get("app_id")
                            .or_else(|| params.get("appId"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                    ),
                })
            } else {
                crate::contract::PublicError::invalid_params()
            };
            #[cfg(not(feature = "inference-plugins"))]
            let error = {
                let _ = accepted;
                crate::contract::PublicError::method_not_found()
            };
            assert_eq!(
                wire,
                json!({"jsonrpc":"2.0", "id":"deps-fixture", "error":{
                    "code":error.code,"message":error.message,"data":{"class":error.class.as_str()},
                }}),
                "{params}"
            );
        }
    }

    #[tokio::test]
    async fn get_release_dependencies_rpc_admission_and_errors() {
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        for (params, accepted) in crate::contract::install_version_requests() {
            let request = Bytes::from(serde_json::to_vec(&json!({
                "jsonrpc":"2.0", "id":"deps-fixture", "method":"get_release_dependencies", "params":params,
            })).unwrap());
            let response = handle_rpc(State(state.clone()), request)
                .await
                .into_response();
            assert_eq!(response.status(), StatusCode::OK);
            let body = axum::body::to_bytes(response.into_body(), 65_536)
                .await
                .unwrap();
            let wire = invalid_params_without_reason(serde_json::from_slice(&body).unwrap());
            #[cfg(feature = "inference-plugins")]
            let error = if accepted {
                crate::contract::PublicError::from(&pumas_library::PumasError::Config {
                    message: format!(
                        "Version manager not initialized for app: {}",
                        params
                            .get("app_id")
                            .or_else(|| params.get("appId"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                    ),
                })
            } else {
                crate::contract::PublicError::invalid_params()
            };
            #[cfg(not(feature = "inference-plugins"))]
            let error = {
                let _ = accepted;
                crate::contract::PublicError::method_not_found()
            };
            assert_eq!(
                wire,
                json!({"jsonrpc":"2.0", "id":"deps-fixture", "error":{
                    "code":error.code,"message":error.message,"data":{"class":error.class.as_str()},
                }}),
                "{params}"
            );
        }
    }

    #[tokio::test]
    async fn install_version_dependencies_rpc_admission_and_errors() {
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        for (params, accepted) in crate::contract::install_version_requests() {
            let request = Bytes::from(serde_json::to_vec(&json!({
                "jsonrpc":"2.0", "id":"deps-fixture", "method":"install_version_dependencies", "params":params,
            })).unwrap());
            let response = handle_rpc(State(state.clone()), request)
                .await
                .into_response();
            assert_eq!(response.status(), StatusCode::OK);
            let body = axum::body::to_bytes(response.into_body(), 65_536)
                .await
                .unwrap();
            let wire = invalid_params_without_reason(serde_json::from_slice(&body).unwrap());
            #[cfg(feature = "inference-plugins")]
            let error = if accepted {
                crate::contract::PublicError::from(&pumas_library::PumasError::Config {
                    message: format!(
                        "Version manager not initialized for app: {}",
                        params
                            .get("app_id")
                            .or_else(|| params.get("appId"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                    ),
                })
            } else {
                crate::contract::PublicError::invalid_params()
            };
            #[cfg(not(feature = "inference-plugins"))]
            let error = {
                let _ = accepted;
                crate::contract::PublicError::method_not_found()
            };
            assert_eq!(
                wire,
                json!({"jsonrpc":"2.0", "id":"deps-fixture", "error":{
                    "code":error.code,"message":error.message,"data":{"class":error.class.as_str()},
                }}),
                "{params}"
            );
        }
    }

    #[tokio::test]
    async fn switch_version_admission_rpc_admission_and_errors() {
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        for (params, accepted) in crate::contract::install_version_requests() {
            let request = Bytes::from(serde_json::to_vec(&json!({
                "jsonrpc":"2.0", "id":"deps-fixture", "method":"switch_version", "params":params,
            })).unwrap());
            let response = handle_rpc(State(state.clone()), request)
                .await
                .into_response();
            assert_eq!(response.status(), StatusCode::OK);
            let body = axum::body::to_bytes(response.into_body(), 65_536)
                .await
                .unwrap();
            let wire = invalid_params_without_reason(serde_json::from_slice(&body).unwrap());
            #[cfg(feature = "inference-plugins")]
            let error = if accepted {
                crate::contract::PublicError::from(&pumas_library::PumasError::Config {
                    message: format!(
                        "Version manager not initialized for app: {}",
                        params
                            .get("app_id")
                            .or_else(|| params.get("appId"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                    ),
                })
            } else {
                crate::contract::PublicError::invalid_params()
            };
            #[cfg(not(feature = "inference-plugins"))]
            let error = {
                let _ = accepted;
                crate::contract::PublicError::method_not_found()
            };
            assert_eq!(
                wire,
                json!({"jsonrpc":"2.0", "id":"deps-fixture", "error":{
                    "code":error.code,"message":error.message,"data":{"class":error.class.as_str()},
                }}),
                "{params}"
            );
        }
    }

    #[tokio::test]
    async fn runtime_launch_core_unavailable_branches_preserve_wire() {
        let temp = TempDir::new().unwrap();
        let api = test_support::build_test_api(temp.path()).await;
        let missing = temp.path().join("absent-version");
        for path in [&missing, temp.path()] {
            let expected_error = if path == missing {
                format!("Version directory does not exist: {}", path.display())
            } else {
                "Process manager not initialized".to_string()
            };
            let response = api.launch_torch("fixture", path).await.unwrap();
            let raw = serde_json::to_value(&response).unwrap();
            assert_eq!(raw, json!({"success":false,"error":expected_error}));
            assert_eq!(
                serde_json::to_value(crate::contract::RuntimeLaunchOutcome::from(response))
                    .unwrap(),
                raw
            );
        }
    }

    #[tokio::test]
    async fn runtime_launch_rpc_admission_and_missing_manager() {
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        let method = "launch_torch";
        for (params, accepted) in crate::contract::runtime_launch_requests() {
            let mut request = json!({"jsonrpc":"2.0","id":"launch-fixture","method":method});
            if let Some(params) = params {
                request["params"] = params;
            }
            let response = handle_rpc(
                State(state.clone()),
                Bytes::from(serde_json::to_vec(&request).unwrap()),
            )
            .await
            .into_response();
            assert_eq!(response.status(), StatusCode::OK);
            let body = axum::body::to_bytes(response.into_body(), 65_536)
                .await
                .unwrap();
            let wire = invalid_params_without_reason(serde_json::from_slice(&body).unwrap());
            #[cfg(feature = "inference-plugins")]
            if accepted {
                assert_eq!(
                    wire,
                    json!({"jsonrpc":"2.0","id":"launch-fixture","result":{"success":false,"error":"Version manager not initialized for torch"}})
                );
                continue;
            }
            #[cfg(feature = "inference-plugins")]
            let error = crate::contract::PublicError::invalid_params();
            #[cfg(not(feature = "inference-plugins"))]
            let error = {
                let _ = accepted;
                crate::contract::PublicError::method_not_found()
            };
            assert_eq!(
                wire,
                json!({"jsonrpc":"2.0","id":"launch-fixture","error":{"code":error.code,"message":error.message,"data":{"class":error.class.as_str()}}})
            );
        }
    }

    #[tokio::test]
    async fn runtime_running_rpc_admission_without_process_manager() {
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        let method = "is_torch_running";
        for (params, accepted) in crate::contract::runtime_launch_requests() {
            let mut request = json!({"jsonrpc":"2.0","id":"running-fixture","method":method});
            if let Some(params) = params {
                request["params"] = params;
            }
            let response = handle_rpc(
                State(state.clone()),
                Bytes::from(serde_json::to_vec(&request).unwrap()),
            )
            .await
            .into_response();
            assert_eq!(response.status(), StatusCode::OK);
            let body = axum::body::to_bytes(response.into_body(), 65_536)
                .await
                .unwrap();
            let wire = invalid_params_without_reason(serde_json::from_slice(&body).unwrap());
            #[cfg(feature = "inference-plugins")]
            if accepted {
                assert_eq!(
                    wire,
                    json!({"jsonrpc":"2.0","id":"running-fixture","result":false})
                );
                continue;
            }
            #[cfg(feature = "inference-plugins")]
            let error = crate::contract::PublicError::invalid_params();
            #[cfg(not(feature = "inference-plugins"))]
            let error = {
                let _ = accepted;
                crate::contract::PublicError::method_not_found()
            };
            assert_eq!(
                wire,
                json!({"jsonrpc":"2.0","id":"running-fixture","error":{"code":error.code,"message":error.message,"data":{"class":error.class.as_str()}}})
            );
        }
    }

    #[tokio::test]
    async fn runtime_running_core_without_process_manager_returns_false() {
        let temp = TempDir::new().unwrap();
        // This helper explicitly disables process management; never use a real runtime manager.
        let api = test_support::build_test_api(temp.path()).await;
        let raw = api.is_torch_running().await;
        assert!(!raw);
        assert_eq!(
            serde_json::to_value(crate::contract::RuntimeRunningOutcome::new(raw)).unwrap(),
            json!(false)
        );
    }

    #[tokio::test]
    async fn runtime_stop_rpc_admission_without_process_manager() {
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        let method = "stop_torch";
        for (params, accepted) in crate::contract::runtime_launch_requests() {
            let mut request = json!({"jsonrpc":"2.0","id":"stop-fixture","method":method});
            if let Some(params) = params {
                request["params"] = params;
            }
            let response = handle_rpc(
                State(state.clone()),
                Bytes::from(serde_json::to_vec(&request).unwrap()),
            )
            .await
            .into_response();
            assert_eq!(response.status(), StatusCode::OK);
            let body = axum::body::to_bytes(response.into_body(), 65_536)
                .await
                .unwrap();
            let wire = invalid_params_without_reason(serde_json::from_slice(&body).unwrap());
            #[cfg(feature = "inference-plugins")]
            if accepted {
                assert_eq!(
                    wire,
                    json!({"jsonrpc":"2.0","id":"stop-fixture","result":{"success":false}})
                );
                continue;
            }
            #[cfg(feature = "inference-plugins")]
            let error = crate::contract::PublicError::invalid_params();
            #[cfg(not(feature = "inference-plugins"))]
            let error = {
                let _ = accepted;
                crate::contract::PublicError::method_not_found()
            };
            assert_eq!(
                wire,
                json!({"jsonrpc":"2.0","id":"stop-fixture","error":{"code":error.code,"message":error.message,"data":{"class":error.class.as_str()}}})
            );
        }
    }

    #[tokio::test]
    async fn runtime_stop_core_without_process_manager_returns_false() {
        let temp = TempDir::new().unwrap();
        // This helper explicitly disables process management; never use a real stop manager.
        let api = test_support::build_test_api(temp.path()).await;
        let raw = api.stop_torch().await.unwrap();
        assert!(!raw);
        assert_eq!(
            serde_json::to_value(crate::contract::RuntimeStopOutcome::new(raw)).unwrap(),
            json!({"success":false})
        );
    }

    #[tokio::test]
    async fn install_version_rpc_admits_before_manager_and_preserves_feature_gate() {
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        for (params, accepted) in crate::contract::install_version_requests() {
            let request = Bytes::from(serde_json::to_vec(&json!({
                "jsonrpc":"2.0", "id":"install-fixture", "method":"install_version", "params":params,
            })).unwrap());
            let response = handle_rpc(State(state.clone()), request)
                .await
                .into_response();
            assert_eq!(response.status(), StatusCode::OK);
            let body = axum::body::to_bytes(response.into_body(), 65_536)
                .await
                .unwrap();
            let wire = invalid_params_without_reason(serde_json::from_slice(&body).unwrap());
            #[cfg(feature = "inference-plugins")]
            if accepted {
                let app_id = params
                    .get("app_id")
                    .or_else(|| params.get("appId"))
                    .unwrap()
                    .as_str()
                    .unwrap();
                assert_eq!(
                    wire,
                    json!({"jsonrpc":"2.0", "id":"install-fixture", "result":{
                        "success":false, "error":format!("Version manager not initialized for app: {}", app_id),
                    }})
                );
                continue;
            }
            #[cfg(feature = "inference-plugins")]
            let error = crate::contract::PublicError::invalid_params();
            #[cfg(not(feature = "inference-plugins"))]
            let error = {
                let _ = accepted;
                crate::contract::PublicError::method_not_found()
            };
            assert_eq!(
                wire,
                json!({"jsonrpc":"2.0", "id":"install-fixture", "error":{
                    "code":error.code,"message":error.message,"data":{"class":error.class.as_str()},
                }}),
                "{params}"
            );
        }
    }

    #[tokio::test]
    async fn remove_version_rpc_preserves_no_manager_and_feature_gate() {
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        let request = Bytes::from(
            serde_json::to_vec(&json!({
                "jsonrpc":"2.0","id":"remove-fixture","method":"remove_version",
                "params":{"app_id":"unregistered-runtime","tag":"fixture-version"},
            }))
            .unwrap(),
        );
        let response = handle_rpc(State(state), request).await.into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 65_536)
            .await
            .unwrap();
        let wire: Value = serde_json::from_slice(&body).unwrap();
        #[cfg(feature = "inference-plugins")]
        assert_eq!(
            wire,
            json!({"jsonrpc":"2.0","id":"remove-fixture","error":{
                "code":-32000,"message":"Configuration error: Version manager not initialized for app: unregistered-runtime","data":{"class":"unavailable"},
            }})
        );
        #[cfg(not(feature = "inference-plugins"))]
        assert_eq!(
            wire,
            json!({"jsonrpc":"2.0","id":"remove-fixture","error":{
                "code":-32601,"message":"The requested method is not supported.","data":{"class":"not_found"},
            }})
        );
    }

    /// A drive may hang for minutes; a call that waits for one must not hold
    /// up the end of Pumas.
    #[tokio::test]
    async fn opening_a_found_drive_ends_when_pumas_closes() {
        let temp = TempDir::new().unwrap();
        let state = test_support::build_test_app_state(temp.path()).await;
        state.shutdown_request.request();
        let command = RpcCommand::OpenFoundLibraryVolume {
            found_id: "f".into(),
        };
        let outcome = dispatch_admitted_command(&state, command).await;
        let outcome = outcome.ok().unwrap();
        let wire = outcome.into_value().unwrap();
        assert!(wire.to_string().contains("Pumas is closing"), "{wire}");
    }

    #[tokio::test]
    async fn cancel_installation_rpc_preserves_no_manager_and_feature_gate() {
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        let request = Bytes::from(
            serde_json::to_vec(&json!({
                "jsonrpc":"2.0","id":"cancel-fixture","method":"cancel_installation",
                "params":{"app_id":"unregistered-runtime"},
            }))
            .unwrap(),
        );
        let response = handle_rpc(State(state), request).await.into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 65_536)
            .await
            .unwrap();
        let wire: Value = serde_json::from_slice(&body).unwrap();
        #[cfg(feature = "inference-plugins")]
        assert_eq!(
            wire,
            json!({"jsonrpc":"2.0","id":"cancel-fixture","result":{"success":false}})
        );
        #[cfg(not(feature = "inference-plugins"))]
        assert_eq!(
            wire,
            json!({"jsonrpc":"2.0","id":"cancel-fixture","error":{
                "code":-32601,"message":"The requested method is not supported.","data":{"class":"not_found"},
            }})
        );
    }

    #[tokio::test]
    async fn installation_progress_rpc_preserves_no_manager_and_feature_gate() {
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        let request = Bytes::from(
            serde_json::to_vec(&json!({
                "jsonrpc":"2.0","id":"progress-fixture","method":"get_installation_progress",
                "params":{"app_id":"unregistered-runtime"},
            }))
            .unwrap(),
        );
        let response = handle_rpc(State(state), request).await.into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 65_536)
            .await
            .unwrap();
        let wire: Value = serde_json::from_slice(&body).unwrap();
        #[cfg(feature = "inference-plugins")]
        assert_eq!(
            wire,
            json!({"jsonrpc":"2.0","id":"progress-fixture","result":null})
        );
        #[cfg(not(feature = "inference-plugins"))]
        assert_eq!(
            wire,
            json!({"jsonrpc":"2.0","id":"progress-fixture","error":{
                "code":-32601,"message":"The requested method is not supported.","data":{"class":"not_found"},
            }})
        );
    }

    #[tokio::test]
    async fn runtime_installs_rpc_lists_none_while_nothing_installs() {
        let temp = TempDir::new().unwrap();
        #[cfg_attr(not(feature = "inference-plugins"), allow(unused_mut))]
        let mut state = test_support::build_test_app_state(temp.path()).await;
        #[cfg(feature = "inference-plugins")]
        {
            // An idle manager is not listed; a manager with no tag is idle.
            let torch_root = temp.path().join("torch-root");
            std::fs::create_dir_all(&torch_root).unwrap();
            let torch =
                pumas_app_manager::VersionManager::new(&torch_root, pumas_library::AppId::Torch)
                    .await
                    .unwrap();
            state.version_managers = Arc::new(tokio::sync::RwLock::new(
                [("torch".to_string(), torch)].into_iter().collect(),
            ));
        }
        let request = Bytes::from(
            serde_json::to_vec(&json!({
                "jsonrpc":"2.0","id":"installs","method":"list_runtime_installs",
            }))
            .unwrap(),
        );
        let state = Arc::new(state);
        let response = handle_rpc(State(state.clone()), request)
            .await
            .into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 65_536)
            .await
            .unwrap();
        let wire: Value = serde_json::from_slice(&body).unwrap();
        #[cfg(feature = "inference-plugins")]
        assert_eq!(
            wire,
            json!({"jsonrpc":"2.0","id":"installs","result":{
                "success":true,"installs":[],"failures":[],
            }})
        );
        #[cfg(not(feature = "inference-plugins"))]
        assert_eq!(wire["error"]["code"], -32601);

        // Dismissing a failure the manager does not keep says why.
        let call = |params: Value| {
            let state = state.clone();
            async move {
                let request = Bytes::from(
                    serde_json::to_vec(&json!({
                        "jsonrpc":"2.0","id":"dismiss",
                        "method":"dismiss_runtime_install_failure","params":params,
                    }))
                    .unwrap(),
                );
                let response = handle_rpc(State(state), request).await.into_response();
                let body = axum::body::to_bytes(response.into_body(), 65_536)
                    .await
                    .unwrap();
                serde_json::from_slice::<Value>(&body).unwrap()
            }
        };
        let not_kept =
            call(json!({"app_id":"torch","started_at":"2026-12-22T10:00:00+00:00"})).await;
        #[cfg(feature = "inference-plugins")]
        {
            let result = &not_kept["result"];
            assert_eq!(result["success"], true);
            assert_eq!(result["dismissed"], false);
            assert!(result["reason"]
                .as_str()
                .unwrap()
                .contains("keeps no failed install that started at 2026-12-22T10:00:00+00:00"));
            // An incomplete or unknown-field request is refused as invalid.
            for params in [
                json!({"app_id":"torch"}),
                json!({"app_id":"torch","started_at":""}),
                json!({"app_id":"torch","started_at":"x","extra":1}),
            ] {
                assert_eq!(call(params).await["error"]["code"], -32602);
            }
        }
        #[cfg(not(feature = "inference-plugins"))]
        assert_eq!(not_kept["error"]["code"], -32601);
    }

    #[tokio::test]
    async fn validate_installations_rpc_preserves_no_manager_and_feature_gate() {
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        let request = Bytes::from(
            serde_json::to_vec(&json!({
                "jsonrpc":"2.0","id":"validate-installations-fixture","method":"validate_installations",
                "params":{"app_id":"unregistered-runtime"},
            }))
            .unwrap(),
        );
        let response = handle_rpc(State(state), request).await.into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 65_536)
            .await
            .unwrap();
        let wire: Value = serde_json::from_slice(&body).unwrap();
        #[cfg(feature = "inference-plugins")]
        assert_eq!(
            wire,
            json!({"jsonrpc":"2.0","id":"validate-installations-fixture","result":{
                "removed_tags":[],"orphaned_dirs":[],"valid_count":0,
            }})
        );
        #[cfg(not(feature = "inference-plugins"))]
        assert_eq!(
            wire,
            json!({"jsonrpc":"2.0","id":"validate-installations-fixture","error":{
                "code":-32601,"message":"The requested method is not supported.","data":{"class":"not_found"},
            }})
        );
    }

    #[tokio::test]
    async fn every_local_ollama_request_is_refused_with_the_reason() {
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        let call = |method: &str, params: Value| {
            let state = Arc::clone(&state);
            let request =
                json!({"jsonrpc":"2.0","id":"ollama","method":method,"params":params}).to_string();
            async move {
                let response = handle_rpc(State(state), Bytes::from(request))
                    .await
                    .into_response();
                let body = axum::body::to_bytes(response.into_body(), 65_536)
                    .await
                    .unwrap();
                serde_json::from_slice::<Value>(&body).unwrap()
            }
        };
        let mut requests: Vec<_> = crate::contract::LOCAL_OLLAMA_METHODS
            .into_iter()
            .map(|method| (method, json!({})))
            .collect();
        requests.push(("ollama_load_model", json!({"model_name": "m"})));
        for method in [
            "install_version",
            "get_available_versions",
            "get_installed_versions",
            "switch_version",
        ] {
            requests.push((method, json!({"app_id": "ollama", "tag": "v0.13.0"})));
        }
        for (method, params) in requests {
            let wire = call(method, params).await;
            assert_eq!(
                wire["error"]["message"],
                pumas_library::local_ollama::REMOVED_REASON,
                "{method}: {wire}"
            );
            assert_eq!(wire["error"]["data"]["class"], "unavailable", "{method}");
        }
        // What an older client polls or keeps for the app still answers.
        let status = call("get_status", json!({})).await;
        assert_eq!(status["result"]["ollama_running"], false);
        let exclusions = call("get_link_exclusions", json!({"app_id": "ollama"})).await;
        assert!(exclusions.get("error").is_none(), "{exclusions}");
    }

    #[cfg(feature = "inference-plugins")]
    #[tokio::test]
    async fn serving_and_launching_ollama_are_refused_and_the_removal_is_told() {
        use pumas_library::local_ollama::REMOVED_REASON;
        let temp = TempDir::new().unwrap();
        let state = test_support::build_test_app_state(temp.path()).await;
        let call = async |method: &str, params: Value| match dispatch_method(
            &state, method, &params,
        )
        .await
        {
            Ok(reply) => Ok(reply),
            Err(RpcDispatchError::Domain(error)) => Err(error.to_string()),
            Err(RpcDispatchError::MethodNotFound) => panic!("{method} is unknown"),
        };
        let config = json!({
            "provider": "ollama", "profile_id": "ollama-default",
            "device_mode": "auto", "keep_loaded": true,
        });
        let reply = call(
            "serve_model",
            json!({"request": {"model_id": "llm/a/b", "config": config}}),
        )
        .await
        .unwrap();
        assert_eq!(reply["loaded"], false);
        assert_eq!(reply["load_error"]["message"], REMOVED_REASON, "{reply}");
        assert_eq!(reply["load_error"]["code"], "unsupported_provider");

        let removal = call("get_local_ollama_removal", json!({})).await.unwrap();
        assert_eq!(removal["removal"]["was_used"], false);
        assert_eq!(removal["removal"]["reason"], REMOVED_REASON);

        let versions = temp.path().join("ollama-versions/v0.13.0");
        std::fs::create_dir_all(&versions).unwrap();
        std::fs::write(versions.join("ollama"), b"fake").unwrap();
        let refused = call("remove_local_ollama_versions", json!({}))
            .await
            .unwrap_err();
        assert!(refused.contains("confirm"), "{refused}");
        assert!(versions.join("ollama").exists());
        let removed = call("remove_local_ollama_versions", json!({"confirm": true}))
            .await
            .unwrap();
        assert_eq!(removed, json!({"success": true, "freed_bytes": 4}));
        assert!(!versions.exists());
    }

    #[tokio::test]
    async fn version_info_rpc_preserves_no_manager_and_feature_gate() {
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        let request = Bytes::from(
            serde_json::to_vec(&json!({
                "jsonrpc":"2.0","id":"version-info-fixture","method":"get_version_info",
                "params":{"tag":" vλ.1 ","app_id":"unregistered-runtime"},
            }))
            .unwrap(),
        );
        let response = handle_rpc(State(state), request).await.into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 65_536)
            .await
            .unwrap();
        let wire: Value = serde_json::from_slice(&body).unwrap();
        #[cfg(feature = "inference-plugins")]
        assert_eq!(
            wire,
            json!({"jsonrpc":"2.0","id":"version-info-fixture","result":{"success":true,"info":{"tag":" vλ.1 ","installed":false,"size":null}}})
        );
        #[cfg(not(feature = "inference-plugins"))]
        assert_eq!(
            wire,
            json!({"jsonrpc":"2.0","id":"version-info-fixture","error":{
                "code":-32601,"message":"The requested method is not supported.","data":{"class":"not_found"},
            }})
        );
    }

    #[tokio::test]
    async fn installed_versions_rpc_preserves_no_manager_and_feature_gate() {
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        let request = Bytes::from(
            serde_json::to_vec(&json!({
                "jsonrpc":"2.0","id":"installed-versions-fixture","method":"get_installed_versions",
                "params":{"app_id":"unregistered-runtime"},
            }))
            .unwrap(),
        );
        let response = handle_rpc(State(state), request).await.into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 65_536)
            .await
            .unwrap();
        let wire: Value = serde_json::from_slice(&body).unwrap();
        #[cfg(feature = "inference-plugins")]
        assert_eq!(
            wire,
            json!({"jsonrpc":"2.0","id":"installed-versions-fixture","result":{"success":true,"versions":[]}})
        );
        #[cfg(not(feature = "inference-plugins"))]
        assert_eq!(
            wire,
            json!({"jsonrpc":"2.0","id":"installed-versions-fixture","error":{
                "code":-32601,"message":"The requested method is not supported.","data":{"class":"not_found"},
            }})
        );
    }

    #[tokio::test]
    async fn runtime_providers_rpc_is_typed_parameterless_and_feature_gated() {
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        let call = |params: Value| {
            let state = state.clone();
            async move {
                let request = Bytes::from(
                    serde_json::to_vec(&json!({
                        "jsonrpc":"2.0","id":"runtime-providers","method":"get_runtime_providers",
                        "params":params,
                    }))
                    .unwrap(),
                );
                let response = handle_rpc(State(state), request).await.into_response();
                assert_eq!(response.status(), StatusCode::OK);
                let body = axum::body::to_bytes(response.into_body(), 65_536)
                    .await
                    .unwrap();
                serde_json::from_slice::<Value>(&body).unwrap()
            }
        };

        let wire = call(json!({})).await;
        #[cfg(feature = "inference-plugins")]
        {
            assert_eq!(wire["result"]["success"], true);
            let providers = wire["result"]["providers"].as_array().unwrap();
            assert_eq!(
                providers.len(),
                6 + usize::from(pumas_library::basalt_distribution::available()),
            );
            assert_eq!(providers[1]["provider"], "onnx_runtime");
            assert_eq!(providers[1]["app_id"], "onnx-runtime");
            let rejected = call(json!({"app_id":"torch"})).await;
            assert_eq!(rejected["error"]["code"], -32602);
        }
        #[cfg(not(feature = "inference-plugins"))]
        assert_eq!(wire["error"]["code"], -32601);
    }

    #[tokio::test]
    async fn github_cache_status_rpc_preserves_no_manager_and_feature_gate() {
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        let request = Bytes::from(
            serde_json::to_vec(&json!({
                "jsonrpc":"2.0","id":"cache-status-fixture","method":"get_github_cache_status",
                "params":{"app_id":"unregistered-runtime"},
            }))
            .unwrap(),
        );
        let response = handle_rpc(State(state), request).await.into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 65_536)
            .await
            .unwrap();
        let wire: Value = serde_json::from_slice(&body).unwrap();
        #[cfg(feature = "inference-plugins")]
        assert_eq!(
            wire,
            json!({"jsonrpc":"2.0","id":"cache-status-fixture","result":{"has_cache":false,"is_valid":false,"is_fetching":false}})
        );
        #[cfg(not(feature = "inference-plugins"))]
        assert_eq!(
            wire,
            json!({"jsonrpc":"2.0","id":"cache-status-fixture","error":{
                "code":-32601,"message":"The requested method is not supported.","data":{"class":"not_found"},
            }})
        );
    }

    #[tokio::test]
    async fn available_versions_rpc_preserves_unregistered_runtime_and_feature_gate() {
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        let request = Bytes::from(
            serde_json::to_vec(&json!({
                "jsonrpc":"2.0","id":"available-runtime-fixture","method":"get_available_versions",
                "params":{"app_id":"unregistered-runtime","force_refresh":true},
            }))
            .unwrap(),
        );
        let response = handle_rpc(State(state), request).await.into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 65_536)
            .await
            .unwrap();
        let wire: Value = serde_json::from_slice(&body).unwrap();
        #[cfg(feature = "inference-plugins")]
        assert_eq!(
            wire,
            json!({"jsonrpc":"2.0","id":"available-runtime-fixture","result":{"success":true,"versions":[],"availability_pending":false,"refresh_failure":null,"refresh_pending":false}})
        );
        #[cfg(not(feature = "inference-plugins"))]
        assert_eq!(
            wire,
            json!({"jsonrpc":"2.0","id":"available-runtime-fixture","error":{
                "code":-32601,"message":"The requested method is not supported.","data":{"class":"not_found"},
            }})
        );
    }

    #[tokio::test]
    async fn update_model_notes_rpc_preserves_notes_on_invalid_input_and_applies_explicit_intent() {
        async fn update(state: &Arc<AppState>, params: Value) -> Value {
            let body = Bytes::from(serde_json::to_vec(&json!({"jsonrpc":"2.0","id":"notes-write","method":"update_model_notes","params":params})).unwrap());
            let response = handle_rpc(State(state.clone()), body).await.into_response();
            assert_eq!(response.status(), StatusCode::OK);
            serde_json::from_slice(
                &axum::body::to_bytes(response.into_body(), 65_536)
                    .await
                    .unwrap(),
            )
            .unwrap()
        }
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        let missing_id = "private/missing/model";
        let missing = update(
            &state,
            json!({"model_id":missing_id,"notes":"not persisted"}),
        )
        .await;
        assert_eq!(
            missing,
            json!({"jsonrpc":"2.0","id":"notes-write","result":{
                "success":false,"model_id":missing_id,"error":"The requested operation failed.",
            }})
        );
        assert!(!missing["result"]["error"]
            .as_str()
            .unwrap()
            .contains(missing_id));
        assert!(!state
            .api
            .model_library()
            .library_root()
            .join(missing_id)
            .exists());
        let model_id = "llm/fixture/notes";
        let directory = state.api.model_library().library_root().join(model_id);
        std::fs::create_dir_all(&directory).unwrap();
        let metadata = pumas_library::models::ModelMetadata {
            model_id: Some(model_id.into()),
            notes: Some("existing notes".into()),
            ..Default::default()
        };
        state
            .api
            .model_library()
            .save_metadata(&directory, &metadata)
            .await
            .unwrap();
        let path = directory.join("metadata.json");
        let before = std::fs::read(&path).unwrap();
        for params in [
            json!({"model_id":model_id,"notes":42}),
            json!({"modelId":model_id,"model_notes":false}),
            json!({"model_id":model_id,"notes":[]}),
            json!({"model_id":model_id,"notes":{}}),
            json!({"model_id":model_id,"notes":null,"model_notes":null}),
            json!({"model_id":model_id,"modelId":model_id}),
            json!({"model_id":model_id,"notes":"new","extra":true}),
        ] {
            assert_eq!(
                invalid_params_without_reason(update(&state, params).await),
                json!({"jsonrpc":"2.0","id":"notes-write","error":{
                    "code":-32602,"message":"Request parameters are invalid.","data":{"class":"invalid_request"},
                }})
            );
            assert_eq!(std::fs::read(&path).unwrap(), before);
        }
        let exact = "  # λ heading\n**markdown** and spaces  ";
        for clear in [
            json!({"model_id":model_id}),
            json!({"modelId":model_id,"notes":null}),
            json!({"model_id":model_id,"model_notes":null}),
            json!({"model_id":model_id,"notes":""}),
            json!({"modelId":model_id,"model_notes":" \n\t "}),
        ] {
            assert_eq!(
                update(&state, json!({"modelId":model_id,"model_notes":exact})).await,
                json!({"jsonrpc":"2.0","id":"notes-write","result":{
                    "success":true,"model_id":model_id,"notes":exact,
                }})
            );
            assert_eq!(
                state
                    .api
                    .model_library()
                    .load_metadata(&directory)
                    .unwrap()
                    .unwrap()
                    .notes
                    .as_deref(),
                Some(exact)
            );
            assert_eq!(
                update(&state, clear).await,
                json!({"jsonrpc":"2.0","id":"notes-write","result":{
                    "success":true,"model_id":model_id,
                }})
            );
            assert!(state
                .api
                .model_library()
                .load_metadata(&directory)
                .unwrap()
                .unwrap()
                .notes
                .is_none());
        }
    }

    #[tokio::test]
    async fn update_inference_settings_rpc_rejects_without_write_and_only_explicit_array_replaces()
    {
        async fn update(state: &Arc<AppState>, params: Value) -> Value {
            let body = Bytes::from(serde_json::to_vec(&json!({"jsonrpc":"2.0","id":"settings-write","method":"update_inference_settings","params":params})).unwrap());
            let response = handle_rpc(State(state.clone()), body).await.into_response();
            assert_eq!(response.status(), StatusCode::OK);
            serde_json::from_slice(
                &axum::body::to_bytes(response.into_body(), 65_536)
                    .await
                    .unwrap(),
            )
            .unwrap()
        }
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        let model_id = "llm/fixture/settings";
        let directory = state.api.model_library().library_root().join(model_id);
        std::fs::create_dir_all(&directory).unwrap();
        let old = json!({"key":"old","label":"Old","param_type":"Integer","default":7});
        let metadata = pumas_library::models::ModelMetadata {
            model_id: Some(model_id.into()),
            inference_settings: Some(serde_json::from_value(json!([old])).unwrap()),
            ..Default::default()
        };
        state
            .api
            .model_library()
            .save_metadata(&directory, &metadata)
            .await
            .unwrap();
        let metadata_path = directory.join("metadata.json");
        let before = std::fs::read(&metadata_path).unwrap();
        for params in [
            json!({"model_id":model_id}),
            json!({"model_id":model_id,"settings":null}),
            json!({"model_id":model_id,"settings":"wrong"}),
            json!({"model_id":model_id,"settings":[{"key":"missing-default","label":"Label","param_type":"String"}]}),
            json!({"model_id":model_id,"settings":[
                {"key":"valid","label":"Valid","param_type":"String","default":"keep"},
                {"key":"invalid","label":"Invalid","param_type":"String"},
            ]}),
            json!({"model_id":model_id,"settings":[],"inferenceSettings":[]}),
            json!({"model_id":model_id,"modelId":model_id,"settings":[]}),
            json!({"model_id":model_id,"settings":[{"key":"x","label":"X","param_type":"Integer","default":null,"constraints":{"unknown":true}}]}),
        ] {
            assert_eq!(
                invalid_params_without_reason(update(&state, params).await),
                json!({"jsonrpc":"2.0","id":"settings-write","error":{
                    "code":-32602,"message":"Request parameters are invalid.","data":{"class":"invalid_request"},
                }})
            );
            assert_eq!(std::fs::read(&metadata_path).unwrap(), before);
        }
        let setting = json!({"key":" Exact λ ","label":" Exact label ","param_type":"Boolean","default":{"nested":[null,0.5]},"constraints":{"allowed_values":[null,{"x":true}]}});
        let expected: Vec<pumas_library::models::InferenceParamSchema> =
            serde_json::from_value(json!([setting.clone(), setting.clone()])).unwrap();
        let response = update(
            &state,
            json!({"modelId":model_id,"inferenceSettings":[setting.clone(),setting]}),
        )
        .await;
        assert_eq!(
            response,
            json!({"jsonrpc":"2.0","id":"settings-write","result":{"success":true,"model_id":model_id}})
        );
        let stored = state
            .api
            .model_library()
            .load_metadata(&directory)
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::to_value(stored.inference_settings.unwrap()).unwrap(),
            serde_json::to_value(expected).unwrap()
        );
        assert_eq!(
            update(&state, json!({"model_id":model_id,"settings":[]})).await,
            response
        );
        assert!(state
            .api
            .model_library()
            .load_metadata(&directory)
            .unwrap()
            .unwrap()
            .inference_settings
            .is_none());
        let cleared: Value =
            serde_json::from_slice(&std::fs::read(&metadata_path).unwrap()).unwrap();
        assert!(cleared.get("inference_settings").is_none_or(Value::is_null));
    }

    #[tokio::test]
    async fn library_model_metadata_rpc_projects_objects_and_rejects_malformed_embedded_metadata() {
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        let model_id = "llm/fixture/Exact Model";
        let directory = state.api.model_library().library_root().join(model_id);
        std::fs::create_dir_all(&directory).unwrap();
        let source = directory.join("Exact Model.safetensors");
        let metadata = pumas_library::models::ModelMetadata {
            model_id: Some(model_id.into()),
            model_type: Some("llm".into()),
            notes: Some(" Exact notes ".into()),
            ..Default::default()
        };
        state
            .api
            .model_library()
            .save_metadata(&directory, &metadata)
            .await
            .unwrap();
        for embedded in [
            json!({"architecture":"fixture","nested":[null,0.5]}),
            Value::Null,
            json!([1]),
            json!("invalid shape"),
        ] {
            let header = serde_json::to_vec(&json!({"__metadata__":embedded})).unwrap();
            let mut file = (header.len() as u64).to_le_bytes().to_vec();
            file.extend_from_slice(&header);
            std::fs::write(&source, &file).unwrap();
            // Admit the fixture's current file snapshot before the response
            // read. Otherwise opportunistic reconciliation can reclassify this
            // deliberately tiny, non-model header and relocate its directory.
            state
                .api
                .model_library()
                .index_model_dir(&directory)
                .await
                .unwrap();
            assert_eq!(
                state.api.model_library().get_primary_model_file(model_id),
                Some(source.clone())
            );
            assert!(state
                .api
                .model_library()
                .model_scope_is_current(&directory)
                .await
                .unwrap());
            let before = std::fs::read(directory.join("metadata.json")).unwrap();
            let request = Bytes::from(
                serde_json::to_vec(&json!({
                    "jsonrpc":"2.0","id":"metadata-read","method":"get_library_model_metadata",
                    "params":{"model_id":model_id},
                }))
                .unwrap(),
            );
            let response = handle_rpc(State(state.clone()), request)
                .await
                .into_response();
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), 65_536)
                .await
                .unwrap();
            let wire: Value = serde_json::from_slice(&bytes).unwrap();
            if embedded.is_object() {
                assert_eq!(wire["id"], "metadata-read");
                assert_eq!(wire["jsonrpc"], "2.0");
                assert_eq!(wire["result"]["success"], true);
                assert_eq!(wire["result"]["model_id"], model_id);
                assert_eq!(
                    wire["result"]["embedded_metadata"],
                    json!({"file_type":"safetensors","metadata":embedded})
                );
                assert_eq!(
                    wire["result"]["primary_file"],
                    source.to_string_lossy().as_ref()
                );
                assert!(wire["result"]["stored_metadata"].is_object());
                assert!(wire["result"]["effective_metadata"].is_object());
                assert!(wire["result"].get("component_manifest").is_none());
            } else {
                assert_eq!(
                    wire,
                    json!({"jsonrpc":"2.0","id":"metadata-read","error":{
                        "code":-32603,"message":"invalid library model metadata returned by domain","data":{"class":"internal"},
                    }})
                );
            }
            assert_eq!(std::fs::read(&source).unwrap(), file);
            assert_eq!(
                std::fs::read(directory.join("metadata.json")).unwrap(),
                before
            );
        }
    }

    #[tokio::test]
    async fn inference_settings_rpc_reads_temporary_library_and_reports_missing_models() {
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        let model_id = "llm/fixture/Exact Model";
        let model_dir = state.api.model_library().library_root().join(model_id);
        std::fs::create_dir_all(&model_dir).unwrap();
        // A pickle text checkpoint: Pumas keeps its settings for other apps.
        std::fs::write(model_dir.join("weights.bin"), b"fixture").unwrap();
        let settings = vec![pumas_library::models::InferenceParamSchema {
            key: "temperature".into(),
            label: "Temperature".into(),
            param_type: pumas_library::models::ParamType::Number,
            default: json!({"nested":[0.25,null,"exact"]}),
            description: None,
            constraints: None,
            blank_means: None,
            runtimes: None,
        }];
        let metadata = pumas_library::models::ModelMetadata {
            model_id: Some(model_id.into()),
            model_type: Some("llm".into()),
            inference_settings: Some(settings.clone()),
            ..Default::default()
        };
        state
            .api
            .model_library()
            .save_metadata(&model_dir, &metadata)
            .await
            .unwrap();
        let before = std::fs::read(model_dir.join("metadata.json")).unwrap();
        for selected in [model_id, "private/missing/model"] {
            let request = Bytes::from(
                serde_json::to_vec(&json!({
                    "jsonrpc":"2.0", "id":"inference-read", "method":"get_inference_settings",
                    "params":{"model_id":selected},
                }))
                .unwrap(),
            );
            let response = handle_rpc(State(state.clone()), request)
                .await
                .into_response();
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), 65_536)
                .await
                .unwrap();
            let wire: Value = serde_json::from_slice(&bytes).unwrap();
            if selected == model_id {
                assert_eq!(
                    wire,
                    json!({"jsonrpc":"2.0","id":"inference-read","result":{
                        "success":true,"model_id":model_id,"inference_settings":settings,
                        "applied_by_pumas":false,
                    }})
                );
            } else {
                assert_eq!(
                    wire,
                    json!({"jsonrpc":"2.0","id":"inference-read","error":{
                        "code":-32603,"message":format!("Model not found: {selected}"),"data":{"class":"internal"},
                    }})
                );
                // The error names the model the caller asked for.
            }
        }
        assert_eq!(
            std::fs::read(model_dir.join("metadata.json")).unwrap(),
            before
        );
    }

    #[tokio::test]
    async fn hf_download_details_rpc_preserves_request_error_without_network() {
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        for params in [
            json!({}),
            json!({"repo_id":"private/repo","repoId":"private/repo"}),
            json!({"repo_id":"private/repo","quants":["Q4",42]}),
            json!({"repoId":"private/repo","quants":false}),
            json!({"repo_id":"private/repo","unexpected":"private-value"}),
        ] {
            let body = Bytes::from(
                serde_json::to_vec(&json!({
                    "jsonrpc":"2.0", "id":"details-invalid-request",
                    "method":"get_hf_download_details", "params":params,
                }))
                .unwrap(),
            );
            let response = handle_rpc(State(state.clone()), body).await.into_response();
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), 65_536)
                .await
                .unwrap();
            let value = invalid_params_without_reason(serde_json::from_slice(&bytes).unwrap());
            assert_eq!(
                value,
                json!({
                    "jsonrpc":"2.0", "id":"details-invalid-request",
                    "error":{"code":-32602,"message":"Request parameters are invalid.","data":{"class":"invalid_request"}},
                })
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn backend_status_rpc_blocks_incomplete_setup_then_observes_fresh_readiness() {
        async fn status(state: &Arc<AppState>, id: &str) -> Value {
            let request = Bytes::from(
                serde_json::to_vec(&json!({
                    "jsonrpc":"2.0", "id":id,
                    "method":"get_backend_status", "params":{},
                }))
                .unwrap(),
            );
            let response = handle_rpc(State(state.clone()), request)
                .await
                .into_response();
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), 65_536)
                .await
                .unwrap();
            serde_json::from_slice(&bytes).unwrap()
        }

        let temp = TempDir::new().unwrap();
        let base = temp.path().join("launcher-data/llama-cpp");
        let python = base.join("venv/bin/python");
        let probe = python.with_file_name("python.probes");
        let marker = base.join("setup-incomplete");
        let interpreter = r#"#!/bin/sh
if test "$#" = 4 && test "$1" = '-I' && test "$2" = '-B' && test "$3" = '-c' && test "$4" = 'import torch, transformers, gguf, sentencepiece, numpy, google.protobuf, safetensors'; then
 printf 'probe\n' >> "$0.probes"
 exit 0
fi
printf 'rejected\n' >> "$0.rejected"
exit 9
"#;
        for (relative, contents) in [
            ("venv/bin/python", interpreter),
            ("build/bin/llama-quantize", "#!/bin/sh\nexit 9\n"),
            ("build/bin/llama-imatrix", "#!/bin/sh\nexit 9\n"),
            (
                "source/convert_hf_to_gguf.py",
                "fixture conversion script\n",
            ),
        ] {
            let path = base.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            // Keep writable executable descriptors out of parallel test forks.
            let written = std::process::Command::new("/bin/sh")
                .args([
                    "-c",
                    "printf '%s' \"$2\" > \"$1\" && chmod 700 \"$1\"",
                    "fixture",
                ])
                .arg(path)
                .arg(contents)
                .output()
                .unwrap();
            assert!(written.status.success());
        }
        std::fs::write(&marker, []).unwrap();
        // Construct the API after persisted invalidation: no old owner state
        // may be required to keep this otherwise usable environment blocked.
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        let blocked = status(&state, "incomplete-setup").await;
        assert_eq!(blocked["jsonrpc"], "2.0");
        assert_eq!(blocked["id"], "incomplete-setup");
        assert!(blocked.get("error").is_none());
        assert_eq!(blocked["result"]["success"], true);
        let backends = blocked["result"]["backends"].as_array().unwrap();
        assert_eq!(backends.len(), 4);
        let llama = backends
            .iter()
            .position(|backend| backend["backend"] == "llama_cpp")
            .unwrap();
        assert_eq!(backends[llama]["ready"], false);
        assert!(!probe.exists(), "incomplete setup must not run imports");
        assert_eq!(std::fs::metadata(&marker).unwrap().len(), 0);

        // Fixture-only completion simulates the producer's publication. This
        // read must obtain a fresh answer, without changing the RPC payload.
        std::fs::remove_file(&marker).unwrap();
        let ready = status(&state, "completed-setup").await;
        let mut expected = blocked.clone();
        expected["id"] = json!("completed-setup");
        expected["result"]["backends"][llama]["ready"] = json!(true);
        assert_eq!(ready, expected);
        assert_eq!(std::fs::read_to_string(&probe).unwrap(), "probe\n");
        assert!(!python.with_file_name("python.rejected").exists());
        for response in [blocked, ready] {
            assert!(!response
                .to_string()
                .contains(temp.path().to_string_lossy().as_ref()));
        }
        state.api.shutdown_conversion_setup().await.unwrap();
        for effect in [
            "conversion-setup.lock",
            "converter-venv",
            "converter-scripts",
            "nvfp4",
            "sherry",
        ] {
            assert!(!temp.path().join("launcher-data").join(effect).exists());
        }
        assert!(!base.join("source/.git").exists());
        assert!(!base.join("build/CMakeCache.txt").exists());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn base_readiness_rpc_distinguishes_not_ready_failure_and_closed_without_setup() {
        async fn check(state: &Arc<AppState>, id: &str) -> Value {
            let request = Bytes::from(
                serde_json::to_vec(&json!({
                    "jsonrpc": "2.0", "id": id,
                    "method": "check_conversion_environment", "params": {},
                }))
                .unwrap(),
            );
            let response = handle_rpc(State(state.clone()), request)
                .await
                .into_response();
            assert_eq!(response.status(), StatusCode::OK);
            let body = axum::body::to_bytes(response.into_body(), 65_536)
                .await
                .unwrap();
            serde_json::from_slice(&body).unwrap()
        }

        for kind in ["missing", "nonzero", "invalid", "directory", "signal"] {
            let temp = TempDir::new().unwrap();
            let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
            let python = temp.path().join("launcher-data/converter-venv/bin/python");
            if kind == "directory" {
                std::fs::create_dir_all(&python).unwrap();
            } else if kind != "missing" {
                std::fs::create_dir_all(python.parent().unwrap()).unwrap();
                let script = if kind == "invalid" {
                    "private-invalid-executable".to_string()
                } else {
                    let terminal = if kind == "signal" {
                        "kill -TERM $$"
                    } else {
                        "exit 3"
                    };
                    format!(
                        r#"#!/bin/sh
if test "$#" = 4 && test "$1" = '-I' && test "$2" = '-B' && test "$3" = '-c' && test "$4" = 'import numpy, sentencepiece; from gguf import GGUFReader, GGUFWriter; from gguf.quants import dequantize; from jinja2.sandbox import ImmutableSandboxedEnvironment; from safetensors import safe_open; from safetensors.numpy import save_file'; then
 printf 'probe\n' >> "$0.probes"
 printf 'private-probe-diagnostic\n' >&2
 {terminal}
fi
printf 'rejected\n' >> "$0.rejected"
exit 9
"#
                    )
                };
                // A separate writer owns the writable executable descriptor;
                // unrelated parallel test forks cannot inherit it (ETXTBSY).
                let written = std::process::Command::new("/bin/sh")
                    .args([
                        "-c",
                        "printf '%s' \"$2\" > \"$1\" && chmod 700 \"$1\"",
                        "fixture",
                    ])
                    .arg(&python)
                    .arg(script)
                    .output()
                    .unwrap();
                assert!(
                    written.status.success(),
                    "fixture executable writer completed"
                );
            }
            let request_id = format!("base-probe-{kind}");
            let response = check(&state, &request_id).await;
            let failed = matches!(kind, "invalid" | "directory" | "signal");
            if failed {
                assert_eq!(response["id"], json!(request_id), "{kind}");
                assert_eq!(response["error"]["code"], -32003, "{kind}");
                assert_eq!(
                    response["error"]["data"]["class"], "operation_failed",
                    "{kind}"
                );
                // The reason names the failed conversion check.
                assert!(
                    response["error"]["message"]
                        .as_str()
                        .is_some_and(|message| message.starts_with("Model conversion failed")),
                    "{kind}: {response}"
                );
            } else {
                assert_eq!(
                    response,
                    json!({"jsonrpc":"2.0", "id":request_id, "result":{"success":true,"ready":false}}),
                    "{kind}"
                );
            }
            assert!(!response.to_string().contains("private-"));
            assert!(!response
                .to_string()
                .contains(&temp.path().to_string_lossy().to_string()));
            if matches!(kind, "nonzero" | "signal") {
                assert_eq!(
                    std::fs::read_to_string(python.with_file_name("python.probes")).unwrap(),
                    "probe\n"
                );
                assert!(
                    !python.with_file_name("python.rejected").exists(),
                    "only the import probe may run"
                );
            }
            assert_eq!(state.api.shutdown_conversion_setup().await.is_err(), failed);
            let closed_id = format!("closed-{kind}");
            assert_eq!(
                check(&state, &closed_id).await,
                json!({
                    "jsonrpc":"2.0", "id":closed_id, "error": {
                        "code":-32004, "message":"Model conversion cancelled",
                        "data":{"class":"cancelled"},
                    },
                })
            );
            for effect in [
                "converter-scripts",
                "conversion-setup.lock",
                "llama-cpp",
                "nvfp4",
                "sherry",
            ] {
                assert!(
                    !temp.path().join("launcher-data").join(effect).exists(),
                    "probe must not create setup effect {effect}"
                );
            }
            if kind == "missing" {
                assert!(!temp.path().join("launcher-data/converter-venv").exists());
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn backend_setup_rpc_admission_reuses_receipts_and_requires_explicit_retry() {
        async fn rpc(state: &Arc<AppState>, method: &str, params: Value) -> Value {
            let body = Bytes::from(
                serde_json::to_vec(
                    &json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}),
                )
                .unwrap(),
            );
            let response = handle_rpc(State(state.clone()), body).await.into_response();
            let bytes = axum::body::to_bytes(response.into_body(), 65_536)
                .await
                .unwrap();
            serde_json::from_slice(&bytes).unwrap()
        }
        async fn completed(state: &Arc<AppState>) -> Value {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    let response =
                        rpc(state, "get_backend_setup", json!({"backend":"nvfp4"})).await;
                    assert!(response.get("error").is_none(), "{response}");
                    let setup = &response["result"]["setup"];
                    match setup["status"].as_str() {
                        Some("completed") => return setup.clone(),
                        Some("in_progress") => {
                            tokio::time::sleep(std::time::Duration::from_millis(5)).await
                        }
                        _ => panic!("unexpected setup outcome: {response}"),
                    }
                }
            })
            .await
            .expect("controlled RPC setup completed")
        }
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        let python = temp.path().join("launcher-data/nvfp4/venv/bin/python");
        std::fs::create_dir_all(python.parent().unwrap()).unwrap();
        let fixture = r#"#!/bin/sh
if test "$#" = 4 && test "$1" = '-I' && test "$2" = '-B' && test "$3" = '-c' && test "$4" = "import torch; from transformers import AutoModelForCausalLM, AutoTokenizer; import modelopt.torch.quantization; from modelopt.torch.export import export_hf_checkpoint; assert hasattr(modelopt.torch.quantization, 'NVFP4_DEFAULT_CFG')"; then
 printf 'probe\n' >> "$0.probes"
 exit 0
fi
printf 'rejected\n' >> "$0.rejected"
exit 9
"#;
        // The writer child owns the executable's writable descriptor, avoiding
        // inheritance by unrelated forks in the multithreaded Rust test host.
        let written = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                "printf '%s' \"$2\" > \"$1\" && chmod 700 \"$1\"",
                "fixture",
            ])
            .arg(&python)
            .arg(fixture)
            .output()
            .unwrap();
        assert!(
            written.status.success(),
            "{}",
            String::from_utf8_lossy(&written.stderr)
        );
        let admitted = rpc(&state, "start_backend_setup", json!({"backend":"nvfp4"})).await;
        assert_eq!(admitted["result"]["success"], true, "{admitted}");
        let first = completed(&state).await;
        assert_eq!(
            admitted["result"]["setup"]["operationId"],
            first["operationId"]
        );
        assert_eq!(first["error"], Value::Null);
        let attached = rpc(&state, "start_backend_setup", json!({"backend":"nvfp4"})).await;
        assert_eq!(attached["result"]["setup"], first);
        let next = rpc(
            &state,
            "start_backend_setup",
            json!({"backend":"nvfp4","expected_previous_operation_id":first["operationId"]}),
        )
        .await;
        let successor = completed(&state).await;
        assert_ne!(successor["operationId"], first["operationId"]);
        assert_eq!(
            next["result"]["setup"]["operationId"],
            successor["operationId"]
        );
        let stale = rpc(
            &state,
            "start_backend_setup",
            json!({"backend":"nvfp4","expected_previous_operation_id":first["operationId"]}),
        )
        .await;
        assert_eq!(stale["result"]["setup"], successor);
        assert_eq!(
            std::fs::read_to_string(python.with_file_name("python.probes")).unwrap(),
            "probe\nprobe\n"
        );
        assert!(
            !python.with_file_name("python.rejected").exists(),
            "fixture never received an installer command"
        );
        state.api.shutdown_conversion_setup().await.unwrap();
        let retained = rpc(&state, "get_backend_setup", json!({"backend":"nvfp4"})).await;
        assert_eq!(retained["result"]["setup"], successor);
        let closed = rpc(&state, "start_backend_setup", json!({"backend":"nvfp4"})).await;
        assert_eq!(closed["error"]["code"], -32004);
    }

    #[tokio::test]
    async fn backend_setup_rpc_idle_invalid_obsolete_and_closed_admission_do_not_install() {
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        for closed in [false, true] {
            if closed {
                state.api.shutdown_conversion_setup().await.unwrap();
            }
            for backend in ["python_conversion", "llama_cpp", "nvfp4", "sherry"] {
                let mut requests = vec![
                    ("get_backend_setup", json!({"backend":backend}), true),
                    (
                        "start_backend_setup",
                        json!({"backend":backend,"expected_previous_operation_id":"00112233-4455-4677-8899-aabbccddeeff"}),
                        false,
                    ),
                    (
                        "start_backend_setup",
                        json!({"backend":backend,"force":true}),
                        false,
                    ),
                    ("get_backend_setup", json!({"backend":backend}), true),
                ];
                if closed {
                    requests.push(("start_backend_setup", json!({"backend":backend}), false));
                }
                for (method, params, success) in requests {
                    let body = Bytes::from(
                        serde_json::to_vec(
                            &json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}),
                        )
                        .unwrap(),
                    );
                    let response = handle_rpc(State(state.clone()), body).await.into_response();
                    let bytes = axum::body::to_bytes(response.into_body(), 65_536)
                        .await
                        .unwrap();
                    let value: Value = serde_json::from_slice(&bytes).unwrap();
                    if success {
                        assert_eq!(value["result"], json!({"success":true,"setup":null}));
                    } else {
                        assert!(value.get("error").is_some(), "{value}");
                        assert!(value.get("result").is_none(), "{value}");
                        let expected_code = if closed && params.get("force").is_none() {
                            -32004
                        } else {
                            -32602
                        };
                        assert_eq!(value["error"]["code"], expected_code, "{value}");
                    }
                }
            }
        }
        for path in [
            "converter-venv",
            "converter-scripts",
            "conversion-setup.lock",
            "llama-cpp",
            "nvfp4",
            "sherry",
        ] {
            assert!(!temp.path().join("launcher-data").join(path).exists());
        }
    }

    #[tokio::test]
    async fn conversion_setup_rpc_idle_and_obsolete_token_do_not_install() {
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        for (method, params, success) in [
            ("get_conversion_setup", json!({}), true),
            (
                "start_conversion_setup",
                json!({"expected_previous_operation_id":"2e038924-e0e3-4266-95ef-f7a02997b7b6"}),
                false,
            ),
            ("start_conversion_setup", json!({"force":true}), false),
            ("get_conversion_setup", json!({}), true),
        ] {
            let body = Bytes::from(
                serde_json::to_vec(
                    &json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}),
                )
                .unwrap(),
            );
            let response = handle_rpc(State(state.clone()), body).await.into_response();
            let bytes = axum::body::to_bytes(response.into_body(), 65_536)
                .await
                .unwrap();
            let value: Value = serde_json::from_slice(&bytes).unwrap();
            if success {
                assert_eq!(value["result"], json!({"success":true,"setup":null}));
            } else {
                assert_eq!(value["error"]["code"], -32602, "{value}");
            }
        }
        for path in [
            "converter-venv",
            "converter-scripts",
            "conversion-setup.lock",
        ] {
            assert!(!temp.path().join("launcher-data").join(path).exists());
        }
    }

    #[tokio::test]
    async fn conversion_remaining_rpc_outcomes_need_no_native_setup() {
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        for (method, params) in [
            (
                "cancel_model_conversion",
                json!({"conversion_id":"missing"}),
            ),
            ("get_supported_quant_types", json!({})),
            ("get_backend_status", json!({})),
        ] {
            let body = Bytes::from(
                serde_json::to_vec(
                    &json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}),
                )
                .unwrap(),
            );
            let response = handle_rpc(State(state.clone()), body).await.into_response();
            let bytes = axum::body::to_bytes(response.into_body(), 65_536)
                .await
                .unwrap();
            let value: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(value["result"]["success"], true, "{method}: {value}");
            match method {
                "cancel_model_conversion" => assert_eq!(value["result"]["cancelled"], false),
                "get_supported_quant_types" => {
                    let options = value["result"]["quant_types"].as_array().unwrap();
                    assert_eq!(options.len(), 1);
                    assert_eq!(options[0]["name"], "F16");
                    assert_eq!(options[0]["bitsPerWeight"], 16.0);
                    assert_eq!(options[0]["backend"], "python_conversion");
                    assert_eq!(options[0]["imatrixRecommended"], false);
                }
                "get_backend_status" => {
                    let backends = value["result"]["backends"].as_array().unwrap();
                    assert_eq!(backends.len(), 4);
                    assert!(backends.iter().all(|backend| backend["ready"] == false));
                }
                _ => unreachable!(),
            }
        }
        assert!(!temp.path().join("launcher-data/llama-cpp").exists());
    }

    #[tokio::test]
    async fn conversion_read_rpc_preserves_missing_progress_and_empty_list() {
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        for (method, params, expected) in [
            (
                "get_conversion_progress",
                json!({"conversion_id":"missing"}),
                json!({"success":true,"progress":null}),
            ),
            (
                "list_model_conversions",
                json!({}),
                json!({"success":true,"conversions":[]}),
            ),
        ] {
            let body = Bytes::from(
                serde_json::to_vec(
                    &json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}),
                )
                .unwrap(),
            );
            let response = handle_rpc(State(state.clone()), body).await.into_response();
            let bytes = axum::body::to_bytes(response.into_body(), 16_384)
                .await
                .unwrap();
            let value: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(value["result"], expected);
            assert!(value.get("error").is_none());
        }
    }

    #[tokio::test]
    async fn link_health_rpc_preserves_headless_read_and_failure_contracts() {
        use pumas_library::model_library::{LinkEntry, LinkType};
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        let request = |params| {
            Bytes::from(
                serde_json::to_vec(&json!({
                    "jsonrpc": "2.0", "id": 1, "method": "get_link_health", "params": params,
                }))
                .unwrap(),
            )
        };
        for params in [json!({}), json!({"version_tag": "currently-unfiltered"})] {
            let response = handle_rpc(State(state.clone()), request(params))
                .await
                .into_response();
            let bytes = axum::body::to_bytes(response.into_body(), 16_384)
                .await
                .unwrap();
            let value: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(value["result"]["success"], true);
            assert_eq!(value["result"]["status"], "healthy");
            assert_eq!(value["result"]["total_links"], 0);
            assert!(value.get("error").is_none());
        }
        let response = handle_rpc(State(state.clone()), request(json!({"unexpected": true})))
            .await
            .into_response();
        let bytes = axum::body::to_bytes(response.into_body(), 16_384)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["error"]["code"], -32602);

        let blocker = temp.path().join("private-inspection-blocker");
        std::fs::write(&blocker, b"preserve").unwrap();
        state
            .api
            .model_library()
            .link_registry()
            .read()
            .await
            .register(LinkEntry {
                model_id: "llm/example/model".into(),
                source: blocker.clone(),
                target: blocker.join("child"),
                link_type: LinkType::Copy,
                created_at: "2026-09-06T00:00:00Z".into(),
                app_id: "embedded-consumer".into(),
                app_version: None,
            })
            .await
            .unwrap();
        let response = handle_rpc(State(state.clone()), request(json!({})))
            .await
            .into_response();
        let bytes = axum::body::to_bytes(response.into_body(), 16_384)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["error"]["code"], -32603);
        assert!(value.get("result").is_none());
        // The failure names what could not be inspected.
        assert!(value["error"]["message"]
            .as_str()
            .is_some_and(|message| !message.is_empty()
                && message != "The request could not be completed due to an internal error."));
        assert_eq!(std::fs::read(blocker).unwrap(), b"preserve");
    }

    #[tokio::test]
    async fn download_push_validates_library_identity_and_carries_download_reasons() {
        for (model_id, event_name) in [
            ("llm/acme/model", "model-download-update"),
            ("../outside", "model-download-error"),
        ] {
            let notification: ModelDownloadUpdateNotification = serde_json::from_value(json!({
                "cursor": "download:1",
                "snapshot": {"cursor": "download:1", "revision": 1, "downloads": [{
                    "downloadId": "push-fixture", "libraryModelId": model_id,
                    "status": "downloading", "error": "No space left on device token=abc123",
                }]},
                "stale_cursor": false, "snapshot_required": true,
            }))
            .unwrap();
            let event = model_download_update_sse_event(&notification);
            let response = Sse::new(stream::iter([Ok::<_, Infallible>(event)])).into_response();
            let body = axum::body::to_bytes(response.into_body(), 16_384)
                .await
                .unwrap();
            let wire = std::str::from_utf8(&body).unwrap();
            assert!(wire.contains(event_name));
            // The download's own reason reaches the desktop; credentials do not.
            assert!(!wire.contains("abc123"));
            if event_name == "model-download-update" {
                assert!(wire.contains("\"libraryModelId\":\"llm/acme/model\""));
                assert!(wire.contains("No space left on device token=[redacted]"));
            } else {
                // An invalid library identity rejects the whole row.
                assert!(!wire.contains("No space left on device"));
                assert!(!wire.contains("../outside"));
                assert!(!wire.contains("model-download-update"));
            }
        }
    }

    #[test]
    fn test_json_rpc_response_success() {
        let response = JsonRpcResponse::success(Some(json!(1)), json!({"data": "test"}));
        assert!(response.error.is_none());
        assert!(response.result.is_some());
    }

    #[test]
    fn test_json_rpc_response_error() {
        let response = JsonRpcResponse::error(Some(json!(1)), PublicError::internal());
        assert!(response.error.is_some());
        assert!(response.result.is_none());
        assert_eq!(response.error.unwrap().code, -32603);
    }

    #[tokio::test]
    async fn test_detect_sandbox() {
        let (is_sandboxed, sandbox_type, _) = detect_sandbox_environment().await;
        // In normal development, we're not sandboxed
        // This test verifies the function runs without error
        assert!(!is_sandboxed || ["flatpak", "snap", "docker", "appimage"].contains(&sandbox_type));
    }

    #[tokio::test]
    async fn disabled_hf_download_commands_return_unavailable() {
        let temp_dir = TempDir::new().unwrap();
        let state = test_support::build_test_app_state(temp_dir.path()).await;

        for command in [
            RpcCommand::GetModelDownloadStatus {
                download_id: "missing".to_string(),
            },
            RpcCommand::CancelModelDownload {
                download_id: "missing".to_string(),
            },
            RpcCommand::PauseModelDownload {
                download_id: "missing".to_string(),
            },
            RpcCommand::ResumeModelDownload {
                download_id: "missing".to_string(),
            },
            RpcCommand::ListModelDownloads,
        ] {
            let error = match dispatch_admitted_command(&state, command).await {
                Err(RpcDispatchError::Domain(error)) => PublicError::from(&error),
                _ => panic!("disabled HF command did not return a domain error"),
            };
            assert_eq!(error.code, -32000);
            assert_eq!(error.class, crate::contract::PublicErrorClass::Unavailable);
            assert_eq!(
                error.message,
                "Configuration error: HuggingFace client not initialized"
            );
        }

        let partial = match dispatch_admitted_command(
            &state,
            RpcCommand::ResumePartialDownload {
                model_id: pumas_library::model_library::DownloadRecoveryModelId::parse(
                    "llm/acme/model",
                )
                .unwrap(),
                recovery_token: pumas_library::model_library::DownloadRecoveryToken::parse(
                    &format!("v1:{}", "a".repeat(64)),
                )
                .unwrap(),
            },
        )
        .await
        {
            Ok(outcome) => outcome.into_value().unwrap(),
            Err(_) => panic!("disabled partial recovery did not return its typed outcome"),
        };
        assert_eq!(
            partial,
            serde_json::json!({
                "success": false,
                "action": "none",
                "download_id": null,
                "status": null,
                "reason_code": "hf_client_unavailable",
                "error": "The partial download could not be resumed."
            })
        );
    }
    #[tokio::test]
    async fn shutdown_refuses_rpc_commands_after_decoding_but_repeats_acknowledgement() {
        let temp = TempDir::new().unwrap();
        let state = Arc::new(test_support::build_test_app_state(temp.path()).await);
        state.shutdown_request.request();
        for (method, expected) in [
            ("health_check", StatusCode::SERVICE_UNAVAILABLE),
            ("shutdown", StatusCode::OK),
        ] {
            let body = Bytes::from(
                serde_json::to_vec(&json!({"jsonrpc":"2.0", "id":1, "method":method, "params":{}}))
                    .unwrap(),
            );
            let response = handle_rpc(State(state.clone()), body).await.into_response();
            assert_eq!(response.status(), expected);
            let bytes = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            let value: Value = serde_json::from_slice(&bytes).unwrap();
            if method == "shutdown" {
                assert_eq!(value["result"]["status"], "shutting_down");
            } else {
                assert_eq!(value["error"]["code"], -32000);
            }
        }
    }
}
