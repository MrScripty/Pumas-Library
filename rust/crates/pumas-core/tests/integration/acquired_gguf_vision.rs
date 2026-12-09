//! Owned tiny format fixtures exercise import qualification, never inference.
use pumas_library::{
    acquisition::*,
    model_library::{AcquiredGgufVisionSpec, AcquiredGgufVisionTask, ModelImporter},
    models::{ImportState, ModelImportSpec},
    network::RetryConfig,
    PumasApi, PumasError, Result,
};
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

type Files = Vec<(String, Vec<u8>)>;

const PRIMARY: &str = "model.gguf";
const PROJECTOR: &str = "mmproj.gguf";
fn gguf(architecture: Option<&str>, padding: usize) -> Vec<u8> {
    let mut bytes = b"GGUF".to_vec();
    bytes.extend(3_u32.to_le_bytes());
    bytes.extend(0_u64.to_le_bytes());
    bytes.extend(u64::from(architecture.is_some()).to_le_bytes());
    if let Some(value) = architecture {
        let key = "general.architecture";
        bytes.extend((key.len() as u64).to_le_bytes());
        bytes.extend(key.as_bytes());
        bytes.extend(8_u32.to_le_bytes());
        bytes.extend((value.len() as u64).to_le_bytes());
        bytes.extend(value.as_bytes());
    }
    bytes.resize(bytes.len() + padding, 0);
    bytes
}
fn pair() -> Files {
    vec![
        // Keep mutation fixtures outside parsed architecture metadata, so a
        // checksum-policy test does not also trigger valid reclassification.
        (PRIMARY.into(), gguf(Some("llama"), 64)),
        (PROJECTOR.into(), gguf(Some("clip"), 4096)),
    ]
}
fn vision_spec(primary: &str) -> AcquiredGgufVisionSpec {
    AcquiredGgufVisionSpec {
        primary_model: spec(primary),
        vision_projector: PROJECTOR.into(),
        task: AcquiredGgufVisionTask::ImageToText,
    }
}
fn spec(primary: &str) -> ModelImportSpec {
    ModelImportSpec {
        path: primary.into(),
        family: "owned-fixture".into(),
        official_name: "acquired-safe-model".into(),
        model_type: None,
        repo_id: None,
        subtype: None,
        tags: None,
        security_acknowledged: None,
    }
}
/// Execution descriptors report paths in display form (no Windows `\\?\` prefix).
fn display(path: &Path) -> std::path::PathBuf {
    std::path::PathBuf::from(pumas_library::platform::platform_display_path(path))
}

async fn api(root: &Path) -> PumasApi {
    PumasApi::builder(root)
        .with_registry(
            pumas_library::registry::LibraryRegistry::open_at(&root.join("registry.db")).unwrap(),
        )
        .auto_create_dirs(true)
        .with_hf_client(false)
        .with_connectivity_probe(false)
        .with_process_manager(false)
        // These tests assert exact placement after each import, migration and
        // reclassification they perform. The watcher reacts to those same
        // moves: its pass can reclassify a deliberately non-canonical
        // migration target (`vision/migrated/...` to `vision/llama/...`) or
        // hold the library root while the next operation needs it.
        .with_model_library_watcher(false)
        .build()
        .await
        .unwrap()
}
#[derive(Default)]
struct Host {
    cancel: Arc<AtomicBool>,
    cancel_on_progress: bool,
}
#[async_trait::async_trait]
impl HttpAttemptHost for Host {
    async fn pause_requested(&self) {
        std::future::pending::<()>().await;
    }
    fn pause_requested_now(&self) -> bool {
        false
    }
    fn cancel_requested(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }
    async fn record_progress(&mut self, _: u64) -> Result<()> {
        if self.cancel_on_progress {
            self.cancel.store(true, Ordering::SeqCst);
        }
        Ok(())
    }
}
#[async_trait::async_trait]
impl AcquisitionHost for Host {
    async fn retry(&mut self, _: u32, _: Option<Duration>, _: Option<&str>) -> Result<()> {
        Ok(())
    }
}

// Read requests by exact file index. The fixture has no repository/model network.
async fn source(files: Files) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(socket.read_u8().await.unwrap());
            }
            let text = String::from_utf8(request).unwrap();
            let index: usize = text
                .split_whitespace()
                .nth(1)
                .unwrap()
                .trim_start_matches('/')
                .parse()
                .unwrap();
            let bytes = &files[index].1;
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        bytes.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            let _ = socket.write_all(bytes).await;
        }
    });
    (endpoint, task)
}

#[derive(Clone, Copy, Debug)]
enum Fault {
    None,
    WrongSpec,
    ChangedBytes,
    ReplacedPath,
    Cancel,
    WrongProjector,
    Generic,
    ChangedProjector,
    ChangedPublishedProjector,
    MissingPublication,
    MissingReceipt,
    MissingAcquisition,
    Maintenance,
    NotReady,
    WrongModelId,
}

async fn import(files: Files, primary: &str, fault: Fault) -> (bool, Option<String>) {
    let root = tempfile::TempDir::new().unwrap();
    let staging = tempfile::TempDir::new().unwrap();
    let api = api(root.path()).await;
    let result = acquire(&api, staging.path(), files, primary, fault).await;
    let success = result.is_ok();
    let id = result.ok().and_then(|result| result.model_id);
    if !success {
        assert_eq!(api.model_library().model_dirs().count(), 0);
    }
    api.shutdown_instance().await.unwrap();
    (success, id)
}

async fn acquire(
    api: &PumasApi,
    stage: &Path,
    files: Files,
    primary: &str,
    fault: Fault,
) -> Result<pumas_library::models::ModelImportResult> {
    // Preserve supplied order to exercise order-independent explicit roles.
    let (endpoint, server) = source(files.clone()).await;
    let manifest = ArtifactManifest::new(
        ArtifactSourceIdentity::new(
            "owned-fixture",
            "source",
            ArtifactRevisionEvidence::new("fixture.version", "v1", RevisionStrength::Immutable)
                .unwrap(),
        )
        .unwrap(),
        files
            .iter()
            .map(|(path, bytes)| {
                ArtifactFile::new(
                    path,
                    path,
                    Some(bytes.len() as u64),
                    Some(
                        Sha256Evidence::new("fixture.sha256", hex::encode(Sha256::digest(bytes)))
                            .unwrap(),
                    ),
                    FileVerificationRequirement::Sha256,
                )
                .unwrap()
            })
            .collect(),
    )
    .unwrap();
    std::fs::create_dir(stage.join("stage")).unwrap();
    let workspace = AcquisitionWorkspace::from_reserved_directory(
        stage,
        Path::new("stage"),
        Arc::new(()),
        || Ok(()),
    )
    .unwrap();
    let consumer = api
        .acquisition()
        .open_consumer("model.bridge.fixture")
        .unwrap();
    let importer = ModelImporter::new(api.model_library().clone());
    let publish = importer.clone();
    let spec = vision_spec(primary);
    let prepare_spec = spec.clone();
    let publish_spec = spec.clone();
    let prepared = Arc::new(AtomicBool::new(false));
    let seen = prepared.clone();
    let primary_path = stage.join("stage").join(primary);
    let projector_path = stage.join("stage").join(PROJECTOR);
    let demand = AcquisitionDemand {
        consumer: "model.bridge.fixture".into(),
        operation: uuid::Uuid::new_v4().to_string(),
    };
    let result = consumer
        .acquire_http(
            AcquisitionHttpRequest {
                demand: demand.clone(),
                manifest: manifest.clone(),
                workspace,
                sources: (0..files.len())
                    .map(|index| AcquisitionHttpSource {
                        url: format!("{endpoint}/{index}"),
                        authorization: None,
                    })
                    .collect(),
                retry: AcquisitionRetryPolicy {
                    attempts: Some(1),
                    elapsed: Duration::ZERO,
                    backoff: RetryConfig::default(),
                },
            },
            reqwest::Client::new(),
            Box::new(Host {
                cancel_on_progress: matches!(fault, Fault::Cancel),
                ..Host::default()
            }),
            move |acquired| async move {
                seen.store(true, Ordering::SeqCst);
                for (index, file) in acquired.record().files.iter().enumerate() {
                    let mut bytes = Vec::new();
                    acquired.open_file(index).await?.read_to_end(&mut bytes)?;
                    assert_eq!(file.sha256, hex::encode(Sha256::digest(&bytes)));
                }
                match fault {
                    Fault::ChangedProjector => {
                        let mut bytes = std::fs::read(&projector_path)?;
                        *bytes.last_mut().unwrap() ^= 1;
                        std::fs::write(&projector_path, bytes)?;
                    }
                    Fault::ChangedBytes => {
                        let mut bytes = std::fs::read(&primary_path)?;
                        *bytes.last_mut().unwrap() ^= 1;
                        std::fs::write(&primary_path, bytes)?;
                    }
                    Fault::ReplacedPath => {
                        let bytes = std::fs::read(&primary_path)?;
                        std::fs::rename(&primary_path, primary_path.with_extension("held"))?;
                        let mut replacement = bytes;
                        *replacement.last_mut().unwrap() ^= 1;
                        std::fs::write(&primary_path, replacement)?;
                    }
                    _ => {}
                }
                let payload = if matches!(fault, Fault::Generic) {
                    serde_json::to_value(&prepare_spec.primary_model)?
                } else {
                    serde_json::to_value(&prepare_spec)?
                };
                Ok((acquired, payload))
            },
            move |acquired, receipt| async move {
                let mut bound = publish_spec;
                if matches!(fault, Fault::WrongSpec) {
                    bound.primary_model.official_name = "unbound".into();
                }
                if matches!(fault, Fault::WrongProjector) {
                    bound.vision_projector = "other.gguf".into();
                }
                if matches!(fault, Fault::Generic) {
                    return publish
                        .import_acquired_model(&acquired, &receipt, &bound.primary_model)
                        .await;
                }
                publish
                    .import_acquired_gguf_vision(&acquired, &receipt, &bound)
                    .await
            },
        )
        .await;
    server.abort();
    let _ = server.await;
    let record = api
        .acquisition()
        .store()
        .acquisitions()
        .unwrap()
        .into_values()
        .find(|record| record.demand == demand)
        .unwrap();
    if matches!(fault, Fault::Cancel) {
        assert!(!prepared.load(Ordering::SeqCst));
        assert!(api
            .acquisition()
            .consumer_receipt(record.id)
            .unwrap()
            .is_none());
        assert!(matches!(result, Err(PumasError::DownloadCancelled)));
    } else {
        assert!(prepared.load(Ordering::SeqCst));
        assert_eq!(record.files.len(), files.len()); // Successful exact-byte acquisition.
        if let Ok(imported) = &result {
            assert!(matches!(record.phase, AcquisitionPhase::Adopted { .. }));
            let id = imported.model_id.as_ref().unwrap();
            let target = api.model_library().library_root().join(id);
            assert_eq!(
                api.model_library()
                    .get_effective_metadata(id)
                    .unwrap()
                    .unwrap()
                    .import_state,
                Some(ImportState::Ready)
            );
            for (path, expected) in &files {
                let mut current = expected.clone();
                if (matches!(fault, Fault::ChangedBytes) && path == PRIMARY)
                    || (matches!(fault, Fault::ChangedProjector) && path == PROJECTOR)
                {
                    *current.last_mut().unwrap() ^= 1;
                }
                assert_eq!(std::fs::read(target.join(path)).unwrap(), current);
            }
            // Canonical persisted producer metadata retains primary hashes;
            // the index's effective projection omits these column-owned fields.
            let metadata: pumas_library::models::ModelMetadata =
                serde_json::from_slice(&std::fs::read(target.join("metadata.json")).unwrap())
                    .unwrap();
            let primary_bytes = &files.iter().find(|(path, _)| path == primary).unwrap().1;
            assert_eq!(
                metadata.hashes.as_ref().unwrap().sha256.as_deref(),
                Some(hex::encode(Sha256::digest(primary_bytes)).as_str())
            );
            if !matches!(fault, Fault::Generic) {
                assert_eq!(metadata.metadata_needs_review, Some(true));
                assert_eq!(
                    metadata.task_classification_source.as_deref(),
                    Some("explicit-acquired-vision-selection")
                );
                assert_eq!(metadata.task_classification_confidence, Some(0.0));
                assert_eq!(metadata.task_type_primary.as_deref(), Some("image-to-text"));
            } else {
                // Nothing declares the type, so the published files are
                // redetected from their signature, as a download is.
                assert_eq!(metadata.model_type.as_deref(), Some("llm"));
                assert_eq!(
                    metadata.model_type_resolution_source.as_deref(),
                    Some("model-type-file-signature")
                );
            }
            assert_eq!(
                api.model_library().get_primary_model_file(id),
                Some(target.join(primary))
            );
            let descriptor = api
                .model_library()
                .resolve_model_execution_descriptor(id)
                .await
                .unwrap();
            assert_eq!(
                Path::new(&descriptor.entry_path),
                display(&target.join(primary))
            );
            if matches!(fault, Fault::Maintenance) {
                let scan = api
                    .model_library()
                    .deep_scan_rebuild(true, Some(|_| {}))
                    .await
                    .unwrap();
                assert_eq!(scan.hash_verified, 1, "{scan:?}");
                assert!(scan.hash_mismatches.is_empty(), "{scan:?}");
                assert!(scan.errors.is_empty(), "{scan:?}");
                api.model_library().redetect_model_type(id).await.unwrap();
                assert_eq!(
                    api.model_library().get_primary_model_file(id),
                    Some(target.join(primary))
                );
                let descriptor = api
                    .model_library()
                    .resolve_model_execution_descriptor(id)
                    .await
                    .unwrap();
                assert_eq!(
                    Path::new(&descriptor.entry_path),
                    display(&target.join(primary))
                );
                let metadata: pumas_library::models::ModelMetadata =
                    serde_json::from_slice(&std::fs::read(target.join("metadata.json")).unwrap())
                        .unwrap();
                assert_eq!(
                    metadata.hashes.as_ref().unwrap().sha256.as_deref(),
                    Some(hex::encode(Sha256::digest(primary_bytes)).as_str())
                );
            }
            let checked_id = id.clone();
            if matches!(fault, Fault::ChangedPublishedProjector) {
                let path = target.join(PROJECTOR);
                let mut bytes = std::fs::read(&path).unwrap();
                *bytes.last_mut().unwrap() ^= 1;
                std::fs::write(path, bytes).unwrap();
            }
            if matches!(
                fault,
                Fault::MissingPublication
                    | Fault::MissingReceipt
                    | Fault::MissingAcquisition
                    | Fault::NotReady
                    | Fault::WrongModelId
            ) {
                let path = target.join("metadata.json");
                let mut metadata: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                match fault {
                    Fault::MissingAcquisition => {
                        let receipt_path = target.join(".pumas_import_publication.json");
                        let mut receipt: serde_json::Value =
                            serde_json::from_slice(&std::fs::read(&receipt_path).unwrap()).unwrap();
                        receipt.as_object_mut().unwrap().remove("acquisition");
                        std::fs::write(receipt_path, serde_json::to_vec(&receipt).unwrap())
                            .unwrap();
                    }
                    Fault::MissingReceipt => {
                        std::fs::remove_file(target.join(".pumas_import_publication.json"))
                            .unwrap();
                    }
                    Fault::MissingPublication => {
                        metadata
                            .as_object_mut()
                            .unwrap()
                            .remove("import_publication");
                    }
                    Fault::NotReady => metadata["import_state"] = serde_json::json!("pending"),
                    Fault::WrongModelId => {
                        metadata["model_id"] = serde_json::json!("foreign/model/identity")
                    }
                    _ => unreachable!(),
                }
                std::fs::write(path, serde_json::to_vec(&metadata).unwrap()).unwrap();
                assert!(
                    api.model_library().get_primary_model_file(id).is_none(),
                    "invalid canonical proof fell back to a primary"
                );
                assert!(api
                    .model_library()
                    .resolve_model_execution_descriptor(id)
                    .await
                    .is_err());
            }
            let observed = consumer
                .reconcile(
                    demand,
                    manifest,
                    AcquisitionWorkspace::from_reserved_directory(
                        stage,
                        Path::new("stage"),
                        Arc::new(()),
                        || Ok(()),
                    )
                    .unwrap(),
                    move |receipt, acquired| async move {
                        if matches!(fault, Fault::Generic) {
                            importer
                                .reconcile_acquired_model(
                                    &acquired,
                                    &receipt,
                                    &spec.primary_model,
                                    &checked_id,
                                )
                                .await
                        } else {
                            importer
                                .reconcile_acquired_gguf_vision(
                                    &acquired,
                                    &receipt,
                                    &spec,
                                    &checked_id,
                                )
                                .await
                        }
                    },
                )
                .await;
            if matches!(
                fault,
                Fault::MissingPublication
                    | Fault::MissingReceipt
                    | Fault::MissingAcquisition
                    | Fault::NotReady
                    | Fault::WrongModelId
            ) {
                assert!(observed.is_err(), "mutated projector reconciled");
            } else {
                assert!(observed.is_ok(), "{observed:?}");
            }
        } else {
            assert!(matches!(record.phase, AcquisitionPhase::Using { .. }));
        }
    }
    consumer.shutdown().await.unwrap();
    result
}

#[tokio::test]
async fn larger_projector_keeps_explicit_primary_and_reconciles_without_replay() {
    let files = pair();
    assert!(files[1].1.len() > files[0].1.len());
    assert!(import(files.clone(), PRIMARY, Fault::None).await.0);
    let mut reverse = files;
    reverse.reverse();
    assert!(import(reverse, PRIMARY, Fault::None).await.0);
}
#[tokio::test]
async fn roles_and_complete_pair_are_required_before_publication() {
    let mut cases = Vec::new();
    for missing in [PRIMARY, PROJECTOR] {
        let mut files = pair();
        files.retain(|(path, _)| path != missing);
        cases.push(files);
    }
    let mut extra = pair();
    extra.push(("extra.gguf".into(), gguf(Some("llama"), 0)));
    cases.push(extra);
    let mut misplaced = pair();
    misplaced[1].0 = "nested/mmproj.gguf".into();
    cases.push(misplaced);
    for (index, architecture) in [
        (0, None),
        (1, None),
        (0, Some("clip")),
        (1, Some("llama")),
        (0, Some("")),
    ] {
        let mut files = pair();
        files[index].1 = gguf(architecture, 0);
        cases.push(files);
    }
    let mut truncated_metadata = pair();
    truncated_metadata[1].1 = gguf(Some("clip"), 0);
    truncated_metadata[1].1[16..24].copy_from_slice(&2_u64.to_le_bytes());
    cases.push(truncated_metadata);
    // Identification-only readers used to accept malformed declarations after
    // an already observed architecture. Admission must consume the full header.
    let valid = gguf(Some("clip"), 0);
    let mut duplicate = valid.clone();
    duplicate[16..24].copy_from_slice(&2_u64.to_le_bytes());
    duplicate.extend_from_slice(&valid[24..]);
    let mut excessive_count = valid.clone();
    excessive_count[16..24].copy_from_slice(&u64::MAX.to_le_bytes());
    let mut excessive_string = valid.clone();
    excessive_string[24..32].copy_from_slice(&u64::MAX.to_le_bytes());
    let mut unknown_type = valid.clone();
    let value_type_offset = 24 + 8 + "general.architecture".len();
    unknown_type[value_type_offset..value_type_offset + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    let mut nested_array = valid.clone();
    nested_array[16..24].copy_from_slice(&2_u64.to_le_bytes());
    nested_array.extend(1_u64.to_le_bytes());
    nested_array.extend(b"x");
    nested_array.extend(9_u32.to_le_bytes()); // array value
    nested_array.extend(9_u32.to_le_bytes()); // nested array element type
    nested_array.extend(1_u64.to_le_bytes());
    nested_array.extend(4_u32.to_le_bytes());
    nested_array.extend(1_u64.to_le_bytes());
    nested_array.extend(0_u32.to_le_bytes());
    for bytes in [
        duplicate,
        excessive_count,
        excessive_string,
        unknown_type,
        nested_array,
    ] {
        let mut files = pair();
        files[1].1 = bytes;
        cases.push(files);
    }
    let mut malformed = pair();
    malformed[1].1 = b"GGUF".to_vec();
    cases.push(malformed);
    let mut version = pair();
    version[1].1[4..8].copy_from_slice(&2_u32.to_le_bytes());
    cases.push(version);
    for files in cases {
        assert!(!import(files, PRIMARY, Fault::None).await.0);
    }
}
#[tokio::test]
async fn full_selection_receipt_and_owned_bindings_are_required() {
    for fault in [
        Fault::WrongSpec,
        Fault::WrongProjector,
        Fault::ReplacedPath,
        Fault::Cancel,
    ] {
        assert!(
            !import(pair(), PRIMARY, fault).await.0,
            "accepted {fault:?}"
        );
    }
    // Without the vision roles the pair is an ordinary package of files.
    assert!(import(pair(), PRIMARY, Fault::Generic).await.0);
}
#[tokio::test]
async fn acquired_content_changes_keep_original_checksum_evidence() {
    for fault in [Fault::ChangedBytes, Fault::ChangedProjector] {
        assert!(import(pair(), PRIMARY, fault).await.0, "refused {fault:?}");
    }
}
#[tokio::test]
async fn changed_published_projector_reconciles_without_automatic_checksum_check() {
    assert!(
        import(pair(), PRIMARY, Fault::ChangedPublishedProjector)
            .await
            .0
    );
}
#[test]
fn selection_is_closed_and_task_is_not_caller_extensible() {
    let base = serde_json::to_value(vision_spec(PRIMARY)).unwrap();
    let mut unknown = base.clone();
    unknown["extra"] = serde_json::json!(true);
    assert!(serde_json::from_value::<AcquiredGgufVisionSpec>(unknown).is_err());
    let mut task = base;
    task["task"] = serde_json::json!("chat_generation");
    assert!(serde_json::from_value::<AcquiredGgufVisionSpec>(task).is_err());
}

#[tokio::test]
async fn canonical_publication_identity_is_required_for_primary_selection() {
    for fault in [
        Fault::MissingPublication,
        Fault::MissingReceipt,
        Fault::MissingAcquisition,
        Fault::NotReady,
        Fault::WrongModelId,
    ] {
        assert!(import(pair(), PRIMARY, fault).await.0);
    }
}

#[tokio::test]
async fn deep_hash_scan_and_redetection_preserve_explicit_primary() {
    assert!(import(pair(), PRIMARY, Fault::Maintenance).await.0);
}

async fn assert_current_primary(api: &PumasApi, id: &str, primary: &str, bytes: &[u8]) {
    let library = api.model_library();
    let target = library.library_root().join(id);
    let expected_entry = target.join(primary);
    let metadata: pumas_library::models::ModelMetadata =
        serde_json::from_slice(&std::fs::read(target.join("metadata.json")).unwrap()).unwrap();
    assert_eq!(metadata.import_state, Some(ImportState::Ready));
    assert_eq!(
        metadata.validation_state,
        Some(pumas_library::models::AssetValidationState::Valid)
    );
    assert!(metadata.import_publication.as_ref().unwrap().confirmed);
    assert_eq!(metadata.model_id.as_deref(), Some(id));
    assert_eq!(
        metadata.entry_path.as_deref().map(Path::new),
        Some(expected_entry.as_path())
    );
    assert_eq!(
        metadata.hashes.unwrap().sha256.as_deref(),
        Some(hex::encode(Sha256::digest(bytes)).as_str())
    );
    let effective = library.get_effective_metadata(id).unwrap().unwrap();
    assert_eq!(effective.import_state, Some(ImportState::Ready));
    assert_eq!(
        effective.validation_state,
        Some(pumas_library::models::AssetValidationState::Valid)
    );
    assert!(effective.import_publication.as_ref().unwrap().confirmed);
    let indexed = library.index().get(id).unwrap().unwrap();
    assert_eq!(indexed.id, id);
    assert_eq!(Path::new(&indexed.path), target);
    assert_eq!(
        indexed.metadata["entry_path"].as_str().map(Path::new),
        Some(expected_entry.as_path())
    );
    assert_eq!(indexed.metadata["import_state"], "ready");
    assert_eq!(
        library.get_primary_model_file(id),
        Some(expected_entry.clone())
    );
    let descriptor = library
        .resolve_model_execution_descriptor(id)
        .await
        .unwrap();
    assert_eq!(Path::new(&descriptor.entry_path), display(&expected_entry));
    let migration = library.generate_migration_dry_run_report().unwrap();
    let item = migration
        .items
        .iter()
        .find(|item| item.model_id == id)
        .unwrap();
    assert_ne!(item.action, "split_artifact_directory");
    assert!(!item
        .findings
        .iter()
        .any(|finding| finding == "mixed_gguf_artifact_files"));
}

async fn assert_primary_refused(api: &PumasApi, id: &str) {
    assert!(
        api.model_library().get_primary_model_file(id).is_none(),
        "invalid acquired proof selected a fallback primary"
    );
    assert!(api
        .model_library()
        .resolve_model_execution_descriptor(id)
        .await
        .is_err());
}

async fn migrate_model(api: &PumasApi, old_id: &str, new_id: &str) {
    let library = api.model_library();
    let old_dir = library.library_root().join(old_id);
    let new_dir = library.library_root().join(new_id);
    // Exercise the retained move-plan execution path without manufacturing a
    // publication or changing the payload to make type detection disagree.
    std::fs::write(library.library_root().join(".metadata_v2_migration_checkpoint.json"), serde_json::to_vec(&serde_json::json!({
        "created_at": "2026-10-10T00:00:00Z", "updated_at": "2026-10-10T00:00:00Z",
        "pending_moves": [{"model_id": old_id, "target_model_id": new_id, "current_path": old_dir, "target_path": new_dir}],
        "completed_results": []
    })).unwrap()).unwrap();
    let report = library.execute_migration_with_checkpoint().await.unwrap();
    assert!(report.resumed_from_checkpoint);
    assert_eq!(report.completed_move_count, 1, "{report:?}");
    assert_eq!(report.error_count, 0, "{report:?}");
    assert!(!old_dir.exists());
    assert!(library.index().get(old_id).unwrap().is_none());
}

#[tokio::test]
async fn owned_reclassification_and_migration_keep_selected_primary_and_original_receipt() {
    for generic in [false, true] {
        let root = tempfile::TempDir::new().unwrap();
        let staging = tempfile::TempDir::new().unwrap();
        let api = api(root.path()).await;
        let mut files = pair();
        if generic {
            files.retain(|(path, _)| path == PRIMARY);
        } else {
            assert!(files[1].1.len() > files[0].1.len());
        }
        let primary_bytes = files[0].1.clone();
        let imported = acquire(
            &api,
            staging.path(),
            files,
            PRIMARY,
            if generic { Fault::Generic } else { Fault::None },
        )
        .await
        .unwrap();
        let old_id = imported.model_id.unwrap();
        let library = api.model_library();
        let old_dir = library.library_root().join(&old_id);
        let receipt = std::fs::read(old_dir.join(".pumas_import_publication.json")).unwrap();
        let migrated_id = "vision/migrated/moved-primary".to_string();
        migrate_model(&api, &old_id, &migrated_id).await;
        let migrated_dir = library.library_root().join(&migrated_id);
        assert_current_primary(&api, &migrated_id, PRIMARY, &primary_bytes).await;
        assert_eq!(
            std::fs::read(migrated_dir.join(".pumas_import_publication.json")).unwrap(),
            receipt
        );

        // The second move must acknowledge its former indexed identity, which
        // already differs from the original receipt's immutable provenance.
        let reclassified_id = library
            .reclassify_model(&migrated_id)
            .await
            .unwrap()
            .expect("detected llama family changes the migrated directory");
        assert_ne!(migrated_id, reclassified_id);
        assert_ne!(old_id, reclassified_id);
        assert!(!migrated_dir.exists());
        assert!(library.index().get(&migrated_id).unwrap().is_none());
        assert_current_primary(&api, &reclassified_id, PRIMARY, &primary_bytes).await;
        let reclassified_dir = library.library_root().join(&reclassified_id);
        assert_eq!(
            std::fs::read(reclassified_dir.join(".pumas_import_publication.json")).unwrap(),
            receipt
        );
        let original_receipt: serde_json::Value = serde_json::from_slice(&receipt).unwrap();
        assert_eq!(original_receipt["model_id"], old_id);
        api.shutdown_instance().await.unwrap();
    }
}

#[tokio::test]
async fn externally_retargeted_publication_cannot_acknowledge_its_own_move() {
    let root = tempfile::TempDir::new().unwrap();
    let staging = tempfile::TempDir::new().unwrap();
    let api = api(root.path()).await;
    let old_id = acquire(&api, staging.path(), pair(), PRIMARY, Fault::None)
        .await
        .unwrap()
        .model_id
        .unwrap();
    let library = api.model_library();
    let old_dir = library.library_root().join(&old_id);
    let new_id = "vision/unauthorized/retarget";
    let new_dir = library.library_root().join(new_id);
    std::fs::create_dir_all(new_dir.parent().unwrap()).unwrap();
    std::fs::rename(&old_dir, &new_dir).unwrap();
    let path = new_dir.join("metadata.json");
    let mut metadata: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    metadata["model_id"] = serde_json::json!(new_id);
    metadata["entry_path"] = serde_json::json!(new_dir.join(PRIMARY));
    std::fs::write(path, serde_json::to_vec(&metadata).unwrap()).unwrap();
    assert!(library.index().get(new_id).unwrap().is_none());
    assert_primary_refused(&api, new_id).await;
    assert!(library.index_model_dir(&new_dir).await.is_err());
    assert!(library.index().get(new_id).unwrap().is_none());
    assert_primary_refused(&api, new_id).await;
    assert!(library.index().get(&old_id).unwrap().is_some());
    api.shutdown_instance().await.unwrap();
}

#[tokio::test]
async fn moved_primary_requires_current_acknowledgement_and_owned_file_bindings() {
    // Freeze background reconciliation before injecting each fault. Index-only
    // damage can legitimately recover from an intact confirmed publication.
    for fault in [
        "missing_index",
        "old_index_entry",
        "projector_index_entry",
        "old_index_path",
        "old_entry",
        "projector_entry",
        "traversal_entry",
        "external_entry",
        "primary_bytes",
        "projector_bytes",
        "pending_receipt",
        "physical_replacement",
    ] {
        let root = tempfile::TempDir::new().unwrap();
        let staging = tempfile::TempDir::new().unwrap();
        let api = api(root.path()).await;
        let old_id = acquire(&api, staging.path(), pair(), PRIMARY, Fault::None)
            .await
            .unwrap()
            .model_id
            .unwrap();
        let library = api.model_library();
        let old_dir = library.library_root().join(&old_id);
        let id = "vision/migrated/acknowledged";
        migrate_model(&api, &old_id, id).await;
        api.shutdown_instance().await.unwrap();
        // Positive control after drainage: shutdown must not cause refusal.
        assert_current_primary(&api, id, PRIMARY, &pair()[0].1).await;
        let target = library.library_root().join(id);
        let metadata_path = target.join("metadata.json");
        let mut metadata: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&metadata_path).unwrap()).unwrap();
        let mut indexed = library.index().get(id).unwrap().unwrap();
        match fault {
            "missing_index" => {
                library.index().delete(id).unwrap();
            }
            "old_index_entry" | "projector_index_entry" | "old_index_path" => {
                match fault {
                    "old_index_entry" => {
                        indexed.metadata["entry_path"] = serde_json::json!(old_dir.join(PRIMARY))
                    }
                    "projector_index_entry" => {
                        indexed.metadata["entry_path"] = serde_json::json!(target.join(PROJECTOR))
                    }
                    _ => indexed.path = old_dir.display().to_string(),
                }
                library.index().upsert(&indexed).unwrap();
            }
            "old_entry" | "projector_entry" | "traversal_entry" | "external_entry" => {
                let entry = match fault {
                    "old_entry" => old_dir.join(PRIMARY),
                    "projector_entry" => target.join(PROJECTOR),
                    "traversal_entry" => target.join("../model.gguf"),
                    _ => root.path().join(PRIMARY),
                };
                metadata["entry_path"] = serde_json::json!(entry);
                std::fs::write(&metadata_path, serde_json::to_vec(&metadata).unwrap()).unwrap();
            }
            "primary_bytes" | "projector_bytes" => {
                let path = target.join(if fault == "primary_bytes" {
                    PRIMARY
                } else {
                    PROJECTOR
                });
                let mut bytes = std::fs::read(&path).unwrap();
                *bytes.last_mut().unwrap() ^= 1;
                std::fs::write(path, bytes).unwrap();
            }
            "pending_receipt" => {
                let path = target.join(".pumas_import_publication.json");
                let mut receipt: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                receipt["state"] = serde_json::json!("pending");
                std::fs::write(path, serde_json::to_vec(&receipt).unwrap()).unwrap();
            }
            "physical_replacement" => {
                // Byte-for-byte replacement is a different physical publication.
                let held = target.with_extension("held");
                std::fs::rename(&target, &held).unwrap();
                std::fs::create_dir(&target).unwrap();
                for filename in [
                    PRIMARY,
                    PROJECTOR,
                    "metadata.json",
                    ".pumas_import_publication.json",
                ] {
                    std::fs::copy(held.join(filename), target.join(filename)).unwrap();
                }
            }
            _ => unreachable!(),
        }
        if matches!(fault, "primary_bytes" | "projector_bytes") {
            // SHA is retained acquisition evidence. Ordinary reads succeed;
            // an explicit verification still detects the modified fixture.
            assert_current_primary(&api, id, PRIMARY, &pair()[0].1).await;
            let member = if fault == "primary_bytes" { 0 } else { 1 };
            let original = &pair()[member];
            assert_ne!(
                pumas_library::model_library::compute_dual_hash(target.join(&original.0))
                    .unwrap()
                    .sha256,
                hex::encode(Sha256::digest(&original.1)),
                "case={fault}: explicit checksum verification missed change"
            );
            api.shutdown_instance().await.unwrap();
            continue;
        }
        let before = library.index().get(id).unwrap();
        assert!(
            library.get_primary_model_file(id).is_none(),
            "corruption={fault}: fallback primary selected; index={before:?}"
        );
        let result = library.resolve_model_execution_descriptor(id).await;
        let after = library.index().get(id).unwrap();
        assert!(
            result.is_err(),
            "corruption={fault}: descriptor={result:?}; before={before:?}; after={after:?}"
        );
        api.shutdown_instance().await.unwrap();
    }
}

#[tokio::test]
async fn live_reindex_repairs_projection_without_rehashing_and_preserves_receipt_refusal() {
    for fault in [
        "missing_index",
        "old_index_entry",
        "projector_index_entry",
        "old_index_path",
        "primary_bytes",
        "projector_bytes",
        "pending_receipt",
    ] {
        let root = tempfile::TempDir::new().unwrap();
        let staging = tempfile::TempDir::new().unwrap();
        let api = api(root.path()).await;
        let old_id = acquire(&api, staging.path(), pair(), PRIMARY, Fault::None)
            .await
            .unwrap()
            .model_id
            .unwrap();
        let library = api.model_library();
        let old_dir = library.library_root().join(&old_id);
        // Live observation may legitimately refresh classification. Keep this
        // moved fixture in the canonical directory for its llama header.
        let id = "llm/llama/live-reindex";
        migrate_model(&api, &old_id, id).await;
        assert_current_primary(&api, id, PRIMARY, &pair()[0].1).await;
        let target = library.library_root().join(id);
        let mut indexed = library.index().get(id).unwrap().unwrap();
        match fault {
            "missing_index" => {
                library.index().delete(id).unwrap();
            }
            "old_index_entry" | "projector_index_entry" | "old_index_path" => {
                match fault {
                    "old_index_entry" => {
                        indexed.metadata["entry_path"] = serde_json::json!(old_dir.join(PRIMARY))
                    }
                    "projector_index_entry" => {
                        indexed.metadata["entry_path"] = serde_json::json!(target.join(PROJECTOR))
                    }
                    _ => indexed.path = old_dir.display().to_string(),
                }
                library.index().upsert(&indexed).unwrap();
            }
            "primary_bytes" | "projector_bytes" => {
                let path = target.join(if fault == "primary_bytes" {
                    PRIMARY
                } else {
                    PROJECTOR
                });
                let mut bytes = std::fs::read(&path).unwrap();
                *bytes.last_mut().unwrap() ^= 1;
                std::fs::write(path, bytes).unwrap();
            }
            "pending_receipt" => {
                let path = target.join(".pumas_import_publication.json");
                let mut receipt: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                receipt["state"] = serde_json::json!("pending");
                std::fs::write(path, serde_json::to_vec(&receipt).unwrap()).unwrap();
            }
            _ => unreachable!(),
        }
        // Await the production reconciliation boundary; no sleep or restart.
        api.rebuild_model_index().await.unwrap();
        if fault == "pending_receipt" {
            let before = library.index().get(id).unwrap();
            assert!(
                library.get_primary_model_file(id).is_none(),
                "corruption={fault}: index={before:?}"
            );
            let result = library.resolve_model_execution_descriptor(id).await;
            let after = library.index().get(id).unwrap();
            assert!(
                result.is_err(),
                "corruption={fault}: result={result:?}; before={before:?}; after={after:?}"
            );
            let receipt: serde_json::Value = serde_json::from_slice(
                &std::fs::read(target.join(".pumas_import_publication.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(receipt["state"], "pending");
        } else {
            assert!(
                target.exists(),
                "case={fault}: target={target:?}; index_after={:?}",
                library.index().get(id).unwrap()
            );
            assert_current_primary(&api, id, PRIMARY, &pair()[0].1).await;
            if matches!(fault, "primary_bytes" | "projector_bytes") {
                let member = if fault == "primary_bytes" { 0 } else { 1 };
                assert_ne!(
                    std::fs::read(target.join(&pair()[member].0)).unwrap(),
                    pair()[member].1
                );
            }
        }
        api.shutdown_instance().await.unwrap();
    }
}
