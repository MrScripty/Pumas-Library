//! The scheduler at the routes, through the whole HTTP server. The runtime is
//! a llama.cpp router "someone else runs": it loads and answers as a real one
//! does, when the test lets it.

use super::*;
use crate::access::tests::{chat, one, typed, Pumas};
use crate::access::unkeyed_tests::catalogue;
use crate::network_listener::tests::Network;
use pumas_library::access::{GrantRequest, ModelSelector};
use pumas_library::models::{
    RuntimeDeviceMode, RuntimeEndpointUrl, RuntimeLifecycleState, RuntimeManagementMode,
    RuntimeProfileConfig, RuntimeProfileId, RuntimeProviderId, RuntimeProviderMode,
};
use pumas_library::PumasApi;
use pumas_scheduler::Decision;
use reqwest::{Method, StatusCode};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::time::Duration;
use tokio::sync::watch;

const ALPHA: &str = "llm/acme/alpha";
const BETA: &str = "llm/acme/beta";
const LIMIT: Duration = Duration::from_secs(20);

async fn soon<T>(what: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(LIMIT, what).await.expect("in time")
}

/// What the runtime does, and was asked to.
struct Runtime {
    /// Loads end only while this is true.
    lets_load: watch::Sender<bool>,
    /// Why the next loads fail.
    fails: Mutex<Option<String>>,
    /// It stops answering when it is asked for a load, until this is false.
    hangs_up: watch::Sender<bool>,
    away: watch::Sender<bool>,
    loaded: Mutex<BTreeSet<String>>,
    /// Its server, to end it.
    server: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// It is busy loading these.
    loading: Mutex<BTreeSet<String>>,
    /// It does not end a load that goes on.
    keeps_loading: watch::Sender<bool>,
    /// Every load it was asked for, in order.
    loads: Mutex<Vec<String>>,
    unloads: Mutex<Vec<String>>,
}

impl Runtime {
    async fn start() -> (Arc<Self>, String) {
        let runtime = Arc::new(Self {
            lets_load: watch::Sender::new(true),
            fails: Mutex::default(),
            hangs_up: watch::Sender::new(false),
            away: watch::Sender::new(false),
            loaded: Mutex::default(),
            server: Mutex::default(),
            loading: Mutex::default(),
            keeps_loading: watch::Sender::new(false),
            loads: Mutex::default(),
            unloads: Mutex::default(),
        });
        let app = axum::Router::new()
            .route(
                "/v1/models",
                axum::routing::get(async |State(runtime): State<Arc<Self>>| {
                    if *runtime.away.borrow() {
                        return StatusCode::BAD_GATEWAY.into_response();
                    }
                    let (loaded, loading) = (lock(&runtime.loaded), lock(&runtime.loading));
                    let row = |id: &str| {
                        let value = match loaded.contains(id) {
                            true => "loaded",
                            false if loading.contains(id) => "loading",
                            false => "unloaded",
                        };
                        json!({"id": id, "status": {"value": value}})
                    };
                    axum::Json(json!({"data": [row(ALPHA), row(BETA)]})).into_response()
                }),
            )
            .route(
                "/models/load",
                axum::routing::post(
                    async |State(runtime): State<Arc<Self>>, body: axum::Json<Value>| {
                        let model = body["model"].as_str().unwrap().to_owned();
                        lock(&runtime.loads).push(model.clone());
                        if lock(&runtime.loaded).contains(&model)
                            || !lock(&runtime.loading).insert(model.clone())
                        {
                            let reason = "model is already running";
                            return (StatusCode::BAD_REQUEST, reason).into_response();
                        }
                        let mut gate = runtime.lets_load.subscribe();
                        gate.wait_for(|open| *open).await.unwrap();
                        let goes_on = lock(&runtime.loading).remove(&model);
                        if *runtime.hangs_up.borrow() {
                            runtime.away.send_replace(true);
                            return StatusCode::BAD_GATEWAY.into_response();
                        }
                        if let Some(reason) = lock(&runtime.fails).clone() {
                            return (StatusCode::INTERNAL_SERVER_ERROR, reason).into_response();
                        }
                        if goes_on {
                            lock(&runtime.loaded).insert(model);
                        }
                        axum::Json(json!({"success": true})).into_response()
                    },
                ),
            )
            .route(
                "/models/unload",
                axum::routing::post(
                    async |State(runtime): State<Arc<Self>>, body: axum::Json<Value>| {
                        let model = body["model"].as_str().unwrap();
                        lock(&runtime.unloads).push(model.to_owned());
                        if *runtime.keeps_loading.borrow() {
                            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                        }
                        lock(&runtime.loaded).remove(model);
                        lock(&runtime.loading).remove(model);
                        axum::Json(json!({"success": true})).into_response()
                    },
                ),
            )
            .route(
                "/v1/chat/completions",
                axum::routing::post(|| async {
                    axum::Json(json!({
                        "id": "chatcmpl-1", "object": "chat.completion", "created": 1,
                        "choices": [{"index": 0, "finish_reason": "stop",
                            "message": {"role": "assistant", "content": "hello"}}],
                    }))
                }),
            )
            .with_state(runtime.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        *lock(&runtime.server) = Some(server);
        (runtime, format!("http://{address}"))
    }

    fn loads(&self) -> Vec<String> {
        lock(&self.loads).clone()
    }

    /// Until it was asked for a load.
    async fn until_asked(&self) {
        soon(async {
            while self.loads().is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
    }

    fn holds_loads(&self, holds: bool) {
        self.lets_load.send_replace(!holds);
    }
}

use axum::extract::State;
use axum::response::IntoResponse;

/// Two library models that are not loaded, and the profile that can run them.
async fn library_of(api: &PumasApi, endpoint: &str) {
    let library = api.model_library();
    for id in [ALPHA, BETA] {
        let directory = library.library_root().join(id);
        std::fs::create_dir_all(&directory).unwrap();
        // A GGUF v3 header with no tensors and no keys.
        let mut gguf = b"GGUF".to_vec();
        gguf.extend(3u32.to_le_bytes());
        gguf.extend([0u8; 16]);
        std::fs::write(directory.join("model.gguf"), gguf).unwrap();
        catalogue(library, id, "text-generation");
    }
    add_router(api, "router", endpoint).await;
}

/// A runtime profile whose router someone else runs.
async fn add_router(api: &PumasApi, id: &str, endpoint: &str) {
    let mut profile = RuntimeProfileConfig::managed(
        RuntimeProfileId::parse(id).unwrap(),
        RuntimeProviderId::LlamaCpp,
        RuntimeProviderMode::LlamaCppRouter,
        id,
    );
    profile.management_mode = RuntimeManagementMode::External;
    // Which GPU the computer has must not matter here.
    profile.device.mode = RuntimeDeviceMode::Cpu;
    profile.endpoint_url = Some(RuntimeEndpointUrl::parse(endpoint).unwrap());
    api.upsert_runtime_profile(profile).await.unwrap();
}

struct Setup {
    pumas: Pumas,
    runtime: Arc<Runtime>,
}

/// An answer: its status, its headers and its body.
struct Got(StatusCode, reqwest::header::HeaderMap, Value);

impl Got {
    fn code(&self) -> &str {
        self.2["error"]["code"].as_str().unwrap_or_default()
    }

    fn reason(&self) -> &str {
        self.2["error"]["message"].as_str().unwrap_or_default()
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.1.get(name).map(|value| value.to_str().unwrap())
    }
}

impl Setup {
    /// With scheduling still off.
    async fn off() -> Self {
        Self::prepared(async |_| ()).await
    }

    /// The same, after `prepare` changed something before the start.
    async fn prepared(prepare: impl AsyncFnOnce(&PumasApi)) -> Self {
        let (runtime, endpoint) = Runtime::start().await;
        let pumas = Pumas::start_prepared(&[], &[ALPHA, BETA], async |api| {
            library_of(api, &endpoint).await;
            prepare(api).await;
        })
        .await;
        Self { pumas, runtime }
    }

    async fn on() -> Self {
        let setup = Self::off().await;
        setup.set(json!({"enabled": true})).await;
        setup
    }

    async fn set(&self, change: Value) -> Value {
        let answer = self.pumas.rpc("set_request_scheduler", change).await;
        assert_eq!(answer["success"], true, "{answer}");
        answer["scheduler"].clone()
    }

    async fn settings(&self, change: impl FnOnce(&mut Value)) {
        let mut settings = self.state().await["settings"].clone();
        change(&mut settings);
        self.set(json!({"settings": settings})).await;
    }

    async fn state(&self) -> Value {
        self.pumas.rpc("get_request_scheduler", json!({})).await["scheduler"].clone()
    }

    fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        reqwest::Client::new().request(method, self.pumas.url(path))
    }

    fn chat(&self, model: &str) -> reqwest::RequestBuilder {
        self.request(Method::POST, "/v1/chat/completions")
            .json(&chat(model))
    }

    /// A key that was granted these models.
    async fn key(&self, models: &[&str], may_load: bool) -> String {
        let (key, principal) = self.pumas.key().await;
        for model in models {
            let grant = GrantRequest::new(principal.clone(), one(model));
            self.pumas.policy.set_grant(grant).unwrap();
        }
        if may_load {
            let Principal::EndpointKey(id) = principal else {
                unreachable!()
            };
            let params = json!({"key_id": id, "may_load": true});
            let answer = self.pumas.rpc("set_key_may_load", params).await;
            assert_eq!(answer["scheduler"]["keys_that_load"], json!([id]));
        }
        key
    }

    /// Until the queue is so.
    async fn until(&self, what: impl Fn(&Value) -> bool) -> Value {
        soon(async {
            loop {
                let queue = self.state().await["queue"].clone();
                if what(&queue) {
                    return queue;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
    }

    async fn until_waiting(&self, requests: usize) -> Value {
        self.until(|queue| queue["waiting"].as_array().unwrap().len() == requests)
            .await
    }

    async fn unload(&self, model: &str) {
        let answer = self.stop(model, "router").await;
        assert_eq!(answer["unloaded"], true, "{answer}");
    }

    async fn stop(&self, model: &str, profile: &str) -> Value {
        let request = json!({"model_id": model, "provider": "llama_cpp", "profile_id": profile});
        let request = json!({"request": request});
        soon(self.pumas.rpc("unserve_model", request)).await
    }

    /// The owner starts the model by hand.
    async fn start(&self, model: &str, profile: &str) -> Value {
        let config = json!({"provider": "llama_cpp", "profile_id": profile, "device_mode": "cpu",
            "keep_loaded": true});
        let request = json!({"request": {"model_id": model, "config": config}});
        soon(self.pumas.rpc("serve_model", request)).await
    }
}

fn ok(got: Got) {
    assert_eq!(got.0, StatusCode::OK, "{}", got.2);
}

async fn send(request: reqwest::RequestBuilder) -> Got {
    let response = soon(request.send()).await.unwrap();
    let (status, headers) = (response.status(), response.headers().clone());
    let body = response.text().await.unwrap();
    Got(
        status,
        headers,
        serde_json::from_str(&body).unwrap_or(Value::String(body)),
    )
}

#[tokio::test]
async fn nothing_changes_while_it_is_off() {
    let setup = Setup::off().await;
    let before = send(setup.request(Method::GET, "/v1/models")).await.2;
    // Also with wishes that could not be used.
    for value in ["30", "soon"] {
        let got = send(setup.chat(ALPHA).header(MAX_WAIT_HEADER, value)).await;
        assert_eq!(got.0, StatusCode::NOT_FOUND, "{}", got.2);
        assert_eq!(got.reason(), format!("model is not served: {ALPHA}"));
        for header in [
            WAITED_HEADER,
            LOADED_HEADER,
            "retry-after",
            "x-should-retry",
        ] {
            assert_eq!(got.header(header), None);
        }
    }
    let key = setup.key(&[ALPHA], true).await;
    let granted = send(setup.chat(ALPHA).bearer_auth(&key)).await;
    let absent = send(setup.chat("absent").bearer_auth(&key)).await;
    assert_eq!((granted.0, &granted.2), (StatusCode::FORBIDDEN, &absent.2));
    assert!(setup.runtime.loads().is_empty());

    // A start by hand is remembered, and shown to nobody but the owner.
    let config = json!({"provider": "llama_cpp", "profile_id": "router", "device_mode": "cpu",
        "keep_loaded": true});
    let request = json!({"request": {"model_id": ALPHA, "config": config}});
    let started = setup.pumas.rpc("serve_model", request).await;
    assert_eq!(started["loaded"], true, "{started}");
    setup.unload(ALPHA).await;
    assert_eq!(setup.state().await["model_runs"][0]["model_id"], ALPHA);
    assert_eq!(send(setup.chat(ALPHA)).await.0, StatusCode::NOT_FOUND);
    let after = send(setup.request(Method::GET, "/v1/models")).await.2;
    assert_eq!(after, before);
    let status = send(setup.request(Method::GET, "/scheduler/status")).await;
    let nothing = json!({"enabled": false, "waiting": [], "loading": null, "running": []});
    assert_eq!(status.2, nothing);
    setup.pumas.shut_down().await;
}

#[tokio::test]
async fn a_request_loads_its_model_once_for_everyone_who_asks() {
    let setup = Setup::on().await;
    setup.runtime.holds_loads(true);
    let asked = [setup.chat(ALPHA), setup.chat(ALPHA), {
        let operation = typed(ALPHA);
        setup
            .request(Method::POST, "/v1/model-operations")
            .json(&operation)
    }]
    .map(|request| tokio::spawn(send(request)));
    let queue = setup.until_waiting(3).await;
    let first = &queue["waiting"][0];
    assert_eq!(first["model_id"], ALPHA);
    assert_eq!(first["profile_id"], "router");
    assert_eq!(first["caller"], "owner");
    let queue = setup.until(|queue| !queue["loading"].is_null()).await;
    assert_eq!(queue["loading"]["model_id"], ALPHA);
    assert_eq!(queue["waiting"][0]["reason"], "its model is being loaded");
    setup.runtime.holds_loads(false);
    for asked in asked {
        let got = asked.await.unwrap();
        assert_eq!(got.0, StatusCode::OK, "{}", got.2);
        assert_eq!(got.header(LOADED_HEADER), Some("true"));
        assert!(got.header(WAITED_HEADER).unwrap().parse::<u64>().is_ok());
    }
    assert_eq!(setup.runtime.loads(), [ALPHA]);

    // It is loaded now, so nobody waits.
    let got = send(setup.chat(ALPHA)).await;
    assert_eq!((got.0, got.header(WAITED_HEADER)), (StatusCode::OK, None));
    assert_eq!(setup.runtime.loads(), [ALPHA]);
    let queue = setup
        .until(|queue| queue["running"].as_array().unwrap().is_empty())
        .await;
    assert_eq!(queue["waiting"], json!([]));
    assert_eq!(setup.state().await["model_runs"][0]["model_id"], ALPHA);
    setup.pumas.shut_down().await;
}

#[tokio::test]
async fn a_model_that_ran_is_listed_and_found_by_the_name_it_had() {
    let setup = Setup::on().await;
    let entry = async |key: Option<&str>, name: &str| {
        let list = setup.pumas.get(key, "/v1/models").await.1;
        let mut data = list["data"].as_array().unwrap().clone();
        data.retain(|entry| entry["id"] == name);
        data.pop()
    };
    assert_eq!(entry(None, ALPHA).await, None, "it never ran");
    let request = json!({"model_id": ALPHA, "config": {"provider": "llama_cpp",
        "profile_id": "router", "device_mode": "auto", "keep_loaded": true,
        "model_alias": "quick"}});
    let served = setup
        .pumas
        .rpc("serve_model", json!({"request": request}))
        .await;
    assert_eq!(served["loaded"], true, "{served}");
    let loaded = entry(None, "quick").await.unwrap();
    assert_eq!(loaded.get("loaded"), None);

    setup.unload(ALPHA).await;
    let unloaded = entry(None, "quick").await.unwrap();
    assert_eq!(unloaded["loaded"], false, "{unloaded}");
    assert_eq!(unloaded["profiles"], json!(["router"]));
    // A connector shares only what is served.
    let may = setup.key(&[ALPHA], true).await;
    let may_not = setup.key(&[ALPHA], false).await;
    assert!(entry(Some(&may), "quick").await.is_some());
    assert_eq!(entry(Some(&may_not), "quick").await, None);

    for name in ["quick", ALPHA] {
        let got = send(setup.chat(name)).await;
        assert_eq!(got.0, StatusCode::OK, "{}", got.2);
        setup.unload(ALPHA).await;
    }
    // Its files are gone: it is listed with the reason, and not loaded.
    let library = setup.pumas.root.path().join("shared-resources/models");
    std::fs::remove_file(library.join(ALPHA).join("model.gguf")).unwrap();
    let loads = setup.runtime.loads().len();
    let got = send(setup.chat("quick")).await;
    assert_eq!(got.0, StatusCode::SERVICE_UNAVAILABLE, "{}", got.2);
    assert_eq!(got.code(), "capability_unavailable");
    assert!(got.reason().starts_with("quick cannot be loaded: "));
    assert_eq!(got.header("x-should-retry"), Some("false"));
    assert_eq!(setup.runtime.loads().len(), loads);
    let list = setup.pumas.get(None, "/v1/models").await.1;
    assert_eq!(list["unavailable"][0]["id"], "quick", "{list}");
    assert_eq!(entry(None, "quick").await, None);

    let forget = json!({"model_id": ALPHA, "profile_id": "router"});
    let answer = setup.pumas.rpc("forget_model_run", forget.clone()).await;
    assert_eq!(answer["scheduler"]["model_runs"], json!([]));
    let again = setup.pumas.rpc("forget_model_run", forget).await;
    assert_eq!(again["success"], false);
    assert_eq!(
        send(setup.chat("quick")).await.0,
        StatusCode::NOT_FOUND,
        "nothing goes by that name now"
    );
    setup.pumas.shut_down().await;
}

#[tokio::test]
async fn a_load_that_outlasts_the_wait_goes_on_and_serves_the_next_request() {
    let setup = Setup::on().await;
    setup.runtime.holds_loads(true);
    // A client that keeps asking causes no second load.
    for _ in 0..3 {
        let got = send(setup.chat(ALPHA).header(MAX_WAIT_HEADER, "1")).await;
        assert_eq!(got.0, StatusCode::SERVICE_UNAVAILABLE, "{}", got.2);
        assert_eq!(got.code(), "wait_expired", "{}", got.2);
        assert!(got.reason().contains("goes on"), "{}", got.reason());
        assert!(got.header("retry-after").is_some());
        assert_eq!(got.header("x-should-retry"), None);
        assert_eq!(setup.runtime.loads(), [ALPHA]);
    }
    let queue = setup.state().await["queue"].clone();
    assert_eq!(queue["waiting"], json!([]));
    assert_eq!(queue["loading"]["model_id"], ALPHA);
    assert!(queue["loading"]["elapsed_ms"].as_u64().unwrap() >= 2000);

    setup.runtime.holds_loads(false);
    setup.until(|queue| queue["loading"].is_null()).await;
    let got = send(setup.chat(ALPHA)).await;
    assert_eq!((got.0, got.header(WAITED_HEADER)), (StatusCode::OK, None));
    assert_eq!(setup.runtime.loads(), [ALPHA]);
    setup.pumas.shut_down().await;
}

#[tokio::test]
async fn a_failed_load_is_told_to_everyone_and_only_a_new_request_tries_again() {
    let setup = Setup::on().await;
    ok(send(setup.chat(BETA)).await);
    setup.runtime.holds_loads(true);
    // It seemed to fit, and another program took the memory.
    let reason = "failed to allocate CUDA0 buffer: out of memory";
    *lock(&setup.runtime.fails) = Some(reason.to_owned());
    let asked = [setup.chat(ALPHA), setup.chat(ALPHA)].map(|request| tokio::spawn(send(request)));
    setup.until_waiting(2).await;
    setup.runtime.holds_loads(false);
    for asked in asked {
        let got = asked.await.unwrap();
        assert_eq!(got.0, StatusCode::BAD_GATEWAY, "{}", got.2);
        assert_eq!(got.code(), "load_failed");
        assert!(got.reason().contains("out of memory"), "{}", got.reason());
        assert_eq!(got.header("x-should-retry"), Some("false"));
        assert_eq!(got.header("retry-after"), None);
    }
    assert_eq!(setup.runtime.loads(), [BETA, ALPHA], "tried once");
    assert!(lock(&setup.runtime.loaded).contains(BETA), "stays loaded");

    *lock(&setup.runtime.fails) = None;
    ok(send(setup.chat(ALPHA)).await);
    assert_eq!(setup.runtime.loads(), [BETA, ALPHA, ALPHA]);
    setup.pumas.shut_down().await;
}

#[tokio::test]
async fn a_load_whose_outcome_is_unknown_is_not_repeated_until_it_is_settled() {
    let setup = Setup::on().await;
    setup.runtime.hangs_up.send_replace(true);
    for _ in 0..2 {
        let got = send(setup.chat(ALPHA)).await;
        assert_eq!(got.0, StatusCode::BAD_GATEWAY, "{}", got.2);
        assert_eq!(got.code(), "load_outcome_unknown", "{}", got.2);
        assert_eq!(got.header("x-should-retry"), Some("false"));
    }
    assert_eq!(setup.runtime.loads(), [ALPHA]);
    // The owner starts it by hand.
    setup.runtime.hangs_up.send_replace(false);
    setup.runtime.away.send_replace(false);
    let served = setup.start(ALPHA, "router").await;
    assert_eq!(served["loaded"], true, "{served}");
    ok(send(setup.chat(ALPHA)).await);
    setup.unload(ALPHA).await;
    ok(send(setup.chat(ALPHA)).await);
    assert_eq!(setup.runtime.loads(), [ALPHA; 3]);
    setup.pumas.shut_down().await;
}

/// The same for a start by hand, which nothing else settles while scheduling is
/// off.
#[tokio::test]
async fn a_start_by_hand_with_an_unknown_outcome_can_be_repeated_by_hand() {
    let setup = Setup::off().await;
    setup.runtime.hangs_up.send_replace(true);
    let first = setup.start(ALPHA, "router").await;
    assert_eq!(first["load_error"]["code"], "unknown", "{first}");
    // Not while nobody can tell.
    let second = setup.start(ALPHA, "router").await;
    assert_eq!(second["loaded"], false, "{second}");
    assert_eq!(setup.runtime.loads(), [ALPHA]);
    setup.runtime.hangs_up.send_replace(false);
    setup.runtime.away.send_replace(false);
    let third = setup.start(ALPHA, "router").await;
    assert_eq!(third["loaded"], true, "{third}");
    setup.pumas.shut_down().await;
}

/// Its last good start was on another profile, but it is in memory here.
#[tokio::test]
async fn a_model_is_not_loaded_a_second_time_beside_a_load_that_was_unknown() {
    let (other, endpoint) = Runtime::start().await;
    let setup = Setup::prepared(async |api| add_router(api, "other", &endpoint).await).await;
    assert_eq!(setup.start(ALPHA, "other").await["loaded"], true);
    assert_eq!(setup.stop(ALPHA, "other").await["unloaded"], true);
    setup.runtime.hangs_up.send_replace(true);
    let first = setup.start(ALPHA, "router").await;
    assert_eq!(first["load_error"]["code"], "unknown", "{first}");
    setup.set(json!({"enabled": true})).await;

    // By now it tells that it still loads the model.
    lock(&setup.runtime.loading).insert(ALPHA.into());
    setup.runtime.hangs_up.send_replace(false);
    setup.runtime.away.send_replace(false);
    // Also when the first request that hears it does not have it loaded.
    let limited = setup.chat(ALPHA).header(MAX_WAIT_HEADER, "0");
    assert_eq!(send(limited).await.code(), "wait_expired");
    let waits = tokio::spawn(send(setup.chat(ALPHA)));
    setup.until(|queue| queue["loading"].is_object()).await;
    lock(&setup.runtime.loaded).insert(ALPHA.into());
    ok(soon(waits).await.unwrap());
    assert_eq!(other.loads(), [ALPHA], "once, by hand");
    setup.pumas.shut_down().await;
}

/// The router ends a load while somebody waits to go on with it.
#[tokio::test]
async fn a_load_that_ended_meanwhile_is_not_begun_again_for_those_who_waited_for_it() {
    let setup = Setup::on().await;
    setup.runtime.hangs_up.send_replace(true);
    let first = send(setup.chat(ALPHA)).await;
    assert_eq!(first.code(), "load_outcome_unknown", "{}", first.2);
    setup.runtime.hangs_up.send_replace(false);
    setup.runtime.away.send_replace(false);
    lock(&setup.runtime.loading).insert(ALPHA.into());
    setup.runtime.holds_loads(true);
    let before = tokio::spawn(send(setup.chat(BETA)));
    setup.until(|queue| queue["loading"].is_object()).await;
    let waits = tokio::spawn(send(setup.chat(ALPHA)));
    setup.until_waiting(2).await;
    lock(&setup.runtime.loading).remove(ALPHA);
    setup.runtime.holds_loads(false);
    ok(soon(before).await.unwrap());
    let got = soon(waits).await.unwrap();
    assert_eq!(got.code(), "load_failed", "{}", got.2);
    assert_eq!(setup.runtime.loads(), [ALPHA, BETA]);
    ok(send(setup.chat(ALPHA)).await);
    setup.pumas.shut_down().await;
}

/// A load ends with the router it ran in, so the model can be started on another.
#[tokio::test]
async fn a_router_that_is_gone_keeps_no_model_from_running_elsewhere() {
    let (other, endpoint) = Runtime::start().await;
    let setup = Setup::prepared(async |api| add_router(api, "other", &endpoint).await).await;
    setup.runtime.hangs_up.send_replace(true);
    let first = setup.start(ALPHA, "router").await;
    assert_eq!(first["load_error"]["code"], "unknown", "{first}");
    // While it may still load the model, it is not loaded beside it.
    let beside = setup.start(ALPHA, "other").await;
    assert_eq!(beside["loaded"], false, "{beside}");
    let server = lock(&setup.runtime.server).take().unwrap();
    server.abort();
    let _ = server.await;
    let elsewhere = setup.start(ALPHA, "other").await;
    assert_eq!(elsewhere["loaded"], true, "{elsewhere}");
    assert_eq!(other.loads(), [ALPHA]);
    setup.pumas.shut_down().await;
}

/// The last way out, when a router never answers again.
#[tokio::test]
async fn removing_a_profile_forgets_what_ran_there() {
    let setup = Setup::off().await;
    setup.runtime.hangs_up.send_replace(true);
    setup.start(ALPHA, "router").await;
    let rows = async || {
        let status = setup.pumas.rpc("get_serving_status", json!({})).await;
        let rows = status["snapshot"]["served_models"].as_array().unwrap();
        rows.iter().filter(|row| row["model_id"] == ALPHA).count()
    };
    assert_eq!(rows().await, 1);
    let removed = json!({"profile_id": "router"});
    let removed = setup.pumas.rpc("delete_runtime_profile", removed).await;
    assert_eq!(removed["success"], true, "{removed}");
    assert_eq!(rows().await, 0);
    setup.pumas.shut_down().await;
}

/// Someone starts the model on another runtime profile while a request for it
/// waits, and under another name.
#[tokio::test]
async fn a_model_that_is_started_elsewhere_meanwhile_serves_the_request() {
    let (second, endpoint) = Runtime::start().await;
    let setup = Setup::prepared(async |api| add_router(api, "second", &endpoint).await).await;
    setup.set(json!({"enabled": true})).await;
    let start = |profile: &str, alias: &str| {
        let config = json!({"provider": "llama_cpp", "profile_id": profile,
            "device_mode": "cpu", "keep_loaded": true, "model_alias": alias});
        let request = json!({"request": {"model_id": ALPHA, "config": config}});
        setup.pumas.rpc("serve_model", request)
    };
    assert_eq!(start("router", "quick").await["loaded"], true);
    setup.unload(ALPHA).await;
    setup.runtime.holds_loads(true);
    let other = tokio::spawn(send(setup.chat(BETA)));
    setup.until(|queue| !queue["loading"].is_null()).await;
    let waits = tokio::spawn(send(setup.chat("quick")));
    setup.until_waiting(2).await;
    assert_eq!(start("second", "slow").await["loaded"], true);
    ok(soon(waits).await.unwrap());
    setup.runtime.holds_loads(false);
    ok(other.await.unwrap());
    assert_eq!(setup.runtime.loads(), [ALPHA, BETA]);
    assert_eq!(second.loads(), [ALPHA]);
    setup.pumas.shut_down().await;
}

/// The router says "loading" for ever. It shows since when, and the owner can
/// end it: the model's row, and those who wait for it.
#[tokio::test]
async fn the_owner_can_stop_a_load_that_does_not_end() {
    let setup = Setup::on().await;
    setup.runtime.holds_loads(true);
    let waits = tokio::spawn(send(setup.chat(ALPHA)));
    setup.runtime.until_asked().await;
    let status = setup.pumas.rpc("get_serving_status", json!({})).await;
    let load = &status["snapshot"]["loads"][0];
    assert_eq!(load["model_id"], ALPHA, "{status}");
    assert_eq!(load["can_be_stopped"], true);
    assert!(load["started_at"].is_string());
    let answer = setup.stop(ALPHA, "router").await;
    assert_eq!(answer["unloaded"], true, "{answer}");
    assert_eq!(*lock(&setup.runtime.unloads), [ALPHA]);
    let got = soon(waits).await.unwrap();
    assert_eq!(got.code(), "load_failed", "{}", got.2);
    assert!(got.reason().contains("the load was stopped"), "{}", got.2);
    // The router was told, so nothing is uncertain and it can load again.
    setup.runtime.holds_loads(false);
    ok(send(setup.chat(ALPHA)).await);
    setup.pumas.shut_down().await;
}

/// The router does not end the load, so nobody claims that it did, and the model
/// is not loaded again beside it.
#[tokio::test]
async fn a_stop_that_the_router_does_not_confirm_leaves_the_outcome_unknown() {
    let setup = Setup::on().await;
    setup.runtime.holds_loads(true);
    setup.runtime.keeps_loading.send_replace(true);
    let waits = tokio::spawn(send(setup.chat(ALPHA)));
    setup.runtime.until_asked().await;
    let answer = setup.stop(ALPHA, "router").await;
    assert_eq!(answer["unloaded"], false, "{answer}");
    let error = answer["error"].as_str().unwrap_or_default();
    assert!(error.contains("did not confirm"), "{answer}");
    let got = soon(waits).await.unwrap();
    assert_eq!(got.code(), "load_outcome_unknown", "{}", got.2);
    // The next request hears that the load goes on, and waits for it.
    let waits = tokio::spawn(send(setup.chat(ALPHA)));
    setup.until(|queue| queue["loading"].is_object()).await;
    lock(&setup.runtime.loaded).insert(ALPHA.into());
    ok(soon(waits).await.unwrap());
    setup.pumas.shut_down().await;
}

/// Neither a request that waits nor a start by hand holds up quitting.
#[tokio::test]
async fn quitting_does_not_wait_for_a_load() {
    let setup = Setup::on().await;
    setup.runtime.holds_loads(true);
    let waits = tokio::spawn(send(setup.chat(ALPHA)));
    setup.runtime.until_asked().await;
    soon(setup.pumas.shut_down()).await;
    drop(waits);

    let setup = Setup::off().await;
    setup.runtime.holds_loads(true);
    let quit = async {
        setup.runtime.until_asked().await;
        setup.pumas.shut_down().await;
    };
    let (ended, ()) = tokio::join!(setup.start(ALPHA, "router"), quit);
    assert_eq!(ended["loaded"], false, "{ended}");
}

/// The outcome becomes known without a person when the router can tell it again.
#[tokio::test]
async fn a_load_whose_outcome_was_unknown_settles_when_the_router_tells_it() {
    let setup = Setup::on().await;
    for loaded_meanwhile in [false, true] {
        setup.runtime.hangs_up.send_replace(true);
        for _ in 0..2 {
            let got = send(setup.chat(ALPHA)).await;
            assert_eq!(got.code(), "load_outcome_unknown", "{}", got.2);
        }
        let asked = setup.runtime.loads().len();
        setup.runtime.hangs_up.send_replace(false);
        if loaded_meanwhile {
            lock(&setup.runtime.loaded).insert(ALPHA.into());
        }
        setup.runtime.away.send_replace(false);
        ok(send(setup.chat(ALPHA)).await);
        assert_eq!(setup.runtime.loads().len(), asked + 1);
        setup.unload(ALPHA).await;
    }
    setup.pumas.shut_down().await;
}

#[tokio::test]
async fn a_request_from_the_network_waits_like_one_from_here() {
    let Setup { pumas, runtime } = Setup::on().await;
    // Its key was granted every local model.
    let network = Network::open(pumas, "none").await;
    let ask = || {
        let request = network.request(Method::POST, "/v1/chat/completions");
        send(request.bearer_auth(&network.key).json(&chat(ALPHA)))
    };
    let got = ask().await;
    assert_eq!(got.0, StatusCode::FORBIDDEN, "{}", got.2);
    assert!(got.reason().contains("can allow it"), "{}", got.reason());
    assert!(runtime.loads().is_empty());
    let params = json!({"key_id": network.key_id, "may_load": true});
    let allowed = network.pumas.rpc("set_key_may_load", params).await;
    assert_eq!(allowed["success"], true, "{allowed}");
    // What a typed request states is known before anything is loaded for it.
    let typed = json!({"contract_version": 1, "request_id": "r", "model": ALPHA,
        "capability": "image_generation", "input": {"kind": "text", "text": "a cat"},
        "output": "png_base64",
        "options": {"kind": "image_generation", "width": 64, "height": 64}});
    let request = network.request(Method::POST, "/v1/model-operations");
    let got = send(request.bearer_auth(&network.key).json(&typed)).await;
    assert!(got.2.to_string().contains("text model"), "{}", got.2);
    assert!(runtime.loads().is_empty());
    let (one, other) = tokio::join!(ask(), ask());
    for got in [one, other] {
        assert_eq!(got.header(LOADED_HEADER), Some("true"));
        ok(got);
    }
    assert_eq!(runtime.loads(), [ALPHA]);
    network.pumas.shut_down().await;
}

/// A request that waits keeps its place at the listener, so those that wait may
/// not take all of them.
#[tokio::test]
async fn waiting_requests_leave_places_at_the_network_listener() {
    let Setup { pumas, runtime } = Setup::on().await;
    let network = Network::open(pumas, "none").await;
    let params = json!({"key_id": network.key_id, "may_load": true});
    network.pumas.rpc("set_key_may_load", params).await;
    runtime.holds_loads(true);
    let places = crate::network_listener::IN_FLIGHT_PER_KEY;
    let mut asked = tokio::task::JoinSet::new();
    for _ in 0..places {
        let request = network.request(Method::POST, "/v1/chat/completions");
        asked.spawn(send(request.bearer_auth(&network.key).json(&chat(ALPHA))));
    }
    // Half of them is told at once that there is no place to wait.
    for _ in 0..places / 2 {
        let got = soon(asked.join_next()).await.unwrap().unwrap();
        assert_eq!(got.code(), "queue_full", "{}", got.2);
    }
    runtime.holds_loads(false);
    while let Some(got) = soon(asked.join_next()).await {
        ok(got.unwrap());
    }
    network.pumas.shut_down().await;
}

/// The owner starts a model by hand, and it fails. Those who waited for it do
/// not have it started again.
#[tokio::test]
async fn a_start_by_hand_that_fails_is_not_repeated_for_those_who_wait_for_it() {
    let setup = Setup::on().await;
    setup.runtime.holds_loads(true);
    *lock(&setup.runtime.fails) = Some("out of memory".into());
    let config = json!({"provider": "llama_cpp", "profile_id": "router", "device_mode": "cpu",
        "keep_loaded": true});
    let request = json!({"request": {"model_id": ALPHA, "config": config}});
    let by_hand = setup.pumas.rpc("serve_model", request);
    let waits = async {
        setup.runtime.until_asked().await;
        let waits = tokio::spawn(send(setup.chat(ALPHA)));
        setup.until_waiting(1).await;
        setup.runtime.holds_loads(false);
        waits.await.unwrap()
    };
    let (by_hand, waits) = tokio::join!(by_hand, waits);
    assert_ne!(by_hand["loaded"], true, "{by_hand}");
    assert_eq!(waits.code(), "load_failed", "{}", waits.2);
    assert_eq!(setup.runtime.loads(), [ALPHA]);
    // A new request is a new attempt.
    *lock(&setup.runtime.fails) = None;
    ok(send(setup.chat(ALPHA)).await);
    setup.pumas.shut_down().await;
}

#[tokio::test]
async fn nothing_is_loaded_for_what_the_model_cannot_do() {
    let setup = Setup::on().await;
    let speech = json!({"model": ALPHA, "input": "hello", "voice": "a"});
    let got = send(
        setup
            .request(Method::POST, "/v1/audio/speech")
            .json(&speech),
    )
    .await;
    assert_eq!(got.0, StatusCode::BAD_REQUEST, "{}", got.2);
    assert!(got.reason().contains("text model"), "{}", got.reason());
    assert!(setup.runtime.loads().is_empty());
    setup.pumas.shut_down().await;
}

#[tokio::test]
async fn nothing_is_loaded_while_the_settings_of_earlier_starts_cannot_be_read() {
    let break_it = async |api: &PumasApi| {
        std::fs::write(api.metadata_dir().join("model_runs.json"), "{").unwrap();
    };
    let setup = Setup::prepared(break_it).await;
    setup.set(json!({"enabled": true})).await;
    let got = send(setup.chat(ALPHA)).await;
    assert_eq!(got.code(), "capability_unavailable", "{}", got.2);
    assert!(got.reason().contains("model_runs.json"), "{}", got.reason());
    let key = setup.key(&[ALPHA], true).await;
    let got = send(setup.chat(ALPHA).bearer_auth(&key)).await;
    assert!(!got.reason().contains("model_runs"), "{}", got.reason());
    assert!(got.reason().contains("The owner"), "{}", got.reason());
    assert!(setup.runtime.loads().is_empty());
    setup.pumas.shut_down().await;
}

/// The owner changes their mind while a key's request waits for its turn.
#[tokio::test]
async fn permission_that_is_taken_away_ends_the_wait_and_loads_nothing() {
    let setup = Setup::on().await;
    setup.runtime.holds_loads(true);
    let first = tokio::spawn(send(setup.chat(ALPHA)));
    setup.until(|queue| !queue["loading"].is_null()).await;
    for taken in ["leave", "grant", "key"] {
        let (key, principal) = setup.pumas.key().await;
        let grant = GrantRequest::new(principal.clone(), one(BETA));
        let grant = setup.pumas.policy.set_grant(grant).unwrap();
        let Principal::EndpointKey(id) = principal else {
            unreachable!()
        };
        let leave = |may_load: bool| {
            let params = json!({"key_id": id, "may_load": may_load});
            setup.pumas.rpc("set_key_may_load", params)
        };
        leave(true).await;
        let waits = tokio::spawn(send(setup.chat(BETA).bearer_auth(&key)));
        setup.until_waiting(2).await;
        match taken {
            "leave" => drop(leave(false).await),
            "grant" => drop(setup.pumas.policy.remove_grant(&grant.id).unwrap()),
            _ => drop(setup.pumas.policy.revoke_endpoint_key(&id).await.unwrap()),
        }
        // At once, not when its turn comes.
        let got = soon(waits).await.unwrap();
        assert_eq!(got.code(), "access_denied", "{taken}: {}", got.2);
        let says = got.reason().contains("may not have models loaded");
        assert_eq!(says, taken == "leave", "{taken}: {}", got.reason());
        setup.until_waiting(1).await;
    }
    setup.runtime.holds_loads(false);
    ok(first.await.unwrap());
    assert_eq!(setup.runtime.loads(), [ALPHA]);
    setup.pumas.shut_down().await;
}

/// The runtime profiles become unreadable while a request waits.
/// A graphics driver or a drive that hangs holds up nobody for ever.
#[tokio::test(start_paused = true)]
async fn a_read_that_never_ends_is_given_up() {
    let read = std::future::pending::<pumas_library::Result<()>>();
    assert_eq!(super::driver::in_time("anything", read).await, None);
    let read = async { Ok(7) };
    assert_eq!(super::driver::in_time("anything", read).await, Some(7));
}

#[tokio::test]
async fn a_wait_ends_in_time_while_what_is_served_cannot_be_read() {
    let setup = Setup::on().await;
    setup.runtime.holds_loads(true);
    let request = setup.chat(ALPHA).header(MAX_WAIT_HEADER, "2");
    let waits = tokio::spawn(send(request));
    setup.runtime.until_asked().await;
    let root = setup.pumas.root.path();
    let file = root.join("launcher-data/metadata/runtime-profiles.json");
    let saved = std::fs::read(&file).unwrap();
    std::fs::write(&file, "{").unwrap();
    let got = soon(waits).await.unwrap();
    assert_eq!(got.code(), "wait_expired", "{}", got.2);
    // It goes on when they can be read again.
    std::fs::write(&file, saved).unwrap();
    setup.runtime.holds_loads(false);
    ok(send(setup.chat(ALPHA)).await);
    assert_eq!(setup.runtime.loads(), [ALPHA]);
    setup.pumas.shut_down().await;
}

/// The last one who waits leaves after its load was decided on and before it
/// began. The next request still has its model loaded.
#[test]
fn a_load_that_nobody_begins_holds_up_nobody() {
    let root = tempfile::TempDir::new().unwrap();
    let scheduler = RequestScheduler::open(root.path());
    let mut core = scheduler.core();
    let request = || Request {
        caller: pumas_scheduler::Caller {
            who: Who::Owner,
            app: None,
        },
        plan: pumas_scheduler::LoadPlan {
            key: ServingKey::new(ALPHA, "router"),
            needs: Needs::default(),
            takes_whole_profile: false,
            usual_time: None,
        },
        max_wait: None,
        arrived: 0,
        from_network: false,
        joins: false,
        takes_over: false,
        any_profile: true,
    };
    for _ in 0..2 {
        let id = core.rules.arrive(0, request()).unwrap();
        core.rules.memory_sampled(Default::default());
        let decisions = core.rules.decide(0);
        assert!(
            matches!(decisions[..], [Decision::Load(_)]),
            "{decisions:?}"
        );
        core.rules.leave(id);
        assert!(core.carry_out(decisions).is_none());
    }
}

#[tokio::test]
async fn a_key_that_is_revoked_is_no_longer_among_those_that_may_load() {
    let setup = Setup::on().await;
    setup.key(&[ALPHA], true).await;
    let id = setup.state().await["keys_that_load"][0].clone();
    let revoked = setup
        .pumas
        .rpc("revoke_endpoint_key", json!({"key_id": id}))
        .await;
    assert_eq!(revoked["success"], true, "{revoked}");
    assert_eq!(setup.state().await["keys_that_load"], json!([]));
    setup.pumas.shut_down().await;
}

#[tokio::test]
async fn a_key_needs_the_owners_leave_to_have_a_model_loaded() {
    let setup = Setup::on().await;
    let key = setup.key(&[ALPHA], false).await;
    let granted = send(setup.chat(ALPHA).bearer_auth(&key)).await;
    assert_eq!(granted.0, StatusCode::FORBIDDEN);
    assert_eq!(granted.code(), "access_denied");
    assert!(
        granted.reason().contains("may not have models loaded")
            && granted
                .reason()
                .contains("owner of this Pumas can allow it"),
        "{}",
        granted.reason()
    );
    // It is told nothing of one it was not granted.
    let hidden = send(setup.chat(BETA).bearer_auth(&key)).await;
    let absent = send(setup.chat("absent").bearer_auth(&key)).await;
    assert_eq!((hidden.0, &hidden.2), (StatusCode::FORBIDDEN, &absent.2));
    assert_eq!(hidden.1.len(), absent.1.len(), "nor by a header");
    assert!(setup.runtime.loads().is_empty());

    let key = setup.key(&[ALPHA], true).await;
    let hidden = send(setup.chat(BETA).bearer_auth(&key)).await;
    assert_eq!(hidden.2, absent.2);
    ok(send(setup.chat(ALPHA).bearer_auth(&key)).await);
    assert_eq!(setup.runtime.loads(), [ALPHA]);

    let nobody = json!({"key_id": "gone", "may_load": true});
    let answer = setup.pumas.rpc("set_key_may_load", nobody).await;
    assert_eq!(answer["success"], false, "{answer}");
    setup.pumas.shut_down().await;
}

#[tokio::test]
async fn a_wait_ends_when_the_client_leaves_or_somebody_cancels_it() {
    let setup = Setup::on().await;
    setup.runtime.holds_loads(true);
    let key = setup.key(&[ALPHA], true).await;
    let owners = tokio::spawn(send(setup.chat(ALPHA)));
    setup.until_waiting(1).await;
    let keys = tokio::spawn(send(setup.chat(ALPHA).bearer_auth(&key)));
    setup.until_waiting(2).await;
    let leaves = tokio::spawn(send(setup.chat(ALPHA)));
    setup.until_waiting(3).await;
    leaves.abort();
    let queue = setup.until_waiting(2).await;
    let id = |place: usize| queue["waiting"][place]["id"].as_u64().unwrap();

    // A key sees and ends only its own.
    let status = setup.pumas.get(Some(&key), "/scheduler/status").await.1;
    assert_eq!(status["waiting"].as_array().unwrap().len(), 1, "{status}");
    assert_eq!(status["waiting"][0]["id"], id(1));
    let cancel = |id: u64| setup.request(Method::DELETE, &format!("/scheduler/requests/{id}"));
    let others = send(cancel(id(0)).bearer_auth(&key)).await;
    assert_eq!(others.0, StatusCode::NOT_FOUND);
    let own = send(cancel(id(1)).bearer_auth(&key)).await;
    assert_eq!(own.2, json!({"cancelled": true}));
    let params = json!({"id": id(0)});
    let by_owner = setup.pumas.rpc("cancel_waiting_request", params).await;
    assert_eq!(by_owner["success"], true, "{by_owner}");
    for ended in [owners, keys] {
        let got = ended.await.unwrap();
        assert_eq!(got.0, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(got.code(), "cancelled");
        assert_eq!(got.header("x-should-retry"), Some("false"));
    }
    // The load that began goes on for whoever asks next.
    let queue = setup.until_waiting(0).await;
    assert_eq!(queue["loading"]["model_id"], ALPHA);
    let next = tokio::spawn(send(setup.chat(ALPHA)));
    setup.until_waiting(1).await;
    setup.runtime.holds_loads(false);
    assert_eq!(next.await.unwrap().0, StatusCode::OK);
    assert_eq!(setup.runtime.loads(), [ALPHA]);
    setup.pumas.shut_down().await;
}

#[tokio::test]
async fn the_owners_limits_hold() {
    let setup = Setup::on().await;
    setup.runtime.holds_loads(true);
    setup
        .settings(|settings| settings["places"] = json!(1))
        .await;
    let first = tokio::spawn(send(setup.chat(ALPHA)));
    setup.until_waiting(1).await;
    let got = send(setup.chat(ALPHA)).await;
    assert_eq!(got.0, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(got.code(), "queue_full");
    assert!(got.header("retry-after").is_some());

    // Turning it off ends the wait, not the load.
    setup.set(json!({"enabled": false})).await;
    let got = first.await.unwrap();
    assert_eq!(got.code(), "cancelled");
    assert!(got.reason().contains("turned request scheduling off"));
    setup.runtime.holds_loads(false);
    setup.until(|queue| queue["loading"].is_null()).await;

    // Memory that is to stay free is never planned with.
    setup.set(json!({"enabled": true})).await;
    setup
        .settings(|settings| settings["keep_free_system_bytes"] = json!(1u64 << 50))
        .await;
    let got = send(setup.chat(BETA)).await;
    assert_eq!(got.0, StatusCode::SERVICE_UNAVAILABLE, "{}", got.2);
    assert_eq!(got.code(), "model_does_not_fit");
    assert_eq!(got.header("x-should-retry"), Some("false"));
    assert_eq!(setup.runtime.loads(), [ALPHA]);

    for (name, value) in [("places", 0), ("places", 48), ("max_wait_seconds", 0)] {
        let mut settings = setup.state().await["settings"].clone();
        settings[name] = json!(value);
        let change = json!({"enabled": false, "settings": settings});
        let answer = setup.pumas.rpc("set_request_scheduler", change).await;
        assert_eq!(answer["success"], false, "{answer}");
        assert_eq!(answer["scheduler"]["enabled"], true, "nothing changed");
    }
    setup.pumas.shut_down().await;
}

#[tokio::test]
async fn a_request_can_refuse_to_wait_and_wishes_must_be_readable() {
    let setup = Setup::on().await;
    let got = send(setup.chat(ALPHA).header(LOAD_HEADER, "never")).await;
    assert_eq!(got.0, StatusCode::NOT_FOUND, "{}", got.2);
    for header in [MAX_WAIT_HEADER, LOAD_HEADER] {
        let got = send(setup.chat(ALPHA).header(header, "perhaps")).await;
        assert_eq!(got.0, StatusCode::BAD_REQUEST, "{}", got.2);
        assert_eq!(got.code(), "invalid_request");
    }
    // The model could not answer this route.
    let speech = json!({"model": ALPHA, "input": "hi"});
    let got = send(
        setup
            .request(Method::POST, "/v1/images/generations")
            .json(&json!({"model": ALPHA, "prompt": "hi", "width": 512, "height": 512})),
    )
    .await;
    assert!(got.0.is_client_error(), "{}", got.2);
    let got = send(
        setup
            .request(Method::POST, "/v1/audio/speech")
            .header(LOAD_HEADER, "never")
            .json(&speech),
    )
    .await;
    assert_eq!(got.0, StatusCode::NOT_FOUND, "{}", got.2);
    assert!(setup.runtime.loads().is_empty());
    setup.pumas.shut_down().await;
}

#[tokio::test]
async fn quitting_ends_every_wait() {
    let setup = Setup::on().await;
    setup.runtime.holds_loads(true);
    let waits = tokio::spawn(send(setup.chat(ALPHA)));
    setup.until(|queue| !queue["loading"].is_null()).await;
    soon(setup.pumas.shut_down()).await;
    let got = waits.await.unwrap();
    assert_eq!(got.0, StatusCode::SERVICE_UNAVAILABLE, "{}", got.2);
}

#[tokio::test]
async fn a_connectors_call_is_never_scheduled() {
    let root = tempfile::TempDir::new().unwrap();
    let state = crate::handlers::test_support::build_test_app_state(root.path()).await;
    let (_runtime, endpoint) = Runtime::start().await;
    library_of(&state.api, &endpoint).await;
    state.request_scheduler.set(Some(true), None).unwrap();
    let ledger = state.api.usage_ledger().unwrap();
    let begin = |caller: &Caller| {
        let start = crate::request_record::start(&state, caller, "/v1/chat/completions", None);
        crate::request_record::RequestRecord::begin(&ledger, start)
    };
    let policy = state.api.access_policy().unwrap();
    policy.set_plugin("community-tokens", None).unwrap();
    let all = GrantRequest::new(
        Principal::Plugin("community-tokens".into()),
        ModelSelector::AllLocal {},
    );
    policy.set_grant(all).unwrap();
    let caller = Caller::connector("community-tokens");
    let record = begin(&caller);
    // Not even with the wishes of a request.
    record.slot().set_hints(Hints::none(None));
    let caller = caller.with_record(record);
    let asked = Asked {
        caller: &caller,
        operation: &[],
        model: ALPHA,
        profile: None,
        endpoint: None,
    };
    let waited = state.request_scheduler.wait(&state, asked).await.unwrap();
    assert!(matches!(waited, Waited::NotScheduled));
    assert!(state.request_scheduler.core().waiters.is_empty());
}

#[test]
fn what_is_saved_comes_back_and_a_broken_file_is_kept() {
    let root = tempfile::TempDir::new().unwrap();
    let open = || RequestScheduler::open(root.path());
    let nothing_wrong = || Ok(());
    let first = open();
    assert!(!first.is_on(), "off until the owner turns it on");
    let mut chosen = first.state(nothing_wrong()).settings;
    assert_eq!((chosen.max_wait_seconds, chosen.places), (600, 47));
    chosen.places = 12;
    first.set(Some(true), Some(chosen.clone())).unwrap();
    first.set_key_may_load("laptop".into(), true).unwrap();
    let state = open().state(nothing_wrong());
    assert!(state.enabled);
    assert_eq!(state.settings, chosen);
    assert_eq!(state.keys_that_load, ["laptop"]);

    let file = root.path().join("request_scheduler.json");
    std::fs::write(&file, "{\"version\": 9}").unwrap();
    let broken = open();
    assert!(!broken.is_on());
    let problem = broken.state(nothing_wrong()).problem.unwrap();
    assert!(problem.contains("cannot be read"), "{problem}");
    assert!(broken.set(Some(true), None).is_err());
    assert_eq!(std::fs::read(&file).unwrap(), b"{\"version\": 9}");
}

#[test]
fn a_profile_that_was_started_again_settles_what_was_unknown() {
    let root = tempfile::TempDir::new().unwrap();
    let scheduler = RequestScheduler::open(root.path());
    let status = |profile: &str, pid: Option<u32>, state: RuntimeLifecycleState| {
        serde_json::from_value(json!({"profile_id": profile, "state": state, "pid": pid})).unwrap()
    };
    let running = RuntimeLifecycleState::Running;
    let mut core = scheduler.core();
    assert!(core.stopped(&[status("p", Some(7), running)]).is_empty());
    core.left_unknown.insert("p".into(), 7);
    assert!(core.stopped(&[status("p", Some(7), running)]).is_empty());
    assert_eq!(core.stopped(&[status("p", Some(8), running)]), ["p"]);
    // It is told once; a later load there is another matter.
    assert!(core.stopped(&[status("p", Some(8), running)]).is_empty());
    let off = status("q", None, RuntimeLifecycleState::Stopped);
    assert_eq!(core.stopped(&[off]), ["q"]);
}

/// How many requests run on a model tells others about each other, so a key is
/// told of its own.
#[test]
fn a_key_is_told_only_of_its_own_running_requests() {
    let root = tempfile::TempDir::new().unwrap();
    let scheduler = RequestScheduler::open(root.path());
    let key = ServingKey::new(ALPHA, "router");
    let laptop: Caller = Principal::EndpointKey("laptop".into()).into();
    let phone: Caller = Principal::EndpointKey("phone".into()).into();
    let owner = Caller::owner();
    let shared: Caller = Principal::Plugin("community-tokens".into()).into();
    for caller in [&owner, &laptop, &laptop, &shared] {
        scheduler.core().rules.run(key.clone(), who(caller));
    }
    let requests = |caller: &Caller| {
        let running = scheduler.queue(caller, None).running;
        running
            .iter()
            .map(|model| model.requests)
            .collect::<Vec<_>>()
    };
    assert_eq!(requests(&owner), [4], "shared calls too");
    assert!(requests(&shared).is_empty());
    assert_eq!(requests(&laptop), [2]);
    assert!(requests(&phone).is_empty());
}
