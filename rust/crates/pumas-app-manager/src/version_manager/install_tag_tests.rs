//! An install tag names one version directory (`<app>-versions/<tag>`), so a
//! tag that is not exactly one directory name is refused before any
//! filesystem effect: at the manager entry point and at the installer's shared
//! dispatch, which every runtime's install path goes through.

use super::*;
use pumas_library::network::GitHubRelease;
use std::collections::BTreeMap;
use tempfile::TempDir;

/// Every runtime with a version manager. A runtime added later reaches the
/// same guards through `install_version_with_preview` and
/// `install_version_with_torch_input`; add it here so the test names it.
const APPS: [AppId; 6] = [
    AppId::Ollama,
    AppId::LlamaCpp,
    AppId::Torch,
    AppId::OnnxRuntime,
    AppId::Basalt,
    AppId::TrellisCpp,
];

/// Traversal, absolute, multi-component and empty forms, and names Windows
/// maps to a device, strips or reads as a stream, on every platform.
const REFUSED_TAGS: [&str; 20] = [
    "../x",
    "..",
    ".",
    "",
    "../../etc",
    "a/../../x",
    "a/b",
    "/x",
    "/etc/passwd",
    "..\\x",
    "a\\b",
    "C:\\x",
    "x\0y",
    "CON",
    "nul.txt",
    "COM1",
    "lpt9.zip",
    "v1.0.",
    "v1.0 ",
    "a:b",
];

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

fn assert_tag_refusal(error: PumasError, app_id: AppId, tag: &str) {
    match error {
        PumasError::Validation { field, message } => {
            assert_eq!(field, "tag", "{app_id} {tag:?}");
            assert!(message.contains("single directory name"), "{message}");
        }
        other => panic!("{app_id} {tag:?} was not refused as a tag: {other:?}"),
    }
}

fn release(tag: &str) -> GitHubRelease {
    GitHubRelease {
        tag_name: tag.to_owned(),
        name: "Refused tag fixture".into(),
        published_at: "2026-12-01T00:00:00Z".into(),
        body: None,
        tarball_url: None,
        zipball_url: None,
        prerelease: false,
        assets: Vec::new(),
        html_url: String::new(),
        total_size: None,
        archive_size: None,
        dependencies_size: None,
        unavailable_reason: None,
        install_availability: None,
        target_commitish: None,
        asset_release_tag: None,
    }
}

#[tokio::test]
async fn manager_refuses_a_non_directory_tag_before_any_filesystem_effect() {
    for app_id in APPS {
        // The launcher root sits one level down so `../x` from the versions
        // directory, and from the root itself, stay inside the observed tree.
        let scope = TempDir::new().unwrap();
        let root = scope.path().join("pumas");
        std::fs::create_dir(&root).unwrap();
        let manager = VersionManager::new(&root, app_id).await.unwrap();
        let before = tree(scope.path());
        for tag in REFUSED_TAGS {
            let error = manager
                .install_version_with_preview(tag, None)
                .await
                .unwrap_err();
            assert_tag_refusal(error, app_id, tag);
            assert!(
                !manager.is_installing().await,
                "{app_id} {tag:?} was admitted"
            );
        }
        assert_eq!(tree(scope.path()), before, "{app_id} wrote to disk");
    }
}

#[tokio::test]
async fn installer_dispatch_refuses_a_non_directory_tag_before_any_filesystem_effect() {
    for app_id in APPS {
        let scope = TempDir::new().unwrap();
        let root = scope.path().join("pumas");
        let metadata = Arc::new(MetadataManager::new(&root));
        metadata.ensure_directories().unwrap();
        let installer = VersionInstaller::new(
            root.clone(),
            app_id,
            metadata,
            Arc::new(RwLock::new(InstallationProgressTracker::new(
                root.join("launcher-data/cache"),
            ))),
            Arc::new(AtomicBool::new(false)),
        );
        let before = tree(scope.path());
        for tag in REFUSED_TAGS {
            let (tx, _rx) = mpsc::channel(8);
            let error = installer
                .install_version(tag, &release(tag), tx)
                .await
                .unwrap_err();
            assert_tag_refusal(error, app_id, tag);
        }
        assert_eq!(tree(scope.path()), before, "{app_id} wrote to disk");
    }
}

#[test]
fn windows_reserved_names_are_refused_in_any_case_and_with_any_extension() {
    for tag in [
        "con",
        "Prn",
        "aux.tar.gz",
        "NUL.",
        "com0",
        "Com9.zip",
        "LPT1",
        "lpt¹",
        "COM³.x",
        "con .txt",
        "a:",
        ":a",
        "v1.0  ",
        "v1. ",
    ] {
        let error = validate_version_tag(tag).unwrap_err();
        assert_tag_refusal(error, AppId::LlamaCpp, tag);
    }
}

#[test]
fn each_refused_form_names_its_problem() {
    for (tag, problem) in [
        ("nul.txt", "reserved device name"),
        ("COM1", "reserved device name"),
        ("v1.0.", "trailing dot or space"),
        ("v1.0 ", "trailing dot or space"),
        ("ab:c", "alternate data stream"),
        ("a:b", "alternate data stream"),
        ("../x", "without separators"),
    ] {
        match validate_version_tag(tag).unwrap_err() {
            PumasError::Validation { field, message } => {
                assert_eq!(field, "tag");
                assert!(message.contains(problem), "{tag:?}: {message}");
            }
            other => panic!("{tag:?} was not refused as a tag: {other:?}"),
        }
    }
}

#[test]
fn names_that_only_resemble_reserved_names_remain_valid() {
    for tag in [
        "CONSOLE",
        "COM10",
        "LPT",
        "con1",
        "nul-x",
        "xcon",
        "aux_1.0",
        "com1a.zip",
    ] {
        validate_version_tag(tag).unwrap();
    }
}

#[test]
fn release_tags_remain_valid() {
    // One of each shape the shipped runtimes' upstreams publish.
    for tag in [
        "v0.5.1",
        "b1234+cpu",
        "b7000",
        "b1234+cuda-13",
        "v1.24.2+cpu",
        "v2.9.1",
        "1.0.0-rc.1",
        "master-445-860a78e",
        "master-1257-9496c7b+cuda",
        "2.14.0",
        "1.0.0rc1",
        "0.10.1.post1",
    ] {
        validate_version_tag(tag).unwrap();
    }
}
