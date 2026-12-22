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
//! Only tags named as stable versions (`v1.1.0`, not `v1.0.0-b12359-b1b770d`)
//! are looked up, newest version first.
//!
//! Each lookup is kept on disk ([`TagMemo`]) and reused while the tag still
//! points at the same object: the commit it points at does not change. A
//! tag's release, the finding that it has none, and its build release are
//! looked up again after [`NetworkConfig::GITHUB_TAG_RELEASE_RECHECK`], since
//! GitHub can publish, change or delete them; each tag comes due at its own
//! time within a second such interval, so the rechecks spread over the day's
//! refreshes. After the first listing, a refresh costs the release page and
//! the tag list, and a few rechecks.
//!
//! A first listing costs about three requests per stable release. When
//! GitHub's rate limit refuses one, no further request is made; the listing
//! holds what was found, and the next refresh continues from there.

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
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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
    /// The tag's release as last fetched by tag, because it was not on the
    /// listed page. `None` with `release_checked_at` set: GitHub had no
    /// release for the tag.
    #[serde(default)]
    release: Option<GitHubRelease>,
    /// When the tag's release was last looked up, in seconds since the Unix
    /// epoch. The lookup is reused for
    /// [`NetworkConfig::GITHUB_TAG_RELEASE_RECHECK`], then made again: GitHub
    /// can publish a release for the tag later, or change or delete one.
    #[serde(default)]
    release_checked_at: Option<u64>,
    /// The build release the tag's release installs, found through its build
    /// pointer and checked to be made from `commit`. A commit has one build
    /// release, so it is kept while the tag points at the same object, and
    /// fetched again by its tag on the same schedule as `release`.
    #[serde(default)]
    build: Option<GitHubRelease>,
    /// When `build` was last fetched, in seconds since the Unix epoch.
    #[serde(default)]
    build_checked_at: Option<u64>,
    /// Why the tag's release does not install, when its build pointer led
    /// to a finding a lookup would repeat: it names a release GitHub does
    /// not have, or a build release of another commit. Reused on the same
    /// schedule as `release`; a failure that may pass is never kept.
    #[serde(default)]
    unpaired: Option<String>,
    /// When `unpaired` was found, in seconds since the Unix epoch.
    #[serde(default)]
    unpaired_checked_at: Option<u64>,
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
        // A staging file of its own, so two clients saving at once never
        // write into one file.
        static SAVES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let staged = path.with_extension(format!(
            "json.{}-{}.part",
            std::process::id(),
            SAVES.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let result = async {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).await?;
            }
            fs::write(&staged, serde_json::to_vec_pretty(self)?).await?;
            fs::rename(&staged, path).await
        }
        .await;
        if let Err(error) = result {
            warn!("Could not write tag memo {}: {error}", path.display());
            let _ = fs::remove_file(&staged).await;
        }
    }

    /// The entry for `tag` if the tag still points at the same object.
    fn current(&self, tag: &TagRef) -> Option<&TagMemoEntry> {
        self.tags
            .get(&tag.name)
            .filter(|entry| entry.object == tag.object)
    }

    /// Drop the entries of tags that are gone or point elsewhere now.
    fn retain_current(&mut self, tags: &[TagRef]) {
        let objects: HashMap<&str, &str> = tags
            .iter()
            .map(|tag| (tag.name.as_str(), tag.object.as_str()))
            .collect();
        self.tags
            .retain(|name, entry| objects.get(name.as_str()) == Some(&entry.object.as_str()));
    }

    /// Keep what a lookup found about `tag`, over what was kept before.
    fn record(&mut self, tag: &TagRef, found: Found) {
        let fresh = || TagMemoEntry {
            object: tag.object.clone(),
            commit: None,
            release: None,
            release_checked_at: None,
            build: None,
            build_checked_at: None,
            unpaired: None,
            unpaired_checked_at: None,
        };
        let entry = self.tags.entry(tag.name.clone()).or_insert_with(fresh);
        if entry.object != tag.object {
            *entry = fresh();
        }
        entry.commit = found.commit.or(entry.commit.take());
        if let Some(lookup) = found.release {
            entry.release = lookup.release;
            entry.release_checked_at = Some(lookup.checked_at);
        }
        if let Some((build, checked_at)) = found.build {
            entry.build = Some(build);
            entry.build_checked_at = Some(checked_at);
            entry.unpaired = None;
            entry.unpaired_checked_at = None;
        }
        if let Some((reason, checked_at)) = found.unpaired {
            entry.build = None;
            entry.build_checked_at = None;
            entry.unpaired = Some(reason);
            entry.unpaired_checked_at = Some(checked_at);
        }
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
    /// GitHub refused a lookup for its rate limit, or the lookup would have
    /// spent requests kept for other listings; the listing fails, and what
    /// was found before is kept.
    Refused,
}

/// A pairing, with what its lookups found about the tag, if anything.
type PairOutcome = (Pairing, Option<(TagRef, Found)>);

/// What one lookup found about a tag, kept for the next listing.
#[derive(Default)]
struct Found {
    commit: Option<String>,
    release: Option<ReleaseLookup>,
    /// The build release, and when it was fetched.
    build: Option<(GitHubRelease, u64)>,
    /// Why the release does not install, and when that was found; only for
    /// a finding a lookup would repeat.
    unpaired: Option<(String, u64)>,
}

/// A tag's release as looked up by its tag (`None`: the tag has none), and
/// when, in seconds since the Unix epoch.
struct ReleaseLookup {
    release: Option<GitHubRelease>,
    checked_at: u64,
}

/// Whether a lookup of `key` made at `checked_at` is reused at `now`: for
/// [`NetworkConfig::GITHUB_TAG_RELEASE_RECHECK`], plus a part of as long
/// again that `key` decides, so a listing's lookups come due at different
/// refreshes instead of all in one.
fn is_recent(checked_at: Option<u64>, key: &str, now: u64) -> bool {
    let recheck = NetworkConfig::GITHUB_TAG_RELEASE_RECHECK.as_secs().max(1);
    let due_after = recheck + spread(key) % recheck;
    checked_at.is_some_and(|at| at <= now && now - at < due_after)
}

/// A stable spread of `key` (FNV-1a), the same in every run.
fn spread(key: &str) -> u64 {
    key.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// The stable version a tag names (`v1.1.0`, `v1.1.0+cuda`), or `None` for a
/// tag that does not name one (`v1.0.0-b12359-b1b770d`, `v1`).
fn stable_tag_version(name: &str) -> Option<semver::Version> {
    semver::Version::parse(name.strip_prefix('v').unwrap_or(name))
        .ok()
        .filter(|version| version.pre.is_empty())
}

/// GitHub's rate-limit refusal: its service and when to retry.
type Refusal = (String, Option<u64>);

/// Who stops the lookups that would spend the requests kept for the other
/// release listings, as the service of the [`PumasError::RateLimited`] a
/// held-back lookup fails with inside a listing. A listing it leaves
/// incomplete fails with [`TagLookups::held_back_reason`] instead: GitHub
/// refused nothing.
const HELD_BACK_BY: &str = "Pumas, keeping the GitHub API requests left before the limit \
                            resets for the other runtimes' version lists";

/// Counts a request as in flight until it is dropped.
struct InFlight<'a>(&'a std::sync::atomic::AtomicU64);

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// One listing's tag lookups, reusing what earlier listings found.
struct TagLookups<'a> {
    client: &'a GitHubClient,
    repo: &'a str,
    prior: TagMemo,
    /// When the listing started, in seconds since the Unix epoch.
    now: u64,
    /// The first rate-limit refusal of the listing. No request is made after
    /// it: GitHub asks clients to stop until the limit lifts.
    refusal: std::sync::Mutex<Option<Refusal>>,
    /// GitHub API requests this listing leaves for the other repositories'
    /// listings: when GitHub reports no more than these left, counting the
    /// requests still in flight, the lookups are held back.
    reserve: u64,
    /// When the reserve first held a lookup back: when to retry.
    held_back: std::sync::Mutex<Option<Option<u64>>>,
    /// Requests made and not yet answered; GitHub's count of the requests
    /// left does not include them.
    in_flight: std::sync::atomic::AtomicU64,
    /// Whether a lookup with nothing found before could not be made, so the
    /// listing is incomplete. A recheck that could not be made reuses what
    /// was found before instead.
    incomplete: std::sync::atomic::AtomicBool,
}

impl<'a> TagLookups<'a> {
    fn new(client: &'a GitHubClient, repo: &'a str, prior: TagMemo, reserve: u64) -> Self {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        Self {
            client,
            repo,
            prior,
            now,
            refusal: std::sync::Mutex::new(None),
            reserve,
            held_back: std::sync::Mutex::new(None),
            in_flight: std::sync::atomic::AtomicU64::new(0),
            incomplete: std::sync::atomic::AtomicBool::new(false),
        }
    }
}

impl TagLookups<'_> {
    fn refused(&self) -> std::sync::MutexGuard<'_, Option<Refusal>> {
        self.refusal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The rate-limit refusal that stopped this listing's requests, if any.
    fn refusal(&self) -> Option<PumasError> {
        let refusal = self.refused().clone();
        refusal.map(|(service, retry_after_secs)| PumasError::RateLimited {
            service,
            retry_after_secs,
        })
    }

    /// The error of a lookup the reserve held back.
    fn held_back_error(retry_after_secs: Option<u64>) -> PumasError {
        PumasError::RateLimited {
            service: HELD_BACK_BY.to_string(),
            retry_after_secs,
        }
    }

    /// Note that a lookup with nothing found before could not be made.
    fn mark_incomplete(&self) {
        self.incomplete
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Why the listing is incomplete, if it is: GitHub's refusal, else the
    /// reserve that held lookups back, which is not a refusal by GitHub.
    fn incomplete_error(&self) -> Option<PumasError> {
        if !self.incomplete.load(std::sync::atomic::Ordering::SeqCst) {
            return None;
        }
        self.refusal().or_else(|| {
            let held_back = *self
                .held_back
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            held_back
                .map(|retry_after_secs| PumasError::Other(self.held_back_reason(retry_after_secs)))
        })
    }

    /// Why the reserve left the listing incomplete, and when it lifts.
    fn held_back_reason(&self, retry_after_secs: Option<u64>) -> String {
        let until = retry_after_secs.map_or_else(String::new, |secs| {
            let minutes = secs.div_ceil(60).max(1);
            let unit = if minutes == 1 { "minute" } else { "minutes" };
            format!(", until GitHub's hourly limit resets in about {minutes} {unit}")
        });
        format!(
            "Pumas held back the rest of the {} version lookups to keep the {} GitHub API \
             requests left for the other runtimes' version lists{until}. Refresh the version \
             list after that, or save a GitHub token in Pumas (or set {}) to raise the limit",
            self.repo,
            self.reserve,
            super::GITHUB_API_TOKEN_ENV,
        )
    }

    /// Make a GitHub request, unless GitHub has refused one for its rate
    /// limit during this listing, or it would spend requests kept for the
    /// other listings ([`TagLookups::reserve`]).
    async fn request<T>(&self, request: impl std::future::Future<Output = Result<T>>) -> Result<T> {
        self.request_within(request, self.reserve).await
    }

    /// The listing's own request for the tag list, like the release page:
    /// held back only by a refusal, not by the reserve.
    async fn request_tag_list<T>(
        &self,
        request: impl std::future::Future<Output = Result<T>>,
    ) -> Result<T> {
        self.request_within(request, 0).await
    }

    async fn request_within<T>(
        &self,
        request: impl std::future::Future<Output = Result<T>>,
        reserve: u64,
    ) -> Result<T> {
        if let Some(refusal) = self.refusal() {
            return Err(refusal);
        }
        // No await between the check and the count: the lookups run
        // concurrently on one task, so each sees the others' requests.
        let in_flight = self.in_flight.load(std::sync::atomic::Ordering::SeqCst);
        if let Some(budget) = self.client.api_budget().filter(|_| reserve > 0) {
            if budget.remaining.saturating_sub(in_flight) <= reserve {
                let retry_after_secs = budget.reset_at.map(|reset| reset.saturating_sub(self.now));
                let mut held_back = self
                    .held_back
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if held_back.is_none() {
                    warn!(
                        "Holding back the {} tag lookups with {} GitHub API requests left \
                         before the rate limit resets ({in_flight} in flight), kept for the \
                         other release listings ({reserve} needed)",
                        self.repo, budget.remaining
                    );
                    *held_back = Some(retry_after_secs);
                }
                return Err(Self::held_back_error(retry_after_secs));
            }
        }
        self.in_flight
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let counted = InFlight(&self.in_flight);
        let result = request.await;
        drop(counted);
        if let Err(PumasError::RateLimited {
            service,
            retry_after_secs,
        }) = &result
        {
            self.refused()
                .get_or_insert_with(|| (service.clone(), *retry_after_secs));
        }
        result
    }

    /// The release published for `tag`, as looked up recently ([`is_recent`]),
    /// else from GitHub; as looked up last when a rate limit stops the
    /// recheck, so it stays due.
    async fn release(&self, tag: &TagRef) -> Result<ReleaseLookup> {
        if let Some(entry) = self.prior.current(tag) {
            if let Some(checked_at) = entry
                .release_checked_at
                .filter(|_| is_recent(entry.release_checked_at, &tag.name, self.now))
            {
                return Ok(ReleaseLookup {
                    release: entry.release.clone(),
                    checked_at,
                });
            }
        }
        let release = match self
            .request(self.client.fetch_release_by_tag(self.repo, &tag.name))
            .await
        {
            Ok(release) => release,
            Err(error @ PumasError::RateLimited { .. }) => {
                let last = self.prior.current(tag).and_then(|entry| {
                    let checked_at = entry.release_checked_at?;
                    Some(ReleaseLookup {
                        release: entry.release.clone(),
                        checked_at,
                    })
                });
                return last.ok_or(error);
            }
            Err(error) => return Err(error),
        };
        if release.is_none() {
            debug!("{} tag {} has no release", self.repo, tag.name);
        }
        Ok(ReleaseLookup {
            release,
            checked_at: self.now,
        })
    }

    /// The last lookup of `tag`'s release, however long ago, if it was ever
    /// looked up: `Some(None)` when the tag had no release.
    fn last_release_lookup(&self, tag: &TagRef) -> Option<Option<GitHubRelease>> {
        self.prior
            .current(tag)
            .filter(|entry| entry.release_checked_at.is_some())
            .map(|entry| entry.release.clone())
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
            None => {
                self.request(self.client.fetch_tag_commit(self.repo, tag))
                    .await
            }
        }
    }

    /// The commit the tag `name` points at, or `None` when there is no such
    /// tag.
    async fn tag_commit(&self, name: &str) -> Result<Option<String>> {
        let Some(tag) = self
            .request(self.client.fetch_tag_ref(self.repo, name))
            .await?
        else {
            return Ok(None);
        };
        self.commit(&tag).await.map(Some)
    }

    /// How `release`, which publishes a build pointer, installs: with the
    /// build release made from the commit its tag points at. `listed` is
    /// the listing so far. Also returns the tag and what was found about it.
    /// A rate-limit refusal is [`Pairing::Refused`], keeping what was found
    /// before it; any other failure is the reason the release does not
    /// install.
    async fn pair(
        &self,
        release: &GitHubRelease,
        tag: Option<&TagRef>,
        listed: &[GitHubRelease],
    ) -> PairOutcome {
        let name = &release.tag_name;
        let tag = match tag {
            Some(tag) => tag.clone(),
            None => match self
                .request(self.client.fetch_tag_ref(self.repo, name))
                .await
            {
                Ok(Some(tag)) => tag,
                Ok(None) => {
                    let reason = format!(
                        "llama.cpp {name} publishes no binaries of its own, and GitHub lists \
                         no tag {name}, so the commit of its build release is unknown. \
                         Install a build release"
                    );
                    return (Pairing::Unpaired(reason), None);
                }
                Err(PumasError::RateLimited { .. }) => return (Pairing::Refused, None),
                Err(error) => {
                    let reason = format!(
                        "llama.cpp {name} publishes no binaries of its own, and its tag could \
                         not be read from GitHub ({error}). Refresh the version list, or \
                         install a build release"
                    );
                    return (Pairing::Unpaired(reason), None);
                }
            },
        };
        let commit = match self.commit(&tag).await {
            Ok(commit) => commit,
            Err(PumasError::RateLimited { .. }) => return (Pairing::Refused, None),
            Err(error) => {
                let reason = format!(
                    "llama.cpp {name} publishes no binaries of its own, and the commit its tag \
                     points at could not be read from GitHub ({error}). Refresh the version \
                     list, or install a build release"
                );
                return (Pairing::Unpaired(reason), None);
            }
        };
        let is_build =
            |build: &GitHubRelease| build.tag_name != *name && !publishes_build_pointer(build);
        let made_from_commit = |build: &GitHubRelease| {
            is_build(build) && build.target_commitish.as_deref() == Some(commit.as_str())
        };
        let pairing = |build: &GitHubRelease| {
            if listed.iter().any(|other| other.tag_name == build.tag_name) {
                Pairing::Listed(build.tag_name.clone())
            } else {
                Pairing::Added(Box::new(build.clone()))
            }
        };
        let mut found = Found {
            commit: Some(commit.clone()),
            ..Found::default()
        };
        if let Some(build) = listed.iter().find(|build| made_from_commit(build)) {
            return (Pairing::Listed(build.tag_name.clone()), Some((tag, found)));
        }
        // A build found earlier was checked against the commit then; its
        // assets are fetched again on the recheck schedule.
        let memoized = self.prior.current(&tag).and_then(|entry| {
            let build = entry.build.clone().filter(|build| is_build(build))?;
            Some((build, entry.build_checked_at))
        });
        if let Some((build, checked_at)) = memoized {
            let key = format!("{}#{}", tag.name, build.tag_name);
            if is_recent(checked_at, &key, self.now) {
                return (pairing(&build), Some((tag, found)));
            }
            match self
                .request(self.client.fetch_release_by_tag(self.repo, &build.tag_name))
                .await
            {
                Ok(Some(current)) if is_build(&current) => {
                    let paired = pairing(&current);
                    found.build = Some((current, self.now));
                    return (paired, Some((tag, found)));
                }
                // Gone, or no longer a build: the pointer decides again.
                Ok(_) => {}
                // Listed as found before, and still due.
                Err(PumasError::RateLimited { .. }) => {
                    return (pairing(&build), Some((tag, found)));
                }
                Err(error) => {
                    warn!(
                        "Could not fetch llama.cpp build release {} again, listing it as last \
                         fetched: {error}",
                        build.tag_name
                    );
                    return (pairing(&build), Some((tag, found)));
                }
            }
        }
        // A finding a lookup would repeat is reused on the recheck schedule,
        // and when a rate limit stops its recheck, which then stays due.
        let prior_unpaired = self.prior.current(&tag).and_then(|entry| {
            let reason = entry.unpaired.clone()?;
            let key = format!("{}#unpaired", tag.name);
            Some((reason, is_recent(entry.unpaired_checked_at, &key, self.now)))
        });
        if let Some((reason, true)) = &prior_unpaired {
            return (Pairing::Unpaired(reason.clone()), Some((tag, found)));
        }
        let stopped = |tag: TagRef, found: Found| match &prior_unpaired {
            Some((reason, _)) => (Pairing::Unpaired(reason.clone()), Some((tag, found))),
            None => (Pairing::Refused, Some((tag, found))),
        };
        let Some(pointer) = release
            .assets
            .iter()
            .find(|asset| asset.name == LLAMA_CPP_BUILD_POINTER)
        else {
            let reason = format!("llama.cpp {name} publishes no {LLAMA_CPP_BUILD_POINTER}");
            return (Pairing::Unpaired(reason), Some((tag, found)));
        };
        let build = match self
            .request(
                self.client
                    .fetch_build_release(self.repo, &pointer.download_url),
            )
            .await
        {
            Ok(build) => build,
            Err(PumasError::RateLimited { .. }) => return stopped(tag, found),
            Err(error) => {
                let reason = format!(
                    "llama.cpp {name} publishes no binaries of its own; they are in the build \
                     release its {LLAMA_CPP_BUILD_POINTER} names, which could not be read from \
                     GitHub ({error}). Install the build release made from commit {}, which \
                     the {name} tag points at, or refresh the version list",
                    short_commit(&commit),
                );
                // A release GitHub does not have stays missing; a failure
                // that may pass is looked up again next time.
                if matches!(
                    error,
                    PumasError::GitHubApi {
                        status_code: Some(404),
                        ..
                    }
                ) {
                    found.unpaired = Some((reason.clone(), self.now));
                }
                return (Pairing::Unpaired(reason), Some((tag, found)));
            }
        };
        // The build's `target_commitish` can name a branch, or a commit other
        // than its tag's; the build's own tag then decides.
        let build_commit = if made_from_commit(&build) {
            Some(commit.clone())
        } else if is_build(&build) {
            match self.tag_commit(&build.tag_name).await {
                Ok(Some(tag_commit)) => Some(tag_commit),
                Ok(None) => build.target_commitish.clone(),
                Err(PumasError::RateLimited { .. }) => return stopped(tag, found),
                Err(error) => {
                    warn!(
                        "Could not read the commit of llama.cpp build tag {}: {error}",
                        build.tag_name
                    );
                    build.target_commitish.clone()
                }
            }
        } else {
            build.target_commitish.clone()
        };
        if !is_build(&build) || build_commit.as_deref() != Some(commit.as_str()) {
            let reason = format!(
                "llama.cpp {name} names build release {} in its {LLAMA_CPP_BUILD_POINTER}, but \
                 that release was made from commit {}, not from {} that the {name} tag points \
                 at. Install a build release",
                build.tag_name,
                short_commit(build_commit.as_deref().unwrap_or("none")),
                short_commit(&commit),
            );
            found.unpaired = Some((reason.clone(), self.now));
            return (Pairing::Unpaired(reason), Some((tag, found)));
        }
        let paired = pairing(&build);
        found.build = Some((build, self.now));
        (paired, Some((tag, found)))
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

/// The GitHub API requests the listing of `repo` takes to refresh before the
/// rate limit resets at `reset_at`: none while its stored `entry` is `fresh`
/// past the reset; else its release pages, one more for a listing that is
/// complete only after a short page; one page for a listing not yet made.
fn refresh_cost(
    repo: &str,
    entry: Option<&StoredReleasesCache>,
    fresh: bool,
    reset_at: Option<u64>,
    now: u64,
) -> u64 {
    let Some(entry) = entry else {
        return 1;
    };
    let expires_at = DateTime::parse_from_rfc3339(&entry.snapshot.last_fetched)
        .ok()
        .and_then(|fetched| u64::try_from(fetched.timestamp()).ok())
        .map(|fetched| fetched + entry.snapshot.ttl);
    let fresh_past_reset = match (reset_at, expires_at) {
        (Some(reset), Some(expires)) => expires > reset,
        (None, Some(expires)) => expires > now,
        (_, None) => false,
    };
    if fresh && fresh_past_reset {
        return 0;
    }
    let policy = page_policy(repo);
    let per_page = NetworkConfig::GITHUB_RELEASES_PER_PAGE as usize;
    let listed = entry.snapshot.releases.len();
    let pages = if policy.require_complete {
        listed / per_page + 1
    } else {
        listed.div_ceil(per_page).max(1)
    };
    (pages as u64).min(u64::from(policy.max_pages))
}

/// The stable release of `tag`, which could not be fetched, listed with the
/// reason.
fn unreadable_release(repo: &str, tag: &str, error: &PumasError) -> GitHubRelease {
    GitHubRelease {
        tag_name: tag.to_owned(),
        name: tag.to_owned(),
        published_at: String::new(),
        body: None,
        tarball_url: None,
        zipball_url: None,
        prerelease: false,
        assets: Vec::new(),
        html_url: format!("https://github.com/{repo}/releases/tag/{tag}"),
        total_size: None,
        archive_size: None,
        dependencies_size: None,
        unavailable_reason: Some(format!(
            "llama.cpp {tag} could not be read from GitHub ({error}). Refresh the version list"
        )),
        install_availability: Some(crate::models::InstallAvailability::Unavailable),
        target_commitish: None,
        asset_release_tag: None,
    }
}

impl GitHubClient {
    /// The GitHub API requests to leave for the release listings of the
    /// other managed apps that are due for a refresh before the rate limit
    /// resets ([`refresh_cost`]).
    async fn rate_limit_reserve(&self, repo: &str) -> u64 {
        let reset_at = self.api_budget().and_then(|budget| budget.reset_at);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        let mut reserve = 0;
        for app in AppId::ALL {
            let other = app.github_repo();
            if other == repo || !app.has_version_manager() {
                continue;
            }
            let entry = self.cache.get_disk_entry_async(other).await;
            let fresh = entry
                .as_ref()
                .is_some_and(|entry| self.cache.is_entry_fresh(other, entry));
            reserve += refresh_cost(other, entry.as_ref(), fresh, reset_at, now);
        }
        reserve
    }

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
    /// A failure to list the tags fails the listing, since without them it
    /// would silently lack releases. A stable release that cannot be fetched
    /// is listed as last fetched, else with the reason; a build pointer that
    /// cannot be followed leaves its release listed with the reason. A
    /// rate-limit refusal stops every further request and fails the listing,
    /// which then holds what could be listed without requests. What was
    /// found is kept for the next listing either way, over what earlier
    /// listings found.
    pub(super) async fn complete_llama_cpp_listing(
        &self,
        repo: &str,
        releases: &mut Vec<GitHubRelease>,
    ) -> Result<()> {
        let path = self.tag_memo_path(repo);
        let prior = TagMemo::load(&path).await;
        let mut found = prior.clone();
        let reserve = self.rate_limit_reserve(repo).await;
        let lookups = TagLookups::new(self, repo, prior, reserve);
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
            .request_tag_list(
                lookups
                    .client
                    .fetch_tag_refs(lookups.repo, LLAMA_CPP_STABLE_TAG_PREFIX),
            )
            .await?;
        found.retain_current(&tags);

        // The stable releases that are not on the page, newest version
        // first, so a listing that GitHub's rate limit cuts short holds the
        // newest. A tag not named as a stable version (an alias of a build)
        // is never looked up: no stable release is published under it.
        let mut to_look_up: Vec<(semver::Version, &TagRef)> = tags
            .iter()
            .filter(|tag| !releases.iter().any(|release| release.tag_name == tag.name))
            .filter_map(|tag| Some((stable_tag_version(&tag.name)?, tag)))
            .collect();
        to_look_up.sort_by(|a, b| b.0.cmp(&a.0));
        // The lookups are built before they are streamed: closures that
        // borrow into a stream's items make the listing future not `Send`.
        let lookups_by_tag: Vec<_> = to_look_up
            .into_iter()
            .map(|(_, tag)| async move { (tag, lookups.release(tag).await) })
            .collect();
        let fetched: Vec<(&TagRef, Result<ReleaseLookup>)> = stream::iter(lookups_by_tag)
            .buffered(concurrency)
            .collect()
            .await;
        let mut stable = Vec::new();
        for (tag, result) in fetched {
            match result {
                Ok(lookup) => {
                    stable.extend(lookup.release.clone());
                    found.record(
                        tag,
                        Found {
                            release: Some(lookup),
                            ..Found::default()
                        },
                    );
                }
                // Never looked up before (a recheck reuses the last lookup):
                // fails the listing below.
                Err(PumasError::RateLimited { .. }) => lookups.mark_incomplete(),
                // One release GitHub cannot serve does not hold back the
                // others: it is listed as last fetched, else with the reason.
                Err(error) => {
                    warn!(
                        "Could not fetch the {} release of tag {}: {error}",
                        lookups.repo, tag.name
                    );
                    match lookups.last_release_lookup(tag) {
                        Some(last) => stable.extend(last),
                        None => stable.push(unreadable_release(lookups.repo, &tag.name, &error)),
                    }
                }
            }
        }
        // Newest first, after the page, as GitHub lists releases. After a
        // refusal the listing goes on without requests, so it holds what is
        // known, for when nothing else can be listed.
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
        let pairings: Vec<(usize, PairOutcome)> = stream::iter(pairing_lookups)
            .buffered(concurrency)
            .collect()
            .await;
        let mut added: Vec<GitHubRelease> = Vec::new();
        for (index, (pairing, tag_found)) in pairings {
            if let Some((tag, tag_found)) = tag_found {
                found.record(&tag, tag_found);
            }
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
                // Fails the listing below.
                Pairing::Refused => lookups.mark_incomplete(),
            }
        }
        releases.extend(added);
        match lookups.incomplete_error() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// GET a GitHub API resource as JSON, or `None` when GitHub answers 404.
    async fn get_api_json<T: serde::de::DeserializeOwned>(
        &self,
        url: &str,
        what: &str,
    ) -> Result<Option<T>> {
        Ok(self.get_api_page(url, what).await?.map(|(value, _)| value))
    }

    /// As [`Self::get_api_json`], with the next page GitHub's `Link` header
    /// names, if any.
    async fn get_api_page<T: serde::de::DeserializeOwned>(
        &self,
        url: &str,
        what: &str,
    ) -> Result<Option<(T, Option<String>)>> {
        let headers = self.api_headers();
        let (result, stats) = retry_async(
            &self.api_retry,
            || async {
                let response = self.http.get_with_headers(url, &headers).await?;
                self.note_api_budget(response.headers());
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
                let next = next_page_url(response.headers(), &self.api_base);
                read_api_json(response, what, self.stall_timeout)
                    .await
                    .map(|value| Some((value, next)))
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

    /// The repository's tags whose names start with `prefix`: one request,
    /// and one for each further page GitHub's `Link` header names.
    pub(super) async fn fetch_tag_refs(&self, repo: &str, prefix: &str) -> Result<Vec<TagRef>> {
        let url = api_url(
            &self.api_base,
            repo,
            &["git", "matching-refs", "tags", prefix],
        )?;
        let what = format!("{repo} tags starting with {prefix:?}");
        let mut records: Vec<GitRefRecord> = Vec::new();
        let mut requested = std::collections::HashSet::new();
        let mut next = Some(url);
        while let Some(page) = next.take().filter(|page| requested.insert(page.clone())) {
            // GitHub answers an empty list, not 404, when no tag matches.
            let (page_records, following): (Vec<GitRefRecord>, _) = self
                .get_api_page(&page, &what)
                .await?
                .ok_or_else(|| PumasError::GitHubApi {
                    message: format!("GitHub found no repository {repo} when listing its tags"),
                    status_code: Some(404),
                })?;
            records.extend(page_records);
            next = following;
        }
        Ok(records
            .into_iter()
            .filter_map(TagRef::from_record)
            .collect())
    }

    /// The release of `repo` tagged `name`, or `None` when it has none,
    /// asked of GitHub directly: a release listing holds only the newest
    /// releases, so an older one is found by its tag.
    pub async fn release_tagged(&self, repo: &str, name: &str) -> Result<Option<GitHubRelease>> {
        let url = api_url(&self.api_base, repo, &["releases", "tags", name])?;
        self.get_api_json(&url, &format!("{repo} release {name}"))
            .await
    }

    /// The commit the tag `name` of `repo` points at, or `None` when the
    /// repository has no such tag. An annotated tag is followed to its
    /// commit.
    pub async fn tag_commit(&self, repo: &str, name: &str) -> Result<Option<String>> {
        let Some(tag) = self.fetch_tag_ref(repo, name).await? else {
            return Ok(None);
        };
        if tag.annotated {
            return self.fetch_tag_commit(repo, &tag).await.map(Some);
        }
        Ok(Some(tag.object))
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

/// The `rel="next"` target of a `Link` header, when it is on the GitHub API
/// itself (the origin of `api_base`).
fn next_page_url(headers: &reqwest::header::HeaderMap, api_base: &str) -> Option<String> {
    let link = headers.get(reqwest::header::LINK)?.to_str().ok()?;
    let api_origin = Url::parse(api_base).ok()?.origin();
    link.split(',').find_map(|part| {
        let (target, params) = part.split_once(';')?;
        if !params
            .split(';')
            .any(|param| param.trim() == r#"rel="next""#)
        {
            return None;
        }
        let target = target.trim().strip_prefix('<')?.strip_suffix('>')?;
        let url = Url::parse(target).ok()?;
        (url.origin() == api_origin).then(|| url.into())
    })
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
