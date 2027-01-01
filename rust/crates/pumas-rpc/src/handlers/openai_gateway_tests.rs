use super::*;
use crate::provider_clients::LlamaCppRouterClient;
use crate::server::AppState;
use axum::body::{to_bytes, Bytes};
use axum::extract::{OriginalUri, State};
use axum::http::{header, StatusCode};
use pumas_app_manager::SizeCalculator;
use pumas_library::access::Principal;
use pumas_library::models::{
    RuntimeDeviceMode, RuntimeEndpointUrl, RuntimeProfileId, RuntimeProviderId,
    ServedModelLoadState, ServingEndpointStatus, ServingStatusSnapshot,
};
use pumas_library::{
    OnnxEmbeddingBackendKind, OnnxLoadOptions, OnnxLoadRequest, OnnxSessionManager,
    ProviderBehavior,
};
use serde_json::{json, Value};
use std::time::Duration;
use std::{collections::HashMap, path::PathBuf, sync::Arc};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, Notify, RwLock};

fn loaded_status(model_id: &str, profile_id: &str, model_alias: Option<&str>) -> ServedModelStatus {
    ServedModelStatus {
        model_id: model_id.to_string(),
        model_alias: model_alias.map(str::to_string),
        provider: RuntimeProviderId::LlamaCpp,
        profile_id: RuntimeProfileId::parse(profile_id).unwrap(),
        load_state: ServedModelLoadState::Loaded,
        device_mode: RuntimeDeviceMode::Auto,
        device_id: None,
        gpu_layers: None,
        tensor_split: None,
        context_size: None,
        keep_loaded: true,
        endpoint_url: None,
        memory_bytes: None,
        loaded_at: None,
        last_error: None,
        tool_calls: None,
        reasoning: None,
    }
}

fn snapshot(served_models: Vec<ServedModelStatus>) -> ServingStatusSnapshot {
    ServingStatusSnapshot {
        schema_version: 1,
        cursor: "serving:1".to_string(),
        endpoint: ServingEndpointStatus::not_configured(),
        served_models,
        router_profiles: Vec::new(),
        last_errors: Vec::new(),
        loads: Vec::new(),
        unloads: Vec::new(),
        failed_unloads: Vec::new(),
    }
}

async fn gateway_test_state() -> (TempDir, Arc<AppState>) {
    gateway_test_state_with_onnx_backend(OnnxEmbeddingBackendKind::fake()).await
}

async fn gateway_test_state_with_onnx_backend(
    onnx_backend: OnnxEmbeddingBackendKind,
) -> (TempDir, Arc<AppState>) {
    gateway_test_state_with_clients(onnx_backend, reqwest::Client::new()).await
}

async fn gateway_test_state_with_clients(
    onnx_backend: OnnxEmbeddingBackendKind,
    gateway_http_client: reqwest::Client,
) -> (TempDir, Arc<AppState>) {
    let temp_dir = TempDir::new().unwrap();
    let launcher_root = temp_dir.path().to_path_buf();
    let api = crate::handlers::test_support::build_test_api(&launcher_root).await;
    let onnx_session_manager = OnnxSessionManager::new(onnx_backend, 2).unwrap();
    let remote_providers = pumas_library::remote_providers::RemoteProviders::new(
        &crate::plugins::registry(),
        &api.launcher_data_dir(),
        api.secret_store(),
    );
    let request_scheduler = crate::request_scheduler::RequestScheduler::open(&api.metadata_dir());
    let state = Arc::new(AppState {
        request_scheduler,
        #[cfg(feature = "s3")]
        s3_imports: crate::s3_imports::S3Imports::unavailable(),
        shutdown_request: crate::server::ShutdownRequest::default(),
        catalog_projection: crate::catalog_projection::CatalogProjection::unavailable(),
        api: api.into(),
        version_managers: Arc::new(RwLock::new(HashMap::new())),
        size_calculator: Arc::new(Mutex::new(
            SizeCalculator::new_with_cache(launcher_root.join("launcher-data/cache")).await,
        )),
        plugin_registry: Arc::new(crate::plugins::registry()),
        gateway_http_client: gateway_http_client.into(),
        gateway_base_url: pumas_library::models::RuntimeEndpointUrl::parse(
            "http://127.0.0.1:3456/v1",
        )
        .unwrap(),
        provider_registry: ProviderRegistry::builtin(),
        llama_cpp_router_client: LlamaCppRouterClient::new(reqwest::Client::new()),
        onnx_session_manager,
        runtime_probes: Default::default(),
        owner_activity: Default::default(),
        #[cfg(feature = "inference-plugins")]
        connectors: Default::default(),
        remote_providers,
        network: Default::default(),
        trellis_runtimes: crate::trellis_runtime::TrellisRuntimes::new(
            reqwest::Client::new().into(),
            crate::trellis_runtime::RestartPolicy::resolve(None, || Ok(1 << 30)),
        ),
        sd_cpp_runtimes: crate::sd_cpp_runtime::SdCppRuntimes::new(reqwest::Client::new().into()),
    });
    (temp_dir, state)
}

fn optional_real_fixture_load_request(model_id: &str) -> Option<OnnxLoadRequest> {
    let root = std::env::var_os("PUMAS_ONNX_REAL_MODEL_ROOT")?;
    let model_path = std::env::var_os("PUMAS_ONNX_REAL_MODEL_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("onnx/model_fp16.onnx"));
    Some(
        OnnxLoadRequest::parse(
            PathBuf::from(root),
            model_path,
            model_id,
            OnnxLoadOptions::default(),
        )
        .unwrap(),
    )
}

async fn record_onnx_served_model(state: &AppState) {
    state
        .api
        .record_served_model(ServedModelStatus {
            model_id: "embeddings/nomic".to_string(),
            model_alias: Some("nomic".to_string()),
            provider: RuntimeProviderId::OnnxRuntime,
            profile_id: RuntimeProfileId::parse("onnx-cpu").unwrap(),
            load_state: ServedModelLoadState::Loaded,
            device_mode: RuntimeDeviceMode::Cpu,
            device_id: None,
            gpu_layers: None,
            tensor_split: None,
            context_size: Some(4),
            keep_loaded: true,
            endpoint_url: None,
            memory_bytes: None,
            loaded_at: None,
            last_error: None,
            tool_calls: None,
            reasoning: None,
        })
        .await
        .unwrap();
}

async fn load_onnx_session(temp_dir: &TempDir, state: &AppState) {
    let model_root = temp_dir.path().join("onnx-fixture");
    std::fs::create_dir_all(&model_root).unwrap();
    std::fs::write(model_root.join("model.onnx"), b"fake").unwrap();
    let request = OnnxLoadRequest::parse(
        &model_root,
        "model.onnx",
        "embeddings/nomic",
        OnnxLoadOptions::cpu(4).unwrap(),
    )
    .unwrap();
    state.onnx_session_manager.load(request).await.unwrap();
}

async fn record_llama_served_model(state: &AppState, endpoint_url: &str) {
    let mut profile = pumas_library::models::RuntimeProfileConfig::managed(
        RuntimeProfileId::parse("llama-cpu").unwrap(),
        RuntimeProviderId::LlamaCpp,
        pumas_library::models::RuntimeProviderMode::LlamaCppDedicated,
        "llama.cpp",
    );
    profile.management_mode = pumas_library::models::RuntimeManagementMode::External;
    profile.endpoint_url = Some(RuntimeEndpointUrl::parse(endpoint_url).unwrap());
    state.api.upsert_runtime_profile(profile).await.unwrap();
    state
        .api
        .record_served_model(ServedModelStatus {
            model_id: "models/llama".to_string(),
            model_alias: Some("llama".to_string()),
            provider: RuntimeProviderId::LlamaCpp,
            profile_id: RuntimeProfileId::parse("llama-cpu").unwrap(),
            load_state: ServedModelLoadState::Loaded,
            device_mode: RuntimeDeviceMode::Cpu,
            device_id: None,
            gpu_layers: None,
            tensor_split: None,
            context_size: Some(8),
            keep_loaded: true,
            endpoint_url: Some(RuntimeEndpointUrl::parse(endpoint_url).unwrap()),
            memory_bytes: None,
            loaded_at: None,
            last_error: None,
            tool_calls: None,
            reasoning: None,
        })
        .await
        .unwrap();
}

async fn spawn_gateway_response_server(status: StatusCode, body: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = pumas_library::test_http::accept(&listener).await.unwrap();
        let mut request_bytes = [0_u8; 1024];
        let _ = socket.read(&mut request_bytes).await;
        let reason = status.canonical_reason().unwrap_or("gateway response");
        let response = format!(
            "HTTP/1.1 {} {}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            status.as_u16(),
            reason,
            body.len(),
            body
        );
        socket.write_all(response.as_bytes()).await.unwrap();
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn proxy_response_preserves_success_status_content_type_and_body_under_limit() {
    let endpoint = spawn_gateway_response_server(StatusCode::CREATED, "created").await;
    let provider_response = reqwest::Client::new().get(endpoint).send().await.unwrap();

    let response = proxy_response(provider_response, None, &Caller::owner()).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    assert_eq!(
        response.headers().get(header::CONTENT_TYPE).unwrap(),
        "application/json"
    );
    let body = to_bytes(response.into_body(), OPENAI_GATEWAY_RESPONSE_BYTES)
        .await
        .unwrap();
    assert_eq!(body, "created");
}

#[tokio::test]
async fn proxy_response_rejects_streamed_overflow_without_content_length() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut socket, _) = pumas_library::test_http::accept(&listener).await.unwrap();
        let mut request = [0_u8; 1024];
        let _ = socket.read(&mut request).await;
        socket
            .write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: application/octet-stream\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n",
            )
            .await
            .unwrap();

        let chunk = vec![b'x'; 64 * 1024];
        let mut remaining = OPENAI_GATEWAY_RESPONSE_BYTES + 1;
        while remaining > 0 {
            let chunk_len = remaining.min(chunk.len());
            let chunk_header = format!("{chunk_len:X}\r\n");
            if socket.write_all(chunk_header.as_bytes()).await.is_err()
                || socket.write_all(&chunk[..chunk_len]).await.is_err()
                || socket.write_all(b"\r\n").await.is_err()
            {
                return;
            }
            remaining -= chunk_len;
        }
        let _ = socket.write_all(b"0\r\n\r\n").await;
    });

    let provider_response = reqwest::Client::new().get(endpoint).send().await.unwrap();
    assert!(provider_response
        .headers()
        .get(header::CONTENT_LENGTH)
        .is_none());
    let response = proxy_response(provider_response, None, &Caller::owner()).await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let body = to_bytes(response.into_body(), 1_048_576).await.unwrap();
    let error: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(error["error"]["type"], "pumas_error");
    server.await.unwrap();
}

#[tokio::test]
async fn proxy_response_maps_truncated_body_to_bad_gateway() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut socket, _) = pumas_library::test_http::accept(&listener).await.unwrap();
        let mut request = [0_u8; 1024];
        let _ = socket.read(&mut request).await;
        socket
            .write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 32\r\nconnection: close\r\n\r\nshort",
            )
            .await
            .unwrap();
        socket.shutdown().await.unwrap();
    });

    let provider_response = reqwest::Client::new().get(endpoint).send().await.unwrap();
    let response = proxy_response(provider_response, None, &Caller::owner()).await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let body = to_bytes(response.into_body(), 1_048_576).await.unwrap();
    let error: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(error["error"]["type"], "pumas_error");
    server.await.unwrap();
}

#[tokio::test]
async fn another_caller_gets_an_engine_reason_with_every_path_left_out() {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/home/someone".into());
    let told = async |path: &str, caller: Caller| {
        let body = json!({"error": {"message": format!("unsupported value {path}")}}).to_string();
        // The server takes a text that lives as long as the test.
        let endpoint = spawn_gateway_response_server(StatusCode::BAD_REQUEST, body.leak()).await;
        let answer = reqwest::Client::new().get(endpoint).send().await.unwrap();
        let answer = proxy_response(answer, None, &caller).await;
        assert_eq!(answer.status(), StatusCode::BAD_REQUEST);
        let answer = to_bytes(answer.into_body(), 1_048_576).await.unwrap();
        let answer: Value = serde_json::from_slice(&answer).unwrap();
        answer["error"]["message"].as_str().unwrap().to_owned()
    };
    let key = || Caller::from(Principal::EndpointKey("key".into()));
    assert_eq!(told(&home, key()).await, "unsupported value [path]");
    assert_eq!(told("/srv/other", key()).await, "unsupported value [path]");
    assert_eq!(
        told("/srv/other", Caller::owner()).await,
        "unsupported value /srv/other"
    );
}

async fn spawn_hanging_gateway_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (_socket, _) = pumas_library::test_http::accept(&listener).await.unwrap();
        tokio::time::sleep(Duration::from_secs(300)).await;
    });
    format!("http://{addr}")
}

async fn openai_proxy_json(state: Arc<AppState>, path: &str, body: Value) -> (StatusCode, Value) {
    let response = handle_openai_proxy(
        State(state),
        crate::access::Caller::owner(),
        OriginalUri(path.parse().unwrap()),
        None,
        Bytes::from(body.to_string()),
    )
    .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1_048_576).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

async fn openai_proxy_bytes(state: Arc<AppState>, path: &str, body: Bytes) -> (StatusCode, Value) {
    let response = handle_openai_proxy(
        State(state),
        crate::access::Caller::owner(),
        OriginalUri(path.parse().unwrap()),
        None,
        body,
    )
    .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1_048_576).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[test]
fn openai_lookup_routes_unique_alias_before_base_model_id() {
    let result = resolve_openai_served_model(
        snapshot(vec![
            loaded_status("models/example", "llama-cpu", Some("example-cpu")),
            loaded_status("models/example", "llama-gpu", Some("example-gpu")),
        ]),
        "example-gpu",
    );

    match result {
        OpenAiServedModelLookup::Found(status) => {
            assert_eq!(status.profile_id.as_str(), "llama-gpu");
        }
        other => panic!("expected a routed model, got {other:?}"),
    }
}

#[test]
fn openai_lookup_rejects_ambiguous_base_model_id() {
    let result = resolve_openai_served_model(
        snapshot(vec![
            loaded_status("models/example", "llama-cpu", Some("example-cpu")),
            loaded_status("models/example", "llama-gpu", Some("example-gpu")),
        ]),
        "models/example",
    );

    match result {
        OpenAiServedModelLookup::Ambiguous { code, message } => {
            assert_eq!(code, ModelServeErrorCode::AmbiguousModelRouting);
            assert!(message.contains("multiple served instances"));
        }
        other => panic!("expected ambiguous routing, got {other:?}"),
    }
}

#[test]
fn openai_lookup_rejects_duplicate_aliases() {
    let result = resolve_openai_served_model(
        snapshot(vec![
            loaded_status("models/one", "llama-cpu", Some("shared")),
            loaded_status("models/two", "llama-gpu", Some("shared")),
        ]),
        "shared",
    );

    match result {
        OpenAiServedModelLookup::Ambiguous { code, message } => {
            assert_eq!(code, ModelServeErrorCode::DuplicateModelAlias);
            assert!(message.contains("multiple served instances"));
        }
        other => panic!("expected duplicate alias ambiguity, got {other:?}"),
    }
}

#[test]
fn provider_request_model_id_keeps_llama_cpp_catalog_id() {
    let registry = ProviderRegistry::builtin();
    let mut llama = loaded_status("models/example", "llama-gpu", Some("example-gpu"));
    llama.provider = RuntimeProviderId::LlamaCpp;
    assert_eq!(
        provider_request_model_id(&llama, &registry),
        "models/example"
    );
}

#[test]
fn openai_gateway_policy_for_path_maps_proxy_routes() {
    assert_eq!(
        openai_gateway_policy_for_path("/v1/chat/completions").map(|policy| policy.endpoint),
        Some(OpenAiGatewayEndpoint::ChatCompletions)
    );
    assert_eq!(
        openai_gateway_policy_for_path("/v1/completions").map(|policy| policy.endpoint),
        Some(OpenAiGatewayEndpoint::Completions)
    );
    assert_eq!(
        openai_gateway_policy_for_path("/v1/embeddings").map(|policy| policy.endpoint),
        Some(OpenAiGatewayEndpoint::Embeddings)
    );
    assert_eq!(openai_gateway_policy_for_path("/v1/audio"), None);
}

#[test]
fn openai_gateway_policy_for_path_has_explicit_limits() {
    let embeddings = openai_gateway_policy_for_path("/v1/embeddings").unwrap();
    assert_eq!(
        embeddings.max_request_body_bytes,
        OPENAI_EMBEDDINGS_BODY_BYTES
    );
    assert!(!embeddings.generation);
    assert_eq!(
        embeddings.request_timeout,
        Some(OPENAI_GATEWAY_REQUEST_TIMEOUT)
    );
}

#[test]
fn generation_policy_is_duration_unbounded_for_all_generation_routes() {
    // Every registered generation route uses the shared duration-unbounded
    // transport: no client-wide, per-request total, response-read, or idle
    // deadline. Non-generation routes keep their independently bounded
    // budgets.
    for path in [
        "/v1/chat/completions",
        "/v1/completions",
        "/v1/images/generations",
    ] {
        let policy = openai_gateway_policy_for_path(path).unwrap();
        assert!(policy.generation, "{path}");
        assert_eq!(policy.request_timeout, None, "{path}");
    }
    for path in ["/v1/models", "/v1/embeddings"] {
        let policy = openai_gateway_policy_for_path(path).unwrap();
        assert!(!policy.generation, "{path}");
        assert_eq!(
            policy.request_timeout,
            Some(OPENAI_GATEWAY_REQUEST_TIMEOUT),
            "{path}"
        );
    }
    // The generation seam itself is connect-bounded only.
    assert_eq!(
        GENERATION_CONNECT_TIMEOUT,
        std::time::Duration::from_secs(10)
    );
    generation_http_client();
}

#[test]
fn provider_endpoint_capability_comes_from_registry_behavior() {
    let mut behavior = ProviderBehavior::llama_cpp();
    behavior.openai_endpoints = vec![
        OpenAiGatewayEndpoint::Models,
        OpenAiGatewayEndpoint::Embeddings,
    ];
    let registry = ProviderRegistry::from_behaviors([behavior]);

    assert!(provider_supports_openai_gateway_endpoint(
        RuntimeProviderId::LlamaCpp,
        OpenAiGatewayEndpoint::Embeddings,
        &registry
    ));
    assert!(!provider_supports_openai_gateway_endpoint(
        RuntimeProviderId::LlamaCpp,
        OpenAiGatewayEndpoint::ChatCompletions,
        &registry
    ));
}

#[tokio::test]
async fn openai_proxy_routes_onnx_embeddings_in_process() {
    let (temp_dir, state) = gateway_test_state().await;
    load_onnx_session(&temp_dir, &state).await;
    record_onnx_served_model(&state).await;

    let (status, body) = openai_proxy_json(
        state,
        "/v1/embeddings",
        json!({
            "model": "nomic",
            "input": ["search_document: hello world"],
            "dimensions": 4
        }),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.get("object").and_then(Value::as_str), Some("list"));
    assert_eq!(body.get("model").and_then(Value::as_str), Some("nomic"));
    assert_eq!(
        body.pointer("/data/0/object").and_then(Value::as_str),
        Some("embedding")
    );
    assert_eq!(
        body.pointer("/data/0/embedding")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(4)
    );
    assert_eq!(
        body.pointer("/usage/total_tokens").and_then(Value::as_u64),
        Some(3)
    );
}

async fn load_onnx_cross_encoder(temp_dir: &TempDir, state: &AppState) {
    let model_root = temp_dir.path().join("onnx-cross-encoder");
    std::fs::create_dir_all(&model_root).unwrap();
    std::fs::write(model_root.join("model.onnx"), b"fake").unwrap();
    let request = OnnxLoadRequest::parse(
        &model_root,
        "model.onnx",
        "embeddings/nomic",
        OnnxLoadOptions {
            task: pumas_library::OnnxSessionTask::Rerank {
                activation: Default::default(),
            },
            ..OnnxLoadOptions::cpu(4).unwrap()
        },
    )
    .unwrap();
    state.onnx_session_manager.load(request).await.unwrap();
}

#[tokio::test]
async fn openai_proxy_reranks_with_an_onnx_cross_encoder_most_relevant_first() {
    let (temp_dir, state) = gateway_test_state().await;
    load_onnx_cross_encoder(&temp_dir, &state).await;
    record_onnx_served_model(&state).await;

    let (status, body) = openai_proxy_json(
        state.clone(),
        "/v1/rerank",
        json!({
            "model": "nomic",
            "query": "red apple pie",
            "documents": ["green pear", "red apple pie recipe", "an apple"],
            "top_n": 2
        }),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.get("model").and_then(Value::as_str), Some("nomic"));
    let indexes: Vec<u64> = body["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|result| result["index"].as_u64().unwrap())
        .collect();
    assert_eq!(indexes, [1, 2]);
    assert!(body
        .pointer("/usage/prompt_tokens")
        .and_then(Value::as_u64)
        .is_some());

    // The session computes rerank scores only; an embedding request is refused
    // with the reason.
    let (status, body) = openai_proxy_json(
        state.clone(),
        "/v1/embeddings",
        json!({"model": "nomic", "input": "hello"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body.pointer("/error/message")
            .and_then(Value::as_str)
            .is_some_and(|message| message.contains("cross-encoder")
                || message.contains("not embeddings")
                || message.contains("not rerank")),
        "{body}"
    );

    for (invalid, reason) in [
        (
            json!({"model": "nomic", "query": "q", "documents": [{"text": "x"}]}),
            "must be a string",
        ),
        (
            json!({"model": "nomic", "query": "q", "documents": ["x"], "top_n": 0}),
            "positive integer",
        ),
        (
            json!({"model": "nomic", "query": "q", "documents": ["x"], "return_documents": true}),
            "not supported",
        ),
        (
            json!({"model": "nomic", "query": " ", "documents": ["x"]}),
            "nonblank",
        ),
    ] {
        let (status, body) = openai_proxy_json(state.clone(), "/v1/rerank", invalid).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(
            body.pointer("/error/message")
                .and_then(Value::as_str)
                .is_some_and(|message| message.contains(reason)),
            "{reason}: {body}"
        );
    }
}

#[tokio::test]
async fn openai_proxy_refuses_rerank_on_an_onnx_embedding_session_with_the_reason() {
    let (temp_dir, state) = gateway_test_state().await;
    load_onnx_session(&temp_dir, &state).await;
    record_onnx_served_model(&state).await;
    let (status, body) = openai_proxy_json(
        state,
        "/v1/rerank",
        json!({"model": "nomic", "query": "q", "documents": ["x"]}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body.pointer("/error/message")
            .and_then(Value::as_str)
            .is_some_and(|message| message.contains("embeddings, not rerank scores")),
        "{body}"
    );
}

#[tokio::test]
async fn openai_proxy_smokes_real_onnx_embedding_fixture() {
    let Some(load_request) = optional_real_fixture_load_request("embeddings/nomic") else {
        return;
    };
    let (_temp_dir, state) =
        gateway_test_state_with_onnx_backend(OnnxEmbeddingBackendKind::real()).await;
    state.onnx_session_manager.load(load_request).await.unwrap();
    record_onnx_served_model(&state).await;

    let (status, body) = openai_proxy_json(
        state,
        "/v1/embeddings",
        json!({
            "model": "nomic",
            "input": ["search_query: hello world"],
            "dimensions": 256
        }),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.get("object").and_then(Value::as_str), Some("list"));
    assert_eq!(body.get("model").and_then(Value::as_str), Some("nomic"));
    let embedding = body
        .pointer("/data/0/embedding")
        .and_then(Value::as_array)
        .unwrap();
    assert_eq!(embedding.len(), 256);
    assert!(embedding.iter().all(|value| {
        value
            .as_f64()
            .is_some_and(|component| component.is_finite())
    }));
    assert!(body
        .pointer("/usage/total_tokens")
        .and_then(Value::as_u64)
        .is_some_and(|tokens| tokens > 0));
}

#[tokio::test]
async fn openai_proxy_rejects_chat_for_onnx_embedding_provider() {
    let (_temp_dir, state) = gateway_test_state().await;
    record_onnx_served_model(&state).await;

    let (status, body) = openai_proxy_json(
        state,
        "/v1/chat/completions",
        json!({
            "model": "nomic",
            "messages": []
        }),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body.pointer("/error/code").and_then(Value::as_str),
        Some("endpoint_unavailable")
    );
}

#[tokio::test]
async fn openai_proxy_maps_onnx_not_loaded_to_openai_error() {
    let (_temp_dir, state) = gateway_test_state().await;
    record_onnx_served_model(&state).await;

    let (status, body) = openai_proxy_json(
        state,
        "/v1/embeddings",
        json!({
            "model": "nomic",
            "input": "search_document: hello"
        }),
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        body.pointer("/error/code").and_then(Value::as_str),
        Some("model_not_found")
    );
}

#[tokio::test]
async fn openai_proxy_rejects_oversized_embedding_body_before_json() {
    let (_temp_dir, state) = gateway_test_state().await;
    let body = Bytes::from(vec![b'x'; OPENAI_EMBEDDINGS_BODY_BYTES + 1]);

    let (status, body) = openai_proxy_bytes(state, "/v1/embeddings", body).await;

    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(body
        .pointer("/error/message")
        .and_then(Value::as_str)
        .is_some_and(|message| message.contains("request body exceeds")));
}

#[tokio::test]
async fn openai_proxy_rejects_malformed_json_before_provider_dispatch() {
    let (_temp_dir, state) = gateway_test_state().await;

    let (status, body) = openai_proxy_bytes(
        state,
        "/v1/embeddings",
        Bytes::from_static(b"{\"model\":\"nomic\","),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body
        .pointer("/error/message")
        .and_then(Value::as_str)
        .is_some_and(|message| message.contains("valid JSON")));
}

#[tokio::test]
async fn openai_proxy_forwards_redacted_provider_reason_and_preserves_status() {
    let endpoint = spawn_gateway_response_server(
        StatusCode::SERVICE_UNAVAILABLE,
        r#"{"error":{"message":"credential hf_test_provider_secret failed for https://example.invalid/private-provider-url","type":"provider_error"}}"#,
    )
    .await;
    let (_temp_dir, state) = gateway_test_state().await;
    record_llama_served_model(&state, endpoint.as_str()).await;

    let (status, body) = openai_proxy_json(
        state,
        "/v1/embeddings",
        json!({
            "model": "llama",
            "input": "hello"
        }),
    )
    .await;

    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        body.pointer("/error/message").and_then(Value::as_str),
        Some("credential [redacted] failed for https://example.invalid/private-provider-url")
    );
    assert_eq!(
        body.pointer("/error/type").and_then(Value::as_str),
        Some("pumas_error")
    );
    assert_eq!(
        body.pointer("/error/class").and_then(Value::as_str),
        Some("unavailable")
    );
    let encoded = body.to_string();
    assert!(!encoded.contains("hf_test_provider_secret"));
    assert!(!encoded.contains("provider_error"));
}

#[tokio::test(start_paused = true)]
async fn openai_proxy_maps_provider_timeout_to_bounded_gateway_error() {
    let endpoint = spawn_hanging_gateway_server().await;
    let (_temp_dir, state) = gateway_test_state().await;
    record_llama_served_model(&state, endpoint.as_str()).await;

    let request = tokio::spawn(openai_proxy_json(
        state,
        "/v1/embeddings",
        json!({
            "model": "llama",
            "input": "hello"
        }),
    ));
    tokio::task::yield_now().await;
    tokio::time::advance(OPENAI_GATEWAY_REQUEST_TIMEOUT + Duration::from_secs(1)).await;
    let (status, body) = request.await.unwrap();

    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(
        body.pointer("/error/type").and_then(Value::as_str),
        Some("pumas_error")
    );
    assert!(body
        .pointer("/error/message")
        .and_then(Value::as_str)
        .is_some_and(|message| !message.is_empty()));
}

#[tokio::test]
async fn openai_proxy_rejects_unknown_embedding_model() {
    let (_temp_dir, state) = gateway_test_state().await;

    let (status, body) = openai_proxy_json(
        state,
        "/v1/embeddings",
        json!({
            "model": "missing",
            "input": "hello"
        }),
    )
    .await;

    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body
        .pointer("/error/message")
        .and_then(Value::as_str)
        .is_some_and(|message| message.contains("model is not served")));
}

#[tokio::test]
async fn openai_proxy_rejects_ambiguous_embedding_alias() {
    let (_temp_dir, state) = gateway_test_state().await;
    record_onnx_served_model(&state).await;
    state
        .api
        .record_served_model(ServedModelStatus {
            model_id: "embeddings/other".to_string(),
            model_alias: Some("nomic".to_string()),
            provider: RuntimeProviderId::OnnxRuntime,
            profile_id: RuntimeProfileId::parse("onnx-cpu-alt").unwrap(),
            load_state: ServedModelLoadState::Loaded,
            device_mode: RuntimeDeviceMode::Cpu,
            device_id: None,
            gpu_layers: None,
            tensor_split: None,
            context_size: Some(4),
            keep_loaded: true,
            endpoint_url: None,
            memory_bytes: None,
            loaded_at: None,
            last_error: None,
            tool_calls: None,
            reasoning: None,
        })
        .await
        .unwrap();

    let (status, body) = openai_proxy_json(
        state,
        "/v1/embeddings",
        json!({
            "model": "nomic",
            "input": "hello"
        }),
    )
    .await;

    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        body.pointer("/error/code").and_then(Value::as_str),
        Some("duplicate_model_alias")
    );
}

fn router_sync(
    profile: &str,
    observation_state: pumas_library::models::RouterObservationState,
    catalog_state: pumas_library::models::RouterCatalogState,
) -> pumas_library::models::RouterProfileSyncStatus {
    pumas_library::models::RouterProfileSyncStatus {
        profile_id: RuntimeProfileId::parse(profile).unwrap(),
        generation: 1,
        observation_state,
        catalog_state,
        pending_model_ids: vec![],
        last_error: Some("synthetic disconnect".into()),
    }
}

async fn json_response(response: Response) -> (StatusCode, HeaderMap, Value) {
    let status = response.status();
    let headers = response.headers().clone();
    let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (status, headers, serde_json::from_slice(&body).unwrap())
}

#[tokio::test]
async fn models_list_keeps_healthy_routes_and_reports_a_lost_routers_models_unavailable() {
    use pumas_library::models::{RouterCatalogState, RouterObservationState};
    let mut value = snapshot(vec![
        loaded_status("stale", "router", Some("stale-alias")),
        loaded_status("healthy", "other", None),
    ]);
    value.router_profiles.push(router_sync(
        "router",
        RouterObservationState::Unavailable,
        RouterCatalogState::Current,
    ));
    let (status, _, body) = json_response(openai_models_snapshot_response(value.clone())).await;
    assert_eq!(status, StatusCode::OK);
    // `data` keeps meaning "routable now": only the healthy model is in it.
    assert_eq!(
        body["data"],
        json!([{"id":"healthy","object":"model","created":0,"owned_by":"pumas","profiles":["other"],
                "execution_location":"local","provider":"llama_cpp"}])
    );
    // The lost router's model is reported additively, with the reason.
    assert_eq!(
        body["unavailable"],
        json!([{
            "id": "stale-alias",
            "profiles": ["router"],
            "code": "endpoint_unavailable",
            "reason": "the llama.cpp router's model observation is unavailable; retry after it reconnects",
        }])
    );
    assert_eq!(
        resolve_openai_served_model(value.clone(), "stale-alias"),
        OpenAiServedModelLookup::Unavailable(UnroutableTarget {
            reason:
                "the llama.cpp router's model observation is unavailable; retry after it reconnects",
            retryable: true,
        })
    );
    assert!(matches!(
        resolve_openai_served_model(value, "healthy"),
        OpenAiServedModelLookup::Found(_)
    ));
}

#[tokio::test]
async fn models_list_without_problems_has_no_unavailable_field() {
    use pumas_library::models::{RouterCatalogState, RouterObservationState};
    let mut value = snapshot(vec![loaded_status("routed", "router", None)]);
    value.router_profiles.push(router_sync(
        "router",
        RouterObservationState::Current,
        RouterCatalogState::Pending,
    ));
    let (status, _, body) = json_response(openai_models_snapshot_response(value)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"][0]["id"], "routed");
    assert!(body.get("unavailable").is_none(), "{body}");
}

#[tokio::test]
async fn models_list_with_nothing_routable_while_a_router_reconnects_is_refused_with_retry_after() {
    use pumas_library::models::{RouterCatalogState, RouterObservationState};
    for observation in [
        RouterObservationState::Connecting,
        RouterObservationState::Unavailable,
    ] {
        let mut value = snapshot(vec![loaded_status("stale", "router", None)]);
        value.router_profiles.push(router_sync(
            "router",
            observation,
            RouterCatalogState::Current,
        ));
        // Nor does a cloud model that cannot be used now make it a list.
        let cloud = Err(json!({"id": "cloud:one", "code": "missing_credential"}));
        for remote in [Vec::new(), vec![cloud]] {
            let list = model_list_response(
                partition_model_list(value.clone(), Vec::new()),
                &std::collections::HashMap::new(),
                &std::collections::HashMap::new(),
                remote,
            );
            let (status, headers, body) = json_response(list).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{observation:?}");
            assert_eq!(headers[header::RETRY_AFTER], "1");
            assert_eq!(body["error"]["code"], "endpoint_unavailable");
        }
    }
}

#[tokio::test]
async fn a_cloud_model_with_a_served_models_name_is_not_listed_beside_it() {
    let value = snapshot(vec![loaded_status("local", "profile", Some("cloud:one"))]);
    let cloud = |id: &str| Ok(json!({"id": id, "provider": "cloud"}));
    let list = model_list_response(
        partition_model_list(value, Vec::new()),
        &std::collections::HashMap::new(),
        &std::collections::HashMap::new(),
        vec![cloud("cloud:one"), cloud("cloud:two")],
    );
    let (_, _, body) = json_response(list).await;
    let ids: Vec<_> = body["data"].as_array().unwrap().iter().collect();
    assert_eq!(ids.len(), 2, "{body}");
    assert_eq!(ids[0]["profiles"], json!(["profile"]), "{body}");
    assert_eq!(ids[1]["id"], "cloud:two");
}

#[tokio::test]
async fn uncertain_catalog_with_current_observation_cannot_discover_or_route() {
    use pumas_library::models::{RouterCatalogState, RouterObservationState};
    let mut value = snapshot(vec![loaded_status(
        "synthetic-model",
        "router",
        Some("synthetic-alias"),
    )]);
    value.router_profiles.push(router_sync(
        "router",
        RouterObservationState::Current,
        RouterCatalogState::Uncertain,
    ));
    // Retrying cannot help: the list answers, with the reason a restart is
    // needed, instead of a 503 that asks the client to retry.
    let (status, _, body) = json_response(openai_models_snapshot_response(value.clone())).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"], json!([]));
    assert_eq!(body["unavailable"][0]["id"], "synthetic-alias");
    assert!(body["unavailable"][0]["reason"]
        .as_str()
        .unwrap()
        .contains("restart"));
    assert_eq!(
        resolve_openai_served_model(value, "synthetic-alias"),
        OpenAiServedModelLookup::Unavailable(UnroutableTarget {
            reason: "the llama.cpp router's model state is uncertain; stop and restart its runtime profile",
            retryable: false,
        })
    );
}

/// The router would load the model again for a request that was matched to it just
/// before the unload began.
#[tokio::test]
async fn a_request_is_not_sent_to_a_model_whose_unload_began_meanwhile() {
    let (_temp, state) = gateway_test_state().await;
    // Nothing listens there: a request that is sent gets another answer.
    record_llama_served_model(&state, "http://127.0.0.1:9").await;
    let status = state.api.get_serving_status().await.unwrap();
    let served = status.snapshot.served_models[0].clone();
    let path = "/v1/chat/completions";
    let caller = crate::access::Caller::owner();
    let names = operation_names(path).unwrap();
    let ask = async || {
        let access = AccessTo {
            caller: &caller,
            operation: &names,
        };
        let answer = dispatch_served(
            state.clone(),
            access,
            Box::new(served.clone()),
            "llama".into(),
            openai_gateway_policy_for_path(path).unwrap(),
            OriginalUri(path.parse().unwrap()),
            None,
            json!({"model": "llama", "messages": [{"role": "user", "content": "hi"}]}),
            None,
            None,
        );
        json_response(answer.await).await
    };
    let unload = (state.api).begin_serving_unload(&served.model_id, &served.profile_id);
    let (code, headers, body) = ask().await;
    assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(headers.contains_key(header::RETRY_AFTER));
    let reason = body["error"]["message"].as_str().unwrap();
    assert!(reason.contains("being unloaded"), "{reason}");
    drop(unload);
    let (_, _, body) = ask().await;
    assert!(!body.to_string().contains("being unloaded"), "{body}");
}

/// The unload waits for it, so its model is there for it until it has ended.
#[tokio::test]
async fn a_request_that_an_unload_waits_for_still_finds_its_model() {
    let (_temp, state) = gateway_test_state().await;
    record_llama_served_model(&state, "http://127.0.0.1:9").await;
    let status = state.api.get_serving_status().await.unwrap();
    let served = status.snapshot.served_models[0].clone();
    let path = "/v1/chat/completions";
    let names = operation_names(path).unwrap();
    let caller = || {
        let owner = crate::access::Caller::owner();
        let start = crate::request_record::start(&state, &owner, path, None);
        let ledger = state.api.usage_ledger().unwrap();
        owner.with_record(RequestRecord::begin(&ledger, start))
    };
    let finds = async |caller: &crate::access::Caller| {
        let access = AccessTo {
            caller,
            operation: &names,
        };
        let found = find_selected_served_model(&state, access, "llama", None).await;
        matches!(found.unwrap(), OpenAiServedModelLookup::Found(_))
    };
    let (before, after) = (caller(), caller());
    assert!(finds(&before).await);
    let _unload = (state.api).begin_serving_unload(&served.model_id, &served.profile_id);
    assert!(finds(&before).await);
    assert!(!finds(&after).await);
    let access = AccessTo {
        caller: &before,
        operation: &names,
    };
    let answer = dispatch_served(
        state.clone(),
        access,
        Box::new(served),
        "llama".into(),
        openai_gateway_policy_for_path(path).unwrap(),
        OriginalUri(path.parse().unwrap()),
        None,
        json!({"model": "llama", "messages": [{"role": "user", "content": "hi"}]}),
        None,
        None,
    );
    let (_, _, body) = json_response(answer.await).await;
    assert!(!body.to_string().contains("being unloaded"), "{body}");
}

#[tokio::test]
async fn a_request_for_a_model_its_router_cannot_route_gives_the_listed_reason() {
    use pumas_library::models::{RouterCatalogState, RouterObservationState};
    let (_temp, state) = gateway_test_state().await;
    record_llama_served_model(&state, "http://127.0.0.1:9").await;
    let chat = || {
        Bytes::from(
            json!({"model": "llama", "messages": [{"role": "user", "content": "hi"}]}).to_string(),
        )
    };
    for (generation, observation, catalog, retry_after, reason) in [
        (
            1,
            RouterObservationState::Current,
            RouterCatalogState::Uncertain,
            false,
            "the llama.cpp router's model state is uncertain; stop and restart its runtime profile",
        ),
        (
            2,
            RouterObservationState::Connecting,
            RouterCatalogState::Current,
            true,
            "the llama.cpp router's model observation is connecting; retry shortly",
        ),
    ] {
        let mut sync = router_sync("llama-cpu", observation, catalog);
        sync.generation = generation;
        state.api.record_router_profile_sync_for_test(sync).unwrap();
        let response = handle_openai_proxy(
            State(state.clone()),
            crate::access::Caller::owner(),
            OriginalUri("/v1/chat/completions".parse().unwrap()),
            None,
            chat(),
        )
        .await;
        let (status, headers, body) = json_response(response).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert_eq!(body["error"]["code"], "endpoint_unavailable");
        assert_eq!(body["error"]["message"], reason);
        // Retrying cannot repair an uncertain catalog, so no Retry-After.
        assert_eq!(
            headers.contains_key(header::RETRY_AFTER),
            retry_after,
            "{observation:?} {catalog:?}"
        );
        // The model list gives the same reason (while a router reconnects
        // with nothing else routable, the whole list is a 503 instead).
        if !retry_after {
            let (_, _, listed) = json_response(
                handle_openai_models(State(state.clone()), crate::access::Caller::owner())
                    .await
                    .into_response(),
            )
            .await;
            assert_eq!(listed["unavailable"][0]["reason"], reason, "{listed}");
        }
    }
}

#[test]
fn image_capability_is_additive_and_excludes_text_models() {
    let text = loaded_status("text", "text-profile", None);
    assert!(openai_model_entry(text.clone())
        .get("capabilities")
        .is_none());
    let mut image = text;
    image.provider = RuntimeProviderId::Torch;
    assert_eq!(
        openai_model_entry(image)["capabilities"],
        json!(["image_generation"])
    );
}

#[test]
fn model_entries_say_what_serves_the_model_and_what_it_can_do() {
    use crate::contract::model_operations::Capability;
    let mut chat = loaded_status("chat", "chat-profile", None);
    chat.context_size = Some(8192);
    let facts = ModelListFacts {
        narrowed: false,
        not_by_endpoint: Vec::new(),
        engine_name: Some("llama.cpp".into()),
        engine_version: Some("b9082+cuda-12".into()),
        available: vec![
            Capability::ChatGeneration,
            Capability::ImageToText,
            Capability::TextEmbedding,
            Capability::Decision,
        ],
        device: None,
    };
    // The field names are the contract Community Tokens' ct-agent parses:
    // `engine` {name, version}, `capabilities` holding only the OpenAI names
    // it knows, other capabilities apart, and an integer `context_length`.
    assert_eq!(
        openai_model_entry_with(chat.clone(), None, Some(&facts)),
        json!({
            "id": "chat",
            "object": "model",
            "created": 0,
            "owned_by": "pumas",
            "engine": {"name": "llama.cpp", "version": "b9082+cuda-12"},
            "capabilities": ["chat", "text_embedding"],
            "operations": ["text_embedding", "decision"],
            "context_length": 8192
        })
    );

    // A name or version over 64 bytes would be dropped by the consumer; it
    // is omitted rather than cut.
    let long = ModelListFacts {
        narrowed: false,
        not_by_endpoint: Vec::new(),
        engine_name: Some("llama.cpp".into()),
        engine_version: Some("v".repeat(65)),
        available: vec![],
        device: None,
    };
    let entry = openai_model_entry_with(chat.clone(), None, Some(&long));
    assert_eq!(entry["engine"], json!({"name": "llama.cpp"}));
    let exact = ModelListFacts {
        narrowed: false,
        not_by_endpoint: Vec::new(),
        engine_version: Some("v".repeat(64)),
        ..long
    };
    let entry = openai_model_entry_with(chat.clone(), None, Some(&exact));
    assert_eq!(entry["engine"]["version"], json!("v".repeat(64)));
    let unnamed = ModelListFacts {
        narrowed: false,
        not_by_endpoint: Vec::new(),
        engine_name: Some("n".repeat(65)),
        engine_version: Some("1".into()),
        available: vec![],
        device: None,
    };
    let entry = openai_model_entry_with(chat.clone(), None, Some(&unnamed));
    assert!(entry.get("engine").is_none(), "{entry}");

    // Each field is omitted when unknown; OpenAI's fields never change.
    let unknown = ModelListFacts {
        narrowed: false,
        not_by_endpoint: Vec::new(),
        engine_name: Some("llama.cpp".into()),
        ..ModelListFacts::default()
    };
    chat.context_size = None;
    assert_eq!(
        openai_model_entry_with(chat.clone(), None, Some(&unknown)),
        json!({
            "id": "chat",
            "object": "model",
            "created": 0,
            "owned_by": "pumas",
            "engine": {"name": "llama.cpp"}
        })
    );
    assert_eq!(
        openai_model_entry_with(chat.clone(), None, None),
        json!({"id": "chat", "object": "model", "created": 0, "owned_by": "pumas"})
    );

    // Where the model runs is listed only when known (ct-agent reads it).
    let on_cpu = ModelListFacts {
        narrowed: false,
        not_by_endpoint: Vec::new(),
        device: Some("cpu"),
        ..ModelListFacts::default()
    };
    assert_eq!(
        openai_model_entry_with(chat, None, Some(&on_cpu))["device"],
        json!("cpu")
    );

    // A Torch entry keeps its slot's label first, then the endpoint.
    let mut image = loaded_status("image", "torch-profile", None);
    image.provider = RuntimeProviderId::Torch;
    let facts = ModelListFacts {
        narrowed: false,
        not_by_endpoint: Vec::new(),
        engine_name: Some("Torch".into()),
        engine_version: None,
        available: vec![Capability::ImageGeneration],
        device: None,
    };
    let entry = openai_model_entry_with(image, Some(TorchWork::Image), Some(&facts));
    assert_eq!(entry["capabilities"], json!(["image_generation", "images"]));
    assert_eq!(entry["engine"], json!({"name": "Torch"}));
}

#[test]
fn model_facts_come_from_the_registry_the_running_profile_and_available_descriptors() {
    use crate::contract::model_operations::{
        AvailabilityReason, Capability, CapabilityDescriptor, SemanticTask,
    };
    fn descriptor(capability: Capability, availability: Availability) -> CapabilityDescriptor {
        CapabilityDescriptor {
            capability,
            semantic_task: SemanticTask::ChatGeneration,
            input_formats: vec![],
            output_formats: vec![],
            input_modalities: vec![],
            output_modalities: vec![],
            streaming: false,
            availability,
            option_bounds: vec![],
            voices: vec![],
            option_choices: vec![],
            image_roles: vec![],
        }
    }
    let registry = ProviderRegistry::builtin();
    let model = loaded_status("chat", "router", None);
    let versions = HashMap::from([
        (
            RuntimeProfileId::parse("router").unwrap(),
            "b9082+cuda-12".to_string(),
        ),
        (RuntimeProfileId::parse("other").unwrap(), "b1".to_string()),
    ]);
    let facts = model_list_facts_for(
        &registry,
        &versions,
        &model,
        vec![
            descriptor(Capability::ChatGeneration, Availability::Available),
            descriptor(
                Capability::TextEmbedding,
                Availability::Unavailable {
                    reason: AvailabilityReason::ModelTaskMismatch,
                    detail: "not an embedding model",
                },
            ),
        ],
        None,
    );
    // The engine is the provider's declared name, the version that of the
    // model's own profile, and only available capabilities count.
    assert_eq!(facts.engine_name.as_deref(), Some("llama.cpp"));
    assert_eq!(facts.engine_version.as_deref(), Some("b9082+cuda-12"));
    assert_eq!(facts.available, [Capability::ChatGeneration]);
    let entry = openai_model_entry_with(model.clone(), None, Some(&facts));
    assert_eq!(entry["capabilities"], json!(["chat"]));
    assert!(entry.get("operations").is_none(), "{entry}");

    // A profile with no running instance reports no version.
    let unlaunched = loaded_status("chat", "external", None);
    let facts = model_list_facts_for(&registry, &versions, &unlaunched, vec![], None);
    assert_eq!(facts.engine_name.as_deref(), Some("llama.cpp"));
    assert_eq!(facts.engine_version, None);
}

#[test]
fn a_tier1_model_reports_its_engine_version_and_its_builds_device() {
    let registry =
        pumas_library::plugins::ProviderProjection::from_registry(&crate::plugins::registry())
            .providers;
    for (provider, name, version, device) in [
        (
            RuntimeProviderId::Vllm,
            "vLLM",
            "v0.35.0+cuda",
            Some("cuda"),
        ),
        (RuntimeProviderId::Vllm, "vLLM", "v0.35.0+cpu", Some("cpu")),
        (
            RuntimeProviderId::Sglang,
            "SGLang",
            "v0.6.1+cuda",
            Some("cuda"),
        ),
        // A tag naming none of the builds settles nothing.
        (RuntimeProviderId::Vllm, "vLLM", "v0.35.0", None),
    ] {
        let mut model = loaded_status("chat", "served", None);
        model.provider = provider;
        let versions = HashMap::from([(
            RuntimeProfileId::parse("served").unwrap(),
            version.to_string(),
        )]);
        let facts = model_list_facts_for(&registry, &versions, &model, vec![], None);
        assert_eq!(facts.engine_name.as_deref(), Some(name), "{version}");
        assert_eq!(facts.engine_version.as_deref(), Some(version));
        assert_eq!(facts.device, device, "{version}");
    }
}

#[test]
fn an_id_served_by_several_profiles_states_only_what_they_share() {
    use crate::contract::model_operations::Capability;
    let mut small = loaded_status("chat", "small", None);
    small.context_size = Some(8192);
    let mut large = loaded_status("chat", "large", None);
    large.context_size = Some(32768);
    let facts = |version: &str, available: Vec<Capability>| ModelListFacts {
        narrowed: false,
        not_by_endpoint: Vec::new(),
        engine_name: Some("llama.cpp".into()),
        engine_version: Some(version.into()),
        available,
        device: None,
    };
    let by_profile = std::collections::HashMap::from([
        (
            "large".to_string(),
            facts(
                "b1",
                vec![Capability::ChatGeneration, Capability::TextEmbedding],
            ),
        ),
        (
            "small".to_string(),
            facts(
                "b2",
                vec![Capability::ChatGeneration, Capability::TextGeneration],
            ),
        ),
    ]);
    let entries = openai_model_entries(
        vec![small.clone(), large],
        |model| model,
        |model, profile| {
            let mut entry = openai_model_entry_with(model, None, by_profile.get(&profile));
            entry["profiles"] = json!([profile]);
            entry
        },
    );
    assert_eq!(entries.len(), 1);
    let entry = &entries[0];
    assert_eq!(entry["profiles"], json!(["large", "small"]));
    // Same engine, different versions and contexts: the name stands alone.
    assert_eq!(entry["engine"], json!({"name": "llama.cpp"}));
    assert!(entry.get("context_length").is_none(), "{entry}");
    assert_eq!(entry["capabilities"], json!(["chat"]));
    // No operation is shared by both.
    assert!(entry.get("operations").is_none(), "{entry}");

    // One profile alone keeps everything it states.
    let single = openai_model_entries(
        vec![small],
        |model| model,
        |model, profile| openai_model_entry_with(model, None, by_profile.get(&profile)),
    );
    assert_eq!(single[0]["context_length"], 8192);
    assert_eq!(single[0]["engine"]["version"], "b2");
    assert_eq!(single[0]["operations"], json!(["text_generation"]));
}

#[test]
fn a_model_entry_reports_its_servings_output_parsers_when_they_are_shared() {
    use pumas_library::models::{ParserChoiceSource, ParserUnavailableReason, ServedOutputParsing};
    let mut model = loaded_status("chat", "vllm", None);
    model.provider = RuntimeProviderId::Vllm;
    // Pumas chose no parser: the entry states nothing about them.
    let entry = openai_model_entry_with(model.clone(), None, None);
    assert!(entry.get("tool_calls").is_none(), "{entry}");
    assert!(entry.get("reasoning").is_none(), "{entry}");

    model.tool_calls = Some(ServedOutputParsing::selected(
        "qwen3_coder",
        ParserChoiceSource::Preset,
    ));
    model.reasoning = Some(ServedOutputParsing::unavailable(
        ParserUnavailableReason::PresetOff,
        "the serving preset turns the reasoning parser off (Reasoning parser option)",
    ));
    let entry = openai_model_entry_with(model.clone(), None, None);
    assert_eq!(
        entry["tool_calls"],
        json!({"state": "available", "parser": "qwen3_coder", "chosen_by": "preset"})
    );
    assert_eq!(
        entry["reasoning"],
        json!({
            "state": "unavailable",
            "reason": "preset_off",
            "detail": "the serving preset turns the reasoning parser off (Reasoning parser option)"
        })
    );

    // Two profiles serving the id with different parsers: neither is stated.
    let mut other = model.clone();
    other.profile_id = RuntimeProfileId::parse("sglang").unwrap();
    other.tool_calls = Some(ServedOutputParsing::selected(
        "qwen",
        ParserChoiceSource::Model,
    ));
    let entries = openai_model_entries(
        vec![model, other],
        |model| model,
        |model, _| openai_model_entry_with(model, None, None),
    );
    assert_eq!(entries.len(), 1);
    assert!(entries[0].get("tool_calls").is_none(), "{}", entries[0]);
    // The reasoning outcome is the same on both, so it stays.
    assert_eq!(entries[0]["reasoning"]["state"], "unavailable");
}

#[test]
fn a_torch_label_is_also_listed_in_operations() {
    use crate::contract::model_operations::Capability;
    let mut embedding = loaded_status("embed", "torch-profile", None);
    embedding.provider = RuntimeProviderId::Torch;
    let facts = ModelListFacts {
        narrowed: false,
        not_by_endpoint: Vec::new(),
        engine_name: Some("Torch".into()),
        engine_version: None,
        available: vec![Capability::TextEmbedding],
        device: None,
    };
    let entry = openai_model_entry_with(embedding, Some(TorchWork::TextEmbedding), Some(&facts));
    assert_eq!(entry["capabilities"], json!(["text_embedding"]));
    assert_eq!(entry["operations"], json!(["text_embedding"]));
}

#[test]
fn work_labels_are_the_same_on_every_runtime() {
    use crate::contract::model_operations::Capability;
    // Equivalent speech and video models, served by Torch and by another
    // runtime, report the same work labels: they follow what the model can
    // do now, not which runtime serves it.
    for (work, available, labels, operations) in [
        (
            TorchWork::Speech,
            vec![Capability::SpeechGeneration],
            json!(["speech_generation", "speech"]),
            None,
        ),
        (
            TorchWork::Transcription,
            vec![Capability::AudioTranscription],
            json!(["audio_transcription", "transcriptions"]),
            None,
        ),
        (
            TorchWork::Video,
            vec![Capability::VideoGeneration],
            json!(["video_generation"]),
            Some(json!(["video_generation"])),
        ),
    ] {
        let facts = ModelListFacts {
            narrowed: false,
            not_by_endpoint: Vec::new(),
            engine_name: None,
            engine_version: None,
            available,
            device: None,
        };
        let mut torch = loaded_status("m", "torch-profile", None);
        torch.provider = RuntimeProviderId::Torch;
        let torch_entry = openai_model_entry_with(torch, Some(work), Some(&facts));
        for provider in [RuntimeProviderId::LlamaCpp, RuntimeProviderId::Strata] {
            let mut other = loaded_status("m", "other-profile", None);
            other.provider = provider;
            let entry = openai_model_entry_with(other, None, Some(&facts));
            assert_eq!(entry["capabilities"], labels, "{provider:?} {entry}");
            assert_eq!(entry["capabilities"], torch_entry["capabilities"]);
            assert_eq!(entry.get("operations"), operations.as_ref(), "{entry}");
            assert_eq!(entry.get("operations"), torch_entry.get("operations"));
        }
    }
}

#[test]
fn work_labels_are_the_closed_vocabulary_torch_shipped() {
    use crate::contract::model_operations::Capability;
    for work in [
        TorchWork::Image,
        TorchWork::Video,
        TorchWork::Transcription,
        TorchWork::Speech,
        TorchWork::TextEmbedding,
        TorchWork::TextRerank,
    ] {
        let capability = match work {
            TorchWork::Image => Capability::ImageGeneration,
            TorchWork::Video => Capability::VideoGeneration,
            TorchWork::Transcription => Capability::AudioTranscription,
            TorchWork::Speech => Capability::SpeechGeneration,
            TorchWork::TextEmbedding => Capability::TextEmbedding,
            TorchWork::TextRerank => Capability::Rerank,
        };
        assert_eq!(work_label(capability), Some(work.label()), "{work:?}");
        assert_eq!(
            work_label(capability).map(str::to_owned),
            Some(crate::handlers::model_operations::enum_name(&capability))
        );
    }
    for capability in [
        Capability::ChatGeneration,
        Capability::TextGeneration,
        Capability::ImageToText,
        Capability::MultimodalEmbedding,
        Capability::Decision,
        Capability::AudioClassification,
    ] {
        assert_eq!(work_label(capability), None, "{capability:?}");
    }
    // trellis.cpp's mesh work joins the closed vocabulary by its
    // model-operations name.
    assert_eq!(
        work_label(Capability::MeshGeneration),
        Some("mesh_generation")
    );
}

#[test]
fn a_trellis_mesh_model_lists_its_work_label() {
    use crate::contract::model_operations::Capability;
    let facts = ModelListFacts {
        narrowed: false,
        not_by_endpoint: Vec::new(),
        engine_name: Some("trellis.cpp".to_owned()),
        engine_version: None,
        available: vec![Capability::MeshGeneration],
        device: None,
    };
    let mut mesh = loaded_status("trellis-2", "trellis-profile", None);
    mesh.provider = RuntimeProviderId::TrellisCpp;
    let entry = openai_model_entry_with(mesh, None, Some(&facts));
    assert_eq!(entry["capabilities"], json!(["mesh_generation"]));
    assert_eq!(entry["operations"], json!(["mesh_generation"]));
}

#[test]
fn capabilities_hold_only_the_openai_names_consumers_understand() {
    use crate::contract::model_operations::Capability;
    // ct-agent understands chat, images, speech, transcriptions and videos
    // and drops other names; embeddings, mesh and the rest are `operations`.
    // No `/v1/videos` route exists, so video generation is an operation too.
    for (capability, endpoint) in [
        (Capability::ChatGeneration, Some("chat")),
        (Capability::ImageToText, Some("chat")),
        (Capability::ImageGeneration, Some("images")),
        (Capability::AudioTranscription, Some("transcriptions")),
        (Capability::SpeechGeneration, Some("speech")),
        (Capability::TextGeneration, None),
        (Capability::TextEmbedding, None),
        (Capability::MultimodalEmbedding, None),
        (Capability::Rerank, None),
        (Capability::VideoGeneration, None),
        (Capability::MeshGeneration, None),
        (Capability::Decision, None),
        (Capability::AudioClassification, None),
    ] {
        assert_eq!(openai_endpoint_name(capability), endpoint, "{capability:?}");
    }
}

/// Read one HTTP request (headers plus `Content-Length` body) from a test
/// backend socket and return the request head plus body as text.
async fn read_test_backend_request(socket: &mut TcpStream) -> String {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let n = socket.read(&mut chunk).await.unwrap();
        assert_ne!(n, 0, "test backend connection closed before request");
        buffer.extend_from_slice(&chunk[..n]);
        if let Some(end) = buffer
            .windows(4)
            .position(|bytes| bytes == b"\r\n\r\n")
            .map(|index| index + 4)
        {
            let head = String::from_utf8_lossy(&buffer[..end]).into_owned();
            let content_length = head
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    (name.trim().eq_ignore_ascii_case("content-length"))
                        .then(|| value.trim().parse::<usize>().unwrap_or(0))
                })
                .unwrap_or(0);
            while buffer.len() < end + content_length {
                let n = socket.read(&mut chunk).await.unwrap();
                assert_ne!(n, 0, "test backend connection closed before body");
                buffer.extend_from_slice(&chunk[..n]);
            }
            return String::from_utf8_lossy(&buffer[..end + content_length]).into_owned();
        }
        assert!(buffer.len() <= 1_048_576, "test request headers too large");
    }
}

async fn write_test_backend_response(socket: &mut TcpStream, status: StatusCode, body: &str) {
    let reason = status.canonical_reason().unwrap_or("test response");
    let response = format!(
        "HTTP/1.1 {} {}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
        status.as_u16(),
        reason,
        body.len(),
        body
    );
    socket.write_all(response.as_bytes()).await.unwrap();
}

async fn record_torch_image_model(state: &AppState, endpoint_url: &str) {
    let mut model = loaded_status("image", "torch-profile", None);
    model.provider = RuntimeProviderId::Torch;
    model.endpoint_url = Some(RuntimeEndpointUrl::parse(endpoint_url).unwrap());
    state.api.record_served_model(model).await.unwrap();
}

#[tokio::test]
async fn models_list_reports_a_torch_model_whose_runtime_is_not_ready_with_the_reason() {
    let (_temp, state) = gateway_test_state().await;
    // Nothing listens at the Torch endpoint any more: a refused connection
    // is an answer, so the model is reported unavailable at once.
    let vacant = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", vacant.local_addr().unwrap());
    drop(vacant);
    record_torch_image_model(&state, &endpoint).await;
    record_llama_served_model(&state, "http://127.0.0.1:9").await;
    let (status, _, body) = json_response(
        handle_openai_models(State(state), crate::access::Caller::owner())
            .await
            .into_response(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"].as_array().unwrap().len(), 1, "{body}");
    assert_eq!(body["data"][0]["id"], "llama");
    assert_eq!(
        body["unavailable"],
        json!([{
            "id": "image",
            "profiles": ["torch-profile"],
            "code": "endpoint_unavailable",
            "reason": "the Torch runtime could not be reached or refused its status check; retry shortly, or serve the model again if it stopped",
        }])
    );
}

#[tokio::test]
async fn models_list_says_a_torch_model_is_still_loading() {
    let (_temp, state) = gateway_test_state().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = pumas_library::test_http::accept(&listener).await {
            let request = read_test_backend_request(&mut socket).await;
            let body = if request.starts_with("GET /health") {
                TORCH_PROTOCOL_3_HANDSHAKE
            } else {
                TORCH_LOADING_IMAGE_SLOTS
            };
            write_test_backend_response(&mut socket, StatusCode::OK, body).await;
        }
    });
    record_torch_image_model(&state, &endpoint).await;
    record_llama_served_model(&state, "http://127.0.0.1:9").await;
    let (status, _, body) = json_response(
        handle_openai_models(State(state.clone()), crate::access::Caller::owner())
            .await
            .into_response(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"][0]["id"], "llama");
    assert_eq!(
        body["unavailable"][0]["reason"],
        "the Torch runtime is still loading this model; retry when it is ready",
        "{body}"
    );
    // A request for it is refused with the same reason.
    let (status, body) = openai_proxy_json(
        state,
        "/v1/images/generations",
        json!({"model": "image", "prompt": "a bird", "width": 512, "height": 512}),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        body.pointer("/error/message").and_then(Value::as_str),
        Some(TORCH_MODEL_LOADING),
        "{body}"
    );
    // The image contract's code for a model that cannot take work yet.
    assert_eq!(body["error"]["code"], "model_unavailable");
}

#[test]
fn every_torch_request_path_shares_the_retry_reasons() {
    use pumas_app_manager::TorchHandshakeFailure;
    // Text, video and speech refuse with `retry_reason()` before their own
    // wording, so a loading model is never told to be served again.
    assert_eq!(
        TorchLiveCheckError::ModelLoading.retry_reason(),
        Some(TORCH_MODEL_LOADING)
    );
    assert_eq!(
        TorchLiveCheckError::Unanswered.retry_reason(),
        Some(TORCH_UNANSWERED)
    );
    for error in [
        TorchLiveCheckError::ProcessIdentity,
        TorchLiveCheckError::Slots,
        TorchLiveCheckError::ModelNotReady,
        TorchLiveCheckError::Handshake(TorchHandshakeFailure::Unavailable("down".into())),
    ] {
        assert_eq!(error.retry_reason(), None, "{error:?}");
    }
    // The model list gives the same reasons.
    assert_eq!(
        torch_unready_reason(&TorchLiveCheckError::ModelLoading).1,
        TORCH_MODEL_LOADING
    );
    assert_eq!(
        torch_unready_reason(&TorchLiveCheckError::Unanswered).1,
        TORCH_UNANSWERED
    );
}

#[test]
fn torch_unready_reasons_prefer_the_most_specific_failure() {
    use pumas_app_manager::{TorchCompatibilityError, TorchHandshakeFailure};
    let missing = torch_unready_reason(&TorchLiveCheckError::Handshake(
        TorchHandshakeFailure::Incompatible(TorchCompatibilityError::MissingCapability {
            capability: "image_generation",
        }),
    ));
    let loading = torch_unready_reason(&TorchLiveCheckError::ModelLoading);
    let unready = torch_unready_reason(&TorchLiveCheckError::ModelNotReady);
    let moved = torch_unready_reason(&TorchLiveCheckError::ProcessIdentity);
    // A work the runtime does not offer says least: another work may be the
    // model's own.
    assert!(missing < unready && unready < loading && loading < moved);
    assert!(loading.1.contains("still loading"));
    assert!(torch_unready_reason(&TorchLiveCheckError::Slots)
        .1
        .contains("could not be read"));
}

#[tokio::test]
async fn models_list_reports_each_unavailable_serving_of_an_alias_with_its_own_reason() {
    use pumas_library::models::{RouterCatalogState, RouterObservationState};
    let mut value = snapshot(vec![
        loaded_status("a", "router-a", Some("shared")),
        loaded_status("b", "router-b", Some("shared")),
        loaded_status("healthy", "other", None),
    ]);
    value.router_profiles.push(router_sync(
        "router-a",
        RouterObservationState::Current,
        RouterCatalogState::Uncertain,
    ));
    value.router_profiles.push(router_sync(
        "router-b",
        RouterObservationState::Connecting,
        RouterCatalogState::Current,
    ));
    let (status, _, body) = json_response(openai_models_snapshot_response(value)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["unavailable"],
        json!([
            {
                "id": "shared",
                "profiles": ["router-a"],
                "code": "endpoint_unavailable",
                "reason": "the llama.cpp router's model state is uncertain; stop and restart its runtime profile",
            },
            {
                "id": "shared",
                "profiles": ["router-b"],
                "code": "endpoint_unavailable",
                "reason": "the llama.cpp router's model observation is connecting; retry shortly",
            }
        ])
    );
}

const TORCH_PROTOCOL_3_HANDSHAKE: &str =
    r#"{"status":"ok","protocol":3,"capabilities":["image_generation"]}"#;
const TORCH_READY_IMAGE_SLOTS: &str = r#"{"slots":[{"slot_id":"image","model_name":"image","model_path":"/fixture","device":"cpu","state":"ready","model_type":"diffusers-image"}]}"#;
const TORCH_LOADING_IMAGE_SLOTS: &str = r#"{"slots":[{"slot_id":"image","model_name":"image","model_path":"/fixture","device":"cpu","state":"loading","model_type":"diffusers-image"}]}"#;

/// A Torch sidecar stub: answers `/health` with the given handshake body and
/// holds `/api/images/generate` open until the gateway disconnects, counting
/// generation admissions. Unknown paths close without a response.
async fn spawn_torch_stub(
    handshake_body: &'static str,
    generate_hits: Arc<std::sync::atomic::AtomicUsize>,
) -> String {
    spawn_torch_stub_inner(handshake_body, generate_hits, None).await
}

async fn spawn_torch_stub_inner(
    handshake_body: &'static str,
    generate_hits: Arc<std::sync::atomic::AtomicUsize>,
    mut disconnected_tx: Option<tokio::sync::oneshot::Sender<()>>,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = match pumas_library::test_http::accept(&listener).await {
                Ok(accepted) => accepted,
                Err(_) => break,
            };
            let request = read_test_backend_request(&mut socket).await;
            if request.starts_with("GET /health") {
                write_test_backend_response(&mut socket, StatusCode::OK, handshake_body).await;
            } else if request.starts_with("GET /api/slots") {
                write_test_backend_response(&mut socket, StatusCode::OK, TORCH_READY_IMAGE_SLOTS)
                    .await;
            } else if request.starts_with("POST /api/images/generate") {
                generate_hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                // Hold the admitted request: dropping the gateway future must
                // close this socket, which the test observes as EOF.
                let mut chunk = [0u8; 1024];
                loop {
                    match socket.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                }
                if let Some(tx) = disconnected_tx.take() {
                    let _ = tx.send(());
                }
            }
        }
    });
    endpoint
}

/// Answer Torch admission checks, then return the selected generation error
/// or close after accepting the complete generation request.
async fn spawn_torch_generation_result_stub(
    result: Option<(StatusCode, &'static str)>,
    generate_hits: Arc<std::sync::atomic::AtomicUsize>,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = pumas_library::test_http::accept(&listener).await.unwrap();
            let request = read_test_backend_request(&mut socket).await;
            if request.starts_with("GET /health") {
                write_test_backend_response(
                    &mut socket,
                    StatusCode::OK,
                    TORCH_PROTOCOL_3_HANDSHAKE,
                )
                .await;
            } else if request.starts_with("GET /api/slots") {
                write_test_backend_response(&mut socket, StatusCode::OK, TORCH_READY_IMAGE_SLOTS)
                    .await;
            } else if request.starts_with("POST /api/images/generate") {
                generate_hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if let Some((status, body)) = result {
                    write_test_backend_response(&mut socket, status, body).await;
                }
                // A missing response leaves the generation outcome unknown.
            }
        }
    });
    endpoint
}

#[tokio::test]
async fn image_sidecar_runtime_busy_maps_to_public_conflict_once() {
    let generate_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let endpoint = spawn_torch_generation_result_stub(
        Some((
            StatusCode::CONFLICT,
            r#"{"detail":{"code":"runtime_busy"}}"#,
        )),
        generate_hits.clone(),
    )
    .await;
    let (_temp_dir, state) = gateway_test_state().await;
    record_torch_image_model(&state, endpoint.as_str()).await;

    let (status, body) = openai_proxy_json(
        state,
        "/v1/images/generations",
        json!({"model": "image", "prompt": "a bird", "width": 512, "height": 512}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        body.pointer("/error/code").and_then(Value::as_str),
        Some("runtime_busy")
    );
    assert_eq!(generate_hits.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn image_sidecar_model_unavailable_maps_to_public_unavailable_once() {
    let generate_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let endpoint = spawn_torch_generation_result_stub(
        Some((
            StatusCode::SERVICE_UNAVAILABLE,
            r#"{"detail":{"code":"model_unavailable"}}"#,
        )),
        generate_hits.clone(),
    )
    .await;
    let (_temp_dir, state) = gateway_test_state().await;
    record_torch_image_model(&state, endpoint.as_str()).await;

    let (status, body) = openai_proxy_json(
        state,
        "/v1/images/generations",
        json!({"model": "image", "prompt": "a bird", "width": 512, "height": 512}),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        body.pointer("/error/code").and_then(Value::as_str),
        Some("model_unavailable")
    );
    assert_eq!(generate_hits.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn image_sidecar_transport_close_reports_backend_failure_without_replay() {
    let generate_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let endpoint = spawn_torch_generation_result_stub(None, generate_hits.clone()).await;
    let (_temp_dir, state) = gateway_test_state().await;
    record_torch_image_model(&state, endpoint.as_str()).await;

    let (status, body) = openai_proxy_json(
        state,
        "/v1/images/generations",
        json!({"model": "image", "prompt": "a bird", "width": 512, "height": 512}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(
        body.pointer("/error/code").and_then(Value::as_str),
        Some("backend_failure")
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        generate_hits.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "gateway replayed an image request whose outcome is unknown"
    );
}

#[tokio::test]
async fn generation_transport_survives_silence_beyond_former_policy() {
    // Chat and completions share the generic buffered gateway handler, client
    // seam, and response function, so one silent request per registered route
    // proves the shared construction. Silence past the former 120-second
    // policy is not a failure on either route.
    let routes = [
        (
            "/v1/chat/completions",
            json!({"model": "llama", "messages": [{"role": "user", "content": "hi"}]}),
        ),
        ("/v1/completions", json!({"model": "llama", "prompt": "hi"})),
    ];
    let mut temp_dirs = Vec::new();
    let mut requests = Vec::new();
    let mut admissions = Vec::new();
    let mut response_releases = Vec::new();
    let mut servers = Vec::new();

    for (path, body) in routes {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let admitted = Arc::new(Notify::new());
        let backend_admitted = admitted.clone();
        let (release_response, response_released) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut socket, _) = pumas_library::test_http::accept(&listener).await.unwrap();
            let _request = read_test_backend_request(&mut socket).await;
            backend_admitted.notify_one();
            let _ = response_released.await;
            write_test_backend_response(
                &mut socket,
                StatusCode::OK,
                r#"{"id":"gen-1","choices":[]}"#,
            )
            .await;
        });
        let (temp_dir, state) = gateway_test_state().await;
        record_llama_served_model(&state, &format!("http://{addr}")).await;
        requests.push((path, tokio::spawn(openai_proxy_json(state, path, body))));
        admissions.push(admitted);
        response_releases.push(release_response);
        servers.push(server);
        temp_dirs.push(temp_dir);
    }

    // Keep normal time running until both backends have received their full
    // requests. Each backend then stays silent behind its response gate.
    for (index, (path, request)) in requests.iter_mut().enumerate() {
        tokio::select! {
            () = admissions[index].notified() => {}
            result = request => panic!("{path} request ended before backend admission: {result:?}"),
            () = tokio::time::sleep(Duration::from_secs(15)) => {
                panic!("{path} backend did not receive the complete request within 15 seconds")
            }
        }
    }

    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(295)).await;
    tokio::time::sleep(Duration::from_millis(1)).await;
    // Both requests remain connected and silent well past the former
    // 120-second policy: no total, read, idle, or elapsed deadline has fired.
    for (path, request) in &requests {
        assert!(
            !request.is_finished(),
            "{path} request finished before 300 seconds"
        );
    }
    tokio::time::advance(Duration::from_secs(5)).await;
    tokio::time::sleep(Duration::from_millis(1)).await;
    for (path, request) in &requests {
        assert!(
            !request.is_finished(),
            "{path} request finished at the 300-second silence mark"
        );
    }
    for release in response_releases {
        let _ = release.send(());
    }
    for (path, request) in requests {
        let (status, _) = request.await.unwrap();
        assert_eq!(status, StatusCode::OK, "{path}");
    }
    for server in servers {
        server.await.unwrap();
    }
    drop(temp_dirs);
}

#[tokio::test]
async fn generation_disconnect_drops_pumas_request_without_replay() {
    // Dropping the Pumas gateway future closes the provider transport: the
    // test observes the backend EOF and exactly one provider hit. This proves
    // the Pumas-boundary cancellation signal only; it claims nothing about
    // external llama.cpp worker cleanup, which stays with each
    // provider lifecycle owner.
    for path in ["/v1/chat/completions", "/v1/completions"] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let backend = {
            let hits = hits.clone();
            tokio::spawn(async move {
                let (mut socket, _) = pumas_library::test_http::accept(&listener).await.unwrap();
                let _request = read_test_backend_request(&mut socket).await;
                hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                started_tx.send(()).unwrap();
                let mut chunk = [0u8; 1024];
                loop {
                    match socket.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                }
            })
        };
        let (_temp_dir, state) = gateway_test_state().await;
        record_llama_served_model(&state, &format!("http://{addr}")).await;
        let body = if path.ends_with("chat/completions") {
            json!({"model": "llama", "messages": [{"role": "user", "content": "hi"}]})
        } else {
            json!({"model": "llama", "prompt": "hi"})
        };
        let request = tokio::spawn(handle_openai_proxy(
            State(state),
            crate::access::Caller::owner(),
            OriginalUri(path.parse().unwrap()),
            None,
            Bytes::from(body.to_string()),
        ));
        tokio::time::timeout(Duration::from_secs(5), started_rx)
            .await
            .unwrap()
            .unwrap();
        request.abort();
        let _ = request.await;
        tokio::time::timeout(Duration::from_secs(5), backend)
            .await
            .expect("gateway retained the provider request after Pumas disconnect")
            .unwrap();
        assert_eq!(
            hits.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "{path}: gateway replayed the provider request"
        );
    }
}

#[tokio::test]
async fn lost_generation_response_is_uncertain_and_not_replayed() {
    // The provider accepts the request and then the transport dies before any
    // terminal result. The gateway reports unavailability exactly once: the
    // outcome stays unknown (neither success nor proven cancellation) and the
    // request is never replayed.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    tokio::spawn({
        let hits = hits.clone();
        async move {
            loop {
                let Ok((mut socket, _)) = pumas_library::test_http::accept(&listener).await else {
                    break;
                };
                hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let _ = read_test_backend_request(&mut socket).await;
                // Close without responding: a lost terminal result.
            }
        }
    });
    let (_temp_dir, state) = gateway_test_state().await;
    record_llama_served_model(&state, &format!("http://{addr}")).await;
    let (status, body) = openai_proxy_json(
        state,
        "/v1/chat/completions",
        json!({"model": "llama", "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(
        body.pointer("/error/type").and_then(Value::as_str),
        Some("pumas_error")
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        hits.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "gateway replayed a request whose outcome is unknown"
    );
}

#[tokio::test]
async fn image_admission_rejects_incompatible_sidecar_without_generation() {
    // A protocol-2 sidecar speaks the old lifetime: admission rechecks the
    // live handshake and never reaches generation. A sidecar without the
    // image capability is rejected as unsupported instead.
    for (handshake_body, expected_status, expected_code) in [
        (
            r#"{"status":"ok","protocol":2,"capabilities":["image_generation"]}"#,
            StatusCode::BAD_GATEWAY,
            "backend_failure",
        ),
        (
            r#"{"status":"ok","protocol":3,"capabilities":[]}"#,
            StatusCode::BAD_REQUEST,
            "unsupported_model",
        ),
    ] {
        let generate_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let endpoint = spawn_torch_stub(handshake_body, generate_hits.clone()).await;
        let (_temp_dir, state) = gateway_test_state().await;
        record_torch_image_model(&state, endpoint.as_str()).await;
        let (status, body) = openai_proxy_json(
            state,
            "/v1/images/generations",
            json!({"model": "image", "prompt": "a bird", "width": 512, "height": 512}),
        )
        .await;
        assert_eq!(status, expected_status, "{handshake_body}");
        assert_eq!(
            body.pointer("/error/code").and_then(Value::as_str),
            Some(expected_code),
            "{handshake_body}"
        );
        assert_eq!(
            generate_hits.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "{handshake_body}: incompatible sidecar reached generation"
        );
    }
}

/// Minimal PNG bytes carrying the given `IHDR` dimensions for contract tests.
fn test_png_bytes(width: u32, height: u32) -> Vec<u8> {
    let mut png = Vec::new();
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&width.to_be_bytes());
    png.extend_from_slice(&height.to_be_bytes());
    png.extend_from_slice(&[8, 2, 0, 0, 0]);
    png
}

fn test_base64(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = String::new();
    for chunk in data.chunks(3) {
        let mut triple = 0u32;
        for &byte in chunk {
            triple = (triple << 8) | byte as u32;
        }
        triple <<= 8 * (3 - chunk.len());
        let quads = [18, 12, 6, 0].map(|shift| ALPHABET[((triple >> shift) & 63) as usize]);
        let pad = 3 - chunk.len();
        for (index, &quad) in quads.iter().enumerate() {
            output.push(if index >= 4 - pad { '=' } else { quad as char });
        }
    }
    output
}

#[tokio::test]
async fn image_transport_survives_silence_beyond_former_policy() {
    // The image route uses the same duration-unbounded generation policy as
    // text: a connected, silent sidecar past the former 600-second class of
    // deadline still completes. Controlled time replaces the wall-clock wait.
    let png = test_base64(&test_png_bytes(512, 512));
    let result_body = json!({
        "png_base64": png.clone(),
        "seed": 7,
        "steps": 8,
        "guidance": 0.0,
        "memory_policy": "sequential_cpu_offload",
        "duration_seconds": 1.5,
        "peak_vram_bytes": 123456,
    })
    .to_string();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let admitted = Arc::new(Notify::new());
    let backend_admitted = admitted.clone();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = pumas_library::test_http::accept(&listener).await.unwrap();
            let request = read_test_backend_request(&mut socket).await;
            if request.starts_with("GET /health") {
                write_test_backend_response(
                    &mut socket,
                    StatusCode::OK,
                    TORCH_PROTOCOL_3_HANDSHAKE,
                )
                .await;
            } else if request.starts_with("GET /api/slots") {
                write_test_backend_response(&mut socket, StatusCode::OK, TORCH_READY_IMAGE_SLOTS)
                    .await;
            } else if request.starts_with("POST /api/images/generate") {
                backend_admitted.notify_one();
                tokio::time::sleep(Duration::from_secs(300)).await;
                write_test_backend_response(&mut socket, StatusCode::OK, &result_body).await;
            }
        }
    });
    let (_temp_dir, state) = gateway_test_state().await;
    record_torch_image_model(&state, endpoint.as_str()).await;
    let mut request = tokio::spawn(openai_proxy_json(
        state,
        "/v1/images/generations",
        json!({"model": "image", "prompt": "a bird", "width": 512, "height": 512}),
    ));
    tokio::select! {
        () = admitted.notified() => {}
        result = &mut request => panic!("image request ended before backend admission: {result:?}"),
    }
    // Pause only after the request is admitted. Pausing before admission can
    // auto-advance the deliberately bounded connection-establishment timer.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(295)).await;
    // Still connected and silent: elapsed time alone never fails an admitted
    // generation.
    assert!(!request.is_finished());
    tokio::time::advance(Duration::from_secs(5)).await;
    let (status, body) = request.await.unwrap();
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"][0]["b64_json"], png);
    assert_eq!(body["metadata"]["seed"], 7);
    assert!(body["metadata"].get("peak_vram_bytes").is_none());
}

#[tokio::test]
async fn image_rejects_oversized_whole_payload() {
    // The whole-payload bound applies to the entire received sidecar body:
    // a 13 MiB success body fails closed even though each required field is
    // valid on its own.
    let padding = "a".repeat(13 * 1024 * 1024);
    let oversized = json!({
        "png_base64": test_base64(&test_png_bytes(512, 512)),
        "seed": 7,
        "steps": 8,
        "guidance": 0.0,
        "memory_policy": "sequential_cpu_offload",
        "duration_seconds": 1.5,
        "padding": padding,
    })
    .to_string();
    assert!(oversized.len() > 12 * 1024 * 1024);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = pumas_library::test_http::accept(&listener).await.unwrap();
            let request = read_test_backend_request(&mut socket).await;
            if request.starts_with("GET /health") {
                write_test_backend_response(
                    &mut socket,
                    StatusCode::OK,
                    TORCH_PROTOCOL_3_HANDSHAKE,
                )
                .await;
            } else if request.starts_with("GET /api/slots") {
                write_test_backend_response(&mut socket, StatusCode::OK, TORCH_READY_IMAGE_SLOTS)
                    .await;
            } else if request.starts_with("POST /api/images/generate") {
                write_test_backend_response(&mut socket, StatusCode::OK, &oversized).await;
            }
        }
    });
    let (_temp_dir, state) = gateway_test_state().await;
    record_torch_image_model(&state, endpoint.as_str()).await;
    let (status, body) = openai_proxy_json(
        state,
        "/v1/images/generations",
        json!({"model": "image", "prompt": "a bird", "width": 512, "height": 512}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(
        body.pointer("/error/code").and_then(Value::as_str),
        Some("invalid_backend_response")
    );
}

#[tokio::test]
async fn image_admission_reports_unavailable_sidecar_without_generation() {
    // A connection-establishment failure is an unavailable outcome, never
    // proof that admitted generation was cancelled or completed.
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let (_temp_dir, state) = gateway_test_state().await;
    record_torch_image_model(&state, endpoint.as_str()).await;
    let (status, body) = openai_proxy_json(
        state,
        "/v1/images/generations",
        json!({"model": "image", "prompt": "a bird", "width": 512, "height": 512}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(
        body.pointer("/error/code").and_then(Value::as_str),
        Some("backend_failure")
    );
}

#[tokio::test]
async fn image_admission_rejects_replaced_runtime_before_generation() {
    // The sidecar is replaced behind its profile while the gateway is
    // mid-admission: the live handshake succeeds, but the re-resolved
    // endpoint no longer matches the admitted one, so the stale observation
    // is not admitted and generation is never reached.
    let generate_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    // Held to the end, so the first runtime cannot be given the same port.
    let replacement = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let replacement_endpoint = format!("http://{}", replacement.local_addr().unwrap());
    let (_temp_dir, state) = gateway_test_state().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let primary_endpoint = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn({
        let state = state.clone();
        let generate_hits = generate_hits.clone();
        async move {
            loop {
                let (mut socket, _) = pumas_library::test_http::accept(&listener).await.unwrap();
                let request = read_test_backend_request(&mut socket).await;
                if request.starts_with("GET /health") {
                    let mut replacement = loaded_status("image", "torch-profile", None);
                    replacement.provider = RuntimeProviderId::Torch;
                    replacement.endpoint_url =
                        Some(RuntimeEndpointUrl::parse(&replacement_endpoint).unwrap());
                    state.api.record_served_model(replacement).await.unwrap();
                    write_test_backend_response(
                        &mut socket,
                        StatusCode::OK,
                        TORCH_PROTOCOL_3_HANDSHAKE,
                    )
                    .await;
                } else if request.starts_with("GET /api/slots") {
                    write_test_backend_response(
                        &mut socket,
                        StatusCode::OK,
                        TORCH_READY_IMAGE_SLOTS,
                    )
                    .await;
                } else if request.starts_with("POST /api/images/generate") {
                    generate_hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    write_test_backend_response(
                        &mut socket,
                        StatusCode::CONFLICT,
                        r#"{"detail":{"code":"runtime_busy"}}"#,
                    )
                    .await;
                }
            }
        }
    });
    record_torch_image_model(&state, primary_endpoint.as_str()).await;
    let (status, body) = openai_proxy_json(
        state,
        "/v1/images/generations",
        json!({"model": "image", "prompt": "a bird", "width": 512, "height": 512}),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        body.pointer("/error/code").and_then(Value::as_str),
        Some("endpoint_unavailable")
    );
    assert_eq!(
        generate_hits.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "replaced sidecar reached generation"
    );
}

#[test]
fn image_admission_rejects_same_endpoint_process_replacement() {
    let endpoint = RuntimeEndpointUrl::parse("http://127.0.0.1:9000").unwrap();
    let before = OwnedRuntimeProfileObservation {
        generation: 1,
        pid: Some(100),
        state: RuntimeLifecycleState::Running,
        endpoint_url: endpoint.clone(),
        model_path: Some(PathBuf::from("/models/image")),
        context_size: None,
    };
    let mut replacement = before.clone();
    replacement.generation = 2;
    replacement.pid = Some(101);

    assert!(!torch_process_is_stable(
        Some(&before),
        Some(&replacement),
        &endpoint,
    ));
    assert!(torch_process_is_stable(
        Some(&before),
        Some(&before),
        &endpoint,
    ));
}

#[tokio::test]
async fn image_client_disconnect_closes_backend_request() {
    image_request_ends(false).await;
}

#[tokio::test]
async fn an_image_request_ends_when_the_owner_stops_its_model() {
    image_request_ends(true).await;
}

async fn image_request_ends(stopped_by_owner: bool) {
    // Dropping the Pumas image future closes the sidecar request: the stub
    // observes EOF on the held generation socket with exactly one admission.
    // This proves Pumas-boundary disconnect propagation and retained admission
    // accounting; it claims nothing about sidecar worker cleanup, which stays
    // with the Torch execution owner.
    let generate_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (disconnected_tx, disconnected_rx) = tokio::sync::oneshot::channel();
    let endpoint = spawn_torch_stub_inner(
        TORCH_PROTOCOL_3_HANDSHAKE,
        generate_hits.clone(),
        Some(disconnected_tx),
    )
    .await;
    let (_root, state) = gateway_test_state().await;
    record_torch_image_model(&state, endpoint.as_str()).await;
    let (_caller_is_there, signal) = tokio::sync::watch::channel(false);
    let end = crate::http_transport::RequestDisconnect::from_signal(signal);
    let request = tokio::spawn(handle_openai_proxy(
        State(state),
        crate::access::Caller::owner(),
        OriginalUri("/v1/images/generations".parse().unwrap()),
        Some(axum::Extension(end.clone())),
        Bytes::from(
            json!({"model": "image", "prompt": "a bird", "width": 512, "height": 512}).to_string(),
        ),
    ));
    tokio::time::timeout(Duration::from_secs(10), async {
        while generate_hits.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("gateway never admitted the image request");
    if stopped_by_owner {
        end.stop();
        let (code, _, body) = json_response(request.await.unwrap()).await;
        assert_eq!(code, StatusCode::BAD_GATEWAY);
        assert!(body.to_string().contains("stopped the model"), "{body}");
    } else {
        request.abort();
        let _ = request.await;
    }
    tokio::time::timeout(Duration::from_secs(10), disconnected_rx)
        .await
        .expect("gateway retained the sidecar request after Pumas disconnect")
        .unwrap();
    assert_eq!(
        generate_hits.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "Gateway replayed the image request after client disconnect"
    );
}

#[path = "gateway_stream_tests.rs"]
mod progressive;

#[path = "openai_gateway_settings_tests.rs"]
mod saved_settings;

/// A llama.cpp-like backend that answers chat with its own model name, as a
/// JSON object or, for a streaming request, as server-sent events.
async fn spawn_chat_backend_naming_its_own_model() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = pumas_library::test_http::accept(&listener).await {
            let request = read_test_backend_request(&mut socket).await;
            if request.contains("\"stream\":true") {
                let events = "data: {\"id\":\"c1\",\"model\":\"/models/llama-q4.gguf\",\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\ndata: [DONE]\n\n";
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{events}",
                    events.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            } else {
                write_test_backend_response(
                    &mut socket,
                    StatusCode::OK,
                    r#"{"id":"c1","object":"chat.completion","model":"/models/llama-q4.gguf","choices":[]}"#,
                )
                .await;
            }
        }
    });
    endpoint
}

#[tokio::test]
async fn chat_answers_echo_the_model_id_the_client_requested() {
    let (_temp, state) = gateway_test_state().await;
    let endpoint = spawn_chat_backend_naming_its_own_model().await;
    record_llama_served_model(&state, &endpoint).await;
    let (status, body) = openai_proxy_json(
        state.clone(),
        "/v1/chat/completions",
        json!({"model": "llama", "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["model"], "llama");
    assert_eq!(body["object"], "chat.completion");

    let response = handle_openai_proxy(
        State(state), crate::access::Caller::owner(),
        OriginalUri("/v1/chat/completions".parse().unwrap()),
        None,
        Bytes::from(
            json!({"model": "llama", "stream": true, "messages": [{"role": "user", "content": "hi"}]})
                .to_string(),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let streamed = to_bytes(response.into_body(), 1_048_576).await.unwrap();
    assert_eq!(
        String::from_utf8_lossy(&streamed),
        "data: {\"id\":\"c1\",\"model\":\"llama\",\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\ndata: [DONE]\n\n"
    );
}

#[tokio::test]
async fn an_image_request_for_a_chat_model_says_it_does_not_generate_images() {
    let (_temp, state) = gateway_test_state().await;
    record_llama_served_model(&state, "http://127.0.0.1:9").await;
    // `size` is not an image-contract field: the model is refused for what
    // it is before the fields are checked.
    let (status, body) = openai_proxy_json(
        state,
        "/v1/images/generations",
        json!({"model": "llama", "prompt": "a bird", "size": "1024x1024"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "unsupported_model", "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("model \"llama\" does not generate images"),
        "{body}"
    );
}

#[tokio::test]
async fn an_image_request_for_an_unroutable_chat_model_is_refused_not_retried() {
    use pumas_library::models::{RouterCatalogState, RouterObservationState};
    let (_temp, state) = gateway_test_state().await;
    record_llama_served_model(&state, "http://127.0.0.1:9").await;
    // Its router cannot route it now, but retrying could never make an image:
    // the request is refused for that, without `Retry-After`.
    for (generation, observation, catalog) in [
        (
            1,
            RouterObservationState::Connecting,
            RouterCatalogState::Current,
        ),
        (
            2,
            RouterObservationState::Current,
            RouterCatalogState::Uncertain,
        ),
    ] {
        let mut sync = router_sync("llama-cpu", observation, catalog);
        sync.generation = generation;
        state.api.record_router_profile_sync_for_test(sync).unwrap();
        let response = handle_openai_proxy(
            State(state.clone()),
            crate::access::Caller::owner(),
            OriginalUri("/v1/images/generations".parse().unwrap()),
            None,
            Bytes::from(
                json!({"model": "llama", "prompt": "a bird", "size": "1024x1024"}).to_string(),
            ),
        )
        .await;
        let (status, headers, body) = json_response(response).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{observation:?} {body}");
        assert_eq!(body["error"]["code"], "unsupported_model", "{body}");
        assert!(!headers.contains_key(header::RETRY_AFTER));
    }
}

#[tokio::test]
async fn an_image_request_with_an_unknown_field_names_it() {
    let (_temp, state) = gateway_test_state().await;
    record_torch_image_model(&state, "http://127.0.0.1:9").await;
    let (status, body) = openai_proxy_json(
        state,
        "/v1/images/generations",
        json!({"model": "image", "prompt": "a bird", "size": "1024x1024", "style": "vivid"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "invalid_request");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("the field \"style\" is not supported"),
        "{body}"
    );
}

#[test]
fn an_endpoint_is_listed_only_for_a_caller_its_route_lets_in() {
    use crate::contract::model_operations::Capability;
    let work = |granted: &str| {
        let mut facts = ModelListFacts {
            available: vec![Capability::ChatGeneration, Capability::ImageToText],
            ..Default::default()
        };
        facts.narrow(|names| names.iter().any(|name| name.as_str() == granted));
        served_work_names(&facts)
    };
    assert_eq!(work("chat"), ["chat"]);
    assert_eq!(work("chat_generation"), ["chat"]);
    // The chat route asks for chat, also when a request has an image.
    assert_eq!(work("image_to_text"), ["image_to_text"]);
    assert!(work("rerank").is_empty());
}

#[test]
fn a_model_serves_its_endpoint_names_then_its_other_operations() {
    use crate::contract::model_operations::Capability;
    let facts = ModelListFacts {
        narrowed: false,
        not_by_endpoint: Vec::new(),
        engine_name: None,
        engine_version: None,
        available: vec![
            Capability::TextEmbedding,
            Capability::ChatGeneration,
            Capability::TextGeneration,
        ],
        device: None,
    };
    assert_eq!(
        served_work_names(&facts),
        ["chat", "text_embedding", "text_generation"]
    );
}
