//! A `/v1` request without an endpoint key is answered as before the access
//! policy. `unkeyed_v1.json` was recorded with this test on the commit
//! before the policy reached the routes (`PUMAS_RECORD_UNKEYED_V1=<path>`
//! records it).

use axum::{
    body::Bytes,
    http::{header, HeaderMap, Method, Uri},
    response::IntoResponse,
    Router,
};
use pumas_library::{
    index::ModelRecord,
    models::{
        RuntimeDeviceMode, RuntimeEndpointUrl, RuntimeManagementMode, RuntimeProfileConfig,
        RuntimeProfileId, RuntimeProviderId, RuntimeProviderMode, ServedModelLoadState,
        ServedModelStatus,
    },
    ModelLibrary, PumasApi,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

/// What the runtime behind the gateway was sent.
pub(super) type Seen = Arc<Mutex<Vec<Value>>>;

/// A runtime that answers every generation the same way.
pub(super) async fn spawn_runtime() -> (String, Seen) {
    let seen = Seen::default();
    let record = seen.clone();
    let app = Router::new().fallback(
        move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
            let record = record.clone();
            async move {
                let body = serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
                if method == Method::POST {
                    record.lock().unwrap().push(json!({
                        "path": uri.path(),
                        "authorization": headers
                            .get(header::AUTHORIZATION)
                            .map(|value| value.to_str().unwrap()),
                        "body": body,
                    }));
                }
                let usage = json!({"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5});
                match uri.path() {
                    "/v1/chat/completions" if body["stream"] == true => (
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hello\"},\"finish_reason\":null}]}\n\n\
                         data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
                         data: [DONE]\n\n",
                    )
                        .into_response(),
                    "/v1/chat/completions" => axum::Json(json!({
                        "id": "chatcmpl-1", "object": "chat.completion", "created": 1,
                        "model": "runtime-name",
                        "choices": [{"index": 0, "finish_reason": "stop",
                            "message": {"role": "assistant", "content": "hello"}}],
                        "usage": usage,
                    }))
                    .into_response(),
                    "/v1/completions" => axum::Json(json!({
                        "id": "cmpl-1", "object": "text_completion", "created": 1,
                        "choices": [{"index": 0, "finish_reason": "stop", "text": "hello"}],
                        "usage": usage,
                    }))
                    .into_response(),
                    "/v1/embeddings" => axum::Json(json!({
                        "object": "list",
                        "data": [{"object": "embedding", "index": 0, "embedding": [0.5, -1.5]}],
                        "usage": usage,
                    }))
                    .into_response(),
                    "/health" | "/props" | "/v1/models" => axum::Json(json!({})).into_response(),
                    _ => axum::http::StatusCode::NOT_FOUND.into_response(),
                }
            }
        },
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{address}"), seen)
}

/// Serve library model `id` as `alias` on the runtime at `endpoint`.
pub(super) async fn serve(api: &PumasApi, endpoint: &str, id: &str, alias: &str) {
    let profile = RuntimeProfileId::parse(alias).unwrap();
    let endpoint = RuntimeEndpointUrl::parse(endpoint).unwrap();
    let mut config = RuntimeProfileConfig::default_ollama();
    config.profile_id = profile.clone();
    config.provider = RuntimeProviderId::LlamaCpp;
    config.provider_mode = RuntimeProviderMode::LlamaCppDedicated;
    config.management_mode = RuntimeManagementMode::External;
    config.endpoint_url = Some(endpoint.clone());
    config.port = None;
    api.upsert_runtime_profile(config).await.unwrap();
    api.record_served_model(ServedModelStatus {
        model_id: id.into(),
        model_alias: Some(alias.into()),
        provider: RuntimeProviderId::LlamaCpp,
        profile_id: profile,
        load_state: ServedModelLoadState::Loaded,
        device_mode: RuntimeDeviceMode::Cpu,
        device_id: None,
        gpu_layers: None,
        tensor_split: None,
        context_size: Some(4096),
        keep_loaded: true,
        endpoint_url: Some(endpoint),
        memory_bytes: None,
        loaded_at: None,
        last_error: None,
        tool_calls: Default::default(),
        reasoning: Default::default(),
    })
    .await
    .unwrap();
}

/// Give library model `id` its record. The server reads the library again
/// when it starts, so this comes after, and the record is on disk too.
pub(super) fn catalogue(library: &ModelLibrary, id: &str, task: &str) {
    let path = library.library_root().join(id);
    std::fs::create_dir_all(&path).unwrap();
    let (family, name) = id.split_once('/').unwrap().1.split_once('/').unwrap();
    let model_type = id.split('/').next().unwrap();
    let metadata = json!({
        "model_id": id,
        "family": family,
        "model_type": model_type,
        "official_name": name,
        "cleaned_name": name,
        "task_type_primary": task,
    });
    // The same in both places, so it does not matter when the scan ends.
    std::fs::write(path.join("metadata.json"), metadata.to_string()).unwrap();
    library
        .index()
        .upsert(&ModelRecord {
            id: id.into(),
            path: path.display().to_string(),
            cleaned_name: name.into(),
            official_name: name.into(),
            model_type: model_type.into(),
            tags: vec![],
            hashes: Default::default(),
            metadata,
            updated_at: "fixture".into(),
        })
        .unwrap();
}

fn chat(model: &str) -> Value {
    json!({"model": model, "messages": [{"role": "user", "content": "hi"}]})
}

fn typed(model: &str, stream: bool) -> Value {
    json!({"contract_version": 1, "request_id": "request-1", "model": model, "stream": stream,
        "capability": "chat_generation", "output": "text",
        "input": {"kind": "messages", "messages": [{"role": "user", "content": "hi"}]},
        "options": {"kind": "text_generation"}})
}

#[tokio::test]
async fn unkeyed_v1_requests_are_answered_as_before_the_policy() {
    let root = tempfile::TempDir::new().unwrap();
    let (runtime, seen) = spawn_runtime().await;
    let api = crate::handlers::test_support::build_test_api(root.path()).await;
    serve(&api, &runtime, "llm/acme/writer", "writer").await;
    serve(&api, &runtime, "embedding/acme/vectors", "vectors").await;
    let library = api.model_library().clone();
    let server = crate::server::tests::start_test_server(api, root.path())
        .await
        .unwrap();
    catalogue(&library, "llm/acme/writer", "text-generation");
    catalogue(&library, "embedding/acme/vectors", "feature-extraction");
    let base = format!("http://{}", server.addr());
    let client = reqwest::Client::new();

    let long = "x".repeat(200);
    let missing = "0".repeat(32);
    let get = |path: &str| (Method::GET, path.to_owned(), None);
    let post = |path: &str, body: Value| (Method::POST, path.to_owned(), Some(body));
    let mut answers = Vec::new();
    for (method, path, body) in [
        get("/v1/models"),
        get("/v1/served-models"),
        get("/v1/capabilities"),
        get("/v1/capabilities?model=writer"),
        get("/v1/capabilities?model=absent"),
        post("/v1/chat/completions", chat("writer")),
        post("/v1/chat/completions", chat("llm/acme/writer")),
        post("/v1/chat/completions", chat("absent")),
        post("/v1/chat/completions", chat(&long)),
        post("/v1/chat/completions", json!({"messages": []})),
        post("/v1/chat/completions", {
            let mut body = chat("writer");
            body["stream"] = json!(true);
            body
        }),
        post(
            "/v1/completions",
            json!({"model": "writer", "prompt": "hi"}),
        ),
        post(
            "/v1/embeddings",
            json!({"model": "vectors", "input": ["hi"]}),
        ),
        post(
            "/v1/embeddings",
            json!({"model": "writer", "input": ["hi"]}),
        ),
        post(
            "/v1/images/generations",
            json!({"model": "writer", "prompt": "hi"}),
        ),
        post(
            "/v1/audio/speech",
            json!({"model": "writer", "input": "hi"}),
        ),
        post("/v1/model-operations", typed("writer", false)),
        post("/v1/model-operations", typed("writer", true)),
        post("/v1/model-operations", typed("absent", false)),
        post("/v1/model-operations", typed("vectors", false)),
        post("/v1/model-operations", json!({"contract_version": 1})),
        get("/v1/artifacts"),
        get(&format!("/v1/artifacts/{missing}")),
        get("/v1/artifacts/not-an-id"),
        (Method::DELETE, format!("/v1/artifacts/{missing}"), None),
        get("/v1/unknown"),
    ] {
        // OpenAI clients send some bearer token even when none is needed.
        let mut told = Vec::new();
        for token in [None, Some("sk-placeholder")] {
            let mut request = client.request(method.clone(), format!("{base}{path}"));
            if let Some(token) = token {
                request = request.bearer_auth(token);
            }
            if let Some(body) = &body {
                request = request.json(body);
            }
            let response = request.send().await.unwrap();
            let status = response.status().as_u16();
            let content_type = response
                .headers()
                .get(header::CONTENT_TYPE)
                .map(|value| value.to_str().unwrap().to_owned());
            let text = response.text().await.unwrap();
            told.push(json!({
                "status": status,
                "content_type": content_type,
                "body": serde_json::from_str(&text).unwrap_or(Value::String(text)),
                "runtime_was_sent": std::mem::take(&mut *seen.lock().unwrap()),
            }));
        }
        assert_eq!(told[0], told[1], "{method} {path}");
        answers.push(json!({
            "request": format!("{method} {path}"),
            "sent": body,
            "answer": told.remove(0),
        }));
    }
    server.shutdown().await.unwrap();

    // Follows the free space of the disk.
    for answer in &mut answers {
        if let Some(limit) = answer.pointer_mut("/answer/body/retention/max_bytes") {
            *limit = json!("<disk>");
        }
    }
    let answers = serde_json::to_string_pretty(&answers)
        .unwrap()
        .replace(&runtime, "http://runtime")
        .replace(&base, "http://pumas")
        .replace(&root.path().display().to_string(), "<root>")
        + "\n";
    if let Some(path) = std::env::var_os("PUMAS_RECORD_UNKEYED_V1") {
        std::fs::write(path, answers).unwrap();
        return;
    }
    let before: Value = serde_json::from_str(include_str!("unkeyed_v1.json")).unwrap();
    let mut now: Value = serde_json::from_str(&answers).unwrap();
    without_additions(&mut now, &before);
    for (before, now) in before
        .as_array()
        .unwrap()
        .iter()
        .zip(now.as_array().unwrap())
    {
        assert_eq!(before, now);
    }
    assert_eq!(before, now);
}

/// Drops the fields that discovery gained since (ADR 0018 section 4).
fn without_additions(now: &mut Value, before: &Value) {
    match (now, before) {
        (Value::Object(now), Value::Object(before)) => {
            now.retain(|name, _| {
                before.contains_key(name)
                    || !matches!(name.as_str(), "execution_location" | "provider")
            });
            for (name, now) in now {
                if let Some(before) = before.get(name) {
                    without_additions(now, before);
                }
            }
        }
        (Value::Array(now), Value::Array(before)) => {
            for (now, before) in now.iter_mut().zip(before) {
                without_additions(now, before);
            }
        }
        _ => {}
    }
}
