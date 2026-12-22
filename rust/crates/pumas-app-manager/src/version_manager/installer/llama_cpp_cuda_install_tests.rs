//! Installing llama.cpp CUDA builds through the version manager: the build
//! archive and NVIDIA's CUDA library wheels as one verified download set.
//!
//! The loopback server of the ONNX Runtime tests stands in for GitHub and
//! PyPI; the build's libraries are fixture ELF files that link what a real
//! upstream CUDA build links.

use super::installs::{install, test_api};
use super::*;
use crate::version_manager::VersionManager;
use pumas_library::network::{GitHubAsset, GitHubRelease, ReleasesCache};
use pumas_library::process::BinaryLaunchConfig;
use std::time::Duration;

const RELEASE_TAG: &str = "b12969";
const CUDA_TAG: &str = "b12969+cuda-12";
const CUDA_ARCHIVE: &str = "llama-b12969-bin-ubuntu-cuda-12.8-x64.tar.gz";
/// A versioned release made from the same commit as `b12969`, publishing no
/// binaries of its own.
const VERSIONED_TAG: &str = "v1.1.1";
const COMMIT: &str = "1579b02545274244eb159d204218d8dfab37baf0";

/// An upstream Linux CUDA build archive whose CUDA backend links `backend`.
fn build_archive(backend: &[&str]) -> Vec<u8> {
    use super::super::native_links::tests::elf_needing;
    let compressed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    let mut archive = tar::Builder::new(compressed);
    let mut append = |path: &str, bytes: &[u8], mode: u32| {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(mode);
        header.set_cksum();
        archive
            .append_data(&mut header, format!("llama-{RELEASE_TAG}/{path}"), bytes)
            .unwrap();
    };
    append(
        "llama-server",
        &elf_needing(&["libllama.so.0", "libc.so.6"]),
        0o755,
    );
    append("libllama.so.0", &elf_needing(&["libggml-base.so.0"]), 0o644);
    append("libggml-base.so.0", &elf_needing(&["libc.so.6"]), 0o644);
    append("libggml-cuda.so", &elf_needing(backend), 0o644);
    archive.into_inner().unwrap().finish().unwrap()
}

/// Publish release `b12969` with its Linux CUDA 12.8 build, the versioned
/// release `v1.1.1` of the same commit, and NVIDIA's CUDA 12 wheels. Only
/// `b12969` answers the GitHub release API.
fn publish_release(server: &FixtureServer, root: &Path, archive: Vec<u8>) {
    let url = format!("{}/archives/{CUDA_ARCHIVE}", server.base_url);
    server.route(
        &format!("/repos/ggml-org/llama.cpp/releases/tags/{RELEASE_TAG}"),
        serde_json::to_vec(&serde_json::json!({
            "tag_name": RELEASE_TAG,
            "name": RELEASE_TAG,
            "published_at": "2026-12-03T00:00:00Z",
            "html_url": format!("https://github.com/ggml-org/llama.cpp/releases/tag/{RELEASE_TAG}"),
            "prerelease": true,
            "target_commitish": COMMIT,
            "assets": [{
                "id": 12969, "name": CUDA_ARCHIVE, "size": archive.len(),
                "browser_download_url": url,
                "digest": format!("sha256:{}", sha256_hex(&archive)),
            }],
        }))
        .unwrap(),
        "application/json",
    );
    let versioned = GitHubRelease {
        tag_name: VERSIONED_TAG.into(),
        name: VERSIONED_TAG.into(),
        published_at: "2026-12-04T00:00:00Z".into(),
        body: None,
        tarball_url: None,
        zipball_url: None,
        prerelease: false,
        assets: vec![GitHubAsset {
            name: "nightly-tag.txt".into(),
            size: 7,
            download_url: format!("{}/archives/nightly-tag.txt", server.base_url),
            content_type: Some("text/plain".into()),
        }],
        html_url: format!("https://github.com/ggml-org/llama.cpp/releases/tag/{VERSIONED_TAG}"),
        total_size: None,
        archive_size: None,
        dependencies_size: None,
        unavailable_reason: None,
        install_availability: None,
        target_commitish: Some(COMMIT.into()),
        // As a listing records it once the pointer was followed.
        asset_release_tag: Some(RELEASE_TAG.into()),
    };
    ReleasesCache::new(root.join("launcher-data/cache"), Duration::from_secs(3600))
        .set_disk(
            AppId::LlamaCpp.github_repo(),
            &[
                versioned,
                GitHubRelease {
                    tag_name: RELEASE_TAG.into(),
                    name: RELEASE_TAG.into(),
                    published_at: "2026-12-03T00:00:00Z".into(),
                    body: None,
                    tarball_url: None,
                    zipball_url: None,
                    prerelease: true,
                    assets: vec![GitHubAsset {
                        name: CUDA_ARCHIVE.into(),
                        size: archive.len() as u64,
                        download_url: url,
                        content_type: Some("application/gzip".into()),
                    }],
                    html_url: format!(
                        "https://github.com/ggml-org/llama.cpp/releases/tag/{RELEASE_TAG}"
                    ),
                    total_size: None,
                    archive_size: None,
                    dependencies_size: None,
                    unavailable_reason: None,
                    install_availability: None,
                    target_commitish: Some(COMMIT.into()),
                    asset_release_tag: None,
                },
            ],
        )
        .unwrap();
    server.route(
        &format!("/archives/{CUDA_ARCHIVE}"),
        archive,
        "application/gzip",
    );
    publish_cuda12_closure(server, WheelPlatform::LinuxX64, 4096);
}

async fn llama_manager(
    root: &Path,
    api: &pumas_library::PumasApi,
    server: &FixtureServer,
) -> VersionManager {
    let mut manager =
        VersionManager::new_with_acquisition(root, AppId::LlamaCpp, api.acquisition().clone())
            .await
            .unwrap();
    manager.github_client = Arc::new(
        GitHubClient::with_loopback_api(
            manager.cache_dir(),
            Duration::from_secs(3600),
            server.base_url.clone(),
        )
        .unwrap(),
    );
    manager.cuda_availability = Arc::new(CudaAvailability::new(sources(server)));
    manager
}

#[tokio::test]
async fn a_cuda_build_installs_with_its_own_cuda_runtime_and_cublas() {
    let root = tempfile::TempDir::new().unwrap();
    let server = FixtureServer::start().await;
    publish_release(
        &server,
        root.path(),
        build_archive(&[
            "libggml-base.so.0",
            "libcudart.so.12",
            "libcublas.so.12",
            "libcuda.so.1",
        ]),
    );
    let api = test_api(root.path()).await;
    let manager = llama_manager(root.path(), &api, &server).await;

    install(&manager, CUDA_TAG).await.unwrap();

    let version_dir = manager.version_path(CUDA_TAG).unwrap();
    let library_dir = version_dir.join("cuda").join("lib");
    // The CUDA runtime and cuBLAS (with cuBLASLt), and the NVRTC this cuBLAS
    // release requires: the newest CUDA 12 releases, not the 12.8 minimum.
    for library in [
        "libcudart.so.12",
        "libcublas.so.12",
        "libcublasLt.so.12",
        "libnvrtc.so.12",
    ] {
        assert!(library_dir.join(library).is_file(), "{library}");
    }
    assert!(!library_dir.join("libcudnn.so.9").exists());
    let record: serde_json::Value = serde_json::from_slice(
        &std::fs::read(version_dir.join("cuda").join("libraries.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(record["requirements"]["project"], "llama.cpp");
    assert_eq!(record["requirements"]["wheel"], CUDA_ARCHIVE);
    assert_eq!(
        record["requirements"]["requires"],
        serde_json::json!([
            "nvidia-cuda-runtime-cu12>=12.8,<13",
            "nvidia-cublas-cu12>=12.8,<13"
        ])
    );
    let versions: Vec<(String, String)> = record["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|package| {
            (
                package["project"].as_str().unwrap().to_owned(),
                package["version"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert!(
        versions.contains(&("nvidia-cuda-runtime-cu12".into(), "12.9.79".into())),
        "{versions:?}"
    );

    // The server's library search path starts with its own directory and
    // those libraries.
    let config =
        BinaryLaunchConfig::llama_cpp_dedicated(CUDA_TAG, &version_dir, "127.0.0.1", 18081, "m");
    let binary_dir = config.binary_path.parent().unwrap().to_path_buf();
    assert!(binary_dir.join("libggml-cuda.so").is_file());
    let path = config.env_vars.get("LD_LIBRARY_PATH").unwrap();
    assert!(
        path.starts_with(&format!(
            "{}:{}",
            binary_dir.display(),
            library_dir.display()
        )),
        "{path}"
    );
    // So does the version's own launch wrapper.
    let wrapper = std::fs::read_to_string(version_dir.join("bin").join("llama-server")).unwrap();
    assert!(
        wrapper.contains(
            "export LD_LIBRARY_PATH=\"$BINARY_DIR:$ROOT/cuda/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}\""
        ),
        "{wrapper}"
    );
    manager.shutdown_installations().await.unwrap();
}

#[tokio::test]
async fn a_cuda_build_that_links_a_library_no_wheel_provides_is_refused() {
    let root = tempfile::TempDir::new().unwrap();
    let server = FixtureServer::start().await;
    publish_release(
        &server,
        root.path(),
        build_archive(&["libcudart.so.12", "libcublas.so.12", "libnccl.so.2"]),
    );
    let api = test_api(root.path()).await;
    let manager = llama_manager(root.path(), &api, &server).await;

    let refused = install(&manager, CUDA_TAG).await.unwrap_err();
    assert!(
        refused.contains("libnccl.so.2 (needed by libggml-cuda.so)"),
        "{refused}"
    );
    assert!(manager
        .version_path(CUDA_TAG)
        .is_ok_and(|path| !path.exists()));
    manager.shutdown_installations().await.ok();
}

#[tokio::test]
async fn a_cuda_build_newer_than_every_published_runtime_is_refused() {
    let root = tempfile::TempDir::new().unwrap();
    let server = FixtureServer::start().await;
    publish_release(
        &server,
        root.path(),
        build_archive(&["libcudart.so.12", "libcublas.so.12"]),
    );
    // Only CUDA 12.6 runtimes are published.
    publish(
        &server,
        "/pypi/simple",
        "nvidia-cuda-runtime-cu12",
        vec![IndexEntry::wheel(
            &wheel_filename(
                WheelPlatform::LinuxX64,
                "nvidia_cuda_runtime_cu12",
                "12.6.77",
            ),
            b"older".to_vec(),
            &[],
        )],
    );
    let api = test_api(root.path()).await;
    let manager = llama_manager(root.path(), &api, &server).await;

    let refused = install(&manager, CUDA_TAG).await.unwrap_err();
    assert!(
        refused.contains("No release of nvidia-cuda-runtime-cu12")
            && refused.contains(">=12.8")
            && refused.contains("llama.cpp b12969"),
        "{refused}"
    );
    manager.shutdown_installations().await.ok();
}

#[tokio::test]
async fn a_versioned_release_installs_the_cuda_build_of_its_commit() {
    let root = tempfile::TempDir::new().unwrap();
    let server = FixtureServer::start().await;
    publish_release(
        &server,
        root.path(),
        build_archive(&["libcudart.so.12", "libcublas.so.12"]),
    );
    let api = test_api(root.path()).await;
    let manager = llama_manager(root.path(), &api, &server).await;
    let tag = format!("{VERSIONED_TAG}+cuda-12");

    let listed = manager.get_available_releases(false).await.unwrap();
    let entry = listed
        .iter()
        .find(|release| release.tag_name == tag)
        .unwrap_or_else(|| panic!("{tag} is listed"));
    assert_eq!(entry.assets.len(), 1);
    assert_eq!(entry.assets[0].name, CUDA_ARCHIVE);

    install(&manager, &tag).await.unwrap();

    let version_dir = manager.version_path(&tag).unwrap();
    assert!(version_dir
        .join("cuda")
        .join("lib")
        .join("libcudart.so.12")
        .is_file());
    let config =
        BinaryLaunchConfig::llama_cpp_dedicated(&tag, &version_dir, "127.0.0.1", 18081, "m");
    assert!(config.binary_path.starts_with(&version_dir));
    let path = config.env_vars.get("LD_LIBRARY_PATH").unwrap();
    assert!(
        path.contains(&format!(
            "{}:",
            version_dir.join("cuda").join("lib").display()
        )) || path.ends_with(&version_dir.join("cuda").join("lib").display().to_string()),
        "{path}"
    );
    manager.shutdown_installations().await.unwrap();
}

/// The outcome of the work behind `updates`: `Ok` on success, else the error.
async fn outcome(
    mut updates: tokio::sync::mpsc::Receiver<ProgressUpdate>,
) -> std::result::Result<(), String> {
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            match updates.recv().await {
                Some(ProgressUpdate::Completed { success: true }) => return Ok(()),
                Some(ProgressUpdate::Error { message }) => return Err(message),
                Some(_) => {}
                None => return Err("the work ended without an outcome".into()),
            }
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn a_cuda_build_installed_without_its_libraries_is_repaired_in_place() {
    use pumas_library::llama_cpp_distribution::missing_cuda_libraries;
    let root = tempfile::TempDir::new().unwrap();
    let server = FixtureServer::start().await;
    publish_release(
        &server,
        root.path(),
        build_archive(&["libcudart.so.12", "libcublas.so.12"]),
    );
    let api = test_api(root.path()).await;
    let manager = llama_manager(root.path(), &api, &server).await;
    install(&manager, CUDA_TAG).await.unwrap();
    let version_dir = manager.version_path(CUDA_TAG).unwrap();
    let binary_dir = version_dir.join(format!("llama-{RELEASE_TAG}"));
    let server_before = std::fs::read(binary_dir.join("llama-server")).unwrap();
    // As an earlier Pumas left it: the build without its CUDA libraries.
    std::fs::remove_dir_all(version_dir.join("cuda")).unwrap();
    let reason = missing_cuda_libraries(&binary_dir, &version_dir).unwrap();
    assert!(reason.contains("choose Repair"), "{reason}");

    // The repair is offered with what it downloads, before anything is.
    let repair = manager
        .version_repair(CUDA_TAG)
        .await
        .unwrap()
        .expect("the build needs a repair");
    assert!(repair.download_bytes > 0);
    let projects: Vec<(&str, &str)> = repair
        .packages
        .iter()
        .map(|package| (package.project.as_str(), package.version.as_str()))
        .collect();
    assert!(
        projects.contains(&("nvidia-cuda-runtime-cu12", "12.9.79"))
            && projects.contains(&("nvidia-cublas-cu12", "12.9.3.13")),
        "{projects:?}"
    );
    assert_eq!(
        repair.download_bytes,
        repair
            .packages
            .iter()
            .map(|package| package.size.unwrap())
            .sum::<u64>()
    );

    outcome(manager.repair_version(CUDA_TAG).await.unwrap())
        .await
        .unwrap();

    for library in ["libcudart.so.12", "libcublas.so.12", "libcublasLt.so.12"] {
        assert!(
            version_dir.join("cuda").join("lib").join(library).is_file(),
            "{library}"
        );
    }
    let record: serde_json::Value = serde_json::from_slice(
        &std::fs::read(version_dir.join("cuda").join("libraries.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        record["requirements"]["requires"],
        serde_json::json!([
            "nvidia-cuda-runtime-cu12>=12.0,<13",
            "nvidia-cublas-cu12>=12.0,<13"
        ])
    );
    assert_eq!(missing_cuda_libraries(&binary_dir, &version_dir), None);
    // The build itself is untouched and no staging is left.
    assert_eq!(
        std::fs::read(binary_dir.join("llama-server")).unwrap(),
        server_before
    );
    let staged: Vec<_> = std::fs::read_dir(&version_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with('.'))
        .collect();
    assert!(staged.is_empty(), "{staged:?}");
    // The downloads were cached outside the versions directory, whose
    // entries are versions.
    let cached: Vec<_> = std::fs::read_dir(manager.versions_dir())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.contains("wheel") || name.contains("repair"))
        .collect();
    assert!(cached.is_empty(), "{cached:?}");
    let validation = manager.validate_installations().await.unwrap();
    assert!(validation.orphaned_dirs.is_empty(), "{validation:?}");
    assert!(validation.removed_tags.is_empty(), "{validation:?}");

    // A repaired version needs none, and asking for one says why.
    assert!(manager.version_repair(CUDA_TAG).await.unwrap().is_none());
    let refused = outcome(manager.repair_version(CUDA_TAG).await.unwrap())
        .await
        .unwrap_err();
    assert!(refused.contains("needs no repair"), "{refused}");
    manager.shutdown_installations().await.unwrap();
}

#[tokio::test]
async fn a_failed_repair_is_kept_like_a_failed_installation() {
    let root = tempfile::TempDir::new().unwrap();
    let server = FixtureServer::start().await;
    publish_release(
        &server,
        root.path(),
        build_archive(&["libcudart.so.12", "libcublas.so.12"]),
    );
    let api = test_api(root.path()).await;
    let mut manager = llama_manager(root.path(), &api, &server).await;
    install(&manager, CUDA_TAG).await.unwrap();
    let version_dir = manager.version_path(CUDA_TAG).unwrap();
    std::fs::remove_dir_all(version_dir.join("cuda")).unwrap();
    // The package indexes are gone, so the repair cannot find what it needs.
    let mut gone = sources(&server);
    gone.requirement_indexes = vec![format!("{}/gone/simple/", server.base_url)];
    gone.wheel_index = format!("{}/gone/simple/", server.base_url);
    manager.cuda_availability = Arc::new(CudaAvailability::new(gone));

    let error = outcome(manager.repair_version(CUDA_TAG).await.unwrap())
        .await
        .unwrap_err();
    // Its end was recorded before it stopped being reported as installing.
    let status = manager.install_status().await;
    assert_eq!(status.installing_tag, None);
    let failure = status.last_failure.expect("the failed repair is kept");
    assert_eq!(failure.tag, CUDA_TAG);
    assert_eq!(failure.error, error);
    manager.shutdown_installations().await.unwrap();
}

/// Serve a release listing whose only release is the versioned release, as
/// when its build release has fallen out of the listing's pages, with a
/// build pointer that names `pointed`.
fn publish_listing_without_the_build(server: &FixtureServer, pointed: &str) {
    let pointer = format!("{}/archives/nightly-tag.txt", server.base_url);
    server.route(
        "/repos/ggml-org/llama.cpp/releases?per_page=100&page=1",
        serde_json::to_vec(&serde_json::json!([{
            "tag_name": VERSIONED_TAG,
            "name": VERSIONED_TAG,
            "published_at": "2026-12-04T00:00:00Z",
            "html_url": format!("https://github.com/ggml-org/llama.cpp/releases/tag/{VERSIONED_TAG}"),
            "prerelease": false,
            "target_commitish": COMMIT,
            "assets": [{
                "name": "nightly-tag.txt", "size": pointed.len() + 1,
                "browser_download_url": pointer,
            }],
        }]))
        .unwrap(),
        "application/json",
    );
    server.route(
        "/archives/nightly-tag.txt",
        format!("{pointed}\n").into_bytes(),
        "text/plain",
    );
    // The versioned release's tag, a lightweight tag of the commit.
    server.route(
        "/repos/ggml-org/llama.cpp/git/matching-refs/tags/v",
        serde_json::to_vec(&serde_json::json!([{
            "ref": format!("refs/tags/{VERSIONED_TAG}"),
            "object": { "sha": COMMIT, "type": "commit" },
        }]))
        .unwrap(),
        "application/json",
    );
}

#[tokio::test]
async fn a_versioned_release_whose_build_left_the_listing_still_installs() {
    let root = tempfile::TempDir::new().unwrap();
    let server = FixtureServer::start().await;
    publish_release(
        &server,
        root.path(),
        build_archive(&["libcudart.so.12", "libcublas.so.12"]),
    );
    publish_listing_without_the_build(&server, RELEASE_TAG);
    let api = test_api(root.path()).await;
    let manager = llama_manager(root.path(), &api, &server).await;
    let tag = format!("{VERSIONED_TAG}+cuda-12");

    // The build release is fetched by the tag the pointer names.
    let listed = manager.get_available_releases(true).await.unwrap();
    let entry = listed
        .iter()
        .find(|release| release.tag_name == tag)
        .unwrap_or_else(|| panic!("{tag} is listed"));
    assert_eq!(entry.unavailable_reason, None);
    assert_eq!(entry.assets[0].name, CUDA_ARCHIVE);

    install(&manager, &tag).await.unwrap();
    assert!(manager
        .version_path(&tag)
        .unwrap()
        .join("cuda")
        .join("libraries.json")
        .is_file());
    manager.shutdown_installations().await.unwrap();
}

#[tokio::test]
async fn a_versioned_release_whose_build_cannot_be_found_says_why() {
    let root = tempfile::TempDir::new().unwrap();
    let server = FixtureServer::start().await;
    publish_release(
        &server,
        root.path(),
        build_archive(&["libcudart.so.12", "libcublas.so.12"]),
    );
    // The pointer names a release GitHub does not answer for.
    publish_listing_without_the_build(&server, "b99999");
    let api = test_api(root.path()).await;
    let manager = llama_manager(root.path(), &api, &server).await;

    let listed = manager.get_available_releases(true).await.unwrap();
    let entry = listed
        .iter()
        .find(|release| release.tag_name == VERSIONED_TAG)
        .expect("the versioned release is listed");
    let reason = entry.unavailable_reason.clone().unwrap();
    assert!(
        reason.contains("publishes no binaries of its own") && reason.contains(&COMMIT[..12]),
        "{reason}"
    );
    assert!(entry.assets.is_empty());

    let refused = install(&manager, VERSIONED_TAG).await.unwrap_err();
    assert!(refused.contains(&reason), "{refused}");
    manager.shutdown_installations().await.unwrap();
}
