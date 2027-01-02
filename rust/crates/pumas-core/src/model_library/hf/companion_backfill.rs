//! Plan and fetch the companion files an existing library model is missing.
//!
//! A plan binds the model to one immutable upstream commit, selects the
//! in-scope companions with the same rules as a fresh download, and drops
//! files that are already stored. Fetching goes through shared acquisition:
//! LFS files verify against the Hub's SHA-256, regular files against their
//! size at the immutable commit and then their Git blob id. Weights are never
//! selected, and nothing here touches model identity.

use super::companion_history::{HistorySearch, PublishedWeight, StoredWeights};
use super::companions::{select_companion_files, CompanionMode};
use super::types::FileToDownload;
use super::HuggingFaceClient;
use crate::acquisition::{
    AcquiredArtifactUse, AcquisitionConsumerReceipt, AcquisitionDemand, AcquisitionHost,
    AcquisitionHttpRequest, AcquisitionHttpSource, AcquisitionPhase, AcquisitionRetryPolicy,
    ArtifactFile, ArtifactManifest, ArtifactRevisionEvidence, ArtifactSourceIdentity,
    FileVerificationRequirement, HttpAttemptHost, RevisionStrength, Sha256Evidence,
};
use crate::model_library::artifact_identity::DownloadRevision;
use crate::model_library::companion_files::{classify, git_blob_oid, CompanionKind};
use crate::models::{CompanionBackfillReason, CompanionRevisionBinding};
use crate::sha256::{self, Sha256Digest};
use crate::{PumasError, Result};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tracing::warn;

/// Acquisition consumer identity for companion backfills.
const COMPANION_BACKFILL_CONSUMER: &str = "model.companion-backfill";

/// One stored weight file, with the evidence that can bind it to a commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LocalWeight {
    /// Repository-relative path, which is also its path in the model directory.
    pub path: String,
    pub size: u64,
    /// SHA-256 recorded for this file, when one was.
    pub sha256: Option<String>,
}

/// What the backfill knows about one library model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CompanionBackfillTarget {
    pub repo_id: String,
    /// `upstream_revision` from metadata, when recorded.
    pub recorded_revision: Option<String>,
    /// The model selected the whole repository (a full-repo or bundle download).
    pub whole_repository: bool,
    pub weights: Vec<LocalWeight>,
    /// Where the stored files are, to hash a weight without a recorded digest.
    pub model_dir: PathBuf,
    /// Paths that already exist in the model directory.
    pub present: BTreeSet<String>,
}

/// The Hub's published hash for one companion file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CompanionDigest {
    LfsSha256(String),
    GitBlob(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlannedCompanion {
    pub path: String,
    pub kind: CompanionKind,
    pub size: u64,
    pub digest: CompanionDigest,
}

/// Missing companions of one model at one immutable commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CompanionFetchPlan {
    /// The repository the files come from: the recorded one, or the one it
    /// moved to once the model's identity was confirmed there.
    pub repo_id: String,
    /// Set when `repo_id` differs from the recorded repository.
    pub moved_to: Option<String>,
    pub revision: DownloadRevision,
    pub binding: CompanionRevisionBinding,
    pub files: Vec<PlannedCompanion>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CompanionPlanOutcome {
    Ready(CompanionFetchPlan),
    Skipped {
        reason: CompanionBackfillReason,
        message: String,
        moved_to: Option<String>,
    },
}

fn skipped(reason: CompanionBackfillReason, message: impl Into<String>) -> CompanionPlanOutcome {
    CompanionPlanOutcome::Skipped {
        reason,
        message: message.into(),
        moved_to: None,
    }
}

/// A skip for a model whose repository may have moved. When it moved, an
/// identity check that failed in the new repository makes the move itself
/// the reason: the model cannot be followed there.
fn skipped_after_move(
    moved_to: Option<&str>,
    reason: CompanionBackfillReason,
    message: String,
) -> CompanionPlanOutcome {
    match moved_to {
        Some(moved_to) => CompanionPlanOutcome::Skipped {
            reason: CompanionBackfillReason::RepositoryMoved,
            message: format!(
                "The repository moved to {moved_to}, where the model's identity is not confirmed: {message}"
            ),
            moved_to: Some(moved_to.to_string()),
        },
        None => skipped(reason, message),
    }
}

/// Where the Hub serves a repository at one revision selector.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RepositoryLocation {
    /// The repository's current id and the commit the selector names.
    Found {
        repo_id: String,
        commit: DownloadRevision,
    },
    /// The Hub answered, and the answer rules the model out.
    Refused {
        reason: CompanionBackfillReason,
        message: String,
        moved_to: Option<String>,
    },
}

#[derive(serde::Deserialize)]
struct RevisionResponse {
    #[serde(default, rename = "modelId")]
    model_id: Option<String>,
    #[serde(default)]
    sha: Option<String>,
}

/// The repository id in a Hub API path `.../api/models/{repo_id}/revision/{selector}`.
fn repository_in_revision_path(path: &str) -> Option<String> {
    let segments = path.trim_matches('/').split('/').collect::<Vec<_>>();
    let start = segments
        .windows(2)
        .position(|pair| pair == ["api", "models"])?
        + 2;
    let end = segments.len().checked_sub(2)?;
    (end > start && segments[end] == "revision").then(|| segments[start..end].join("/"))
}

/// Classify the Hub's refusal to serve a repository at a revision, using the
/// `X-Error-Code` and `X-Error-Message` headers the Hub sends with it. A
/// server error, rate limit or any other status is not a refusal: it is
/// returned as a network error, so the model is reported as failed with
/// `hub_unavailable` and can be retried.
pub(super) fn classify_refusal(
    status: reqwest::StatusCode,
    error_code: Option<&str>,
    error_message: Option<&str>,
    repo_id: &str,
    selector: &str,
) -> Result<(CompanionBackfillReason, String)> {
    use CompanionBackfillReason::{RepositoryNotFound, RevisionUnavailable, Unauthorized};
    let refusal = match (status.as_u16(), error_code) {
        (404, Some("RevisionNotFound")) => (
            RevisionUnavailable,
            format!("Revision {selector} does not exist in {repo_id} on Hugging Face"),
        ),
        (404 | 410, Some("RepoNotFound")) | (410, _) => (
            RepositoryNotFound,
            format!("{repo_id} does not exist on Hugging Face"),
        ),
        (404, _) => (
            RevisionUnavailable,
            format!("Hugging Face reports {repo_id} at revision {selector} as not found"),
        ),
        (401 | 403, Some("GatedRepo")) => (
            Unauthorized,
            format!(
                "{repo_id} is gated on Hugging Face: accept its terms with the account whose token Pumas uses"
            ),
        ),
        (401, Some("RepoNotFound")) => (
            RepositoryNotFound,
            format!(
                "{repo_id} does not exist on Hugging Face, or it is private and not visible with the configured token"
            ),
        ),
        (401 | 403, _) if error_message == Some("Invalid credentials in Authorization header") => (
            Unauthorized,
            "Hugging Face rejected the configured token as invalid".to_string(),
        ),
        (401 | 403, _) => (
            Unauthorized,
            format!(
                "Hugging Face refused access to {repo_id} ({status}){}",
                error_message
                    .map(|message| format!(": {message}"))
                    .unwrap_or_default()
            ),
        ),
        _ => {
            return Err(PumasError::Network {
                message: format!("Hugging Face returned {status} for {repo_id}"),
                cause: None,
            })
        }
    };
    Ok(refusal)
}

/// The weights a commit publishes: its LFS files, which carry a SHA-256.
fn published_weights(tree: &crate::model_library::RepoFileTree) -> Vec<PublishedWeight> {
    tree.lfs_files
        .iter()
        .map(|file| PublishedWeight {
            path: file.filename.clone(),
            size: file.size,
            sha256: Some(file.sha256.clone()),
        })
        .collect()
}

/// The in-scope companions that `tree` publishes and the model lacks.
fn missing_companions(
    target: &CompanionBackfillTarget,
    tree: &crate::model_library::RepoFileTree,
) -> Vec<PlannedCompanion> {
    let payload = target
        .weights
        .iter()
        .map(|weight| FileToDownload {
            filename: weight.path.clone(),
            size: Some(weight.size),
            sha256: weight.sha256.clone(),
            git_oid: None,
        })
        .collect::<Vec<_>>();
    let mode = if target.whole_repository {
        CompanionMode::WholeRepository
    } else {
        CompanionMode::Scoped
    };
    let mut files = Vec::new();
    for companion in select_companion_files(tree, &payload, mode) {
        if target.present.contains(&companion.filename) {
            continue;
        }
        let planned = match (companion.size, companion.sha256) {
            (Some(size), Some(sha256)) => Some((size, CompanionDigest::LfsSha256(sha256))),
            _ => tree.regular_file_detail(&companion.filename).map(|detail| {
                (
                    detail.size,
                    CompanionDigest::GitBlob(detail.git_oid.clone()),
                )
            }),
        };
        match planned {
            Some((size, digest)) => files.push(PlannedCompanion {
                kind: classify(&companion.filename),
                path: companion.filename,
                size,
                digest,
            }),
            None => warn!(
                "Hub published no hash for {} in {}; it is not backfilled",
                companion.filename, tree.repo_id
            ),
        }
    }
    files.sort_by(|left, right| left.path.cmp(&right.path));
    files
}

impl HuggingFaceClient {
    /// Ask the Hub where it serves `repo_id` at `selector` (a commit or a
    /// branch). A renamed or moved repository is followed and reported by its
    /// current id; the caller decides whether the model's identity holds
    /// there. Network failures, rate limits and server errors are errors.
    async fn locate_repository(&self, repo_id: &str, selector: &str) -> Result<RepositoryLocation> {
        if let Err(error) = super::metadata::validate_hf_repo_id(repo_id) {
            return Ok(RepositoryLocation::Refused {
                reason: CompanionBackfillReason::RepositoryNotFound,
                message: format!("The recorded repository id is not a Hugging Face id: {error}"),
                moved_to: None,
            });
        }
        let url = format!(
            "{}/api/models/{repo_id}/revision/{}",
            self.hub_base_url(),
            urlencoding::encode(selector)
        );
        let mut request = self.client.get(&url);
        if let Some(auth) = self.auth_header_value().await {
            request = request.header("Authorization", auth);
        }
        let network = |message: String| PumasError::Network {
            message,
            cause: None,
        };
        let response = request.send().await.map_err(|error| {
            network(format!(
                "Hugging Face request for {repo_id} failed: {error}"
            ))
        })?;
        // The Hub redirects a renamed repository's API paths to its new id.
        let served_from =
            repository_in_revision_path(response.url().path()).filter(|served| served != repo_id);
        let status = response.status();
        if !status.is_success() {
            let header = |name: &str| {
                response
                    .headers()
                    .get(name)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_string)
            };
            let (error_code, error_message) = (header("x-error-code"), header("x-error-message"));
            let (reason, message) = classify_refusal(
                status,
                error_code.as_deref(),
                error_message.as_deref(),
                served_from.as_deref().unwrap_or(repo_id),
                selector,
            )?;
            let refused = match served_from {
                Some(moved_to) if reason == CompanionBackfillReason::RevisionUnavailable => {
                    RepositoryLocation::Refused {
                        reason: CompanionBackfillReason::RepositoryMoved,
                        message: format!(
                            "The repository moved to {moved_to}, where the model's identity is not confirmed: {message}"
                        ),
                        moved_to: Some(moved_to),
                    }
                }
                moved_to => RepositoryLocation::Refused {
                    reason,
                    message,
                    moved_to,
                },
            };
            return Ok(refused);
        }
        let body: RevisionResponse = response.json().await.map_err(|error| {
            network(format!(
                "Hugging Face returned an unreadable revision for {repo_id}: {error}"
            ))
        })?;
        let current_id = body
            .model_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .or(served_from)
            .unwrap_or_else(|| repo_id.to_string());
        let commit = body
            .sha
            .as_deref()
            .and_then(|sha| DownloadRevision::from_commit(sha.trim()).ok())
            .ok_or_else(|| {
                network(format!(
                    "Hugging Face did not name an immutable commit for {repo_id} at {selector}"
                ))
            })?;
        if DownloadRevision::from_commit(selector).is_ok_and(|requested| requested != commit) {
            return Err(network(format!(
                "Hugging Face answered {repo_id} at {selector} with a different commit"
            )));
        }
        Ok(RepositoryLocation::Found {
            repo_id: current_id,
            commit,
        })
    }

    /// The files a commit publishes, with the hashes that companions are
    /// verified against. `None` when the Hub no longer has the commit.
    async fn companion_tree(
        &self,
        repo_id: &str,
        revision: &DownloadRevision,
    ) -> Result<Option<crate::model_library::RepoFileTree>> {
        let tree = match self.get_repo_files_at_revision(repo_id, revision).await {
            // A tree cached before regular-file hashes were recorded is
            // refetched: regular companions are verified against their Git
            // blob ids.
            Ok(tree) if tree.regular_file_details.is_none() => {
                self.refresh_repo_files_at_revision(repo_id, revision).await
            }
            other => other,
        };
        match tree {
            Ok(tree) => Ok(Some(tree)),
            Err(PumasError::NotFound { .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Plan the companion files a model is missing. A recorded commit is used
    /// as is; without one, the newest commit that publishes the size and
    /// SHA-256 of every stored weight is used: the current one, or an earlier
    /// one when the publisher has replaced the weights since. A renamed or
    /// moved repository is followed only when that identity holds in it. A Hub
    /// refusal (not found, gated, unauthorized, missing revision) is a skip
    /// with its reason; network failures, rate limits and server errors are
    /// returned as errors.
    pub(crate) async fn plan_companion_backfill(
        &self,
        target: &CompanionBackfillTarget,
    ) -> Result<CompanionPlanOutcome> {
        if target.weights.is_empty() {
            return Ok(skipped(
                CompanionBackfillReason::NoSelectedWeights,
                "No stored weight files identify which repository folders to backfill",
            ));
        }
        let recorded = target
            .recorded_revision
            .as_deref()
            .and_then(|revision| DownloadRevision::from_commit(revision).ok());
        let (selector, binding) = match &recorded {
            Some(revision) => (revision.as_str(), CompanionRevisionBinding::RecordedCommit),
            None => ("main", CompanionRevisionBinding::MatchedWeightDigest),
        };
        let (repo_id, revision) = match self.locate_repository(&target.repo_id, selector).await? {
            RepositoryLocation::Found { repo_id, commit } => (repo_id, commit),
            RepositoryLocation::Refused {
                reason,
                message,
                moved_to,
            } => {
                return Ok(CompanionPlanOutcome::Skipped {
                    reason,
                    message,
                    moved_to,
                })
            }
        };
        // A recorded commit found in the moved repository confirms identity;
        // an unrecorded one is confirmed below by the weight digests.
        let moved_to = (repo_id != target.repo_id).then(|| repo_id.clone());
        let gone = |revision: &DownloadRevision| {
            skipped_after_move(
                moved_to.as_deref(),
                CompanionBackfillReason::RevisionUnavailable,
                format!(
                    "Revision {} of {repo_id} no longer exists on Hugging Face",
                    revision.as_str(),
                ),
            )
        };
        let Some(tree) = self.companion_tree(&repo_id, &revision).await? else {
            return Ok(gone(&revision));
        };
        let mut files = missing_companions(target, &tree);
        let mut revision = revision;
        if binding == CompanionRevisionBinding::MatchedWeightDigest {
            let mut stored = StoredWeights::new(target.model_dir.clone(), &target.weights);
            let published = published_weights(&tree);
            let differences = if files.is_empty() && moved_to.is_none() && stored.any_digest() {
                // Nothing would be fetched or recorded, so no weight is read
                // from disk to confirm what its recorded facts already say.
                stored.known_differences(&published)
            } else {
                stored.differences(&published).await?
            };
            if let Some(difference) = differences.first() {
                let search = self
                    .find_weights_in_history(
                        &repo_id,
                        &revision,
                        &mut stored,
                        crate::config::NetworkConfig::HF_HISTORY_REQUESTS_PER_MODEL,
                    )
                    .await?;
                revision = match search {
                    HistorySearch::Found(commit) => commit,
                    HistorySearch::NotFound(looked) => {
                        return Ok(skipped_after_move(
                            moved_to.as_deref(),
                            CompanionBackfillReason::RevisionUnbound,
                            format!(
                                "The model records no immutable revision, and no commit with its weights was found. {looked}. Compared with the newest commit: {difference}"
                            ),
                        ))
                    }
                    HistorySearch::Refused { reason, message } => {
                        return Ok(skipped_after_move(moved_to.as_deref(), reason, message))
                    }
                };
                let Some(tree) = self.companion_tree(&repo_id, &revision).await? else {
                    return Ok(gone(&revision));
                };
                files = missing_companions(target, &tree);
            }
        }

        Ok(CompanionPlanOutcome::Ready(CompanionFetchPlan {
            repo_id,
            moved_to,
            revision,
            binding,
            files,
        }))
    }

    /// Read the planned files named by `paths`, each bounded by its published
    /// size and verified against its published hash, and return their
    /// SHA-256. Only the files named in `keep` are held in memory; the others
    /// are hashed as they stream. Nothing is stored. A dry run reads the few
    /// files whose content determines the recorded metadata (the model card
    /// and license digests, a root `config.json`'s `auto_map`) so that it
    /// reports exactly what the real run records.
    pub(crate) async fn read_planned_companions(
        &self,
        plan: &CompanionFetchPlan,
        paths: &BTreeSet<String>,
        keep: &BTreeSet<String>,
    ) -> Result<BTreeMap<String, PlannedContent>> {
        let mut read = BTreeMap::new();
        for file in plan.files.iter().filter(|file| paths.contains(&file.path)) {
            let encoded = file
                .path
                .split('/')
                .map(|part| urlencoding::encode(part).into_owned())
                .collect::<Vec<_>>()
                .join("/");
            let url = format!(
                "{}/{}/resolve/{}/{encoded}",
                self.hub_base_url(),
                plan.repo_id,
                plan.revision.as_str()
            );
            let mut request = self.client.get(&url);
            if let Some(auth) = self.auth_header_value().await {
                request = request.header("Authorization", auth);
            }
            let network = |message: String| PumasError::Network {
                message,
                cause: None,
            };
            let mut response = request.send().await.map_err(|error| {
                network(format!(
                    "Failed to read {} from {}: {error}",
                    file.path, plan.repo_id
                ))
            })?;
            let status = response.status();
            if status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                return Err(network(format!(
                    "Hugging Face returned {status} for {}/{}",
                    plan.repo_id, file.path
                )));
            }
            if !status.is_success() {
                // The same shape as a refused transfer in acquisition, so a
                // gated file is classified alike in a dry and a real run.
                return Err(PumasError::DownloadFailed {
                    url: format!("{}/{}", plan.repo_id, file.path),
                    message: format!("HTTP {status}"),
                });
            }
            let mut verifier = StreamVerifier::new(file);
            let mut bytes = keep.contains(&file.path).then(Vec::new);
            while let Some(chunk) = response.chunk().await.map_err(|error| {
                network(format!(
                    "Failed to read {} from {}: {error}",
                    file.path, plan.repo_id
                ))
            })? {
                verifier.update(&chunk)?;
                if let Some(bytes) = &mut bytes {
                    bytes.extend_from_slice(&chunk);
                }
            }
            let sha256 = verifier.finish()?;
            read.insert(file.path.clone(), PlannedContent { sha256, bytes });
        }
        Ok(read)
    }

    /// Bring a plan's files into a private stage through shared acquisition,
    /// verified against the Hub's published hashes. No library-root grant is
    /// held: nothing outside the stage is written. The caller places the
    /// staged files under the model's guard and then removes the stage.
    ///
    /// The stage is named by the attempt, so a rerun resumes an unfinished
    /// transfer in the same stage, and a finished one whose files were not
    /// placed yet (the model was busy) is reused without fetching again.
    /// A failed attempt that cannot resume removes its stage.
    pub(crate) async fn stage_companions(
        &self,
        plan: &CompanionFetchPlan,
        model_key: &str,
    ) -> Result<StagedCompanions> {
        let root = self
            .destination_root
            .clone()
            .ok_or_else(|| PumasError::Config {
                message: "Companion backfill requires a configured library root".into(),
            })?;
        let attempt_prefix = format!("{}:", companion_operation_key(model_key, plan));
        let attempts = self
            .acquisition
            .store()
            .acquisitions()?
            .into_values()
            .filter(|record| {
                record.demand.consumer == COMPANION_BACKFILL_CONSUMER
                    && record.demand.operation.starts_with(&attempt_prefix)
            })
            .collect::<Vec<_>>();

        // A finished transfer whose files are still staged and verify.
        for record in attempts
            .iter()
            .filter(|record| matches!(record.phase, AcquisitionPhase::Adopted { .. }))
        {
            let Some(stage) = open_stage(&root, &record.demand.operation, false).await? else {
                continue;
            };
            let stage_dir = stage.display_path().to_path_buf();
            let files = plan.files.clone();
            let verified =
                tokio::task::spawn_blocking(move || staged_files_verify(&stage_dir, &files))
                    .await
                    .map_err(|error| {
                        PumasError::Other(format!("Stage verification failed: {error}"))
                    })?;
            if verified {
                return Ok(StagedCompanions { stage });
            }
            remove_stage(stage).await;
        }

        let unfinished = attempts.iter().find(|record| {
            matches!(
                record.phase,
                AcquisitionPhase::Transferring | AcquisitionPhase::FilesReady
            )
        });
        let operation = match unfinished {
            Some(record) => record.demand.operation.clone(),
            None => format!("{attempt_prefix}{}", uuid::Uuid::new_v4()),
        };
        let stage = open_stage(&root, &operation, true)
            .await?
            .ok_or_else(|| PumasError::Other("Companion stage was not created".into()))?;
        if unfinished.is_some_and(|record| record.phase == AcquisitionPhase::Transferring) {
            // A transferring record re-acquires every file. Acquisition
            // reuses a retained file only when a SHA-256 proves it complete;
            // regular files carry a Git blob id instead, so their retained
            // bytes are discarded and fetched again. Files of a FilesReady
            // record are already verified and are kept.
            let stage_dir = stage.display_path().to_path_buf();
            let git_blob_paths = plan
                .files
                .iter()
                .filter(|file| matches!(file.digest, CompanionDigest::GitBlob(_)))
                .map(|file| file.path.clone())
                .collect::<Vec<_>>();
            tokio::task::spawn_blocking(move || discard_staged(&stage_dir, &git_blob_paths))
                .await
                .map_err(|error| PumasError::Other(format!("Stage cleanup failed: {error}")))??;
        }

        let result = self.acquire_into_stage(plan, &operation, &stage).await;
        if let Err(error) = result {
            let resumable = self
                .acquisition
                .store()
                .acquisitions()?
                .into_values()
                .any(|record| {
                    record.demand.consumer == COMPANION_BACKFILL_CONSUMER
                        && record.demand.operation == operation
                        && matches!(
                            record.phase,
                            AcquisitionPhase::Transferring | AcquisitionPhase::FilesReady
                        )
                });
            if !resumable {
                remove_stage(stage).await;
            }
            return Err(error);
        }
        Ok(StagedCompanions { stage })
    }

    async fn acquire_into_stage(
        &self,
        plan: &CompanionFetchPlan,
        operation: &str,
        stage: &crate::model_library::DownloadRecoveryDestination,
    ) -> Result<()> {
        let manifest = companion_manifest(plan)?;
        let workspace = stage.acquisition_workspace(std::sync::Arc::new(()))?;
        let download_base = super::types::HF_HUB_BASE;
        #[cfg(any(test, feature = "test-support"))]
        let download_base = self.download_base_url.as_deref().unwrap_or(download_base);
        let authorization = self.auth_header_value().await;
        let sources = manifest
            .files()
            .iter()
            .map(|file| {
                Ok(AcquisitionHttpSource {
                    url: super::acquisition_source::retrieval_url(
                        download_base,
                        &plan.repo_id,
                        &plan.revision,
                        file,
                    )?
                    .to_string(),
                    authorization: authorization.clone(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let (max_attempts, max_retry_elapsed) =
            crate::config::NetworkConfig::hf_download_retry_bounds()?;
        let retry = AcquisitionRetryPolicy {
            attempts: (max_attempts != 0).then_some(max_attempts),
            elapsed: max_retry_elapsed,
            backoff: crate::network::RetryConfig::new()
                .with_max_attempts(max_attempts.max(1))
                .with_base_delay(crate::config::NetworkConfig::HF_DOWNLOAD_RETRY_BASE_DELAY),
        };
        let git_blobs = plan
            .files
            .iter()
            .enumerate()
            .filter_map(|(index, file)| match &file.digest {
                CompanionDigest::GitBlob(oid) => Some((index, file.path.clone(), oid.clone())),
                CompanionDigest::LfsSha256(_) => None,
            })
            .collect::<Vec<_>>();
        let paths = plan
            .files
            .iter()
            .map(|file| file.path.clone())
            .collect::<Vec<_>>();
        let consumer = self
            .acquisition
            .open_consumer(COMPANION_BACKFILL_CONSUMER)?;
        let result = consumer
            .acquire_http(
                AcquisitionHttpRequest {
                    demand: AcquisitionDemand {
                        consumer: COMPANION_BACKFILL_CONSUMER.into(),
                        operation: operation.to_string(),
                    },
                    manifest,
                    workspace,
                    sources,
                    retry,
                },
                self.download_client.clone(),
                Box::new(BackfillHost),
                move |acquired: AcquiredArtifactUse| async move {
                    for (index, path, expected) in git_blobs {
                        let file = acquired.open_file(index).await?;
                        let actual = acquired
                            .run_blocking("hash companion git blob", move || git_blob_oid(file))
                            .await?;
                        if !actual.eq_ignore_ascii_case(&expected) {
                            return Err(integrity_mismatch(&path, "Git blob id"));
                        }
                    }
                    Ok(((), serde_json::json!({ "companions": paths })))
                },
                // The verified files stay staged; placement into the model
                // happens later under the model's guard.
                |(), _receipt: AcquisitionConsumerReceipt| async move { Ok(()) },
            )
            .await;
        let shutdown = consumer.shutdown().await;
        result?;
        shutdown
    }
}

/// Verified companion files held in a private stage until placement.
pub(crate) struct StagedCompanions {
    stage: crate::model_library::DownloadRecoveryDestination,
}

impl StagedCompanions {
    pub(crate) fn dir(&self) -> &Path {
        self.stage.display_path()
    }

    /// Remove the stage after its files were placed. Blocking.
    pub(crate) fn remove(self) -> Result<()> {
        self.stage.remove_model_directory_all()
    }
}

/// Name prefix of companion stages, after the import-stage prefix.
pub(crate) const COMPANION_STAGE_PREFIX: &str = "companions-";

fn stage_name(operation: &str) -> String {
    format!(
        "{COMPANION_STAGE_PREFIX}{}",
        &hex::encode(Sha256::digest(operation.as_bytes()))[..16]
    )
}

impl HuggingFaceClient {
    /// The companion stages a current plan can still resume or reuse: those
    /// of attempts whose operation key is in `claimed` and whose transfer is
    /// unfinished, finished, or adopted. Names exclude the import prefix.
    pub(crate) fn claimed_companion_stages(
        &self,
        claimed: &BTreeSet<String>,
    ) -> Result<BTreeSet<String>> {
        Ok(self
            .acquisition
            .store()
            .acquisitions()?
            .into_values()
            .filter(|record| record.demand.consumer == COMPANION_BACKFILL_CONSUMER)
            .filter(|record| {
                matches!(
                    record.phase,
                    AcquisitionPhase::Transferring
                        | AcquisitionPhase::FilesReady
                        | AcquisitionPhase::Using { .. }
                        | AcquisitionPhase::Adopted { .. }
                )
            })
            .filter(|record| {
                record
                    .demand
                    .operation
                    .split_once(':')
                    .is_some_and(|(key, _)| claimed.contains(key))
            })
            .map(|record| stage_name(&record.demand.operation))
            .collect())
    }

    /// Remove one companion stage by name (without the import prefix).
    /// `false` when it no longer exists.
    pub(crate) async fn remove_companion_stage(&self, name: &str) -> Result<bool> {
        let root = self
            .destination_root
            .clone()
            .ok_or_else(|| PumasError::Config {
                message: "Companion backfill requires a configured library root".into(),
            })?;
        let name = name.to_string();
        tokio::task::spawn_blocking(move || match root.open_named_import_stage(&name, false)? {
            Some(stage) => stage.remove_model_directory_all().map(|()| true),
            None => Ok(false),
        })
        .await
        .map_err(|error| PumasError::Other(format!("Companion stage removal failed: {error}")))?
    }
}

/// The operation key that names a model's attempts at one plan. A stage
/// belongs to a plan when its attempt's operation starts with this key.
pub(crate) fn companion_plan_key(model_key: &str, plan: &CompanionFetchPlan) -> String {
    companion_operation_key(model_key, plan)
}

async fn open_stage(
    root: &crate::model_library::DownloadDestinationRoot,
    operation: &str,
    create: bool,
) -> Result<Option<crate::model_library::DownloadRecoveryDestination>> {
    let root = root.clone();
    let name = stage_name(operation);
    tokio::task::spawn_blocking(move || root.open_named_import_stage(&name, create))
        .await
        .map_err(|error| PumasError::Other(format!("Companion stage open failed: {error}")))?
}

async fn remove_stage(stage: crate::model_library::DownloadRecoveryDestination) {
    let removed = tokio::task::spawn_blocking(move || stage.remove_model_directory_all()).await;
    if !matches!(removed, Ok(Ok(()))) {
        warn!("Failed to remove an abandoned companion stage: {removed:?}");
    }
}

fn staged_path(stage_dir: &Path, path: &str) -> PathBuf {
    path.split('/')
        .fold(stage_dir.to_path_buf(), |dir, part| dir.join(part))
}

/// Remove retained bytes (final and partial) of `paths` from a stage. Blocking.
fn discard_staged(stage_dir: &Path, paths: &[String]) -> Result<()> {
    for path in paths {
        let staged = staged_path(stage_dir, path);
        for candidate in [
            staged.clone(),
            PathBuf::from(format!("{}.part", staged.display())),
        ] {
            match std::fs::remove_file(&candidate) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(PumasError::io_with_path(error, &candidate)),
            }
        }
    }
    Ok(())
}

fn integrity_mismatch(path: &str, hash: &str) -> PumasError {
    PumasError::Validation {
        field: "companion_files.integrity".into(),
        message: format!("{path} does not match the Hub's published {hash}"),
    }
}

/// Check one file's size and the Hub's published hash. Blocking.
fn verify_file(file: &std::path::Path, planned: &PlannedCompanion) -> Result<()> {
    let opened =
        std::fs::File::open(file).map_err(|error| PumasError::io_with_path(error, file))?;
    if opened.metadata()?.len() != planned.size {
        return Err(integrity_mismatch(&planned.path, "size"));
    }
    match &planned.digest {
        CompanionDigest::GitBlob(expected) => {
            if !git_blob_oid(opened)?.eq_ignore_ascii_case(expected) {
                return Err(integrity_mismatch(&planned.path, "Git blob id"));
            }
        }
        CompanionDigest::LfsSha256(expected) => {
            let mut opened = opened;
            let (_, actual) = sha256::digest_reader(&mut opened)?;
            if expected.parse::<Sha256Digest>() != Ok(actual) {
                return Err(integrity_mismatch(&planned.path, "SHA-256"));
            }
        }
    }
    Ok(())
}

/// A planned file read without storing it: its verified SHA-256, and its
/// bytes when the caller asked to keep them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlannedContent {
    pub sha256: String,
    pub bytes: Option<Vec<u8>>,
}

/// Verify a planned file as it streams: its size never exceeds the published
/// size, and at the end its length and hash match what the Hub published.
struct StreamVerifier<'a> {
    planned: &'a PlannedCompanion,
    read: u64,
    sha256: Sha256,
    /// Git blob id over `blob {size}\0` and the bytes, with the published
    /// id. The published size is known up front, and a different length
    /// fails the size check.
    git_blob: Option<(sha1::Sha1, &'a str)>,
}

impl<'a> StreamVerifier<'a> {
    fn new(planned: &'a PlannedCompanion) -> Self {
        let git_blob = match &planned.digest {
            CompanionDigest::GitBlob(expected) => {
                use sha1::Digest as _;
                let mut hasher = sha1::Sha1::new();
                hasher.update(format!("blob {}\0", planned.size).as_bytes());
                Some((hasher, expected.as_str()))
            }
            CompanionDigest::LfsSha256(_) => None,
        };
        Self {
            planned,
            read: 0,
            sha256: Sha256::new(),
            git_blob,
        }
    }

    fn update(&mut self, chunk: &[u8]) -> Result<()> {
        self.read = self.read.saturating_add(chunk.len() as u64);
        if self.read > self.planned.size {
            return Err(integrity_mismatch(&self.planned.path, "size"));
        }
        self.sha256.update(chunk);
        if let Some((git_blob, _)) = &mut self.git_blob {
            use sha1::Digest as _;
            git_blob.update(chunk);
        }
        Ok(())
    }

    /// The SHA-256 of the verified bytes.
    fn finish(self) -> Result<String> {
        if self.read != self.planned.size {
            return Err(integrity_mismatch(&self.planned.path, "size"));
        }
        let sha256 = hex::encode(self.sha256.finalize());
        if let Some((git_blob, expected)) = self.git_blob {
            use sha1::Digest as _;
            if !hex::encode(git_blob.finalize()).eq_ignore_ascii_case(expected) {
                return Err(integrity_mismatch(&self.planned.path, "Git blob id"));
            }
        }
        if let CompanionDigest::LfsSha256(expected) = &self.planned.digest {
            if !sha256.eq_ignore_ascii_case(expected) {
                return Err(integrity_mismatch(&self.planned.path, "SHA-256"));
            }
        }
        Ok(sha256)
    }
}

/// Whether every planned file is staged and verifies. Blocking.
fn staged_files_verify(stage_dir: &Path, files: &[PlannedCompanion]) -> bool {
    files
        .iter()
        .all(|file| verify_file(&staged_path(stage_dir, &file.path), file).is_ok())
}

fn companion_operation_key(model_key: &str, plan: &CompanionFetchPlan) -> String {
    let mut hasher = Sha256::new();
    hasher.update(model_key.as_bytes());
    hasher.update(b"\0");
    hasher.update(plan.repo_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(plan.revision.as_str().as_bytes());
    for file in &plan.files {
        hasher.update(b"\0");
        hasher.update(file.path.as_bytes());
    }
    hex::encode(hasher.finalize())
}

fn companion_manifest(plan: &CompanionFetchPlan) -> Result<ArtifactManifest> {
    let invalid = |error: crate::acquisition::ManifestValidationError| PumasError::Validation {
        field: "companion_files.manifest".into(),
        message: error.to_string(),
    };
    let revision = ArtifactRevisionEvidence::new(
        "huggingface.commit",
        plan.revision.as_str(),
        RevisionStrength::Immutable,
    )
    .map_err(invalid)?;
    let source =
        ArtifactSourceIdentity::new("huggingface", &plan.repo_id, revision).map_err(invalid)?;
    let files = plan
        .files
        .iter()
        .map(|file| {
            match &file.digest {
                CompanionDigest::LfsSha256(sha256) => ArtifactFile::new(
                    &file.path,
                    &file.path,
                    Some(file.size),
                    Some(Sha256Evidence::new("huggingface.lfs.sha256", sha256).map_err(invalid)?),
                    FileVerificationRequirement::Sha256,
                ),
                // The Git blob id is checked after transfer, before placement.
                CompanionDigest::GitBlob(_) => ArtifactFile::new(
                    &file.path,
                    &file.path,
                    Some(file.size),
                    None,
                    FileVerificationRequirement::SizeAndImmutableRevision,
                ),
            }
            .map_err(invalid)
        })
        .collect::<Result<Vec<_>>>()?;
    ArtifactManifest::new(source, files).map_err(invalid)
}

/// Backfills are not paused or cancelled; transfer retries follow the
/// shared policy and its delays.
struct BackfillHost;

#[async_trait::async_trait]
impl HttpAttemptHost for BackfillHost {
    async fn pause_requested(&self) {
        std::future::pending::<()>().await;
    }
    fn pause_requested_now(&self) -> bool {
        false
    }
    fn cancel_requested(&self) -> bool {
        false
    }
    async fn record_progress(&mut self, _downloaded_for_file: u64) -> Result<()> {
        Ok(())
    }
}

#[async_trait::async_trait]
impl AcquisitionHost for BackfillHost {
    async fn retry(
        &mut self,
        _attempt: u32,
        delay: Option<Duration>,
        error: Option<&str>,
    ) -> Result<()> {
        if let (Some(delay), Some(error)) = (delay, error) {
            warn!(
                "Companion backfill transfer retrying in {:.1}s: {error}",
                delay.as_secs_f64()
            );
        }
        Ok(())
    }
}

/// Place staged files into `model_dir`. Each file is copied to a hidden
/// temporary file beside its target, synced, verified against the Hub's
/// published hash, and then linked into place without replacing anything,
/// so a failed copy never leaves a partial file that looks stored. Existing
/// files stay authoritative. Returns the paths written. Blocking.
pub(crate) fn place_companions(
    model_dir: &Path,
    stage_dir: &Path,
    files: &[PlannedCompanion],
) -> Result<Vec<String>> {
    let mut placed = Vec::new();
    for file in files {
        let path = file.path.as_str();
        if !crate::model_library::companion_files::is_companion_candidate(path)
            || path
                .split('/')
                .any(|component| component.is_empty() || component == "..")
        {
            return Err(PumasError::Validation {
                field: "companion_files.path".into(),
                message: format!("{path} is not a placeable companion path"),
            });
        }
        let target = staged_path(model_dir, path);
        if target.symlink_metadata().is_ok() {
            continue;
        }
        let parent = target.parent().unwrap_or(model_dir);
        std::fs::create_dir_all(parent)?;
        let name = target
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let temporary = parent.join(format!(".{name}.{}.companion-tmp", uuid::Uuid::new_v4()));
        let outcome = (|| -> Result<bool> {
            let mut source = std::fs::File::open(staged_path(stage_dir, path))?;
            let mut output = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)?;
            std::io::copy(&mut source, &mut output)?;
            output.sync_all()?;
            drop(output);
            verify_file(&temporary, file)?;
            match std::fs::hard_link(&temporary, &target) {
                Ok(()) => Ok(true),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
                Err(error) => Err(PumasError::io_with_path(error, &target)),
            }
        })();
        let _ = std::fs::remove_file(&temporary);
        if outcome? {
            placed.push(file.path.clone());
        }
    }
    Ok(placed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn planned(path: &str, body: &[u8]) -> PlannedCompanion {
        use sha1::Digest as _;
        let mut hasher = sha1::Sha1::new();
        hasher.update(format!("blob {}\0", body.len()).as_bytes());
        hasher.update(body);
        PlannedCompanion {
            path: path.into(),
            kind: classify(path),
            size: body.len() as u64,
            digest: CompanionDigest::GitBlob(hex::encode(hasher.finalize())),
        }
    }

    fn stage(files: &[(&str, &[u8])]) -> tempfile::TempDir {
        let stage = tempfile::tempdir().unwrap();
        for (path, body) in files {
            let target = staged_path(stage.path(), path);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(target, body).unwrap();
        }
        stage
    }

    fn hidden_leftovers(dir: &Path) -> Vec<PathBuf> {
        walkdir::WalkDir::new(dir)
            .into_iter()
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".companion-tmp")
            })
            .map(|entry| entry.path().to_path_buf())
            .collect()
    }

    #[test]
    fn placement_never_replaces_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("README.md"), "kept").unwrap();
        let staged = stage(&[("README.md", b"new"), ("onnx/LICENSE", b"license")]);
        let placed = place_companions(
            dir.path(),
            staged.path(),
            &[
                planned("README.md", b"new"),
                planned("onnx/LICENSE", b"license"),
            ],
        )
        .unwrap();
        assert_eq!(placed, ["onnx/LICENSE"]);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("README.md")).unwrap(),
            "kept"
        );
        assert_eq!(
            std::fs::read(dir.path().join("onnx/LICENSE")).unwrap(),
            b"license"
        );
        assert!(hidden_leftovers(dir.path()).is_empty());
        let reserved = stage(&[("metadata.json", b"{}")]);
        assert!(place_companions(
            dir.path(),
            reserved.path(),
            &[planned("metadata.json", b"{}")]
        )
        .is_err());
    }

    #[test]
    fn a_failed_or_truncated_copy_never_leaves_a_file_that_looks_stored() {
        let dir = tempfile::tempdir().unwrap();
        // The staged bytes were cut short: the copy must not land.
        let truncated = stage(&[("LICENSE", b"Apache Lic")]);
        let error = place_companions(
            dir.path(),
            truncated.path(),
            &[planned("LICENSE", b"Apache License 2.0\n")],
        )
        .unwrap_err();
        assert!(
            matches!(error, PumasError::Validation { ref field, .. } if field == "companion_files.integrity")
        );
        assert!(!dir.path().join("LICENSE").exists());
        // The staged file is missing altogether: the copy fails before landing.
        let empty = stage(&[]);
        assert!(
            place_companions(dir.path(), empty.path(), &[planned("README.md", b"# card")]).is_err()
        );
        assert!(!dir.path().join("README.md").exists());
        assert!(hidden_leftovers(dir.path()).is_empty());
        // A later run places the verified file.
        let good = stage(&[("LICENSE", b"Apache License 2.0\n")]);
        assert_eq!(
            place_companions(
                dir.path(),
                good.path(),
                &[planned("LICENSE", b"Apache License 2.0\n")]
            )
            .unwrap(),
            ["LICENSE"]
        );
    }
}
