use super::*;
use crate::api::hf::tests::recovery_api_fixture;
use crate::models::{DownloadStatus, SourceMatchKind};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const REPO: &str = "acme/model-GGUF";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const WEIGHTS: &str = "model-q4_0.gguf";
const README: &[u8] = b"---\nlicense: apache-2.0\n---\n# Model\n";
/// Appended to a file's path where [`FixtureHub`] counts its ranged
/// (resumed) transfers.
const RANGED: &str = " (ranged)";
/// Appended to a withheld path to withhold only its whole transfers.
const WHOLE: &str = " (whole)";

/// The key under which [`FixtureHub`] counts repository listing requests.
const MODEL_INFO: &str = "<model info>";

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

/// One file a fixture repository publishes.
#[derive(Clone)]
struct HubFile {
    path: String,
    bytes: Vec<u8>,
    lfs: bool,
}

fn hub_file(path: &str, bytes: &[u8], lfs: bool) -> HubFile {
    HubFile {
        path: path.to_string(),
        bytes: bytes.to_vec(),
        lfs,
    }
}

/// A loopback Hub that publishes one repository and counts how often each
/// of its files is transferred.
struct FixtureHub {
    url: String,
    transfers: Arc<std::sync::Mutex<HashMap<String, usize>>>,
}

impl FixtureHub {
    fn transfers(&self, path: &str) -> usize {
        self.transfers
            .lock()
            .unwrap()
            .get(path)
            .copied()
            .unwrap_or(0)
    }
}

/// The GGUF repository most tests use: one weight file and a README.
async fn fixture_hub() -> FixtureHub {
    fixture_hub_with(
        REPO,
        "text-generation",
        vec![
            hub_file(WEIGHTS, &weights(), true),
            hub_file("README.md", README, false),
        ],
    )
    .await
}

async fn fixture_hub_with(repo: &str, pipeline_tag: &str, files: Vec<HubFile>) -> FixtureHub {
    fixture_hub_listing(repo, Some(pipeline_tag), &[], files).await
}

/// A fixture Hub whose listing may lack a `pipeline_tag` and carry `tags`.
async fn fixture_hub_listing(
    repo: &str,
    pipeline_tag: Option<&str>,
    tags: &[&str],
    files: Vec<HubFile>,
) -> FixtureHub {
    fixture_hub_withholding(repo, pipeline_tag, tags, files, &[]).await
}

/// A fixture Hub that lists `withheld` files but refuses to transfer them.
async fn fixture_hub_withholding(
    repo: &str,
    pipeline_tag: Option<&str>,
    tags: &[&str],
    files: Vec<HubFile>,
    withheld: &[&str],
) -> FixtureHub {
    let withheld = Arc::new(
        withheld
            .iter()
            .map(|path| path.to_string())
            .collect::<Vec<_>>(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let transfers = Arc::new(std::sync::Mutex::new(HashMap::new()));
    let counter = transfers.clone();
    let repo = repo.to_string();
    let mut listing_tags = vec!["license:apache-2.0"];
    listing_tags.extend_from_slice(tags);
    let mut model_info = serde_json::json!({
        "modelId": repo,
        "sha": COMMIT,
        "tags": listing_tags,
        "siblings": files.iter().map(|file| serde_json::json!({"rfilename": file.path})).collect::<Vec<_>>(),
        "cardData": {"license": "apache-2.0"},
    });
    if let Some(pipeline_tag) = pipeline_tag {
        model_info["pipeline_tag"] = serde_json::json!(pipeline_tag);
    }
    let model_info = model_info.to_string();
    let tree = serde_json::Value::Array(
        files
            .iter()
            .map(|file| {
                if file.lfs {
                    serde_json::json!({"type": "file", "path": file.path, "size": file.bytes.len(),
                        "oid": "f".repeat(40),
                        "lfs": {"oid": hex::encode(Sha256::digest(&file.bytes)), "size": file.bytes.len()}})
                } else {
                    serde_json::json!({"type": "file", "path": file.path, "size": file.bytes.len(),
                        "oid": git_blob_oid(&file.bytes)})
                }
            })
            .collect(),
    )
    .to_string();
    let files = Arc::new(files);
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let withheld = withheld.clone();
            let (model_info, tree, files, counter, repo) = (
                model_info.clone(),
                tree.clone(),
                files.clone(),
                counter.clone(),
                repo.clone(),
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
                let resolve = format!("/{repo}/resolve/{COMMIT}/");
                // A resume asks for the rest of a file from a byte offset.
                let range_from = request
                    .to_ascii_lowercase()
                    .lines()
                    .find_map(|line| line.strip_prefix("range: bytes=").map(str::to_string))
                    .and_then(|range| range.trim().trim_end_matches('-').parse::<usize>().ok());
                let mut content_range = None;
                let (status, content_type, body): (&str, &str, Vec<u8>) =
                    if path.starts_with(&format!("/api/models/{repo}/tree/")) {
                        ("200 OK", "application/json", tree.into_bytes())
                    } else if path.starts_with(&format!("/api/models/{repo}"))
                        || path.starts_with(&format!("/models/{repo}"))
                    {
                        *counter
                            .lock()
                            .unwrap()
                            .entry(MODEL_INFO.to_string())
                            .or_insert(0) += 1;
                        ("200 OK", "application/json", model_info.into_bytes())
                    } else if path.starts_with("/models?") || path.starts_with("/api/models?") {
                        (
                            "200 OK",
                            "application/json",
                            format!(r#"[{{"modelId":"{repo}"}}]"#).into_bytes(),
                        )
                    } else if let Some(file) = path
                        .strip_prefix(&resolve)
                        .filter(|name| {
                            // `<path>` withholds every transfer of a file;
                            // `<path> (whole)` only its whole transfers.
                            !withheld.iter().any(|path| {
                                path == name
                                    || (range_from.is_none() && *path == format!("{name}{WHOLE}"))
                            })
                        })
                        .and_then(|name| files.iter().find(|file| file.path == name))
                    {
                        if !head {
                            // A ranged transfer is counted apart from a whole one.
                            let key = match range_from {
                                Some(_) => format!("{}{RANGED}", file.path),
                                None => file.path.clone(),
                            };
                            *counter.lock().unwrap().entry(key).or_insert(0) += 1;
                        }
                        match range_from.filter(|from| *from < file.bytes.len()) {
                            Some(from) => {
                                content_range = Some(format!(
                                    "bytes {from}-{}/{}",
                                    file.bytes.len() - 1,
                                    file.bytes.len()
                                ));
                                (
                                    "206 Partial Content",
                                    "application/octet-stream",
                                    file.bytes[from..].to_vec(),
                                )
                            }
                            None => ("200 OK", "application/octet-stream", file.bytes.clone()),
                        }
                    } else {
                        ("404 Not Found", "text/plain", Vec::new())
                    };
                let content_range = content_range
                    .map(|range| format!("content-range: {range}\r\n"))
                    .unwrap_or_default();
                let header = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\n{content_range}etag: \"fixture\"\r\naccept-ranges: bytes\r\nconnection: close\r\n\r\n",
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
    FixtureHub { url, transfers }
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
    // Absolute paths name each test's own library root.
    for rooted in ["entry_path", "source_path"] {
        if let Some(serde_json::Value::String(path)) = object.get(rooted) {
            let relative = path
                .split_once("/shared-resources/models/")
                .map(|(_, relative)| relative.to_string());
            object.insert(rooted.into(), serde_json::json!(relative));
        }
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
    assert_eq!(hub.transfers(WEIGHTS), 1);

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
            paths: Vec::new(),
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
            paths: Vec::new(),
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
            paths: Vec::new(),
        })
        .await
        .unwrap();
    assert_eq!(started.ingested_files, vec![WEIGHTS.to_string()]);
    assert_eq!(started.fetched_files, vec!["README.md".to_string()]);
    let imported = wait_for_model(&importer, &started.download_id, &started.model_id).await;
    // The weights came from disk; only the companion was fetched.
    assert_eq!(hub.transfers(WEIGHTS), 1);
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
    // The published file's name, other bytes, and not a truncated copy of
    // it (a smaller file is planned as one and resumed; see A2b).
    std::fs::write(&local, vec![b'x'; weights().len() + 16]).unwrap();

    let plan = api
        .plan_model_import(vec![ModelImportPlanItem {
            path: local.display().to_string(),
            repo_id: Some(REPO.into()),
            paths: Vec::new(),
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
            paths: Vec::new(),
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
    assert_eq!(hub.transfers(WEIGHTS), 0);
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
    let report = api
        .reidentify_imported_models(None, true, Default::default())
        .await
        .unwrap();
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
        .reidentify_imported_models(Some(vec![model_id.into()]), false, Default::default())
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
    assert_eq!(hub.transfers(WEIGHTS), 0);
    api.shutdown_downloads().await.unwrap();
}

/// A minimal safetensors file with one F32 tensor named `name`.
fn safetensors(name: &str, value: f32) -> Vec<u8> {
    let header = format!(
        r#"{{"__metadata__":{{"format":"pt"}},"{name}":{{"dtype":"F32","shape":[1],"data_offsets":[0,4]}}}}"#
    );
    let mut bytes = (header.len() as u64).to_le_bytes().to_vec();
    bytes.extend_from_slice(header.as_bytes());
    bytes.extend_from_slice(&value.to_le_bytes());
    bytes
}

/// Import `local_files` (written under a fresh directory) and download
/// `repo` with the request the plan chose; return both records and the hub.
async fn import_and_download_directory(
    hub: &FixtureHub,
    local_files: &[(&str, Vec<u8>)],
) -> (ModelImportPlan, serde_json::Value, serde_json::Value) {
    let source_dir = tempfile::TempDir::new().unwrap();
    for (path, bytes) in local_files {
        let target = source_dir.path().join(path);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(target, bytes).unwrap();
    }
    let import_root = tempfile::TempDir::new().unwrap();
    let importer = recovery_api_fixture(import_root.path(), Some(hub.url.clone())).await;
    let path = source_dir.path().display().to_string();
    let plan = importer
        .plan_model_import(vec![ModelImportPlanItem {
            path: path.clone(),
            repo_id: None,
            paths: Vec::new(),
        }])
        .await
        .unwrap()
        .remove(0);
    assert_eq!(
        plan.identification.status,
        SourceIdentificationStatus::Confirmed,
        "{plan:#?}"
    );
    let package = plan.package.clone().expect("a confirmed source is planned");
    let refused = importer
        .start_source_import(SourceImportRequest {
            path: path.clone(),
            repo_id: package.repo_id.clone(),
            revision: Some(package.revision.clone()),
            fetch_missing: false,
            paths: Vec::new(),
        })
        .await
        .unwrap_err();
    for missing in &package.missing_files {
        assert!(refused.to_string().contains(missing.as_str()), "{refused}");
    }
    let started = importer
        .start_source_import(SourceImportRequest {
            path,
            repo_id: package.repo_id.clone(),
            revision: Some(package.revision.clone()),
            fetch_missing: true,
            paths: Vec::new(),
        })
        .await
        .unwrap();
    let imported = wait_for_model(&importer, &started.download_id, &started.model_id).await;
    importer.shutdown_downloads().await.unwrap();

    let download_root = tempfile::TempDir::new().unwrap();
    let downloader = recovery_api_fixture(download_root.path(), Some(hub.url.clone())).await;
    let primary = downloader.try_primary().unwrap();
    let request = source_download_request(&package.repo_id, &package.requested_files);
    let prepared = PumasApi::prepare_hf_download_owned_at_revision(
        primary.model_library.clone(),
        primary.hf_client.clone().unwrap(),
        &request,
        DownloadRevision::from_commit(COMMIT).unwrap(),
    )
    .await
    .unwrap();
    let model_id = prepared.model_ref().model_id.clone();
    assert_eq!(model_id, package.model_id);
    let download_id = PumasApi::start_prepared_hf_download_owned(
        primary.model_library.clone(),
        primary.hf_client.clone().unwrap(),
        prepared,
        None,
    )
    .await
    .unwrap();
    let downloaded = wait_for_model(&downloader, &download_id, &model_id).await;
    downloader.shutdown_downloads().await.unwrap();
    (plan, comparable(imported), comparable(downloaded))
}

fn planned_state(
    plan: &ModelImportPlan,
    path: &str,
) -> (PlannedPackageFileState, Option<PlannedFileVerification>) {
    let file = plan
        .package
        .as_ref()
        .unwrap()
        .files
        .iter()
        .find(|file| file.repo_path == path)
        .unwrap_or_else(|| panic!("{path} is not planned: {plan:#?}"));
    (file.state, file.verification)
}

/// A sharded safetensors directory imports through the download: shards
/// match by SHA-256, the index and config by Git blob id, and only the
/// README the copy lacks is fetched.
#[tokio::test]
async fn sharded_directory_import_equals_a_download() {
    let first = safetensors("a", 1.0);
    let second = safetensors("b", 2.0);
    let index = br#"{"metadata":{"total_size":8},"weight_map":{"a":"model-00001-of-00002.safetensors","b":"model-00002-of-00002.safetensors"}}"#.to_vec();
    let config = br#"{"architectures":["LlamaForCausalLM"],"model_type":"llama"}"#.to_vec();
    let hub = fixture_hub_with(
        "acme/sharded",
        "text-generation",
        vec![
            hub_file("model-00001-of-00002.safetensors", &first, true),
            hub_file("model-00002-of-00002.safetensors", &second, true),
            hub_file("model.safetensors.index.json", &index, false),
            hub_file("config.json", &config, false),
            hub_file("README.md", README, false),
        ],
    )
    .await;

    let (plan, imported, downloaded) = import_and_download_directory(
        &hub,
        &[
            ("model-00001-of-00002.safetensors", first.clone()),
            ("model-00002-of-00002.safetensors", second.clone()),
            ("model.safetensors.index.json", index.clone()),
            ("config.json", config.clone()),
        ],
    )
    .await;

    use PlannedFileVerification::{GitBlobOid, LfsSha256};
    use PlannedPackageFileState::{Local, Missing};
    assert_eq!(
        planned_state(&plan, "model-00001-of-00002.safetensors"),
        (Local, Some(LfsSha256))
    );
    assert_eq!(
        planned_state(&plan, "model.safetensors.index.json"),
        (Local, Some(GitBlobOid))
    );
    assert_eq!(
        planned_state(&plan, "config.json"),
        (Local, Some(GitBlobOid))
    );
    assert_eq!(planned_state(&plan, "README.md"), (Missing, None));
    let package = plan.package.as_ref().unwrap();
    assert_eq!(package.missing_files, vec!["README.md".to_string()]);
    assert_eq!(
        package.requested_files,
        vec![
            "model-00001-of-00002.safetensors".to_string(),
            "model-00002-of-00002.safetensors".to_string()
        ]
    );
    // Local bytes were reused: only the download side transferred them.
    assert_eq!(hub.transfers("model-00001-of-00002.safetensors"), 1);
    assert_eq!(hub.transfers("model.safetensors.index.json"), 1);
    assert_eq!(hub.transfers("config.json"), 1);
    assert_eq!(hub.transfers("README.md"), 2);
    assert_eq!(imported, downloaded);
}

/// A sharded set given as loose files plans and imports as one model.
#[tokio::test]
async fn loose_shard_files_plan_as_one_model() {
    let first = safetensors("a", 1.0);
    let second = safetensors("b", 2.0);
    let index = br#"{"metadata":{"total_size":8},"weight_map":{"a":"model-00001-of-00002.safetensors","b":"model-00002-of-00002.safetensors"}}"#.to_vec();
    let hub = fixture_hub_with(
        "acme/sharded",
        "text-generation",
        vec![
            hub_file("model-00001-of-00002.safetensors", &first, true),
            hub_file("model-00002-of-00002.safetensors", &second, true),
            hub_file("model.safetensors.index.json", &index, false),
        ],
    )
    .await;
    let source_dir = tempfile::TempDir::new().unwrap();
    std::fs::write(
        source_dir.path().join("model-00001-of-00002.safetensors"),
        &first,
    )
    .unwrap();
    std::fs::write(
        source_dir.path().join("model-00002-of-00002.safetensors"),
        &second,
    )
    .unwrap();
    std::fs::write(
        source_dir.path().join("unrelated.gguf"),
        b"not part of the set",
    )
    .unwrap();
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.url.clone())).await;
    let shard = |name: &str| source_dir.path().join(name).display().to_string();
    let plan = api
        .plan_model_import(vec![ModelImportPlanItem {
            path: shard("model-00001-of-00002.safetensors"),
            repo_id: None,
            paths: vec![
                shard("model-00001-of-00002.safetensors"),
                shard("model-00002-of-00002.safetensors"),
            ],
        }])
        .await
        .unwrap()
        .remove(0);
    assert_eq!(
        plan.identification.status,
        SourceIdentificationStatus::Confirmed,
        "{plan:#?}"
    );
    assert_eq!(plan.identification.local_files.len(), 2);
    let package = plan.package.unwrap();
    // The index the shards need is not local, so it is fetched (with consent).
    assert_eq!(
        package.missing_files,
        vec!["model.safetensors.index.json".to_string()]
    );
    api.shutdown_downloads().await.unwrap();
}

/// Some shards match and one does not: reported with reasons, never applied.
#[tokio::test]
async fn a_partially_matching_shard_set_needs_confirmation() {
    let first = safetensors("a", 1.0);
    let second = safetensors("b", 2.0);
    let hub = fixture_hub_with(
        "acme/sharded",
        "text-generation",
        vec![
            hub_file("model-00001-of-00002.safetensors", &first, true),
            hub_file("model-00002-of-00002.safetensors", &second, true),
        ],
    )
    .await;
    let source_dir = tempfile::TempDir::new().unwrap();
    std::fs::write(
        source_dir.path().join("model-00001-of-00002.safetensors"),
        &first,
    )
    .unwrap();
    std::fs::write(
        source_dir.path().join("model-00002-of-00002.safetensors"),
        safetensors("b", 3.0),
    )
    .unwrap();
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.url.clone())).await;
    let plan = api
        .plan_model_import(vec![ModelImportPlanItem {
            path: source_dir.path().display().to_string(),
            repo_id: Some("acme/sharded".into()),
            paths: Vec::new(),
        }])
        .await
        .unwrap()
        .remove(0);
    assert_eq!(
        plan.identification.status,
        SourceIdentificationStatus::NeedsConfirmation
    );
    assert_eq!(plan.ingest, ImportIngestMode::Copy);
    let candidate = &plan.identification.candidates[0];
    assert_eq!(candidate.match_kind, SourceMatchKind::SomeFilesMatch);
    assert!(candidate.requires_confirmation);
    assert!(
        candidate
            .reasons
            .iter()
            .any(|reason| reason.contains("model-00002-of-00002.safetensors")),
        "{candidate:#?}"
    );
    api.shutdown_downloads().await.unwrap();
}

/// A diffusers package imports through the download as a bundle.
#[tokio::test]
async fn diffusers_directory_import_equals_a_download() {
    let model_index = br#"{"_class_name":"StableDiffusionPipeline","_diffusers_version":"0.30.0","scheduler":["diffusers","EulerDiscreteScheduler"],"tokenizer":["transformers","CLIPTokenizer"],"unet":["diffusers","UNet2DConditionModel"],"vae":["diffusers","AutoencoderKL"]}"#.to_vec();
    // A component without weights must still be part of the selection.
    let tokenizer = br#"{"model_max_length":77}"#.to_vec();
    let unet = safetensors("unet", 1.0);
    let vae = safetensors("vae", 2.0);
    let unet_config = br#"{"_class_name":"UNet2DConditionModel"}"#.to_vec();
    let vae_config = br#"{"_class_name":"AutoencoderKL"}"#.to_vec();
    let scheduler = br#"{"_class_name":"EulerDiscreteScheduler"}"#.to_vec();
    let hub = fixture_hub_with(
        "acme/tiny-diffusers",
        "text-to-image",
        vec![
            hub_file("model_index.json", &model_index, false),
            hub_file("unet/diffusion_pytorch_model.safetensors", &unet, true),
            hub_file("unet/config.json", &unet_config, false),
            hub_file("vae/diffusion_pytorch_model.safetensors", &vae, true),
            hub_file("vae/config.json", &vae_config, false),
            hub_file("scheduler/scheduler_config.json", &scheduler, false),
            hub_file("tokenizer/tokenizer_config.json", &tokenizer, false),
            hub_file("README.md", README, false),
        ],
    )
    .await;

    let (plan, imported, downloaded) = import_and_download_directory(
        &hub,
        &[
            ("model_index.json", model_index.clone()),
            ("unet/diffusion_pytorch_model.safetensors", unet.clone()),
            ("unet/config.json", unet_config.clone()),
            ("vae/diffusion_pytorch_model.safetensors", vae.clone()),
            ("vae/config.json", vae_config.clone()),
            ("scheduler/scheduler_config.json", scheduler.clone()),
            ("tokenizer/tokenizer_config.json", tokenizer.clone()),
        ],
    )
    .await;

    use PlannedPackageFileState::Local;
    for path in [
        "model_index.json",
        "unet/diffusion_pytorch_model.safetensors",
        "unet/config.json",
        "vae/config.json",
        "scheduler/scheduler_config.json",
        "tokenizer/tokenizer_config.json",
    ] {
        assert_eq!(planned_state(&plan, path).0, Local, "{path}");
    }
    assert_eq!(
        plan.package.as_ref().unwrap().missing_files,
        vec!["README.md".to_string()]
    );
    assert_eq!(hub.transfers("unet/diffusion_pytorch_model.safetensors"), 1);
    assert_eq!(hub.transfers("unet/config.json"), 1);
    assert_eq!(imported["model_type"], serde_json::json!("diffusion"));
    assert_eq!(imported, downloaded);
}

/// Write an imported record whose source is not established.
async fn imported_record(
    library: &ModelLibrary,
    model_id: &str,
    file_name: &str,
    original_name: &str,
    bytes: &[u8],
) -> std::path::PathBuf {
    let dir = library.library_root().join(model_id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(file_name), bytes).unwrap();
    let metadata = ModelMetadata {
        model_id: Some(model_id.into()),
        family: Some("imported".into()),
        model_type: Some("llm".into()),
        official_name: Some(model_id.rsplit('/').next().unwrap().into()),
        cleaned_name: Some(model_id.rsplit('/').next().unwrap().into()),
        match_source: Some("import".into()),
        pending_online_lookup: Some(true),
        files: Some(vec![crate::models::ModelFileInfo {
            name: file_name.into(),
            original_name: Some(original_name.into()),
            size: Some(bytes.len() as u64),
            sha256: Some(hex::encode(Sha256::digest(bytes))),
            blake3: None,
        }]),
        ..Default::default()
    };
    library.save_metadata(&dir, &metadata).await.unwrap();
    library.index_model_dir(&dir).await.unwrap();
    dir
}

fn lookup_timing() -> crate::api::source_lookup::LookupTiming {
    crate::api::source_lookup::LookupTiming {
        startup_delay: Duration::ZERO,
        first_retry: Duration::from_secs(600),
        max_retry: Duration::from_secs(3600),
    }
}

/// The background lookup applies confirmed sources, records not-found and
/// ambiguous outcomes, and never looks a record up twice automatically.
#[tokio::test]
async fn background_lookup_answers_each_record_once() {
    use crate::api::source_lookup::{run_pass, SourceLookupService};
    use crate::models::{BackgroundLookupState, SourceLookupState};

    let hub = fixture_hub().await;
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.url.clone())).await;
    let primary = api.try_primary().unwrap();
    let library = primary.model_library.clone();
    let client = primary.hf_client.clone().unwrap();
    let bytes = weights();
    let confirmed = imported_record(
        &library,
        "llm/imported/confirmed",
        "renamed.gguf",
        WEIGHTS,
        &bytes,
    )
    .await;
    let unknown = imported_record(
        &library,
        "llm/imported/unknown",
        "unknown.gguf",
        "unknown.gguf",
        b"bytes nobody publishes",
    )
    .await;
    // Same name and size as the published file, other bytes: only a name match.
    let mut lookalike = bytes.clone();
    *lookalike.last_mut().unwrap() ^= 1;
    let weak = imported_record(&library, "llm/imported/weak", WEIGHTS, WEIGHTS, &lookalike).await;

    let service = SourceLookupService::new();
    run_pass(&service, &library, &client, &lookup_timing()).await;

    let record = |dir: &std::path::Path| library.load_metadata(dir).unwrap().unwrap();
    let applied = record(&confirmed);
    assert_eq!(applied.repo_id.as_deref(), Some(REPO));
    assert_eq!(applied.upstream_revision.as_deref(), Some(COMMIT));
    assert_eq!(
        applied.task_type_primary.as_deref(),
        Some("text-generation")
    );
    let lookup = applied.source_lookup.unwrap();
    assert_eq!(lookup.state, SourceLookupState::Applied);
    assert!(lookup.automatic);

    let not_found = record(&unknown);
    let lookup = not_found.source_lookup.unwrap();
    assert_eq!(lookup.state, SourceLookupState::LookupNotFound);
    assert!(!lookup.reason.is_empty());
    assert!(chrono::DateTime::parse_from_rfc3339(&lookup.at).is_ok());
    assert_eq!(not_found.repo_id, None);
    assert_eq!(not_found.lookup_attempts, Some(1));

    let needs = record(&weak);
    let lookup = needs.source_lookup.unwrap();
    assert_eq!(lookup.state, SourceLookupState::NeedsConfirmation);
    assert_eq!(lookup.candidates, vec![REPO.to_string()]);
    assert_eq!(needs.repo_id, None, "a weak match is never applied");

    let status = service.status();
    assert_eq!(status.counts.applied, 1);
    assert_eq!(status.counts.lookup_not_found, 1);
    assert_eq!(status.counts.needs_confirmation, 1);

    // A second pass does not look any of them up again.
    run_pass(&service, &library, &client, &lookup_timing()).await;
    assert_eq!(record(&unknown).lookup_attempts, Some(1));
    assert_eq!(record(&weak).lookup_attempts, Some(1));
    assert_eq!(
        service
            .status()
            .models
            .iter()
            .filter(|model| model.state == BackgroundLookupState::Running)
            .count(),
        0
    );

    // A manual re-identification still retries a not-found record.
    let retried = api
        .reidentify_imported_models(
            Some(vec!["llm/imported/unknown".into()]),
            false,
            Default::default(),
        )
        .await
        .unwrap();
    assert_eq!(retried.items.len(), 1);
    assert_eq!(record(&unknown).lookup_attempts, Some(2));
    assert!(!record(&unknown).source_lookup.unwrap().automatic);
    api.shutdown_downloads().await.unwrap();
}

/// Offline is deferred with a retry time, never recorded as not found.
#[tokio::test]
async fn background_lookup_defers_when_the_hub_is_unreachable() {
    use crate::api::source_lookup::{run_pass, SourceLookupService};
    use crate::models::BackgroundLookupState;

    // A port with nothing listening.
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(url)).await;
    let primary = api.try_primary().unwrap();
    let library = primary.model_library.clone();
    let client = primary.hf_client.clone().unwrap();
    let dir = imported_record(
        &library,
        "llm/imported/offline",
        "model.gguf",
        WEIGHTS,
        &weights(),
    )
    .await;

    let service = SourceLookupService::new();
    run_pass(&service, &library, &client, &lookup_timing()).await;

    let metadata = library.load_metadata(&dir).unwrap().unwrap();
    assert!(metadata.source_lookup.is_none(), "offline is not an answer");
    assert_eq!(metadata.pending_online_lookup, Some(true));
    let status = service.status();
    let model = status
        .models
        .iter()
        .find(|model| model.model_id == "llm/imported/offline")
        .unwrap();
    assert_eq!(model.state, BackgroundLookupState::Deferred);
    assert!(model.retry_at.is_some());
    assert_eq!(status.counts.deferred, 1);

    // Not retried before its retry time.
    run_pass(&service, &library, &client, &lookup_timing()).await;
    let attempts = library
        .load_metadata(&dir)
        .unwrap()
        .unwrap()
        .lookup_attempts;
    assert_eq!(attempts, metadata.lookup_attempts);

    // Once a user answers the record, its pending retry is forgotten.
    library
        .update_metadata(&dir, |metadata| {
            metadata.source_lookup = Some(crate::models::SourceLookupRecord {
                state: crate::models::SourceLookupState::NeedsConfirmation,
                at: chrono::Utc::now().to_rfc3339(),
                reason: "answered by the user".into(),
                candidates: Vec::new(),
                automatic: false,
            });
        })
        .await
        .unwrap();
    library.index_model_dir(&dir).await.unwrap();
    run_pass(&service, &library, &client, &lookup_timing()).await;
    assert_eq!(service.status().counts.deferred, 0);
    assert!(service.status().models.is_empty());
    api.shutdown_downloads().await.unwrap();
}

/// A held library write lock makes the lookup wait, not skip the record.
#[tokio::test]
async fn background_lookup_waits_for_the_metadata_write_lock() {
    use crate::api::source_lookup::{run_pass, SourceLookupService};
    use crate::models::SourceLookupState;

    let hub = fixture_hub().await;
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.url.clone())).await;
    let primary = api.try_primary().unwrap();
    let library = primary.model_library.clone();
    let client = primary.hf_client.clone().unwrap();
    let dir = imported_record(
        &library,
        "llm/imported/locked",
        "model.gguf",
        WEIGHTS,
        &weights(),
    )
    .await;

    let guard = library.hold_metadata_write_lock_for_test().await;
    let service = SourceLookupService::new();
    let pass = {
        let (service, library, client) = (service.clone(), library.clone(), client.clone());
        tokio::spawn(async move { run_pass(&service, &library, &client, &lookup_timing()).await })
    };
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!pass.is_finished(), "the lookup waits for the lock");
    assert!(library
        .load_metadata(&dir)
        .unwrap()
        .unwrap()
        .source_lookup
        .is_none());
    drop(guard);
    tokio::time::timeout(Duration::from_secs(10), pass)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        library
            .load_metadata(&dir)
            .unwrap()
            .unwrap()
            .source_lookup
            .unwrap()
            .state,
        SourceLookupState::Applied
    );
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
    // Optional: the repository the user names, for packages whose names
    // search cannot find. It only nominates; the bytes still decide.
    let claim = std::env::var("PUMAS_LIVE_CLAIM").ok();
    std::fs::create_dir(&scratch).expect("PUMAS_LIVE_SCRATCH must be a new directory");
    // A large package on a slow link can take hours; the operator sets it.
    let limit = Duration::from_secs(
        std::env::var("PUMAS_LIVE_WAIT_SECS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(3600),
    );

    let importer = recovery_api_fixture(&scratch.join("import"), None).await;
    let plan = importer
        .plan_model_import(vec![ModelImportPlanItem {
            path: source.clone(),
            repo_id: claim.clone(),
            paths: Vec::new(),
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
            paths: Vec::new(),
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
async fn a_local_companion_is_used_only_when_its_bytes_match() {
    let temp = tempfile::TempDir::new().unwrap();
    let card = temp.path().join("README.md");
    std::fs::write(&card, b"card bytes").unwrap();
    let identification = SourceIdentification {
        status: SourceIdentificationStatus::Confirmed,
        source: None,
        candidates: Vec::new(),
        local_files: vec![crate::models::LocalSourceFile {
            path: card.display().to_string(),
            original_name: "README.md".into(),
            size: 10,
            sha256: None,
            weight: false,
        }],
        embedded_metadata: Default::default(),
        reasons: Vec::new(),
        incomplete: false,
    };
    let lfs = |sha256: &str| crate::model_library::SelectedDownloadFile {
        filename: "README.md".into(),
        size: Some(10),
        sha256: Some(sha256.into()),

        git_oid: None,
    };
    let published = hex::encode(Sha256::digest(b"card bytes"));
    let copy = verified_local_copy(&identification, "README.md", &lfs(&published), None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(copy.path, card.display().to_string());
    assert_eq!(copy.verification, PlannedFileVerification::LfsSha256);
    assert!(
        verified_local_copy(&identification, "README.md", &lfs(&"0".repeat(64)), None)
            .await
            .unwrap()
            .is_none()
    );

    // A file published outside LFS matches by size and Git blob id, and its
    // SHA-256 is computed from the matching local bytes.
    let regular = crate::model_library::SelectedDownloadFile {
        filename: "README.md".into(),
        size: None,
        sha256: None,

        git_oid: None,
    };
    let published_blob = crate::model_library::RegularFileInfo {
        filename: "README.md".into(),
        size: 10,
        git_oid: git_blob_oid(b"card bytes"),
    };
    let copy = verified_local_copy(
        &identification,
        "README.md",
        &regular,
        Some(&published_blob),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(copy.verification, PlannedFileVerification::GitBlobOid);
    assert_eq!(copy.sha256, published);
    let other_blob = crate::model_library::RegularFileInfo {
        git_oid: git_blob_oid(b"card BYTES"),
        ..published_blob
    };
    assert!(
        verified_local_copy(&identification, "README.md", &regular, Some(&other_blob))
            .await
            .unwrap()
            .is_none()
    );
}

#[test]
fn recorded_lookups_list_each_records_answer_and_skip_the_rest() {
    use crate::models::SourceLookupState;
    let record = |id: &str, metadata: serde_json::Value| crate::ModelRecord {
        id: id.into(),
        path: String::new(),
        cleaned_name: String::new(),
        official_name: String::new(),
        model_type: String::new(),
        tags: Vec::new(),
        hashes: HashMap::new(),
        metadata,
        updated_at: String::new(),
    };
    let listed = recorded_lookups(vec![
        record(
            "llm/acme/ambiguous",
            serde_json::json!({"source_lookup": {
                "state": "needs_confirmation", "at": "2026-12-01T00:00:00Z",
                "reason": "two repositories publish these bytes",
                "candidates": ["acme/a", "acme/b"], "automatic": true}}),
        ),
        record("llm/acme/unlooked", serde_json::json!({})),
        record(
            "llm/acme/garbled",
            serde_json::json!({"source_lookup": {"state": "maybe"}}),
        ),
        record(
            "llm/acme/missing",
            serde_json::json!({"source_lookup": {
                "state": "lookup_not_found", "at": "2026-12-01T00:00:00Z",
                "reason": "no repository publishes these bytes", "automatic": false}}),
        ),
    ]);
    assert_eq!(
        listed
            .iter()
            .map(|item| (item.model_id.as_str(), item.lookup.state))
            .collect::<Vec<_>>(),
        vec![
            ("llm/acme/ambiguous", SourceLookupState::NeedsConfirmation),
            ("llm/acme/missing", SourceLookupState::LookupNotFound),
        ]
    );
    assert_eq!(listed[0].lookup.candidates, vec!["acme/a", "acme/b"]);
}

// ---------------------------------------------------------------------
// Copied and in-place imports, and refetches, classified as a download of
// the repository they name: through the API and IPC entry points.
// ---------------------------------------------------------------------

const IMAGE_TO_3D: &str = "acme/trellis-gguf";

/// A GGUF whose architecture no rule knows: only its repository's task tag
/// says what it is.
fn trellis_weights() -> Vec<u8> {
    crate::model_library::test_gguf_with_string_keys(
        &[
            ("general.architecture", "trellis2"),
            ("general.type", "model"),
        ],
        4096,
    )
}

async fn image_to_3d_hub() -> FixtureHub {
    fixture_hub_with(
        IMAGE_TO_3D,
        "image-to-3d",
        vec![hub_file("trellis.gguf", &trellis_weights(), true)],
    )
    .await
}

/// A folder outside the library holding `bytes` as `name`.
fn source_folder(root: &std::path::Path, folder: &str, name: &str, bytes: &[u8]) -> String {
    let dir = root.join("sources").join(folder);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(name), bytes).unwrap();
    dir.display().to_string()
}

fn copy_spec(
    path: &str,
    name: &str,
    repo_id: Option<&str>,
) -> crate::model_library::ModelImportSpec {
    crate::model_library::ModelImportSpec {
        path: path.into(),
        family: "trellis2".into(),
        official_name: name.into(),
        repo_id: repo_id.map(str::to_string),
        model_type: None,
        subtype: None,
        tags: None,
        security_acknowledged: Some(true),
    }
}

fn record_of(library: &ModelLibrary, model_id: &str) -> ModelMetadata {
    library
        .load_metadata(&library.library_root().join(model_id))
        .unwrap()
        .unwrap()
}

/// The classification an image-to-3D repository gives its files.
fn assert_image_to_3d(record: &ModelMetadata) {
    assert_eq!(
        record.model_type.as_deref(),
        Some("diffusion"),
        "{record:#?}"
    );
    assert_eq!(record.pipeline_tag.as_deref(), Some("image-to-3d"));
    assert_eq!(record.task_type_primary.as_deref(), Some("image-to-3d"));
    assert_eq!(record.input_modalities, Some(vec!["image".to_string()]));
    assert_eq!(record.output_modalities, Some(vec!["3d".to_string()]));
    assert_eq!(
        record
            .huggingface_evidence
            .as_ref()
            .and_then(|evidence| evidence.pipeline_tag.as_deref()),
        Some("image-to-3d")
    );
    assert_eq!(record.pending_online_lookup, Some(false));
}

async fn ipc(api: &PumasApi, method: &str, params: serde_json::Value) -> serde_json::Value {
    crate::ipc::server::IpcDispatch::dispatch(api.try_primary().unwrap().as_ref(), method, params)
        .await
        .unwrap()
}

#[tokio::test]
async fn copied_imports_that_name_their_repository_are_classified_from_it() {
    let hub = image_to_3d_hub().await;
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.url.clone())).await;
    let library = api.try_primary().unwrap().model_library.clone();
    let bytes = trellis_weights();

    // The API.
    let folder = source_folder(root.path(), "api", "trellis.gguf", &bytes);
    let result = api
        .import_model(&copy_spec(&folder, "via-api", Some(IMAGE_TO_3D)))
        .await
        .unwrap();
    assert!(result.success, "{result:?}");
    let model_id = result.model_id.unwrap();
    assert!(model_id.starts_with("diffusion/"), "{model_id}");
    let record = record_of(&library, &model_id);
    assert_image_to_3d(&record);
    assert_eq!(record.license_status.as_deref(), Some("apache-2.0"));
    assert!(record.download_url.is_some());

    // IPC.
    let folder = source_folder(root.path(), "ipc", "trellis.gguf", &bytes);
    let result = ipc(
        &api,
        "import_model",
        serde_json::json!({"spec": copy_spec(&folder, "via-ipc", Some(IMAGE_TO_3D))}),
    )
    .await;
    assert_eq!(result["success"], true, "{result}");
    assert_image_to_3d(&record_of(&library, result["model_id"].as_str().unwrap()));

    // A batch over the API and over IPC: each file of one repository is
    // classified from it, and the repository is read once per batch.
    let before = hub.transfers(MODEL_INFO);
    let specs = (0..3)
        .map(|index| {
            let folder = source_folder(
                root.path(),
                &format!("batch-{index}"),
                "trellis.gguf",
                &bytes,
            );
            copy_spec(&folder, &format!("batch-{index}"), Some(IMAGE_TO_3D))
        })
        .collect::<Vec<_>>();
    let results = api.import_models_batch(specs).await;
    let batch_reads = hub.transfers(MODEL_INFO) - before;
    assert!(
        batch_reads <= 2,
        "one lookup per repository, not per file: {batch_reads}"
    );
    for result in &results {
        assert!(result.success, "{result:?}");
        assert_image_to_3d(&record_of(&library, result.model_id.as_deref().unwrap()));
    }
    let specs = (0..2)
        .map(|index| {
            let folder = source_folder(
                root.path(),
                &format!("ipc-batch-{index}"),
                "trellis.gguf",
                &bytes,
            );
            copy_spec(&folder, &format!("ipc-batch-{index}"), Some(IMAGE_TO_3D))
        })
        .collect::<Vec<_>>();
    let results = ipc(
        &api,
        "import_models_batch",
        serde_json::json!({"specs": specs}),
    )
    .await;
    for result in results.as_array().unwrap() {
        assert_eq!(result["success"], true, "{result}");
        assert_image_to_3d(&record_of(&library, result["model_id"].as_str().unwrap()));
    }
    api.shutdown_downloads().await.unwrap();
}

#[tokio::test]
async fn an_unreadable_repository_imports_from_the_files_and_says_why() {
    // A port with nothing listening.
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(url)).await;
    let library = api.try_primary().unwrap().model_library.clone();
    let folder = source_folder(root.path(), "offline", "trellis.gguf", &trellis_weights());

    let result = api
        .import_model(&copy_spec(&folder, "offline", Some(IMAGE_TO_3D)))
        .await
        .unwrap();
    assert!(result.success, "{result:?}");
    let record = record_of(&library, result.model_id.as_deref().unwrap());
    // Classified from its files alone, marked for the online lookup, with
    // the reason recorded.
    assert_eq!(record.pipeline_tag, None);
    assert_eq!(record.pending_online_lookup, Some(true));
    assert_eq!(record.metadata_needs_review, Some(true));
    assert!(
        record.review_reasons.as_ref().is_some_and(|reasons| {
            reasons.iter().any(|reason| {
                reason.starts_with("source-declarations-unavailable: acme/trellis-gguf")
            })
        }),
        "{:?}",
        record.review_reasons
    );
    api.shutdown_downloads().await.unwrap();
}

#[tokio::test]
async fn in_place_imports_that_name_their_repository_are_classified_from_it() {
    let hub = image_to_3d_hub().await;
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.url.clone())).await;
    let library = api.try_primary().unwrap().model_library.clone();
    let spec = |model_id: &str| {
        let dir = library.library_root().join(model_id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("trellis.gguf"), trellis_weights()).unwrap();
        crate::model_library::InPlaceImportSpec {
            model_dir: dir,
            official_name: model_id.rsplit('/').next().unwrap().into(),
            family: "trellis2".into(),
            model_type: None,
            repo_id: Some(IMAGE_TO_3D.into()),
            download_request: None,
            known_sha256: None,
            compute_hashes: false,
            expected_files: None,
            pipeline_tag: None,
            huggingface_evidence: None,
            release_date: None,
            download_url: None,
            model_card_json: None,
            license_status: None,
            source_unavailable: None,
        }
    };

    let result = api
        .import_model_in_place(&spec("diffusion/trellis2/in-place-api"))
        .await
        .unwrap();
    assert!(result.success, "{result:?}");
    assert_image_to_3d(&record_of(&library, "diffusion/trellis2/in-place-api"));

    let result = ipc(
        &api,
        "import_model_in_place",
        serde_json::json!({"spec": spec("diffusion/trellis2/in-place-ipc")}),
    )
    .await;
    assert_eq!(result["success"], true, "{result}");
    assert_image_to_3d(&record_of(&library, "diffusion/trellis2/in-place-ipc"));
    api.shutdown_downloads().await.unwrap();
}

/// Copy `bytes` in without naming a repository, then record the repository
/// as a v0.8.0 copy import recorded it. Returns the model ID.
async fn copied_without_repository(
    api: &PumasApi,
    root: &std::path::Path,
    name: &str,
    bytes: &[u8],
    repo_id: &str,
    beside: &[(&str, &[u8])],
) -> String {
    let library = api.try_primary().unwrap().model_library.clone();
    let folder = source_folder(root, name, "model.gguf", bytes);
    for (file, contents) in beside {
        std::fs::write(std::path::Path::new(&folder).join(file), contents).unwrap();
    }
    let result = api
        .import_model(&copy_spec(&folder, name, None))
        .await
        .unwrap();
    assert!(result.success, "{result:?}");
    let model_id = result.model_id.unwrap();
    let dir = library.library_root().join(&model_id);
    let repo_id = repo_id.to_string();
    library
        .update_metadata(&dir, move |metadata| metadata.repo_id = Some(repo_id))
        .await
        .unwrap();
    library.index_model_dir(&dir).await.unwrap();
    model_id
}

#[tokio::test]
async fn a_refetch_on_weak_evidence_keeps_the_category_and_asks_a_person() {
    let hub = image_to_3d_hub().await;
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.url.clone())).await;
    let library = api.try_primary().unwrap().model_library.clone();
    let model_id = copied_without_repository(
        &api,
        root.path(),
        "weak",
        &trellis_weights(),
        IMAGE_TO_3D,
        &[],
    )
    .await;
    let recorded = record_of(&library, &model_id).model_type;
    assert_ne!(recorded.as_deref(), Some("diffusion"));

    let refetched = api.refetch_metadata_from_hf(&model_id).await.unwrap();
    // Only the task tag says diffusion: the category is kept, and a person
    // is asked to choose it.
    assert_eq!(refetched.model_type, recorded);
    assert_eq!(refetched.pipeline_tag.as_deref(), Some("image-to-3d"));
    assert_eq!(refetched.task_type_primary.as_deref(), Some("image-to-3d"));
    assert_eq!(refetched.pending_online_lookup, Some(false));
    assert_eq!(refetched.match_source.as_deref(), Some("hf"));
    assert_eq!(refetched.metadata_needs_review, Some(true));
    assert!(
        refetched
            .review_reasons
            .as_ref()
            .is_some_and(|reasons| reasons
                .iter()
                .any(|reason| reason.starts_with("needs-confirmation:")
                    && reason.contains("set_model_category"))),
        "{:?}",
        refetched.review_reasons
    );
    assert!(
        library.library_root().join(&model_id).is_dir(),
        "nothing moves"
    );

    // A person's choice settles it: the request for one is gone, and a
    // later refetch keeps the choice and asks again for nothing.
    library
        .set_model_category(&model_id, Some(crate::model_library::ModelType::Diffusion))
        .await
        .unwrap();
    let asks_for_a_choice = |record: &ModelMetadata| {
        record.review_reasons.as_ref().is_some_and(|reasons| {
            reasons
                .iter()
                .any(|reason| reason.starts_with("needs-confirmation:"))
        })
    };
    let chosen = record_of(&library, &model_id);
    assert!(!asks_for_a_choice(&chosen), "{:?}", chosen.review_reasons);
    assert_eq!(
        chosen.metadata_needs_review,
        Some(
            chosen
                .review_reasons
                .as_ref()
                .is_some_and(|reasons| !reasons.is_empty())
        )
    );
    let refetched = api.refetch_metadata_from_hf(&model_id).await.unwrap();
    assert_eq!(refetched.model_type.as_deref(), Some("diffusion"));
    assert!(
        !asks_for_a_choice(&refetched),
        "{:?}",
        refetched.review_reasons
    );
    api.shutdown_downloads().await.unwrap();
}

#[tokio::test]
async fn a_refetch_on_strong_evidence_restates_the_category_but_never_a_persons_choice() {
    // A declared causal-LM architecture is strong evidence for llm.
    let hub = fixture_hub().await;
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.url.clone())).await;
    let library = api.try_primary().unwrap().model_library.clone();
    let model_id = copied_without_repository(
        &api,
        root.path(),
        "strong",
        &weights(),
        REPO,
        &[(
            "config.json",
            br#"{"architectures": ["LlamaForCausalLM"], "model_type": "llama"}"#,
        )],
    )
    .await;
    let dir = library.library_root().join(&model_id);
    // A record that says audio on a fallback.
    library
        .update_metadata(&dir, |metadata| {
            metadata.model_type = Some("audio".into());
            metadata.model_type_resolution_source = Some("model-type-file-signature".into());
        })
        .await
        .unwrap();
    library.index_model_dir(&dir).await.unwrap();

    let refetched = api.refetch_metadata_from_hf(&model_id).await.unwrap();
    assert_eq!(
        refetched.model_type.as_deref(),
        Some("llm"),
        "{refetched:#?}"
    );
    assert!(!crate::model_library::is_weak_category_source(
        refetched.model_type_resolution_source.as_deref()
    ));
    assert_eq!(refetched.pipeline_tag.as_deref(), Some("text-generation"));
    assert_eq!(
        refetched.task_type_primary.as_deref(),
        Some("text-generation")
    );

    // A person's choice survives a refetch, however strong the files' facts.
    library
        .set_model_category(&model_id, Some(crate::model_library::ModelType::Audio))
        .await
        .unwrap();
    let refetched = api.refetch_metadata_from_hf(&model_id).await.unwrap();
    assert_eq!(refetched.model_type.as_deref(), Some("audio"));
    api.shutdown_downloads().await.unwrap();
}

#[tokio::test]
async fn a_refetch_that_cannot_record_leaves_the_record_as_it_was() {
    let hub = image_to_3d_hub().await;
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.url.clone())).await;
    let library = api.try_primary().unwrap().model_library.clone();
    let model_id = copied_without_repository(
        &api,
        root.path(),
        "closed",
        &trellis_weights(),
        IMAGE_TO_3D,
        &[],
    )
    .await;
    let before = record_of(&library, &model_id);
    assert_eq!(before.pending_online_lookup, Some(true));

    // The owner of library tasks refuses new work (as at shutdown).
    library.mutation_authority().unwrap().tasks().close();
    let error = api.refetch_metadata_from_hf(&model_id).await.unwrap_err();
    assert!(!error.to_string().is_empty());
    // One write or none: the record is not marked looked up without its
    // declarations.
    let after = record_of(&library, &model_id);
    assert_eq!(after.pending_online_lookup, Some(true));
    assert_eq!(after.pipeline_tag, None);
    assert_eq!(after.match_source, before.match_source);
}

#[tokio::test]
async fn a_repository_without_a_pipeline_tag_is_classified_from_its_listing() {
    // No pipeline_tag; the listing's tags say text-to-speech.
    let hub = fixture_hub_listing(
        "acme/tts-gguf",
        None,
        &["text-to-speech"],
        vec![hub_file("trellis.gguf", &trellis_weights(), true)],
    )
    .await;
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.url.clone())).await;
    let library = api.try_primary().unwrap().model_library.clone();
    let folder = source_folder(root.path(), "tts", "voice.gguf", &trellis_weights());
    let result = api
        .import_model(&copy_spec(&folder, "tts", Some("acme/tts-gguf")))
        .await
        .unwrap();
    assert!(result.success, "{result:?}");
    let record = record_of(&library, result.model_id.as_deref().unwrap());
    assert_eq!(record.pipeline_tag.as_deref(), Some("text-to-speech"));
    assert_eq!(record.task_type_primary.as_deref(), Some("text-to-speech"));
    assert_eq!(record.model_type.as_deref(), Some("audio"), "{record:#?}");
    assert_eq!(record.pending_online_lookup, Some(false));
    api.shutdown_downloads().await.unwrap();
}

#[tokio::test]
async fn an_in_place_import_with_the_hub_offline_records_why_in_its_own_write() {
    // A port with nothing listening.
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(url)).await;
    let library = api.try_primary().unwrap().model_library.clone();
    let model_id = "unknown/trellis2/offline-in-place";
    let dir = library.library_root().join(model_id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("trellis.gguf"), trellis_weights()).unwrap();
    // Every record write is observed: the reason must be in the first.
    let writes = Arc::new(std::sync::Mutex::new(Vec::new()));
    let observed = writes.clone();
    let observed_dir = dir.clone();
    library.set_metadata_write_notifier(Some(Arc::new(move |path: std::path::PathBuf| {
        if path.starts_with(&observed_dir) {
            let file = if path.is_dir() {
                path.join("metadata.json")
            } else {
                path
            };
            let record: Option<ModelMetadata> = std::fs::read(file)
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok());
            observed.lock().unwrap().push(record);
        }
    })));

    let result = api
        .import_model_in_place(&crate::model_library::InPlaceImportSpec {
            model_dir: dir.clone(),
            official_name: "offline-in-place".into(),
            family: "trellis2".into(),
            model_type: None,
            repo_id: Some(IMAGE_TO_3D.into()),
            download_request: None,
            known_sha256: None,
            compute_hashes: false,
            expected_files: None,
            pipeline_tag: None,
            huggingface_evidence: None,
            release_date: None,
            download_url: None,
            model_card_json: None,
            license_status: None,
            source_unavailable: None,
        })
        .await
        .unwrap();
    assert!(result.success, "{result:?}");
    library.set_metadata_write_notifier(None);
    let record = record_of(&library, model_id);
    let says_why = |record: &ModelMetadata| {
        record.review_reasons.as_ref().is_some_and(|reasons| {
            reasons.iter().any(|reason| {
                reason.starts_with("source-declarations-unavailable: acme/trellis-gguf")
            })
        })
    };
    assert!(says_why(&record), "{:?}", record.review_reasons);
    assert_eq!(record.metadata_needs_review, Some(true));
    assert_eq!(record.pipeline_tag, None);
    let writes = writes.lock().unwrap().clone();
    assert!(
        writes.iter().flatten().all(says_why),
        "every write of the record carries the reason: {} writes",
        writes.len()
    );
    api.shutdown_downloads().await.unwrap();
}

// ---------------------------------------------------------------------
// A2b: a truncated local file is completed by resuming, not refetching.
// ---------------------------------------------------------------------

/// A local copy of `prefix` under the published weight file's name, planned
/// and started as an import of [`REPO`] (claimed), with consent to fetch.
async fn import_truncated(
    hub: &FixtureHub,
    prefix: &[u8],
) -> (
    PumasApi,
    tempfile::TempDir,
    tempfile::TempDir,
    std::path::PathBuf,
    ModelImportPlan,
    SourceImportStarted,
) {
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.url.clone())).await;
    let source_dir = tempfile::TempDir::new().unwrap();
    let local = source_dir.path().join(WEIGHTS);
    std::fs::write(&local, prefix).unwrap();
    let plan = api
        .plan_model_import(vec![ModelImportPlanItem {
            path: local.display().to_string(),
            repo_id: Some(REPO.into()),
            paths: Vec::new(),
        }])
        .await
        .unwrap()
        .remove(0);
    let started = api
        .start_source_import(SourceImportRequest {
            path: local.display().to_string(),
            repo_id: REPO.into(),
            revision: Some(COMMIT.into()),
            fetch_missing: true,
            paths: Vec::new(),
        })
        .await
        .unwrap_or_else(|error| panic!("{error}: {plan:#?}"));
    (api, root, source_dir, local, plan, started)
}

#[tokio::test]
async fn a_truncated_local_file_is_completed_by_resuming_it() {
    let hub = fixture_hub().await;
    let published = weights();
    let prefix = published[..published.len() / 2].to_vec();
    let (api, _root, _source, local, plan, started) = import_truncated(&hub, &prefix).await;

    // The plan resumes the file: the bytes on disk are reused, only the rest
    // is fetched, and consent covers only that rest.
    let package = plan.package.clone().unwrap();
    let truncated = package
        .files
        .iter()
        .find(|file| file.repo_path == WEIGHTS)
        .unwrap();
    assert_eq!(truncated.state, PlannedPackageFileState::Truncated);
    assert_eq!(truncated.reused_bytes, Some(prefix.len() as u64));
    assert_eq!(
        truncated.fetch_bytes,
        Some((published.len() - prefix.len()) as u64)
    );
    assert!(plan.requires_fetch_consent);
    assert_eq!(
        package.missing_bytes,
        Some((published.len() - prefix.len() + README.len()) as u64)
    );
    assert!(
        plan.reasons
            .iter()
            .any(|reason| reason.starts_with(&format!("{WEIGHTS}: "))
                && reason.contains("on disk reused")),
        "{:?}",
        plan.reasons
    );

    let imported = wait_for_model(&api, &started.download_id, &started.model_id).await;
    // Resumed from the local bytes: one ranged transfer, no whole one.
    assert_eq!(hub.transfers(&format!("{WEIGHTS}{RANGED}")), 1);
    assert_eq!(hub.transfers(WEIGHTS), 0);
    let library = api.try_primary().unwrap().model_library.clone();
    let dir = library.library_root().join(&started.model_id);
    assert_eq!(std::fs::read(dir.join(WEIGHTS)).unwrap(), published);
    assert_eq!(imported["repo_id"], serde_json::json!(REPO));
    // The original is never touched.
    assert_eq!(std::fs::read(&local).unwrap(), prefix);
    api.shutdown_downloads().await.unwrap();
}

#[tokio::test]
async fn a_truncated_file_whose_bytes_are_not_the_start_is_fetched_whole_with_a_reason() {
    let hub = fixture_hub().await;
    let published = weights();
    // As long as half the file, but other bytes.
    let wrong = vec![0x5a_u8; published.len() / 2];
    let (api, _root, _source, local, _plan, started) = import_truncated(&hub, &wrong).await;

    let imported = wait_for_model(&api, &started.download_id, &started.model_id).await;
    // Resumed, refused by the published SHA-256, then fetched whole.
    assert_eq!(hub.transfers(&format!("{WEIGHTS}{RANGED}")), 1);
    assert_eq!(hub.transfers(WEIGHTS), 1);
    let library = api.try_primary().unwrap().model_library.clone();
    let dir = library.library_root().join(&started.model_id);
    assert_eq!(std::fs::read(dir.join(WEIGHTS)).unwrap(), published);
    assert_eq!(imported["repo_id"], serde_json::json!(REPO));
    // The reason is a notice on the completed download, never an error,
    // and it is kept with the saved download.
    let progress = api
        .get_hf_download_progress(&started.download_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(progress.error, None);
    let says_why = |notices: &[String]| {
        notices.iter().any(|notice| {
            notice.contains(&format!(
                "bytes of {WEIGHTS} already on disk were not the start"
            )) && notice.contains("fetched whole")
        })
    };
    assert!(says_why(&progress.notices), "{:?}", progress.notices);
    // The original is never touched.
    assert_eq!(std::fs::read(&local).unwrap(), wrong);
    api.shutdown_downloads().await.unwrap();
}

#[tokio::test]
async fn a_truncated_file_is_planned_only_for_its_claimed_repository() {
    let hub = fixture_hub().await;
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.url.clone())).await;
    let source_dir = tempfile::TempDir::new().unwrap();
    let local = source_dir.path().join(WEIGHTS);
    let published = weights();
    std::fs::write(&local, &published[..published.len() / 2]).unwrap();
    // Without a claim, a truncated copy is a weak match: it needs a person
    // to choose the repository, and nothing is planned.
    let plan = api
        .plan_model_import(vec![ModelImportPlanItem {
            path: local.display().to_string(),
            repo_id: None,
            paths: Vec::new(),
        }])
        .await
        .unwrap()
        .remove(0);
    assert_eq!(
        plan.identification.status,
        SourceIdentificationStatus::NeedsConfirmation,
        "{plan:#?}"
    );
    assert!(plan.package.is_none());
    let refused = api
        .start_source_import(SourceImportRequest {
            path: local.display().to_string(),
            repo_id: "someone/else".into(),
            revision: None,
            fetch_missing: true,
            paths: Vec::new(),
        })
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("someone/else"), "{refused}");
    api.shutdown_downloads().await.unwrap();
}

#[tokio::test]
async fn a_truncated_import_that_fails_leaves_the_original_untouched() {
    // The Hub lists the weights but will not transfer them.
    let hub = fixture_hub_withholding(
        REPO,
        Some("text-generation"),
        &[],
        vec![
            hub_file(WEIGHTS, &weights(), true),
            hub_file("README.md", README, false),
        ],
        &[WEIGHTS],
    )
    .await;
    let published = weights();
    let prefix = published[..published.len() / 2].to_vec();
    let (api, _root, _source, local, _plan, started) = import_truncated(&hub, &prefix).await;
    let failed = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let progress = api
                .get_hf_download_progress(&started.download_id)
                .await
                .unwrap();
            if let Some(progress) =
                progress.filter(|progress| progress.status == DownloadStatus::Error)
            {
                break progress;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the import's download fails");
    assert!(failed.error.is_some());
    // The local file is exactly as it was, and no weight file was published.
    assert_eq!(std::fs::read(&local).unwrap(), prefix);
    let library = api.try_primary().unwrap().model_library.clone();
    assert!(!library
        .library_root()
        .join(&started.model_id)
        .join(WEIGHTS)
        .exists());
    api.shutdown_downloads().await.unwrap();
}

/// The notice is kept with the saved download: here the whole fetch after
/// a wrong prefix fails, so the download stays saved, in error, with the
/// notice beside its error.
#[tokio::test]
async fn a_download_notice_is_kept_with_the_saved_download() {
    let hub = fixture_hub_withholding(
        REPO,
        Some("text-generation"),
        &[],
        vec![
            hub_file(WEIGHTS, &weights(), true),
            hub_file("README.md", README, false),
        ],
        &[&format!("{WEIGHTS}{WHOLE}")],
    )
    .await;
    let wrong = vec![0x5a_u8; weights().len() / 2];
    let (api, _root, _source, _local, _plan, started) = import_truncated(&hub, &wrong).await;
    let failed = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let progress = api
                .get_hf_download_progress(&started.download_id)
                .await
                .unwrap();
            if let Some(progress) =
                progress.filter(|progress| progress.status == DownloadStatus::Error)
            {
                break progress;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the whole fetch is refused");
    let says_why = |notices: &[String]| {
        notices
            .iter()
            .any(|notice| notice.contains("were not the start of the published file"))
    };
    assert!(says_why(&failed.notices), "{:?}", failed.notices);
    assert!(failed.error.is_some());
    let saved = api
        .try_primary()
        .unwrap()
        .hf_client
        .as_ref()
        .unwrap()
        .persistence()
        .unwrap()
        .load_all()
        .into_iter()
        .find(|entry| entry.download_id == started.download_id)
        .expect("a failed download stays saved");
    assert!(says_why(&saved.notices), "{:?}", saved.notices);
    api.shutdown_downloads().await.unwrap();
}
