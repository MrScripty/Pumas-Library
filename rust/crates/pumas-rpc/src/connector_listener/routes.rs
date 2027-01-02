//! The listener's routes, key check and shared-call admission.

use super::cloud::{self, CloudOffer, Retold, Unfit};
use super::usage::{shared_answer, CallRecord, CallUsage, InFlight, BUSY_CODE, LISTENER_REFUSALS};
use super::{ConnectorEndpoint, ConnectorListenerConfig, Shared, SharedModel};
use crate::access::Caller;
use crate::handlers::{Readers, Unread};
use crate::http_transport::RequestDisconnect;
use crate::request_record::Ending;
use crate::request_rules::{self, BodyRules, Sender};
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use pumas_library::access::ModelRef;
use pumas_library::usage::Outcome;
use serde_json::{json, Map, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::watch;

/// The gateway's request-body bound applies (`server::MAX_REQUEST_BODY_BYTES`).
const MAX_BODY_BYTES: usize = crate::server::MAX_REQUEST_BODY_BYTES;
/// More than any error of the pipeline.
const MAX_ERROR_BYTES: usize = 64 * 1024;

pub(super) static READERS: Readers = Readers::new();

/// Tool-calling fields, refused unless the owner allows tools.
const TOOL_FIELDS: [&str; 4] = ["tools", "tool_choice", "functions", "function_call"];
/// Server-side integrations, always refused.
const INTEGRATION_FIELDS: [&str; 2] = ["integrations", "mcp_servers"];

/// Counts the calls to all cloud models together. No model has this id.
const CLOUD_CALLS: &str = "cloud models";

/// What a call to a local model may hold.
fn body_rules(endpoint: ConnectorEndpoint) -> BodyRules {
    match endpoint {
        ConnectorEndpoint::Chat => BodyRules::Chat,
        ConnectorEndpoint::Images => BodyRules::Image,
        ConnectorEndpoint::Speech => BodyRules::Speech,
        ConnectorEndpoint::Transcriptions => BodyRules::Upload,
    }
}

const BUSY: &str = "This box is busy; retry later.";
/// A shared model no profile serves now.
const UNSERVED: &str =
    "That model is shared from this box but is not being served now; retry later or see /v1/models.";

pub(super) fn router(shared: Arc<Shared>) -> Router {
    Router::new().fallback(handle).with_state(shared)
}

fn error(status: StatusCode, code: &str, message: &str) -> Response {
    let mut response = (
        status,
        Json(json!({ "error": { "code": code, "message": message } })),
    )
        .into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn busy() -> Response {
    let mut response = error(StatusCode::SERVICE_UNAVAILABLE, "box_busy", BUSY);
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from(1u32));
    response
}

/// Constant-time comparison of the presented bearer token with the key.
fn authorized(headers: &HeaderMap, config: &ConnectorListenerConfig) -> bool {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let (Some(value), None) = (values.next(), values.next()) else {
        return false;
    };
    let Some(token) = value.as_bytes().strip_prefix(b"Bearer ") else {
        return false;
    };
    let key = config.key.expose().as_bytes();
    token.len() == key.len()
        && token
            .iter()
            .zip(key)
            .fold(0u8, |diff, (left, right)| diff | (left ^ right))
            == 0
}

/// Every route this listener serves now, sorted, with its methods.
fn served_routes(config: &ConnectorListenerConfig) -> Vec<(&'static str, Method)> {
    let mut routes = vec![("/openapi.json", Method::GET), ("/v1/models", Method::GET)];
    routes.extend(
        config
            .endpoints
            .iter()
            .map(|endpoint| (endpoint.path(), Method::POST)),
    );
    routes.sort_by_key(|(path, _)| *path);
    routes
}

async fn handle(State(shared): State<Arc<Shared>>, request: Request) -> Response {
    let config = shared.config();
    if !authorized(request.headers(), &config) {
        let mut response = error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Send this listener's key as Authorization: Bearer <key>.",
        );
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        return response;
    }
    let routes = served_routes(&config);
    let path = request.uri().path().to_owned();
    let Some((_, method)) = routes.iter().find(|(route, _)| *route == path) else {
        let list: Vec<_> = routes.iter().map(|(route, _)| *route).collect();
        return (
            StatusCode::NOT_FOUND,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "error": {
                "code": "route_not_found",
                "message": "This listener serves only the routes listed in routes.",
                "routes": list,
            } })),
        )
            .into_response();
    };
    let allow = format!("OPTIONS, {method}");
    if request.method() == Method::OPTIONS {
        return (StatusCode::NO_CONTENT, [(header::ALLOW, allow)]).into_response();
    }
    if request.method() != method {
        let mut response = error(
            StatusCode::METHOD_NOT_ALLOWED,
            "method_not_allowed",
            "This route does not answer that method; see the Allow header.",
        );
        response.headers_mut().insert(
            header::ALLOW,
            HeaderValue::from_str(&allow).expect("a valid Allow value"),
        );
        return response;
    }
    match path.as_str() {
        "/openapi.json" => Json(openapi(&config)).into_response(),
        "/v1/models" => models(&shared, &config).await,
        _ => {
            let endpoint = ConnectorEndpoint::for_path(&path).expect("a served endpoint route");
            shared_call(shared, config, endpoint, request).await
        }
    }
}

/// An OpenAPI document listing exactly the allowed endpoint routes.
fn openapi(config: &ConnectorListenerConfig) -> Value {
    let paths: Map<String, Value> = config
        .endpoints
        .iter()
        .map(|endpoint| {
            (
                endpoint.path().to_owned(),
                json!({ "post": { "operationId": endpoint.name() } }),
            )
        })
        .collect();
    json!({
        "openapi": "3.1.0",
        "info": { "title": "Pumas connector listener", "version": env!("CARGO_PKG_VERSION") },
        "paths": paths,
    })
}

/// The capability names an entry lists, narrowed to the endpoints the model
/// is shared for. Torch's work labels name the same endpoints.
fn narrowed_capabilities(
    entry: &Value,
    model: &SharedModel,
    config: &ConnectorListenerConfig,
) -> Vec<&'static str> {
    let mut names: Vec<&'static str> = Vec::new();
    for capability in entry["capabilities"].as_array().into_iter().flatten() {
        let endpoint = match capability.as_str() {
            Some("chat") => ConnectorEndpoint::Chat,
            Some("images" | "image_generation") => ConnectorEndpoint::Images,
            Some("speech" | "speech_generation") => ConnectorEndpoint::Speech,
            Some("transcriptions" | "audio_transcription") => ConnectorEndpoint::Transcriptions,
            _ => continue,
        };
        if config.endpoints.contains(&endpoint)
            && model.endpoints.contains(&endpoint)
            && !names.contains(&endpoint.name())
        {
            names.push(endpoint.name());
        }
    }
    names
}

/// The shared models a profile serves now, each named by its alias.
async fn models(shared: &Shared, config: &ConnectorListenerConfig) -> Response {
    let served = match shared.deps.serving.served_models().await {
        Ok(served) => served,
        Err(reason) => {
            tracing::warn!(connector = %config.connector_id, %reason, "shared model list unavailable");
            return error(
                StatusCode::SERVICE_UNAVAILABLE,
                "models_unavailable",
                "The model list is unavailable; retry later.",
            );
        }
    };
    let mut data = Vec::new();
    for model in &config.shared_models {
        if model.is_cloud {
            let offer = shared
                .deps
                .cloud
                .offer(&config.connector_id, &model.model_id);
            if let Ok(offer) = offer.await {
                data.extend(cloud_entry(model, config, &offer));
            }
            continue;
        }
        let Some(entry) = served
            .iter()
            .find(|entry| entry["id"].as_str() == Some(model.served_id.as_str()))
        else {
            continue;
        };
        let mut listed = json!({
            "id": model.alias,
            "object": "model",
            "created": entry.get("created").cloned().unwrap_or(json!(0)),
            "owned_by": entry.get("owned_by").cloned().unwrap_or(json!("pumas")),
        });
        if let Some(engine) = entry.get("engine") {
            listed["engine"] = engine.clone();
        }
        let capabilities = narrowed_capabilities(entry, model, config);
        if !capabilities.is_empty() {
            listed["capabilities"] = json!(capabilities);
        }
        if let Some(context) = entry.get("context_length") {
            listed["context_length"] = context.clone();
        }
        // Where the gateway says the model runs (ct-agent leaves the GPU
        // off the card when every shared model is on the CPU).
        if let Some(device) = entry.get("device") {
            listed["device"] = device.clone();
        }
        data.push(listed);
    }
    Json(json!({ "object": "list", "data": data })).into_response()
}

/// What the network is told of a cloud model: nothing of whose it is.
fn cloud_entry(
    model: &SharedModel,
    config: &ConnectorListenerConfig,
    offer: &CloudOffer,
) -> Option<Value> {
    let chat = ConnectorEndpoint::Chat;
    if !config.endpoints.contains(&chat) || !model.endpoints.contains(&chat) {
        return None;
    }
    let mut listed = json!({
        "id": model.alias,
        "object": "model",
        "created": 0,
        "owned_by": "pumas",
        "capabilities": [chat.name()],
        // Prompts leave this machine for a provider.
        "execution_location": "remote",
    });
    if let Some(context) = offer.context_length {
        listed["context_length"] = json!(context);
    }
    Some(listed)
}

/// A decoded request body, with its model rewritten for the pipeline.
enum Decoded {
    Json(Map<String, Value>),
    Form(Vec<FormField>),
}

struct FormField {
    name: String,
    file_name: Option<String>,
    content_type: Option<String>,
    value: Bytes,
}

impl Decoded {
    fn model(&self) -> Option<&str> {
        match self {
            Self::Json(object) => object.get("model")?.as_str(),
            Self::Form(fields) => fields
                .iter()
                .find(|field| field.name == "model")
                .and_then(|field| std::str::from_utf8(&field.value).ok()),
        }
    }

    fn set_model(&mut self, model: &str) {
        match self {
            Self::Json(object) => {
                object.insert("model".to_owned(), Value::String(model.to_owned()));
            }
            Self::Form(fields) => {
                for field in fields.iter_mut().filter(|field| field.name == "model") {
                    field.value = Bytes::from(model.to_owned());
                }
            }
        }
    }

    /// The body and its content type, encoded again.
    fn encode(self) -> (String, Vec<u8>) {
        match self {
            Self::Json(object) => (
                "application/json".to_owned(),
                serde_json::to_vec(&object).expect("a JSON object encodes"),
            ),
            Self::Form(fields) => {
                let boundary = format!("pumas-{}", hex_boundary());
                let mut body = Vec::new();
                for field in fields {
                    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
                    let mut disposition = format!(
                        "Content-Disposition: form-data; name=\"{}\"",
                        quoted(&field.name)
                    );
                    if let Some(file_name) = &field.file_name {
                        disposition.push_str(&format!("; filename=\"{}\"", quoted(file_name)));
                    }
                    body.extend_from_slice(disposition.as_bytes());
                    body.extend_from_slice(b"\r\n");
                    if let Some(content_type) = &field.content_type {
                        body.extend_from_slice(
                            format!(
                                "Content-Type: {}\r\n",
                                content_type.replace(['\r', '\n'], "")
                            )
                            .as_bytes(),
                        );
                    }
                    body.extend_from_slice(b"\r\n");
                    body.extend_from_slice(&field.value);
                    body.extend_from_slice(b"\r\n");
                }
                body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
                (format!("multipart/form-data; boundary={boundary}"), body)
            }
        }
    }
}

fn quoted(value: &str) -> String {
    value.replace(['\r', '\n'], "").replace('"', "%22")
}

fn hex_boundary() -> String {
    pumas_library::secret_store::generate_ephemeral_key()
        .expose()
        .chars()
        .take(32)
        .collect()
}

/// Decode the body; any failure is a 400 before admission, never counted
/// (engine detection sends a malformed `POST`).
async fn decode(
    endpoint: ConnectorEndpoint,
    headers: &HeaderMap,
    body: Bytes,
) -> Result<Decoded, Response> {
    let malformed = || {
        error(
            StatusCode::BAD_REQUEST,
            "invalid_body",
            match endpoint {
                ConnectorEndpoint::Transcriptions => {
                    "The request body must be multipart/form-data."
                }
                _ => "The request body must be a JSON object.",
            },
        )
    };
    if endpoint != ConnectorEndpoint::Transcriptions {
        return serde_json::from_slice::<Map<String, Value>>(&body)
            .map(Decoded::Json)
            .map_err(|_| malformed());
    }
    let mut request = axum::http::Request::new(Body::from(body));
    *request.headers_mut() = headers.clone();
    let mut form =
        <axum::extract::Multipart as axum::extract::FromRequest<()>>::from_request(request, &())
            .await
            .map_err(|_| malformed())?;
    let mut fields = Vec::new();
    while let Some(field) = form.next_field().await.map_err(|_| malformed())? {
        let name = field.name().unwrap_or_default().to_owned();
        let file_name = field.file_name().map(str::to_owned);
        let content_type = field.content_type().map(str::to_owned);
        let value = field.bytes().await.map_err(|_| malformed())?;
        fields.push(FormField {
            name,
            file_name,
            content_type,
            value,
        });
    }
    Ok(Decoded::Form(fields))
}

/// Watches for the owner's generations while a shared call runs and says
/// when the call must give way: a generation is in flight and cannot run
/// beside it.
async fn watch_owner(
    shared: Arc<Shared>,
    served_id: String,
    preempted: Arc<AtomicBool>,
    tell: watch::Sender<bool>,
) {
    let mut owner = shared.deps.owner_activity.subscribe();
    loop {
        let active = *owner.borrow_and_update() > 0;
        if active
            && !shared
                .deps
                .serving
                .runs_beside(&served_id, shared.model_in_flight(&served_id))
                .await
        {
            preempted.store(true, Ordering::SeqCst);
            tell.send_replace(true);
            return;
        }
        if owner.changed().await.is_err() {
            return;
        }
    }
}

/// Watches while a call to a cloud model runs and says when it has to end:
/// the owner turned sharing off, or took back something the call needs.
async fn watch_cloud(
    shared: Arc<Shared>,
    connector_id: String,
    model_id: String,
    preempted: Arc<AtomicBool>,
    tell: watch::Sender<bool>,
    mut changes: crate::handlers::cloud_sharing::Changes,
) {
    let mut ended = shared.cloud_ended.subscribe();
    loop {
        let goes_on = !*ended.borrow_and_update()
            && shared.deps.cloud.may_go_on(&connector_id, &model_id).await;
        if !goes_on {
            preempted.store(true, Ordering::SeqCst);
            tell.send_replace(true);
            return;
        }
        tokio::select! {
            () = changes.next() => {}
            // The sender lives as long as `shared`.
            _ = ended.changed() => {}
        }
    }
}

/// What a caller is told when a local model did not answer. A request that is
/// itself at fault fails again however often it is sent.
fn neutral_reason(status: StatusCode) -> &'static str {
    match status {
        StatusCode::BAD_REQUEST
        | StatusCode::PAYLOAD_TOO_LARGE
        | StatusCode::UNSUPPORTED_MEDIA_TYPE
        | StatusCode::UNPROCESSABLE_ENTITY => "The model could not take this request.",
        _ => "The model could not answer this call; retry later.",
    }
}

/// What a caller is told when a cloud model did not answer. The pipeline's
/// own words and codes say how the owner stands with the provider.
fn cloud_failure(status: StatusCode) -> Response {
    match status {
        StatusCode::BAD_REQUEST => error(
            StatusCode::BAD_REQUEST,
            "call_failed",
            "The model could not take this request. A long prompt may need a lower max_tokens.",
        ),
        // What is held for other calls, or the provider's rate limit.
        StatusCode::PAYMENT_REQUIRED | StatusCode::TOO_MANY_REQUESTS => busy(),
        StatusCode::FORBIDDEN | StatusCode::NOT_FOUND | StatusCode::SERVICE_UNAVAILABLE => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "model_unavailable",
            UNSERVED,
        ),
        _ => error(
            StatusCode::BAD_GATEWAY,
            "call_failed",
            "The model could not answer this call; retry later.",
        ),
    }
}

async fn shared_call(
    shared: Arc<Shared>,
    config: Arc<ConnectorListenerConfig>,
    endpoint: ConnectorEndpoint,
    request: Request,
) -> Response {
    let (parts, body) = request.into_parts();
    let body = match axum::body::to_bytes(body, MAX_BODY_BYTES).await {
        Ok(body) => body,
        Err(_) => {
            return error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "body_too_large",
                "The request body is too large.",
            )
        }
    };
    let arrived = body.len();
    let mut decoded = match decode(endpoint, &parts.headers, body).await {
        Ok(decoded) => decoded,
        Err(response) => return response,
    };
    let usage = CallUsage::begin(&shared, &config.connector_id, endpoint);
    let refuse = |status, code, message| {
        debug_assert!(LISTENER_REFUSALS.contains(&code), "{code}");
        usage.finish(Outcome::Refused, Some(code));
        error(status, code, message)
    };
    if let Decoded::Json(object) = &decoded {
        if INTEGRATION_FIELDS
            .iter()
            .any(|field| object.contains_key(*field))
        {
            return refuse(
                StatusCode::BAD_REQUEST,
                "integrations_not_allowed",
                "Server-side integrations are not offered on this box.",
            );
        }
        // What a cloud model is asked is looked at field by field below.
        let for_cloud = decoded.model().is_some_and(|alias| {
            let mut shared = config.shared_models.iter();
            shared.any(|model| model.is_cloud && model.alias == alias)
        });
        let has_tool_fields = TOOL_FIELDS.iter().any(|field| object.contains_key(*field));
        if !config.allow_tools && !for_cloud && has_tool_fields {
            return refuse(
                StatusCode::BAD_REQUEST,
                "tools_not_allowed",
                "Tool calls are not offered on this box.",
            );
        }
    }
    let Some(alias) = decoded.model().map(str::to_owned) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "model_required",
            "The request must name a shared model.",
        );
    };
    // A picked model no profile serves now is refused for now (503), not
    // as unknown (404): the owner shares it, and it returns once a profile
    // serves it again. Neither refusal repeats the name: it could be
    // anything a caller guessed, such as a local path.
    let unserved = || {
        refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "model_unavailable",
            UNSERVED,
        )
    };
    let Some(model) = config
        .shared_models
        .iter()
        .find(|model| model.alias == alias)
        .cloned()
    else {
        if let Some(model_id) = config.unserved_aliases.get(&alias) {
            // A cloud model is asked about below: it is never in this list.
            usage
                .record
                .set_meant_model(ModelRef::Local(model_id.clone()));
            return unserved();
        }
        return refuse(
            StatusCode::NOT_FOUND,
            "model_not_shared",
            "That model is not offered on this box; see /v1/models.",
        );
    };
    match model.model_id.parse() {
        Ok(cloud) if model.is_cloud => usage.record.set_meant_model(cloud),
        _ => usage
            .record
            .set_meant_model(ModelRef::Local(model.model_id.clone())),
    }
    // Only the cost of a chat is counted, so a cloud model does nothing else.
    let fits = !model.is_cloud || endpoint == ConnectorEndpoint::Chat;
    if !fits || !model.endpoints.contains(&endpoint) {
        return refuse(
            StatusCode::FORBIDDEN,
            "access_denied",
            "That model is not offered for this endpoint; see /v1/models.",
        );
    }
    // Before the model is looked at, so no change in between is missed.
    let cloud_changes = model.is_cloud.then(|| shared.deps.cloud.changes());
    if model.is_cloud {
        let offer = shared
            .deps
            .cloud
            .offer(&config.connector_id, &model.model_id);
        let Ok(offer) = offer.await else {
            return unserved();
        };
        let Decoded::Json(object) = &mut decoded else {
            return unserved();
        };
        match cloud::request(object, &offer, config.allow_tools) {
            Ok(request) => *object = request,
            Err(Unfit::Tools) => {
                return refuse(
                    StatusCode::BAD_REQUEST,
                    "tools_not_allowed",
                    "Tool calls are not offered for this model.",
                )
            }
            Err(Unfit::Length) => {
                return refuse(
                    StatusCode::BAD_REQUEST,
                    "max_tokens_required",
                    "This prompt is long: say with max_tokens how long the answer may be.",
                )
            }
            Err(Unfit::Field) => {
                return refuse(
                    StatusCode::BAD_REQUEST,
                    "field_not_allowed",
                    cloud::FIELD_REASON,
                )
            }
        }
    } else {
        if let Decoded::Json(object) = &mut decoded {
            let rules = body_rules(endpoint);
            if let Err(reason) = request_rules::check_fields(rules, Sender::Connector, object) {
                return refuse(StatusCode::BAD_REQUEST, "field_not_allowed", &reason);
            }
        }
        let served = shared
            .deps
            .serving
            .served_models()
            .await
            .unwrap_or_default();
        let Some(entry) = served
            .iter()
            .find(|entry| entry["id"].as_str() == Some(model.served_id.as_str()))
        else {
            return unserved();
        };
        match (endpoint, &mut decoded) {
            (ConnectorEndpoint::Chat, Decoded::Json(object)) => {
                let context = entry["context_length"].as_u64();
                if let Err(reason) = request_rules::bound_numbers(object, context) {
                    return refuse(StatusCode::BAD_REQUEST, "field_not_allowed", &reason);
                }
            }
            // The route would refuse it too, but its answer stays hidden.
            (ConnectorEndpoint::Images, Decoded::Json(object)) => {
                if let Err(reason) = crate::handlers::check_image_request(object) {
                    return refuse(StatusCode::BAD_REQUEST, "field_not_allowed", &reason);
                }
            }
            _ => {}
        }
    }
    // Admission: lower priority than the owner. Nothing is admitted after
    // admission closed, nor on this machine's own engines while an owner
    // generation is in flight. A cloud model takes nothing from that one.
    if !*shared.admission_open.borrow()
        || (!model.is_cloud && shared.deps.owner_activity.is_active())
    {
        usage.finish(Outcome::Refused, Some(BUSY_CODE));
        return busy();
    }
    // Concurrency from capacity: a model already running a shared call takes
    // another only when its profile reports a free slot; unknown capacity
    // means one shared call at a time. The slot is reserved before the check
    // so calls arriving together each see the ones ahead of them.
    let counted = match model.is_cloud {
        true => CLOUD_CALLS.to_owned(),
        false => model.served_id.clone(),
    };
    let (in_flight, ahead) = InFlight::enter(shared.clone(), counted);
    let has_room = match (ahead, model.is_cloud) {
        (0, _) => true,
        (ahead, true) => ahead < config.cloud_calls,
        (ahead, false) => {
            shared
                .deps
                .serving
                .runs_beside(&model.served_id, ahead)
                .await
        }
    };
    if !has_room {
        // Recorded before the slot is released, as every call is, so a
        // status that sees the count drop sees the call.
        usage.finish(Outcome::Refused, Some(BUSY_CODE));
        drop(in_flight);
        return busy();
    }
    // The generation lifetime's disconnect path: the caller leaving, or the
    // owner: a generation that cannot run beside this one or, for a cloud
    // model, a setting that no longer allows it.
    let (tell, preempt) = watch::channel(false);
    let preempted = Arc::new(AtomicBool::new(false));
    let (signal, disconnect) = watch::channel(false);
    let disconnect = RequestDisconnect::from_signal(disconnect);
    usage.record.slot().set_end(disconnect.clone());
    let caller = parts.extensions.get::<RequestDisconnect>().cloned();
    let watcher = tokio::spawn({
        let shared = shared.clone();
        let served_id = model.served_id.clone();
        let connector_id = config.connector_id.clone();
        let preempted = preempted.clone();
        let mut preempt = preempt.clone();
        async move {
            // Dropped with this task: a call that ended is not watched on.
            let owner = async {
                match cloud_changes {
                    Some(changes) => {
                        watch_cloud(shared, connector_id, served_id, preempted, tell, changes).await
                    }
                    None => watch_owner(shared, served_id, preempted, tell).await,
                }
                std::future::pending::<()>().await;
            };
            tokio::select! {
                () = async { match caller { Some(caller) => caller.disconnected().await, None => std::future::pending().await } } => {}
                _ = preempt.wait_for(|preempted| *preempted) => {}
                () = owner => {}
            }
            signal.send_replace(true);
            std::future::pending::<()>().await;
        }
    });
    // The engine gets files that Pumas wrote. A cloud model gets text only.
    if let Decoded::Json(object) = &mut decoded {
        let files = request_rules::files(body_rules(endpoint), object);
        let read = tokio::select! {
            biased;
            () = disconnect.clone().disconnected() => None,
            () = shared.admission_closed() => None,
            read = crate::handlers::rewrite_files(files, arrived, &READERS) => Some(read),
        };
        let refused = match read {
            Some(Ok(_)) => None,
            Some(Err(Unread::Busy)) => {
                usage.finish(Outcome::Refused, Some(BUSY_CODE));
                Some(busy())
            }
            Some(Err(Unread::Refused(reason))) => Some(refuse(
                StatusCode::BAD_REQUEST,
                "field_not_allowed",
                &reason,
            )),
            None => {
                usage.finish(Outcome::Cancelled, None);
                Some(busy())
            }
        };
        if let Some(refused) = refused {
            watcher.abort();
            drop(in_flight);
            return refused;
        }
    }
    let record = CallRecord {
        usage: usage.clone(),
        alias: model.alias.clone(),
        retold: model.is_cloud.then(|| Retold::new(model.alias.clone())),
        preempted: preempted.clone(),
        ending: Ending::new(Some(disconnect.clone()), Default::default()),
        watcher: watcher.abort_handle(),
        preempt: preempt.clone(),
    };

    decoded.set_model(&model.served_id);
    let (content_type, body) = decoded.encode();
    let mut forwarded = axum::http::Request::post(endpoint.path())
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(body))
        .expect("a valid forwarded request");
    forwarded.extensions_mut().insert(disconnect);
    forwarded
        .extensions_mut()
        .insert(Caller::connector(&config.connector_id).with_record(usage.record.clone()));

    let mut preempt_head = preempt.clone();
    let response = tokio::select! {
        biased;
        _ = preempt_head.wait_for(|preempted| *preempted) => None,
        response = shared.deps.serving.serve(forwarded) => Some(response),
    };
    let Some(response) = response else {
        // Dropping the handler before its answer cancels it, as a caller
        // that disconnects does.
        watcher.abort();
        usage.finish(Outcome::Cancelled, None);
        drop(in_flight);
        return busy();
    };
    let (mut parts, body) = response.into_parts();
    if !parts.status.is_success() {
        // The pipeline's own reasons may name a library id or a local path,
        // so a shared caller gets only a neutral code and the status. The
        // ledger keeps the pipeline's own code.
        let answer = axum::body::to_bytes(body, MAX_ERROR_BYTES).await;
        let answer: Value = answer
            .ok()
            .and_then(|answer| serde_json::from_slice(&answer).ok())
            .unwrap_or_default();
        let gone = record.gone();
        watcher.abort();
        usage.finish_with_error(answer.get("error"), parts.status, gone);
        drop(in_flight);
        if model.is_cloud {
            return cloud_failure(parts.status);
        }
        let mut neutral = error(parts.status, "call_failed", neutral_reason(parts.status));
        if let Some(retry) = parts.headers.get(header::RETRY_AFTER) {
            neutral
                .headers_mut()
                .insert(header::RETRY_AFTER, retry.clone());
        }
        return neutral;
    }
    parts.headers.remove(header::CONTENT_LENGTH);
    if model.is_cloud {
        let kind = parts.headers.remove(header::CONTENT_TYPE);
        parts.headers.clear();
        parts.extensions.clear();
        if let Some(kind) = kind {
            parts.headers.insert(header::CONTENT_TYPE, kind);
        }
    }
    let body = shared_answer(&parts.headers, body, record, in_flight);
    Response::from_parts(parts, body)
}
