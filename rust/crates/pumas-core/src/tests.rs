use super::*;
use crate::model_library::{ModelLibrary, ModelMetadata};
use std::sync::{Mutex, OnceLock};
use tempfile::TempDir;

static REGISTRY_TEST_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

#[tokio::test]
async fn pre_worker_preparation_retains_root_after_caller_and_client_drop() {
    use crate::model_library::{DownloadDestinationRoot, HuggingFaceClient};
    use std::sync::Arc;
    use std::time::Duration;

    let temp = TempDir::new().unwrap();
    let library = Arc::new(
        ModelLibrary::new(temp.path().join("library"))
            .await
            .unwrap(),
    );
    let mut client = HuggingFaceClient::new(temp.path().join("cache")).unwrap();
    client
        .configure_download_destination_root(library.library_root())
        .unwrap();
    let client = Arc::new(client);
    let artifact = "owner--repo__q4";
    let source = library.build_artifact_model_path("unknown", "owner", artifact);
    let target = library.build_artifact_model_path("llm", "owner", artifact);
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(source.join("weights.gguf.part"), b"retained partial").unwrap();
    library
        .save_metadata(
            &source,
            &ModelMetadata {
                model_type: Some("unknown".into()),
                family: Some("owner".into()),
                cleaned_name: Some(artifact.into()),
                selected_artifact_id: Some(artifact.into()),
                match_source: Some("download_partial".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let root = DownloadDestinationRoot::open(library.library_root()).unwrap();
    let download_state = temp.path().join("download-state");
    std::fs::create_dir_all(&download_state).unwrap();
    library
        .install_mutation_authority(
            crate::api::RuntimeTasks::new(),
            root.clone(),
            Arc::new(crate::model_library::DownloadPersistence::new(
                &download_state,
            )),
        )
        .unwrap();
    let (entered, ready) = tokio::sync::oneshot::channel();
    let entered = Mutex::new(Some(entered));
    let (release, held) = std::sync::mpsc::channel();
    let held = Mutex::new(held);
    library.set_metadata_write_notifier(Some(Arc::new(move |_| {
        if let Some(entered) = entered.lock().unwrap().take() {
            let _ = entered.send(());
            held.lock().unwrap().recv().unwrap();
        }
    })));
    let caller = tokio::spawn({
        let client = client.clone();
        let library = library.clone();
        async move {
            let preparing_client = client.clone();
            // Exercise the same real preparation and retained-effect Interface
            // used by core start, without its preceding remote metadata producer.
            client
                .run_download_invocation(move |context| async move {
                    let context = preparing_client.protect_download_mutation(&context).await?;
                    let grant = context.held_root_execution_grant()?;
                    drop(preparing_client);
                    context
                        .run_fallible_blocking_named("prepare HF artifact destination", move || {
                            library.prepare_artifact_download_destination_under_grant(
                                "llm", "owner", artifact, grant,
                            )
                        })
                        .await
                        .map_err(|error| PumasError::Other(error.to_string()))?
                })
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(3), ready)
        .await
        .unwrap()
        .unwrap();
    let effect_started = !source.exists() && target.join("weights.gguf.part").exists();
    caller.abort();
    let _ = caller.await;
    drop(client);
    let contention = root.try_acquire_execution_grant();
    // Release before assertions so a failed oracle cannot strand the real writer.
    release.send(()).unwrap();
    assert!(effect_started);
    assert!(matches!(contention, Err(PumasError::DownloadRootBusy)));
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match root.try_acquire_execution_grant() {
                Ok(grant) => break grant,
                Err(PumasError::DownloadRootBusy) => tokio::task::yield_now().await,
                Err(error) => panic!("root acquisition failed: {error}"),
            }
        }
    })
    .await
    .expect("dropped client must retain then release observed preparation");
    assert_eq!(
        std::fs::read(target.join("weights.gguf.part")).unwrap(),
        b"retained partial"
    );
    assert_eq!(
        library
            .load_metadata(&target)
            .unwrap()
            .unwrap()
            .model_type
            .as_deref(),
        Some("llm")
    );
    assert!(library
        .index()
        .get(&library.build_artifact_model_id("llm", "owner", artifact))
        .unwrap()
        .is_some());
    library.set_metadata_write_notifier(None);
}

// Starts the HuggingFace client, which only `hf-client` builds compile in.
#[cfg(feature = "hf-client")]
#[tokio::test]
async fn builder_requires_download_restore_grant_but_no_client_reads_do_not() {
    use crate::model_library::DownloadDestinationRoot;

    let temp = TempDir::new().unwrap();
    let _registry = RegistryTestGuard::new(temp.path());
    let initial = PumasApi::builder(temp.path())
        .auto_create_dirs(true)
        .with_process_manager(false)
        .build()
        .await
        .unwrap();
    let library_root = initial.model_library().library_root().to_path_buf();
    initial.shutdown_instance().await.unwrap();
    drop(initial);

    let root = DownloadDestinationRoot::open(&library_root).unwrap();
    let grant = root.try_acquire_execution_grant().unwrap();
    let store_path = temp.path().join("launcher-data/downloads.json");
    let store_before = std::fs::read(&store_path).ok();
    let without_client = PumasApi::builder(temp.path())
        .auto_create_dirs(true)
        .with_hf_client(false)
        .with_process_manager(false)
        .build()
        .await
        .unwrap();
    assert!(without_client.list_models().await.unwrap().is_empty());
    without_client.shutdown_instance().await.unwrap();
    assert_eq!(std::fs::read(&store_path).ok(), store_before);
    drop(without_client);

    let busy = PumasApi::builder(temp.path())
        .auto_create_dirs(true)
        .with_process_manager(false)
        .build()
        .await;
    assert!(matches!(busy, Err(PumasError::DownloadRootBusy)));
    assert_eq!(std::fs::read(&store_path).ok(), store_before);

    drop(grant);

    let registry = registry::LibraryRegistry::open().unwrap();
    let retained_claim = registry.get_instance(temp.path()).unwrap().unwrap();
    assert_eq!(retained_claim.status, registry::InstanceStatus::Claiming);
    let retained_claim = serde_json::to_value(retained_claim).unwrap();
    // Releasing the contended download root does not establish cessation of
    // a failed owning-instance construction or release its startup claim.
    let retry = PumasApi::builder(temp.path())
        .auto_create_dirs(true)
        .with_process_manager(false)
        .build()
        .await;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    assert!(
        matches!(
            &retry,
            Err(PumasError::InvalidParams { message })
                if message == &format!(
                    "Pumas library instance is already running for physical store {}. Drop existing owner handles before constructing another owner.",
                    temp.path().canonicalize().unwrap().display()
                )
        ),
        "unexpected retained-owner refusal: {:?}",
        retry.as_ref().err()
    );
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    assert!(matches!(
        retry,
        Err(PumasError::InvalidParams { message })
            if message.starts_with(&format!(
                "Pumas library instance is already running for {} (pid {}). Use PumasLocalClient for explicit local-client access.",
                // The owner reports its canonical root in display form.
                crate::platform::platform_display_path(&temp.path().canonicalize().unwrap()),
                std::process::id()
            ))
    ));
    assert_eq!(
        serde_json::to_value(registry.get_instance(temp.path()).unwrap().unwrap()).unwrap(),
        retained_claim
    );
    assert_eq!(std::fs::read(&store_path).ok(), store_before);
}

// Starts the HuggingFace client, which only `hf-client` builds compile in.
#[cfg(feature = "hf-client")]
#[tokio::test]
async fn ticket_recovery_refuses_busy_before_index_or_download_mutation() {
    use crate::model_library::DownloadDestinationRoot;
    use crate::model_library::{
        issue_download_recovery_ticket, DownloadRecoveryModelId, DownloadRecoveryToken,
    };

    let temp = TempDir::new().unwrap();
    let _registry = RegistryTestGuard::new(temp.path());
    let api = PumasApi::builder(temp.path())
        .auto_create_dirs(true)
        .with_process_manager(false)
        .build()
        .await
        .unwrap();
    let library = api.model_library();
    let root = DownloadDestinationRoot::open(library.library_root()).unwrap();
    // Wait only for the empty startup's retained observations to release.
    // Acquire before creating partial files so background orphan discovery
    // cannot admit the fixture as real download work while it is being seeded.
    let grant = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            match root.try_acquire_execution_grant() {
                Ok(grant) => break grant,
                Err(PumasError::DownloadRootBusy) => tokio::task::yield_now().await,
                Err(error) => panic!("empty startup root acquisition failed: {error}"),
            }
        }
    })
    .await
    .expect("empty startup must release download mutation custody");
    let model_id = "llm/acme/model";
    let destination = library.library_root().join(model_id);
    std::fs::create_dir_all(&destination).unwrap();
    std::fs::write(destination.join("weights.gguf.part"), b"partial").unwrap();
    let metadata = ModelMetadata {
        model_id: Some(model_id.into()),
        family: Some("acme".into()),
        model_type: Some("llm".into()),
        cleaned_name: Some("model".into()),
        official_name: Some("Model".into()),
        repo_id: Some("acme/model".into()),
        selected_artifact_id: Some("acme/model::Q4_K_M".into()),
        selected_artifact_quant: Some("Q4_K_M".into()),
        selected_artifact_files: Some(vec!["weights.gguf".into()]),
        expected_files: Some(vec!["weights.gguf".into()]),
        ..Default::default()
    };
    library
        .save_metadata(&destination, &metadata)
        .await
        .unwrap();
    library.index_model_dir(&destination).await.unwrap();
    let record = api.get_model(model_id).await.unwrap().unwrap();
    let ticket = issue_download_recovery_ticket(library.library_root(), &record)
        .unwrap()
        .unwrap();
    let metadata_before = std::fs::read(destination.join("metadata.json")).unwrap();
    let store_path = temp.path().join("launcher-data/downloads.json");
    let store_before = std::fs::read(&store_path).ok();
    let index_before = serde_json::to_value(library.index().get(model_id).unwrap()).unwrap();
    let action = api
        .resume_partial_download_with_ticket(
            &DownloadRecoveryModelId::parse(model_id).unwrap(),
            &DownloadRecoveryToken::parse(ticket.token()).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(action.action, "none");
    assert_eq!(action.reason_code.as_deref(), Some("download_root_busy"));
    assert!(action.download_id.is_none());
    assert_eq!(std::fs::read(&store_path).ok(), store_before);
    assert_eq!(
        serde_json::to_value(library.index().get(model_id).unwrap()).unwrap(),
        index_before
    );
    assert_eq!(
        std::fs::read(destination.join("metadata.json")).unwrap(),
        metadata_before
    );
    assert_eq!(
        std::fs::read(destination.join("weights.gguf.part")).unwrap(),
        b"partial"
    );
    assert!(!destination.join(".pumas_download").exists());
    assert!(api.list_hf_downloads().await.unwrap().is_empty());
    drop(grant);
    api.shutdown_downloads().await.unwrap();
}

// Starts the HuggingFace client, which only `hf-client` builds compile in.
/// A ticket whose download became unresumable after it was issued is refused
/// with the library's reason, before anything is written.
#[cfg(feature = "hf-client")]
#[tokio::test]
async fn ticket_recovery_reports_why_a_download_became_unresumable() {
    use crate::model_library::DownloadDestinationRoot;
    use crate::model_library::{
        issue_download_recovery_ticket, DownloadRecoveryModelId, DownloadRecoveryToken,
        DownloadRecoveryUnavailable,
    };

    let temp = TempDir::new().unwrap();
    let _registry = RegistryTestGuard::new(temp.path());
    let api = PumasApi::builder(temp.path())
        .auto_create_dirs(true)
        .with_process_manager(false)
        .build()
        .await
        .unwrap();
    let library = api.model_library();
    let root = DownloadDestinationRoot::open(library.library_root()).unwrap();
    // As above: seed the partial files while startup work cannot admit them.
    let grant = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            match root.try_acquire_execution_grant() {
                Ok(grant) => break grant,
                Err(PumasError::DownloadRootBusy) => tokio::task::yield_now().await,
                Err(error) => panic!("empty startup root acquisition failed: {error}"),
            }
        }
    })
    .await
    .expect("empty startup must release download mutation custody");
    let model_id = "llm/acme/model";
    let destination = library.library_root().join(model_id);
    std::fs::create_dir_all(&destination).unwrap();
    std::fs::write(destination.join("weights.gguf.part"), b"partial").unwrap();
    let metadata = ModelMetadata {
        model_id: Some(model_id.into()),
        family: Some("acme".into()),
        model_type: Some("llm".into()),
        cleaned_name: Some("model".into()),
        official_name: Some("Model".into()),
        repo_id: Some("acme/model".into()),
        upstream_revision: Some("8da1bfa3bfd1a7c5f2533f4b758f2400047d980c".into()),
        selected_artifact_id: Some("acme/model::Q4_K_M".into()),
        selected_artifact_quant: Some("Q4_K_M".into()),
        selected_artifact_files: Some(vec!["weights.gguf".into()]),
        expected_files: Some(vec!["weights.gguf".into()]),
        ..Default::default()
    };
    library
        .save_metadata(&destination, &metadata)
        .await
        .unwrap();
    library.index_model_dir(&destination).await.unwrap();
    let record = api.get_model(model_id).await.unwrap().unwrap();
    let ticket = issue_download_recovery_ticket(library.library_root(), &record)
        .unwrap()
        .unwrap();
    // The partial file is replaced by a directory after the ticket was read.
    std::fs::remove_file(destination.join("weights.gguf.part")).unwrap();
    std::fs::create_dir(destination.join("weights.gguf.part")).unwrap();
    let metadata_before = std::fs::read(destination.join("metadata.json")).unwrap();
    drop(grant);

    // Background library work can briefly hold the root; a busy refusal
    // writes nothing, so ask again until the ticket itself is judged.
    let action = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let action = api
                .resume_partial_download_with_ticket(
                    &DownloadRecoveryModelId::parse(model_id).unwrap(),
                    &DownloadRecoveryToken::parse(ticket.token()).unwrap(),
                )
                .await
                .unwrap();
            if action.reason_code.as_deref() != Some("download_root_busy") {
                break action;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the download root must become free");
    assert_eq!(action.action, "none");
    assert_eq!(
        action.reason_code.as_deref(),
        Some("recovery_unavailable"),
        "{action:?}"
    );
    assert_eq!(
        action.message.as_deref(),
        Some(DownloadRecoveryUnavailable::DestinationUnsafe.message())
    );
    assert!(action.download_id.is_none());
    assert_eq!(
        std::fs::read(destination.join("metadata.json")).unwrap(),
        metadata_before
    );
    assert!(destination.join("weights.gguf.part").is_dir());
    assert!(api.list_hf_downloads().await.unwrap().is_empty());
    api.shutdown_downloads().await.unwrap();
}

// Starts the HuggingFace client, which only `hf-client` builds compile in.
#[cfg(feature = "hf-client")]
#[tokio::test]
async fn acquisition_integration_startup_retains_separate_pending_custody() {
    use crate::model_library::download_store::{
        DownloadAdmissionDomain, DownloadAdmissionRequest, DownloadPersistence,
        PersistedDestinationIdentity, PersistedDownload,
    };
    use crate::models::DownloadStatus;

    let temp = TempDir::new().unwrap();
    let _registry = RegistryTestGuard::new(temp.path());
    let library_root = temp.path().join("shared-resources/models");
    let destination = library_root.join("vision/idea-research/grounding-dino-base");
    std::fs::create_dir_all(&destination).unwrap();
    // A separately authored retained B1 fixture coexists with HF custody.
    // It is deliberately unconfirmed; startup cannot manufacture a receipt.
    let copied_pending = library_root.join("llm/local/copied-pending");
    std::fs::create_dir_all(&copied_pending).unwrap();
    let copied_metadata = serde_json::to_vec(&serde_json::json!({
        "model_id": "llm/local/copied-pending", "model_type": "llm",
        "family": "local", "cleaned_name": "copied-pending",
        "import_state": "pending", "validation_state": "invalid",
        "import_publication": {
            "version": 1, "id": uuid::Uuid::new_v4().to_string(), "confirmed": false
        }
    }))
    .unwrap();
    std::fs::write(copied_pending.join("metadata.json"), &copied_metadata).unwrap();
    std::fs::write(
        copied_pending.join("weights.gguf"),
        b"retained copied payload",
    )
    .unwrap();
    let shards = library_root.join("llm/guessed/incomplete-shards");
    std::fs::create_dir_all(&shards).unwrap();
    std::fs::write(
        shards.join("weights-00001-of-00002.gguf"),
        b"retained shard",
    )
    .unwrap();
    let payload = b"not-a-real-model";
    let known_sha256 = {
        use sha2::Digest;
        Some(hex::encode(sha2::Sha256::digest(payload)))
    };
    std::fs::write(destination.join("detector.onnx.part"), payload).unwrap();
    std::fs::write(destination.join(".pumas_download"), b"{}").unwrap();
    // Structurally valid provenance passes destination admission, while an
    // invalid typed metadata field makes the real importer fail. A directory
    // here would be rejected before the importer could exercise recovery.
    std::fs::write(destination.join("metadata.json"), br#"{"model_type":42}"#).unwrap();
    std::fs::create_dir_all(temp.path().join("launcher-data")).unwrap();
    let store = DownloadPersistence::new(&temp.path().join("launcher-data"));
    let snapshot = PersistedDownload {
        revision: None,
        download_id: "builder-import-retry".into(),
        repo_id: "IDEA-Research/grounding-dino-base".into(),
        filename: "detector.onnx".into(),
        filenames: vec!["detector.onnx".into()],
        dest_dir: destination.clone(),
        total_bytes: Some(payload.len() as u64),
        status: DownloadStatus::Error,
        download_request: DownloadRequest {
            repo_id: "IDEA-Research/grounding-dino-base".into(),
            family: "idea-research".into(),
            official_name: "grounding-dino-base".into(),
            model_type: Some("vision".into()),
            quant: None,
            filename: Some("detector.onnx".into()),
            filenames: None,
            pipeline_tag: Some("zero-shot-object-detection".into()),
            bundle_format: None,
            pipeline_class: None,
            release_date: None,
            download_url: None,
            model_card_json: None,
            license_status: Some("apache-2.0".into()),
        },
        created_at: chrono::Utc::now().to_rfc3339(),
        known_sha256,
        huggingface_evidence: None,
        error: None,
        notices: Vec::new(),
    };
    let mut client = HuggingFaceClient::new(temp.path().join("fixture-cache")).unwrap();
    client
        .configure_download_destination_root(&library_root)
        .unwrap();
    let library_identity: serde_json::Value = serde_json::from_slice(
        &std::fs::read(library_root.join(".pumas-library-id.json")).unwrap(),
    )
    .unwrap();
    drop(client);
    let request = DownloadAdmissionRequest {
        snapshot,
        domain: DownloadAdmissionDomain::Ambient,
        destination: PersistedDestinationIdentity {
            library_root: format!("uuid:{}", library_identity["library_id"].as_str().unwrap()),
            relative_target: "vision/idea-research/grounding-dino-base".into(),
        },
        requested_payload_files: vec!["detector.onnx".into()],
        execution_files: vec!["detector.onnx".into()],
    };
    let attempt = uuid::Uuid::new_v4().to_string();
    store
        .admit_download(&attempt, &request)
        .unwrap()
        .into_result()
        .unwrap();
    let original_admission = serde_json::to_value(
        &store
            .load_lifecycle_inventory_strict()
            .unwrap()
            .queue_admissions["builder-import-retry"],
    )
    .unwrap();

    let api = PumasApi::builder(temp.path())
        .auto_create_dirs(true)
        .with_process_manager(false)
        .build()
        .await
        .expect("operational import failure must not prevent API startup");
    let downloads = api.list_hf_downloads().await.unwrap();
    assert_eq!(downloads.len(), 1, "failed import must remain tracked");
    assert_eq!(downloads[0].download_id, "builder-import-retry");
    assert_eq!(downloads[0].status, DownloadStatus::Error);
    let inventory = store.load_lifecycle_inventory_strict().unwrap();
    assert_eq!(inventory.downloads.len(), 1);
    assert_eq!(inventory.downloads[0].status, DownloadStatus::Error);
    assert_eq!(
        serde_json::to_value(&inventory.queue_admissions["builder-import-retry"]).unwrap(),
        original_admission,
        "failed import must retain exact admission custody"
    );
    assert_eq!(
        std::fs::read(destination.join("detector.onnx")).unwrap(),
        payload
    );
    assert_startup_retained_evidence(
        api.model_library(),
        &copied_pending,
        &copied_metadata,
        &shards,
    )
    .await;
    let acquisitions = store.acquisition_store().acquisitions().unwrap();
    let using = acquisitions
        .values()
        .find(|record| record.demand.consumer == "hf.model")
        .expect("failed import retains its exact managed acquisition");
    let acquisition_id = using.id;
    assert!(matches!(
        using.phase,
        crate::acquisition::AcquisitionPhase::Using { .. }
    ));
    assert!(store
        .read_hf_completion_receipt(acquisition_id)
        .unwrap()
        .is_none());
    // Failed shutdown retains the exact owning generation. Repairing this
    // fixture's obstruction cannot authorize a new owner or receipt replay.
    assert!(matches!(
        api.shutdown_downloads().await,
        Err(PumasError::DownloadShutdownFailed { failures }) if failures > 0
    ));
    assert!(api.shutdown_instance().await.is_err());
    let registry = registry::LibraryRegistry::open().unwrap();
    let retained_owner = registry.get_instance(temp.path()).unwrap().unwrap();
    assert_eq!(retained_owner.status, registry::InstanceStatus::Ready);
    let retained_owner = serde_json::to_value(retained_owner).unwrap();
    let library = api.model_library().clone();
    drop(api);
    std::fs::remove_file(destination.join("metadata.json")).unwrap();

    for _ in 0..2 {
        let retry = PumasApi::builder(temp.path())
            .auto_create_dirs(true)
            .with_process_manager(false)
            .build()
            .await;
        assert!(matches!(
            retry,
            Err(PumasError::InvalidParams { message })
                if message.contains("already running")
        ));
        assert_eq!(
            serde_json::to_value(registry.get_instance(temp.path()).unwrap().unwrap()).unwrap(),
            retained_owner
        );
        let inventory = store.load_lifecycle_inventory_strict().unwrap();
        assert_eq!(inventory.downloads.len(), 1);
        assert_eq!(inventory.downloads[0].status, DownloadStatus::Error);
        assert!(inventory
            .queue_admissions
            .contains_key("builder-import-retry"));
        assert_eq!(
            serde_json::to_value(&inventory.queue_admissions["builder-import-retry"]).unwrap(),
            original_admission,
            "blocked reopen must preserve exact queue custody without an issued receipt"
        );
        assert!(std::fs::read(destination.join("metadata.json")).is_err());
        assert_startup_retained_evidence(&library, &copied_pending, &copied_metadata, &shards)
            .await;
        assert!(store
            .read_hf_completion_receipt(acquisition_id)
            .unwrap()
            .is_none());
        assert!(matches!(
            store.acquisition_store().acquisitions().unwrap()[&acquisition_id].phase,
            crate::acquisition::AcquisitionPhase::Using { .. }
        ));
        assert_eq!(
            std::fs::read(destination.join("detector.onnx")).unwrap(),
            payload
        );
    }
}

struct RegistryTestGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl RegistryTestGuard {
    fn new(root: &std::path::Path) -> Self {
        let lock = REGISTRY_TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            // Drop resets the fixture registry even after a panic. Preserve
            // the original failure without cascading poison into other tests.
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::platform::paths::set_test_registry_db_path(Some(
            root.join("registry-test")
                .join(config::RegistryConfig::DB_FILENAME),
        ));
        Self { _lock: lock }
    }
}

impl Drop for RegistryTestGuard {
    fn drop(&mut self) {
        crate::platform::paths::set_test_registry_db_path(None);
    }
}

async fn seed_stale_library_state(launcher_root: &std::path::Path) {
    let library_root = launcher_root.join("shared-resources").join("models");
    let library = ModelLibrary::new(&library_root).await.unwrap();

    let canonical_audio_dir = library.build_model_path("audio", "kittenml", "kitten-tts-mini-0_8");
    let duplicate_audio_dir =
        library.build_model_path("unknown", "kittenml", "kitten-tts-mini-0_8");
    for dir in [&canonical_audio_dir, &duplicate_audio_dir] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("config.json"), b"{}").unwrap();
        std::fs::write(dir.join("kitten_tts_mini_v0_8.onnx"), b"onnx").unwrap();
        std::fs::write(dir.join("voices.npz"), b"voices").unwrap();
        std::fs::write(
            dir.join(".pumas_download"),
            br#"{"repo_id":"KittenML/kitten-tts-mini-0.8"}"#,
        )
        .unwrap();
    }

    let canonical_audio_metadata = ModelMetadata {
        model_id: Some("audio/kittenml/kitten-tts-mini-0_8".to_string()),
        family: Some("KittenML".to_string()),
        model_type: Some("audio".to_string()),
        official_name: Some("kitten-tts-mini-0.8".to_string()),
        cleaned_name: Some("kitten-tts-mini-0_8".to_string()),
        repo_id: Some("KittenML/kitten-tts-mini-0.8".to_string()),
        metadata_needs_review: Some(true),
        review_reasons: Some(vec![
            "model-type-fallback-name-tokens".to_string(),
            "unknown-task-signature".to_string(),
        ]),
        ..Default::default()
    };
    let duplicate_audio_metadata = ModelMetadata {
        model_id: Some("unknown/kittenml/kitten-tts-mini-0_8".to_string()),
        family: Some("KittenML".to_string()),
        model_type: Some("audio".to_string()),
        official_name: Some("kitten-tts-mini-0.8".to_string()),
        cleaned_name: Some("kitten-tts-mini-0_8".to_string()),
        repo_id: Some("KittenML/kitten-tts-mini-0.8".to_string()),
        metadata_needs_review: Some(true),
        review_reasons: Some(vec![
            "model-type-fallback-name-tokens".to_string(),
            "unknown-task-signature".to_string(),
        ]),
        ..Default::default()
    };
    library
        .save_metadata(&canonical_audio_dir, &canonical_audio_metadata)
        .await
        .unwrap();
    library
        .save_metadata(&duplicate_audio_dir, &duplicate_audio_metadata)
        .await
        .unwrap();

    let stale_family_dir = library.build_model_path("llm", "vit", "qwen-image-2512-heretic");
    std::fs::create_dir_all(&stale_family_dir).unwrap();
    std::fs::write(
        stale_family_dir.join("config.json"),
        br#"{"architectures":["Qwen2ForCausalLM"]}"#,
    )
    .unwrap();
    std::fs::write(stale_family_dir.join("model.safetensors"), b"stub").unwrap();

    let stale_family_metadata = ModelMetadata {
        model_id: Some("llm/vit/qwen-image-2512-heretic".to_string()),
        family: Some("catplusplus".to_string()),
        model_type: Some("llm".to_string()),
        official_name: Some("Qwen-Image-2512-Heretic".to_string()),
        cleaned_name: Some("qwen-image-2512-heretic".to_string()),
        repo_id: Some("catplusplus/Qwen-Image-2512-Heretic".to_string()),
        metadata_needs_review: Some(true),
        review_reasons: Some(vec!["unknown-task-signature".to_string()]),
        ..Default::default()
    };
    library
        .save_metadata(&stale_family_dir, &stale_family_metadata)
        .await
        .unwrap();
}

#[tokio::test]
async fn test_api_creation() {
    let temp_dir = TempDir::new().unwrap();
    let _registry = RegistryTestGuard::new(temp_dir.path());
    let api = PumasApi::new(temp_dir.path()).await.unwrap();

    // The owner works from the canonical root (on macOS /var is /private/var).
    assert_eq!(
        api.launcher_root(),
        &temp_dir.path().canonicalize().unwrap()
    );
}

#[tokio::test]
async fn test_api_paths() {
    let temp_dir = TempDir::new().unwrap();
    let _registry = RegistryTestGuard::new(temp_dir.path());
    let api = PumasApi::new(temp_dir.path()).await.unwrap();

    assert!(api.launcher_data_dir().ends_with("launcher-data"));
    assert!(api.metadata_dir().ends_with("metadata"));
    assert!(api.versions_dir(AppId::Ollama).ends_with("ollama-versions"));
}

#[tokio::test]
async fn test_get_status() {
    let temp_dir = TempDir::new().unwrap();
    let _registry = RegistryTestGuard::new(temp_dir.path());
    let api = PumasApi::new(temp_dir.path()).await.unwrap();

    let status = api.get_status().await.unwrap();
    assert!(status.success);
}

#[tokio::test]
async fn test_get_disk_space() {
    let temp_dir = TempDir::new().unwrap();
    let _registry = RegistryTestGuard::new(temp_dir.path());
    let api = PumasApi::new(temp_dir.path()).await.unwrap();

    let disk = api.get_disk_space().await.unwrap();
    assert!(disk.success);
    assert!(disk.total > 0);
}

#[tokio::test]
async fn test_new_rejects_existing_primary_without_implicit_client() {
    let temp_dir = TempDir::new().unwrap();
    let _registry = RegistryTestGuard::new(temp_dir.path());
    let primary = PumasApi::new(temp_dir.path()).await.unwrap();
    assert!(primary.is_primary());

    let err = match PumasApi::new(temp_dir.path()).await {
        Ok(_) => panic!("second PumasApi::new should reject an existing primary"),
        Err(err) => err,
    };
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    assert!(
        matches!(err, PumasError::InvalidParams { message } if message.contains("physical store") && message.contains("Drop existing owner handles"))
    );
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    assert!(
        matches!(err, PumasError::InvalidParams { message } if message.contains("PumasLocalClient"))
    );
}

#[tokio::test]
async fn test_start_ipc_server_is_idempotent() {
    let temp_dir = TempDir::new().unwrap();
    let _registry = RegistryTestGuard::new(temp_dir.path());
    let api = PumasApi::new(temp_dir.path()).await.unwrap();

    let first_port = api.start_ipc_server().await.unwrap();
    let second_port = api.start_ipc_server().await.unwrap();
    assert_eq!(first_port, second_port);
}

#[tokio::test]
async fn test_explicit_local_client_connects_to_running_primary_for_selector_snapshot() {
    let temp_dir = TempDir::new().unwrap();
    let _registry = RegistryTestGuard::new(temp_dir.path());
    let _primary = PumasApi::new(temp_dir.path()).await.unwrap();

    let instances = PumasLocalClient::discover_ready_instances().unwrap();
    assert_eq!(instances.len(), 1);
    let client = PumasLocalClient::connect(instances[0].clone())
        .await
        .unwrap();

    let snapshot = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        client.model_library_selector_snapshot(
            crate::models::ModelLibrarySelectorSnapshotRequest::default(),
        ),
    )
    .await
    .expect("model_library_selector_snapshot timed out")
    .unwrap();
    assert!(snapshot.rows.is_empty());
}

#[tokio::test]
async fn test_get_library_status_reconciles_stale_library_state_on_first_read() {
    let temp_dir = TempDir::new().unwrap();
    let _registry = RegistryTestGuard::new(temp_dir.path());
    seed_stale_library_state(temp_dir.path()).await;

    let api = PumasApi::builder(temp_dir.path())
        .auto_create_dirs(true)
        .build()
        .await
        .unwrap();

    let status = api.get_library_status().await.unwrap();
    assert!(status.success);

    assert!(!temp_dir
        .path()
        .join("shared-resources/models/unknown/kittenml/kitten-tts-mini-0_8")
        .exists());
    // Only the stale family moves a model; it keeps its `llm` storage bucket.
    assert!(!temp_dir
        .path()
        .join("shared-resources/models/llm/vit/qwen-image-2512-heretic")
        .exists());
    assert!(temp_dir
        .path()
        .join("shared-resources/models/llm/catplusplus/qwen-image-2512-heretic")
        .exists());
    assert!(!temp_dir
        .path()
        .join("shared-resources/models/diffusion/catplusplus/qwen-image-2512-heretic")
        .exists());
}

#[tokio::test]
async fn test_generate_migration_dry_run_reconciles_before_reporting() {
    let temp_dir = TempDir::new().unwrap();
    let _registry = RegistryTestGuard::new(temp_dir.path());
    seed_stale_library_state(temp_dir.path()).await;

    let api = PumasApi::builder(temp_dir.path())
        .auto_create_dirs(true)
        .build()
        .await
        .unwrap();

    let report = api.generate_model_migration_dry_run_report().await.unwrap();
    assert_eq!(report.collision_count, 0);
    assert_eq!(report.move_candidates, 0);
    assert!(!temp_dir
        .path()
        .join("shared-resources/models/unknown/kittenml/kitten-tts-mini-0_8")
        .exists());
    // Reconciliation fixed the stale family in place of the `llm` storage bucket.
    assert!(temp_dir
        .path()
        .join("shared-resources/models/llm/catplusplus/qwen-image-2512-heretic")
        .exists());
    assert!(!temp_dir
        .path()
        .join("shared-resources/models/diffusion/catplusplus/qwen-image-2512-heretic")
        .exists());
}

#[tokio::test]
async fn test_execute_migration_notifies_model_library_refresh_even_when_no_moves() {
    let temp_dir = TempDir::new().unwrap();
    let _registry = RegistryTestGuard::new(temp_dir.path());

    let api = PumasApi::builder(temp_dir.path())
        .auto_create_dirs(true)
        .build()
        .await
        .unwrap();

    let baseline = api
        .list_model_library_updates_since(None, 100)
        .await
        .unwrap()
        .cursor;

    let report = api.execute_model_migration().await.unwrap();
    assert_eq!(report.planned_move_count, 0);
    assert_eq!(report.error_count, 0, "{:?}", report.results);

    let feed = api
        .list_model_library_updates_since(Some(&baseline), 100)
        .await
        .unwrap();
    assert_eq!(feed.events.len(), 1, "{:?}", feed.events);
    let event = &feed.events[0];
    assert_eq!(event.model_id, "__library__/model-library-refresh");
    assert_eq!(
        event.change_kind,
        crate::models::ModelLibraryChangeKind::MetadataModified
    );
    assert_eq!(
        event.fact_family,
        crate::models::ModelFactFamily::SearchIndex
    );
    assert_eq!(
        event.refresh_scope,
        crate::models::ModelLibraryRefreshScope::SummaryAndDetail
    );
    assert_eq!(
        event.producer_revision.as_deref(),
        Some("migration_execution")
    );
}

// These startup fixtures all start the HuggingFace client.
#[cfg(feature = "hf-client")]
mod acquisition_integration;
#[cfg(feature = "hf-client")]
use acquisition_integration::assert_startup_retained_evidence;
