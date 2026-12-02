//! Owned tiny format fixtures exercise acquired publication through the
//! download pipeline, never inference.
use pumas_library::{
    acquisition::*,
    model_library::ModelImporter,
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

fn tensor(name: &str) -> Vec<u8> {
    let mut header = serde_json::to_vec(
        &serde_json::json!({name:{"dtype":"F32","shape":[1],"data_offsets":[0,4]}}),
    )
    .unwrap();
    while !header.len().is_multiple_of(8) {
        header.push(b' ');
    }
    [
        (header.len() as u64).to_le_bytes().as_slice(),
        header.as_slice(),
        1.0_f32.to_le_bytes().as_slice(),
    ]
    .concat()
}
fn json(value: serde_json::Value) -> Vec<u8> {
    serde_json::to_vec(&value).unwrap()
}
fn tokenizer() -> Vec<u8> {
    json(
        serde_json::json!({"version":"1.0","truncation":null,"padding":null,"added_tokens":[],"normalizer":null,"pre_tokenizer":null,"post_processor":null,"decoder":null,"model":{"type":"WordLevel","vocab":{"[UNK]":0,"hello":1},"unk_token":"[UNK]"}}),
    )
}
fn transformer() -> Files {
    vec![
        (
            "config.json".into(),
            json(
                serde_json::json!({"model_type":"llama","architectures":["LlamaForCausalLM"],"hidden_size":1}),
            ),
        ),
        (
            "tokenizer_config.json".into(),
            json(
                serde_json::json!({"tokenizer_class":"PreTrainedTokenizerFast","unk_token":"[UNK]"}),
            ),
        ),
        ("tokenizer.json".into(), tokenizer()),
        ("model-00001-of-00002.safetensors".into(), tensor("a")),
        ("model-00002-of-00002.safetensors".into(), tensor("b")),
        (
            "model.safetensors.index.json".into(),
            json(
                serde_json::json!({"weight_map":{"a":"model-00001-of-00002.safetensors","b":"model-00002-of-00002.safetensors"}}),
            ),
        ),
    ]
}
fn diffusers() -> Files {
    let mut files = vec![
        (
            "model_index.json".into(),
            json(serde_json::json!({
                "_class_name":"StableDiffusionPipeline", "unet":["diffusers","UNet2DConditionModel"], "vae":["diffusers","AutoencoderKL"],
                "text_encoder":["transformers","CLIPTextModel"], "tokenizer":["transformers","CLIPTokenizerFast"], "scheduler":["diffusers","DDIMScheduler"],
                "safety_checker":[null,null], "feature_extractor":[null,null]
            })),
        ),
        (
            "scheduler/scheduler_config.json".into(),
            json(serde_json::json!({"_class_name":"DDIMScheduler","num_train_timesteps":1000})),
        ),
        (
            "tokenizer/tokenizer_config.json".into(),
            json(serde_json::json!({"tokenizer_class":"CLIPTokenizerFast"})),
        ),
        ("tokenizer/tokenizer.json".into(), tokenizer()),
    ];
    for component in ["unet", "vae", "text_encoder"] {
        files.push((
            format!("{component}/config.json"),
            json(serde_json::json!({"_class_name":"Model","hidden_size":1})),
        ));
        files.push((format!("{component}/model.safetensors"), tensor("weight")));
    }
    files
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
async fn api(root: &Path) -> PumasApi {
    PumasApi::builder(root)
        .with_registry(
            pumas_library::registry::LibraryRegistry::open_at(&root.join("registry.db")).unwrap(),
        )
        .auto_create_dirs(true)
        .with_hf_client(false)
        .with_process_manager(false)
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
    /// The caller names an upstream repository in its import spec.
    ClaimedRepo,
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

/// Import with no fault and return the published record.
async fn import_record(files: Files, primary: &str) -> pumas_library::models::ModelMetadata {
    import_record_with(files, primary, Fault::None).await
}

async fn import_record_with(
    files: Files,
    primary: &str,
    fault: Fault,
) -> pumas_library::models::ModelMetadata {
    let root = tempfile::TempDir::new().unwrap();
    let staging = tempfile::TempDir::new().unwrap();
    let api = api(root.path()).await;
    let result = acquire(&api, staging.path(), files, primary, fault).await;
    let id = result.unwrap().model_id.unwrap();
    let path = api
        .model_library()
        .library_root()
        .join(id)
        .join("metadata.json");
    let record = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    api.shutdown_instance().await.unwrap();
    record
}

async fn acquire(
    api: &PumasApi,
    stage: &Path,
    mut files: Files,
    primary: &str,
    fault: Fault,
) -> Result<pumas_library::models::ModelImportResult> {
    files.sort_by(|a, b| a.0.cmp(&b.0));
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
    let mut spec = spec(primary);
    if matches!(fault, Fault::ClaimedRepo) {
        spec.repo_id = Some("fixture-owner/fixture-model".into());
    }
    let prepare_spec = spec.clone();
    let publish_spec = spec.clone();
    let prepared = Arc::new(AtomicBool::new(false));
    let seen = prepared.clone();
    let primary_path = stage.join("stage").join(primary);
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
                Ok((acquired, serde_json::to_value(prepare_spec)?))
            },
            move |acquired, receipt| async move {
                let mut bound = publish_spec;
                if matches!(fault, Fault::WrongSpec) {
                    bound.official_name = "unbound".into();
                }
                publish
                    .import_acquired_model(&acquired, &receipt, &bound)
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
                if matches!(fault, Fault::ChangedBytes) && path == primary {
                    *current.last_mut().unwrap() ^= 1;
                }
                assert_eq!(std::fs::read(target.join(path)).unwrap(), current);
                let original = record.files.iter().find(|file| file.path == *path).unwrap();
                assert_eq!(original.sha256, hex::encode(Sha256::digest(expected)));
            }
            if matches!(fault, Fault::ChangedBytes) {
                let retained_sha = &record
                    .files
                    .iter()
                    .find(|file| file.path == primary)
                    .unwrap()
                    .sha256;
                let original = files.iter().find(|(path, _)| path == primary).unwrap();
                assert_eq!(*retained_sha, hex::encode(Sha256::digest(&original.1)));
                assert_ne!(
                    pumas_library::model_library::compute_dual_hash(target.join(primary))
                        .unwrap()
                        .sha256,
                    *retained_sha
                );
            }
            let checked_id = id.clone();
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
                        importer
                            .reconcile_acquired_model(&acquired, &receipt, &spec, &checked_id)
                            .await
                    },
                )
                .await;
            assert!(observed.is_ok(), "{observed:?}");
        } else {
            assert!(matches!(record.phase, AcquisitionPhase::Using { .. }));
        }
    }
    consumer.shutdown().await.unwrap();
    result
}

#[tokio::test]
async fn safetensors_single_file_is_genuine_and_receipt_bound() {
    assert!(
        import(
            vec![("weights.safetensors".into(), tensor("weight"))],
            "weights.safetensors",
            Fault::None
        )
        .await
        .0
    );
}
#[tokio::test]
async fn complete_sharded_transformers_package_preserves_layout_and_reconciles() {
    assert!(
        import(
            transformer(),
            "model-00001-of-00002.safetensors",
            Fault::None
        )
        .await
        .0
    );
}
#[tokio::test]
async fn complete_diffusers_package_preserves_components_and_reconciles() {
    assert!(
        import(diffusers(), "unet/model.safetensors", Fault::None)
            .await
            .0
    );
}
#[tokio::test]
async fn custody_receipt_mismatch_refuses_publication() {
    assert!(
        !import(
            vec![("weights.safetensors".into(), tensor("weight"))],
            "weights.safetensors",
            Fault::WrongSpec
        )
        .await
        .0
    );
}
#[tokio::test]
async fn verified_content_changes_publish_and_reconcile_with_original_checksum_evidence() {
    assert!(
        import(
            vec![("weights.safetensors".into(), tensor("weight"))],
            "weights.safetensors",
            Fault::ChangedBytes
        )
        .await
        .0
    );
}
#[tokio::test]
async fn cancelled_sharded_transfer_has_no_receipt_or_publication() {
    assert!(
        !import(
            transformer(),
            "model-00001-of-00002.safetensors",
            Fault::Cancel
        )
        .await
        .0
    );
}
#[tokio::test]
async fn changed_acquisition_path_is_refused_before_descriptor_handoff() {
    assert!(
        !import(
            vec![("weights.safetensors".into(), tensor("weight"))],
            "weights.safetensors",
            Fault::ReplacedPath
        )
        .await
        .0
    );
}

#[tokio::test]
async fn packages_are_recorded_from_their_own_declarations_like_downloads() {
    let primary = "model-00001-of-00002.safetensors";
    // Neither a tokenizer nor a known Transformers model type is required.
    for missing in [
        "config.json",
        "tokenizer_config.json",
        "tokenizer.json",
        "model.safetensors.index.json",
    ] {
        let mut files = transformer();
        files.retain(|(path, _)| path != missing);
        assert!(
            import(files, primary, Fault::None).await.0,
            "refused a package without {missing}"
        );
    }
    let mut files = transformer();
    files.retain(|(path, _)| !path.starts_with("tokenizer"));
    files
        .iter_mut()
        .find(|(path, _)| path == "config.json")
        .unwrap()
        .1 = json(serde_json::json!({"model_type":"vits","architectures":["VitsModel"]}));
    files.push((
        "README.md".into(),
        b"---\nlicense: cc-by-nc-4.0\npipeline_tag: text-to-speech\n---\n# Card\n".to_vec(),
    ));
    let record = import_record(files, primary).await;
    assert_eq!(record.pipeline_tag.as_deref(), Some("text-to-speech"));
    assert_eq!(record.model_type.as_deref(), Some("audio"));
    assert_eq!(record.config_model_type.as_deref(), Some("vits"));
    assert_eq!(record.license_status.as_deref(), Some("cc-by-nc-4.0"));
    assert!(record.model_card.is_some());
    assert!(record.model_card_artifact.is_some());
    assert_eq!(record.match_source.as_deref(), Some("download"));
    // No repository is known, so the one automatic online lookup is pending.
    assert_eq!(record.pending_online_lookup, Some(true));
}

#[tokio::test]
async fn package_code_is_recorded_and_never_executed() {
    let primary = "model-00001-of-00002.safetensors";
    let mut files = transformer();
    files
        .iter_mut()
        .find(|(path, _)| path == "config.json")
        .unwrap()
        .1 = json(
        serde_json::json!({"model_type":"llama","auto_map":{"AutoModel":"modeling_custom.Model"}}),
    );
    files.push((
        "modeling_custom.py".into(),
        b"raise Exception('never execute')".to_vec(),
    ));
    let record = import_record(files, primary).await;
    assert_eq!(record.requires_custom_code, Some(true));
    assert_eq!(
        record.custom_code_sources,
        Some(vec!["modeling_custom.py".to_string()])
    );
}

#[tokio::test]
async fn diffusers_layouts_follow_the_download_classification() {
    let record = import_record(diffusers(), "unet/model.safetensors").await;
    assert_eq!(record.model_type.as_deref(), Some("diffusion"));
    assert_eq!(record.pipeline_tag.as_deref(), Some("text-to-image"));
    // An incomplete layout is not a diffusers bundle; it imports as files.
    let mut files = diffusers();
    files.retain(|(path, _)| path != "vae/model.safetensors");
    assert!(import(files, "unet/model.safetensors", Fault::None).await.0);
}

#[tokio::test]
async fn incomplete_shard_sets_non_weight_primaries_and_unacknowledged_pickle_refuse() {
    let primary = "model-00001-of-00002.safetensors";
    let mut files = transformer();
    files.retain(|(path, _)| path != "model-00002-of-00002.safetensors");
    assert!(!import(files, primary, Fault::None).await.0);
    for (path, bytes) in [
        ("unknown.dat", b"arbitrary data".as_slice()),
        ("model.pt", b"\x80\x02N.".as_slice()),
    ] {
        assert!(
            !import(vec![(path.into(), bytes.to_vec())], path, Fault::None)
                .await
                .0,
            "accepted {path}"
        );
    }
    // ONNX graphs are not parsed for admission; the file imports as a model.
    let path = "model.onnx";
    let onnx = b"\x08\x09\x12\x04onnx\x3a\x00".to_vec();
    assert!(import(vec![(path.into(), onnx)], path, Fault::None).await.0);
}

#[tokio::test]
async fn a_claimed_repository_is_recorded_and_still_looked_up_once() {
    let record = import_record_with(
        vec![("weights.safetensors".into(), tensor("weight"))],
        "weights.safetensors",
        Fault::ClaimedRepo,
    )
    .await;
    assert_eq!(
        record.repo_id.as_deref(),
        Some("fixture-owner/fixture-model")
    );
    assert_eq!(record.pending_online_lookup, Some(true));
}
