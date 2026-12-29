//! The `release_binary` installer against upstream Community Tokens' exact
//! release asset names (`scripts/build.sh`, `scripts/release-assets.sh` of
//! economyofwisdom/communitytokens.org) and a loopback GitHub API.

use super::*;
use pumas_library::models::GitHubAsset;
use pumas_library::plugins::manifest::{PluginManifest, VariantArch, VariantOs};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const REPO: &str = "economyofwisdom/communitytokens.org";
const COMMIT: &str = "6da5cb9b770f6fd0ebea81ffc986226ce43c0f17";

/// Every asset upstream's release uploads: `scripts/build.sh` builds them and
/// `scripts/release-assets.sh` uploads what `SHA256SUMS` lists, then
/// `SHA256SUMS`; `BUILDINFO` is uploaded beside them.
fn upstream_assets() -> Vec<String> {
    let mut names = Vec::new();
    for os in ["darwin", "linux"] {
        for arch in ["arm64", "amd64"] {
            names.push(format!("ct-agent-{os}-{arch}"));
            names.push(format!("ct-exec-{os}-{arch}"));
        }
    }
    for arch in ["amd64", "arm64"] {
        names.push(format!("ct-agent-windows-{arch}.exe"));
    }
    names.push("ct-gateway-linux-arm64".into());
    names.push("install.sh".into());
    names.push("SHA256SUMS".into());
    names.push("BUILDINFO".into());
    names
}

/// Upstream's name for the agent on `os` and `arch`, by Go's naming.
fn upstream_agent(os: VariantOs, arch: VariantArch) -> String {
    let goos = match os.as_str() {
        "macos" => "darwin",
        other => other,
    };
    let goarch = match arch.as_str() {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => panic!("no Go name for {other}"),
    };
    let exe = if os == VariantOs::Windows { ".exe" } else { "" };
    format!("ct-agent-{goos}-{goarch}{exe}")
}

fn community_tokens() -> pumas_library::plugins::connector::ConnectorManifest {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../launcher-data/plugins/community-tokens.json");
    let text = std::fs::read_to_string(&path).unwrap();
    match PluginManifest::decode("community-tokens.json", &text).unwrap() {
        PluginManifest::Connector(manifest) => *manifest,
        _ => panic!("community-tokens is a connector"),
    }
}

fn release(tag: &str, prerelease: bool, assets: &[String]) -> GitHubRelease {
    GitHubRelease {
        tag_name: tag.into(),
        name: tag.into(),
        published_at: "2026-12-22T00:00:00Z".into(),
        body: None,
        tarball_url: None,
        zipball_url: None,
        prerelease,
        assets: assets
            .iter()
            .map(|name| GitHubAsset {
                name: name.clone(),
                size: 1,
                download_url: format!("https://github.com/{REPO}/releases/download/{tag}/{name}"),
                content_type: None,
            })
            .collect(),
        html_url: format!("https://github.com/{REPO}/releases/tag/{tag}"),
        total_size: None,
        archive_size: None,
        dependencies_size: None,
        unavailable_reason: None,
        install_availability: None,
        target_commitish: None,
        asset_release_tag: None,
    }
}

fn spec(asset: &str) -> ReleaseBinarySpec {
    ReleaseBinarySpec {
        repo: REPO.into(),
        asset: asset.into(),
        entry: "ct-agent".into(),
        checks: vec![ReleaseCheck::ChecksumFile {
            name: "SHA256SUMS".into(),
        }],
        version_args: Vec::new(),
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex_lower(&Sha256::digest(bytes))
}

#[test]
fn every_release_variant_installs_upstreams_agent_for_its_platform() {
    let manifest = community_tokens();
    let source = manifest
        .release
        .sources
        .iter()
        .find(|source| source.kind == ReleaseSourceKind::GithubRelease)
        .expect("a release source");
    assert_eq!(source.repo.as_deref(), Some(REPO));
    let published = release("v0.1.0", false, &upstream_assets());
    let mut platforms = Vec::new();
    for variant in manifest
        .variants
        .iter()
        .filter(|variant| variant.source.as_deref() == Some(source.id.as_str()))
    {
        let arch = variant
            .arch
            .expect("a release variant names its architecture");
        let spec = ReleaseBinarySpec::from_variant(&manifest.release, source, variant, "ct-agent")
            .unwrap();
        assert_eq!(
            spec.asset,
            upstream_agent(variant.os, arch),
            "{}",
            variant.id
        );
        assert_eq!(
            unavailable_reason(&published, &spec),
            None,
            "{}",
            variant.id
        );
        platforms.push((variant.os, arch));
    }
    // Pumas runs plugins on macOS on Apple Silicon only, so upstream's
    // darwin-amd64 agent has no variant.
    for platform in [
        (VariantOs::Linux, VariantArch::X86_64),
        (VariantOs::Linux, VariantArch::Aarch64),
        (VariantOs::Macos, VariantArch::Aarch64),
        (VariantOs::Windows, VariantArch::X86_64),
        (VariantOs::Windows, VariantArch::Aarch64),
    ] {
        assert!(
            platforms.contains(&platform),
            "{platform:?} has a release variant"
        );
    }
}

#[test]
fn a_release_missing_the_asset_or_its_checksum_file_names_what_it_lacks() {
    let mut assets = upstream_assets();
    assets.retain(|name| name != "SHA256SUMS" && name != "ct-agent-linux-amd64");
    let reason = unavailable_reason(
        &release("v0.2.0", false, &assets),
        &spec("ct-agent-linux-amd64"),
    );
    assert_eq!(
        reason.as_deref(),
        Some("release v0.2.0 publishes no ct-agent-linux-amd64 or SHA256SUMS")
    );
}

#[test]
fn the_default_release_is_the_newest_full_one_else_the_newest_prerelease() {
    let all = upstream_assets();
    let spec = spec("ct-agent-linux-amd64");
    let releases = vec![
        release("v0.3.0-rc.1", true, &all),
        release("v0.2.1", false, &["SHA256SUMS".into()]),
        release("v0.2.0", false, &all),
        release("v0.1.0", false, &all),
    ];
    assert_eq!(
        default_release(&releases, &spec).unwrap().tag_name,
        "v0.2.0"
    );
    let prereleases = vec![
        release("v0.3.0-rc.2", true, &all),
        release("v0.3.0-rc.1", true, &all),
    ];
    assert_eq!(
        default_release(&prereleases, &spec).unwrap().tag_name,
        "v0.3.0-rc.2"
    );
    assert!(default_release(&[], &spec).is_none());
}

#[test]
fn checksum_files_are_read_as_upstreams_release_script_checks_them() {
    let a = "a".repeat(64);
    let b = "b".repeat(64);
    let sums = format!("{a}  ct-agent-linux-amd64\n{b} *ct-agent-windows-amd64.exe\n");
    let parsed = parse_checksums("SHA256SUMS", sums.as_bytes()).unwrap();
    assert_eq!(parsed["ct-agent-linux-amd64"], a);
    assert_eq!(parsed["ct-agent-windows-amd64.exe"], b);
    for bad in [
        format!("{}  ct-agent", "A".repeat(64)),
        format!("{a} ct-agent"),
        format!("{a}  dir/ct-agent"),
        format!("{a}  .hidden"),
        "not a sum".to_owned(),
        String::new(),
    ] {
        assert!(
            parse_checksums("SHA256SUMS", bad.as_bytes()).is_err(),
            "{bad:?}"
        );
    }
    let twice = format!("{a}  ct-agent\n{b}  ct-agent\n");
    assert_eq!(
        parse_checksums("SHA256SUMS", twice.as_bytes()).unwrap_err(),
        "SHA256SUMS lists ct-agent twice"
    );
}

#[test]
fn the_checksum_file_must_list_the_asset_with_its_digest() {
    let check = ReleaseCheck::ChecksumFile {
        name: "SHA256SUMS".into(),
    };
    let digest = sha256_hex(b"agent");
    let sums = format!("{digest}  ct-agent-linux-amd64\n");
    assert_eq!(
        check.check("ct-agent-linux-amd64", &digest, sums.as_bytes()),
        Ok(())
    );
    let other = sha256_hex(b"other");
    assert!(check
        .check("ct-agent-linux-amd64", &other, sums.as_bytes())
        .unwrap_err()
        .contains("it was not installed"));
    assert_eq!(
        check
            .check("ct-agent-linux-arm64", &digest, sums.as_bytes())
            .unwrap_err(),
        "SHA256SUMS does not list ct-agent-linux-arm64, so it cannot be checked"
    );
}

/// A loopback GitHub API publishing release `tag` with `files` (name,
/// content), each with the SHA-256 GitHub reports for it.
struct Fixture {
    base: String,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn serve(tag: &'static str, files: Vec<(String, Vec<u8>)>) -> Fixture {
    serve_with(tag, files, None, true).await
}

/// [`serve`], downloading `tampered` (a name and content) in place of the
/// file GitHub reports a digest for. Unless `listed`, the release listing
/// leaves the release out, as for one older than the listing reaches.
async fn serve_with(
    tag: &'static str,
    files: Vec<(String, Vec<u8>)>,
    tampered: Option<(String, Vec<u8>)>,
    listed: bool,
) -> Fixture {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let files = Arc::new(files);
    let origin = base.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let mut request = [0; 8192];
            let read = stream.read(&mut request).await.unwrap_or(0);
            let line = String::from_utf8_lossy(&request[..read])
                .lines()
                .next()
                .unwrap_or_default()
                .to_owned();
            let path = line.split(' ').nth(1).unwrap_or_default().to_owned();
            let assets: Vec<_> = files
                .iter()
                .enumerate()
                .map(|(index, (name, content))| {
                    serde_json::json!({
                        "id": index + 1,
                        "name": name,
                        "size": content.len(),
                        "browser_download_url": format!("{origin}/download/{name}"),
                        "digest": format!("sha256:{}", sha256_hex(content)),
                    })
                })
                .collect();
            let release = serde_json::json!({
                "tag_name": tag,
                "name": tag,
                "published_at": "2026-12-22T00:00:00Z",
                "prerelease": false,
                "html_url": format!("https://github.com/{REPO}/releases/tag/{tag}"),
                "assets": assets,
            });
            let prefix = format!("/repos/{REPO}");
            let body = if path == format!("{prefix}/releases/tags/{tag}") {
                Some(serde_json::to_vec(&release).unwrap())
            } else if path.starts_with(&format!("{prefix}/releases/tags/")) {
                None
            } else if path.starts_with(&format!("{prefix}/releases")) {
                let listing = if listed { vec![release] } else { Vec::new() };
                Some(serde_json::to_vec(&listing).unwrap())
            } else if path == format!("{prefix}/git/ref/tags/{tag}") {
                Some(
                    serde_json::to_vec(&serde_json::json!({
                        "ref": format!("refs/tags/{tag}"),
                        "object": {"sha": COMMIT, "type": "commit"},
                    }))
                    .unwrap(),
                )
            } else {
                path.strip_prefix("/download/").and_then(|name| {
                    tampered
                        .iter()
                        .chain(files.iter())
                        .find(|(file, _)| file == name)
                        .map(|(_, content)| content.clone())
                })
            };
            let head = match &body {
                Some(body) => format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                ),
                None => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
            };
            let _ = stream.write_all(head.as_bytes()).await;
            if let Some(body) = body {
                let _ = stream.write_all(&body).await;
            }
        }
    });
    Fixture { base, server }
}

fn client(root: &Path, base: &str) -> GitHubClient {
    GitHubClient::with_loopback_api(root.join("cache"), Duration::from_secs(3600), base.into())
        .unwrap()
}

#[tokio::test]
async fn a_release_installs_its_checked_asset_with_the_shared_receipt() {
    let agent = b"#!/bin/sh\necho ct-agent\n".to_vec();
    let sums = format!("{}  ct-agent-linux-amd64\n", sha256_hex(&agent));
    let fixture = serve(
        "v0.1.0",
        vec![
            ("ct-agent-linux-amd64".into(), agent.clone()),
            ("SHA256SUMS".into(), sums.into_bytes()),
        ],
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    let github = client(root.path(), &fixture.base);
    let installs = root.path().join("installs");
    let mut stages = Vec::new();
    let receipt = install(
        &github,
        &spec("ct-agent-linux-amd64"),
        None,
        &installs,
        &root.path().join("scratch"),
        &AtomicBool::new(false),
        |stage| stages.push(stage),
    )
    .await
    .unwrap();
    assert_eq!(stages, STAGES);
    assert_eq!(receipt.source, "release");
    assert_eq!(receipt.git_ref, "v0.1.0");
    assert_eq!(receipt.commit, COMMIT);
    assert_eq!(receipt.asset.as_deref(), Some("ct-agent-linux-amd64"));
    assert_eq!(receipt.sha256, sha256_hex(&agent));
    assert_eq!(std::fs::read(&receipt.executable).unwrap(), agent);
    // A build of the same commit would have that commit's directory.
    assert!(installs.join(&receipt.sha256).is_dir());
    assert!(!installs.join(COMMIT).exists());
    assert_eq!(source_build::installed(&installs).unwrap(), Some(receipt));
    assert!(!root.path().join("scratch").exists());
}

#[tokio::test]
async fn an_asset_the_checksum_file_disagrees_with_is_not_installed() {
    let agent = b"agent".to_vec();
    let sums = format!("{}  ct-agent-linux-amd64\n", sha256_hex(b"another build"));
    let fixture = serve(
        "v0.1.0",
        vec![
            ("ct-agent-linux-amd64".into(), agent),
            ("SHA256SUMS".into(), sums.into_bytes()),
        ],
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    let github = client(root.path(), &fixture.base);
    let installs = root.path().join("installs");
    let error = install(
        &github,
        &spec("ct-agent-linux-amd64"),
        Some("v0.1.0"),
        &installs,
        &root.path().join("scratch"),
        &AtomicBool::new(false),
        |_| {},
    )
    .await
    .unwrap_err();
    assert_eq!(error.stage, BuildStage::Fetch);
    assert!(
        error.reason.contains("SHA256SUMS lists"),
        "{}",
        error.reason
    );
    assert_eq!(source_build::installed(&installs).unwrap(), None);
}

#[tokio::test]
async fn a_version_upstream_never_published_is_refused_with_its_name() {
    let fixture = serve("v0.1.0", vec![("SHA256SUMS".into(), b"x".to_vec())]).await;
    let root = tempfile::tempdir().unwrap();
    let github = client(root.path(), &fixture.base);
    let error = install(
        &github,
        &spec("ct-agent-linux-amd64"),
        Some("v9.9.9"),
        &root.path().join("installs"),
        &root.path().join("scratch"),
        &AtomicBool::new(false),
        |_| {},
    )
    .await
    .unwrap_err();
    assert_eq!(error.stage, BuildStage::ResolveRef);
    assert_eq!(error.reason, format!("{REPO} has no release v9.9.9"));
}

#[tokio::test]
async fn a_release_older_than_the_listing_installs_by_its_tag() {
    let agent = b"agent".to_vec();
    let sums = format!("{}  ct-agent-linux-amd64\n", sha256_hex(&agent));
    let fixture = serve_with(
        "v0.0.1",
        vec![
            ("ct-agent-linux-amd64".into(), agent.clone()),
            ("SHA256SUMS".into(), sums.into_bytes()),
        ],
        None,
        false,
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    let github = client(root.path(), &fixture.base);
    let receipt = install(
        &github,
        &spec("ct-agent-linux-amd64"),
        Some("v0.0.1"),
        &root.path().join("installs"),
        &root.path().join("scratch"),
        &AtomicBool::new(false),
        |_| {},
    )
    .await
    .unwrap();
    assert_eq!(receipt.git_ref, "v0.0.1");
    assert_eq!(std::fs::read(&receipt.executable).unwrap(), agent);
}

#[tokio::test]
async fn an_asset_that_is_not_the_one_github_published_is_not_installed() {
    let agent = b"agent".to_vec();
    let sums = format!("{}  ct-agent-linux-amd64\n", sha256_hex(&agent));
    let fixture = serve_with(
        "v0.1.0",
        vec![
            ("ct-agent-linux-amd64".into(), agent),
            ("SHA256SUMS".into(), sums.into_bytes()),
        ],
        // The same length, so only the digest can tell them apart.
        Some(("ct-agent-linux-amd64".into(), b"agenT".to_vec())),
        true,
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    let github = client(root.path(), &fixture.base);
    let installs = root.path().join("installs");
    let error = install(
        &github,
        &spec("ct-agent-linux-amd64"),
        Some("v0.1.0"),
        &installs,
        &root.path().join("scratch"),
        &AtomicBool::new(false),
        |_| {},
    )
    .await
    .unwrap_err();
    assert_eq!(error.stage, BuildStage::Fetch);
    assert!(
        error
            .reason
            .contains("does not match the SHA-256 GitHub publishes for it"),
        "{}",
        error.reason
    );
    assert_eq!(source_build::installed(&installs).unwrap(), None);
}

#[test]
fn a_staged_copy_that_is_not_the_checked_one_replaces_nothing() {
    let root = tempfile::tempdir().unwrap();
    let installs = root.path().join("installs");
    let built = root.path().join("built");
    std::fs::write(&built, b"agent").unwrap();
    let error = publish(
        &NewInstall {
            install_root: installs.clone(),
            id: COMMIT.into(),
            entry: "ct-agent".into(),
            from: built,
            expected: Some(sha256_hex(b"another")),
            version_args: Vec::new(),
            notices: Vec::new(),
        },
        &AtomicBool::new(false),
        |_| unreachable!("no receipt is made for a refused copy"),
    )
    .unwrap_err();
    assert!(error.contains("it was not installed"), "{error}");
    assert_eq!(source_build::installed(&installs).unwrap(), None);
    assert!(!installs.join(COMMIT).exists());
}
