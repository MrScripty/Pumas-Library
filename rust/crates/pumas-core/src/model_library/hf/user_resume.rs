//! A user's resume queues behind other library work instead of failing on it.
//!
//! Library scans, metadata edits, companion backfills and other library work
//! take the library root's execution grant for each change they make. A
//! resume that finds the root held waits for it to be released, then resumes
//! the paused download in place, keeping its acquisition and its bytes. Only
//! a root still held when the wait ends refuses, naming what held it.

use super::{DownloadInvocationContext, HuggingFaceClient};
use crate::model_library::library_activity::{describe_root_holder, user_action_waiting};
use crate::model_library::types::DownloadStatus;
use crate::model_library::DownloadDestinationRoot;
use crate::{PumasError, Result};
use std::time::{Duration, Instant};

/// How long a user's resume waits for other library work to release the
/// library root. Library work holds the root for one change at a time, so a
/// resume normally gets it within moments; the desktop gives a request 60 s,
/// so this leaves the refusal time to arrive as a reason.
pub(super) const USER_RESUME_ROOT_WAIT: Duration = Duration::from_secs(20);

/// How often a waiting resume rechecks the root. A holder in this process
/// wakes the wait when it releases the root; a holder in another process
/// sends no such signal.
const ROOT_RECHECK: Duration = Duration::from_millis(250);

/// The outcome of protecting a user's resume.
pub(super) enum ResumeProtection {
    /// The context holds the library root and the download's volume root.
    Protected(DownloadInvocationContext),
    /// The download exists but is not paused or failed (it is still
    /// pausing, or already running), so there is nothing to resume.
    NotResumable,
}

enum Resumability {
    Absent,
    /// A pause is still settling: the worker is winding down.
    Pausing,
    NotResumable,
    Resumable,
}

impl HuggingFaceClient {
    fn user_resume_root_wait(&self) -> Duration {
        #[cfg(test)]
        if let Some(wait) = *self
            .user_resume_root_wait
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            return wait;
        }
        USER_RESUME_ROOT_WAIT
    }

    #[cfg(test)]
    pub(crate) fn set_user_resume_root_wait(&self, wait: Duration) {
        *self
            .user_resume_root_wait
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(wait);
    }

    async fn resumability(&self, download_id: &str) -> Resumability {
        match self.downloads.read().await.get(download_id) {
            None => Resumability::Absent,
            Some(state)
                if matches!(state.status, DownloadStatus::Paused | DownloadStatus::Error) =>
            {
                Resumability::Resumable
            }
            Some(state) if state.status == DownloadStatus::Pausing => Resumability::Pausing,
            Some(_) => Resumability::NotResumable,
        }
    }

    /// The name the user knows the download by.
    async fn download_name(&self, download_id: &str) -> String {
        let downloads = self.downloads.read().await;
        let Some(state) = downloads.get(download_id) else {
            return download_id.to_string();
        };
        state
            .download_request
            .as_ref()
            .map(|request| request.official_name.trim())
            .filter(|name| !name.is_empty())
            .unwrap_or(&state.repo_id)
            .to_string()
    }

    /// Wait, within `wait` of `started`, for a pause still settling. The
    /// resume then follows it instead of finding nothing to resume.
    async fn settle_pause(&self, download_id: &str, started: Instant, wait: Duration) {
        loop {
            // Subscribed before the check, so a change in between wakes the wait.
            let mut updates = self.download_updates.subscribe();
            let remaining = wait.saturating_sub(started.elapsed());
            if remaining.is_zero()
                || !matches!(self.resumability(download_id).await, Resumability::Pausing)
            {
                return;
            }
            let _ = tokio::time::timeout(remaining.min(ROOT_RECHECK), updates.recv()).await;
        }
    }

    /// Take the library root, then the download's volume root, for a user's
    /// resume of `download_id`, waiting while other work holds either and
    /// while a pause of the download is still settling.
    ///
    /// Nothing is held while waiting: a busy volume root releases the library
    /// root first, so a holder that needs both is never blocked by the wait.
    /// A download that is absent keeps the immediate busy refusal; one that
    /// is not paused or failed is not resumable, busy root or not.
    pub(super) async fn protect_user_resume(
        &self,
        context: &DownloadInvocationContext,
        download_id: &str,
    ) -> Result<ResumeProtection> {
        let started = Instant::now();
        let wait = self.user_resume_root_wait();
        self.settle_pause(download_id, started, wait).await;
        // Background library work gives way between its changes while this
        // resume waits; dropped on return, once the resume holds the root.
        let _waiting = self.destination_root.as_ref().map(user_action_waiting);
        loop {
            // Subscribed before each try, so a release in between wakes the wait.
            let library_release = self
                .destination_root
                .as_ref()
                .map(DownloadDestinationRoot::release_signal);
            let (busy_root, mut release) = match self.protect_download_mutation(context).await {
                Ok(protected) => {
                    let destination = self
                        .downloads
                        .read()
                        .await
                        .get(download_id)
                        .and_then(|state| state.destination.as_ref())
                        .map(|destination| destination.capability().execution_root());
                    let Some(volume_root) = destination else {
                        return Ok(ResumeProtection::Protected(protected));
                    };
                    let volume_release = volume_root.release_signal();
                    match protected.with_root_grant(volume_root.clone()).await {
                        Ok(protected) => return Ok(ResumeProtection::Protected(protected)),
                        Err(PumasError::DownloadRootBusy) => (volume_root, volume_release),
                        Err(error) => return Err(error),
                    }
                }
                Err(PumasError::DownloadRootBusy) => match self.resumability(download_id).await {
                    Resumability::Absent => return Err(PumasError::DownloadRootBusy),
                    Resumability::NotResumable | Resumability::Pausing => {
                        return Ok(ResumeProtection::NotResumable)
                    }
                    Resumability::Resumable => {
                        match (self.destination_root.clone(), library_release) {
                            (Some(root), Some(release)) => (root, release),
                            _ => return Err(PumasError::DownloadRootBusy),
                        }
                    }
                },
                Err(error) => return Err(error),
            };
            let remaining = wait.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                // Named right after the refused grant, while its holder most
                // likely still has it.
                let holder = describe_root_holder(&busy_root);
                return Err(PumasError::LibraryRootHeld {
                    refused: format!("Could not resume {}", self.download_name(download_id).await),
                    holder: holder.to_string(),
                });
            }
            let _ = tokio::time::timeout(remaining.min(ROOT_RECHECK), release.changed()).await;
        }
    }
}
