//! Release listings over a throttled connection: a loopback server that
//! trickles a listing slowly but steadily, or stops sending it.

use super::*;
use std::io::Write;
use std::sync::Mutex as StdMutex;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const STALL: Duration = Duration::from_millis(400);

/// What the server does with one connection.
#[derive(Clone)]
enum Reply {
    /// Send the listing gzip-compressed, `chunk` bytes every `gap`.
    Trickle {
        tags: Vec<&'static str>,
        chunk: usize,
        gap: Duration,
    },
    /// Send the headers and part of the body, then nothing more.
    Stall,
    /// Send nothing at all.
    Silent,
}

struct SlowServer {
    address: std::net::SocketAddr,
    /// The request head of each connection, lowercased.
    requests: Arc<StdMutex<Vec<String>>>,
}

impl SlowServer {
    /// Serve `replies` to successive connections; the last one repeats.
    async fn start(replies: Vec<Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(StdMutex::new(Vec::new()));
        let seen = requests.clone();
        tokio::spawn(async move {
            let mut index = 0;
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let reply = replies[index.min(replies.len() - 1)].clone();
                index += 1;
                let seen = seen.clone();
                tokio::spawn(serve(stream, reply, seen));
            }
        });
        Self { address, requests }
    }

    fn connections(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    fn client(&self, root: &TempDir) -> Arc<GitHubClient> {
        let mut client = GitHubClient::with_http(
            HttpClient::loopback_fixture_with_stall(STALL).unwrap(),
            root.path().to_path_buf(),
            Duration::from_secs(3600),
            format!("http://{}/api", self.address),
        );
        client.stall_timeout = STALL;
        client.page_retry = RetryConfig::new()
            .with_max_attempts(2)
            .with_base_delay(Duration::from_millis(10));
        Arc::new(client)
    }
}

fn listing_json(tags: &[&str]) -> Vec<u8> {
    let releases: Vec<serde_json::Value> = tags
        .iter()
        .map(|tag| {
            serde_json::json!({
                "tag_name": tag,
                "name": tag,
                "published_at": "2026-01-02T00:00:00Z",
                "html_url": format!("https://github.com/ollama/ollama/releases/tag/{tag}"),
                "body": format!("Release notes for {tag}: {}", "fixes and features. ".repeat(20)),
                "assets": [],
            })
        })
        .collect();
    serde_json::to_vec(&releases).unwrap()
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

async fn serve(mut stream: TcpStream, reply: Reply, seen: Arc<StdMutex<Vec<String>>>) {
    let mut request = Vec::new();
    let mut chunk = [0_u8; 1024];
    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
        let read = stream.read(&mut chunk).await.unwrap();
        if read == 0 {
            return;
        }
        request.extend_from_slice(&chunk[..read]);
    }
    seen.lock()
        .unwrap()
        .push(String::from_utf8_lossy(&request).to_ascii_lowercase());
    match reply {
        Reply::Trickle { tags, chunk, gap } => {
            let body = gzip(&listing_json(&tags));
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-encoding: gzip\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).await.unwrap();
            for piece in body.chunks(chunk) {
                tokio::time::sleep(gap).await;
                if stream.write_all(piece).await.is_err() {
                    return;
                }
                stream.flush().await.unwrap();
            }
        }
        Reply::Stall => {
            let body = listing_json(&["v9.9.9"]);
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).await.unwrap();
            stream.write_all(&body[..body.len() / 2]).await.unwrap();
            // Hold the connection open without sending the rest.
            tokio::time::sleep(Duration::from_secs(3600)).await;
        }
        Reply::Silent => {
            tokio::time::sleep(Duration::from_secs(3600)).await;
            drop(stream);
        }
    }
}

fn cached_release(tag: &str) -> GitHubRelease {
    GitHubRelease {
        tag_name: tag.into(),
        name: tag.into(),
        published_at: "2026-01-01T00:00:00Z".into(),
        body: None,
        tarball_url: None,
        zipball_url: None,
        prerelease: false,
        assets: vec![],
        html_url: format!("https://github.com/ollama/ollama/releases/tag/{tag}"),
        total_size: None,
        archive_size: None,
        dependencies_size: None,
        unavailable_reason: None,
        install_availability: None,
    }
}

#[tokio::test]
async fn a_listing_that_arrives_slowly_but_steadily_finishes() {
    let server = SlowServer::start(vec![Reply::Trickle {
        tags: vec!["v0.3.0", "v0.2.0", "v0.1.0"],
        chunk: 4,
        gap: Duration::from_millis(40),
    }])
    .await;
    let root = TempDir::new().unwrap();
    let client = server.client(&root);
    let started = std::time::Instant::now();

    let releases = client
        .get_releases(AppId::Ollama.github_repo(), true)
        .await
        .unwrap();

    // The transfer took many times the stall timeout: only a gap in the bytes
    // ends a request, not its length.
    assert!(started.elapsed() > STALL * 3, "{:?}", started.elapsed());
    let tags: Vec<_> = releases
        .iter()
        .map(|release| release.tag_name.as_str())
        .collect();
    assert_eq!(tags, ["v0.3.0", "v0.2.0", "v0.1.0"]);
    assert_eq!(server.connections(), 1);
    let request = server.requests.lock().unwrap()[0].clone();
    assert!(request.contains("accept-encoding: gzip"), "{request}");
    assert!(request.contains("per_page=100&page=1"), "{request}");
    assert!(!request.contains("authorization:"), "{request}");
}

#[tokio::test]
async fn a_listing_that_stops_arriving_fails_with_the_reason_after_its_retries() {
    let server = SlowServer::start(vec![Reply::Stall]).await;
    let root = TempDir::new().unwrap();
    let client = server.client(&root);
    let repo = AppId::Ollama.github_repo();

    let error = client.get_releases(repo, true).await.unwrap_err();

    assert!(matches!(error, PumasError::Network { .. }), "{error:?}");
    let reason = error.to_string();
    assert!(
        reason.contains("GitHub stopped sending the ollama/ollama release list (page 1)"),
        "{reason}"
    );
    // A stalled body is retried like a failed connection.
    assert_eq!(server.connections(), 2);
    assert_eq!(
        client.get_cache_status(repo).await.refresh_error,
        Some(reason)
    );
}

#[tokio::test]
async fn a_failed_refresh_lists_the_cached_releases_with_the_reason() {
    let server = SlowServer::start(vec![
        Reply::Stall,
        Reply::Stall,
        Reply::Trickle {
            tags: vec!["v0.2.0"],
            chunk: 4096,
            gap: Duration::ZERO,
        },
    ])
    .await;
    let root = TempDir::new().unwrap();
    let client = server.client(&root);
    let repo = AppId::Ollama.github_repo();
    client
        .cache
        .set_disk(repo, &[cached_release("v0.1.0")])
        .unwrap();
    let cached_at = client.cache.get_disk(repo).unwrap().last_fetched;

    let listing = client
        .release_listing_for_app(AppId::Ollama, true)
        .await
        .expect("a cached listing outlives a failed refresh");

    assert_eq!(listing.releases[0].tag_name, "v0.1.0");
    let failure = listing
        .refresh_failure
        .expect("the reason the refresh failed");
    assert!(
        failure.reason.contains("stopped sending"),
        "{}",
        failure.reason
    );
    assert_eq!(failure.cached_at, Some(cached_at));
    let status = client.get_cache_status(repo).await;
    assert_eq!(status.refresh_error, Some(failure.reason));

    // The next refresh that succeeds replaces the listing and the reason.
    let listing = client
        .release_listing_for_app(AppId::Ollama, true)
        .await
        .unwrap();
    assert_eq!(listing.releases[0].tag_name, "v0.2.0");
    assert!(listing.refresh_failure.is_none());
    assert!(client.get_cache_status(repo).await.refresh_error.is_none());
}

#[tokio::test]
async fn a_server_that_never_answers_fails_with_the_reason() {
    let server = SlowServer::start(vec![Reply::Silent]).await;
    let root = TempDir::new().unwrap();
    let client = server.client(&root);

    let error = client
        .get_releases(AppId::Ollama.github_repo(), true)
        .await
        .unwrap_err();

    assert!(
        error
            .to_string()
            .contains("127.0.0.1 stopped answering GET"),
        "{error}"
    );
    assert_eq!(server.connections(), 2);
}

#[tokio::test]
async fn without_a_cache_a_failed_listing_is_an_error_with_the_reason() {
    let server = SlowServer::start(vec![Reply::Stall]).await;
    let root = TempDir::new().unwrap();
    let client = server.client(&root);

    let error = client
        .release_listing_for_app(AppId::Ollama, false)
        .await
        .unwrap_err();

    assert!(error.to_string().contains("stopped sending"), "{error}");
}

#[tokio::test]
async fn a_failed_background_refresh_keeps_the_stale_listing_with_the_reason() {
    let server = SlowServer::start(vec![Reply::Stall]).await;
    let root = TempDir::new().unwrap();
    let client = server.client(&root);
    let repo = AppId::Ollama.github_repo();
    // A listing fetched two hours ago, past its one-hour lifetime.
    let stale = GitHubReleasesCache {
        last_fetched: (Utc::now() - chrono::Duration::hours(2)).to_rfc3339(),
        ttl: 3600,
        releases: vec![cached_release("v0.1.0")],
    };
    std::fs::write(
        client.cache.disk_cache_path(repo),
        serde_json::to_vec(&stale).unwrap(),
    )
    .unwrap();

    let listing = client
        .release_listing_for_app(AppId::Ollama, false)
        .await
        .unwrap();
    assert_eq!(listing.releases[0].tag_name, "v0.1.0");
    assert!(
        listing.refresh_failure.is_none(),
        "the refresh is still running"
    );

    let reason = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let status = client.get_cache_status(repo).await;
            if client.cache.get_memory(repo).is_some() {
                if let Some(reason) = status.refresh_error {
                    return reason;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the background refresh fails with a reason");
    assert!(reason.contains("stopped sending"), "{reason}");
    let connections = server.connections();

    // Later listings are the cached one with the reason, without each
    // starting another refresh.
    for _ in 0..3 {
        let listing = client
            .release_listing_for_app(AppId::Ollama, false)
            .await
            .unwrap();
        assert_eq!(listing.releases[0].tag_name, "v0.1.0");
        let failure = listing.refresh_failure.expect("the reason");
        assert_eq!(failure.reason, reason);
        assert_eq!(failure.cached_at, Some(stale.last_fetched.clone()));
    }
    tokio::time::sleep(STALL).await;
    assert_eq!(server.connections(), connections);
}
