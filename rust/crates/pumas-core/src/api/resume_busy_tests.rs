//! Resuming a paused Hugging Face download while other library work holds
//! the library root. A loopback Hub serves a multi-file repository; the first
//! file stalls after a few bytes so the download can be paused mid-transfer.

use crate::api::hf::tests::recovery_api_fixture;
use crate::model_library::DownloadStatus;
use crate::{PumasApi, PumasError};
use sha2::Digest as _;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub(super) const REPO: &str = "acme/flux";
pub(super) const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
/// Two tensor-free safetensors shards: an 8-byte header length, then the header.
pub(super) const FIRST: &[u8] = b"\x42\x00\x00\x00\x00\x00\x00\x00{\"__metadata__\":{\"part\":\"first shard, transferred in two halves\"}}";
pub(super) const SECOND: &[u8] =
    b"\x28\x00\x00\x00\x00\x00\x00\x00{\"__metadata__\":{\"part\":\"second shard\"}}";
/// Bytes of the first file sent before the transfer stalls.
pub(super) const SENT: usize = 11;
pub(super) const WAIT: Duration = Duration::from_secs(30);

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(sha2::Sha256::digest(bytes))
}

/// Loopback Hub. A full request for the first file sends [`SENT`] bytes and
/// then stalls until the connection is dropped; ranged requests are answered
/// from the requested offset. Every request line is recorded.
pub(super) struct Hub {
    pub(super) base: String,
    requests: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
    /// Whether a full request for the first file stalls.
    pub(super) stalls: Arc<AtomicBool>,
    /// Drops the connections that stall.
    pub(super) dropped: Arc<tokio::sync::Notify>,
}

impl Hub {
    pub(super) async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let tree = serde_json::to_vec(&serde_json::json!([
            {"type": "file", "path": "model-00001.safetensors", "size": FIRST.len(),
             "oid": "1".repeat(40),
             "lfs": {"oid": sha256_hex(FIRST), "size": FIRST.len()}},
            {"type": "file", "path": "model-00002.safetensors", "size": SECOND.len(),
             "oid": "2".repeat(40),
             "lfs": {"oid": sha256_hex(SECOND), "size": SECOND.len()}},
        ]))
        .unwrap();
        let mut routes: HashMap<String, Vec<u8>> = HashMap::new();
        routes.insert(
            format!("/api/models/{REPO}/revision/main"),
            format!(r#"{{"modelId":"{REPO}","sha":"{COMMIT}"}}"#).into_bytes(),
        );
        routes.insert(
            format!("/api/models/{REPO}/revision/{COMMIT}"),
            format!(r#"{{"modelId":"{REPO}","sha":"{COMMIT}"}}"#).into_bytes(),
        );
        routes.insert(
            format!("/api/models/{REPO}/tree/{COMMIT}?recursive=true"),
            tree,
        );
        let files: HashMap<String, &'static [u8]> = [
            (
                format!("/{REPO}/resolve/{COMMIT}/model-00001.safetensors"),
                FIRST,
            ),
            (
                format!("/{REPO}/resolve/{COMMIT}/model-00002.safetensors"),
                SECOND,
            ),
        ]
        .into_iter()
        .collect();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let served = requests.clone();
        let stalls = Arc::new(AtomicBool::new(true));
        let dropped = Arc::new(tokio::sync::Notify::new());
        let (stalling, dropping) = (stalls.clone(), dropped.clone());
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let routes = routes.clone();
                let files = files.clone();
                let served = served.clone();
                let (stalling, dropping) = (stalling.clone(), dropping.clone());
                tokio::spawn(async move {
                    let mut header = Vec::new();
                    while !header.ends_with(b"\r\n\r\n") {
                        match socket.read_u8().await {
                            Ok(byte) => header.push(byte),
                            Err(_) => return,
                        }
                    }
                    let header = String::from_utf8_lossy(&header).to_ascii_lowercase();
                    let path = header
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or_default()
                        .to_string();
                    let range = header
                        .lines()
                        .find_map(|line| line.strip_prefix("range: bytes="))
                        .and_then(|range| range.trim().trim_end_matches('-').parse::<usize>().ok());
                    served
                        .lock()
                        .unwrap()
                        .push(format!("{path} range={range:?}"));
                    if let Some(body) = routes.get(&path) {
                        let head = format!(
                            "HTTP/1.1 200 OK\r\ncontent-length: {}\r\ncontent-type: application/json\r\nconnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = socket.write_all(head.as_bytes()).await;
                        let _ = socket.write_all(body).await;
                        return;
                    }
                    let Some(body) = files.get(&path).copied() else {
                        let _ = socket
                            .write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                            .await;
                        return;
                    };
                    match range {
                        Some(offset) => {
                            let head = format!(
                                "HTTP/1.1 206 Partial Content\r\ncontent-length: {}\r\ncontent-range: bytes {offset}-{}/{}\r\nconnection: close\r\n\r\n",
                                body.len() - offset,
                                body.len() - 1,
                                body.len()
                            );
                            let _ = socket.write_all(head.as_bytes()).await;
                            let _ = socket.write_all(&body[offset..]).await;
                        }
                        None if body == FIRST && stalling.load(Ordering::SeqCst) => {
                            let head = format!(
                                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = socket.write_all(head.as_bytes()).await;
                            let _ = socket.write_all(&body[..SENT]).await;
                            let _ = socket.flush().await;
                            // Stall until the client drops the connection.
                            let mut sink = [0_u8; 64];
                            tokio::select! {
                                () = dropping.notified() => {}
                                () = async {
                                    while matches!(
                                        socket.read(&mut sink).await,
                                        Ok(read) if read > 0
                                    ) {}
                                } => {}
                            }
                        }
                        None => {
                            let head = format!(
                                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = socket.write_all(head.as_bytes()).await;
                            let _ = socket.write_all(body).await;
                        }
                    }
                });
            }
        });
        Self {
            base,
            requests,
            task,
            stalls,
            dropped,
        }
    }

    pub(super) fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(super) fn request() -> crate::model_library::DownloadRequest {
    serde_json::from_value(serde_json::json!({
        "repo_id": REPO,
        "family": "acme",
        "official_name": "Flux",
        "model_type": "diffusion",
        "filenames": ["model-00001.safetensors", "model-00002.safetensors"],
    }))
    .unwrap()
}

pub(super) async fn status(
    api: &PumasApi,
    id: &str,
) -> Option<crate::models::ModelDownloadProgress> {
    api.get_hf_download_progress(id).await.unwrap()
}

/// Start the download and pause it once the first file has [`SENT`] bytes.
pub(super) async fn paused_download(api: &PumasApi) -> String {
    let id = api.start_hf_download(&request()).await.unwrap();
    tokio::time::timeout(WAIT, async {
        loop {
            if status(api, &id)
                .await
                .is_some_and(|progress| progress.downloaded_bytes == Some(SENT as u64))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the first file transfers its first bytes");
    assert!(api.pause_hf_download(&id).await.unwrap());
    wait_for(api, &id, DownloadStatus::Paused).await;
    id
}

pub(super) async fn wait_for(api: &PumasApi, id: &str, wanted: DownloadStatus) {
    tokio::time::timeout(WAIT, async {
        loop {
            let current = status(api, id).await.map(|progress| progress.status);
            if current == Some(wanted) {
                break;
            }
            if current == Some(DownloadStatus::Error) {
                panic!(
                    "download failed: {:?}",
                    status(api, id).await.and_then(|progress| progress.error)
                );
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("download {id} never reached {wanted:?}"));
}

fn acquisition_ids(api: &PumasApi) -> Vec<uuid::Uuid> {
    api.primary()
        .acquisition
        .store()
        .acquisitions()
        .unwrap()
        .into_keys()
        .collect()
}

/// Hold the library root as library work does while it changes the library,
/// waiting for the scan a pause starts to release it first.
async fn hold_library_root(api: &PumasApi) -> crate::model_library::RootExecutionGrant {
    let authority = api.primary().model_library.mutation_authority().unwrap();
    let root = authority.root();
    tokio::time::timeout(WAIT, async {
        loop {
            let mut released = root.release_signal();
            match root.try_acquire_execution_grant() {
                Ok(grant) => return grant,
                Err(PumasError::DownloadRootBusy) => {
                    let _ =
                        tokio::time::timeout(Duration::from_millis(50), released.changed()).await;
                }
                Err(error) => panic!("{error}"),
            }
        }
    })
    .await
    .expect("the library root is released")
}

/// Lock the library root from outside this process's grants, as another
/// Pumas process holding the library does.
#[cfg(unix)]
async fn lock_library_root_elsewhere(api: &PumasApi) -> std::fs::File {
    let foreign = std::fs::File::open(api.primary().model_library.library_root()).unwrap();
    tokio::time::timeout(WAIT, async {
        while fs2::FileExt::try_lock_exclusive(&foreign).is_err() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the library root is released");
    foreign
}

/// Restore the default wait for a resume that must succeed after a refusal
/// test shortened it, so a follow-up scan cannot refuse it.
fn default_resume_wait(api: &PumasApi) {
    api.primary()
        .hf_client
        .as_ref()
        .unwrap()
        .set_user_resume_root_wait(Duration::from_secs(20));
}

/// Wait for completion and check the first file was continued from the
/// bytes it had when paused, not fetched again.
async fn finish(api: &PumasApi, id: &str, hub: &Hub) {
    wait_for(api, id, DownloadStatus::Completed).await;
    let requests: Vec<String> = hub
        .requests()
        .into_iter()
        .filter(|request| request.contains("model-00001"))
        .collect();
    let continued = format!("/{REPO}/resolve/{COMMIT}/model-00001.safetensors range=Some({SENT})");
    assert_eq!(
        requests.last(),
        Some(&continued),
        "the resume continues the first file from its retained bytes: {requests:#?}"
    );
}

#[tokio::test]
async fn resume_waits_for_library_work_holding_the_root_and_keeps_the_downloaded_bytes() {
    let temp = TempDir::new().unwrap();
    let hub = Hub::start().await;
    let api = Arc::new(recovery_api_fixture(temp.path(), Some(hub.base.clone())).await);
    let id = paused_download(&api).await;
    let paused_acquisitions = acquisition_ids(&api);
    assert_eq!(paused_acquisitions.len(), 1);

    let held = hold_library_root(&api).await;
    let resuming = tokio::spawn({
        let api = api.clone();
        let id = id.clone();
        async move { api.resume_hf_download(&id).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !resuming.is_finished(),
        "the resume waits instead of refusing"
    );
    drop(held);
    assert!(tokio::time::timeout(WAIT, resuming)
        .await
        .unwrap()
        .unwrap()
        .unwrap());

    finish(&api, &id, &hub).await;
    assert_eq!(
        acquisition_ids(&api),
        paused_acquisitions,
        "the resume reuses the paused download's acquisition"
    );
    api.shutdown_downloads().await.unwrap();
}

#[tokio::test]
async fn resume_right_after_pause_follows_the_pause_instead_of_refusing() {
    let temp = TempDir::new().unwrap();
    let hub = Hub::start().await;
    let api = recovery_api_fixture(temp.path(), Some(hub.base.clone())).await;
    let id = api.start_hf_download(&request()).await.unwrap();
    tokio::time::timeout(WAIT, async {
        while status(&api, &id)
            .await
            .and_then(|progress| progress.downloaded_bytes)
            != Some(SENT as u64)
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(api.pause_hf_download(&id).await.unwrap());
    // No wait for Paused: the resume arrives while the pause may still settle.
    assert!(api.resume_hf_download(&id).await.unwrap());
    finish(&api, &id, &hub).await;
    api.shutdown_downloads().await.unwrap();
}

#[tokio::test]
async fn resume_after_a_restart_waits_for_the_root_and_continues_from_the_retained_bytes() {
    let temp = TempDir::new().unwrap();
    let hub = Hub::start().await;
    let api = recovery_api_fixture(temp.path(), Some(hub.base.clone())).await;
    let id = paused_download(&api).await;
    let paused_acquisitions = acquisition_ids(&api);
    api.shutdown_downloads().await.unwrap();
    drop(api);

    let api = recovery_api_fixture(temp.path(), Some(hub.base.clone())).await;
    api.primary()
        .hf_client
        .as_ref()
        .unwrap()
        .restore_persisted_downloads()
        .await
        .unwrap();
    wait_for(&api, &id, DownloadStatus::Paused).await;
    let held = hold_library_root(&api).await;
    let release = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        drop(held);
    };
    let (resumed, ()) = tokio::join!(api.resume_hf_download(&id), release);
    assert!(resumed.unwrap());
    finish(&api, &id, &hub).await;
    assert_eq!(
        acquisition_ids(&api),
        paused_acquisitions,
        "the restarted resume reuses the paused download's acquisition"
    );
    api.shutdown_downloads().await.unwrap();
}

#[tokio::test]
async fn resume_refused_by_a_still_running_scan_names_it_and_keeps_the_download_paused() {
    let temp = TempDir::new().unwrap();
    let hub = Hub::start().await;
    let api = recovery_api_fixture(temp.path(), Some(hub.base.clone())).await;
    let id = paused_download(&api).await;
    api.primary()
        .hf_client
        .as_ref()
        .unwrap()
        .set_user_resume_root_wait(Duration::from_millis(300));

    let held = hold_library_root(&api).await;
    let authority = api.primary().model_library.mutation_authority().unwrap();
    let scan = crate::model_library::library_activity::begin(
        crate::model_library::library_activity::LibraryActivity::Scan,
        authority.root(),
    );
    let refused = api.resume_hf_download(&id).await;
    match &refused {
        Err(error @ PumasError::LibraryRootHeld { refused, holder }) => {
            assert_eq!(refused, "Could not resume Flux");
            assert_eq!(holder, "a library scan");
            assert_eq!(
                error.to_string(),
                "Could not resume Flux: a library scan is still using the model library. Try again when it finishes."
            );
        }
        other => panic!("expected a named refusal, got {other:?}"),
    }
    assert_eq!(
        status(&api, &id).await.map(|progress| progress.status),
        Some(DownloadStatus::Paused)
    );
    drop(scan);
    drop(held);

    default_resume_wait(&api);
    assert!(api.resume_hf_download(&id).await.unwrap());
    finish(&api, &id, &hub).await;
    api.shutdown_downloads().await.unwrap();
}

/// A root locked outside this process's grants: what another Pumas process
/// holding the library looks like from here.
#[cfg(unix)]
#[tokio::test]
async fn resume_refused_by_another_process_says_so() {
    let temp = TempDir::new().unwrap();
    let hub = Hub::start().await;
    let api = recovery_api_fixture(temp.path(), Some(hub.base.clone())).await;
    let id = paused_download(&api).await;
    api.primary()
        .hf_client
        .as_ref()
        .unwrap()
        .set_user_resume_root_wait(Duration::from_millis(300));

    let foreign = lock_library_root_elsewhere(&api).await;
    let refused = api.resume_hf_download(&id).await;
    match &refused {
        Err(PumasError::LibraryRootHeld { holder, .. }) => {
            assert_eq!(holder, "another Pumas process");
        }
        other => panic!("expected a named refusal, got {other:?}"),
    }
    fs2::FileExt::unlock(&foreign).unwrap();
    drop(foreign);

    default_resume_wait(&api);
    assert!(api.resume_hf_download(&id).await.unwrap());
    finish(&api, &id, &hub).await;
    api.shutdown_downloads().await.unwrap();
}

#[tokio::test]
async fn a_finished_download_is_not_resumable_at_once_even_while_the_root_is_held() {
    let temp = TempDir::new().unwrap();
    let hub = Hub::start().await;
    let api = recovery_api_fixture(temp.path(), Some(hub.base.clone())).await;
    let id = paused_download(&api).await;
    assert!(api.resume_hf_download(&id).await.unwrap());
    finish(&api, &id, &hub).await;

    let held = hold_library_root(&api).await;
    // Nothing to resume: the answer does not wait for the root.
    let answered = tokio::time::timeout(Duration::from_secs(5), api.resume_hf_download(&id))
        .await
        .expect("a download that is not paused is answered without waiting");
    assert!(!answered.unwrap());
    drop(held);
    api.shutdown_downloads().await.unwrap();
}

#[test]
fn a_library_row_resume_refused_by_held_root_keeps_the_busy_reason_code() {
    let held = PumasError::LibraryRootHeld {
        refused: "Could not resume Flux".into(),
        holder: "a library scan".into(),
    };
    assert_eq!(
        super::hf::partial_download_reason_code(&held),
        super::hf::partial_download_reason_code(&PumasError::DownloadRootBusy)
    );
}

/// The library resumes interrupted downloads from inside a scan, which
/// defers on a busy root and retries after its release. That resume keeps
/// the immediate busy answer and does not wait.
#[tokio::test]
async fn the_librarys_own_resume_does_not_wait_for_a_busy_root() {
    let temp = TempDir::new().unwrap();
    let hub = Hub::start().await;
    let api = recovery_api_fixture(temp.path(), Some(hub.base.clone())).await;
    let id = paused_download(&api).await;
    let held = hold_library_root(&api).await;
    let client = api.primary().hf_client.clone().unwrap();
    let answered = tokio::time::timeout(
        Duration::from_secs(5),
        client.resume_interrupted_download(&id, &crate::models::PumasModelRef::default()),
    )
    .await
    .expect("the library's resume answers without waiting");
    assert!(
        matches!(answered, Err(PumasError::DownloadRootBusy)),
        "{answered:?}"
    );
    drop(held);
    assert_eq!(
        status(&api, &id).await.map(|progress| progress.status),
        Some(DownloadStatus::Paused)
    );
    api.shutdown_downloads().await.unwrap();
}

/// The GUI's sequence with real background work, whose overlap with the
/// resume is not forced: whichever order they take the root in, the resume
/// succeeds in place. The held-root tests above force the contention.
#[tokio::test]
async fn resume_during_a_library_scan_and_a_companion_backfill_resumes_in_place() {
    let temp = TempDir::new().unwrap();
    let hub = Hub::start().await;
    let api = recovery_api_fixture(temp.path(), Some(hub.base.clone())).await;
    let id = paused_download(&api).await;
    let paused_acquisitions = acquisition_ids(&api);

    // Listing models starts the opportunistic scan the GUI's refresh does.
    let (listed, backfilled, resumed) = tokio::join!(
        api.list_models(),
        api.backfill_library_companion_files(false),
        api.resume_hf_download(&id),
    );
    listed.unwrap();
    backfilled.unwrap();
    assert!(resumed.unwrap());
    finish(&api, &id, &hub).await;
    assert_eq!(acquisition_ids(&api), paused_acquisitions);
    api.shutdown_downloads().await.unwrap();
}

#[tokio::test]
async fn a_library_scan_defers_its_changes_while_a_user_action_waits_for_the_root() {
    let temp = TempDir::new().unwrap();
    let hub = Hub::start().await;
    let api = recovery_api_fixture(temp.path(), Some(hub.base.clone())).await;
    let id = paused_download(&api).await;
    assert!(api.resume_hf_download(&id).await.unwrap());
    finish(&api, &id, &hub).await;

    let library = &api.primary().model_library;
    let authority = library.mutation_authority().unwrap();
    let waiting = crate::model_library::library_activity::user_action_waiting(authority.root());
    let yielded_to_user = |deferred: &[(String, String)]| {
        deferred
            .iter()
            .filter(|(_, reason)| reason.starts_with("A user action is waiting"))
            .count()
    };
    let yielded = library.reclassify_all_models_for_scan(true).await.unwrap();
    assert!(
        yielded.waits_for_root,
        "the scan waits for the user's action"
    );
    let yielded = yielded.result;
    assert!(yielded.total > 0);
    assert_eq!(
        (yielded.reclassified, yielded_to_user(&yielded.deferred)),
        (0, yielded.total),
        "every model waits for the next pass"
    );
    // An explicit reclassify is itself a user action: it does not give way.
    let requested = library.reclassify_all_models().await.unwrap();
    assert_eq!(
        yielded_to_user(&requested.deferred),
        0,
        "{:?}",
        requested.deferred
    );
    drop(waiting);
    // A scan the completion started may still hold the root and defer models
    // for itself; none is deferred for the user any more.
    let next_pass = library
        .reclassify_all_models_for_scan(true)
        .await
        .unwrap()
        .result;
    assert_eq!(
        yielded_to_user(&next_pass.deferred),
        0,
        "{:?}",
        next_pass.deferred
    );
    api.shutdown_downloads().await.unwrap();
}
