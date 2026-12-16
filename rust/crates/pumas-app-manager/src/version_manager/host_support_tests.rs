//! macOS means Apple Silicon only, for every runtime (ADR 0014). An Intel Mac
//! is refused with the reason by each listing and install path of the version
//! manager, before any listing request, admission, filesystem effect or
//! download. The host is presented through `with_host_platform`, so the
//! refusal is exercised on every machine; a refused listing that reached the
//! network would fail here rather than pass.

use super::*;
use pumas_library::platform::INTEL_MAC_RUNTIME_REFUSAL;
use std::collections::BTreeMap;
use tempfile::TempDir;

/// Each path under `root` with its kind and size: enough to see a created,
/// removed or rewritten entry.
fn tree(root: &Path) -> BTreeMap<PathBuf, (bool, u64)> {
    let mut entries = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let metadata = std::fs::symlink_metadata(entry.path()).unwrap();
            if metadata.is_dir() {
                pending.push(entry.path());
            }
            entries.insert(
                entry.path().strip_prefix(root).unwrap().to_path_buf(),
                (metadata.is_dir(), metadata.len()),
            );
        }
    }
    entries
}

#[track_caller]
fn assert_intel_mac_refusal(error: PumasError, what: &str) {
    match error {
        PumasError::UnsupportedPlatform { reason } => {
            assert_eq!(reason, INTEL_MAC_RUNTIME_REFUSAL, "{what}");
        }
        other => panic!("{what} was not refused for an Intel Mac: {other:?}"),
    }
}

async fn intel_mac_manager(app_id: AppId) -> (VersionManager, TempDir) {
    let scope = TempDir::new().unwrap();
    let root = scope.path().join("pumas");
    std::fs::create_dir(&root).unwrap();
    let manager = VersionManager::new(root, app_id)
        .await
        .unwrap()
        .with_host_platform("macos", "x86_64");
    (manager, scope)
}

#[tokio::test]
async fn every_runtime_refuses_an_intel_mac_listing_with_the_reason() {
    for app_id in AppId::ALL {
        let (manager, scope) = intel_mac_manager(app_id).await;
        let before = tree(scope.path());
        for force_refresh in [false, true] {
            assert_intel_mac_refusal(
                manager
                    .get_release_listing(force_refresh)
                    .await
                    .unwrap_err(),
                &format!("{app_id} listing"),
            );
            assert_intel_mac_refusal(
                manager
                    .get_available_releases(force_refresh)
                    .await
                    .unwrap_err(),
                &format!("{app_id} releases"),
            );
            assert_intel_mac_refusal(
                manager
                    .get_release_by_tag("v1.0.0", force_refresh)
                    .await
                    .unwrap_err(),
                &format!("{app_id} release lookup"),
            );
        }
        assert_eq!(tree(scope.path()), before, "{app_id} wrote to disk");
    }
}

#[tokio::test]
async fn every_runtime_refuses_an_intel_mac_install_before_any_effect() {
    for app_id in AppId::ALL {
        let (manager, scope) = intel_mac_manager(app_id).await;
        let before = tree(scope.path());
        for tag in ["v1.0.0", "b12994+cpu", "v1.31.1+cpu", "v2.9.1"] {
            assert_intel_mac_refusal(
                manager
                    .install_version_with_preview(tag, None)
                    .await
                    .unwrap_err(),
                &format!("{app_id} install {tag}"),
            );
            assert!(
                !manager.is_installing().await,
                "{app_id} {tag} was admitted"
            );
            assert_intel_mac_refusal(
                manager.install_dependencies(tag, None).await.unwrap_err(),
                &format!("{app_id} dependencies {tag}"),
            );
            assert_intel_mac_refusal(
                manager.repair_version(tag).await.unwrap_err(),
                &format!("{app_id} repair {tag}"),
            );
        }
        assert_eq!(tree(scope.path()), before, "{app_id} wrote to disk");
    }
}

#[tokio::test]
async fn torch_refuses_an_intel_mac_preview_and_options_with_the_reason() {
    let (manager, scope) = intel_mac_manager(AppId::Torch).await;
    let before = tree(scope.path());
    match manager
        .preview_torch_runtime("v2.9.1", "cpu", "auto", "transformers")
        .await
        .unwrap()
    {
        TorchPreviewOutcome::Rejected { reason, message } => {
            assert_eq!(reason, TorchPreviewRejectionReason::Unsupported);
            assert_eq!(message, INTEL_MAC_RUNTIME_REFUSAL);
        }
        _ => panic!("an Intel Mac Torch preview was not rejected"),
    }
    assert_intel_mac_refusal(
        manager.torch_runtime_options().await.unwrap_err(),
        "Torch runtime options",
    );
    assert_intel_mac_refusal(
        manager
            .discover_torch_release_options("v2.9.1")
            .await
            .unwrap_err(),
        "Torch release options",
    );
    assert_intel_mac_refusal(
        manager
            .discover_torch_alternatives("v2.9.1", "cpu", "python3.12")
            .await
            .unwrap_err(),
        "Torch alternatives",
    );
    assert_eq!(tree(scope.path()), before, "Torch wrote to disk");
}

/// Only Intel Macs are refused as a whole; every other host reaches each
/// runtime's own build selection.
#[tokio::test]
async fn other_hosts_pass_the_runtime_host_check() {
    for (os, arch) in [
        ("macos", "aarch64"),
        ("linux", "x86_64"),
        ("linux", "aarch64"),
        ("windows", "x86_64"),
        ("windows", "aarch64"),
    ] {
        let scope = TempDir::new().unwrap();
        let root = scope.path().join("pumas");
        std::fs::create_dir(&root).unwrap();
        let manager = VersionManager::new(root, AppId::LlamaCpp)
            .await
            .unwrap()
            .with_host_platform(os, arch);
        assert_eq!(manager.runtime_host_refusal(), None, "{os}-{arch}");
        manager.ensure_runtime_host_supported().unwrap();
    }
}
