//! Library volumes with two isolated roots: a model moved to a volume and
//! back, refusals, interrupted moves at every phase, and an absent volume.
//! Model files are small fakes. Set `PUMAS_TEST_CROSS_DEVICE_DIR` to a directory on another
//! filesystem than the temp directory to run the real cross-device case.
#![cfg(unix)]

use super::volume_test_fixture::*;
use super::*;
use crate::model_library::link_registry::create_link_entry;
use crate::model_library::types::LinkType;
use crate::model_library::volumes::{LibraryVolumeIssueCode, VolumeOfflineCode};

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

fn payload_count(drive: &Path) -> usize {
    copies_on(drive)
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
        assert!(target.starts_with(volume_library(&fixture.drive.canonicalize().unwrap())));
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
    let drive_row = report
        .volumes
        .iter()
        .find(|v| v.volume_id == volume)
        .unwrap();
    assert_eq!(drive_row.model_count, 1);
    assert_eq!(drive_row.state, LibraryVolumeState::Online);
    assert_eq!(report.volumes[0].kind, LibraryVolumeKind::Primary);
    assert_eq!(report.volumes[0].label, "Main volume");
    assert_eq!(drive_row.kind, LibraryVolumeKind::Additional);

    // An app linked to the library path reaches the placed bytes.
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
        payload_count(&fixture.drive),
        0,
        "the placed copy is removed"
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
    let refusal = insufficient_space(&fixture.drive, u64::MAX, "Second drive").unwrap();
    assert_eq!(refusal.code, VolumeRefusalCode::InsufficientSpace);
    assert!(refusal.reason.contains("free") && refusal.reason.contains("needed"));
    assert!(insufficient_space(&fixture.drive, 1, "Second drive").is_none());

    // An offline volume is refused with its reason.
    let away = fixture.drive.with_file_name("drive-away");
    std::fs::rename(&fixture.drive, &away).unwrap();
    let (code, reason) = refused(&fixture.library, MODEL, &volume).await;
    assert_eq!(code, VolumeRefusalCode::VolumeOffline);
    assert!(reason.contains("not there"), "{reason}");
    std::fs::rename(&away, &fixture.drive).unwrap();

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
        .drive
        .join(crate::model_library::volumes::VOLUME_STATE_DIR)
        .exists());
}

#[tokio::test]
async fn an_absent_volume_leaves_models_listed_offline_and_never_deleted() {
    let fixture = fixture().await;
    let volume = register(&fixture).await;
    let dir = add_model(&fixture.library, MODEL, &["model.gguf"]).await;
    move_and_wait(&fixture.library, MODEL, &volume).await;
    assert_eq!(fixture.library.files_unavailable(MODEL).unwrap(), None);
    let other = "llm/acme/other";
    let other_dir = add_model(&fixture.library, other, &["other.gguf"]).await;
    place_as_v0_9(&fixture, other, &volume);
    assert_eq!(payload_count(&fixture.drive), 2);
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
    let away = fixture.drive.with_file_name("drive-unplugged");
    std::fs::rename(&fixture.drive, &away).unwrap();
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
    assert_eq!(
        fixture.library.files_unavailable(MODEL).unwrap(),
        placement(&report, MODEL).reason
    );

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
    // config.json and the placed weight: on another volume, not empty.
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
        "an offline placed file is not missing"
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

    // Offline placed files leave no evidence to classify by: the model is
    // not relocated.
    assert!(fixture.library.volume_move_holds(MODEL, &dir));

    // The volume holds the records of a model that is at home there, so
    // the model cannot be deleted while the volume is away.
    let refused = fixture
        .library
        .delete_model(MODEL, false)
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("not available"), "{refused}");
    assert!(dir.join("metadata.json").exists());
    assert_eq!(journal_count(&fixture.library_root), 0);

    // A model that v0.9.0 placed has its records here and can be deleted.
    // Its placed copy is removed when the volume is connected; until then
    // that waits without holding anything, and the report says so.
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
    std::fs::create_dir(&fixture.drive).unwrap();
    let report_now = self::report(&fixture.library).await;
    let row = report_now
        .volumes
        .iter()
        .find(|v| v.volume_id == volume)
        .unwrap();
    assert_eq!(row.offline_code, Some(VolumeOfflineCode::MarkerMissing));
    std::fs::remove_dir(&fixture.drive).unwrap();

    // The volume returns: the model is usable again, nothing was lost, and
    // the deleted model's placed copy is removed.
    std::fs::rename(&away, &fixture.drive).unwrap();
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
    assert_eq!(payload_count(&fixture.drive), 1);
    assert_eq!(journal_count(&fixture.library_root), 0);
    assert!(!fixture.library.volume_move_holds(MODEL, &dir));

    // Deleting it now removes the placed copy too.
    fixture.library.delete_model(MODEL, false).await.unwrap();
    assert!(!dir.exists());
    assert_eq!(payload_count(&fixture.drive), 0);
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
            .drive
            .join(crate::model_library::volumes::VOLUME_STATE_DIR);
        assert_eq!(staging_count(&volume_state), 0, "{point:?}");
        if point.0 == JournalPhase::Switching {
            // The copy was verified before the switch began: roll forward.
            for name in files {
                assert!(is_link(&dir.join(name)), "{point:?} {name}");
            }
            assert_eq!(payload_count(&fixture.drive), 1);
        } else {
            // The source was never touched: the copy is discarded.
            for name in files {
                assert!(is_regular(&dir.join(name)), "{point:?} {name}");
            }
            assert_eq!(payload_count(&fixture.drive), 0, "{point:?}");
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
        let failures = format!("{:?}", lock(&fixture.library.volumes.recovery_failures));
        assert_eq!(
            journal_count(&fixture.library_root),
            0,
            "{point:?} {failures}"
        );
        assert_eq!(
            staging_count(&state_dir(&fixture.library_root)),
            0,
            "{point:?}"
        );
        if matches!(point.0, JournalPhase::Switching | JournalPhase::Cleaning) {
            for name in files {
                assert!(is_regular(&dir.join(name)), "{point:?} {name}");
            }
            assert_eq!(payload_count(&fixture.drive), 0, "{point:?}");
        } else {
            for name in files {
                assert!(is_link(&dir.join(name)), "{point:?} {name}");
            }
            assert_eq!(payload_count(&fixture.drive), 1, "{point:?}");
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

    let away = fixture.drive.with_file_name("drive-away");
    std::fs::rename(&fixture.drive, &away).unwrap();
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

    std::fs::rename(&away, &fixture.drive).unwrap();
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
    assert_eq!(payload_count(&fixture.drive), 0);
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
    assert_eq!(payload_count(&fixture.drive), 0);
    assert_eq!(journal_count(&fixture.library_root), 0);
    assert_eq!(
        staging_count(
            &fixture
                .drive
                .join(crate::model_library::volumes::VOLUME_STATE_DIR)
        ),
        0
    );
}

#[tokio::test]
async fn a_damaged_placed_copy_is_detected_on_the_way_back() {
    let fixture = fixture().await;
    let volume = register(&fixture).await;
    let dir = add_model(&fixture.library, MODEL, &["model.gguf"]).await;
    move_and_wait(&fixture.library, MODEL, &volume).await;
    let placed = std::fs::read_link(dir.join("model.gguf")).unwrap();
    let mut bytes = std::fs::read(&placed).unwrap();
    bytes[0] ^= 0xff;
    std::fs::write(&placed, bytes).unwrap();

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
    let new_root = fixture.drive.with_file_name("drive-elsewhere");
    std::fs::rename(&fixture.drive, &new_root).unwrap();
    let new_root = new_root.canonicalize().unwrap();
    assert!(!dir.join("model.gguf").exists());

    let registered = fixture.library.volumes.registry().load().unwrap();
    let links = fixture.library.links_into_volumes(&registered).unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].volume_id, volume);
    let failed = fixture
        .library
        .repoint_volume_links(links.iter(), &new_root);
    assert_eq!(failed, 0);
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

    let away = fixture.drive.with_file_name("drive-unmounted");
    std::fs::rename(&fixture.drive, &away).unwrap();
    std::fs::create_dir(&fixture.drive).unwrap();
    let entry = fixture.library.volumes.begin(&plan).unwrap();
    let end = fixture.library.execute_move(&plan, &entry);
    entry.set_phase(ModelMovePhase::Failed);
    assert!(
        matches!(end, MoveEnd::Failed(VolumeRefusalCode::VolumeOffline, _)),
        "the move must fail as offline"
    );
    assert!(
        std::fs::read_dir(&fixture.drive).unwrap().next().is_none(),
        "nothing is written to the mount point"
    );
    for name in files {
        assert!(is_regular(&dir.join(name)));
    }
    assert_complete(&dir, &files);

    // Mounted again: the leftover journal is cleared and moves work.
    std::fs::remove_dir(&fixture.drive).unwrap();
    std::fs::rename(&away, &fixture.drive).unwrap();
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
    let (drive, away) = (
        fixture.drive.clone(),
        fixture.drive.with_file_name("drive-lost"),
    );
    fixture.library.set_before_switch(Box::new(move |_| {
        std::fs::rename(&drive, &away).unwrap();
        std::fs::create_dir(&drive).unwrap();
    }));
    let status = move_and_wait(&fixture.library, MODEL, &volume).await;
    assert_eq!(status.phase, ModelMovePhase::Failed, "{status:?}");
    assert_eq!(status.reason_code, Some(VolumeRefusalCode::VolumeOffline));
    for name in files {
        assert!(is_regular(&dir.join(name)), "{name} must stay the original");
    }
    assert_complete(&dir, &files);
    assert_eq!(journal_count(&fixture.library_root), 1, "cleanup waits");

    std::fs::remove_dir(&fixture.drive).unwrap();
    std::fs::rename(fixture.drive.with_file_name("drive-lost"), &fixture.drive).unwrap();
    self::report(&fixture.library).await;
    assert_eq!(journal_count(&fixture.library_root), 0);
    assert_eq!(payload_count(&fixture.drive), 0);
}

/// The first original cannot be replaced (on Windows: mapped by a runtime;
/// here: the model directory refuses new entries). Nothing was switched, so
/// the move fails with the model whole, and neither a journal nor the copy
/// is left for recovery to roll forward.
#[tokio::test]
async fn a_switch_failing_on_its_first_file_leaves_the_model_whole() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let fixture = fixture().await;
    if std::fs::metadata(&fixture.library_root).unwrap().uid() == 0 {
        return; // Permissions do not stop root.
    }
    let volume = register(&fixture).await;
    let files = ["a.gguf", "b.gguf"];
    let dir = add_model(&fixture.library, MODEL, &files).await;
    let locked = dir.clone();
    fixture.library.set_before_switch(Box::new(move |_| {
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
    }));
    let status = move_and_wait(&fixture.library, MODEL, &volume).await;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(status.phase, ModelMovePhase::Failed, "{status:?}");
    // The directory refused the link: the library's drive is not writable
    // there, which is what the code says.
    assert_eq!(status.reason_code, Some(VolumeRefusalCode::NotWritable));
    assert!(
        status
            .reason
            .as_deref()
            .unwrap_or_default()
            .contains("not changed"),
        "{status:?}"
    );
    for name in files {
        assert!(is_regular(&dir.join(name)), "{name} must stay the original");
    }
    assert_complete(&dir, &files);
    assert_eq!(journal_count(&fixture.library_root), 0);
    assert_eq!(payload_count(&fixture.drive), 0);
    self::report(&fixture.library).await;
    assert!(fixture.library.index().get(MODEL).unwrap().is_some());
}

/// When a first-file switch failure cannot discard the copy at once, the
/// journal it leaves is stepped back to Verified, so recovery discards the
/// copy rather than rolling the move forward.
#[tokio::test]
async fn a_failed_first_switch_that_cannot_discard_is_discarded_on_restart() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let mut fixture = fixture().await;
    if std::fs::metadata(&fixture.library_root).unwrap().uid() == 0 {
        return; // Permissions do not stop root.
    }
    let volume = register(&fixture).await;
    let files = ["a.gguf", "b.gguf"];
    let dir = add_model(&fixture.library, MODEL, &files).await;
    let payloads = fixture.drive.join(VOLUME_STATE_DIR).join(STAGING_DIR);
    let (locked_dir, locked_payloads) = (dir.clone(), payloads.clone());
    fixture.library.set_before_switch(Box::new(move |_| {
        // The model folder refuses the link and the copy cannot leave its
        // staging, so the discard leaves the journal for recovery.
        for path in [&locked_dir, &locked_payloads] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o555)).unwrap();
        }
    }));
    let status = move_and_wait(&fixture.library, MODEL, &volume).await;
    for path in [&dir, &payloads] {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert_eq!(status.phase, ModelMovePhase::Failed, "{status:?}");
    for name in files {
        assert!(is_regular(&dir.join(name)), "{name} must stay the original");
    }
    let moves = state_dir(&fixture.library_root).join("moves");
    let journals: Vec<serde_json::Value> = std::fs::read_dir(&moves)
        .unwrap()
        .map(|entry| {
            serde_json::from_slice(&std::fs::read(entry.unwrap().path()).unwrap()).unwrap()
        })
        .collect();
    assert_eq!(journals.len(), 1, "the discard could not finish");
    assert_eq!(journals[0]["phase"], "verified", "{:?}", journals[0]);
    assert_eq!(payload_count(&fixture.drive), 0);
    assert_eq!(staging_count(&fixture.drive.join(VOLUME_STATE_DIR)), 1);

    restart(&mut fixture).await;
    for name in files {
        assert!(is_regular(&dir.join(name)), "{name} is not rolled forward");
    }
    assert_complete(&dir, &files);
    assert_eq!(journal_count(&fixture.library_root), 0);
    assert_eq!(
        staging_count(&fixture.drive.join(VOLUME_STATE_DIR)),
        0,
        "recovery discards the copy"
    );
}

/// A verified copy damaged on the volume before the switch is caught.
#[tokio::test]
async fn a_copy_damaged_before_the_switch_is_not_switched_to() {
    let fixture = fixture().await;
    let volume = register(&fixture).await;
    let dir = add_model(&fixture.library, MODEL, &["model.gguf"]).await;
    let drive = fixture.drive.clone();
    fixture.library.set_before_switch(Box::new(move |_| {
        let staging = drive.join(VOLUME_STATE_DIR).join(STAGING_DIR);
        let payload = std::fs::read_dir(staging)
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
    assert_eq!(payload_count(&fixture.drive), 0);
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
        *seen.lock().unwrap() = Some(
            library
                .unregister_library_volume_sync(&volume_id, false)
                .unwrap(),
        );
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
    place_as_v0_9(&fixture, MODEL, &volume);
    let copy = "llm/acme/copied";
    let copy_dir = add_model(&fixture.library, copy, &["model.gguf"]).await;
    std::fs::remove_file(copy_dir.join("model.gguf")).unwrap();
    std::os::unix::fs::symlink(
        std::fs::read_link(dir.join("model.gguf")).unwrap(),
        copy_dir.join("model.gguf"),
    )
    .unwrap();

    fixture.library.delete_model(MODEL, false).await.unwrap();
    assert_eq!(payload_count(&fixture.drive), 1, "the copy still uses it");
    assert_complete(&copy_dir, &["model.gguf"]);

    let status = move_and_wait(&fixture.library, copy, PRIMARY_VOLUME_ID).await;
    assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
    assert!(is_regular(&copy_dir.join("model.gguf")));
    assert_complete(&copy_dir, &["model.gguf"]);
    assert_eq!(payload_count(&fixture.drive), 0);
}

/// Move a model back and stop before the copy on the volume is removed.
async fn moved_back_with_leftover(homed: bool) -> (Fixture, PathBuf, PathBuf) {
    let fixture = fixture().await;
    let volume = register(&fixture).await;
    let dir = add_model(&fixture.library, MODEL, &["a.gguf", "b.gguf"]).await;
    if homed {
        move_and_wait(&fixture.library, MODEL, &volume).await;
    } else {
        place_as_v0_9(&fixture, MODEL, &volume);
    }
    let copy = std::fs::canonicalize(dir.join("b.gguf")).unwrap();
    fixture
        .library
        .set_volume_crash_point(Some((JournalPhase::Cleaning, 0)));
    let status = move_and_wait(&fixture.library, MODEL, PRIMARY_VOLUME_ID).await;
    assert_eq!(status.phase, ModelMovePhase::Interrupted, "{status:?}");
    (fixture, dir, copy)
}

/// The copy that a move back left may be the only whole one of a file that is
/// missing, cut off, reserved but not filled, or another version. It stays
/// until a person deletes it.
#[tokio::test]
async fn a_leftover_copy_stays_until_a_person_decides() {
    let whole = weights("b.gguf");
    let changes: [Option<Vec<u8>>; 4] = [
        None,
        Some(whole[..whole.len() / 2].to_vec()),
        Some(vec![0; whole.len()]),
        Some([whole.as_slice(), b"another version"].concat()),
    ];
    for homed in [false, true] {
        for change in &changes {
            let (mut fixture, dir, copy) = moved_back_with_leftover(homed).await;
            let file = dir.join("b.gguf");
            std::fs::remove_file(&file).unwrap();
            if let Some(content) = change {
                std::fs::write(&file, content).unwrap();
            }
            restart(&mut fixture).await;
            assert_eq!(std::fs::read(&copy).unwrap(), whole, "{homed} {change:?}");
            let report = report(&fixture.library).await;
            let pending = report
                .issues
                .iter()
                .find(|issue| issue.code == LibraryVolumeIssueCode::CleanupPending)
                .unwrap();
            let folder = copy.parent().unwrap();
            for named in ["b.gguf", folder.to_str().unwrap()] {
                assert!(pending.reason.contains(named), "{}", pending.reason);
            }

            std::fs::remove_dir_all(folder).unwrap();
            restart(&mut fixture).await;
            assert_eq!(
                journal_count(&fixture.library_root),
                0,
                "{homed} {change:?}"
            );
            assert_eq!(std::fs::read(&file).ok(), *change);
        }
    }
}

/// The drive that comes back is another copy of the one the model was moved
/// from, and on it a file was replaced long ago by one of the same size.
#[tokio::test]
async fn a_leftover_copy_on_a_copy_of_the_drive_is_compared() {
    for homed in [false, true] {
        let (mut fixture, dir, copy) = moved_back_with_leftover(homed).await;
        let other = vec![7; weights("b.gguf").len()];
        let replacement = copy.with_file_name("replacement");
        std::fs::write(&replacement, &other).unwrap();
        let long_ago = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        std::fs::File::options()
            .write(true)
            .open(&replacement)
            .unwrap()
            .set_modified(long_ago)
            .unwrap();
        std::fs::rename(&replacement, &copy).unwrap();
        restart(&mut fixture).await;
        assert_eq!(std::fs::read(&copy).unwrap(), other, "homed: {homed}");
        assert_eq!(
            std::fs::read(dir.join("b.gguf")).unwrap(),
            weights("b.gguf")
        );

        // The same file under another file number is only a copy.
        std::fs::remove_file(&copy).unwrap();
        std::fs::write(&copy, weights("b.gguf")).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&copy)
            .unwrap()
            .set_modified(long_ago)
            .unwrap();
        restart(&mut fixture).await;
        assert!(!copy.exists(), "homed: {homed}");
        assert_eq!(journal_count(&fixture.library_root), 0);
    }
}

/// A link a person made into the copy is not another copy, and deleting the
/// model removes what a move back left.
#[tokio::test]
async fn a_leftover_copy_is_no_copy_of_itself_and_goes_with_its_model() {
    let (mut fixture, dir, copy) = moved_back_with_leftover(false).await;
    let file = dir.join("b.gguf");
    let hop = fixture.library_root.parent().unwrap().join("hop");
    std::os::unix::fs::symlink(&copy, &hop).unwrap();
    std::fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink(&hop, &file).unwrap();
    restart(&mut fixture).await;
    assert!(copy.is_file());
    fixture.library.delete_model(MODEL, false).await.unwrap();
    assert!(!copy.exists());
    assert_eq!(journal_count(&fixture.library_root), 0);
}

/// Moving a model back takes no file with it that only its v0.9.0 copy has.
#[tokio::test]
async fn a_move_back_never_loses_a_file_that_only_the_copy_has() {
    let fixture = fixture().await;
    let volume = register(&fixture).await;
    let dir = add_model(&fixture.library, MODEL, &["a.gguf", "b.gguf"]).await;
    place_as_v0_9(&fixture, MODEL, &volume);
    let copy = std::fs::canonicalize(dir.join("b.gguf")).unwrap();
    let note = copy.with_file_name("todo.txt");
    std::fs::write(&note, b"mine").unwrap();
    let (code, reason) = refused(&fixture.library, MODEL, PRIMARY_VOLUME_ID).await;
    assert_eq!(code, VolumeRefusalCode::FilesDiffer);
    assert!(reason.contains("todo.txt"), "{reason}");
    std::fs::write(dir.join("todo.txt"), b"another").unwrap();
    let (_, reason) = refused(&fixture.library, MODEL, PRIMARY_VOLUME_ID).await;
    assert!(reason.contains("another version"), "{reason}");
    std::fs::copy(&note, dir.join("todo.txt")).unwrap();

    // A tool that skips links restored the model's folder.
    std::fs::remove_file(dir.join("b.gguf")).unwrap();
    let (_, reason) = refused(&fixture.library, MODEL, PRIMARY_VOLUME_ID).await;
    assert!(reason.contains("b.gguf"), "{reason}");
    assert!(copy.is_file());
    std::fs::copy(&copy, dir.join("b.gguf")).unwrap();
    // A link under another name brings its file along.
    std::fs::rename(dir.join("a.gguf"), dir.join("c.gguf")).unwrap();
    let status = move_and_wait(&fixture.library, MODEL, PRIMARY_VOLUME_ID).await;
    assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
    assert_complete(&dir, &["b.gguf"]);
    assert_eq!(
        std::fs::read(dir.join("c.gguf")).unwrap(),
        weights("a.gguf")
    );
    assert_eq!(std::fs::read(dir.join("todo.txt")).unwrap(), b"mine");
    assert_eq!(payload_count(&fixture.drive), 0);
}

/// While the files of a v0.9.0 copy are compared, which can take long, a
/// person puts another version in place of one that was read already, edits a
/// note, or adds one.
#[tokio::test]
async fn a_file_put_into_the_copy_while_a_move_back_ends_is_kept() {
    for name in ["b.gguf", "notes.txt", "todo.txt"] {
        let fixture = fixture().await;
        let volume = register(&fixture).await;
        let dir = add_model(&fixture.library, MODEL, &["a.gguf", "b.gguf"]).await;
        place_as_v0_9(&fixture, MODEL, &volume);
        let copy = std::fs::canonicalize(dir.join("b.gguf")).unwrap();
        let file = copy.with_file_name(name);
        std::fs::write(dir.join("notes.txt"), "both").unwrap();
        std::fs::write(copy.with_file_name("notes.txt"), "both").unwrap();
        let content = vec![7; weights("b.gguf").len()];
        let (place, other) = (file.clone(), content.clone());
        *lock(&fixture.library.volumes.at_step) = Some(Arc::new(move |step: &str| {
            if step == "copy: files compared" {
                let _ = std::fs::remove_file(&place);
                std::fs::write(&place, &other).unwrap();
            }
        }));
        move_and_wait(&fixture.library, MODEL, PRIMARY_VOLUME_ID).await;
        *lock(&fixture.library.volumes.at_step) = None;
        assert_eq!(std::fs::read(&file).unwrap(), content, "{name}");
        assert_complete(&dir, &["a.gguf", "b.gguf"]);
    }
}

/// A file that appears in the copy during the move stays too, and the model
/// goes to no other volume before that is settled.
#[tokio::test]
async fn a_leftover_copy_with_an_unknown_file_stays_and_holds_the_model() {
    let (mut fixture, dir, copy) = moved_back_with_leftover(false).await;
    let note = copy.with_file_name("todo.txt");
    std::fs::write(&note, b"mine").unwrap();
    restart(&mut fixture).await;
    assert_eq!(std::fs::read(&note).unwrap(), b"mine");
    assert!(fixture.library.volume_move_holds(MODEL, &dir));
    let volume = fixture.library.volumes.registry().load().unwrap()[0]
        .volume_id
        .clone();
    let (code, reason) = refused(&fixture.library, MODEL, &volume).await;
    assert_eq!(code, VolumeRefusalCode::MoveInProgress);
    assert!(reason.contains("todo.txt"), "{reason}");
    std::fs::rename(&note, dir.join("todo.txt")).unwrap();
    restart(&mut fixture).await;
    assert!(!copy.exists());
    assert!(!fixture.library.volume_move_holds(MODEL, &dir));
}

/// Undoing a move of v0.9.0 that stopped before it switched removes the copy
/// only while the library has every original.
#[tokio::test]
async fn an_undone_move_of_v0_9_keeps_the_copy_of_a_missing_original() {
    let mut fixture = fixture().await;
    let volume = register(&fixture).await;
    let dir = add_model(&fixture.library, MODEL, &["a.gguf", "b.gguf"]).await;
    place_as_v0_9(&fixture, MODEL, &volume);
    let copy = std::fs::canonicalize(dir.join("b.gguf")).unwrap();
    for name in ["a.gguf", "b.gguf"] {
        std::fs::remove_file(dir.join(name)).unwrap();
    }
    std::fs::write(dir.join("a.gguf"), weights("a.gguf")).unwrap();
    let payload = copy.parent().unwrap().file_name().unwrap();
    let mut journal = new_journal(
        JournalKind::ToVolume,
        MODEL,
        &dir,
        &volume,
        &fixture.drive.canonicalize().unwrap(),
        payload.to_str().unwrap(),
        0,
    );
    journal.phase = JournalPhase::Verified;
    fixture.library.volumes.journals.write(&journal).unwrap();
    restart(&mut fixture).await;
    assert_eq!(std::fs::read(&copy).unwrap(), weights("b.gguf"));
    std::fs::copy(&copy, dir.join("b.gguf")).unwrap();
    // A note is put there while the files are compared.
    let note = copy.with_file_name("todo.txt");
    let place = note.clone();
    *lock(&fixture.library.volumes.at_step) = Some(Arc::new(move |step: &str| {
        if step == "copy: files compared" {
            std::fs::write(&place, "mine").unwrap();
        }
    }));
    fixture.library.find_library_volumes().await.unwrap();
    fixture.library.recover_volume_moves().await.unwrap();
    *lock(&fixture.library.volumes.at_step) = None;
    assert_eq!(std::fs::read(&note).unwrap(), b"mine");
    std::fs::remove_file(&note).unwrap();
    restart(&mut fixture).await;
    assert_eq!(payload_count(&fixture.drive), 0);
    assert_complete(&dir, &["a.gguf", "b.gguf"]);
}

/// A small file that an attempt to complete the volume copied there is no
/// reason to keep the copy, unless it is the last one.
#[tokio::test]
async fn a_move_back_keeps_the_last_copy_of_a_small_file() {
    use crate::model_library::volumes::homes::complete;
    let fixture = fixture().await;
    let volume = register(&fixture).await;
    let dir = add_model(&fixture.library, MODEL, &["model.gguf"]).await;
    let payload = place_as_v0_9(&fixture, MODEL, &volume);
    let folder = payloads_root(&fixture.drive.canonicalize().unwrap()).join(&payload);
    let mut settled = Settled::default();
    complete(&dir, &folder, &mut settled, None).unwrap();
    settled.write(&fixture.library_root, &payload).unwrap();
    let config = std::fs::read(dir.join("config.json")).unwrap();
    // One that was edited there since is set aside.
    std::fs::write(folder.join("config.json"), "edited there").unwrap();
    let aside = fixture.library_root.join("aside");
    complete(&dir, &folder, &mut settled, Some(&aside)).unwrap();
    assert_eq!(std::fs::read(folder.join("config.json")).unwrap(), config);
    let edited = std::fs::read(aside.join("config.json")).unwrap();
    assert_eq!(edited, b"edited there");
    settled.write(&fixture.library_root, &payload).unwrap();
    std::fs::remove_file(dir.join("config.json")).unwrap();
    let (_, reason) = refused(&fixture.library, MODEL, PRIMARY_VOLUME_ID).await;
    assert!(reason.contains("config.json"), "{reason}");
    std::fs::write(dir.join("config.json"), config).unwrap();
    std::fs::write(folder.join(".DS_Store"), b"finder").unwrap();
    let status = move_and_wait(&fixture.library, MODEL, PRIMARY_VOLUME_ID).await;
    assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
    assert_eq!(payload_count(&fixture.drive), 0);
}

/// Start a move and stop before it switches, with its copy finished.
async fn stopped_when_verified(back: bool) -> (Fixture, PathBuf) {
    let fixture = fixture().await;
    let volume = register(&fixture).await;
    let dir = add_model(&fixture.library, MODEL, &["model.gguf"]).await;
    if back {
        move_and_wait(&fixture.library, MODEL, &volume).await;
    }
    fixture
        .library
        .set_volume_crash_point(Some((JournalPhase::Verified, 0)));
    let to = if back { PRIMARY_VOLUME_ID } else { &volume };
    let status = move_and_wait(&fixture.library, MODEL, to).await;
    assert_eq!(status.phase, ModelMovePhase::Interrupted, "{status:?}");
    (fixture, dir)
}

/// Where the finished copy of the only move waits.
fn finished_copy(fixture: &Fixture) -> PathBuf {
    let journals = &fixture.library.volumes.journals;
    let journal = journals.list().unwrap().remove(0);
    match journal.kind {
        JournalKind::ToPrimary => journals.primary_staging(&journal.move_id),
        _ => journal.volume_staging(),
    }
}

/// The finished copy of a move that is undone stays when it may be the only
/// one: the original is gone, or the drive it came from.
#[tokio::test]
async fn an_undone_move_keeps_its_finished_copy_when_that_is_the_only_one() {
    let (mut fixture, dir) = stopped_when_verified(false).await;
    let copy = finished_copy(&fixture);
    std::fs::remove_file(dir.join("model.gguf")).unwrap();
    restart(&mut fixture).await;
    assert_eq!(
        std::fs::read(copy.join("model.gguf")).unwrap(),
        weights("model.gguf")
    );
    let report = report(&fixture.library).await;
    let named = copy.to_str().unwrap();
    assert!(
        report.issues.iter().any(|issue| {
            issue.code == LibraryVolumeIssueCode::CleanupPending && issue.reason.contains(named)
        }),
        "{:?}",
        report.issues
    );
    std::fs::write(dir.join("model.gguf"), weights("model.gguf")).unwrap();
    restart(&mut fixture).await;
    assert!(!copy.exists());
    assert_eq!(journal_count(&fixture.library_root), 0);

    let (mut fixture, dir) = stopped_when_verified(true).await;
    let copy = finished_copy(&fixture);
    let away = fixture.drive.with_file_name("away");
    std::fs::rename(&fixture.drive, &away).unwrap();
    restart(&mut fixture).await;
    assert_eq!(
        std::fs::read(copy.join("model.gguf")).unwrap(),
        weights("model.gguf")
    );
    std::fs::rename(&away, &fixture.drive).unwrap();
    restart(&mut fixture).await;
    assert!(!copy.exists());
    assert_eq!(journal_count(&fixture.library_root), 0);
    assert_complete(&dir, &["model.gguf"]);
}

/// Removing a lost volume from the library ends the clean-up that waited for
/// it, also when the move was finished without the drive.
#[tokio::test]
async fn a_lost_volume_does_not_hold_a_model_that_was_moved_back() {
    let mut fixture = fixture().await;
    let volume = register(&fixture).await;
    let dir = add_model(&fixture.library, MODEL, &["a.gguf", "b.gguf"]).await;
    place_as_v0_9(&fixture, MODEL, &volume);
    fixture
        .library
        .set_volume_crash_point(Some((JournalPhase::Switching, 1)));
    move_and_wait(&fixture.library, MODEL, PRIMARY_VOLUME_ID).await;
    let away = fixture.drive.with_file_name("away");
    std::fs::rename(&fixture.drive, &away).unwrap();
    restart(&mut fixture).await;
    assert_complete(&dir, &["a.gguf", "b.gguf"]);
    assert!(fixture.library.volume_move_holds(MODEL, &dir));
    let removed = fixture
        .library
        .unregister_library_volume(&volume)
        .await
        .unwrap();
    assert!(
        matches!(removed, UnregisterVolumeOutcome::Unregistered { .. }),
        "{removed:?}"
    );
    assert!(!fixture.library.volume_move_holds(MODEL, &dir));
    assert_eq!(journal_count(&fixture.library_root), 0);
    assert_eq!(staging_count(&state_dir(&fixture.library_root)), 0);
}

/// What an unfinished move left goes when a person deletes the model.
#[tokio::test]
async fn deleting_a_model_removes_the_finished_copy_of_a_stopped_move() {
    for back in [false, true] {
        let (fixture, _) = stopped_when_verified(back).await;
        let copy = finished_copy(&fixture);
        fixture.library.delete_model(MODEL, false).await.unwrap();
        assert!(!copy.exists(), "{back}");
        assert_eq!(journal_count(&fixture.library_root), 0, "{back}");
        assert_eq!(payload_count(&fixture.drive), 0, "{back}");
    }
}

/// A lost volume registry: registering the folder again adopts the volume
/// under its own ID, so models placed on it are online again.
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

/// Placed bytes nothing links to and journals that cannot be read are
/// reported, never acted on.
#[tokio::test]
async fn unreferenced_payloads_and_unreadable_journals_are_reported() {
    let fixture = fixture().await;
    let volume = register(&fixture).await;
    let dir = add_model(&fixture.library, MODEL, &["model.gguf"]).await;
    place_as_v0_9(&fixture, MODEL, &volume);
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
    assert_eq!(payload_count(&fixture.drive), 1, "reported, not removed");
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
async fn a_real_second_filesystem_moves_a_model_there_and_back() {
    let Some(base) = std::env::var_os("PUMAS_TEST_CROSS_DEVICE_DIR").map(PathBuf::from) else {
        eprintln!("PUMAS_TEST_CROSS_DEVICE_DIR is not set; skipping the cross-device case");
        return;
    };
    std::fs::create_dir_all(&base).unwrap();
    let drive = tempfile::tempdir_in(&base).unwrap();
    let fixture = fixture_in(Some(drive.path())).await;
    {
        use std::os::unix::fs::MetadataExt;
        let library_dev = std::fs::metadata(&fixture.library_root).unwrap().dev();
        let drive_dev = std::fs::metadata(drive.path()).unwrap().dev();
        assert_ne!(
            library_dev, drive_dev,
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
    // A hard link cannot reach the placed bytes across filesystems.
    let placed = std::fs::read_link(dir.join("model.gguf")).unwrap();
    let error = std::fs::hard_link(&placed, dir.join("hard.gguf")).unwrap_err();
    assert!(crate::model_library::mapper::is_cross_device(&error));

    // Unplug, then return.
    let away = drive.path().with_file_name(format!(
        "{}-away",
        drive.path().file_name().unwrap().to_string_lossy()
    ));
    std::fs::rename(drive.path(), &away).unwrap();
    let offline = report(&fixture.library).await;
    assert_eq!(offline.placements[0].state, ModelPlacementState::Offline);
    std::fs::rename(&away, drive.path()).unwrap();

    let status = move_and_wait(&fixture.library, MODEL, PRIMARY_VOLUME_ID).await;
    assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
    for name in files {
        assert!(is_regular(&dir.join(name)));
    }
    assert_complete(&dir, &files);
    assert_eq!(payload_count(drive.path()), 0);
    assert!(matches!(
        fixture
            .library
            .unregister_library_volume(&volume)
            .await
            .unwrap(),
        UnregisterVolumeOutcome::Unregistered { .. }
    ));
}
