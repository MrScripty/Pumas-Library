//! The access policy at the routes, through the whole HTTP server.

use super::unkeyed_tests::{catalogue, serve, spawn_runtime, Seen};
use crate::server::ServerHandle;
use pumas_library::access::{
    AccessPolicy, GrantRequest, ModelRef, ModelSelector, OperationName, Principal,
};
use pumas_library::secret_store::{MemorySecrets, SecretKind, SecretStore};
use pumas_library::test_logs::CapturedLogs;
use pumas_library::usage::UsageLedger;
use reqwest::{Method, StatusCode};
use serde_json::{json, Value};
use std::sync::Arc;

pub(crate) const WRITER: &str = "llm/acme/writer";
const VECTORS: &str = "embedding/acme/vectors";

pub(crate) struct Pumas {
    pub(crate) root: tempfile::TempDir,
    server: ServerHandle,
    pub(crate) policy: AccessPolicy,
    pub(crate) usage: UsageLedger,
    pub(crate) memory: Arc<MemorySecrets>,
    seen: Seen,
}

impl Pumas {
    pub(crate) async fn start() -> Self {
        Self::start_with(&[]).await
    }

    /// Also serve these models: the runtime's address, library id and alias.
    pub(crate) async fn start_with(more: &[(String, &str, &str)]) -> Self {
        let root = tempfile::TempDir::new().unwrap();
        let (runtime, seen) = spawn_runtime().await;
        let (secrets, memory) = SecretStore::in_memory();
        let api =
            crate::handlers::test_support::build_test_api_with_secrets(root.path(), secrets).await;
        serve(&api, &runtime, WRITER, "writer").await;
        serve(&api, &runtime, VECTORS, "vectors").await;
        for (runtime, id, alias) in more {
            serve(&api, runtime, id, alias).await;
        }
        let library = api.model_library().clone();
        let policy = api.access_policy().unwrap();
        let usage = api.usage_ledger().unwrap();
        let server = crate::server::tests::start_test_server(api, root.path())
            .await
            .unwrap();
        catalogue(&library, WRITER, "text-generation");
        catalogue(&library, VECTORS, "feature-extraction");
        for (_, id, _) in more {
            catalogue(&library, id, "text-generation");
        }
        Self {
            root,
            server,
            policy,
            usage,
            memory,
            seen,
        }
    }

    /// A new key and its principal.
    pub(crate) async fn key(&self) -> (String, Principal) {
        let issued = self
            .policy
            .create_endpoint_key("Laptop", Some("Sam"))
            .await
            .unwrap();
        (
            issued.key.expose().to_owned(),
            Principal::EndpointKey(issued.record.id),
        )
    }

    async fn send(
        &self,
        key: Option<&str>,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let url = format!("http://{}{path}", self.server.addr());
        let mut request = reqwest::Client::new().request(method, url);
        if let Some(key) = key {
            request = request.bearer_auth(key);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        let status = response.status();
        assert_eq!(
            response.headers().contains_key("www-authenticate"),
            status == StatusCode::UNAUTHORIZED
        );
        let text = response.text().await.unwrap();
        (
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    pub(crate) async fn get(&self, key: Option<&str>, path: &str) -> (StatusCode, Value) {
        self.send(key, Method::GET, path, None).await
    }

    pub(crate) async fn post(
        &self,
        key: Option<&str>,
        path: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        self.send(key, Method::POST, path, Some(body)).await
    }

    pub(crate) async fn rpc(&self, method: &str, params: Value) -> Value {
        let (status, body) = self
            .post(
                None,
                "/rpc",
                json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body["error"].is_null(), "{method}: {body}");
        body["result"].clone()
    }

    pub(crate) fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.server.addr())
    }

    /// Its result is not looked at: right after a start it also names library
    /// work that was cut short.
    pub(crate) async fn shut_down(&self) {
        let _ = self.server.shutdown().await;
    }

    pub(crate) fn sent_to_runtime(&self) -> Vec<Value> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }
}

pub(crate) fn one(id: &str) -> ModelSelector {
    ModelSelector::Model {
        model: ModelRef::local(id).unwrap(),
    }
}

pub(crate) fn chat(model: &str) -> Value {
    json!({"model": model, "messages": [{"role": "user", "content": "hi"}]})
}

pub(crate) fn typed(model: &str) -> Value {
    json!({"contract_version": 1, "request_id": "request-1", "model": model,
        "capability": "chat_generation", "output": "text",
        "input": {"kind": "messages", "messages": [{"role": "user", "content": "hi"}]},
        "options": {"kind": "text_generation"}})
}

/// The reason of a refusal, in the shape of the route at `path`.
fn refused(path: &str, code: &str, body: &Value) -> String {
    let error = &body["error"];
    assert_eq!(error["code"], code, "{path}: {body}");
    if matches!(
        path.split('?').next().unwrap(),
        "/v1/served-models" | "/v1/capabilities" | "/v1/model-operations"
    ) {
        assert_eq!(body["contract_version"], 1, "{path}: {body}");
        assert_eq!(error["outcome"], "not_admitted", "{path}: {body}");
    } else {
        assert_eq!(error["type"], "pumas_error", "{path}: {body}");
    }
    let reason = error["message"].as_str().unwrap().to_owned();
    assert!(!reason.is_empty());
    reason
}

#[tokio::test]
async fn a_key_sees_and_uses_only_what_it_is_granted() {
    let pumas = Pumas::start().await;
    let (key, principal) = pumas.key().await;
    let key = Some(key.as_str());
    let completion = json!({"model": "writer", "prompt": "hi"});
    let embedding = json!({"model": "vectors", "input": ["hi"]});

    // A new key may use nothing, and is told so for each model it names.
    assert_eq!(pumas.get(key, "/v1/models").await.1["data"], json!([]));
    assert_eq!(
        pumas.get(key, "/v1/served-models").await.1["models"],
        json!([])
    );
    for (path, body) in [
        ("/v1/chat/completions", chat("writer")),
        ("/v1/completions", completion.clone()),
        ("/v1/embeddings", embedding.clone()),
        (
            "/v1/images/generations",
            json!({"model": "writer", "prompt": "hi", "width": 512, "height": 512}),
        ),
        (
            "/v1/audio/speech",
            json!({"model": "writer", "input": "hi"}),
        ),
        ("/v1/model-operations", typed("writer")),
    ] {
        let (status, answer) = pumas.post(key, path, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {answer}");
        let reason = refused(path, "access_denied", &answer);
        assert!(reason.contains("not been granted"), "{path}: {reason}");
        assert!(!reason.contains(WRITER), "{path}: {reason}");
    }
    assert!(pumas.sent_to_runtime().is_empty());

    // One model, for one of the things it does.
    pumas
        .policy
        .set_grant(
            GrantRequest::new(principal.clone(), one(WRITER))
                .with_operations([OperationName::parse("chat_generation").unwrap()]),
        )
        .unwrap();
    let (_, models) = pumas.get(key, "/v1/models").await;
    assert_eq!(models["data"].as_array().unwrap().len(), 1, "{models}");
    assert_eq!(models["data"][0]["id"], "writer");
    let (_, served) = pumas.get(key, "/v1/served-models").await;
    assert_eq!(served["models"].as_array().unwrap().len(), 1, "{served}");
    let (status, described) = pumas.get(key, "/v1/capabilities?model=writer").await;
    assert_eq!(status, StatusCode::OK, "{described}");
    let capabilities = described["capabilities"].as_array().unwrap();
    assert!(!capabilities.is_empty());
    for capability in capabilities {
        assert_eq!(capability["capability"], "chat_generation", "{described}");
    }
    for (path, body) in [
        ("/v1/chat/completions", chat("writer")),
        ("/v1/model-operations", typed("writer")),
    ] {
        let (status, answer) = pumas.post(key, path, body).await;
        assert_eq!(status, StatusCode::OK, "{path}: {answer}");
    }
    let sent = pumas.sent_to_runtime();
    assert_eq!(sent.len(), 2);
    assert!(sent.iter().all(|sent| sent["authorization"].is_null()));

    for (path, body, reason) in [
        ("/v1/completions", completion, "but not for"),
        ("/v1/embeddings", embedding.clone(), "not been granted"),
        ("/v1/model-operations", typed("vectors"), "not been granted"),
        // A name nothing serves is refused in the same words.
        ("/v1/chat/completions", chat("absent"), "not been granted"),
        ("/v1/model-operations", typed("absent"), "not been granted"),
    ] {
        let (status, answer) = pumas.post(key, path, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {answer}");
        let told = refused(path, "access_denied", &answer);
        assert!(told.contains(reason), "{path}: {told}");
    }
    let mut told = Vec::new();
    for model in ["vectors", "absent"] {
        let path = format!("/v1/capabilities?model={model}");
        let (status, answer) = pumas.get(key, &path).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
        refused(&path, "access_denied", &answer);
        told.push(answer);
        told.push(pumas.post(key, "/v1/chat/completions", chat(model)).await.1);
    }
    assert_eq!(told[..2], told[2..], "a key cannot tell the two apart");
    assert!(pumas.sent_to_runtime().is_empty());

    // Changing the grant takes effect at the next request.
    pumas
        .policy
        .set_grant(GrantRequest::new(principal, ModelSelector::AllLocal {}))
        .unwrap();
    let (status, _) = pumas.post(key, "/v1/embeddings", embedding).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        pumas.get(key, "/v1/models").await.1,
        pumas.get(None, "/v1/models").await.1
    );
    pumas.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn nothing_opens_the_recording_of_a_caller_that_may_not_use_the_model() {
    let pumas = Pumas::start().await;
    let (key, _) = pumas.key().await;
    let mut body = typed("writer");
    body["input"] = json!({"kind": "audio", "encoding": "file", "data_base64": "bm90IGF1ZGlv"});
    for capability in [Some("audio_transcription"), None] {
        match capability {
            Some(name) => {
                body["capability"] = json!(name);
                body["options"] = json!({"kind": "audio"});
            }
            None => {
                body.as_object_mut().unwrap().remove("capability");
                body.as_object_mut().unwrap().remove("options");
            }
        }
        let path = "/v1/model-operations";
        let (status, answer) = pumas.post(Some(&key), path, body.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
        refused(path, "access_denied", &answer);
    }
    pumas.shut_down().await;
}

#[tokio::test]
async fn media_that_is_not_what_it_says_reaches_no_runtime() {
    let pumas = Pumas::start().await;
    // A DASH manifest: FFmpeg, which llama.cpp runs, opens what it names.
    let manifest = "PE1QRD48UGVyaW9kLz48L01QRD4gICAg";
    let part = |url: String| {
        let mut body = chat("writer");
        body["messages"][0]["content"] = json!([{"type": "image_url", "image_url": {"url": url}}]);
        body
    };
    for path in ["/v1/chat/completions", "/v1/completions"] {
        let body = part(format!("data:image/png;base64,{manifest}"));
        let (status, answer) = pumas.post(None, path, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
        assert!(refused(path, "invalid_request", &answer).contains("PNG"));
    }
    assert!(pumas.sent_to_runtime().is_empty());
    // The owner's own apps may still name an address.
    for url in [
        "https://example.org/a.png",
        "data:image/png;base64,iVBORw0KGgoAAAANSUhEUg==",
    ] {
        let body = part(url.to_owned());
        let (status, answer) = pumas.post(None, "/v1/chat/completions", body).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
    }
    assert_eq!(pumas.sent_to_runtime().len(), 2);
    pumas.shut_down().await;
}

#[tokio::test]
async fn a_key_that_is_not_valid_is_401_on_every_route_and_never_the_owner() {
    let pumas = Pumas::start().await;
    let (rotated, principal) = pumas.key().await;
    let Principal::EndpointKey(id) = &principal else {
        unreachable!()
    };
    pumas
        .policy
        .set_grant(GrantRequest::new(
            principal.clone(),
            ModelSelector::AllLocal {},
        ))
        .unwrap();
    let current = pumas.policy.rotate_endpoint_key(id).await.unwrap();
    let revoked = current.key.expose().to_owned();
    assert_eq!(
        pumas.get(Some(&revoked), "/v1/models").await.0,
        StatusCode::OK
    );
    // The value it had before is refused while the key is still good.
    let (status, answer) = pumas.get(Some(&rotated), "/v1/models").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(refused("/v1/models", "unauthenticated", &answer).contains("rotated"));
    // So is a good one that is not sent as it should be.
    for header in [
        revoked.clone(),
        format!("Token {revoked}"),
        format!("Bearer \"{revoked}\""),
        format!("Bearer {}", revoked.to_uppercase()),
        format!("Bearer {revoked}\u{e9}"),
        format!("Bearer <{revoked}>"),
        format!("Bearer:{revoked}"),
        format!("Bearer{revoked}"),
        format!("Bearer%20{revoked}"),
        format!("Bearer \u{feff}{revoked}"),
        format!("Bearer {}", &revoked[..10]),
    ] {
        let answer = reqwest::Client::new()
            .get(format!("http://{}/v1/models", pumas.server.addr()))
            .header(
                "authorization",
                reqwest::header::HeaderValue::from_bytes(header.as_bytes()).unwrap(),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(answer.status(), StatusCode::UNAUTHORIZED);
        assert!(!answer.text().await.unwrap().contains(&revoked[6..]));
    }
    pumas.policy.revoke_endpoint_key(id).await.unwrap();
    let unknown = format!("pumas_0123456789abcdef_{}", "0".repeat(64));
    let missing = "/v1/artifacts/00000000000000000000000000000000";
    for (key, reason) in [
        (rotated.as_str(), "revoked"),
        (revoked.as_str(), "revoked"),
        (unknown.as_str(), "not an endpoint key"),
        // Cut short, it is still not the owner's.
        (&revoked[..40], "not an endpoint key"),
    ] {
        for (method, path) in [
            (Method::GET, "/v1/models"),
            (Method::GET, "/v1/served-models"),
            (Method::GET, "/v1/capabilities?model=writer"),
            (Method::GET, "/v1/artifacts"),
            (Method::GET, missing),
            (Method::DELETE, missing),
            (Method::POST, "/v1/chat/completions"),
            (Method::POST, "/v1/completions"),
            (Method::POST, "/v1/embeddings"),
            (Method::POST, "/v1/images/generations"),
            (Method::POST, "/v1/audio/speech"),
            (Method::POST, "/v1/audio/transcriptions"),
            (Method::POST, "/v1/model-operations"),
        ] {
            let body = (method == Method::POST).then(|| chat("writer"));
            let (status, answer) = pumas.send(Some(key), method, path, body).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}: {answer}");
            let told = refused(path, "unauthenticated", &answer);
            assert!(told.contains(reason), "{path}: {told}");
            assert!(!answer.to_string().contains(key), "{path}");
        }
    }
    // A key is not taken for the owner at the routes of Pumas's own window.
    let status = json!({"jsonrpc": "2.0", "id": 1, "method": "get_status", "params": {}});
    let (code, answer) = pumas.post(Some(&revoked), "/rpc", status).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "{answer}");
    let (valid, _) = pumas.key().await;
    for events in [
        "/events/model-library-updates",
        "/events/remote-provider-updates",
    ] {
        for key in [&revoked, &valid] {
            let (code, answer) = pumas.get(Some(key), events).await;
            assert_eq!(code, StatusCode::FORBIDDEN, "{events}: {answer}");
        }
    }
    assert!(pumas.sent_to_runtime().is_empty());
    pumas.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn when_a_key_is_required_only_requests_with_one_are_answered() {
    let pumas = Pumas::start().await;
    let (key, principal) = pumas.key().await;
    pumas
        .policy
        .set_grant(GrantRequest::new(principal, one(WRITER)))
        .unwrap();
    let answer = pumas
        .rpc("set_access_settings", json!({"require_endpoint_key": true}))
        .await;
    assert_eq!(
        answer,
        json!({"success": true, "require_endpoint_key": true, "reason": null})
    );
    for token in [None, Some("sk-placeholder")] {
        for path in ["/v1/models", "/v1/served-models", "/v1/artifacts"] {
            let (status, answer) = pumas.get(token, path).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}: {answer}");
            let reason = refused(path, "unauthenticated", &answer);
            assert!(reason.contains("requires an endpoint key"), "{reason}");
        }
        let (status, _) = pumas
            .post(token, "/v1/chat/completions", chat("writer"))
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    // Pumas's own window reads one artifact by its id without a key.
    let missing = "/v1/artifacts/00000000000000000000000000000000";
    assert_eq!(pumas.get(None, missing).await.0, StatusCode::NOT_FOUND);
    let (status, _) = pumas.send(None, Method::DELETE, missing, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // With a key, and at Pumas's own window, nothing changed.
    let (status, _) = pumas
        .post(Some(&key), "/v1/chat/completions", chat("writer"))
        .await;
    assert_eq!(status, StatusCode::OK);
    let ran = pumas
        .rpc("run_model_operation", json!({"request": typed("writer")}))
        .await;
    assert!(ran["error"].is_null(), "{ran}");
    pumas.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_key_reads_and_deletes_only_the_artifacts_it_made() {
    let pumas = Pumas::start().await;
    let (key, principal) = pumas.key().await;
    let (other, _) = pumas.key().await;
    let data = pumas.root.path().join("launcher-data");
    let store = || crate::artifacts::ArtifactStore::for_launcher_data(&data);
    let mut ids = Vec::new();
    for store in [
        store(),
        store().made_by(&super::Caller::from(principal.clone())),
    ] {
        let (id, dir) = store.stage().await.unwrap();
        std::fs::write(dir.join("mesh.glb"), b"glTF\x02\0\0\0mesh").unwrap();
        store
            .publish(&id, "mesh.glb", "model/gltf-binary", json!({}))
            .await
            .unwrap();
        ids.push(format!("/v1/artifacts/{id}"));
    }
    let listed = |body: &Value| body["artifacts"].as_array().unwrap().len();
    assert_eq!(listed(&pumas.get(None, "/v1/artifacts").await.1), 2);
    let (_, mine) = pumas.get(Some(&key), "/v1/artifacts").await;
    assert_eq!(listed(&mine), 1);
    assert_eq!(mine["artifacts"][0]["principal"], principal.to_string());
    assert_eq!(mine["total_bytes"], 12);
    assert_eq!(listed(&pumas.get(Some(&other), "/v1/artifacts").await.1), 0);

    let [owners, keys] = [&ids[0], &ids[1]];
    assert_eq!(pumas.get(Some(&key), keys).await.0, StatusCode::OK);
    for (token, path) in [(&key, owners), (&other, keys)] {
        // As if it did not exist.
        assert_eq!(pumas.get(Some(token), path).await.0, StatusCode::NOT_FOUND);
        let (status, _) = pumas.send(Some(token), Method::DELETE, path, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    for path in [owners, keys] {
        assert_eq!(pumas.get(None, path).await.0, StatusCode::OK);
    }
    let (status, _) = pumas.send(Some(&key), Method::DELETE, keys, None).await;
    assert!(status.is_success());
    assert_eq!(pumas.get(None, keys).await.0, StatusCode::NOT_FOUND);
    pumas.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn the_desktop_manages_grants_and_keys_and_a_key_is_in_one_answer_only() {
    let (logged, _logging) = CapturedLogs::of_this_thread(tracing::Level::TRACE);
    let pumas = Pumas::start().await;
    let policy = pumas.rpc("get_access_policy", json!({})).await;
    assert_eq!(policy["success"], true);
    assert_eq!(policy["require_endpoint_key"], false);
    assert_eq!(policy["unavailable_reason"], Value::Null);
    assert_eq!(policy["keys"], json!([]));
    assert_eq!(policy["grants"].as_array().unwrap().len(), 1);
    assert_eq!(policy["grants"][0]["built_in"], true);
    assert_eq!(
        policy["principals"][0],
        json!({"principal": "owner", "name": "Owner", "shares_by_name": false})
    );
    assert_eq!(
        policy["principals"][1]["principal"],
        "plugin:community-tokens"
    );
    let operations = policy["operations"].as_array().unwrap();
    // Each once: `chat` would be `chat_generation` a second time.
    for (name, listed) in [
        ("chat_generation", true),
        ("text_embedding", true),
        ("chat", false),
        ("images", false),
    ] {
        assert_eq!(operations.contains(&json!(name)), listed, "{name}");
    }

    let made = pumas
        .rpc(
            "create_endpoint_key",
            json!({"label": "Laptop", "user": "Sam"}),
        )
        .await;
    let first = made["value"].as_str().unwrap().to_owned();
    let id = made["key"]["id"].as_str().unwrap().to_owned();
    let rotated = pumas
        .rpc("rotate_endpoint_key", json!({"key_id": id}))
        .await;
    let key = rotated["value"].as_str().unwrap().to_owned();
    assert_ne!(first, key);
    assert_eq!(
        pumas.memory.get(SecretKind::EndpointKey, &id),
        Some(key.clone())
    );
    let principal = format!("endpoint_key:{id}");

    let check = |operation: &str| {
        pumas.rpc(
            "check_access",
            json!({"principal": principal, "model_id": WRITER, "operation": operation}),
        )
    };
    let denied = check("chat").await;
    assert_eq!(denied["allowed"], false);
    assert_eq!(denied["code"], "model_not_granted");
    assert!(denied["reason"].is_string());
    let granted = pumas
        .rpc(
            "set_access_grant",
            json!({"principal": principal, "selector": {"kind": "model", "model": WRITER},
                "operations": ["chat"]}),
        )
        .await;
    assert_eq!(granted["success"], true, "{granted}");
    let grant_id = granted["grant"]["id"].clone();
    for name in ["chat", "chat_generation"] {
        assert_eq!(
            check(name).await,
            json!({"success": true, "allowed": true, "grant_id": grant_id,
                "code": null, "reason": null}),
            "{name}"
        );
    }
    assert_eq!(
        check("text_embedding").await["code"],
        "operation_not_granted"
    );
    let absent = pumas
        .rpc(
            "check_access",
            json!({"principal": "owner", "model_id": "llm/acme/absent"}),
        )
        .await;
    assert_eq!(absent["code"], "unknown_model");

    // Each refused change says why.
    let connector = "plugin:community-tokens";
    for (method, params, reason) in [
        (
            "set_access_grant",
            json!({"principal": principal, "selector": {"kind": "all_local"},
                "operations": ["fly"]}),
            "not an operation",
        ),
        (
            "set_access_grant",
            json!({"principal": principal, "selector": {"kind": "model", "model": WRITER},
                "alias": "x"}),
            "another name",
        ),
        (
            "set_access_grant",
            json!({"principal": connector, "selector": {"kind": "all_local"}}),
            "one by one",
        ),
        (
            "set_access_grant",
            json!({"principal": connector,
                "selector": {"kind": "model", "model": "openrouter:a/b"}}),
            "cannot be shared: OpenRouter is turned off",
        ),
        (
            "set_access_grant",
            json!({"principal": "endpoint_key:0123456789abcdef",
                "selector": {"kind": "all_local"}}),
            "no such endpoint key",
        ),
        (
            "remove_access_grant",
            json!({"grant_id": "owner-local-models"}),
            "built in",
        ),
        (
            "revoke_endpoint_key",
            json!({"key_id": "x"}),
            "no endpoint key",
        ),
        ("create_endpoint_key", json!({"label": " "}), "line of text"),
    ] {
        let answer = pumas.rpc(method, params.clone()).await;
        assert_eq!(answer["success"], false, "{method} {params}: {answer}");
        let told = answer["reason"].as_str().unwrap();
        assert!(told.contains(reason), "{method}: {told}");
    }

    let removed = pumas
        .rpc("remove_access_grant", json!({"grant_id": grant_id}))
        .await;
    assert_eq!(removed["grant"]["id"], grant_id);
    pumas.get(Some(&key), "/v1/models").await;
    pumas.get(Some(&first), "/v1/models").await;
    // A key where its id belongs is not repeated.
    let wrong = pumas
        .rpc("revoke_endpoint_key", json!({"key_id": key}))
        .await;
    assert_eq!(wrong["success"], false);
    let policy = pumas.rpc("get_access_policy", json!({})).await;
    let revoked = pumas
        .rpc("revoke_endpoint_key", json!({"key_id": id}))
        .await;
    assert_eq!(revoked["success"], true);
    assert_eq!(revoked["value"], Value::Null);
    assert!(revoked["key"]["revoked_at"].is_string());
    assert_eq!(pumas.memory.get(SecretKind::EndpointKey, &id), None);

    pumas.server.shutdown().await.unwrap();
    let logs = logged.text();
    // The calls above were logged, at every level.
    for logged in ["RPC call received", "DEBUG ", "TRACE "] {
        assert!(logs.contains(logged), "{logged} is missing");
    }
    let file = data_file(&pumas, "metadata/access_policy.json");
    for text in [
        logs,
        file,
        wrong.to_string(),
        policy.to_string(),
        revoked.to_string(),
    ] {
        for value in [&first, &key] {
            assert!(!text.contains(value.rsplit('_').next().unwrap()));
        }
    }
}

fn data_file(pumas: &Pumas, name: &str) -> String {
    std::fs::read_to_string(pumas.root.path().join("launcher-data").join(name)).unwrap()
}
