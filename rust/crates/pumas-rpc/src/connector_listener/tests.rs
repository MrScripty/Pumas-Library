//! Each rule of ADR 0017 section 4, against a stub serving path.

use super::routes::READERS;
use super::*;
use crate::handlers::samples;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use futures::future::BoxFuture;
use image::ImageFormat;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef";

/// What the stub saw of one forwarded request.
#[derive(Clone, Debug)]
struct Seen {
    path: String,
    body: Vec<u8>,
    content_type: String,
    has_disconnect: bool,
    origin: Option<String>,
}

#[derive(Default)]
struct Stub {
    served: Mutex<Vec<Value>>,
    seen: Mutex<Vec<Seen>>,
    /// Hold every generation until released or cancelled.
    hold: AtomicBool,
    cancelled: AtomicUsize,
    runs_beside: AtomicBool,
}

struct CountDrop(Arc<Stub>, bool);
impl Drop for CountDrop {
    fn drop(&mut self) {
        if !self.1 {
            self.0.cancelled.fetch_add(1, Ordering::SeqCst);
        }
    }
}

#[derive(Clone)]
struct StubPath(Arc<Stub>);

impl ConnectorServingPath for StubPath {
    fn served_models(&self) -> BoxFuture<'static, Result<Vec<Value>, String>> {
        let served = self.0.served.lock().unwrap().clone();
        Box::pin(async move { Ok(served) })
    }

    fn serve(&self, request: Request<Body>) -> BoxFuture<'static, Response> {
        let stub = self.0.clone();
        Box::pin(async move {
            let (parts, body) = request.into_parts();
            let body = axum::body::to_bytes(body, usize::MAX)
                .await
                .unwrap()
                .to_vec();
            stub.seen.lock().unwrap().push(Seen {
                path: parts.uri.path().to_owned(),
                body: body.clone(),
                content_type: parts.headers[axum::http::header::CONTENT_TYPE]
                    .to_str()
                    .unwrap()
                    .to_owned(),
                has_disconnect: parts
                    .extensions
                    .get::<crate::http_transport::RequestDisconnect>()
                    .is_some(),
                origin: parts
                    .extensions
                    .get::<ConnectorOrigin>()
                    .map(|origin| origin.connector_id.clone()),
            });
            if stub.hold.load(Ordering::SeqCst) {
                let mut guard = CountDrop(stub.clone(), false);
                while stub.hold.load(Ordering::SeqCst) {
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
                guard.1 = true;
            }
            let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            // llama.cpp names the model by its library path.
            let path_model = "/library/llm/secret-model/model-q4.gguf";
            if request["user"] == json!("fail") {
                return (
                    StatusCode::NOT_FOUND,
                    axum::Json(
                        json!({"error": {"message": format!("model is not served: {path_model}")}}),
                    ),
                )
                    .into_response();
            }
            if request["user"] == json!("whole error") {
                let error = json!({"message": format!("cannot read {path_model}")});
                return axum::Json(json!({"error": error})).into_response();
            }
            if request["stream"] == json!("fails") {
                return (
                    [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                    ": /library/llm\n\n\
                     data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n\
                     event: error\ndata: {\"error\":{\"message\":\"cannot read /library/llm/a.gguf\"}}\n\n\
                     error: {\"message\":\"/library/llm/a.gguf\"}\n\n\
                     data: {\"object\":\"error\",\"message\":\"/library/llm\"}\n\n\
                     data: failed at /library/llm\n\ndata: [DONE]\n\ndata: {\"error\":\"/library",
                )
                    .into_response();
            }
            if let Some(said) = request["stream"]
                .as_str()
                .and_then(|stream| stream.strip_prefix("says "))
            {
                return (
                    [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                    format!("data: {said}\n\ndata: [DONE]\n\n"),
                )
                    .into_response();
            }
            if request["stream"] == json!(true) {
                let events = format!(
                    "data: {{\"model\":\"{path_model}\",\"choices\":[{{\"delta\":{{\"content\":\"hi\"}}}}]}}\n\n\
                     data: {{\"model\":\"{path_model}\",\"choices\":[],\"usage\":{{\"prompt_tokens\":7,\"completion_tokens\":3}}}}\n\n\
                     data: [DONE]\n\n"
                );
                return (
                    [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                    events,
                )
                    .into_response();
            }
            axum::Json(json!({
                "model": path_model,
                "choices": [{"message": {"content": "hi"}}],
                "usage": {"prompt_tokens": 5, "completion_tokens": 2},
            }))
            .into_response()
        })
    }

    fn runs_beside(&self, _served_id: &str, _shared_running: usize) -> BoxFuture<'static, bool> {
        let beside = self.0.runs_beside.load(Ordering::SeqCst);
        Box::pin(async move { beside })
    }
}

fn served_entry(id: &str) -> Value {
    json!({
        "id": id,
        "object": "model",
        "created": 0,
        "owned_by": "pumas",
        "engine": {"name": "llama.cpp", "version": "b1"},
        "capabilities": ["chat", "images"],
        "operations": ["decision"],
        "profiles": ["local-gpu"],
        "context_length": 8192,
        "device": "cpu",
    })
}

fn config(endpoints: &[ConnectorEndpoint]) -> ConnectorListenerConfig {
    ConnectorListenerConfig {
        connector_id: "community-tokens:box".into(),
        key: Secret::new(KEY),
        shared_models: vec![
            SharedModel {
                alias: "llama".into(),
                served_id: "llm/secret-model".into(),
            },
            SharedModel {
                alias: "idle".into(),
                served_id: "llm/not-served".into(),
            },
        ],
        unserved_aliases: ["dropped".to_owned()].into(),
        endpoints: endpoints.iter().copied().collect(),
        allow_tools: false,
    }
}

struct Fixture {
    stub: Arc<Stub>,
    owner: OwnerActivity,
    handle: ConnectorListenerHandle,
    client: reqwest::Client,
}

impl Fixture {
    async fn open(endpoints: &[ConnectorEndpoint]) -> Self {
        let stub = Arc::new(Stub::default());
        stub.served.lock().unwrap().extend([
            served_entry("llm/secret-model"),
            served_entry("llm/unshared"),
        ]);
        let owner = OwnerActivity::default();
        let handle = ConnectorListener::open(
            config(endpoints),
            ConnectorListenerDeps {
                serving: Arc::new(StubPath(stub.clone())),
                owner_activity: owner.clone(),
            },
        )
        .await
        .unwrap();
        Self {
            stub,
            owner,
            handle,
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
        }
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.client
            .request(method, format!("{}{path}", self.handle.url()))
            .bearer_auth(KEY)
    }

    async fn chat(&self, body: Value) -> (StatusCode, Value) {
        let response = self
            .request(reqwest::Method::POST, "/v1/chat/completions")
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = StatusCode::from_u16(response.status().as_u16()).unwrap();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    fn count(&self, endpoint: ConnectorEndpoint, outcome: CallOutcome) -> u64 {
        self.handle
            .status()
            .calls
            .iter()
            .find(|count| count.endpoint == endpoint && count.outcome == outcome)
            .map_or(0, |count| count.count)
    }

    fn total_calls(&self) -> u64 {
        self.handle
            .status()
            .calls
            .iter()
            .map(|count| count.count)
            .sum()
    }
}

#[tokio::test]
async fn the_listener_is_loopback_on_a_random_port_and_closes_on_shutdown() {
    let fixture = Fixture::open(&[ConnectorEndpoint::Chat]).await;
    let url = fixture.handle.url();
    assert!(url.starts_with("http://127.0.0.1:"), "{url}");
    assert_ne!(url, "http://127.0.0.1:0");
    fixture.handle.shutdown().await.unwrap();
    assert_eq!(fixture.handle.status().state, ListenerState::Closed);
    assert!(fixture
        .request(reqwest::Method::GET, "/v1/models")
        .send()
        .await
        .is_err());
}

#[tokio::test]
async fn every_request_without_the_key_is_401() {
    let fixture = Fixture::open(&[ConnectorEndpoint::Chat]).await;
    for (method, path) in [
        (reqwest::Method::GET, "/v1/models"),
        (reqwest::Method::GET, "/openapi.json"),
        (reqwest::Method::POST, "/v1/chat/completions"),
        (reqwest::Method::GET, "/rpc"),
    ] {
        let url = format!("{}{path}", fixture.handle.url());
        let none = fixture
            .client
            .request(method.clone(), &url)
            .send()
            .await
            .unwrap();
        assert_eq!(none.status(), 401, "{path}");
        let wrong = fixture
            .client
            .request(method, &url)
            .bearer_auth("0123456789abcdef0123456789abcdef0123456789abcdeX")
            .send()
            .await
            .unwrap();
        assert_eq!(wrong.status(), 401, "{path}");
        let body: Value = wrong.json().await.unwrap();
        assert_eq!(body["error"]["code"], "unauthorized");
    }
    assert_eq!(fixture.total_calls(), 0);
    assert!(fixture.stub.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn every_path_off_the_shared_surface_is_404_with_the_routes_served() {
    let fixture = Fixture::open(&[ConnectorEndpoint::Chat]).await;
    for (method, path) in [
        (reqwest::Method::POST, "/rpc"),
        (reqwest::Method::POST, "/v1/model-operations"),
        (reqwest::Method::GET, "/v1/artifacts"),
        (reqwest::Method::GET, "/v1/artifacts/a1"),
        (reqwest::Method::GET, "/v1/served-models"),
        (reqwest::Method::GET, "/v1/capabilities"),
        (reqwest::Method::GET, "/events/serving-status-updates"),
        (reqwest::Method::GET, "/events/model-library-updates"),
        (reqwest::Method::GET, "/health"),
        (reqwest::Method::POST, "/v1/embeddings"),
        (reqwest::Method::POST, "/v1/videos"),
        // Allowed by no one here: images is not among this listener's endpoints.
        (reqwest::Method::POST, "/v1/images/generations"),
    ] {
        let response = fixture.request(method, path).send().await.unwrap();
        assert_eq!(response.status(), 404, "{path}");
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["error"]["code"], "route_not_found", "{path}");
        assert_eq!(
            body["error"]["routes"],
            json!(["/openapi.json", "/v1/chat/completions", "/v1/models"]),
            "{path}"
        );
    }
    assert_eq!(fixture.total_calls(), 0);
}

#[tokio::test]
async fn openapi_and_options_describe_exactly_the_allowed_routes() {
    let fixture = Fixture::open(&[ConnectorEndpoint::Chat, ConnectorEndpoint::Speech]).await;
    let document: Value = fixture
        .request(reqwest::Method::GET, "/openapi.json")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut paths: Vec<_> = document["paths"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    paths.sort();
    assert_eq!(paths, ["/v1/audio/speech", "/v1/chat/completions"]);
    for path in ["/v1/chat/completions", "/v1/audio/speech"] {
        let response = fixture
            .request(reqwest::Method::OPTIONS, path)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 204, "{path}");
        assert_eq!(response.headers()["allow"], "OPTIONS, POST");
    }
    for path in [
        "/v1/images/generations",
        "/v1/audio/transcriptions",
        "/v1/embeddings",
    ] {
        let response = fixture
            .request(reqwest::Method::OPTIONS, path)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 404, "{path}");
    }
    // A live update changes the surface at once.
    fixture
        .handle
        .update(config(&[ConnectorEndpoint::Images]))
        .unwrap();
    let document: Value = fixture
        .request(reqwest::Method::GET, "/openapi.json")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        document["paths"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        ["/v1/images/generations"]
    );
    assert_eq!(fixture.total_calls(), 0);
}

#[tokio::test]
async fn a_body_that_fails_to_decode_is_400_before_admission_and_not_counted() {
    let fixture =
        Fixture::open(&[ConnectorEndpoint::Chat, ConnectorEndpoint::Transcriptions]).await;
    // Even while the owner is active: detection is never paused.
    let _owner = fixture.owner.enter();
    let response = fixture
        .request(reqwest::Method::POST, "/v1/chat/completions")
        .header("content-type", "application/json")
        .body("{not json")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 400);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"]["code"], "invalid_body");
    let response = fixture
        .request(reqwest::Method::POST, "/v1/audio/transcriptions")
        .header("content-type", "application/json")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 400);
    assert_eq!(fixture.total_calls(), 0);
    assert!(fixture.stub.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_model_list_has_only_shared_models_served_now_with_the_allowed_fields() {
    let fixture = Fixture::open(&[ConnectorEndpoint::Chat]).await;
    let response = fixture
        .request(reqwest::Method::GET, "/v1/models")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let list: Value = response.json().await.unwrap();
    assert_eq!(
        list["data"],
        json!([{
            "id": "llama",
            "object": "model",
            "created": 0,
            "owned_by": "pumas",
            "engine": {"name": "llama.cpp", "version": "b1"},
            // Narrowed to the allowed endpoints: images is not allowed.
            "capabilities": ["chat"],
            "context_length": 8192,
            // The gateway entry's device, unchanged.
            "device": "cpu",
        }])
    );
    let text = list.to_string();
    for hidden in [
        "secret-model",
        "unshared",
        "not-served",
        "profiles",
        "operations",
    ] {
        assert!(!text.contains(hidden), "{hidden} in {text}");
    }
    assert_eq!(fixture.total_calls(), 0);
}

#[tokio::test]
async fn the_server_header_names_pumas() {
    let fixture = Fixture::open(&[ConnectorEndpoint::Chat]).await;
    let response = fixture
        .request(reqwest::Method::GET, "/v1/models")
        .send()
        .await
        .unwrap();
    assert_eq!(response.headers()["server"], crate::http_transport::SERVER);
}

#[tokio::test]
async fn a_shared_call_reaches_the_serving_path_and_names_the_model_by_its_alias() {
    let fixture = Fixture::open(&[ConnectorEndpoint::Chat]).await;
    let (status, answer) = fixture
        .chat(json!({"model": "llama", "messages": [{"role": "user", "content": "hi"}]}))
        .await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["model"], "llama");
    let seen = fixture.stub.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].path, "/v1/chat/completions");
    assert_eq!(seen[0].content_type, "application/json");
    assert!(seen[0].has_disconnect);
    assert_eq!(seen[0].origin.as_deref(), Some("community-tokens:box"));
    let forwarded: Value = serde_json::from_slice(&seen[0].body).unwrap();
    assert_eq!(forwarded["model"], "llm/secret-model");
    let status = fixture.handle.status();
    assert_eq!(
        fixture.count(ConnectorEndpoint::Chat, CallOutcome::Completed),
        1
    );
    assert_eq!((status.tokens_in, status.tokens_out), (5, 2));
    assert_eq!(status.in_flight, 0);
}

#[tokio::test]
async fn streamed_chunks_name_the_model_by_its_alias_and_carry_usage() {
    let fixture = Fixture::open(&[ConnectorEndpoint::Chat]).await;
    let response = fixture
        .request(reqwest::Method::POST, "/v1/chat/completions")
        .json(&json!({"model": "llama", "stream": true, "messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let text = response.text().await.unwrap();
    assert!(!text.contains("/library/"), "{text}");
    assert_eq!(text.matches("\"model\":\"llama\"").count(), 2, "{text}");
    assert!(text.contains("data: [DONE]"));
    let status = fixture.handle.status();
    assert_eq!((status.tokens_in, status.tokens_out), (7, 3));
    assert_eq!(
        fixture.count(ConnectorEndpoint::Chat, CallOutcome::Completed),
        1
    );
}

#[tokio::test]
async fn a_model_not_shared_or_not_served_is_refused_without_naming_anything_local() {
    let fixture = Fixture::open(&[ConnectorEndpoint::Chat]).await;
    for (model, code, status) in [
        ("llm/unshared", "model_not_shared", 404),
        ("llm/secret-model", "model_not_shared", 404),
        (
            "/library/llm/secret-model/model-q4.gguf",
            "model_not_shared",
            404,
        ),
        ("idle", "model_unavailable", 503),
        // Picked, and no profile serves it now.
        ("dropped", "model_unavailable", 503),
    ] {
        let (got, body) = fixture.chat(json!({"model": model, "messages": []})).await;
        assert_eq!(got, status, "{model}");
        assert_eq!(body["error"]["code"], code, "{model}");
        let text = body.to_string();
        for hidden in ["secret-model", "unshared", "not-served", "/library", model] {
            assert!(!text.contains(hidden), "{hidden} in {text}");
        }
    }
    assert_eq!(
        fixture.count(ConnectorEndpoint::Chat, CallOutcome::Refused),
        5
    );
    assert!(fixture.stub.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_picked_model_that_stops_being_served_is_unavailable_until_unpicked() {
    let fixture = Fixture::open(&[ConnectorEndpoint::Chat]).await;
    let call = json!({"model": "llama", "messages": []});
    assert_eq!(fixture.chat(call.clone()).await.0, StatusCode::OK);

    // Its profile stopped serving it: the supervisor moves it to the
    // unserved picks, and until the connector's next rescan withdraws it
    // the network's calls are refused for now, with the reason.
    let mut unserved = config(&[ConnectorEndpoint::Chat]);
    unserved
        .shared_models
        .retain(|model| model.alias != "llama");
    unserved.unserved_aliases.insert("llama".into());
    fixture.handle.update(unserved.clone()).unwrap();
    let (status, body) = fixture.chat(call.clone()).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"]["code"], "model_unavailable");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("not being served now"));
    let list: Value = fixture
        .request(reqwest::Method::GET, "/v1/models")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["data"], json!([]), "{list}");

    // The owner unpicked it: now it is not offered at all.
    unserved.unserved_aliases.remove("llama");
    fixture.handle.update(unserved).unwrap();
    let (status, body) = fixture.chat(call).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "model_not_shared");
    assert_eq!(fixture.stub.seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn tool_fields_are_refused_unless_allowed_and_integrations_always() {
    let fixture = Fixture::open(&[ConnectorEndpoint::Chat]).await;
    for field in ["tools", "tool_choice", "functions", "function_call"] {
        let (status, body) = fixture
            .chat(json!({"model": "llama", "messages": [], field: []}))
            .await;
        assert_eq!(status, 400, "{field}");
        assert_eq!(body["error"]["code"], "tools_not_allowed");
    }
    let mut allowed = config(&[ConnectorEndpoint::Chat]);
    allowed.allow_tools = true;
    fixture.handle.update(allowed).unwrap();
    let (status, _) = fixture
        .chat(json!({"model": "llama", "messages": [], "tools": []}))
        .await;
    assert_eq!(status, 200);
    for field in ["integrations", "mcp_servers"] {
        let (status, body) = fixture
            .chat(json!({"model": "llama", "messages": [], field: []}))
            .await;
        assert_eq!(status, 400, "{field}");
        assert_eq!(body["error"]["code"], "integrations_not_allowed");
    }
    assert_eq!(fixture.stub.seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn what_makes_a_runtime_open_a_file_or_an_address_is_refused_on_every_shared_route() {
    let every = ConnectorEndpoint::ALL;
    let fixture = Fixture::open(&every).await;
    let mut allowed = config(&every);
    allowed.allow_tools = true;
    fixture.handle.update(allowed).unwrap();
    let user = |part: Value| json!({"messages": [{"role": "user", "content": [part]}]});
    let mut bodies = Vec::new();
    for address in [
        "http://127.0.0.1:9/a.png",
        "https://example.org/a.png",
        "HTTP://127.0.0.1/a",
        "file:///etc/hostname",
        "/etc/hostname",
        "ftp://127.0.0.1/a",
        "//127.0.0.1/a",
        "data:image/svg+xml;base64,PHN2Zy8+",
    ] {
        for part in [
            json!({"type": "image_url", "image_url": {"url": address}}),
            json!({"type": "image_url", "image_url": address}),
            json!({"type": "input_image", "image_url": address}),
            json!({"type": "input_audio", "input_audio": {"data": address, "format": "wav"}}),
            json!({"type": "input_audio", "input_audio": {"url": address}}),
            json!({"type": "audio_url", "audio_url": {"url": address}}),
            json!({"type": "video_url", "video_url": {"url": address}}),
            json!({"type": "input_video", "input_video": {"data": address}}),
            json!({"type": "image", "image": address}),
            json!({"type": "file", "file": {"file_data": address}}),
        ] {
            bodies.push(("/v1/chat/completions", user(part)));
        }
        bodies.extend([
            (
                "/v1/chat/completions",
                json!({"messages": [{"role": "tool", "tool_call_id": "1", "content":
                    [{"type": "image_url", "image_url": {"url": address}}]}]}),
            ),
            (
                "/v1/chat/completions",
                json!({"messages": [], "images": [[address]]}),
            ),
            (
                "/v1/chat/completions",
                json!({"messages": [], "options": {"image": address, "images": [address]}}),
            ),
            (
                "/v1/chat/completions",
                json!({"messages": [], "tools": [{"type": "function",
                    "function": {"name": "f", "parameters": {"$ref": address}}}]}),
            ),
            (
                "/v1/chat/completions",
                json!({"messages": [], "functions":
                    [{"name": "f", "parameters": {"$ref": address}}]}),
            ),
            (
                "/v1/images/generations",
                json!({"prompt": "a", "image": address}),
            ),
            (
                "/v1/audio/speech",
                json!({"input": "a", "ref_audio": address}),
            ),
        ]);
    }
    for (path, mut body) in bodies {
        body["model"] = json!("llama");
        let response = fixture
            .request(reqwest::Method::POST, path)
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = response.status();
        let answer: Value = response.json().await.unwrap();
        assert_eq!(status, 400, "{path} {body}: {answer}");
        assert_eq!(
            answer["error"]["code"], "field_not_allowed",
            "{path} {body}"
        );
    }
    assert!(fixture.stub.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn what_community_tokens_callers_send_is_passed_on() {
    let fixture = Fixture::open(&[ConnectorEndpoint::Chat, ConnectorEndpoint::Images]).await;
    let mut allowed = config(&[ConnectorEndpoint::Chat, ConnectorEndpoint::Images]);
    allowed.allow_tools = true;
    fixture.handle.update(allowed).unwrap();
    let picture = data_url(ImageFormat::Png);
    let function = json!({"name": "f", "description": "d", "parameters": {"type": "object"}});
    let calls = json!([{"id": "1", "type": "function",
        "function": {"name": "f", "arguments": "{}"}}]);
    for (path, body) in [
        (
            "/v1/chat/completions",
            // What ct-agent caps and sets, and its page sends.
            json!({"messages": [{"role": "user", "content": "hi"}],
                "max_tokens": 5, "max_completion_tokens": 5,
                "options": {"num_predict": 5}, "n": 1, "stream": false,
                "think": false, "reasoning_effort": "none",
                "chat_template_kwargs": {"enable_thinking": false},
                "temperature": 0.5, "top_p": 0.9, "stop": ["a"], "seed": 3,
                "response_format": {"type": "json_object"}}),
        ),
        (
            "/v1/chat/completions",
            json!({"messages": [
                {"role": "user", "content": [
                    {"type": "text", "text": "see http://127.0.0.1/a"},
                    {"type": "image_url", "image_url": {"url": picture, "detail": "low"}},
                    {"type": "input_image", "image_url": picture}]},
                {"role": "assistant", "content": null, "tool_calls": calls},
                {"role": "tool", "tool_call_id": "1", "content": "https://example.org"}],
                "tools": [{"type": "function", "function": function}], "tool_choice": "auto"}),
        ),
        (
            "/v1/chat/completions",
            json!({"messages": [{"role": "assistant", "content": null,
                    "function_call": {"name": "f", "arguments": "{}"}}],
                "functions": [function], "function_call": {"name": "f"},
                "metadata": {"a": "b"}, "service_tier": "auto", "mirostat": 2, "typical_p": 0.9,
                "thinking": {"type": "disabled"}, "options": {"stop": ["a"], "seed": 1},
                "response_format": {"type": "json_object", "schema": {"type": "object"}},
                "logit_bias": [[5, -1]]}),
        ),
        (
            "/v1/images/generations",
            json!({"prompt": "a", "n": 1, "response_format": "b64_json", "stream": true}),
        ),
    ] {
        let mut body = body;
        body["model"] = json!("llama");
        let response = fixture
            .request(reqwest::Method::POST, path)
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = response.status();
        let answer = response.text().await.unwrap();
        // The model here makes no pictures: only the body's rules are asked.
        assert!(!answer.contains("field_not_allowed"), "{body}: {answer}");
        if path == "/v1/chat/completions" {
            assert_eq!(status, 200, "{body}: {answer}");
            let sent = fixture.stub.seen.lock().unwrap().pop().unwrap();
            let sent: Value = serde_json::from_slice(&sent.body).unwrap();
            for (name, value) in body.as_object().unwrap() {
                if !matches!(name.as_str(), "model" | "messages" | "stream_options") {
                    assert_eq!(&sent[name], value, "{name}");
                }
            }
            // An answer without text still says that it has none.
            for (sent, message) in sent["messages"]
                .as_array()
                .unwrap()
                .iter()
                .zip(body["messages"].as_array().unwrap())
            {
                assert_eq!(
                    sent.get("content").is_some(),
                    message.get("content").is_some()
                );
            }
        }
    }
}

#[tokio::test]
async fn an_engine_s_own_words_about_an_error_in_a_stream_are_not_passed_on() {
    let fixture = Fixture::open(&[ConnectorEndpoint::Chat]).await;
    let response = fixture
        .request(reqwest::Method::POST, "/v1/chat/completions")
        .json(&json!({"model": "llama", "messages": [], "stream": "fails"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let told = response.text().await.unwrap();
    assert!(!told.contains("library"), "{told}");
    assert!(told.contains("\"hi\"") && told.contains("[DONE]"), "{told}");
    assert_eq!(told.matches("call_failed").count(), 4, "{told}");
    let failed = fixture.count(ConnectorEndpoint::Chat, CallOutcome::Failed);
    assert_eq!(failed, 1);
}

#[tokio::test]
async fn a_field_that_is_not_listed_never_reaches_the_engine() {
    let fixture = Fixture::open(&[ConnectorEndpoint::Chat]).await;
    let listed = json!({"model": "llama", "messages": [{"role": "user", "content": "hi"}],
        "max_tokens": 5});
    let mut body = listed.clone();
    for (name, value) in [
        ("session_id", json!("a")),
        ("lora_path", json!("/etc/hostname")),
        ("some", json!({"thing": "http://127.0.0.1:9/a"})),
        ("num_predict", json!(5)),
        ("n_cmpl", json!(4)),
        ("best_of", json!(4)),
        ("store", json!(false)),
        ("a_new_list", json!([1, [2]])),
    ] {
        body[name] = value;
    }
    let (status, answer) = fixture.chat(body).await;
    assert_eq!(status, 200, "{answer}");
    let sent = fixture.stub.seen.lock().unwrap().pop().unwrap();
    let mut sent: Value = serde_json::from_slice(&sent.body).unwrap();
    sent["model"] = json!("llama");
    assert_eq!(sent, listed);
}

#[tokio::test]
async fn a_listed_field_is_checked_and_one_that_holds_nothing_is_left_out() {
    let fixture = Fixture::open(&[ConnectorEndpoint::Chat]).await;
    for (field, value) in [
        ("n", json!(2)),
        ("messages", json!([1])),
        (
            "response_format",
            json!({"type": "json_object", "schema": {"$ref": "other.json"}}),
        ),
        ("options", json!({"stop": {"b": 1}})),
    ] {
        let mut body = json!({"model": "llama", "messages": []});
        body[field] = value;
        let (status, answer) = fixture.chat(body).await;
        assert_eq!(status, 400, "{field}: {answer}");
        assert_eq!(answer["error"]["code"], "field_not_allowed", "{field}");
    }
    let empty = json!({"model": "llama", "messages": [{"role": "user", "content": "a"}],
        "options": {}, "response_format": {}, "something": {}});
    assert_eq!(fixture.chat(empty).await.0, 200);
    let refused = fixture.count(ConnectorEndpoint::Chat, CallOutcome::Refused);
    assert_eq!(refused, 4);
}

fn data_url(format: ImageFormat) -> String {
    let file = samples::encoded(&samples::picture(), format);
    format!("data:image/png;base64,{}", STANDARD.encode(file))
}

/// The engine never reads a caller's file, only one with the same picture or
/// sound that Pumas wrote.
#[tokio::test]
async fn the_engine_gets_the_files_that_pumas_wrote() {
    let fixture = Fixture::open(&[ConnectorEndpoint::Chat]).await;
    let sent_on = async |part: Value| {
        let body = json!({"model": "llama", "messages": [{"role": "user", "content": [part]}]});
        let (status, answer) = fixture.chat(body.clone()).await;
        assert_eq!(status, 200, "{answer}");
        let sent = fixture.stub.seen.lock().unwrap().pop().unwrap();
        let sent: Value = serde_json::from_slice(&sent.body).unwrap();
        let mut own = body;
        let object = own.as_object_mut().unwrap();
        let files = crate::request_rules::files(object);
        crate::handlers::rewrite_files(files, 0, &READERS)
            .await
            .unwrap();
        assert_eq!(sent["messages"], own["messages"]);
        sent["messages"][0]["content"][0].clone()
    };
    use ImageFormat::{Bmp, Gif, Jpeg, Png, WebP};
    for format in [Png, Jpeg, WebP, Gif, Bmp] {
        let url = data_url(format);
        let part = sent_on(json!({"type": "image_url", "image_url": {"url": url}})).await;
        let written = part["image_url"]["url"].as_str().unwrap();
        let data = written.strip_prefix("data:image/png;base64,").unwrap();
        let png = STANDARD.decode(data).unwrap();
        let read = image::load_from_memory_with_format(&png, Png).unwrap();
        for (read, own) in read.into_rgb8().pixels().zip(samples::picture().pixels()) {
            let near = read
                .0
                .iter()
                .zip(own.0)
                .all(|(read, own)| read.abs_diff(own) < 10);
            assert!(near, "{format:?}: {read:?} {own:?}");
        }
    }
    let mut wav = vec![0; 3_200];
    wav.splice(..0, *b"RIFF\xa4\x0c\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\x3e\0\0\0\x7d\0\0\x02\0\x10\0data\x80\x0c\0\0");
    let mut recordings = vec![("a.wav", Some(wav))];
    for (name, codec) in [
        ("a.mp3", "libmp3lame"),
        ("a.ogg", "libopus"),
        ("a.flac", "flac"),
        ("a.m4a", "aac"),
    ] {
        recordings.push((name, samples::recording(name, codec).await));
    }
    for (name, file) in recordings {
        let Some(file) = file else {
            eprintln!("skipping {name}: no ffmpeg on PATH");
            continue;
        };
        let audio = json!({"data": STANDARD.encode(file), "format": &name[2..]});
        let part = sent_on(json!({"type": "input_audio", "input_audio": audio})).await;
        assert_eq!(part["input_audio"]["format"], "wav", "{name}");
        let written = STANDARD.decode(part["input_audio"]["data"].as_str().unwrap());
        assert!(written.unwrap().starts_with(b"RIFF"), "{name}");
    }

    let words = format!("data:image/png;base64,{}", STANDARD.encode("words"));
    let part = json!({"type": "image_url", "image_url": {"url": words}});
    let body = json!({"model": "llama", "messages": [{"role": "user", "content": [part]}]});
    let (status, answer) = fixture.chat(body).await;
    assert_eq!(status, 400, "{answer}");
    let reason = answer["error"]["message"].as_str().unwrap();
    assert!(reason.contains("could not be read"), "{reason}");
    assert!(fixture.stub.seen.lock().unwrap().is_empty());
    let refused = fixture.count(ConnectorEndpoint::Chat, CallOutcome::Refused);
    assert_eq!(refused, 1);
}

#[tokio::test]
async fn photos_arrive_smaller_and_upright_and_a_chat_may_hold_many_pictures() {
    let fixture = Fixture::open(&[ConnectorEndpoint::Chat]).await;
    let pictures_of = async |urls: Vec<String>| -> Vec<image::RgbImage> {
        let message = |url| {
            json!({"role": "user",
                "content": [{"type": "image_url", "image_url": {"url": url}}]})
        };
        let messages: Vec<Value> = urls.into_iter().map(message).collect();
        let body = json!({"model": "llama", "messages": messages});
        let (status, answer) = fixture.chat(body).await;
        assert_eq!(status, 200, "{answer}");
        let sent = fixture.stub.seen.lock().unwrap().pop().unwrap();
        let sent: Value = serde_json::from_slice(&sent.body).unwrap();
        let read = |message: &Value| {
            let url = message["content"][0]["image_url"]["url"].as_str().unwrap();
            let data = url.strip_prefix("data:image/png;base64,").unwrap();
            let file = STANDARD.decode(data).unwrap();
            let read = image::load_from_memory_with_format(&file, ImageFormat::Png);
            read.unwrap().into_rgb8()
        };
        sent["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(read)
            .collect()
    };
    // Of 12 and 48 megapixels.
    for (width, height) in [(4000, 3000), (8000, 6000)] {
        let photo = STANDARD.encode(samples::photo(width, height));
        let read = pictures_of(vec![format!("data:image/jpeg;base64,{photo}")]).await;
        assert_eq!(read[0].dimensions(), (1773, 2364));
        assert!(samples::is_upright(&read[0]));
    }
    let read = pictures_of(vec![data_url(ImageFormat::Png); 6]).await;
    assert_eq!(read, vec![samples::picture(); 6]);
}

#[tokio::test]
async fn a_chat_looks_back_no_further_than_the_context_of_its_model() {
    let fixture = Fixture::open(&[ConnectorEndpoint::Chat]).await;
    let (status, answer) = fixture
        .chat(
            json!({"model": "llama", "messages": [], "repeat_last_n": 2_000_000_000,
            "dry_penalty_last_n": -1, "options": {"repeat_last_n": -1}}),
        )
        .await;
    assert_eq!(status, 200, "{answer}");
    let sent = fixture.stub.seen.lock().unwrap().pop().unwrap();
    let sent: Value = serde_json::from_slice(&sent.body).unwrap();
    assert_eq!(sent["repeat_last_n"], 8192);
    assert_eq!(sent["dry_penalty_last_n"], 8192);
    assert_eq!(sent["options"]["repeat_last_n"], -1);

    let (status, answer) = fixture
        .chat(json!({"model": "llama", "messages": [], "top_logprobs": 5000}))
        .await;
    assert_eq!(status, 400, "{answer}");
    assert_eq!(answer["error"]["code"], "field_not_allowed");
    assert!(fixture.stub.seen.lock().unwrap().is_empty());
}

/// Its own files are not at fault, so the caller is told to come back.
#[tokio::test]
async fn a_call_that_waits_too_long_for_the_files_of_others_is_told_the_box_is_busy() {
    let fixture = Fixture::open(&[ConnectorEndpoint::Chat]).await;
    let part = json!({"type": "image_url", "image_url": {"url": data_url(ImageFormat::Png)}});
    let body = json!({"model": "llama", "messages": [{"role": "user", "content": [part]}]});
    let _all = READERS.all().await;
    let mut in_flight = fixture.handle.watch_in_flight();
    let request = fixture.request(reqwest::Method::POST, "/v1/chat/completions");
    let call = tokio::spawn(request.json(&body).send());
    in_flight.wait_for(|count| *count == 1).await.unwrap();
    // As if the time to wait were over, however far the request had come.
    while !call.is_finished() {
        tokio::time::pause();
        tokio::time::advance(std::time::Duration::from_secs(61)).await;
        tokio::time::resume();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let answer = call.await.unwrap().unwrap();
    assert_eq!(answer.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(answer.headers().contains_key("retry-after"));
    let answer: Value = answer.json().await.unwrap();
    assert_eq!(answer["error"]["code"], "box_busy");
    assert!(fixture.stub.seen.lock().unwrap().is_empty());
    let refused = fixture.count(ConnectorEndpoint::Chat, CallOutcome::Busy);
    assert_eq!(refused, 1);
}

/// While a call waits for its picture to be read, nothing else would end it.
#[tokio::test]
async fn a_call_whose_files_are_being_read_ends_with_its_caller_and_its_connector() {
    let fixture = Fixture::open(&[ConnectorEndpoint::Chat]).await;
    let url = data_url(ImageFormat::Png);
    let part = json!({"type": "image_url", "image_url": {"url": url}});
    let body = json!({"model": "llama", "messages": [{"role": "user", "content": [part]}]});
    let _all = READERS.all().await;
    let call = || {
        let request = fixture.request(reqwest::Method::POST, "/v1/chat/completions");
        tokio::spawn(request.json(&body).send())
    };
    let calls_run = |calls| {
        let mut in_flight = fixture.handle.watch_in_flight();
        async move {
            in_flight
                .wait_for(|count| *count == calls)
                .await
                .map(|_| ())
        }
    };
    let within = std::time::Duration::from_secs(30);

    let left = call();
    calls_run(1).await.unwrap();
    left.abort();
    let ended = tokio::time::timeout(within, calls_run(0)).await;
    ended.expect("the caller has left").unwrap();

    let stopped = call();
    calls_run(1).await.unwrap();
    fixture.handle.close_admission();
    let answer = tokio::time::timeout(within, stopped).await;
    let answer = answer.expect("the connector has stopped").unwrap().unwrap();
    assert_eq!(answer.status(), StatusCode::SERVICE_UNAVAILABLE);
    let cancelled = fixture.count(ConnectorEndpoint::Chat, CallOutcome::Cancelled);
    assert_eq!(cancelled, 2);
    assert!(fixture.stub.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn whatever_is_replaced_in_a_stream_counts_as_a_failed_call() {
    let fixture = Fixture::open(&[ConnectorEndpoint::Chat]).await;
    let mut calls = 0;
    for said in [
        "failed at /library/llm",
        r#"{"object":"error","message":"/library/llm"}"#,
        r#"{"type":"error","message":"/library/llm"}"#,
        r#"{"error":{"message":"/library/llm"}}"#,
        r#"["/library/llm"]"#,
    ] {
        let call = json!({"model": "llama", "messages": [], "stream": format!("says {said}")});
        let request = fixture.request(reqwest::Method::POST, "/v1/chat/completions");
        let answer = request.json(&call).send().await.unwrap();
        let told = answer.text().await.unwrap();
        assert!(told.contains("call_failed"), "{said}: {told}");
        assert!(!told.contains("library"), "{said}: {told}");
        calls += 1;
        let failed = fixture.count(ConnectorEndpoint::Chat, CallOutcome::Failed);
        assert_eq!(failed, calls, "{said}");
    }
    assert_eq!(fixture.total_calls(), calls);
}

#[tokio::test]
async fn an_error_that_is_the_whole_answer_is_replaced_and_counted_as_failed() {
    let fixture = Fixture::open(&[ConnectorEndpoint::Chat]).await;
    let call = json!({"model": "llama", "messages": [], "user": "whole error"});
    let (status, answer) = fixture.chat(call).await;
    assert_eq!(status, 200);
    assert_eq!(answer["error"]["code"], "call_failed", "{answer}");
    assert!(!answer.to_string().contains("library"), "{answer}");
    let failed = fixture.count(ConnectorEndpoint::Chat, CallOutcome::Failed);
    assert_eq!(failed, 1);
    assert_eq!(fixture.total_calls(), 1);
}

#[tokio::test]
async fn an_owner_generation_pauses_sharing_with_box_busy_and_sharing_resumes_after_it() {
    let fixture = Fixture::open(&[ConnectorEndpoint::Chat]).await;
    let owner = fixture.owner.enter();
    assert_eq!(
        fixture.handle.status().state,
        ListenerState::Paused {
            reason: PauseReason::OwnerActive
        }
    );
    let (status, body) = fixture
        .chat(json!({"model": "llama", "messages": []}))
        .await;
    assert_eq!(status, 503);
    assert_eq!(body["error"]["code"], "box_busy");
    // Neutral: nothing says the owner is at the machine.
    assert!(!body.to_string().contains("owner"));
    // Model lists are not generations and are not paused.
    let listing = fixture
        .request(reqwest::Method::GET, "/v1/models")
        .send()
        .await
        .unwrap();
    assert_eq!(listing.status(), 200);
    assert!(fixture.stub.seen.lock().unwrap().is_empty());
    drop(owner);
    assert_eq!(fixture.handle.status().state, ListenerState::Open);
    let (status, _) = fixture
        .chat(json!({"model": "llama", "messages": []}))
        .await;
    assert_eq!(status, 200);
    assert_eq!(fixture.count(ConnectorEndpoint::Chat, CallOutcome::Busy), 1);
    assert_eq!(
        fixture.count(ConnectorEndpoint::Chat, CallOutcome::Completed),
        1
    );
}

#[tokio::test]
async fn a_shared_call_that_cannot_run_beside_the_owner_is_cancelled() {
    let fixture = Fixture::open(&[ConnectorEndpoint::Chat]).await;
    fixture.stub.hold.store(true, Ordering::SeqCst);
    let call = tokio::spawn({
        let request = fixture
            .request(reqwest::Method::POST, "/v1/chat/completions")
            .json(&json!({"model": "llama", "messages": []}));
        async move { request.send().await.unwrap() }
    });
    // Wait (bounded) for the call to reach the serving path.
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while fixture.stub.seen.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(fixture.handle.in_flight(), 1);
    // The profile has no slot beside it.
    let owner = fixture.owner.enter();
    let response = tokio::time::timeout(std::time::Duration::from_secs(10), call)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response.status(), 503);
    assert_eq!(fixture.stub.cancelled.load(Ordering::SeqCst), 1);
    assert_eq!(
        fixture.count(ConnectorEndpoint::Chat, CallOutcome::Cancelled),
        1
    );
    assert_eq!(fixture.handle.in_flight(), 0);
    drop(owner);
}

#[tokio::test]
async fn a_shared_call_that_can_run_beside_the_owner_finishes() {
    let fixture = Fixture::open(&[ConnectorEndpoint::Chat]).await;
    fixture.stub.hold.store(true, Ordering::SeqCst);
    fixture.stub.runs_beside.store(true, Ordering::SeqCst);
    let call = tokio::spawn({
        let request = fixture
            .request(reqwest::Method::POST, "/v1/chat/completions")
            .json(&json!({"model": "llama", "messages": []}));
        async move { request.send().await.unwrap() }
    });
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while fixture.stub.seen.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let owner = fixture.owner.enter();
    // Let the watcher observe the owner before the call is released.
    tokio::task::yield_now().await;
    fixture.stub.hold.store(false, Ordering::SeqCst);
    let response = tokio::time::timeout(std::time::Duration::from_secs(10), call)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(fixture.stub.cancelled.load(Ordering::SeqCst), 0);
    assert_eq!(
        fixture.count(ConnectorEndpoint::Chat, CallOutcome::Completed),
        1
    );
    drop(owner);
}

#[tokio::test]
async fn closed_admission_refuses_new_calls_and_drained_waits_for_calls_in_flight() {
    let fixture = Fixture::open(&[ConnectorEndpoint::Chat]).await;
    fixture.stub.hold.store(true, Ordering::SeqCst);
    let call = tokio::spawn({
        let request = fixture
            .request(reqwest::Method::POST, "/v1/chat/completions")
            .json(&json!({"model": "llama", "messages": []}));
        async move { request.send().await.unwrap() }
    });
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while fixture.stub.seen.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    fixture.handle.close_admission();
    assert_eq!(fixture.handle.status().state, ListenerState::Closed);
    let (status, body) = fixture
        .chat(json!({"model": "llama", "messages": []}))
        .await;
    assert_eq!(status, 503);
    assert_eq!(body["error"]["code"], "box_busy");
    fixture.stub.hold.store(false, Ordering::SeqCst);
    let response = call.await.unwrap();
    assert_eq!(response.status(), 200);
    tokio::time::timeout(std::time::Duration::from_secs(10), fixture.handle.drained())
        .await
        .unwrap();
    fixture.handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_transcription_form_is_forwarded_with_the_served_model() {
    let fixture = Fixture::open(&[ConnectorEndpoint::Transcriptions]).await;
    let body = "--b0\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nllama\r\n\
--b0\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\nContent-Type: audio/wav\r\n\r\nRIFF\r\n--b0--\r\n";
    let response = fixture
        .request(reqwest::Method::POST, "/v1/audio/transcriptions")
        .header("content-type", "multipart/form-data; boundary=b0")
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let seen = fixture.stub.seen.lock().unwrap().clone();
    assert!(seen[0]
        .content_type
        .starts_with("multipart/form-data; boundary="));
    let body = String::from_utf8_lossy(&seen[0].body);
    assert!(body.contains("llm/secret-model"), "{body}");
    assert!(body.contains("filename=\"a.wav\""), "{body}");
    assert!(body.contains("RIFF"), "{body}");
}

#[test]
fn videos_and_empty_endpoint_sets_are_refused_with_a_reason() {
    let refusal = ConnectorEndpoint::parse("videos").unwrap_err();
    assert!(refusal.reason().contains("videos is never shared"));
    assert!(ConnectorEndpoint::parse("embeddings").is_err());
    assert_eq!(
        ConnectorEndpoint::parse("chat").unwrap(),
        ConnectorEndpoint::Chat
    );
    let refusal = config(&[]).validate().unwrap_err();
    assert!(refusal.reason().contains("no endpoint is allowed"));
    let mut short = config(&[ConnectorEndpoint::Chat]);
    short.key = Secret::new("short");
    assert!(short.validate().is_err());
    let mut both = config(&[ConnectorEndpoint::Chat]);
    both.unserved_aliases.insert("llama".into());
    assert!(both
        .validate()
        .unwrap_err()
        .reason()
        .contains("both served and not served"));
}

#[test]
fn the_config_never_formats_its_key() {
    let text = format!("{:?}", config(&[ConnectorEndpoint::Chat]));
    assert!(!text.contains(KEY));
}

#[tokio::test]
async fn the_production_path_serves_the_gateway_handlers_on_the_servers_state() {
    let temp = tempfile::TempDir::new().unwrap();
    let state = Arc::new(crate::handlers::test_support::build_test_app_state(temp.path()).await);
    let deps = ConnectorListenerDeps::from_app_state(&state);
    // The listener yields to the server's own `/v1` owner activity.
    let owner = state.owner_activity.enter();
    assert!(deps.owner_activity.is_active());
    drop(owner);
    let handle = ConnectorListener::open(config(&[ConnectorEndpoint::Chat]), deps)
        .await
        .unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let list: Value = client
        .get(format!("{}/v1/models", handle.url()))
        .bearer_auth(KEY)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    // Nothing is served in an empty library, so nothing is shared.
    assert_eq!(list, json!({"object": "list", "data": []}));
    let response = client
        .post(format!("{}/v1/chat/completions", handle.url()))
        .bearer_auth(KEY)
        .json(&json!({"model": "llama", "messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 503);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"]["code"], "model_unavailable");
    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_pipeline_error_reaches_the_caller_only_as_a_neutral_code() {
    let fixture = Fixture::open(&[ConnectorEndpoint::Chat]).await;
    let (status, body) = fixture
        .chat(json!({"model": "llama", "messages": [], "user": "fail"}))
        .await;
    assert_eq!(status, 404);
    assert_eq!(body["error"]["code"], "call_failed");
    let text = body.to_string();
    assert!(
        !text.contains("/library") && !text.contains("secret-model"),
        "{text}"
    );
    assert_eq!(
        fixture.count(ConnectorEndpoint::Chat, CallOutcome::Failed),
        1
    );
    assert_eq!(fixture.handle.in_flight(), 0);
}

#[tokio::test]
async fn a_second_shared_call_on_a_model_needs_a_free_slot() {
    let fixture = Fixture::open(&[ConnectorEndpoint::Chat]).await;
    fixture.stub.hold.store(true, Ordering::SeqCst);
    let call = tokio::spawn({
        let request = fixture
            .request(reqwest::Method::POST, "/v1/chat/completions")
            .json(&json!({"model": "llama", "messages": []}));
        async move { request.send().await.unwrap() }
    });
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while fixture.stub.seen.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    // Capacity unknown or full: one shared call at a time.
    let (status, body) = fixture
        .chat(json!({"model": "llama", "messages": []}))
        .await;
    assert_eq!(status, 503);
    assert_eq!(body["error"]["code"], "box_busy");
    assert_eq!(fixture.stub.seen.lock().unwrap().len(), 1);
    // A free slot admits it.
    fixture.stub.runs_beside.store(true, Ordering::SeqCst);
    let second = tokio::spawn({
        let request = fixture
            .request(reqwest::Method::POST, "/v1/chat/completions")
            .json(&json!({"model": "llama", "messages": []}));
        async move { request.send().await.unwrap() }
    });
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while fixture.stub.seen.lock().unwrap().len() < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(fixture.handle.in_flight(), 2);
    fixture.stub.hold.store(false, Ordering::SeqCst);
    assert_eq!(call.await.unwrap().status(), 200);
    assert_eq!(second.await.unwrap().status(), 200);
}

#[tokio::test]
async fn shared_calls_arriving_together_take_one_slot_when_capacity_is_unknown() {
    let fixture = Fixture::open(&[ConnectorEndpoint::Chat]).await;
    fixture.stub.hold.store(true, Ordering::SeqCst);
    let send = || {
        let request = fixture
            .request(reqwest::Method::POST, "/v1/chat/completions")
            .json(&json!({"model": "llama", "messages": []}));
        tokio::spawn(async move { request.send().await.unwrap() })
    };
    let (first, second) = (send(), send());
    // Exactly one is refused at once; the other holds the one slot.
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while fixture.count(ConnectorEndpoint::Chat, CallOutcome::Busy) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    fixture.stub.hold.store(false, Ordering::SeqCst);
    let mut statuses = vec![
        first.await.unwrap().status().as_u16(),
        second.await.unwrap().status().as_u16(),
    ];
    statuses.sort();
    assert_eq!(statuses, [200, 503]);
    assert_eq!(fixture.stub.seen.lock().unwrap().len(), 1);
}
