//! A version manager keeps its last failed installation attempt until a new
//! attempt starts or the failure is dismissed, and records an attempt's end
//! before it stops reporting the attempt as installing.

use super::*;
use tempfile::TempDir;

/// How a failing attempt was stopped while it ran.
#[derive(Clone, Copy)]
enum Stop {
    No,
    /// The user cancelled it.
    Cancel,
    /// Pumas began shutting down.
    Shutdown,
}

/// A Torch manager whose staging fails with `message`, after the attempt was
/// stopped as `stop` says. Torch stages without network access under this
/// override, so no release lookup or download happens.
async fn failing_torch_manager(
    message: &'static str,
    stop: Stop,
) -> (VersionManager, TempDir, Arc<std::sync::Mutex<Vec<bool>>>) {
    let root = TempDir::new().unwrap();
    let manager = VersionManager::new(root.path(), AppId::Torch)
        .await
        .unwrap()
        .with_display_name("Torch");
    // Whether a failure was kept while each attempt ran.
    let kept_during_attempt = Arc::new(std::sync::Mutex::new(Vec::new()));
    let observed = kept_during_attempt.clone();
    let last_failure = manager.last_failure.clone();
    let cancel_flag = manager.cancel_flag.clone();
    let shutting_down = manager.torch_shutting_down.clone();
    let manager = manager.with_torch_stage_override(move |_| {
        observed
            .lock()
            .unwrap()
            .push(lock_failure(&last_failure).is_some());
        match stop {
            Stop::No => {}
            Stop::Cancel => cancel_flag.store(true, Ordering::SeqCst),
            Stop::Shutdown => shutting_down.store(true, Ordering::SeqCst),
        }
        Err(PumasError::InstallationFailed {
            message: message.into(),
        })
    });
    (manager, root, kept_during_attempt)
}

async fn run_to_end(manager: &VersionManager, tag: &str) -> String {
    let mut updates = manager.install_version(tag).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match updates.recv().await {
                Some(ProgressUpdate::Error { message }) => break message,
                Some(_) => continue,
                None => panic!("the attempt ended without an outcome"),
            }
        }
    })
    .await
    .expect("the attempt ends")
}

#[tokio::test]
async fn a_failed_attempt_is_kept_with_its_start_and_reason() {
    let (manager, _root, _) = failing_torch_manager("wheel index refused", Stop::No).await;
    let message = run_to_end(&manager, "v2.14.0").await;
    let status = manager.install_status().await;
    assert_eq!(status.installing_tag, None);
    let failure = status.last_failure.expect("the failure is kept");
    assert_eq!(failure.tag, "v2.14.0");
    assert_eq!(failure.error, message);
    assert!(failure.error.contains("wheel index refused"));
    // The start is the attempt's own, as its progress reports it.
    let progress = status.progress.expect("the failed attempt's progress");
    assert_eq!(
        progress.started_at.as_deref(),
        Some(failure.started_at.as_str())
    );
    assert_eq!(progress.success, Some(false));
    manager.shutdown_installations().await.unwrap();
}

#[tokio::test]
async fn an_ending_attempt_is_always_seen_running_or_failed() {
    let (manager, _root, _) = failing_torch_manager("refused", Stop::No).await;
    let _updates = manager.install_version("v2.14.0").await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let status = manager.install_status().await;
            let finished = status
                .progress
                .as_ref()
                .is_some_and(|progress| progress.completed_at.is_some());
            // A listing leaves out an attempt whose progress has finished, so
            // by then its failure must be kept.
            if status.installing_tag.is_none() || finished {
                assert!(
                    status.last_failure.is_some(),
                    "an ending attempt was neither running nor failed"
                );
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the attempt ends");
    manager.shutdown_installations().await.unwrap();
}

#[tokio::test]
async fn a_new_attempt_replaces_the_kept_failure() {
    let (manager, _root, kept_during_attempt) = failing_torch_manager("refused", Stop::No).await;
    run_to_end(&manager, "v2.14.0").await;
    let first = manager.install_status().await.last_failure.unwrap();
    run_to_end(&manager, "v2.13.0").await;
    // The second attempt ran with no failure kept, then kept its own.
    assert_eq!(*kept_during_attempt.lock().unwrap(), [false, false]);
    let second = manager.install_status().await.last_failure.unwrap();
    assert_eq!(second.tag, "v2.13.0");
    // The older attempt's dismissal clears nothing.
    assert_ne!(first.started_at, second.started_at);
    assert!(!manager.dismiss_install_failure(&first.started_at).await);
    assert!(manager.install_status().await.last_failure.is_some());
    assert!(manager.dismiss_install_failure(&second.started_at).await);
    assert!(manager.install_status().await.last_failure.is_none());
    assert!(!manager.dismiss_install_failure(&second.started_at).await);
    manager.shutdown_installations().await.unwrap();
}

#[tokio::test]
async fn a_cancelled_attempt_is_not_a_failure() {
    let (manager, _root, _) = failing_torch_manager("stopped", Stop::Cancel).await;
    run_to_end(&manager, "v2.14.0").await;
    let status = manager.install_status().await;
    assert_eq!(status.installing_tag, None);
    assert!(status.last_failure.is_none());
    manager.shutdown_installations().await.unwrap();
}

#[tokio::test]
async fn an_attempt_ended_by_shutdown_is_not_a_failure() {
    let (manager, _root, kept_during_attempt) =
        failing_torch_manager("stopped", Stop::Shutdown).await;
    // Shutdown may close the channel before the outcome is sent.
    let _updates = manager.install_version("v2.14.0").await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while kept_during_attempt.lock().unwrap().is_empty()
            || manager.install_status().await.installing_tag.is_some()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the attempt ends");
    assert!(manager.install_status().await.last_failure.is_none());
}

#[tokio::test]
async fn refusals_name_the_runtime_as_its_manifest_does() {
    let root = TempDir::new().unwrap();
    let manager = VersionManager::new(root.path(), AppId::LlamaCpp)
        .await
        .unwrap()
        .with_display_name("llama.cpp");
    assert_eq!(manager.display_name(), "llama.cpp");
    let _held = manager.install_lock.clone().try_lock_owned().unwrap();
    *manager.installing_tag.lock().await = Some("b2".into());
    let refusal = manager.admit_installation().await.unwrap_err().to_string();
    assert!(
        refusal.contains("llama.cpp b2 is already being installed"),
        "{refusal}"
    );
    assert!(!refusal.contains("llama-cpp"), "{refusal}");
}

/// A manifest name that no table in the code could supply.
const MANIFEST_NAME: &str = "Renamed Runtime";

#[tokio::test]
async fn native_archive_installs_name_the_runtime_as_its_manifest_does() {
    let root = TempDir::new().unwrap();
    let manager = VersionManager::new(root.path(), AppId::LlamaCpp)
        .await
        .unwrap()
        .with_display_name(MANIFEST_NAME);
    let refusal = manager
        .install_version("b1234+cpu")
        .await
        .unwrap_err()
        .to_string();
    assert!(
        refusal.contains("Renamed Runtime installation requires the shared artifact"),
        "{refusal}"
    );

    let installer = VersionInstaller::new(
        root.path().to_path_buf(),
        AppId::LlamaCpp,
        manager.metadata_manager.clone(),
        manager.progress_tracker.clone(),
        Arc::new(AtomicBool::new(false)),
    )
    .with_display_name(MANIFEST_NAME);
    let release = VersionManager::torch_release_for_install("v2.14.0").unwrap();
    let (tx, _rx) = mpsc::channel(8);
    let refusal = installer
        .install_version("b1234+cpu", &release, tx)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        refusal.contains("Renamed Runtime requires shared acquisition"),
        "{refusal}"
    );
}

#[tokio::test]
async fn python_runtime_installs_name_the_runtime_as_its_manifest_does() {
    let root = TempDir::new().unwrap();
    let manager = VersionManager::new(root.path(), AppId::Torch)
        .await
        .unwrap()
        .with_display_name(MANIFEST_NAME);
    // Staging succeeds, but a cancel wins the race to publication: the
    // installer's own refusal, not the manager's, ends the attempt.
    let control = manager.torch_control.clone();
    let manager = manager.with_torch_stage_override(move |staging| {
        let runtime = staging.join("runtime");
        std::fs::create_dir_all(&runtime).map_err(PumasError::from)?;
        assert!(control.request_cancel());
        Ok(runtime)
    });
    let message = run_to_end(&manager, "v2.14.0").await;
    assert!(
        message.contains("Renamed Runtime installation was cancelled before publication"),
        "{message}"
    );
    manager.shutdown_installations().await.unwrap();
}
