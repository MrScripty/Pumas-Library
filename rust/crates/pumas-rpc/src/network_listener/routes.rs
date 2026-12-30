//! The network listener's own router: an allow list of routes, and what a
//! request passes on its way to one (ADR 0020 sections 3 and 4).
//!
//! In order: the host and origin a browser cannot fake, the endpoint key, a
//! place among the requests in flight, its record in the usage ledger, the
//! rules of its body, and its model's turn. Only then does it reach the
//! handler that the loopback server uses too.

use super::admission::{Admission, BodyMemory, ConnectionControl, ShownKey, Turns};
use super::batches::{Batch, Broken};
use super::settings::requested_host;
use crate::access::{refusal, Caller};
use crate::contract::model_operations::{Capability, ErrorCode};
use crate::gateway_admission::{held_until_delivered, GATEWAY_RETRY_AFTER_SECONDS};
use crate::handlers::{self, FilesFor, Readers, Unread};
use crate::http_rejection::{method_not_allowed, route_not_found, HttpRejection};
use crate::http_transport::RequestDisconnect;
use crate::request_record::{record_request, RequestRecord};
use crate::request_rules::{self, BodyRules, Sender};
use crate::request_scheduler::FromNetwork;
use crate::server::{AppState, MAX_REQUEST_BODY_BYTES};
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, FromRequest, Multipart, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{from_fn_with_state, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, MethodRouter};
use axum::Router;
use futures::StreamExt;
use pumas_library::access::{AccessPolicy, AccessSnapshot, KeyRefusalCode, Principal};
use pumas_library::models::{RuntimeProviderId, ServedModelLoadState};
use serde::Deserialize;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

/// Every route of the network listener, with the rules of its body. A route
/// is on it only by being here.
pub(super) const EXPOSED: &[(&str, Option<BodyRules>)] = &[
    ("/v1/models", None),
    ("/v1/served-models", None),
    ("/v1/capabilities", None),
    ("/v1/model-operations", Some(BodyRules::Typed)),
    ("/v1/chat/completions", Some(BodyRules::Chat)),
    ("/v1/completions", Some(BodyRules::Completion)),
    ("/v1/embeddings", Some(BodyRules::Embedding)),
    ("/v1/rerank", Some(BodyRules::Rerank)),
    ("/v1/images/generations", Some(BodyRules::Image)),
    ("/v1/audio/transcriptions", Some(BodyRules::Upload)),
    ("/v1/audio/speech", Some(BodyRules::Speech)),
    ("/v1/artifacts", None),
    ("/v1/artifacts/{id}", None),
];

/// Every other route of the main server, with why the network does not get
/// it. A test fails for a route that is in neither list.
#[cfg(test)]
pub(super) const WITHHELD: &[(&str, &str)] = &[
    ("/rpc", "administers the whole app"),
    ("/health", "tells about the process, and needs no key"),
    (
        pumas_library::discovery::HTTP_DISCOVERY_PATH,
        "describes the library's owner to programs on this computer",
    ),
    (
        pumas_library::discovery::HTTP_OWNER_RETENTION_PATH,
        "keeps the owner process running",
    ),
    ("/events/model-library-updates", "is the window's"),
    ("/events/model-download-updates", "is the window's"),
    ("/events/status-telemetry-updates", "is the window's"),
    ("/events/runtime-profile-updates", "is the window's"),
    ("/events/serving-status-updates", "is the window's"),
    ("/events/connector-updates", "is the window's"),
    ("/events/remote-provider-updates", "is the window's"),
    (
        crate::handlers::model_card_assets::MODEL_CARD_ASSETS_PATH,
        "shows model cards in the window",
    ),
    ("/scheduler/status", "is for apps on this computer"),
    ("/scheduler/requests/{id}", "is for apps on this computer"),
    ("/scheduler/preview", "is for apps on this computer"),
    ("/scheduler/leases", "is for apps on this computer"),
    ("/scheduler/leases/{id}", "is for apps on this computer"),
];

/// How long a body may pause, and take in all.
const BODY_PAUSE: Duration = Duration::from_secs(30);
const BODY_WAIT: Duration = Duration::from_secs(10 * 60);

const NEEDS_KEY: &str =
    "this Pumas answers the network only with an endpoint key; send one as Authorization: Bearer <key>";

/// What the listener's requests share.
pub(super) struct Shared {
    pub(super) state: Arc<AppState>,
    pub(super) policy: AccessPolicy,
    pub(super) admission: Arc<Admission>,
    /// The hosts a request may name.
    pub(super) hosts: Vec<String>,
}

fn handler(path: &str) -> MethodRouter<Arc<AppState>> {
    match path {
        "/v1/models" => get(handlers::handle_openai_models),
        "/v1/served-models" => get(handlers::handle_served_models),
        "/v1/capabilities" => get(handlers::handle_capabilities),
        "/v1/model-operations" => post(handlers::handle_model_operations),
        "/v1/chat/completions"
        | "/v1/completions"
        | "/v1/embeddings"
        | "/v1/rerank"
        | "/v1/images/generations" => post(handlers::handle_openai_proxy),
        "/v1/audio/transcriptions" => post(handlers::handle_audio_transcriptions),
        "/v1/audio/speech" => post(handlers::handle_audio_speech),
        "/v1/artifacts" => get(handlers::handle_list_artifacts),
        "/v1/artifacts/{id}" => {
            get(handlers::handle_get_artifact).delete(handlers::handle_delete_artifact)
        }
        _ => unreachable!("{path} is exposed without a handler"),
    }
}

pub(super) fn router(shared: Arc<Shared>) -> Router {
    let state = shared.state.clone();
    EXPOSED
        .iter()
        .fold(Router::new(), |router, (path, rules)| {
            let route = match rules {
                Some(rules) => handler(path)
                    .route_layer(from_fn_with_state((shared.clone(), *rules), check_body)),
                None => handler(path),
            };
            router.route(path, route)
        })
        // The last layer is the first a request passes.
        .route_layer(from_fn_with_state(state.clone(), record_request))
        .route_layer(from_fn_with_state(shared.clone(), admit))
        .fallback(route_not_found)
        .method_not_allowed_fallback(method_not_allowed)
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BODY_BYTES))
        // Also around the fallbacks: which routes exist is told to key
        // holders only.
        .layer(from_fn_with_state(shared, authenticate))
        .with_state(state)
}

/// Answer, then close: whoever is refused before showing a right key starts
/// again with a new connection, which is counted.
fn closing(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CONNECTION, HeaderValue::from_static("close"));
    response
}

fn unauthenticated(path: &str, reason: &str) -> Response {
    let mut response = refusal(
        path,
        StatusCode::UNAUTHORIZED,
        ErrorCode::Unauthenticated,
        reason,
    );
    response
        .headers_mut()
        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    response
}

/// Why a request is not from a client that was set up for this listener. A
/// web page cannot leave out `Origin`, and one that uses DNS to reach Pumas
/// names its own host.
fn foreign(request: &Request, hosts: &[String]) -> Option<&'static str> {
    if request.headers().contains_key(header::ORIGIN) {
        return Some("requests from web pages are not accepted from the network");
    }
    let mut named = request.headers().get_all(header::HOST).iter();
    let host = match (named.next(), named.next(), request.uri().authority()) {
        (Some(host), None, None) => host.to_str().ok().and_then(requested_host),
        _ => None,
    };
    if host.is_some_and(|host| hosts.contains(&host)) {
        None
    } else {
        Some("the request does not name this Pumas in its Host header; use the address shown in Pumas, or add the name there")
    }
}

/// The one key a request presents.
fn bearer(headers: &HeaderMap) -> Option<&str> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let (Some(value), None) = (values.next(), values.next()) else {
        return None;
    };
    let (scheme, key) = value.to_str().ok()?.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| key.trim())
}

/// Which value of the key `id` is the current one; none when it is revoked.
pub(super) fn key_version(policy: &AccessSnapshot, id: &str) -> Option<String> {
    policy
        .keys
        .iter()
        .find(|key| key.id == id && key.revoked_at.is_none())
        .map(|key| key.rotated_at.as_ref().unwrap_or(&key.created_at).clone())
}

/// Establish the caller by its endpoint key, or refuse. Nothing here is ever
/// the owner.
async fn authenticate(
    State(shared): State<Arc<Shared>>,
    mut request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path().to_owned();
    let Some(connection) = request.extensions().get::<ConnectionControl>().cloned() else {
        tracing::error!("a network request came without its connection");
        return closing(HttpRejection::HandlerLost.into_response());
    };
    if let Some(reason) = foreign(&request, &shared.hosts) {
        return closing(refusal(
            &path,
            StatusCode::FORBIDDEN,
            ErrorCode::AccessDenied,
            reason,
        ));
    }
    let Some(key) = bearer(request.headers()) else {
        return closing(unauthenticated(&path, NEEDS_KEY));
    };
    // Read first: a key given a new value meanwhile then shows below.
    let before = shared.policy.snapshot();
    let id = match shared.policy.authenticate(key).await {
        Ok(Principal::EndpointKey(id)) => id,
        Ok(_) => return closing(unauthenticated(&path, NEEDS_KEY)),
        Err(refused) if refused.code == KeyRefusalCode::Unverifiable => {
            return closing(refusal(
                &path,
                StatusCode::SERVICE_UNAVAILABLE,
                ErrorCode::CapabilityUnavailable,
                &refused.reason,
            ));
        }
        Err(refused) => {
            let answered = tokio::select! {
                answered = shared.admission.delay_wrong_key(connection.source()) => answered,
                () = disconnected(&request) => false,
            };
            if !answered {
                connection.end();
            }
            return closing(unauthenticated(&path, &refused.reason));
        }
    };
    let version = key_version(&before, &id);
    if let Some(version) = version.clone() {
        let shown = ShownKey {
            id: id.clone(),
            version,
        };
        if let Err(limit) = connection.show(shown) {
            return closing(at_capacity(limit, "connections from the network"));
        }
    }
    // The connection is known by its key now, so a later change closes it; one
    // made before that is seen here.
    if version.is_none() || key_version(&shared.policy.snapshot(), &id) != version {
        connection.end();
        return closing(unauthenticated(
            &path,
            "this endpoint key was changed or revoked just now",
        ));
    }
    request
        .extensions_mut()
        .insert(Caller::from(Principal::EndpointKey(id)));
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

fn at_capacity(limit: usize, traffic: &'static str) -> Response {
    let mut response = HttpRejection::GatewayCapacity { limit, traffic }.into_response();
    response.headers_mut().insert(
        header::RETRY_AFTER,
        HeaderValue::from(GATEWAY_RETRY_AFTER_SECONDS),
    );
    response
}

/// Resolves when the request's caller is gone, or its connection was ended.
fn disconnected(request: &Request) -> impl std::future::Future<Output = ()> + Send + 'static {
    let disconnect = request.extensions().get::<RequestDisconnect>().cloned();
    async move {
        match disconnect {
            Some(disconnect) => disconnect.disconnected().await,
            None => std::future::pending().await,
        }
    }
}

/// Hold a place among the network's requests until the answer is delivered.
async fn admit(
    State(shared): State<Arc<Shared>>,
    caller: Caller,
    mut request: Request,
    next: Next,
) -> Response {
    let Principal::EndpointKey(key) = caller.principal() else {
        return unauthenticated(request.uri().path(), NEEDS_KEY);
    };
    request.extensions_mut().insert(FromNetwork);
    match shared.admission.begin(key) {
        Ok(place) => held_until_delivered(next.run(request).await, place),
        Err(limit) => at_capacity(limit, "requests from the network"),
    }
}

/// Read a body and hold it against its route's rules, then wait for the
/// model's turn. The handler gets what was checked, not what was sent.
async fn check_body(
    State((shared, rules)): State<(Arc<Shared>, BodyRules)>,
    caller: Caller,
    request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path().to_owned();
    let refuse = |status, code, reason: &str| refusal(&path, status, code, reason);
    let gone = disconnected(&request);
    let (mut parts, body) = request.into_parts();
    let declared = parts
        .headers
        .get(header::CONTENT_LENGTH)
        .and_then(|length| length.to_str().ok()?.parse::<usize>().ok());
    if declared.is_some_and(|length| length > MAX_REQUEST_BODY_BYTES) {
        return closing(too_large(&path));
    }
    let Principal::EndpointKey(key) = caller.principal() else {
        return unauthenticated(&path, NEEDS_KEY);
    };
    let mut memory = shared.admission.body(key);
    let bytes = match read_body(body, &mut memory).await {
        Err(BodyFailure::NoMemory) => {
            return closing(at_capacity(
                super::admission::IN_FLIGHT,
                "requests from the network, some of them large",
            ))
        }
        Ok(bytes) => bytes,
        Err(BodyFailure::TooLarge) => return closing(too_large(&path)),
        Err(BodyFailure::Slow) => {
            return closing(refuse(
                StatusCode::REQUEST_TIMEOUT,
                ErrorCode::InvalidRequest,
                "the request body did not arrive in time",
            ))
        }
        Err(BodyFailure::Broken) => {
            return closing(refuse(
                StatusCode::BAD_REQUEST,
                ErrorCode::InvalidRequest,
                "the request body could not be read",
            ))
        }
    };
    let quitting = shared.state.shutdown_request.clone();
    let mut stop = std::pin::pin!(async move {
        tokio::select! {
            () = gone => HttpRejection::HandlerLost,
            () = quitting.requested() => HttpRejection::ShuttingDown,
        }
    });
    let stopped = |why: HttpRejection| {
        if matches!(why, HttpRejection::HandlerLost) {
            caller.record(RequestRecord::stopped);
        }
        why.into_response()
    };
    let mut parsing = if bytes.len() > PARSED_TOGETHER {
        Some(shared.admission.parsing.lock().await)
    } else {
        None
    };
    let (checked, wanted) = match rules {
        BodyRules::Upload => {
            let wanted = uploaded_model(&parts.headers, bytes.clone()).await;
            (Checked::Whole(bytes), wanted)
        }
        rules => match serde_json::from_slice::<Value>(&bytes) {
            Ok(mut body) => {
                let arrived = bytes.len();
                let unfit = match rules {
                    BodyRules::Typed => handlers::contract_refusal(&bytes),
                    _ => None,
                };
                drop(bytes);
                if let Err(reason) = request_rules::check(rules, Sender::Network, &mut body) {
                    return refuse(StatusCode::BAD_REQUEST, ErrorCode::InvalidRequest, &reason);
                }
                if let Some(reason) = unfit {
                    return refuse(StatusCode::BAD_REQUEST, ErrorCode::InvalidRequest, &reason);
                }
                if holds_files(rules, &mut body) {
                    // Files wait for each other, not for the bodies that are
                    // still to be parsed.
                    drop(parsing.take());
                    match handlers::files_for(&shared.state, &caller, &path, &body).await {
                        FilesFor::Refused(refused) => return refused,
                        FilesFor::Cloud => {}
                        // It gets files that Pumas wrote.
                        FilesFor::Runtime => {
                            let object = body.as_object_mut().expect("it holds files");
                            let files = request_rules::files(rules, object);
                            let read = tokio::select! {
                                biased;
                                why = stop.as_mut() => return stopped(why),
                                read = handlers::rewrite_files(files, arrived, &READERS) => read,
                            };
                            match read {
                                Ok(larger) if memory.grow(larger) => {}
                                Ok(_) => {
                                    return at_capacity(
                                        super::admission::IN_FLIGHT,
                                        "requests from the network, some of them large",
                                    )
                                }
                                Err(Unread::Busy) => {
                                    return at_capacity(
                                        Readers::PLACES as usize,
                                        "requests from the network whose files are being read",
                                    )
                                }
                                Err(Unread::Refused(reason)) => {
                                    return refuse(
                                        StatusCode::BAD_REQUEST,
                                        ErrorCode::InvalidRequest,
                                        &reason,
                                    )
                                }
                            }
                        }
                    }
                }
                let wanted = Wanted::of(&body);
                match Batch::of(rules, &mut body) {
                    Ok(Some(batch)) => (Checked::List(batch), wanted),
                    Ok(None) => (Checked::Whole(body.to_string().into()), wanted),
                    Err(reason) => {
                        return refuse(StatusCode::BAD_REQUEST, ErrorCode::InvalidRequest, &reason)
                    }
                }
            }
            Err(error) => {
                return refuse(
                    StatusCode::BAD_REQUEST,
                    ErrorCode::InvalidRequest,
                    // Its place in the body, never the body's text.
                    &format!(
                        "the request body is not valid JSON at line {} column {}",
                        error.line(),
                        error.column()
                    ),
                );
            }
        },
    };
    drop(parsing);
    let waiting = async {
        if let Some(Wanted {
            model,
            profile,
            capability,
        }) = &wanted
        {
            let (state, profile) = (&shared.state, profile.as_deref());
            handlers::wait_for_model(state, &caller, &path, model, profile, *capability).await;
        }
        match turns_of(&shared, &caller, wanted).await {
            Some(turns) => Some((turns.take().await, turns)),
            None => None,
        }
    };
    let turn = tokio::select! {
        turn = waiting => turn,
        why = stop.as_mut() => return stopped(why),
    };
    parts.headers.remove(header::TRANSFER_ENCODING);
    let run = |bytes: Bytes| {
        let mut parts = parts.clone();
        parts
            .headers
            .insert(header::CONTENT_LENGTH, HeaderValue::from(bytes.len()));
        next.clone()
            .run(Request::from_parts(parts, Body::from(bytes)))
    };
    let (turn, turns) = turn.unzip();
    let bytes = match checked {
        Checked::Whole(bytes) => bytes,
        Checked::List(batch) => match turns.filter(|turns| turns.takes_texts_apart()) {
            None => batch.whole(),
            Some(turns) => {
                let first = turn.expect("a turn comes with its turns");
                let run_part = |part| {
                    caller.record(RequestRecord::next_part);
                    run(part)
                };
                let ran = batch.run(&turns, first, stop, run_part).await;
                if ran.answer.is_err() {
                    let usage = serde_json::json!({"usage": ran.usage});
                    caller.record(|record| record.report_answer(&usage));
                }
                return match ran.answer {
                    Ok(response) | Err(Broken::Answer(response)) => response,
                    Err(Broken::Stopped(why)) => stopped(why),
                    Err(Broken::TooLarge) => refuse(
                        StatusCode::BAD_GATEWAY,
                        ErrorCode::ResponseLimit,
                        "the answer for all these texts is too large; send fewer in one request",
                    ),
                    Err(Broken::Unreadable) => refuse(
                        StatusCode::BAD_GATEWAY,
                        ErrorCode::InvalidProviderResult,
                        ErrorCode::InvalidProviderResult.default_message(),
                    ),
                };
            }
        },
    };
    let response = run(bytes).await;
    drop(memory);
    held_until_delivered(response, turn)
}

fn too_large(path: &str) -> Response {
    refusal(
        path,
        StatusCode::PAYLOAD_TOO_LARGE,
        ErrorCode::RequestLimit,
        &format!("the request body exceeds {MAX_REQUEST_BODY_BYTES} bytes"),
    )
}

pub(super) static READERS: Readers = Readers::new();

/// Larger bodies are parsed one at a time: that takes many times their size.
const PARSED_TOGETHER: usize = 1024 * 1024;

enum BodyFailure {
    TooLarge,
    NoMemory,
    Slow,
    Broken,
}

async fn read_body(body: Body, memory: &mut BodyMemory) -> Result<Bytes, BodyFailure> {
    let read = async {
        let mut read = Vec::new();
        let mut pieces = body.into_data_stream();
        loop {
            match tokio::time::timeout(BODY_PAUSE, pieces.next()).await {
                Err(_) => return Err(BodyFailure::Slow),
                Ok(None) => return Ok(Bytes::from(read)),
                Ok(Some(Err(_))) => return Err(BodyFailure::Broken),
                Ok(Some(Ok(piece))) => {
                    if read.len() + piece.len() > MAX_REQUEST_BODY_BYTES {
                        return Err(BodyFailure::TooLarge);
                    }
                    if !memory.grow(piece.len()) {
                        return Err(BodyFailure::NoMemory);
                    }
                    read.extend_from_slice(&piece);
                }
            }
        }
    };
    tokio::time::timeout(BODY_WAIT, read)
        .await
        .unwrap_or(Err(BodyFailure::Slow))
}

/// A body that was held against its route's rules.
enum Checked {
    Whole(Bytes),
    /// One that holds a list, which some runtimes get in parts.
    List(Batch),
}

/// The model a request names.
struct Wanted {
    model: String,
    profile: Option<String>,
    /// What a typed request states that it is for.
    capability: Option<Capability>,
}

impl Wanted {
    fn of(body: &Value) -> Option<Self> {
        let text = |name: &str| Some(body.get(name)?.as_str()?.to_owned());
        Some(Self {
            model: text("model")?,
            profile: text("profile"),
            capability: body
                .get("capability")
                .and_then(|name| Capability::deserialize(name).ok()),
        })
    }
}

fn holds_files(rules: BodyRules, body: &mut Value) -> bool {
    body.as_object_mut()
        .is_some_and(|object| !request_rules::files(rules, object).is_empty())
}

/// The `model` field of an upload. One that cannot be read is refused by the
/// route.
async fn uploaded_model(headers: &HeaderMap, bytes: Bytes) -> Option<Wanted> {
    let mut request = Request::new(Body::from(bytes));
    request.headers_mut().insert(
        header::CONTENT_TYPE,
        headers.get(header::CONTENT_TYPE)?.clone(),
    );
    // Read already, within the listener's bound.
    DefaultBodyLimit::max(MAX_REQUEST_BODY_BYTES).apply(&mut request);
    let mut form = Multipart::from_request(request, &()).await.ok()?;
    while let Ok(Some(field)) = form.next_field().await {
        if field.name() == Some("model") {
            return Some(Wanted {
                model: field.text().await.ok()?.trim().to_owned(),
                profile: None,
                capability: None,
            });
        }
    }
    None
}

/// The turns of the served model a request names. A request that names none,
/// or one its caller may not use, is for the handler to refuse, and does not
/// wait for one.
async fn turns_of(shared: &Shared, caller: &Caller, wanted: Option<Wanted>) -> Option<Arc<Turns>> {
    let wanted = wanted?;
    let api = &shared.state.api;
    let served = api.get_serving_status().await.ok()?.snapshot.served_models;
    let candidates = || {
        served.iter().filter(|model| {
            model.load_state == ServedModelLoadState::Loaded
                && wanted
                    .profile
                    .as_deref()
                    .is_none_or(|profile| model.profile_id.as_str() == profile)
        })
    };
    // As the gateway resolves a name: an alias first, then an id.
    let model = candidates()
        .find(|model| model.model_alias.as_deref() == Some(&wanted.model))
        .or_else(|| candidates().find(|model| model.model_id == wanted.model))?;
    if caller
        .decide(&shared.policy, &model.model_id, &[])
        .denied()
        .is_some()
    {
        return None;
    }
    let turns = shared.admission.turns(&format!(
        "{}\n{}",
        model.profile_id.as_str(),
        model.model_id
    ));
    if turns.capacity_is_old() {
        let capacity = api
            .served_request_capacity(std::slice::from_ref(model))
            .await
            .ok()
            .and_then(|capacity| capacity.first()?.slots);
        // The others run a list as one, or do not say.
        turns.set_capacity(capacity, model.provider == RuntimeProviderId::LlamaCpp);
    }
    Some(turns)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_model_of_an_upload_is_found_after_a_large_file() {
        let mut form =
            b"--edge\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a\"\r\n\r\n"
                .to_vec();
        form.resize(form.len() + 3 * 1024 * 1024, 0);
        form.extend_from_slice(
            b"\r\n--edge\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n writer\r\n--edge--\r\n",
        );
        let mut headers = HeaderMap::new();
        assert!(uploaded_model(&headers, Bytes::new()).await.is_none());
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("multipart/form-data; boundary=edge"),
        );
        let wanted = uploaded_model(&headers, form.into()).await.unwrap();
        assert_eq!(wanted.model, "writer");
    }
}
