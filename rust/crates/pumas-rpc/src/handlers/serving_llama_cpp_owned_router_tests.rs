//! Unloads from a router that Pumas runs. The router is a real managed process:
//! this test executable, started as `llama-server`. It says what the test has it
//! say, and Pumas observes it as a real one.

use super::*;
use pumas_library::index::ModelRecord;
use pumas_library::models::{RuntimePort, RuntimeProfileId, UnserveModelResponse};
use serde_json::json;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The router's command line (a no-op test unless the launcher script sets it).
const ROUTER_ARGS: &str = "PUMAS_FAKE_ROUTER_ARGS";
const MODEL: &str = "llm/test/llama";
const OTHER: &str = "llm/test/other";

#[test]
fn fake_router_entry() {
    let Ok(args) = std::env::var(ROUTER_ARGS) else {
        return;
    };
    let args: Vec<_> = args.split_whitespace().collect();
    let argument = |name: &str| {
        let at = args.iter().position(|arg| *arg == name).unwrap();
        args[at + 1].to_owned()
    };
    let port: u16 = argument("--port").parse().unwrap();
    let preset = PathBuf::from(argument("--models-preset"));
    let listener = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
    for socket in listener.incoming() {
        let (socket, preset) = (socket.unwrap(), preset.clone());
        std::thread::spawn(move || answer(socket, &preset));
    }
}

fn says(files: &Path) -> String {
    std::fs::read_to_string(files.join("says")).unwrap_or_else(|_| "loaded".into())
}

fn answer(mut socket: std::net::TcpStream, preset: &Path) {
    let files = preset.parent().unwrap();
    let mut request = [0; 4096];
    let count = socket.read(&mut request).unwrap_or(0);
    let request = String::from_utf8_lossy(&request[..count]).into_owned();
    if request.starts_with("GET /models/sse ") {
        let head =
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
        let mut before = String::new();
        let mut told = socket.write_all(head.as_bytes());
        while told.is_ok() {
            let now = says(files);
            if now != before {
                let event = format!("data: {{\"model\":\"{MODEL}\",\"event\":\"status\"}}\n\n");
                told = socket.write_all(event.as_bytes());
                before = now;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        return;
    }
    if request.starts_with("POST /models/unload ") {
        if files.join("refuses").exists() {
            let _ = socket.write_all(
                b"HTTP/1.1 500 Internal Server Error\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
            );
            return;
        }
        std::fs::write(files.join("told"), b"").unwrap();
    }
    let mut body = json!({"status": "ok", "success": true});
    if request.starts_with("GET /v1/models") {
        while says(files) == "nothing" {
            std::thread::sleep(Duration::from_millis(10));
        }
        let preset = std::fs::read_to_string(preset).unwrap();
        let mut rows = Vec::new();
        let mut id = String::new();
        for line in preset.lines() {
            if line.starts_with('[') {
                id = line.trim_matches(['[', ']']).to_owned();
            }
            if let Some(path) = line.strip_prefix("model = ") {
                let value = match id == MODEL {
                    true => says(files),
                    false if files.join("has-another").exists() => "loaded".into(),
                    false => "unloaded".into(),
                };
                rows.push(json!({"id": id, "status": {"value": value, "args": ["--model", path]}}));
            }
        }
        body = json!({"data": rows});
    }
    let body = body.to_string();
    let _ = write!(
        socket,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\
         Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
}

struct Router {
    state: Arc<AppState>,
    profile_id: RuntimeProfileId,
    /// Where it reads what to say.
    files: PathBuf,
    _root: tempfile::TempDir,
}

impl Router {
    /// One that has the model loaded. `obeys`: it ends when it is told to.
    async fn start(obeys: bool) -> Self {
        let root = tempfile::tempdir().unwrap();
        let state = crate::handlers::test_support::build_test_app_state(root.path()).await;
        let library = state.api.model_library();
        for id in [MODEL, OTHER] {
            let directory = library.library_root().join(id);
            std::fs::create_dir_all(&directory).unwrap();
            // A GGUF v3 header with no tensors and no keys.
            let mut gguf = b"GGUF".to_vec();
            gguf.extend(3u32.to_le_bytes());
            gguf.extend([0u8; 16]);
            std::fs::write(directory.join("llama.gguf"), gguf).unwrap();
            let record = ModelRecord {
                id: id.into(),
                path: directory.display().to_string(),
                cleaned_name: "llama".into(),
                official_name: "llama".into(),
                model_type: "llm".into(),
                tags: vec![],
                hashes: Default::default(),
                metadata: json!({"task_type_primary": "text-generation"}),
                updated_at: "fixture".into(),
            };
            library.index().upsert(&record).unwrap();
        }
        let version = root.path().join("llama-cpp-versions/fake");
        std::fs::create_dir_all(&version).unwrap();
        let server = version.join("llama-server");
        let entry = concat!(module_path!(), "::fake_router_entry");
        let entry = entry.split_once("::").unwrap().1;
        let exe = std::env::current_exe().unwrap();
        let obeys = if obeys { "" } else { "trap '' TERM\n" };
        let script = format!(
            "#!/bin/sh\n{obeys}{ROUTER_ARGS}=\"$*\" exec '{}' --exact {entry} --nocapture\n",
            exe.display()
        );
        std::fs::write(&server, script).unwrap();
        std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();
        let profile_id = RuntimeProfileId::parse("fake-router").unwrap();
        let mut profile = RuntimeProfileConfig::managed(
            profile_id.clone(),
            RuntimeProviderId::LlamaCpp,
            RuntimeProviderMode::LlamaCppRouter,
            "Fake router",
        );
        profile.endpoint_url = None;
        let mut router = Self {
            state: Arc::new(state),
            profile_id,
            files: PathBuf::new(),
            _root: root,
        };
        // Tests run side by side, and one may take the port another found vacant.
        for _ in 0..10 {
            let vacant = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            profile.port = RuntimePort::parse(vacant.local_addr().unwrap().port()).ok();
            drop(vacant);
            let api = &router.state.api;
            api.upsert_runtime_profile(profile.clone()).await.unwrap();
            let launched = api
                .launch_runtime_profile_for_model(router.profile_id.clone(), "fake", &version, None)
                .await
                .unwrap();
            assert!(launched.success, "{:?}", launched.error);
            if within(Duration::from_secs(10), async || {
                router.shown().await == Some(ServedModelLoadState::Loaded)
            })
            .await
            {
                let log = launched.log_path.unwrap();
                router.files = Path::new(&log).parent().unwrap().to_owned();
                assert!(router.files.join("models-preset.ini").exists());
                return router;
            }
        }
        panic!("the fake router found no port");
    }

    fn says(&self, what: &str) {
        std::fs::write(self.files.join("says.next"), what).unwrap();
        std::fs::rename(self.files.join("says.next"), self.files.join("says")).unwrap();
    }

    /// What the list says of the model.
    async fn shown(&self) -> Option<ServedModelLoadState> {
        let status = self.state.api.get_serving_status().await.unwrap();
        let mut rows = status.snapshot.served_models.into_iter();
        rows.find(|row| row.model_id == MODEL)
            .map(|row| row.load_state)
    }

    /// The router is asked to unload it, and not ended if it does not.
    async fn unload(&self) -> UnserveModelResponse {
        let request = json!({"model_id": MODEL, "provider": "llama_cpp",
            "profile_id": self.profile_id});
        let request = serde_json::from_value(request).unwrap();
        let told = crate::handlers::unserve(&self.state, request, false, async || true).await;
        serde_json::from_value(told.unwrap().told).unwrap()
    }

    /// The owner unloads it.
    async fn unload_by_owner(&self, force: bool) -> UnserveModelResponse {
        let request = json!({"request": {"model_id": MODEL, "force": force}});
        let told = crate::handlers::serving::unserve_model(&self.state, &request).await;
        serde_json::from_value(told.unwrap()).unwrap()
    }

    /// Unload it, and do this once the router was told to.
    async fn unload_and(&self, then: impl AsyncFnOnce()) -> UnserveModelResponse {
        self.both(self.unload(), then).await
    }

    async fn both(
        &self,
        unload: impl Future<Output = UnserveModelResponse>,
        then: impl AsyncFnOnce(),
    ) -> UnserveModelResponse {
        let _ = std::fs::remove_file(self.files.join("told"));
        let then = async {
            assert!(within(LIMIT, async || self.files.join("told").exists()).await);
            then().await;
        };
        tokio::join!(unload, then).0
    }

    async fn stop(&self) {
        let stopped = (self.state.api).stop_runtime_profile(self.profile_id.clone());
        stopped.await.unwrap();
    }

    fn runs(&self) -> bool {
        let now = (self.state.api).observe_owned_runtime_profile(&self.profile_id);
        now.unwrap().is_some_and(|now| now.pid.is_some())
    }

    /// The router has another model.
    async fn has_another(&self) {
        std::fs::write(self.files.join("has-another"), b"").unwrap();
        // Any event has the router looked at.
        self.says("loading");
        let status = async || self.state.api.get_serving_status().await.unwrap();
        let there = async || {
            let rows = status().await.snapshot.served_models;
            rows.iter().any(|row| row.model_id == OTHER)
        };
        assert!(within(LIMIT, there).await);
        self.says("loaded");
        let loaded = Some(ServedModelLoadState::Loaded);
        assert!(within(LIMIT, async || self.shown().await == loaded).await);
    }

    /// The list says this for a while.
    async fn keeps(&self, state: Option<ServedModelLoadState>) {
        for _ in 0..30 {
            assert_eq!(self.shown().await, state);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

const LIMIT: Duration = Duration::from_secs(20);

async fn within(limit: Duration, is_so: impl AsyncFn() -> bool) -> bool {
    let waits = async {
        while !is_so().await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(limit, waits).await.is_ok()
}

#[tokio::test]
async fn an_unload_from_an_owned_router_ends_with_the_model() {
    let router = Router::start(true).await;
    let loaded = Some(ServedModelLoadState::Loaded);
    let told = router
        .unload_and(async || {
            // The router still calls it loaded.
            router.keeps(loaded).await;
            router.says("unloaded");
        })
        .await;
    assert!(told.unloaded && told.error.is_none(), "{told:?}");
    router.keeps(None).await;
    // Someone has the router load it again, and then it is there again.
    router.says("loaded");
    assert!(within(LIMIT, async || router.shown().await == loaded).await);

    // The router keeps it, or loads it again meanwhile.
    for says in ["loaded", "loading"] {
        let told = router.unload_and(async || router.says(says)).await;
        assert!(!told.unloaded);
        let reason = told.error.unwrap();
        assert!(reason.contains("still has the model loaded"), "{reason}");
        assert!(router.shown().await.is_some(), "{says}");
        router.says("loaded");
        assert!(within(LIMIT, async || router.shown().await == loaded).await);
    }
    // It can be tried again.
    let told = router.unload_and(async || router.says("unloaded")).await;
    assert!(told.unloaded, "{told:?}");
    router
        .state
        .api
        .stop_runtime_profile(router.profile_id.clone())
        .await
        .unwrap();
}

/// A router that says nothing for a while can be used again as soon as it answers.
#[tokio::test]
async fn an_unload_that_an_owned_router_leaves_open_is_settled_by_its_next_word() {
    let router = Router::start(true).await;
    let began = std::time::Instant::now();
    let told = router.unload_and(async || router.says("nothing")).await;
    assert!(began.elapsed() < Duration::from_secs(10));
    assert!(!told.unloaded);
    let reason = "llama.cpp router did not say whether the model is unloaded";
    assert_eq!(told.error.as_deref(), Some(reason));
    // It holds its memory, for all that is known.
    assert!(router.shown().await.is_some());
    router.says("loaded");
    // Until it was heard again, nothing else is asked of it.
    let answered = std::time::Instant::now();
    loop {
        let _ = std::fs::remove_file(router.files.join("told"));
        let ends = async {
            if within(Duration::from_secs(1), async || {
                router.files.join("told").exists()
            })
            .await
            {
                router.says("unloaded");
            }
        };
        let (told, ()) = tokio::join!(router.unload(), ends);
        if told.unloaded {
            break;
        }
        assert!(answered.elapsed() < LIMIT, "{told:?}");
    }
    router
        .state
        .api
        .stop_runtime_profile(router.profile_id.clone())
        .await
        .unwrap();
}

/// Whoever asks for it while the model is being unloaded is told what becomes of it.
#[tokio::test]
async fn two_who_unload_a_model_get_one_unload() {
    let router = Router::start(true).await;
    let first = router.both(router.unload_by_owner(false), async || {
        let unloading = Some(ServedModelLoadState::Unloading);
        router.keeps(unloading).await;
        let ends = async {
            router.keeps(unloading).await;
            router.says("unloaded");
        };
        let (second, ()) = tokio::join!(router.unload_by_owner(false), ends);
        assert!(second.unloaded && second.error.is_none(), "{second:?}");
    });
    let first = first.await;
    assert!(first.unloaded && first.error.is_none(), "{first:?}");
    router.keeps(None).await;
    // It goes on for other models.
    assert!(router.runs());
    router.stop().await;
}

/// The owner wants the memory back: a router that keeps the model, refuses, or
/// says nothing ends.
#[tokio::test]
async fn a_router_that_does_not_let_go_of_its_only_model_ends() {
    for says in ["loaded", "nothing", "refuses"] {
        let router = Router::start(true).await;
        let told = if says == "refuses" {
            std::fs::write(router.files.join("refuses"), b"").unwrap();
            router.unload_by_owner(false).await
        } else {
            let unload = router.unload_by_owner(false);
            let shown = async || {
                // Nothing runs on it, and the owner still need not wait.
                let status = router.state.api.get_serving_status().await.unwrap();
                let [unload] = &status.snapshot.unloads[..] else {
                    panic!("{:?}", status.snapshot.unloads);
                };
                assert_eq!((unload.waits_for, unload.forced), (0, false));
                router.says(says);
            };
            router.both(unload, shown).await
        };
        assert!(told.unloaded && told.error.is_none(), "{says}: {told:?}");
        assert!(!router.runs(), "{says}");
        router.keeps(None).await;
    }
}

/// Another model in the same router is only ended when the owner says so.
#[tokio::test]
async fn a_router_with_another_model_ends_only_by_force() {
    let router = Router::start(true).await;
    router.has_another().await;
    std::fs::write(router.files.join("refuses"), b"").unwrap();
    let told = router.unload_by_owner(false).await;
    assert!(!told.unloaded && told.error.is_some(), "{told:?}");
    assert_eq!(told.force_also_stops, [OTHER]);
    assert!(router.runs());
    // Also for a window that did not wait for the answer.
    let shown = router
        .state
        .api
        .get_serving_status()
        .await
        .unwrap()
        .snapshot;
    let [failed] = &shown.failed_unloads[..] else {
        panic!("{:?}", shown.failed_unloads);
    };
    assert_eq!(
        (&failed.model_id[..], Some(&failed.reason)),
        (MODEL, told.error.as_ref())
    );
    assert_eq!(failed.force_also_stops, [OTHER]);
    router.keeps(Some(ServedModelLoadState::Loaded)).await;
    let told = router.unload_by_owner(true).await;
    assert!(told.unloaded && told.error.is_none(), "{told:?}");
    assert!(!router.runs());
    router.keeps(None).await;
}

/// After an unload that its router refused, the router can be used again soon.
#[tokio::test]
async fn an_unload_that_an_owned_router_refuses_leaves_nothing_in_doubt() {
    let router = Router::start(true).await;
    std::fs::write(router.files.join("refuses"), b"").unwrap();
    let (api, id) = (&router.state.api, &router.profile_id);
    for keeps_requests_out in [true, false] {
        let told =
            unserve_llama_cpp_router_model(&router.state, keeps_requests_out, MODEL, id, MODEL)
                .await;
        let told = told.unwrap().unwrap().told;
        let told: UnserveModelResponse = serde_json::from_value(told).unwrap();
        assert!(!told.unloaded);
        let reason = "llama.cpp router could not unload the selected model";
        assert_eq!(told.error.as_deref(), Some(reason));
        // Without word of the end of the unload it is looked at after 10 seconds.
        let owned = api.observe_owned_runtime_profile(id).unwrap().unwrap();
        let usable = async || match api.begin_owned_router_model_operation(id, &owned) {
            Ok(operation) => operation.finish().is_ok(),
            Err(_) => false,
        };
        assert!(within(Duration::from_secs(5), usable).await);
        router.keeps(Some(ServedModelLoadState::Loaded)).await;
    }
    api.stop_runtime_profile(id.clone()).await.unwrap();
}

/// A router that is stopped has its models until its processes are gone.
#[tokio::test]
async fn an_unload_from_an_owned_router_that_is_stopped_ends_with_the_router() {
    for obeys in [true, false] {
        let router = Router::start(obeys).await;
        let (api, id) = (router.state.api.clone(), router.profile_id.clone());
        let stop = async || {
            let (api, id) = (api.clone(), id.clone());
            tokio::spawn(async move { api.stop_runtime_profile(id).await });
        };
        let told = router.unload_and(stop).await;
        assert!(told.unloaded && told.error.is_none(), "{told:?}");
        let now = api.observe_owned_runtime_profile(&id).unwrap();
        assert!(now.is_none_or(|now| now.pid.is_none()), "obeys: {obeys}");
        assert!(within(LIMIT, async || router.shown().await.is_none()).await);
    }
}
