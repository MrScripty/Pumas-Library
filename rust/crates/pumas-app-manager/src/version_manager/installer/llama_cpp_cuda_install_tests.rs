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
    use super::super::llama_cpp_cuda::tests::elf_needing;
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
        asset_release_tag: None,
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

    // The server is launched with its own directory and those libraries as
    // its only library search path.
    let config =
        BinaryLaunchConfig::llama_cpp_dedicated(CUDA_TAG, &version_dir, "127.0.0.1", 18081, "m");
    let binary_dir = config.binary_path.parent().unwrap().to_path_buf();
    assert!(binary_dir.join("libggml-cuda.so").is_file());
    assert_eq!(
        config.env_vars.get("LD_LIBRARY_PATH"),
        Some(&format!(
            "{}:{}",
            binary_dir.display(),
            library_dir.display()
        ))
    );
    // So does the version's own launch wrapper.
    let wrapper = std::fs::read_to_string(version_dir.join("bin").join("llama-server")).unwrap();
    assert!(
        wrapper.contains("export LD_LIBRARY_PATH=\"$BINARY_DIR:$ROOT/cuda/lib\""),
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
    assert!(config
        .env_vars
        .get("LD_LIBRARY_PATH")
        .is_some_and(|path| path.ends_with("cuda/lib")));
    manager.shutdown_installations().await.unwrap();
}
