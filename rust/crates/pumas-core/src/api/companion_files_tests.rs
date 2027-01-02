//! Backfill against a loopback Hub: it fetches only missing non-weight files
//! at the recorded revision, verifies them, skips with reasons, resumes, and
//! leaves identity and weights untouched.

use super::*;
use crate::api::hf::tests::recovery_api_fixture;
use crate::models::{CompanionRevisionBinding, ModelHashes};
use sha1::Digest as _;
use std::collections::HashMap;
use std::sync::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[path = "card_media_tests.rs"]
mod card_media;
#[path = "companion_history_tests.rs"]
mod history;

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const LATEST: &str = "89abcdef0123456789abcdef0123456789abcdef";
const WEIGHTS: &[u8] = b"pretend safetensors weights";

type Routes = Arc<Mutex<HashMap<String, (u16, Vec<u8>)>>>;
/// Extra response headers per request path.
type Headers = Arc<Mutex<HashMap<String, Vec<(String, String)>>>>;
/// A request path the hub holds open: it signals arrival and answers only
/// after release.
type Hold = Arc<Mutex<Option<(String, Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>>;

struct Hub {
    base: String,
    routes: Routes,
    headers: Headers,
    requests: Arc<Mutex<Vec<String>>>,
    hold: Hold,
    task: tokio::task::JoinHandle<()>,
}

impl Hub {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let routes: Routes = Arc::default();
        let headers: Headers = Arc::default();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let hold: Hold = Arc::default();
        let (served_routes, served_headers, served_requests, served_hold) = (
            routes.clone(),
            headers.clone(),
            requests.clone(),
            hold.clone(),
        );
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = crate::test_http::accept(&listener).await else {
                    return;
                };
                let mut header = Vec::new();
                while !header.ends_with(b"\r\n\r\n") {
                    match socket.read_u8().await {
                        Ok(byte) => header.push(byte),
                        Err(_) => break,
                    }
                }
                // Read a request body too: closing a socket with unread bytes
                // can reset it before the answer arrives.
                let body_length = String::from_utf8_lossy(&header)
                    .lines()
                    .filter_map(|line| line.split_once(':'))
                    .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                    .and_then(|(_, length)| length.trim().parse().ok())
                    .unwrap_or(0_usize);
                let _ = socket.read_exact(&mut vec![0; body_length]).await;
                let line = String::from_utf8_lossy(&header)
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_string();
                let path = line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_string();
                served_requests.lock().unwrap().push(path.clone());
                let held = served_hold
                    .lock()
                    .unwrap()
                    .clone()
                    .filter(|(held, _, _)| *held == path);
                if let Some((_, arrived, release)) = held {
                    arrived.notify_one();
                    release.notified().await;
                }
                let (status, body) = served_routes
                    .lock()
                    .unwrap()
                    .get(&path)
                    .cloned()
                    .unwrap_or((404, b"not found".to_vec()));
                let reason = if status == 200 { "OK" } else { "Not Found" };
                let extra = served_headers
                    .lock()
                    .unwrap()
                    .get(&path)
                    .into_iter()
                    .flatten()
                    .map(|(name, value)| format!("{name}: {value}\r\n"))
                    .collect::<String>();
                let head = format!(
                    "HTTP/1.1 {status} {reason}\r\ncontent-length: {}\r\n{extra}connection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(&body).await;
            }
        });
        Self {
            base,
            routes,
            headers,
            requests,
            hold,
            task,
        }
    }

    /// Answer `path` with `status` and the Hub's error headers.
    fn refuse(&self, path: impl Into<String>, status: u16, headers: &[(&str, &str)]) {
        let path = path.into();
        self.headers.lock().unwrap().insert(
            path.clone(),
            headers
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
        );
        self.route(path, status, b"refused".to_vec());
    }

    /// Redirect `from` to `to`, as the Hub does for a renamed repository.
    fn redirect(&self, from: impl Into<String>, to: &str) {
        self.refuse(from, 307, &[("location", to)]);
    }

    /// Hold `path` open until the returned release is notified; the first
    /// notifier fires when the request arrives.
    fn hold(&self, path: String) -> (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>) {
        let arrived = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        *self.hold.lock().unwrap() = Some((path, arrived.clone(), release.clone()));
        (arrived, release)
    }

    fn route(&self, path: impl Into<String>, status: u16, body: impl Into<Vec<u8>>) {
        self.routes
            .lock()
            .unwrap()
            .insert(path.into(), (status, body.into()));
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }

    fn clear_requests(&self) {
        self.requests.lock().unwrap().clear();
    }

    /// Publish a repository tree and serve each file at `revision`.
    fn publish(
        &self,
        repo: &str,
        revision: &str,
        regular: &[(&str, &[u8])],
        lfs: &[(&str, &[u8])],
    ) {
        let mut entries = Vec::new();
        for (path, body) in regular {
            let mut hasher = sha1::Sha1::new();
            hasher.update(format!("blob {}\0", body.len()).as_bytes());
            hasher.update(body);
            entries.push(serde_json::json!({
                "type": "file",
                "path": path,
                "size": body.len(),
                "oid": hex::encode(hasher.finalize()),
            }));
            self.route(
                format!("/{repo}/resolve/{revision}/{path}"),
                200,
                body.to_vec(),
            );
        }
        for (path, body) in lfs {
            entries.push(serde_json::json!({
                "type": "file",
                "path": path,
                "size": body.len(),
                "oid": "1".repeat(40),
                "lfs": {"oid": sha256_hex(body), "size": body.len()},
            }));
            self.route(
                format!("/{repo}/resolve/{revision}/{path}"),
                200,
                body.to_vec(),
            );
        }
        self.route(
            format!("/api/models/{repo}/tree/{revision}?recursive=true"),
            200,
            serde_json::to_vec(&entries).unwrap(),
        );
        self.route(
            format!("/api/models/{repo}/revision/{revision}"),
            200,
            format!(r#"{{"modelId":"{repo}","sha":"{revision}"}}"#),
        );
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn model_card() -> &'static [u8] {
    b"---\nlicense: apache-2.0\n---\n# Model\n"
}

fn standard_repo(hub: &Hub, repo: &str, revision: &str) {
    hub.publish(
        repo,
        revision,
        &[
            (".gitattributes", b"*.safetensors filter=lfs\n"),
            ("README.md", model_card()),
            ("LICENSE", b"Apache License 2.0\n"),
            ("modeling_acme.py", b"class AcmeModel: pass\n"),
            (
                "config.json",
                br#"{"auto_map":{"AutoModel":"modeling_acme.AcmeModel"}}"#,
            ),
            ("other/README.md", b"# other variant\n"),
        ],
        &[
            ("model.safetensors", WEIGHTS),
            ("other/model.safetensors", b"another variant"),
        ],
    );
}

async fn install_model(
    api: &PumasApi,
    model_id: &str,
    repo_id: Option<&str>,
    revision: Option<&str>,
    weight_sha256: Option<String>,
) -> PathBuf {
    let library = &api.primary().model_library;
    let model_dir = library.library_root().join(model_id);
    std::fs::create_dir_all(&model_dir).unwrap();
    std::fs::write(model_dir.join("model.safetensors"), WEIGHTS).unwrap();
    std::fs::write(
        model_dir.join("config.json"),
        br#"{"auto_map":{"AutoModel":"modeling_acme.AcmeModel"}}"#,
    )
    .unwrap();
    let metadata = ModelMetadata {
        model_id: Some(model_id.into()),
        family: Some("acme".into()),
        model_type: Some("llm".into()),
        cleaned_name: Some("model".into()),
        official_name: Some("Model".into()),
        repo_id: repo_id.map(str::to_string),
        upstream_revision: revision.map(str::to_string),
        selected_artifact_id: Some(format!(
            "{}__files_abc__revision_{COMMIT}",
            model_id.replace('/', "--")
        )),
        selected_artifact_files: Some(vec!["config.json".into(), "model.safetensors".into()]),
        expected_files: Some(vec!["config.json".into(), "model.safetensors".into()]),
        hashes: weight_sha256.map(|sha256| ModelHashes {
            sha256: Some(sha256),
            ..Default::default()
        }),
        ..Default::default()
    };
    library.save_metadata(&model_dir, &metadata).await.unwrap();
    library.index_model_dir(&model_dir).await.unwrap();
    model_dir
}

fn file_requests(hub: &Hub) -> Vec<String> {
    hub.requests()
        .into_iter()
        .filter(|path| path.contains("/resolve/"))
        .collect()
}

fn paths(report: &CompanionBackfillModelReport) -> Vec<&str> {
    report.files.iter().map(|file| file.path.as_str()).collect()
}

#[tokio::test]
async fn backfill_fetches_only_missing_in_scope_companions_at_the_recorded_commit() {
    let hub = Hub::start().await;
    standard_repo(&hub, "acme/model", COMMIT);
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.base.clone())).await;
    let model_dir = install_model(
        &api,
        "llm/acme/model",
        Some("acme/model"),
        Some(COMMIT),
        None,
    )
    .await;
    let before = api
        .primary()
        .model_library
        .load_metadata(&model_dir)
        .unwrap()
        .unwrap();

    let dry = api
        .backfill_model_companion_files("llm/acme/model", true)
        .await
        .unwrap();
    let planned = &dry.models[0];
    assert_eq!(planned.outcome, CompanionBackfillOutcome::Planned);
    assert_eq!(planned.revision.as_deref(), Some(COMMIT));
    assert_eq!(
        planned.revision_binding,
        Some(CompanionRevisionBinding::RecordedCommit)
    );
    assert_eq!(paths(planned), ["LICENSE", "README.md", "modeling_acme.py"]);
    assert_eq!(dry.file_count, 3);
    // Only the card and license are read, for the metadata they determine.
    assert_eq!(
        file_requests(&hub),
        [
            format!("/acme/model/resolve/{COMMIT}/LICENSE"),
            format!("/acme/model/resolve/{COMMIT}/README.md"),
        ],
        "a dry run reads only the files whose content the metadata records"
    );
    assert!(
        !model_dir.join("README.md").exists(),
        "a dry run stores nothing"
    );
    assert_eq!(staging_dirs(&api), 0);
    hub.clear_requests();

    let fetched = api
        .backfill_model_companion_files("llm/acme/model", false)
        .await
        .unwrap();
    let fetched = &fetched.models[0];
    assert_eq!(
        fetched.outcome,
        CompanionBackfillOutcome::Fetched,
        "{fetched:?}"
    );
    assert_eq!(paths(fetched), ["LICENSE", "README.md", "modeling_acme.py"]);
    let requested = file_requests(&hub);
    assert!(requested
        .iter()
        .all(|path| path.contains(&format!("/resolve/{COMMIT}/"))));
    assert!(!requested.iter().any(|path| path.ends_with(".safetensors")));
    assert!(!requested.iter().any(|path| path.contains("other/")));
    assert_eq!(
        std::fs::read(model_dir.join("README.md")).unwrap(),
        model_card()
    );
    assert_eq!(
        std::fs::read(model_dir.join("model.safetensors")).unwrap(),
        WEIGHTS
    );
    assert!(!model_dir.join(".gitattributes").exists());

    let after = api
        .primary()
        .model_library
        .load_metadata(&model_dir)
        .unwrap()
        .unwrap();
    let card = after.model_card_artifact.clone().unwrap();
    assert_eq!(card.path.as_deref(), Some("README.md"));
    assert_eq!(
        card.sha256.as_deref(),
        Some(sha256_hex(model_card()).as_str())
    );
    assert_eq!(
        card.source_url.as_deref(),
        Some(format!("https://huggingface.co/acme/model/blob/{COMMIT}/README.md").as_str())
    );
    assert_eq!(
        after.license_artifact.unwrap().path.as_deref(),
        Some("LICENSE")
    );
    assert_eq!(
        after.custom_code_sources.as_deref(),
        Some(&["modeling_acme.py".to_string()][..])
    );
    assert_eq!(after.requires_custom_code, Some(true));
    assert_eq!(after.selected_artifact_id, before.selected_artifact_id);
    assert_eq!(
        after.selected_artifact_files,
        before.selected_artifact_files
    );
    assert_eq!(after.expected_files, before.expected_files);
    assert_eq!(after.upstream_revision, before.upstream_revision);
    assert!(model_dir.exists(), "the model directory is not renamed");

    let documents = api.get_model_documents("llm/acme/model").await.unwrap();
    assert_eq!(
        documents.model_card.unwrap().content.as_bytes(),
        model_card()
    );
    assert_eq!(documents.licenses[0].path, "LICENSE");
    assert_eq!(documents.code_files[0].path, "modeling_acme.py");
    assert!(documents.requires_custom_code);
    assert!(documents.backfill_available);

    hub.clear_requests();
    let again = api
        .backfill_model_companion_files("llm/acme/model", false)
        .await
        .unwrap();
    assert_eq!(again.models[0].outcome, CompanionBackfillOutcome::UpToDate);
    assert!(file_requests(&hub).is_empty());
}

#[tokio::test]
async fn a_markdown_license_shows_its_own_images() {
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), None).await;
    let model_dir = install_model(&api, "llm/acme/model", None, None, None).await;
    let png = b"\x89PNG\r\n\x1a\nseal";
    std::fs::write(model_dir.join("seal.png"), png).unwrap();
    std::fs::write(model_dir.join("README.md"), "# Card\n").unwrap();
    std::fs::write(
        model_dir.join("LICENSE.md"),
        "# Terms\n\n![Seal](seal.png)\n",
    )
    .unwrap();

    let documents = api.get_model_documents("llm/acme/model").await.unwrap();
    let asset = &documents.licenses[0].assets[0];
    let opened = api
        .open_model_card_asset("llm/acme/model", &asset.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(opened.read(), png);
}

#[tokio::test]
async fn front_matter_at_its_limit_can_be_read_back_from_a_response() {
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), None).await;
    let model_dir = install_model(&api, "llm/acme/model", None, None, None).await;
    // The mapping and 99 lists make the 100 levels front matter may have.
    let card = format!("---\na: {}x{}\n---\n", "[".repeat(99), "]".repeat(99));
    std::fs::write(model_dir.join("README.md"), card).unwrap();
    let documents = api.get_model_documents("llm/acme/model").await.unwrap();
    assert!(documents
        .model_card
        .as_ref()
        .unwrap()
        .front_matter
        .is_some());
    let response = serde_json::json!({"jsonrpc": "2.0", "id": 1, "result": documents});
    serde_json::from_str::<serde_json::Value>(&response.to_string()).unwrap();
}

#[tokio::test]
async fn backfill_skips_with_reasons() {
    let hub = Hub::start().await;
    standard_repo(&hub, "acme/model", COMMIT);
    // `main` now points at a commit whose weights differ from the stored ones.
    hub.route(
        "/api/models/acme/model/revision/main",
        200,
        format!(r#"{{"modelId":"acme/model","sha":"{LATEST}"}}"#),
    );
    hub.publish(
        "acme/model",
        LATEST,
        &[("README.md", model_card())],
        &[("model.safetensors", b"retrained weights, same name")],
    );
    history::publish_commits(&hub, "acme/model", &[LATEST]);
    history::publish_weights(
        &hub,
        "acme/model",
        LATEST,
        &[("model.safetensors", b"retrained weights, same name", LATEST)],
    );
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.base.clone())).await;
    install_model(&api, "llm/local/import", None, None, None).await;
    install_model(
        &api,
        "llm/acme/gone",
        Some("acme/model"),
        Some("fedcba9876543210fedcba9876543210fedcba98"),
        None,
    )
    .await;
    install_model(
        &api,
        "llm/acme/unbound",
        Some("acme/model"),
        Some("main"),
        Some(sha256_hex(WEIGHTS)),
    )
    .await;

    let report = api.backfill_library_companion_files(true).await.unwrap();
    let outcome = |model_id: &str| {
        report
            .models
            .iter()
            .find(|model| model.model_id == model_id)
            .map(|model| (model.outcome, model.reason, model.message.is_some()))
            .unwrap_or_else(|| panic!("{model_id} missing from {:?}", report.models))
    };
    assert_eq!(
        outcome("llm/local/import"),
        (
            CompanionBackfillOutcome::Skipped,
            Some(CompanionBackfillReason::NoRepoId),
            true
        )
    );
    assert_eq!(
        outcome("llm/acme/gone"),
        (
            CompanionBackfillOutcome::Skipped,
            Some(CompanionBackfillReason::RevisionUnavailable),
            true
        )
    );
    assert_eq!(
        outcome("llm/acme/unbound"),
        (
            CompanionBackfillOutcome::Skipped,
            Some(CompanionBackfillReason::RevisionUnbound),
            true
        )
    );
    assert_eq!(report.skipped_models, 3);
    assert!(file_requests(&hub).is_empty());
}

#[tokio::test]
async fn backfill_binds_an_unrecorded_revision_by_weight_digest() {
    let hub = Hub::start().await;
    standard_repo(&hub, "acme/model", LATEST);
    hub.route(
        "/api/models/acme/model/revision/main",
        200,
        format!(r#"{{"modelId":"acme/model","sha":"{LATEST}"}}"#),
    );
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.base.clone())).await;
    install_model(
        &api,
        "llm/acme/legacy",
        Some("acme/model"),
        None,
        Some(sha256_hex(WEIGHTS)),
    )
    .await;
    let report = api
        .backfill_model_companion_files("llm/acme/legacy", true)
        .await
        .unwrap();
    let model = &report.models[0];
    assert_eq!(
        model.outcome,
        CompanionBackfillOutcome::Planned,
        "{model:?}"
    );
    assert_eq!(model.revision.as_deref(), Some(LATEST));
    assert_eq!(
        model.revision_binding,
        Some(CompanionRevisionBinding::MatchedWeightDigest)
    );
}

#[tokio::test]
async fn backfill_rejects_bytes_that_do_not_match_the_published_hash() {
    let hub = Hub::start().await;
    standard_repo(&hub, "acme/model", COMMIT);
    // Same length, different bytes: only the Git blob id can tell.
    hub.route(
        format!("/acme/model/resolve/{COMMIT}/LICENSE"),
        200,
        b"Apache License 9.9\n".to_vec(),
    );
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.base.clone())).await;
    let model_dir = install_model(
        &api,
        "llm/acme/model",
        Some("acme/model"),
        Some(COMMIT),
        None,
    )
    .await;

    let report = api
        .backfill_model_companion_files("llm/acme/model", false)
        .await
        .unwrap();
    let model = &report.models[0];
    assert_eq!(model.outcome, CompanionBackfillOutcome::Failed);
    assert_eq!(
        model.reason,
        Some(CompanionBackfillReason::IntegrityMismatch)
    );
    for path in ["LICENSE", "README.md", "modeling_acme.py"] {
        assert!(!model_dir.join(path).exists(), "{path} must not be placed");
    }
    let metadata = api
        .primary()
        .model_library
        .load_metadata(&model_dir)
        .unwrap()
        .unwrap();
    assert!(metadata.model_card_artifact.is_none());
    assert_eq!(
        staging_dirs(&api),
        0,
        "a failed attempt that cannot resume removes its stage"
    );
}

fn staging_dirs(api: &PumasApi) -> usize {
    std::fs::read_dir(api.primary().model_library.library_root())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_name().to_string_lossy().contains("companions-"))
        .count()
}

#[tokio::test]
async fn a_backfill_transfer_holds_no_library_mutation_grant() {
    let hub = Hub::start().await;
    standard_repo(&hub, "acme/model", COMMIT);
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.base.clone())).await;
    let model_dir = install_model(
        &api,
        "llm/acme/model",
        Some("acme/model"),
        Some(COMMIT),
        None,
    )
    .await;
    let api = Arc::new(api);
    let (arrived, release) = hub.hold(format!("/acme/model/resolve/{COMMIT}/README.md"));
    let backfill = {
        let api = api.clone();
        tokio::spawn(async move {
            api.backfill_model_companion_files("llm/acme/model", false)
                .await
                .unwrap()
        })
    };
    arrived.notified().await;
    // While the Hub transfer is in flight, other library mutations proceed.
    let authority = api.primary().model_library.mutation_authority().unwrap();
    let target = [("llm/acme/model".to_string(), model_dir.clone())];
    let guard = authority
        .protect_metadata(&target)
        .expect("a backfill transfer must not hold the library-root grant");
    guard.finish_unstarted().unwrap();
    // A metadata write made meanwhile survives the backfill's own write.
    api.primary()
        .model_library
        .update_metadata(&model_dir, |metadata| {
            metadata.notes = Some("written during the transfer".into());
        })
        .await
        .unwrap();
    release.notify_one();
    let report = backfill.await.unwrap();
    assert_eq!(
        report.models[0].outcome,
        CompanionBackfillOutcome::Fetched,
        "{report:?}"
    );
    assert!(model_dir.join("README.md").exists());
    let metadata = api
        .primary()
        .model_library
        .load_metadata(&model_dir)
        .unwrap()
        .unwrap();
    assert_eq!(
        metadata.notes.as_deref(),
        Some("written during the transfer")
    );
    assert_eq!(
        metadata.model_card_artifact.unwrap().path.as_deref(),
        Some("README.md")
    );
}

/// Files in place without their record look up to date to the next backfill, so
/// quitting between the two must not stop the record.
#[tokio::test]
async fn placed_companions_are_recorded_after_their_caller_left() {
    let hub = Hub::start().await;
    standard_repo(&hub, "acme/model", COMMIT);
    let root = tempfile::TempDir::new().unwrap();
    let api = Arc::new(recovery_api_fixture(root.path(), Some(hub.base.clone())).await);
    let id = "llm/acme/model";
    let model_dir = install_model(&api, id, Some("acme/model"), Some(COMMIT), None).await;
    let caller = {
        let api = api.clone();
        tokio::spawn(async move { api.backfill_model_companion_files(id, false).await })
    };
    while !model_dir.join("README.md").exists() {
        assert!(!caller.is_finished());
        tokio::task::yield_now().await;
    }
    caller.abort();
    let _ = caller.await;
    api.shutdown_instance().await.unwrap();
    let recorded = read_document(&model_dir);
    assert_eq!(recorded["model_card_artifact"]["path"], "README.md");
}

#[tokio::test]
async fn interrupted_backfill_resumes_without_refetching_completed_files() {
    let hub = Hub::start().await;
    standard_repo(&hub, "acme/model", COMMIT);
    // A large tokenizer stored in LFS: its published SHA-256 lets a retained
    // complete transfer be reused without asking the Hub again.
    let tokens: &[u8] = br#"{"added": ["<pad>"]}"#;
    hub.publish(
        "acme/model",
        COMMIT,
        &[
            ("README.md", model_card()),
            ("LICENSE", b"Apache License 2.0\n"),
            ("modeling_acme.py", b"class AcmeModel: pass\n"),
            (
                "config.json",
                br#"{"auto_map":{"AutoModel":"modeling_acme.AcmeModel"}}"#,
            ),
        ],
        &[
            ("model.safetensors", WEIGHTS),
            ("added_tokens.json", tokens),
        ],
    );
    let tokens_path = format!("/acme/model/resolve/{COMMIT}/added_tokens.json");
    // The last planned file is unavailable on the first run.
    let code_path = format!("/acme/model/resolve/{COMMIT}/modeling_acme.py");
    let code = hub.routes.lock().unwrap().remove(&code_path).unwrap();
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.base.clone())).await;
    let model_dir = install_model(
        &api,
        "llm/acme/model",
        Some("acme/model"),
        Some(COMMIT),
        None,
    )
    .await;

    let first = api
        .backfill_model_companion_files("llm/acme/model", false)
        .await
        .unwrap();
    assert_eq!(first.models[0].outcome, CompanionBackfillOutcome::Failed);
    assert!(file_requests(&hub).contains(&tokens_path));
    assert!(
        !model_dir.join("README.md").exists(),
        "nothing is placed until all files verify"
    );

    hub.route(code_path.clone(), code.0, code.1);
    hub.clear_requests();
    let second = api
        .backfill_model_companion_files("llm/acme/model", false)
        .await
        .unwrap();
    assert_eq!(
        second.models[0].outcome,
        CompanionBackfillOutcome::Fetched,
        "{second:?}"
    );
    let requested = file_requests(&hub);
    assert!(requested.contains(&code_path));
    assert!(
        !requested.contains(&tokens_path),
        "a digest-verified completed transfer is not fetched again: {requested:?}"
    );
    assert_eq!(
        std::fs::read(model_dir.join("added_tokens.json")).unwrap(),
        tokens
    );
    assert!(model_dir.join("README.md").exists());
    let staging = std::fs::read_dir(api.primary().model_library.library_root())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_name().to_string_lossy().contains("companions-"))
        .count();
    assert_eq!(
        staging, 0,
        "the staging directory is removed after placement"
    );
}

fn read_document(model_dir: &Path) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(model_dir.join("metadata.json")).unwrap()).unwrap()
}

/// Edit the stored `metadata.json` directly, as an older Pumas left it.
fn edit_document(
    model_dir: &Path,
    edit: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>),
) {
    let mut document = read_document(model_dir);
    edit(document.as_object_mut().unwrap());
    std::fs::write(
        model_dir.join("metadata.json"),
        serde_json::to_vec_pretty(&document).unwrap(),
    )
    .unwrap();
}

fn change<'a>(
    report: &'a CompanionBackfillModelReport,
    field: &str,
) -> &'a CompanionMetadataChange {
    report
        .metadata_changes
        .iter()
        .find(|change| change.field == field)
        .unwrap_or_else(|| panic!("no change to {field} in {:?}", report.metadata_changes))
}

#[tokio::test]
async fn a_dry_run_reports_exactly_the_metadata_changes_the_real_run_applies() {
    let hub = Hub::start().await;
    standard_repo(&hub, "acme/model", COMMIT);
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.base.clone())).await;
    let model_dir = install_model(
        &api,
        "llm/acme/model",
        Some("acme/model"),
        Some(COMMIT),
        None,
    )
    .await;
    // An older import: the auto_map in the stored config.json was not
    // recorded, and the document carries a key metadata no longer defines.
    edit_document(&model_dir, |document| {
        document.insert("requires_custom_code".into(), false.into());
        document.insert("legacy_field".into(), "kept by an older Pumas".into());
    });
    let stored = std::fs::read(model_dir.join("metadata.json")).unwrap();

    let dry = api
        .backfill_model_companion_files("llm/acme/model", true)
        .await
        .unwrap();
    let planned = &dry.models[0];
    assert_eq!(
        planned.outcome,
        CompanionBackfillOutcome::Planned,
        "{planned:?}"
    );
    assert_eq!(
        std::fs::read(model_dir.join("metadata.json")).unwrap(),
        stored,
        "a dry run writes no metadata"
    );
    let flag = change(planned, "requires_custom_code");
    assert_eq!(flag.kind, CompanionMetadataChangeKind::Change);
    assert_eq!(flag.before, Some(false.into()));
    assert_eq!(flag.after, Some(true.into()));
    let sources = change(planned, "custom_code_sources");
    assert_eq!(sources.kind, CompanionMetadataChangeKind::Fill);
    assert_eq!(sources.after, Some(serde_json::json!(["modeling_acme.py"])));
    let card = change(planned, "model_card_artifact");
    assert_eq!(card.kind, CompanionMetadataChangeKind::Fill);
    assert_eq!(
        card.after.as_ref().unwrap()["sha256"],
        sha256_hex(model_card()),
        "the card's digest is known before it is stored"
    );
    assert_eq!(
        change(planned, "license_artifact").kind,
        CompanionMetadataChangeKind::Fill
    );
    let stale = change(planned, "legacy_field");
    assert_eq!(stale.kind, CompanionMetadataChangeKind::Remove);
    assert_eq!(stale.after, None);

    let fetched = api
        .backfill_model_companion_files("llm/acme/model", false)
        .await
        .unwrap();
    let fetched = &fetched.models[0];
    assert_eq!(
        fetched.outcome,
        CompanionBackfillOutcome::Fetched,
        "{fetched:?}"
    );
    assert_eq!(
        fetched.metadata_changes, planned.metadata_changes,
        "the real run applies exactly what the dry run reported"
    );
    let written = read_document(&model_dir);
    for change in &planned.metadata_changes {
        assert_eq!(
            written.get(&change.field).filter(|value| !value.is_null()),
            change.after.as_ref(),
            "{}",
            change.field
        );
    }
}

#[tokio::test]
async fn a_dry_run_reads_the_auto_map_of_a_planned_config() {
    let hub = Hub::start().await;
    standard_repo(&hub, "acme/model", COMMIT);
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.base.clone())).await;
    let model_dir = install_model(
        &api,
        "llm/acme/model",
        Some("acme/model"),
        Some(COMMIT),
        None,
    )
    .await;
    std::fs::remove_file(model_dir.join("config.json")).unwrap();

    let dry = api
        .backfill_model_companion_files("llm/acme/model", true)
        .await
        .unwrap();
    let planned = &dry.models[0];
    assert!(paths(planned).contains(&"config.json"), "{planned:?}");
    assert_eq!(
        change(planned, "requires_custom_code").after,
        Some(true.into())
    );
    assert!(!model_dir.join("config.json").exists());

    let fetched = api
        .backfill_model_companion_files("llm/acme/model", false)
        .await
        .unwrap();
    assert_eq!(fetched.models[0].metadata_changes, planned.metadata_changes);
}

#[tokio::test]
async fn backfill_follows_a_renamed_repository_only_when_the_identity_holds() {
    let hub = Hub::start().await;
    standard_repo(&hub, "acme/model", COMMIT);
    // `acme/old-name` was renamed to `acme/model`; the Hub redirects.
    hub.redirect(
        format!("/api/models/acme/old-name/revision/{COMMIT}"),
        &format!("/api/models/acme/model/revision/{COMMIT}"),
    );
    let gone = "fedcba9876543210fedcba9876543210fedcba98";
    hub.redirect(
        format!("/api/models/acme/old-name/revision/{gone}"),
        &format!("/api/models/acme/model/revision/{gone}"),
    );
    hub.refuse(
        format!("/api/models/acme/model/revision/{gone}"),
        404,
        &[("x-error-code", "RevisionNotFound")],
    );
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.base.clone())).await;
    let model_dir = install_model(
        &api,
        "llm/acme/renamed",
        Some("acme/old-name"),
        Some(COMMIT),
        None,
    )
    .await;
    install_model(
        &api,
        "llm/acme/unconfirmed",
        Some("acme/old-name"),
        Some(gone),
        None,
    )
    .await;

    let report = api.backfill_library_companion_files(true).await.unwrap();
    let model = |model_id: &str| {
        report
            .models
            .iter()
            .find(|model| model.model_id == model_id)
            .unwrap()
            .clone()
    };
    let renamed = model("llm/acme/renamed");
    assert_eq!(
        renamed.outcome,
        CompanionBackfillOutcome::Planned,
        "{renamed:?}"
    );
    assert_eq!(renamed.reason, None);
    assert_eq!(renamed.repo_id.as_deref(), Some("acme/old-name"));
    assert_eq!(renamed.moved_to.as_deref(), Some("acme/model"));
    // The dry run reports the move it would record.
    assert!(
        renamed
            .metadata_changes
            .iter()
            .any(|change| change.field == "repo_id"),
        "{renamed:?}"
    );
    let unconfirmed = model("llm/acme/unconfirmed");
    assert_eq!(unconfirmed.outcome, CompanionBackfillOutcome::Skipped);
    assert_eq!(
        unconfirmed.reason,
        Some(CompanionBackfillReason::RepositoryMoved)
    );
    assert_eq!(unconfirmed.moved_to.as_deref(), Some("acme/model"));

    let fetched = api
        .backfill_model_companion_files("llm/acme/renamed", false)
        .await
        .unwrap();
    assert_eq!(
        fetched.models[0].outcome,
        CompanionBackfillOutcome::Fetched,
        "{fetched:?}"
    );
    let metadata = api
        .primary()
        .model_library
        .load_metadata(&model_dir)
        .unwrap()
        .unwrap();
    // The confirmed move is recorded; the old ID stays as an alias.
    assert_eq!(metadata.repo_id.as_deref(), Some("acme/model"));
    assert_eq!(
        metadata.repo_id_aliases,
        Some(vec!["acme/old-name".to_string()])
    );
    assert!(fetched.models[0]
        .metadata_changes
        .iter()
        .any(|change| change.field == "repo_id"));

    // A model whose companions are all stored still follows the move.
    let library = &api.primary().model_library;
    let mut stale = metadata.clone();
    stale.repo_id = Some("acme/old-name".into());
    stale.repo_id_aliases = None;
    library.save_metadata(&model_dir, &stale).await.unwrap();
    let up_to_date = api
        .backfill_model_companion_files("llm/acme/renamed", false)
        .await
        .unwrap();
    assert_eq!(
        up_to_date.models[0].outcome,
        CompanionBackfillOutcome::UpToDate,
        "{up_to_date:?}"
    );
    let followed = library.load_metadata(&model_dir).unwrap().unwrap();
    assert_eq!(followed.repo_id.as_deref(), Some("acme/model"));
    assert_eq!(
        followed.repo_id_aliases,
        Some(vec!["acme/old-name".to_string()])
    );
    assert_eq!(
        metadata.model_card_artifact.unwrap().source_url.as_deref(),
        Some(format!("https://huggingface.co/acme/model/blob/{COMMIT}/README.md").as_str())
    );
}

/// A repository, the status the Hub answers its revision with, and the
/// Hub's error headers.
type Refusal<'a> = (&'a str, u16, &'a [(&'a str, &'a str)]);

#[tokio::test]
async fn hub_refusals_carry_their_own_reasons() {
    let hub = Hub::start().await;
    let refusals: &[Refusal] = &[
        ("acme/missing", 404, &[("x-error-code", "RepoNotFound")]),
        ("acme/private", 401, &[("x-error-code", "RepoNotFound")]),
        ("acme/gated", 403, &[("x-error-code", "GatedRepo")]),
        ("acme/forbidden", 403, &[]),
        ("acme/pruned", 404, &[("x-error-code", "RevisionNotFound")]),
        ("acme/down", 503, &[]),
    ];
    for (repo, status, headers) in refusals {
        hub.refuse(
            format!("/api/models/{repo}/revision/{COMMIT}"),
            *status,
            headers,
        );
    }
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.base.clone())).await;
    for (repo, _, _) in refusals {
        let name = repo.trim_start_matches("acme/");
        install_model(
            &api,
            &format!("llm/acme/{name}"),
            Some(*repo),
            Some(COMMIT),
            None,
        )
        .await;
    }

    let report = api.backfill_library_companion_files(true).await.unwrap();
    let outcome = |name: &str| {
        report
            .models
            .iter()
            .find(|model| model.model_id == format!("llm/acme/{name}"))
            .map(|model| (model.outcome, model.reason))
            .unwrap()
    };
    use CompanionBackfillOutcome::{Failed, Skipped};
    use CompanionBackfillReason as Reason;
    assert_eq!(
        outcome("missing"),
        (Skipped, Some(Reason::RepositoryNotFound))
    );
    assert_eq!(
        outcome("private"),
        (Skipped, Some(Reason::RepositoryNotFound))
    );
    assert_eq!(outcome("gated"), (Skipped, Some(Reason::Unauthorized)));
    assert_eq!(outcome("forbidden"), (Skipped, Some(Reason::Unauthorized)));
    assert_eq!(
        outcome("pruned"),
        (Skipped, Some(Reason::RevisionUnavailable))
    );
    assert_eq!(outcome("down"), (Failed, Some(Reason::HubUnavailable)));
    assert!(report.models.iter().all(|model| model.message.is_some()));
}

#[tokio::test]
async fn a_gated_repository_refusing_its_files_is_unauthorized() {
    let hub = Hub::start().await;
    standard_repo(&hub, "acme/model", COMMIT);
    // A gated repository serves its metadata to anyone; only files are refused.
    hub.refuse(
        format!("/acme/model/resolve/{COMMIT}/README.md"),
        403,
        &[("x-error-code", "GatedRepo")],
    );
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.base.clone())).await;
    install_model(
        &api,
        "llm/acme/model",
        Some("acme/model"),
        Some(COMMIT),
        None,
    )
    .await;
    for dry_run in [true, false] {
        let report = api
            .backfill_model_companion_files("llm/acme/model", dry_run)
            .await
            .unwrap();
        let model = &report.models[0];
        assert_eq!(
            (model.outcome, model.reason),
            (
                CompanionBackfillOutcome::Failed,
                Some(CompanionBackfillReason::Unauthorized)
            ),
            "dry run {dry_run}: {model:?}"
        );
    }
}

#[tokio::test]
async fn placement_waits_for_a_short_library_change_instead_of_skipping() {
    let hub = Hub::start().await;
    standard_repo(&hub, "acme/model", COMMIT);
    let root = tempfile::TempDir::new().unwrap();
    let api = Arc::new(recovery_api_fixture(root.path(), Some(hub.base.clone())).await);
    let model_dir = install_model(
        &api,
        "llm/acme/model",
        Some("acme/model"),
        Some(COMMIT),
        None,
    )
    .await;
    // Another change (here: a held grant, as a reconcile holds it) has the
    // library while the backfill's files arrive.
    let authority = api.primary().model_library.mutation_authority().unwrap();
    let held = authority.root().try_acquire_execution_grant().unwrap();
    let backfill = {
        let api = api.clone();
        tokio::spawn(async move {
            api.backfill_model_companion_files("llm/acme/model", false)
                .await
                .unwrap()
        })
    };
    while file_requests(&hub).len() < 3 {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    // The grant is held throughout, so the files cannot be placed yet.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(!backfill.is_finished(), "placement waits for the library");
    assert!(!model_dir.join("README.md").exists());
    drop(held);
    let report = backfill.await.unwrap();
    let model = &report.models[0];
    assert_eq!(
        model.outcome,
        CompanionBackfillOutcome::Fetched,
        "a short change is waited out, not skipped as busy: {model:?}"
    );
    assert!(model_dir.join("README.md").exists());
}

#[tokio::test]
async fn the_root_wait_takes_the_grant_once_released_and_reports_the_wait() {
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), None).await;
    let authority = api.primary().model_library.mutation_authority().unwrap();
    // Held before the wait starts, so its first try is always refused.
    let held = authority.root().try_acquire_execution_grant().unwrap();
    let waiter = {
        let authority = authority.clone();
        tokio::spawn(async move {
            let wait = RootWait::from_config().unwrap();
            let (grant, waited) = acquire_root_grant(authority.root(), &wait).await;
            (grant.is_ok(), waited)
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    drop(held);
    let (granted, waited) = waiter.await.unwrap();
    assert!(granted, "an in-process release wakes the wait");
    assert!(waited.is_some(), "the wait is reported");
}

#[tokio::test]
async fn the_root_wait_gives_up_within_its_bound() {
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), None).await;
    let authority = api.primary().model_library.mutation_authority().unwrap();
    let _held = authority.root().try_acquire_execution_grant().unwrap();
    let wait = RootWait {
        max_attempts: 3,
        max_elapsed: std::time::Duration::ZERO,
        backoff: crate::network::RetryConfig::new()
            .with_base_delay(std::time::Duration::from_millis(1))
            .with_jitter(false),
    };
    let (grant, waited) = acquire_root_grant(authority.root(), &wait).await;
    assert!(matches!(grant, Err(PumasError::DownloadRootBusy)));
    assert!(waited.is_some());
}

#[tokio::test]
async fn placement_is_announced_to_the_watcher_before_files_land() {
    let hub = Hub::start().await;
    standard_repo(&hub, "acme/model", COMMIT);
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.base.clone())).await;
    let model_dir = install_model(
        &api,
        "llm/acme/model",
        Some("acme/model"),
        Some(COMMIT),
        None,
    )
    .await;
    let announced = Arc::new(Mutex::new(Vec::new()));
    {
        let announced = announced.clone();
        let card = model_dir.join("README.md");
        api.primary()
            .model_library
            .set_metadata_write_notifier(Some(Arc::new(move |path: PathBuf| {
                announced.lock().unwrap().push((path, card.exists()));
            })));
    }
    let report = api
        .backfill_model_companion_files("llm/acme/model", false)
        .await
        .unwrap();
    assert_eq!(report.models[0].outcome, CompanionBackfillOutcome::Fetched);
    let metadata_path = model_dir.join("metadata.json");
    assert!(
        announced
            .lock()
            .unwrap()
            .iter()
            .any(|(path, card_stored)| *path == metadata_path && !card_stored),
        "the model directory is announced as an owned write before placement"
    );
}

#[tokio::test]
async fn a_library_run_removes_stages_no_current_plan_can_use() {
    let hub = Hub::start().await;
    standard_repo(&hub, "acme/model", COMMIT);
    // The code file is unavailable: the first run fails and keeps its
    // resumable stage.
    let code_path = format!("/acme/model/resolve/{COMMIT}/modeling_acme.py");
    hub.routes.lock().unwrap().remove(&code_path).unwrap();
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.base.clone())).await;
    let model_dir = install_model(
        &api,
        "llm/acme/model",
        Some("acme/model"),
        Some(COMMIT),
        None,
    )
    .await;
    let first = api
        .backfill_model_companion_files("llm/acme/model", false)
        .await
        .unwrap();
    assert_eq!(first.models[0].outcome, CompanionBackfillOutcome::Failed);
    assert_eq!(staging_dirs(&api), 1);
    // A stage no attempt record names, as an older run could leave.
    let library_root = api.primary().model_library.library_root().to_path_buf();
    let orphan = library_root.join(".tmp_import_companions-0123456789abcdef");
    std::fs::create_dir(&orphan).unwrap();
    std::fs::write(orphan.join("README.md"), b"left over").unwrap();

    // The plan is unchanged: its stage is kept for resumption.
    let kept = api.backfill_library_companion_files(false).await.unwrap();
    assert_eq!(kept.stale_stages_removed, 1, "{kept:?}");
    assert!(!orphan.exists());
    assert_eq!(staging_dirs(&api), 1);

    // The model now records a different commit: the old stage is stale.
    standard_repo(&hub, "acme/model", LATEST);
    edit_document(&model_dir, |document| {
        document.insert("upstream_revision".into(), LATEST.into());
    });
    let moved_on = api.backfill_library_companion_files(false).await.unwrap();
    assert_eq!(
        moved_on.models[0].outcome,
        CompanionBackfillOutcome::Fetched,
        "{moved_on:?}"
    );
    assert_eq!(moved_on.stale_stages_removed, 1);
    assert!(moved_on.stale_stage_errors.is_empty());
    assert_eq!(staging_dirs(&api), 0);

    // A dry run never removes anything.
    std::fs::create_dir(&orphan).unwrap();
    let dry = api.backfill_library_companion_files(true).await.unwrap();
    assert_eq!(dry.stale_stages_removed, 0);
    assert!(orphan.exists());
}

fn sha256_hex(bytes: impl AsRef<[u8]>) -> String {
    use sha2::Digest as _;
    hex::encode(sha2::Sha256::digest(bytes))
}
