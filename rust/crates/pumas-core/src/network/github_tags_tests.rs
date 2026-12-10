//! llama.cpp listings against a loopback GitHub that answers by path, shaped
//! like ggml-org/llama.cpp in December 2026: the release page holds daily
//! pre-release builds and one stable release, and the older stable releases
//! are only reachable through their tags.

use super::*;
use std::collections::HashMap;
use std::sync::Mutex as StdMutex;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const REPO: &str = "ggml-org/llama.cpp";
/// The commits of builds b12977, b12774 and b12359, which v1.1.1, v1.1.0
/// and v1.0.0 are tags of.
const C_B12977: &str = "1579b02545274244eb159d204218d8dfab37baf0";
const C_B12774: &str = "171527522610996f5f0acf12334e185156ca8f44";
const C_B12359: &str = "b1b770d90d94cad9e9ea5b993bdbc383a522fb28";
/// What GitHub reports as v1.1.0's and v1.0.0's `target_commitish`: not the
/// commits their tags point at.
const V110_TARGET: &str = "074f1f3f730c1d17f34645d62c1859c74bedbdd8";
const V100_TARGET: &str = "2d8a32502909ca065c41c4cf5f2fb1c427c047fc";

type Routes = Arc<StdMutex<HashMap<String, (u16, String)>>>;

/// A loopback GitHub API and download host. Unknown paths answer 404.
struct FakeGitHub {
    base: String,
    routes: Routes,
    requests: Arc<StdMutex<Vec<String>>>,
}

impl FakeGitHub {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let routes: Routes = Arc::default();
        let requests: Arc<StdMutex<Vec<String>>> = Arc::default();
        let (served_routes, seen) = (routes.clone(), requests.clone());
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let (routes, seen) = (served_routes.clone(), seen.clone());
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut chunk = [0_u8; 1024];
                    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                        let read = stream.read(&mut chunk).await.unwrap();
                        if read == 0 {
                            return;
                        }
                        request.extend_from_slice(&chunk[..read]);
                    }
                    let head = String::from_utf8_lossy(&request);
                    let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
                    seen.lock().unwrap().push(path.clone());
                    let (status, body) = routes
                        .lock()
                        .unwrap()
                        .get(&path)
                        .cloned()
                        .unwrap_or((404, r#"{"message":"Not Found"}"#.into()));
                    let reason = match status {
                        200 => "OK",
                        403 => "Forbidden",
                        500 => "Internal Server Error",
                        _ => "Not Found",
                    };
                    let extra = if status == 403 {
                        "x-ratelimit-remaining: 0\r\nretry-after: 60\r\n"
                    } else {
                        ""
                    };
                    let response = format!(
                        "HTTP/1.1 {status} {reason}\r\n{extra}content-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        Self {
            base,
            routes,
            requests,
        }
    }

    fn route(&self, path: &str, status: u16, body: impl Into<String>) {
        self.routes
            .lock()
            .unwrap()
            .insert(path.to_string(), (status, body.into()));
    }

    fn take_requests(&self) -> Vec<String> {
        std::mem::take(&mut *self.requests.lock().unwrap())
    }

    fn client(&self, root: &TempDir) -> GitHubClient {
        let mut client = GitHubClient::with_http(
            HttpClient::loopback_fixture().unwrap(),
            root.path().to_path_buf(),
            Duration::from_secs(3600),
            format!("{}/api", self.base),
        );
        client.api_retry = RetryConfig::new()
            .with_max_attempts(1)
            .with_base_delay(Duration::from_millis(1));
        client
    }

    fn release(&self, tag: &str, commit: &str, prerelease: bool, published: &str) -> Value {
        let assets = if tag.starts_with('v') {
            vec![serde_json::json!({
                "name": "nightly-tag.txt",
                "size": 7,
                "browser_download_url": format!("{}/download/{tag}/nightly-tag.txt", self.base),
            })]
        } else {
            ["ubuntu-x64.tar.gz", "ubuntu-cuda-12.8-x64.tar.gz"]
                .iter()
                .map(|platform| {
                    let name = format!("llama-{tag}-bin-{platform}");
                    serde_json::json!({
                        "name": name,
                        "size": 1000,
                        "browser_download_url": format!("{}/download/{tag}/{name}", self.base),
                    })
                })
                .collect()
        };
        serde_json::json!({
            "tag_name": tag,
            "name": tag,
            "published_at": published,
            "prerelease": prerelease,
            "target_commitish": commit,
            "html_url": format!("https://github.com/{REPO}/releases/tag/{tag}"),
            "assets": assets,
        })
    }

    /// llama.cpp as of December 2026, reduced: the release page holds two
    /// builds and v1.1.1; v1.1.0 and v1.0.0 are only reachable by tag.
    fn serve_llama_cpp(&self) {
        let page = Value::Array(vec![
            self.release("b13146", &"a".repeat(40), true, "2026-12-10T16:20:36Z"),
            self.release("v1.1.1", C_B12977, false, "2026-12-03T10:00:00Z"),
            self.release("b12977", C_B12977, true, "2026-12-03T10:00:30Z"),
        ]);
        self.route(
            &format!("/api/repos/{REPO}/releases?per_page=100&page=1"),
            200,
            page.to_string(),
        );
        let tag_ref = |name: &str, kind: &str, sha: &str| {
            serde_json::json!({
                "ref": format!("refs/tags/{name}"),
                "object": { "sha": sha, "type": kind },
            })
        };
        let tag_object = |name: &str| format!("{:0>40}", name.replace(['v', '.', '-'], ""));
        self.route(
            &format!("/api/repos/{REPO}/git/matching-refs/tags/v"),
            200,
            Value::Array(vec![
                tag_ref("v0.1.0", "tag", &tag_object("v0.1.0")),
                tag_ref("v1.0.0", "tag", &tag_object("v1.0.0")),
                // A lightweight tag of build b12359's commit, with no release.
                tag_ref("v1.0.0-b12359-b1b770d", "commit", C_B12359),
                tag_ref("v1.1.0", "tag", &tag_object("v1.1.0")),
                tag_ref("v1.1.1", "tag", &tag_object("v1.1.1")),
            ])
            .to_string(),
        );
        for (tag, commit) in [
            ("v1.0.0", C_B12359),
            ("v1.1.0", C_B12774),
            ("v1.1.1", C_B12977),
        ] {
            self.route(
                &format!("/api/repos/{REPO}/git/tags/{}", tag_object(tag)),
                200,
                serde_json::json!({ "object": { "sha": commit, "type": "commit" } }).to_string(),
            );
        }
        for (tag, target, published) in [
            ("v1.1.0", V110_TARGET, "2026-11-26T09:16:47Z"),
            ("v1.0.0", V100_TARGET, "2026-11-13T10:20:19Z"),
        ] {
            self.route(
                &format!("/api/repos/{REPO}/releases/tags/{tag}"),
                200,
                self.release(tag, target, false, published).to_string(),
            );
        }
        for (tag, build, commit) in [
            ("v1.1.0", "b12774", C_B12774),
            ("v1.0.0", "b12359", C_B12359),
        ] {
            self.route(
                &format!("/download/{tag}/nightly-tag.txt"),
                200,
                format!("{build}\n"),
            );
            self.route(
                &format!("/api/repos/{REPO}/releases/tags/{build}"),
                200,
                self.release(build, commit, true, "2026-11-01T00:00:00Z")
                    .to_string(),
            );
        }
    }
}

use serde_json::Value;

fn tags(releases: &[GitHubRelease]) -> Vec<&str> {
    releases.iter().map(|r| r.tag_name.as_str()).collect()
}

fn find<'a>(releases: &'a [GitHubRelease], tag: &str) -> &'a GitHubRelease {
    releases
        .iter()
        .find(|release| release.tag_name == tag)
        .unwrap_or_else(|| panic!("{tag} is listed in {:?}", tags(releases)))
}

#[tokio::test]
async fn stable_releases_beyond_the_release_page_are_listed_with_their_builds() {
    let github = FakeGitHub::start().await;
    github.serve_llama_cpp();
    let root = TempDir::new().unwrap();
    let client = github.client(&root);

    let releases = client.get_releases(REPO, true).await.unwrap();

    // The page, then the stable releases found by tag, newest first, then the
    // build releases they install. The tags without a release are not listed.
    assert_eq!(
        tags(&releases),
        ["b13146", "v1.1.1", "b12977", "v1.1.0", "v1.0.0", "b12774", "b12359"]
    );
    // Paired by the commit each tag points at, not by `target_commitish`.
    assert_eq!(
        find(&releases, "v1.1.1").asset_release_tag.as_deref(),
        Some("b12977")
    );
    assert_eq!(
        find(&releases, "v1.1.0").asset_release_tag.as_deref(),
        Some("b12774")
    );
    assert_eq!(
        find(&releases, "v1.0.0").asset_release_tag.as_deref(),
        Some("b12359")
    );
    assert!(releases
        .iter()
        .all(|release| release.unavailable_reason.is_none()));

    let listed = GitHubClient::expand_llama_cpp_releases_for_platform(releases, "linux", "x64");
    let stable: Vec<&str> = listed
        .iter()
        .filter(|release| !release.is_prerelease())
        .map(|release| release.tag_name.as_str())
        .collect();
    assert_eq!(
        stable,
        [
            "v1.1.1+cpu",
            "v1.1.1+cuda-12",
            "v1.1.0+cpu",
            "v1.1.0+cuda-12",
            "v1.0.0+cpu",
            "v1.0.0+cuda-12"
        ]
    );
    let v110 = find(&listed, "v1.1.0+cuda-12");
    assert_eq!(v110.asset_release(), "b12774");
    assert_eq!(
        v110.assets[0].name,
        "llama-b12774-bin-ubuntu-cuda-12.8-x64.tar.gz"
    );
}

/// Make every release lookup in the tag memo as old as the Unix epoch, as
/// if `NetworkConfig::GITHUB_TAG_RELEASE_RECHECK` had passed.
fn age_tag_memo(client: &GitHubClient) {
    let path = client.tag_memo_path(REPO);
    let mut memo: TagMemo = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    for entry in memo.tags.values_mut() {
        entry.release_checked_at = entry.release_checked_at.map(|_| 0);
    }
    std::fs::write(&path, serde_json::to_vec(&memo).unwrap()).unwrap();
}

fn rate_limit(github: &FakeGitHub, path: &str) {
    github.route(path, 403, r#"{"message":"API rate limit exceeded"}"#);
}

fn none_contain(requests: &[String], parts: &[&str]) -> bool {
    requests
        .iter()
        .all(|request| parts.iter().all(|part| !request.contains(part)))
}

#[tokio::test]
async fn a_refresh_reuses_what_earlier_listings_found_for_each_tag() {
    let github = FakeGitHub::start().await;
    github.serve_llama_cpp();
    let root = TempDir::new().unwrap();
    let client = github.client(&root);
    let first = client.get_releases(REPO, true).await.unwrap();
    github.take_requests();

    let second = client.get_releases(REPO, true).await.unwrap();

    assert_eq!(tags(&first), tags(&second));
    let mut requests = github.take_requests();
    requests.sort();
    // The page and the tag list only: nothing for a tag whose release and
    // build were found, or that was found to have no release.
    assert_eq!(
        requests,
        [
            format!("/api/repos/{REPO}/git/matching-refs/tags/v"),
            format!("/api/repos/{REPO}/releases?per_page=100&page=1"),
        ]
    );

    // Once the recheck interval passes, each tag's release is looked up
    // again, and nothing else is.
    age_tag_memo(&client);
    let rechecked = client.get_releases(REPO, true).await.unwrap();
    assert_eq!(tags(&first), tags(&rechecked));
    let mut requests = github.take_requests();
    requests.sort();
    assert_eq!(
        requests,
        [
            format!("/api/repos/{REPO}/git/matching-refs/tags/v"),
            format!("/api/repos/{REPO}/releases/tags/v0.1.0"),
            format!("/api/repos/{REPO}/releases/tags/v1.0.0"),
            format!("/api/repos/{REPO}/releases/tags/v1.0.0-b12359-b1b770d"),
            format!("/api/repos/{REPO}/releases/tags/v1.1.0"),
            format!("/api/repos/{REPO}/releases?per_page=100&page=1"),
        ]
    );

    // A tag that moves is looked up again.
    github.route(
        &format!("/api/repos/{REPO}/git/matching-refs/tags/v"),
        200,
        serde_json::json!([{
            "ref": "refs/tags/v1.1.0",
            "object": { "sha": C_B12774, "type": "commit" },
        }])
        .to_string(),
    );
    let moved = client.get_releases(REPO, true).await.unwrap();
    assert_eq!(
        tags(&moved),
        ["b13146", "v1.1.1", "b12977", "v1.1.0", "b12774"]
    );
    let requests = github.take_requests();
    assert!(
        requests.contains(&format!("/api/repos/{REPO}/releases/tags/v1.1.0")),
        "{requests:?}"
    );
    // v1.1.1 is on the page, but no longer among the tags: its tag is looked
    // up on its own.
    assert!(
        requests.contains(&format!("/api/repos/{REPO}/git/ref/tags/v1.1.1")),
        "{requests:?}"
    );
}

#[tokio::test]
async fn a_pointer_to_a_build_of_another_commit_is_listed_with_the_reason() {
    let github = FakeGitHub::start().await;
    github.serve_llama_cpp();
    github.route("/download/v1.1.0/nightly-tag.txt", 200, "b12359\n");
    let root = TempDir::new().unwrap();
    let client = github.client(&root);

    let releases = client.get_releases(REPO, true).await.unwrap();

    let v110 = find(&releases, "v1.1.0");
    assert_eq!(v110.asset_release_tag, None);
    let reason = v110.unavailable_reason.clone().unwrap();
    assert!(
        reason.contains("names build release b12359")
            && reason.contains("b1b770d90d94")
            && reason.contains("171527522610"),
        "{reason}"
    );
    let listed = GitHubClient::expand_llama_cpp_releases_for_platform(releases, "linux", "x64");
    assert_eq!(
        find(&listed, "v1.1.0").unavailable_reason.as_deref(),
        Some(reason.as_str())
    );
}

#[tokio::test]
async fn a_build_whose_target_is_a_branch_is_checked_by_its_own_tag() {
    let github = FakeGitHub::start().await;
    github.serve_llama_cpp();
    github.route(
        &format!("/api/repos/{REPO}/releases/tags/b12774"),
        200,
        github
            .release("b12774", "master", true, "2026-11-01T00:00:00Z")
            .to_string(),
    );
    github.route(
        &format!("/api/repos/{REPO}/git/ref/tags/b12774"),
        200,
        serde_json::json!({
            "ref": "refs/tags/b12774",
            "object": { "sha": C_B12774, "type": "commit" },
        })
        .to_string(),
    );
    let root = TempDir::new().unwrap();
    let client = github.client(&root);

    let releases = client.get_releases(REPO, true).await.unwrap();

    let v110 = find(&releases, "v1.1.0");
    assert_eq!(v110.asset_release_tag.as_deref(), Some("b12774"));
    assert_eq!(v110.unavailable_reason, None);
}

#[tokio::test]
async fn a_rate_limit_refusal_stops_the_requests_and_fails_the_listing() {
    let github = FakeGitHub::start().await;
    github.serve_llama_cpp();
    rate_limit(&github, &format!("/api/repos/{REPO}/releases/tags/v1.1.0"));
    // Another failure, of a tag without a release, does not hide the refusal.
    github.route(
        &format!("/api/repos/{REPO}/releases/tags/v0.1.0"),
        500,
        r#"{"message":"Server Error"}"#,
    );
    let root = TempDir::new().unwrap();
    let client = github.client(&root);

    let error = client.get_releases(REPO, true).await.unwrap_err();

    assert!(
        matches!(
            error,
            PumasError::RateLimited {
                retry_after_secs: Some(60),
                ..
            }
        ),
        "{error}"
    );
    // No build is looked up after the refusal.
    let requests = github.take_requests();
    assert!(
        none_contain(&requests, &["/git/tags/", "/download/"]),
        "{requests:?}"
    );

    // What was found before the refusal is not asked for again.
    github.serve_llama_cpp();
    github.route(
        &format!("/api/repos/{REPO}/releases/tags/v0.1.0"),
        404,
        "{}",
    );
    let releases = client.get_releases(REPO, true).await.unwrap();
    assert!(tags(&releases).contains(&"v1.1.0"));
    let requests = github.take_requests();
    assert!(
        !requests.contains(&format!("/api/repos/{REPO}/releases/tags/v1.0.0")),
        "{requests:?}"
    );
    assert!(
        requests.contains(&format!("/api/repos/{REPO}/releases/tags/v1.1.0")),
        "{requests:?}"
    );
}

#[tokio::test]
async fn a_refused_refresh_keeps_what_earlier_listings_found() {
    let github = FakeGitHub::start().await;
    github.serve_llama_cpp();
    let root = TempDir::new().unwrap();
    let client = github.client(&root);
    client.get_releases(REPO, true).await.unwrap();
    age_tag_memo(&client);
    rate_limit(&github, &format!("/api/repos/{REPO}/releases/tags/v0.1.0"));
    client.get_releases(REPO, true).await.unwrap_err();
    github.route(
        &format!("/api/repos/{REPO}/releases/tags/v0.1.0"),
        404,
        "{}",
    );
    github.take_requests();

    let releases = client.get_releases(REPO, true).await.unwrap();

    assert_eq!(
        find(&releases, "v1.1.0").asset_release_tag.as_deref(),
        Some("b12774")
    );
    // The commits and builds found by the first listing are not looked up
    // again.
    let requests = github.take_requests();
    assert!(
        none_contain(&requests, &["/git/tags/", "/download/", "/releases/tags/b"]),
        "{requests:?}"
    );
}

#[tokio::test]
async fn a_rate_limit_refusal_while_pairing_fails_the_listing_and_keeps_the_commits_found() {
    let github = FakeGitHub::start().await;
    github.serve_llama_cpp();
    rate_limit(&github, &format!("/api/repos/{REPO}/releases/tags/b12774"));
    let root = TempDir::new().unwrap();
    let client = github.client(&root);

    let error = client.get_releases(REPO, true).await.unwrap_err();
    assert!(matches!(error, PumasError::RateLimited { .. }), "{error}");

    github.serve_llama_cpp();
    github.take_requests();
    let releases = client.get_releases(REPO, true).await.unwrap();
    assert_eq!(
        find(&releases, "v1.1.0").asset_release_tag.as_deref(),
        Some("b12774")
    );
    let requests = github.take_requests();
    assert!(none_contain(&requests, &["/git/tags/"]), "{requests:?}");
}

#[tokio::test]
async fn a_stable_release_github_cannot_serve_is_listed_with_the_reason() {
    let github = FakeGitHub::start().await;
    github.serve_llama_cpp();
    let fail_v110 = || {
        github.route(
            &format!("/api/repos/{REPO}/releases/tags/v1.1.0"),
            500,
            r#"{"message":"Server Error"}"#,
        );
    };
    fail_v110();
    let root = TempDir::new().unwrap();
    let client = github.client(&root);

    // The other releases are listed; this one with the reason.
    let releases = client.get_releases(REPO, true).await.unwrap();
    let v110 = find(&releases, "v1.1.0");
    let reason = v110.unavailable_reason.clone().unwrap();
    assert!(reason.contains("could not be read from GitHub"), "{reason}");
    assert_eq!(
        v110.install_availability,
        Some(crate::models::InstallAvailability::Unavailable)
    );
    assert_eq!(
        find(&releases, "v1.0.0").asset_release_tag.as_deref(),
        Some("b12359")
    );
    let listed = GitHubClient::expand_llama_cpp_releases_for_platform(releases, "linux", "x64");
    assert_eq!(
        find(&listed, "v1.1.0").unavailable_reason.as_deref(),
        Some(reason.as_str())
    );

    // Once it has been fetched, a later failure lists it as last fetched.
    github.serve_llama_cpp();
    client.get_releases(REPO, true).await.unwrap();
    age_tag_memo(&client);
    fail_v110();
    let releases = client.get_releases(REPO, true).await.unwrap();
    let v110 = find(&releases, "v1.1.0");
    assert_eq!(v110.unavailable_reason, None);
    assert_eq!(v110.asset_release_tag.as_deref(), Some("b12774"));
}

#[tokio::test]
async fn a_stable_release_whose_tag_cannot_be_read_is_listed_with_the_reason() {
    let github = FakeGitHub::start().await;
    github.serve_llama_cpp();
    github.route(
        &format!("/api/repos/{REPO}/git/matching-refs/tags/v"),
        200,
        "[]",
    );
    github.route(
        &format!("/api/repos/{REPO}/git/ref/tags/v1.1.1"),
        500,
        r#"{"message":"Server Error"}"#,
    );
    let root = TempDir::new().unwrap();
    let client = github.client(&root);

    let releases = client.get_releases(REPO, true).await.unwrap();

    let reason = find(&releases, "v1.1.1")
        .unavailable_reason
        .as_deref()
        .unwrap();
    assert!(reason.contains("its tag could not be read"), "{reason}");
}

#[tokio::test]
async fn an_unreadable_tag_memo_is_rebuilt_from_github() {
    let github = FakeGitHub::start().await;
    github.serve_llama_cpp();
    let root = TempDir::new().unwrap();
    let client = github.client(&root);
    std::fs::write(client.tag_memo_path(REPO), b"{ not json").unwrap();

    let releases = client.get_releases(REPO, true).await.unwrap();

    assert!(tags(&releases).contains(&"v1.0.0"));
    let memo: TagMemo =
        serde_json::from_slice(&std::fs::read(client.tag_memo_path(REPO)).unwrap()).unwrap();
    assert!(memo.tags.contains_key("v1.0.0"));
}

#[tokio::test]
async fn a_llama_cpp_listing_from_before_tag_discovery_is_refreshed() {
    let root = TempDir::new().unwrap();
    let client = GitHubClient::new(root.path().to_path_buf()).unwrap();
    let snapshot = GitHubReleasesCache {
        last_fetched: Utc::now().to_rfc3339(),
        ttl: 3600,
        releases: Vec::new(),
    };
    for repo in [REPO, AppId::Ollama.github_repo()] {
        let path = client.cache.disk_cache_path(repo);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            serde_json::to_vec(&StoredReleasesCache {
                snapshot: snapshot.clone(),
                listing_complete: true,
                stable_tags_listed: false,
            })
            .unwrap(),
        )
        .unwrap();
    }
    assert!(!client.get_cache_status(REPO).await.is_valid);
    assert!(
        client
            .get_cache_status(AppId::Ollama.github_repo())
            .await
            .is_valid
    );

    client.cache.set_disk(REPO, &[]).unwrap();
    assert!(client.get_cache_status(REPO).await.is_valid);
}

#[test]
fn tag_refs_keep_tags_of_commits_and_tag_objects_only() {
    let record = |reference: &str, kind: &str, sha: &str| GitRefRecord {
        reference: reference.into(),
        object: GitObjectRecord {
            sha: sha.into(),
            kind: kind.into(),
        },
    };
    assert_eq!(
        TagRef::from_record(record(
            "refs/tags/v1.0.0-b12359-b1b770d",
            "commit",
            C_B12359
        )),
        Some(TagRef {
            name: "v1.0.0-b12359-b1b770d".into(),
            object: C_B12359.into(),
            annotated: false,
        })
    );
    assert!(
        TagRef::from_record(record("refs/tags/v1.1.0", "tag", C_B12774))
            .unwrap()
            .annotated
    );
    assert_eq!(
        TagRef::from_record(record("refs/tags/v1", "blob", C_B12774)),
        None
    );
    assert_eq!(
        TagRef::from_record(record("refs/tags/v1", "tag", "main")),
        None
    );
    assert_eq!(
        TagRef::from_record(record("refs/heads/v1", "commit", C_B12774)),
        None
    );
    assert_eq!(
        TagRef::from_record(record("refs/tags/", "commit", C_B12774)),
        None
    );
}
