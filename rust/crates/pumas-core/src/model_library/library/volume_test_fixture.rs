//! The library-and-second-volume fixture the volume move tests share, on
//! every platform: two roots on one filesystem, a small fake model, and the
//! move helpers.

use super::*;
use crate::api::RuntimeTasks;
use tempfile::TempDir;

pub(super) const MODEL: &str = "llm/acme/tiny";

pub(super) struct Fixture {
    pub(super) _temp: TempDir,
    pub(super) library_root: PathBuf,
    pub(super) downloads: PathBuf,
    pub(super) drive: PathBuf,
    pub(super) library: ModelLibrary,
}

pub(super) async fn open_library(root: &Path, downloads: &Path) -> ModelLibrary {
    let library = ModelLibrary::new(root).await.unwrap();
    library
        .install_mutation_authority(
            RuntimeTasks::new(),
            crate::model_library::DownloadDestinationRoot::open(library.library_root()).unwrap(),
            Arc::new(crate::model_library::DownloadPersistence::new(downloads)),
        )
        .unwrap();
    library
}

pub(super) async fn fixture_in(drive_parent: Option<&Path>) -> Fixture {
    let temp = tempfile::tempdir().unwrap();
    let downloads = temp.path().join("downloads");
    std::fs::create_dir(&downloads).unwrap();
    let library_root = temp.path().join("library");
    let library = open_library(&library_root, &downloads).await;
    let drive = match drive_parent {
        Some(parent) => parent.to_path_buf(),
        None => {
            library.allow_same_filesystem_volumes_for_tests();
            let drive = temp.path().join("drive");
            std::fs::create_dir(&drive).unwrap();
            drive
        }
    };
    Fixture {
        library_root: library.library_root().to_path_buf(),
        _temp: temp,
        downloads,
        drive,
        library,
    }
}

pub(super) async fn fixture() -> Fixture {
    fixture_in(None).await
}

/// Whether this host makes links. Without them nothing can be placed on a
/// volume, as on Windows without Developer Mode.
pub(super) fn makes_links(fixture: &Fixture) -> bool {
    let link = fixture.library_root.join("probe");
    let made = crate::model_library::volumes::filesystem::create_file_symlink(
        &fixture.library_root.join("models.db"),
        &link,
    );
    let _ = std::fs::remove_file(link);
    assert!(
        made.is_ok() || std::env::var_os("CI").is_none(),
        "CI hosts must allow links"
    );
    made.is_ok()
}

pub(super) fn weights(name: &str) -> Vec<u8> {
    // Small and distinct per file, which is what verification compares.
    format!("GGUF fake weights for {name}")
        .repeat(64)
        .into_bytes()
}

pub(super) async fn add_model(library: &ModelLibrary, model_id: &str, files: &[&str]) -> PathBuf {
    try_add_model(library, model_id, files).await.unwrap()
}

pub(super) async fn try_add_model(
    library: &ModelLibrary,
    model_id: &str,
    files: &[&str],
) -> Result<PathBuf> {
    let dir = library.library_root().join(model_id);
    std::fs::create_dir_all(&dir)?;
    for name in files {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(path, weights(name))?;
    }
    std::fs::write(dir.join("config.json"), br#"{"architectures":["Tiny"]}"#)?;
    let parts: Vec<&str> = model_id.split('/').collect();
    let metadata = ModelMetadata {
        schema_version: Some(2),
        model_id: Some(model_id.to_string()),
        model_type: Some(parts[0].to_string()),
        family: Some(parts[1].to_string()),
        cleaned_name: Some(parts[2].to_string()),
        official_name: Some(parts[2].to_string()),
        task_type_primary: Some("text-generation".into()),
        task_classification_source: Some("fixture".into()),
        task_classification_confidence: Some(1.0),
        model_type_resolution_source: Some("fixture".into()),
        model_type_resolution_confidence: Some(0.65),
        input_modalities: Some(vec!["text".into()]),
        output_modalities: Some(vec!["text".into()]),
        updated_date: Some("2026-01-02T03:04:05+00:00".into()),
        ..Default::default()
    };
    library.save_metadata(&dir, &metadata).await?;
    library.index_model_dir(&dir).await?;
    Ok(dir)
}

pub(super) async fn try_register(fixture: &Fixture) -> RegisterVolumeOutcome {
    fixture
        .library
        .register_library_volume(&fixture.drive, Some("Second drive".into()), false)
        .await
        .unwrap()
}

pub(super) async fn register(fixture: &Fixture) -> String {
    match try_register(fixture).await {
        RegisterVolumeOutcome::Registered { volume } => volume.volume_id,
        RegisterVolumeOutcome::Refused { code, reason } => panic!("{code:?}: {reason}"),
    }
}

/// Wait on the in-memory move (not the report, which would run recovery).
pub(super) async fn wait_for_move(library: &ModelLibrary, model_id: &str) -> ModelMoveStatus {
    loop {
        let entry = lock(&library.volumes.moves).get(model_id).cloned();
        if let Some(entry) = entry {
            let status = entry.snapshot();
            if (status.phase.is_terminal() || status.phase == ModelMovePhase::Interrupted)
                && status.finished_at.is_some()
            {
                return status;
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

pub(super) async fn move_and_wait(
    library: &ModelLibrary,
    model_id: &str,
    volume_id: &str,
) -> ModelMoveStatus {
    match library
        .move_model_to_volume(model_id, volume_id)
        .await
        .unwrap()
    {
        ModelMoveOutcome::Accepted { .. } => wait_for_move(library, model_id).await,
        ModelMoveOutcome::Refused { code, reason } => panic!("{code:?}: {reason}"),
    }
}

pub(super) async fn refused(
    library: &ModelLibrary,
    model_id: &str,
    volume_id: &str,
) -> (VolumeRefusalCode, String) {
    match library
        .move_model_to_volume(model_id, volume_id)
        .await
        .unwrap()
    {
        ModelMoveOutcome::Refused { code, reason } => (code, reason),
        ModelMoveOutcome::Accepted { .. } => panic!("the move was accepted"),
    }
}

pub(super) fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .unwrap()
        .file_type()
        .is_symlink()
}

pub(super) fn is_regular(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .unwrap()
        .file_type()
        .is_file()
}

/// Simulate a process exit: open the library again on the same roots, as a
/// restart does, then run startup recovery.
pub(super) async fn restart(fixture: &mut Fixture) {
    let library = open_library(&fixture.library_root, &fixture.downloads).await;
    library.allow_same_filesystem_volumes_for_tests();
    library.recover_volume_moves().await.unwrap();
    library.read_volumes(false).unwrap();
    fixture.library = library;
}

/// Close `library`, of which the caller holds no other copy, as when its
/// process ends. Windows moves and removes no folder with an open file in it,
/// and a move that has just finished may still hold the library for a moment.
pub(super) async fn close(library: ModelLibrary) {
    let open = Arc::downgrade(&library.volumes);
    drop(library);
    let closed = async {
        while open.strong_count() > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(60), closed)
        .await
        .expect("something still holds the library");
}

/// Folders of models at home on the drive, and payloads of v0.9.0.
pub(super) fn copies_on(drive: &Path) -> usize {
    let payloads = std::fs::read_dir(payloads_root(drive)).map_or(0, |entries| entries.count());
    let homes = crate::model_library::volumes::homes::folders(&volume_library(drive))
        .map_or(0, |homes| homes.len());
    payloads + homes
}

/// Place the weights of `model_id` on the volume as v0.9.0 did: in
/// `payloads/`, with its record on both drives and nothing else there.
pub(super) fn place_as_v0_9(fixture: &Fixture, model_id: &str, volume_id: &str) -> String {
    let dir = fixture.library_root.join(model_id);
    let root = fixture.drive.canonicalize().unwrap();
    let payload_id = uuid::Uuid::new_v4().to_string();
    let payload = payloads_root(&root).join(&payload_id);
    std::fs::create_dir_all(&payload).unwrap();
    let mut journal = new_journal(
        JournalKind::ToVolume,
        model_id,
        &dir,
        volume_id,
        &root,
        &payload_id,
        0,
    );
    for entry in scan_model_payload(&dir).unwrap().entries {
        let mut copied = copy_verified(
            &dir.join(entry.relative()),
            &payload.join(entry.relative()),
            &payload,
            None,
            &CopyControl::default(),
        )
        .map_err(crate::model_library::volumes::homes::copy_problem)
        .unwrap();
        copied.relative = entry.relative().to_path_buf();
        journal.files.push(copied);
    }
    let manifest = PayloadManifest::new(&journal);
    write_payload_record(&payload, &manifest).unwrap();
    fixture
        .library
        .volumes
        .journals
        .write_manifest(&manifest)
        .unwrap();
    for file in &journal.files {
        replace_with_symlink(
            &dir.join(&file.relative),
            &payload.join(&file.relative),
            &journal.move_id,
        )
        .unwrap();
    }
    payload_id
}

/// What a person has: every file of every model by what reading it gives, and
/// every record.
#[cfg(unix)]
#[derive(Debug, PartialEq)]
pub(super) struct Everything {
    pub(super) files: BTreeMap<PathBuf, String>,
    pub(super) records: BTreeMap<String, String>,
}

#[cfg(unix)]
impl Everything {
    /// Fail with the first difference, which is all a person can read.
    #[track_caller]
    pub(super) fn expect(&self, before: &Self, when: &str) {
        for (what, now, then) in [
            ("file", keyed(&self.files), keyed(&before.files)),
            ("record", self.records.clone(), before.records.clone()),
        ] {
            for name in now.keys().chain(then.keys()) {
                let lines = |all: &BTreeMap<String, String>| -> Vec<String> {
                    all.get(name)
                        .map(|text| text.lines().map(str::to_string).collect())
                        .unwrap_or_default()
                };
                let (now, then) = (lines(&now), lines(&then));
                let only = |left: &[String], right: &[String]| -> Vec<String> {
                    left.iter()
                        .filter(|line| !right.contains(line))
                        .cloned()
                        .collect()
                };
                assert!(
                    now == then,
                    "{when}: {what} {name}\n now: {:#?}\nbefore: {:#?}",
                    only(&now, &then),
                    only(&then, &now)
                );
            }
        }
    }
}

#[cfg(unix)]
fn keyed(files: &BTreeMap<PathBuf, String>) -> BTreeMap<String, String> {
    files
        .iter()
        .map(|(path, content)| (path.display().to_string(), content.clone()))
        .collect()
}

#[cfg(unix)]
pub(super) fn everything(library: &ModelLibrary) -> Everything {
    let root = library.library_root();
    let mut files = BTreeMap::new();
    for entry in WalkDir::new(root).follow_links(true) {
        let entry = entry.unwrap();
        let relative = entry.path().strip_prefix(root).unwrap().to_path_buf();
        let first = relative
            .components()
            .next()
            .map(|name| name.as_os_str().to_owned());
        if entry.file_type().is_dir()
            || first.is_none_or(|name| {
                let name = name.to_string_lossy();
                name.starts_with('.') || name.starts_with("models.db")
            })
        {
            continue;
        }
        let content = String::from_utf8_lossy(&std::fs::read(entry.path()).unwrap()).into_owned();
        files.insert(relative, content);
    }
    let records = library
        .index()
        .list_all()
        .unwrap()
        .iter()
        .map(|record| {
            let records = library.index().records(&record.id).unwrap();
            (record.id.clone(), format!("{records:#?}"))
        })
        .collect();
    Everything { files, records }
}
