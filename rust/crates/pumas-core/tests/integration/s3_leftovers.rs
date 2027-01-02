//! Files of S3 imports that did not finish: found after a restart, and removed
//! only on request. A synthetic loopback store, no account access.
#![cfg(feature = "s3")]
use pumas_library::{
    acquisition::{
        AcquisitionPhase, AcquisitionRetryPolicy, AcquisitionWorkspace, S3Addressing,
        S3ManifestEntry, S3ReaderConfig, S3ReaderOptions, Sha256Evidence,
    },
    models::ModelImportSpec,
    network::RetryConfig,
    PumasApi, S3DiscardOutcome, S3DiscardRefusalReason, S3ImportLeftover, S3LeftoverState,
    S3ModelImportControl, S3ModelImportRequest, S3PrefixModelImportRequest,
};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU8, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    task::JoinHandle,
};
use uuid::Uuid;

const COMPLETE: u8 = 0;
/// Send half of each object, then close the connection.
const CUT: u8 = 1;
/// Send half of each object, then nothing more.
const STALL: u8 = 2;

fn gguf() -> Vec<u8> {
    [
        b"GGUF".as_slice(),
        &3_u32.to_le_bytes(),
        &0_u64.to_le_bytes(),
        &0_u64.to_le_bytes(),
    ]
    .concat()
}

/// A bucket with one GGUF below `models/`.
struct Store {
    endpoint: String,
    mode: Arc<AtomicU8>,
    task: JoinHandle<()>,
}

impl Store {
    async fn start(mode: u8) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let mode = Arc::new(AtomicU8::new(mode));
        let current = mode.clone();
        let task = tokio::spawn(async move {
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                tokio::spawn(Self::answer(socket, current.load(Ordering::SeqCst)));
            }
        });
        Self {
            endpoint,
            mode,
            task,
        }
    }

    async fn answer(mut socket: tokio::net::TcpStream, mode: u8) {
        let mut head = vec![];
        while !head.ends_with(b"\r\n\r\n") {
            match socket.read_u8().await {
                Ok(byte) => head.push(byte),
                Err(_) => return,
            }
        }
        let head = String::from_utf8(head).unwrap();
        let bytes = gguf();
        if head.contains("list-type=2") {
            let body = format!("<ListBucketResult><Name>fixture-bucket</Name><Prefix>models/</Prefix><MaxKeys>100</MaxKeys><KeyCount>1</KeyCount><IsTruncated>false</IsTruncated><Contents><Key>models/weights.gguf</Key><ETag>\"selected\"</ETag><Size>{}</Size></Contents></ListBucketResult>", bytes.len());
            let _ = socket
                .write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/xml\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes())
                .await;
            return;
        }
        let common = "Last-Modified: Wed, 01 Jan 2025 00:00:00 GMT\r\nx-amz-version-id: v1\r\nETag: \"selected\"\r\nConnection: close\r\n\r\n";
        if head.starts_with("HEAD ") {
            let _ = socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n{common}",
                        bytes.len()
                    )
                    .as_bytes(),
                )
                .await;
            return;
        }
        let offset = head
            .lines()
            .find_map(|line| {
                line.to_ascii_lowercase()
                    .strip_prefix("range: bytes=")?
                    .split('-')
                    .next()?
                    .parse()
                    .ok()
            })
            .unwrap_or(0_usize);
        let status = if head.to_ascii_lowercase().contains("range: bytes=") {
            format!(
                "206 Partial Content\r\nContent-Range: bytes {offset}-{}/{}",
                bytes.len() - 1,
                bytes.len()
            )
        } else {
            "200 OK".into()
        };
        let sent = if mode == COMPLETE {
            bytes.len()
        } else {
            (bytes.len() / 2).max(offset)
        };
        let _ = socket
            .write_all(
                format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{common}",
                    bytes.len() - offset
                )
                .as_bytes(),
            )
            .await;
        let _ = socket.write_all(&bytes[offset..sent]).await;
        if mode == STALL {
            let _ = socket.read_u8().await;
        }
    }

    fn source(&self) -> S3ReaderConfig {
        S3ReaderConfig {
            endpoint: self.endpoint.clone(),
            region: "fixture-region".into(),
            bucket: "fixture-bucket".into(),
            addressing: S3Addressing::Path,
            allow_http: true,
            operation_timeout: Duration::from_secs(5),
        }
    }

    fn prefix_request(&self, name: &str) -> S3PrefixModelImportRequest {
        S3PrefixModelImportRequest {
            operation_id: Uuid::new_v4(),
            source: self.source(),
            options: S3ReaderOptions::default(),
            prefix: "models/".into(),
            primary: None,
            family: "fixture".into(),
            official_name: name.into(),
            tags: None,
            model_type: Some("llm".into()),
            pipeline_tag: None,
            retry: Some(one_attempt()),
            follow_aws_region: false,
        }
    }

    /// The desktop's working folder for one operation, and a request in it.
    fn desktop_request(&self, api: &PumasApi, name: &str) -> (PathBuf, S3ModelImportRequest) {
        let operation_id = Uuid::new_v4();
        let folder = format!(".s3-import-{operation_id}");
        let path = api.launcher_data_dir().join(&folder);
        std::fs::create_dir(&path).unwrap();
        let request = S3ModelImportRequest {
            operation_id,
            source: self.source(),
            credentials: None,
            entries: vec![S3ManifestEntry {
                source_key: "models/weights.gguf".into(),
                version: "v1".into(),
                logical_path: "weights.gguf".into(),
                expected_sha256: Sha256Evidence::new(
                    "fixture.sha256",
                    hex::encode(Sha256::digest(gguf())),
                )
                .unwrap(),
            }],
            import: ModelImportSpec {
                path: "weights.gguf".into(),
                family: "fixture".into(),
                official_name: name.into(),
                model_type: Some("llm".into()),
                repo_id: None,
                subtype: None,
                tags: None,
                security_acknowledged: None,
            },
            workspace: AcquisitionWorkspace::from_reserved_directory(
                &api.launcher_data_dir(),
                Path::new(&folder),
                Arc::new(()),
                || Ok(()),
            )
            .unwrap(),
            retry: one_attempt(),
        };
        (path, request)
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn one_attempt() -> AcquisitionRetryPolicy {
    AcquisitionRetryPolicy {
        attempts: Some(1),
        elapsed: Duration::from_secs(10),
        backoff: RetryConfig::default(),
    }
}

async fn open(root: &Path) -> PumasApi {
    crate::support::after_fork_release(|| {
        PumasApi::builder(root)
            .auto_create_dirs(true)
            .with_hf_client(false)
            .with_process_manager(false)
            .build()
    })
    .await
    .unwrap()
}

async fn close(api: impl std::borrow::Borrow<PumasApi>) {
    api.borrow().shutdown_instance().await.unwrap();
}

async fn only(api: &PumasApi) -> S3ImportLeftover {
    let mut leftovers = api.s3_import_leftovers().await.unwrap();
    assert_eq!(leftovers.len(), 1, "{leftovers:?}");
    leftovers.pop().unwrap()
}

fn phase(api: &PumasApi, operation: Uuid) -> AcquisitionPhase {
    api.acquisition()
        .store()
        .acquisitions()
        .unwrap()
        .into_values()
        .find(|record| record.demand.operation == operation.to_string())
        .unwrap()
        .phase
}

/// Every file below `root`, with its bytes.
fn files(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    walkdir::WalkDir::new(root)
        .into_iter()
        .flatten()
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| {
            (
                entry.path().to_path_buf(),
                std::fs::read(entry.path()).unwrap(),
            )
        })
        .collect()
}

/// Change the stored acquisitions of a closed instance, as a crash would have
/// left them.
fn edit_acquisitions(root: &Path, edit: impl Fn(&mut serde_json::Value)) {
    let path = root.join("launcher-data/downloads.json");
    let mut document: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    for record in document["acquisitions"]
        .as_object_mut()
        .unwrap()
        .values_mut()
    {
        edit(record);
    }
    std::fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
}

#[tokio::test]
async fn an_unfinished_prefix_import_is_found_after_a_restart_and_only_its_files_are_removed() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("keep.txt"), b"keep").unwrap();
    let store = Store::start(COMPLETE).await;
    let api = open(root.path()).await;
    let kept = api
        .import_s3_prefix_model(
            store.prefix_request("Kept Model"),
            S3ModelImportControl::new(),
        )
        .await
        .unwrap()
        .model_id
        .unwrap();
    store.mode.store(CUT, Ordering::SeqCst);
    let first = store.prefix_request("First");
    let first_id = first.operation_id;
    api.import_s3_prefix_model(first, S3ModelImportControl::new())
        .await
        .unwrap_err();
    let second = store.prefix_request("Second");
    let second_id = second.operation_id;
    api.import_s3_prefix_model(second, S3ModelImportControl::new())
        .await
        .unwrap_err();
    close(api).await;

    let api = open(root.path()).await;
    let library = api.model_library().library_root().to_path_buf();
    let model = files(&library.join(&kept));
    let leftovers = api.s3_import_leftovers().await.unwrap();
    assert_eq!(leftovers.len(), 2);
    for leftover in &leftovers {
        assert_eq!(leftover.state, S3LeftoverState::Incomplete);
        assert_eq!(leftover.bytes, gguf().len() as u64 / 2);
        assert_eq!(leftover.file_count, 1);
        assert_eq!(leftover.largest_file.as_deref(), Some("weights.gguf"));
        assert_eq!(leftover.refusal, None);
    }
    let folder = |id: Uuid| {
        leftovers
            .iter()
            .find(|leftover| leftover.operation_id == Some(id))
            .unwrap()
            .path
            .clone()
    };
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.path(), folder(first_id).join("link")).unwrap();
    let second_files = files(&folder(second_id));

    let outcome = api.discard_s3_import(first_id).await.unwrap();
    let S3DiscardOutcome::Discarded { freed_bytes } = outcome else {
        panic!("{outcome:?}");
    };
    assert!(freed_bytes >= gguf().len() as u64 / 2);
    assert!(!folder(first_id).exists());
    assert_eq!(phase(&api, first_id), AcquisitionPhase::Withdrawn);
    // Nothing else went with it.
    assert_eq!(files(&folder(second_id)), second_files);
    assert_eq!(files(&library.join(&kept)), model);
    assert!(outside.path().join("keep.txt").exists());
    assert_eq!(only(&api).await.operation_id, Some(second_id));
    assert_eq!(
        api.discard_s3_import(first_id).await.unwrap(),
        S3DiscardOutcome::NotFound
    );
    close(api).await;
}

#[tokio::test]
async fn files_whose_publication_was_refused_can_be_discarded_and_the_existing_model_stays() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::start(COMPLETE).await;
    let api = open(root.path()).await;
    let existing = api
        .import_s3_prefix_model(store.prefix_request("Taken"), S3ModelImportControl::new())
        .await
        .unwrap()
        .model_id
        .unwrap();
    let library = api.model_library().library_root().to_path_buf();
    let model = files(&library.join(&existing));

    // The same name again: the files arrive, the library refuses the model.
    let prefix = store.prefix_request("Taken");
    let prefix_id = prefix.operation_id;
    api.import_s3_prefix_model(prefix, S3ModelImportControl::new())
        .await
        .unwrap_err();
    let (folder, desktop) = store.desktop_request(&api, "Taken");
    let desktop_id = desktop.operation_id;
    api.import_s3_model(desktop, S3ModelImportControl::new())
        .await
        .unwrap_err();
    assert!(matches!(
        phase(&api, desktop_id),
        AcquisitionPhase::Using { .. }
    ));
    close(api).await;

    let api = open(root.path()).await;
    let leftovers = api.s3_import_leftovers().await.unwrap();
    assert_eq!(leftovers.len(), 2);
    for leftover in leftovers {
        assert_eq!(leftover.state, S3LeftoverState::NotPublished);
        assert_eq!(leftover.refusal, None);
    }
    for operation in [prefix_id, desktop_id] {
        assert_eq!(
            api.discard_s3_import(operation).await.unwrap(),
            S3DiscardOutcome::Discarded {
                freed_bytes: gguf().len() as u64
            }
        );
    }
    assert!(!folder.exists());
    // The use no longer holds back other imports, and its receipt is gone. The
    // prefix import's record no longer says that its files were adopted.
    assert_eq!(phase(&api, desktop_id), AcquisitionPhase::Withdrawn);
    assert_eq!(phase(&api, prefix_id), AcquisitionPhase::Withdrawn);
    assert!(!api.s3_prefix_stage_remains(prefix_id).await);
    assert_eq!(files(&library.join(&existing)), model);
    close(api).await;
    let api = open(root.path()).await;
    assert!(api.s3_import_leftovers().await.unwrap().is_empty());
    assert!(api.get_model(&existing).await.unwrap().is_some());
    close(api).await;
}

#[tokio::test]
async fn files_of_a_published_import_are_freed_and_the_model_stays() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::start(COMPLETE).await;
    let api = open(root.path()).await;
    let (folder, request) = store.desktop_request(&api, "Published");
    let operation = request.operation_id;
    let model = api
        .import_s3_model(request, S3ModelImportControl::new())
        .await
        .unwrap()
        .model_id
        .unwrap();
    // Pumas ended before it cleaned the folder.
    let leftover = only(&api).await;
    assert_eq!(leftover.state, S3LeftoverState::Published);
    assert_eq!(leftover.path, folder);
    close(api).await;

    // It ended between the publication and its acknowledgement.
    edit_acquisitions(root.path(), |record| {
        let lease = record["phase"]["lease"].clone();
        assert!(!lease.is_null(), "{record}");
        record["phase"] = serde_json::json!({"state": "using", "lease": lease});
    });
    let api = open(root.path()).await;
    assert!(matches!(
        phase(&api, operation),
        AcquisitionPhase::Using { .. }
    ));
    let leftover = only(&api).await;
    assert_eq!(leftover.state, S3LeftoverState::Published);
    assert_eq!(leftover.model_id.as_deref(), Some(model.as_str()));
    let published = files(&api.model_library().library_root().join(&model));
    assert!(matches!(
        api.discard_s3_import(operation).await.unwrap(),
        S3DiscardOutcome::Discarded { .. }
    ));
    assert!(!folder.exists());
    assert!(matches!(
        phase(&api, operation),
        AcquisitionPhase::Adopted { .. }
    ));
    assert_eq!(
        files(&api.model_library().library_root().join(&model)),
        published
    );
    close(api).await;
}

#[tokio::test]
async fn folders_without_a_matching_record_are_shown_and_never_removed() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::start(CUT).await;
    let api = open(root.path()).await;
    let data = api.launcher_data_dir();
    let stranger = Uuid::new_v4();
    let strange = data.join(format!(".s3-import-{stranger}"));
    std::fs::create_dir(&strange).unwrap();
    std::fs::write(strange.join("weights.gguf"), gguf()).unwrap();
    let empty = Uuid::new_v4();
    std::fs::create_dir(data.join(format!(".s3-import-{empty}"))).unwrap();
    // Not names that an import gives its folder.
    std::fs::create_dir(data.join(".s3-import-notes")).unwrap();
    std::fs::write(data.join(".s3-import-notes/a"), b"a").unwrap();

    let leftovers = api.s3_import_leftovers().await.unwrap();
    assert_eq!(leftovers.len(), 2, "{leftovers:?}");
    assert_eq!(leftovers[1].operation_id, Some(empty));
    assert_eq!((leftovers[1].bytes, &leftovers[1].refusal), (0, &None));
    let leftover = leftovers[0].clone();
    assert_eq!(leftover.path, strange);
    assert_eq!(leftover.state, S3LeftoverState::Unknown);
    assert_eq!(
        leftover.refusal.unwrap().reason,
        S3DiscardRefusalReason::NoRecord
    );
    let S3DiscardOutcome::Refused(refusal) = api.discard_s3_import(stranger).await.unwrap() else {
        panic!("a folder without a record was discarded");
    };
    assert_eq!(refusal.reason, S3DiscardRefusalReason::NoRecord);
    assert!(strange.join("weights.gguf").exists());
    // An import that failed before it stored anything left an empty folder.
    assert_eq!(
        api.discard_s3_import(empty).await.unwrap(),
        S3DiscardOutcome::Discarded { freed_bytes: 0 }
    );
    assert!(!data.join(format!(".s3-import-{empty}")).exists());
    std::fs::remove_dir_all(&strange).unwrap();

    let (folder, request) = store.desktop_request(&api, "Moved");
    let operation = request.operation_id;
    api.import_s3_model(request, S3ModelImportControl::new())
        .await
        .unwrap_err();
    close(api).await;
    // The record names the launcher data of another drive.
    edit_acquisitions(root.path(), |record| {
        record["workspace"]["root_identity"] = serde_json::json!("another-drive:1");
    });
    let api = open(root.path()).await;
    let before = files(&folder);
    let S3DiscardOutcome::Refused(refusal) = api.discard_s3_import(operation).await.unwrap() else {
        panic!("another import's folder was discarded");
    };
    assert_eq!(refusal.reason, S3DiscardRefusalReason::RecordMismatch);
    assert_eq!(files(&folder), before);
    // Once the user has deleted the folder, the record can go.
    std::fs::remove_dir_all(&folder).unwrap();
    assert_eq!(only(&api).await.refusal, None);
    assert_eq!(
        api.discard_s3_import(operation).await.unwrap(),
        S3DiscardOutcome::Discarded { freed_bytes: 0 }
    );
    assert_eq!(phase(&api, operation), AcquisitionPhase::Withdrawn);
    close(api).await;
}

#[tokio::test]
async fn a_running_import_is_not_a_leftover_and_cannot_be_discarded() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::start(STALL).await;
    let api = Arc::new(open(root.path()).await);
    let request = store.prefix_request("Running");
    let operation = request.operation_id;
    let control = S3ModelImportControl::new();
    let mut progress = control.subscribe();
    let running = tokio::spawn({
        let api = api.clone();
        let control = control.clone();
        async move { api.import_s3_prefix_model(request, control).await }
    });
    tokio::time::timeout(
        Duration::from_secs(10),
        progress.wait_for(|progress| progress.downloaded_for_current_file > 0),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(api.s3_import_leftovers().await.unwrap().is_empty());
    let S3DiscardOutcome::Refused(refusal) = api.discard_s3_import(operation).await.unwrap() else {
        panic!("a running import was discarded");
    };
    assert_eq!(refusal.reason, S3DiscardRefusalReason::Running);
    assert!(control.cancel());
    running.await.unwrap().unwrap_err();
    assert_eq!(only(&api).await.operation_id, Some(operation));
    assert!(matches!(
        api.discard_s3_import(operation).await.unwrap(),
        S3DiscardOutcome::Discarded { .. }
    ));
    close(api).await;
}

/// More published models than the persisted-import inspection looks at, and a
/// model whose publication cannot be read.
#[tokio::test]
async fn an_unknown_publication_keeps_the_files_and_a_large_library_does_not() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::start(COMPLETE).await;
    let api = open(root.path()).await;
    let (folder, request) = store.desktop_request(&api, "Published");
    let operation = request.operation_id;
    let model = api
        .import_s3_model(request, S3ModelImportControl::new())
        .await
        .unwrap()
        .model_id
        .unwrap();
    let library = api.model_library().library_root().to_path_buf();
    close(api).await;
    edit_acquisitions(root.path(), |record| {
        let lease = record["phase"]["lease"].clone();
        record["phase"] = serde_json::json!({"state": "using", "lease": lease});
    });
    let api = open(root.path()).await;
    let mut claim = api
        .model_library()
        .index()
        .get(&model)
        .unwrap()
        .expect("the published model is indexed");
    for index in 0..130 {
        claim.id = format!("llm/acme/claim-{index}");
        claim.path = claim.id.clone();
        api.model_library().index().upsert(&claim).unwrap();
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let receipt = library.join(&model).join(".pumas_import_publication.json");
        let mode = std::fs::metadata(&receipt).unwrap().permissions();
        std::fs::set_permissions(&receipt, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root reads it all the same.
        if std::fs::read(&receipt).is_err() {
            let leftover = only(&api).await;
            assert_eq!(
                leftover.refusal.unwrap().reason,
                S3DiscardRefusalReason::Unreadable
            );
            api.discard_s3_import(operation).await.unwrap_err();
            assert!(folder.join("weights.gguf").exists());
            assert!(matches!(
                phase(&api, operation),
                AcquisitionPhase::Using { .. }
            ));
        }
        std::fs::set_permissions(&receipt, mode).unwrap();
    }

    let leftover = only(&api).await;
    assert_eq!(leftover.state, S3LeftoverState::Published);
    assert_eq!(leftover.model_id.as_deref(), Some(model.as_str()));
    assert!(matches!(
        api.discard_s3_import(operation).await.unwrap(),
        S3DiscardOutcome::Discarded { .. }
    ));
    assert!(!folder.exists());
    assert!(library.join(&model).join("weights.gguf").exists());
    assert!(matches!(
        phase(&api, operation),
        AcquisitionPhase::Adopted { .. }
    ));
    close(api).await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_folder_that_cannot_be_read_hides_no_other_and_is_not_removed() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let store = Store::start(CUT).await;
    let api = open(root.path()).await;
    let (_, request) = store.desktop_request(&api, "Readable");
    let readable = request.operation_id;
    api.import_s3_model(request, S3ModelImportControl::new())
        .await
        .unwrap_err();
    let closed = Uuid::new_v4();
    let folder = api.launcher_data_dir().join(format!(".s3-import-{closed}"));
    std::fs::create_dir_all(folder.join("inner")).unwrap();
    std::fs::write(folder.join("inner/weights.gguf"), gguf()).unwrap();
    std::fs::set_permissions(folder.join("inner"), std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read_dir(folder.join("inner")).is_err() {
        let leftovers = api.s3_import_leftovers().await.unwrap();
        assert_eq!(leftovers.len(), 2, "{leftovers:?}");
        let refused = leftovers
            .iter()
            .find(|leftover| leftover.operation_id == Some(closed))
            .unwrap();
        assert_eq!(
            refused.refusal.as_ref().unwrap().reason,
            S3DiscardRefusalReason::Unreadable
        );
        api.discard_s3_import(closed).await.unwrap_err();
        assert!(matches!(
            api.discard_s3_import(readable).await.unwrap(),
            S3DiscardOutcome::Discarded { .. }
        ));
    }
    std::fs::set_permissions(folder.join("inner"), std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(folder.join("inner/weights.gguf").exists());
    close(api).await;
}

#[tokio::test]
async fn a_published_model_that_changed_since_is_not_called_a_copy() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::start(COMPLETE).await;
    let api = open(root.path()).await;
    let (folder, request) = store.desktop_request(&api, "Changed");
    let operation = request.operation_id;
    let model = api
        .import_s3_model(request, S3ModelImportControl::new())
        .await
        .unwrap()
        .model_id
        .unwrap();
    let model_dir = api.model_library().library_root().join(&model);
    close(api).await;
    edit_acquisitions(root.path(), |record| {
        let lease = record["phase"]["lease"].clone();
        record["phase"] = serde_json::json!({"state": "using", "lease": lease});
    });
    let weights = model_dir.join("weights.gguf");
    std::fs::remove_file(&weights).unwrap();
    std::fs::write(&weights, b"cut").unwrap();
    let api = open(root.path()).await;
    let leftover = only(&api).await;
    assert_eq!(leftover.state, S3LeftoverState::Unknown);
    assert_eq!(leftover.model_id.as_deref(), Some(model.as_str()));
    assert!(matches!(
        api.discard_s3_import(operation).await.unwrap(),
        S3DiscardOutcome::Discarded { .. }
    ));
    assert!(!folder.exists());
    assert_eq!(std::fs::read(&weights).unwrap(), b"cut");
    assert_eq!(phase(&api, operation), AcquisitionPhase::Withdrawn);
    close(api).await;
}
