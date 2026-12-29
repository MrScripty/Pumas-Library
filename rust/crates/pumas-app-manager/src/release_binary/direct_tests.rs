//! A loopback site that serves files as communitytokens.org/dl does: a
//! checksum file with the version in a header, the executables, and the
//! license files. No real program is downloaded.

use super::*;
use crate::executable_installs::{installed, previous, tests::stand_in};
use pumas_library::plugins::manifest::PluginManifest;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const ASSET: &str = "ct-agent-linux-amd64";

/// One answer: a status line, extra headers and a body.
#[derive(Clone)]
struct Answer(&'static str, String, Vec<u8>);

fn ok(body: impl Into<Vec<u8>>) -> Answer {
    Answer("200 OK", String::new(), body.into())
}

/// Answers for each path, in order; the last one repeats.
type Site = Arc<Mutex<BTreeMap<String, Vec<Answer>>>>;

struct Fixture {
    root: tempfile::TempDir,
    base: String,
    site: Site,
    asked: Arc<Mutex<Vec<String>>>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn digest(bytes: &[u8]) -> String {
    hex_lower(&Sha256::digest(bytes))
}

/// `SHA256SUMS` listing `agent` and the license, naming `version`.
fn sums(agent: &[u8], version: &str) -> Answer {
    Answer(
        "200 OK",
        format!("X-CT-Agent-Version: {version}\r\n"),
        format!(
            "{}  {ASSET}\n{}  LICENSE\n",
            digest(agent),
            digest(b"the license")
        )
        .into_bytes(),
    )
}

impl Fixture {
    async fn new() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/dl/", listener.local_addr().unwrap());
        let site = Site::default();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (files, log) = (site.clone(), asked.clone());
        let server = tokio::spawn(async move {
            while let Ok((mut stream, _)) = pumas_library::test_http::accept(&listener).await {
                let mut request = [0; 8192];
                let read = stream.read(&mut request).await.unwrap_or(0);
                let text = String::from_utf8_lossy(&request[..read]).into_owned();
                let path = text.split(' ').nth(1).unwrap_or_default().to_owned();
                log.lock().unwrap().push(path.clone());
                let answer = {
                    let mut files = files.lock().unwrap();
                    match files.get_mut(&path) {
                        Some(answers) if answers.len() > 1 => answers.remove(0),
                        Some(answers) => answers[0].clone(),
                        None => Answer("404 Not Found", String::new(), Vec::new()),
                    }
                };
                let Answer(status, headers, body) = answer;
                let length = if headers.contains("Content-Length") {
                    String::new()
                } else {
                    format!("Content-Length: {}\r\n", body.len())
                };
                let head =
                    format!("HTTP/1.1 {status}\r\n{headers}{length}Connection: close\r\n\r\n");
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(&body).await;
            }
        });
        let fixture = Self {
            root: tempfile::tempdir().unwrap(),
            base,
            site,
            asked,
            server,
        };
        fixture.serve("LICENSE", vec![ok("the license")]);
        fixture
    }

    fn serve(&self, name: &str, answers: Vec<Answer>) {
        self.site
            .lock()
            .unwrap()
            .insert(format!("/dl/{name}"), answers);
    }

    /// A program that answers `version`, and the arguments that ask it.
    fn agent(&self, version: &str) -> (Vec<u8>, Vec<String>) {
        let path = self.root.path().join("agent.exe");
        let args = stand_in(&path, version);
        (std::fs::read(path).unwrap(), args)
    }

    fn spec(&self, version_args: &[String]) -> DirectDownloadSpec {
        DirectDownloadSpec {
            base: Url::parse(&self.base).unwrap(),
            asset: ASSET.into(),
            entry: "ct-agent.exe".into(),
            checksums: "SHA256SUMS".into(),
            version_header: Some("X-CT-Agent-Version".into()),
            notices: vec!["LICENSE".into(), "THIRD_PARTY_NOTICES".into()],
            version_args: version_args.to_vec(),
        }
    }

    fn installs(&self) -> PathBuf {
        self.root.path().join("installs")
    }

    async fn install(&self, args: &[String]) -> Result<SourceBuildReceipt, SourceBuildError> {
        install(
            &self.spec(args),
            &self.installs(),
            &self.root.path().join("scratch"),
            &AtomicBool::new(false),
            |_| {},
        )
        .await
    }

    fn times_asked(&self, name: &str) -> usize {
        let path = format!("/dl/{name}");
        self.asked
            .lock()
            .unwrap()
            .iter()
            .filter(|asked| **asked == path)
            .count()
    }
}

#[tokio::test]
async fn the_offered_program_is_checked_installed_and_kept_when_nothing_changed() {
    let site = Fixture::new().await;
    let (agent, args) = site.agent("ct-agent 0.1.30 (b786887)");
    site.serve(
        "SHA256SUMS",
        vec![sums(&agent, "ct-agent 0.1.30 (b786887)")],
    );
    site.serve(ASSET, vec![ok(agent.clone())]);

    let offered = offer(&site.spec(&args)).await.unwrap();
    assert_eq!(
        offered.version.as_deref(),
        Some("ct-agent 0.1.30 (b786887)")
    );
    assert_eq!(offered.sha256, digest(&agent));
    assert_eq!(site.times_asked(ASSET), 0, "asking downloads nothing");

    let mut stages = Vec::new();
    let receipt = install(
        &site.spec(&args),
        &site.installs(),
        &site.root.path().join("scratch"),
        &AtomicBool::new(false),
        |stage| stages.push(stage),
    )
    .await
    .unwrap();
    assert_eq!(stages, super::super::STAGES);
    assert_eq!(receipt.source, "download");
    assert_eq!(
        receipt.version.as_deref(),
        Some("ct-agent 0.1.30 (b786887)")
    );
    assert_eq!(receipt.url, Some(format!("{}{ASSET}", site.base)));
    assert_eq!(receipt.sha256, digest(&agent));
    assert_eq!(std::fs::read(&receipt.executable).unwrap(), agent);
    assert!(receipt.executable.with_file_name("LICENSE").is_file());
    // The site did not list this one; the install does not wait for it.
    assert!(!receipt
        .executable
        .with_file_name("THIRD_PARTY_NOTICES")
        .exists());
    assert_eq!(installed(&site.installs()).unwrap(), Some(receipt.clone()));
    assert!(!site.root.path().join("scratch").exists());

    assert_eq!(site.install(&args).await.unwrap(), receipt);
    assert_eq!(site.times_asked(ASSET), 1, "the same file is not fetched");
}

#[tokio::test]
async fn a_new_version_replaces_the_old_one_which_can_be_gone_back_to() {
    let site = Fixture::new().await;
    let (old, args) = site.agent("ct-agent 1");
    site.serve("SHA256SUMS", vec![sums(&old, "ct-agent 1")]);
    site.serve(ASSET, vec![ok(old)]);
    let first = site.install(&args).await.unwrap();
    let (new, args) = site.agent("ct-agent 2");
    site.serve("SHA256SUMS", vec![sums(&new, "ct-agent 2")]);
    site.serve(ASSET, vec![ok(new)]);
    let second = site.install(&args).await.unwrap();
    assert_eq!(second.version.as_deref(), Some("ct-agent 2"));
    assert_eq!(previous(&site.installs()), Some(first));
}

#[tokio::test]
async fn a_damaged_download_is_refused_and_the_old_program_stays() {
    let site = Fixture::new().await;
    let (agent, args) = site.agent("ct-agent 1");
    site.serve("SHA256SUMS", vec![sums(&agent, "ct-agent 1")]);
    site.serve(ASSET, vec![ok(agent)]);
    let first = site.install(&args).await.unwrap();
    site.serve("SHA256SUMS", vec![sums(b"the new one", "ct-agent 2")]);
    site.serve(ASSET, vec![ok("damaged")]);
    let error = site.install(&args).await.unwrap_err();
    assert_eq!(error.stage, BuildStage::Fetch);
    for part in [digest(b"damaged"), digest(b"the new one"), "damaged".into()] {
        assert!(error.reason.contains(&part), "{}", error.reason);
    }
    assert_eq!(installed(&site.installs()).unwrap(), Some(first));
    // Asked once for the first install; the unchanged file is not retried.
    assert_eq!(site.times_asked(ASSET), 2);
}

#[tokio::test]
async fn a_site_that_moves_on_during_the_download_is_followed_once() {
    let site = Fixture::new().await;
    let (new, args) = site.agent("ct-agent 2");
    // The checksum file is the old one, the program already the new one.
    site.serve(
        "SHA256SUMS",
        vec![sums(b"old", "ct-agent 1"), sums(&new, "ct-agent 2")],
    );
    site.serve(ASSET, vec![ok(new.clone())]);
    let receipt = site.install(&args).await.unwrap();
    assert_eq!(receipt.sha256, digest(&new));
    assert_eq!(site.times_asked(ASSET), 1);

    // The program is the old one, the checksum file already the new one.
    let (newer, args) = site.agent("ct-agent 3");
    site.serve(
        "SHA256SUMS",
        vec![sums(b"middle", "ct-agent 2b"), sums(&newer, "ct-agent 3")],
    );
    site.serve(ASSET, vec![ok("old"), ok(newer.clone())]);
    let receipt = site.install(&args).await.unwrap();
    assert_eq!(receipt.sha256, digest(&newer));
    assert_eq!(site.times_asked(ASSET), 3);
}

#[tokio::test]
async fn a_site_that_keeps_changing_is_said_so() {
    let site = Fixture::new().await;
    site.serve(
        "SHA256SUMS",
        vec![sums(b"1", "1"), sums(b"2", "2"), sums(b"3", "3")],
    );
    site.serve(ASSET, vec![ok("x"), ok("y")]);
    let error = site.install(&[]).await.unwrap_err();
    assert!(
        error
            .reason
            .contains("changed ct-agent-linux-amd64 while it was being downloaded, twice"),
        "{}",
        error.reason
    );
    assert_eq!(site.times_asked(ASSET), 2);
    assert_eq!(installed(&site.installs()).unwrap(), None);
}

#[tokio::test]
async fn a_redirect_leaves_neither_the_host_nor_the_scheme() {
    let site = Fixture::new().await;
    let port = Url::parse(&site.base).unwrap().port().unwrap();
    for to in [
        "https://example.invalid/dl/SHA256SUMS".to_owned(),
        format!("http://localhost:{port}/dl/SHA256SUMS"),
        "http://127.0.0.1:1/dl/SHA256SUMS".to_owned(),
    ] {
        site.serve(
            "SHA256SUMS",
            vec![Answer(
                "302 Found",
                format!("Location: {to}\r\n"),
                Vec::new(),
            )],
        );
        let error = offer(&site.spec(&[])).await.unwrap_err();
        assert!(error.contains("is not followed"), "{to}: {error}");
    }
    // Within the site it is followed.
    site.serve(
        "SHA256SUMS",
        vec![Answer(
            "302 Found",
            "Location: /dl/v2\r\n".into(),
            Vec::new(),
        )],
    );
    site.serve("v2", vec![sums(b"agent", "2")]);
    assert_eq!(
        offer(&site.spec(&[])).await.unwrap().version.as_deref(),
        Some("2")
    );
}

#[tokio::test]
async fn sizes_are_bounded_before_and_while_reading() {
    let site = Fixture::new().await;
    site.serve(
        "SHA256SUMS",
        vec![ok(vec![b'a'; MAX_CHECKSUMS_BYTES as usize + 1])],
    );
    let error = offer(&site.spec(&[])).await.unwrap_err();
    assert!(error.contains("is larger than 65536 bytes"), "{error}");
    // An answer that states no length is counted as it arrives.
    site.serve(
        "SHA256SUMS",
        vec![Answer(
            "200 OK",
            "X-No-Content-Length: 1\r\n".into(),
            vec![b'a'; MAX_CHECKSUMS_BYTES as usize + 1],
        )],
    );
    let error = offer(&site.spec(&[])).await.unwrap_err();
    assert!(error.contains("is larger than 65536 bytes"), "{error}");
}

#[tokio::test]
async fn a_site_without_the_file_or_its_checksum_is_refused_with_the_reason() {
    let site = Fixture::new().await;
    let error = site.install(&[]).await.unwrap_err();
    assert_eq!(error.stage, BuildStage::ResolveRef);
    assert!(error.reason.contains("404"), "{}", error.reason);
    site.serve(
        "SHA256SUMS",
        vec![ok(format!("{}  another-file\n", digest(b"x")))],
    );
    let error = site.install(&[]).await.unwrap_err();
    assert!(
        error.reason.contains("does not list ct-agent-linux-amd64"),
        "{}",
        error.reason
    );
}

#[tokio::test]
async fn a_quit_stops_the_download() {
    let site = Fixture::new().await;
    site.serve("SHA256SUMS", vec![sums(b"agent", "1")]);
    site.serve(ASSET, vec![ok("agent")]);
    let error = install(
        &site.spec(&[]),
        &site.installs(),
        &site.root.path().join("scratch"),
        &AtomicBool::new(true),
        |_| {},
    )
    .await
    .unwrap_err();
    assert_eq!(error.reason, "the install was cancelled");
    assert_eq!(installed(&site.installs()).unwrap(), None);
}

#[test]
fn every_download_variant_names_upstreams_file_on_its_site() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../launcher-data/plugins/community-tokens.json");
    let text = std::fs::read_to_string(&path).unwrap();
    let PluginManifest::Connector(manifest) =
        PluginManifest::decode("community-tokens.json", &text).unwrap()
    else {
        panic!("community-tokens is a connector");
    };
    let release = &manifest.release;
    let source = release
        .sources
        .iter()
        .find(|source| source.kind == ReleaseSourceKind::DirectDownload)
        .expect("a download source");
    let files: Vec<String> = manifest
        .variants
        .iter()
        .filter(|variant| variant.source.as_ref() == Some(&source.id))
        .map(|variant| {
            let spec =
                DirectDownloadSpec::from_variant(release, source, variant, "ct-agent").unwrap();
            assert_eq!(spec.version_args, ["version"]);
            spec.address(&spec.asset).unwrap().into()
        })
        .collect();
    assert_eq!(
        files,
        [
            "https://communitytokens.org/dl/ct-agent-linux-amd64",
            "https://communitytokens.org/dl/ct-agent-darwin-arm64",
            "https://communitytokens.org/dl/ct-agent-windows-amd64.exe",
        ]
    );
}

#[test]
fn a_file_name_cannot_leave_the_sites_directory() {
    let spec = DirectDownloadSpec {
        base: Url::parse("https://site.example/dl/").unwrap(),
        asset: ASSET.into(),
        entry: "agent".into(),
        checksums: "SHA256SUMS".into(),
        version_header: None,
        notices: Vec::new(),
        version_args: Vec::new(),
    };
    for name in [
        "../agent",
        "/agent",
        "//other.example/x",
        "https://x.example/",
        "a?b",
        "a#b",
        "",
    ] {
        assert!(spec.address(name).is_err(), "{name}");
    }
}
