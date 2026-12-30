//! Additive selected-model capabilities and closed typed operations.
pub(super) mod audio;
mod decision;
pub(super) mod ffmpeg;
mod fresh_media;
mod fresh_picture;
mod generation;
mod kept_area;
mod mesh;
mod modality;
mod parts;
mod projection;
mod remote;
mod runtime_modalities;
mod sd_cpp;
mod speech;
#[cfg(test)]
mod speech_tests;
mod stream;
#[cfg(test)]
pub(super) mod tests;
pub(super) mod torch_image;
pub(super) mod types;
#[cfg(test)]
mod video_tests;
pub(super) mod vision;
#[cfg(test)]
mod vision_tests;
mod webp_codes;

pub(super) use self::stream::Decoder as SseDecoder;
use self::types::*;
use super::engine_exit::EngineWatch;
use super::openai_gateway::{self, AccessTo, OpenAiServedModelLookup};
use super::remote_models;
use crate::access::{self, Caller};
use crate::request_record::{self, Ending, RequestRecord};
use crate::request_scheduler::Hints;
use crate::{http_transport::RequestDisconnect, server::AppState};
use axum::{
    body::{to_bytes, Bytes},
    extract::{OriginalUri, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Extension, Json,
};
#[cfg(test)]
pub(crate) use fresh_media::samples;
pub(crate) use fresh_media::{rewrite_files, Readers, Unread};
use pumas_library::{
    models::{RuntimeProviderId, ServedModelStatus},
    remote_providers::DiscoveredRemoteModel,
    OpenAiGatewayEndpoint,
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

fn error(
    status: StatusCode,
    id: Option<String>,
    rejection: impl Into<Rejection>,
    admitted: bool,
) -> Response {
    (
        status,
        Json(ErrorResponse {
            contract_version: CONTRACT_VERSION,
            request_id: id,
            error: OperationError::new(rejection.into(), admitted),
        }),
    )
        .into_response()
}
/// Reject before admission with the status that matches the code.
fn reject(id: Option<String>, rejection: impl Into<Rejection>) -> Response {
    let rejection = rejection.into();
    error(status_for(rejection.code), id, rejection, false)
}
/// Who reads the files of a request.
pub(crate) enum FilesFor {
    Runtime,
    /// A cloud provider, by the rules for its requests.
    Cloud,
    /// Nobody: the request is refused.
    Refused(Response),
}

/// Decide who reads the files in `body`, a request to `path`, before Pumas
/// does. Whatever else is wrong with the request is for its handler to say.
pub(crate) async fn files_for(
    state: &AppState,
    caller: &Caller,
    path: &str,
    body: &serde_json::Value,
) -> FilesFor {
    let text = |name| body.get(name).and_then(serde_json::Value::as_str);
    let refused = |code, reason: String| {
        FilesFor::Refused(match openai_gateway::operation_names(path) {
            Some(_) => access::refusal(path, status_for(code), code, &reason),
            None => reject(readable_request_id(body), Rejection::new(code, reason)),
        })
    };
    let Some(model) = text("model") else {
        let reason = "the request must name a model";
        return refused(ErrorCode::InvalidRequest, reason.to_owned());
    };
    // The operation of a typed request is known once it is resolved.
    let operation = openai_gateway::operation_names(path).unwrap_or_default();
    let find = async |caller: &Caller| {
        let operation = &operation;
        let access = AccessTo { caller, operation };
        openai_gateway::find_selected_served_model(state, access, model, text("profile")).await
    };
    // The request's record is told by whoever answers it.
    let mut found = find(&caller.principal().clone().into()).await;
    if matches!(found, Ok(OpenAiServedModelLookup::Denied(_))) {
        // It may be a model that is loaded when it is asked for.
        let operation = &operation;
        let access = AccessTo { caller, operation };
        let profile = text("profile");
        let endpoint = openai_gateway::endpoint_of(path);
        found = openai_gateway::select_served_model(state, access, model, profile, endpoint).await;
    }
    match found {
        Ok(OpenAiServedModelLookup::Denied(denial)) => {
            refused(ErrorCode::AccessDenied, denial.reason)
        }
        Ok(OpenAiServedModelLookup::Refused(refusal)) => refused(refusal.code, refusal.reason),
        Ok(OpenAiServedModelLookup::Remote(_)) => FilesFor::Cloud,
        _ => FilesFor::Runtime,
    }
}

/// The model a caller named.
enum Selected {
    Local(Box<ServedModelStatus>),
    Remote(Box<DiscoveredRemoteModel>),
}

/// The model of that name. With `wait_for` it is for a request, which may wait
/// for one that is not loaded, for one of these operations (empty: for any).
async fn named(
    state: &AppState,
    caller: &Caller,
    model: &str,
    profile: Option<&str>,
    wait_for: Option<&[pumas_library::access::OperationName]>,
) -> Result<Selected, Rejection> {
    let target = match profile {
        Some(profile) => format!("model \"{model}\" on profile \"{profile}\""),
        None => format!("model \"{model}\""),
    };
    // What it is used for is known, and decided, once it is resolved.
    let access = AccessTo {
        caller,
        operation: &[],
    };
    let mut found = openai_gateway::find_for_request(state, access, model, profile).await;
    if let (
        Some(operation),
        Ok(OpenAiServedModelLookup::NotFound | OpenAiServedModelLookup::Denied(_)),
    ) = (wait_for, &found)
    {
        // It is loaded only for what the caller may have it do.
        let access = AccessTo { caller, operation };
        let waited = openai_gateway::select_served_model(state, access, model, profile, None).await;
        if !matches!(
            waited,
            Ok(OpenAiServedModelLookup::NotFound | OpenAiServedModelLookup::Denied(_))
        ) {
            found = waited;
        }
    }
    match found {
        Ok(OpenAiServedModelLookup::Found(model)) => Ok(Selected::Local(model)),
        Ok(OpenAiServedModelLookup::Remote(model)) => Ok(Selected::Remote(model)),
        Ok(OpenAiServedModelLookup::NotFound) => Err(Rejection::new(
            ErrorCode::ModelNotFound,
            format!("no served {target}; list served models with GET /v1/served-models"),
        )),
        Ok(OpenAiServedModelLookup::Ambiguous { message, .. }) => {
            Err(Rejection::new(ErrorCode::AmbiguousModel, message))
        }
        Ok(OpenAiServedModelLookup::Unavailable(unroutable)) => Err(Rejection::new(
            ErrorCode::CapabilityUnavailable,
            format!("{target} cannot be routed now: {}", unroutable.reason),
        )),
        Ok(OpenAiServedModelLookup::Denied(denial)) => {
            Err(Rejection::new(ErrorCode::AccessDenied, denial.reason))
        }
        Ok(OpenAiServedModelLookup::Refused(refusal)) => {
            Err(Rejection::new(refusal.code, refusal.reason))
        }
        Err(_) => Err(Rejection::new(
            ErrorCode::CapabilityUnavailable,
            format!("serving status for {target} could not be read"),
        )),
    }
}
pub async fn handle_capabilities(
    State(state): State<Arc<AppState>>,
    caller: Caller,
    query: Result<Query<CapabilityQuery>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let query = match query {
        Ok(Query(query)) => query,
        Err(rejection) => return reject(None, Rejection::invalid(rejection.body_text())),
    };
    if !projection::valid_model(&query.model) {
        return reject(
            None,
            Rejection::invalid("model is not a valid served alias"),
        );
    }
    if let Some(Err(rejection)) = query.profile.as_deref().map(projection::valid_profile) {
        return reject(None, rejection);
    }
    let policy = match access_policy(&state) {
        Ok(policy) => policy,
        Err(rejection) => return reject(None, rejection),
    };
    let served = match named(
        &state,
        &caller,
        &query.model,
        query.profile.as_deref(),
        None,
    )
    .await
    {
        Ok(Selected::Local(model)) => model,
        Ok(Selected::Remote(model)) => {
            let described = remote_models::capabilities(&state, &model, &policy, &caller);
            return Json(ModelCapabilitiesReply::Described(Box::new(described))).into_response();
        }
        Err(rejection) => return reject(None, rejection),
    };
    let (modalities, mut capabilities) = describe(&state, &served).await;
    keep_allowed(&policy, &caller, &served, &mut capabilities);
    let license = model_license(&state, &served.model_id).await;
    Json(ModelCapabilitiesReply::Described(Box::new(
        CapabilitiesResponse {
            supported_contract_versions: vec![CONTRACT_VERSION],
            model: query.model,
            profile: served.profile_id.as_str().to_owned(),
            max_request_bytes: MAX_BYTES,
            max_response_bytes: MAX_BYTES,
            max_stream_event_bytes: MAX_EVENT_BYTES,
            context_tokens: served.context_size,
            license,
            modalities,
            capabilities,
            tool_calls: served.tool_calls.clone(),
            reasoning: served.reasoning.clone(),
            execution_location: remote_models::execution_location(&served),
            remote: None,
            pricing: None,
            pricing_reason: None,
            data_controls: Default::default(),
        },
    )))
    .into_response()
}

fn access_policy(state: &AppState) -> Result<pumas_library::access::AccessPolicy, Rejection> {
    state.api.access_policy().map_err(|_| {
        Rejection::new(
            ErrorCode::CapabilityUnavailable,
            "the access policy could not be read",
        )
    })
}

/// Keep the capabilities the caller may use.
fn keep_allowed(
    policy: &pumas_library::access::AccessPolicy,
    caller: &Caller,
    served: &ServedModelStatus,
    capabilities: &mut Vec<CapabilityDescriptor>,
) {
    capabilities.retain(|descriptor| {
        caller
            .decide(
                policy,
                &served.model_id,
                &access::capability_names(descriptor.capability),
            )
            .is_allowed()
    });
}

/// The license the library records for a model, when it records one.
async fn model_license(state: &AppState, model_id: &str) -> Option<ModelLicense> {
    let record = state
        .api
        .model_library()
        .get_model(model_id)
        .await
        .ok()
        .flatten()?;
    license_of(&record.metadata)
}

fn license_of(metadata: &serde_json::Value) -> Option<ModelLicense> {
    let text = |pointer: &str| {
        metadata
            .pointer(pointer)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let stored = |artifact: &str| {
        let status = text(&format!("/{artifact}/status"));
        status
            .is_some_and(|status| status == "stored")
            .then(|| text(&format!("/{artifact}/path")))
            .flatten()
    };
    // `license_status` holds a placeholder such as `license_unknown` while the
    // library has no license; that is not a declared license and must not
    // hide the model card's.
    let declared = |pointer: &str| {
        text(pointer)
            .filter(|value| !pumas_library::model_library::license_status_unresolved(Some(value)))
    };
    Some(ModelLicense {
        declared: declared("/license_status").or_else(|| declared("/model_card/license"))?,
        license_file: stored("license_artifact"),
        model_card_file: stored("model_card_artifact"),
    })
}

/// List every served (model, profile) pair with its current capabilities.
pub async fn handle_served_models(State(state): State<Arc<AppState>>, caller: Caller) -> Response {
    let policy = match access_policy(&state) {
        Ok(policy) => policy,
        Err(rejection) => return reject(None, rejection),
    };
    let snapshot = match state.api.get_serving_status().await {
        Ok(response) => response.snapshot,
        Err(_) => {
            return reject(
                None,
                Rejection::new(
                    ErrorCode::CapabilityUnavailable,
                    "serving status could not be read",
                ),
            )
        }
    };
    let mut served = snapshot.served_models;
    served.sort_by(|left, right| {
        served_alias(left)
            .cmp(served_alias(right))
            .then_with(|| left.profile_id.as_str().cmp(right.profile_id.as_str()))
    });
    served.dedup_by(|right, left| {
        served_alias(left) == served_alias(right) && left.profile_id == right.profile_id
    });
    let mut alias_count = std::collections::HashMap::<String, usize>::new();
    for model in &served {
        *alias_count
            .entry(served_alias(model).to_owned())
            .or_default() += 1;
    }
    // Only now: a request by a shared name needs its profile also when the
    // caller may not use the other model of that name.
    served.retain(|model| caller.decide(&policy, &model.model_id, &[]).is_allowed());
    let described =
        futures::future::join_all(served.iter().map(|model| describe(&state, model))).await;
    let licenses = futures::future::join_all(
        served
            .iter()
            .map(|model| model_license(&state, &model.model_id)),
    )
    .await;
    let models = served.iter().zip(described).zip(licenses).map(
        |((model, (modalities, mut capabilities)), license)| {
            keep_allowed(&policy, &caller, model, &mut capabilities);
            ServedModelEntry {
                model: served_alias(model).to_owned(),
                profile: model.profile_id.as_str().to_owned(),
                model_id: model.model_id.clone(),
                provider: enum_name(&model.provider),
                load_state: enum_name(&model.load_state),
                context_tokens: model.context_size,
                profile_required: alias_count[served_alias(model)] > 1,
                license,
                modalities,
                capabilities,
                tool_calls: model.tool_calls.clone(),
                reasoning: model.reasoning.clone(),
                execution_location: remote_models::execution_location(model),
                remote: None,
                pricing: None,
                pricing_reason: None,
                data_controls: Default::default(),
            }
        },
    );
    let remote = remote_models::granted(&state, &policy, &caller);
    let mut models: Vec<_> = models
        .chain(
            remote
                .iter()
                .map(|model| remote_models::served_entry(&state, model, &policy, &caller)),
        )
        .collect();
    models.sort_by(|left, right| (&left.model, &left.profile).cmp(&(&right.model, &right.profile)));
    Json(ServedModelsResponse {
        supported_contract_versions: vec![CONTRACT_VERSION],
        max_request_bytes: MAX_BYTES,
        max_response_bytes: MAX_BYTES,
        max_stream_event_bytes: MAX_EVENT_BYTES,
        models,
    })
    .into_response()
}
/// The typed model operations offered over JSON-RPC, for the desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RpcOperation {
    /// `run_model_operation`: `{"request": <POST /v1/model-operations body>}`.
    Run,
    /// `get_served_models`: no params; the `GET /v1/served-models` body.
    ServedModels,
    /// `get_model_capabilities`: `{"model", "profile"?}`; the
    /// `GET /v1/capabilities` body.
    Capabilities,
    /// `list_generated_artifacts`: no params; the `GET /v1/artifacts` body.
    ListArtifacts,
    /// `delete_generated_artifact`: `{"id"}`; `{"deleted": true}`.
    DeleteArtifact,
}

pub(super) fn rpc_operation(method: &str) -> Option<RpcOperation> {
    match method {
        "run_model_operation" => Some(RpcOperation::Run),
        "get_served_models" => Some(RpcOperation::ServedModels),
        "get_model_capabilities" => Some(RpcOperation::Capabilities),
        "list_generated_artifacts" => Some(RpcOperation::ListArtifacts),
        "delete_generated_artifact" => Some(RpcOperation::DeleteArtifact),
        _ => None,
    }
}

/// Run a typed model operation for a JSON-RPC caller. The RPC result is the
/// HTTP route's own JSON body: a success envelope, or the error envelope with
/// its `code`, `outcome` and reason. A JSON-RPC caller has no disconnect
/// signal; shutdown and session stops still end an admitted operation.
pub(super) async fn rpc(
    state: Arc<AppState>,
    disconnect: Option<Extension<RequestDisconnect>>,
    operation: RpcOperation,
    params: &serde_json::Value,
) -> serde_json::Value {
    let response = match operation {
        RpcOperation::ListArtifacts => return reply_json(super::artifacts::rpc_list(&state).await),
        RpcOperation::DeleteArtifact => {
            return reply_json(super::artifacts::rpc_delete(&state, params).await)
        }
        // The JSON-RPC body limit bounds the request as the route's own does.
        RpcOperation::Run => {
            let id = params.get("request").and_then(readable_request_id);
            let mut caller = Caller::owner();
            let record = state.api.usage_ledger().ok().map(|ledger| {
                let start = request_record::start(&state, &caller, "rpc", None);
                let record = RequestRecord::begin(&ledger, start);
                let signal = disconnect.as_ref().map(|Extension(signal)| signal.clone());
                record.slot().set_hints(Hints::none(signal));
                record
            });
            if let Some(record) = record.clone() {
                caller = caller.with_record(record);
            }
            let ending = Ending::new(
                disconnect.as_ref().map(|Extension(signal)| signal.clone()),
                state.shutdown_request.clone(),
            );
            let response = match serde_json::from_value::<RunModelOperationParams>(params.clone()) {
                // A JSON-RPC reply is one JSON value; streamed events need SSE.
                Ok(RunModelOperationParams { request }) if request.stream => reject(
                    id,
                    Rejection::invalid(
                        "stream is not available over JSON-RPC; send stream: false, or stream through POST /v1/model-operations",
                    ),
                ),
                Ok(RunModelOperationParams { request }) => {
                    // The desktop's operations are the owner's generations,
                    // as `/v1` ones are: connector listeners pause for them.
                    let _owner = state.owner_activity.enter();
                    operate(state, &caller, disconnect, request).await
                }
                Err(error) => reject(
                    id,
                    Rejection::invalid(format!(
                        "params.request does not match the contract: {error}"
                    )),
                ),
            };
            match record {
                Some(record) => request_record::observe(record, ending, response),
                None => response,
            }
        }
        RpcOperation::ServedModels => handle_served_models(State(state), Caller::owner()).await,
        RpcOperation::Capabilities => {
            match serde_json::from_value::<CapabilityQuery>(params.clone()) {
                Ok(query) => {
                    handle_capabilities(State(state), Caller::owner(), Ok(Query(query))).await
                }
                Err(error) => reject(
                    None,
                    Rejection::invalid(format!(
                        "params must be {{\"model\", \"profile\"?}}: {error}"
                    )),
                ),
            }
        }
    };
    // The body is a route's own serialized `ModelOperationReply` or
    // `ModelCapabilitiesReply`; bounded by the operation's own response bound
    // plus envelope.
    let failed = |code: ErrorCode| {
        let error = ErrorResponse {
            contract_version: CONTRACT_VERSION,
            request_id: None,
            error: OperationError::new(code.into(), true),
        };
        match operation {
            RpcOperation::Capabilities => reply_json(ModelCapabilitiesReply::Failed(error)),
            _ => reply_json(ModelOperationReply::Failed(error)),
        }
    };
    match to_bytes(response.into_body(), 2 * MAX_BYTES).await {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| failed(ErrorCode::InvalidProviderResult)),
        Err(_) => failed(ErrorCode::ResponseLimit),
    }
}

/// A closed JSON-RPC reply as its JSON result.
fn reply_json(reply: impl serde::Serialize) -> serde_json::Value {
    serde_json::to_value(reply).expect("closed reply is serializable")
}

fn served_alias(model: &ServedModelStatus) -> &str {
    model.model_alias.as_deref().unwrap_or(&model.model_id)
}
/// A capability's name in the contract.
pub(crate) fn capability_name(capability: Capability) -> String {
    enum_name(&capability)
}
pub(crate) fn enum_name(value: &impl serde::Serialize) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

pub(crate) fn status_for(code: ErrorCode) -> StatusCode {
    match code {
        ErrorCode::ModelNotFound => StatusCode::NOT_FOUND,
        ErrorCode::AmbiguousModel | ErrorCode::AmbiguousOperation => StatusCode::CONFLICT,
        ErrorCode::UnsupportedModality => StatusCode::UNPROCESSABLE_ENTITY,
        ErrorCode::CapabilityUnavailable
        | ErrorCode::QueueFull
        | ErrorCode::WaitExpired
        | ErrorCode::ModelDoesNotFit
        | ErrorCode::Cancelled => StatusCode::SERVICE_UNAVAILABLE,
        ErrorCode::LoadFailed | ErrorCode::LoadOutcomeUnknown => StatusCode::BAD_GATEWAY,
        ErrorCode::RequestLimit => StatusCode::PAYLOAD_TOO_LARGE,
        ErrorCode::TransportLost => StatusCode::BAD_GATEWAY,
        ErrorCode::BudgetExceeded => StatusCode::PAYMENT_REQUIRED,
        ErrorCode::RateLimited => StatusCode::TOO_MANY_REQUESTS,
        ErrorCode::AccessDenied => StatusCode::FORBIDDEN,
        ErrorCode::Unauthenticated => StatusCode::UNAUTHORIZED,
        _ => StatusCode::BAD_REQUEST,
    }
}
/// The caller's request ID, when the body is JSON and carries a valid one.
fn readable_request_id(value: &serde_json::Value) -> Option<String> {
    value
        .get("request_id")
        .and_then(serde_json::Value::as_str)
        .filter(|id| projection::valid_identifier(id, 128))
        .map(str::to_owned)
}
/// Bounded reason from a gateway or provider error body (`{"error":{"message":..}}`).
async fn error_body_message(response: Response) -> Option<String> {
    const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
    let bytes = to_bytes(response.into_body(), MAX_ERROR_BODY_BYTES)
        .await
        .ok()?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let message = value
        .pointer("/error/message")
        .or_else(|| value.get("error"))
        .or_else(|| value.get("message"))?
        .as_str()?
        .trim();
    (!message.is_empty()).then(|| message.to_owned())
}
/// Classify a gateway refusal that happened before provider admission. The
/// model was already selected, so a later lookup miss means the runtime lost it.
fn not_admitted_code(status: StatusCode) -> ErrorCode {
    match status {
        StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => ErrorCode::InvalidRequest,
        StatusCode::PAYLOAD_TOO_LARGE => ErrorCode::RequestLimit,
        StatusCode::FORBIDDEN => ErrorCode::AccessDenied,
        _ => ErrorCode::CapabilityUnavailable,
    }
}

/// Decode a request from its original bytes, so that duplicate fields are
/// refused: a `Value` would keep only the last one.
fn decode(bytes: &[u8]) -> Result<modality::ModalityRequest, Rejection> {
    serde_json::from_slice(bytes).map_err(|schema| {
        Rejection::invalid(format!("request does not match the contract: {schema}"))
    })
}

/// Why `bytes` are no model operation request, for a listener that writes the
/// request anew before the route reads it.
pub(crate) fn contract_refusal(bytes: &[u8]) -> Option<String> {
    decode(bytes).err().map(|rejection| rejection.message)
}

pub async fn handle_model_operations(
    State(state): State<Arc<AppState>>,
    caller: Caller,
    disconnect: Option<Extension<RequestDisconnect>>,
    bytes: Result<Bytes, axum::extract::rejection::BytesRejection>,
) -> Response {
    let bytes = match bytes {
        Ok(bytes) => bytes,
        Err(rejection) => {
            let status = rejection.status();
            let code = if status == StatusCode::PAYLOAD_TOO_LARGE {
                ErrorCode::RequestLimit
            } else {
                ErrorCode::InvalidRequest
            };
            return error(
                status,
                None,
                Rejection::new(code, rejection.body_text()),
                false,
            );
        }
    };
    if bytes.len() > MAX_BYTES {
        return reject(
            None,
            Rejection::new(
                ErrorCode::RequestLimit,
                format!(
                    "request body is {} bytes; the maximum is {MAX_BYTES}",
                    bytes.len()
                ),
            ),
        );
    }
    let value = match serde_json::from_slice::<serde_json::Value>(&bytes) {
        Ok(value) => value,
        Err(parse) => {
            return reject(
                None,
                Rejection::invalid(format!("request body is not valid JSON: {parse}")),
            )
        }
    };
    let id = readable_request_id(&value);
    let request = match decode(&bytes) {
        Ok(request) => request,
        Err(rejection) => return reject(id, rejection),
    };
    operate(state, &caller, disconnect, request).await
}

/// Run one decoded model operation request; the HTTP route and the
/// `run_model_operation` JSON-RPC method share it.
async fn operate(
    state: Arc<AppState>,
    caller: &Caller,
    disconnect: Option<Extension<RequestDisconnect>>,
    request: modality::ModalityRequest,
) -> Response {
    let id = Some(request.request_id.clone());
    if let Some(capability) = request.capability {
        // Known already when the request is refused below.
        caller.record(|record| record.set_operation(&access::capability_names(capability)));
    }
    let mut request = request;
    if let Err(rejection) =
        decode_audio_files(&mut request, &state, caller, disconnect.as_ref()).await
    {
        return reject(id, rejection);
    }
    if let Err(rejection) = request.validate() {
        return reject(id, rejection);
    }
    // Decode image envelopes and check finite options before any backend
    // discovery. Preparing a provider body never authorizes execution.
    let image_body = match request.image_preflight() {
        Ok(Some(image_request)) => {
            match prepare_provider_request(&image_request, &state, disconnect.as_ref()).await {
                Ok(body) => Some(body),
                Err(rejection) => return reject(id, rejection),
            }
        }
        Ok(None) => None,
        Err(rejection) => return reject(id, rejection),
    };
    let (model, profile) = (request.model.as_str(), request.profile.as_deref());
    let operation = requested_operation(&request);
    let served = match named(&state, caller, model, profile, Some(&operation)).await {
        Ok(Selected::Local(model)) => model,
        Ok(Selected::Remote(model)) => {
            return remote::run(&state, caller, disconnect, request, image_body, &model).await
        }
        Err(rejection) => return reject(id, rejection),
    };
    let (modalities, declarations) =
        match operation_descriptors(&state, &served, disconnect.as_ref()).await {
            Ok(described) => described,
            Err(code) => return reject(id, code),
        };
    let explicit_output_limit = matches!(
        request.options,
        Some(OperationOptions::TextGeneration {
            max_tokens: Some(_),
            ..
        })
    );
    let request = match request.resolve_with(&declarations, &modalities.unavailable) {
        Ok(request) => request,
        Err(rejection) => return reject(id, rejection),
    };
    let operation = access::capability_names(request.capability);
    caller.record(|record| record.set_operation(&operation));
    match access_policy(&state) {
        Ok(policy) => {
            if let Some(denial) = caller
                .decide(&policy, &served.model_id, &operation)
                .denied()
            {
                return reject(id, Rejection::new(ErrorCode::AccessDenied, denial.reason));
            }
        }
        Err(rejection) => return reject(id, rejection),
    }
    if served.provider != RuntimeProviderId::Basalt
        && matches!(
            request.options,
            OperationOptions::TextGeneration {
                sampling: Some(_),
                ..
            }
        )
    {
        return reject(
            id,
            Rejection::invalid("options.sampling is unavailable for this provider"),
        );
    }
    // stable-diffusion.cpp generates images and videos as runtime jobs (ADR 0011).
    if sd_cpp::speaks(&state, served.provider)
        && matches!(
            request.capability,
            Capability::ImageGeneration | Capability::VideoGeneration
        )
    {
        return sd_cpp::dispatch(state, caller, disconnect, request, &served).await;
    }
    // Artifact generation has its own adapter projection (ADR 0010).
    if request.capability == Capability::VideoGeneration {
        let engine = EngineWatch::new(&state, &served);
        let response =
            generation::dispatch_video(state, caller, disconnect, request, &served).await;
        return engine.explain_response(response).await;
    }
    if request.capability == Capability::MeshGeneration {
        return mesh::dispatch_mesh(state, caller, disconnect, request, &served).await;
    }
    // An image to edit and stated sampling travel beside the image request's
    // body, which has no field for them.
    let (image_edit, image_sampling) = if request.capability == Capability::ImageGeneration {
        let edit = torch_image::edit(&request).await;
        match edit.and_then(|edit| Ok((edit, torch_image::stated_sampling(&request.options)?))) {
            Ok(beside) => beside,
            Err(rejection) => return reject(id, rejection),
        }
    } else {
        Default::default()
    };
    let mut body = match image_body {
        Some(body)
            if matches!(
                request.capability,
                Capability::ImageToText | Capability::MultimodalEmbedding
            ) || media_chat(&request) =>
        {
            body
        }
        // Decision images are decoded off the async runtime.
        _ if request.capability == Capability::Decision => {
            match prepare_provider_request(&request, &state, disconnect.as_ref()).await {
                Ok(body) => body,
                Err(rejection) => return reject(id, rejection),
            }
        }
        _ => match projection::provider_request(&request) {
            Ok(body) => body,
            Err(rejection) => return reject(id, rejection),
        },
    };
    if request.capability == Capability::ImageToText && !explicit_output_limit {
        // The generic vision projection adds a fallback limit. Leave it out
        // when the model's saved Maximum Output Tokens applies, so the
        // gateway sends the saved value; Basalt always uses its own default.
        let saved_limit = match served.provider {
            RuntimeProviderId::Basalt => true,
            RuntimeProviderId::LlamaCpp => state
                .api
                .get_applied_inference_settings(&served.model_id)
                .await
                .is_ok_and(|saved| {
                    pumas_library::models::saved_f64(&saved, "max_tokens").is_some()
                }),
            _ => false,
        };
        if saved_limit {
            if let Some(body) = body.as_object_mut() {
                body.remove("max_tokens");
            }
        }
    }
    if matches!(
        request.capability,
        Capability::AudioTranscription | Capability::SpeechGeneration
    ) {
        let access_to = AccessTo {
            caller,
            operation: &operation,
        };
        let voices = declarations
            .iter()
            .find(|descriptor| descriptor.capability == request.capability)
            .map(|descriptor| descriptor.voices.clone())
            .unwrap_or_default();
        let engine = EngineWatch::new(&state, &served);
        let response = speech::dispatch(
            state, access_to, disconnect, &request, &served, body, &voices,
        )
        .await;
        return engine.explain_response(response).await;
    }
    let admitted = AtomicBool::new(false);
    let cancellation = Mutex::new(None);
    let admission = openai_gateway::OperationAdmission {
        marker: &admitted,
        operation: &operation,
        expected: &served,
        cancellation: &cancellation,
        image_edit,
        image_sampling,
        // Non-text parts must be live in the session that receives them.
        media: modality::input_modalities(&request.input)
            .into_iter()
            .filter(|modality| *modality != Modality::Text)
            .collect(),
    };
    let path = OriginalUri(
        request
            .capability
            .path()
            .expect("qualified adapter has a route")
            .parse()
            .expect("static route"),
    );
    let disconnect_signal = disconnect.as_ref().map(|Extension(signal)| signal.clone());
    // Native image/embedding adapters share downstream cancellation while text
    // transport retains its own exact-session stop and admission-permit custody.
    let dispatch = openai_gateway::dispatch_openai(
        state.clone(),
        caller,
        path,
        disconnect,
        body,
        request.profile.as_deref(),
        Some(&admission),
    );
    let response = tokio::select! {
        biased;
        ()=state.shutdown_request.clone().requested()=>return error(StatusCode::BAD_GATEWAY,id,ErrorCode::TransportLost,admitted.load(Ordering::Acquire)),
        ()=async {match disconnect_signal {Some(signal)=>signal.disconnected().await,None=>std::future::pending().await}}=>return error(StatusCode::BAD_GATEWAY,id,ErrorCode::TransportLost,admitted.load(Ordering::Acquire)),
        response=dispatch=>response,
    };
    if !response.status().is_success() {
        let was_admitted = admitted.load(Ordering::Acquire);
        let status = response.status();
        let reported = error_body_message(response).await;
        if was_admitted {
            let message = match reported {
                Some(reason) => format!("provider returned HTTP {}: {reason}", status.as_u16()),
                None => format!("provider returned HTTP {}", status.as_u16()),
            };
            return error(
                StatusCode::BAD_GATEWAY,
                id,
                Rejection::new(ErrorCode::ProviderFailure, message),
                true,
            );
        }
        let code = not_admitted_code(status);
        return reject(
            id,
            match reported {
                Some(reason) => Rejection::new(code, reason),
                None => code.into(),
            },
        );
    }
    if request.stream {
        return stream::response(
            response,
            &request,
            served.profile_id.as_str(),
            served.provider,
            cancellation
                .into_inner()
                .expect("request-local cancellation mutex"),
            caller.clone(),
        );
    }
    let bytes = match to_bytes(response.into_body(), MAX_BYTES).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return error(
                StatusCode::BAD_GATEWAY,
                id,
                ErrorCode::ResponseLimit,
                admitted.load(Ordering::Acquire),
            )
        }
    };
    let result = serde_json::from_slice(&bytes)
        .map_err(|_| ErrorCode::InvalidProviderResult)
        .and_then(|value: serde_json::Value| {
            caller.record(|record| record.report_answer(&value));
            if request.capability == Capability::ImageToText
                && value.get("model").and_then(serde_json::Value::as_str)
                    != Some(served.model_id.as_str())
            {
                return Err(ErrorCode::InvalidProviderResult);
            }
            projection::result(&request, value, served.provider)
        });
    let result = match result {
        Ok(result) => kept_area::restore(&request, result).await,
        Err(code) => Err(code.into()),
    };
    match result {
        Ok(result) => {
            let response = ModelOperationReply::Completed(OperationResponse {
                contract_version: CONTRACT_VERSION,
                request_id: request.request_id,
                result,
            });
            let bytes = serde_json::to_vec(&response).expect("closed result is serializable");
            if bytes.len() > MAX_BYTES {
                return error(
                    StatusCode::BAD_GATEWAY,
                    id,
                    ErrorCode::ResponseLimit,
                    admitted.load(Ordering::Acquire),
                );
            }
            (
                [(axum::http::header::CONTENT_TYPE, "application/json")],
                bytes,
            )
                .into_response()
        }
        Err(code) => error(
            StatusCode::BAD_GATEWAY,
            id,
            code,
            admitted.load(Ordering::Acquire),
        ),
    }
}

async fn prepare_provider_request(
    request: &OperationRequest,
    state: &AppState,
    disconnect: Option<&Extension<RequestDisconnect>>,
) -> Result<serde_json::Value, Rejection> {
    if !matches!(
        request.capability,
        Capability::ImageToText | Capability::MultimodalEmbedding | Capability::Decision
    ) && !media_chat(request)
    {
        return projection::provider_request(request);
    }
    use std::sync::OnceLock;
    static DECODERS: OnceLock<Arc<tokio::sync::Semaphore>> = OnceLock::new();
    let permit = DECODERS
        .get_or_init(|| Arc::new(tokio::sync::Semaphore::new(2)))
        .clone()
        .try_acquire_owned()
        .map_err(|_| {
            Rejection::new(
                ErrorCode::CapabilityUnavailable,
                "image decoding is at capacity; retry when an in-flight image request completes",
            )
        })?;
    let request = request.clone();
    let decode = tokio::task::spawn_blocking(move || {
        // A running codec cannot be asynchronously interrupted. It retains its
        // memory and capacity share through its bounded, effect-free decode.
        let _permit = permit;
        projection::provider_request(&request)
    });
    tokio::select! {
        biased;
        () = state.shutdown_request.clone().requested() => Err(ErrorCode::TransportLost.into()),
        () = async { match disconnect { Some(Extension(signal)) => signal.clone().disconnected().await, None => std::future::pending().await } } => Err(ErrorCode::TransportLost.into()),
        result = decode => result.map_err(|_| Rejection::invalid("image decoding failed"))?,
    }
}

/// Decode every audio file in the request (`encoding: "file"`) into the PCM
/// primitive with the host's FFmpeg, before any runtime sees it; WAV needs no
/// FFmpeg. Without FFmpeg other formats are refused with the reason naming it.
/// Nothing opens a file of a request that would be refused whatever it holds.
async fn decode_audio_files(
    request: &mut modality::ModalityRequest,
    state: &AppState,
    caller: &Caller,
    disconnect: Option<&Extension<RequestDisconnect>>,
) -> Result<(), Rejection> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let files = request.audio_files();
    if files.is_empty() {
        return Ok(());
    }
    if files.len() > parts::MAX_AUDIO_CLIPS {
        return Err(Rejection::new(
            ErrorCode::RequestLimit,
            format!(
                "the request has {} audio files; the limit is {} audio clips",
                files.len(),
                parts::MAX_AUDIO_CLIPS
            ),
        ));
    }
    let silence = audio::Pcm {
        encoding: audio::SampleFormat::S16le,
        sample_rate_hz: 16_000,
        channels: 1,
        data: vec![0; 3_200],
    };
    let encoded: Vec<String> = files
        .into_iter()
        .map(|fields| std::mem::take(fields.data_base64))
        .collect();
    let mut silent = request.clone();
    for fields in silent.audio_files() {
        fields.hold(&silence);
    }
    may_run(state, caller, disconnect, silent).await?;
    for (fields, encoded) in request.audio_files().into_iter().zip(encoded) {
        let file = STANDARD.decode(encoded).map_err(|_| {
            Rejection::invalid("an audio file's data_base64 is not standard padded base64")
        })?;
        let decoded = tokio::select! {
            biased;
            () = state.shutdown_request.clone().requested() => return Err(ErrorCode::TransportLost.into()),
            () = async { match disconnect { Some(Extension(signal)) => signal.clone().disconnected().await, None => std::future::pending().await } } => return Err(ErrorCode::TransportLost.into()),
            decoded = ffmpeg::decode(&file) => decoded,
        };
        let pcm = decoded.map_err(|error| match error {
            ffmpeg::ConversionError::Unavailable(reason) => {
                Rejection::new(ErrorCode::CapabilityUnavailable, reason)
            }
            ffmpeg::ConversionError::Invalid(reason) => Rejection::invalid(reason),
        })?;
        fields.hold(&pcm);
    }
    Ok(())
}

/// The names of the operation a request states; none when it leaves that to its
/// input and output.
fn requested_operation(
    request: &modality::ModalityRequest,
) -> Vec<pumas_library::access::OperationName> {
    request
        .capability
        .map(access::capability_names)
        .unwrap_or_default()
}

/// Whether the served model can do what `request` asks for, and the caller may
/// use it for that.
async fn may_run(
    state: &AppState,
    caller: &Caller,
    disconnect: Option<&Extension<RequestDisconnect>>,
    request: modality::ModalityRequest,
) -> Result<(), Rejection> {
    request.validate()?;
    let operation = requested_operation(&request);
    let (model, profile) = (request.model.as_str(), request.profile.as_deref());
    let served = named(state, caller, model, profile, Some(&operation)).await?;
    let policy = access_policy(state)?;
    let decide = |capability| {
        let operation = access::capability_names(capability);
        caller.record(|record| record.set_operation(&operation));
        let denial = match &served {
            Selected::Local(model) => caller.decide(&policy, &model.model_id, &operation).denied(),
            Selected::Remote(model) => {
                remote_models::denied(state, model, &policy, caller, &operation)
            }
        };
        denial.map_or(Ok(()), |denial| {
            Err(Rejection::new(ErrorCode::AccessDenied, denial.reason))
        })
    };
    // "You may not" comes before "it cannot".
    request.capability.map_or(Ok(()), decide)?;
    let resolved = match &served {
        Selected::Local(model) => {
            let (modalities, declarations) =
                operation_descriptors(state, model, disconnect).await?;
            request.resolve_with(&declarations, &modalities.unavailable)
        }
        Selected::Remote(model) => {
            request.resolve_with(&remote_models::capabilities_of(state, model), &[])
        }
    }?;
    decide(resolved.capability)
}

/// Chat over messages with image or audio parts.
fn media_chat(request: &OperationRequest) -> bool {
    request.capability == Capability::ChatGeneration
        && matches!(request.input, OperationInput::ImageMessages { .. })
}

async fn operation_descriptors(
    state: &AppState,
    served: &ServedModelStatus,
    disconnect: Option<&Extension<RequestDisconnect>>,
) -> Result<(ModalitySet, Vec<CapabilityDescriptor>), ErrorCode> {
    tokio::select! {
        biased;
        () = state.shutdown_request.clone().requested() => Err(ErrorCode::TransportLost),
        () = async { match disconnect { Some(Extension(signal)) => signal.clone().disconnected().await, None => std::future::pending().await } } => Err(ErrorCode::TransportLost),
        described = describe(state, served) => Ok(described),
    }
}

/// Modalities a capability's protocol can carry and those it produces. A
/// descriptor accepts the intersection with what the served model declares.
pub(super) fn protocol_modalities(
    capability: Capability,
) -> (&'static [Modality], &'static [Modality]) {
    use Modality::*;
    match capability {
        Capability::ChatGeneration => (&[Text, Image, Audio, Video], &[Text]),
        Capability::TextGeneration => (&[Text], &[Text]),
        Capability::ImageToText => (&[Text, Image], &[Text]),
        Capability::TextEmbedding => (&[Text], &[Vector]),
        Capability::MultimodalEmbedding => (&[Text, Image, Audio], &[Vector]),
        Capability::ImageGeneration => (&[Text, Image], &[Image]),
        Capability::AudioTranscription => (&[Audio], &[Text]),
        Capability::AudioClassification => (&[Audio], &[Json]),
        Capability::Decision => (&[Text, Image, Audio], &[Json]),
        Capability::Rerank => (&[Text], &[Json]),
        Capability::VideoGeneration => (&[Text, Image], &[Video]),
        Capability::MeshGeneration => (&[Image, Text], &[Mesh]),
        Capability::SpeechGeneration => (&[Text], &[Audio]),
    }
}

/// The served model's capabilities, as `/v1/served-models` reports them.
pub(super) async fn descriptors(
    state: &AppState,
    served: &ServedModelStatus,
) -> Vec<CapabilityDescriptor> {
    describe(state, served).await.1
}

/// The served model's runtime-declared modalities and its capabilities.
async fn describe(
    state: &AppState,
    served: &ServedModelStatus,
) -> (ModalitySet, Vec<CapabilityDescriptor>) {
    // Package evidence supplies semantics; an installed loader or matching modalities does not.
    let record = state
        .api
        .model_library()
        .get_model(&served.model_id)
        .await
        .ok()
        .flatten();
    let task = record
        .as_ref()
        .and_then(|r| semantic_task_evidence(&r.metadata));
    let model_type = record.as_ref().map(|r| r.model_type.as_str());
    // llama.cpp derives non-text input from a projector beside the weights,
    // so a text-only package is never probed.
    let projector = served.provider == RuntimeProviderId::LlamaCpp && {
        let library = state.api.model_library().clone();
        let model_id = served.model_id.clone();
        tokio::task::spawn_blocking(move || {
            library
                .get_primary_model_file(&model_id)
                .is_some_and(|path| {
                    pumas_library::runtime_profiles::llama_cpp_model_has_projector(&path)
                })
        })
        .await
        .unwrap_or(false)
    };
    // The work a ready Torch slot does for this model; an audio model's slot
    // was loaded to transcribe or to speak, as its record declared.
    let torch_work = match served.provider {
        RuntimeProviderId::Torch => openai_gateway::observe_torch_work(state, served, model_type)
            .await
            .map(|(work, _)| work),
        _ => None,
    };
    // Speakers a Torch speech model's package declares (ADR 0007).
    let torch_voices = if torch_work == Some(openai_gateway::TorchWork::Speech) {
        speech::torch_voices(state, &served.model_id).await
    } else {
        Vec::new()
    };
    let speech_task = matches!(task, Some("text-to-speech" | "text-to-audio"));
    let recognition_task = task == Some("automatic-speech-recognition");
    // What the loaded image pipelines take besides text.
    let image_facts = if torch_work == Some(openai_gateway::TorchWork::Image) {
        openai_gateway::torch_image_facts(state, served).await
    } else {
        None
    };
    let hints = runtime_modalities::Hints {
        model_type,
        projector,
        image_input: torch_image::accepts_image(image_facts.as_ref()),
        media_task: semantic_match(Capability::ImageToText, task, model_type, served.provider)
            == Some(true)
            || matches!(task, Some("audio-text-to-text" | "any-to-any")),
        decision: decision::candidate_task(task) || model_type == Some("decision"),
        speech_output: torch_work == Some(openai_gateway::TorchWork::Speech)
            || (torch_work.is_none() && speech_task),
    };
    // What a served stable-diffusion.cpp model's runtime declared (ADR 0011).
    let sd_facts = sd_cpp::facts(state, served).await;
    let onnx_session =
        match served.provider {
            RuntimeProviderId::OnnxRuntime => state
                .onnx_session_manager
                .list()
                .await
                .ok()
                .and_then(|models| {
                    models
                        .into_iter()
                        .find(|model| model.model_id.as_str() == served.model_id)
                }),
            _ => None,
        };
    // A loaded ONNX session computes exactly one task, chosen from the model's
    // record when it was served.
    let onnx_task = onnx_session.as_ref().map(|session| session.task);
    let runtime_ready = match served.provider {
        RuntimeProviderId::OnnxRuntime => onnx_session.is_some(),
        RuntimeProviderId::TrellisCpp => mesh::runtime_ready(state, served).await,
        RuntimeProviderId::SdCpp => sd_facts.is_some(),
        RuntimeProviderId::Torch => torch_work.is_some(),
        _ => openai_gateway::generation_session_stop(state, served)
            .await
            .is_ok(),
    };
    let image_adapter = state
        .provider_registry
        .get(served.provider)
        .is_some_and(|provider| {
            provider.supports_serving_task(pumas_library::ServingTask::ImageToText)
        })
        && vision::supported_profile(state, served).await;
    // A llama.cpp runtime is asked only through a current, enabled profile.
    let observation = if served.provider == RuntimeProviderId::LlamaCpp
        && !(runtime_ready && vision::supported_profile(state, served).await)
    {
        runtime_modalities::Observation::default()
    } else {
        runtime_modalities::observe(state, served, hints).await
    };
    let runtime_ready =
        runtime_ready && (served.provider != RuntimeProviderId::Basalt || observation.observed);
    // Without a recorded task, the runtime's own declaration of a generation
    // model decides what it can do (ADR 0005); it only ever adds a match.
    let task_known = task.is_some_and(|task| !matches!(task, "unknown" | ""));
    let declared_text_out = observation.declared.output.contains(&Modality::Text);
    let semantics_of = |capability: Capability| {
        let by_runtime = (!task_known || served.provider == RuntimeProviderId::Basalt)
            && observation.runtime_declared
            && !observation.decisions
            && declared_text_out
            && match capability {
                Capability::ChatGeneration | Capability::TextGeneration => true,
                Capability::ImageToText => observation.declares_input(Modality::Image),
                _ => false,
            };
        // A Torch slot that reports what its image pipelines take generates
        // images, whether its package is recorded as text-to-image or an edit.
        let image_pipeline = capability == Capability::ImageGeneration && image_facts.is_some();
        if by_runtime || image_pipeline {
            Some(true)
        } else {
            semantic_match(capability, task, model_type, served.provider)
        }
    };
    let vision_ready = image_adapter
        && runtime_ready
        && semantics_of(Capability::ImageToText) == Some(true)
        && observation.live(Modality::Image);
    // Native decision models are a runtime fact; they answer only `decision`.
    let decision_model = runtime_ready && observation.decisions;
    // Non-text embeddings need a llama.cpp session with its projector loaded.
    let embedding_media_ready = runtime_ready
        && image_adapter
        && semantic_match(
            Capability::MultimodalEmbedding,
            task,
            model_type,
            served.provider,
        ) == Some(true)
        && (observation.live(Modality::Image) || observation.live(Modality::Audio));
    let video_facts = if served.provider == RuntimeProviderId::Torch
        && model_type == Some("video")
        && runtime_ready
    {
        openai_gateway::torch_video_facts(state, served).await
    } else {
        None
    };
    let declared_audio = observation.declares_input(Modality::Audio);
    let declared_image = observation.declares_input(Modality::Image);
    let capabilities = [
        Capability::ChatGeneration,
        Capability::TextGeneration,
        Capability::TextEmbedding,
        Capability::ImageGeneration,
        Capability::AudioTranscription,
        Capability::AudioClassification,
        Capability::ImageToText,
        Capability::MultimodalEmbedding,
        Capability::Decision,
        Capability::Rerank,
        Capability::VideoGeneration,
        Capability::MeshGeneration,
        Capability::SpeechGeneration,
    ]
    .into_iter()
    .map(|capability| {
        let (semantic_task, input_formats, output_formats, endpoint, option_bounds) =
            match capability {
                Capability::ChatGeneration => (
                    SemanticTask::ChatGeneration,
                    vec![InputFormat::MessagesText, InputFormat::MessagesMultimodal],
                    vec![OutputFormat::Text],
                    Some(OpenAiGatewayEndpoint::ChatCompletions),
                    chat_bounds(
                        served.context_size,
                        declared_image,
                        declared_audio,
                        observation.usable_input(Modality::Video),
                    ),
                ),
                Capability::TextGeneration => (
                    SemanticTask::TextGeneration,
                    vec![InputFormat::Text],
                    vec![OutputFormat::Text],
                    Some(OpenAiGatewayEndpoint::Completions),
                    text_bounds(served.context_size),
                ),
                Capability::TextEmbedding => (
                    SemanticTask::TextEmbedding,
                    vec![InputFormat::Text, InputFormat::TextBatch],
                    vec![OutputFormat::EmbeddingsFloat32],
                    Some(OpenAiGatewayEndpoint::Embeddings),
                    embedding_bounds(
                        served.provider,
                        onnx_session
                            .as_ref()
                            .and_then(|session| session.max_input_tokens),
                    ),
                ),
                Capability::ImageGeneration if sd_facts.is_some() => {
                    let facts = sd_facts.as_deref().expect("checked by the guard");
                    let mut inputs = vec![InputFormat::Text];
                    if sd_cpp::accepts_image(facts, capability) {
                        inputs.push(InputFormat::Prompt);
                    }
                    (
                        SemanticTask::TextToImage,
                        inputs,
                        vec![OutputFormat::PngBase64],
                        None,
                        sd_cpp::image_bounds(facts),
                    )
                }
                Capability::ImageGeneration => (
                    SemanticTask::TextToImage,
                    torch_image::input_formats(image_facts.as_ref()),
                    vec![OutputFormat::PngBase64],
                    Some(OpenAiGatewayEndpoint::ImagesGenerations),
                    [
                        bound(OptionName::Width, 1., u32::MAX as f64),
                        bound(OptionName::Height, 1., u32::MAX as f64),
                        bound(OptionName::Seed, 0., u32::MAX as f64),
                        // Their domain, as for video: the package declares
                        // no limit, and a pipeline without one refuses it.
                        bound(OptionName::Steps, 1., u32::MAX as f64),
                        bound(OptionName::Guidance, 0., u32::MAX as f64),
                        bound(OptionName::InputCharacters, 1., 4000.),
                    ]
                    .into_iter()
                    .chain(torch_image::edit_bounds(image_facts.as_ref()))
                    .collect(),
                ),
                Capability::AudioTranscription => (
                    SemanticTask::SpeechToText,
                    vec![
                        InputFormat::PcmS16le,
                        InputFormat::PcmF32le,
                        InputFormat::AudioFile,
                    ],
                    vec![OutputFormat::Text],
                    None,
                    // The Torch transcription adapter generates up to its
                    // fixed bound; projection refuses any other value.
                    // llama.cpp's transcription route takes no such option.
                    if served.provider == RuntimeProviderId::Torch {
                        vec![bound(
                            OptionName::MaxOutputTokens,
                            f64::from(AUDIO_MAX_OUTPUT_TOKENS),
                            f64::from(AUDIO_MAX_OUTPUT_TOKENS),
                        )]
                    } else {
                        vec![]
                    },
                ),
                Capability::SpeechGeneration => (
                    SemanticTask::TextToSpeech,
                    vec![InputFormat::Text],
                    vec![OutputFormat::PcmS16le, OutputFormat::PcmF32le],
                    None,
                    vec![],
                ),
                Capability::AudioClassification => (
                    SemanticTask::AudioClassification,
                    vec![InputFormat::PcmS16le, InputFormat::PcmF32le],
                    vec![OutputFormat::Labels],
                    None,
                    vec![],
                ),
                Capability::Decision => (
                    SemanticTask::Decision,
                    vec![InputFormat::Decision],
                    vec![OutputFormat::Decisions],
                    Some(OpenAiGatewayEndpoint::SystemOne),
                    media_bounds(parts::image_bounds(0, false), declared_audio),
                ),
                // Document count and pair length are the runtime's limits; a
                // pair longer than its micro-batch is refused with its reason.
                Capability::Rerank => (
                    SemanticTask::Rerank,
                    vec![InputFormat::Rerank],
                    vec![OutputFormat::RelevanceScores],
                    Some(OpenAiGatewayEndpoint::Rerank),
                    rerank_bounds(
                        served.provider,
                        onnx_session
                            .as_ref()
                            .and_then(|session| session.max_input_tokens),
                    ),
                ),
                Capability::MultimodalEmbedding => (
                    SemanticTask::MultimodalEmbedding,
                    vec![
                        InputFormat::PngBase64,
                        InputFormat::JpegBase64,
                        InputFormat::ContentBatch,
                    ],
                    vec![OutputFormat::EmbeddingsFloat32],
                    Some(OpenAiGatewayEndpoint::Embeddings),
                    media_bounds(
                        std::iter::once(bound(OptionName::Dimensions, 1., u32::MAX as f64))
                            .chain(parts::image_bounds(1, false))
                            .collect(),
                        declared_audio,
                    ),
                ),
                // Generation adapters declare their own bounds when loaded.
                Capability::VideoGeneration => (
                    SemanticTask::TextToVideo,
                    vec![InputFormat::Text, InputFormat::Prompt],
                    vec![OutputFormat::VideoArtifact],
                    None,
                    match sd_facts.as_deref() {
                        Some(facts) => sd_cpp::video_bounds(facts),
                        None => video_generation_bounds(video_facts.as_ref()),
                    },
                ),
                Capability::MeshGeneration => (
                    SemanticTask::ImageTo3d,
                    vec![InputFormat::PngBase64, InputFormat::JpegBase64],
                    vec![OutputFormat::MeshArtifact],
                    None,
                    if served.provider == RuntimeProviderId::TrellisCpp {
                        mesh::bounds()
                    } else {
                        vec![]
                    },
                ),
                Capability::ImageToText => (
                    SemanticTask::ImageToText,
                    vec![
                        InputFormat::PngBase64,
                        InputFormat::JpegBase64,
                        InputFormat::MessagesImage,
                    ],
                    vec![OutputFormat::Text],
                    Some(OpenAiGatewayEndpoint::ChatCompletions),
                    vec![
                        bound(
                            OptionName::MaxTokens,
                            1.,
                            f64::from(served.context_size.unwrap_or(u32::MAX)),
                        ),
                        bound(OptionName::Temperature, 0., 2.),
                        bound(OptionName::TopP, 0., 1.),
                    ]
                    .into_iter()
                    .chain(parts::image_bounds(1, true))
                    .collect(),
                ),
            };
        let adapter = endpoint.is_some_and(|endpoint| {
            state
                .provider_registry
                .get(served.provider)
                .is_some_and(|provider| provider.supports_openai_endpoint(endpoint))
        });
        let semantics = match capability {
            // Unprobed while the runtime is down, so report readiness, not task.
            Capability::Decision if decision::candidate_task(task) && !runtime_ready => Some(true),
            Capability::Decision => Some(decision_model),
            _ if decision_model => Some(false),
            _ if onnx_task.is_some() => Some(matches!(
                (capability, onnx_task),
                (
                    Capability::TextEmbedding,
                    Some(pumas_library::OnnxSessionTask::Embedding { .. })
                ) | (
                    Capability::Rerank,
                    Some(pumas_library::OnnxSessionTask::Rerank { .. })
                )
            )),
            _ => semantics_of(capability),
        };
        // Generation and speech work is available on whichever runtime's
        // provider manifest declares the task, not on a named runtime.
        let declares_task = |task: pumas_library::ServingTask| {
            state
                .provider_registry
                .get(served.provider)
                .is_some_and(|provider| provider.supports_serving_task(task))
        };
        let generation_task = match capability {
            Capability::ImageGeneration => Some(pumas_library::ServingTask::ImageGeneration),
            Capability::VideoGeneration => Some(pumas_library::ServingTask::VideoGeneration),
            _ => None,
        };
        let reason = if sd_cpp::speaks(state, served.provider) {
            // A component-declared model: its runtime's manifest declares the
            // work, and the served model's components say which modes it has.
            match (generation_task, sd_facts.as_deref()) {
                (Some(work), _) if !declares_task(work) => {
                    Some(AvailabilityReason::UnsupportedAdapter)
                }
                (None, _) => Some(AvailabilityReason::UnsupportedAdapter),
                (Some(_), None) => Some(AvailabilityReason::RuntimeUnavailable),
                (Some(_), Some(facts)) if !sd_cpp::supports(facts, capability) => {
                    Some(AvailabilityReason::ModelTaskMismatch)
                }
                (Some(_), Some(_)) => None,
            }
        } else if capability == Capability::VideoGeneration {
            video_reason(
                declares_task(pumas_library::ServingTask::VideoGeneration),
                model_type == Some("video"),
                runtime_ready,
                video_facts.is_some(),
            )
        } else if capability == Capability::MeshGeneration {
            // Runtimes declaring image-to-3D (trellis.cpp, ADR 0010).
            if !declares_task(pumas_library::ServingTask::MeshGeneration) {
                Some(AvailabilityReason::UnsupportedAdapter)
            } else if semantic_match(capability, task, model_type, served.provider) != Some(true) {
                Some(AvailabilityReason::ModelTaskMismatch)
            } else if !runtime_ready {
                Some(AvailabilityReason::RuntimeUnavailable)
            } else {
                None
            }
        } else if capability == Capability::AudioClassification {
            Some(AvailabilityReason::UnsupportedAdapter)
        } else if matches!(
            capability,
            Capability::AudioTranscription | Capability::SpeechGeneration
        ) {
            let speech_work = if capability == Capability::SpeechGeneration {
                pumas_library::ServingTask::SpeechGeneration
            } else {
                pumas_library::ServingTask::SpeechRecognition
            };
            if !declares_task(speech_work) {
                Some(AvailabilityReason::UnsupportedAdapter)
            } else {
                speech_reason(SpeechFacts {
                    speaks: capability == Capability::SpeechGeneration,
                    provider: served.provider,
                    audio_model: model_type == Some("audio"),
                    task,
                    recognition_task,
                    speech_task,
                    torch_work,
                    runtime_ready,
                    observation: &observation,
                })
            }
        } else if !adapter || (capability == Capability::ImageToText && !image_adapter) {
            Some(AvailabilityReason::UnsupportedAdapter)
        } else if semantics == Some(false) {
            Some(AvailabilityReason::ModelTaskMismatch)
        } else if semantics.is_none() {
            Some(AvailabilityReason::UnknownModelTask)
        } else if !runtime_ready
            || (capability == Capability::ImageToText && !vision_ready)
            || (capability == Capability::MultimodalEmbedding && !embedding_media_ready)
        {
            Some(AvailabilityReason::RuntimeUnavailable)
        } else {
            None
        };
        let (accepts, produces) = protocol_modalities(capability);
        let input_modalities = if observation.observed {
            accepts
                .iter()
                .copied()
                .filter(|modality| observation.usable_input(*modality))
                // A video pipeline takes an image only when it declares one;
                // a stable-diffusion.cpp model when its runtime declares
                // reference images, masked editing or a start frame; a Torch
                // image model when its pipelines report one.
                .filter(|modality| {
                    *modality != Modality::Image
                        || match (capability, sd_facts.as_deref()) {
                            (
                                Capability::ImageGeneration | Capability::VideoGeneration,
                                Some(facts),
                            ) => sd_cpp::accepts_image(facts, capability),
                            (Capability::VideoGeneration, None) => video_facts
                                .as_ref()
                                .is_some_and(|facts| facts.accepts_image),
                            (Capability::ImageGeneration, None) => {
                                torch_image::accepts_image(image_facts.as_ref())
                            }
                            _ => true,
                        }
                })
                // A 3D model takes text only when it declares text input.
                .filter(|modality| {
                    capability != Capability::MeshGeneration
                        || *modality != Modality::Text
                        || observation.declares_input(Modality::Text)
                })
                .collect()
        } else {
            // Undeclared runtime: the capability is unavailable for that
            // reason, and the protocol's modalities are reported unnarrowed.
            accepts.to_vec()
        };
        CapabilityDescriptor {
            capability,
            semantic_task,
            input_formats,
            output_formats,
            input_modalities,
            // A generated video carries sound when the runtime declares it.
            output_modalities: produces
                .iter()
                .copied()
                .chain(
                    (capability == Capability::VideoGeneration
                        && sd_facts.as_deref().is_some_and(|facts| facts.audio))
                    .then_some(Modality::Audio),
                )
                .collect(),
            streaming: (capability.text_generation() && adapter
                || capability.artifact_generation())
                && reason.is_none(),
            availability: reason.map_or(Availability::Available, |reason| {
                Availability::unavailable(reason)
            }),
            option_bounds,
            option_choices: if capability == Capability::MeshGeneration
                && served.provider == RuntimeProviderId::TrellisCpp
            {
                mesh::choices()
            } else {
                match sd_facts.as_deref() {
                    Some(facts) if served.provider == RuntimeProviderId::SdCpp => {
                        sd_cpp::choices(facts, capability)
                    }
                    _ => Vec::new(),
                }
            },
            image_roles: match sd_facts.as_deref() {
                Some(facts) => sd_cpp::image_roles(facts, capability),
                None if capability == Capability::ImageGeneration => {
                    torch_image::image_roles(image_facts.as_ref())
                }
                None => Vec::new(),
            },
            voices: if capability == Capability::SpeechGeneration {
                if torch_work == Some(openai_gateway::TorchWork::Speech) {
                    torch_voices
                        .iter()
                        .map(|voice| voice.label.clone())
                        .collect()
                } else {
                    observation.voices.clone()
                }
            } else {
                Vec::new()
            },
        }
    })
    .collect();
    (observation.declared, capabilities)
}
/// Availability of `video_generation`: the serving runtime's manifest must
/// declare the task, the model must be a video model, and the running
/// runtime must report the loaded pipeline's facts (ADR 0010).
fn video_reason(
    runtime_declares_video: bool,
    video_model: bool,
    runtime_ready: bool,
    pipeline_facts: bool,
) -> Option<AvailabilityReason> {
    if !runtime_declares_video {
        Some(AvailabilityReason::UnsupportedAdapter)
    } else if !video_model {
        Some(AvailabilityReason::ModelTaskMismatch)
    } else if !runtime_ready || !pipeline_facts {
        Some(AvailabilityReason::RuntimeUnavailable)
    } else {
        None
    }
}

/// What decides whether a served model can transcribe or speak now.
struct SpeechFacts<'a> {
    /// `speech_generation` (else `audio_transcription`).
    speaks: bool,
    provider: RuntimeProviderId,
    /// The library records the model as an audio model.
    audio_model: bool,
    task: Option<&'a str>,
    recognition_task: bool,
    speech_task: bool,
    torch_work: Option<openai_gateway::TorchWork>,
    runtime_ready: bool,
    observation: &'a runtime_modalities::Observation,
}

/// Availability of speech input (`audio_transcription`) or speech output
/// (`speech_generation`). Torch reports the task its slot was loaded for;
/// llama.cpp reports what the model takes and produces, and whether the
/// loaded session takes audio or lists voices. A recorded task that rules
/// the operation out is a mismatch even while the runtime is down.
fn speech_reason(facts: SpeechFacts<'_>) -> Option<AvailabilityReason> {
    use openai_gateway::TorchWork;
    let task_known = facts
        .task
        .is_some_and(|task| !matches!(task, "unknown" | ""));
    match facts.provider {
        RuntimeProviderId::Torch => {
            let (wanted, other_task) = if facts.speaks {
                (TorchWork::Speech, facts.recognition_task)
            } else {
                (TorchWork::Transcription, facts.speech_task)
            };
            if !facts.audio_model {
                Some(AvailabilityReason::ModelTaskMismatch)
            } else if facts.torch_work == Some(wanted) {
                None
            } else if facts.torch_work.is_some() || other_task {
                Some(AvailabilityReason::ModelTaskMismatch)
            } else {
                Some(AvailabilityReason::RuntimeUnavailable)
            }
        }
        RuntimeProviderId::LlamaCpp => {
            let observation = facts.observation;
            // Tasks whose models may take or produce speech; any other
            // recorded task rules the operation out.
            let task_allows = !task_known
                || if facts.speaks {
                    matches!(
                        facts.task,
                        Some("text-to-speech" | "text-to-audio" | "any-to-any")
                    )
                } else {
                    facts.recognition_task
                        || matches!(facts.task, Some("audio-text-to-text" | "any-to-any"))
                };
            let declared = if facts.speaks {
                observation.declared.output.contains(&Modality::Audio)
            } else {
                observation.declares_input(Modality::Audio)
                    && observation.declared.output.contains(&Modality::Text)
            };
            let live = if facts.speaks {
                observation.speech_live
            } else {
                observation.live(Modality::Audio)
            };
            if observation.decisions || facts.task.is_some() && !task_allows {
                Some(AvailabilityReason::ModelTaskMismatch)
            } else if !facts.runtime_ready || !observation.observed {
                Some(AvailabilityReason::RuntimeUnavailable)
            } else if !declared {
                Some(AvailabilityReason::ModelTaskMismatch)
            } else if !live {
                Some(AvailabilityReason::RuntimeUnavailable)
            } else {
                None
            }
        }
        _ => Some(AvailabilityReason::UnsupportedAdapter),
    }
}

/// Audio bounds join a descriptor's bounds when the model declares audio.
/// Text bounds, plus the decode, message and part bounds `provider_messages`
/// enforces when the model accepts image or audio parts. Images are optional.
fn chat_bounds(
    context_size: Option<u32>,
    image: bool,
    audio: bool,
    video: bool,
) -> Vec<OptionBound> {
    let mut bounds = text_bounds(context_size);
    if image {
        bounds.extend(parts::image_bounds(0, true));
    } else if audio || video {
        bounds.extend(parts::message_bounds());
    }
    if video {
        bounds.extend(parts::video_bounds());
    }
    media_bounds(bounds, audio)
}

fn media_bounds(mut bounds: Vec<OptionBound>, audio: bool) -> Vec<OptionBound> {
    if audio {
        bounds.extend(parts::audio_bounds());
    }
    bounds
}
pub(super) fn semantic_task_evidence(metadata: &serde_json::Value) -> Option<&str> {
    // A canonical modality signature loses distinctions such as classification.
    // Prefer the explicit source task before using its normalized signature.
    ["pipeline_tag", "task_type_primary"]
        .into_iter()
        .find_map(|key| {
            metadata
                .get(key)
                .and_then(serde_json::Value::as_str)
                .filter(|task| !matches!(*task, "" | "unknown" | "unknown->unknown"))
        })
}

/// Hugging Face and normalized task names for image-to-3D models.
pub(super) fn image_to_3d_task(task: &str) -> bool {
    matches!(task, "image-to-3d" | "image_to_3d" | "image->3d")
}
/// Whether a served model with this task tag offers a capability, from the task
/// reading engine matching uses. Without a tag, its library type decides.
fn semantic_match(
    capability: Capability,
    task: Option<&str>,
    model_type: Option<&str>,
    provider: RuntimeProviderId,
) -> Option<bool> {
    if let Some(task) = task.filter(|task| !matches!(*task, "unknown" | "")) {
        use pumas_library::{serving::task_tag_serving_tasks, ServingTask};
        let named = task_tag_serving_tasks(task).unwrap_or_default();
        let names = |work| named.contains(&work);
        return Some(match capability {
            Capability::ChatGeneration | Capability::TextGeneration => {
                names(ServingTask::Chat)
                    || (task == "text->text"
                        && matches!(model_type, Some("llm" | "language" | "text")))
            }
            Capability::TextEmbedding => {
                // Tags of image embedders: `image-feature-extraction` and such.
                names(ServingTask::Embedding) && !task.to_ascii_lowercase().starts_with("image")
            }
            // Multimodal embedders (EmbeddingGemma 2) are published as
            // feature-extraction models; the loaded projector decides images.
            Capability::MultimodalEmbedding => names(ServingTask::Embedding),
            Capability::ImageGeneration => names(ServingTask::ImageGeneration),
            // The operation takes an image; no engine makes 3D from text.
            Capability::MeshGeneration => image_to_3d_task(task),
            Capability::ImageToText => names(ServingTask::ImageToText),
            // Cross-encoder rerankers are published as text classifiers; the
            // recorded type comes from their single-logit head.
            Capability::Rerank => {
                names(ServingTask::Reranking)
                    || (model_type == Some("reranker") && names(ServingTask::Decision))
            }
            _ => false,
        });
    }
    if provider == RuntimeProviderId::OnnxRuntime
        && capability == Capability::TextEmbedding
        && model_type != Some("reranker")
    {
        return Some(true);
    }
    if provider == RuntimeProviderId::Torch && capability == Capability::ImageGeneration {
        return Some(true);
    } // qualified image-only handshake and ready slot above
    match model_type {
        Some("llm" | "language" | "text") => Some(capability.text_generation()),
        Some("embedding" | "embeddings") => Some(capability == Capability::TextEmbedding),
        Some("reranker") => Some(capability == Capability::Rerank),
        Some(_) => Some(false),
        None => None,
    }
}
/// The in-process ONNX runtime scores at most its fixed document and
/// character limits, plus the model's per-pair token limit; proxied providers
/// report their own limits when a request exceeds them.
fn rerank_bounds(provider: RuntimeProviderId, max_pair_tokens: Option<usize>) -> Vec<OptionBound> {
    if provider != RuntimeProviderId::OnnxRuntime {
        return vec![bound(OptionName::TopN, 1., u32::MAX as f64)];
    }
    let limits = pumas_library::OnnxEmbeddingRequest::LIMITS;
    let mut bounds = vec![
        bound(OptionName::TopN, 1., limits.max_inputs as f64),
        bound(OptionName::InputCount, 1., limits.max_inputs as f64),
        bound(
            OptionName::InputCharacters,
            0.,
            limits.max_input_chars as f64,
        ),
    ];
    if let Some(max_pair_tokens) = max_pair_tokens {
        bounds.push(bound(OptionName::InputTokens, 1., max_pair_tokens as f64));
    }
    bounds
}

/// The in-process ONNX runtime has fixed batch and tokenizer limits, plus the
/// loaded model's own per-input token limit when its config declares one.
/// Proxied providers enforce their own (context and batch size) and report
/// violations.
fn embedding_bounds(
    provider: RuntimeProviderId,
    max_input_tokens: Option<usize>,
) -> Vec<OptionBound> {
    if provider == RuntimeProviderId::OnnxRuntime {
        let limits = pumas_library::OnnxEmbeddingRequest::LIMITS;
        let mut bounds = vec![
            bound(OptionName::Dimensions, 1., limits.max_dimensions as f64),
            bound(OptionName::InputCount, 1., limits.max_inputs as f64),
            bound(
                OptionName::InputCharacters,
                0.,
                limits.max_input_chars as f64,
            ),
        ];
        if let Some(max_input_tokens) = max_input_tokens {
            bounds.push(bound(OptionName::InputTokens, 1., max_input_tokens as f64));
        }
        bounds
    } else {
        vec![bound(OptionName::Dimensions, 1., u32::MAX as f64)]
    }
}
/// The qualified transcription adapter's fixed native generation bound
/// (`torch-server/owned_model_operations.py`); it accepts no other value.
const AUDIO_MAX_OUTPUT_TOKENS: u32 = 512;
pub(super) fn bound(option: OptionName, minimum: f64, maximum: f64) -> OptionBound {
    OptionBound {
        option,
        minimum,
        maximum,
        multiple_of: None,
        offset: None,
        default: None,
    }
}
/// Bounds a loaded video pipeline declares: sizes in its dimension multiple,
/// frame counts of `1 + k * frame_multiple`, and the prompt bound the
/// adapter enforces. `steps` and `guidance` have no model limit Pumas could
/// know, only their domain (at least one step; finite, non-negative
/// guidance). Without a ready slot there are no bounds to report.
fn video_generation_bounds(
    facts: Option<&pumas_app_manager::torch_client::VideoGenerationFacts>,
) -> Vec<OptionBound> {
    let Some(facts) = facts else {
        return vec![];
    };
    let stepped = |option, step: u32, default: Option<u32>| OptionBound {
        option,
        minimum: f64::from(step.max(1)),
        maximum: f64::from(u32::MAX),
        multiple_of: Some(f64::from(step.max(1))),
        offset: None,
        default: default.map(f64::from),
    };
    vec![
        stepped(
            OptionName::Width,
            facts.dimension_multiple,
            facts.default_width,
        ),
        stepped(
            OptionName::Height,
            facts.dimension_multiple,
            facts.default_height,
        ),
        OptionBound {
            option: OptionName::Frames,
            minimum: 1.,
            maximum: f64::from(u32::MAX),
            multiple_of: Some(f64::from(facts.frame_multiple.max(1))),
            offset: Some(1.),
            default: facts.default_frames.map(f64::from),
        },
        OptionBound {
            default: facts.default_fps.map(f64::from),
            ..bound(OptionName::Fps, 1., f64::from(u32::MAX))
        },
        bound(OptionName::Seed, 0., f64::from(u32::MAX)),
        bound(OptionName::Steps, 1., f64::from(u32::MAX)),
        bound(OptionName::Guidance, 0., f64::from(u32::MAX)),
        bound(OptionName::InputCharacters, 1., 4000.),
    ]
}

/// Generation length is bounded by the served context window when the runtime
/// reports one; Pumas adds no fixed cap of its own.
fn text_bounds(context_tokens: Option<u32>) -> Vec<OptionBound> {
    vec![
        bound(
            OptionName::MaxTokens,
            1.,
            f64::from(context_tokens.unwrap_or(u32::MAX)),
        ),
        bound(OptionName::Temperature, 0., 2.),
        bound(OptionName::TopP, 0., 1.),
    ]
}
