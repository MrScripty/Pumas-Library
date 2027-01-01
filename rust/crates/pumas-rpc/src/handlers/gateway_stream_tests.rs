use super::*;
use crate::http_transport::{self, HttpShutdownPolicy};
use crate::request_scheduler::OwnerUnloads;
use axum::{routing::post, Router};
use futures::StreamExt;
use tokio::sync::{oneshot, Semaphore};

async fn start_public_gateway(
    state: Arc<AppState>,
) -> (String, tokio::task::JoinHandle<anyhow::Result<()>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let shutdown = state.shutdown_request.clone();
    let app = Router::new()
        .route("/v1/chat/completions", post(handle_openai_proxy))
        .route("/v1/completions", post(handle_openai_proxy))
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::request_record::record_request,
        ))
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::access::authenticate,
        ))
        .with_state(state);
    let owner = tokio::spawn(http_transport::serve(
        listener,
        app,
        shutdown,
        HttpShutdownPolicy::default(),
    ));
    (endpoint, owner)
}

async fn write_chunk(socket: &mut TcpStream, bytes: &[u8]) {
    socket
        .write_all(format!("{:x}\r\n", bytes.len()).as_bytes())
        .await
        .unwrap();
    socket.write_all(bytes).await.unwrap();
    socket.write_all(b"\r\n").await.unwrap();
    socket.flush().await.unwrap();
}

async fn provider_eof(socket: &mut TcpStream) {
    let mut byte = [0];
    loop {
        match socket.read(&mut byte).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
    }
}

#[tokio::test]
async fn public_http_stream_delivers_progress_before_provider_eof() {
    for path in ["/v1/chat/completions", "/v1/completions"] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let (release, released) = oneshot::channel();
        let backend = tokio::spawn(async move {
            let (mut socket, _) = pumas_library::test_http::accept(&listener).await.unwrap();
            let request = read_test_backend_request(&mut socket).await;
            assert!(request.contains("\"stream\":true"));
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nTransfer-Encoding: chunked\r\n\r\n").await.unwrap();
            write_chunk(&mut socket, b"data: first\n\n").await;
            released.await.unwrap();
            write_chunk(&mut socket, b"data: [DONE]\n\n").await;
            socket.write_all(b"0\r\n\r\n").await.unwrap();
        });
        let (_root, state) = gateway_test_state().await;
        record_llama_served_model(&state, &endpoint).await;
        let (public, owner) = start_public_gateway(state.clone()).await;
        let response = tokio::time::timeout(
            Duration::from_secs(5),
            reqwest::Client::new()
                .post(format!("{public}{path}"))
                .json(&json!({"model":"llama","prompt":"hi","stream":true}))
                .send(),
        )
        .await
        .expect("headers waited for provider EOF")
        .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let mut body = response.bytes_stream();
        let first = tokio::time::timeout(Duration::from_secs(5), body.next())
            .await
            .expect("first downstream chunk waited for provider EOF")
            .unwrap()
            .unwrap();
        assert_eq!(first, "data: first\n\n");
        release.send(()).unwrap();
        let mut rest = Vec::new();
        while let Some(chunk) = body.next().await {
            rest.extend_from_slice(&chunk.unwrap());
        }
        assert_eq!(rest, b"data: [DONE]\n\n");
        backend.await.unwrap();
        state.shutdown_request.request();
        tokio::time::timeout(Duration::from_secs(5), owner)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}

/// The owner stops the model of a stream: its client is told so.
#[tokio::test]
async fn a_stream_that_ends_with_its_model_says_why() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let backend = tokio::spawn(async move {
        let (mut socket, _) = pumas_library::test_http::accept(&listener).await.unwrap();
        read_test_backend_request(&mut socket).await;
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n").await.unwrap();
        write_chunk(&mut socket, b"data: first\n\n").await;
        provider_eof(&mut socket).await;
    });
    let (_root, state) = gateway_test_state().await;
    record_llama_served_model(&state, &endpoint).await;
    let model = state.api.get_serving_status().await.unwrap();
    let model = &model.snapshot.served_models[0];
    let key = pumas_scheduler::ServingKey::new(&model.model_id, model.profile_id.as_str());
    let (public, owner) = start_public_gateway(state.clone()).await;
    let response = reqwest::Client::new()
        .post(format!("{public}/v1/chat/completions"))
        .json(&json!({"model":"llama","messages":[],"stream":true}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.bytes_stream();
    assert_eq!(body.next().await.unwrap().unwrap(), "data: first\n\n");
    let OwnerUnloads::Begun(unload) = state.request_scheduler.unload_by_owner(key, true) else {
        panic!("nobody else unloads it");
    };
    assert_eq!(unload.running(), 1);
    unload.stop_requests();
    // Over a connection, where an event is lost when the end comes too soon.
    let last = body.next().await.unwrap().unwrap();
    let last: serde_json::Value = serde_json::from_slice(&last[b"data: ".len()..]).unwrap();
    assert_eq!(last["error"]["code"], "cancelled");
    let reason = last["error"]["message"].as_str().unwrap();
    assert!(reason.contains("stopped the model"), "{reason}");
    // It is not taken for a whole answer.
    assert!(body.next().await.unwrap().is_err());
    state.shutdown_request.request();
    tokio::time::timeout(Duration::from_secs(5), owner)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), backend)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn public_http_loss_before_headers_cancels_supervised_generation() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let (admitted, admission) = oneshot::channel();
    let backend = tokio::spawn(async move {
        let (mut socket, _) = pumas_library::test_http::accept(&listener).await.unwrap();
        read_test_backend_request(&mut socket).await;
        admitted.send(()).unwrap();
        provider_eof(&mut socket).await;
        assert!(
            pumas_library::test_http::nobody_connected(&listener).await,
            "generation was replayed"
        );
    });
    let (_root, state) = gateway_test_state().await;
    record_llama_served_model(&state, &endpoint).await;
    let (public, owner) = start_public_gateway(state.clone()).await;
    let mut caller = TcpStream::connect(public.trim_start_matches("http://"))
        .await
        .unwrap();
    let body = r#"{"model":"llama","prompt":"hi","stream":true}"#;
    caller.write_all(format!("POST /v1/completions HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), admission)
        .await
        .unwrap()
        .unwrap();
    drop(caller);
    tokio::time::timeout(Duration::from_secs(5), backend)
        .await
        .expect("supervised handler retained upstream after actual socket loss")
        .unwrap();
    state.shutdown_request.request();
    tokio::time::timeout(Duration::from_secs(5), owner)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn public_http_stream_loss_and_shutdown_close_provider_without_replay() {
    for shutdown in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let backend = tokio::spawn(async move {
            let (mut socket, _) = pumas_library::test_http::accept(&listener).await.unwrap();
            read_test_backend_request(&mut socket).await;
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n").await.unwrap();
            write_chunk(&mut socket, b"data: first\n\n").await;
            provider_eof(&mut socket).await;
            assert!(
                pumas_library::test_http::nobody_connected(&listener).await,
                "generation was replayed"
            );
        });
        let (_root, state) = gateway_test_state().await;
        record_llama_served_model(&state, &endpoint).await;
        let (public, owner) = start_public_gateway(state.clone()).await;
        let response = reqwest::Client::new()
            .post(format!("{public}/v1/completions"))
            .json(&json!({"model":"llama","prompt":"hi","stream":true}))
            .send()
            .await
            .unwrap();
        let mut stream = response.bytes_stream();
        assert_eq!(stream.next().await.unwrap().unwrap(), "data: first\n\n");
        if shutdown {
            state.shutdown_request.request();
            assert!(tokio::time::timeout(Duration::from_secs(5), stream.next())
                .await
                .unwrap()
                .unwrap()
                .is_err());
        }
        drop(stream);
        tokio::time::timeout(Duration::from_secs(5), backend)
            .await
            .unwrap()
            .unwrap();
        state.shutdown_request.request();
        // A body failure during explicit shutdown is deliberately reported.
        let result = tokio::time::timeout(Duration::from_secs(5), owner)
            .await
            .unwrap()
            .unwrap();
        if !shutdown {
            result.unwrap();
        }
    }
}

async fn controlled_stream_body(
    fault: bool,
    max_bytes: usize,
    session_stop: Option<tokio::sync::watch::Receiver<bool>>,
    caller: Caller,
) -> (
    axum::body::Body,
    Arc<Semaphore>,
    tokio::task::JoinHandle<()>,
    oneshot::Sender<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let (release, released) = oneshot::channel();
    let backend = tokio::spawn(async move {
        let (mut socket, _) = pumas_library::test_http::accept(&listener).await.unwrap();
        read_test_backend_request(&mut socket).await;
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n").await.unwrap();
        write_chunk(&mut socket, b"data: first\n\n").await;
        if released.await.is_err() {
            provider_eof(&mut socket).await;
            return;
        }
        if fault {
            socket.write_all(b"10\r\nshort").await.unwrap();
        } else {
            write_chunk(&mut socket, b"data: second\n\n").await;
            socket.write_all(b"0\r\n\r\n").await.unwrap();
        }
    });
    let response = reqwest::Client::new().post(endpoint).send().await.unwrap();
    let permits = Arc::new(Semaphore::new(1));
    let lifetime = gateway_stream::GenerationTransport {
        disconnect: None,
        shutdown: crate::server::ShutdownRequest::default(),
        session_stop,
        engine: None,
        _permit: permits.clone().try_acquire_owned().unwrap().into(),
    };
    let body = gateway_stream::progressive_response(response, lifetime, max_bytes, None, caller)
        .into_body();
    (body, permits, backend, release)
}

#[test]
fn an_event_split_between_chunks_is_known_to_be_whole() {
    let whole = |chunks: &[&str]| {
        let mut sent = gateway_stream::SentEnd::default();
        chunks.iter().for_each(|chunk| sent.push(chunk.as_bytes()));
        sent.is_whole()
    };
    assert!(whole(&[]));
    assert!(whole(&["data: 1\n", "\n", ""]));
    assert!(whole(&["data: 1\r\n", "\r", "\n"]));
    assert!(!whole(&["data: 1\n\n", "data"]));
    assert!(!whole(&["data: 1\r\n"]));
}

#[tokio::test]
async fn progressive_body_retains_admission_and_reports_truncation_or_overflow() {
    for fault in [false, true] {
        let (body, permits, backend, release) =
            controlled_stream_body(fault, 16, None, Caller::owner()).await;
        let mut stream = body.into_data_stream();
        assert_eq!(permits.available_permits(), 0);
        assert_eq!(stream.next().await.unwrap().unwrap(), "data: first\n\n");
        assert_eq!(
            permits.available_permits(),
            0,
            "headers/progress released stream admission"
        );
        release.send(()).unwrap();
        assert!(
            stream.next().await.unwrap().is_err(),
            "incomplete body became successful EOF"
        );
        drop(stream);
        assert_eq!(permits.available_permits(), 1);
        backend.await.unwrap();
    }
}

#[tokio::test]
async fn progressive_body_has_no_idle_deadline_and_drop_releases_admission() {
    let (body, permits, backend, release) =
        controlled_stream_body(false, 1024, None, Caller::owner()).await;
    let mut stream = body.into_data_stream();
    assert_eq!(stream.next().await.unwrap().unwrap(), "data: first\n\n");
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(300)).await;
    assert_eq!(permits.available_permits(), 0);
    tokio::select! {
        biased;
        next = stream.next() => panic!("silent generation ended: {next:?}"),
        () = tokio::task::yield_now() => {}
    }
    tokio::time::resume();
    drop(stream);
    assert_eq!(permits.available_permits(), 1);
    drop(release);
    // Dropping the body requests cancellation; the fixture's write may fail.
    let _ = backend.await;
}

#[tokio::test]
async fn generation_redirect_is_not_replayed_at_another_provider() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let redirected = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let redirect_url = format!("http://{}", redirected.local_addr().unwrap());
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let backend = tokio::spawn(async move {
        let (mut socket, _) = pumas_library::test_http::accept(&listener).await.unwrap();
        read_test_backend_request(&mut socket).await;
        socket.write_all(format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: {redirect_url}\r\nContent-Length: 0\r\n\r\n").as_bytes()).await.unwrap();
    });
    let (_root, state) = gateway_test_state().await;
    record_llama_served_model(&state, &endpoint).await;
    let (status, _) = openai_proxy_json(
        state,
        "/v1/completions",
        json!({"model":"llama","prompt":"hi"}),
    )
    .await;
    assert_eq!(status, StatusCode::TEMPORARY_REDIRECT);
    backend.await.unwrap();
    assert!(pumas_library::test_http::nobody_connected(&redirected).await);
}

#[tokio::test]
async fn progressive_clean_eof_releases_admission_without_body_disposal() {
    let (body, permits, backend, release) =
        controlled_stream_body(false, 1024, None, Caller::owner()).await;
    let mut stream = body.into_data_stream();
    assert_eq!(stream.next().await.unwrap().unwrap(), "data: first\n\n");
    release.send(()).unwrap();
    assert_eq!(stream.next().await.unwrap().unwrap(), "data: second\n\n");
    assert!(stream.next().await.is_none());
    assert_eq!(permits.available_permits(), 1);
    backend.await.unwrap();
}

#[tokio::test]
async fn exact_session_notification_terminates_body_on_next_poll() {
    for poll_progress in [false, true] {
        use crate::request_record::RequestRecord;
        use pumas_library::usage::{Outcome, RequestStart, UsageLedger};
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let directory = tempfile::tempdir().unwrap();
        let ledger = UsageLedger::open(directory.path());
        let start = RequestStart::new("/v1/completions", Caller::owner().principal().clone());
        let record = RequestRecord::begin(&ledger, start);
        record.sent();
        let caller = Caller::owner().with_record(record.clone());
        let (body, permits, backend, release) =
            controlled_stream_body(false, 1024, Some(stopped), caller).await;
        let mut stream = body.into_data_stream();
        if poll_progress {
            assert_eq!(stream.next().await.unwrap().unwrap(), "data: first\n\n");
        }
        stop.send_replace(true);
        // An unpolled body is still the transport owner, with bounded admission.
        assert_eq!(permits.available_permits(), 0);
        assert!(stream.next().await.unwrap().is_err());
        assert_eq!(permits.available_permits(), 1);
        // The model was stopped: its record is cancelled, not unknown.
        assert_eq!(record.broken_off(false), Outcome::Cancelled);
        drop(release);
        backend.await.unwrap();
    }
}

#[tokio::test]
async fn saturated_generation_admission_rejects_before_any_provider_wire_effect() {
    let permits = Arc::new(Semaphore::new(64));
    let mut held = (0..64)
        .map(|_| permits.clone().try_acquire_owned().unwrap())
        .collect::<Vec<_>>();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let (_root, state) = gateway_test_state().await;
    record_llama_served_model(&state, &endpoint).await;
    gateway_stream::TEST_ADMISSION.scope(permits.clone(), async {
        let (status, _) = openai_proxy_json(state.clone(), "/v1/completions", json!({"model":"llama","prompt":"hi","stream":true})).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(pumas_library::test_http::nobody_connected(&listener).await);
        held.pop();
        let backend = tokio::spawn(async move {
            let (mut socket, _) = pumas_library::test_http::accept(&listener).await.unwrap();
            read_test_backend_request(&mut socket).await;
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n").await.unwrap();
            provider_eof(&mut socket).await;
            assert!(pumas_library::test_http::nobody_connected(&listener).await);
        });
        let response = handle_openai_proxy(State(state), crate::access::Caller::owner(), OriginalUri("/v1/completions".parse().unwrap()), None,
            Bytes::from(json!({"model":"llama","prompt":"hi","stream":true}).to_string())).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(permits.available_permits(), 0, "unpolled stream escaped the admission bound");
        drop(response);
        assert_eq!(permits.available_permits(), 1);
        tokio::time::timeout(Duration::from_secs(5), backend).await.unwrap().unwrap();
    }).await;
}

#[tokio::test]
async fn generation_missing_managed_session_fails_before_wire_effect() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let (_root, state) = gateway_test_state().await;
    record_llama_served_model(&state, &endpoint).await;
    let mut profile = state
        .api
        .get_runtime_profiles_snapshot()
        .await
        .unwrap()
        .snapshot
        .profiles
        .into_iter()
        .find(|profile| profile.profile_id.as_str() == "llama-cpu")
        .unwrap();
    profile.management_mode = pumas_library::models::RuntimeManagementMode::Managed;
    state.api.upsert_runtime_profile(profile).await.unwrap();
    let (status, _) = openai_proxy_json(
        state,
        "/v1/completions",
        json!({"model":"llama","prompt":"hi"}),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(pumas_library::test_http::nobody_connected(&listener).await);
}

#[test]
fn each_kind_of_generation_leaves_places_to_the_other() {
    use gateway_stream::{Runs, Shares};
    let shares = Arc::new(Shares::default());
    let slow: Vec<_> = (0..48)
        .map(|_| shares.enter(Runs::InCloud, Some(48)).unwrap())
        .collect();
    assert!(shares.enter(Runs::InCloud, Some(48)).is_none());
    assert!(shares.enter(Runs::Here, Some(48)).is_some());
    // Without scheduling only the number of all counts.
    assert!(shares.enter(Runs::InCloud, None).is_some());
    drop(slow);
    assert!(shares.enter(Runs::InCloud, Some(1)).is_some());
}
