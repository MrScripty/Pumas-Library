//! Library volumes with two isolated roots: archive and restore, refusals,
//! interrupted moves at every phase, and an absent volume. Model files are
//! small fakes. Set `PUMAS_TEST_CROSS_DEVICE_DIR` to a directory on another
//! filesystem than the temp directory to run the real cross-device case.
#![cfg(unix)]

use super::*;
use crate::api::RuntimeTasks;
use crate::model_library::link_registry::create_link_entry;
use crate::model_library::types::LinkType;
use crate::model_library::volumes::{LibraryVolumeIssueCode, VolumeOfflineCode};
use tempfile::TempDir;

const MODEL: &str = "llm/acme/tiny";

struct Fixture {
    _temp: TempDir,
    library_root: PathBuf,
    downloads: PathBuf,
    archive: PathBuf,
    library: ModelLibrary,
}

async fn open_library(root: &Path, downloads: &Path) -> ModelLibrary {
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

async fn fixture_in(archive_parent: Option<&Path>) -> Fixture {
    let temp = tempfile::tempdir().unwrap();
    let downloads = temp.path().join("downloads");
    std::fs::create_dir(&downloads).unwrap();
    let library_root = temp.path().join("library");
    let library = open_library(&library_root, &downloads).await;
    let archive = match archive_parent {
        Some(parent) => parent.to_path_buf(),
        None => {
            library.allow_same_filesystem_volumes_for_tests();
            let archive = temp.path().join("archive");
            std::fs::create_dir(&archive).unwrap();
            archive
        }
    };
    Fixture {
        library_root: library.library_root().to_path_buf(),
        _temp: temp,
        downloads,
        archive,
        library,
    }
}

async fn fixture() -> Fixture {
    fixture_in(None).await
}

fn weights(name: &str) -> Vec<u8> {
    // Small and distinct per file, which is what verification compares.
    format!("GGUF fake weights for {name}")
        .repeat(64)
        .into_bytes()
}

async fn add_model(library: &ModelLibrary, model_id: &str, files: &[&str]) -> PathBuf {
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

async fn register(fixture: &Fixture) -> String {
    match fixture
        .library
        .register_library_volume(&fixture.archive, Some("Archive".into()), false)
        .await
        .unwrap()
    {
        RegisterVolumeOutcome::Registered { volume } => volume.volume_id,
        RegisterVolumeOutcome::Refused { code, reason } => panic!("{code:?}: {reason}"),
    }
}

/// Wait on the in-memory move (not the report, which would run recovery).
async fn wait_for_move(library: &ModelLibrary, model_id: &str) -> ModelMoveStatus {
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

async fn move_and_wait(library: &ModelLibrary, model_id: &str, volume_id: &str) -> ModelMoveStatus {
    match library
        .move_model_to_volume(model_id, volume_id)
        .await
        .unwrap()
    {
        ModelMoveOutcome::Accepted { .. } => wait_for_move(library, model_id).await,
        ModelMoveOutcome::Refused { code, reason } => panic!("{code:?}: {reason}"),
    }
}

async fn refused(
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

fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .unwrap()
        .file_type()
        .is_symlink()
}

fn is_regular(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .unwrap()
        .file_type()
        .is_file()
}

/// Every payload path reads the complete original bytes: nothing partial
/// is ever visible through a model path.
fn assert_complete(model_dir: &Path, files: &[&str]) {
    for name in files {
        assert_eq!(
            std::fs::read(model_dir.join(name)).unwrap(),
            weights(name),
            "{name} must read complete"
        );
    }
}

fn state_dir(library_root: &Path) -> PathBuf {
    library_root.join(crate::model_library::volumes::LIBRARY_STATE_DIR)
}

fn journal_count(library_root: &Path) -> usize {
    std::fs::read_dir(state_dir(library_root).join("moves"))
        .map(|entries| entries.count())
        .unwrap_or(0)
}

fn payload_count(archive: &Path) -> usize {
    std::fs::read_dir(payloads_root(archive))
        .map(|entries| entries.count())
        .unwrap_or(0)
}

fn staging_count(root: &Path) -> usize {
    std::fs::read_dir(root.join(STAGING_DIR))
        .map(|entries| entries.count())
        .unwrap_or(0)
}

fn placement<'a>(report: &'a LibraryVolumesReport, model_id: &str) -> &'a ModelPlacement {
    report
        .placements
        .iter()
        .find(|placement| placement.model_id == model_id)
        .unwrap()
}

async fn report(library: &ModelLibrary) -> LibraryVolumesReport {
    library.list_library_volumes().await.unwrap()
}

#[tokio::test]
async fn a_model_moves_to_a_volume_and_back_keeping_its_id_and_records() {
    let fixture = fixture().await;
    let volume = register(&fixture).await;
    let files = ["model.gguf", "sub/mmproj-model.gguf"];
    let dir = add_model(&fixture.library, MODEL, &files).await;
    let primary_before = fixture.library.get_primary_model_file(MODEL);

    let status = move_and_wait(&fixture.library, MODEL, &volume).await;
    assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
    assert_eq!(status.bytes_done, status.bytes_total);
    for name in files {
        assert!(is_link(&dir.join(name)), "{name} is a placed link");
        let target = std::fs::read_link(dir.join(name)).unwrap();
        assert!(target.starts_with(payloads_root(&fixture.archive.canonicalize().unwrap())));
    }
    assert!(is_regular(&dir.join("config.json")), "descriptors stay");
    assert!(is_regular(&dir.join("metadata.json")), "records stay");
    assert_complete(&dir, &files);
    assert_eq!(journal_count(&fixture.library_root), 0);

    // Listed, resolvable, and reported where it is.
    let ids: Vec<_> = fixture
        .library
        .list_models()
        .await
        .unwrap()
        .into_iter()
        .map(|record| record.id)
        .collect();
    assert!(ids.contains(&MODEL.to_string()));
    assert_eq!(
        fixture.library.get_primary_model_file(MODEL),
        primary_before
    );
    let report = report(&fixture.library).await;
    let placement = &report.placements[0];
    assert_eq!(placement.model_id, MODEL);
    assert_eq!(placement.volume_id, volume);
    assert_eq!(placement.state, ModelPlacementState::Online);
    assert_eq!(placement.placed_files, 2);
    let archive_row = report
        .volumes
        .iter()
        .find(|v| v.volume_id == volume)
        .unwrap();
    assert_eq!(archive_row.model_count, 1);
    assert_eq!(archive_row.state, LibraryVolumeState::Online);
    assert_eq!(report.volumes[0].kind, LibraryVolumeKind::Primary);

    // An app linked to the library path reaches the archived bytes.
    let app = fixture.library_root.parent().unwrap().join("app");
    std::fs::create_dir(&app).unwrap();
    std::os::unix::fs::symlink(dir.join("model.gguf"), app.join("model.gguf")).unwrap();
    assert_eq!(
        std::fs::read(app.join("model.gguf")).unwrap(),
        weights("model.gguf")
    );

    // A rebuild keeps the row and the placement.
    fixture.library.rebuild_index().await.unwrap();
    assert!(fixture.library.index().get(MODEL).unwrap().is_some());

    let status = move_and_wait(&fixture.library, MODEL, PRIMARY_VOLUME_ID).await;
    assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
    for name in files {
        assert!(is_regular(&dir.join(name)), "{name} is back");
    }
    assert_complete(&dir, &files);
    assert_eq!(
        std::fs::read(app.join("model.gguf")).unwrap(),
        weights("model.gguf")
    );
    assert_eq!(
        payload_count(&fixture.archive),
        0,
        "the archived copy is removed"
    );
    assert_eq!(journal_count(&fixture.library_root), 0);
    assert!(
        std::fs::read_dir(state_dir(&fixture.library_root).join(PAYLOADS_DIR_NAME))
            .map(|entries| entries.count() == 0)
            .unwrap_or(true)
    );
    assert!(report_after_return(&fixture.library).await);
}

const PAYLOADS_DIR_NAME: &str = "payloads";

async fn report_after_return(library: &ModelLibrary) -> bool {
    report(library).await.placements.is_empty()
}

#[tokio::test]
async fn moves_refuse_with_codes_and_reasons() {
    let fixture = fixture().await;
    let volume = register(&fixture).await;
    let dir = add_model(&fixture.library, MODEL, &["model.gguf"]).await;

    assert_eq!(
        refused(&fixture.library, "llm/acme/absent", &volume)
            .await
            .0,
        VolumeRefusalCode::ModelNotFound
    );
    assert_eq!(
        refused(&fixture.library, MODEL, "no-such-volume").await.0,
        VolumeRefusalCode::VolumeNotFound
    );
    assert_eq!(
        refused(&fixture.library, MODEL, PRIMARY_VOLUME_ID).await.0,
        VolumeRefusalCode::AlreadyOnVolume
    );

    // Another hard link would keep the bytes on this drive.
    let elsewhere = fixture.library_root.parent().unwrap().join("hardlink.gguf");
    std::fs::hard_link(dir.join("model.gguf"), &elsewhere).unwrap();
    let (code, reason) = refused(&fixture.library, MODEL, &volume).await;
    assert_eq!(code, VolumeRefusalCode::HardLinks);
    assert!(reason.contains("model.gguf"), "{reason}");
    std::fs::remove_file(&elsewhere).unwrap();

    // An unfinished download never moves.
    std::fs::write(dir.join(".pumas_download"), b"{}").unwrap();
    assert_eq!(
        refused(&fixture.library, MODEL, &volume).await.0,
        VolumeRefusalCode::NotMovable
    );
    std::fs::remove_file(dir.join(".pumas_download")).unwrap();

    // Free space is checked against the bytes to copy, with both numbers.
    let refusal = insufficient_space(&fixture.archive, u64::MAX, "Archive").unwrap();
    assert_eq!(refusal.code, VolumeRefusalCode::InsufficientSpace);
    assert!(refusal.reason.contains("free") && refusal.reason.contains("needs"));
    assert!(insufficient_space(&fixture.archive, 1, "Archive").is_none());

    // An offline volume is refused with its reason.
    let away = fixture.archive.with_file_name("archive-away");
    std::fs::rename(&fixture.archive, &away).unwrap();
    let (code, reason) = refused(&fixture.library, MODEL, &volume).await;
    assert_eq!(code, VolumeRefusalCode::VolumeOffline);
    assert!(reason.contains("not there"), "{reason}");
    std::fs::rename(&away, &fixture.archive).unwrap();

    // A volume in use cannot be removed; an unused one can.
    assert_eq!(
        move_and_wait(&fixture.library, MODEL, &volume).await.phase,
        ModelMovePhase::Completed
    );
    assert_eq!(
        refused(&fixture.library, MODEL, &volume).await.0,
        VolumeRefusalCode::AlreadyOnVolume
    );
    match fixture
        .library
        .unregister_library_volume(&volume)
        .await
        .unwrap()
    {
        UnregisterVolumeOutcome::Refused { code, reason } => {
            assert_eq!(code, VolumeRefusalCode::VolumeInUse);
            assert!(reason.contains(MODEL), "{reason}");
        }
        other => panic!("{other:?}"),
    }
    move_and_wait(&fixture.library, MODEL, PRIMARY_VOLUME_ID).await;
    assert!(matches!(
        fixture
            .library
            .unregister_library_volume(&volume)
            .await
            .unwrap(),
        UnregisterVolumeOutcome::Unregistered { .. }
    ));
    assert!(!fixture
        .archive
        .join(crate::model_library::volumes::VOLUME_STATE_DIR)
        .exists());
}

#[tokio::test]
async fn an_absent_volume_leaves_models_listed_offline_and_never_deleted() {
    let fixture = fixture().await;
    let volume = register(&fixture).await;
    let dir = add_model(&fixture.library, MODEL, &["model.gguf"]).await;
    move_and_wait(&fixture.library, MODEL, &volume).await;
    let other = "llm/acme/other";
    let other_dir = add_model(&fixture.library, other, &["other.gguf"]).await;
    move_and_wait(&fixture.library, other, &volume).await;
    assert_eq!(payload_count(&fixture.archive), 2);
    let source = dir.join("model.gguf");

    // An app link registered against the library path.
    let app = fixture.library_root.parent().unwrap().join("app");
    std::fs::create_dir(&app).unwrap();
    std::os::unix::fs::symlink(&source, app.join("model.gguf")).unwrap();
    {
        let registry = fixture.library.link_registry().read().await;
        registry
            .register(create_link_entry(
                MODEL,
                &source,
                app.join("model.gguf"),
                LinkType::Symlink,
                "comfyui",
                None,
            ))
            .await
            .unwrap();
    }

    // Unplug: the directory is gone. Then an unmounted mount point.
    let away = fixture.archive.with_file_name("archive-unplugged");
    std::fs::rename(&fixture.archive, &away).unwrap();
    assert!(!source.exists(), "the placed link dangles");

    let report = report(&fixture.library).await;
    let row = report
        .volumes
        .iter()
        .find(|v| v.volume_id == volume)
        .unwrap();
    assert_eq!(row.state, LibraryVolumeState::Offline);
    assert_eq!(row.offline_code, Some(VolumeOfflineCode::RootMissing));
    assert_eq!(
        placement(&report, MODEL).state,
        ModelPlacementState::Offline
    );
    assert!(placement(&report, MODEL).reason.is_some());

    // Listing, rebuilding and consistency keep the model.
    fixture.library.rebuild_index().await.unwrap();
    assert!(fixture.library.index().get(MODEL).unwrap().is_some());
    let ids: Vec<_> = fixture
        .library
        .list_models()
        .await
        .unwrap()
        .into_iter()
        .map(|record| record.id)
        .collect();
    assert!(ids.contains(&MODEL.to_string()));
    // config.json and the archived weight: archived, not empty.
    assert_eq!(count_payload_files_in_model_dir(&dir), 2);
    let metadata: ModelMetadata = atomic_read_json(&dir.join("metadata.json"))
        .unwrap()
        .unwrap();
    let projection = download_projection_status(
        &dir,
        &ModelMetadata {
            expected_files: Some(vec!["model.gguf".into()]),
            ..metadata
        },
    );
    assert!(
        !projection.incomplete,
        "an offline archived file is not missing"
    );
    assert!(fixture.library.cleanup_duplicate_repo_entries().is_ok());
    assert!(dir.join("metadata.json").exists());

    // App links into it are not "broken" and are not cleaned away.
    let removed = fixture
        .library
        .link_registry()
        .read()
        .await
        .cleanup_broken()
        .await
        .unwrap();
    assert!(removed.is_empty(), "{removed:?}");
    let health = fixture
        .library
        .link_registry()
        .read()
        .await
        .health()
        .await
        .unwrap();
    assert!(health.broken_links.is_empty());
    assert_eq!(health.warnings.len(), 1);

    // Offline archived files leave no evidence to classify by: the model is
    // not relocated.
    assert!(fixture.library.volume_move_holds(MODEL, &dir));

    // Deleting a model while its volume is away is allowed. Its archived
    // copy is removed when the volume is connected; until then that waits
    // without holding anything, and the report says so.
    fixture.library.delete_model(other, false).await.unwrap();
    assert!(!other_dir.exists());
    assert_eq!(journal_count(&fixture.library_root), 1);
    let pending = self::report(&fixture.library).await;
    assert!(
        pending
            .issues
            .iter()
            .any(|issue| issue.code == LibraryVolumeIssueCode::CleanupPending
                && issue.model_id.as_deref() == Some(other)),
        "{:?}",
        pending.issues
    );
    assert!(
        pending
            .moves
            .iter()
            .all(|status| status.phase != ModelMovePhase::Interrupted),
        "cleanup is not an interrupted move: {:?}",
        pending.moves
    );
    assert!(dir.join("metadata.json").exists());

    // A mount point left behind (empty) is a different reason, still offline.
    std::fs::create_dir(&fixture.archive).unwrap();
    let report_now = self::report(&fixture.library).await;
    let row = report_now
        .volumes
        .iter()
        .find(|v| v.volume_id == volume)
        .unwrap();
    assert_eq!(row.offline_code, Some(VolumeOfflineCode::MarkerMissing));
    std::fs::remove_dir(&fixture.archive).unwrap();

    // The volume returns: the model is usable again, nothing was lost, and
    // the deleted model's archived copy is removed.
    std::fs::rename(&away, &fixture.archive).unwrap();
    assert_complete(&dir, &["model.gguf"]);
    assert_eq!(
        std::fs::read(app.join("model.gguf")).unwrap(),
        weights("model.gguf")
    );
    let report_back = self::report(&fixture.library).await;
    assert_eq!(
        placement(&report_back, MODEL).state,
        ModelPlacementState::Online
    );
    assert!(report_back.issues.is_empty(), "{:?}", report_back.issues);
    assert_eq!(payload_count(&fixture.archive), 1);
    assert_eq!(journal_count(&fixture.library_root), 0);
    assert!(!fixture.library.volume_move_holds(MODEL, &dir));

    // Deleting it now removes the archived copy too.
    fixture.library.delete_model(MODEL, false).await.unwrap();
    assert!(!dir.exists());
    assert_eq!(payload_count(&fixture.archive), 0);
    assert_eq!(journal_count(&fixture.library_root), 0);
}

/// The phases a move can stop at, and how far it got in each.
fn crash_points() -> Vec<(JournalPhase, usize)> {
    vec![
        (JournalPhase::Copying, 0),
        (JournalPhase::Copying, 1),
        (JournalPhase::Verified, 0),
        (JournalPhase::Switching, 0),
        (JournalPhase::Switching, 1),
    ]
}

/// Simulate a process exit: drop the library and open it again on the same
/// roots, as a restart does, then run startup recovery.
async fn restart(fixture: &mut Fixture) {
    let library = open_library(&fixture.library_root, &fixture.downloads).await;
    library.allow_same_filesystem_volumes_for_tests();
    library.recover_volume_moves().await.unwrap();
    fixture.library = library;
}

#[tokio::test]
async fn a_move_to_a_volume_interrupted_at_any_phase_recovers_on_restart() {
    let files = ["a.gguf", "b.gguf"];
    for point in crash_points() {
        let mut fixture = fixture().await;
        let volume = register(&fixture).await;
        let dir = add_model(&fixture.library, MODEL, &files).await;
        fixture.library.set_volume_crash_point(Some(point));
        let status = move_and_wait(&fixture.library, MODEL, &volume).await;
        assert_eq!(status.phase, ModelMovePhase::Interrupted, "{point:?}");
        // Mid-crash: every path still reads complete bytes.
        assert_complete(&dir, &files);
        assert_eq!(journal_count(&fixture.library_root), 1, "{point:?}");

        restart(&mut fixture).await;
        assert_complete(&dir, &files);
        assert_eq!(journal_count(&fixture.library_root), 0, "{point:?}");
        let volume_state = fixture
            .archive
            .join(crate::model_library::volumes::VOLUME_STATE_DIR);
        assert_eq!(staging_count(&volume_state), 0, "{point:?}");
        if point.0 == JournalPhase::Switching {
            // The copy was verified before the switch began: roll forward.
            for name in files {
                assert!(is_link(&dir.join(name)), "{point:?} {name}");
            }
            assert_eq!(payload_count(&fixture.archive), 1);
        } else {
            // The source was never touched: the copy is discarded.
            for name in files {
                assert!(is_regular(&dir.join(name)), "{point:?} {name}");
            }
            assert_eq!(payload_count(&fixture.archive), 0, "{point:?}");
        }
        // No hidden switch links are left behind.
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().contains("pumas-move"))
            .collect();
        assert!(leftovers.is_empty(), "{point:?}");
    }
}

#[tokio::test]
async fn a_move_back_interrupted_at_any_phase_recovers_on_restart() {
    let files = ["a.gguf", "b.gguf"];
    let mut points = crash_points();
    points.push((JournalPhase::Cleaning, 0));
    for point in points {
        let mut fixture = fixture().await;
        let volume = register(&fixture).await;
        let dir = add_model(&fixture.library, MODEL, &files).await;
        move_and_wait(&fixture.library, MODEL, &volume).await;
        fixture.library.set_volume_crash_point(Some(point));
        let status = move_and_wait(&fixture.library, MODEL, PRIMARY_VOLUME_ID).await;
        assert_eq!(status.phase, ModelMovePhase::Interrupted, "{point:?}");
        assert_complete(&dir, &files);

        restart(&mut fixture).await;
        assert_complete(&dir, &files);
        assert_eq!(journal_count(&fixture.library_root), 0, "{point:?}");
        assert_eq!(
            staging_count(&state_dir(&fixture.library_root)),
            0,
            "{point:?}"
        );
        if matches!(point.0, JournalPhase::Switching | JournalPhase::Cleaning) {
            for name in files {
                assert!(is_regular(&dir.join(name)), "{point:?} {name}");
            }
            assert_eq!(payload_count(&fixture.archive), 0, "{point:?}");
        } else {
            for name in files {
                assert!(is_link(&dir.join(name)), "{point:?} {name}");
            }
            assert_eq!(payload_count(&fixture.archive), 1, "{point:?}");
        }
    }
}

#[tokio::test]
async fn recovery_waits_for_an_offline_volume_and_finishes_when_it_returns() {
    let mut fixture = fixture().await;
    let volume = register(&fixture).await;
    let files = ["a.gguf", "b.gguf"];
    let dir = add_model(&fixture.library, MODEL, &files).await;
    fixture
        .library
        .set_volume_crash_point(Some((JournalPhase::Switching, 1)));
    move_and_wait(&fixture.library, MODEL, &volume).await;

    let away = fixture.archive.with_file_name("archive-away");
    std::fs::rename(&fixture.archive, &away).unwrap();
    restart(&mut fixture).await;
    assert_eq!(
        journal_count(&fixture.library_root),
        1,
        "kept while offline"
    );
    assert!(is_regular(&dir.join("b.gguf")), "the original is kept");
    let report_offline = report(&fixture.library).await;
    let interrupted = report_offline
        .moves
        .iter()
        .find(|status| status.model_id == MODEL)
        .unwrap();
    assert_eq!(interrupted.phase, ModelMovePhase::Interrupted);
    assert!(interrupted.reason.as_deref().unwrap().contains("volume"));
    assert_eq!(
        report_offline.placements[0].state,
        ModelPlacementState::Interrupted
    );
    assert!(matches!(
        fixture
            .library
            .move_model_to_volume(MODEL, PRIMARY_VOLUME_ID)
            .await
            .unwrap(),
        ModelMoveOutcome::Refused {
            code: VolumeRefusalCode::MoveInProgress,
            ..
        }
    ));

    std::fs::rename(&away, &fixture.archive).unwrap();
    let report_back = report(&fixture.library).await;
    assert!(report_back.moves.is_empty(), "{:?}", report_back.moves);
    assert_eq!(journal_count(&fixture.library_root), 0);
    for name in files {
        assert!(is_link(&dir.join(name)));
    }
    assert_complete(&dir, &files);
}

#[tokio::test]
async fn a_model_changed_during_the_copy_is_not_switched() {
    let fixture = fixture().await;
    let volume = register(&fixture).await;
    let dir = add_model(&fixture.library, MODEL, &["model.gguf"]).await;
    let plan = fixture.library.plan_move(MODEL, &volume).unwrap().unwrap();
    // Rewritten after the plan, before the switch.
    std::fs::write(dir.join("model.gguf"), b"new weights").unwrap();
    let entry = fixture.library.volumes.begin(&plan).unwrap();
    let library = fixture.library.clone();
    let end = tokio::task::spawn_blocking(move || library.execute_move(&plan, &entry))
        .await
        .unwrap();
    assert!(matches!(
        end,
        MoveEnd::Failed(VolumeRefusalCode::ChangedDuringMove, _)
    ));
    assert_eq!(
        std::fs::read(dir.join("model.gguf")).unwrap(),
        b"new weights"
    );
    assert_eq!(payload_count(&fixture.archive), 0);
    assert_eq!(journal_count(&fixture.library_root), 0);
}

#[tokio::test]
async fn a_cancelled_move_leaves_the_model_unchanged() {
    let fixture = fixture().await;
    let volume = register(&fixture).await;
    let dir = add_model(&fixture.library, MODEL, &["model.gguf"]).await;
    let plan = fixture.library.plan_move(MODEL, &volume).unwrap().unwrap();
    let entry = fixture.library.volumes.begin(&plan).unwrap();
    assert!(matches!(
        fixture.library.cancel_model_move(MODEL).await.unwrap(),
        ModelMoveOutcome::Accepted { .. }
    ));
    let library = fixture.library.clone();
    let end = tokio::task::spawn_blocking(move || library.execute_move(&plan, &entry))
        .await
        .unwrap();
    assert!(matches!(end, MoveEnd::Cancelled));
    assert!(is_regular(&dir.join("model.gguf")));
    assert_complete(&dir, &["model.gguf"]);
    assert_eq!(payload_count(&fixture.archive), 0);
    assert_eq!(journal_count(&fixture.library_root), 0);
    assert_eq!(
        staging_count(
            &fixture
                .archive
                .join(crate::model_library::volumes::VOLUME_STATE_DIR)
        ),
        0
    );
}

#[tokio::test]
async fn a_damaged_archive_is_detected_on_the_way_back() {
    let fixture = fixture().await;
    let volume = register(&fixture).await;
    let dir = add_model(&fixture.library, MODEL, &["model.gguf"]).await;
    move_and_wait(&fixture.library, MODEL, &volume).await;
    let archived = std::fs::read_link(dir.join("model.gguf")).unwrap();
    let mut bytes = std::fs::read(&archived).unwrap();
    bytes[0] ^= 0xff;
    std::fs::write(&archived, bytes).unwrap();

    let status = move_and_wait(&fixture.library, MODEL, PRIMARY_VOLUME_ID).await;
    assert_eq!(status.phase, ModelMovePhase::Failed);
    assert_eq!(
        status.reason_code,
        Some(VolumeRefusalCode::VerificationFailed)
    );
    assert!(is_link(&dir.join("model.gguf")), "nothing was switched");
    assert_eq!(staging_count(&state_dir(&fixture.library_root)), 0);
}

#[tokio::test]
async fn links_follow_a_volume_found_at_a_new_root() {
    // A real remount needs a second mount; this exercises the step recovery
    // takes once the volume is found elsewhere: links are re-pointed.
    let fixture = fixture().await;
    let volume = register(&fixture).await;
    let dir = add_model(&fixture.library, MODEL, &["model.gguf"]).await;
    move_and_wait(&fixture.library, MODEL, &volume).await;
    let old_root = fixture.archive.canonicalize().unwrap();
    let new_root = fixture.archive.with_file_name("archive-elsewhere");
    std::fs::rename(&fixture.archive, &new_root).unwrap();
    let new_root = new_root.canonicalize().unwrap();
    assert!(!dir.join("model.gguf").exists());

    assert_eq!(
        fixture.library.repoint_volume_links(&old_root, &new_root),
        0
    );
    assert_complete(&dir, &["model.gguf"]);
    let target = std::fs::read_link(dir.join("model.gguf")).unwrap();
    assert!(target.starts_with(&new_root));
}

/// The drive is unmounted after the move was planned: its empty mount point
/// is never written to, and the model is not changed.
#[tokio::test]
async fn a_volume_unmounted_before_the_copy_is_never_written_to() {
    let fixture = fixture().await;
    let volume = register(&fixture).await;
    let files = ["a.gguf", "b.gguf"];
    let dir = add_model(&fixture.library, MODEL, &files).await;
    let plan = fixture.library.plan_move(MODEL, &volume).unwrap().unwrap();

    let away = fixture.archive.with_file_name("archive-unmounted");
    std::fs::rename(&fixture.archive, &away).unwrap();
    std::fs::create_dir(&fixture.archive).unwrap();
    let entry = fixture.library.volumes.begin(&plan).unwrap();
    let end = fixture.library.execute_move(&plan, &entry);
    entry.set_phase(ModelMovePhase::Failed);
    assert!(
        matches!(end, MoveEnd::Failed(VolumeRefusalCode::VolumeOffline, _)),
        "the move must fail as offline"
    );
    assert!(
        std::fs::read_dir(&fixture.archive)
            .unwrap()
            .next()
            .is_none(),
        "nothing is written to the mount point"
    );
    for name in files {
        assert!(is_regular(&dir.join(name)));
    }
    assert_complete(&dir, &files);

    // Mounted again: the leftover journal is cleared and moves work.
    std::fs::remove_dir(&fixture.archive).unwrap();
    std::fs::rename(&away, &fixture.archive).unwrap();
    self::report(&fixture.library).await;
    assert_eq!(journal_count(&fixture.library_root), 0);
    let status = move_and_wait(&fixture.library, MODEL, &volume).await;
    assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
    assert_complete(&dir, &files);
}

/// The volume disappears while the switch waits for the library lock: the
/// originals are never replaced, and the copy is removed once it returns.
#[tokio::test]
async fn a_volume_lost_before_the_switch_keeps_the_originals() {
    let fixture = fixture().await;
    let volume = register(&fixture).await;
    let files = ["a.gguf", "b.gguf"];
    let dir = add_model(&fixture.library, MODEL, &files).await;
    let (archive, away) = (
        fixture.archive.clone(),
        fixture.archive.with_file_name("archive-lost"),
    );
    fixture.library.set_before_switch(Box::new(move |_| {
        std::fs::rename(&archive, &away).unwrap();
        std::fs::create_dir(&archive).unwrap();
    }));
    let status = move_and_wait(&fixture.library, MODEL, &volume).await;
    assert_eq!(status.phase, ModelMovePhase::Failed, "{status:?}");
    assert_eq!(status.reason_code, Some(VolumeRefusalCode::VolumeOffline));
    for name in files {
        assert!(is_regular(&dir.join(name)), "{name} must stay the original");
    }
    assert_complete(&dir, &files);
    assert_eq!(journal_count(&fixture.library_root), 1, "cleanup waits");

    std::fs::remove_dir(&fixture.archive).unwrap();
    std::fs::rename(
        fixture.archive.with_file_name("archive-lost"),
        &fixture.archive,
    )
    .unwrap();
    self::report(&fixture.library).await;
    assert_eq!(journal_count(&fixture.library_root), 0);
    assert_eq!(payload_count(&fixture.archive), 0);
}

/// A verified copy damaged on the volume before the switch is caught.
#[tokio::test]
async fn a_copy_damaged_before_the_switch_is_not_switched_to() {
    let fixture = fixture().await;
    let volume = register(&fixture).await;
    let dir = add_model(&fixture.library, MODEL, &["model.gguf"]).await;
    let archive = fixture.archive.clone();
    fixture.library.set_before_switch(Box::new(move |_| {
        let payloads = archive
            .join(crate::model_library::volumes::VOLUME_STATE_DIR)
            .join(crate::model_library::volumes::PAYLOADS_DIR);
        let payload = std::fs::read_dir(payloads)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        std::fs::write(payload.join("model.gguf"), b"short").unwrap();
    }));
    let status = move_and_wait(&fixture.library, MODEL, &volume).await;
    assert_eq!(status.phase, ModelMovePhase::Failed, "{status:?}");
    assert_eq!(
        status.reason_code,
        Some(VolumeRefusalCode::VerificationFailed)
    );
    assert!(is_regular(&dir.join("model.gguf")));
    assert_complete(&dir, &["model.gguf"]);
    assert_eq!(payload_count(&fixture.archive), 0);
}

/// Unregistering a volume while a model moves to it is refused.
#[tokio::test]
async fn a_volume_cannot_be_unregistered_during_a_move() {
    let fixture = fixture().await;
    let volume = register(&fixture).await;
    let dir = add_model(&fixture.library, MODEL, &["model.gguf"]).await;
    let outcome = Arc::new(StdMutex::new(None));
    let (seen, volume_id) = (outcome.clone(), volume.clone());
    fixture.library.set_before_switch(Box::new(move |library| {
        *seen.lock().unwrap() = Some(library.unregister_library_volume_sync(&volume_id).unwrap());
    }));
    let status = move_and_wait(&fixture.library, MODEL, &volume).await;
    assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
    assert!(matches!(
        outcome.lock().unwrap().take(),
        Some(UnregisterVolumeOutcome::Refused {
            code: VolumeRefusalCode::VolumeInUse,
            ..
        })
    ));
    assert!(is_link(&dir.join("model.gguf")));
    assert_complete(&dir, &["model.gguf"]);
}

/// Two model directories link to one payload (a directory copied with its
/// links): deleting or returning one never removes bytes the other uses.
#[tokio::test]
async fn a_payload_shared_by_two_models_is_kept_until_neither_uses_it() {
    let fixture = fixture().await;
    let volume = register(&fixture).await;
    let dir = add_model(&fixture.library, MODEL, &["model.gguf"]).await;
    move_and_wait(&fixture.library, MODEL, &volume).await;
    let copy = "llm/acme/copied";
    let copy_dir = add_model(&fixture.library, copy, &["model.gguf"]).await;
    std::fs::remove_file(copy_dir.join("model.gguf")).unwrap();
    std::os::unix::fs::symlink(
        std::fs::read_link(dir.join("model.gguf")).unwrap(),
        copy_dir.join("model.gguf"),
    )
    .unwrap();

    fixture.library.delete_model(MODEL, false).await.unwrap();
    assert_eq!(payload_count(&fixture.archive), 1, "the copy still uses it");
    assert_complete(&copy_dir, &["model.gguf"]);

    let status = move_and_wait(&fixture.library, copy, PRIMARY_VOLUME_ID).await;
    assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
    assert!(is_regular(&copy_dir.join("model.gguf")));
    assert_complete(&copy_dir, &["model.gguf"]);
    assert_eq!(payload_count(&fixture.archive), 0);
}

/// A lost volume registry: registering the folder again adopts the volume
/// under its own ID, so archived models are online again.
#[tokio::test]
async fn a_lost_registry_is_recovered_by_registering_the_folder_again() {
    let fixture = fixture().await;
    let volume = register(&fixture).await;
    let dir = add_model(&fixture.library, MODEL, &["model.gguf"]).await;
    move_and_wait(&fixture.library, MODEL, &volume).await;
    let state = state_dir(&fixture.library_root);
    for entry in std::fs::read_dir(&state).unwrap() {
        let path = entry.unwrap().path();
        if path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("volumes.json"))
        {
            std::fs::remove_file(path).unwrap();
        }
    }
    assert_eq!(
        self::report(&fixture.library).await.placements[0].state,
        ModelPlacementState::Offline
    );
    assert_eq!(register(&fixture).await, volume);
    assert_eq!(
        self::report(&fixture.library).await.placements[0].state,
        ModelPlacementState::Online
    );
    assert_complete(&dir, &["model.gguf"]);
}

/// Archived bytes nothing links to and journals that cannot be read are
/// reported, never acted on.
#[tokio::test]
async fn unreferenced_payloads_and_unreadable_journals_are_reported() {
    let fixture = fixture().await;
    let volume = register(&fixture).await;
    let dir = add_model(&fixture.library, MODEL, &["model.gguf"]).await;
    move_and_wait(&fixture.library, MODEL, &volume).await;
    // A re-download replaced the link with a regular file.
    std::fs::remove_file(dir.join("model.gguf")).unwrap();
    std::fs::write(dir.join("model.gguf"), weights("model.gguf")).unwrap();
    let moves = state_dir(&fixture.library_root).join(crate::model_library::volumes::MOVES_DIR);
    std::fs::create_dir_all(&moves).unwrap();
    std::fs::write(moves.join("broken.json"), b"{").unwrap();

    let report = self::report(&fixture.library).await;
    let codes: Vec<_> = report.issues.iter().map(|issue| issue.code).collect();
    assert!(
        codes.contains(&LibraryVolumeIssueCode::UnreferencedPayload),
        "{codes:?}"
    );
    assert!(
        codes.contains(&LibraryVolumeIssueCode::UnreadableJournal),
        "{codes:?}"
    );
    let unreferenced = report
        .issues
        .iter()
        .find(|issue| issue.code == LibraryVolumeIssueCode::UnreferencedPayload)
        .unwrap();
    assert_eq!(unreferenced.model_id.as_deref(), Some(MODEL));
    assert!(unreferenced.bytes.unwrap() > 0);
    assert_eq!(payload_count(&fixture.archive), 1, "reported, not removed");
    assert!(moves.join("broken.json").exists());
}

/// Volume staging is Pumas's state: orphan adoption never takes it as a
/// model.
#[tokio::test]
async fn orphan_adoption_skips_library_volume_staging() {
    let fixture = fixture().await;
    let staged = state_dir(&fixture.library_root)
        .join("staging")
        .join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(&staged).unwrap();
    std::fs::write(staged.join("model.gguf"), weights("model.gguf")).unwrap();
    let importer = crate::model_library::ModelImporter::new(Arc::new(fixture.library.clone()));
    assert!(importer.orphan_candidates().is_empty());
}

#[tokio::test]
async fn a_real_second_filesystem_archives_and_restores() {
    let Some(base) = std::env::var_os("PUMAS_TEST_CROSS_DEVICE_DIR").map(PathBuf::from) else {
        eprintln!("PUMAS_TEST_CROSS_DEVICE_DIR is not set; skipping the cross-device case");
        return;
    };
    std::fs::create_dir_all(&base).unwrap();
    let archive = tempfile::tempdir_in(&base).unwrap();
    let fixture = fixture_in(Some(archive.path())).await;
    {
        use std::os::unix::fs::MetadataExt;
        let library_dev = std::fs::metadata(&fixture.library_root).unwrap().dev();
        let archive_dev = std::fs::metadata(archive.path()).unwrap().dev();
        assert_ne!(
            library_dev, archive_dev,
            "PUMAS_TEST_CROSS_DEVICE_DIR must be on another filesystem than the temp directory"
        );
    }
    // Production rules apply: no same-filesystem allowance here.
    let volume = register(&fixture).await;
    let files = ["model.gguf", "nested/weights.safetensors"];
    let dir = add_model(&fixture.library, MODEL, &files).await;

    let status = move_and_wait(&fixture.library, MODEL, &volume).await;
    assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
    for name in files {
        assert!(is_link(&dir.join(name)));
    }
    assert_complete(&dir, &files);
    // A hard link cannot reach the archived bytes across filesystems.
    let archived = std::fs::read_link(dir.join("model.gguf")).unwrap();
    let error = std::fs::hard_link(&archived, dir.join("hard.gguf")).unwrap_err();
    assert!(crate::model_library::mapper::is_cross_device(&error));

    // Unplug, then return.
    let away = archive.path().with_file_name(format!(
        "{}-away",
        archive.path().file_name().unwrap().to_string_lossy()
    ));
    std::fs::rename(archive.path(), &away).unwrap();
    let offline = report(&fixture.library).await;
    assert_eq!(offline.placements[0].state, ModelPlacementState::Offline);
    std::fs::rename(&away, archive.path()).unwrap();

    let status = move_and_wait(&fixture.library, MODEL, PRIMARY_VOLUME_ID).await;
    assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
    for name in files {
        assert!(is_regular(&dir.join(name)));
    }
    assert_complete(&dir, &files);
    assert_eq!(payload_count(archive.path()), 0);
    assert!(matches!(
        fixture
            .library
            .unregister_library_volume(&volume)
            .await
            .unwrap(),
        UnregisterVolumeOutcome::Unregistered { .. }
    ));
}
