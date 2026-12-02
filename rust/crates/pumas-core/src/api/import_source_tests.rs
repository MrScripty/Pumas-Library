use super::*;
use crate::api::hf::tests::recovery_api_fixture;
use crate::models::{DownloadStatus, SourceMatchKind};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const REPO: &str = "acme/model-GGUF";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const WEIGHTS: &str = "model-q4_0.gguf";
const README: &[u8] = b"---\nlicense: apache-2.0\n---\n# Model\n";

/// A minimal GGUF v3 file the importer can classify.
fn weights() -> Vec<u8> {
    let mut bytes = b"GGUF".to_vec();
    bytes.extend_from_slice(&3_u32.to_le_bytes());
    bytes.extend_from_slice(&0_u64.to_le_bytes());
    let metadata = [("general.architecture", "llama"), ("general.name", "Model")];
    bytes.extend_from_slice(&(metadata.len() as u64).to_le_bytes());
    for (key, value) in metadata {
        bytes.extend_from_slice(&(key.len() as u64).to_le_bytes());
        bytes.extend_from_slice(key.as_bytes());
        bytes.extend_from_slice(&8_u32.to_le_bytes());
        bytes.extend_from_slice(&(value.len() as u64).to_le_bytes());
        bytes.extend_from_slice(value.as_bytes());
    }
    bytes.extend_from_slice(&[7_u8; 4096]);
    bytes
}

fn git_blob_oid(bytes: &[u8]) -> String {
    let mut hasher = <sha1::Sha1 as sha1::Digest>::new();
    sha1::Digest::update(&mut hasher, format!("blob {}\0", bytes.len()).as_bytes());
    sha1::Digest::update(&mut hasher, bytes);
    hex::encode(sha1::Digest::finalize(hasher))
}

/// A loopback Hub that publishes one GGUF repository and counts how often
/// its weights are transferred.
struct FixtureHub {
    url: String,
    weight_transfers: Arc<AtomicUsize>,
}

async fn fixture_hub() -> FixtureHub {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let weight_transfers = Arc::new(AtomicUsize::new(0));
    let counter = weight_transfers.clone();
    let weights = weights();
    let sha = hex::encode(Sha256::digest(&weights));
    let model_info = serde_json::json!({
        "modelId": REPO,
        "sha": COMMIT,
        "pipeline_tag": "text-generation",
        "tags": ["gguf", "license:apache-2.0"],
        "siblings": [{"rfilename": WEIGHTS}, {"rfilename": "README.md"}],
        "cardData": {"license": "apache-2.0"},
    })
    .to_string();
    let tree = serde_json::json!([
        {"type": "file", "path": WEIGHTS, "size": weights.len(),
         "oid": "f".repeat(40), "lfs": {"oid": sha, "size": weights.len()}},
        {"type": "file", "path": "README.md", "size": README.len(),
         "oid": git_blob_oid(README)},
    ])
    .to_string();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let (model_info, tree, weights, counter) = (
                model_info.clone(),
                tree.clone(),
                weights.clone(),
                counter.clone(),
            );
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut buffer = [0_u8; 4096];
                while !request.ends_with(b"\r\n\r\n") {
                    match socket.read(&mut buffer).await {
                        Ok(0) | Err(_) => return,
                        Ok(read) => request.extend_from_slice(&buffer[..read]),
                    }
                }
                let request = String::from_utf8_lossy(&request).to_string();
                let path = request.split_whitespace().nth(1).unwrap_or("").to_string();
                let head = request.starts_with("HEAD ");
                let (status, content_type, body): (&str, &str, Vec<u8>) =
                    if path.starts_with(&format!("/api/models/{REPO}/tree/")) {
                        ("200 OK", "application/json", tree.into_bytes())
                    } else if path.starts_with(&format!("/api/models/{REPO}"))
                        || path.starts_with(&format!("/models/{REPO}"))
                    {
                        ("200 OK", "application/json", model_info.into_bytes())
                    } else if path.starts_with("/models?") || path.starts_with("/api/models?") {
                        (
                            "200 OK",
                            "application/json",
                            format!(r#"[{{"modelId":"{REPO}"}}]"#).into_bytes(),
                        )
                    } else if path == format!("/{REPO}/resolve/{COMMIT}/{WEIGHTS}") {
                        if !head {
                            counter.fetch_add(1, Ordering::SeqCst);
                        }
                        ("200 OK", "application/octet-stream", weights)
                    } else if path == format!("/{REPO}/resolve/{COMMIT}/README.md") {
                        ("200 OK", "text/markdown", README.to_vec())
                    } else {
                        ("404 Not Found", "text/plain", Vec::new())
                    };
                let header = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(header.as_bytes()).await;
                if !head {
                    let _ = socket.write_all(&body).await;
                }
                let _ = socket.shutdown().await;
            });
        }
    });
    FixtureHub {
        url,
        weight_transfers,
    }
}

async fn wait_for_model(api: &PumasApi, download_id: &str, model_id: &str) -> serde_json::Value {
    wait_for_model_within(api, download_id, model_id, Duration::from_secs(30)).await
}

async fn wait_for_model_within(
    api: &PumasApi,
    download_id: &str,
    model_id: &str,
    limit: Duration,
) -> serde_json::Value {
    let library = api.try_primary().unwrap().model_library.clone();
    tokio::time::timeout(limit, async {
        loop {
            let progress = api.get_hf_download_progress(download_id).await.unwrap();
            if let Some(progress) = &progress {
                assert_ne!(
                    progress.status,
                    DownloadStatus::Error,
                    "download failed: {:?}",
                    progress.error
                );
            }
            if library.index().get(model_id).unwrap().is_some()
                && progress.is_some_and(|progress| progress.status == DownloadStatus::Completed)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("download completes and is indexed");
    let dir = library.library_root().join(model_id);
    let metadata = library.load_metadata(&dir).unwrap().unwrap();
    serde_json::to_value(metadata).unwrap()
}

/// A record without the fields that say when it was written or observed.
fn comparable(mut value: serde_json::Value) -> serde_json::Value {
    let object = value.as_object_mut().unwrap();
    for volatile in ["added_date", "updated_date"] {
        object.remove(volatile);
    }
    // When each side observed the Hub, not what it observed.
    if let Some(evidence) = object
        .get_mut("huggingface_evidence")
        .and_then(serde_json::Value::as_object_mut)
    {
        evidence.remove("captured_at");
    }
    value
}

/// Acceptance 1: an import of bytes that match a repository yields the same
/// record as a download of the same files at the same revision.
#[tokio::test]
async fn import_of_published_bytes_equals_a_download_of_them() {
    let hub = fixture_hub().await;

    // Download the repository's GGUF the ordinary way.
    let download_root = tempfile::TempDir::new().unwrap();
    let downloader = recovery_api_fixture(download_root.path(), Some(hub.url.clone())).await;
    let request = source_download_request(REPO, &[WEIGHTS.to_string()]);
    let primary = downloader.try_primary().unwrap();
    let prepared = PumasApi::prepare_hf_download_owned_at_revision(
        primary.model_library.clone(),
        primary.hf_client.clone().unwrap(),
        &request,
        DownloadRevision::from_commit(COMMIT).unwrap(),
    )
    .await
    .unwrap();
    let download_model_id = prepared.model_ref().model_id.clone();
    let download_id = PumasApi::start_prepared_hf_download_owned(
        primary.model_library.clone(),
        primary.hf_client.clone().unwrap(),
        prepared,
        None,
    )
    .await
    .unwrap();
    let downloaded = wait_for_model(&downloader, &download_id, &download_model_id).await;
    assert_eq!(hub.weight_transfers.load(Ordering::SeqCst), 1);

    // Import the same bytes from an unrelated local file name.
    let import_root = tempfile::TempDir::new().unwrap();
    let importer = recovery_api_fixture(import_root.path(), Some(hub.url.clone())).await;
    let source_dir = tempfile::TempDir::new().unwrap();
    let local = source_dir.path().join("my-copy-of-the-model.gguf");
    std::fs::write(&local, weights()).unwrap();
    let local = local.display().to_string();

    let plan = importer
        .plan_model_import(vec![ModelImportPlanItem {
            path: local.clone(),
            repo_id: None,
        }])
        .await
        .unwrap()
        .remove(0);
    assert_eq!(
        plan.identification.status,
        SourceIdentificationStatus::Confirmed,
        "{plan:#?}"
    );
    assert_eq!(plan.ingest, ImportIngestMode::Download);
    let package = plan.package.clone().unwrap();
    assert_eq!(package.model_id, download_model_id);
    assert_eq!(package.revision, COMMIT);
    assert_eq!(package.missing_files, vec!["README.md".to_string()]);
    assert!(plan.requires_fetch_consent);
    let local_file = package
        .files
        .iter()
        .find(|file| file.repo_path == WEIGHTS)
        .unwrap();
    assert_eq!(local_file.state, PlannedPackageFileState::Local);
    // Planning is read-only.
    let library = importer.try_primary().unwrap().model_library.clone();
    assert!(!library.library_root().join(&package.model_id).exists());

    // Acceptance 2: without consent a missing companion refuses by name.
    let refused = importer
        .start_source_import(SourceImportRequest {
            path: local.clone(),
            repo_id: REPO.into(),
            revision: Some(COMMIT.into()),
            fetch_missing: false,
        })
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("README.md"), "{refused}");
    assert!(!library.library_root().join(&package.model_id).exists());

    let started = importer
        .start_source_import(SourceImportRequest {
            path: local.clone(),
            repo_id: REPO.into(),
            revision: Some(COMMIT.into()),
            fetch_missing: true,
        })
        .await
        .unwrap();
    assert_eq!(started.ingested_files, vec![WEIGHTS.to_string()]);
    assert_eq!(started.fetched_files, vec!["README.md".to_string()]);
    let imported = wait_for_model(&importer, &started.download_id, &started.model_id).await;
    // The weights came from disk; only the companion was fetched.
    assert_eq!(hub.weight_transfers.load(Ordering::SeqCst), 1);
    assert!(
        std::path::Path::new(&local).exists(),
        "the source is copied, never moved"
    );

    let (downloaded, imported) = (comparable(downloaded), comparable(imported));
    for field in [
        "repo_id",
        "upstream_revision",
        "huggingface_evidence",
        "pipeline_tag",
        "task_type_primary",
        "input_modalities",
        "output_modalities",
        "license_status",
        "model_card",
        "selected_artifact_id",
        "expected_files",
        "model_id",
        "match_source",
        "pending_online_lookup",
    ] {
        assert_eq!(downloaded[field], imported[field], "field {field}");
    }
    assert_eq!(downloaded, imported);
    assert_eq!(imported["pending_online_lookup"], serde_json::json!(false));

    downloader.shutdown_downloads().await.unwrap();
    importer.shutdown_downloads().await.unwrap();
}

#[tokio::test]
async fn a_source_whose_bytes_differ_is_refused_without_effects() {
    let hub = fixture_hub().await;
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.url.clone())).await;
    let source_dir = tempfile::TempDir::new().unwrap();
    let local = source_dir.path().join(WEIGHTS);
    std::fs::write(&local, b"not the published bytes").unwrap();

    let plan = api
        .plan_model_import(vec![ModelImportPlanItem {
            path: local.display().to_string(),
            repo_id: Some(REPO.into()),
        }])
        .await
        .unwrap()
        .remove(0);
    assert_ne!(
        plan.identification.status,
        SourceIdentificationStatus::Confirmed
    );
    assert_eq!(plan.ingest, ImportIngestMode::Copy);
    assert!(plan
        .identification
        .candidates
        .iter()
        .all(|candidate| candidate.requires_confirmation
            && candidate.match_kind != SourceMatchKind::AllFilesMatch));

    let refused = api
        .start_source_import(SourceImportRequest {
            path: local.display().to_string(),
            repo_id: REPO.into(),
            revision: None,
            fetch_missing: true,
        })
        .await
        .unwrap_err();
    assert!(
        refused.to_string().contains("not the confirmed source"),
        "{refused}"
    );
    assert!(api
        .try_primary()
        .unwrap()
        .hf_client
        .as_ref()
        .unwrap()
        .list_downloads()
        .await
        .is_empty());
    assert_eq!(hub.weight_transfers.load(Ordering::SeqCst), 0);
    api.shutdown_downloads().await.unwrap();
}

/// 0.8.0: refetch without a repo_id derived `lfm3/lfm3-audio-2b-gguf` from
/// the model ID's family segment. It must use the record's bytes instead.
#[tokio::test]
async fn refetch_without_repo_id_identifies_by_bytes_not_by_model_id() {
    let hub = fixture_hub().await;
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.url.clone())).await;
    let library = api.try_primary().unwrap().model_library.clone();
    let model_id = "llm/acme-family/renamed-model";
    let dir = library.library_root().join(model_id);
    std::fs::create_dir_all(&dir).unwrap();
    let bytes = weights();
    std::fs::write(dir.join("renamed_model.gguf"), &bytes).unwrap();
    let metadata = ModelMetadata {
        model_id: Some(model_id.into()),
        family: Some("acme-family".into()),
        model_type: Some("llm".into()),
        official_name: Some("renamed model".into()),
        cleaned_name: Some("renamed-model".into()),
        match_source: Some("import".into()),
        pending_online_lookup: Some(true),
        files: Some(vec![crate::models::ModelFileInfo {
            name: "renamed_model.gguf".into(),
            original_name: Some(WEIGHTS.into()),
            size: Some(bytes.len() as u64),
            sha256: Some(hex::encode(Sha256::digest(&bytes))),
            blake3: None,
        }]),
        ..Default::default()
    };
    library.save_metadata(&dir, &metadata).await.unwrap();
    library.index_model_dir(&dir).await.unwrap();

    // Dry run reports the repair and changes nothing.
    let report = api.reidentify_imported_models(None, true).await.unwrap();
    let item = report
        .items
        .iter()
        .find(|item| item.model_id == model_id)
        .unwrap();
    assert_eq!(
        item.identification.status,
        SourceIdentificationStatus::Confirmed
    );
    assert_eq!(item.changes["repo_id"][1].as_deref(), Some(REPO));
    assert_eq!(
        item.changes["upstream_revision"][1].as_deref(),
        Some(COMMIT)
    );
    assert!(!item.applied);
    // The report names every field the repair writes, not a chosen subset.
    for field in ["huggingface_evidence", "input_modalities", "review_status"] {
        assert!(
            item.changes.contains_key(field),
            "{field}: {:?}",
            item.changes
        );
    }
    let unchanged = library.load_metadata(&dir).unwrap().unwrap();
    assert_eq!(unchanged.repo_id, None);
    assert_eq!(unchanged.pending_online_lookup, Some(true));

    let refetched = api.refetch_metadata_from_hf(model_id).await.unwrap();
    assert_eq!(refetched.repo_id.as_deref(), Some(REPO));
    assert_eq!(refetched.match_method.as_deref(), Some("hash"));

    // Applying re-identification repairs the record in place.
    let applied = api
        .reidentify_imported_models(Some(vec![model_id.into()]), false)
        .await
        .unwrap();
    assert!(applied.items[0].applied, "{applied:#?}");
    let repaired = library.load_metadata(&dir).unwrap().unwrap();
    assert_eq!(repaired.repo_id.as_deref(), Some(REPO));
    assert_eq!(repaired.upstream_revision.as_deref(), Some(COMMIT));
    assert_eq!(repaired.pipeline_tag.as_deref(), Some("text-generation"));
    assert_eq!(
        repaired.task_type_primary.as_deref(),
        Some("text-generation")
    );
    assert_eq!(repaired.pending_online_lookup, Some(false));
    assert!(dir.join("renamed_model.gguf").exists());
    assert_eq!(hub.weight_transfers.load(Ordering::SeqCst), 0);
    api.shutdown_downloads().await.unwrap();
}

// ---------------------------------------------------------------------------
// Live acceptance. Opt-in: these contact huggingface.co and read model files
// named by environment variables. They never open or write the library the
// files come from; every write goes to a fresh scratch launcher root.
// ---------------------------------------------------------------------------

fn live_env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} must be set for this live test"))
}

/// A5 dry run: identify existing library records from their recorded
/// digests and original names, read-only.
#[tokio::test]
#[ignore = "live: reads PUMAS_LIVE_MODEL_DIRS and contacts huggingface.co"]
async fn live_reidentification_dry_run_of_existing_records() {
    let scratch = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(scratch.path(), None).await;
    let client = api.try_primary().unwrap().hf_client.clone().unwrap();
    for dir in live_env("PUMAS_LIVE_MODEL_DIRS").split(':') {
        let dir = PathBuf::from(dir);
        let metadata: ModelMetadata =
            serde_json::from_slice(&std::fs::read(dir.join("metadata.json")).unwrap()).unwrap();
        let identification = identify_recorded_model(&client, &dir, &metadata)
            .await
            .unwrap();
        let report = serde_json::json!({
            "model_dir": dir,
            "recorded": {
                "repo_id": metadata.repo_id,
                "match_source": metadata.match_source,
                "match_method": metadata.match_method,
                "pending_online_lookup": metadata.pending_online_lookup,
                "task_type_primary": metadata.task_type_primary,
                "license_status": metadata.license_status,
            },
            "status": identification.status,
            "source": identification.source.as_ref().map(|source| serde_json::json!({
                "repo_id": source.repo_id,
                "revision": source.revision,
                "matched_files": source.matched_files,
            })),
            "candidates": identification.candidates.iter().map(|candidate| {
                serde_json::json!([candidate.repo_id, candidate.match_kind, candidate.origins])
            }).collect::<Vec<_>>(),
            "reasons": identification.reasons,
        });
        println!(
            "LIVE-REIDENTIFY {}",
            serde_json::to_string_pretty(&report).unwrap()
        );
    }
    api.shutdown_downloads().await.unwrap();
}

/// A1 live: import a local file through the reverse search and the download
/// pipeline, download the same files at the same revision into a second
/// scratch library, and compare the two records.
#[tokio::test]
#[ignore = "live: reads PUMAS_LIVE_IMPORT_SOURCE, writes PUMAS_LIVE_SCRATCH, downloads from huggingface.co"]
async fn live_import_record_equals_download_record() {
    let source = live_env("PUMAS_LIVE_IMPORT_SOURCE");
    let scratch = PathBuf::from(live_env("PUMAS_LIVE_SCRATCH"));
    std::fs::create_dir(&scratch).expect("PUMAS_LIVE_SCRATCH must be a new directory");
    let limit = Duration::from_secs(3600);

    let importer = recovery_api_fixture(&scratch.join("import"), None).await;
    let plan = importer
        .plan_model_import(vec![ModelImportPlanItem {
            path: source.clone(),
            repo_id: None,
        }])
        .await
        .unwrap()
        .remove(0);
    println!("LIVE-PLAN {}", serde_json::to_string_pretty(&plan).unwrap());
    assert_eq!(
        plan.identification.status,
        SourceIdentificationStatus::Confirmed
    );
    let package = plan.package.clone().unwrap();
    let started = importer
        .start_source_import(SourceImportRequest {
            path: source.clone(),
            repo_id: package.repo_id.clone(),
            revision: Some(package.revision.clone()),
            fetch_missing: true,
        })
        .await
        .unwrap();
    println!(
        "LIVE-IMPORT-STARTED {}",
        serde_json::to_string_pretty(&started).unwrap()
    );
    let imported =
        wait_for_model_within(&importer, &started.download_id, &started.model_id, limit).await;
    importer.shutdown_downloads().await.unwrap();

    let downloader = recovery_api_fixture(&scratch.join("download"), None).await;
    let primary = downloader.try_primary().unwrap();
    let request = source_download_request(&package.repo_id, &package.requested_files);
    let prepared = PumasApi::prepare_hf_download_owned_at_revision(
        primary.model_library.clone(),
        primary.hf_client.clone().unwrap(),
        &request,
        DownloadRevision::from_commit(&package.revision).unwrap(),
    )
    .await
    .unwrap();
    let model_id = prepared.model_ref().model_id.clone();
    let download_id = PumasApi::start_prepared_hf_download_owned(
        primary.model_library.clone(),
        primary.hf_client.clone().unwrap(),
        prepared,
        None,
    )
    .await
    .unwrap();
    let downloaded = wait_for_model_within(&downloader, &download_id, &model_id, limit).await;
    downloader.shutdown_downloads().await.unwrap();

    let (downloaded, imported) = (comparable(downloaded), comparable(imported));
    std::fs::write(
        scratch.join("records.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "imported": imported,
            "downloaded": downloaded,
        }))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(downloaded, imported);
    println!(
        "LIVE-EQUAL model_id={} repo={} revision={} task={} license={}",
        imported["model_id"],
        imported["repo_id"],
        imported["upstream_revision"],
        imported["task_type_primary"],
        imported["license_status"]
    );
}

#[tokio::test]
async fn a_local_lfs_companion_is_used_only_when_its_bytes_match() {
    let temp = tempfile::TempDir::new().unwrap();
    let card = temp.path().join("README.md");
    std::fs::write(&card, b"card bytes").unwrap();
    let local = |sha256: Option<String>| crate::models::LocalSourceFile {
        path: card.display().to_string(),
        original_name: "README.md".into(),
        size: 10,
        sha256,
        weight: false,
    };
    let identification = |file| SourceIdentification {
        status: SourceIdentificationStatus::Confirmed,
        source: None,
        candidates: Vec::new(),
        local_files: vec![file],
        embedded_metadata: Default::default(),
        reasons: Vec::new(),
    };
    let published = hex::encode(Sha256::digest(b"card bytes"));
    assert_eq!(
        verified_local_companion(
            &identification(local(None)),
            "README.md",
            Some(10),
            Some(&published)
        )
        .await
        .unwrap()
        .as_deref(),
        Some(card.display().to_string().as_str())
    );
    let other = "0".repeat(64);
    assert!(verified_local_companion(
        &identification(local(None)),
        "README.md",
        Some(10),
        Some(&other)
    )
    .await
    .unwrap()
    .is_none());
    // A file the Hub publishes without a SHA-256 is always fetched.
    assert!(
        verified_local_companion(&identification(local(None)), "README.md", Some(10), None)
            .await
            .unwrap()
            .is_none()
    );
}
