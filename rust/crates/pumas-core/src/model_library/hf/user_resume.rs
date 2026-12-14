//! A user's resume queues behind other library work instead of failing on it.
//!
//! Library scans, metadata edits, companion backfills and other library work
//! take the library root's execution grant for each change they make. A
//! resume that finds the root held waits for it to be released, then resumes
//! the paused download in place, keeping its acquisition and its bytes. Only
//! a root still held when the wait ends refuses, naming what held it.

use super::{DownloadInvocationContext, HuggingFaceClient};
use crate::model_library::library_activity::{
    describe_root_holder, user_action_waiting, ANOTHER_PROCESS,
};
use crate::model_library::types::DownloadStatus;
use crate::model_library::DownloadDestinationRoot;
use crate::{PumasError, Result};
use std::time::{Duration, Instant};

/// How long a user's resume request waits in all, retry included, for other
/// library work to release the library root. Library work holds the root for
/// one change at a time, so a resume normally gets it within moments; the
/// desktop gives a request 60 s, so this leaves the refusal time to arrive.
pub(super) const USER_RESUME_ROOT_WAIT: Duration = Duration::from_secs(20);

/// How often a waiting resume rechecks the root. A holder in this process
/// wakes the wait when it releases the root; a holder in another process
/// sends no such signal.
const ROOT_RECHECK: Duration = Duration::from_millis(250);

/// The outcome of protecting a user's resume.
pub(super) enum ResumeProtection {
    /// The context holds the library root.
    Protected(DownloadInvocationContext),
    /// The download exists but is not paused or failed (it is already
    /// running, or, for the library's own resume, still pausing), so there
    /// is nothing to resume.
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

    /// After a user's resume found nothing to resume: whether that was a
    /// pause still settling, which has now settled resumable within the
    /// resume's wait from `started`. Only then does the caller try the
    /// resume once more; any other refusal stands.
    pub(super) async fn resumable_after_pausing(
        &self,
        download_id: &str,
        started: Instant,
    ) -> bool {
        let wait = self.user_resume_root_wait();
        let mut was_pausing = false;
        loop {
            // Subscribed before the check, so a change in between wakes the wait.
            let mut updates = self.download_updates.subscribe();
            match self.resumability(download_id).await {
                Resumability::Pausing => was_pausing = true,
                Resumability::Resumable => return was_pausing,
                Resumability::Absent | Resumability::NotResumable => return false,
            }
            let remaining = wait.saturating_sub(started.elapsed());
            if remaining.is_zero() || self.download_tasks.is_closed() {
                return false;
            }
            let _ = tokio::time::timeout(remaining.min(ROOT_RECHECK), updates.recv()).await;
        }
    }

    /// Protect a resume of `download_id`. A user's resume waits for a busy
    /// root (see [`Self::protect_user_resume`]); the library's own resume of
    /// an interrupted download does not: it runs inside a library scan, which
    /// defers on a busy root and retries once the root is released.
    pub(super) async fn protect_resume(
        &self,
        context: &DownloadInvocationContext,
        download_id: &str,
        user_started: Option<Instant>,
    ) -> Result<ResumeProtection> {
        if let Some(started) = user_started {
            return self
                .protect_user_resume(context, download_id, started)
                .await;
        }
        // The download's own transfer, import or completion settlement can
        // hold the library root. Only Paused and Error downloads are
        // resumable, so for any other state a busy root answers "not
        // resumable", the same answer the unprotected path gives.
        match self.protect_download_mutation(context).await {
            Ok(protected) => Ok(ResumeProtection::Protected(protected)),
            Err(PumasError::DownloadRootBusy)
                if matches!(
                    self.resumability(download_id).await,
                    Resumability::NotResumable | Resumability::Pausing
                ) =>
            {
                Ok(ResumeProtection::NotResumable)
            }
            Err(error) => Err(error),
        }
    }

    /// Take the library root for a user's resume of `download_id`, waiting
    /// while other work holds it, within the request's wait from `started`.
    ///
    /// The uncontended path reads no download state, so it keeps the resume's
    /// lock order. Nothing is held while waiting. While waiting, background
    /// work on the library root gives way to this resume between its changes.
    /// A download that is absent keeps the immediate busy refusal; one that
    /// is neither paused, failed nor still pausing is not resumable, busy
    /// root or not.
    async fn protect_user_resume(
        &self,
        context: &DownloadInvocationContext,
        download_id: &str,
        started: Instant,
    ) -> Result<ResumeProtection> {
        let wait = self.user_resume_root_wait();
        // Marks the library root as awaited by this resume once it is refused,
        // so background work on it gives way; dropped on return, once the
        // resume holds the root or gives up.
        let mut _waiting = None;
        loop {
            // Subscribed before each try, so a release in between wakes the wait.
            let library_release = self
                .destination_root
                .as_ref()
                .map(DownloadDestinationRoot::release_signal);
            let (busy_root, mut release) = match self.protect_download_mutation(context).await {
                Ok(protected) => return Ok(ResumeProtection::Protected(protected)),
                Err(PumasError::DownloadRootBusy) => {
                    match (self.destination_root.clone(), library_release) {
                        (Some(root), Some(release)) => (root, release),
                        _ => return Err(PumasError::DownloadRootBusy),
                    }
                }
                Err(error) => return Err(error),
            };
            // Refused by a busy root: wait only while there is something to
            // resume, or a pause is settling into something to resume. The
            // state can change while waiting (cancelled, or resumed by
            // another request).
            match self.resumability(download_id).await {
                Resumability::Absent => return Err(PumasError::DownloadRootBusy),
                Resumability::NotResumable => return Ok(ResumeProtection::NotResumable),
                Resumability::Pausing | Resumability::Resumable => {}
            }
            if _waiting.is_none() {
                _waiting = Some(user_action_waiting(&busy_root));
            }
            let remaining = wait.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                // Named right after the refused grant, while its holder most
                // likely still has it. A holder here marks the root just after
                // locking it and unmarks it just before unlocking, so an
                // unmarked root is looked at once more before it is blamed on
                // another process.
                let mut holder = describe_root_holder(&busy_root);
                if holder == ANOTHER_PROCESS {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    if busy_root.held_in_this_process() {
                        holder = describe_root_holder(&busy_root);
                    }
                }
                return Err(PumasError::LibraryRootHeld {
                    refused: format!("Could not resume {}", self.download_name(download_id).await),
                    holder: holder.to_string(),
                });
            }
            let _ = tokio::time::timeout(remaining.min(ROOT_RECHECK), release.changed()).await;
        }
    }
}
