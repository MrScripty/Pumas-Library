//! Requests to an engine that dies while it works on them. The engine is a
//! real managed process: this test executable, started as `llama-server`.

use super::*;
use crate::handlers::model_operations::tests::operation;
use crate::handlers::openai_gateway::handle_openai_proxy;
use pumas_library::index::ModelRecord;
use pumas_library::models::{
    RuntimeDeviceMode, RuntimeLifecycleState, RuntimePort, RuntimeProfileConfig, RuntimeProfileId,
    RuntimeProviderId, RuntimeProviderMode, ServedModelLoadState,
};
use serde_json::json;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;

/// The engine's command line (a no-op test unless the launcher script sets it).
const ENGINE_ARGS: &str = "PUMAS_FAKE_ENGINE_ARGS";
/// Output of a real engine around a failed allocation, with a private path.
const OUT_OF_MEMORY: &str = "/home/someone/ggml-cuda.cu:128: CUDA error: out of memory";

/// Answers reads, takes a stable-diffusion.cpp job, and otherwise dies with
/// the request it is given: for lack of GPU memory when the prompt is `huge`.
#[test]
fn fake_engine_entry() {
    let Ok(args) = std::env::var(ENGINE_ARGS) else {
        return;
    };
    let mut args = args.split_whitespace();
    let port = args.by_ref().find(|arg| *arg == "--port");
    let port: u16 = port.and_then(|_| args.next()).unwrap().parse().unwrap();
    let listener = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
    for socket in listener.incoming() {
        let mut socket = socket.unwrap();
        let mut request = Vec::new();
        let mut chunk = [0; 4096];
        let request = loop {
            let count = socket.read(&mut chunk).unwrap();
            request.extend_from_slice(&chunk[..count]);
            let text = String::from_utf8_lossy(&request).into_owned();
            let whole = text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
                let length = head.lines().find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().unwrap())
                });
                body.len() >= length.unwrap_or(0)
            });
            if whole || count == 0 {
                break text;
            }
        };
        let answer = |socket: &mut std::net::TcpStream, body: &str| {
            let _ = write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\
                 Content-Length: {}\r\n\r\n{body}",
                body.len()
            );
        };
        if request.starts_with("POST /sdcpp/v1/img_gen ") {
            answer(&mut socket, r#"{"id":"job-1"}"#);
            continue;
        }
        let job = request.starts_with("GET /sdcpp/v1/jobs/");
        if !job && !request.starts_with("POST ") {
            if request.starts_with("GET /survived ") {
                eprintln!("{OUT_OF_MEMORY}");
            }
            answer(&mut socket, "{}");
            continue;
        }
        if request.contains("\"stream\":true") {
            let event = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hel\"}}]}\n\n";
            let _ = write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                 Transfer-Encoding: chunked\r\n\r\n{:x}\r\n{event}\r\n",
                event.len()
            );
            // The test read the event and connects to say so.
            let _ = listener.accept();
        }
        if job || request.contains("huge") {
            eprintln!("{OUT_OF_MEMORY}");
        } else {
            eprintln!("/home/someone/engine.cpp:7: assertion failed");
        }
        std::process::exit(134);
    }
}

/// A served model whose engine is the fake one.
pub(in crate::handlers) struct FakeEngine {
    pub(in crate::handlers) state: Arc<AppState>,
    pub(in crate::handlers) served: ServedModelStatus,
    root: tempfile::TempDir,
}

impl FakeEngine {
    pub(in crate::handlers) async fn start() -> Self {
        let root = tempfile::tempdir().unwrap();
        let state = crate::handlers::test_support::build_test_app_state(root.path()).await;
        let model_root = state
            .api
            .model_library()
            .library_root()
            .join("llm/test/llama");
        std::fs::create_dir_all(&model_root).unwrap();
        std::fs::write(model_root.join("llama.gguf"), b"GGUF\x03\0\0\0").unwrap();
        let record = ModelRecord {
            id: "llm/test/llama".into(),
            path: model_root.display().to_string(),
            cleaned_name: "llama".into(),
            official_name: "llama".into(),
            model_type: "llm".into(),
            tags: vec![],
            hashes: Default::default(),
            metadata: json!({"task_type_primary": "text-generation"}),
            updated_at: "fixture".into(),
        };
        state.api.model_library().index().upsert(&record).unwrap();

        let version_dir = root.path().join("llama-cpp-versions/fake");
        std::fs::create_dir_all(&version_dir).unwrap();
        let server = version_dir.join("llama-server");
        let entry = concat!(module_path!(), "::fake_engine_entry");
        let entry = entry.split_once("::").unwrap().1;
        let exe = std::env::current_exe().unwrap();
        let script = format!(
            "#!/bin/sh\n{ENGINE_ARGS}=\"$*\" exec '{}' --exact {entry} --nocapture\n",
            exe.display()
        );
        std::fs::write(&server, script).unwrap();
        std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();

        let profile_id = RuntimeProfileId::parse("fake-engine").unwrap();
        let mut profile = RuntimeProfileConfig::managed(
            profile_id.clone(),
            RuntimeProviderId::LlamaCpp,
            RuntimeProviderMode::LlamaCppDedicated,
            "Fake engine",
        );
        profile.endpoint_url = None;
        let served = ServedModelStatus {
            model_id: "llm/test/llama".into(),
            model_alias: Some("llama".into()),
            provider: RuntimeProviderId::LlamaCpp,
            profile_id,
            load_state: ServedModelLoadState::Loaded,
            device_mode: RuntimeDeviceMode::Cpu,
            device_id: None,
            gpu_layers: None,
            tensor_split: None,
            context_size: Some(8),
            keep_loaded: true,
            endpoint_url: None,
            memory_bytes: None,
            loaded_at: None,
            last_error: None,
            tool_calls: None,
            reasoning: None,
        };
        let mut engine = Self {
            state: Arc::new(state),
            served,
            root,
        };
        // Tests run side by side, and one may take the port another found
        // vacant; the engine then ends before it listens.
        for _ in 0..10 {
            let vacant = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            profile.port = RuntimePort::parse(vacant.local_addr().unwrap().port()).ok();
            drop(vacant);
            let api = &engine.state.api;
            api.upsert_runtime_profile(profile.clone()).await.unwrap();
            if engine.try_load().await {
                return engine;
            }
        }
        panic!("the fake engine found no port");
    }

    /// Start the engine and record its model as served, as a load does.
    async fn load(&mut self) {
        assert!(self.try_load().await, "the fake engine listens");
    }

    async fn try_load(&mut self) -> bool {
        let api = &self.state.api;
        let profile_id = self.served.profile_id.clone();
        let launched = api
            .launch_runtime_profile_for_model(
                profile_id.clone(),
                "fake",
                &self.root.path().join("llama-cpp-versions/fake"),
                Some("llm/test/llama"),
            )
            .await
            .unwrap();
        assert!(launched.success, "{:?}", launched.error);
        let owned = api.observe_owned_runtime_profile(&profile_id).unwrap();
        let owned = owned.unwrap();
        let listens = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                match api.owned_runtime_profile_has_listener(&profile_id, &owned) {
                    Ok(true) => break true,
                    Ok(false) => tokio::time::sleep(Duration::from_millis(20)).await,
                    Err(_) => break false,
                }
            }
        })
        .await
        .expect("the fake engine listens or ends");
        if !listens {
            return false;
        }
        self.served.endpoint_url = Some(owned.endpoint_url);
        api.record_served_model(self.served.clone()).await.unwrap();
        true
    }

    /// Let an engine that sent its first event end.
    fn first_event_was_read(&self) {
        let endpoint = self.served.endpoint_url.as_ref().unwrap().as_str();
        let address = endpoint.trim_start_matches("http://").trim_end_matches('/');
        std::net::TcpStream::connect(address).unwrap();
    }

    async fn wait_until_unloaded(&self) {
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let status = self.state.api.get_serving_status().await.unwrap();
                if status.snapshot.served_models.is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the model of a dead engine is no longer shown as loaded");
    }

    async fn chat(&self, prompt: &str, stream: bool) -> Response {
        let body = json!({
            "model": "llama",
            "messages": [{"role": "user", "content": prompt}],
            "stream": stream,
        });
        handle_openai_proxy(
            axum::extract::State(self.state.clone()),
            crate::access::Caller::owner(),
            axum::extract::OriginalUri("/v1/chat/completions".parse().unwrap()),
            None,
            body.to_string().into(),
        )
        .await
    }
}

/// The reason is there, and nothing of the engine's output or its paths.
#[track_caller]
pub(in crate::handlers) fn assert_out_of_gpu_memory(message: &str) {
    assert!(
        message.starts_with("llama.cpp ran out of GPU memory and stopped"),
        "{message}"
    );
    assert_private(message);
}

#[track_caller]
fn assert_private(text: &str) {
    for hidden in ["/home", "ggml", "engine.cpp", "CUDA", "134", "fake"] {
        assert!(!text.contains(hidden), "{hidden} in {text}");
    }
}

async fn json_body(response: Response) -> Value {
    serde_json::from_slice(&to_bytes(response.into_body(), 1 << 20).await.unwrap()).unwrap()
}

#[tokio::test]
async fn a_request_learns_that_its_engine_ran_out_of_gpu_memory_and_a_new_load_works() {
    let mut engine = FakeEngine::start().await;
    for _ in 0..2 {
        // A slow caller asks only after the model was loaded again.
        let slow = EngineWatch::new(&engine.state, &engine.served);
        // An ONNX model is recorded without an endpoint.
        let mut served = engine.served.clone();
        served.endpoint_url = None;
        let no_endpoint = EngineWatch::new(&engine.state, &served);
        let response = engine.chat("huge", false).await;
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        let body = json_body(response).await;
        assert_out_of_gpu_memory(body["error"]["message"].as_str().unwrap());
        engine.wait_until_unloaded().await;
        // The next request says that the model must be loaded; it is not
        // loaded without being asked for.
        assert_eq!(
            engine.chat("huge", false).await.status(),
            StatusCode::NOT_FOUND
        );
        engine.load().await;
        assert_out_of_gpu_memory(&slow.exit_reason().await.unwrap());
        assert_out_of_gpu_memory(&no_endpoint.exit_reason().await.unwrap());
    }
    // What the engine survived earlier is not why it ends now.
    let endpoint = engine.served.endpoint_url.clone().unwrap();
    let survived = format!("{}/survived", endpoint.as_str().trim_end_matches('/'));
    assert!(reqwest::get(survived).await.unwrap().status().is_success());
    let response = engine.chat("small", false).await;
    let body = json_body(response).await;
    let message = body["error"]["message"].as_str().unwrap();
    assert!(
        message.starts_with("llama.cpp stopped unexpectedly"),
        "{message}"
    );
    assert_private(message);
}

#[tokio::test]
async fn a_stream_ends_with_the_reason_before_it_breaks() {
    let engine = FakeEngine::start().await;
    let response = engine.chat("huge", true).await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut events = Vec::new();
    let mut stream = response.into_body().into_data_stream();
    let broken = loop {
        match futures::StreamExt::next(&mut stream).await {
            Some(Ok(bytes)) => {
                if events.is_empty() {
                    engine.first_event_was_read();
                }
                events.extend_from_slice(&bytes);
            }
            Some(Err(_)) => break true,
            None => break false,
        }
    };
    assert!(broken, "an unfinished answer never looks finished");
    let events = String::from_utf8(events).unwrap();
    let events: Vec<&str> = events.split_terminator("\n\n").collect();
    assert_eq!(events.len(), 2, "{events:?}");
    assert!(events[0].contains("hel"));
    let error: Value = serde_json::from_str(events[1].strip_prefix("data: ").unwrap()).unwrap();
    assert_eq!(error["error"]["code"], "transport_lost");
    assert_out_of_gpu_memory(error["error"]["message"].as_str().unwrap());
}

#[tokio::test]
async fn a_typed_operation_learns_why_its_engine_is_gone() {
    let mut engine = FakeEngine::start().await;
    let mut request = json!({
        "contract_version": 1, "request_id": "request-17", "model": "llama",
        "capability": "chat_generation", "output": "text",
        "input": {"kind": "messages", "messages": [{"role": "user", "content": "huge"}]},
        "options": {"kind": "text_generation"}
    });
    let response = operation(engine.state.clone(), request.clone()).await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let body = json_body(response).await;
    assert_eq!(body["error"]["outcome"], "unknown");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.contains("ran out of GPU memory"), "{message}");
    assert_private(message);

    engine.wait_until_unloaded().await;
    engine.load().await;
    request["stream"] = json!(true);
    let response = operation(engine.state.clone(), request).await;
    let mut stream = response.into_body().into_data_stream();
    let mut events = String::new();
    while let Some(event) = futures::StreamExt::next(&mut stream).await {
        let event = String::from_utf8(event.unwrap().to_vec()).unwrap();
        if event.contains("event: delta") {
            engine.first_event_was_read();
        }
        events.push_str(&event);
    }
    let failed = events.split("event: failed\ndata: ").nth(1).unwrap();
    let failed: Value = serde_json::from_str(failed.trim()).unwrap();
    assert_eq!(failed["error"]["outcome"], "unknown");
    assert_out_of_gpu_memory(failed["error"]["message"].as_str().unwrap());
}

#[tokio::test]
async fn a_running_or_stopped_engine_is_not_reported_as_gone() {
    let engine = FakeEngine::start().await;
    let watch = EngineWatch::new(&engine.state, &engine.served);
    assert_eq!(watch.exit_reason().await, None);
    let lost = || Rejection::new(ErrorCode::TransportLost, "as it was");
    assert_eq!(watch.explain(lost()).await.message, "as it was");
    let api = &engine.state.api;
    let profile_id = engine.served.profile_id.clone();
    assert!(api.stop_runtime_profile(profile_id.clone()).await.unwrap());
    assert_eq!(watch.exit_reason().await, None);
    let owned = api.observe_owned_runtime_profile(&profile_id).unwrap();
    assert_eq!(owned.unwrap().state, RuntimeLifecycleState::Stopped);
}
