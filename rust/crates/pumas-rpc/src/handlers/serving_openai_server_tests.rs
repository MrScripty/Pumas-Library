//! Tier 1 readiness against a fake OpenAI-compatible server: no runtime is
//! installed or started.

use super::*;
use pumas_library::models::{RuntimeEndpointUrl, RuntimeLifecycleState};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::Arc;

fn launch() -> OpenAiServerLaunch {
    let plugins = crate::plugins::registry();
    plugins
        .get("vllm")
        .unwrap()
        .as_inference_backend()
        .unwrap()
        .openai_server_spec()
        .unwrap()
        .launch
}

/// A server whose `/health` answers `health` and whose `/v1/models` lists
/// `listed`, as vLLM's and SGLang's do once a model is loaded.
async fn fake_server(health: Arc<AtomicU16>, listed: &'static str) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let app = axum::Router::new()
        .route(
            "/health",
            axum::routing::get(move || {
                let health = health.clone();
                async move {
                    axum::http::StatusCode::from_u16(health.load(Ordering::SeqCst)).unwrap()
                }
            }),
        )
        .route(
            "/v1/models",
            axum::routing::get(move || async move {
                (
                    [(axum::http::header::CONTENT_TYPE, "application/json")],
                    format!(
                        r#"{{"object":"list","data":[{{"id":"{listed}","object":"model","owned_by":"vllm","max_model_len":32768}}]}}"#
                    ),
                )
            }),
        );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    endpoint
}

fn owned(endpoint: &str) -> OwnedRuntimeProfileObservation {
    OwnedRuntimeProfileObservation {
        generation: 1,
        pid: Some(std::process::id()),
        state: RuntimeLifecycleState::Running,
        endpoint_url: RuntimeEndpointUrl::parse(endpoint).unwrap(),
        model_path: None,
        context_size: None,
    }
}

#[tokio::test]
async fn a_server_is_ready_once_healthy_and_listing_the_model_alias() {
    let root = tempfile::tempdir().unwrap();
    let state = crate::handlers::test_support::build_test_app_state(root.path()).await;
    let health = Arc::new(AtomicU16::new(503));
    let endpoint = fake_server(health.clone(), "llm/qwen/qwen3-0_6b").await;
    let owned = owned(&endpoint);
    let launch = launch();
    // Loading: the server answers, but not healthy yet.
    assert_eq!(
        probe_ready(&state, &owned, &launch, "llm/qwen/qwen3-0_6b").await,
        None
    );
    health.store(200, Ordering::SeqCst);
    let facts = probe_ready(&state, &owned, &launch, "llm/qwen/qwen3-0_6b")
        .await
        .expect("healthy and listing the alias");
    assert_eq!(facts.context_size, Some(32768));
    // Another model's server is never this model's.
    assert_eq!(
        probe_ready(&state, &owned, &launch, "llm/other/model").await,
        None
    );
}

#[tokio::test]
async fn nothing_listening_is_not_ready() {
    let root = tempfile::tempdir().unwrap();
    let state = crate::handlers::test_support::build_test_app_state(root.path()).await;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    assert_eq!(
        probe_ready(&state, &owned(&endpoint), &launch(), "llm/a/b").await,
        None
    );
}

#[test]
fn the_model_list_names_the_alias_and_its_loaded_context() {
    let body = br#"{"object":"list","data":[{"id":"a","max_model_len":8192},{"id":"b"}]}"#;
    assert_eq!(
        listed_facts(body, "a"),
        Some(ServedFacts {
            context_size: Some(8192)
        })
    );
    assert_eq!(
        listed_facts(body, "b"),
        Some(ServedFacts { context_size: None })
    );
    assert_eq!(listed_facts(body, "c"), None);
    assert_eq!(listed_facts(b"not json", "a"), None);
    let huge = br#"{"data":[{"id":"a","max_model_len":99999999999}]}"#;
    assert_eq!(
        listed_facts(huge, "a"),
        Some(ServedFacts { context_size: None })
    );
}
