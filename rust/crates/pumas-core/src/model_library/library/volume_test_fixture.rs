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
    /// Read by the restart helpers of the Unix-only move tests.
    #[cfg_attr(not(unix), allow(dead_code))]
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

pub(super) fn weights(name: &str) -> Vec<u8> {
    // Small and distinct per file, which is what verification compares.
    format!("GGUF fake weights for {name}")
        .repeat(64)
        .into_bytes()
}

pub(super) async fn add_model(library: &ModelLibrary, model_id: &str, files: &[&str]) -> PathBuf {
    let dir = library.library_root().join(model_id);
    std::fs::create_dir_all(&dir).unwrap();
    for name in files {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, weights(name)).unwrap();
    }
    std::fs::write(dir.join("config.json"), br#"{"architectures":["Tiny"]}"#).unwrap();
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
        ..Default::default()
    };
    library.save_metadata(&dir, &metadata).await.unwrap();
    library.index_model_dir(&dir).await.unwrap();
    dir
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
