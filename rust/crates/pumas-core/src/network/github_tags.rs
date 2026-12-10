//! llama.cpp stable releases found by tag, and the build release each one
//! installs.
//!
//! llama.cpp publishes about ten build releases a day (`b13146`), flagged as
//! pre-releases, and a stable release (`v1.1.1`) about once a week. A release
//! page holds 100 releases, about one week, so the listed page carries one
//! stable release at most. The stable releases are the repository's `v` tags:
//! one request lists all of them, and each one that is not on the listed page
//! is fetched by its tag.
//!
//! A stable release publishes no binaries, only [`LLAMA_CPP_BUILD_POINTER`]
//! naming the build release made from the same commit. That commit is the
//! commit the release's tag points at. It is not the release's
//! `target_commitish`: for a tag that already existed when the release was
//! published, GitHub keeps whatever target the publisher passed (v1.1.0 says
//! `074f1f3`, its tag and its build b12774 are `1715275`).
//!
//! What a published tag points at and what its release publishes do not
//! change, so each lookup is kept on disk ([`TagMemo`]) and reused while the
//! tag still points at the same object. After the first listing, a refresh
//! costs the release page, the tag list, and a lookup for each tag that has
//! no release (GitHub could publish one later).

use super::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

/// The tags of llama.cpp's stable releases start with this.
pub(super) const LLAMA_CPP_STABLE_TAG_PREFIX: &str = "v";

/// A tag, as `git/matching-refs` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TagRef {
    pub(super) name: String,
    /// The object the tag points at: a tag object for an annotated tag, or
    /// the commit itself for a lightweight one.
    pub(super) object: String,
    pub(super) annotated: bool,
}

#[derive(Deserialize)]
struct GitRefRecord {
    #[serde(rename = "ref")]
    reference: String,
    object: GitObjectRecord,
}

#[derive(Deserialize)]
struct GitObjectRecord {
    sha: String,
    #[serde(rename = "type")]
    kind: String,
}

/// An annotated tag object (`git/tags/{sha}`).
#[derive(Deserialize)]
struct GitTagRecord {
    object: GitObjectRecord,
}

impl TagRef {
    /// The tag a ref record names, or `None` (with the reason logged) for a
    /// record that is not a tag of a commit.
    fn from_record(record: GitRefRecord) -> Option<Self> {
        let name = record.reference.strip_prefix("refs/tags/")?;
        if name.is_empty() || !is_commit_sha(&record.object.sha) {
            warn!(
                "Ignoring tag ref {} -> {}: not a tag of a git object",
                record.reference, record.object.sha
            );
            return None;
        }
        let annotated = match record.object.kind.as_str() {
            "tag" => true,
            "commit" => false,
            other => {
                warn!("Ignoring tag {name}: it points at a {other}, not a commit or a tag object");
                return None;
            }
        };
        Some(Self {
            name: name.to_owned(),
            object: record.object.sha,
            annotated,
        })
    }
}

/// What earlier listings found for each tag. Disposable: GitHub is the
/// source, and an unreadable memo is rebuilt from it.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct TagMemo {
    #[serde(default)]
    tags: BTreeMap<String, TagMemoEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TagMemoEntry {
    /// The object the tag pointed at. The entry applies only while the tag
    /// still points at it.
    object: String,
    /// The commit the tag points at.
    #[serde(default)]
    commit: Option<String>,
    /// The tag's release, when it was fetched by tag because it was not on
    /// the listed page.
    #[serde(default)]
    release: Option<GitHubRelease>,
    /// The build release the tag's release installs, when it was fetched
    /// through the release's build pointer.
    #[serde(default)]
    build: Option<GitHubRelease>,
}

impl TagMemo {
    async fn load(path: &Path) -> Self {
        match fs::read(path).await {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                warn!(
                    "Ignoring unreadable tag memo {}: {error}; it is rebuilt from GitHub",
                    path.display()
                );
                Self::default()
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(error) => {
                warn!(
                    "Could not read tag memo {}: {error}; it is rebuilt from GitHub",
                    path.display()
                );
                Self::default()
            }
        }
    }

    /// Write the memo whole: to a temporary file, then renamed over the old
    /// one. A memo that cannot be written only costs lookups next time.
    async fn save(&self, path: &Path) {
        let result = async {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).await?;
            }
            let staged = path.with_extension("json.part");
            fs::write(&staged, serde_json::to_vec_pretty(self)?).await?;
            fs::rename(&staged, path).await
        }
        .await;
        if let Err(error) = result {
            warn!("Could not write tag memo {}: {error}", path.display());
        }
    }

    /// The entry for `tag` if the tag still points at the same object.
    fn current(&self, tag: &TagRef) -> Option<&TagMemoEntry> {
        self.tags
            .get(&tag.name)
            .filter(|entry| entry.object == tag.object)
    }
}

/// How a llama.cpp release with a build pointer installs.
enum Pairing {
    /// With the listed build release of this tag.
    Listed(String),
    /// With this build release, which was not listed.
    Added(Box<GitHubRelease>),
    /// It does not install, for this reason.
    Unpaired(String),
}

/// A pairing, with what its lookups found about the tag, if anything.
type PairOutcome = (Pairing, Option<(TagRef, Found)>);

/// What one lookup found about a tag, kept for the next listing.
#[derive(Default)]
struct Found {
    commit: Option<String>,
    release: Option<GitHubRelease>,
    build: Option<GitHubRelease>,
}

impl TagMemo {
    /// Keep what a lookup found about `tag`.
    fn record(&mut self, tag: &TagRef, found: Found) {
        let entry = self
            .tags
            .entry(tag.name.clone())
            .or_insert_with(|| TagMemoEntry {
                object: tag.object.clone(),
                commit: None,
                release: None,
                build: None,
            });
        entry.commit = found.commit.or(entry.commit.take());
        entry.release = found.release.or(entry.release.take());
        entry.build = found.build.or(entry.build.take());
    }
}

/// One listing's tag lookups, reusing what earlier listings found.
struct TagLookups<'a> {
    client: &'a GitHubClient,
    repo: &'a str,
    prior: TagMemo,
}

impl TagLookups<'_> {
    /// The release published for `tag`, or `None` when the tag has none.
    async fn release(&self, tag: &TagRef) -> Result<Option<GitHubRelease>> {
        if let Some(release) = self
            .prior
            .current(tag)
            .and_then(|entry| entry.release.clone())
        {
            return Ok(Some(release));
        }
        let release = self
            .client
            .fetch_release_by_tag(self.repo, &tag.name)
            .await?;
        if release.is_none() {
            debug!("{} tag {} has no release", self.repo, tag.name);
        }
        Ok(release)
    }

    /// The commit `tag` points at.
    async fn commit(&self, tag: &TagRef) -> Result<String> {
        match self
            .prior
            .current(tag)
            .and_then(|entry| entry.commit.clone())
        {
            Some(commit) => Ok(commit),
            None if !tag.annotated => Ok(tag.object.clone()),
            None => self.client.fetch_tag_commit(self.repo, tag).await,
        }
    }

    /// How `release`, which publishes a build pointer, installs: with the
    /// build release made from the commit its tag points at. `listed` is
    /// the listing so far. Also returns the tag and what was found about it.
    async fn pair(
        &self,
        release: &GitHubRelease,
        tag: Option<&TagRef>,
        listed: &[GitHubRelease],
    ) -> Result<PairOutcome> {
        let name = &release.tag_name;
        let tag = match tag {
            Some(tag) => tag.clone(),
            None => match self.client.fetch_tag_ref(self.repo, name).await? {
                Some(tag) => tag,
                None => {
                    let reason = format!(
                        "llama.cpp {name} publishes no binaries of its own, and GitHub lists \
                         no tag {name}, so the commit of its build release is unknown. \
                         Install a build release"
                    );
                    return Ok((Pairing::Unpaired(reason), None));
                }
            },
        };
        let commit = match self.commit(&tag).await {
            Ok(commit) => commit,
            Err(error @ PumasError::RateLimited { .. }) => return Err(error),
            Err(error) => {
                let reason = format!(
                    "llama.cpp {name} publishes no binaries of its own, and the commit its tag \
                     points at could not be read from GitHub ({error}). Refresh the version \
                     list, or install a build release"
                );
                return Ok((Pairing::Unpaired(reason), None));
            }
        };
        let made_from_commit = |build: &GitHubRelease| {
            build.tag_name != *name
                && build.target_commitish.as_deref() == Some(commit.as_str())
                && !publishes_build_pointer(build)
        };
        let mut found = Found {
            commit: Some(commit.clone()),
            ..Found::default()
        };
        if let Some(build) = listed.iter().find(|build| made_from_commit(build)) {
            return Ok((Pairing::Listed(build.tag_name.clone()), Some((tag, found))));
        }
        let memoized = self
            .prior
            .current(&tag)
            .and_then(|entry| entry.build.clone())
            .filter(|build| made_from_commit(build));
        if let Some(build) = memoized {
            found.build = Some(build.clone());
            return Ok((Pairing::Added(Box::new(build)), Some((tag, found))));
        }
        let Some(pointer) = release
            .assets
            .iter()
            .find(|asset| asset.name == LLAMA_CPP_BUILD_POINTER)
        else {
            let reason = format!("llama.cpp {name} publishes no {LLAMA_CPP_BUILD_POINTER}");
            return Ok((Pairing::Unpaired(reason), Some((tag, found))));
        };
        let build = match self
            .client
            .fetch_build_release(self.repo, &pointer.download_url)
            .await
        {
            Ok(build) => build,
            Err(error @ PumasError::RateLimited { .. }) => return Err(error),
            Err(error) => {
                let reason = format!(
                    "llama.cpp {name} publishes no binaries of its own; they are in the build \
                     release its {LLAMA_CPP_BUILD_POINTER} names, which could not be read from \
                     GitHub ({error}). Refresh the version list, or install a build release"
                );
                return Ok((Pairing::Unpaired(reason), Some((tag, found))));
            }
        };
        if !made_from_commit(&build) {
            let reason = format!(
                "llama.cpp {name} names build release {} in its {LLAMA_CPP_BUILD_POINTER}, but \
                 that release was made from commit {}, not from {} that the {name} tag points \
                 at. Install a build release",
                build.tag_name,
                short_commit(build.target_commitish.as_deref().unwrap_or("none")),
                short_commit(&commit),
            );
            return Ok((Pairing::Unpaired(reason), Some((tag, found))));
        }
        found.build = Some(build.clone());
        Ok((Pairing::Added(Box::new(build)), Some((tag, found))))
    }
}

fn short_commit(commit: &str) -> &str {
    &commit[..commit.len().min(12)]
}

/// Whether a release publishes the pointer to its build release instead of
/// binaries.
pub(super) fn publishes_build_pointer(release: &GitHubRelease) -> bool {
    release
        .assets
        .iter()
        .any(|asset| asset.name == LLAMA_CPP_BUILD_POINTER)
}

impl GitHubClient {
    fn tag_memo_path(&self, repo: &str) -> PathBuf {
        self.cache
            .cache_dir
            .join(format!("github-tags-{}.json", repo.replace('/', "-")))
    }

    /// Complete a llama.cpp listing of the release page `releases`: add
    /// every stable release not on it, and give each release that publishes
    /// a build pointer the build release it installs
    /// ([`GitHubRelease::asset_release_tag`]), adding that release when it is
    /// not listed, or the reason it does not install.
    ///
    /// A failure to list the tags or to fetch a stable release fails the
    /// listing, since without them it would silently lack releases. A build
    /// pointer that cannot be followed leaves its release listed with the
    /// reason, except when GitHub's rate limit refuses it, which fails the
    /// listing too. What was found is kept for the next listing either way.
    pub(super) async fn complete_llama_cpp_listing(
        &self,
        repo: &str,
        releases: &mut Vec<GitHubRelease>,
    ) -> Result<()> {
        let path = self.tag_memo_path(repo);
        let lookups = TagLookups {
            client: self,
            repo,
            prior: TagMemo::load(&path).await,
        };
        let mut found = TagMemo::default();
        let result = Self::complete_listing_with(&lookups, &mut found, releases).await;
        found.save(&path).await;
        result
    }

    async fn complete_listing_with(
        lookups: &TagLookups<'_>,
        found: &mut TagMemo,
        releases: &mut Vec<GitHubRelease>,
    ) -> Result<()> {
        use futures::stream::{self, StreamExt};
        let concurrency = NetworkConfig::GITHUB_API_REQUEST_CONCURRENCY;
        let tags = lookups
            .client
            .fetch_tag_refs(lookups.repo, LLAMA_CPP_STABLE_TAG_PREFIX)
            .await?;

        // The stable releases that are not on the page.
        // The lookups are built before they are streamed: closures that
        // borrow into a stream's items make the listing future not `Send`.
        let lookups_by_tag: Vec<_> = tags
            .iter()
            .filter(|tag| !releases.iter().any(|release| release.tag_name == tag.name))
            .map(|tag| async move { (tag, lookups.release(tag).await) })
            .collect();
        let fetched: Vec<(&TagRef, Result<Option<GitHubRelease>>)> = stream::iter(lookups_by_tag)
            .buffered(concurrency)
            .collect()
            .await;
        let mut failure = None;
        let mut stable = Vec::new();
        for (tag, result) in fetched {
            match result {
                Ok(Some(release)) => {
                    found.record(
                        tag,
                        Found {
                            release: Some(release.clone()),
                            ..Found::default()
                        },
                    );
                    stable.push(release);
                }
                Ok(None) => {}
                Err(error) => failure = failure.or(Some(error)),
            }
        }
        if let Some(error) = failure {
            return Err(error);
        }
        // Newest first, after the page, as GitHub lists releases.
        stable.sort_by(|a, b| b.published_at.cmp(&a.published_at));
        releases.extend(stable);

        let tags_by_name: HashMap<&str, &TagRef> =
            tags.iter().map(|tag| (tag.name.as_str(), tag)).collect();
        let listed: &[GitHubRelease] = releases;
        let pairing_lookups: Vec<_> = listed
            .iter()
            .enumerate()
            .filter(|(_, release)| publishes_build_pointer(release))
            .map(|(index, release)| {
                let tag = tags_by_name.get(release.tag_name.as_str()).copied();
                async move { (index, lookups.pair(release, tag, listed).await) }
            })
            .collect();
        let pairings: Vec<(usize, Result<PairOutcome>)> = stream::iter(pairing_lookups)
            .buffered(concurrency)
            .collect()
            .await;
        let mut added: Vec<GitHubRelease> = Vec::new();
        for (index, result) in pairings {
            let pairing = match result {
                Ok((pairing, tag_found)) => {
                    if let Some((tag, tag_found)) = tag_found {
                        found.record(&tag, tag_found);
                    }
                    pairing
                }
                Err(error) => {
                    failure = failure.or(Some(error));
                    continue;
                }
            };
            match pairing {
                Pairing::Listed(build) => releases[index].asset_release_tag = Some(build),
                Pairing::Added(build) => {
                    releases[index].asset_release_tag = Some(build.tag_name.clone());
                    // Two stable releases of one commit share its build.
                    if !added.iter().any(|other| other.tag_name == build.tag_name) {
                        added.push(*build);
                    }
                }
                Pairing::Unpaired(reason) => {
                    warn!("{reason}");
                    releases[index].unavailable_reason = Some(reason);
                }
            }
        }
        if let Some(error) = failure {
            return Err(error);
        }
        releases.extend(added);
        Ok(())
    }

    /// GET a GitHub API resource as JSON, or `None` when GitHub answers 404.
    async fn get_api_json<T: serde::de::DeserializeOwned>(
        &self,
        url: &str,
        what: &str,
    ) -> Result<Option<T>> {
        let headers = self.api_headers();
        let (result, stats) = retry_async(
            &self.api_retry,
            || async {
                let response = self.http.get_with_headers(url, &headers).await?;
                let status = response.status();
                if status == StatusCode::NOT_FOUND {
                    return Ok(None);
                }
                if let Some(error) = github_rate_limit_error(&response) {
                    return Err(error);
                }
                if !status.is_success() {
                    return Err(PumasError::GitHubApi {
                        message: format!("GitHub API returned {status} for the {what}"),
                        status_code: Some(status.as_u16()),
                    });
                }
                read_api_json(response, what, self.stall_timeout)
                    .await
                    .map(Some)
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
        result
    }

    /// The repository's tags whose names start with `prefix`, in one request.
    pub(super) async fn fetch_tag_refs(&self, repo: &str, prefix: &str) -> Result<Vec<TagRef>> {
        let url = api_url(
            &self.api_base,
            repo,
            &["git", "matching-refs", "tags", prefix],
        )?;
        let what = format!("{repo} tags starting with {prefix:?}");
        // GitHub answers an empty list, not 404, when no tag matches.
        let records: Vec<GitRefRecord> =
            self.get_api_json(&url, &what)
                .await?
                .ok_or_else(|| PumasError::GitHubApi {
                    message: format!("GitHub found no repository {repo} when listing its tags"),
                    status_code: Some(404),
                })?;
        Ok(records
            .into_iter()
            .filter_map(TagRef::from_record)
            .collect())
    }

    /// The tag named `name`, or `None` when the repository has no such tag.
    async fn fetch_tag_ref(&self, repo: &str, name: &str) -> Result<Option<TagRef>> {
        let url = api_url(&self.api_base, repo, &["git", "ref", "tags", name])?;
        let record: Option<GitRefRecord> = self
            .get_api_json(&url, &format!("{repo} tag {name}"))
            .await?;
        Ok(record.and_then(TagRef::from_record))
    }

    /// The commit an annotated tag points at.
    async fn fetch_tag_commit(&self, repo: &str, tag: &TagRef) -> Result<String> {
        let url = api_url(&self.api_base, repo, &["git", "tags", &tag.object])?;
        let what = format!("{repo} tag object of {}", tag.name);
        let record: GitTagRecord =
            self.get_api_json(&url, &what)
                .await?
                .ok_or_else(|| PumasError::GitHubApi {
                    message: format!("GitHub found no {what}"),
                    status_code: Some(404),
                })?;
        if record.object.kind != "commit" || !is_commit_sha(&record.object.sha) {
            return Err(PumasError::GitHubApi {
                message: format!(
                    "tag {} points at a {} {}, not a commit",
                    tag.name, record.object.kind, record.object.sha
                ),
                status_code: None,
            });
        }
        Ok(record.object.sha)
    }

    /// The release published for `tag`, or `None` when the tag has none.
    pub(super) async fn fetch_release_by_tag(
        &self,
        repo: &str,
        tag: &str,
    ) -> Result<Option<GitHubRelease>> {
        let url = build_release_tag_url(&self.api_base, repo, tag)
            .map_err(|error| PumasError::GitHubApi {
                message: error.to_string(),
                status_code: None,
            })?
            .to_string();
        self.get_api_json(&url, &format!("{repo} release {tag}"))
            .await
    }
}

/// `{api_base}/repos/{repo}/{segments…}`, each segment encoded as one path
/// segment.
fn api_url(api_base: &str, repo: &str, segments: &[&str]) -> Result<String> {
    let invalid = |message: String| PumasError::GitHubApi {
        message,
        status_code: None,
    };
    let mut url = Url::parse(api_base)
        .map_err(|error| invalid(format!("invalid GitHub API base {api_base}: {error}")))?;
    {
        let mut path = url
            .path_segments_mut()
            .map_err(|_| invalid(format!("GitHub API base {api_base} cannot take a path")))?;
        path.pop_if_empty().push("repos");
        for part in repo.split('/') {
            path.push(part);
        }
        for segment in segments {
            path.push(segment);
        }
    }
    Ok(url.into())
}

#[cfg(test)]
#[path = "github_tags_tests.rs"]
mod tests;
