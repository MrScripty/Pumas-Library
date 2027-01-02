//! Find the commit that published a model's stored weights.
//!
//! A publisher can replace a repository's weights. An older copy then no
//! longer matches the newest commit, but the files that belong to it are
//! still in the repository's history. The search goes back from the newest
//! commit and compares every stored weight's size and SHA-256.
//!
//! The Hub says for each file of a commit which commit last changed it. A
//! weight that differs stays different back to that commit, so the search
//! continues at the one before it and skips every commit that left the
//! weights alone.

use super::companion_backfill::{classify_refusal, LocalWeight};
use super::HuggingFaceClient;
use crate::model_library::artifact_identity::DownloadRevision;
use crate::model_library::companion_files::sha256_of_file;
use crate::model_library::types::HfSeenWith;
use crate::models::CompanionBackfillReason;
use crate::{PumasError, Result};
use serde::de::DeserializeOwned;
use std::collections::VecDeque;
use std::path::PathBuf;

/// Commits asked for per page, newest first. The Hub's largest page.
const COMMITS_PER_PAGE: usize = 1000;

/// One stored weight is hashed at a time, whatever number of models are
/// planned at once: overlapping reads of large files only slow a disk down.
static WEIGHT_HASHING: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

/// One weight file as a commit publishes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PublishedWeight {
    pub path: String,
    pub size: u64,
    /// Absent for a file the Hub publishes no SHA-256 for.
    pub sha256: Option<String>,
}

/// How a stored weight differs from a commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct WeightDifference {
    pub path: String,
    what: &'static str,
}

impl std::fmt::Display for WeightDifference {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{} {}", self.path, self.what)
    }
}

/// The stored weights, with the digests recorded for them or read from disk.
pub(super) struct StoredWeights {
    model_dir: PathBuf,
    weights: Vec<LocalWeight>,
}

impl StoredWeights {
    pub(super) fn new(model_dir: PathBuf, weights: &[LocalWeight]) -> Self {
        Self {
            model_dir,
            weights: weights.to_vec(),
        }
    }

    /// Whether any weight has a recorded (or already computed) digest.
    pub(super) fn any_digest(&self) -> bool {
        self.weights.iter().any(|weight| weight.sha256.is_some())
    }

    /// The weights whose size or known digest differs from `published`. A
    /// weight without a known digest is compared by size only, so an empty
    /// answer is not yet a match: see [`Self::differences`].
    pub(super) fn known_differences(&self, published: &[PublishedWeight]) -> Vec<WeightDifference> {
        self.weights
            .iter()
            .filter_map(|weight| {
                let what = match published.iter().find(|file| file.path == weight.path) {
                    None => "is not published there",
                    Some(file) => match (&file.sha256, &weight.sha256) {
                        (None, _) => "is published there without a SHA-256",
                        _ if file.size != weight.size => "has another size there",
                        (Some(published), Some(stored))
                            if !published.eq_ignore_ascii_case(stored) =>
                        {
                            "has another SHA-256 there"
                        }
                        _ => return None,
                    },
                };
                Some(WeightDifference {
                    path: weight.path.clone(),
                    what,
                })
            })
            .collect()
    }

    /// How the stored weights differ from `published`; empty only when the
    /// size and SHA-256 of every one match. A weight without a recorded
    /// digest is read from disk, and only once everything known matches.
    pub(super) async fn differences(
        &mut self,
        published: &[PublishedWeight],
    ) -> Result<Vec<WeightDifference>> {
        loop {
            let differences = self.known_differences(published);
            if !differences.is_empty() {
                return Ok(differences);
            }
            let Some(weight) = self
                .weights
                .iter_mut()
                .filter(|weight| weight.sha256.is_none())
                .min_by_key(|weight| weight.size)
            else {
                return Ok(Vec::new());
            };
            let _turn = WEIGHT_HASHING
                .acquire()
                .await
                .map_err(|error| PumasError::Other(format!("Weight hashing stopped: {error}")))?;
            let file = self.model_dir.join(&weight.path);
            let sha256 = tokio::task::spawn_blocking(move || sha256_of_file(&file))
                .await
                .map_err(|error| PumasError::Other(format!("Weight hashing failed: {error}")))??;
            weight.sha256 = Some(sha256);
        }
    }

    fn paths(&self) -> Vec<&str> {
        self.weights
            .iter()
            .map(|weight| weight.path.as_str())
            .collect()
    }
}

/// What a search through a repository's history found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum HistorySearch {
    /// The newest commit that publishes every stored weight.
    Found(DownloadRevision),
    /// No commit that was looked at does; the text says how far that was.
    NotFound(String),
    /// The Hub answered, and does not show the history.
    Refused {
        reason: CompanionBackfillReason,
        message: String,
    },
}

#[derive(serde::Deserialize)]
struct CommitEntry {
    id: String,
    #[serde(default)]
    date: Option<String>,
}

impl CommitEntry {
    /// The commit as a reason names it: short id and day.
    fn describe(&self) -> String {
        let id = self.id.get(..10).unwrap_or(&self.id);
        match self.date.as_deref().and_then(|date| date.get(..10)) {
            Some(day) => format!("{id} of {day}"),
            None => id.to_string(),
        }
    }
}

#[derive(serde::Deserialize)]
struct PathInfo {
    path: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    lfs: Option<LfsInfo>,
    #[serde(default, rename = "lastCommit")]
    last_commit: Option<LastCommit>,
}

#[derive(serde::Deserialize)]
struct LfsInfo {
    oid: String,
    size: u64,
}

#[derive(serde::Deserialize)]
struct LastCommit {
    id: String,
}

/// An answer of the Hub, or its refusal to give one.
enum Answer<T> {
    Given {
        value: T,
        /// `X-Total-Count`: entries on all pages.
        total: Option<usize>,
    },
    Refused {
        reason: CompanionBackfillReason,
        message: String,
    },
}

/// The commits not ruled out yet, newest first, loaded page by page.
#[derive(Default)]
struct Commits {
    /// From the commit the search is at; older pages follow.
    waiting: VecDeque<CommitEntry>,
    next_page: usize,
    complete: bool,
    total: Option<usize>,
    ruled_out: usize,
    oldest_ruled_out: Option<String>,
}

impl Commits {
    /// Rule out the next `count` commits.
    fn rule_out(&mut self, count: usize) {
        for commit in self.waiting.drain(..count.min(self.waiting.len())) {
            self.ruled_out += 1;
            self.oldest_ruled_out = Some(commit.describe());
        }
    }
}

impl HuggingFaceClient {
    /// Find the newest commit, from `newest` back, that publishes every
    /// stored weight with its size and SHA-256. At most `max_requests`
    /// requests are sent, none while the Hub wants a pause. Network failures,
    /// rate limits and server errors are returned as errors.
    pub(super) async fn find_weights_in_history(
        &self,
        repo_id: &str,
        newest: &DownloadRevision,
        stored: &mut StoredWeights,
        max_requests: usize,
    ) -> Result<HistorySearch> {
        let mut commits = Commits::default();
        let mut requests = 0;
        loop {
            if commits.waiting.is_empty() {
                if commits.complete {
                    return Ok(HistorySearch::NotFound(format!(
                        "Pumas looked through the whole history of {repo_id}, {}",
                        extent(&commits)
                    )));
                }
                if requests >= max_requests {
                    break;
                }
                requests += 1;
                if let Some(refused) = self.load_commits(repo_id, newest, &mut commits).await? {
                    return Ok(refused);
                }
                continue;
            }
            if requests >= max_requests {
                break;
            }
            requests += 1;
            let commit = DownloadRevision::from_commit(&commits.waiting[0].id)?;
            let files = match self.weights_at(repo_id, &commit, &stored.paths()).await? {
                Answer::Given { value, .. } => value,
                Answer::Refused { reason, message } => {
                    return Ok(HistorySearch::Refused { reason, message })
                }
            };
            let (published, changed_in): (Vec<_>, Vec<_>) = files
                .into_iter()
                .filter(|file| stored.weights.iter().any(|weight| weight.path == file.path))
                .map(|file| {
                    let changed = file
                        .last_commit
                        .map(|commit| (file.path.clone(), commit.id));
                    let size = file.lfs.as_ref().map_or(file.size, |lfs| lfs.size);
                    let published = PublishedWeight {
                        path: file.path,
                        size,
                        sha256: file.lfs.map(|lfs| lfs.oid),
                    };
                    (published, changed)
                })
                .unzip();
            let differences = stored.differences(&published).await?;
            if differences.is_empty() {
                return Ok(HistorySearch::Found(commit));
            }
            // Every commit back to the one that introduced a differing file
            // has that file too. When that one is on an older page, so do all
            // commits loaded so far, and the search goes on from the next page.
            let unchanged_since = changed_in
                .into_iter()
                .flatten()
                .filter(|(path, _)| {
                    differences
                        .iter()
                        .any(|difference| difference.path == *path)
                })
                .map(|(_, introduced)| {
                    commits
                        .waiting
                        .iter()
                        .position(|commit| commit.id == introduced)
                        .unwrap_or(if commits.complete {
                            0
                        } else {
                            commits.waiting.len() - 1
                        })
                })
                .max()
                .unwrap_or(0);
            commits.rule_out(unchanged_since + 1);
        }
        Ok(HistorySearch::NotFound(format!(
            "Pumas stopped after {requests} requests to Hugging Face, having looked through {repo_id} {}",
            extent(&commits)
        )))
    }

    /// Load the next page of commits. `Some` when the Hub refuses.
    async fn load_commits(
        &self,
        repo_id: &str,
        newest: &DownloadRevision,
        commits: &mut Commits,
    ) -> Result<Option<HistorySearch>> {
        let url = format!(
            "{}/api/models/{repo_id}/commits/{}?limit={COMMITS_PER_PAGE}&p={}",
            self.hub_base_url(),
            newest.as_str(),
            commits.next_page
        );
        let request = self.client.get(&url);
        match self
            .ask_history::<Vec<CommitEntry>>(request, repo_id, newest)
            .await?
        {
            Answer::Given { value, total } => {
                commits.total = total.or(commits.total);
                commits.next_page += 1;
                commits.complete = value.is_empty()
                    || commits
                        .total
                        .is_some_and(|total| commits.ruled_out + value.len() >= total);
                commits.waiting.extend(value);
                Ok(None)
            }
            Answer::Refused { reason, message } => {
                Ok(Some(HistorySearch::Refused { reason, message }))
            }
        }
    }

    /// The files among `paths` that `commit` publishes, each with the commit
    /// that last changed it. The Hub leaves out paths that do not exist.
    async fn weights_at(
        &self,
        repo_id: &str,
        commit: &DownloadRevision,
        paths: &[&str],
    ) -> Result<Answer<Vec<PathInfo>>> {
        let url = format!(
            "{}/api/models/{repo_id}/paths-info/{}",
            self.hub_base_url(),
            commit.as_str()
        );
        let request = self
            .client
            .post(&url)
            .json(&serde_json::json!({ "paths": paths, "expand": true }));
        self.ask_history(request, repo_id, commit).await
    }

    async fn ask_history<T: DeserializeOwned>(
        &self,
        mut request: reqwest::RequestBuilder,
        repo_id: &str,
        revision: &DownloadRevision,
    ) -> Result<Answer<T>> {
        let auth = self.auth_header_value().await;
        let source = self.pause_source(HfSeenWith::from_auth(auth.as_ref()));
        let rate_limited = |seconds| PumasError::RateLimited {
            service: "huggingface".into(),
            retry_after_secs: seconds,
        };
        if let Some(seconds) = self.paused_for(source.clone()).await {
            return Err(rate_limited(Some(seconds)));
        }
        if let Some(auth) = auth {
            request = request.header("Authorization", auth);
        }
        let network = |message: String| PumasError::Network {
            message,
            cause: None,
        };
        let response = request.send().await.map_err(|error| {
            network(format!(
                "Hugging Face request for the history of {repo_id} failed: {error}"
            ))
        })?;
        let pause = self.record_pause(source, &response).await;
        let status = response.status();
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Err(rate_limited(pause));
        }
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string)
        };
        if !status.is_success() {
            let (reason, message) = classify_refusal(
                status,
                header("x-error-code").as_deref(),
                header("x-error-message").as_deref(),
                repo_id,
                revision.as_str(),
            )?;
            return Ok(Answer::Refused { reason, message });
        }
        let total = header("x-total-count").and_then(|total| total.parse().ok());
        let value = response.json().await.map_err(|error| {
            network(format!(
                "Hugging Face returned an unreadable history for {repo_id}: {error}"
            ))
        })?;
        Ok(Answer::Given { value, total })
    }
}

/// How much of the history was ruled out, for a reason.
fn extent(commits: &Commits) -> String {
    let back_to = commits
        .oldest_ruled_out
        .as_ref()
        .map(|commit| format!(", back to {commit}"))
        .unwrap_or_default();
    match commits.total {
        Some(total) if total > commits.ruled_out => {
            format!("{} of {total} commits{back_to}", commits.ruled_out)
        }
        _ => format!("{} commits{back_to}", commits.ruled_out),
    }
}
