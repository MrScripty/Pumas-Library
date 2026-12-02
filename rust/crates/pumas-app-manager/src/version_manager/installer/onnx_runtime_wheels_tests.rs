//! ONNX Runtime from Microsoft's Python wheels, and the GitHub releases as the
//! source Pumas falls back to.
//!
//! The loopback server of the CUDA library tests stands in for PyPI, the
//! ONNX Runtime CUDA feeds and the GitHub API. Its runtime wheels are small
//! fixture zips laid out like Microsoft's.

use super::super::onnx_runtime_wheels;
use super::*;
use onnx_runtime_wheels::ListingDeadlines;
use pumas_library::onnx_runtime_distribution as distribution;

const LISTING: ListingDeadlines = ListingDeadlines::LISTING;

/// The runtime library's file name inside a wheel for `platform`.
fn main_library(platform: WheelPlatform, version: &str) -> String {
    match platform {
        WheelPlatform::LinuxX64 | WheelPlatform::LinuxAarch64 => {
            format!("libonnxruntime.so.{version}")
        }
        WheelPlatform::MacosArm64 => format!("libonnxruntime.{version}.dylib"),
        WheelPlatform::WindowsX64 | WheelPlatform::WindowsArm64 => "onnxruntime.dll".into(),
    }
}

fn provider_library(platform: WheelPlatform, provider: &str) -> String {
    match platform {
        WheelPlatform::WindowsX64 | WheelPlatform::WindowsArm64 => {
            format!("onnxruntime_providers_{provider}.dll")
        }
        WheelPlatform::MacosArm64 => format!("libonnxruntime_providers_{provider}.dylib"),
        _ => format!("libonnxruntime_providers_{provider}.so"),
    }
}

/// A wheel laid out like Microsoft's `onnxruntime` and `onnxruntime-gpu`
/// wheels: the native libraries and the Python extension in
/// `onnxruntime/capi/`, the license and notices in `onnxruntime/`.
fn runtime_wheel(platform: WheelPlatform, version: &str, providers: &[&str]) -> Vec<u8> {
    use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};
    let mut writer = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    let mut add = |path: String, bytes: &[u8]| {
        writer.start_file(path, deflated).unwrap();
        writer.write_all(bytes).unwrap();
    };
    add("onnxruntime/__init__.py".into(), b"# package");
    add("onnxruntime/LICENSE".into(), b"MIT License fixture");
    add(
        "onnxruntime/ThirdPartyNotices.txt".into(),
        b"third party notices fixture",
    );
    add(
        format!("onnxruntime/capi/{}", main_library(platform, version)),
        format!("onnx runtime {version} library").as_bytes(),
    );
    for provider in providers {
        add(
            format!("onnxruntime/capi/{}", provider_library(platform, provider)),
            format!("{provider} provider fixture").as_bytes(),
        );
    }
    add(
        "onnxruntime/capi/onnxruntime_pybind11_state.cpython-312-x86_64-linux-gnu.so".into(),
        b"python extension",
    );
    add(
        "onnxruntime/capi/onnxruntime_pybind11_state.pyd".into(),
        b"python extension",
    );
    add(
        format!("onnxruntime-{version}.dist-info/METADATA"),
        b"Metadata-Version: 2.1",
    );
    writer.finish().unwrap().into_inner()
}

fn cpu_wheel_name(platform: WheelPlatform, version: &str) -> String {
    format!(
        "onnxruntime-{version}-cp312-cp312-{}.whl",
        platform_tag(platform)
    )
}

fn gpu_wheel_name(platform: WheelPlatform, version: &str) -> String {
    format!(
        "onnxruntime_gpu-{version}-cp312-cp312-{}.whl",
        platform_tag(platform)
    )
}

fn cpu_entry(platform: WheelPlatform, version: &str) -> IndexEntry {
    IndexEntry::wheel(
        &cpu_wheel_name(platform, version),
        runtime_wheel(platform, version, &["shared"]),
        &["numpy>=1.21.6"],
    )
}

fn gpu_entry(platform: WheelPlatform, version: &str, requires: &[&str]) -> IndexEntry {
    IndexEntry::wheel(
        &gpu_wheel_name(platform, version),
        runtime_wheel(platform, version, &["shared", "cuda"]),
        requires,
    )
}

#[tokio::test]
async fn the_indexes_list_each_compatible_build_with_its_wheel() {
    let server = FixtureServer::start().await;
    let platform = WheelPlatform::LinuxX64;
    let mut prerelease = cpu_entry(platform, "1.33.0rc1");
    prerelease.metadata = None;
    publish(
        &server,
        "/runtime/simple",
        "onnxruntime",
        vec![
            // Below the C API Pumas requests.
            cpu_entry(platform, "1.23.2"),
            cpu_entry(platform, RELEASE),
            cpu_entry(platform, "1.32.0"),
            // Another platform's wheel of the same release.
            cpu_entry(WheelPlatform::WindowsX64, "1.32.0"),
            prerelease,
        ],
    );
    // PyPI publishes one CUDA major of a release, the feed the other.
    publish(
        &server,
        "/pypi/simple",
        "onnxruntime-gpu",
        vec![gpu_entry(platform, "1.32.0", CUDA13_EXTRAS)],
    );
    publish(
        &server,
        "/feed12/simple",
        "onnxruntime-gpu",
        vec![gpu_entry(platform, "1.29.0", CUDA12_EXTRAS)],
    );

    let listed = onnx_runtime_wheels::list_index_releases(&sources(&server), platform, LISTING)
        .await
        .unwrap();
    let tags: Vec<&str> = listed
        .iter()
        .map(|release| release.tag_name.as_str())
        .collect();
    assert_eq!(
        tags,
        [
            "v1.32.0+cpu",
            "v1.32.0+cuda12",
            "v1.32.0+cuda13",
            "v1.29.0+cuda12",
            "v1.24.2+cpu"
        ],
        "newest release first, its builds in variant order"
    );
    let build = |tag: &str| {
        listed
            .iter()
            .find(|release| release.tag_name == tag)
            .unwrap()
    };
    let cpu = build("v1.32.0+cpu");
    assert_eq!(cpu.name, "v1.32.0 (CPU)");
    assert_eq!(cpu.assets.len(), 1);
    assert_eq!(cpu.assets[0].name, cpu_wheel_name(platform, "1.32.0"));
    assert_eq!(cpu.archive_size, Some(cpu.assets[0].size));
    assert!(onnx_runtime_wheels::is_wheel_release(cpu));
    assert_eq!(
        build("v1.29.0+cuda12").assets[0].name,
        gpu_wheel_name(platform, "1.29.0")
    );
    assert!(build("v1.29.0+cuda12")
        .html_url
        .ends_with("/feed12/simple/"));

    // A platform without CUDA builds lists only what the CPU index has.
    let none = onnx_runtime_wheels::list_index_releases(
        &sources(&server),
        WheelPlatform::MacosArm64,
        LISTING,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        none.contains("lists no final onnxruntime 1.24 or newer wheel for macos-arm64"),
        "{none}"
    );
}

#[cfg(all(
    any(target_os = "linux", target_os = "windows"),
    target_arch = "x86_64"
))]
#[tokio::test]
async fn a_cuda_index_that_does_not_answer_holds_back_no_cpu_build() {
    let server = FixtureServer::start().await;
    let platform = WheelPlatform::LinuxX64;
    publish(
        &server,
        "/runtime/simple",
        "onnxruntime",
        vec![cpu_entry(platform, "1.32.0")],
    );
    publish(
        &server,
        "/pypi/simple",
        "onnxruntime-gpu",
        vec![gpu_entry(platform, "1.32.0", CUDA13_EXTRAS)],
    );
    publish(
        &server,
        "/feed12/simple",
        "onnxruntime-gpu",
        vec![gpu_entry(platform, "1.29.0", CUDA12_EXTRAS)],
    );
    let stalled = "/feed12/simple/onnxruntime-gpu/";
    server.stall(stalled);
    let deadlines = ListingDeadlines {
        runtime_index: std::time::Duration::from_secs(60),
        cuda_indexes: std::time::Duration::from_millis(500),
    };
    let started = std::time::Instant::now();
    let listed = onnx_runtime_wheels::list_index_releases(&sources(&server), platform, deadlines)
        .await
        .unwrap();
    assert!(
        started.elapsed() < std::time::Duration::from_secs(20),
        "the listing waited {:?} for a CUDA index",
        started.elapsed()
    );
    let tags: Vec<&str> = listed
        .iter()
        .map(|release| release.tag_name.as_str())
        .collect();
    assert_eq!(
        tags,
        ["v1.32.0+cpu", "v1.32.0+cuda12", "v1.32.0+cuda13"],
        "the feed that did not answer adds no build; every other build lists"
    );
    server.release(stalled);
}

#[cfg(all(
    any(target_os = "linux", target_os = "windows"),
    target_arch = "x86_64"
))]
#[tokio::test]
async fn a_cpu_index_that_does_not_answer_fails_the_source_with_the_reason() {
    let server = FixtureServer::start().await;
    let platform = WheelPlatform::LinuxX64;
    publish(
        &server,
        "/runtime/simple",
        "onnxruntime",
        vec![cpu_entry(platform, "1.32.0")],
    );
    let stalled = "/runtime/simple/onnxruntime/";
    server.stall(stalled);
    let deadlines = ListingDeadlines {
        runtime_index: std::time::Duration::from_millis(500),
        cuda_indexes: std::time::Duration::from_millis(500),
    };
    let error = onnx_runtime_wheels::list_index_releases(&sources(&server), platform, deadlines)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("did not answer within"), "{error}");
    server.release(stalled);
}

#[tokio::test]
async fn a_kept_selection_whose_gpu_wheel_is_gone_gives_way_to_another() {
    let server = FixtureServer::start().await;
    let platform = WheelPlatform::LinuxX64;
    let other = format!(
        "onnxruntime_gpu-{RELEASE}-cp313-cp313-{}.whl",
        platform_tag(platform)
    );
    publish(
        &server,
        "/pypi/simple",
        "onnxruntime-gpu",
        vec![
            gpu_entry(platform, RELEASE, CUDA12_EXTRAS),
            IndexEntry::wheel(
                &other,
                runtime_wheel(platform, RELEASE, &["shared", "cuda"]),
                CUDA12_EXTRAS,
            ),
        ],
    );
    publish_cuda12_closure(&server, platform, 64);
    let sources = sources(&server);
    let tag = "v1.24.2+cuda12";
    let selection = onnx_cuda::resolve(&sources, tag, &release(), 12, platform)
        .await
        .unwrap();
    let chosen = selection.requirements.runtime.clone().unwrap();
    assert_eq!(onnx_cuda::vanished_wheel(&sources, &selection).await, None);

    // The chosen wheel's file is withdrawn.
    server.unroute(&format!("/files/pypi/simple/{}", chosen.filename));
    sources.cache.refresh();
    let gone = onnx_cuda::vanished_wheel(&sources, &selection)
        .await
        .expect("the withdrawn onnxruntime-gpu wheel is found gone");
    assert_eq!(gone.filename, chosen.filename);

    let again = onnx_cuda::resolve_excluding(
        &sources,
        tag,
        &release(),
        12,
        platform,
        &std::collections::BTreeSet::from([chosen.filename.clone()]),
    )
    .await
    .unwrap();
    let replacement = again.requirements.runtime.unwrap();
    assert_ne!(replacement.filename, chosen.filename);
    assert!(
        [gpu_wheel_name(platform, RELEASE), other].contains(&replacement.filename),
        "{}",
        replacement.filename
    );
}

/// A GitHub API that answers nothing for ONNX Runtime and has no cached
/// listing, like `microsoft/onnxruntime` after it returned 404.
fn missing_github(server: &FixtureServer, root: &Path) -> Arc<GitHubClient> {
    Arc::new(
        GitHubClient::with_loopback_api(
            root.join("cache"),
            std::time::Duration::from_secs(3600),
            server.base_url.clone(),
        )
        .unwrap(),
    )
}

#[cfg(any(
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "macos", target_arch = "aarch64"),
    all(
        target_os = "windows",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
))]
#[tokio::test]
async fn the_listing_uses_the_indexes_while_github_is_gone() {
    let root = tempfile::TempDir::new().unwrap();
    let server = FixtureServer::start().await;
    let platform = WheelPlatform::host().unwrap();
    publish(
        &server,
        "/runtime/simple",
        "onnxruntime",
        vec![cpu_entry(platform, "1.32.0")],
    );
    let listed = onnx_runtime_wheels::list_releases(
        &sources(&server),
        &missing_github(&server, root.path()),
        false,
    )
    .await
    .unwrap()
    .releases;
    assert!(listed
        .iter()
        .any(|release| release.tag_name == "v1.32.0+cpu"
            && onnx_runtime_wheels::is_wheel_release(release)));
    assert!(
        !server
            .requested_paths()
            .iter()
            .any(|path| path.starts_with("/repos/")),
        "GitHub is asked only when the indexes cannot list releases"
    );
}

#[tokio::test]
async fn every_source_that_fails_is_named_with_its_reason() {
    let root = tempfile::TempDir::new().unwrap();
    let server = FixtureServer::start().await;
    let error = onnx_runtime_wheels::list_releases(
        &sources(&server),
        &missing_github(&server, root.path()),
        false,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("No ONNX Runtime release source could list releases"),
        "{error}"
    );
    assert!(error.contains("Python package indexes"), "{error}");
    assert!(
        error.contains("GitHub releases (microsoft/onnxruntime)"),
        "{error}"
    );
    assert!(
        server
            .requested_paths()
            .iter()
            .any(|path| path.starts_with("/repos/microsoft/onnxruntime/releases")),
        "GitHub is asked once the indexes failed"
    );
}

#[cfg(any(
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(target_os = "macos", target_arch = "aarch64"),
    all(
        target_os = "windows",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
))]
mod extraction {
    use super::*;

    fn wheel_file(dir: &Path, bytes: Vec<u8>) -> File {
        let path = dir.join("runtime.whl");
        std::fs::write(&path, bytes).unwrap();
        File::open(path).unwrap()
    }

    fn selected(bytes: &[u8]) -> onnx_cuda::SelectedWheel {
        onnx_cuda::SelectedWheel {
            project: "onnxruntime".into(),
            version: "1.32.0".into(),
            filename: "onnxruntime-1.32.0-fixture.whl".into(),
            url: "http://127.0.0.1/unused".into(),
            sha256: sha256_hex(bytes),
            size: Some(bytes.len() as u64),
        }
    }

    #[test]
    fn a_wheel_yields_its_native_libraries_laid_out_like_a_release_archive() {
        let platform = WheelPlatform::host().unwrap();
        let temp = tempfile::TempDir::new().unwrap();
        let bytes = runtime_wheel(platform, "1.32.0", &["shared", "cuda"]);
        let wheel = selected(&bytes);
        let stage = temp.path().join("stage");
        std::fs::create_dir(&stage).unwrap();
        onnx_runtime_wheels::extract_runtime_wheel(
            wheel_file(temp.path(), bytes),
            &wheel,
            &stage,
            platform,
        )
        .unwrap();

        // The runtime library takes the name the ONNX host loads.
        assert_eq!(
            std::fs::read(stage.join(distribution::library_relative_path())).unwrap(),
            b"onnx runtime 1.32.0 library"
        );
        let mut libraries: Vec<String> = std::fs::read_dir(stage.join("lib"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        libraries.sort();
        let mut expected = vec![
            std::path::Path::new(distribution::library_relative_path())
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            provider_library(platform, "cuda"),
            provider_library(platform, "shared"),
        ];
        expected.sort();
        assert_eq!(libraries, expected, "no Python extension, nothing else");
        assert!(stage.join("LICENSE").is_file());
        assert!(stage.join("ThirdPartyNotices.txt").is_file());
        assert!(!stage.join("onnxruntime").exists());

        let record: serde_json::Value = serde_json::from_slice(
            &std::fs::read(stage.join(onnx_runtime_wheels::SOURCE_RECORD)).unwrap(),
        )
        .unwrap();
        assert_eq!(record["source"], "python-index");
        assert_eq!(record["wheel"], wheel.filename);
        assert_eq!(record["wheel_sha256"], wheel.sha256);
        assert_eq!(record["libraries"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn a_wheel_without_the_runtime_library_is_refused() {
        use zip::{write::SimpleFileOptions, ZipWriter};
        let platform = WheelPlatform::host().unwrap();
        let temp = tempfile::TempDir::new().unwrap();
        let mut writer = ZipWriter::new(std::io::Cursor::new(Vec::new()));
        writer
            .start_file(
                format!("onnxruntime/capi/{}", provider_library(platform, "shared")),
                SimpleFileOptions::default(),
            )
            .unwrap();
        writer.write_all(b"provider only").unwrap();
        let bytes = writer.finish().unwrap().into_inner();
        let wheel = selected(&bytes);
        let stage = temp.path().join("stage");
        std::fs::create_dir(&stage).unwrap();
        let error = onnx_runtime_wheels::extract_runtime_wheel(
            wheel_file(temp.path(), bytes),
            &wheel,
            &stage,
            platform,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("has no ONNX Runtime library"), "{error}");
    }

    #[test]
    fn a_wheel_that_ships_the_runtime_as_a_link_is_refused() {
        use zip::{write::SimpleFileOptions, ZipWriter};
        let platform = WheelPlatform::host().unwrap();
        let temp = tempfile::TempDir::new().unwrap();
        let mut writer = ZipWriter::new(std::io::Cursor::new(Vec::new()));
        writer
            .add_symlink(
                format!("onnxruntime/capi/{}", main_library(platform, "1.32.0")),
                "/etc/passwd",
                SimpleFileOptions::default(),
            )
            .unwrap();
        let bytes = writer.finish().unwrap().into_inner();
        let wheel = selected(&bytes);
        let stage = temp.path().join("stage");
        std::fs::create_dir(&stage).unwrap();
        let error = onnx_runtime_wheels::extract_runtime_wheel(
            wheel_file(temp.path(), bytes),
            &wheel,
            &stage,
            platform,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("as a link"), "{error}");
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod installs {
    //! Installing ONNX Runtime from its wheels through the version manager.

    use super::super::installs::{install, onnx_manager, test_api};
    use super::*;

    #[tokio::test]
    async fn a_cpu_build_installs_from_its_wheel_while_github_is_gone() {
        let root = tempfile::TempDir::new().unwrap();
        let server = FixtureServer::start().await;
        let platform = WheelPlatform::LinuxX64;
        publish(
            &server,
            "/runtime/simple",
            "onnxruntime",
            vec![cpu_entry(platform, RELEASE)],
        );
        let api = test_api(root.path()).await;
        let manager = onnx_manager(root.path(), &api, &server).await;

        install(&manager, "v1.24.2+cpu").await.unwrap();

        let version_dir = manager.version_path("v1.24.2+cpu").unwrap();
        assert_eq!(
            std::fs::read(version_dir.join(distribution::library_relative_path())).unwrap(),
            format!("onnx runtime {RELEASE} library").as_bytes()
        );
        assert!(version_dir
            .join("lib/libonnxruntime_providers_shared.so")
            .is_file());
        assert!(version_dir
            .join(onnx_runtime_wheels::SOURCE_RECORD)
            .is_file());
        assert!(!version_dir.join("cuda").exists());
        assert!(manager
            .get_installed_versions()
            .await
            .unwrap()
            .contains(&"v1.24.2+cpu".to_owned()));
        // The wheel was verified against the index's SHA-256 and nothing was
        // asked of GitHub.
        assert!(!server
            .requested_paths()
            .iter()
            .any(|path| path.starts_with("/repos/")));
        manager.shutdown_installations().await.unwrap();
    }

    #[tokio::test]
    async fn a_cuda_build_installs_its_gpu_wheel_with_its_cuda_libraries() {
        let root = tempfile::TempDir::new().unwrap();
        let server = FixtureServer::start().await;
        let platform = WheelPlatform::LinuxX64;
        publish(
            &server,
            "/runtime/simple",
            "onnxruntime",
            vec![cpu_entry(platform, RELEASE)],
        );
        publish(
            &server,
            "/pypi/simple",
            "onnxruntime-gpu",
            vec![gpu_entry(platform, RELEASE, CUDA12_EXTRAS)],
        );
        publish_cuda12_closure(&server, platform, 64);
        let api = test_api(root.path()).await;
        let manager = onnx_manager(root.path(), &api, &server).await;

        let listed = manager.get_available_releases(false).await.unwrap();
        let cuda12 = listed
            .iter()
            .find(|release| release.tag_name == "v1.24.2+cuda12")
            .expect("the CUDA 12 build is listed");
        assert_eq!(cuda12.unavailable_reason, None);

        install(&manager, "v1.24.2+cuda12").await.unwrap();

        let version_dir = manager.version_path("v1.24.2+cuda12").unwrap();
        assert_eq!(
            std::fs::read(version_dir.join(distribution::library_relative_path())).unwrap(),
            format!("onnx runtime {RELEASE} library").as_bytes()
        );
        assert!(version_dir
            .join("lib/libonnxruntime_providers_cuda.so")
            .is_file());
        assert!(version_dir.join("cuda/lib/libcudart.so.12").is_file());
        let record: serde_json::Value = serde_json::from_slice(
            &std::fs::read(version_dir.join(onnx_runtime_wheels::SOURCE_RECORD)).unwrap(),
        )
        .unwrap();
        assert_eq!(record["project"], "onnxruntime-gpu");
        assert_eq!(record["wheel"], gpu_wheel_name(platform, RELEASE));
        let libraries: serde_json::Value = serde_json::from_slice(
            &std::fs::read(version_dir.join(distribution::CUDA_LIBRARIES_RECORD)).unwrap(),
        )
        .unwrap();
        assert_eq!(
            libraries["requirements"]["runtime"]["filename"],
            gpu_wheel_name(platform, RELEASE)
        );
        manager.shutdown_installations().await.unwrap();
    }
}
