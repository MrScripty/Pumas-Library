//! Downloads to a volume that another Pumas opens by itself or adds to its
//! own library (ADR 0019 §4 and §10).

use super::*;
use crate::model_library::volumes::alone::AloneVolume;
use crate::model_library::volumes::drive_lock::DriveLock;
use crate::model_library::volumes::{LibraryVolumeIssueCode, VolumeRefusal};
use std::collections::BTreeMap;

/// Every file on the drive.
fn snapshot(drive: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    walkdir::WalkDir::new(drive)
        .into_iter()
        .map(|entry| entry.unwrap())
        // Windows makes one beside the marker, and reads none that is held.
        .filter(|entry| {
            entry.file_type().is_file() && !entry.file_name().to_string_lossy().ends_with(".lock")
        })
        .map(|entry| {
            let bytes = std::fs::read(entry.path()).unwrap();
            (entry.path().to_path_buf(), bytes)
        })
        .collect()
}

fn unchanged(before: &BTreeMap<PathBuf, Vec<u8>>, drive: &Path, when: &str) {
    let now = snapshot(drive);
    let changed: Vec<_> = before
        .keys()
        .chain(now.keys())
        .filter(|path| before.get(*path) != now.get(*path))
        .collect();
    assert!(changed.is_empty(), "{when}: {changed:?}");
}

/// Hold the volume as a Pumas that has it open by itself does.
fn hold(setup: &Setup, scratch: &Path) -> Result<AloneVolume, VolumeRefusal> {
    AloneVolume::open(&setup.drive.join("pumas"), scratch)
}

/// The same when a download has just ended its run.
async fn hold_soon(setup: &Setup, scratch: &Path) -> AloneVolume {
    for _ in 0..WAIT.as_millis() / 20 {
        if let Ok(held) = hold(setup, scratch) {
            return held;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    hold(setup, scratch).unwrap()
}

/// Work with the volume by itself, and close it again.
async fn use_alone(setup: &Setup, scratch: &Path) -> Vec<String> {
    let volume = hold_soon(setup, scratch).await;
    let own = scratch.join(volume.volume_id());
    let library = ModelLibrary::open_volume_alone(volume, own, Default::default())
        .await
        .unwrap();
    library.rebuild_index().await.unwrap();
    let report = library.list_library_volumes().await.unwrap();
    assert!(report.opened_alone.is_some());
    let models = library.list_models().await.unwrap();
    models.into_iter().map(|model| model.id).collect()
}

/// Start its own library again, and wait until the download is done there.
async fn finish(setup: &mut Setup, id: &str, when: &str) {
    setup.restart().await;
    setup.look().await;
    // One that had completed is not listed any more.
    let now = status(&setup.api, id).await.map(|now| now.status);
    if matches!(now, Some(DownloadStatus::Error | DownloadStatus::Paused)) {
        assert!(setup.api.resume_hf_download(id).await.unwrap(), "{when}");
    }
    for _ in 0..WAIT.as_millis() / 20 {
        let pending = setup.library().pending_volume_downloads().unwrap();
        if pending.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    setup.assert_at_home(when).await;
}

async fn waits(setup: &Setup, id: &str) -> String {
    let now = setup
        .until(id, "it waits for the other Pumas", |now| {
            now.status == DownloadStatus::Paused && now.waiting_for_volume.is_some()
        })
        .await;
    assert_eq!(now.error, None);
    now.waiting_for_volume.unwrap()
}

#[tokio::test]
async fn no_download_starts_while_the_drive_is_open_alone() {
    let Some(setup) = Setup::new(ext4).await else {
        return;
    };
    setup.hub.stalls.store(false, Ordering::SeqCst);
    // As the first model on the drive does.
    let first = setup.start().await.unwrap();
    wait_for(&setup.api, &first, DownloadStatus::Completed).await;
    let model = setup.model();
    setup.library().delete_model(&model, false).await.unwrap();

    let scratch = tempfile::tempdir().unwrap();
    let alone = hold_soon(&setup, scratch.path()).await;
    let before = snapshot(&setup.drive);
    let asked = setup.asked_for_first().len();
    let (code, reason) = refused(setup.start().await);
    assert_eq!(code, VolumeRefusalCode::VolumeInUse);
    assert!(reason.contains("open by itself"), "{reason}");
    assert_eq!(setup.asked_for_first().len(), asked);
    unchanged(&before, &setup.drive, "refused");
    assert!(setup
        .library()
        .pending_volume_downloads()
        .unwrap()
        .is_empty());
    // It is connected, so it is not one to forget.
    let forgotten = setup
        .library()
        .forget_library_volume(&setup.volume, None)
        .await
        .unwrap();
    assert!(
        matches!(forgotten, ForgetVolumeOutcome::Refused { .. }),
        "{forgotten:?}"
    );
    unchanged(&before, &setup.drive, "not forgotten");

    drop(alone);
    let id = setup.start().await.unwrap();
    wait_for(&setup.api, &id, DownloadStatus::Completed).await;
    setup.assert_at_home("after the other one closed").await;
}

/// One that runs keeps the other Pumas out. One that is paused does not, and
/// waits for it when a person resumes it.
#[tokio::test]
async fn a_download_and_a_volume_open_alone_take_turns() {
    let Some(setup) = Setup::new(ext4).await else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let id = setup.stalled().await;
    let refused = hold(&setup, scratch.path()).unwrap_err();
    assert_eq!(refused.code, VolumeRefusalCode::VolumeInUse);
    assert!(refused.reason.contains(REPO), "{}", refused.reason);

    assert!(setup.api.pause_hf_download(&id).await.unwrap());
    wait_for(&setup.api, &id, DownloadStatus::Paused).await;
    let alone = hold_soon(&setup, scratch.path()).await;
    setup.hub.stalls.store(false, Ordering::SeqCst);
    let before = snapshot(&setup.drive);
    assert!(setup.api.resume_hf_download(&id).await.unwrap());
    let reason = waits(&setup, &id).await;
    assert!(reason.contains("open by itself"), "{reason}");
    assert!(setup.client().resume_returned_volume_downloads().await);
    // A person can still pause it, and then it does not go on by itself.
    assert!(setup.api.pause_hf_download(&id).await.unwrap());
    assert!(!setup.client().resume_returned_volume_downloads().await);
    let still = status(&setup.api, &id).await.unwrap();
    assert_eq!((still.waiting_for_volume, still.error), (None, None));
    assert!(setup.api.resume_hf_download(&id).await.unwrap());
    waits(&setup, &id).await;
    unchanged(&before, &setup.drive, "while it waits");

    let (client, library) = (setup.client().clone(), setup.library().clone());
    let keeping = tokio::spawn(async move { client.keep_volume_downloads(library).await });
    drop(alone);
    wait_for(&setup.api, &id, DownloadStatus::Completed).await;
    setup.assert_at_home("by itself").await;
    keeping.abort();
}

/// The drive is locked at every step until the model is at home, also between
/// them, and free when the download is done.
#[tokio::test]
async fn the_drive_stays_locked_until_the_model_is_at_home() {
    let Some(setup) = Setup::new(ext4).await else {
        return;
    };
    setup.hub.stalls.store(false, Ordering::SeqCst);
    let state = setup.state();
    let steps = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = Arc::clone(&steps);
    setup.library().at_volume_steps(move |step| {
        let free = DriveLock::alone(&state, Duration::ZERO).is_ok();
        seen.lock().unwrap().push((step.to_string(), free));
    });
    let id = setup.start().await.unwrap();
    wait_for(&setup.api, &id, DownloadStatus::Completed).await;
    let steps = steps.lock().unwrap().clone();
    for step in STEPS {
        assert!(
            steps.contains(&(step.to_string(), false)),
            "{step}: {steps:?}"
        );
    }
    let scratch = tempfile::tempdir().unwrap();
    drop(hold_soon(&setup, scratch.path()).await);
}

#[tokio::test]
async fn a_download_is_cancelled_without_a_drive_that_is_open_alone() {
    let Some(setup) = Setup::new(ext4).await else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let id = setup.stalled().await;
    assert!(setup.api.pause_hf_download(&id).await.unwrap());
    wait_for(&setup.api, &id, DownloadStatus::Paused).await;
    let alone = hold_soon(&setup, scratch.path()).await;
    let before = snapshot(&setup.drive);
    assert!(setup.api.cancel_hf_download(&id).await.unwrap());
    wait_for(&setup.api, &id, DownloadStatus::Cancelled).await;
    unchanged(&before, &setup.drive, "cancelled");
    drop(alone);
    let report = setup.library().list_library_volumes().await.unwrap();
    let [left] = &report.issues[..] else {
        panic!("{:?}", report.issues);
    };
    assert_eq!(left.code, LibraryVolumeIssueCode::UnreferencedPayload);
    assert!(
        left.reason.contains("only costs downloading"),
        "{}",
        left.reason
    );
}

/// The drive comes back into another Pumas's hands.
#[cfg(unix)]
#[tokio::test]
async fn a_download_waits_when_its_drive_is_back_but_open_alone() {
    let setup = Setup::new(ext4).await.unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let id = setup.stalled().await;
    let kept = setup.drive.with_file_name("kept");
    pull(&setup.drive, &kept);
    setup.hub.dropped.notify_waiters();
    waits(&setup, &id).await;
    // Nothing keeps the drive that is gone busy, and so not the lock on it.
    #[cfg(target_os = "linux")]
    {
        for _ in 0..WAIT.as_millis() / 20 {
            if open_below(&setup.drive).is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(open_below(&setup.drive), Vec::<PathBuf>::new());
    }
    std::fs::rename(&kept, &setup.drive).unwrap();
    let alone = hold(&setup, scratch.path()).unwrap();
    let before = snapshot(&setup.drive);
    setup.look().await;
    let reason = waits(&setup, &id).await;
    assert!(reason.contains("open by itself"), "{reason}");
    unchanged(&before, &setup.drive, "open alone");
    setup.hub.stalls.store(false, Ordering::SeqCst);
    drop(alone);
    setup.look().await;
    wait_for(&setup.api, &id, DownloadStatus::Completed).await;
    setup.assert_at_home("after both").await;
}

/// Whoever opens the drive alone never takes the folder of a download for a
/// model, and its own library goes on from every step.
#[tokio::test]
async fn a_download_goes_on_after_its_drive_was_open_alone() {
    let scratch = tempfile::tempdir().unwrap();
    for step in STEPS {
        let Some((mut setup, id)) = Setup::stopped_at(ext4, step).await else {
            return;
        };
        setup.client().shutdown_downloads().await.unwrap();
        let payloads = setup.payloads();
        let before = snapshot(&setup.state().join("payloads"));
        if step == "migrate: records copied" {
            // The records are there, and lead to no folder yet.
            let refused = hold(&setup, scratch.path()).unwrap_err();
            assert!(
                refused.reason.contains("Open that library once"),
                "{}",
                refused.reason
            );
            finish(&mut setup, &id, step).await;
            continue;
        }
        let models = use_alone(&setup, scratch.path()).await;
        assert_eq!(setup.payloads(), payloads, "{step}");
        unchanged(&before, &setup.state().join("payloads"), step);
        // It is one only when its folder has its name.
        assert!(models.len() <= 1, "{step}: {models:?}");
        assert!(payloads.is_empty() || models.is_empty(), "{step}");
        finish(&mut setup, &id, step).await;
    }
}

/// Offer the drive to another library, when its own is not on this computer.
async fn offer(setup: &Setup, top: &Path) -> (PumasApi, RegisterVolumeOutcome) {
    let other = open(top, &setup.drive, setup.facts, &setup.hub.base).await;
    let answer = other
        .primary()
        .model_library
        .register_library_volume(&setup.drive.join("pumas"), None, true)
        .await
        .unwrap();
    (other, answer)
}

#[tokio::test]
async fn an_unfinished_download_stays_when_the_drive_joins_another_library() {
    let Some(mut setup) = Setup::new(ext4).await else {
        return;
    };
    let id = setup.stalled().await;
    let top = tempfile::tempdir().unwrap();
    // While it runs, and while its library is there.
    let before = snapshot(&setup.drive);
    let (_, answer) = offer(&setup, top.path()).await;
    assert!(matches!(answer, RegisterVolumeOutcome::Refused { .. }));
    setup.client().shutdown_downloads().await.unwrap();
    let before_payloads = snapshot(&setup.state().join("payloads"));
    unchanged(&before, &setup.drive, "refused");
    let (own, hidden) = (
        setup.top.path().join("pumas"),
        setup.top.path().join("away"),
    );
    let hub = setup.hub.base.clone();
    let blank = tempfile::tempdir().unwrap();
    setup.api = open(blank.path(), &setup.drive, setup.facts, &hub).await;
    rename(&own, &hidden).await;

    let (other, answer) = offer(&setup, top.path()).await;
    assert!(
        matches!(answer, RegisterVolumeOutcome::Registered { .. }),
        "{answer:?}"
    );
    look(&other).await;
    let library = &other.primary().model_library;
    library.rebuild_index().await.unwrap();
    assert!(library.list_models().await.unwrap().is_empty());
    let report = library.list_library_volumes().await.unwrap();
    let [left] = &report.issues[..] else {
        panic!("{:?}", report.issues);
    };
    assert_eq!(left.code, LibraryVolumeIssueCode::UnreferencedPayload);
    assert!(
        left.reason.contains("another library has not finished"),
        "{}",
        left.reason
    );
    unchanged(&before_payloads, &setup.state().join("payloads"), "joined");

    // Its own library is told, and keeps what it has.
    rename(&hidden, &own).await;
    setup.api = open(setup.top.path(), &setup.drive, setup.facts, &hub).await;
    setup.client().restore_persisted_downloads().await.unwrap();
    setup.look().await;
    let answer = setup.api.resume_hf_download(&id).await;
    let now = status(&setup.api, &id).await.unwrap();
    assert!(
        matches!(answer, Err(PumasError::VolumeRefused { .. })),
        "{answer:?} {now:?}"
    );
    assert_eq!(now.status, DownloadStatus::Paused);
    unchanged(
        &before_payloads,
        &setup.state().join("payloads"),
        "after both",
    );
}

/// Its files are all there and its record is written, but its model is not
/// in the library yet, or not at home.
#[tokio::test]
async fn a_verified_download_is_not_taken_over_by_another_library() {
    for step in STEPS {
        let Some((mut setup, id)) = Setup::stopped_at(ext4, step).await else {
            return;
        };
        let hub = setup.hub.base.clone();
        setup.client().shutdown_downloads().await.unwrap();
        let blank = tempfile::tempdir().unwrap();
        setup.api = open(blank.path(), &setup.drive, setup.facts, &hub).await;
        let (own, hidden) = (
            setup.top.path().join("pumas"),
            setup.top.path().join("away"),
        );
        rename(&own, &hidden).await;
        let waiting = !setup.payloads().is_empty();
        let before = snapshot(&setup.drive);
        let top = tempfile::tempdir().unwrap();
        let (other, answer) = offer(&setup, top.path()).await;
        let library = other.primary().model_library.clone();
        if waiting {
            let RegisterVolumeOutcome::Refused { reason, .. } = answer else {
                panic!("{step}: {answer:?}");
            };
            assert!(
                reason.contains("Open that library once"),
                "{step}: {reason}"
            );
            unchanged(&before, &setup.drive, step);
            // Then its own library finishes it.
            drop((library, other));
            rename(&hidden, &own).await;
            finish(&mut setup, &id, step).await;
            continue;
        }
        // The model is whole, with its records.
        assert!(
            matches!(answer, RegisterVolumeOutcome::Registered { .. }),
            "{step}: {answer:?}"
        );
        look(&other).await;
        let models = library.list_models().await.unwrap();
        assert_eq!(models.len(), 1, "{step}");
        for (name, bytes) in FILES {
            let file = library.library_root().join(&models[0].id).join(name);
            assert_eq!(std::fs::read(file).unwrap(), bytes, "{step}");
        }
    }
}
