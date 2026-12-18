//! GitHub API client with releases fetching and caching.
//!
//! Provides:
//! - GitHub releases API integration
//! - Three-tier caching: in-memory → disk → network
//! - Offline-first strategy with stale data fallback
//! - Rate limit handling

use super::web_source::{CacheStrategy, WebSource, WebSourceId};
use crate::acquisition::{
    select_github_release_asset, GitHubReleaseAssetMetadata, GitHubReleaseAssetResolutionError,
    GitHubReleaseAssetSelection,
};
use crate::config::{AppId, NetworkConfig};
use crate::models::{CacheStatus, GitHubReleasesCache};
use crate::network::client::{error_chain, HttpClient};
use crate::network::retry::{retry_async, RetryConfig};
use crate::{PumasError, Result};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use mini_moka::sync::Cache;
use reqwest::StatusCode;
use std::collections::HashMap;
use std::future::Future;
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::fs;
#[cfg(test)]
use tokio::sync::Notify;
use tokio::sync::{watch, Mutex, RwLock};
use tracing::{debug, info, warn};
use url::Url;

// Re-export for convenience
pub use crate::models::{GitHubAsset, GitHubRelease};

#[path = "github_tags.rs"]
mod tags;

/// Serializes tests that change the process-wide saved token.
#[cfg(test)]
pub(crate) static SAVED_TOKEN_TESTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The releases listed for an app's versions.
#[derive(Debug, Clone)]
pub struct ReleaseListing {
    pub releases: Vec<GitHubRelease>,
    /// Set when the latest refresh from GitHub failed, so these releases are
    /// the cached listing rather than GitHub's current one.
    pub refresh_failure: Option<ReleaseRefreshFailure>,
    /// These releases are an expired cache that is being refreshed in the
    /// background. [`GitHubClient::get_cache_status`] reports the refresh's
    /// end: a valid cache, or the reason it failed.
    pub refresh_pending: bool,
}

impl ReleaseListing {
    /// A listing whose source answered.
    pub fn current(releases: Vec<GitHubRelease>) -> Self {
        Self {
            releases,
            refresh_failure: None,
            refresh_pending: false,
        }
    }
}

/// Why refreshing a release listing from GitHub failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseRefreshFailure {
    pub reason: String,
    /// When the cached listing was fetched (RFC 3339), if it is on disk.
    pub cached_at: Option<String>,
    /// GitHub refused the refresh because of its rate limit.
    pub rate_limited: bool,
    /// Seconds until GitHub's rate limit lifts, when GitHub said.
    pub retry_after_secs: Option<u64>,
}

/// The GitHub API requests left before the rate limit resets.
#[derive(Debug, Clone, Copy)]
struct ApiBudget {
    remaining: u64,
    /// When the limit resets, in seconds since the Unix epoch.
    reset_at: Option<u64>,
}

/// Why a refresh failed, as recorded until another refresh starts.
#[derive(Debug, Clone)]
struct RecordedRefreshFailure {
    reason: String,
    rate_limited: bool,
    /// Seconds GitHub said to wait, counted from `recorded_at`.
    retry_after_secs: Option<u64>,
    recorded_at: Instant,
}

impl RecordedRefreshFailure {
    fn from_error(error: &PumasError) -> Self {
        let (rate_limited, retry_after_secs) = match error {
            PumasError::RateLimited {
                retry_after_secs, ..
            } => (true, *retry_after_secs),
            _ => (false, None),
        };
        Self {
            reason: error.to_string(),
            rate_limited,
            retry_after_secs,
            recorded_at: Instant::now(),
        }
    }

    fn for_listing(self, cached_at: Option<String>) -> ReleaseRefreshFailure {
        self.for_listing_at(cached_at, Instant::now())
    }

    /// The failure as listed at `now`: the wait GitHub asked for is reported
    /// as what remains of it, so a failure served from the cache for an hour
    /// does not keep repeating the original countdown.
    fn for_listing_at(self, cached_at: Option<String>, now: Instant) -> ReleaseRefreshFailure {
        let elapsed_secs = now.saturating_duration_since(self.recorded_at).as_secs();
        ReleaseRefreshFailure {
            reason: self.reason,
            cached_at,
            rate_limited: self.rate_limited,
            retry_after_secs: self
                .retry_after_secs
                .map(|secs| secs.saturating_sub(elapsed_secs)),
        }
    }
}

/// Optional token for GitHub API requests. It raises the anonymous rate limit;
/// an unset or empty variable means the saved token, if any, or anonymous.
/// It wins over the saved token.
pub const GITHUB_API_TOKEN_ENV: &str = "PUMAS_GITHUB_TOKEN";

/// The GitHub API token the owning instance saved in the shared secret store
/// (ADR 0016), for every GitHub client of this process. The instance loads it
/// at startup and replaces it when the token is set or cleared; it is used
/// only where `PUMAS_GITHUB_TOKEN` is unset.
static SAVED_API_TOKEN: std::sync::RwLock<Option<GitHubApiToken>> = std::sync::RwLock::new(None);

/// Replace the saved token every GitHub client of this process uses. A token
/// that is not a single header-safe word is not used.
pub(crate) fn set_saved_api_token(token: Option<&crate::secret_store::Secret>) {
    let token = token.and_then(|token| GitHubApiToken::accept(token.expose()));
    *SAVED_API_TOKEN
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = token;
}

/// Whether a saved token is in use by this process's GitHub clients.
pub(crate) fn saved_api_token_in_use() -> bool {
    saved_api_token().is_some()
}

/// The saved token in use, for tests.
#[cfg(test)]
pub(crate) fn saved_api_token_value() -> Option<String> {
    saved_api_token().map(|token| token.0.expose().to_owned())
}

fn saved_api_token() -> Option<GitHubApiToken> {
    SAVED_API_TOKEN
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// A GitHub API token. It is sent only to the GitHub API origin and never
/// appears in `Debug` output, logs or errors.
#[derive(Clone)]
pub(crate) struct GitHubApiToken(crate::secret_store::Secret);

impl std::fmt::Debug for GitHubApiToken {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("GitHubApiToken(<redacted>)")
    }
}

impl GitHubApiToken {
    /// Accept a token only for the real GitHub API origin, and only when it
    /// is a single header-safe word. Anything else stays anonymous.
    fn for_api_base(api_base: &str, raw: Option<std::ffi::OsString>) -> Option<Self> {
        if api_base.trim_end_matches('/') != NetworkConfig::GITHUB_API_BASE {
            return None;
        }
        let raw = raw?;
        let Some(value) = raw.to_str().map(str::trim) else {
            warn!("{GITHUB_API_TOKEN_ENV} is not valid UTF-8; using anonymous GitHub API requests");
            return None;
        };
        if value.is_empty() {
            return None;
        }
        let token = Self::accept(value);
        if token.is_none() {
            warn!("{GITHUB_API_TOKEN_ENV} contains whitespace or control characters; using anonymous GitHub API requests");
        }
        token
    }

    /// Whether `PUMAS_GITHUB_TOKEN` holds a token requests can use.
    pub(crate) fn env_token_usable() -> bool {
        std::env::var_os(GITHUB_API_TOKEN_ENV)
            .and_then(|value| value.into_string().ok())
            .is_some_and(|value| Self::accept(value.trim()).is_some())
    }

    /// A non-empty single header-safe word.
    fn accept(value: &str) -> Option<Self> {
        (!value.is_empty() && value.bytes().all(|byte| byte.is_ascii_graphic()))
            .then(|| Self(crate::secret_store::Secret::new(value)))
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct StoredReleasesCache {
    #[serde(flatten)]
    snapshot: GitHubReleasesCache,
    #[serde(default)]
    listing_complete: bool,
    /// The [`release_listing_schema`] the listing was written with. A listing
    /// of an older schema lacks what this version lists, so it is refreshed
    /// at once instead of at the end of its TTL; it is still served while
    /// that refresh runs, or if it fails.
    #[serde(default)]
    listing_schema: u32,
}

/// What a stored release listing of `repo` holds; raised for a repository
/// when that changes, so only its older listings are refreshed.
///
/// - 0: every repository, before the schema was recorded.
/// - 1: llama.cpp listings add the stable releases found by tag, each paired
///   with its build release (`asset_release_tag`).
fn release_listing_schema(repo: &str) -> u32 {
    if repo == AppId::LlamaCpp.github_repo() {
        1
    } else {
        0
    }
}

impl StoredReleasesCache {
    /// A listing read from disk, as this version lists it. A llama.cpp
    /// listing of schema 0 paired a stable release with the listed build
    /// release of its `target_commitish` when it was expanded; that pairing
    /// is recorded here, so the listing installs as it did while it is
    /// served until a refresh replaces it.
    fn upgraded(self, repo: &str) -> Self {
        let (os, arch) = host_platform();
        self.upgraded_for(repo, os, arch)
    }

    /// As [`Self::upgraded`], on `os`-`arch`: as schema 0 did, a target
    /// that is not a commit (a branch) pairs with nothing, and a build with
    /// archives for the platform is preferred.
    fn upgraded_for(mut self, repo: &str, os: &str, arch: &str) -> Self {
        if repo == AppId::LlamaCpp.github_repo() && self.listing_schema == 0 {
            let releases = &mut self.snapshot.releases;
            let installs_here = |build: &GitHubRelease| {
                !GitHubClient::expand_llama_cpp_release_variants_for_platform(
                    build.clone(),
                    os,
                    arch,
                )
                .is_empty()
            };
            let pairs: Vec<(usize, String)> = releases
                .iter()
                .enumerate()
                .filter(|(_, release)| {
                    release.asset_release_tag.is_none() && tags::publishes_build_pointer(release)
                })
                .filter_map(|(index, release)| {
                    let commit = release
                        .target_commitish
                        .as_deref()
                        .filter(|commit| is_commit_sha(commit))?;
                    let builds: Vec<&GitHubRelease> = releases
                        .iter()
                        .filter(|build| {
                            build.tag_name != release.tag_name
                                && build.target_commitish.as_deref() == Some(commit)
                                && !tags::publishes_build_pointer(build)
                        })
                        .collect();
                    let build = builds
                        .iter()
                        .find(|build| installs_here(build))
                        .or_else(|| builds.first())?;
                    Some((index, build.tag_name.clone()))
                })
                .collect();
            for (index, build) in pairs {
                releases[index].asset_release_tag = Some(build);
            }
        }
        self
    }
}

#[derive(serde::Deserialize)]
struct GitHubReleaseAssetResponse {
    tag_name: String,
    assets: Vec<GitHubReleaseAssetApiRecord>,
}

#[derive(serde::Deserialize)]
struct GitHubReleaseAssetApiRecord {
    id: Option<u64>,
    name: String,
    size: u64,
    #[serde(rename = "browser_download_url")]
    download_url: String,
    digest: Option<String>,
}

fn build_release_tag_url(
    api_base: &str,
    repository: &str,
    tag: &str,
) -> std::result::Result<Url, GitHubReleaseAssetResolutionError> {
    if tag.is_empty() || tag == "." || tag == ".." {
        return Err(GitHubReleaseAssetResolutionError::EmptyTag);
    }
    let repository_parts: Vec<_> = repository.split('/').collect();
    if repository_parts.len() != 2
        || repository_parts.iter().any(|part| {
            part.is_empty()
                || *part == "."
                || *part == ".."
                || !part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        })
    {
        return Err(GitHubReleaseAssetResolutionError::InvalidRepository);
    }

    let mut url =
        Url::parse(api_base).map_err(|_| GitHubReleaseAssetResolutionError::InvalidApiBase)?;
    {
        let mut segments = url
            .path_segments_mut()
            .map_err(|_| GitHubReleaseAssetResolutionError::InvalidApiBase)?;
        segments.pop_if_empty();
        segments
            .push("repos")
            .push(repository_parts[0])
            .push(repository_parts[1])
            .push("releases")
            .push("tags")
            .push(tag);
    }
    Ok(url)
}

fn github_rate_limit_error(response: &reqwest::Response) -> Option<PumasError> {
    let status = response.status();
    if !matches!(
        status,
        StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS
    ) {
        return None;
    }
    let retry_after = response
        .headers()
        .get("Retry-After")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .or_else(|| {
            response
                .headers()
                .get("X-RateLimit-Reset")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<u64>().ok())
                .and_then(|reset| {
                    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
                    Some(reset.saturating_sub(now))
                })
        });
    warn!("GitHub rate limited ({status}), retry after: {retry_after:?} seconds");
    Some(PumasError::RateLimited {
        service: "GitHub".to_string(),
        retry_after_secs: retry_after,
    })
}

/// Cache for GitHub releases.
pub struct ReleasesCache {
    /// In-memory cache with TTL.
    memory_cache: Cache<String, Vec<GitHubRelease>>,
    /// Path to disk cache.
    cache_dir: PathBuf,
    /// Default TTL for cache entries.
    default_ttl: Duration,
}

impl ReleasesCache {
    /// Create a new releases cache.
    pub fn new(cache_dir: PathBuf, ttl: Duration) -> Self {
        Self {
            memory_cache: Cache::builder().time_to_live(ttl).max_capacity(10).build(),
            cache_dir,
            default_ttl: ttl,
        }
    }

    /// Get releases from memory cache.
    pub fn get_memory(&self, key: &str) -> Option<Vec<GitHubRelease>> {
        self.memory_cache.get(&key.to_string())
    }

    /// Store releases in memory cache.
    pub fn set_memory(&self, key: &str, releases: Vec<GitHubRelease>) {
        self.memory_cache.insert(key.to_string(), releases);
    }

    /// Get releases from disk cache.
    pub fn get_disk(&self, key: &str) -> Option<GitHubReleasesCache> {
        self.get_disk_entry(key).map(|entry| entry.snapshot)
    }

    fn get_disk_entry(&self, key: &str) -> Option<StoredReleasesCache> {
        let path = self.disk_cache_path(key);
        if !path.exists() {
            return None;
        }

        match std::fs::read_to_string(&path) {
            Ok(contents) => match serde_json::from_str::<StoredReleasesCache>(&contents) {
                Ok(cache) => Some(cache.upgraded(key)),
                Err(e) => {
                    warn!("Failed to parse disk cache {}: {}", path.display(), e);
                    None
                }
            },
            Err(e) => {
                warn!("Failed to read disk cache {}: {}", path.display(), e);
                None
            }
        }
    }

    /// Store releases in disk cache.
    pub fn set_disk(&self, key: &str, releases: &[GitHubRelease]) -> Result<()> {
        let path = self.disk_cache_path(key);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| PumasError::Io {
                message: format!("Failed to create cache directory: {}", e),
                path: Some(parent.to_path_buf()),
                source: Some(e),
            })?;
        }

        let cache = GitHubReleasesCache {
            last_fetched: Utc::now().to_rfc3339(),
            ttl: self.default_ttl.as_secs(),
            releases: releases.to_vec(),
        };

        let contents = serde_json::to_string_pretty(&StoredReleasesCache {
            snapshot: cache,
            listing_complete: true,
            listing_schema: release_listing_schema(key),
        })?;
        std::fs::write(&path, contents).map_err(|e| PumasError::Io {
            message: format!("Failed to write disk cache: {}", e),
            path: Some(path),
            source: Some(e),
        })?;

        Ok(())
    }

    /// Get releases from disk cache without blocking the async runtime.
    pub async fn get_disk_async(&self, key: &str) -> Option<GitHubReleasesCache> {
        self.get_disk_entry_async(key)
            .await
            .map(|entry| entry.snapshot)
    }

    async fn get_disk_entry_async(&self, key: &str) -> Option<StoredReleasesCache> {
        let path = self.disk_cache_path(key);

        match fs::read_to_string(&path).await {
            Ok(contents) => match serde_json::from_str::<StoredReleasesCache>(&contents) {
                Ok(cache) => Some(cache.upgraded(key)),
                Err(e) => {
                    warn!("Failed to parse disk cache {}: {}", path.display(), e);
                    None
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                warn!("Failed to read disk cache {}: {}", path.display(), e);
                None
            }
        }
    }

    /// Store releases in disk cache without blocking the async runtime.
    pub async fn set_disk_async(&self, key: &str, releases: &[GitHubRelease]) -> Result<()> {
        let path = self.disk_cache_path(key);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .await
                .map_err(|e| PumasError::Io {
                    message: format!("Failed to create cache directory: {}", e),
                    path: Some(parent.to_path_buf()),
                    source: Some(e),
                })?;
        }

        let cache = GitHubReleasesCache {
            last_fetched: Utc::now().to_rfc3339(),
            ttl: self.default_ttl.as_secs(),
            releases: releases.to_vec(),
        };

        let contents = serde_json::to_string_pretty(&StoredReleasesCache {
            snapshot: cache,
            listing_complete: true,
            listing_schema: release_listing_schema(key),
        })?;
        fs::write(&path, contents)
            .await
            .map_err(|e| PumasError::Io {
                message: format!("Failed to write disk cache: {}", e),
                path: Some(path),
                source: Some(e),
            })?;

        Ok(())
    }

    /// Check if disk cache is valid (not expired).
    pub fn is_disk_cache_valid(&self, cache: &GitHubReleasesCache) -> bool {
        if let Ok(last_fetched) = DateTime::parse_from_rfc3339(&cache.last_fetched) {
            let age = Utc::now().signed_duration_since(last_fetched);
            age.num_seconds() < cache.ttl as i64
        } else {
            false
        }
    }

    /// Whether a stored listing of `key` is current: within its TTL, and of
    /// the current [`release_listing_schema`].
    fn is_entry_fresh(&self, key: &str, entry: &StoredReleasesCache) -> bool {
        self.is_disk_cache_valid(&entry.snapshot)
            && entry.listing_schema >= release_listing_schema(key)
    }

    /// Get cache status for a key without blocking the async runtime.
    pub async fn get_status_async(&self, key: &str, is_fetching: bool) -> CacheStatus {
        let disk_entry = self.get_disk_entry_async(key).await;
        let has_cache = disk_entry.is_some();
        let is_valid = disk_entry
            .as_ref()
            .map(|entry| self.is_entry_fresh(key, entry) && !may_be_legacy_truncated(key, entry))
            .unwrap_or(false);

        let (age_seconds, last_fetched, releases_count) = if let Some(entry) = disk_entry {
            let cache = entry.snapshot;
            let age = DateTime::parse_from_rfc3339(&cache.last_fetched)
                .map(|t| Utc::now().signed_duration_since(t).num_seconds() as u64)
                .ok();
            (
                age,
                Some(cache.last_fetched),
                Some(cache.releases.len() as u32),
            )
        } else {
            (None, None, None)
        };

        CacheStatus {
            has_cache,
            is_valid,
            is_fetching,
            age_seconds,
            last_fetched,
            releases_count,
            refresh_error: None,
        }
    }

    /// Invalidate cache for a key.
    pub fn invalidate(&self, key: &str) {
        self.memory_cache.invalidate(&key.to_string());
        let path = self.disk_cache_path(key);
        if path.exists() {
            let _ = std::fs::remove_file(&path);
        }
    }

    fn disk_cache_path(&self, key: &str) -> PathBuf {
        // Sanitize key for filename
        let safe_key = key.replace('/', "-");
        self.cache_dir
            .join(format!("github-releases-{}.json", safe_key))
    }
}

/// Cloneable failure details for callers sharing one fetch. The owner keeps its
/// original PumasError; followers retain the actionable public category.
#[derive(Clone)]
enum FetchFailure {
    RateLimited {
        service: String,
        retry_after_secs: Option<u64>,
    },
    GitHubApi {
        message: String,
        status_code: Option<u16>,
    },
    Network {
        message: String,
        cause: Option<String>,
    },
    Other(String),
}

impl FetchFailure {
    fn from_error(error: &PumasError) -> Self {
        match error {
            PumasError::RateLimited {
                service,
                retry_after_secs,
            } => Self::RateLimited {
                service: service.clone(),
                retry_after_secs: *retry_after_secs,
            },
            PumasError::GitHubApi {
                message,
                status_code,
            } => Self::GitHubApi {
                message: message.clone(),
                status_code: *status_code,
            },
            PumasError::Network { message, cause } => Self::Network {
                message: message.clone(),
                cause: cause.clone(),
            },
            _ => Self::Other(error.to_string()),
        }
    }

    fn into_error(self) -> PumasError {
        match self {
            Self::RateLimited {
                service,
                retry_after_secs,
            } => PumasError::RateLimited {
                service,
                retry_after_secs,
            },
            Self::GitHubApi {
                message,
                status_code,
            } => PumasError::GitHubApi {
                message,
                status_code,
            },
            Self::Network { message, cause } => PumasError::Network { message, cause },
            Self::Other(message) => PumasError::Network {
                message,
                cause: None,
            },
        }
    }
}

type FetchResult = std::result::Result<Vec<GitHubRelease>, FetchFailure>;

struct FetchingReset<'a>(&'a AtomicBool);

impl Drop for FetchingReset<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

// Before exhaustive Torch pagination, branch versions could stop after one
// or ten full pages. New caches mark completion even at those exact counts.
fn may_be_legacy_truncated(repo: &str, entry: &StoredReleasesCache) -> bool {
    repo == AppId::Torch.github_repo()
        && !entry.listing_complete
        && matches!(entry.snapshot.releases.len(), 100 | 1000)
}

const TORCH_RELEASES_MAX_PAGES: u32 = 20;

/// Pages of a release listing. There is no deadline on the whole listing: a
/// page request fails only when GitHub stops sending it (see
/// `NetworkConfig::GITHUB_API_STALL_TIMEOUT`), so a slow connection finishes.
#[derive(Clone, Copy)]
struct ReleasePagePolicy {
    max_pages: u32,
    require_complete: bool,
}

/// The asset a llama.cpp versioned release publishes instead of binaries: the
/// tag of its build release.
pub(crate) const LLAMA_CPP_BUILD_POINTER: &str = "nightly-tag.txt";
/// A release tag is short; a larger pointer is not one.
const LLAMA_CPP_BUILD_POINTER_MAX_BYTES: usize = 256;

/// A response body of at most `limit` bytes; a longer body is refused.
async fn read_bounded_body(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| PumasError::Network {
            message: "Could not read a response body".into(),
            cause: Some(error.to_string()),
        })?
    {
        if body.len() + chunk.len() > limit {
            return Err(PumasError::GitHubApi {
                message: format!("response body is longer than {limit} bytes"),
                status_code: None,
            });
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// This machine's platform, as llama.cpp names it in its archives' names.
fn host_platform() -> (&'static str, &'static str) {
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        arch => arch,
    };
    (std::env::consts::OS, arch)
}

/// Whether a release's `target_commitish` names one commit (a full SHA-1 or
/// SHA-256 object id) rather than a branch, whose commit moves.
fn is_commit_sha(target: &str) -> bool {
    matches!(target.len(), 40 | 64) && target.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn page_policy(repo: &str) -> ReleasePagePolicy {
    if repo == AppId::Torch.github_repo() {
        ReleasePagePolicy {
            max_pages: TORCH_RELEASES_MAX_PAGES,
            require_complete: true,
        }
    } else {
        ReleasePagePolicy {
            max_pages: NetworkConfig::GITHUB_RELEASES_MAX_PAGES,
            require_complete: false,
        }
    }
}

/// Torch is complete only after a short page; other repos retain the historical
/// page budget. An exact multiple needs one final empty request for proof.
async fn collect_release_pages<F, Fut>(
    per_page: usize,
    policy: ReleasePagePolicy,
    mut fetch_page: F,
) -> Result<Vec<GitHubRelease>>
where
    F: FnMut(u32) -> Fut,
    Fut: Future<Output = Result<Vec<GitHubRelease>>>,
{
    let mut all_releases = Vec::new();
    for page in 1..=policy.max_pages {
        let releases = fetch_page(page).await?;
        let count = releases.len();
        all_releases.extend(releases);
        if count < per_page {
            return Ok(all_releases);
        }
        if page == policy.max_pages {
            if policy.require_complete {
                return Err(PumasError::GitHubApi {
                    message: format!(
                        "Torch release listing exceeded the {page}-page budget before its end"
                    ),
                    status_code: None,
                });
            }
            return Ok(all_releases);
        }
    }
    Err(PumasError::GitHubApi {
        message: "GitHub release page budget is zero".into(),
        status_code: None,
    })
}

/// Read a GitHub API response body as JSON. The body is gzip-compressed when
/// GitHub honoured the `Accept-Encoding: gzip` the API headers ask for. A body
/// that stops arriving is a network error, so its request is retried.
async fn read_api_json<T: serde::de::DeserializeOwned>(
    response: reqwest::Response,
    what: &str,
    stall_timeout: Duration,
) -> Result<T> {
    let gzip = response
        .headers()
        .get(reqwest::header::CONTENT_ENCODING)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("gzip"));
    let body = response.bytes().await.map_err(|error| {
        let cause = error_chain(&error);
        // The message is the reason callers show, so it names the cause.
        let message = if error.is_timeout() {
            format!(
                "GitHub stopped sending the {what} for {} seconds",
                stall_timeout.as_secs_f32()
            )
        } else {
            format!("Reading the {what} from GitHub failed: {cause}")
        };
        PumasError::Network {
            message,
            cause: Some(cause),
        }
    })?;
    let json = if gzip {
        let mut decoded = Vec::new();
        flate2::read::GzDecoder::new(body.as_ref())
            .read_to_end(&mut decoded)
            .map_err(|error| PumasError::Network {
                message: format!("GitHub sent the {what} as damaged gzip: {error}"),
                cause: Some(error.to_string()),
            })?;
        decoded
    } else {
        body.to_vec()
    };
    serde_json::from_slice(&json).map_err(|error| PumasError::Json {
        message: format!("Failed to parse the {what}: {error}"),
        source: None,
    })
}

/// GitHub API client.
pub struct GitHubClient {
    #[cfg(any(test, feature = "test-support"))]
    loopback_fixture: bool,
    http: Arc<HttpClient>,
    api_base: String,
    api_token: Option<GitHubApiToken>,
    /// Whether the saved token applies: only to the real GitHub API origin.
    uses_saved_token: bool,
    cache: ReleasesCache,
    /// Whether we're currently fetching releases.
    is_fetching: AtomicBool,
    /// Lock for coordinating fetches.
    fetch_lock: RwLock<()>,
    /// Pending fetch operations - allows request coalescing.
    /// When a fetch is in progress, other callers subscribe to receive the same result.
    pending_fetches: Mutex<HashMap<String, watch::Receiver<Option<FetchResult>>>>,
    /// Why the latest refresh of a repository's releases failed, until
    /// another refresh starts.
    refresh_failures: std::sync::Mutex<HashMap<String, RecordedRefreshFailure>>,
    /// What the latest refresh of a repository could list when it failed
    /// (the release page, and what was found besides), for listing when
    /// nothing is cached. Cleared when a refresh starts. Listed, it is kept
    /// in the memory cache with the failure, as a cached listing is after a
    /// failed refresh, and never written to disk.
    partial_listings: std::sync::Mutex<HashMap<String, Vec<GitHubRelease>>>,
    /// The GitHub API requests left before the rate limit resets, as GitHub
    /// last reported them.
    api_budget: std::sync::Mutex<Option<ApiBudget>>,
    /// How long a response may go without a byte; see `http`.
    stall_timeout: Duration,
    /// Retries of one GitHub API request: a release page, or the metadata of
    /// one release.
    api_retry: RetryConfig,
    #[cfg(test)]
    follower_joined: Notify,
}

struct LlamaCppReleaseVariant {
    id: &'static str,
    label: &'static str,
    sort_order: u8,
}

impl LlamaCppReleaseVariant {
    fn new(id: &'static str, label: &'static str, sort_order: u8) -> Self {
        Self {
            id,
            label,
            sort_order,
        }
    }
}

impl GitHubClient {
    /// Create a new GitHub client.
    pub fn new(cache_dir: PathBuf) -> Result<Self> {
        Self::with_config(
            cache_dir,
            NetworkConfig::GITHUB_RELEASES_TTL,
            NetworkConfig::GITHUB_API_BASE.to_string(),
        )
    }

    /// Create a new GitHub client with custom TTL.
    pub fn with_ttl(cache_dir: PathBuf, ttl: Duration) -> Result<Self> {
        Self::with_config(cache_dir, ttl, NetworkConfig::GITHUB_API_BASE.to_string())
    }

    /// Construct a real HTTP integration fixture against a literal loopback
    /// address. This seam is excluded from ordinary product builds.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_loopback_api(cache_dir: PathBuf, ttl: Duration, api_base: String) -> Result<Self> {
        let url = Url::parse(&api_base).map_err(|error| PumasError::Config {
            message: format!("Invalid fixture API URL: {error}"),
        })?;
        let loopback = url
            .host_str()
            .and_then(|host| {
                host.trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .ok()
            })
            .is_some_and(|address| address.is_loopback());
        if !loopback
            || !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(PumasError::Config {
                message: "Fixture API requires literal loopback HTTP(S) without credentials, query or fragment".into(),
            });
        }
        let mut client = Self::with_http(HttpClient::loopback_fixture()?, cache_dir, ttl, api_base);
        client.loopback_fixture = true;
        Ok(client)
    }

    /// Reuse the fixture's credential-free transport only for its exact
    /// validated loopback origin. Ordinary GitHub clients return no override.
    #[cfg(any(test, feature = "test-support"))]
    pub fn loopback_fixture_http_client(&self, source: &str) -> Result<Option<reqwest::Client>> {
        if !self.loopback_fixture {
            return Ok(None);
        }
        let source = Url::parse(source).map_err(|_| PumasError::Config {
            message: "Invalid loopback fixture artifact URL".into(),
        })?;
        let base = Url::parse(&self.api_base).map_err(|_| PumasError::Config {
            message: "Invalid loopback fixture API origin".into(),
        })?;
        if source.origin() != base.origin()
            || !source.username().is_empty()
            || source.password().is_some()
            || source.query().is_some()
            || source.fragment().is_some()
        {
            return Err(PumasError::Config {
                message: "Fixture artifacts require the validated API origin without credentials, query or fragment".into(),
            });
        }
        Ok(Some(self.http.inner().clone()))
    }

    fn with_config(cache_dir: PathBuf, ttl: Duration, api_base: String) -> Result<Self> {
        let api_token =
            GitHubApiToken::for_api_base(&api_base, std::env::var_os(GITHUB_API_TOKEN_ENV));
        // No deadline on a whole request: a release listing is megabytes, and
        // a slow connection that keeps sending it finishes.
        let http = HttpClient::with_progress_timeouts(
            NetworkConfig::GITHUB_API_CONNECT_TIMEOUT,
            NetworkConfig::GITHUB_API_STALL_TIMEOUT,
        )?;
        // A set variable wins even when it is unusable: requests are then
        // anonymous rather than sent with the saved token.
        let uses_saved_token = api_base.trim_end_matches('/') == NetworkConfig::GITHUB_API_BASE
            && std::env::var_os(GITHUB_API_TOKEN_ENV).is_none_or(|value| value.is_empty());
        let mut client = Self::with_http(http, cache_dir, ttl, api_base);
        client.api_token = api_token;
        client.uses_saved_token = uses_saved_token;
        Ok(client)
    }

    /// Headers for a request to the GitHub API origin.
    fn api_headers(&self) -> Vec<(String, String)> {
        // GitHub compresses a release listing to about a third of its size.
        // `read_api_json` decodes the bodies.
        let mut headers = vec![
            (
                "Accept".to_string(),
                "application/vnd.github.v3+json".to_string(),
            ),
            ("Accept-Encoding".to_string(), "gzip".to_string()),
        ];
        let token = self
            .api_token
            .clone()
            .or_else(|| self.uses_saved_token.then(saved_api_token).flatten());
        if let Some(GitHubApiToken(token)) = token {
            headers.push((
                "Authorization".to_string(),
                format!("Bearer {}", token.expose()),
            ));
        }
        headers
    }

    fn with_http(http: HttpClient, cache_dir: PathBuf, ttl: Duration, api_base: String) -> Self {
        Self {
            #[cfg(any(test, feature = "test-support"))]
            loopback_fixture: false,
            http: Arc::new(http),
            api_base: api_base.trim_end_matches('/').to_string(),
            api_token: None,
            uses_saved_token: false,
            cache: ReleasesCache::new(cache_dir, ttl),
            is_fetching: AtomicBool::new(false),
            fetch_lock: RwLock::new(()),
            pending_fetches: Mutex::new(HashMap::new()),
            refresh_failures: std::sync::Mutex::new(HashMap::new()),
            partial_listings: std::sync::Mutex::new(HashMap::new()),
            api_budget: std::sync::Mutex::new(None),
            stall_timeout: NetworkConfig::GITHUB_API_STALL_TIMEOUT,
            api_retry: RetryConfig::new()
                .with_max_attempts(3)
                .with_base_delay(Duration::from_secs(2)),
            #[cfg(test)]
            follower_joined: Notify::new(),
        }
    }

    /// Get releases for a repository.
    ///
    /// Order of operations:
    /// 1. Check in-memory cache (instant)
    /// 2. Check disk cache if valid (fast path)
    /// 3. A stale disk cache waits for a network refresh, and is returned
    ///    only if that refresh fails (offline support)
    /// 4. No cache, or force_refresh=true: network fetch
    ///
    /// [`Self::get_releases_for_app_listing`] returns a stale cache without
    /// waiting.
    pub async fn get_releases(
        &self,
        repo: &str,
        force_refresh: bool,
    ) -> Result<Vec<GitHubRelease>> {
        let cache_key = repo.to_string();

        // 1. Check in-memory cache (unless force refresh)
        if !force_refresh {
            if let Some(releases) = self.cache.get_memory(&cache_key) {
                debug!("GitHub releases cache hit (memory) for {}", repo);
                return Ok(releases);
            }
        }

        // 2. Check disk cache
        if let Some(disk_entry) = self.cache.get_disk_entry_async(&cache_key).await {
            let legacy_truncated = may_be_legacy_truncated(repo, &disk_entry);
            let is_valid = self.cache.is_entry_fresh(repo, &disk_entry);
            let disk_cache = disk_entry.snapshot;

            if !force_refresh && is_valid && !legacy_truncated {
                // Valid disk cache - use it and populate memory cache
                debug!("GitHub releases cache hit (disk) for {}", repo);
                self.cache
                    .set_memory(&cache_key, disk_cache.releases.clone());
                return Ok(disk_cache.releases);
            }

            // 3. Stale or possibly truncated cache: refresh, then use only a
            // listing known to be complete if the network fails.
            if !force_refresh {
                debug!("GitHub releases cache requires refresh for {}", repo);
                let fetch_result: Result<Vec<GitHubRelease>> =
                    self.fetch_releases_from_network(repo).await;
                match fetch_result {
                    Ok(releases) => {
                        self.cache.set_memory(&cache_key, releases.clone());
                        let _ = self.cache.set_disk_async(&cache_key, &releases).await;
                        return Ok(releases);
                    }
                    Err(e) if !legacy_truncated => {
                        warn!(
                            "Network fetch failed for {}, using stale cache: {}",
                            repo, e
                        );
                        self.cache
                            .set_memory(&cache_key, disk_cache.releases.clone());
                        return Ok(disk_cache.releases);
                    }
                    Err(e) => return Err(e),
                }
            }
        }

        // 4. No cache or force refresh - fetch from network
        let releases: Vec<GitHubRelease> = self.fetch_releases_from_network(repo).await?;
        self.cache.set_memory(&cache_key, releases.clone());
        let _ = self.cache.set_disk_async(&cache_key, &releases).await;
        Ok(releases)
    }

    /// Get releases for an app by its ID, enriched with platform-specific archive sizes.
    ///
    /// Fetches releases from GitHub (with caching) and populates `archive_size`
    /// from platform-matched assets (e.g., selects the correct Ollama binary).
    pub async fn get_releases_for_app(
        &self,
        app_id: AppId,
        force_refresh: bool,
    ) -> Result<Vec<GitHubRelease>> {
        let releases = self
            .get_releases(app_id.github_repo(), force_refresh)
            .await?;
        Ok(Self::releases_for_app(app_id, releases))
    }

    /// Releases for listing an app's versions; see
    /// [`Self::release_listing_for_app`].
    pub async fn get_releases_for_app_listing(
        self: &Arc<Self>,
        app_id: AppId,
        force_refresh: bool,
    ) -> Result<Vec<GitHubRelease>> {
        Ok(self
            .release_listing_for_app(app_id, force_refresh)
            .await?
            .releases)
    }

    /// Releases for listing an app's versions. Unlike
    /// [`Self::get_releases_for_app`], a stale cache is returned at once and
    /// refreshed in the background: [`Self::get_cache_status`] reports the
    /// refresh as fetching, and the next call after it returns the new
    /// listing. A missing cache or `force_refresh` still waits for GitHub.
    ///
    /// When a refresh fails, the cached listing is returned with the reason
    /// rather than an error; there is an error only when nothing is cached.
    pub async fn release_listing_for_app(
        self: &Arc<Self>,
        app_id: AppId,
        force_refresh: bool,
    ) -> Result<ReleaseListing> {
        let repo = app_id.github_repo();
        if !force_refresh && self.cache.get_memory(repo).is_none() {
            if let Some(entry) = self.cache.get_disk_entry_async(repo).await {
                if !self.cache.is_entry_fresh(repo, &entry)
                    && !may_be_legacy_truncated(repo, &entry)
                {
                    // The new refresh supersedes the last one's failure: until
                    // it ends, the listing and the cache status say a refresh
                    // is running instead of repeating that failure.
                    self.clear_refresh_failure(repo);
                    let client = Arc::clone(self);
                    let cached = entry.snapshot.releases.clone();
                    tokio::spawn(async move {
                        // Concurrent refreshes of one repository share a fetch.
                        if let Err(error) = client.get_releases(repo, true).await {
                            warn!("Background release refresh failed for {}: {}", repo, error);
                            // Later listings serve the cached releases, with
                            // the reason, until the memory cache expires or a
                            // refresh is asked for, instead of each starting
                            // another refresh.
                            client.cache.set_memory(repo, cached);
                        }
                    });
                    return Ok(ReleaseListing {
                        releases: Self::releases_for_app(app_id, entry.snapshot.releases),
                        refresh_failure: None,
                        refresh_pending: true,
                    });
                }
            }
        }
        match self.get_releases(repo, force_refresh).await {
            Ok(releases) => Ok(ReleaseListing {
                releases: Self::releases_for_app(app_id, releases),
                refresh_failure: self.recorded_refresh_failure(repo).await,
                refresh_pending: false,
            }),
            Err(error) => match self.cache.get_disk_entry_async(repo).await {
                Some(entry) if !may_be_legacy_truncated(repo, &entry) => {
                    warn!(
                        "Refreshing releases for {} failed, listing the cached ones: {}",
                        repo, error
                    );
                    // As after a failed background refresh: later listings
                    // serve these releases with the recorded failure until
                    // the memory cache expires or a refresh is asked for,
                    // instead of a stale disk cache starting another refresh
                    // that GitHub would refuse the same way.
                    self.cache.set_memory(repo, entry.snapshot.releases.clone());
                    Ok(ReleaseListing {
                        releases: Self::releases_for_app(app_id, entry.snapshot.releases),
                        refresh_failure: Some(
                            RecordedRefreshFailure::from_error(&error)
                                .for_listing(Some(entry.snapshot.last_fetched)),
                        ),
                        refresh_pending: false,
                    })
                }
                // Nothing cached: what the failed refresh could list, with
                // the reason, rather than nothing.
                _ => match self.partial_listing(repo) {
                    Some(releases) => {
                        warn!(
                            "Refreshing releases for {} failed, listing what it found: {}",
                            repo, error
                        );
                        self.cache.set_memory(repo, releases.clone());
                        Ok(ReleaseListing {
                            releases: Self::releases_for_app(app_id, releases),
                            refresh_failure: Some(
                                RecordedRefreshFailure::from_error(&error).for_listing(None),
                            ),
                            refresh_pending: false,
                        })
                    }
                    None => Err(error),
                },
            },
        }
    }

    /// Keep the requests left before GitHub's rate limit resets, as the
    /// latest response reports them; a response that reports none leaves the
    /// budget unknown, so an old report never holds requests back.
    fn note_api_budget(&self, headers: &reqwest::header::HeaderMap) {
        let number = |name: &str| {
            headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.trim().parse::<u64>().ok())
        };
        *self
            .api_budget
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = number("x-ratelimit-remaining")
            .map(|remaining| ApiBudget {
                remaining,
                reset_at: number("x-ratelimit-reset"),
            });
    }

    /// The GitHub API requests left, as last reported, unless that report's
    /// reset time has passed.
    fn api_budget(&self) -> Option<ApiBudget> {
        let budget = (*self
            .api_budget
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner))?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
        budget
            .reset_at
            .is_none_or(|reset| reset > now)
            .then_some(budget)
    }

    /// What the last refresh of `repo` found before it failed, for every
    /// caller that shared it; the next refresh clears it.
    fn partial_listing(&self, repo: &str) -> Option<Vec<GitHubRelease>> {
        self.partial_listings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(repo)
            .cloned()
    }

    fn take_partial_listing(&self, repo: &str) -> Option<Vec<GitHubRelease>> {
        self.partial_listings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(repo)
    }

    fn recorded_failure(&self, repo: &str) -> Option<RecordedRefreshFailure> {
        self.refresh_failures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(repo)
            .cloned()
    }

    /// Forget why the last refresh of `repo` failed, because another starts.
    fn clear_refresh_failure(&self, repo: &str) {
        self.refresh_failures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(repo);
    }

    /// The reason the latest refresh of `repo` failed, if it did and no
    /// refresh has started since.
    fn refresh_error(&self, repo: &str) -> Option<String> {
        self.recorded_failure(repo).map(|failure| failure.reason)
    }

    async fn recorded_refresh_failure(&self, repo: &str) -> Option<ReleaseRefreshFailure> {
        let failure = self.recorded_failure(repo)?;
        let cached_at = self
            .cache
            .get_disk_entry_async(repo)
            .await
            .map(|entry| entry.snapshot.last_fetched);
        Some(failure.for_listing(cached_at))
    }

    fn releases_for_app(app_id: AppId, mut releases: Vec<GitHubRelease>) -> Vec<GitHubRelease> {
        if app_id == AppId::LlamaCpp {
            return Self::expand_llama_cpp_release_variants(releases);
        }
        if app_id == AppId::TrellisCpp {
            use crate::trellis_cpp_distribution as trellis;
            return trellis::installable_releases(
                releases,
                std::env::consts::OS,
                std::env::consts::ARCH,
                trellis::HostGpu::probe().recommended_build(),
            );
        }
        if app_id == AppId::SdCpp {
            use crate::sd_cpp_distribution as sd;
            let os = std::env::consts::OS;
            return sd::installable_releases(
                releases,
                os,
                std::env::consts::ARCH,
                sd::HostGpu::probe().recommended_build(os),
            );
        }
        if app_id == AppId::Strata {
            // A release is installed from its update feed. Whether the host
            // can run Strata at all is known before the feed is read.
            let host = crate::strata_distribution::HostFacts::probe();
            let refusal = crate::strata_distribution::host_refusal(&host);
            for release in &mut releases {
                let feed = host
                    .platform
                    .map_or(crate::strata_distribution::FEED_ASSET, |platform| {
                        crate::strata_distribution::feed_asset(platform)
                    });
                release.unavailable_reason = refusal.clone().or_else(|| {
                    (!release.assets.iter().any(|asset| asset.name == feed)).then(|| {
                        format!(
                            "this release publishes no {feed}, the update feed that names its \
                             packages"
                        )
                    })
                });
            }
            return releases;
        }
        if app_id == AppId::OnnxRuntime {
            return Self::onnx_runtime_installable_releases(
                releases,
                std::env::consts::OS,
                std::env::consts::ARCH,
            );
        }
        if app_id == AppId::Basalt {
            return releases
                .into_iter()
                .filter_map(|mut release| {
                    let asset = crate::basalt_distribution::select_archive(
                        &release.tag_name,
                        &release.assets,
                    )?;
                    release.archive_size = Some(asset.size);
                    release.total_size = Some(asset.size);
                    Some(release)
                })
                .collect();
        }
        // Populate archive_size from platform-matched assets
        Self::populate_archive_sizes(&mut releases, app_id);
        releases
    }

    /// Populate archive_size from platform-matched release assets.
    /// For Ollama, this selects the binary for the current platform (e.g., ollama-linux-amd64.tgz).
    fn populate_archive_sizes(releases: &mut [GitHubRelease], app_id: AppId) {
        match app_id {
            AppId::Ollama => Self::populate_ollama_archive_sizes_for(
                releases,
                std::env::consts::OS,
                std::env::consts::ARCH,
            ),
            _ => {
                // Default: use the largest asset as the archive size
                for release in releases.iter_mut() {
                    if let Some(largest) = release.assets.iter().max_by_key(|a| a.size) {
                        release.archive_size = Some(largest.size);
                    }
                }
            }
        }
    }

    /// Size each Ollama release by its archive for `os`/`arch`, or record why
    /// it has none, keeping a reason the listing already set.
    fn populate_ollama_archive_sizes_for(releases: &mut [GitHubRelease], os: &str, arch: &str) {
        for release in releases.iter_mut() {
            match crate::ollama_distribution::select_archive(&release.assets, os, arch) {
                Ok(asset) => release.archive_size = Some(asset.size),
                Err(refusal) => {
                    if release.unavailable_reason.is_none() {
                        release.unavailable_reason = Some(refusal.reason().to_owned());
                    }
                }
            }
        }
    }

    fn expand_llama_cpp_release_variants(releases: Vec<GitHubRelease>) -> Vec<GitHubRelease> {
        let (os, arch) = host_platform();
        Self::expand_llama_cpp_releases_for_platform(releases, os, arch)
    }

    /// Every installable llama.cpp build of `releases` for this platform.
    ///
    /// llama.cpp publishes two kinds of release. A build release (`b12977`)
    /// carries the binaries. A stable release (`v1.1.1`) carries none, only a
    /// [`LLAMA_CPP_BUILD_POINTER`] naming its build release. Fetching the
    /// listing pairs the two ([`GitHubRelease::asset_release_tag`], see
    /// `complete_llama_cpp_listing`); a stable release is listed with the
    /// archives of its build release, under its own tag (`v1.1.1+cuda-12`),
    /// and installs them. A release with no archives for this platform is
    /// listed once, with no assets and the reason it cannot install here.
    fn expand_llama_cpp_releases_for_platform(
        releases: Vec<GitHubRelease>,
        os: &str,
        arch: &str,
    ) -> Vec<GitHubRelease> {
        let expanded: Vec<(GitHubRelease, Vec<GitHubRelease>)> = releases
            .into_iter()
            .map(|release| {
                let variants =
                    Self::expand_llama_cpp_release_variants_for_platform(release.clone(), os, arch);
                (release, variants)
            })
            .collect();
        let by_tag: HashMap<&str, (&GitHubRelease, &[GitHubRelease])> = expanded
            .iter()
            .map(|(release, variants)| (release.tag_name.as_str(), (release, variants.as_slice())))
            .collect();
        expanded
            .iter()
            .flat_map(|(release, variants)| {
                if !variants.is_empty() {
                    return variants.clone();
                }
                let paired = release.asset_release_tag.as_deref();
                let build = paired.and_then(|tag| by_tag.get(tag));
                let Some((build, build_variants)) =
                    build.filter(|(_, build_variants)| !build_variants.is_empty())
                else {
                    // A release that installs nothing here is listed with the
                    // reason, never dropped silently.
                    let tag = &release.tag_name;
                    let refusal = crate::llama_cpp_distribution::archive_platform(os, arch).err();
                    let reason = refusal
                        .map(str::to_owned)
                        .or_else(|| release.unavailable_reason.clone())
                        .unwrap_or_else(|| match (paired, build) {
                            (Some(paired), Some(_)) => format!(
                                "llama.cpp {tag} installs the binaries of build release \
                                 {paired}, which publishes no build for {os}-{arch}"
                            ),
                            (Some(paired), None) => format!(
                                "llama.cpp {tag} installs the binaries of build release \
                                 {paired}, which is not in the version list. Refresh the \
                                 version list"
                            ),
                            (None, _) if tags::publishes_build_pointer(release) => format!(
                                "llama.cpp {tag} publishes no binaries of its own, and its \
                                 build release has not been looked up. Refresh the version \
                                 list"
                            ),
                            (None, _) => {
                                format!("llama.cpp {tag} publishes no build for {os}-{arch}")
                            }
                        });
                    return vec![GitHubRelease {
                        unavailable_reason: Some(reason),
                        install_availability: Some(crate::models::InstallAvailability::Unavailable),
                        assets: Vec::new(),
                        archive_size: None,
                        total_size: None,
                        ..release.clone()
                    }];
                };
                build_variants
                    .iter()
                    .map(|variant| {
                        let suffix = variant
                            .tag_name
                            .strip_prefix(build.tag_name.as_str())
                            .unwrap_or_default();
                        let label = variant
                            .name
                            .strip_prefix(build.tag_name.as_str())
                            .unwrap_or_default();
                        GitHubRelease {
                            tag_name: format!("{}{suffix}", release.tag_name),
                            name: format!("{}{label}", release.tag_name),
                            published_at: release.published_at.clone(),
                            body: release.body.clone(),
                            prerelease: release.prerelease,
                            html_url: release.html_url.clone(),
                            target_commitish: release.target_commitish.clone(),
                            asset_release_tag: Some(build.tag_name.clone()),
                            ..variant.clone()
                        }
                    })
                    .collect()
            })
            .collect()
    }

    fn expand_llama_cpp_release_variants_for_platform(
        release: GitHubRelease,
        os: &str,
        arch: &str,
    ) -> Vec<GitHubRelease> {
        // An Intel Mac is offered no build (ADR 0014); the listing says why.
        let Ok(platform) = crate::llama_cpp_distribution::archive_platform(os, arch) else {
            return Vec::new();
        };
        let mut variants = release
            .assets
            .iter()
            .filter_map(|asset| {
                let variant = Self::llama_cpp_asset_variant(asset, os, platform, arch)?;
                Some((variant, asset.clone()))
            })
            .collect::<Vec<_>>();
        variants.sort_by_key(|(variant, _)| variant.sort_order);
        variants
            .into_iter()
            .map(|(variant, asset)| {
                let mut variant_release = release.clone();
                variant_release.tag_name = format!("{}+{}", release.tag_name, variant.id);
                variant_release.name = format!("{} ({})", release.tag_name, variant.label);
                // A Windows CUDA build needs the CUDA runtime DLLs upstream
                // publishes beside it; they install as one set.
                let cudart = crate::llama_cpp_distribution::windows_cudart_asset_name(&asset.name)
                    .and_then(|name| release.assets.iter().find(|other| other.name == name));
                let total = asset.size + cudart.map_or(0, |cudart| cudart.size);
                variant_release.assets = std::iter::once(asset.clone())
                    .chain(cudart.cloned())
                    .collect();
                variant_release.archive_size = Some(total);
                variant_release.total_size = Some(total);
                variant_release
            })
            .collect()
    }

    fn llama_cpp_asset_variant(
        asset: &GitHubAsset,
        os: &str,
        platform: &str,
        arch: &str,
    ) -> Option<LlamaCppReleaseVariant> {
        let name = asset.name.to_ascii_lowercase();
        if !Self::is_llama_cpp_platform_archive(&name, platform, arch) {
            return None;
        }
        if Self::is_llama_cpp_cpu_asset_name(&name) {
            // Upstream's one macOS arm64 build (`-bin-macos-arm64`) runs on
            // the GPU through Metal; its name carries no flavor.
            if os == "macos" && arch == "arm64" {
                return Some(LlamaCppReleaseVariant::new("metal", "Metal", 0));
            }
            return Some(LlamaCppReleaseVariant::new("cpu", "CPU", 0));
        }
        if name.contains("vulkan") {
            return Some(LlamaCppReleaseVariant::new("vulkan", "Vulkan", 10));
        }
        if name.contains("rocm") {
            return Some(LlamaCppReleaseVariant::new("rocm", "ROCm", 20));
        }
        if name.contains("cuda-13") {
            return Some(LlamaCppReleaseVariant::new("cuda-13", "CUDA 13", 30));
        }
        if name.contains("cuda-12") || name.contains("cudart") {
            return Some(LlamaCppReleaseVariant::new("cuda-12", "CUDA 12", 31));
        }
        if name.contains("hip") && os == "windows" {
            return Some(LlamaCppReleaseVariant::new("hip", "HIP", 40));
        }
        if name.contains("sycl-fp32") {
            return Some(LlamaCppReleaseVariant::new("sycl-fp32", "SYCL FP32", 50));
        }
        if name.contains("sycl-fp16") {
            return Some(LlamaCppReleaseVariant::new("sycl-fp16", "SYCL FP16", 51));
        }
        if name.contains("sycl") {
            return Some(LlamaCppReleaseVariant::new("sycl", "SYCL", 52));
        }
        None
    }

    fn is_llama_cpp_cpu_asset_name(name: &str) -> bool {
        let excluded = [
            "source",
            "cudart",
            "cuda",
            "vulkan",
            "rocm",
            "hip",
            "sycl",
            "metal",
            "kompute",
            "opencl",
            "musl",
            "openvino",
            "openeuler",
            "kleidiai",
        ];
        !excluded.iter().any(|pattern| name.contains(pattern))
    }

    fn is_llama_cpp_platform_archive(name: &str, platform: &str, arch: &str) -> bool {
        name.starts_with("llama-")
            && name.contains("-bin-")
            && name.contains(platform)
            && name.contains(arch)
            && (name.ends_with(".zip") || name.ends_with(".tar.gz") || name.ends_with(".tgz"))
    }

    /// ONNX Runtime releases that export the C API Pumas requests, as one
    /// installable `+cpu`, `+cuda12` or `+cuda13` entry per build this
    /// platform has an archive for.
    ///
    /// Compatibility is derived from each release's version, so new upstream
    /// releases appear without a Pumas change.
    fn onnx_runtime_installable_releases(
        releases: Vec<GitHubRelease>,
        os: &str,
        arch: &str,
    ) -> Vec<GitHubRelease> {
        use crate::onnx_runtime_distribution as distribution;
        releases
            .into_iter()
            .flat_map(|release| {
                let Some(version) = distribution::release_version(&release.tag_name)
                    .filter(distribution::is_compatible_version)
                else {
                    return Vec::new();
                };
                distribution::OnnxRuntimeVariant::ALL
                    .into_iter()
                    .filter_map(|variant| {
                        let asset = distribution::select_variant_archive(
                            &release.assets,
                            &version,
                            variant,
                            os,
                            arch,
                        )?
                        .clone();
                        let mut listed = release.clone();
                        listed.tag_name = format!("{}+{}", release.tag_name, variant.id());
                        listed.name = format!("{} ({})", release.tag_name, variant.label());
                        listed.archive_size = Some(asset.size);
                        listed.total_size = Some(asset.size);
                        listed.assets = vec![asset];
                        Some(listed)
                    })
                    .collect()
            })
            .collect()
    }

    /// Get the latest non-prerelease release.
    pub async fn get_latest_release(
        &self,
        repo: &str,
        force_refresh: bool,
    ) -> Result<Option<GitHubRelease>> {
        let releases: Vec<GitHubRelease> = self.get_releases(repo, force_refresh).await?;
        Ok(releases.into_iter().find(|r| !r.is_prerelease()))
    }

    /// Get a specific release by tag.
    pub async fn get_release_by_tag(
        &self,
        repo: &str,
        tag: &str,
        force_refresh: bool,
    ) -> Result<Option<GitHubRelease>> {
        let releases: Vec<GitHubRelease> = self.get_releases(repo, force_refresh).await?;
        Ok(releases.into_iter().find(|r| r.tag_name == tag))
    }

    /// Resolve one release asset from a fresh GitHub API representation and
    /// require publisher identity and SHA-256 evidence before acquisition.
    /// The established release/cache DTO intentionally remains unchanged.
    pub async fn resolve_release_asset(
        &self,
        repo: &str,
        tag: &str,
        asset_name: &str,
    ) -> std::result::Result<GitHubReleaseAssetSelection, GitHubReleaseAssetResolutionError> {
        let url = build_release_tag_url(&self.api_base, repo, tag)?.to_string();
        let what = format!("{repo} release {tag} asset metadata");
        let headers = self.api_headers();

        // Reading the body is part of each attempt, as for a release page, so
        // metadata whose body stalls is requested again.
        let (result, stats) = retry_async(
            &self.api_retry,
            || async {
                let response = self.http.get_with_headers(&url, &headers).await?;
                let status = response.status();
                if let Some(error) = github_rate_limit_error(&response) {
                    return Err(error);
                }
                if !status.is_success() {
                    return Err(PumasError::GitHubApi {
                        message: format!("GitHub API returned {status}"),
                        status_code: Some(status.as_u16()),
                    });
                }
                read_api_json::<GitHubReleaseAssetResponse>(response, &what, self.stall_timeout)
                    .await
            },
            |error| error.is_retryable(),
        )
        .await;

        if stats.attempts > 1 {
            debug!(
                "GitHub API request for {} took {} attempts",
                what, stats.attempts
            );
        }
        let release = result?;
        if release.tag_name != tag {
            return Err(GitHubReleaseAssetResolutionError::TagMismatch {
                requested: tag.to_string(),
                returned: release.tag_name,
            });
        }

        let mut matching = release
            .assets
            .into_iter()
            .filter(|asset| asset.name == asset_name);
        let asset =
            matching
                .next()
                .ok_or_else(|| GitHubReleaseAssetResolutionError::AssetNotFound {
                    tag: tag.to_string(),
                    asset_name: asset_name.to_string(),
                })?;
        if matching.next().is_some() {
            return Err(GitHubReleaseAssetResolutionError::AmbiguousAsset {
                tag: tag.to_string(),
                asset_name: asset_name.to_string(),
            });
        }

        Ok(select_github_release_asset(
            repo,
            &GitHubReleaseAssetMetadata {
                id: asset.id,
                name: asset.name,
                size: asset.size,
                download_url: asset.download_url,
                digest: asset.digest,
            },
        )?)
    }

    /// Download one small release asset and check it against the SHA-256
    /// GitHub publishes for it, for an asset an install reads before it
    /// chooses what to download (an update feed). An asset larger than
    /// `max_bytes` is refused before and while it is read.
    pub async fn fetch_verified_release_asset(
        &self,
        repo: &str,
        tag: &str,
        asset_name: &str,
        max_bytes: u64,
    ) -> Result<Vec<u8>> {
        let failed = |message: String| PumasError::InstallationFailed { message };
        let selection = self
            .resolve_release_asset(repo, tag, asset_name)
            .await
            .map_err(|error| failed(format!("Could not verify {asset_name} of {tag}: {error}")))?;
        let file = selection
            .manifest()
            .files()
            .first()
            .ok_or_else(|| failed(format!("{asset_name} of {tag} has no file")))?;
        let expected = file
            .expected_sha256()
            .ok_or_else(|| failed(format!("GitHub publishes no SHA-256 for {asset_name}")))?
            .value()
            .to_ascii_lowercase();
        if file.expected_size().is_some_and(|size| size > max_bytes) {
            return Err(failed(format!(
                "{asset_name} of {tag} is larger than the {max_bytes} bytes such a file has"
            )));
        }
        let url = selection.download_url().to_owned();
        let (result, _) = retry_async(
            &self.api_retry,
            || async {
                let mut response = self.http.get_with_headers(&url, &[]).await?;
                let status = response.status();
                if !status.is_success() {
                    return Err(PumasError::Network {
                        message: format!("GitHub returned {status} for {asset_name} of {tag}"),
                        cause: None,
                    });
                }
                let mut body = Vec::new();
                while let Some(chunk) =
                    response
                        .chunk()
                        .await
                        .map_err(|error| PumasError::Network {
                            message: format!("Reading {asset_name} of {tag} failed: {error}"),
                            cause: Some(error_chain(&error)),
                        })?
                {
                    body.extend_from_slice(&chunk);
                    if body.len() as u64 > max_bytes {
                        return Err(failed(format!(
                            "{asset_name} of {tag} is larger than the {max_bytes} bytes such a \
                             file has"
                        )));
                    }
                }
                Ok(body)
            },
            |error| error.is_retryable(),
        )
        .await;
        let body = result?;
        let actual = crate::sha256::Sha256Digest::of(&body).to_string();
        if actual != expected {
            return Err(failed(format!(
                "{asset_name} of {tag} does not match the SHA-256 GitHub publishes for it \
                 ({actual}, expected {expected})"
            )));
        }
        Ok(body)
    }

    /// Get cache status for a repository.
    pub async fn get_cache_status(&self, repo: &str) -> CacheStatus {
        let mut status = self
            .cache
            .get_status_async(repo, self.is_fetching.load(Ordering::SeqCst))
            .await;
        status.refresh_error = self.refresh_error(repo);
        status
    }

    /// Invalidate cache for a repository.
    pub fn invalidate_cache(&self, repo: &str) {
        self.cache.invalidate(repo);
    }

    // Internal methods

    /// Fetch releases from network with request coalescing.
    ///
    /// If a fetch is already in progress for this repo, wait for and return
    /// the same result instead of making a duplicate request.
    async fn fetch_releases_from_network(&self, repo: &str) -> Result<Vec<GitHubRelease>> {
        self.clear_refresh_failure(repo);
        let result = self
            .coalesced_fetch(repo, || self.do_fetch_releases(repo))
            .await;
        if let Err(error) = &result {
            self.refresh_failures
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(repo.to_string(), RecordedRefreshFailure::from_error(error));
        }
        result
    }

    async fn coalesced_fetch<F, Fut>(&self, repo: &str, fetch: F) -> Result<Vec<GitHubRelease>>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Vec<GitHubRelease>>>,
    {
        let cache_key = repo.to_string();
        let tx = loop {
            // Elect the owner while holding the same map lock used for lookup.
            let election = {
                let mut pending = self.pending_fetches.lock().await;
                if pending
                    .get(&cache_key)
                    .is_some_and(|receiver| receiver.has_changed().is_err())
                {
                    pending.remove(&cache_key);
                }
                if let Some(receiver) = pending.get(&cache_key) {
                    Err(receiver.clone())
                } else {
                    let (tx, rx) = watch::channel(None);
                    pending.insert(cache_key.clone(), rx);
                    Ok(tx)
                }
            };
            match election {
                Ok(tx) => break tx,
                Err(mut rx) => {
                    debug!(
                        "Coalescing request for {} - waiting for in-flight fetch",
                        repo
                    );
                    #[cfg(test)]
                    self.follower_joined.notify_one();
                    loop {
                        if let Some(result) = rx.borrow().as_ref() {
                            return result.clone().map_err(FetchFailure::into_error);
                        }
                        if rx.changed().await.is_err() {
                            // The elected owner was cancelled. Retry election.
                            break;
                        }
                    }
                }
            }
        };

        // Acquire fetch lock and do the actual fetch
        let _lock = self.fetch_lock.write().await;
        self.is_fetching.store(true, Ordering::SeqCst);
        let _fetching_reset = FetchingReset(&self.is_fetching);

        let result = fetch().await;

        // Convert result to FetchResult and broadcast
        let fetch_result: FetchResult = result
            .as_ref()
            .map(|r| r.clone())
            .map_err(FetchFailure::from_error);

        // Broadcast the result to any waiting callers
        let _ = tx.send(Some(fetch_result));

        // Clean up the pending entry
        {
            let mut pending = self.pending_fetches.lock().await;
            pending.remove(&cache_key);
        }

        result
    }

    async fn do_fetch_releases(&self, repo: &str) -> Result<Vec<GitHubRelease>> {
        // Whatever an earlier refresh could list is not this one's.
        self.take_partial_listing(repo);
        let mut all_releases = collect_release_pages(
            NetworkConfig::GITHUB_RELEASES_PER_PAGE as usize,
            page_policy(repo),
            |page| self.fetch_release_page(repo, page),
        )
        .await?;
        info!(
            "Fetched {} releases from GitHub for {}",
            all_releases.len(),
            repo
        );
        if repo == AppId::LlamaCpp.github_repo() {
            let completed = self
                .complete_llama_cpp_listing(repo, &mut all_releases)
                .await;
            let mut partial = self
                .partial_listings
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match completed {
                Ok(()) => {
                    partial.remove(repo);
                }
                Err(error) => {
                    partial.insert(repo.to_string(), all_releases);
                    return Err(error);
                }
            }
        }
        Ok(all_releases)
    }

    /// The release the build pointer at `pointer_url` names.
    async fn fetch_build_release(&self, repo: &str, pointer_url: &str) -> Result<GitHubRelease> {
        let response = self.http.get_with_headers(pointer_url, &[]).await?;
        if !response.status().is_success() {
            return Err(PumasError::GitHubApi {
                message: format!("{LLAMA_CPP_BUILD_POINTER} answered {}", response.status()),
                status_code: Some(response.status().as_u16()),
            });
        }
        let body = read_bounded_body(response, LLAMA_CPP_BUILD_POINTER_MAX_BYTES).await?;
        let tag = std::str::from_utf8(&body)
            .ok()
            .map(str::trim)
            .filter(|tag| {
                !tag.is_empty()
                    && tag
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
            })
            .ok_or_else(|| PumasError::GitHubApi {
                message: format!("{LLAMA_CPP_BUILD_POINTER} does not name a release tag"),
                status_code: None,
            })?
            .to_owned();
        self.fetch_release_by_tag(repo, &tag)
            .await?
            .ok_or_else(|| PumasError::GitHubApi {
                message: format!(
                    "{LLAMA_CPP_BUILD_POINTER} names release {tag}, which GitHub does not have"
                ),
                status_code: Some(404),
            })
    }

    async fn fetch_release_page(&self, repo: &str, page: u32) -> Result<Vec<GitHubRelease>> {
        let per_page = NetworkConfig::GITHUB_RELEASES_PER_PAGE;
        let url = format!(
            "{}/repos/{}/releases?per_page={}&page={}",
            self.api_base, repo, per_page, page
        );
        let what = format!("{repo} release list (page {page})");
        let headers = self.api_headers();

        // Reading the body is part of each attempt, so a page whose body
        // stalls is requested again.
        let (result, stats) = retry_async(
            &self.api_retry,
            || async {
                let response = self.http.get_with_headers(&url, &headers).await?;
                self.note_api_budget(response.headers());
                let status = response.status();
                if let Some(error) = github_rate_limit_error(&response) {
                    return Err(error);
                }
                if !status.is_success() {
                    return Err(PumasError::GitHubApi {
                        message: format!("GitHub API returned {}", status),
                        status_code: Some(status.as_u16()),
                    });
                }
                read_api_json(response, &what, self.stall_timeout).await
            },
            |e| e.is_retryable(),
        )
        .await;

        if stats.attempts > 1 {
            debug!(
                "GitHub API request for {} took {} attempts",
                what, stats.attempts
            );
        }
        result
    }
}

// === WebSource trait implementations ===

impl WebSourceId for GitHubClient {
    fn id(&self) -> &'static str {
        "github"
    }

    fn domains(&self) -> &[&'static str] {
        &["api.github.com"]
    }
}

impl CacheStrategy for GitHubClient {
    fn default_ttl(&self) -> Duration {
        NetworkConfig::GITHUB_RELEASES_TTL
    }
}

#[async_trait]
impl WebSource for GitHubClient {
    fn has_cache(&self, key: &str) -> bool {
        self.cache.get_memory(key).is_some() || self.cache.get_disk(key).is_some()
    }

    fn is_cache_fresh(&self, key: &str) -> bool {
        // Memory cache is always fresh (managed by TTL internally)
        if self.cache.get_memory(key).is_some() {
            return true;
        }

        // Check disk cache validity
        self.cache
            .get_disk_entry(key)
            .map(|entry| {
                self.cache.is_entry_fresh(key, &entry) && !may_be_legacy_truncated(key, &entry)
            })
            .unwrap_or(false)
    }

    async fn on_network_restored(&self) {
        debug!("GitHub source: network restored, background refresh may occur");
        // The existing caching logic will handle refresh on next request
    }

    fn on_circuit_open(&self, domain: &str) {
        warn!("GitHub source: circuit breaker opened for {}", domain);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn api_token_applies_only_to_the_github_api_origin() {
        use super::GitHubApiToken;
        let token = Some(std::ffi::OsString::from("  ghs_example123  "));
        let accepted = GitHubApiToken::for_api_base("https://api.github.com/", token.clone())
            .expect("token for the GitHub API");
        assert_eq!(accepted.0.expose(), "ghs_example123");
        assert_eq!(format!("{accepted:?}"), "GitHubApiToken(<redacted>)");
        assert!(GitHubApiToken::for_api_base("http://127.0.0.1:9/api", token).is_none());
        for rejected in ["", "   ", "two words", "line\nbreak"] {
            assert!(
                GitHubApiToken::for_api_base("https://api.github.com", Some(rejected.into()))
                    .is_none(),
                "{rejected:?}"
            );
        }
        assert!(GitHubApiToken::for_api_base("https://api.github.com", None).is_none());
    }

    #[test]
    fn a_recorded_rate_limit_reports_the_wait_that_remains() {
        let failure = RecordedRefreshFailure::from_error(&PumasError::RateLimited {
            service: "api.github.com".into(),
            retry_after_secs: Some(60),
        });
        let at = |elapsed: Duration| {
            failure
                .clone()
                .for_listing_at(None, failure.recorded_at + elapsed)
                .retry_after_secs
        };

        assert_eq!(at(Duration::ZERO), Some(60));
        assert_eq!(at(Duration::from_millis(999)), Some(60));
        assert_eq!(at(Duration::from_secs(45)), Some(15));
        assert_eq!(at(Duration::from_secs(60)), Some(0));
        assert_eq!(at(Duration::from_secs(30 * 60)), Some(0), "saturates");
        // A listing taken at an instant before the failure was recorded does
        // not report more than GitHub asked for.
        let earlier = failure.recorded_at.checked_sub(Duration::from_secs(5));
        if let Some(earlier) = earlier {
            assert_eq!(
                failure
                    .clone()
                    .for_listing_at(None, earlier)
                    .retry_after_secs,
                Some(60)
            );
        }

        let without_hint = RecordedRefreshFailure::from_error(&PumasError::RateLimited {
            service: "api.github.com".into(),
            retry_after_secs: None,
        });
        let listed = without_hint
            .clone()
            .for_listing_at(None, without_hint.recorded_at + Duration::from_secs(10));
        assert!(listed.rate_limited);
        assert_eq!(listed.retry_after_secs, None);
    }

    #[test]
    fn api_headers_carry_the_token_only_when_present() {
        let root = TempDir::new().unwrap();
        let mut client = GitHubClient::with_http(
            HttpClient::new().unwrap(),
            root.path().to_path_buf(),
            Duration::from_secs(60),
            "https://api.github.com".into(),
        );
        assert!(client
            .api_headers()
            .iter()
            .all(|(name, _)| name != "Authorization"));
        client.api_token = Some(super::GitHubApiToken("ghs_example".into()));
        assert!(client
            .api_headers()
            .contains(&("Authorization".into(), "Bearer ghs_example".into())));
    }

    #[test]
    fn the_saved_token_applies_to_the_github_api_only_when_the_variable_is_unset() {
        let _serial = super::SAVED_TOKEN_TESTS.blocking_lock();
        let root = TempDir::new().unwrap();
        let mut client = GitHubClient::with_http(
            HttpClient::new().unwrap(),
            root.path().to_path_buf(),
            Duration::from_secs(60),
            "https://api.github.com".into(),
        );
        super::set_saved_api_token(Some(&"ghp_saved".into()));
        // Not the real-origin client: the saved token never applies.
        assert!(client
            .api_headers()
            .iter()
            .all(|(name, _)| name != "Authorization"));
        client.uses_saved_token = true;
        assert!(client
            .api_headers()
            .contains(&("Authorization".into(), "Bearer ghp_saved".into())));
        // PUMAS_GITHUB_TOKEN wins.
        client.api_token = Some(super::GitHubApiToken("ghs_env".into()));
        assert!(client
            .api_headers()
            .contains(&("Authorization".into(), "Bearer ghs_env".into())));
        client.api_token = None;
        super::set_saved_api_token(Some(&"two words".into()));
        assert!(client
            .api_headers()
            .iter()
            .all(|(name, _)| name != "Authorization"));
        super::set_saved_api_token(None);
        assert!(client
            .api_headers()
            .iter()
            .all(|(name, _)| name != "Authorization"));
        let fixture = GitHubClient::with_loopback_api(
            root.path().to_path_buf(),
            Duration::from_secs(60),
            "http://127.0.0.1:9".into(),
        )
        .unwrap();
        assert!(!fixture.uses_saved_token);
    }

    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
    use tempfile::TempDir;

    #[test]
    fn fixture_api_seam_accepts_only_literal_loopback_http() {
        let root = TempDir::new().unwrap();
        for endpoint in ["http://127.0.0.1:1234/api", "https://[::1]:1234/api"] {
            assert!(GitHubClient::with_loopback_api(
                root.path().into(),
                Duration::from_secs(1),
                endpoint.into()
            )
            .is_ok());
        }
        for endpoint in [
            "http://localhost:1234",
            "http://192.0.2.1",
            "https://github.com",
            "file:///tmp/api",
            "ftp://127.0.0.1",
            "http://user@127.0.0.1",
            "http://127.0.0.1?token=x",
            "http://127.0.0.1#api",
        ] {
            assert!(
                GitHubClient::with_loopback_api(
                    root.path().into(),
                    Duration::from_secs(1),
                    endpoint.into()
                )
                .is_err(),
                "{endpoint}"
            );
        }
    }

    #[tokio::test]
    async fn coalesced_callers_share_one_owner_and_rate_limit_details() {
        let (client, _root) = create_test_client();
        let client = Arc::new(client);
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let calls = Arc::new(AtomicUsize::new(0));
        let start_barrier = Arc::new(tokio::sync::Barrier::new(3));
        let mut callers = Vec::new();
        for _ in 0..2 {
            let client = client.clone();
            let started = started.clone();
            let release = release.clone();
            let calls = calls.clone();
            let start_barrier = start_barrier.clone();
            callers.push(tokio::spawn(async move {
                start_barrier.wait().await;
                client
                    .coalesced_fetch("pytorch/pytorch", move || async move {
                        calls.fetch_add(1, AtomicOrdering::SeqCst);
                        started.notify_one();
                        release.notified().await;
                        Err(PumasError::RateLimited {
                            service: "GitHub".into(),
                            retry_after_secs: Some(37),
                        })
                    })
                    .await
            }));
        }
        start_barrier.wait().await;
        tokio::time::timeout(Duration::from_secs(2), started.notified())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), client.follower_joined.notified())
            .await
            .unwrap();
        release.notify_one();

        for caller in callers {
            let result = caller.await.unwrap();
            assert!(matches!(
                result,
                Err(PumasError::RateLimited {
                    service,
                    retry_after_secs: Some(37),
                }) if service == "GitHub"
            ));
        }
        assert_eq!(calls.load(AtomicOrdering::SeqCst), 1);
    }

    #[tokio::test]
    async fn cancelled_fetch_owner_allows_waiter_to_take_over() {
        let (client, _root) = create_test_client();
        let client = Arc::new(client);
        let started = Arc::new(Notify::new());
        let owner = {
            let client = client.clone();
            let started = started.clone();
            tokio::spawn(async move {
                client
                    .coalesced_fetch("pytorch/pytorch", move || async move {
                        started.notify_one();
                        std::future::pending::<Result<Vec<GitHubRelease>>>().await
                    })
                    .await
            })
        };
        tokio::time::timeout(Duration::from_secs(2), started.notified())
            .await
            .unwrap();
        let waiter = {
            let client = client.clone();
            tokio::spawn(async move {
                client
                    .coalesced_fetch("pytorch/pytorch", || async {
                        Ok(vec![github_release(vec![])])
                    })
                    .await
            })
        };
        tokio::time::timeout(Duration::from_secs(2), client.follower_joined.notified())
            .await
            .unwrap();
        owner.abort();
        let releases = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(releases.len(), 1);
        assert!(!client.is_fetching.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn closed_completed_pending_channel_does_not_satisfy_new_fetch() {
        let (client, _root) = create_test_client();
        let mut old_release = github_release(vec![]);
        old_release.tag_name = "old".into();
        for stale in [
            Ok(vec![old_release]),
            Err(FetchFailure::RateLimited {
                service: "GitHub".into(),
                retry_after_secs: Some(99),
            }),
        ] {
            let (tx, rx) = watch::channel(Some(stale));
            let prior_waiter = rx.clone();
            client
                .pending_fetches
                .lock()
                .await
                .insert("pytorch/pytorch".into(), rx);
            drop(tx);

            let calls = Arc::new(AtomicUsize::new(0));
            let calls_for_fetch = calls.clone();
            let releases = tokio::time::timeout(
                Duration::from_secs(2),
                client.coalesced_fetch("pytorch/pytorch", move || async move {
                    calls_for_fetch.fetch_add(1, AtomicOrdering::SeqCst);
                    let mut release = github_release(vec![]);
                    release.tag_name = "new".into();
                    Ok(vec![release])
                }),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(calls.load(AtomicOrdering::SeqCst), 1);
            assert_eq!(releases[0].tag_name, "new");
            assert!(prior_waiter.borrow().is_some());
        }
    }

    #[test]
    fn coalesced_github_api_status_survives_projection() {
        let error = PumasError::GitHubApi {
            message: "GitHub API returned 503".into(),
            status_code: Some(503),
        };
        assert!(matches!(
            FetchFailure::from_error(&error).into_error(),
            PumasError::GitHubApi {
                status_code: Some(503),
                ..
            }
        ));
    }

    #[tokio::test]
    async fn release_pagination_continues_past_page_ten_and_stops_on_short_page() {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let releases =
            collect_release_pages(100, page_policy(AppId::Torch.github_repo()), |page| {
                let seen = seen.clone();
                async move {
                    seen.lock().unwrap().push(page);
                    let count = if page <= 11 { 100 } else { 1 };
                    Ok((0..count)
                        .map(|index| {
                            let mut release = github_release(vec![]);
                            release.tag_name = format!("v{page}.{index}.0");
                            release
                        })
                        .collect())
                }
            })
            .await
            .unwrap();

        assert_eq!(releases.len(), 1101);
        assert_eq!(releases.last().unwrap().tag_name, "v12.0.0");
        assert_eq!(*seen.lock().unwrap(), (1..=12).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn release_pagination_returns_error_instead_of_partial_listing() {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let result = collect_release_pages(1, page_policy(AppId::Torch.github_repo()), |page| {
            let seen = seen.clone();
            async move {
                seen.lock().unwrap().push(page);
                if page == 11 {
                    return Err(PumasError::RateLimited {
                        service: "GitHub".into(),
                        retry_after_secs: Some(60),
                    });
                }
                Ok(vec![github_release(vec![])])
            }
        })
        .await;

        assert!(matches!(result, Err(PumasError::RateLimited { .. })));
        assert_eq!(*seen.lock().unwrap(), (1..=11).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn non_torch_listing_keeps_first_page_budget() {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let releases = collect_release_pages(1, page_policy("ggml-org/llama.cpp"), |page| {
            let seen = seen.clone();
            async move {
                seen.lock().unwrap().push(page);
                Ok(vec![github_release(vec![])])
            }
        })
        .await
        .unwrap();
        assert_eq!(releases.len(), 1);
        assert_eq!(*seen.lock().unwrap(), vec![1]);
    }

    #[tokio::test]
    async fn torch_page_budget_fails_without_partial_listing() {
        let budget = collect_release_pages(1, page_policy(AppId::Torch.github_repo()), |_| async {
            Ok(vec![github_release(vec![])])
        })
        .await;
        let error = budget.unwrap_err();
        assert!(matches!(&error, PumasError::GitHubApi { .. }));
        assert!(error.to_string().contains("page budget"));
    }

    #[tokio::test]
    async fn marked_legacy_cap_sizes_are_reused_offline() {
        for size in [100, 1000] {
            let (client, _root) = create_test_client();
            let repo = AppId::Torch.github_repo();
            let releases = vec![github_release(vec![]); size];
            client.cache.set_disk(repo, &releases).unwrap();
            let entry = client.cache.get_disk_entry(repo).unwrap();
            assert!(entry.listing_complete);
            assert!(!may_be_legacy_truncated(repo, &entry));
            let cached = client.get_releases(repo, false).await.unwrap();
            assert_eq!(cached.len(), size);
            assert!(client.cache.get_memory(repo).is_some());
        }
    }

    #[tokio::test]
    async fn old_unmarked_legacy_cap_sizes_require_refresh() {
        for size in [100, 1000] {
            let (client, _root) = create_test_client();
            let repo = AppId::Torch.github_repo();
            let snapshot = GitHubReleasesCache {
                last_fetched: Utc::now().to_rfc3339(),
                ttl: 3600,
                releases: vec![github_release(vec![]); size],
            };
            let path = client.cache.disk_cache_path(repo);
            std::fs::write(&path, serde_json::to_vec(&snapshot).unwrap()).unwrap();
            let entry = client.cache.get_disk_entry(repo).unwrap();
            assert!(!entry.listing_complete);
            assert!(may_be_legacy_truncated(repo, &entry));
            assert!(!client.get_cache_status(repo).await.is_valid);
        }
    }

    #[tokio::test]
    async fn listing_returns_a_stale_cache_at_once_and_refreshes_it_in_the_background() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let root = TempDir::new().unwrap();
        let client = Arc::new(
            GitHubClient::with_config(
                root.path().to_path_buf(),
                Duration::from_secs(1),
                format!("http://{address}/api"),
            )
            .unwrap(),
        );
        let repo = AppId::Ollama.github_repo();
        let stale = GitHubRelease {
            tag_name: "v0.1.0".into(),
            ..github_release(vec![])
        };
        client.cache.set_disk(repo, &[stale]).unwrap();
        tokio::time::sleep(Duration::from_millis(1100)).await;

        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut chunk = [0_u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let read = stream.read(&mut chunk).await.unwrap();
                assert_ne!(read, 0);
                request.extend_from_slice(&chunk[..read]);
            }
            reply_rx.await.unwrap();
            let body = r#"[{"tag_name":"v0.2.0","name":"v0.2.0","published_at":"2026-01-02T00:00:00Z","html_url":"https://github.com/ollama/ollama/releases/tag/v0.2.0","assets":[]}]"#;
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        });

        // GitHub has not answered, so this can only be the stale cache.
        let listed = tokio::time::timeout(
            Duration::from_secs(5),
            client.get_releases_for_app_listing(AppId::Ollama, false),
        )
        .await
        .expect("a stale cache must not wait for GitHub")
        .unwrap();
        assert_eq!(listed[0].tag_name, "v0.1.0");
        reply_tx.send(()).unwrap();
        server.await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while client.cache.get_memory(repo).is_none() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("background refresh did not complete");
        let refreshed = client
            .get_releases_for_app_listing(AppId::Ollama, false)
            .await
            .unwrap();
        assert_eq!(refreshed[0].tag_name, "v0.2.0");
    }

    fn create_test_client() -> (GitHubClient, TempDir) {
        let temp_dir = TempDir::new().unwrap();
        let client = GitHubClient::new(temp_dir.path().to_path_buf()).unwrap();
        (client, temp_dir)
    }

    #[tokio::test]
    async fn release_asset_resolution_uses_fresh_metadata_and_keeps_ephemeral_url_out_of_manifest()
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let root = TempDir::new().unwrap();
        let client = GitHubClient::with_config(
            root.path().to_path_buf(),
            Duration::from_secs(60),
            format!("http://{address}/api"),
        )
        .unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut chunk = [0_u8; 1024];
            loop {
                let read = stream.read(&mut chunk).await.unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..read]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }

            let body = format!(
                r#"{{"tag_name":"v1.2","assets":[{{"id":42,"name":"server.tar.gz","size":17,"browser_download_url":"https://github.com/org/repo/releases/download/v1.2/server.tar.gz?sig=ephemeral","digest":"sha256:{}"}}]}}"#,
                "a".repeat(64)
            );
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            String::from_utf8(request).unwrap()
        });

        let selection = client
            .resolve_release_asset("org/repo", "v1.2", "server.tar.gz")
            .await
            .unwrap();
        let request = server.await.unwrap();

        assert!(request.starts_with("GET /api/repos/org/repo/releases/tags/v1.2 HTTP/1.1"));
        assert_eq!(selection.manifest().source().source_id(), "org/repo");
        assert_eq!(selection.manifest().files()[0].source_key(), "42");
        assert_eq!(selection.manifest().files()[0].expected_size(), Some(17));
        assert!(selection.download_url().contains("sig=ephemeral"));
        assert!(!serde_json::to_string(selection.manifest())
            .unwrap()
            .contains("ephemeral"));
    }

    #[test]
    fn release_asset_resolution_encodes_tag_as_one_path_segment() {
        let url = build_release_tag_url(
            "https://api.github.com",
            "ggml-org/llama.cpp",
            "release/candidate",
        )
        .unwrap();
        assert!(url
            .as_str()
            .ends_with("/repos/ggml-org/llama.cpp/releases/tags/release%2Fcandidate"));
        assert!(matches!(
            build_release_tag_url("https://api.github.com", "owner/repo/extra", "v1"),
            Err(GitHubReleaseAssetResolutionError::InvalidRepository)
        ));
    }

    #[test]
    fn test_releases_cache_disk() {
        let temp_dir = TempDir::new().unwrap();
        let cache = ReleasesCache::new(temp_dir.path().to_path_buf(), Duration::from_secs(3600));

        let releases = vec![GitHubRelease {
            tag_name: "v1.0.0".to_string(),
            name: "Release 1.0.0".to_string(),
            published_at: "2024-01-01T00:00:00Z".to_string(),
            body: None,
            tarball_url: None,
            zipball_url: None,
            prerelease: false,
            assets: vec![],
            html_url: "https://github.com/test/repo/releases/v1.0.0".to_string(),
            total_size: None,
            archive_size: None,
            dependencies_size: None,
            unavailable_reason: None,
            install_availability: None,
            target_commitish: None,
            asset_release_tag: None,
        }];

        // Save to disk
        cache.set_disk("test/repo", &releases).unwrap();

        // Read back
        let cached = cache.get_disk("test/repo").unwrap();
        assert_eq!(cached.releases.len(), 1);
        assert_eq!(cached.releases[0].tag_name, "v1.0.0");
        assert!(cache.is_disk_cache_valid(&cached));
    }

    #[test]
    fn test_releases_cache_memory() {
        let temp_dir = TempDir::new().unwrap();
        let cache = ReleasesCache::new(temp_dir.path().to_path_buf(), Duration::from_secs(3600));

        let releases = vec![GitHubRelease {
            tag_name: "v1.0.0".to_string(),
            name: "Release 1.0.0".to_string(),
            published_at: "2024-01-01T00:00:00Z".to_string(),
            body: None,
            tarball_url: None,
            zipball_url: None,
            prerelease: false,
            assets: vec![],
            html_url: "https://github.com/test/repo/releases/v1.0.0".to_string(),
            total_size: None,
            archive_size: None,
            dependencies_size: None,
            unavailable_reason: None,
            install_availability: None,
            target_commitish: None,
            asset_release_tag: None,
        }];

        cache.set_memory("test/repo", releases.clone());
        let cached = cache.get_memory("test/repo").unwrap();
        assert_eq!(cached.len(), 1);
        assert_eq!(cached[0].tag_name, "v1.0.0");
    }

    #[tokio::test]
    async fn test_cache_status() {
        let temp_dir = TempDir::new().unwrap();
        let cache = ReleasesCache::new(temp_dir.path().to_path_buf(), Duration::from_secs(3600));

        // No cache
        let status = cache.get_status_async("test/repo", false).await;
        assert!(!status.has_cache);
        assert!(!status.is_valid);

        // Add cache
        let releases = vec![GitHubRelease {
            tag_name: "v1.0.0".to_string(),
            name: "Release 1.0.0".to_string(),
            published_at: "2024-01-01T00:00:00Z".to_string(),
            body: None,
            tarball_url: None,
            zipball_url: None,
            prerelease: false,
            assets: vec![],
            html_url: "https://github.com/test/repo/releases/v1.0.0".to_string(),
            total_size: None,
            archive_size: None,
            dependencies_size: None,
            unavailable_reason: None,
            install_availability: None,
            target_commitish: None,
            asset_release_tag: None,
        }];
        cache.set_disk("test/repo", &releases).unwrap();

        let status = cache.get_status_async("test/repo", false).await;
        assert!(status.has_cache);
        assert!(status.is_valid);
        assert_eq!(status.releases_count, Some(1));
    }

    #[test]
    fn test_cache_invalidate() {
        let temp_dir = TempDir::new().unwrap();
        let cache = ReleasesCache::new(temp_dir.path().to_path_buf(), Duration::from_secs(3600));

        let releases = vec![GitHubRelease {
            tag_name: "v1.0.0".to_string(),
            name: "Release 1.0.0".to_string(),
            published_at: "2024-01-01T00:00:00Z".to_string(),
            body: None,
            tarball_url: None,
            zipball_url: None,
            prerelease: false,
            assets: vec![],
            html_url: "https://github.com/test/repo/releases/v1.0.0".to_string(),
            total_size: None,
            archive_size: None,
            dependencies_size: None,
            unavailable_reason: None,
            install_availability: None,
            target_commitish: None,
            asset_release_tag: None,
        }];

        cache.set_memory("test/repo", releases.clone());
        cache.set_disk("test/repo", &releases).unwrap();

        cache.invalidate("test/repo");

        assert!(cache.get_memory("test/repo").is_none());
        assert!(cache.get_disk("test/repo").is_none());
    }

    #[test]
    fn onnx_runtime_listing_offers_each_compatible_build_with_a_platform_archive() {
        let release = |tag: &str, assets: Vec<GitHubAsset>| {
            let mut release = github_release(assets);
            release.tag_name = tag.into();
            release.name = tag.into();
            release
        };
        let releases = vec![
            release(
                "v1.25.0",
                vec![
                    github_asset("onnxruntime-linux-x64-gpu-1.25.0.tgz", 9),
                    github_asset("onnxruntime-linux-x64-1.25.0.tgz", 7),
                ],
            ),
            release(
                "v1.24.2",
                vec![github_asset("onnxruntime-win-x64-1.24.2.zip", 5)],
            ),
            release(
                "v1.23.2",
                vec![github_asset("onnxruntime-linux-x64-1.23.2.tgz", 3)],
            ),
        ];

        let listed = GitHubClient::onnx_runtime_installable_releases(releases, "linux", "x86_64");

        let tags: Vec<_> = listed
            .iter()
            .map(|release| release.tag_name.as_str())
            .collect();
        assert_eq!(tags, vec!["v1.25.0+cpu", "v1.25.0+cuda12"]);
        assert_eq!(listed[0].name, "v1.25.0 (CPU)");
        assert_eq!(listed[0].archive_size, Some(7));
        assert_eq!(listed[0].assets.len(), 1);
        assert_eq!(listed[0].assets[0].name, "onnxruntime-linux-x64-1.25.0.tgz");
        assert_eq!(listed[1].name, "v1.25.0 (CUDA 12)");
        assert_eq!(
            listed[1].assets[0].name,
            "onnxruntime-linux-x64-gpu-1.25.0.tgz"
        );
    }

    #[test]
    fn llama_cpp_release_expansion_exposes_cpu_and_gpu_runtime_variants() {
        let release = github_release(vec![
            github_asset("llama-b9082-bin-ubuntu-x64.tar.gz", 1),
            github_asset("llama-b9082-bin-ubuntu-vulkan-x64.tar.gz", 2),
            github_asset("llama-b9082-bin-ubuntu-rocm-7.2-x64.tar.gz", 3),
            github_asset("llama-b9082-bin-ubuntu-sycl-fp32-x64.tar.gz", 4),
            github_asset("llama-b9082-bin-ubuntu-sycl-fp16-x64.tar.gz", 5),
        ]);

        let variants =
            GitHubClient::expand_llama_cpp_release_variants_for_platform(release, "linux", "x64");
        let tags = variants
            .iter()
            .map(|release| release.tag_name.as_str())
            .collect::<Vec<_>>();

        assert_eq!(
            tags,
            vec![
                "b9082+cpu",
                "b9082+vulkan",
                "b9082+rocm",
                "b9082+sycl-fp32",
                "b9082+sycl-fp16",
            ]
        );
        assert_eq!(variants[1].archive_size, Some(2));
        assert_eq!(
            variants[1].assets[0].name,
            "llama-b9082-bin-ubuntu-vulkan-x64.tar.gz"
        );
    }

    /// The Windows and macOS archives of upstream's b12994 release, as named
    /// on 2026-12-04.
    #[test]
    fn llama_cpp_windows_and_macos_listings_follow_upstream_archive_names() {
        let release = || {
            github_release(
                [
                    "cudart-llama-bin-win-cuda-12.4-x64.zip",
                    "cudart-llama-bin-win-cuda-13.5-arm64.zip",
                    "cudart-llama-bin-win-cuda-13.5-x64.zip",
                    "llama-b12994-bin-linux-arm64-snapdragon.tar.gz",
                    "llama-b12994-bin-macos-arm64.tar.gz",
                    "llama-b12994-bin-macos-x64.tar.gz",
                    "llama-b12994-bin-win-cpu-arm64.zip",
                    "llama-b12994-bin-win-cpu-x64.zip",
                    "llama-b12994-bin-win-cuda-12.4-x64.zip",
                    "llama-b12994-bin-win-cuda-13.5-arm64.zip",
                    "llama-b12994-bin-win-cuda-13.5-x64.zip",
                    "llama-b12994-bin-win-opencl-adreno-arm64.zip",
                    "llama-b12994-bin-win-openvino-2026.5-x64.zip",
                    "llama-b12994-bin-win-rocm-10.0-x64.zip",
                    "llama-b12994-bin-win-sycl-x64.zip",
                    "llama-b12994-bin-win-vulkan-arm64.zip",
                    "llama-b12994-bin-win-vulkan-x64.zip",
                    "llama-b12994-ui.tar.gz",
                ]
                .into_iter()
                .enumerate()
                .map(|(index, name)| github_asset(name, index as u64 + 1))
                .collect(),
            )
        };
        let listed = |os: &str, arch: &str| {
            GitHubClient::expand_llama_cpp_release_variants_for_platform(release(), os, arch)
                .into_iter()
                .map(|variant| {
                    (
                        variant.tag_name.replace("b9082", "b"),
                        variant.name.replace("b9082", "b"),
                        variant
                            .assets
                            .iter()
                            .map(|asset| asset.name.clone())
                            .collect::<Vec<_>>(),
                    )
                })
                .collect::<Vec<_>>()
        };
        let windows = listed("windows", "x64");
        let tags = windows
            .iter()
            .map(|(tag, _, _)| tag.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            tags,
            [
                "b+cpu",
                "b+vulkan",
                "b+rocm",
                "b+cuda-13",
                "b+cuda-12",
                "b+sycl"
            ]
        );
        let cuda_12 = &windows[4].2;
        assert_eq!(
            cuda_12,
            &[
                "llama-b12994-bin-win-cuda-12.4-x64.zip",
                "cudart-llama-bin-win-cuda-12.4-x64.zip"
            ]
        );
        assert_eq!(windows[0].2, ["llama-b12994-bin-win-cpu-x64.zip"]);

        // The one macOS arm64 build runs on Metal.
        assert_eq!(
            listed("macos", "arm64"),
            [(
                "b+metal".to_string(),
                "b (Metal)".to_string(),
                vec!["llama-b12994-bin-macos-arm64.tar.gz".to_string()]
            )]
        );
        // An Intel Mac is offered no build, not even upstream's macos-x64.
        assert_eq!(listed("macos", "x64"), []);
        let intel_mac =
            GitHubClient::expand_llama_cpp_releases_for_platform(vec![release()], "macos", "x64");
        assert_eq!(intel_mac.len(), 1);
        assert!(intel_mac[0].assets.is_empty());
        assert_eq!(
            intel_mac[0].unavailable_reason.as_deref(),
            Some(crate::platform::INTEL_MAC_RUNTIME_REFUSAL)
        );

        // Windows on ARM keeps its builds.
        let windows_arm = listed("windows", "arm64");
        assert_eq!(
            windows_arm
                .iter()
                .map(|(tag, _, assets)| (tag.as_str(), assets.clone()))
                .collect::<Vec<_>>(),
            [
                (
                    "b+cpu",
                    vec!["llama-b12994-bin-win-cpu-arm64.zip".to_string()]
                ),
                (
                    "b+vulkan",
                    vec!["llama-b12994-bin-win-vulkan-arm64.zip".to_string()]
                ),
                (
                    "b+cuda-13",
                    vec![
                        "llama-b12994-bin-win-cuda-13.5-arm64.zip".to_string(),
                        "cudart-llama-bin-win-cuda-13.5-arm64.zip".to_string()
                    ]
                ),
            ]
        );
        // Linux on ARM: upstream's one arm64 archive here is a Snapdragon
        // build, which is not an Ubuntu build, so nothing is listed, as before.
        assert_eq!(listed("linux", "arm64"), []);
    }

    #[test]
    fn llama_cpp_release_expansion_ignores_other_platform_assets() {
        let release = github_release(vec![
            github_asset("llama-b9082-bin-ubuntu-x64.tar.gz", 1),
            github_asset("llama-b9082-bin-win-vulkan-x64.zip", 2),
        ]);

        let variants =
            GitHubClient::expand_llama_cpp_release_variants_for_platform(release, "linux", "x64");

        assert_eq!(variants.len(), 1);
        assert_eq!(variants[0].tag_name, "b9082+cpu");
    }

    #[test]
    fn a_stable_release_lists_the_builds_of_its_paired_build_release() {
        let release = |tag: &str, prerelease: bool, assets| GitHubRelease {
            tag_name: tag.into(),
            name: tag.into(),
            prerelease,
            body: Some(format!("{tag} notes")),
            html_url: format!("https://github.com/ggml-org/llama.cpp/releases/tag/{tag}"),
            ..github_release(assets)
        };
        let paired = |tag: &str, build: &str| GitHubRelease {
            asset_release_tag: Some(build.into()),
            ..release(tag, false, vec![github_asset("nightly-tag.txt", 7)])
        };
        let builds = |tag: &str| {
            vec![
                github_asset(&format!("llama-{tag}-bin-ubuntu-x64.tar.gz"), 1),
                github_asset(&format!("llama-{tag}-bin-ubuntu-cuda-12.8-x64.tar.gz"), 2),
            ]
        };
        let releases = vec![
            // Listed first, as GitHub lists it; it publishes only a pointer,
            // and fetching the listing paired it with b12977.
            paired("v1.1.1", "b12977"),
            release("b12978", true, builds("b12978")),
            release("b12977", true, builds("b12977")),
            // Fetching the listing could not pair it, and said why.
            GitHubRelease {
                unavailable_reason: Some("its pointer could not be read".into()),
                ..release("v1.0.0", false, vec![github_asset("nightly-tag.txt", 7)])
            },
            // Paired with a build that has nothing for this platform.
            paired("v0.9.0", "b12110"),
            release(
                "b12110",
                true,
                vec![github_asset("llama-b12110-bin-win-cpu-x64.zip", 3)],
            ),
            // Paired with a build that is not listed.
            paired("v0.8.0", "b11960"),
            // A pointer that was never followed (a listing fetched before
            // pairing), and a release with nothing for this platform.
            release("v0.7.0", false, vec![github_asset("nightly-tag.txt", 7)]),
            release("v0.6.0", false, Vec::new()),
        ];

        let listed = GitHubClient::expand_llama_cpp_releases_for_platform(releases, "linux", "x64");

        let tags: Vec<&str> = listed.iter().map(|r| r.tag_name.as_str()).collect();
        assert_eq!(
            tags,
            [
                "v1.1.1+cpu",
                "v1.1.1+cuda-12",
                "b12978+cpu",
                "b12978+cuda-12",
                "b12977+cpu",
                "b12977+cuda-12",
                "v1.0.0",
                "v0.9.0",
                "b12110",
                "v0.8.0",
                "v0.7.0",
                "v0.6.0"
            ]
        );
        // A release that installs nothing here is listed with no assets and
        // the reason.
        let reason = |tag: &str| {
            let release = listed.iter().find(|r| r.tag_name == tag).unwrap();
            assert!(release.assets.is_empty(), "{tag} lists no assets");
            assert_eq!(
                release.install_availability,
                Some(crate::models::InstallAvailability::Unavailable)
            );
            release.unavailable_reason.clone().unwrap()
        };
        assert_eq!(reason("v1.0.0"), "its pointer could not be read");
        assert!(
            reason("v0.9.0").contains("b12110, which publishes no build for linux-x64"),
            "{}",
            reason("v0.9.0")
        );
        assert!(
            reason("v0.8.0").contains("b11960, which is not in the version list"),
            "{}",
            reason("v0.8.0")
        );
        assert!(
            reason("v0.7.0").contains("has not been looked up"),
            "{}",
            reason("v0.7.0")
        );
        assert!(
            reason("v0.6.0").contains("publishes no build for linux-x64"),
            "{}",
            reason("v0.6.0")
        );

        let cuda = &listed[1];
        assert_eq!(cuda.name, "v1.1.1 (CUDA 12)");
        assert_eq!(cuda.asset_release_tag.as_deref(), Some("b12977"));
        assert_eq!(cuda.asset_release(), "b12977");
        assert!(!cuda.prerelease);
        assert_eq!(cuda.body.as_deref(), Some("v1.1.1 notes"));
        assert_eq!(
            cuda.assets
                .iter()
                .map(|asset| asset.name.as_str())
                .collect::<Vec<_>>(),
            ["llama-b12977-bin-ubuntu-cuda-12.8-x64.tar.gz"]
        );
        // A build release installs its own assets.
        assert_eq!(listed[5].asset_release(), "b12977");
        assert_eq!(listed[5].asset_release_tag, None);
    }

    #[test]
    fn a_windows_cuda_variant_carries_its_cuda_runtime_archive() {
        let release = github_release(vec![
            github_asset("cudart-llama-bin-win-cuda-12.4-x64.zip", 20),
            github_asset("cudart-llama-bin-win-cuda-13.5-x64.zip", 30),
            github_asset("cudart-llama-b9082-bin-ubuntu-cuda-12.8-x64.tar.gz", 40),
            github_asset("llama-b9082-bin-win-cuda-12.4-x64.zip", 2),
            github_asset("llama-b9082-bin-win-cuda-13.5-x64.zip", 3),
            github_asset("llama-b9082-bin-win-vulkan-x64.zip", 4),
            github_asset("llama-b9082-bin-ubuntu-cuda-12.8-x64.tar.gz", 5),
        ]);

        let windows = GitHubClient::expand_llama_cpp_release_variants_for_platform(
            release.clone(),
            "windows",
            "x64",
        );
        let names = |tag: &str| -> Vec<String> {
            windows
                .iter()
                .find(|variant| variant.tag_name == tag)
                .unwrap_or_else(|| panic!("{tag} is listed"))
                .assets
                .iter()
                .map(|asset| asset.name.clone())
                .collect()
        };
        assert_eq!(
            names("b9082+cuda-12"),
            [
                "llama-b9082-bin-win-cuda-12.4-x64.zip",
                "cudart-llama-bin-win-cuda-12.4-x64.zip"
            ]
        );
        assert_eq!(
            names("b9082+cuda-13"),
            [
                "llama-b9082-bin-win-cuda-13.5-x64.zip",
                "cudart-llama-bin-win-cuda-13.5-x64.zip"
            ]
        );
        assert_eq!(
            names("b9082+vulkan"),
            ["llama-b9082-bin-win-vulkan-x64.zip"]
        );
        let cuda12 = windows
            .iter()
            .find(|variant| variant.tag_name == "b9082+cuda-12")
            .unwrap();
        assert_eq!(cuda12.total_size, Some(22));

        // Linux CUDA builds take NVIDIA's CUDA wheels instead of upstream's
        // library archive, so the variant is the build archive alone.
        let linux =
            GitHubClient::expand_llama_cpp_release_variants_for_platform(release, "linux", "x64");
        let cuda = linux
            .iter()
            .find(|variant| variant.tag_name == "b9082+cuda-12")
            .unwrap();
        assert_eq!(cuda.assets.len(), 1);
        assert_eq!(
            cuda.assets[0].name,
            "llama-b9082-bin-ubuntu-cuda-12.8-x64.tar.gz"
        );
    }

    fn github_asset(name: &str, size: u64) -> GitHubAsset {
        GitHubAsset {
            name: name.to_string(),
            size,
            download_url: format!("https://example.invalid/{name}"),
            content_type: None,
        }
    }

    #[test]
    fn ollama_listing_records_why_a_release_has_no_host_archive() {
        let mut releases = vec![
            github_release(vec![github_asset("ollama-darwin", 7)]),
            github_release(vec![github_asset("ollama-darwin.tgz", 9)]),
            github_release(vec![github_asset("Ollama.dmg", 5)]),
        ];
        releases[2].unavailable_reason = Some("set earlier".to_string());
        GitHubClient::populate_ollama_archive_sizes_for(&mut releases, "macos", "aarch64");

        let reason = releases[0].unavailable_reason.as_deref().unwrap();
        assert!(reason.contains("publishes no server archive"), "{reason}");
        assert_eq!(releases[0].archive_size, None);
        assert_eq!(releases[1].unavailable_reason, None);
        assert_eq!(releases[1].archive_size, Some(9));
        assert_eq!(
            releases[2].unavailable_reason.as_deref(),
            Some("set earlier")
        );
    }

    fn github_release(assets: Vec<GitHubAsset>) -> GitHubRelease {
        GitHubRelease {
            tag_name: "b9082".to_string(),
            name: "b9082".to_string(),
            published_at: "2026-01-01T00:00:00Z".to_string(),
            body: None,
            tarball_url: None,
            zipball_url: None,
            prerelease: false,
            assets,
            html_url: "https://github.com/ggml-org/llama.cpp/releases/tag/b9082".to_string(),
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
    async fn test_client_creation() {
        let (client, _temp) = create_test_client();
        let status = client.get_cache_status("test/repo").await;
        assert!(!status.has_cache);
        assert!(!status.is_fetching);
    }
}

#[cfg(test)]
#[path = "github_slow_network_tests.rs"]
mod slow_network_tests;

#[cfg(test)]
mod loopback_artifact_fixture_tests {
    use super::*;

    #[test]
    fn acquisition_integration_fixture_artifacts_require_exact_loopback_origin() {
        let temp = tempfile::tempdir().unwrap();
        let client = GitHubClient::with_loopback_api(
            temp.path().into(),
            Duration::from_secs(1),
            "http://127.0.0.1:12345".into(),
        )
        .unwrap();
        assert!(client
            .loopback_fixture_http_client("http://127.0.0.1:12345/archive")
            .unwrap()
            .is_some());
        for source in [
            "http://127.0.0.1:12346/archive",
            "https://example.com/archive",
            "http://localhost:12345/archive",
            "http://127.0.0.1:12345/archive?token=x",
            "http://user:synthetic@127.0.0.1:12345/archive",
        ] {
            assert!(
                client.loopback_fixture_http_client(source).is_err(),
                "{source}"
            );
        }
        let ordinary = GitHubClient::new(temp.path().into()).unwrap();
        assert!(ordinary
            .loopback_fixture_http_client("https://example.com/archive")
            .unwrap()
            .is_none());
    }
}
