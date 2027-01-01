use super::*;
use pumas_library::models::{
    ModelServingConfig, RuntimeDeviceMode, RuntimeProfileId, RuntimeProviderMode,
};

#[tokio::test]
async fn router_endpoint_after_launch_waits_for_delayed_readiness() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    let ready = Arc::new(AtomicBool::new(false));
    let server_ready = ready.clone();
    let app = axum::Router::new().route(
        "/v1/models",
        axum::routing::get(move || {
            let ready = server_ready.clone();
            async move {
                // The first observation is loading; subsequent observations are ready.
                if ready.swap(true, Ordering::SeqCst) {
                    (
                        axum::http::StatusCode::OK,
                        axum::Json(serde_json::json!({"data": [{"id": "models/example.gguf", "status": {"value": "unloaded"}}]})),
                    )
                } else {
                    (
                        axum::http::StatusCode::SERVICE_UNAVAILABLE,
                        axum::Json(serde_json::json!({"error": "loading"})),
                    )
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let request = ServeModelRequest {
        model_id: "models/example.gguf".to_string(),
        config: ModelServingConfig {
            provider: RuntimeProviderId::LlamaCpp,
            profile_id: RuntimeProfileId::parse("llama-router").unwrap(),
            device_mode: RuntimeDeviceMode::Cpu,
            device_id: None,
            gpu_layers: None,
            tensor_split: None,
            cpu_moe_layers: None,
            context_size: None,
            parallel_requests: None,
            keep_loaded: true,
            model_alias: None,
        },
    };
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = axum::serve(listener, app).with_graceful_shutdown(async {
        let _ = stopped.await;
    });
    let check = async {
        let client = crate::provider_clients::LlamaCppRouterClient::new(reqwest::Client::new());
        let result = router_endpoint_after_launch(
            &client,
            &endpoint,
            &request,
            RouterReadiness {
                model_id: &request.model_id,
                deadline: tokio::time::Instant::now() + Duration::from_secs(2),
            },
            || Ok(true),
            || Ok(true),
        )
        .await;
        stop.send(()).unwrap();
        result
    };
    let (served, result) = tokio::join!(server, check);
    served.unwrap();
    assert!(
        ready.load(Ordering::SeqCst),
        "fixture must observe the initial loading request"
    );
    assert!(
        result.is_ok(),
        "router should wait for delayed readiness, got {result:?}"
    );
}

#[test]
fn llama_cpp_router_launch_overrides_leave_context_to_model_preset() {
    let mut profile = RuntimeProfileConfig::managed(
        RuntimeProfileId::parse("llama-router").unwrap(),
        RuntimeProviderId::LlamaCpp,
        RuntimeProviderMode::LlamaCppRouter,
        "Router",
    );
    profile.device.mode = RuntimeDeviceMode::Gpu;
    profile.device.gpu_layers = Some(20);
    profile.device.tensor_split = Some(vec![1.0, 1.0]);
    let request = ServeModelRequest {
        model_id: "models/example.gguf".to_string(),
        config: ModelServingConfig {
            provider: RuntimeProviderId::LlamaCpp,
            profile_id: RuntimeProfileId::parse("llama-router").unwrap(),
            device_mode: RuntimeDeviceMode::Gpu,
            device_id: None,
            gpu_layers: None,
            tensor_split: None,
            cpu_moe_layers: None,
            context_size: Some(8192),
            parallel_requests: None,
            keep_loaded: true,
            model_alias: None,
        },
    };

    let overrides = llama_cpp_router_launch_overrides(&request, &profile);

    let device = overrides.device.expect("router device override");
    assert_eq!(device.mode, RuntimeDeviceMode::Gpu);
    assert_eq!(device.gpu_layers, Some(20));
    assert_eq!(device.tensor_split, Some(vec![1.0, 1.0]));
    assert_eq!(overrides.context_size, None);
}

fn request() -> ServeModelRequest {
    ServeModelRequest {
        model_id: "models/example.gguf".into(),
        config: ModelServingConfig {
            provider: RuntimeProviderId::LlamaCpp,
            profile_id: RuntimeProfileId::parse("llama-router").unwrap(),
            device_mode: RuntimeDeviceMode::Cpu,
            device_id: None,
            gpu_layers: None,
            tensor_split: None,
            cpu_moe_layers: None,
            context_size: None,
            parallel_requests: None,
            keep_loaded: true,
            model_alias: None,
        },
    }
}

#[tokio::test]
async fn router_profile_start_session_admits_requested_model_context_without_relaunch() {
    use pumas_library::models::{RuntimeEndpointUrl, RuntimeLifecycleState};
    use std::cell::Cell;

    let endpoint = RuntimeEndpointUrl::parse("http://127.0.0.1:1").unwrap();
    let owned = OwnedRuntimeProfileObservation {
        generation: 7,
        pid: Some(42),
        state: RuntimeLifecycleState::Running,
        endpoint_url: endpoint.clone(),
        model_path: None,
        context_size: None,
    };
    let launches = Cell::new(0);
    let mut request = request();
    request.config.context_size = Some(18000);
    let result = select_router_session(Some(owned.clone()), false, &request, &endpoint, || {
        launches.set(launches.get() + 1);
        std::future::ready(Ok(owned.clone()))
    })
    .await;

    assert_eq!(launches.get(), 0);
    assert_eq!(result.unwrap(), owned);
}

#[tokio::test]
async fn router_session_reuses_current_without_launch_and_rejects_context_change() {
    use pumas_library::models::{RuntimeEndpointUrl, RuntimeLifecycleState};
    use std::cell::Cell;
    let endpoint = RuntimeEndpointUrl::parse("http://127.0.0.1:1").unwrap();
    let owned = OwnedRuntimeProfileObservation {
        generation: 7,
        pid: Some(42),
        state: RuntimeLifecycleState::Running,
        endpoint_url: endpoint.clone(),
        model_path: None,
        context_size: Some(8192),
    };
    let launches = Cell::new(0);
    let mut request = request();
    for context in [None, Some(8192), Some(4096)] {
        request.config.context_size = context;
        let result = select_router_session(Some(owned.clone()), false, &request, &endpoint, || {
            launches.set(launches.get() + 1);
            std::future::ready(Ok(owned.clone()))
        })
        .await;
        if context == Some(4096) {
            assert!(result
                .unwrap_err()
                .message
                .contains("Stop the llama.cpp router profile"));
        } else {
            assert_eq!(result.unwrap(), owned);
        }
    }
    assert_eq!(
        launches.get(),
        0,
        "an unreachable existing endpoint never authorizes relaunch"
    );
    let result = select_router_session(None, true, &request, &endpoint, || {
        launches.set(launches.get() + 1);
        std::future::ready(Ok(owned.clone()))
    })
    .await;
    assert!(result.is_err());
    assert_eq!(
        launches.get(),
        0,
        "an unowned active session cannot be adopted"
    );
    request.config.context_size = None;
    assert_eq!(
        select_router_session(None, false, &request, &endpoint, || {
            launches.set(launches.get() + 1);
            std::future::ready(Ok(owned.clone()))
        })
        .await
        .unwrap(),
        owned
    );
    assert_eq!(launches.get(), 1);
    for state in [
        RuntimeLifecycleState::Stopped,
        RuntimeLifecycleState::Failed,
    ] {
        let mut terminal = owned.clone();
        terminal.state = state;
        terminal.pid = None;
        let before = launches.get();
        assert_eq!(
            select_router_session(Some(terminal), false, &request, &endpoint, || {
                launches.set(launches.get() + 1);
                std::future::ready(Ok(owned.clone()))
            })
            .await
            .unwrap(),
            owned
        );
        assert_eq!(launches.get(), before + 1);
    }
    for state in [
        RuntimeLifecycleState::Starting,
        RuntimeLifecycleState::Stopping,
    ] {
        let mut active = owned.clone();
        active.state = state;
        let before = launches.get();
        assert!(
            select_router_session(Some(active), false, &request, &endpoint, || {
                launches.set(launches.get() + 1);
                std::future::ready(Ok(owned.clone()))
            })
            .await
            .is_err()
        );
        assert_eq!(launches.get(), before);
    }
}

async fn model_load_case(
    catalog: &'static str,
    post_status: axum::http::StatusCode,
    owned: bool,
    listener_owned: bool,
    slow_body: bool,
) -> (Result<(), ModelServeError>, usize, usize) {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    let posts = Arc::new(AtomicUsize::new(0));
    let reads = Arc::new(AtomicUsize::new(0));
    let post_count = posts.clone();
    let read_count = reads.clone();
    let app = axum::Router::new()
        .route("/models/load", axum::routing::post(move || {
            let count = post_count.clone();
            async move { count.fetch_add(1, Ordering::SeqCst); (post_status, "model is already running") }
        }))
        .route("/v1/models", axum::routing::get(move || {
            let reads = read_count.clone();
            async move {
                let count = reads.fetch_add(1, Ordering::SeqCst);
                if slow_body {
                    return axum::response::Response::new(axum::body::Body::from_stream(
                        futures::stream::once(async {
                            tokio::time::sleep(Duration::from_millis(100)).await;
                            Ok::<_, std::io::Error>("{}")
                        }),
                    ));
                }
                let loading = match catalog {
                    "eventually-loaded" => Some(1),
                    "loaded-after-five" => Some(5),
                    _ => None,
                };
                let body = if let Some(loading) = loading {
                    if count < loading { r#"{"data":[{"id":"models/example.gguf","status":{"value":"loading"}}]}"# }
                    else { r#"{"data":[{"id":"models/example.gguf","status":{"value":"loaded"}}]}"# }
                } else { catalog };
                axum::response::Response::new(axum::body::Body::from(body))
            }
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = axum::serve(listener, app).with_graceful_shutdown(async {
        let _ = stopped.await;
    });
    let check = async {
        let client = crate::provider_clients::LlamaCppRouterClient::new(reqwest::Client::new());
        let request = request();
        let budget = if slow_body || catalog.contains("unloaded") {
            Duration::from_millis(40)
        } else if catalog == "loaded-after-five" {
            Duration::from_millis(600)
        } else {
            Duration::from_secs(2)
        };
        let result = load_router_model(
            &client,
            &endpoint,
            &request,
            &request.model_id,
            budget,
            std::future::pending(),
            || Ok(owned && listener_owned),
        )
        .await;
        stop.send(()).unwrap();
        result
    };
    let (served, result) = tokio::join!(server, check);
    served.unwrap();
    (
        result,
        posts.load(Ordering::SeqCst),
        reads.load(Ordering::SeqCst),
    )
}

#[tokio::test]
async fn router_load_posts_once_and_waits_for_exact_loaded_status() {
    let (result, posts, reads) = model_load_case(
        "eventually-loaded",
        axum::http::StatusCode::OK,
        true,
        true,
        false,
    )
    .await;
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(posts, 1);
    assert_eq!(reads, 2);
}

#[tokio::test]
async fn router_load_rejects_bad_catalog_and_never_retries_post() {
    for catalog in [
        "not json",
        r#"{"data":[]}"#,
        r#"{"data":[{"id":"wrong","status":{"value":"loaded"}}]}"#,
        r#"{"data":[{"id":"models/example.gguf","status":{"value":"loaded","failed":true}}]}"#,
        r#"{"data":[{"id":"models/example.gguf","status":{"value":"unloaded","exit_code":10,"failed":true}}]}"#,
        r#"{"data":[{"id":"models/example.gguf","status":{"value":"unloaded"}}]}"#,
        r#"{"data":[{"id":"models/example.gguf","status":{"value":"loaded"}},{"id":"models/example.gguf","status":{"value":"loaded"}}]}"#,
    ] {
        let (result, posts, _) =
            model_load_case(catalog, axum::http::StatusCode::OK, true, true, false).await;
        assert!(result.is_err(), "{catalog}");
        assert_eq!(posts, 1);
    }
    // The legacy body substring cannot serve as loaded-model proof.
    let (result, posts, _) = model_load_case(
        "not json",
        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
        true,
        true,
        false,
    )
    .await;
    assert!(result.is_err());
    assert_eq!(posts, 1);
}

#[tokio::test]
async fn router_load_refuses_mutation_without_owner_or_listener_and_bounds_body() {
    for (owned, listener_owned) in [(false, true), (true, false)] {
        let (result, posts, reads) = model_load_case(
            "eventually-loaded",
            axum::http::StatusCode::OK,
            owned,
            listener_owned,
            false,
        )
        .await;
        assert!(result.is_err());
        assert_eq!((posts, reads), (0, 0));
    }
    let (result, posts, _) =
        model_load_case("{}", axum::http::StatusCode::OK, true, true, true).await;
    assert!(result.is_err());
    assert_eq!(posts, 1);
}

/// How a load ends that the router tells about every ten seconds, in simulated
/// time, and after how many seconds.
fn followed(
    told: impl Fn(u64) -> Result<Option<LlamaModelState>, String>,
) -> (Result<(), String>, u64) {
    let start = tokio::time::Instant::now();
    let at = |seconds| start + Duration::from_secs(seconds);
    let mut watch = LoadWatch::new(LOAD_SILENCE, start);
    watch.accepted(at(1));
    let end = (10..10_000)
        .step_by(10)
        .find_map(|seconds| Some((watch.ended(at(seconds), told(seconds))?, seconds)));
    end.expect("a load ends")
}

#[test]
fn a_load_may_take_as_long_as_the_router_says_that_it_goes_on() {
    use LlamaModelState::{Loaded, Loading};
    let well = followed(|at| Ok(Some(if at < 400 { Loading } else { Loaded })));
    assert_eq!(well, (Ok(()), 400));
    let badly = followed(|at| match at {
        ..=400 => Ok(Some(Loading)),
        _ => Err("it failed to load".into()),
    });
    assert_eq!(badly, (Err("it failed to load".into()), 410));
    // Too busy to answer now and then.
    let busy = followed(|at| match at {
        400.. => Ok(Some(Loaded)),
        _ if at.is_multiple_of(50) => Ok(Some(Loading)),
        _ => Ok(None),
    });
    assert_eq!(busy, (Ok(()), 400));
}

#[test]
fn a_load_ends_when_the_router_gives_no_sign_of_it() {
    use LlamaModelState::{Loaded, Loading, Unloaded};
    for silent in [None, Some(Unloaded)] {
        let (ended, at) = followed(|at| Ok(if at <= 400 { Some(Loading) } else { silent }));
        assert!(ended.unwrap_err().contains("no sign of loading"));
        assert_eq!(at, 400 + LOAD_SILENCE.as_secs());
    }
    // What it says before it accepted the load is about an earlier one.
    let start = tokio::time::Instant::now();
    let mut watch = LoadWatch::new(LOAD_SILENCE, start);
    assert_eq!(watch.ended(start, Ok(Some(Loaded))), None);
    watch.accepted(start);
    assert_eq!(watch.ended(start, Ok(Some(Loaded))), Some(Ok(())));
}

#[tokio::test]
async fn a_router_that_goes_on_loading_is_followed_past_the_time_it_may_be_silent() {
    let (result, posts, reads) = model_load_case(
        "loaded-after-five",
        axum::http::StatusCode::OK,
        true,
        true,
        false,
    )
    .await;
    assert!(result.is_ok(), "{result:?}");
    assert_eq!((posts, reads), (1, 6));
}

#[tokio::test]
async fn router_b9090_unloaded_failed_catalog_is_ready_before_explicit_load() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    let posts = Arc::new(AtomicUsize::new(0));
    let catalog_posts = posts.clone();
    let load_posts = posts.clone();
    let app = axum::Router::new()
        .route(
            "/models/load",
            axum::routing::post(move || {
                let posts = load_posts.clone();
                async move {
                    posts.fetch_add(1, Ordering::SeqCst);
                    axum::http::StatusCode::OK
                }
            }),
        )
        .route(
            "/v1/models",
            axum::routing::get(move || {
                let posts = catalog_posts.clone();
                async move {
                    // Exact minimized b9090 no-load identity/status, followed by
                    // positive model readiness only after the single explicit POST.
                    let status = if posts.load(Ordering::SeqCst) == 0 {
                        serde_json::json!({"value": "unloaded", "failed": true, "exit_code": 10})
                    } else {
                        serde_json::json!({"value": "loaded"})
                    };
                    axum::Json(serde_json::json!({"data": [{
                        "id": "llm/qwen3/qwen3-4b-instruct-2507-q6_kcopy1", "status": status
                    }]}))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = axum::serve(listener, app).with_graceful_shutdown(async {
        let _ = stopped.await;
    });
    let check = async {
        let client = crate::provider_clients::LlamaCppRouterClient::new(reqwest::Client::new());
        let mut request = request();
        request.model_id = "llm/qwen3/qwen3-4b-instruct-2507-q6_kcopy1".into();
        let result = router_endpoint_after_launch(
            &client,
            &endpoint,
            &request,
            RouterReadiness {
                model_id: &request.model_id,
                deadline: tokio::time::Instant::now() + Duration::from_secs(1),
            },
            || Ok(true),
            || Ok(true),
        )
        .await;
        let result = match result {
            Ok(()) => {
                load_router_model(
                    &client,
                    &endpoint,
                    &request,
                    &request.model_id,
                    Duration::from_secs(1),
                    std::future::pending(),
                    || Ok(true),
                )
                .await
            }
            Err(error) => Err(error),
        };
        stop.send(()).unwrap();
        result
    };
    let (served, result) = tokio::join!(server, check);
    served.unwrap();
    assert_eq!(posts.load(Ordering::SeqCst), 1);
    assert!(
        result.is_ok(),
        "fresh b9090 router must admit explicit load: {result:?}"
    );
}

#[tokio::test]
async fn router_context_preparation_reloads_once_before_one_load_and_runtime_proof() {
    use std::sync::{Arc, Mutex};
    let events = Arc::new(Mutex::new(Vec::new()));
    let catalog_events = events.clone();
    let load_events = events.clone();
    let props_events = events.clone();
    let app = axum::Router::new()
        .route("/v1/models", axum::routing::get(move |query: axum::extract::Query<std::collections::HashMap<String, String>>| {
            let events = catalog_events.clone();
            async move {
                let mut events = events.lock().unwrap();
                let context = if query.get("reload").map(String::as_str) == Some("1") {
                    assert_eq!(events.last(), Some(&"preset"));
                    events.push("reload");
                    "18000"
                } else if events.contains(&"reload") { "18000" } else { "4096" };
                let state = if events.contains(&"load") { "loaded" } else { "unloaded" };
                events.push("catalog");
                axum::Json(serde_json::json!({"data":[{"id":"models/example.gguf", "status":{
                    "value":state, "failed":false, "args":["llama-server","--ctx-size",context]
                }}]}))
            }
        }))
        .route("/models/load", axum::routing::post(move |body: axum::Json<Value>| {
            let events = load_events.clone();
            async move {
                assert_eq!(body.0, serde_json::json!({"model":"models/example.gguf"}));
                let mut events = events.lock().unwrap();
                assert!(events.contains(&"reload"));
                events.push("load");
                axum::Json(serde_json::json!({"success":true}))
            }
        }))
        .route("/props", axum::routing::get(move |query: axum::extract::Query<std::collections::HashMap<String, String>>| {
            let events = props_events.clone();
            async move {
                assert_eq!(query.get("model").map(String::as_str), Some("models/example.gguf"));
                assert_eq!(query.get("autoload").map(String::as_str), Some("false"));
                events.lock().unwrap().push("props");
                axum::Json(serde_json::json!({"default_generation_settings":{"n_ctx":18176}}))
            }
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = axum::serve(listener, app).with_graceful_shutdown(async {
        let _ = stopped.await;
    });
    let check = async {
        let client = crate::provider_clients::LlamaCppRouterClient::new(reqwest::Client::new());
        let request = request();
        let serving = pumas_library::serving::ServingService::with_provider_registry(
            pumas_library::ProviderRegistry::builtin(),
        );
        let _load_operation = serving.begin_load(&request).unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        prepare_router_context(
            &client,
            &endpoint,
            18000,
            RouterReadiness {
                model_id: &request.model_id,
                deadline,
            },
            || Ok(true),
            || Ok(true),
            || async {
                let snapshot = serving.status().await.snapshot;
                assert_eq!(
                    snapshot.served_models[0].load_state,
                    ServedModelLoadState::Loading
                );
                ensure_router_context_change_allowed(
                    &snapshot,
                    &request.config.profile_id,
                    &request.model_id,
                )?;
                events.lock().unwrap().push("preset");
                Ok(())
            },
        )
        .await
        .unwrap();
        load_router_model(
            &client,
            &endpoint,
            &request,
            &request.model_id,
            Duration::from_secs(5),
            std::future::pending(),
            || Ok(true),
        )
        .await
        .unwrap();
        client
            .verify_router_runtime_context(&endpoint, &request.model_id, 18000, deadline)
            .await
            .unwrap();
        stop.send(()).unwrap();
    };
    let (served, ()) = tokio::join!(server, check);
    served.unwrap();
    let events = events.lock().unwrap();
    assert_eq!(events.iter().filter(|event| **event == "reload").count(), 1);
    assert_eq!(events.iter().filter(|event| **event == "load").count(), 1);
    assert_eq!(events.last(), Some(&"props"));
}

/// A stop is told to the router, unless the process that loaded is gone.
#[tokio::test]
async fn a_load_that_is_stopped_is_ended_in_its_router_only() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    for its_router_runs in [true, false] {
        let unloaded = Arc::new(AtomicBool::new(false));
        let (told, asked) = (unloaded.clone(), unloaded.clone());
        let state = move || {
            let state = ["loading", "unloaded"][usize::from(asked.load(Ordering::SeqCst))];
            async move {
                axum::Json(serde_json::json!({"data": [
                    {"id": "models/example.gguf", "status": {"value": state}}
                ]}))
            }
        };
        let done = || async { axum::Json(serde_json::json!({"success": true})) };
        let app = axum::Router::new()
            .route("/v1/models", axum::routing::get(state))
            .route("/models/load", axum::routing::post(done))
            .route(
                "/models/unload",
                axum::routing::post(move || {
                    told.store(true, Ordering::SeqCst);
                    done()
                }),
            );
        let (endpoint, stop, server) = mock_router(app).await;
        let client = crate::provider_clients::LlamaCppRouterClient::new(reqwest::Client::new());
        let request = request();
        let stopped = AtomicBool::new(false);
        let load = load_router_model(
            &client,
            &endpoint,
            &request,
            &request.model_id,
            Duration::from_secs(60),
            async {
                tokio::time::sleep(Duration::from_millis(600)).await;
                stopped.store(true, Ordering::SeqCst);
                CalledOff::Stopped
            },
            || Ok(its_router_runs || !stopped.load(Ordering::SeqCst)),
        );
        let ended = tokio::time::timeout(Duration::from_secs(20), load).await;
        assert!(ended.unwrap().is_err());
        assert_eq!(unloaded.load(Ordering::SeqCst), its_router_runs);
        drop(client);
        stop.send(()).unwrap();
        server.await.unwrap();
    }
}

/// Serve `app` on a loopback port until the returned sender stops it.
async fn mock_router(
    app: axum::Router,
) -> (
    String,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = stopped.await;
            })
            .await
            .unwrap();
    });
    (endpoint, stop, server)
}

async fn prepare_selected_context(
    endpoint: &str,
    mutations: &std::cell::Cell<usize>,
) -> Result<(), String> {
    let client = crate::provider_clients::LlamaCppRouterClient::new(reqwest::Client::new());
    prepare_router_context(
        &client,
        endpoint,
        18000,
        RouterReadiness {
            model_id: "selected",
            deadline: tokio::time::Instant::now() + Duration::from_secs(2),
        },
        || Ok(true),
        || Ok(true),
        || async {
            mutations.set(mutations.get() + 1);
            Ok(())
        },
    )
    .await
}

#[tokio::test]
async fn router_context_preparation_rejects_malformed_catalog_without_mutation() {
    let selected = serde_json::json!({"id":"selected","status":{"value":"unloaded","args":["llama-server","--ctx-size","4096"]}});
    let mut catalogs = [
        serde_json::json!({"id":"other","status":{"value":"invalid"}}),
        serde_json::json!({"id":"selected","status":{"value":"unloaded"}}),
    ]
    .into_iter()
    .map(|other| serde_json::json!({"data":[selected.clone(), other]}))
    .collect::<Vec<_>>();
    for args in [serde_json::json!([]), serde_json::json!([""])] {
        let mut malformed = selected.clone();
        malformed["status"]["args"] = args;
        catalogs.push(serde_json::json!({"data":[malformed]}));
    }
    for catalog in catalogs {
        let app = axum::Router::new().route(
            "/v1/models",
            axum::routing::get(move || {
                let catalog = catalog.clone();
                async move { axum::Json(catalog) }
            }),
        );
        let mutations = std::cell::Cell::new(0);
        let (endpoint, stop, server) = mock_router(app).await;
        let result = prepare_selected_context(&endpoint, &mutations).await;
        stop.send(()).unwrap();
        server.await.unwrap();
        assert!(result.is_err());
        assert_eq!(mutations.get(), 0);
    }
}

/// The reload would unload the selected model, so it is refused while that
/// model runs at another context, with the context it runs at and the cure.
#[tokio::test]
async fn router_context_preparation_refuses_running_selected_model_without_mutation() {
    for (state, args, named) in [
        (
            "loaded",
            serde_json::json!(["llama-server", "--ctx-size", "4096"]),
            "context 4096",
        ),
        (
            "loading",
            serde_json::json!(["llama-server", "-c", "4096"]),
            "context 4096",
        ),
        (
            "sleeping",
            serde_json::json!(["llama-server"]),
            "its default context",
        ),
    ] {
        let catalog = serde_json::json!({"data":[
            {"id":"selected","status":{"value":state,"args":args}},
        ]});
        let app = axum::Router::new().route(
            "/v1/models",
            axum::routing::get(move || {
                let catalog = catalog.clone();
                async move { axum::Json(catalog) }
            }),
        );
        let mutations = std::cell::Cell::new(0);
        let (endpoint, stop, server) = mock_router(app).await;
        let error = prepare_selected_context(&endpoint, &mutations).await;
        stop.send(()).unwrap();
        server.await.unwrap();
        let error = error.unwrap_err();
        assert_eq!(
            error,
            format!("llama.cpp router is running this model with {named}; unload it before serving it with context 18000, because applying a new context reloads the model"),
            "{state}"
        );
        assert_eq!(mutations.get(), 0);
    }
}

/// A second model gets its own context while the first stays loaded: the
/// preset reload replaces only the selected model's entry.
#[tokio::test]
async fn router_context_preparation_applies_context_beside_running_models() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    for other in ["loaded", "loading", "sleeping"] {
        let reloads = Arc::new(AtomicUsize::new(0));
        let observed = reloads.clone();
        let app = axum::Router::new().route(
            "/v1/models",
            axum::routing::get(
                move |query: axum::extract::Query<std::collections::HashMap<String, String>>| {
                    let reloads = observed.clone();
                    async move {
                        if query.get("reload").map(String::as_str) == Some("1") {
                            reloads.fetch_add(1, Ordering::SeqCst);
                        }
                        let selected = if reloads.load(Ordering::SeqCst) > 0 {
                            serde_json::json!(["llama-server", "--ctx-size", "18000"])
                        } else {
                            serde_json::json!(["llama-server"])
                        };
                        axum::Json(serde_json::json!({"data":[
                            {"id":"other","status":{"value":other,"args":["llama-server","--ctx-size","8192"]}},
                            {"id":"selected","status":{"value":"unloaded","args":selected}},
                        ]}))
                    }
                },
            ),
        );
        let mutations = std::cell::Cell::new(0);
        let (endpoint, stop, server) = mock_router(app).await;
        let result = prepare_selected_context(&endpoint, &mutations).await;
        stop.send(()).unwrap();
        server.await.unwrap();
        assert_eq!(result, Ok(()), "other model {other}");
        assert_eq!(mutations.get(), 1);
        assert_eq!(reloads.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn router_context_change_is_blocked_only_by_the_same_published_model() {
    let request = request();
    let serving = pumas_library::serving::ServingService::with_provider_registry(
        pumas_library::ProviderRegistry::builtin(),
    );
    let loaded = |model_id: &str| ServedModelStatus {
        model_id: model_id.into(),
        model_alias: Some(model_id.into()),
        provider: RuntimeProviderId::LlamaCpp,
        profile_id: request.config.profile_id.clone(),
        load_state: ServedModelLoadState::Loaded,
        device_mode: RuntimeDeviceMode::Cpu,
        device_id: None,
        gpu_layers: None,
        tensor_split: None,
        context_size: Some(8192),
        keep_loaded: true,
        endpoint_url: None,
        memory_bytes: None,
        loaded_at: None,
        last_error: None,
        tool_calls: None,
        reasoning: None,
    };

    let snapshot = serving
        .record_loaded_model(loaded("models/other.gguf"))
        .await;
    assert_eq!(
        ensure_router_context_change_allowed(
            &snapshot,
            &request.config.profile_id,
            &request.model_id
        ),
        Ok(())
    );

    let snapshot = serving.record_loaded_model(loaded(&request.model_id)).await;
    let error = ensure_router_context_change_allowed(
        &snapshot,
        &request.config.profile_id,
        &request.model_id,
    )
    .unwrap_err();
    assert!(
        error.contains("already serves this model with context 8192")
            && error.contains("unload it before changing its context size"),
        "{error}"
    );

    // Published ids keep the request's padding; the router and validation trim it.
    let padded = format!(" {} ", request.model_id);
    assert!(
        ensure_router_context_change_allowed(&snapshot, &request.config.profile_id, &padded)
            .is_err()
    );
}

#[test]
fn router_model_admission_preserves_explicit_uncertain_recovery() {
    assert_eq!(
        router_operation_admission_message(&pumas_library::PumasError::Other(
            "Router model state is uncertain; explicitly stop and restart the profile".into(),
        )),
        "llama.cpp router model state is uncertain; explicitly stop and restart the profile"
    );
    assert_eq!(
        router_operation_admission_message(&pumas_library::PumasError::Other(
            "Router model operation is busy".into(),
        )),
        "this llama.cpp router is loading or unloading a model; wait until it is done, or stop that load"
    );
    assert_eq!(
        router_operation_admission_message(&pumas_library::PumasError::Other(
            "private path or arbitrary provider detail".into(),
        )),
        "llama.cpp router model operation ownership is unavailable"
    );
}

#[tokio::test]
async fn router_context_preparation_skips_matching_context_and_rejects_unconfirmed_reload() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    for context in ["18000", "4096"] {
        let reloads = Arc::new(AtomicUsize::new(0));
        let observed_reloads = reloads.clone();
        let app = axum::Router::new().route(
            "/v1/models",
            axum::routing::get(
                move |query: axum::extract::Query<std::collections::HashMap<String, String>>| {
                    let reloads = observed_reloads.clone();
                    async move {
                        if query.get("reload").map(String::as_str) == Some("1") {
                            reloads.fetch_add(1, Ordering::SeqCst);
                        }
                        axum::Json(serde_json::json!({"data":[{"id":"selected", "status":{
                            "value":"unloaded", "args":["--ctx-size",context]
                        }}]}))
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let server = axum::serve(listener, app).with_graceful_shutdown(async {
            let _ = stopped.await;
        });
        let rewrites = std::cell::Cell::new(0);
        let check = async {
            let client = crate::provider_clients::LlamaCppRouterClient::new(reqwest::Client::new());
            let result = prepare_router_context(
                &client,
                &endpoint,
                18000,
                RouterReadiness {
                    model_id: "selected",
                    deadline: tokio::time::Instant::now() + Duration::from_secs(2),
                },
                || Ok(true),
                || Ok(true),
                || async {
                    rewrites.set(rewrites.get() + 1);
                    Ok(())
                },
            )
            .await;
            stop.send(()).unwrap();
            result
        };
        let (served, result) = tokio::join!(server, check);
        served.unwrap();
        if context == "18000" {
            assert!(result.is_ok());
            assert_eq!(rewrites.get(), 0);
            assert_eq!(reloads.load(Ordering::SeqCst), 0);
        } else {
            assert!(result.unwrap_err().contains("reloaded model context"));
            assert_eq!(rewrites.get(), 1);
            assert_eq!(reloads.load(Ordering::SeqCst), 1);
        }
    }
}

/// Whether the router is released after a load failed with this catalog.
async fn settled_after_failure(row: &'static str, ownership: impl Fn() -> bool) -> bool {
    let app = axum::Router::new().route(
        "/v1/models",
        axum::routing::get(move || async move {
            format!(r#"{{"data":[{{"id":"models/example.gguf","status":{row}}}]}}"#)
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let settled = failed_load_settled(
        &crate::provider_clients::LlamaCppRouterClient::new(reqwest::Client::new()),
        &endpoint,
        "models/example.gguf",
        || Ok(ownership()),
        || Ok(true),
    )
    .await;
    server.abort();
    settled
}

#[tokio::test]
async fn a_failed_load_releases_the_router_only_when_the_model_is_known_to_be_unloaded() {
    let failed = r#"{"value":"unloaded","failed":true,"exit_code":1}"#;
    assert!(settled_after_failure(failed, || true).await);
    // The router refused the load without starting anything.
    assert!(settled_after_failure(r#"{"value":"unloaded"}"#, || true).await);

    assert!(!settled_after_failure(r#"{"value":"loading"}"#, || true).await);
    assert!(!settled_after_failure(failed, || false).await);
    // The process changed while the catalog was read.
    let asked = std::cell::Cell::new(0);
    let changes = || {
        asked.set(asked.get() + 1);
        asked.get() == 1
    };
    assert!(!settled_after_failure(failed, changes).await);
}

/// A router someone else runs is served through with no llama.cpp installed
/// here, under the name the model's route keeps for clients.
#[tokio::test]
async fn an_external_router_needs_no_installed_llama_cpp_and_keeps_the_routes_name() {
    use pumas_library::models::{ModelRuntimeRoute, RuntimeEndpointUrl};
    const MODEL: &str = "llm/test/tiny";
    let temp = tempfile::TempDir::new().unwrap();
    let state = crate::handlers::test_support::build_test_app_state(temp.path()).await;
    let directory = state.api.model_library().library_root().join(MODEL);
    std::fs::create_dir_all(&directory).unwrap();
    // A GGUF v3 header with no tensors and no keys.
    let mut gguf = b"GGUF".to_vec();
    gguf.extend(3u32.to_le_bytes());
    gguf.extend([0u8; 16]);
    std::fs::write(directory.join("tiny.gguf"), gguf).unwrap();
    std::fs::write(
        directory.join("metadata.json"),
        serde_json::json!({"model_id": MODEL, "model_type": "llm"}).to_string(),
    )
    .unwrap();
    state.api.model_library().rebuild_index().await.unwrap();
    let app = axum::Router::new()
        .route(
            "/v1/models",
            axum::routing::get(|| async {
                axum::Json(serde_json::json!({
                    "data": [{"id": MODEL, "status": {"value": "loaded"}}]
                }))
            }),
        )
        .route(
            "/models/load",
            axum::routing::post(|| async { axum::Json(serde_json::json!({"success": true})) }),
        );
    let (endpoint, stop, server) = mock_router(app).await;
    let profile_id = RuntimeProfileId::parse("someone-elses").unwrap();
    let mut profile = RuntimeProfileConfig::managed(
        profile_id.clone(),
        RuntimeProviderId::LlamaCpp,
        RuntimeProviderMode::LlamaCppRouter,
        "Someone else's",
    );
    profile.management_mode = RuntimeManagementMode::External;
    profile.endpoint_url = Some(RuntimeEndpointUrl::parse(&endpoint).unwrap());
    state.api.upsert_runtime_profile(profile).await.unwrap();
    state
        .api
        .set_model_runtime_route(ModelRuntimeRoute {
            provider: RuntimeProviderId::LlamaCpp,
            model_id: MODEL.into(),
            profile_id: Some(profile_id),
            auto_load: true,
            model_alias: Some("tiny-from-before".into()),
        })
        .await
        .unwrap();

    let reply = super::super::serving::serve_model(
        &state,
        &serde_json::json!({"request": {"model_id": MODEL, "config": {
            "provider": "llama_cpp", "profile_id": "someone-elses",
            "device_mode": "auto", "keep_loaded": true,
        }}}),
    )
    .await
    .unwrap();

    assert_eq!(reply["loaded"], true, "{reply}");
    assert_eq!(reply["status"]["model_alias"], "tiny-from-before");
    let _ = stop.send(());
    server.await.unwrap();
}

/// What an unload makes of a router that says once that the model is loaded, and
/// then nothing more. `ended`: as `until_unloaded` takes it.
async fn after_one_answer(seconds: u64, ended: Option<bool>) -> AfterUnload {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let asked = std::sync::Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    let app = axum::Router::new().route(
        "/v1/models",
        axum::routing::get(move || {
            let first = count.fetch_add(1, Ordering::SeqCst) == 0;
            async move {
                if !first {
                    std::future::pending::<()>().await;
                }
                axum::Json(serde_json::json!({"data": [
                    {"id": "model", "status": {"value": "loaded"}}
                ]}))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let client = crate::provider_clients::LlamaCppRouterClient::new(reqwest::Client::new());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds);
    let after = until_unloaded(&client, &endpoint, "model", deadline, || ended).await;
    server.abort();
    assert!(asked.load(Ordering::SeqCst) > 1);
    after
}

/// Time that runs out while the router is being asked is not an answer of the
/// router: what it said before still counts, until it was silent for too long.
#[tokio::test]
async fn an_unload_keeps_the_routers_last_answer_when_time_runs_out() {
    // A question may take 3 seconds. One router is Pumas's own, one is not.
    let (own, other, own_silent, other_silent) = tokio::join!(
        after_one_answer(2, Some(false)),
        after_one_answer(2, None),
        after_one_answer(5, Some(false)),
        after_one_answer(5, None),
    );
    assert_eq!([own, other], [AfterUnload::Stays; 2]);
    assert_eq!([own_silent, other_silent], [AfterUnload::Unknown; 2]);
}
