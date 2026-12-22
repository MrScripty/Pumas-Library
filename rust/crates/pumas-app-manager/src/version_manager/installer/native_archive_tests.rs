//! Ollama install integrity and native archive extraction bounds.

use super::*;
use std::io::Write;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt as _};

const TAG: &str = "v0.1.2";

/// A `.tgz` asset name `select_ollama_asset` picks on this host, taken from
/// the shared naming rule.
fn host_ollama_asset() -> String {
    pumas_library::ollama_distribution::archive_names(std::env::consts::OS, std::env::consts::ARCH)
        .expect("the test host runs runtimes")
        .into_iter()
        .find(|name| name.ends_with(".tgz"))
        .expect("the rule names a .tgz archive")
}

fn ollama_binary_name() -> &'static str {
    if cfg!(windows) {
        "ollama.exe"
    } else {
        "ollama"
    }
}

/// Build a gzip tarball of regular `(path, contents, mode)` files followed by
/// `(path, target)` symbolic links.
fn tarball(files: &[(&str, &[u8], u32)], links: &[(&str, &str)]) -> Vec<u8> {
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    let mut builder = tar::Builder::new(encoder);
    for (path, contents, mode) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(contents.len() as u64);
        header.set_mode(*mode);
        header.set_entry_type(tar::EntryType::Regular);
        header.set_cksum();
        builder.append_data(&mut header, path, *contents).unwrap();
    }
    for (path, target) in links {
        let mut header = tar::Header::new_gnu();
        header.set_size(0);
        header.set_mode(0o777);
        header.set_entry_type(tar::EntryType::Symlink);
        builder.append_link(&mut header, path, target).unwrap();
    }
    builder.into_inner().unwrap().finish().unwrap()
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256Digest::of(bytes).to_string()
}

/// A loopback GitHub API and artifact origin for one Ollama release.
struct OllamaFixture {
    base_url: String,
    archive_requests: Arc<AtomicUsize>,
    server: JoinHandle<()>,
}

impl Drop for OllamaFixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn serve_ollama_release(archive: Vec<u8>, digest: Option<String>) -> OllamaFixture {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let archive_requests = Arc::new(AtomicUsize::new(0));
    let requests = archive_requests.clone();
    let download_url = format!("{base_url}/archive");
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let mut request = [0; 4096];
            let read = stream.read(&mut request).await.unwrap_or(0);
            let line = String::from_utf8_lossy(&request[..read])
                .lines()
                .next()
                .unwrap_or_default()
                .to_owned();
            let body =
                if line.starts_with(&format!("GET /repos/ollama/ollama/releases/tags/{TAG} ")) {
                    serde_json::to_vec(&serde_json::json!({
                        "tag_name": TAG,
                        "assets": [{
                            "id": 4242,
                            "name": host_ollama_asset(),
                            "size": archive.len(),
                            "browser_download_url": download_url,
                            "digest": digest.as_ref().map(|digest| format!("sha256:{digest}")),
                        }]
                    }))
                    .unwrap()
                } else if line.starts_with("GET /archive ") {
                    requests.fetch_add(1, Ordering::SeqCst);
                    archive.clone()
                } else {
                    let _ = stream
                    .write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await;
                    continue;
                };
            let _ = stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await;
            let _ = stream.write_all(&body).await;
        }
    });
    OllamaFixture {
        base_url,
        archive_requests,
        server,
    }
}

fn ollama_installer(root: &Path, base_url: &str) -> (VersionInstaller, Arc<MetadataManager>) {
    let metadata = Arc::new(MetadataManager::new(root));
    metadata.ensure_directories().unwrap();
    let installer = VersionInstaller::new(
        root.to_path_buf(),
        AppId::Ollama,
        metadata.clone(),
        Arc::new(RwLock::new(InstallationProgressTracker::new(
            root.join("launcher-data/cache"),
        ))),
        Arc::new(AtomicBool::new(false)),
    )
    .with_github_client(Arc::new(
        GitHubClient::with_loopback_api(
            root.join("launcher-data/cache"),
            Duration::from_secs(3600),
            base_url.to_owned(),
        )
        .unwrap(),
    ));
    (installer, metadata)
}

fn ollama_release(fixture: &OllamaFixture, size: u64) -> GitHubRelease {
    GitHubRelease {
        tag_name: TAG.into(),
        name: "Ollama fixture".into(),
        published_at: "2026-09-29T00:00:00Z".into(),
        body: None,
        tarball_url: None,
        zipball_url: None,
        prerelease: false,
        assets: vec![GitHubAsset {
            name: host_ollama_asset(),
            size,
            download_url: format!("{}/archive", fixture.base_url),
            content_type: Some("application/gzip".into()),
        }],
        html_url: format!("https://github.com/ollama/ollama/releases/tag/{TAG}"),
        total_size: Some(size),
        archive_size: Some(size),
        dependencies_size: None,
        unavailable_reason: None,
        install_availability: None,
        target_commitish: None,
        asset_release_tag: None,
    }
}

async fn install(root: &Path, fixture: &OllamaFixture, size: u64) -> Result<()> {
    let (installer, _) = ollama_installer(root, &fixture.base_url);
    // A closed receiver never blocks progress delivery.
    let (tx, rx) = mpsc::channel(1);
    drop(rx);
    installer
        .install_version(TAG, &ollama_release(fixture, size), tx)
        .await
}

fn cached_archive(root: &Path) -> PathBuf {
    root.join("launcher-data/cache/downloads")
        .join(host_ollama_asset())
}

fn assert_nothing_installed(root: &Path) {
    let versions = root.join("ollama-versions");
    assert!(!versions.join(TAG).exists());
    if versions.exists() {
        assert!(
            std::fs::read_dir(&versions).unwrap().all(|entry| !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".ollama-install-")),
            "a failed attempt must not leave its stage behind"
        );
    }
    assert!(MetadataManager::new(root)
        .get_installed_version(TAG, Some(AppId::Ollama))
        .unwrap()
        .is_none());
}

fn genuine_archive() -> Vec<u8> {
    tarball(&[("bin/ollama", b"genuine ollama binary", 0o4755)], &[])
}

#[tokio::test]
async fn ollama_install_publishes_only_publisher_verified_bytes() {
    let root = tempfile::tempdir().unwrap();
    let archive = genuine_archive();
    let fixture = serve_ollama_release(archive.clone(), Some(sha256_hex(&archive))).await;

    install(root.path(), &fixture, archive.len() as u64)
        .await
        .unwrap();

    let binary = root
        .path()
        .join("ollama-versions")
        .join(TAG)
        .join(ollama_binary_name());
    assert_eq!(std::fs::read(&binary).unwrap(), b"genuine ollama binary");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&binary).unwrap().permissions().mode() & 0o7777,
            0o755,
            "the archive's setuid bit must not survive"
        );
    }
    assert!(MetadataManager::new(root.path())
        .get_installed_version(TAG, Some(AppId::Ollama))
        .unwrap()
        .is_some());
    assert_eq!(std::fs::read(cached_archive(root.path())).unwrap(), archive);
    assert_eq!(fixture.archive_requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn ollama_install_refuses_a_wrong_or_missing_publisher_digest() {
    for digest in [Some(sha256_hex(b"different bytes")), None] {
        let root = tempfile::tempdir().unwrap();
        let archive = genuine_archive();
        let missing = digest.is_none();
        let fixture = serve_ollama_release(archive.clone(), digest).await;

        let error = install(root.path(), &fixture, archive.len() as u64)
            .await
            .unwrap_err()
            .to_string();

        if missing {
            assert!(error.contains("no publisher SHA-256 digest"), "{error}");
            assert_eq!(fixture.archive_requests.load(Ordering::SeqCst), 0);
        } else {
            assert!(
                error.contains("does not match the publisher digest"),
                "{error}"
            );
        }
        assert_nothing_installed(root.path());
        assert!(!cached_archive(root.path()).exists());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn ollama_install_refuses_a_symlinked_binary() {
    let root = tempfile::tempdir().unwrap();
    // The link stays inside the output, so only the binary check refuses it.
    let archive = tarball(
        &[("bin/libggml.so", b"shared library", 0o644)],
        &[("bin/ollama", "libggml.so")],
    );
    let fixture = serve_ollama_release(archive.clone(), Some(sha256_hex(&archive))).await;

    let error = install(root.path(), &fixture, archive.len() as u64)
        .await
        .unwrap_err()
        .to_string();

    assert!(error.contains("symbolic link"), "{error}");
    assert_nothing_installed(root.path());
}

#[tokio::test]
async fn ollama_cached_archive_is_reverified_by_hash() {
    let archive = genuine_archive();

    // A same-size tampered cache entry is discarded and downloaded again.
    let root = tempfile::tempdir().unwrap();
    let fixture = serve_ollama_release(archive.clone(), Some(sha256_hex(&archive))).await;
    let cache = cached_archive(root.path());
    std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
    let mut tampered = archive.clone();
    let last = tampered.len() - 1;
    tampered[last] ^= 0xff;
    std::fs::write(&cache, &tampered).unwrap();

    install(root.path(), &fixture, archive.len() as u64)
        .await
        .unwrap();
    assert_eq!(fixture.archive_requests.load(Ordering::SeqCst), 1);
    assert_eq!(std::fs::read(&cache).unwrap(), archive);

    // A cache entry that still matches the digest is reused without download.
    let root = tempfile::tempdir().unwrap();
    let fixture = serve_ollama_release(archive.clone(), Some(sha256_hex(&archive))).await;
    let cache = cached_archive(root.path());
    std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
    std::fs::write(&cache, &archive).unwrap();

    install(root.path(), &fixture, archive.len() as u64)
        .await
        .unwrap();
    assert_eq!(fixture.archive_requests.load(Ordering::SeqCst), 0);
}

/// The format upstream publishes this host's Ollama server in: zips on
/// Windows, `.tar.zst` on Linux, `.tgz` on macOS.
const HOST_OLLAMA_EXTENSION: &str = if cfg!(windows) {
    "zip"
} else if cfg!(target_os = "linux") {
    "tar.zst"
} else {
    "tgz"
};

/// Upstream's names for this host's standard archive and its ROCm add-on
/// (empty where upstream publishes none), from the shared naming rule.
fn host_ollama_archive_names() -> (String, String) {
    use pumas_library::ollama_distribution::{addon_archive_names, archive_names};
    let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
    let pick = |names: Vec<String>| {
        names
            .into_iter()
            .find(|name| name.ends_with(&format!(".{HOST_OLLAMA_EXTENSION}")))
    };
    (
        pick(archive_names(os, arch).unwrap()).unwrap(),
        pick(addon_archive_names(os, arch, "rocm")).unwrap_or_default(),
    )
}

/// Where upstream's standard archive keeps the server on this host:
/// `ollama.exe` at the root on Windows, `bin/ollama` in the Linux tarball,
/// `ollama` at the root of the macOS archive.
fn host_ollama_server_entry() -> &'static str {
    if cfg!(windows) {
        "ollama.exe"
    } else if cfg!(target_os = "linux") {
        "bin/ollama"
    } else {
        "ollama"
    }
}

/// An archive in this host's upstream format holding `files`.
fn host_ollama_archive(files: &[(&str, &[u8])]) -> Vec<u8> {
    match HOST_OLLAMA_EXTENSION {
        "zip" => {
            use zip::{write::SimpleFileOptions, ZipWriter};
            let mut writer = ZipWriter::new(std::io::Cursor::new(Vec::new()));
            for (path, contents) in files {
                writer
                    .start_file(*path, SimpleFileOptions::default())
                    .unwrap();
                writer.write_all(contents).unwrap();
            }
            writer.finish().unwrap().into_inner()
        }
        "tar.zst" => {
            let mut builder = tar::Builder::new(zstd::Encoder::new(Vec::new(), 0).unwrap());
            for (path, contents) in files {
                let mut header = tar::Header::new_gnu();
                header.set_size(contents.len() as u64);
                header.set_mode(0o755);
                header.set_entry_type(tar::EntryType::Regular);
                header.set_cksum();
                builder.append_data(&mut header, path, *contents).unwrap();
            }
            builder.into_inner().unwrap().finish().unwrap()
        }
        _ => {
            let entries: Vec<(&str, &[u8], u32)> = files
                .iter()
                .map(|(path, contents)| (*path, *contents, 0o755))
                .collect();
            tarball(&entries, &[])
        }
    }
}

/// A loopback GitHub API and artifact origin serving `assets` of release
/// `tag`, each with its publisher digest. The asset named `corrupt` is
/// served with bytes that do not match its digest.
async fn serve_ollama_assets_with(
    tag: &'static str,
    assets: Vec<(String, Vec<u8>)>,
    corrupt: Option<String>,
) -> OllamaFixture {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let archive_requests = Arc::new(AtomicUsize::new(0));
    let requests = archive_requests.clone();
    let listed: Vec<_> = assets
        .iter()
        .enumerate()
        .map(|(index, (name, bytes))| {
            serde_json::json!({
                "id": 5000 + index,
                "name": name,
                "size": bytes.len(),
                "browser_download_url": format!("{base_url}/assets/{name}"),
                "digest": format!("sha256:{}", sha256_hex(bytes)),
            })
        })
        .collect();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let mut request = [0; 4096];
            let read = stream.read(&mut request).await.unwrap_or(0);
            let line = String::from_utf8_lossy(&request[..read])
                .lines()
                .next()
                .unwrap_or_default()
                .to_owned();
            let path = line
                .split_whitespace()
                .nth(1)
                .unwrap_or_default()
                .to_owned();
            let body = if path == format!("/repos/ollama/ollama/releases/tags/{tag}") {
                Some(
                    serde_json::to_vec(&serde_json::json!({"tag_name": tag, "assets": listed}))
                        .unwrap(),
                )
            } else {
                path.strip_prefix("/assets/").and_then(|name| {
                    requests.fetch_add(1, Ordering::SeqCst);
                    assets
                        .iter()
                        .find(|(asset, _)| asset == name)
                        .map(|(asset, bytes)| {
                            let mut bytes = bytes.clone();
                            if corrupt.as_ref() == Some(asset) {
                                bytes[0] ^= 0xff;
                            }
                            bytes
                        })
                })
            };
            let Some(body) = body else {
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await;
                continue;
            };
            let _ = stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await;
            let _ = stream.write_all(&body).await;
        }
    });
    OllamaFixture {
        base_url,
        archive_requests,
        server,
    }
}

async fn serve_ollama_assets(tag: &'static str, assets: Vec<(String, Vec<u8>)>) -> OllamaFixture {
    serve_ollama_assets_with(tag, assets, None).await
}

/// The ROCm set (`<tag>+rocm`) installs this host's standard archive and
/// upstream's ROCm add-on (`lib/ollama/rocm`), each verified by its publisher
/// digest, into one version with the server at the launch path: zips on
/// Windows, `.tar.zst` on Linux. Where upstream publishes no ROCm add-on
/// (macOS) the set is refused with the reason, before any download.
#[tokio::test]
async fn ollama_rocm_set_installs_the_standard_archive_and_its_add_on_as_one_version() {
    const SET_TAG: &str = "v0.1.2+rocm";
    let (standard, rocm) = host_ollama_archive_names();
    let server = pumas_library::ollama_distribution::LAUNCH_BINARY_NAME;
    let standard_archive = host_ollama_archive(&[
        (host_ollama_server_entry(), b"ollama server".as_slice()),
        ("lib/ollama/libggml-base.so", b"base runner"),
        ("lib/ollama/cuda_v13/libggml-cuda.so", b"cuda runner"),
    ]);
    let rocm_archive = host_ollama_archive(&[("lib/ollama/rocm/libggml-hip.so", b"rocm runner")]);
    let mut assets = vec![(standard.clone(), standard_archive)];
    if !rocm.is_empty() {
        assets.push((rocm.clone(), rocm_archive));
    }
    let fixture = serve_ollama_assets(TAG, assets.clone()).await;
    let release = GitHubRelease {
        tag_name: SET_TAG.into(),
        name: format!("{TAG} (ROCm)"),
        assets: assets
            .iter()
            .map(|(name, bytes)| GitHubAsset {
                name: name.clone(),
                size: bytes.len() as u64,
                download_url: format!("{}/assets/{name}", fixture.base_url),
                content_type: None,
            })
            .collect(),
        asset_release_tag: Some(TAG.into()),
        ..ollama_release(&fixture, 0)
    };
    let root = tempfile::tempdir().unwrap();
    let (installer, _) = ollama_installer(root.path(), &fixture.base_url);
    let (tx, mut rx) = mpsc::channel(4096);
    let result = installer.install_version(SET_TAG, &release, tx).await;

    if rocm.is_empty() {
        let error = result.unwrap_err().to_string();
        assert!(error.contains("no ROCm add-on archive"), "{error}");
        assert_eq!(fixture.archive_requests.load(Ordering::SeqCst), 0);
        return;
    }
    result.unwrap();
    let version = root.path().join("ollama-versions").join(SET_TAG);
    assert_eq!(
        pumas_library::ollama_distribution::launch_binary(&version),
        version.join(server)
    );
    assert_eq!(
        std::fs::read(version.join(server)).unwrap(),
        b"ollama server"
    );
    for (path, contents) in [
        ("lib/ollama/libggml-base.so", b"base runner".as_slice()),
        ("lib/ollama/cuda_v13/libggml-cuda.so", b"cuda runner"),
        ("lib/ollama/rocm/libggml-hip.so", b"rocm runner"),
    ] {
        assert_eq!(
            std::fs::read(version.join(path)).unwrap(),
            contents,
            "{path}"
        );
    }
    assert_eq!(fixture.archive_requests.load(Ordering::SeqCst), 2);
    // Download progress counts the whole set: it never starts over at the
    // add-on, and it ends at the set's total.
    let set_total: u64 = assets.iter().map(|(_, bytes)| bytes.len() as u64).sum();
    let mut reported = Vec::new();
    while let Ok(update) = rx.try_recv() {
        if let ProgressUpdate::Download {
            downloaded_bytes,
            total_bytes,
            ..
        } = update
        {
            assert_eq!(total_bytes, Some(set_total));
            reported.push(downloaded_bytes);
        }
    }
    assert!(
        reported.windows(2).all(|pair| pair[0] <= pair[1]),
        "{reported:?}"
    );
    assert_eq!(reported.last(), Some(&set_total), "{reported:?}");
    for (name, bytes) in &assets {
        let cached = root.path().join("launcher-data/cache/downloads").join(name);
        assert_eq!(&std::fs::read(cached).unwrap(), bytes, "{name}");
    }
    assert!(MetadataManager::new(root.path())
        .get_installed_version(SET_TAG, Some(AppId::Ollama))
        .unwrap()
        .is_some());
}

/// A set whose add-on fails its publisher digest installs nothing and keeps
/// the standard archive it verified, whether that came from the cache or was
/// downloaded in this attempt.
#[tokio::test]
async fn ollama_failed_rocm_set_keeps_the_verified_standard_archive() {
    const SET_TAG: &str = "v0.1.2+rocm";
    let (standard, rocm) = host_ollama_archive_names();
    if rocm.is_empty() {
        return;
    }
    let standard_archive =
        host_ollama_archive(&[(host_ollama_server_entry(), b"ollama server".as_slice())]);
    let rocm_archive = host_ollama_archive(&[("lib/ollama/rocm/libggml-hip.so", b"rocm")]);
    for cached in [false, true] {
        let fixture = serve_ollama_assets_with(
            TAG,
            vec![
                (standard.clone(), standard_archive.clone()),
                (rocm.clone(), rocm_archive.clone()),
            ],
            Some(rocm.clone()),
        )
        .await;
        let root = tempfile::tempdir().unwrap();
        let cache = root.path().join("launcher-data/cache/downloads");
        if cached {
            std::fs::create_dir_all(&cache).unwrap();
            std::fs::write(cache.join(&standard), &standard_archive).unwrap();
        }
        let release = GitHubRelease {
            tag_name: SET_TAG.into(),
            name: format!("{TAG} (ROCm)"),
            assets: [(&standard, &standard_archive), (&rocm, &rocm_archive)]
                .into_iter()
                .map(|(name, bytes)| GitHubAsset {
                    name: name.clone(),
                    size: bytes.len() as u64,
                    download_url: format!("{}/assets/{name}", fixture.base_url),
                    content_type: None,
                })
                .collect(),
            asset_release_tag: Some(TAG.into()),
            ..ollama_release(&fixture, 0)
        };
        let (installer, _) = ollama_installer(root.path(), &fixture.base_url);
        let (tx, rx) = mpsc::channel(1);
        drop(rx);
        let error = installer
            .install_version(SET_TAG, &release, tx)
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("does not match the publisher digest"),
            "{error}"
        );

        let downloads = if cached { 1 } else { 2 };
        assert_eq!(fixture.archive_requests.load(Ordering::SeqCst), downloads);
        assert_eq!(
            std::fs::read(cache.join(&standard)).unwrap(),
            standard_archive,
            "cached: {cached}"
        );
        assert!(!cache.join(&rocm).exists());
        assert!(!root.path().join("ollama-versions").join(SET_TAG).exists());
    }
}

/// The standard archive alone installs under the release's own tag, with
/// `ollama.exe` (`ollama` elsewhere) at the launch path.
#[tokio::test]
async fn ollama_standard_archive_installs_the_server_at_the_launch_path() {
    let (standard, _) = host_ollama_archive_names();
    let server = pumas_library::ollama_distribution::LAUNCH_BINARY_NAME;
    let archive = host_ollama_archive(&[
        (host_ollama_server_entry(), b"ollama server".as_slice()),
        ("lib/ollama/libggml-base.so", b"base runner"),
    ]);
    let fixture = serve_ollama_assets(TAG, vec![(standard.clone(), archive.clone())]).await;
    let release = GitHubRelease {
        assets: vec![GitHubAsset {
            name: standard.clone(),
            size: archive.len() as u64,
            download_url: format!("{}/assets/{standard}", fixture.base_url),
            content_type: None,
        }],
        ..ollama_release(&fixture, archive.len() as u64)
    };
    let root = tempfile::tempdir().unwrap();
    let (installer, _) = ollama_installer(root.path(), &fixture.base_url);
    let (tx, rx) = mpsc::channel(1);
    drop(rx);
    installer.install_version(TAG, &release, tx).await.unwrap();
    let version = root.path().join("ollama-versions").join(TAG);
    assert_eq!(
        std::fs::read(version.join(server)).unwrap(),
        b"ollama server"
    );
    assert!(version.join("lib/ollama/libggml-base.so").is_file());
}

/// A tag naming a build Pumas does not install is refused before any
/// download, with the builds it does install.
#[tokio::test]
async fn ollama_install_refuses_an_unknown_build_tag() {
    let archive = genuine_archive();
    let fixture = serve_ollama_release(archive.clone(), Some(sha256_hex(&archive))).await;
    let root = tempfile::tempdir().unwrap();
    let (installer, _) = ollama_installer(root.path(), &fixture.base_url);
    let (tx, rx) = mpsc::channel(1);
    drop(rx);
    let error = installer
        .install_version(
            "v0.1.2+mlx",
            &ollama_release(&fixture, archive.len() as u64),
            tx,
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("+rocm"), "{error}");
    assert_eq!(fixture.archive_requests.load(Ordering::SeqCst), 0);
}

#[cfg(unix)]
#[test]
fn zip_extraction_strips_setuid_setgid_and_sticky_bits() {
    use std::os::unix::fs::PermissionsExt;
    use zip::{write::SimpleFileOptions, ZipWriter};

    let temp = tempfile::tempdir().unwrap();
    let archive_path = temp.path().join("modes.zip");
    let output = temp.path().join("out");
    let mut writer = ZipWriter::new(File::create(&archive_path).unwrap());
    writer
        .start_file(
            "bin/server",
            SimpleFileOptions::default().unix_permissions(0o7755),
        )
        .unwrap();
    writer.write_all(b"server").unwrap();
    writer.finish().unwrap();

    VersionInstaller::extract_zip(&archive_path, &output).unwrap();
    assert_eq!(
        std::fs::metadata(output.join("bin/server"))
            .unwrap()
            .permissions()
            .mode()
            & 0o7777,
        0o755
    );
}

#[test]
fn oversized_archives_are_refused_as_decompression_bombs() {
    use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};

    let zeros = vec![0u8; 8 * 1024 * 1024];
    let temp = tempfile::tempdir().unwrap();

    let tgz = temp.path().join("bomb.tgz");
    std::fs::write(&tgz, tarball(&[("bomb", &zeros, 0o644)], &[])).unwrap();
    let error = VersionInstaller::extract_tarball_from(
        File::open(&tgz).unwrap(),
        &temp.path().join("tgz-out"),
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("decompression bomb"), "{error}");
    assert!(!temp.path().join("tgz-out/bomb").exists());

    let zip_path = temp.path().join("bomb.zip");
    let mut writer = ZipWriter::new(File::create(&zip_path).unwrap());
    writer
        .start_file(
            "bomb",
            SimpleFileOptions::default().compression_method(CompressionMethod::Deflated),
        )
        .unwrap();
    writer.write_all(&zeros).unwrap();
    writer.finish().unwrap();
    let error = VersionInstaller::extract_zip(&zip_path, &temp.path().join("zip-out"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("decompression bomb"), "{error}");
}

#[test]
fn extraction_budget_scales_with_the_archive_and_explains_refusals() {
    let mut small = ExtractionBudget::for_archive_bytes(32);
    small.admit(10).unwrap();
    small.admit(10).unwrap();
    let error = small.admit(0).unwrap_err().to_string();
    assert!(error.contains("more than 2 entries"), "{error}");

    let mut large = ExtractionBudget::for_archive_bytes(1 << 20);
    large
        .admit(ExtractionBudget::MAX_EXPANSION_RATIO << 20)
        .unwrap();
    let error = large.admit(1).unwrap_err().to_string();
    assert!(error.contains("64x"), "{error}");
}

/// A trellis.cpp server archive is flat: the server and the libraries it loads
/// beside itself, some as relative links. Extraction keeps the links, makes the
/// server executable, and the receipt's entry is that regular file.
#[cfg(unix)]
#[test]
fn trellis_cpp_archive_extracts_its_server_and_library_links() {
    use std::os::unix::fs::PermissionsExt;
    let archive = tarball(
        &[
            ("./trellis-server", b"\x7fELF server", 0o644),
            ("./libcudart.so.13.1.80", b"cudart", 0o644),
        ],
        &[
            ("./libcudart.so.13", "libcudart.so.13.1.80"),
            ("./libcudart.so", "libcudart.so.13"),
        ],
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("trellis-cuda-linux-x64.tar.gz");
    std::fs::write(&path, archive).unwrap();
    let stage = dir.path().join("stage");
    std::fs::create_dir(&stage).unwrap();
    VersionInstaller::extract_native_archive_from(
        NativeRuntime::TrellisCpp,
        File::open(&path).unwrap(),
        &stage,
        "trellis-cuda-linux-x64.tar.gz",
    )
    .unwrap();
    let server = stage.join(NativeRuntime::TrellisCpp.entry_relative_path());
    assert_eq!(
        std::fs::metadata(&server).unwrap().permissions().mode() & 0o111,
        0o111
    );
    assert_eq!(
        pumas_library::trellis_cpp_distribution::installed_cuda_major(&stage),
        Some(13)
    );

    // An archive without the server is refused with the reason.
    let empty = dir.path().join("empty.tar.gz");
    std::fs::write(&empty, tarball(&[("./trellis-cli", b"cli", 0o755)], &[])).unwrap();
    let other = dir.path().join("other");
    std::fs::create_dir(&other).unwrap();
    let error = VersionInstaller::extract_native_archive_from(
        NativeRuntime::TrellisCpp,
        File::open(&empty).unwrap(),
        &other,
        "trellis-cuda-linux-x64.tar.gz",
    )
    .unwrap_err();
    assert!(error.to_string().contains("not a server archive"));
}

#[test]
fn trellis_cpp_asset_follows_the_build_the_tag_names() {
    use pumas_library::trellis_cpp_distribution as distribution;
    let names = [
        "trellis-cuda-linux-x64.tar.gz",
        "trellis-cuda12-linux-x64.tar.gz",
        "trellis-vulkan-linux-x64.tar.gz",
        "trellis-cuda-windows-x64.zip",
        "trellis-vulkan-windows-x64.zip",
    ];
    let assets: Vec<GitHubAsset> = names
        .iter()
        .map(|name| GitHubAsset {
            name: (*name).into(),
            size: 1,
            download_url: format!("https://example.invalid/{name}"),
            content_type: None,
        })
        .collect();
    if distribution::host_unavailable_reason().is_some() {
        assert!(VersionInstaller::select_trellis_cpp_asset("v0.8.1+cuda", &assets).is_err());
        return;
    }
    #[cfg(target_os = "linux")]
    assert_eq!(
        VersionInstaller::select_trellis_cpp_asset("v0.8.1+cuda12", &assets)
            .unwrap()
            .name,
        "trellis-cuda12-linux-x64.tar.gz"
    );
    #[cfg(windows)]
    {
        assert_eq!(
            VersionInstaller::select_trellis_cpp_asset("v0.8.1+vulkan", &assets)
                .unwrap()
                .name,
            "trellis-vulkan-windows-x64.zip"
        );
        // A build the release has no Windows archive for is refused by name.
        let missing = VersionInstaller::select_trellis_cpp_asset("v0.8.1+cuda12", &assets)
            .unwrap_err()
            .to_string();
        assert!(
            missing.contains("trellis-cuda12-windows-x64.zip"),
            "{missing}"
        );
    }
    assert!(
        VersionInstaller::select_trellis_cpp_asset("v0.8.1", &assets)
            .unwrap_err()
            .to_string()
            .contains("does not name a build")
    );
}

/// The Windows archives of upstream's v0.8.1 release, entry for entry as their
/// zip central directories list them (read 2026-12-02), with the CUDA major
/// version each bundles. They are flat: the server beside the ggml backends
/// and, for a CUDA build, the CUDA runtime and cuBLAS.
#[cfg(windows)]
const TRELLIS_WINDOWS_ARCHIVES: [(&str, &[&str], Option<u32>); 4] = [
    (
        "trellis-cuda-windows-x64.zip",
        &[
            "cublas64_13.dll",
            "cublasLt64_13.dll",
            "cudart64_13.dll",
            "ggml-base.dll",
            "ggml-cpu.dll",
            "ggml-cuda.dll",
            "ggml.dll",
            "trellis-cli.exe",
            "trellis-server.exe",
        ],
        Some(13),
    ),
    (
        "trellis-cuda12-windows-x64.zip",
        &[
            "cublas64_12.dll",
            "cublasLt64_12.dll",
            "cudart64_12.dll",
            "ggml-base.dll",
            "ggml-cpu.dll",
            "ggml-cuda.dll",
            "ggml.dll",
            "trellis-cli.exe",
            "trellis-server.exe",
        ],
        Some(12),
    ),
    (
        "trellis-vulkan-windows-x64.zip",
        &[
            "ggml-base.dll",
            "ggml-cpu.dll",
            "ggml-vulkan.dll",
            "ggml.dll",
            "trellis-cli.exe",
            "trellis-server.exe",
        ],
        None,
    ),
    (
        "trellis-rocm-windows-x64.zip",
        &[
            "ggml-base.dll",
            "ggml-cpu.dll",
            "ggml-hip.dll",
            "ggml.dll",
            "trellis-cli.exe",
            "trellis-server.exe",
        ],
        None,
    ),
];

/// Each upstream Windows archive installs with `trellis-server.exe` at the
/// version root beside every DLL it loads, and a CUDA build's bundled runtime
/// gives the CUDA major version serving checks the driver against.
#[cfg(windows)]
#[test]
fn trellis_cpp_windows_zips_install_the_server_beside_its_dlls() {
    use zip::{write::SimpleFileOptions, ZipWriter};
    let dir = tempfile::tempdir().unwrap();
    for (asset, entries, cuda_major) in TRELLIS_WINDOWS_ARCHIVES {
        let path = dir.path().join(asset);
        let mut writer = ZipWriter::new(File::create(&path).unwrap());
        for entry in entries {
            writer
                .start_file(*entry, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"MZ").unwrap();
        }
        writer.finish().unwrap();
        let stage = dir.path().join(format!("{asset}.stage"));
        std::fs::create_dir(&stage).unwrap();
        VersionInstaller::extract_native_archive_from(
            NativeRuntime::TrellisCpp,
            File::open(&path).unwrap(),
            &stage,
            asset,
        )
        .unwrap();
        assert_eq!(
            NativeRuntime::TrellisCpp.entry_relative_path(),
            "trellis-server.exe"
        );
        for entry in entries {
            assert!(stage.join(entry).is_file(), "{asset}: {entry}");
        }
        assert_eq!(
            pumas_library::trellis_cpp_distribution::installed_cuda_major(&stage),
            cuda_major,
            "{asset}"
        );
    }
}

/// Live: the current trellis.cpp releases as GitHub lists them now (no tag is
/// pinned). Every asset of the newest published release other than the
/// `trellis-studio-*` desktop app (and any listed sidecar) must be offered for
/// a supported OS on x64, each under the build its name says; a renamed or
/// unrecognized archive fails with its name, and an archive for another
/// architecture fails as a sign that `asset_platform`'s x64-only refusal is
/// out of date. The expected set comes from the raw release, not from Pumas's
/// own filter, and only assets that exist are checked, so a release published
/// in stages passes. That same release's smallest archive for this host (or,
/// while it has none yet, the newest release that has one) downloads with the
/// publisher's SHA-256 and installs with the server and its build's ggml
/// backend library at the version root. Run with `--ignored`; set
/// `PUMAS_GITHUB_TOKEN` on shared runners.
#[tokio::test]
#[ignore = "live: reads the GitHub release listing and downloads an archive"]
async fn trellis_cpp_current_release_installs_from_the_real_listing() {
    use pumas_library::trellis_cpp_distribution as distribution;
    let cache = tempfile::tempdir().unwrap();
    let github = GitHubClient::new(cache.path().to_path_buf()).unwrap();
    let repo = AppId::TrellisCpp.github_repo();
    let releases = github.get_releases(repo, true).await.unwrap();
    // The newest release as GitHub publishes it, before Pumas filters the
    // listing: a release whose archives Pumas no longer recognizes would
    // otherwise drop out and leave an older release to check.
    let newest = releases
        .iter()
        .max_by(|a, b| a.published_at.cmp(&b.published_at))
        .expect("trellis.cpp publishes a release");
    // Non-archive files upstream ships beside its server archives (checksum
    // lists, signatures). No release carries one yet; name a file here only
    // once one does, so nothing else is skipped silently.
    const SIDECARS: &[&str] = &[];
    // The operating systems `asset_platform` serves, all on x64 only.
    const PLATFORMS: [&str; 2] = ["windows", "linux"];
    let server_assets: Vec<&str> = newest
        .assets
        .iter()
        .map(|asset| asset.name.as_str())
        .filter(|name| !name.starts_with("trellis-studio-") && !SIDECARS.contains(name))
        .collect();
    let other_arch: Vec<&str> = server_assets
        .iter()
        .copied()
        .filter(|name| {
            PLATFORMS.iter().any(|os| {
                name.contains(&format!("-{os}-")) && !name.contains(&format!("-{os}-x64."))
            })
        })
        .collect();
    assert!(
        other_arch.is_empty(),
        "{} publishes {other_arch:?}, not x64 archives: if these are builds for \
         another architecture, the \"trellis.cpp publishes x64 builds only\" \
         refusal in asset_platform needs updating",
        newest.tag_name
    );
    let mut offered_anywhere: Vec<&str> = Vec::new();
    for os in PLATFORMS {
        let listed = distribution::installable_releases(releases.clone(), os, "x86_64", None);
        let mut offered: Vec<&str> = listed
            .iter()
            .filter(|entry| {
                entry.tag_name.rsplit_once('+').map(|(tag, _)| tag)
                    == Some(newest.tag_name.as_str())
            })
            .map(|entry| {
                let build = distribution::TrellisBuild::from_tag(&entry.tag_name).unwrap();
                let name = entry.assets[0].name.as_str();
                assert!(
                    name.starts_with(&format!("trellis-{}-{os}-", build.id())),
                    "{os}: {} offers {name}",
                    entry.tag_name
                );
                name
            })
            .collect();
        offered.sort_unstable();
        let mut published: Vec<&str> = server_assets
            .iter()
            .copied()
            .filter(|name| name.contains(&format!("-{os}-x64.")))
            .collect();
        published.sort_unstable();
        assert_eq!(
            offered, published,
            "{os}: {} publishes x64 archives Pumas does not offer",
            newest.tag_name
        );
        println!("{} for {os}: {offered:?}", newest.tag_name);
        offered_anywhere.extend(published);
    }
    // Catches archives renamed out of the `-<os>-x64.` shape too, which the
    // per-OS comparison above cannot see.
    let unoffered: Vec<&str> = server_assets
        .iter()
        .copied()
        .filter(|name| !offered_anywhere.contains(name))
        .collect();
    assert!(
        unoffered.is_empty(),
        "{} publishes {unoffered:?}, which Pumas offers for no supported OS/arch: \
         update asset_name/asset_platform, or list a non-archive sidecar in SIDECARS",
        newest.tag_name
    );

    // Install from the release the listing half checked. A release published
    // in stages may not carry this host's archive yet; then the newest release
    // that does (the host listing's first entry) installs instead.
    let newest_tag = newest.tag_name.clone();
    let host = distribution::installable_releases(
        releases,
        std::env::consts::OS,
        std::env::consts::ARCH,
        None,
    );
    let install_tag = if host
        .iter()
        .any(|entry| entry.tag_name.starts_with(&format!("{newest_tag}+")))
    {
        newest_tag
    } else {
        host[0].tag_name.split('+').next().unwrap().to_string()
    };
    let entry = host
        .iter()
        .filter(|entry| entry.tag_name.starts_with(&format!("{install_tag}+")))
        .min_by_key(|entry| entry.assets[0].size)
        .unwrap();
    let build = distribution::TrellisBuild::from_tag(&entry.tag_name).unwrap();
    let asset = VersionInstaller::select_trellis_cpp_asset(&entry.tag_name, &entry.assets)
        .unwrap()
        .clone();
    let release_tag = entry.tag_name.split('+').next().unwrap();
    let selection = github
        .resolve_release_asset(repo, release_tag, &asset.name)
        .await
        .unwrap();
    let digest = selection.manifest().files()[0]
        .expected_sha256()
        .expect("publisher SHA-256")
        .value()
        .to_string();
    let bytes = reqwest::get(selection.download_url())
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(bytes.len() as u64, asset.size);
    assert_eq!(sha256_hex(&bytes), digest);

    let archive = cache.path().join(&asset.name);
    std::fs::write(&archive, &bytes).unwrap();
    let stage = cache.path().join("stage");
    std::fs::create_dir(&stage).unwrap();
    VersionInstaller::extract_native_archive_from(
        NativeRuntime::TrellisCpp,
        File::open(&archive).unwrap(),
        &stage,
        &asset.name,
    )
    .unwrap();
    let server = stage.join(NativeRuntime::TrellisCpp.entry_relative_path());
    assert!(std::fs::metadata(&server).unwrap().len() > 0);
    let ggml: Vec<_> = std::fs::read_dir(&stage)
        .unwrap()
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.contains("ggml"))
        .collect();
    // The GPU backend the build is named for, not just any ggml library.
    let backend = match build {
        distribution::TrellisBuild::Cuda | distribution::TrellisBuild::Cuda12 => "ggml-cuda",
        distribution::TrellisBuild::Vulkan => "ggml-vulkan",
        distribution::TrellisBuild::Rocm => "ggml-hip",
    };
    assert!(
        ggml.iter().any(|name| name
            .strip_prefix("lib")
            .unwrap_or(name)
            .starts_with(&format!("{backend}."))),
        "{}: no {backend} library beside the server: {ggml:?}",
        asset.name
    );
    // Only a CUDA build bundles a CUDA runtime.
    assert_eq!(
        distribution::installed_cuda_major(&stage).is_some(),
        matches!(
            build,
            distribution::TrellisBuild::Cuda | distribution::TrellisBuild::Cuda12
        ),
        "{ggml:?}"
    );
    println!(
        "installed {} ({} bytes, sha256 {digest}): {} ggml libraries beside {}",
        asset.name,
        bytes.len(),
        ggml.len(),
        server.display()
    );
}
