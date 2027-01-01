//! The scheduler at the routes, through the whole HTTP server. The runtime is
//! a llama.cpp router "someone else runs": it loads and answers as a real one
//! does, when the test lets it.

use super::reads::Of;
use super::*;
use crate::access::tests::{chat, one, typed, Pumas};
use crate::access::unkeyed_tests::catalogue;
use crate::network_listener::tests::Network;
use pumas_library::access::{GrantRequest, ModelSelector};
use pumas_library::models::{
    ModelServeError, ModelServeErrorCode, RuntimeDeviceMode, RuntimeEndpointUrl,
    RuntimeLifecycleState, RuntimeManagementMode, RuntimeProfileConfig, RuntimeProfileId,
    RuntimeProviderId, RuntimeProviderMode, ServedModelLoadState, ServedModelStatus,
};
use pumas_library::PumasApi;
use pumas_scheduler::Decision;
use reqwest::{Method, StatusCode};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::watch;

const ALPHA: &str = "llm/acme/alpha";
const BETA: &str = "llm/acme/beta";
/// Only in the library of the tests that add it.
const GAMMA: &str = "llm/acme/gamma";
const LIMIT: Duration = Duration::from_secs(20);

async fn soon<T>(what: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(LIMIT, what).await.expect("in time")
}

/// What the runtime does, and was asked to.
struct Runtime {
    /// Loads end only while this is true.
    lets_load: watch::Sender<bool>,
    /// Unloads end only while this is true.
    lets_unload: watch::Sender<bool>,
    /// It accepts unloads, and calls the model loaded until this is false.
    lingers: watch::Sender<bool>,
    /// Answers are given only while this is true.
    lets_answer: watch::Sender<bool>,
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
    /// How many requests reached it.
    asked: AtomicUsize,
}

/// Holds those who come by, when the test closes it.
#[derive(Default)]
pub(super) struct Gate {
    closed: watch::Sender<bool>,
    held: watch::Sender<usize>,
}

impl Gate {
    pub(super) async fn pass(&self) {
        let mut closed = self.closed.subscribe();
        if *closed.borrow() {
            self.held.send_modify(|held| *held += 1);
            closed.wait_for(|closed| !closed).await.unwrap();
        }
    }

    /// Hold the next one while `meanwhile` happens.
    async fn hold<T>(
        &self,
        comes: impl std::future::Future<Output = T>,
        meanwhile: impl std::future::Future<Output = ()>,
    ) -> T {
        self.closed.send_replace(true);
        let mut held = self.held.subscribe();
        let before = *held.borrow();
        let meanwhile = async {
            soon(held.wait_for(|held| *held > before)).await.unwrap();
            meanwhile.await;
            self.closed.send_replace(false);
        };
        tokio::join!(comes, meanwhile).0
    }
}

/// The drives of a test: which reads get no answer, and how many began.
#[derive(Default)]
pub(super) struct Drives {
    hanging: watch::Sender<Vec<Of>>,
    began: Mutex<HashMap<Of, usize>>,
    /// Those that have read, whether or not the answer was let out yet.
    ended: Mutex<HashMap<Of, usize>>,
    /// How long every read of files takes.
    takes: Mutex<Duration>,
}

impl Drives {
    pub(super) fn begins(&self, of: &Of) {
        *super::lock(&self.began).entry(of.clone()).or_default() += 1;
    }

    pub(super) async fn answers(&self, of: &Of) {
        *super::lock(&self.ended).entry(of.clone()).or_default() += 1;
        let takes = *super::lock(&self.takes);
        if matches!(of, Of::Model(_)) && !takes.is_zero() {
            tokio::time::sleep(takes).await;
        }
        let mut hanging = self.hanging.subscribe();
        // A test that fails must still end.
        let answer = hanging.wait_for(|hanging| !hanging.contains(of));
        let _ = tokio::time::timeout(Duration::from_secs(60), answer).await;
    }

    pub(super) fn hang(&self, of: &[Of]) {
        self.hanging.send_replace(of.to_vec());
    }

    pub(super) fn began(&self, of: &Of) -> usize {
        super::lock(&self.began).get(of).copied().unwrap_or(0)
    }

    fn ended(&self, of: &Of) -> usize {
        super::lock(&self.ended).get(of).copied().unwrap_or(0)
    }
}

pub(super) type FreeMemory = Box<dyn Fn() -> pumas_scheduler::Memory + Send + Sync>;
/// What each model takes, as the library says.
const MIB: u64 = 1 << 20;

impl Runtime {
    async fn start() -> (Arc<Self>, String) {
        let runtime = Arc::new(Self {
            lets_load: watch::Sender::new(true),
            lets_unload: watch::Sender::new(true),
            lingers: watch::Sender::new(false),
            lets_answer: watch::Sender::new(true),
            fails: Mutex::default(),
            hangs_up: watch::Sender::new(false),
            away: watch::Sender::new(false),
            loaded: Mutex::default(),
            server: Mutex::default(),
            loading: Mutex::default(),
            keeps_loading: watch::Sender::new(false),
            loads: Mutex::default(),
            unloads: Mutex::default(),
            asked: AtomicUsize::new(0),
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
                    axum::Json(json!({"data": [row(ALPHA), row(BETA), row(GAMMA)]})).into_response()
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
                        let mut gate = runtime.lets_unload.subscribe();
                        gate.wait_for(|open| *open).await.unwrap();
                        if *runtime.keeps_loading.borrow() {
                            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                        }
                        lock(&runtime.loading).remove(model);
                        if *runtime.lingers.borrow() {
                            let (runtime, model) = (runtime.clone(), model.to_owned());
                            tokio::spawn(async move {
                                let mut lingers = runtime.lingers.subscribe();
                                lingers.wait_for(|lingers| !lingers).await.unwrap();
                                lock(&runtime.loaded).remove(&model);
                            });
                        } else {
                            lock(&runtime.loaded).remove(model);
                        }
                        axum::Json(json!({"success": true})).into_response()
                    },
                ),
            )
            .route(
                "/v1/chat/completions",
                axum::routing::post(async |State(runtime): State<Arc<Self>>| {
                    runtime.asked.fetch_add(1, Ordering::SeqCst);
                    let mut gate = runtime.lets_answer.subscribe();
                    gate.wait_for(|open| *open).await.unwrap();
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

    fn unloads(&self) -> Vec<String> {
        lock(&self.unloads).clone()
    }

    /// Until it was told to unload something.
    async fn until_told_to_unload(&self) {
        soon(async {
            while self.unloads().is_empty() {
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
    for id in [ALPHA, BETA] {
        add_model(api, id);
    }
    add_router(api, "router", endpoint).await;
}

fn add_model(api: &PumasApi, id: &str) {
    let library = api.model_library();
    let directory = library.library_root().join(id);
    std::fs::create_dir_all(&directory).unwrap();
    // A GGUF v3 header with no tensors and no keys.
    let mut gguf = b"GGUF".to_vec();
    gguf.extend(3u32.to_le_bytes());
    gguf.extend([0u8; 16]);
    std::fs::write(directory.join("model.gguf"), gguf).unwrap();
    catalogue(library, id, "text-generation");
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

    /// On, on a computer with memory for one of the models.
    async fn with_room_for_one() -> Self {
        Self::on().await.room_for_one()
    }

    fn room_for_one(self) -> Self {
        let runtime = self.runtime.clone();
        let memory: FreeMemory = Box::new(move || {
            let taken = lock(&runtime.loaded).len() as u64;
            pumas_scheduler::Memory {
                gpu: None,
                system: Some((3 * MIB / 2).saturating_sub(taken * MIB)),
            }
        });
        let scheduler = self.pumas.server.request_scheduler.as_ref().unwrap();
        *lock(&scheduler.0.memory) = Some(memory);
        self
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

    fn scheduler(&self) -> &RequestScheduler {
        self.pumas.server.request_scheduler.as_ref().unwrap()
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
            let keys = answer["scheduler"]["keys_that_load"].as_array().unwrap();
            assert!(keys.contains(&json!(id)));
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

    /// What the page shows when it looked before `meanwhile`, which ends a load.
    async fn looks_before(&self, meanwhile: impl AsyncFnOnce()) -> Value {
        let meanwhile = async {
            let ended = self.scheduler().core().ended;
            meanwhile().await;
            // The request may run a moment before its load is told to have ended.
            let ends = || {
                let core = self.scheduler().core();
                core.ended == ended || core.loading.is_some()
            };
            soon(async {
                while ends() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await;
        };
        let views = &self.scheduler().0.views;
        views.hold(self.state(), meanwhile).await["queue"].clone()
    }

    async fn until_waiting(&self, requests: usize) -> Value {
        self.until(|queue| queue["waiting"].as_array().unwrap().len() == requests)
            .await
    }

    /// Until the loaded model takes no more requests of normal priority. Before
    /// the scheduler has looked, one that comes runs at once.
    async fn until_it_makes_way(&self, model: &str) {
        let key = ServingKey::new(model, "router");
        let scheduler = self.scheduler();
        soon(async {
            while !scheduler.holds_back(&key, Priority::Normal) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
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
    send_within(LIMIT, request).await
}

async fn send_within(limit: Duration, request: reqwest::RequestBuilder) -> Got {
    let response = tokio::time::timeout(limit, request.send()).await;
    let response = response.expect("in time").unwrap();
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
    assert_eq!(status.2["enabled"], false);
    assert_eq!(
        (&status.2["waiting"], &status.2["loading"]),
        (&json!([]), &Value::Null)
    );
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
        .until(|queue| {
            let mut loaded = queue["loaded"].as_array().unwrap().iter();
            loaded.any(|row| row["model_id"] == ALPHA && row["requests"] == 0)
        })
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

fn request_of(model: &str) -> Request {
    Request {
        caller: pumas_scheduler::Caller {
            who: Who::Owner,
            app: None,
        },
        plan: pumas_scheduler::LoadPlan {
            key: ServingKey::new(model, "router"),
            needs: Needs::default(),
            takes_whole_profile: false,
            usual_time: None,
        },
        max_wait: None,
        arrived: 0,
        from_network: false,
        joins: false,
        takes_over: false,
        failed_before: false,
        any_profile: true,
        priority: Priority::Normal,
    }
}

/// The last one who waits leaves after its load was decided on and before it
/// began. The next request still has its model loaded.
#[test]
fn a_load_that_nobody_begins_holds_up_nobody() {
    let root = tempfile::TempDir::new().unwrap();
    let scheduler = RequestScheduler::open(root.path());
    let mut core = scheduler.core();
    let request = || request_of(ALPHA);
    for _ in 0..2 {
        let id = core.rules.arrive(0, request()).unwrap();
        core.rules.memory_sampled(Default::default());
        let decisions = core.rules.decide(0);
        assert!(
            matches!(decisions[..], [Decision::Load(_)]),
            "{decisions:?}"
        );
        core.rules.leave(0, id);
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
    setup.runtime.until_asked().await;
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
    assert!(lock(&setup.runtime.loaded).contains(ALPHA), "it went on");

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
    let shown = |scheduler: &RequestScheduler| {
        let core = scheduler.core();
        let queue = scheduler.queue(&core, &core.rules, &Caller::owner(), None);
        drop(core);
        scheduler.state(queue, Ok(()))
    };
    let first = open();
    assert!(!first.is_on(), "off until the owner turns it on");
    let mut chosen = shown(&first).settings;
    assert_eq!((chosen.max_wait_seconds, chosen.places), (600, 47));
    chosen.places = 12;
    first.set(Some(true), Some(chosen.clone())).unwrap();
    first.set_key_may_load("laptop".into(), true).unwrap();
    let state = shown(&open());
    assert!(state.enabled);
    assert_eq!(state.settings, chosen);
    assert_eq!(state.keys_that_load, ["laptop"]);

    let file = root.path().join("request_scheduler.json");
    std::fs::write(&file, "{\"version\": 9}").unwrap();
    let broken = open();
    assert!(!broken.is_on());
    let problem = shown(&broken).problem.unwrap();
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
    let stopped = |core: &mut Core, status| {
        let statuses = [status];
        let processes = driver::processes(&statuses);
        let stopped = core.stopped(&statuses, &processes);
        core.saw_processes(processes);
        stopped
    };
    assert!(stopped(&mut core, status("p", Some(7), running)).is_empty());
    core.left_unknown.insert("p".into(), 7);
    assert!(stopped(&mut core, status("p", Some(7), running)).is_empty());
    assert_eq!(stopped(&mut core, status("p", Some(8), running)), ["p"]);
    // It is told once; a later load there is another matter.
    assert!(stopped(&mut core, status("p", Some(8), running)).is_empty());
    let off = status("q", None, RuntimeLifecycleState::Stopped);
    assert_eq!(stopped(&mut core, off), ["q"]);
}

/// How many requests run on a model tells others about each other, so a key is
/// told of its own.
#[tokio::test]
async fn a_key_is_told_only_of_its_own_running_requests() {
    let setup = Setup::on().await;
    ok(send(setup.chat(ALPHA)).await);
    let (_, laptop) = setup.pumas.key().await;
    let (_, phone) = setup.pumas.key().await;
    for principal in [&laptop, &phone] {
        let grant = GrantRequest::new(principal.clone(), one(ALPHA));
        setup.pumas.policy.set_grant(grant).unwrap();
    }
    let (laptop, phone): (Caller, Caller) = (laptop.into(), phone.into());
    let owner = Caller::owner();
    let shared: Caller = Principal::Plugin("community-tokens".into()).into();
    let scheduler = setup.pumas.server.request_scheduler.as_ref().unwrap();
    let key = ServingKey::new(ALPHA, "router");
    for caller in [&owner, &laptop, &laptop, &shared] {
        let its = who(caller).map(|who| pumas_scheduler::Caller { who, app: None });
        let (now, rules) = (scheduler.now(), &mut scheduler.core().rules);
        let runs = rules.run(now, &key, its.as_ref(), Priority::Normal);
        assert!(runs.is_some());
    }
    let requests = |caller: &Caller| {
        let loaded = {
            let core = scheduler.core();
            let policy = Some(&setup.pumas.policy);
            scheduler.queue(&core, &core.rules, caller, policy).loaded
        };
        let model = loaded.iter().find(|model| model.model_id == ALPHA);
        model.unwrap().requests
    };
    assert_eq!(requests(&owner), 4, "shared calls too");
    assert_eq!(requests(&laptop), 2);
    assert_eq!(requests(&phone), 0);
    setup.pumas.shut_down().await;
}

#[tokio::test]
async fn the_model_that_was_not_used_makes_room_for_the_one_that_is_asked_for() {
    let setup = Setup::with_room_for_one().await;
    ok(send(setup.chat(ALPHA)).await);
    let got = send(setup.chat(BETA)).await;
    assert_eq!(got.header(LOADED_HEADER), Some("true"));
    ok(got);
    assert_eq!(setup.runtime.unloads(), [ALPHA]);
    // The request may run a moment before its load is told to have ended.
    let all_told = |queue: &Value| queue["changes"].as_array().unwrap().len() == 3;
    let queue = setup.until(all_told).await;
    let told: Vec<_> = (queue["changes"].as_array().unwrap().iter())
        .map(|change| (change["change"].clone(), change["model_id"].clone()))
        .collect();
    assert_eq!(
        told,
        [("loaded", BETA), ("unloaded", ALPHA), ("loaded", ALPHA)]
            .map(|(change, model)| (json!(change), json!(model)))
    );
    let why = queue["changes"][1]["reason"].as_str().unwrap();
    assert_eq!(why, format!("it makes room for {BETA}"));
    let row = |id: &str| {
        let rows = queue["loaded"].as_array().unwrap();
        rows.iter().find(|row| row["model_id"] == id).cloned()
    };
    assert_eq!(row(BETA).unwrap()["by_scheduler"], true);
    assert_eq!(row(ALPHA), None);
    assert_eq!(row("llm/acme/writer").unwrap()["kept"], "started_by_owner");
    // And back.
    ok(send(setup.chat(ALPHA)).await);
    assert_eq!(setup.runtime.loads(), [ALPHA, BETA, ALPHA]);
    setup.pumas.shut_down().await;
}

#[tokio::test]
async fn what_the_owner_started_or_pinned_is_kept() {
    let setup = Setup::with_room_for_one().await;
    let config = json!({"provider": "llama_cpp", "profile_id": "router", "device_mode": "cpu",
        "keep_loaded": true});
    let request = json!({"request": {"model_id": ALPHA, "config": config}});
    let served = setup.pumas.rpc("serve_model", request).await;
    assert_eq!(served["loaded"], true, "{served}");
    let refused = async |because: &str| {
        let got = send(setup.chat(BETA)).await;
        assert_eq!(got.code(), "model_does_not_fit", "{}", got.2);
        assert!(got.reason().contains(because), "{}", got.reason());
        assert!(setup.runtime.unloads().is_empty());
    };
    refused("llm/acme/alpha (the owner of this Pumas started it)").await;
    setup
        .settings(|settings| settings["unload_all"] = json!(true))
        .await;
    // Or one of these would have to go, which the owner started too.
    for other in ["embedding/acme/vectors", "llm/acme/writer"] {
        let pin = json!({"model_id": other, "pinned": true});
        setup.pumas.rpc("set_model_pinned", pin).await;
    }
    let pin = |pinned: bool| json!({"model_id": ALPHA, "pinned": pinned});
    let pinned = setup.pumas.rpc("set_model_pinned", pin(true)).await;
    assert_eq!(
        pinned["scheduler"]["pinned_models"],
        json!(["embedding/acme/vectors", ALPHA, "llm/acme/writer"])
    );
    refused("llm/acme/alpha (it is to stay loaded)").await;
    setup.pumas.rpc("set_model_pinned", pin(false)).await;
    ok(send(setup.chat(BETA)).await);
    assert_eq!(setup.runtime.unloads(), [ALPHA]);
    let unknown = json!({"model_id": "llm/acme/none", "pinned": true});
    let unknown = setup.pumas.rpc("set_model_pinned", unknown).await;
    assert_eq!(unknown["success"], false, "{unknown}");
    setup.pumas.shut_down().await;
}

#[tokio::test]
async fn a_model_that_answers_a_request_is_waited_for() {
    let setup = Setup::with_room_for_one().await;
    setup.runtime.lets_answer.send_replace(false);
    let answers = tokio::spawn(send(setup.chat(ALPHA)));
    setup
        .until(|queue| {
            let mut rows = queue["loaded"].as_array().unwrap().iter();
            rows.any(|row| row["model_id"] == ALPHA && row["kept"] == "in_use")
        })
        .await;
    let waits = tokio::spawn(send(setup.chat(BETA)));
    let waits_for_it = |queue: &Value| {
        let reason = queue["waiting"][0]["reason"].as_str().unwrap_or_default();
        reason == format!("it needs the memory of {ALPHA}, in use now")
    };
    setup.until(waits_for_it).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(setup.runtime.unloads().is_empty());
    assert!(!waits.is_finished());
    setup.runtime.lets_answer.send_replace(true);
    ok(answers.await.unwrap());
    ok(waits.await.unwrap());
    assert_eq!(setup.runtime.unloads(), [ALPHA]);
    setup.pumas.shut_down().await;
}

#[tokio::test]
async fn nothing_is_unloaded_when_the_model_would_not_fit_even_then() {
    let setup = Setup::on().await;
    ok(send(setup.chat(ALPHA)).await);
    // Other programs have the rest, and some of it is to stay free.
    let scheduler = setup.pumas.server.request_scheduler.as_ref().unwrap();
    *lock(&scheduler.0.memory) = Some(Box::new(|| pumas_scheduler::Memory {
        gpu: None,
        system: Some(0),
    }));
    setup
        .settings(|settings| settings["keep_free_system_bytes"] = json!(MIB / 2))
        .await;
    let got = send(setup.chat(BETA)).await;
    assert_eq!(got.code(), "model_does_not_fit", "{}", got.2);
    assert!(setup.runtime.unloads().is_empty());
    ok(send(setup.chat(ALPHA)).await);
    assert_eq!(setup.runtime.loads(), [ALPHA]);
    setup.pumas.shut_down().await;
}

/// The decision is made with one look at the memory, and asked again with the
/// next. Whatever happens in between counts.
#[tokio::test]
async fn an_unload_is_not_begun_when_something_speaks_against_it_by_then() {
    type Change = fn(&RequestScheduler);
    let changes: [(Change, &str); 5] = [
        (
            |scheduler| {
                scheduler.set_model_pinned(ALPHA.into(), true).unwrap();
            },
            "model_does_not_fit",
        ),
        (
            |scheduler| {
                let key = ServingKey::new(ALPHA, "router");
                let now = scheduler.now();
                let rules = &mut scheduler.core().rules;
                rules.started_by_owner(key.clone());
                rules.owner_start_ended(now, &key);
            },
            "model_does_not_fit",
        ),
        (
            |scheduler| {
                let id = scheduler.core().rules.status(0).waiting[0].id;
                assert!(scheduler.cancel(id, &Caller::owner()));
            },
            "cancelled",
        ),
        // Another program ends, so there is room for both.
        (|_| (), ""),
        // A request begins on the model, of a key that could not have it loaded
        // again.
        (
            |scheduler| {
                let key = ServingKey::new(ALPHA, "router");
                let caller = pumas_scheduler::Caller {
                    who: Who::Key("other".into()),
                    app: None,
                };
                let (now, rules) = (scheduler.now(), &mut scheduler.core().rules);
                let runs = rules.run(now, &key, Some(&caller), Priority::Normal);
                assert!(runs.is_some());
            },
            "wait_expired",
        ),
    ];
    for (number, (change, code)) in changes.into_iter().enumerate() {
        let setup = Setup::on().await;
        let scheduler = setup.pumas.server.request_scheduler.as_ref().unwrap();
        ok(send(setup.chat(ALPHA)).await);
        let looks = std::sync::atomic::AtomicUsize::new(0);
        let its = scheduler.clone();
        *lock(&scheduler.0.memory) = Some(Box::new(move || {
            let look = looks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if look == 1 {
                change(&its);
            }
            let both = number == 3 && look > 0;
            pumas_scheduler::Memory {
                gpu: None,
                system: Some(if both { 8 * MIB } else { MIB / 2 }),
            }
        }));
        let got = send(setup.chat(BETA).header(MAX_WAIT_HEADER, "3")).await;
        assert_eq!(got.code(), code, "{number}: {}", got.2);
        assert!(setup.runtime.unloads().is_empty(), "{number}");
        ok(send(setup.chat(ALPHA)).await);
        let loads = if code.is_empty() { 2 } else { 1 };
        assert_eq!(setup.runtime.loads().len(), loads, "{number}");
        *lock(&scheduler.0.memory) = None;
        setup.pumas.shut_down().await;
    }
}

#[tokio::test]
async fn a_start_by_the_owner_during_the_unload_is_not_undone_by_it() {
    let setup = Setup::with_room_for_one().await;
    ok(send(setup.chat(ALPHA)).await);
    setup.runtime.lets_unload.send_replace(false);
    let waits = tokio::spawn(send(setup.chat(BETA)));
    soon(async {
        while setup.runtime.unloads().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    // It is asked for as well, which makes it nobody else's.
    let asks = tokio::spawn(send(setup.chat(ALPHA)));
    setup.until_waiting(2).await;
    let start = setup.start(ALPHA, "router");
    let goes_on = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        setup.runtime.lets_unload.send_replace(true);
    };
    let (started, ()) = tokio::join!(start, goes_on);
    assert_eq!(started["loaded"], true, "{started}");
    // Whether the other one fits by then is decided anew.
    waits.await.unwrap();
    ok(asks.await.unwrap());
    assert_eq!(setup.runtime.unloads(), [ALPHA]);
    assert!(lock(&setup.runtime.loaded).contains(ALPHA));
    let queue = setup.state().await["queue"].clone();
    let rows = queue["loaded"].as_array().unwrap();
    let row = rows.iter().find(|row| row["model_id"] == ALPHA).unwrap();
    assert_eq!(row["kept"], "started_by_owner", "{queue}");
    setup.pumas.shut_down().await;
}

/// The scheduler's model that the owner unloaded and started again, while there
/// was nothing to schedule.
#[tokio::test]
async fn a_model_the_owner_starts_again_is_kept() {
    let setup = Setup::with_room_for_one().await;
    ok(send(setup.chat(ALPHA)).await);
    setup.unload(ALPHA).await;
    let started = setup.start(ALPHA, "router").await;
    assert_eq!(started["loaded"], true, "{started}");
    let got = send(setup.chat(BETA)).await;
    assert_eq!(got.code(), "model_does_not_fit", "{}", got.2);
    let because = "llm/acme/alpha (the owner of this Pumas started it)";
    assert!(got.reason().contains(because), "{}", got.reason());
    assert_eq!(setup.runtime.unloads(), [ALPHA], "only by hand");
    setup.pumas.shut_down().await;
}

#[tokio::test]
async fn nothing_is_unloaded_for_a_model_whose_files_went_away_while_it_waited() {
    let files = std::sync::OnceLock::new();
    let setup = Setup::prepared(async |api| {
        let root = api.model_library().library_root().to_path_buf();
        files.set(root.join(BETA)).unwrap();
    })
    .await;
    setup.set(json!({"enabled": true})).await;
    let setup = setup.room_for_one();
    ok(send(setup.chat(ALPHA)).await);
    let lease = setup.request(Method::POST, "/scheduler/leases");
    let lease = send(lease.json(&json!({"model": ALPHA}))).await;
    let waits = tokio::spawn(send(setup.chat(BETA)));
    setup.until_waiting(1).await;
    std::fs::remove_dir_all(files.get().unwrap()).unwrap();
    let id = lease.2["id"].as_u64().unwrap();
    send(setup.request(Method::DELETE, &format!("/scheduler/leases/{id}"))).await;
    let got = waits.await.unwrap();
    assert_eq!(got.code(), "capability_unavailable", "{}", got.2);
    assert!(got.reason().contains("cannot be loaded"), "{}", got.2);
    assert!(setup.runtime.unloads().is_empty());
    ok(send(setup.chat(ALPHA)).await);
    setup.pumas.shut_down().await;
}

#[tokio::test]
async fn a_leased_model_stays_until_the_lease_ends() {
    let setup = Setup::with_room_for_one().await;
    let lease = |body: Value| {
        setup
            .request(Method::POST, "/scheduler/leases")
            .header("x-pumas-app", "Notes")
            .json(&body)
    };
    let early = send(lease(json!({"model": ALPHA}))).await;
    assert_eq!(early.0, StatusCode::SERVICE_UNAVAILABLE, "{}", early.2);
    assert!(early.reason().contains("is not loaded"), "{}", early.2);
    ok(send(setup.chat(ALPHA)).await);
    let first = send(lease(json!({"model": ALPHA, "seconds": 30}))).await;
    assert_eq!(
        (first.0, &first.2["app"]),
        (StatusCode::OK, &json!("Notes"))
    );
    assert!(first.2["left_ms"].as_u64().unwrap() <= 30_000);
    // Asking again renews it, for as long as the owner allows at most.
    let again = send(lease(json!({"model": ALPHA, "seconds": 90_000}))).await;
    assert_eq!(again.2["id"], first.2["id"]);
    let left = again.2["left_ms"].as_u64().unwrap();
    assert!((800_000..=900_000).contains(&left), "{left}");

    let waits = tokio::spawn(send(setup.chat(BETA)));
    let queue = setup.until_waiting(1).await;
    let reason = |queue: &Value| queue["waiting"][0]["reason"].as_str().unwrap().to_owned();
    if !reason(&queue).contains("in use now") {
        let held = |queue: &Value| reason(queue).contains(ALPHA);
        setup.until(held).await;
    }
    assert_eq!(setup.state().await["queue"]["leases"][0]["app"], "Notes");
    // How many others wait is not for a key to know.
    let key = setup.key(&[BETA], true).await;
    for (key, waiting) in [(Some(&key), 0), (None, 1)] {
        let preview = setup.request(Method::POST, "/scheduler/preview");
        let preview = preview.json(&json!({"model": BETA}));
        let preview = match key {
            Some(key) => preview.bearer_auth(key),
            None => preview,
        };
        assert_eq!(send(preview).await.2["waiting"], waiting);
    }
    let id = again.2["id"].as_u64().unwrap();
    let release = || setup.request(Method::DELETE, &format!("/scheduler/leases/{id}"));
    assert_eq!(send(release()).await.2, json!({"released": true}));
    ok(waits.await.unwrap());
    assert_eq!(setup.runtime.unloads(), [ALPHA]);
    assert_eq!(send(release()).await.0, StatusCode::NOT_FOUND);
    setup.pumas.shut_down().await;
}

#[tokio::test]
async fn a_preview_tells_a_caller_no_more_than_it_may_know() {
    let setup = Setup::with_room_for_one().await;
    let preview = |body: Value| {
        setup
            .request(Method::POST, "/scheduler/preview")
            .json(&body)
    };
    ok(send(setup.chat(ALPHA)).await);
    let loaded = send(preview(json!({"model": ALPHA}))).await.2;
    assert_eq!(loaded["loaded"], true, "{loaded}");
    let beta = send(preview(json!({"model": BETA}))).await.2;
    assert_eq!(
        (&beta["loaded"], &beta["unloads"]),
        (&json!(false), &json!([ALPHA]))
    );
    assert_eq!(beta["refusal"], Value::Null, "{beta}");
    let key = setup.key(&[BETA], true).await;
    let hers = send(preview(json!({"model": BETA})).bearer_auth(&key))
        .await
        .2;
    assert_eq!(hers["unloads"], json!([null]), "{hers}");
    let hidden = send(preview(json!({"model": ALPHA})).bearer_auth(&key)).await;
    let missing = send(preview(json!({"model": "none"})).bearer_auth(&key)).await;
    assert_eq!((hidden.0, &hidden.2), (missing.0, &missing.2));
    assert_eq!(hidden.0, StatusCode::NOT_FOUND);
    // It cannot keep a model loaded that it may not have loaded.
    let other = setup.key(&[ALPHA], false).await;
    let lease = setup.request(Method::POST, "/scheduler/leases");
    let lease = send(lease.json(&json!({"model": ALPHA})).bearer_auth(&other)).await;
    assert_eq!(
        (lease.0, lease.code()),
        (StatusCode::FORBIDDEN, "access_denied")
    );
    assert_eq!(setup.runtime.loads(), [ALPHA]);
    // One that is being unloaded has to be loaded again, as for a request.
    setup.runtime.lets_unload.send_replace(false);
    let waits = tokio::spawn(send(setup.chat(BETA)));
    soon(async {
        while setup.runtime.unloads().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    let going = send(preview(json!({"model": ALPHA}))).await.2;
    assert_eq!(going["loaded"], false, "{going}");
    setup.runtime.lets_unload.send_replace(true);
    ok(waits.await.unwrap());
    setup.pumas.shut_down().await;
}

#[tokio::test]
async fn an_idle_model_is_unloaded_when_the_owner_set_a_time() {
    let setup = Setup::on().await;
    ok(send(setup.chat(ALPHA)).await);
    setup
        .settings(|settings| settings["unload_idle_seconds"] = json!(1))
        .await;
    let queue = setup
        .until(|queue| queue["changes"][0]["change"] == "unloaded")
        .await;
    assert_eq!(
        queue["changes"][0]["reason"],
        "no request used it for a while"
    );
    assert_eq!(setup.runtime.unloads(), [ALPHA]);
    // It is loaded again when it is asked for.
    ok(send(setup.chat(ALPHA)).await);
    setup.pumas.shut_down().await;
}

fn row<'a>(queue: &'a Value, model: &str) -> Option<&'a Value> {
    let mut rows = queue["loaded"].as_array().unwrap().iter();
    rows.find(|row| row["model_id"] == model)
}

/// The Requests page reads what is served, and shows it only after a model was
/// loaded.
#[tokio::test]
async fn a_look_from_before_a_load_does_not_make_the_model_the_owners() {
    let setup = Setup::with_room_for_one().await;
    let shown = setup
        .looks_before(async || ok(send(setup.chat(ALPHA)).await))
        .await;
    // It is still the scheduler's, so it makes room.
    ok(send(setup.chat(BETA)).await);
    assert_eq!(setup.runtime.unloads(), [ALPHA]);
    let shown = row(&shown, ALPHA).cloned().unwrap();
    assert_eq!(shown["by_scheduler"], true, "{shown}");
    setup.pumas.shut_down().await;
}

#[tokio::test]
async fn a_look_from_before_an_unload_does_not_bring_the_model_back() {
    let setup = Setup::with_room_for_one().await;
    ok(send(setup.chat(ALPHA)).await);
    let shown = setup
        .looks_before(async || ok(send(setup.chat(BETA)).await))
        .await;
    // The other one is still the scheduler's, so it makes room again.
    ok(send(setup.chat(ALPHA)).await);
    assert_eq!(setup.runtime.unloads(), [ALPHA, BETA]);
    assert_eq!(row(&shown, ALPHA), None);
    let shown = row(&shown, BETA).cloned().unwrap();
    assert_eq!(shown["by_scheduler"], true, "{shown}");
    setup.pumas.shut_down().await;
}

/// An app that needs the model for a shorter time after all lets go of it then,
/// and a key that may no longer have it loaded at once.
#[tokio::test]
async fn a_lease_ends_early_when_it_is_shortened_or_its_key_loses_the_leave() {
    let setup = Setup::with_room_for_one().await;
    let lease = |seconds: u32| {
        let lease = setup.request(Method::POST, "/scheduler/leases");
        lease.json(&json!({"model": ALPHA, "seconds": seconds}))
    };
    ok(send(setup.chat(ALPHA)).await);
    ok(send(lease(600)).await);
    let waits = tokio::spawn(send(setup.chat(BETA)));
    setup.until_waiting(1).await;
    ok(send(lease(1)).await);
    ok(soon(waits).await.unwrap());

    ok(send(setup.chat(ALPHA)).await);
    let key = setup.key(&[ALPHA], true).await;
    ok(send(lease(600).bearer_auth(&key)).await);
    assert_eq!(leases(&setup).await, 1);
    let id = setup.state().await["keys_that_load"][0].clone();
    let params = json!({"key_id": id, "may_load": false});
    setup.pumas.rpc("set_key_may_load", params).await;
    assert_eq!(leases(&setup).await, 0);
    // It does not get them back with the leave.
    let scheduler = setup.scheduler();
    let its = id.as_str().unwrap().to_owned();
    let held = || scheduler.core().rules.status(0).leases.len();
    scheduler.set_key_may_load(its.clone(), true).unwrap();
    ok(send(lease(600).bearer_auth(&key)).await);
    assert_eq!(held(), 1);
    scheduler.set_key_may_load(its.clone(), false).unwrap();
    scheduler.set_key_may_load(its, true).unwrap();
    assert_eq!(held(), 0);
    // It loses them when it may no longer use the model, or is revoked, also while
    // nobody waits and the driver sleeps.
    let principal = Principal::EndpointKey(id.as_str().unwrap().to_owned());
    for revoked in [false, true] {
        let grant = GrantRequest::new(principal.clone(), one(ALPHA));
        let grant = setup.pumas.policy.set_grant(grant).unwrap();
        ok(send(lease(600).bearer_auth(&key)).await);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(held(), 1);
        match revoked {
            true => {
                let params = json!({"key_id": id});
                setup.pumas.rpc("revoke_endpoint_key", params).await;
            }
            false => {
                setup.pumas.policy.remove_grant(&grant.id).unwrap();
            }
        }
        soon(async {
            while held() > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
    }
    ok(soon(send(setup.chat(BETA))).await);
    setup.pumas.shut_down().await;
}

async fn leases(setup: &Setup) -> usize {
    let state = setup.state().await;
    state["queue"]["leases"].as_array().unwrap().len()
}

/// The scheduler's model that went, and that somebody else loaded, while nobody
/// waited.
#[tokio::test]
async fn a_model_that_went_and_came_back_is_not_the_schedulers() {
    let setup = Setup::with_room_for_one().await;
    ok(send(setup.chat(ALPHA)).await);
    let state = lock(&setup.scheduler().0.state).upgrade().unwrap();
    let served = state.api.get_serving_status().await.unwrap().snapshot;
    let mut served = served.served_models.into_iter();
    let served = served.find(|model| model.model_id == ALPHA).unwrap();
    setup.unload(ALPHA).await;
    soon(async {
        while setup.scheduler().core().rules.holds_any() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    // Not through Pumas' own start, which would tell the scheduler.
    crate::handlers::serve(&state, plan::request_of(&served, None))
        .await
        .unwrap();
    let got = send(setup.chat(BETA)).await;
    assert_eq!(got.code(), "model_does_not_fit", "{}", got.2);
    assert_eq!(setup.runtime.unloads(), [ALPHA], "only by hand");
    drop(state);
    setup.pumas.shut_down().await;
}

/// The owner stops the model and starts it again, just when the scheduler is
/// about to unload it.
#[tokio::test]
async fn an_unload_does_not_stop_a_load_of_the_owner() {
    let setup = Setup::with_room_for_one().await;
    ok(send(setup.chat(ALPHA)).await);
    let gate = &setup.scheduler().0.unloads;
    gate.closed.send_replace(true);
    let waits = tokio::spawn(send(setup.chat(BETA)));
    let mut held = gate.held.subscribe();
    soon(held.wait_for(|held| *held > 0)).await.unwrap();
    setup.unload(ALPHA).await;
    setup.runtime.holds_loads(true);
    let goes_on = async {
        soon(async {
            while setup.runtime.loads().len() < 2 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        gate.closed.send_replace(false);
        tokio::time::sleep(Duration::from_millis(300)).await;
        setup.runtime.holds_loads(false);
    };
    let (started, ()) = tokio::join!(setup.start(ALPHA, "router"), goes_on);
    assert_eq!(started["loaded"], true, "{started}");
    let refused = waits.await.unwrap();
    assert_eq!(refused.code(), "model_does_not_fit", "{}", refused.2);
    assert_eq!(setup.runtime.unloads(), [ALPHA], "only by hand");
    let queue = setup.state().await["queue"].clone();
    assert_eq!(row(&queue, ALPHA).unwrap()["kept"], "started_by_owner");
    let changes = queue["changes"].as_array().unwrap();
    let unloaded = changes.iter().any(|change| change["change"] == "unloaded");
    assert!(!unloaded, "it was not Pumas: {queue}");
    setup.pumas.shut_down().await;
}

/// Those who could not have the model loaded again are not turned away while
/// its runtime may yet refuse to unload it.
#[tokio::test]
async fn a_model_that_stays_after_all_answers_those_who_cannot_load_it() {
    let setup = Setup::with_room_for_one().await;
    ok(send(setup.chat(ALPHA)).await);
    let key = setup.key(&[ALPHA], false).await;
    setup.runtime.lets_unload.send_replace(false);
    setup.runtime.keeps_loading.send_replace(true);
    let waits = tokio::spawn(send(setup.chat(BETA)));
    soon(async {
        while setup.runtime.unloads().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    let with_key = tokio::spawn(send(setup.chat(ALPHA).bearer_auth(&key)));
    // One that wants no wait is answered now, and one that waits a second then.
    let never = send(setup.chat(ALPHA).header(LOAD_HEADER, "never")).await;
    assert_eq!(never.0, StatusCode::NOT_FOUND, "{}", never.2);
    let short = setup.chat(ALPHA).header(MAX_WAIT_HEADER, "1");
    let short = send(short.bearer_auth(&key)).await;
    assert_eq!(short.code(), "access_denied", "{}", short.2);
    assert!(!with_key.is_finished());
    setup.runtime.lets_unload.send_replace(true);
    ok(with_key.await.unwrap());
    waits.await.unwrap();
    assert_eq!(setup.runtime.loads(), [ALPHA]);
    setup.pumas.shut_down().await;
}

/// On, with memory for one model, and where the files of each are.
async fn with_files() -> (Setup, std::path::PathBuf) {
    let mut root = std::path::PathBuf::new();
    let setup = Setup::prepared(async |api| {
        root = api.model_library().library_root().to_path_buf();
    })
    .await;
    setup.set(json!({"enabled": true})).await;
    (setup.room_for_one(), root)
}

/// The model's file is on a drive that is not there. No moment in between has
/// neither the file nor the link: a model without a file is another matter.
fn drive_goes(library: &std::path::Path, model: &str) {
    let file = library.join(model).join("model.gguf");
    #[cfg(unix)]
    {
        let drive = library.join("no such drive/.pumas-volume/library");
        let link = library.join("link to the drive");
        std::os::unix::fs::symlink(drive.join(model).join("model.gguf"), &link).unwrap();
        std::fs::rename(link, file).unwrap();
    }
    #[cfg(not(unix))]
    std::fs::remove_file(file).unwrap();
}

fn told_of_the_drive(got: &Got) {
    assert_eq!(got.code(), "capability_unavailable", "{}", got.2);
    let reason = got.reason();
    assert!(reason.contains("cannot be loaded"), "{reason}");
    if cfg!(unix) {
        assert!(reason.contains("no such drive"), "{reason}");
    }
}

/// The drive of a loaded model goes, before the request for it arrives or while
/// it waits to have the model loaded again, and the model is being unloaded.
async fn drive_goes_during_the_unload(idle: bool, stays: bool, queued: bool) {
    let (setup, library) = with_files().await;
    ok(send(setup.chat(ALPHA)).await);
    setup.runtime.lets_unload.send_replace(false);
    setup.runtime.keeps_loading.send_replace(stays);
    let other = if idle {
        let after = |settings: &mut Value| settings["unload_idle_seconds"] = json!(1);
        setup.settings(after).await;
        None
    } else {
        Some(tokio::spawn(send(setup.chat(BETA))))
    };
    soon(async {
        while setup.runtime.unloads().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    if !queued {
        drive_goes(&library, ALPHA);
        // Nobody waits longer than it wants to.
        let never = send(setup.chat(ALPHA).header(LOAD_HEADER, "never")).await;
        assert_eq!(never.0, StatusCode::NOT_FOUND, "{}", never.2);
        told_of_the_drive(&send(setup.chat(ALPHA).header(MAX_WAIT_HEADER, "1")).await);
    }
    let asked = tokio::spawn(send(setup.chat(ALPHA)));
    if queued {
        setup.until_waiting(1 + usize::from(!idle)).await;
        drive_goes(&library, ALPHA);
    } else {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let queue = setup.state().await["queue"].clone();
        let waiting = queue["waiting"].as_array().unwrap().len();
        assert_eq!(waiting, usize::from(!idle), "it takes no place");
    }
    assert!(!asked.is_finished());
    setup.runtime.lets_unload.send_replace(true);
    // Its own time would be ten minutes.
    let got = soon(asked).await.unwrap();
    match stays {
        true => ok(got),
        false => told_of_the_drive(&got),
    }
    if let Some(other) = other {
        let other = soon(other).await.unwrap();
        match stays {
            true => assert_eq!(other.code(), "model_does_not_fit", "{}", other.2),
            false => ok(other),
        }
    }
    let loads = setup.runtime.loads();
    assert_eq!(loads.iter().filter(|model| *model == ALPHA).count(), 1);
    setup.pumas.shut_down().await;
}

#[tokio::test]
async fn a_model_that_stays_answers_although_its_drive_is_away() {
    for idle in [false, true] {
        for queued in [false, true] {
            drive_goes_during_the_unload(idle, true, queued).await;
        }
    }
}

#[tokio::test]
async fn a_model_that_went_with_its_drive_away_is_refused_soon() {
    for idle in [false, true] {
        for queued in [false, true] {
            drive_goes_during_the_unload(idle, false, queued).await;
        }
    }
}

/// It is not being unloaded yet, but takes nobody, because it makes way.
#[tokio::test]
async fn a_model_that_makes_way_with_its_drive_away_may_stay() {
    for end in ["stays", "goes", "is stopped by the owner"] {
        let (setup, library) = with_files().await;
        setup.runtime.lets_answer.send_replace(false);
        let first = tokio::spawn(send(setup.chat(ALPHA)));
        setup
            .until(|queue| row(queue, ALPHA).is_some_and(|row| row["requests"] == 1))
            .await;
        let urgent = setup.chat(BETA).header(PRIORITY_HEADER, "interactive");
        let urgent = tokio::spawn(send(urgent));
        setup.until_it_makes_way(ALPHA).await;
        drive_goes(&library, ALPHA);
        let asked = tokio::spawn(send(setup.chat(ALPHA)));
        setup.until_waiting(2).await;
        match end {
            // Whoever needed the memory leaves.
            "stays" => {
                urgent.abort();
                setup.until_waiting(0).await;
            }
            "goes" => {}
            _ => {
                let answers = async {
                    until_unload_waits(&setup, 1, false).await;
                    setup.runtime.lets_answer.send_replace(true);
                };
                tokio::join!(setup.unload(ALPHA), answers);
            }
        }
        setup.runtime.lets_answer.send_replace(true);
        ok(soon(first).await.unwrap());
        let got = soon(asked).await.unwrap();
        match end {
            "stays" => ok(got),
            _ => {
                told_of_the_drive(&got);
                ok(soon(urgent).await.unwrap());
            }
        }
        setup.pumas.shut_down().await;
    }
}

/// Nothing tells of the drive, and the model that is in the way stays in use.
#[tokio::test]
async fn nobody_waits_for_a_model_whose_drive_goes_meanwhile() {
    let (setup, library) = with_files().await;
    setup.runtime.lets_answer.send_replace(false);
    let runs = tokio::spawn(send(setup.chat(ALPHA)));
    setup
        .until(|queue| row(queue, ALPHA).is_some_and(|row| row["requests"] == 1))
        .await;
    let waits = tokio::spawn(send(setup.chat(BETA)));
    setup.until_waiting(1).await;
    drive_goes(&library, BETA);
    told_of_the_drive(&soon(waits).await.unwrap());
    setup.runtime.lets_answer.send_replace(true);
    ok(runs.await.unwrap());
    assert_eq!(setup.runtime.loads(), [ALPHA]);
    setup.pumas.shut_down().await;
}

/// The drive goes after the files were found and before the rest is looked at,
/// for a model that ran before and for one that never did.
#[tokio::test]
async fn a_drive_that_goes_between_two_looks_at_the_model_is_named() {
    for ran in [false, true] {
        let (setup, library) = with_files().await;
        if ran {
            ok(send(setup.chat(BETA)).await);
            setup.unload(BETA).await;
        }
        let drives = setup.scheduler().reads().drives.clone();
        let of = Of::Model(BETA.into());
        let before = drives.ended(&of);
        drives.hang(std::slice::from_ref(&of));
        let asked = tokio::spawn(send(setup.chat(BETA)));
        // It has found the files, and nobody was told yet.
        soon(async {
            while drives.ended(&of) == before {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        drive_goes(&library, BETA);
        drives.hang(&[]);
        told_of_the_drive(&soon(asked).await.unwrap());
        setup.pumas.shut_down().await;
    }
}

/// A profile that is started with the model is a start of the model.
#[tokio::test]
async fn a_model_the_owner_starts_with_its_profile_is_the_owners() {
    let setup = Setup::with_room_for_one().await;
    ok(send(setup.chat(ALPHA)).await);
    let launch = json!({"profile_id": "router", "model_id": ALPHA});
    // Pumas does not run this profile, so it cannot start it.
    setup.pumas.rpc("launch_runtime_profile", launch).await;
    let queue = setup.state().await["queue"].clone();
    assert_eq!(row(&queue, ALPHA).unwrap()["kept"], "started_by_owner");
    setup.pumas.shut_down().await;
}

/// What trellis.cpp's restart after a generation does: the model's row goes and
/// comes back, and the owner did neither.
#[tokio::test]
async fn a_model_whose_runtime_restarts_stays_the_schedulers() {
    let setup = Setup::with_room_for_one().await;
    ok(send(setup.chat(ALPHA)).await);
    let state = lock(&setup.scheduler().0.state).upgrade().unwrap();
    let served = state.api.get_serving_status().await.unwrap().snapshot;
    let mut served = served.served_models.into_iter();
    let served = served.find(|model| model.model_id == ALPHA).unwrap();
    let mark = state
        .trellis_runtimes
        .mark_restarting(ALPHA, &served.profile_id);
    setup.unload(ALPHA).await;
    // Another request makes the driver look, and waits: the memory it sees free
    // is that of the model that comes back.
    let waits = tokio::spawn(send(setup.chat(BETA)));
    setup.until_waiting(1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(setup.runtime.loads(), [ALPHA]);
    crate::handlers::serve(&state, plan::request_of(&served, None))
        .await
        .unwrap();
    drop(mark);
    state.request_scheduler.look_again();
    ok(waits.await.unwrap());
    assert_eq!(setup.runtime.unloads(), [ALPHA, ALPHA], "and not refused");
    drop(state);
    setup.pumas.shut_down().await;
}

/// Whoever sends many requests under many names has one turn like the others.
#[tokio::test]
async fn turns_go_to_callers_and_not_to_the_apps_they_name() {
    let setup = Setup::on().await;
    let greedy = setup.key(&[ALPHA, BETA], true).await;
    let modest = setup.key(&[ALPHA, BETA], true).await;
    // It had a turn, under a name that it does not use again.
    ok(send(
        setup
            .chat(ALPHA)
            .bearer_auth(&greedy)
            .header("x-pumas-app", "Zero"),
    )
    .await);
    setup.runtime.holds_loads(true);
    let mut waits = Vec::new();
    for app in ["One", "Two", "Three"] {
        let request = setup.chat(BETA).bearer_auth(&greedy);
        waits.push(tokio::spawn(send(request.header("x-pumas-app", app))));
        setup.until_waiting(waits.len()).await;
    }
    waits.push(tokio::spawn(send(setup.chat(BETA).bearer_auth(&modest))));
    let queue = setup.until_waiting(4).await;
    let waiting = queue["waiting"].as_array().unwrap().iter();
    let apps: Vec<_> = waiting.map(|row| row["app"].as_str()).collect();
    assert_eq!(apps, [None, Some("One"), Some("Two"), Some("Three")]);
    setup.runtime.holds_loads(false);
    for wait in waits {
        ok(wait.await.unwrap());
    }
    setup.pumas.shut_down().await;
}

/// The owner's leave decides, whatever the key asks for, and also for a request
/// that waits already.
#[tokio::test]
async fn a_key_goes_first_only_while_the_owner_allows_it() {
    let setup = Setup::on().await;
    let key = setup.key(&[BETA], true).await;
    let id = setup.state().await["keys_that_load"][0].clone();
    let allow = async |may: bool| {
        let change = json!({"key_id": id, "may_be_interactive": may});
        let answer = setup.pumas.rpc("set_key_may_be_interactive", change);
        assert_eq!(answer.await["success"], true);
    };
    let callers = |queue: &Value| -> Vec<String> {
        let waiting = queue["waiting"].as_array().unwrap().iter();
        waiting
            .map(|row| {
                row["caller"]
                    .as_str()
                    .unwrap()
                    .split(':')
                    .next()
                    .unwrap()
                    .into()
            })
            .collect()
    };
    let urgent = || {
        let request = setup.chat(BETA).bearer_auth(&key);
        send(request.header(PRIORITY_HEADER, "interactive"))
    };
    setup.runtime.holds_loads(true);
    let first = tokio::spawn(send(setup.chat(ALPHA)));
    setup.until_waiting(1).await;
    let without = tokio::spawn(urgent());
    let queue = setup.until_waiting(2).await;
    assert_eq!(callers(&queue), ["owner", "endpoint_key"]);
    allow(true).await;
    let with = tokio::spawn(urgent());
    let queue = setup.until_waiting(3).await;
    assert_eq!(callers(&queue), ["endpoint_key", "owner", "endpoint_key"]);
    allow(false).await;
    let queue = setup.state().await["queue"].clone();
    assert_eq!(callers(&queue), ["owner", "endpoint_key", "endpoint_key"]);
    // It counts for new requests only, and the answer names what was used.
    allow(true).await;
    setup.runtime.holds_loads(false);
    ok(first.await.unwrap());
    for got in [without.await.unwrap(), with.await.unwrap()] {
        assert_eq!(got.header(PRIORITY_HEADER), Some("normal"));
        ok(got);
    }
    // What nobody uses is not told either.
    setup.set(json!({"enabled": false})).await;
    let got = urgent().await;
    assert_eq!(got.header(PRIORITY_HEADER), None);
    ok(got);
    setup.pumas.shut_down().await;
}

/// One drive gives no answer. That is the business of its own model only, and is
/// not tried again and again.
#[tokio::test]
async fn a_drive_that_hangs_holds_up_only_its_own_model() {
    let setup = Setup::prepared(async |api| add_model(api, GAMMA)).await;
    setup.set(json!({"enabled": true})).await;
    let drives = setup.scheduler().reads().drives.clone();
    let of = Of::Model(BETA.into());
    setup.runtime.holds_loads(true);
    let first = tokio::spawn(send(setup.chat(ALPHA)));
    setup.runtime.until_asked().await;
    let began = std::time::Instant::now();
    let queued = tokio::spawn(send(setup.chat(BETA).header(MAX_WAIT_HEADER, "14")));
    setup.until_waiting(2).await;
    // Its first check is over by then.
    tokio::time::sleep(Duration::from_millis(500)).await;
    drives.hang(std::slice::from_ref(&of));
    let before = drives.began(&of);
    // It is asked again and gets no answer.
    soon(async {
        while drives.began(&of) == before {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;

    // The end of a load is taken in at once.
    let ended = std::time::Instant::now();
    setup.runtime.holds_loads(false);
    ok(soon(first).await.unwrap());
    assert!(
        ended.elapsed() < Duration::from_millis(1500),
        "{:?}",
        ended.elapsed()
    );
    // Another model is loaded and answers.
    ok(soon(send(setup.chat(GAMMA))).await);
    assert_eq!(setup.runtime.loads(), [ALPHA, GAMMA]);
    let queue = setup.until_waiting(1).await;
    let reason = queue["waiting"][0]["reason"].as_str().unwrap();
    assert!(reason.contains("gets no answer"), "{reason}");
    // So does the list of models, and a request for the model itself ends in time.
    let listed = soon(send(setup.request(Method::GET, "/v1/models"))).await;
    ok(listed);
    let asked = std::time::Instant::now();
    let late = soon(send(setup.chat(BETA).header(MAX_WAIT_HEADER, "3"))).await;
    assert_eq!(late.code(), "wait_expired", "{}", late.2);
    assert!(
        (2900..4500).contains(&asked.elapsed().as_millis()),
        "{:?}",
        asked.elapsed()
    );
    let late = soon(queued).await.unwrap();
    assert_eq!(late.code(), "wait_expired", "{}", late.2);
    assert!(
        (13_900..15_500).contains(&began.elapsed().as_millis()),
        "{:?}",
        began.elapsed()
    );
    assert_eq!(drives.began(&of), before + 1, "however long it lasts");

    // It is as before once the drive answers.
    drives.hang(&[]);
    ok(soon(send(setup.chat(BETA))).await);
    setup.pumas.shut_down().await;
}

/// A drive that takes its time is no drive that hangs.
#[tokio::test]
async fn a_slow_drive_does_not_keep_a_model_from_being_loaded() {
    let setup = Setup::with_room_for_one().await;
    ok(send(setup.chat(ALPHA)).await);
    let drives = setup.scheduler().reads().drives.clone();
    // Each question is two reads, so it is silent for a while.
    *lock(&drives.takes) = Duration::from_millis(1100);
    ok(send_within(Duration::from_secs(60), setup.chat(BETA)).await);
    assert_eq!(setup.runtime.unloads(), [ALPHA]);
    setup.pumas.shut_down().await;
}

/// The drive hangs just when another model is to be unloaded. That is given up
/// once, and not tried again and again, and then the other models go on.
#[tokio::test]
async fn a_drive_that_hangs_before_an_unload_holds_the_others_up_once() {
    let setup = Setup::prepared(async |api| add_model(api, GAMMA)).await;
    setup.set(json!({"enabled": true})).await;
    let setup = setup.room_for_one();
    ok(send(setup.chat(ALPHA)).await);
    let drives = setup.scheduler().reads().drives.clone();
    let takes = |time| *lock(&drives.takes) = Duration::from_millis(time);
    // Long enough to see that the check runs.
    takes(400);
    let hangs = tokio::spawn(send_within(Duration::from_secs(60), setup.chat(BETA)));
    let ended = soon(async {
        loop {
            {
                let core = setup.scheduler().core();
                if core.unloading.is_some() {
                    return core.ended;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    drives.hang(&[Of::Model(BETA.into())]);
    takes(0);
    ok(send_within(Duration::from_secs(30), setup.chat(GAMMA)).await);
    assert_eq!(setup.runtime.unloads(), [ALPHA]);
    assert_eq!(setup.runtime.loads(), [ALPHA, GAMMA]);
    let ended = setup.scheduler().core().ended - ended;
    assert!(ended <= 3, "given up, unloaded and loaded, not {ended}");
    drives.hang(&[]);
    ok(hangs.await.unwrap());
    setup.pumas.shut_down().await;
}

/// An answer from before a load ended is asked for anew and refuses nobody.
#[tokio::test]
async fn an_answer_from_before_a_load_ended_refuses_nobody() {
    let (setup, library) = with_files().await;
    let drives = setup.scheduler().reads().drives.clone();
    let of = Of::Model(BETA.into());
    setup.runtime.holds_loads(true);
    let first = tokio::spawn(send(setup.chat(ALPHA)));
    setup.runtime.until_asked().await;
    let queued = tokio::spawn(send(setup.chat(BETA)));
    setup.until_waiting(2).await;
    // Its first check is over by then.
    tokio::time::sleep(Duration::from_millis(500)).await;
    drives.hang(std::slice::from_ref(&of));
    let before = drives.began(&of);
    let file = library.join(BETA).join("model.gguf");
    let saved = std::fs::read(&file).unwrap();
    drive_goes(&library, BETA);
    soon(async {
        while drives.began(&of) == before {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // It has read by now that they are gone.
        tokio::time::sleep(Duration::from_millis(300)).await;
    })
    .await;
    // It is back before the answer comes.
    let _ = std::fs::remove_file(&file);
    std::fs::write(&file, saved).unwrap();
    setup.runtime.holds_loads(false);
    ok(soon(first).await.unwrap());
    tokio::time::sleep(Duration::from_millis(300)).await;
    drives.hang(&[]);
    ok(soon(queued).await.unwrap());
    setup.pumas.shut_down().await;
}

/// A scheduler without a driver, to see what one would do. A request waits for a
/// model whose profile is taken by another one.
fn without_a_driver() -> (
    RequestScheduler,
    pumas_scheduler::RequestId,
    tokio::sync::oneshot::Receiver<Answer>,
) {
    let root = tempfile::TempDir::new().unwrap();
    let scheduler = RequestScheduler::open(root.path());
    let key = ServingKey::new(BETA, "router");
    let (id, answered) = {
        let mut core = scheduler.core();
        let mut request = request_of(BETA);
        request.plan.takes_whole_profile = true;
        let id = core.rules.arrive(0, request).unwrap();
        let taken = pumas_scheduler::LoadedModel {
            leaves: false,
            key: ServingKey::new(ALPHA, "router"),
            takes_whole_profile: true,
            holds: Needs::default(),
        };
        core.rules.observe(
            0,
            pumas_scheduler::Observation {
                loaded: vec![taken],
                ..Default::default()
            },
        );
        let (answer, answered) = tokio::sync::oneshot::channel();
        let start = serde_json::from_value(json!({"model_id": BETA, "config": {
            "provider": "llama_cpp", "profile_id": "router", "device_mode": "cpu",
            "keep_loaded": true}}));
        core.waiters.insert(
            id,
            Waiter {
                who: Who::Owner,
                operation: Vec::new(),
                group: None,
                key,
                start: start.unwrap(),
                profile_is_free: true,
                endpoint: None,
                loaded: false,
                priority: Priority::Normal,
                answer,
            },
        );
        (id, answered)
    };
    (scheduler, id, answered)
}

/// The same for another way to load a model, once another one took the runtime
/// profile that Pumas chose.
#[tokio::test]
async fn another_way_to_load_a_model_is_looked_for_once_while_its_drive_hangs() {
    let setup = Setup::on().await;
    let state = lock(&setup.scheduler().0.state).upgrade().unwrap();
    let drives = setup.scheduler().reads().drives.clone();
    let of = Of::Model(BETA.into());
    drives.hang(std::slice::from_ref(&of));
    let (scheduler, id, _answered) = without_a_driver();
    let free = pumas_scheduler::Memory::default();
    let waits_for = || {
        let status = scheduler.core().rules.status(scheduler.now());
        status.waiting[0].waiting_for.clone()
    };
    let mut questions = super::driver::Questions::default();
    for _ in 0..3 {
        // However often it is due.
        questions.next = 0;
        questions.go_on(&scheduler, &state);
        {
            let mut core = scheduler.core();
            core.rules.memory_sampled(free);
            let now = scheduler.now();
            assert_eq!(core.rules.decide(now), [], "it is not known yet");
        }
        tokio::time::sleep(Duration::from_millis(1100)).await;
    }
    questions.go_on(&scheduler, &state);
    assert_eq!(waits_for(), WaitingFor::NoAnswer);
    assert_eq!(drives.began(&of), 1, "one read, for both questions");
    drives.hang(&[]);
    for _ in 0..2 {
        let reply = soon(questions.running.join_next()).await.unwrap().unwrap();
        questions.answered(&state, &scheduler, reply);
    }
    questions.go_on(&scheduler, &state);
    assert_ne!(waits_for(), WaitingFor::NoAnswer);
    assert!(scheduler.core().waiters.contains_key(&id));
    drop(state);
    setup.pumas.shut_down().await;
}

/// The only profile for a model is taken. That is the answer, and it is not asked
/// again at once, or nothing would ever be unloaded for the model.
#[tokio::test]
async fn that_there_is_no_other_way_to_load_a_model_is_an_answer() {
    use super::driver::{Question, Questions, Reply};
    let setup = Setup::on().await;
    let state = lock(&setup.scheduler().0.state).upgrade().unwrap();
    setup
        .scheduler()
        .reads()
        .drives
        .hang(&[Of::Model(BETA.into())]);
    let (scheduler, id, _answered) = without_a_driver();
    let mut questions = Questions::default();
    questions.go_on(&scheduler, &state);
    assert_eq!(
        questions.running.len(),
        2,
        "that, and whether it can be loaded"
    );
    let (key, start, round) = {
        let core = scheduler.core();
        let waiter = &core.waiters[&id];
        (waiter.key.clone(), waiter.start.clone(), core.round)
    };
    let mut plan = request_of(BETA).plan;
    (plan.key, plan.takes_whole_profile) = (key.clone(), true);
    let same = Reply::Elsewhere(Some(Box::new((plan, start))));
    let replies = [
        (Question::Elsewhere(key.clone()), round, same),
        (Question::Loadable(key), round, Reply::Loadable(None)),
    ];
    for reply in replies {
        questions.answered(&state, &scheduler, reply);
    }
    questions.go_on(&scheduler, &state);
    assert_eq!(questions.running.len(), 2, "nothing is asked again");
    assert_eq!(scheduler.core().rules.crowded_out(), [id]);
    drop(state);
    setup.scheduler().reads().drives.hang(&[]);
    setup.pumas.shut_down().await;
}

/// A graphics driver that hangs is asked once, and then the runtime decides
/// whether a model fits.
#[tokio::test]
async fn a_graphics_driver_that_hangs_is_waited_for_once() {
    let setup = Setup::on().await;
    let drives = setup.scheduler().reads().drives.clone();
    drives.hang(&[Of::Memory]);
    let asked = std::time::Instant::now();
    ok(soon(send(setup.chat(ALPHA))).await);
    let once = asked.elapsed();
    assert!(once >= Duration::from_secs(9), "{once:?}");
    let asked = std::time::Instant::now();
    ok(soon(send(setup.chat(BETA))).await);
    assert!(
        asked.elapsed() < Duration::from_secs(4),
        "{:?}",
        asked.elapsed()
    );
    assert_eq!(drives.began(&Of::Memory), 1);
    drives.hang(&[]);
    setup.pumas.shut_down().await;
}

/// The same for what the owner started and Pumas may unload.
#[tokio::test]
async fn nothing_that_hangs_is_read_twice() {
    let setup = Setup::with_room_for_one().await;
    // These run elsewhere, where they cannot be unloaded.
    for other in ["llm/acme/writer", "embedding/acme/vectors"] {
        let pin = json!({"model_id": other, "pinned": true});
        setup.pumas.rpc("set_model_pinned", pin).await;
    }
    setup
        .settings(|settings| settings["unload_all"] = json!(true))
        .await;
    assert_eq!(setup.start(ALPHA, "router").await["loaded"], true);
    let drives = setup.scheduler().reads().drives.clone();
    let of = Of::Model(ALPHA.into());
    drives.hang(std::slice::from_ref(&of));
    let before = drives.began(&of);
    // What it holds is not known, so nothing is refused for want of memory yet.
    let waits = tokio::spawn(send(setup.chat(BETA).header(MAX_WAIT_HEADER, "4")));
    setup.until_waiting(1).await;
    // Others go on: this one is loaded.
    ok(soon(send(setup.chat(ALPHA))).await);
    let got = soon(waits).await.unwrap();
    assert_eq!(got.code(), "wait_expired", "{}", got.2);
    assert_eq!(drives.began(&of), before + 1);
    drives.hang(&[]);
    tokio::time::sleep(Duration::from_millis(300)).await;
    // Known now, it is not read again for each look.
    let known = drives.began(&of);
    for _ in 0..5 {
        setup.state().await;
    }
    assert_eq!(drives.began(&of), known);
    ok(soon(send(setup.chat(BETA))).await);
    assert_eq!(setup.runtime.unloads(), [ALPHA]);
    setup.pumas.shut_down().await;
}

/// Its name means the loaded model, also while that takes nobody, and not
/// another one that went by it before.
#[tokio::test]
async fn a_name_means_the_loaded_model_while_it_makes_way() {
    let setup = Setup::with_room_for_one().await;
    let quick = |model: &str| {
        let config = json!({"provider": "llama_cpp", "profile_id": "router",
            "device_mode": "cpu", "keep_loaded": true, "model_alias": "quick"});
        json!({"model_id": model, "config": config})
    };
    let ran = async |model: &str| {
        let run = serde_json::from_value(quick(model)).unwrap();
        let scheduler = setup.scheduler();
        scheduler.record_run(run, Duration::from_secs(1)).await;
    };
    ran(ALPHA).await;
    ok(send(setup.chat("quick")).await);
    ran("llm/acme/writer").await;
    // How it was started is forgotten too.
    let forget = json!({"model_id": ALPHA, "profile_id": "router"});
    setup.pumas.rpc("forget_model_run", forget).await;
    setup.runtime.lets_answer.send_replace(false);
    let first = tokio::spawn(send(setup.chat("quick")));
    setup
        .until(|queue| row(queue, ALPHA).is_some_and(|row| row["requests"] == 1))
        .await;
    let urgent = setup.chat(BETA).header(PRIORITY_HEADER, "interactive");
    let urgent = tokio::spawn(send(urgent));
    setup.until_it_makes_way(ALPHA).await;
    let named = tokio::spawn(send(setup.chat("quick")));
    let queue = setup.until_waiting(2).await;
    assert_eq!(queue["waiting"][1]["model_id"], ALPHA);
    setup.runtime.lets_answer.send_replace(true);
    for got in [first, urgent, named] {
        ok(got.await.unwrap());
    }
    assert_eq!(setup.runtime.loads(), [ALPHA, BETA, ALPHA]);
    setup.pumas.shut_down().await;
}

/// The model in use makes way for the one that matters more, and then for
/// whom it held back.
#[tokio::test]
async fn a_request_that_matters_more_gets_its_model_first() {
    let setup = Setup::with_room_for_one().await;
    let key = setup.key(&[ALPHA, BETA], true).await;
    setup.runtime.lets_answer.send_replace(false);
    let first = tokio::spawn(send(setup.chat(ALPHA)));
    let in_use = |queue: &Value| {
        let rows = queue["loaded"].as_array().unwrap();
        (rows.iter()).any(|row| row["model_id"] == ALPHA && row["requests"] == 1)
    };
    setup.until(in_use).await;
    let urgent = setup.chat(BETA).header(PRIORITY_HEADER, "interactive");
    let urgent = tokio::spawn(send(urgent));
    setup.until_it_makes_way(ALPHA).await;
    let normal = setup.chat(ALPHA).bearer_auth(&key);
    let normal = normal.header(PRIORITY_HEADER, "interactive");
    let normal = tokio::spawn(send(normal));
    let queue = setup.until_waiting(2).await;
    assert_eq!(queue["waiting"][0]["model_id"], BETA);
    assert_eq!(queue["waiting"][0]["priority"], "interactive");
    // A key does not go first without the owner's leave.
    assert_eq!(queue["waiting"][1]["priority"], "normal");
    let reason = queue["waiting"][1]["reason"].as_str().unwrap();
    assert_eq!(reason, format!("its model makes way for {BETA} first"));
    let other = setup.key(&[ALPHA], false).await;
    let refused = send(setup.chat(ALPHA).bearer_auth(&other)).await;
    assert_eq!(refused.code(), "access_denied", "{}", refused.2);
    let reason = refused.reason();
    assert!(reason.contains("making way for another model"), "{reason}");
    setup.runtime.lets_answer.send_replace(true);
    ok(first.await.unwrap());
    let (urgent, normal) = (urgent.await.unwrap(), normal.await.unwrap());
    assert_eq!(urgent.header(PRIORITY_HEADER), Some("interactive"));
    assert_eq!(normal.header(PRIORITY_HEADER), Some("normal"));
    ok(urgent);
    ok(normal);
    assert_eq!(setup.runtime.loads(), [ALPHA, BETA, ALPHA]);
    setup.pumas.shut_down().await;
}

fn app(setup: &Setup) -> Arc<AppState> {
    lock(&setup.scheduler().0.state).upgrade().unwrap()
}

/// What the list says of the model.
async fn state_of(setup: &Setup, model: &str) -> Option<ServedModelLoadState> {
    let served = app(setup).api.get_serving_status().await.unwrap();
    let mut served = served.snapshot.served_models.into_iter();
    served
        .find(|row| row.model_id == model)
        .map(|row| row.load_state)
}

/// A router accepts an unload at once, and has the model until its process ended.
#[tokio::test]
async fn a_model_is_unloaded_only_when_its_router_says_so() {
    let setup = Setup::with_room_for_one().await;
    ok(send(setup.chat(ALPHA)).await);
    setup.runtime.lingers.send_replace(true);
    let waits = tokio::spawn(send(setup.chat(BETA)));
    setup.runtime.until_told_to_unload().await;
    // It is asked for again meanwhile, which the router would load it for.
    let asks = tokio::spawn(send(setup.chat(ALPHA)));
    let queue = setup.until_waiting(2).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(queue["unloading"]["model_id"], ALPHA, "{queue}");
    let queue = setup.state().await["queue"].clone();
    assert_eq!(queue["unloading"]["model_id"], ALPHA, "{queue}");
    assert_eq!(setup.runtime.asked.load(Ordering::SeqCst), 1);
    assert_eq!(setup.runtime.loads(), [ALPHA]);
    setup.runtime.lingers.send_replace(false);
    ok(waits.await.unwrap());
    ok(asks.await.unwrap());
    assert_eq!(setup.runtime.loads(), [ALPHA, BETA, ALPHA]);
    setup.pumas.shut_down().await;
}

/// One that its router does not let go of is loaded as before, and stays whose it
/// was.
#[tokio::test]
async fn a_model_that_its_router_keeps_is_still_shown_as_loaded() {
    let setup = Setup::with_room_for_one().await;
    ok(send(setup.chat(ALPHA)).await);
    setup.runtime.lingers.send_replace(true);
    let got = send(setup.chat(BETA)).await;
    assert_eq!(got.code(), "model_does_not_fit", "{}", got.2);
    let reason = "llama.cpp router still has the model loaded";
    assert!(got.reason().contains(reason), "{}", got.reason());
    // The same when the owner asks.
    let answer = setup.stop(ALPHA, "router").await;
    assert_eq!(answer["unloaded"], false, "{answer}");
    assert!(answer["error"].as_str().unwrap().contains(reason));
    let told = &answer["snapshot"]["served_models"][0]["load_state"];
    assert_eq!(told, "loaded", "{answer}");
    let queue = setup.state().await["queue"].clone();
    let shown = row(&queue, ALPHA).unwrap();
    assert_eq!(shown["by_scheduler"], true, "{queue}");
    assert_eq!(shown["kept"], Value::Null, "{queue}");
    assert_eq!(
        state_of(&setup, ALPHA).await,
        Some(ServedModelLoadState::Loaded)
    );
    ok(send(setup.chat(ALPHA)).await);
    assert_eq!(setup.runtime.loads(), [ALPHA]);
    // So it makes room once it can.
    setup.runtime.lingers.send_replace(false);
    lock(&setup.runtime.loaded).insert(ALPHA.into());
    ok(send(setup.chat(BETA)).await);
    setup.pumas.shut_down().await;
}

/// The same when the owner stops it just as its load ends.
#[tokio::test]
async fn a_model_that_its_router_keeps_as_its_load_ends_stays_the_schedulers() {
    let setup = Setup::with_room_for_one().await;
    let (runtime, scheduler) = (&setup.runtime, setup.scheduler());
    runtime.lets_unload.send_replace(false);
    runtime.keeps_loading.send_replace(true);
    // It answers before the scheduler is told that it is loaded.
    let answers = send(setup.chat(ALPHA));
    let loads = scheduler
        .0
        .saves
        .hold(answers, runtime.until_told_to_unload());
    let stops = async {
        soon(async {
            while runtime.asked.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        setup.stop(ALPHA, "router").await
    };
    let ends = async {
        ok(loads.await);
        soon(async {
            while scheduler.core().loading.is_some() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        runtime.lets_unload.send_replace(true);
    };
    let (answer, ()) = tokio::join!(stops, ends);
    assert_eq!(answer["unloaded"], false, "{answer}");
    runtime.keeps_loading.send_replace(false);
    // It is the scheduler's, so it makes room.
    ok(send(setup.chat(BETA)).await);
    assert_eq!(runtime.unloads(), [ALPHA, ALPHA]);
    setup.pumas.shut_down().await;
}

/// The scheduler knows nothing of an unload by hand, on or off.
#[tokio::test]
async fn no_request_goes_to_a_model_that_is_unloaded_by_hand() {
    for on in [false, true] {
        let setup = Setup::off().await;
        setup.start(ALPHA, "router").await;
        setup.set(json!({"enabled": on})).await;
        setup.runtime.lingers.send_replace(true);
        let unload = setup.unload(ALPHA);
        let asks = async {
            setup.runtime.until_told_to_unload().await;
            assert_eq!(
                state_of(&setup, ALPHA).await,
                Some(ServedModelLoadState::Unloading)
            );
            let asks = tokio::spawn(send(setup.chat(ALPHA)));
            if on {
                setup.until_waiting(1).await;
            } else {
                assert_eq!(asks.await.unwrap().0, StatusCode::NOT_FOUND);
                assert_eq!(setup.runtime.asked.load(Ordering::SeqCst), 0);
                setup.runtime.lingers.send_replace(false);
                return None;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(setup.runtime.asked.load(Ordering::SeqCst), 0);
            setup.runtime.lingers.send_replace(false);
            Some(asks)
        };
        let ((), asks) = tokio::join!(unload, asks);
        match asks {
            // It is loaded again for the one that waited.
            Some(asks) => ok(asks.await.unwrap()),
            None => assert_eq!(state_of(&setup, ALPHA).await, None),
        }
        setup.pumas.shut_down().await;
    }
}

/// The client that asked for the unload hangs up as soon as the router accepted
/// it. The listener owns the call, so its end is still waited for, and no request
/// has the model loaded again.
#[tokio::test]
async fn an_unload_goes_on_when_its_caller_leaves() {
    for on in [false, true] {
        let setup = Setup::off().await;
        setup.start(ALPHA, "router").await;
        setup.set(json!({"enabled": on})).await;
        setup.runtime.lingers.send_replace(true);
        tokio::select! {
            answer = setup.stop(ALPHA, "router") => panic!("{answer}"),
            () = setup.runtime.until_told_to_unload() => {}
        }
        // Time to notice that the client is gone, and for some more questions.
        for _ in 0..5 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let state = state_of(&setup, ALPHA).await;
            assert_eq!(state, Some(ServedModelLoadState::Unloading));
        }
        let asks = tokio::spawn(send(setup.chat(ALPHA)));
        let asks = match on {
            true => {
                setup.until_waiting(1).await;
                Some(asks)
            }
            false => {
                assert_eq!(asks.await.unwrap().0, StatusCode::NOT_FOUND);
                None
            }
        };
        assert_eq!(setup.runtime.asked.load(Ordering::SeqCst), 0);
        setup.runtime.lingers.send_replace(false);
        match asks {
            // It is loaded again for the one that waited.
            Some(asks) => {
                ok(asks.await.unwrap());
                assert_eq!(setup.runtime.loads(), [ALPHA, ALPHA]);
            }
            None => {
                soon(async {
                    while state_of(&setup, ALPHA).await.is_some() {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await;
                assert_eq!(setup.runtime.loads(), [ALPHA]);
            }
        }
        setup.pumas.shut_down().await;
    }
}

/// The router ends or does not answer while an unload is under way, or Pumas
/// quits.
#[tokio::test]
async fn an_unload_ends_when_the_router_cannot_tell_its_end() {
    let start = async || {
        let setup = Setup::off().await;
        setup.start(ALPHA, "router").await;
        setup.runtime.lingers.send_replace(true);
        setup
    };
    let setup = start().await;
    let ends = async {
        setup.runtime.until_told_to_unload().await;
        lock(&setup.runtime.server).take().unwrap().abort();
    };
    // Nothing of its models is left.
    tokio::join!(setup.unload(ALPHA), ends);
    assert_eq!(state_of(&setup, ALPHA).await, None);
    setup.pumas.shut_down().await;

    let setup = start().await;
    let hangs = async {
        setup.runtime.until_told_to_unload().await;
        setup.runtime.away.send_replace(true);
    };
    let (answer, ()) = tokio::join!(setup.stop(ALPHA, "router"), hangs);
    assert_eq!(answer["unloaded"], false, "{answer}");
    let reason = "llama.cpp router did not say whether the model is unloaded";
    assert_eq!(answer["error"], reason);
    assert_eq!(
        state_of(&setup, ALPHA).await,
        Some(ServedModelLoadState::Loaded)
    );
    setup.pumas.shut_down().await;

    let setup = start().await;
    let state = app(&setup);
    let unload = tokio::spawn(async move {
        let request = json!({"model_id": ALPHA, "provider": "llama_cpp", "profile_id": "router"});
        let request = serde_json::from_value(request).unwrap();
        crate::handlers::unserve(&state, request, true, async || true).await
    });
    setup.runtime.until_told_to_unload().await;
    let began = std::time::Instant::now();
    setup.pumas.shut_down().await;
    let _ = unload.await.unwrap();
    assert!(began.elapsed() < Duration::from_secs(2));
}

/// A router's word that a load failed for certain does not keep the model from
/// being started again, by hand or for a request.
#[tokio::test]
async fn a_model_whose_load_failed_can_be_started_again() {
    let setup = Setup::on().await;
    for by_hand in [true, false] {
        for (model, code) in [
            (ALPHA, ModelServeErrorCode::ProviderLoadFailed),
            (BETA, ModelServeErrorCode::Unknown),
        ] {
            let error = ModelServeError::non_critical(code, "Router child reported failure");
            let row: ServedModelStatus = serde_json::from_value(json!({
                "model_id": model, "model_alias": model, "provider": "llama_cpp",
                "profile_id": "router", "load_state": "failed", "device_mode": "auto",
                "keep_loaded": false, "last_error": error,
            }))
            .unwrap();
            app(&setup).api.record_served_model(row).await.unwrap();
        }
        if by_hand {
            let started = setup.start(ALPHA, "router").await;
            assert_eq!(started["loaded"], true, "{started}");
            // What became of this one nobody knows.
            let refused = setup.start(BETA, "router").await;
            assert_eq!(refused["loaded"], false, "{refused}");
        } else {
            ok(send(setup.chat(ALPHA)).await);
        }
        assert_eq!(
            state_of(&setup, ALPHA).await,
            Some(ServedModelLoadState::Loaded)
        );
        setup.unload(ALPHA).await;
    }
    assert_eq!(setup.runtime.loads(), [ALPHA, ALPHA]);
    setup.pumas.shut_down().await;
}

/// Until the unload of ALPHA waits for so many responses.
async fn until_unload_waits(setup: &Setup, responses: u64, forced: bool) {
    soon(async {
        loop {
            let status = setup.pumas.rpc("get_serving_status", json!({})).await;
            let unload = &status["snapshot"]["unloads"][0];
            if unload["waits_for"] == responses && unload["forced"] == forced {
                assert_eq!(unload["model_id"], ALPHA);
                // Nobody else is in a runtime that Pumas does not end.
                assert!(unload.get("also_stops").is_none(), "{unload}");
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
}

async fn until_answering(setup: &Setup) {
    soon(async {
        while setup.runtime.asked.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
}

/// The owner unloads a model while it answers, with scheduling off and on.
#[tokio::test]
async fn an_unload_by_hand_waits_for_the_answer_and_takes_no_new_request() {
    for on in [false, true] {
        let setup = Setup::off().await;
        setup.start(ALPHA, "router").await;
        setup.set(json!({"enabled": on})).await;
        setup.runtime.lets_answer.send_replace(false);
        let asks = tokio::spawn(send(setup.chat(ALPHA)));
        until_answering(&setup).await;
        let goes_on = async {
            until_unload_waits(&setup, 1, false).await;
            let now = state_of(&setup, ALPHA).await;
            assert_eq!(now, Some(ServedModelLoadState::Unloading));
            let late = setup.chat(ALPHA).header(LOAD_HEADER, "never");
            assert_eq!(send(late).await.0, StatusCode::NOT_FOUND);
            assert!(setup.runtime.unloads().is_empty());
            // However long that takes, another model is loaded meanwhile.
            let other = on.then(|| tokio::spawn(send(setup.chat(BETA))));
            if on {
                soon(async {
                    while setup.runtime.loads() != [ALPHA, BETA] {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await;
            }
            setup.runtime.lets_answer.send_replace(true);
            ok(asks.await.unwrap());
            if let Some(other) = other {
                ok(other.await.unwrap());
            }
        };
        tokio::join!(setup.unload(ALPHA), goes_on);
        assert_eq!(
            setup.runtime.asked.load(Ordering::SeqCst),
            1 + usize::from(on)
        );
        assert_eq!(setup.runtime.unloads(), [ALPHA]);
        assert_eq!(state_of(&setup, ALPHA).await, None);
        setup.pumas.shut_down().await;
    }
}

/// The owner does not want to wait any more, or did not from the start.
#[tokio::test]
async fn a_forced_unload_ends_the_answer() {
    for waits_first in [true, false] {
        let setup = Setup::off().await;
        setup.start(ALPHA, "router").await;
        setup.runtime.lets_answer.send_replace(false);
        let asks = tokio::spawn(send(setup.chat(ALPHA)));
        until_answering(&setup).await;
        let force = async {
            if waits_first {
                until_unload_waits(&setup, 1, false).await;
            }
            let request = json!({"model_id": ALPHA, "profile_id": "router", "force": true});
            let request = json!({"request": request});
            let answer = soon(setup.pumas.rpc("unserve_model", request)).await;
            assert_eq!(answer["unloaded"], true, "{answer}");
        };
        match waits_first {
            // Both are told the same.
            true => _ = tokio::join!(setup.unload(ALPHA), force),
            false => force.await,
        }
        let got = asks.await.unwrap();
        assert_eq!(got.0, StatusCode::BAD_GATEWAY, "{}", got.2);
        assert!(
            got.reason().contains("stopped the model"),
            "{}",
            got.reason()
        );
        assert_eq!(setup.runtime.unloads(), [ALPHA]);
        assert_eq!(state_of(&setup, ALPHA).await, None);
        setup.pumas.shut_down().await;
    }
}

/// Pumas quits while an unload waits for an answer.
#[tokio::test]
async fn an_unload_that_waits_ends_when_pumas_quits() {
    let setup = Setup::off().await;
    setup.start(ALPHA, "router").await;
    setup.runtime.lets_answer.send_replace(false);
    let asks = tokio::spawn(send(setup.chat(ALPHA)));
    until_answering(&setup).await;
    let state = app(&setup);
    let unload = tokio::spawn(async move {
        let request = json!({"request": {"model_id": ALPHA}});
        crate::handlers::unserve_model(&state, &request).await
    });
    until_unload_waits(&setup, 1, false).await;
    let began = std::time::Instant::now();
    setup.pumas.shut_down().await;
    let _ = unload.await.unwrap();
    let _ = asks.await;
    assert!(began.elapsed() < Duration::from_secs(5));
}

/// A request that no scheduler knows is ended with its model too: a connector's.
#[tokio::test]
async fn a_connectors_call_counts_for_an_unload_and_can_be_ended() {
    let setup = Setup::off().await;
    setup.start(ALPHA, "router").await;
    let state = app(&setup);
    let served = state.api.get_serving_status().await.unwrap();
    let served = served.snapshot.served_models[0].clone();
    let caller = Caller::connector("community-tokens");
    let start = crate::request_record::start(&state, &caller, "/v1/chat/completions", None);
    let ledger = state.api.usage_ledger().unwrap();
    let record = crate::request_record::RequestRecord::begin(&ledger, start);
    let (_caller_is_there, signal) = watch::channel(false);
    let end = crate::http_transport::RequestDisconnect::from_signal(signal);
    record.slot().set_end(end.clone());
    assert!(setup.scheduler().runs_on(record.slot(), &caller, &served));
    let OwnerUnloads::Begun(unload) = (setup.scheduler()).unload_by_owner(key_of(&served), false)
    else {
        panic!("nobody else unloads it");
    };
    assert_eq!(unload.running(), 1);
    assert!(!end.is_stopped());
    unload.stop_requests();
    soon(end.disconnected()).await;
    let ended = unload.a_request_ends();
    drop(record);
    soon(ended).await;
    assert_eq!(unload.running(), 0);
    setup.pumas.shut_down().await;
}
