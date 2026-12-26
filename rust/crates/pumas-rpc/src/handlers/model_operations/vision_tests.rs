//! Synthetic HTTP qualification only: real image codecs, no native model inference.
use super::tests::{backend_request, fixture, json_body, operation, public_server, record};
use super::*;
use axum::{
    http::Uri,
    routing::{get, post},
    Router,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use pumas_library::models::{RuntimeManagementMode, RuntimeProviderMode};
use serde_json::{json, Value};
use std::{sync::Mutex, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
};

const PNG: &[u8] = include_bytes!("../../../tests/fixtures/image-text/red-blue.png");
const JPEG: &[u8] = include_bytes!("../../../tests/fixtures/image-text/red-blue.jpg");

fn image(encoding: &str, bytes: &[u8]) -> Value {
    json!({"kind":"image","encoding":encoding,"data_base64":STANDARD.encode(bytes)})
}
fn mixed(named: bool) -> Value {
    json!({"kind":if named {"image_messages"} else {"messages"},"messages":[
        {"role":"system","content":[{"kind":"text","text":"Be brief."}]},
        {"role":"user","content":[{"kind":"text","text":"Compare: "},image("png",PNG),{"kind":"text","text":" then "},image("jpeg",JPEG)]}
    ]})
}
fn request(named: bool, input: Value) -> Value {
    let mut value = json!({"contract_version":1,"request_id":"vision-http-17","model":"llama","input":input,"output":"text"});
    if named {
        value["capability"] = json!("image_to_text");
        value["options"] = json!({"kind":"text_generation"});
    }
    value
}
fn props() -> Value {
    json!({"modalities":{"vision":true},"is_sleeping":false,"build_info":"controlled-synthetic-backend"})
}
fn reply() -> Value {
    json!({"model":"models/llama","choices":[{"index":0,"message":{"role":"assistant","content":"Two colored pixels."},"finish_reason":"stop"}],"private_backend_field":"discard"})
}
async fn caps(state: Arc<AppState>) -> Value {
    let response = handle_capabilities(
        State(state),
        crate::access::Caller::owner(),
        Ok(Query(CapabilityQuery {
            model: "llama".into(),
            profile: None,
        })),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    json_body(response).await
}
async fn profile(state: &AppState) -> pumas_library::models::RuntimeProfileConfig {
    state
        .api
        .get_runtime_profiles_snapshot()
        .await
        .unwrap()
        .snapshot
        .profiles
        .into_iter()
        .find(|p| p.profile_id.as_str() == "llama-cpu")
        .unwrap()
}
type Calls = Arc<Mutex<Vec<(String, Value)>>>;
async fn backend(value: Value) -> (String, Calls, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let get_calls = calls.clone();
    let post_calls = calls.clone();
    let fallback_calls = calls.clone();
    let app = Router::new()
        .route(
            "/props",
            get(move |uri: Uri| {
                let calls = get_calls.clone();
                async move {
                    calls.lock().unwrap().push((uri.to_string(), Value::Null));
                    Json(props())
                }
            }),
        )
        .route(
            "/v1/chat/completions",
            post(move |Json(body): Json<Value>| {
                let calls = post_calls.clone();
                let value = value.clone();
                async move {
                    calls.lock().unwrap().push(("POST".into(), body));
                    Json(value)
                }
            }),
        )
        // Not a request of Pumas, but of a program that looks for it.
        .route(
            pumas_library::discovery::HTTP_DISCOVERY_PATH,
            get(|| async { StatusCode::NOT_FOUND }),
        )
        .fallback(move |uri: Uri| {
            let calls = fallback_calls.clone();
            async move {
                // A malformed appended endpoint must not hide traffic behind
                // a route miss when a test asserts zero backend requests.
                calls.lock().unwrap().push((uri.to_string(), Value::Null));
                StatusCode::NOT_FOUND
            }
        });
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (endpoint, calls, task)
}
fn assert_props(call: &(String, Value)) {
    assert!(call.0.starts_with("/props?"), "{call:?}");
    let url = reqwest::Url::parse(&format!("http://localhost{}", call.0)).unwrap();
    let query: Vec<_> = url.query_pairs().collect();
    assert_eq!(query.len(), 2);
    assert!(query
        .iter()
        .any(|(k, v)| k == "model" && v == "models/llama"));
    assert!(query.iter().any(|(k, v)| k == "autoload" && v == "false"));
}
async fn headers(socket: &mut TcpStream) -> String {
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"\r\n\r\n") {
        let mut b = [0];
        socket.read_exact(&mut b).await.unwrap();
        bytes.push(b[0]);
        assert!(bytes.len() < 16384);
    }
    String::from_utf8(bytes).unwrap()
}
async fn send_json(socket: &mut TcpStream, value: &Value) {
    let body = value.to_string();
    socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
}
async fn accept_props(listener: &TcpListener) -> TcpStream {
    let (mut socket, _) = pumas_library::test_http::accept(listener).await.unwrap();
    let header = headers(&mut socket).await;
    assert!(header.starts_with("GET /props?"), "{header}");
    let target = header.split_whitespace().nth(1).unwrap();
    assert_props(&(target.into(), Value::Null));
    socket
}
async fn eof(socket: &mut TcpStream) {
    tokio::time::timeout(Duration::from_secs(7), async {
        let mut b = [0];
        loop {
            match socket.read(&mut b).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
    })
    .await
    .expect("original backend connection must close");
}
async fn no_replay(listener: &TcpListener) {
    assert!(
        pumas_library::test_http::nobody_connected(listener).await,
        "unexpected backend replay/POST"
    );
}

#[tokio::test]
async fn finite_named_and_facade_image_and_mixed_http_preserve_canonical_projection() {
    for named in [true, false] {
        for variant in 0..3 {
            let (endpoint, calls, backend) = backend(reply()).await;
            let (_root, state) = fixture(&endpoint, Some("image-to-text")).await;
            let input = match variant {
                0 => image("png", PNG),
                1 => image("jpeg", JPEG),
                _ => mixed(named),
            };
            let mut body = request(named, input);
            if variant == 1 {
                body["options"] = json!({"kind":"text_generation","max_tokens":2048});
            }
            let (public, server) = public_server(state.clone()).await;
            let response = reqwest::Client::new()
                .post(format!("{public}/v1/model-operations"))
                .json(&body)
                .send()
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                StatusCode::OK,
                "named={named} variant={variant}"
            );
            let result: Value = response.json().await.unwrap();
            assert_eq!(
                result,
                json!({"contract_version":1,"request_id":"vision-http-17","result":{"kind":"text","text":"Two colored pixels.","finish_reason":"stop"}})
            );
            {
                let calls = calls.lock().unwrap();
                assert_eq!(
                    calls.len(),
                    3,
                    "one declaration probe plus final gateway probe"
                );
                for call in &calls[..calls.len() - 1] {
                    assert_props(call);
                }
                let wire = &calls.last().unwrap().1;
                assert_eq!(wire["model"], "models/llama");
                assert_eq!(wire["max_tokens"], if variant == 1 { 2048 } else { 512 });
                assert!(wire.get("request_id").is_none());
                assert_eq!(wire["stream"], false);
                if variant == 2 {
                    assert_eq!(wire["messages"][0]["role"], "system");
                    assert_eq!(wire["messages"][1]["content"][0]["text"], "Compare: ");
                    assert_eq!(
                        wire["messages"][1]["content"][1]["image_url"]["url"],
                        format!("data:image/png;base64,{}", STANDARD.encode(PNG))
                    );
                    assert_eq!(
                        wire["messages"][1]["content"][3]["image_url"]["url"],
                        format!("data:image/jpeg;base64,{}", STANDARD.encode(JPEG))
                    );
                } else {
                    let (mime, bytes) = if variant == 0 {
                        ("png", PNG)
                    } else {
                        ("jpeg", JPEG)
                    };
                    assert_eq!(
                        wire["messages"][0]["content"][1]["image_url"]["url"],
                        format!("data:image/{mime};base64,{}", STANDARD.encode(bytes))
                    );
                }
            }
            state.shutdown_request.request();
            server.await.unwrap().unwrap();
            backend.abort();
            let _ = backend.await;
        }
    }
}

#[tokio::test]
async fn a_saved_output_limit_replaces_the_vision_fallback_on_llama_cpp() {
    let (endpoint, calls, backend) = backend(reply()).await;
    let (_root, state) = fixture(&endpoint, Some("image-to-text")).await;
    // A GGUF without a chat template, and a saved Maximum Output Tokens.
    let model_root = state
        .api
        .model_library()
        .library_root()
        .join("models/llama");
    let mut gguf = b"GGUF".to_vec();
    gguf.extend_from_slice(&3_u32.to_le_bytes());
    gguf.extend_from_slice(&0_u64.to_le_bytes());
    gguf.extend_from_slice(&0_u64.to_le_bytes());
    std::fs::write(model_root.join("llama.gguf"), gguf).unwrap();
    std::fs::write(
        model_root.join("metadata.json"),
        serde_json::to_vec(&json!({
            "model_id": "models/llama",
            "model_type": "llm",
            "task_type_primary": "image-to-text",
            "inference_settings": [
                {"key": "max_tokens", "label": "Maximum Output Tokens", "param_type": "Integer", "default": 64}
            ],
            "inference_settings_revision": 2
        }))
        .unwrap(),
    )
    .unwrap();
    let (public, server) = public_server(state.clone()).await;
    for (options, expected) in [(None, 64), (Some(2048), 2048)] {
        let mut body = request(true, image("png", PNG));
        if let Some(limit) = options {
            body["options"] = json!({"kind": "text_generation", "max_tokens": limit});
        }
        let response = reqwest::Client::new()
            .post(format!("{public}/v1/model-operations"))
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let wire = calls.lock().unwrap().last().unwrap().1.clone();
        // The saved value, unless the request states its own limit.
        assert_eq!(wire["max_tokens"], expected, "{wire}");
    }
    state.shutdown_request.request();
    server.await.unwrap().unwrap();
    backend.abort();
    let _ = backend.await;
}

#[tokio::test]
async fn image_descriptor_requires_selected_semantics_supported_profile_and_live_props() {
    for case in [
        "available",
        "unknown",
        "wrong_task",
        "router",
        "disabled",
        "managed_without_session",
        "unsupported_provider",
        "endpoint_query",
        "endpoint_fragment",
    ] {
        let (endpoint, calls, backend) = backend(reply()).await;
        let endpoint = match case {
            "endpoint_query" => format!("{endpoint}?untrusted=1"),
            "endpoint_fragment" => format!("{endpoint}#untrusted"),
            _ => endpoint,
        };
        let task = match case {
            "unknown" => None,
            "wrong_task" => Some("text-generation"),
            _ => Some("image-to-text"),
        };
        let (_root, state) = fixture(&endpoint, task).await;
        let mut config = profile(&state).await;
        match case {
            "router" => config.provider_mode = RuntimeProviderMode::LlamaCppRouter,
            "disabled" => config.enabled = false,
            "managed_without_session" => config.management_mode = RuntimeManagementMode::Managed,
            "unsupported_provider" => {
                let mut served = state
                    .api
                    .find_served_model("models/llama", None, None)
                    .await
                    .unwrap()
                    .unwrap();
                state
                    .api
                    .record_unserved_model("models/llama", None, None, None)
                    .await
                    .unwrap();
                config.provider = RuntimeProviderId::OnnxRuntime;
                config.provider_mode = RuntimeProviderMode::OnnxServe;
                config.management_mode = RuntimeManagementMode::Managed;
                config.endpoint_url = None;
                served.provider = RuntimeProviderId::OnnxRuntime;
                state
                    .api
                    .upsert_runtime_profile(config.clone())
                    .await
                    .unwrap();
                state.api.record_served_model(served).await.unwrap();
            }
            _ => {}
        }
        if case != "unsupported_provider" {
            state.api.upsert_runtime_profile(config).await.unwrap();
        }
        let before_capability_query = calls.lock().unwrap().clone();
        let value = caps(state).await;
        assert_eq!(value["capabilities"].as_array().unwrap().len(), 13);
        let descriptor = &value["capabilities"][6];
        assert_eq!(descriptor["capability"], "image_to_text");
        assert_eq!(descriptor["semantic_task"], "image_to_text");
        assert_eq!(descriptor["streaming"], false);
        assert_eq!(
            descriptor["input_formats"],
            json!(["png_base64", "jpeg_base64", "messages_image"])
        );
        assert_eq!(descriptor["output_formats"], json!(["text"]));
        // Router and dedicated sessions both report per-model modalities.
        if matches!(case, "available" | "router") {
            assert_eq!(descriptor["availability"]["state"], "available", "{case}");
            assert_eq!(calls.lock().unwrap().len(), 1);
        } else {
            let reason = match case {
                "unknown" => "unknown_model_task",
                "wrong_task" => "model_task_mismatch",
                "managed_without_session" | "endpoint_query" | "endpoint_fragment" => {
                    "runtime_unavailable"
                }
                _ => "unsupported_adapter",
            };
            assert_eq!(
                descriptor["availability"]["reason"], reason,
                "{case}: {value}"
            );
            let observed = calls.lock().unwrap().clone();
            assert!(observed.is_empty(), "{case} reached backend: before_query={before_capability_query:?}, after_query={observed:?}");
        }
        backend.abort();
        let _ = backend.await;
    }
}

#[tokio::test]
async fn codec_format_count_and_option_errors_precede_every_backend_probe() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let (_root, state) = fixture(&endpoint, Some("image-to-text")).await;
    for named in [true, false] {
        let mut corrupt = PNG.to_vec();
        corrupt[20] ^= 1;
        let mut cases = vec![
            request(named, image("png", JPEG)),
            request(named, image("png", &corrupt)),
            request(named, image("jpeg", &JPEG[..JPEG.len() - 2])),
        ];
        let mut count = mixed(named);
        count["messages"][1]["content"] = json!(vec![image("png", PNG); 5]);
        cases.push(request(named, count));
        for options in [
            json!({"kind":"text_generation","max_tokens":0}),
            json!({"kind":"text_generation","temperature":-1}),
            json!({"kind":"text_generation","top_p":1.1}),
        ] {
            let mut value = request(named, image("png", PNG));
            value["options"] = options;
            cases.push(value);
        }
        let mut wrong_output = request(named, image("png", PNG));
        wrong_output["output"] = json!("png_base64");
        cases.push(wrong_output);
        let mut streaming = request(named, image("png", PNG));
        streaming["stream"] = json!(true);
        cases.push(streaming);
        let mut unknown = request(named, image("png", PNG));
        unknown["input"]["url"] = json!("http://forbidden.invalid/image.png");
        cases.push(unknown);
        for value in cases {
            let response = tokio::select! { response = operation(state.clone(),value) => response, request=pumas_library::test_http::accept(&listener)=>panic!("invalid image reached provider: {request:?}") };
            assert!(matches!(
                response.status(),
                StatusCode::BAD_REQUEST
                    | StatusCode::PAYLOAD_TOO_LARGE
                    | StatusCode::UNPROCESSABLE_ENTITY
            ));
            assert_eq!(
                json_body(response).await["error"]["outcome"],
                "not_admitted"
            );
            no_replay(&listener).await;
        }
    }
}

#[tokio::test]
async fn alias_and_profile_ambiguity_refuse_without_backend_post() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let (_root, state) = fixture(&endpoint, Some("image-to-text")).await;
    record(&state, &endpoint, "llama-second", "llama").await;
    for named in [true, false] {
        for selector in ["alias", "canonical", "wrong_profile"] {
            let mut value = request(named, image("png", PNG));
            if selector == "canonical" {
                value["model"] = json!("models/llama");
            }
            if selector == "wrong_profile" {
                value["profile"] = json!("absent-profile");
            }
            let response = operation(state.clone(), value).await;
            assert!(matches!(
                response.status(),
                StatusCode::CONFLICT | StatusCode::NOT_FOUND
            ));
            assert_eq!(
                json_body(response).await["error"]["outcome"],
                "not_admitted"
            );
            no_replay(&listener).await;
        }
    }
}

#[tokio::test]
async fn final_props_guard_rejects_false_oversize_redirect_and_slow_body_without_post() {
    for named in [true, false] {
        for case in [
            "false",
            "sleeping",
            "no_build",
            "oversize",
            "redirect",
            "slow_body",
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let (_root, state) = fixture(&endpoint, Some("image-to-text")).await;
            let backend = tokio::spawn(async move {
                let mut socket = accept_props(&listener).await;
                send_json(&mut socket, &props()).await;
                drop(socket);
                let mut socket = accept_props(&listener).await;
                match case {
                    "oversize"=> socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 65537\r\nConnection: close\r\n\r\n").await.unwrap(),
                    "redirect"=> socket.write_all(b"HTTP/1.1 302 Found\r\nLocation: /v1/chat/completions\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap(),
                    "slow_body"=> {socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\n{").await.unwrap(); eof(&mut socket).await;},
                    _=> {let mut value = props(); match case {"false"=>value["modalities"]["vision"] = json!(false),"sleeping"=>value["is_sleeping"] = json!(true),_=>value["build_info"] = json!("")}; send_json(&mut socket,&value).await;}
                }
                listener
            });
            let response = tokio::time::timeout(
                Duration::from_secs(8),
                operation(state, request(named, image("png", PNG))),
            )
            .await
            .unwrap();
            assert_eq!(
                response.status(),
                StatusCode::SERVICE_UNAVAILABLE,
                "{named}/{case}"
            );
            assert_eq!(
                json_body(response).await["error"]["outcome"],
                "not_admitted"
            );
            let listener = backend.await.unwrap();
            no_replay(&listener).await;
        }
    }
}

#[tokio::test]
async fn external_profile_change_during_final_props_body_refuses_before_post() {
    for named in [true, false] {
        for disabled in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let (_root, state) = fixture(&endpoint, Some("image-to-text")).await;
            let (started, started_rx) = oneshot::channel();
            let (release, release_rx) = oneshot::channel();
            let backend = tokio::spawn(async move {
                let mut socket = accept_props(&listener).await;
                send_json(&mut socket, &props()).await;
                drop(socket);
                let mut socket = accept_props(&listener).await;
                let body = props().to_string();
                socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{{",body.len()).as_bytes()).await.unwrap();
                started.send(()).unwrap();
                release_rx.await.unwrap();
                socket.write_all(&body.as_bytes()[1..]).await.unwrap();
                listener
            });
            let request_state = state.clone();
            let pending = tokio::spawn(async move {
                operation(request_state, request(named, image("png", PNG))).await
            });
            tokio::time::timeout(Duration::from_secs(5), started_rx)
                .await
                .unwrap()
                .unwrap();
            let mut config = profile(&state).await;
            if disabled {
                config.enabled = false;
            } else {
                config.provider_mode = RuntimeProviderMode::LlamaCppRouter;
            }
            state.api.upsert_runtime_profile(config).await.unwrap();
            release.send(()).unwrap();
            let response = pending.await.unwrap();
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(
                json_body(response).await["error"]["outcome"],
                "not_admitted"
            );
            let listener = backend.await.unwrap();
            no_replay(&listener).await;
        }
    }
}

#[tokio::test]
async fn incoherent_provider_model_or_tool_result_is_unknown_and_never_replayed() {
    for case in ["missing_model", "alias_model", "wrong_model", "tool_calls"] {
        let mut value = reply();
        match case {
            "missing_model" => {
                value.as_object_mut().unwrap().remove("model");
            }
            "alias_model" => value["model"] = json!("llama"),
            "wrong_model" => value["model"] = json!("models/other"),
            _ => value["choices"][0]["message"]["tool_calls"] = json!([{}]),
        }
        let (endpoint, calls, backend) = backend(value).await;
        let (_root, state) = fixture(&endpoint, Some("image-to-text")).await;
        let response = operation(state, request(true, image("png", PNG))).await;
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        let result = json_body(response).await;
        assert_eq!(result["error"]["code"], "invalid_provider_result");
        assert_eq!(result["error"]["outcome"], "unknown");
        assert_eq!(
            calls
                .lock()
                .unwrap()
                .iter()
                .filter(|(method, _)| method == "POST")
                .count(),
            1
        );
        backend.abort();
        let _ = backend.await;
    }
}

#[tokio::test]
async fn actual_http_disconnect_and_shutdown_close_held_probe_or_post_without_replay() {
    for named in [true, false] {
        for after_post in [false, true] {
            for shutdown in [false, true] {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let endpoint = format!("http://{}", listener.local_addr().unwrap());
                let (_root, state) = fixture(&endpoint, Some("image-to-text")).await;
                let (started, started_rx) = oneshot::channel();
                let backend = tokio::spawn(async move {
                    let probes = 2;
                    for index in 0..probes {
                        let mut socket = accept_props(&listener).await;
                        if !after_post && index == probes - 1 {
                            let body = props().to_string();
                            socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{{",body.len()).as_bytes()).await.unwrap();
                            started.send(()).unwrap();
                            eof(&mut socket).await;
                            return listener;
                        }
                        send_json(&mut socket, &props()).await;
                    }
                    let (mut socket, _) =
                        pumas_library::test_http::accept(&listener).await.unwrap();
                    let wire = backend_request(&mut socket).await;
                    assert!(wire.starts_with("POST /v1/chat/completions "));
                    assert!(wire.contains("\"model\":\"models/llama\""));
                    started.send(()).unwrap();
                    eof(&mut socket).await;
                    listener
                });
                let (public, server) = public_server(state.clone()).await;
                let mut caller = TcpStream::connect(public.trim_start_matches("http://"))
                    .await
                    .unwrap();
                let body = request(named, image("png", PNG)).to_string();
                caller.write_all(format!("POST /v1/model-operations HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
                tokio::time::timeout(Duration::from_secs(5), started_rx)
                    .await
                    .unwrap()
                    .unwrap();
                if shutdown {
                    state.shutdown_request.request();
                } else {
                    drop(caller);
                }
                let listener = tokio::time::timeout(Duration::from_secs(5), backend)
                    .await
                    .unwrap()
                    .unwrap();
                no_replay(&listener).await;
                state.shutdown_request.request();
                server.await.unwrap().unwrap();
            }
        }
    }
}

#[tokio::test]
async fn image_embeddings_pass_the_vision_guard_on_the_embeddings_route() {
    // Embedding routes carry no generation lifetime; the vision guard must
    // still run (and pass) instead of refusing every image embedding.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let (get_calls, post_calls) = (calls.clone(), calls.clone());
    let app = Router::new()
        .route(
            "/props",
            get(move |uri: Uri| {
                let calls = get_calls.clone();
                async move {
                    calls.lock().unwrap().push((uri.to_string(), Value::Null));
                    Json(props())
                }
            }),
        )
        .route(
            "/v1/embeddings",
            post(move |Json(body): Json<Value>| {
                let calls = post_calls.clone();
                async move {
                    calls.lock().unwrap().push(("POST".into(), body));
                    Json(json!({"data":[{"index":0,"embedding":[0.6,0.8]}]}))
                }
            }),
        );
    let backend = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let (_root, state) = fixture(&endpoint, Some("feature-extraction")).await;
    let mut record = state
        .api
        .model_library()
        .index()
        .get("models/llama")
        .unwrap()
        .unwrap();
    record.model_type = "embedding".into();
    state.api.model_library().index().upsert(&record).unwrap();
    // llama.cpp derives image input from the projector beside the weights.
    let model_root = std::path::Path::new(&record.path);
    std::fs::write(model_root.join("llama.gguf"), b"weights").unwrap();
    std::fs::write(model_root.join("mmproj-llama.gguf"), b"projector").unwrap();

    let declared = caps(state.clone()).await;
    let multimodal = declared["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["capability"] == "multimodal_embedding")
        .unwrap()
        .clone();
    assert_eq!(
        multimodal["availability"]["state"], "available",
        "{multimodal}"
    );

    let (public, server) = public_server(state.clone()).await;
    let response = reqwest::Client::new()
        .post(format!("{public}/v1/model-operations"))
        .json(&json!({
            "contract_version": 1,
            "request_id": "embed-image-1",
            "model": "llama",
            "capability": "multimodal_embedding",
            "input": image("png", PNG),
            "output": "embeddings_float32"
        }))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let result: Value = response.json().await.unwrap();
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["result"]["kind"], "embeddings");
    assert_eq!(result["result"]["vectors"].as_array().unwrap().len(), 1);
    assert!(calls.lock().unwrap().iter().any(|(kind, _)| kind == "POST"));

    state.shutdown_request.request();
    server.await.unwrap().unwrap();
    backend.abort();
    let _ = backend.await;
}

/// A synthetic llama.cpp server for one model whose runtime declares
/// `inputs`/`outputs` and reports `live` modalities loaded.
async fn declaring_backend(
    inputs: Value,
    outputs: Value,
    live: Value,
    reply: Value,
) -> (String, Calls, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let calls: Calls = Arc::new(Mutex::new(Vec::new()));
    let (models_calls, props_calls, post_calls) = (calls.clone(), calls.clone(), calls.clone());
    let models = json!({"object":"list","data":[{"id":"models/llama","object":"model",
        "architecture":{"input_modalities":inputs,"output_modalities":outputs}}]});
    let app = Router::new()
        .route(
            "/v1/models",
            get(move || {
                let calls = models_calls.clone();
                let models = models.clone();
                async move {
                    calls.lock().unwrap().push(("/v1/models".into(), Value::Null));
                    Json(models)
                }
            }),
        )
        .route(
            "/props",
            get(move |uri: Uri| {
                let calls = props_calls.clone();
                let live = live.clone();
                async move {
                    calls.lock().unwrap().push((uri.to_string(), Value::Null));
                    Json(json!({"modalities":live,"is_sleeping":false,"build_info":"controlled-synthetic-backend"}))
                }
            }),
        )
        .route(
            "/v1/chat/completions",
            post({
                let calls = post_calls.clone();
                let reply = reply.clone();
                move |Json(body): Json<Value>| {
                    let calls = calls.clone();
                    let reply = reply.clone();
                    async move {
                        calls.lock().unwrap().push(("/v1/chat/completions".into(), body));
                        Json(reply)
                    }
                }
            }),
        )
        .route(
            "/v1/systemone",
            post(move |Json(body): Json<Value>| {
                let calls = post_calls.clone();
                async move {
                    calls.lock().unwrap().push(("/v1/systemone".into(), body));
                    Json(json!({"model":"d1","answers":{"speaking":{"type":"noul","noul":0.9}},
                        "usage":{"input_tokens":40,"output_tokens":0}}))
                }
            }),
        );
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (endpoint, calls, task)
}

/// Gives the fixture model a category and weights with a projector beside them.
async fn with_projector(state: &AppState, model_type: &str) {
    let index = state.api.model_library().index();
    let mut record = index.get("models/llama").unwrap().unwrap();
    record.model_type = model_type.into();
    index.upsert(&record).unwrap();
    let root = std::path::Path::new(&record.path);
    std::fs::write(root.join("llama.gguf"), b"weights").unwrap();
    std::fs::write(root.join("mmproj-llama.gguf"), b"projector").unwrap();
}

fn speech(samples: usize) -> Value {
    json!({"kind":"audio","encoding":"pcm_s16le","sample_rate_hz":16000,"channels":1,
        "sample_count":samples,"data_base64":STANDARD.encode(vec![0u8; samples * 2])})
}

#[tokio::test]
async fn a_model_without_a_task_is_described_by_its_runtime_and_takes_audio_in_chat() {
    let (endpoint, calls, backend) = declaring_backend(
        json!(["text", "audio"]),
        json!(["text", "audio"]),
        json!({"vision":false,"audio":true}),
        reply(),
    )
    .await;
    let (_root, state) = fixture(&endpoint, Some("unknown")).await;
    with_projector(&state, "audio").await;

    let value = caps(state.clone()).await;
    assert_eq!(
        value["modalities"],
        json!({"input":["text","audio"],"output":["text","audio"]}),
        "{value}"
    );
    let capability = |name: &str| {
        value["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["capability"] == name)
            .unwrap()
            .clone()
    };
    let chat = capability("chat_generation");
    assert_eq!(chat["availability"]["state"], "available", "{chat}");
    assert_eq!(chat["input_modalities"], json!(["text", "audio"]));
    assert!(chat["option_bounds"]
        .as_array()
        .unwrap()
        .iter()
        .any(|bound| bound["option"] == "audio_seconds"));
    // No image is declared, so image description stays unavailable.
    assert_ne!(
        capability("image_to_text")["availability"]["state"],
        "available"
    );
    assert_eq!(
        capability("decision")["availability"]["reason"],
        "model_task_mismatch"
    );

    calls.lock().unwrap().clear();
    let response = operation(
        state.clone(),
        json!({"contract_version":1,"request_id":"audio-chat-1","model":"llama","output":"text",
            "input":{"kind":"messages","messages":[{"role":"user","content":[
                {"kind":"text","text":"What is said?"},speech(1600)]}]}}),
    )
    .await;
    let status = response.status();
    let body = json_body(response).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["result"]["text"], "Two colored pixels.", "{body}");
    let calls = calls.lock().unwrap().clone();
    let (_, sent) = calls
        .iter()
        .find(|(path, _)| path == "/v1/chat/completions")
        .expect("chat posted");
    let content = &sent["messages"][0]["content"];
    assert_eq!(content[0]["text"], "What is said?");
    assert_eq!(content[1]["type"], "input_audio");
    assert_eq!(content[1]["input_audio"]["format"], "wav");
    let wav = STANDARD
        .decode(content[1]["input_audio"]["data"].as_str().unwrap())
        .unwrap();
    assert_eq!(wav.len(), 44 + 3200);
    assert_eq!(&wav[..4], b"RIFF");
    assert_eq!(&wav[8..16], b"WAVEfmt ");
    assert_eq!(u16::from_le_bytes([wav[20], wav[21]]), 1, "PCM format tag");
    assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 16000);
    backend.abort();
}

#[tokio::test]
async fn undeclared_audio_is_refused_naming_what_the_model_accepts() {
    let (endpoint, calls, backend) = declaring_backend(
        json!(["text", "image"]),
        json!(["text"]),
        json!({"vision":true}),
        reply(),
    )
    .await;
    let (_root, state) = fixture(&endpoint, Some("image-text-to-text")).await;
    with_projector(&state, "vlm").await;
    calls.lock().unwrap().clear();
    let response = operation(
        state,
        json!({"contract_version":1,"request_id":"audio-chat-2","model":"llama","output":"text",
            "input":{"kind":"messages","messages":[{"role":"user","content":[speech(160)]}]}}),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body = json_body(response).await;
    assert_eq!(body["error"]["code"], "unsupported_modality", "{body}");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("chat_generation accepts text, image"),
        "{message}"
    );
    assert!(calls
        .lock()
        .unwrap()
        .iter()
        .all(|(path, _)| !path.starts_with("/v1/chat")));
    backend.abort();
}

#[tokio::test]
async fn decision_audio_is_sent_as_wav_files_to_a_declared_decision_model() {
    let (endpoint, calls, backend) = declaring_backend(
        json!(["text", "image", "audio"]),
        json!(["decisions"]),
        json!({"vision":true,"audio":true}),
        reply(),
    )
    .await;
    let (_root, state) = fixture(&endpoint, Some("any-to-any")).await;
    with_projector(&state, "decision").await;
    let value = caps(state.clone()).await;
    let decision = value["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["capability"] == "decision")
        .unwrap()
        .clone();
    assert_eq!(decision["availability"]["state"], "available", "{decision}");
    assert_eq!(
        decision["input_modalities"],
        json!(["text", "image", "audio"])
    );
    assert_eq!(decision["output_modalities"], json!(["json"]));
    assert_eq!(value["modalities"]["output"], json!(["json"]));

    let mut clip = speech(800);
    clip.as_object_mut().unwrap().remove("kind");
    calls.lock().unwrap().clear();
    let body = json_body(
        operation(
            state,
            json!({"contract_version":1,"request_id":"decide-audio","model":"llama","output":"decisions",
                "input":{"kind":"decision","state":{},"audio":[clip],
                    "questions":{"speaking":{"type":"noul","instructions":"Is someone speaking?"}}}}),
        )
        .await,
    )
    .await;
    assert_eq!(body["result"]["answers"]["speaking"]["noul"], 0.9, "{body}");
    let calls = calls.lock().unwrap().clone();
    let (_, sent) = calls
        .iter()
        .find(|(path, _)| path == "/v1/systemone")
        .expect("decision posted");
    let files = sent["files"].as_array().unwrap();
    assert_eq!(files.len(), 1);
    let url = files[0].as_str().unwrap();
    let wav = STANDARD
        .decode(
            url.strip_prefix("data:audio/wav;base64,")
                .expect("WAV data URL"),
        )
        .unwrap();
    assert_eq!(wav.len(), 44 + 1600);
    assert!(sent.get("images").is_none());
    backend.abort();
}

fn find_capability(value: &Value, name: &str) -> Value {
    value["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["capability"] == name)
        .unwrap()
        .clone()
}

fn bound<'a>(capability: &'a Value, option: &str) -> Option<&'a Value> {
    capability["option_bounds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|bound| bound["option"] == option)
}

#[tokio::test]
async fn a_recorded_audio_language_task_chats_with_audio_and_advertises_message_bounds() {
    let (endpoint, _calls, backend) = declaring_backend(
        json!(["text", "audio"]),
        json!(["text"]),
        json!({"vision":false,"audio":true}),
        reply(),
    )
    .await;
    let (_root, state) = fixture(&endpoint, Some("audio-text-to-text")).await;
    with_projector(&state, "audio").await;
    let value = caps(state).await;
    let chat = find_capability(&value, "chat_generation");
    assert_eq!(chat["availability"]["state"], "available", "{chat}");
    assert_eq!(chat["input_modalities"], json!(["text", "audio"]));
    for option in ["message_count", "content_parts", "audio_seconds"] {
        assert!(bound(&chat, option).is_some(), "{option}: {chat}");
    }
    // No image is declared, so no image bounds are advertised.
    assert!(bound(&chat, "image_count").is_none(), "{chat}");
    backend.abort();
}

#[tokio::test]
async fn an_entry_without_modality_fields_keeps_live_image_input_and_its_bounds() {
    // Older llama.cpp lists the model without architecture modalities; the
    // live session's vision flag still establishes image input.
    let (endpoint, _calls, backend) = declaring_backend(
        Value::Null,
        Value::Null,
        json!({"vision":true,"audio":false}),
        reply(),
    )
    .await;
    let (_root, state) = fixture(&endpoint, Some("image-text-to-text")).await;
    with_projector(&state, "vlm").await;
    let value = caps(state).await;
    assert!(
        value["modalities"]["input"]
            .as_array()
            .unwrap()
            .contains(&json!("image")),
        "{value}"
    );
    let chat = find_capability(&value, "chat_generation");
    assert!(chat["input_modalities"]
        .as_array()
        .unwrap()
        .contains(&json!("image")));
    let images = bound(&chat, "image_count").expect("image bounds advertised");
    assert_eq!(images["minimum"], json!(0.0), "{chat}");
    for option in ["image_bytes", "message_count", "content_parts"] {
        assert!(bound(&chat, option).is_some(), "{option}: {chat}");
    }
    backend.abort();
}
