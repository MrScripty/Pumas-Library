//! Synthetic child-owned HTTP/SSE fixture: no model execution or live services.
use super::*;
use crate::models::{RouterObservationState, ServedModelLoadState};
use crate::runtime_profiles::router_observer::{RouterLiveness, RouterObserverContext};
use crate::serving::ServingService;
use std::io::{Read, Write};
use std::path::Path;

#[test]
fn http_fixture_entry() {
    let Ok(address) = std::env::var("PUMAS_ROUTER_HTTP_FIXTURE") else {
        return;
    };
    let root = PathBuf::from(std::env::var("PUMAS_ROUTER_HTTP_ROOT").unwrap());
    let listener = std::net::TcpListener::bind(address).unwrap();
    for stream in listener.incoming() {
        let mut stream = stream.unwrap();
        let root = root.clone();
        std::thread::spawn(move || {
            let mut request = [0; 4096];
            let n = stream.read(&mut request).unwrap_or(0);
            let request = String::from_utf8_lossy(&request[..n]);
            if request.starts_with("GET /models/sse ") {
                if stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n").is_err(){return;}
                let mut previous = Vec::new();
                loop {
                    let current = std::fs::read(root.join("snapshot.json")).unwrap_or_default();
                    if current != previous {
                        // `mute_events`: a change the router does not announce.
                        if !root.join("mute_events").exists()
                            && stream
                                .write_all(
                                    b"data: {\"model\":\"model/a\",\"event\":\"status\"}\n\n",
                                )
                                .is_err()
                        {
                            return;
                        }
                        previous = current;
                    }
                    if root.join("disconnect").exists() {
                        return;
                    }
                    if root.join("exit").exists() {
                        std::process::exit(0);
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            } else if request.starts_with("GET /v1/models") {
                if root.join("hold_snapshot").exists() {
                    std::fs::write(root.join("snapshot_started"), b"").unwrap();
                    while !root.join("release_snapshot").exists() {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
                if request.contains("reload=1") {
                    std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(root.join("reloads"))
                        .unwrap()
                        .write_all(b"reload\n")
                        .unwrap();
                    if root.join("ambiguous").exists() {
                        return;
                    }
                    // A reload the router does not apply until released.
                    while root.join("hold_reload").exists() {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    // A busy router: it applies the reload, but only after
                    // the observer's read budget has passed.
                    if root.join("slow_reload").exists() {
                        std::thread::sleep(Duration::from_millis(600));
                    }
                    let mut body: serde_json::Value =
                        serde_json::from_slice(&std::fs::read(root.join("snapshot.json")).unwrap())
                            .unwrap();
                    let preset = std::fs::read_to_string(root.join("models-preset.ini")).unwrap();
                    let mut id = "";
                    for line in preset.lines() {
                        if line.starts_with('[') {
                            id = line.trim_matches(['[', ']']);
                        }
                        if let Some(path) = line.strip_prefix("model = ") {
                            if !body["data"]
                                .as_array()
                                .unwrap()
                                .iter()
                                .any(|row| row["id"] == id)
                            {
                                body["data"].as_array_mut().unwrap().push(serde_json::json!({"id":id,"status":{"value":"unloaded","args":["--model",path]}}));
                            }
                        }
                    }
                    publish(&root, body);
                }
                let body = std::fs::read(root.join("snapshot.json")).unwrap();
                // An answer that is old when it arrives.
                if root.join("hold_answer").exists() {
                    std::fs::write(root.join("answer_held"), b"").unwrap();
                    while root.join("hold_answer").exists() {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
                let head=format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len());
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            }
        });
    }
}

async fn add_model(library: &crate::model_library::ModelLibrary, name: &str) {
    let id = format!("llm/fixture/{name}");
    let dir = library.build_model_path("llm", "fixture", name);
    std::fs::create_dir_all(&dir).unwrap();
    // Header-sized synthetic artifact: catalog resolution never executes it.
    std::fs::write(
        dir.join("model.gguf"),
        b"GGUF\x03\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0",
    )
    .unwrap();
    library
        .save_metadata(
            &dir,
            &crate::models::ModelMetadata {
                model_id: Some(id),
                model_type: Some("llm".into()),
                family: Some("fixture".into()),
                official_name: Some(name.into()),
                cleaned_name: Some(name.into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    library.index_model_dir(&dir).await.unwrap();
}

#[tokio::test]
async fn library_events_append_presets_and_ambiguous_reload_never_retries() {
    let fixture = Fixture::new();
    // Short windows: an unanswered reload that is never applied is uncertain
    // once `lost_after` has passed.
    let (serving, library, id, _receipt) = start_with(&fixture, None, TEST_LIVENESS).await;
    wait_snapshot(&serving, |s| s.endpoint.model_count == 1).await;
    let path = fixture.root.path().join("models-preset.ini");
    let original = std::fs::read(&path).unwrap();
    add_model(&library, "addition").await;
    tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            if std::fs::read(fixture.root.path().join("reloads")).unwrap_or_default() == b"reload\n"
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    wait_snapshot(&serving, |s| {
        s.router_profiles[0].observation_state == RouterObservationState::Current
    })
    .await;
    assert!(std::fs::read(&path).unwrap().starts_with(&original));
    assert!(std::fs::read_to_string(&path)
        .unwrap()
        .contains("[llm/fixture/addition]"));
    let before_removal = std::fs::read(&path).unwrap();
    library
        .delete_model("llm/fixture/addition", false)
        .await
        .unwrap();
    wait_snapshot(&serving, |s| {
        s.router_profiles[0]
            .pending_model_ids
            .contains(&"llm/fixture/addition".into())
    })
    .await;
    assert_eq!(std::fs::read(&path).unwrap(), before_removal);
    assert_eq!(
        std::fs::read(fixture.root.path().join("reloads")).unwrap(),
        b"reload\n"
    );
    std::fs::write(fixture.root.path().join("ambiguous"), b"").unwrap();
    add_model(&library, "uncertain").await;
    let uncertain = wait_snapshot(&serving, |s| {
        s.router_profiles[0].catalog_state == crate::models::RouterCatalogState::Uncertain
    })
    .await;
    let reason = uncertain.router_profiles[0].last_error.clone();
    assert!(
        reason
            .as_deref()
            .is_some_and(|reason| reason.contains("did not apply its catalog reload")),
        "{reason:?}"
    );
    let reloads = std::fs::read(fixture.root.path().join("reloads")).unwrap();
    assert_eq!(reloads, b"reload\nreload\n");
    publish(fixture.root.path(), response("loading"));
    add_model(&library, "later").await;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(
        std::fs::read(fixture.root.path().join("reloads")).unwrap(),
        reloads
    );
    fixture.owner.stop(&id).await.unwrap();
}
#[tokio::test]
async fn a_reload_a_busy_router_answers_late_settles_once_its_model_list_confirms_it() {
    use crate::models::RouterCatalogState;
    let fixture = Fixture::new();
    let (serving, library, id, _receipt) = start_with(&fixture, None, TEST_LIVENESS).await;
    wait_snapshot(&serving, |s| {
        s.endpoint.model_count == 1
            && s.router_profiles[0].observation_state == RouterObservationState::Current
    })
    .await;
    let root = fixture.root.path();
    std::fs::write(root.join("slow_reload"), b"").unwrap();
    add_model(&library, "addition").await;
    tokio::time::timeout(Duration::from_secs(12), async {
        while std::fs::read(root.join("reloads")).unwrap_or_default() != b"reload\n" {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the catalog change should reload the router");
    // The reload goes unanswered within the read budget, and the router
    // applies it later. A reload never confirmed would be uncertain once
    // `lost_after` passed; this one is confirmed by a later model read, so
    // the observation stays current, the catalog is never uncertain and the
    // loaded model stays routable throughout.
    let seen = states_during(&serving, TEST_LIVENESS.lost_after * 2).await;
    assert_eq!(seen, ["Current".to_string()].into(), "{seen:?}");
    let snapshot = serving.status().await.snapshot;
    let sync = &snapshot.router_profiles[0];
    assert_ne!(
        sync.catalog_state,
        RouterCatalogState::Uncertain,
        "{sync:?}"
    );
    assert_eq!(sync.last_error, None);
    assert_eq!(snapshot.endpoint.model_count, 1);
    assert_eq!(std::fs::read(root.join("reloads")).unwrap(), b"reload\n");
    // The confirmed reload released its operation: a later catalog change
    // reloads again, now promptly answered.
    std::fs::remove_file(root.join("slow_reload")).unwrap();
    add_model(&library, "later").await;
    tokio::time::timeout(Duration::from_secs(12), async {
        while std::fs::read(root.join("reloads")).unwrap() != b"reload\nreload\n" {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("a second catalog change should reload again");
    let seen = states_during(&serving, TEST_LIVENESS.probe_after * 5).await;
    assert_eq!(seen, ["Current".to_string()].into(), "{seen:?}");
    let sync = serving.status().await.snapshot.router_profiles[0].clone();
    assert_ne!(
        sync.catalog_state,
        RouterCatalogState::Uncertain,
        "{sync:?}"
    );
    fixture.owner.stop(&id).await.unwrap();
}

async fn wait_for_reloads(root: &Path, expected: &[u8]) {
    tokio::time::timeout(Duration::from_secs(12), async {
        while std::fs::read(root.join("reloads")).unwrap_or_default() != expected {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the router should receive the catalog reload");
}

/// Start a router, add a library model, and hold the reload it causes: the
/// router records it but applies it only once `hold_reload` is removed.
async fn start_with_held_reload(
    fixture: &Fixture,
    liveness: RouterLiveness,
) -> (
    Arc<ServingService>,
    Arc<crate::model_library::ModelLibrary>,
    RuntimeProfileId,
) {
    let (serving, library, id, _receipt) = start_with(fixture, None, liveness).await;
    wait_snapshot(&serving, |s| {
        s.endpoint.model_count == 1
            && s.router_profiles[0].observation_state == RouterObservationState::Current
    })
    .await;
    let root = fixture.root.path();
    std::fs::write(root.join("hold_reload"), b"").unwrap();
    add_model(&library, "addition").await;
    wait_for_reloads(root, b"reload\n").await;
    (serving, library, id)
}

#[tokio::test]
async fn an_unconfirmed_reload_expires_while_reads_go_unanswered_and_the_stream_chatters() {
    use crate::models::RouterCatalogState;
    let fixture = Fixture::new();
    let (serving, _library, id) = start_with_held_reload(&fixture, TEST_LIVENESS).await;
    let root = fixture.root.path().to_path_buf();
    // Every later model read goes unanswered while the event stream keeps
    // announcing changes, so the router is always heard. The reload is not
    // awaited past `lost_after` all the same.
    std::fs::write(root.join("hold_snapshot"), b"").unwrap();
    let chatter = {
        let root = root.clone();
        tokio::spawn(async move {
            for state in ["loading", "loaded"].iter().cycle() {
                publish(&root, response(state));
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
    };
    let snapshot = wait_snapshot(&serving, |s| {
        s.router_profiles[0].catalog_state == RouterCatalogState::Uncertain
    })
    .await;
    chatter.abort();
    let error = snapshot.router_profiles[0].last_error.clone().unwrap();
    assert!(
        error.contains("did not apply its catalog reload"),
        "{error}"
    );
    std::fs::write(root.join("release_snapshot"), b"").unwrap();
    std::fs::remove_file(root.join("hold_reload")).unwrap();
    fixture.owner.stop(&id).await.unwrap();
}

#[tokio::test]
async fn an_unconfirmed_reload_survives_a_reconnect_inside_its_window_and_settles() {
    use crate::models::RouterCatalogState;
    let fixture = Fixture::new();
    // A long window, so the reconnect is surely inside it.
    let liveness = RouterLiveness {
        lost_after: Duration::from_secs(20),
        ..TEST_LIVENESS
    };
    let (serving, library, id) = start_with_held_reload(&fixture, liveness).await;
    let root = fixture.root.path();
    std::fs::write(root.join("disconnect"), b"").unwrap();
    wait_snapshot(&serving, |s| {
        s.router_profiles[0].observation_state != RouterObservationState::Current
    })
    .await;
    std::fs::remove_file(root.join("disconnect")).unwrap();
    wait_snapshot(&serving, |s| {
        s.router_profiles[0].observation_state == RouterObservationState::Current
    })
    .await;
    // The router applies the reload now; a model read confirms it, which
    // releases the operation, so a later catalog change reloads again.
    std::fs::remove_file(root.join("hold_reload")).unwrap();
    add_model(&library, "later").await;
    wait_for_reloads(root, b"reload\nreload\n").await;
    let sync = serving.status().await.snapshot.router_profiles[0].clone();
    assert_ne!(
        sync.catalog_state,
        RouterCatalogState::Uncertain,
        "{sync:?}"
    );
    fixture.owner.stop(&id).await.unwrap();
}

/// What the router says about the model ends an uncertainty about its load, and
/// no other.
#[tokio::test]
async fn a_load_with_an_unknown_outcome_settles_once_the_router_tells_it() {
    use crate::models::RouterCatalogState;
    let fixture = Fixture::new();
    let (serving, _library, id, receipt) = start_with(&fixture, None, TEST_LIVENESS).await;
    wait_snapshot(&serving, |s| s.endpoint.model_count == 1).await;
    let root = fixture.root.path();
    let uncertain = |s: &crate::models::ServingStatusSnapshot| {
        s.router_profiles[0].catalog_state == RouterCatalogState::Uncertain
    };
    let begin = || fixture.owner.begin_router_model_operation(&id, &receipt);
    let start = start_of_model_a(&id);
    for (told, loaded) in [("loaded", 1), ("unloaded", 0)] {
        publish(root, response("unloaded"));
        wait_snapshot(&serving, |s| s.served_models.is_empty()).await;
        let load = serving.begin_load(&start).unwrap();
        publish(root, response("loading"));
        let mut operation = begin().unwrap();
        operation.mark_loading("model/a").unwrap();
        // Whoever started it left.
        drop((operation, load));
        // Still on its way, so nothing is settled.
        wait_snapshot(&serving, uncertain).await;
        assert!(begin().is_err());
        publish(root, response(told));
        let settled = wait_snapshot(&serving, |s| {
            s.router_profiles[0].observation_state == RouterObservationState::Current
        })
        .await;
        assert_eq!(settled.endpoint.model_count, loaded, "{told}");
        // Its row says so too, without a person, and keeps the model's name.
        let row = &settled.served_models[0];
        assert_eq!(row.model_alias.as_deref(), Some("quick"), "{told}");
        let code = row.last_error.as_ref().map(|error| error.code);
        let (state, reason) = match loaded {
            1 => (ServedModelLoadState::Loaded, None),
            _ => (
                ServedModelLoadState::Failed,
                Some(crate::models::ModelServeErrorCode::ProviderLoadFailed),
            ),
        };
        assert_eq!((row.load_state, code), (state, reason), "{told}");
        begin().unwrap().finish().unwrap();
    }
    // Another doubt than about a load is not for the router to end.
    let load = serving.begin_load(&start).unwrap();
    let mut operation = begin().unwrap();
    operation.mark_loading("model/a").unwrap();
    operation.mark_mutating().unwrap();
    publish(root, response("loaded"));
    drop((operation, load));
    wait_snapshot(&serving, uncertain).await;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(begin().is_err());
    // Nor is the model free to be started elsewhere.
    assert!(serving.begin_load(&start).is_err());
    fixture.owner.stop(&id).await.unwrap();
}

fn start_of_model_a(id: &RuntimeProfileId) -> crate::models::ServeModelRequest {
    crate::models::ServeModelRequest {
        model_id: "model/a".into(),
        config: serde_json::from_value(serde_json::json!({
            "provider": "llama_cpp", "profile_id": id, "device_mode": "cpu",
            "keep_loaded": true, "model_alias": "quick",
        }))
        .unwrap(),
    }
}

/// An answer the router gave before the load says nothing about it, however
/// late it arrives.
#[tokio::test]
async fn an_answer_from_before_a_load_does_not_settle_it() {
    use crate::models::{ModelServeErrorCode, RouterCatalogState};
    let fixture = Fixture::new();
    // The held answer is still awaited when it comes.
    let liveness = RouterLiveness {
        lost_after: Duration::from_secs(60),
        read_budget: Duration::from_secs(30),
        ..TEST_LIVENESS
    };
    let (serving, _library, id, receipt) = start_with(&fixture, None, liveness).await;
    wait_snapshot(&serving, |s| s.endpoint.model_count == 1).await;
    let root = fixture.root.path();
    publish(root, response("unloaded"));
    wait_snapshot(&serving, |s| s.served_models.is_empty()).await;
    std::fs::write(root.join("hold_answer"), b"").unwrap();
    tokio::time::timeout(Duration::from_secs(12), async {
        while !root.join("answer_held").exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the observer should read the model list");

    let load = serving.begin_load(&start_of_model_a(&id)).unwrap();
    publish(root, response("loading"));
    let begin = || fixture.owner.begin_router_model_operation(&id, &receipt);
    let mut operation = begin().unwrap();
    operation.mark_loading("model/a").unwrap();
    drop((operation, load));
    std::fs::remove_file(root.join("hold_answer")).unwrap();

    let doubted = wait_snapshot(&serving, |s| {
        s.router_profiles[0].catalog_state == RouterCatalogState::Uncertain
    })
    .await;
    let error = doubted.served_models[0].last_error.as_ref().unwrap();
    assert_eq!(error.code, ModelServeErrorCode::Unknown);
    assert!(begin().is_err());

    publish(root, response("loaded"));
    wait_snapshot(&serving, |s| s.endpoint.model_count == 1).await;
    begin().unwrap().finish().unwrap();
    fixture.owner.stop(&id).await.unwrap();
}

/// A start gives the router back before it has ended itself. When the router
/// tells the outcome in between, the start must not stay unknown.
#[tokio::test]
async fn a_load_that_ends_after_the_router_told_its_outcome_settles_too() {
    use crate::models::ModelServeErrorCode;
    let fixture = Fixture::new();
    let (serving, _library, id, receipt) = start_with(&fixture, None, TEST_LIVENESS).await;
    wait_snapshot(&serving, |s| s.endpoint.model_count == 1).await;
    let root = fixture.root.path();
    let begin = || fixture.owner.begin_router_model_operation(&id, &receipt);
    for told in ["unloaded", "loaded"] {
        publish(root, response("unloaded"));
        wait_snapshot(&serving, |s| {
            let mut rows = s.served_models.iter();
            rows.all(|row| row.load_state == ServedModelLoadState::Failed)
        })
        .await;
        let load = serving.begin_load(&start_of_model_a(&id)).unwrap();
        let mut operation = begin().unwrap();
        operation.mark_loading("model/a").unwrap();
        publish(root, response(told));
        drop(operation);
        tokio::time::timeout(Duration::from_secs(12), async {
            while begin().is_err() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the router's word should settle its state");
        drop(load);
        wait_snapshot(&serving, |s| {
            let row = &s.served_models[0];
            let code = row.last_error.as_ref().map(|error| error.code);
            match told {
                "loaded" => row.load_state == ServedModelLoadState::Loaded,
                _ => code == Some(ModelServeErrorCode::ProviderLoadFailed),
            }
        })
        .await;
    }
    fixture.owner.stop(&id).await.unwrap();
}

#[tokio::test]
async fn an_unconfirmed_reload_whose_window_passes_during_a_reconnect_is_uncertain() {
    use crate::models::RouterCatalogState;
    let fixture = Fixture::new();
    let (serving, _library, id) = start_with_held_reload(&fixture, TEST_LIVENESS).await;
    let root = fixture.root.path();
    std::fs::write(root.join("disconnect"), b"").unwrap();
    tokio::time::sleep(TEST_LIVENESS.lost_after + Duration::from_millis(500)).await;
    std::fs::remove_file(root.join("disconnect")).unwrap();
    wait_snapshot(&serving, |s| {
        s.router_profiles[0].catalog_state == RouterCatalogState::Uncertain
    })
    .await;
    std::fs::remove_file(root.join("hold_reload")).unwrap();
    // Never retried: the reload went out once.
    assert_eq!(std::fs::read(root.join("reloads")).unwrap(), b"reload\n");
    fixture.owner.stop(&id).await.unwrap();
}

#[tokio::test]
async fn an_unconfirmed_reload_answered_with_a_list_of_neither_catalog_is_uncertain() {
    use crate::models::RouterCatalogState;
    let fixture = Fixture::new();
    let (serving, _library, id) = start_with_held_reload(&fixture, TEST_LIVENESS).await;
    let root = fixture.root.path();
    // The router's model list now names a model neither the previous catalog
    // nor its replacement has: it cannot confirm the reload or keep the old
    // catalog standing.
    let mut stranger = response("loaded");
    stranger["data"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!(
            {"id":"stranger","status":{"value":"unloaded","args":["--model","/stranger"]}}
        ));
    publish(root, stranger);
    let snapshot = wait_snapshot(&serving, |s| {
        s.router_profiles[0].catalog_state == RouterCatalogState::Uncertain
    })
    .await;
    let sync = &snapshot.router_profiles[0];
    let error = sync.last_error.clone().unwrap_or_default();
    assert!(error.contains("unknown model identity"), "{sync:?}");
    // The observation ends with the decode failure rather than waiting out
    // the reload's window.
    assert_ne!(
        sync.observation_state,
        RouterObservationState::Current,
        "{sync:?}"
    );
    // Never retried: the reload went out once.
    assert_eq!(std::fs::read(root.join("reloads")).unwrap(), b"reload\n");
    std::fs::remove_file(root.join("hold_reload")).unwrap();
    fixture.owner.stop(&id).await.unwrap();
}

fn response(state: &str) -> serde_json::Value {
    serde_json::json!({"data":[{"id":"model/a","status":{"value":state,"args":["--model","/a","--ctx-size","18000"]}}]})
}
fn publish(root: &Path, value: serde_json::Value) {
    std::fs::write(
        root.join("snapshot.next"),
        serde_json::to_vec(&value).unwrap(),
    )
    .unwrap();
    std::fs::rename(root.join("snapshot.next"), root.join("snapshot.json")).unwrap();
}
async fn wait_snapshot(
    service: &ServingService,
    predicate: impl Fn(&crate::models::ServingStatusSnapshot) -> bool,
) -> crate::models::ServingStatusSnapshot {
    let until = tokio::time::Instant::now() + Duration::from_secs(12);
    loop {
        let snapshot = service.status().await.snapshot;
        if predicate(&snapshot) {
            return snapshot;
        }
        // What it stayed at tells which wait of a test this was, and why.
        assert!(
            tokio::time::Instant::now() < until,
            "synthetic router observation should settle: {snapshot:#?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
async fn setup(
    fixture: &Fixture,
) -> (
    Arc<ServingService>,
    Arc<crate::model_library::ModelLibrary>,
    BinaryLaunchConfig,
    RuntimeProfileLaunchSpec,
    RuntimeProfileOperationGuard,
) {
    let (mut config, mut spec, guard) = router_listener_launch(fixture, vacant_address());
    config.extra_args = vec![
        "--exact".into(),
        "runtime_profiles::process_owner::tests::observer_tests::http_fixture_entry".into(),
        "--nocapture".into(),
    ];
    config.env_vars.insert(
        "PUMAS_ROUTER_HTTP_FIXTURE".into(),
        format!("127.0.0.1:{}", spec.port.value()),
    );
    config.env_vars.insert(
        "PUMAS_ROUTER_HTTP_ROOT".into(),
        fixture.root.path().to_string_lossy().into_owned(),
    );
    spec.extra_args = vec!["--ctx-size".into(), "18000".into()];
    std::fs::write(
        spec.runtime_dir.join("models-preset.ini"),
        b"version = 1\n[*]\nload-on-startup = false\n[model/a]\nmodel = /a\nctx-size = 18000\n",
    )
    .unwrap();
    publish(fixture.root.path(), response("loaded"));
    let library = Arc::new(
        crate::model_library::ModelLibrary::new(fixture.root.path().join("library"))
            .await
            .unwrap(),
    );
    let download_state = fixture.root.path().join("download-state");
    std::fs::create_dir_all(&download_state).unwrap();
    library
        .install_mutation_authority(
            crate::api::RuntimeTasks::new(),
            crate::model_library::DownloadDestinationRoot::open(library.library_root()).unwrap(),
            Arc::new(crate::model_library::DownloadPersistence::new(
                &download_state,
            )),
        )
        .unwrap();
    let serving = Arc::new(ServingService::with_provider_registry(
        crate::providers::ProviderRegistry::builtin(),
    ));
    (serving, library, config, spec, guard)
}
async fn start(
    fixture: &Fixture,
) -> (
    Arc<ServingService>,
    Arc<crate::model_library::ModelLibrary>,
    RuntimeProfileId,
    OwnedRuntimeProfileObservation,
) {
    start_reusing(fixture, None).await
}
async fn start_reusing(
    fixture: &Fixture,
    shared: Option<Arc<ServingService>>,
) -> (
    Arc<ServingService>,
    Arc<crate::model_library::ModelLibrary>,
    RuntimeProfileId,
    OwnedRuntimeProfileObservation,
) {
    start_with(fixture, shared, Default::default()).await
}
async fn start_with(
    fixture: &Fixture,
    shared: Option<Arc<ServingService>>,
    liveness: RouterLiveness,
) -> (
    Arc<ServingService>,
    Arc<crate::model_library::ModelLibrary>,
    RuntimeProfileId,
    OwnedRuntimeProfileObservation,
) {
    let (serving, library, config, spec, guard) = setup(fixture).await;
    let serving = shared.unwrap_or(serving);
    let id = spec.profile_id.clone();
    let receipt = fixture
        .owner
        .launch_observed(
            config,
            spec,
            None,
            Some(18000),
            guard,
            Some(RouterObserverContext {
                owner: Arc::downgrade(&fixture.owner),
                library: library.clone(),
                serving: serving.clone(),
                liveness,
            }),
        )
        .await
        .unwrap()
        .observation
        .unwrap();
    (serving, library, id, receipt)
}

/// Observe the profile's observation state every few milliseconds for `span`
/// and return every state seen.
async fn states_during(
    serving: &ServingService,
    span: Duration,
) -> std::collections::BTreeSet<String> {
    let mut seen = std::collections::BTreeSet::new();
    let until = tokio::time::Instant::now() + span;
    while tokio::time::Instant::now() < until {
        let snapshot = serving.status().await.snapshot;
        seen.insert(format!(
            "{:?}",
            snapshot.router_profiles[0].observation_state
        ));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    seen
}

#[tokio::test]
async fn owned_sse_observes_external_load_unload_reconnect_and_drains_before_replacement() {
    let fixture = Fixture::new();
    let (serving, _library, id, receipt) = start(&fixture).await;
    let current = wait_snapshot(&serving, |s| {
        s.served_models
            .iter()
            .any(|m| m.load_state == ServedModelLoadState::Loaded)
    })
    .await;
    assert_eq!(current.endpoint.model_count, 1);
    assert_eq!(current.served_models[0].context_size, Some(18000));
    assert_eq!(current.router_profiles[0].generation, receipt.generation);
    for (provider_state, state) in [
        ("loading", ServedModelLoadState::Loading),
        ("loaded", ServedModelLoadState::Loaded),
    ] {
        publish(fixture.root.path(), response(provider_state));
        wait_snapshot(&serving, |s| {
            s.served_models
                .first()
                .is_some_and(|m| m.load_state == state)
        })
        .await;
    }
    let mut malformed = response("loaded");
    malformed["data"][0]["status"]["failed"] = serde_json::json!("invalid");
    publish(fixture.root.path(), malformed);
    let unavailable = wait_snapshot(&serving, |s| {
        s.router_profiles
            .first()
            .is_some_and(|p| p.observation_state == RouterObservationState::Unavailable)
    })
    .await;
    assert_eq!(unavailable.served_models.len(), 1);
    assert_eq!(unavailable.endpoint.model_count, 0);
    publish(fixture.root.path(), response("loaded"));
    wait_snapshot(&serving, |s| {
        s.router_profiles[0].observation_state == RouterObservationState::Current
    })
    .await;
    std::fs::write(fixture.root.path().join("disconnect"), b"").unwrap();
    wait_snapshot(&serving, |s| {
        s.router_profiles[0].observation_state == RouterObservationState::Unavailable
    })
    .await;
    std::fs::remove_file(fixture.root.path().join("disconnect")).unwrap();
    publish(fixture.root.path(), response("unloaded"));
    wait_snapshot(&serving, |s| {
        s.router_profiles[0].observation_state == RouterObservationState::Current
            && s.served_models.is_empty()
    })
    .await;
    fixture.owner.stop(&id).await.unwrap();
    assert!(serving.status().await.snapshot.router_profiles.is_empty());
    fixture.owner.ensure_inactive(&id).unwrap();
    let registry = fixture.owner.registry.lock().unwrap();
    assert!(registry.sessions[&id]
        .state
        .lock()
        .unwrap()
        .observer
        .is_none());
}

/// Short liveness windows for the synthetic router. As in production, a read
/// times out well inside the lease, so several unanswered reads can happen
/// before the router is declared lost.
const TEST_LIVENESS: RouterLiveness = RouterLiveness {
    probe_after: Duration::from_millis(100),
    lost_after: Duration::from_millis(3000),
    read_budget: Duration::from_millis(200),
};

#[tokio::test]
async fn silent_sse_of_an_answering_router_keeps_the_observation_current() {
    // llama-server's /models/sse is silent while no model changes state. A
    // router that still answers its model list stays routable however long
    // the stream is quiet: many probe intervals and leases pass here.
    let fixture = Fixture::new();
    let (serving, _library, id, _receipt) = start_with(&fixture, None, TEST_LIVENESS).await;
    wait_snapshot(&serving, |s| {
        s.endpoint.model_count == 1
            && s.router_profiles[0].observation_state == RouterObservationState::Current
    })
    .await;
    let seen = states_during(&serving, TEST_LIVENESS.lost_after * 3).await;
    assert_eq!(seen, ["Current".to_string()].into());
    assert_eq!(serving.status().await.snapshot.endpoint.model_count, 1);
    fixture.owner.stop(&id).await.unwrap();
}

#[tokio::test]
async fn a_change_the_router_does_not_announce_is_observed_after_the_quiet_interval() {
    let fixture = Fixture::new();
    let (serving, _library, id, _receipt) = start_with(&fixture, None, TEST_LIVENESS).await;
    wait_snapshot(&serving, |s| {
        s.served_models
            .first()
            .is_some_and(|m| m.load_state == ServedModelLoadState::Loaded)
            && s.router_profiles[0].observation_state == RouterObservationState::Current
    })
    .await;
    // Let the samples that start-up events ask for settle first.
    tokio::time::sleep(TEST_LIVENESS.probe_after * 5).await;
    let root = fixture.root.path();
    std::fs::write(root.join("mute_events"), b"").unwrap();
    publish(root, response("unloaded"));
    // No SSE event announces it; the sample taken after `probe_after` of
    // silence does.
    let corrected = wait_snapshot(&serving, |s| s.served_models.is_empty()).await;
    assert_eq!(
        corrected.router_profiles[0].observation_state,
        RouterObservationState::Current
    );
    fixture.owner.stop(&id).await.unwrap();
}

#[tokio::test]
async fn unanswered_reads_inside_the_lease_keep_the_router_current() {
    let fixture = Fixture::new();
    let (serving, _library, id, _receipt) = start_with(&fixture, None, TEST_LIVENESS).await;
    wait_snapshot(&serving, |s| {
        s.endpoint.model_count == 1
            && s.router_profiles[0].observation_state == RouterObservationState::Current
    })
    .await;
    // The next probe's model read stalls, as a busy router's might.
    let root = fixture.root.path();
    std::fs::write(root.join("hold_snapshot"), b"").unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !root.join("snapshot_started").exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the observer should probe the quiet router");
    // Several reads time out (each after `read_budget`) while the router is
    // busy, but it was heard within the lease: it stays current throughout.
    let seen = states_during(&serving, TEST_LIVENESS.lost_after / 2).await;
    assert_eq!(seen, ["Current".to_string()].into());
    // It answers again: still current, no flap.
    std::fs::remove_file(root.join("hold_snapshot")).unwrap();
    std::fs::write(root.join("release_snapshot"), b"").unwrap();
    let seen = states_during(&serving, TEST_LIVENESS.lost_after * 2).await;
    assert_eq!(seen, ["Current".to_string()].into());
    fixture.owner.stop(&id).await.unwrap();
}

#[tokio::test]
async fn a_change_announced_while_the_router_is_busy_is_sampled_once_it_answers() {
    let fixture = Fixture::new();
    let (serving, _library, id, _receipt) = start_with(&fixture, None, TEST_LIVENESS).await;
    wait_snapshot(&serving, |s| {
        s.served_models
            .first()
            .is_some_and(|m| m.load_state == ServedModelLoadState::Loaded)
            && s.router_profiles[0].observation_state == RouterObservationState::Current
    })
    .await;
    let root = fixture.root.path();
    std::fs::write(root.join("hold_snapshot"), b"").unwrap();
    // Wait until a model read is held before the change: the observer reads
    // one at a time, so no read that began before the hold can still return
    // the changed list.
    tokio::time::timeout(Duration::from_secs(5), async {
        while !root.join("snapshot_started").exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the observer should probe the quiet router");
    // The SSE event arrives while the router is busy; the sample it asks for
    // is held too.
    publish(root, response("loading"));
    // The sample times out (more than one `read_budget`) and is owed.
    let seen = states_during(&serving, TEST_LIVENESS.lost_after / 2).await;
    assert_eq!(seen, ["Current".to_string()].into());
    assert_eq!(
        serving.status().await.snapshot.served_models[0].load_state,
        ServedModelLoadState::Loaded
    );
    std::fs::remove_file(root.join("hold_snapshot")).unwrap();
    std::fs::write(root.join("release_snapshot"), b"").unwrap();
    // The owed sample is taken once the router answers again.
    let sampled = wait_snapshot(&serving, |s| {
        s.served_models
            .first()
            .is_some_and(|m| m.load_state == ServedModelLoadState::Loading)
    })
    .await;
    assert_eq!(
        sampled.router_profiles[0].observation_state,
        RouterObservationState::Current
    );
    fixture.owner.stop(&id).await.unwrap();
}

#[tokio::test]
async fn router_unheard_for_the_lease_retains_rows_without_gateway_authority() {
    let fixture = Fixture::new();
    let (serving, _library, id, _receipt) = start_with(&fixture, None, TEST_LIVENESS).await;
    wait_snapshot(&serving, |s| {
        s.endpoint.model_count == 1
            && s.router_profiles[0].observation_state == RouterObservationState::Current
    })
    .await;
    // The live child stops answering its model list altogether.
    let root = fixture.root.path();
    std::fs::write(root.join("hold_snapshot"), b"").unwrap();
    let expired = wait_snapshot(&serving, |s| {
        s.router_profiles[0].observation_state == RouterObservationState::Unavailable
    })
    .await;
    assert_eq!(expired.endpoint.model_count, 0);
    assert_eq!(expired.served_models.len(), 1);
    let reason = expired.router_profiles[0].last_error.clone();
    assert!(
        reason
            .as_deref()
            .is_some_and(|reason| reason.contains("has not answered")),
        "{reason:?}"
    );
    std::fs::remove_file(root.join("hold_snapshot")).unwrap();
    std::fs::write(root.join("release_snapshot"), b"").unwrap();
    wait_snapshot(&serving, |s| {
        s.router_profiles[0].observation_state == RouterObservationState::Current
    })
    .await;
    fixture.owner.stop(&id).await.unwrap();
}

#[tokio::test]
async fn cancelled_launch_waiter_keeps_observer_and_gated_read_cannot_escape_stop() {
    let fixture = Fixture::new();
    let (serving, library, config, spec, guard) = setup(&fixture).await;
    let id = spec.profile_id.clone();
    fixture.owner.registry.lock().unwrap().launch_reply_gate =
        Some(Arc::new(tokio::sync::Notify::new()));
    let owner = fixture.owner.clone();
    let context = RouterObserverContext {
        owner: Arc::downgrade(&owner),
        library,
        serving: serving.clone(),
        liveness: Default::default(),
    };
    let launch = tokio::spawn(async move {
        owner
            .launch_observed(config, spec, None, None, guard, Some(context))
            .await
    });
    let initial = wait_snapshot(&serving, |s| s.endpoint.model_count == 1).await;
    assert!(!launch.is_finished());
    std::fs::write(fixture.root.path().join("hold_snapshot"), b"").unwrap();
    publish(fixture.root.path(), response("unloaded"));
    tokio::time::timeout(Duration::from_secs(3), async {
        while !fixture.root.path().join("snapshot_started").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    launch.abort();
    assert!(launch.await.unwrap_err().is_cancelled());
    let stopping_owner = fixture.owner.clone();
    let stopping_id = id.clone();
    let stop = tokio::spawn(async move { stopping_owner.stop(&stopping_id).await });
    tokio::task::yield_now().await;
    stop.abort();
    let _ = stop.await;
    fixture.owner.stop(&id).await.unwrap();
    assert!(serving.status().await.snapshot.router_profiles.is_empty());
    fixture.owner.registry.lock().unwrap().launch_reply_gate = None;
    std::fs::remove_file(fixture.root.path().join("hold_snapshot")).unwrap();
    let (replacement, _library, new_id, new_receipt) =
        start_reusing(&fixture, Some(serving.clone())).await;
    assert!(new_receipt.generation > initial.router_profiles[0].generation);
    wait_snapshot(&replacement, |s| s.endpoint.model_count == 1).await;
    std::fs::write(fixture.root.path().join("release_snapshot"), b"").unwrap();
    assert_eq!(
        serving.status().await.snapshot.router_profiles[0].generation,
        new_receipt.generation
    );
    assert_eq!(replacement.status().await.snapshot.endpoint.model_count, 1);
    fixture.owner.stop(&new_id).await.unwrap();
}

#[tokio::test]
async fn confirmed_natural_child_exit_retires_observation_authority() {
    let fixture = Fixture::new();
    let (serving, _library, id, _receipt) = start(&fixture).await;
    wait_snapshot(&serving, |s| s.endpoint.model_count == 1).await;
    std::fs::write(fixture.root.path().join("exit"), b"").unwrap();
    wait_snapshot(&serving, |s| {
        s.router_profiles.is_empty() && s.served_models.is_empty()
    })
    .await;
    assert!(fixture.owner.stop(&id).await.unwrap());
    fixture.owner.ensure_inactive(&id).unwrap();
}

#[tokio::test]
async fn already_stopped_observer_subscription_does_not_wait_for_another_change() {
    let fixture = Fixture::new();
    let (serving, library, id, receipt) = start(&fixture).await;
    wait_snapshot(&serving, |s| s.endpoint.model_count == 1).await;
    let spec = fixture.owner.registry.lock().unwrap().sessions[&id]
        .spec
        .clone();
    let (_stop, receiver) = tokio::sync::watch::channel(true);
    let (_terminal, terminal) = tokio::sync::watch::channel(Some(false));
    let task = RouterObserverContext {
        owner: Arc::downgrade(&fixture.owner),
        library,
        serving,
        liveness: Default::default(),
    }
    .spawn(spec, receipt.generation, receiver, terminal);
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    fixture.owner.stop(&id).await.unwrap();
}

#[tokio::test]
async fn router_terminal_update_error_is_returned() {
    let fixture = Fixture::new();
    let (serving, library, id, receipt) = start(&fixture).await;
    let spec = fixture.owner.registry.lock().unwrap().sessions[&id]
        .spec
        .clone();
    fixture.owner.stop(&id).await.unwrap();

    let owner = fixture.owner.clone();
    assert!(std::thread::spawn(move || {
        let _lock = owner.registry.lock().unwrap();
        panic!("poison registry for router terminal update");
    })
    .join()
    .is_err());
    let (_stop, stop) = tokio::sync::watch::channel(true);
    let (_terminal, terminal) = tokio::sync::watch::channel(Some(true));
    let task = RouterObserverContext {
        owner: Arc::downgrade(&fixture.owner),
        library,
        serving,
        liveness: Default::default(),
    }
    .spawn(spec, receipt.generation, stop, terminal);

    let error = tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("Runtime process registry poisoned"));
}

#[tokio::test]
async fn observer_join_failure_survives_later_process_cleanup_and_repeated_stop() {
    let fixture = Fixture::new();
    let (_serving, _library, id, _receipt) = start(&fixture).await;
    let session = fixture.owner.registry.lock().unwrap().sessions[&id].clone();
    let original = session.state.lock().unwrap().observer.take().unwrap();
    original.abort();
    let _ = original.await;
    let panic = tokio::spawn(async { panic!("synthetic observer failure") });
    while !panic.is_finished() {
        tokio::task::yield_now().await;
    }
    session.state.lock().unwrap().observer = Some(panic);
    let first = fixture.owner.stop(&id).await.unwrap_err().to_string();
    assert!(first.contains("Router observer failed"));
    assert_eq!(
        fixture.owner.stop(&id).await.unwrap_err().to_string(),
        first
    );
}

/// The router goes on calling a model loaded while its process ends. What it said
/// then can arrive after the end of the unload.
#[tokio::test]
async fn an_unloaded_model_is_not_brought_back_by_what_its_router_said_before() {
    let fixture = Fixture::new();
    let (serving, _library, id, receipt) = start(&fixture).await;
    let loaded = wait_snapshot(&serving, |s| s.endpoint.model_count == 1).await;
    let alias = loaded.served_models[0].model_alias.clone().unwrap();
    let root = fixture.root.path();
    let state = |s: &crate::models::ServingStatusSnapshot| {
        s.served_models.first().map(|row| row.load_state)
    };
    let unload = serving.begin_unload("model/a", &id);
    // It is looked at again, and still said to be loaded.
    publish(root, response("loading"));
    publish(root, response("loaded"));
    for _ in 0..30 {
        let snapshot = serving.status().await.snapshot;
        assert_ne!(state(&snapshot), Some(ServedModelLoadState::Loaded));
        assert_eq!(snapshot.endpoint.model_count, 0);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // This answer is on its way when the unload ends.
    std::fs::write(root.join("hold_answer"), b"").unwrap();
    let mut old = response("loaded");
    old["data"][0]["status"]["args"][3] = "18001".into();
    publish(root, old);
    tokio::time::timeout(Duration::from_secs(5), async {
        while !root.join("answer_held").exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    publish(root, response("unloaded"));
    let gone = ("model/a", RuntimeProviderId::LlamaCpp, &id, alias.as_str());
    serving
        .record_unloaded_model_for_owned_profile(gone, &fixture.owner, &receipt)
        .await
        .unwrap();
    drop(unload);
    std::fs::remove_file(root.join("hold_answer")).unwrap();
    for _ in 0..50 {
        let snapshot = serving.status().await.snapshot;
        assert_eq!(state(&snapshot), None);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Loaded again on purpose, it is there again.
    publish(root, response("loaded"));
    wait_snapshot(&serving, |s| s.endpoint.model_count == 1).await;
    // One that stays is loaded as before.
    let unload = serving.begin_unload("model/a", &id);
    let shown = serving.status().await.snapshot;
    assert_eq!(state(&shown), Some(ServedModelLoadState::Unloading));
    drop(unload);
    let shown = serving.status().await.snapshot;
    assert_eq!(state(&shown), Some(ServedModelLoadState::Loaded));
    fixture.owner.stop(&id).await.unwrap();
}

/// A model that crashed while it was loaded is shown as failed until it is started
/// again.
#[tokio::test]
async fn a_failure_the_router_reports_does_not_reserve_its_model() {
    let fixture = Fixture::new();
    let (serving, _library, id, _receipt) = start(&fixture).await;
    let mut failed = response("unloaded");
    failed["data"][0]["status"]["failed"] = true.into();
    publish(fixture.root.path(), failed);
    let snapshot = wait_snapshot(&serving, |s| {
        s.served_models
            .first()
            .is_some_and(|row| row.load_state == ServedModelLoadState::Failed)
    })
    .await;
    let reason = snapshot.served_models[0].last_error.as_ref().unwrap();
    assert_eq!(reason.message, "Router child reported failure");
    let request = |model: &str, alias: &str| crate::models::ServeModelRequest {
        model_id: model.into(),
        config: serde_json::from_value(serde_json::json!({
            "provider": "llama_cpp", "profile_id": id, "device_mode": "cpu",
            "keep_loaded": true, "model_alias": alias,
        }))
        .unwrap(),
    };
    // It fails again, by the name it was started with now. That is free for
    // another model too.
    let load = serving.begin_load(&request("model/a", "chat")).unwrap();
    load.finish_failure(reason.clone());
    drop(load);
    let name = |s: &crate::models::ServingStatusSnapshot| {
        let mut rows = s.served_models.iter();
        let row = rows.find(|row| row.model_id == "model/a");
        row.and_then(|row| row.model_alias.clone())
    };
    wait_snapshot(&serving, |s| name(s).as_deref() == Some("chat")).await;
    let other = serving.begin_load(&request("model/b", "chat")).unwrap();
    // The router loads the first one by itself, which cannot have it back.
    publish(fixture.root.path(), response("loaded"));
    let shown = wait_snapshot(&serving, |s| s.endpoint.model_count == 1).await;
    assert_eq!(name(&shown).as_deref(), Some("model/a"));
    let mut failed = response("unloaded");
    failed["data"][0]["status"]["failed"] = true.into();
    publish(fixture.root.path(), failed);
    wait_snapshot(&serving, |s| s.endpoint.model_count == 0).await;
    drop(other);
    let load = serving.begin_load(&request("model/a", "quick")).unwrap();
    let snapshot = serving.status().await.snapshot;
    let rows = snapshot.served_models.iter();
    let rows: Vec<_> = rows.filter(|row| row.model_id == "model/a").collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_ne!(rows[0].load_state, ServedModelLoadState::Failed);
    // One that still runs does.
    assert!(serving.begin_load(&request("model/a", "other")).is_err());
    drop(load);
    fixture.owner.stop(&id).await.unwrap();
}
