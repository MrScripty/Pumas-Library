//! The network listener through real sockets, on loopback addresses only.

use super::admission::STRANGERS_PER_SOURCE;
use super::routes::{EXPOSED, WITHHELD};
use crate::access::tests::{chat, one, typed, Pumas};
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::response::IntoResponse;
use futures::StreamExt;
use pumas_library::access::{GrantRequest, ModelSelector, Principal};
use pumas_library::secret_store::SecretKind;
use pumas_library::test_logs::CapturedLogs;
use reqwest::{Method, StatusCode};
use serde_json::{json, Value};
use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Semaphore;

const LIMIT: Duration = Duration::from_secs(20);

async fn soon<T>(what: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(LIMIT, what).await.expect("in time")
}

/// Pumas with its network listener on a loopback address.
pub(crate) struct Network {
    pub(crate) pumas: Pumas,
    port: u16,
    pub(crate) key: String,
    pub(crate) key_id: String,
    principal: Principal,
}

/// A port nothing uses now.
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// The name of this computer's loopback interface.
async fn loopback(pumas: &Pumas) -> String {
    let answer = pumas.rpc("get_network_endpoint", json!({})).await;
    answer["status"]["addresses"]
        .as_array()
        .unwrap()
        .iter()
        .find(|address| address["address"] == "127.0.0.1")
        .unwrap_or_else(|| panic!("{answer}"))["interface"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn settings(pumas: &Pumas, port: u16, encryption: &str) -> Value {
    json!({"interface": loopback(pumas).await, "address": "127.0.0.1",
        "port": port, "encryption": encryption, "host_names": ["desk.local"]})
}

impl Network {
    pub(crate) async fn open(pumas: Pumas, encryption: &str) -> Self {
        let port = free_port();
        let settings = settings(&pumas, port, encryption).await;
        let answer = pumas
            .rpc(
                "set_network_endpoint",
                json!({"enabled": true, "settings": settings}),
            )
            .await;
        assert_eq!(answer["success"], true, "{answer}");
        assert_eq!(answer["status"]["listening"], true, "{answer}");
        let (key, principal) = pumas.key().await;
        let Principal::EndpointKey(key_id) = principal.clone() else {
            unreachable!()
        };
        pumas
            .policy
            .set_grant(GrantRequest::new(
                principal.clone(),
                ModelSelector::AllLocal {},
            ))
            .unwrap();
        Self {
            pumas,
            port,
            key,
            key_id,
            principal,
        }
    }

    async fn plain() -> Self {
        Self::open(Pumas::start().await, "none").await
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    pub(crate) fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        reqwest::Client::new().request(method, self.url(path))
    }

    async fn post(&self, path: &str, body: &Value) -> (StatusCode, Value) {
        answer(
            self.request(Method::POST, path)
                .bearer_auth(&self.key)
                .json(body),
        )
        .await
    }

    async fn turn(&self, on: bool) -> Value {
        self.pumas
            .rpc("set_network_endpoint", json!({"enabled": on}))
            .await
    }

    /// Send these bytes as they are, and read until the connection closes.
    async fn raw(&self, head: &str) -> String {
        let mut socket = TcpStream::connect(("127.0.0.1", self.port)).await.unwrap();
        socket.write_all(head.as_bytes()).await.unwrap();
        let mut answer = Vec::new();
        let _ = soon(socket.read_to_end(&mut answer)).await;
        String::from_utf8(answer).unwrap()
    }
}

async fn answer(request: reqwest::RequestBuilder) -> (StatusCode, Value) {
    let answer = soon(request.send()).await.unwrap();
    let status = answer.status();
    (status, answer.json().await.unwrap_or(Value::Null))
}

fn reason(answer: &Value) -> &str {
    answer["error"]["message"]
        .as_str()
        .unwrap_or_else(|| panic!("a refusal without a reason: {answer}"))
}

/// Runs a generation only while the gate lets it, or streams one that never
/// ends.
#[derive(Clone, Default)]
struct Runtime {
    running: Arc<AtomicUsize>,
    most: Arc<AtomicUsize>,
    started: Arc<AtomicUsize>,
    gate: Arc<Gate>,
}

struct Gate(Semaphore);

impl Default for Gate {
    fn default() -> Self {
        Self(Semaphore::new(0))
    }
}

struct Run(Arc<AtomicUsize>);

impl Drop for Run {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Runtime {
    async fn spawn() -> (String, Self) {
        let runtime = Self::default();
        let app = axum::Router::new()
            .fallback(Self::answer)
            .with_state(runtime.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{address}"), runtime)
    }

    async fn answer(
        State(runtime): State<Self>,
        method: axum::http::Method,
        body: Bytes,
    ) -> axum::response::Response {
        if method != axum::http::Method::POST {
            return axum::Json(json!({})).into_response();
        }
        let running = runtime.running.fetch_add(1, Ordering::SeqCst) + 1;
        runtime.most.fetch_max(running, Ordering::SeqCst);
        runtime.started.fetch_add(1, Ordering::SeqCst);
        let run = Run(runtime.running.clone());
        let body: Value = serde_json::from_slice(&body).unwrap();
        if body["stream"] == true {
            let events = futures::stream::unfold(run, |run| async move {
                tokio::time::sleep(Duration::from_millis(20)).await;
                let event = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"a\"}}]}\n\n";
                Some((Ok::<_, std::io::Error>(event), run))
            });
            return (
                [("content-type", "text/event-stream")],
                Body::from_stream(events),
            )
                .into_response();
        }
        runtime.gate.0.acquire().await.unwrap().forget();
        drop(run);
        axum::Json(json!({"choices": [{"index": 0, "finish_reason": "stop",
            "message": {"role": "assistant", "content": "done"}}]}))
        .into_response()
    }

    async fn until(&self, holds: impl Fn(&Self) -> bool) {
        soon(async {
            while !holds(self) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
    }

    fn running(&self) -> usize {
        self.running.load(Ordering::SeqCst)
    }

    fn started(&self) -> usize {
        self.started.load(Ordering::SeqCst)
    }
}

const SLOW: &str = "llm/acme/slow";

async fn with_runtime() -> (Network, Runtime) {
    let (address, runtime) = Runtime::spawn().await;
    let pumas = Pumas::start_with(&[(address, SLOW, "slow")]).await;
    (Network::open(pumas, "none").await, runtime)
}

/// The routes `server.rs` gives its router, constants resolved.
fn main_server_routes() -> Vec<String> {
    // A Windows checkout can have CRLF line ends.
    let source = include_str!("../server.rs").replace("\r\n", "\n");
    let source = source.split("\n#[cfg(test)]\n").next().unwrap();
    let mut routes = Vec::new();
    for rest in source.split(".route(").skip(1) {
        let argument = rest.split(',').next().unwrap().trim();
        routes.push(match argument.strip_prefix('"') {
            Some(literal) => literal.trim_end_matches('"').to_owned(),
            None => match argument.rsplit("::").next().unwrap() {
                "HTTP_DISCOVERY_PATH" => pumas_library::discovery::HTTP_DISCOVERY_PATH,
                "HTTP_OWNER_RETENTION_PATH" => pumas_library::discovery::HTTP_OWNER_RETENTION_PATH,
                "MODEL_CARD_ASSETS_PATH" => {
                    crate::handlers::model_card_assets::MODEL_CARD_ASSETS_PATH
                }
                other => panic!("say here what the route {other} is, then decide on it below"),
            }
            .to_owned(),
        });
    }
    // Other ways to add routes would pass this test by. The two merged routers
    // are in this file.
    assert_eq!(source.matches(".merge(").count(), 2);
    for other in [
        ".nest(",
        ".nest_service(",
        ".route_service(",
        ".fallback_service(",
    ] {
        assert!(
            !source.contains(other),
            "decide on the routes that {other} adds"
        );
    }
    routes
}

#[test]
fn every_route_of_the_main_server_is_exposed_or_withheld_on_purpose() {
    let routes = main_server_routes();
    assert!(routes.len() > 20, "{routes:?}");
    let exposed: Vec<_> = EXPOSED.iter().map(|(path, _)| *path).collect();
    let withheld: Vec<_> = WITHHELD.iter().map(|(path, _)| *path).collect();
    for route in &routes {
        assert!(
            exposed.contains(&route.as_str()) != withheld.contains(&route.as_str()),
            "decide whether the network gets {route}: add it to EXPOSED with the rules of its body, or to WITHHELD with the reason"
        );
    }
    for listed in exposed.iter().chain(&withheld) {
        assert!(
            routes.iter().any(|route| route == listed),
            "{listed} is no route of the main server now"
        );
    }
}

#[tokio::test]
async fn only_exposed_routes_exist_and_each_needs_a_key() {
    let network = Network::plain().await;
    let artifact = format!("/v1/artifacts/{}", "0".repeat(32));
    let exposed = EXPOSED.iter().map(|(path, _)| match *path {
        "/v1/artifacts/{id}" => artifact.as_str(),
        path => path,
    });
    let withheld = WITHHELD.iter().map(|(path, _)| *path).chain([
        "/",
        "/v1",
        "/v1/",
        "//rpc",
        "/v1/../rpc",
        "/RPC",
        "/nothing",
    ]);
    for (path, exists) in exposed
        .map(|path| (path, true))
        .chain(withheld.map(|path| (path, false)))
    {
        for method in ["GET", "POST", "DELETE", "PUT", "OPTIONS", "HEAD", "CONNECT"] {
            let head = |more: &str| {
                format!(
                    "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n{more}Connection: close\r\nContent-Length: 0\r\n\r\n",
                    network.port
                )
            };
            let without = network.raw(&head("")).await;
            // `CONNECT /path` is no request at all.
            let refused = if method == "CONNECT" {
                "HTTP/1.1 4"
            } else {
                "HTTP/1.1 401"
            };
            assert!(without.starts_with(refused), "{method} {path}: {without}");
            let with = network
                .raw(&head(&format!("Authorization: Bearer {}\r\n", network.key)))
                .await;
            // An answer to HEAD does not say whether the artifact or the route
            // is missing.
            if method != "CONNECT" && !(method == "HEAD" && path == artifact) {
                let unknown = with.starts_with("HTTP/1.1 404")
                    && (method == "HEAD" || with.contains("route_not_found"));
                assert_eq!(unknown, !exists, "{method} {path}: {with}");
            }
        }
    }
    // The main server is as it was, and the listener is not it.
    assert_eq!(network.pumas.get(None, "/health").await.0, StatusCode::OK);
}

#[tokio::test]
async fn nothing_but_one_right_key_is_let_in() {
    let network = Network::plain().await;
    let key = &network.key;
    let (_, models) = answer(network.request(Method::GET, "/v1/models").bearer_auth(key)).await;
    assert!(!models["data"].as_array().unwrap().is_empty(), "{models}");
    let other = format!(
        "{}{}",
        &key[..key.len() - 1],
        if key.ends_with('0') { '1' } else { '0' }
    );
    let port = network.port;
    let host = format!("Host: 127.0.0.1:{port}\r\n");
    let request =
        |headers: &str| format!("GET /v1/models HTTP/1.1\r\n{headers}Connection: close\r\n\r\n");
    for (headers, status) in [
        (format!("{host}Authorization: Bearer {key}\r\n"), 200),
        (format!("{host}authorization: bearer {key}\r\n"), 200),
        (host.clone(), 401),
        (format!("{host}Authorization: Bearer sk-placeholder\r\n"), 401),
        (format!("{host}Authorization: Bearer {other}\r\n"), 401),
        (format!("{host}Authorization: {key}\r\n"), 401),
        (format!("{host}Authorization: Basic {key}\r\n"), 401),
        (format!("{host}Authorization: Bearer\r\n"), 401),
        (format!("{host}X-Api-Key: {key}\r\n"), 401),
        // Two could mean one to a proxy and the other to Pumas.
        (
            format!("{host}Authorization: Bearer {key}\r\nAuthorization: Bearer {key}\r\n"),
            401,
        ),
        (
            format!("{host}Authorization: Bearer x\r\nAuthorization: Bearer {key}\r\n"),
            401,
        ),
        // The host and origin are looked at before the key.
        (format!("Authorization: Bearer {key}\r\n"), 403),
        (format!("Host: evil.example\r\nAuthorization: Bearer {key}\r\n"), 403),
        (
            format!("{host}Host: evil.example\r\nAuthorization: Bearer {key}\r\n"),
            403,
        ),
        (
            format!("Host: evil.example\r\nX-Forwarded-Host: 127.0.0.1\r\nAuthorization: Bearer {key}\r\n"),
            403,
        ),
        (
            format!("{host}Origin: http://127.0.0.1:{port}\r\nAuthorization: Bearer {key}\r\n"),
            403,
        ),
        (
            format!("{host}Origin: null\r\nAuthorization: Bearer {key}\r\n"),
            403,
        ),
        (
            format!("Host: Desk.Local:{port}\r\nAuthorization: Bearer {key}\r\n"),
            200,
        ),
        (
            format!("Host: localhost:{port}\r\nAuthorization: Bearer {key}\r\n"),
            200,
        ),
        (
            format!("Host: host.docker.internal:{port}\r\nAuthorization: Bearer {key}\r\n"),
            200,
        ),
    ] {
        let answer = network.raw(&request(&headers)).await;
        let shown = headers.replace(key.as_str(), "<key>");
        assert!(
            answer.starts_with(&format!("HTTP/1.1 {status} ")),
            "{shown}: {answer}"
        );
        assert!(!answer.to_lowercase().contains("access-control"), "{answer}");
        if status != 200 {
            assert!(answer.contains("\"message\":\""), "{answer}");
            assert!(answer.contains("connection: close"), "{answer}");
        }
    }
    // A request line that names another host than its header.
    let absolute = format!(
        "GET http://127.0.0.1:{port}/v1/models HTTP/1.1\r\n{host}Authorization: Bearer {key}\r\nConnection: close\r\n\r\n"
    );
    assert!(network.raw(&absolute).await.starts_with("HTTP/1.1 403"));
    // The first requests of a page: no CORS answer lets it go on.
    let preflight = format!(
        "OPTIONS /v1/models HTTP/1.1\r\n{host}Origin: http://localhost\r\nAccess-Control-Request-Method: GET\r\nConnection: close\r\n\r\n"
    );
    let answer = network.raw(&preflight).await;
    assert!(answer.starts_with("HTTP/1.1 403"), "{answer}");
    assert!(
        !answer.to_lowercase().contains("access-control"),
        "{answer}"
    );
}

#[tokio::test]
async fn the_owners_setting_for_keys_does_not_open_the_network() {
    let network = Network::plain().await;
    let snapshot = network.pumas.policy.snapshot();
    assert!(!snapshot.require_endpoint_key);
    // Without a key the owner's own route answers, and this one does not:
    // also for an artifact, which loopback gives to whoever has its id.
    let artifact = format!("/v1/artifacts/{}", "0".repeat(32));
    for path in ["/v1/models", "/v1/artifacts", artifact.as_str()] {
        assert_ne!(
            network.pumas.get(None, path).await.0,
            StatusCode::UNAUTHORIZED
        );
        let (status, refused) = answer(network.request(Method::GET, path)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
        assert!(reason(&refused).contains("Authorization: Bearer"));
    }
}

#[tokio::test]
async fn a_key_uses_what_it_is_granted_and_the_ledger_names_it() {
    let network = Network::plain().await;
    let ungranted = network.pumas.key().await.0;
    for (path, body) in [
        ("/v1/chat/completions", chat("writer")),
        ("/v1/model-operations", typed("writer")),
        ("/v1/embeddings", json!({"model": "vectors", "input": "a"})),
    ] {
        let (status, body_of) = network.post(path, &body).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body_of}");
        let (status, refused) = answer(
            network
                .request(Method::POST, path)
                .bearer_auth(&ungranted)
                .json(&body),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {refused}");
    }
    let sent = network.pumas.sent_to_runtime();
    assert_eq!(sent.len(), 3);
    assert!(sent.iter().all(|sent| sent["authorization"].is_null()));
    let report = network
        .pumas
        .rpc("get_usage_report", json!({"group_by": ["principal"]}))
        .await;
    let rows = report["report"]["rows"].as_array().unwrap();
    let own = rows
        .iter()
        .find(|row| row["key"]["principal"] == network.principal.to_string())
        .unwrap_or_else(|| panic!("{report}"));
    assert_eq!(own["totals"]["requests"], 3, "{report}");
}

#[tokio::test]
async fn a_runtime_gets_only_what_was_checked() {
    let network = Network::plain().await;
    let mut body = chat("writer");
    body["messages"][0]["content"] = json!([{"type": "image_url",
        "image_url": {"url": "http://127.0.0.1:1/secret.png"}}]);
    let (status, refused) = network.post("/v1/chat/completions", &body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert!(reason(&refused).contains("inside the request"));
    for field in ["kv_transfer_params", "lora", "grammar"] {
        let mut body = chat("writer");
        body[field] = json!({"a": 1});
        let (status, refused) = network.post("/v1/chat/completions", &body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(reason(&refused).contains(field), "{refused}");
    }
    assert!(network.pumas.sent_to_runtime().is_empty());
    // The same name twice: what is checked is what is sent.
    let twice = r#"{"model":"writer","messages":[{"role":"user","content":[{"type":"image_url","image_url":"file:///etc/passwd"}]}],"messages":[{"role":"user","content":"hi"}],"lora":null}"#;
    let (status, body) = answer(
        network
            .request(Method::POST, "/v1/chat/completions")
            .bearer_auth(&network.key)
            .body(twice),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let sent = network.pumas.sent_to_runtime();
    assert_eq!(sent.len(), 1);
    let sent = sent[0].to_string();
    assert!(!sent.contains("passwd") && !sent.contains("lora"), "{sent}");
    // Not JSON, too large by its own word, and never finished.
    let (status, refused) = answer(
        network
            .request(Method::POST, "/v1/completions")
            .bearer_auth(&network.key)
            .body("{\"secret prompt\""),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(!reason(&refused).contains("secret"), "{refused}");
    let large = network
        .raw(&format!(
            "POST /v1/completions HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {}\r\nContent-Length: 99999999999\r\n\r\n",
            network.key
        ))
        .await;
    assert!(large.starts_with("HTTP/1.1 413"), "{large}");
}

#[tokio::test]
async fn a_runtime_gets_files_that_pumas_wrote() {
    use crate::handlers::samples;
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let network = Network::plain().await;
    let file = |format| STANDARD.encode(samples::encoded(&samples::picture(), format));
    let with = |url: String| {
        let mut body = chat("writer");
        body["messages"][0]["content"] = json!([{"type": "image_url", "image_url": {"url": url}}]);
        body
    };
    let jpeg = file(image::ImageFormat::Jpeg);
    let mut sent = with(format!("data:image/jpeg;base64,{jpeg}"));
    let (status, said) = network.post("/v1/chat/completions", &sent).await;
    assert_eq!(status, StatusCode::OK, "{said}");
    let own = crate::request_rules::files(
        crate::request_rules::BodyRules::Chat,
        sent.as_object_mut().unwrap(),
    );
    crate::handlers::rewrite_files(own, 0, &super::routes::READERS)
        .await
        .unwrap();
    let got = network.pumas.sent_to_runtime();
    assert!(
        got[0].to_string().contains(&sent["messages"].to_string()),
        "{got:?}"
    );
    assert!(!got[0].to_string().contains(&jpeg));

    let words = STANDARD.encode("words");
    // A key without access to the model costs no reading.
    let ungranted = network.pumas.key().await.0;
    let mut picture = typed("writer");
    picture["input"] = json!({"kind": "image", "encoding": "png", "data_base64": words});
    let unreadable = with(format!("data:image/png;base64,{words}"));
    for (path, body) in [
        ("/v1/chat/completions", unreadable),
        ("/v1/model-operations", picture),
    ] {
        let request = network.request(Method::POST, path).bearer_auth(&ungranted);
        let (status, refused) = answer(request.json(&body)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {refused}");
        assert!(reason(&refused).contains("not been granted"), "{refused}");
        let (status, refused) = network.post(path, &body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {refused}");
        assert!(reason(&refused).contains("could not be read"), "{refused}");
    }
    // Pumas has no way to write a clip anew.
    let mut clip = typed("writer");
    clip["input"] = json!({"kind": "image_messages", "messages": [{"role": "user", "content":
        [{"kind": "video", "encoding": "mp4", "data_base64": words}]}]});
    let (status, refused) = network.post("/v1/model-operations", &clip).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert!(reason(&refused).contains("mp4"), "{refused}");
    assert!(network.pumas.sent_to_runtime().is_empty());
}

/// As on the main server: the listener writes the body anew, and that would
/// keep only the last of them.
#[tokio::test]
async fn a_typed_request_with_a_field_twice_is_refused() {
    let network = Network::plain().await;
    let body = typed("writer").to_string();
    for (once, twice) in [
        (
            "\"request_id\":",
            "\"request_id\":\"other\",\"request_id\":",
        ),
        (
            "\"capability\":",
            "\"capability\":\"chat_generation\",\"capability\":",
        ),
    ] {
        let request = network
            .request(Method::POST, "/v1/model-operations")
            .bearer_auth(&network.key)
            .header("content-type", "application/json")
            .body(body.replacen(once, twice, 1));
        let (status, refused) = answer(request).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
        assert!(reason(&refused).contains("duplicate field"), "{refused}");
    }
    assert!(network.pumas.sent_to_runtime().is_empty());
}

/// Its own files are not at fault, so the caller is told to come back.
#[tokio::test]
async fn a_request_that_waits_too_long_for_the_files_of_others_is_told_to_retry() {
    use crate::handlers::samples;
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let network = Network::plain().await;
    let png = samples::encoded(&samples::picture(), image::ImageFormat::Png);
    let url = format!("data:image/png;base64,{}", STANDARD.encode(png));
    let mut body = chat("writer");
    body["messages"][0]["content"] = json!([{"type": "image_url", "image_url": {"url": url}}]);
    let _all = super::routes::READERS.all().await;
    let request = network
        .request(Method::POST, "/v1/chat/completions")
        .bearer_auth(&network.key)
        .json(&body);
    let waiting = tokio::spawn(request.send());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!waiting.is_finished());
    // As if the time to wait were over, however far the request had come.
    while !waiting.is_finished() {
        tokio::time::pause();
        tokio::time::advance(std::time::Duration::from_secs(61)).await;
        tokio::time::resume();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let answer = waiting.await.unwrap().unwrap();
    assert_eq!(answer.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(answer.headers().contains_key("retry-after"));
    let answer = answer.text().await.unwrap();
    assert!(answer.contains("files are being read"), "{answer}");
}

/// While a request waits for its picture to be read, nothing else would end it.
#[tokio::test]
async fn a_request_whose_files_are_being_read_ends_when_pumas_quits() {
    use crate::handlers::samples;
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let network = Network::plain().await;
    let png = samples::encoded(&samples::picture(), image::ImageFormat::Png);
    let url = format!("data:image/png;base64,{}", STANDARD.encode(png));
    let mut body = chat("writer");
    body["messages"][0]["content"] = json!([{"type": "image_url", "image_url": {"url": url}}]);
    let _all = super::routes::READERS.all().await;
    let request = network
        .request(Method::POST, "/v1/chat/completions")
        .bearer_auth(&network.key)
        .json(&body);
    let waiting = tokio::spawn(request.send());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!waiting.is_finished());
    // One that does not end by itself is left to run for five seconds.
    let began = std::time::Instant::now();
    network.pumas.shut_down().await;
    let took = began.elapsed();
    assert!(took < Duration::from_secs(4), "{took:?}");
    if let Ok(answer) = soon(waiting).await.unwrap() {
        assert_eq!(answer.status(), StatusCode::SERVICE_UNAVAILABLE);
    }
}

#[tokio::test]
async fn an_upload_waits_for_its_models_turn_and_reaches_the_route() {
    let network = Network::plain().await;
    // Larger than the framework's own bound for uploads, with the model last.
    // Silence, 48 kHz, two channels of 16 bits: a WAV file needs no FFmpeg.
    const SAMPLES: u32 = 3 * 1024 * 1024;
    let mut form =
        b"--edge\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\n\r\n"
            .to_vec();
    form.extend_from_slice(b"RIFF");
    form.extend_from_slice(&(36 + SAMPLES).to_le_bytes());
    form.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
    form.extend_from_slice(&48_000u32.to_le_bytes());
    form.extend_from_slice(&192_000u32.to_le_bytes());
    form.extend_from_slice(b"\x04\0\x10\0data");
    form.extend_from_slice(&SAMPLES.to_le_bytes());
    form.resize(form.len() + SAMPLES as usize, 0);
    form.extend_from_slice(b"\r\n--edge\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nwriter\r\n--edge--\r\n");
    let (status, refused) = answer(
        network
            .request(Method::POST, "/v1/audio/transcriptions")
            .bearer_auth(&network.key)
            .header("content-type", "multipart/form-data; boundary=edge")
            .body(form),
    )
    .await;
    // The writer transcribes nothing: the route itself says so.
    assert!(!status.is_success(), "{status} {refused}");
    assert!(
        reason(&refused).contains("audio_transcription"),
        "{refused}"
    );
}

/// Start an endless answer and read its first piece.
async fn stream(network: &Network, key: &str) -> futures::stream::BoxStream<'static, bool> {
    let mut body = chat("slow");
    body["stream"] = json!(true);
    let answer = soon(
        network
            .request(Method::POST, "/v1/chat/completions")
            .bearer_auth(key)
            .json(&body)
            .send(),
    )
    .await
    .unwrap();
    assert_eq!(answer.status(), StatusCode::OK);
    let mut pieces = answer.bytes_stream().map(|piece| piece.is_ok()).boxed();
    assert_eq!(soon(pieces.next()).await, Some(true));
    pieces
}

/// Whether the answer goes on for longer than what is on its way already.
async fn goes_on(pieces: &mut futures::stream::BoxStream<'static, bool>) -> bool {
    let until = tokio::time::Instant::now() + Duration::from_millis(300);
    while tokio::time::Instant::now() < until {
        if soon(pieces.next()).await != Some(true) {
            return false;
        }
    }
    true
}

/// Wait until the answer breaks off, and say how long it took.
async fn broken_off(mut pieces: futures::stream::BoxStream<'static, bool>) -> Duration {
    let start = std::time::Instant::now();
    soon(async { while pieces.next().await == Some(true) {} }).await;
    start.elapsed()
}

#[tokio::test]
async fn revoking_or_replacing_a_key_ends_its_open_answers_at_once() {
    let (network, runtime) = with_runtime().await;
    let pumas = &network.pumas;
    for replace in [true, false] {
        let (key, principal) = pumas.key().await;
        let Principal::EndpointKey(id) = &principal else {
            unreachable!()
        };
        pumas
            .policy
            .set_grant(GrantRequest::new(principal.clone(), one(SLOW)))
            .unwrap();
        let answer = stream(&network, &key).await;
        let method = if replace {
            "rotate_endpoint_key"
        } else {
            "revoke_endpoint_key"
        };
        let changed = pumas.rpc(method, json!({"key_id": id})).await;
        assert_eq!(changed["success"], true, "{changed}");
        let took = broken_off(answer).await;
        assert!(took < Duration::from_secs(2), "{took:?}");
        // The runtime is told too.
        runtime.until(|runtime| runtime.running() == 0).await;
        let (status, _) =
            super::tests::answer(network.request(Method::GET, "/v1/models").bearer_auth(&key))
                .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    // Another key's answer goes on.
    let mut other = stream(&network, &network.key).await;
    let (_, principal) = pumas.key().await;
    let Principal::EndpointKey(id) = principal else {
        unreachable!()
    };
    pumas.policy.revoke_endpoint_key(&id).await.unwrap();
    for _ in 0..5 {
        assert_eq!(soon(other.next()).await, Some(true));
    }
    pumas
        .policy
        .revoke_endpoint_key(&network.key_id)
        .await
        .unwrap();
    broken_off(other).await;
}

#[tokio::test]
async fn turning_it_off_ends_open_answers_and_closes_the_port() {
    let (network, runtime) = with_runtime().await;
    let answer = stream(&network, &network.key).await;
    let idle = TcpStream::connect(("127.0.0.1", network.port))
        .await
        .unwrap();
    let off = network.turn(false).await;
    assert_eq!(off["success"], true, "{off}");
    assert_eq!(off["status"]["listening"], false);
    // What was chosen is kept for the next time.
    assert_eq!(off["status"]["settings"]["port"], network.port);
    assert!(broken_off(answer).await < Duration::from_secs(2));
    runtime.until(|runtime| runtime.running() == 0).await;
    let mut idle = idle;
    assert_eq!(soon(idle.read(&mut [0; 1])).await.unwrap_or(0), 0);
    assert!(TcpStream::connect(("127.0.0.1", network.port))
        .await
        .is_err());
    // The main server is untouched, and the same port opens again.
    assert_eq!(
        network.pumas.get(None, "/v1/models").await.0,
        StatusCode::OK
    );
    assert_eq!(network.turn(true).await["status"]["listening"], true);
    let (status, _) = super::tests::answer(
        network
            .request(Method::GET, "/v1/models")
            .bearer_auth(&network.key),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // Closing Pumas ends it too.
    let answer = stream(&network, &network.key).await;
    let (port, pumas) = (network.port, network.pumas);
    let closing = tokio::spawn(async move { pumas.shut_down().await });
    assert!(broken_off(answer).await < Duration::from_secs(2));
    closing.await.unwrap();
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
}

#[tokio::test]
async fn the_network_waits_for_its_turn_and_the_owner_does_not() {
    let (network, runtime) = with_runtime().await;
    // The runtime does not say how much it takes: one of the network at once.
    let remote: Vec<_> = (0..3)
        .map(|_| {
            let request = network
                .request(Method::POST, "/v1/chat/completions")
                .bearer_auth(&network.key)
                .json(&chat("slow"));
            tokio::spawn(async move { answer(request).await })
        })
        .collect();
    runtime.until(|runtime| runtime.started() == 1).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(runtime.started(), 1);
    // Another model is not held up by it.
    let (status, _) = network.post("/v1/chat/completions", &chat("writer")).await;
    assert_eq!(status, StatusCode::OK);
    let owner = {
        let url = network.pumas.url("/v1/chat/completions");
        tokio::spawn(answer(reqwest::Client::new().post(url).json(&chat("slow"))))
    };
    runtime.until(|runtime| runtime.started() == 2).await;
    // A caller that leaves while it waits gives up its place in line.
    remote[2].abort();
    remote[1].abort();
    let still: Vec<_> = remote
        .into_iter()
        .filter(|task| !task.is_finished())
        .collect();
    runtime.gate.0.add_permits(8);
    assert_eq!(soon(owner).await.unwrap().0, StatusCode::OK);
    for task in still {
        if let Ok((status, body)) = soon(task).await {
            assert_eq!(status, StatusCode::OK, "{body}");
        }
    }
    assert!(runtime.most.load(Ordering::SeqCst) <= 2);
}

#[tokio::test]
async fn silent_connections_of_one_source_do_not_lock_out_another() {
    let network = Network::plain().await;
    let mut silent = Vec::new();
    for _ in 0..STRANGERS_PER_SOURCE {
        let mut socket = TcpStream::connect(("127.0.0.1", network.port))
            .await
            .unwrap();
        // Begun and never finished.
        socket
            .write_all(b"GET /v1/models HTTP/1.1\r\n")
            .await
            .unwrap();
        silent.push(socket);
    }
    // One more of the same source is closed without an answer.
    let refused = soon(async {
        loop {
            let mut socket = TcpStream::connect(("127.0.0.1", network.port))
                .await
                .unwrap();
            let mut byte = [0; 1];
            let closed = socket.read(&mut byte);
            if let Ok(read) = tokio::time::timeout(Duration::from_millis(200), closed).await {
                break read.unwrap_or(0);
            }
        }
    })
    .await;
    assert_eq!(refused, 0);
    // Only Linux answers for the rest of 127.0.0.0/8.
    if cfg!(target_os = "linux") {
        let other: IpAddr = "127.0.0.2".parse().unwrap();
        let client = reqwest::Client::builder()
            .local_address(other)
            .build()
            .unwrap();
        let (status, _) = answer(
            client
                .get(network.url("/v1/models"))
                .bearer_auth(&network.key),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    drop(silent);
}

#[tokio::test]
async fn wrong_keys_are_answered_later_each_time_and_a_right_one_is_not() {
    let network = Network::plain().await;
    let wrong = format!("pumas_{}_{}", "0".repeat(16), "0".repeat(64));
    let mut waits = Vec::new();
    for _ in 0..4 {
        let start = std::time::Instant::now();
        let (status, _) = answer(
            network
                .request(Method::GET, "/v1/models")
                .bearer_auth(&wrong),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        waits.push(start.elapsed());
    }
    assert!(waits[0] >= Duration::from_millis(250), "{waits:?}");
    assert!(waits[3] >= Duration::from_millis(2000), "{waits:?}");
    let start = std::time::Instant::now();
    let (status, _) = answer(
        network
            .request(Method::GET, "/v1/models")
            .bearer_auth(&network.key),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(start.elapsed() < Duration::from_millis(1500));
}

#[tokio::test]
async fn with_tls_only_a_client_that_trusts_the_certificate_connects() {
    let network = Network::open(Pumas::start().await, "tls").await;
    let status = network.pumas.rpc("get_network_endpoint", json!({})).await["status"].clone();
    let certificate = &status["certificate"];
    assert_eq!(certificate["source"], "pumas", "{status}");
    assert_eq!(certificate["problem"], Value::Null, "{status}");
    assert_eq!(
        status["base_url"],
        format!("https://127.0.0.1:{}/v1", network.port)
    );
    let pem = certificate["pem"].as_str().unwrap().to_owned();
    assert!(!status.to_string().contains("PRIVATE"));
    let trusting = |pem: &str| {
        reqwest::Client::builder()
            .add_root_certificate(reqwest::Certificate::from_pem(pem.as_bytes()).unwrap())
            .resolve("desk.local", ([127, 0, 0, 1], network.port).into())
            .resolve("evil.example", ([127, 0, 0, 1], network.port).into())
            .build()
            .unwrap()
    };
    let client = trusting(&pem);
    let get = |client: &reqwest::Client, host: &str| {
        client
            .get(format!("https://{host}:{}/v1/models", network.port))
            .bearer_auth(&network.key)
            .send()
    };
    for host in ["127.0.0.1", "desk.local"] {
        assert_eq!(soon(get(&client, host)).await.unwrap().status(), 200);
    }
    assert!(soon(get(&client, "evil.example")).await.is_err());
    assert!(soon(get(&reqwest::Client::new(), "127.0.0.1"))
        .await
        .is_err());
    // Plain HTTP on the same port gets nothing.
    let plain = network
        .raw(&format!(
            "GET /v1/models HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {}\r\n\r\n",
            network.key
        ))
        .await;
    assert!(!plain.contains("HTTP/1.1"), "{plain}");

    // A new certificate: clients of the old one refuse it.
    let new = network
        .pumas
        .rpc("create_network_certificate", json!({}))
        .await;
    assert_eq!(new["success"], true, "{new}");
    let new = &new["status"]["certificate"];
    assert_ne!(new["fingerprint_sha256"], certificate["fingerprint_sha256"]);
    assert!(soon(get(&trusting(&pem), "127.0.0.1")).await.is_err());
    let client = trusting(new["pem"].as_str().unwrap());
    assert_eq!(soon(get(&client, "127.0.0.1")).await.unwrap().status(), 200);

    // One of the owner's own, then the port stays and the names are its.
    let mut params = rcgen::CertificateParams::new(vec!["desk.local".to_owned()]).unwrap();
    params.is_ca = rcgen::IsCa::ExplicitNoCa;
    let key = rcgen::KeyPair::generate().unwrap();
    let own = params.self_signed(&key).unwrap().pem();
    let used = network
        .pumas
        .rpc(
            "use_network_certificate",
            json!({"certificate_pem": own, "private_key_pem": key.serialize_pem()}),
        )
        .await;
    assert_eq!(used["success"], true, "{used}");
    assert_eq!(used["status"]["certificate"]["source"], "supplied");
    assert_eq!(
        used["status"]["base_url"],
        format!("https://desk.local:{}/v1", network.port),
        "the certificate is not for the address"
    );
    assert!(!used.to_string().contains("PRIVATE"));
    let client = trusting(&own);
    assert_eq!(
        soon(get(&client, "desk.local")).await.unwrap().status(),
        200
    );

    // Only the certificate is on disk.
    let saved = std::fs::read_to_string(
        network
            .pumas
            .root
            .path()
            .join("launcher-data/metadata")
            .join(super::settings::SETTINGS_FILE),
    )
    .unwrap();
    assert!(saved.contains("CERTIFICATE"));
    assert!(!saved.contains("PRIVATE"));
}

#[tokio::test]
async fn without_a_keychain_encrypted_access_is_refused_and_nothing_is_saved() {
    let pumas = Pumas::start().await;
    let port = free_port();
    let settings = settings(&pumas, port, "tls").await;
    pumas.memory.set_available(false);
    let refused = pumas
        .rpc(
            "set_network_endpoint",
            json!({"enabled": true, "settings": settings}),
        )
        .await;
    assert_eq!(refused["success"], false);
    assert!(refused["reason"].as_str().unwrap().contains("keychain"));
    assert_eq!(refused["status"]["enabled"], false);
    assert_eq!(refused["status"]["settings"], Value::Null);
    assert!(refused["status"]["encryption_unavailable"].is_string());
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
}

#[tokio::test]
async fn a_change_that_cannot_be_made_changes_nothing() {
    let (network, _runtime) = with_runtime().await;
    let mut open = stream(&network, &network.key).await;
    let taken = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let settings = settings(&network.pumas, network.port, "none").await;
    let with = |field: &str, value: Value| {
        let mut settings = settings.clone();
        settings[field] = value;
        settings
    };
    for (settings, why) in [
        (
            with("port", json!(taken.local_addr().unwrap().port())),
            "already in use",
        ),
        (with("port", json!(0)), "1 to 65535"),
        (with("address", json!("0.0.0.0")), "every network"),
        (with("address", json!("::")), "every network"),
        (with("address", json!("192.0.2.1")), "not an address"),
        (with("address", json!("here")), "not an IP address"),
        (
            with("interface", json!("nothing0")),
            "not an address of nothing0",
        ),
        (with("host_names", json!(["*"])), "not a host name"),
    ] {
        let refused = network
            .pumas
            .rpc(
                "set_network_endpoint",
                json!({"enabled": true, "settings": settings}),
            )
            .await;
        assert_eq!(refused["success"], false, "{refused}");
        let reason = refused["reason"].as_str().unwrap();
        assert!(reason.contains(why), "{reason}");
        // It still listens where it did.
        assert_eq!(refused["status"]["listening"], true, "{refused}");
        assert_eq!(refused["status"]["settings"]["port"], network.port);
        let (status, _) = answer(
            network
                .request(Method::GET, "/v1/models")
                .bearer_auth(&network.key),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{reason}");
    }
    // Plain HTTP on an address others can reach is refused before anything
    // listens there.
    let status = network.pumas.rpc("get_network_endpoint", json!({})).await["status"].clone();
    for address in status["addresses"].as_array().unwrap() {
        if address["plain_http_refusal"].is_null() {
            continue;
        }
        let refused = network
            .pumas
            .rpc(
                "set_network_endpoint",
                json!({"enabled": true, "settings": {
                    "interface": address["interface"], "address": address["address"],
                    "port": free_port(), "encryption": "none"}}),
            )
            .await;
        assert_eq!(refused["success"], false, "{refused}");
        assert!(refused["reason"].as_str().unwrap().contains("plain HTTP"));
    }
    // Nor does saving what is saved already, and no answer was cut off.
    let same = network
        .pumas
        .rpc(
            "set_network_endpoint",
            json!({"enabled": true, "settings": settings}),
        )
        .await;
    assert_eq!(same["success"], true, "{same}");
    assert!(goes_on(&mut open).await);
    // Another port takes over; then other names at that port.
    for (field, value) in [
        ("port", json!(free_port())),
        ("host_names", json!(["desk.lan"])),
    ] {
        let mut settings = same["status"]["settings"].clone();
        settings["port"] = network.pumas.rpc("get_network_endpoint", json!({})).await["status"]
            ["settings"]["port"]
            .clone();
        settings[field] = value.clone();
        let changed = network
            .pumas
            .rpc(
                "set_network_endpoint",
                json!({"enabled": true, "settings": settings}),
            )
            .await;
        assert_eq!(changed["success"], true, "{changed}");
        assert_eq!(changed["status"]["listening"], true, "{changed}");
        assert_eq!(changed["status"]["settings"][field], value);
    }
    broken_off(open).await;
    assert!(TcpStream::connect(("127.0.0.1", network.port))
        .await
        .is_err());
}

#[tokio::test]
async fn turning_it_off_closes_it_even_if_that_cannot_be_saved() {
    let network = Network::plain().await;
    // Settings that cannot be read change nothing, "off" included.
    let mut settings = settings(&network.pumas, network.port, "none").await;
    settings["address"] = json!("here");
    let refused = network
        .pumas
        .rpc(
            "set_network_endpoint",
            json!({"enabled": false, "settings": settings}),
        )
        .await;
    assert_eq!(refused["success"], false, "{refused}");
    assert_eq!(refused["status"]["listening"], true);
    assert!(TcpStream::connect(("127.0.0.1", network.port))
        .await
        .is_ok());
    let file = network
        .pumas
        .root
        .path()
        .join("launcher-data/metadata/network_endpoint.json");
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir_all(file.join("in the way")).unwrap();
    let off = network.turn(false).await;
    assert_eq!(off["success"], false, "{off}");
    assert!(off["reason"].as_str().unwrap().contains("next start"));
    assert_eq!(off["status"]["listening"], false);
    assert!(TcpStream::connect(("127.0.0.1", network.port))
        .await
        .is_err());
}

#[test]
fn flags_that_would_be_ignored_are_refused() {
    use clap::Parser;
    let parse =
        |flags: &[&str]| crate::Args::try_parse_from([&["pumas-rpc"], flags].concat()).is_ok();
    let files = [
        "--network-certificate",
        "a.pem",
        "--network-certificate-key",
        "a.key",
    ];
    let place = ["--network-address", "127.0.0.1", "--network-port", "9400"];
    assert!(parse(&[]));
    assert!(parse(&place));
    assert!(parse(&[&place[..], &files].concat()));
    assert!(!parse(&files));
    assert!(!parse(&place[..2]));
    assert!(!parse(&place[2..]));
    assert!(!parse(&[&place[..], &files[..2]].concat()));
    assert!(!parse(&["--network-host-name", "desk.local"]));
    assert!(!parse(&["--network-encryption", "none"]));
}

#[tokio::test]
async fn it_is_off_until_it_is_turned_on() {
    let pumas = Pumas::start().await;
    let answer = pumas.rpc("get_network_endpoint", json!({})).await;
    let status = &answer["status"];
    assert_eq!(status["enabled"], false);
    assert_eq!(status["listening"], false);
    assert_eq!(status["settings"], Value::Null);
    assert_eq!(status["certificate"], Value::Null);
    let refused = pumas
        .rpc("set_network_endpoint", json!({"enabled": true}))
        .await;
    assert_eq!(refused["success"], false);
    assert!(refused["reason"]
        .as_str()
        .unwrap()
        .contains("choose an address"));
    for address in status["addresses"].as_array().unwrap() {
        let ip: IpAddr = address["address"].as_str().unwrap().parse().unwrap();
        assert!(!ip.is_unspecified());
        assert!(!address["who_can_connect"].as_str().unwrap().is_empty());
        assert!(!ip.is_loopback() || address["plain_http_refusal"].is_null());
    }
}

#[tokio::test]
async fn logs_hold_no_keys_prompts_or_answers() {
    let logs = CapturedLogs::default();
    // The server's own tasks run on this test's one thread.
    let _logging = tracing::subscriber::set_default(logs.subscriber(tracing::Level::TRACE));
    let network = Network::open(Pumas::start().await, "tls").await;
    let pem = network.pumas.rpc("get_network_endpoint", json!({})).await["status"]["certificate"]
        ["pem"]
        .as_str()
        .unwrap()
        .to_owned();
    let client = reqwest::Client::builder()
        .add_root_certificate(reqwest::Certificate::from_pem(pem.as_bytes()).unwrap())
        .build()
        .unwrap();
    let url = format!("https://127.0.0.1:{}/v1/chat/completions", network.port);
    let mut body = chat("writer");
    body["messages"][0]["content"] = json!("the secret prompt");
    let wrong = format!("{}_{}", &network.key[..22], "ab".repeat(32));
    for key in [&network.key, &wrong] {
        let _ = soon(client.post(&url).bearer_auth(key).json(&body).send()).await;
    }
    body["the secret field"] = json!("the secret value");
    let _ = soon(
        client
            .post(&url)
            .bearer_auth(&network.key)
            .json(&body)
            .send(),
    )
    .await;
    let text = logs.text();
    assert!(text.contains("wrong endpoint key"), "{text}");
    let own_key = |line: &&str| !line.contains("reqwest") && !line.contains("hyper_util::client");
    for line in text.lines().filter(own_key) {
        for secret in [
            &network.key[23..],
            &wrong[23..],
            "secret prompt",
            "secret field",
            "secret value",
            "PRIVATE KEY",
        ] {
            assert!(!line.contains(secret), "{line}");
        }
    }
    let saved = network
        .pumas
        .memory
        .get(SecretKind::EndpointKey, &network.key_id)
        .unwrap();
    assert!(!text.contains(&saved[23..]));
}
