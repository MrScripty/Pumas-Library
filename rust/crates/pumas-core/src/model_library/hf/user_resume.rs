//! A user's resume queues behind other library work instead of failing on it.
//!
//! Library scans, metadata edits, companion backfills and other library work
//! take the library root's execution grant, mostly for one change at a time
//! (a scan's duplicate cleanup holds it for its whole pass). A resume that
//! finds the root held waits for it to be released, then resumes the paused
//! download in place, keeping its acquisition and its bytes. Only a root
//! still held when the wait ends refuses, naming what held it.

use super::lifecycle::TaskRole;
use super::types::DownloadState;
use super::{DownloadInvocationContext, HuggingFaceClient};
use crate::model_library::library_activity::{
    describe_root_holder, user_action_waiting, ANOTHER_PROCESS,
};
use crate::model_library::types::DownloadStatus;
use crate::model_library::DownloadDestinationRoot;
use crate::{PumasError, Result};
use std::time::{Duration, Instant};

/// How long a user's resume request waits in all, retry included, for other
/// library work to release the library root. Library work mostly holds the
/// root for one change at a time, so a resume normally gets it within
/// moments, and the wait also covers a duplicate cleanup pass; the desktop
/// gives a request 60 s, so this leaves the refusal time to arrive.
pub(super) const USER_RESUME_ROOT_WAIT: Duration = Duration::from_secs(20);

/// How often a waiting resume rechecks the root. A holder in this process
/// wakes the wait when it releases the root; a holder in another process
/// sends no such signal.
const ROOT_RECHECK: Duration = Duration::from_millis(250);

/// Who has a download go on.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ResumedBy {
    /// A person, who also decides about an earlier pause.
    Person,
    /// Pumas, for a download that stopped without a person's doing.
    Itself,
}

impl ResumedBy {
    pub(super) fn may_resume(self, state: &DownloadState) -> bool {
        self == Self::Person || !state.pause_flag.load(std::sync::atomic::Ordering::Acquire)
    }
}

/// The outcome of protecting a user's resume.
pub(super) enum ResumeProtection {
    /// The context holds the library root.
    Protected(DownloadInvocationContext),
    /// There is nothing to resume: the download is neither paused nor
    /// failed (it is already running, or, for the library's own resume,
    /// still pausing), or it went away while a user's resume waited.
    NotResumable,
}

/// Noted by a user's resume try that found no pause settling: the download
/// was running, finished, cancelled, gone, or paused with no task left. A
/// retry would not change that answer, and a pause sent since must not be
/// undone by this request.
#[derive(Clone, Default)]
pub(super) struct RefusalStands(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl RefusalStands {
    pub(super) fn note(&self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    pub(super) fn stands(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// Whether a user's resume that found nothing to resume is tried again.
pub(super) enum ResumeRetry {
    /// A pause was settling and has settled resumable.
    Retry,
    /// The download was already resumable when looked at, so the refusal
    /// had another cause. One more try is made only while the root is free:
    /// a refusal that stands is answered at once, not after a wait.
    RetryIfFree,
    /// The refusal stands.
    No,
}

enum WorkerState {
    /// No task runs for the download, or its worker has finished.
    Gone,
    /// The download's worker is still exiting after a pause, or its exit is
    /// still being settled.
    WindingDown,
    /// Another task owns the download.
    Other,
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

    /// When a user's resume request starting now stops waiting for the
    /// library root. A try with a deadline already reached takes a free root
    /// but does not wait for a held one.
    pub(super) fn user_resume_deadline(&self) -> Instant {
        Instant::now() + self.user_resume_root_wait()
    }

    /// The answer of a user's resume retried after its download settled. A
    /// download gone by then has nothing to resume; the immediate busy
    /// refusal of an absent download belongs to the request's first try. A
    /// try made only if the root was free stays a refusal when it was not.
    pub(super) async fn retried_resume_answer(
        &self,
        download_id: &str,
        retry: &ResumeRetry,
        answer: Result<bool>,
    ) -> Result<bool> {
        match answer {
            Err(PumasError::DownloadRootBusy)
                if matches!(self.resumability(download_id).await, Resumability::Absent) =>
            {
                Ok(false)
            }
            Err(PumasError::LibraryRootHeld { .. })
                if matches!(retry, ResumeRetry::RetryIfFree) =>
            {
                Ok(false)
            }
            answer => answer,
        }
    }

    /// Note when the download, read once a user's resume holds the root, has
    /// no pause settling: it is neither paused, failed nor pausing, or it is
    /// paused or failed with no task left in custody. A refusal by this try
    /// then has a cause a retry would meet again.
    pub(super) async fn note_if_refusal_stands(&self, download_id: &str, stands: &RefusalStands) {
        let settled = match self.resumability(download_id).await {
            Resumability::NotResumable | Resumability::Absent => true,
            Resumability::Resumable => self.download_tasks.peek(download_id).is_none(),
            Resumability::Pausing => false,
        };
        if settled {
            stands.note();
        }
    }

    /// Whether the download has a worker, or the settlement of one, in task
    /// custody. Reads custody only, not download state, so it keeps the
    /// resume's lock order.
    pub(super) fn has_worker(&self, download_id: &str) -> bool {
        self.download_tasks.peek(download_id).is_some_and(|task| {
            matches!(task.role, TaskRole::Worker | TaskRole::TerminalProjection)
        })
    }

    /// Where the download's own task stands after a refused resume.
    fn worker_state(&self, download_id: &str) -> WorkerState {
        match self.download_tasks.peek(download_id) {
            None => WorkerState::Gone,
            // A paused worker that exited is settled by a terminal
            // projection, which the next resume observes.
            Some(task) if matches!(task.role, TaskRole::Worker | TaskRole::TerminalProjection) => {
                if task.finished {
                    WorkerState::Gone
                } else {
                    WorkerState::WindingDown
                }
            }
            // A recovery, cancel or admission transition owns the download;
            // the resume's refusal stands.
            Some(_) => WorkerState::Other,
        }
    }

    /// Marks the library root as awaited by a user's resume while it waits
    /// for a pause to settle and retries, so background work does not take
    /// the root the settled pause releases.
    pub(super) fn awaiting_library_root(
        &self,
    ) -> Option<crate::model_library::library_activity::UserActionWaiting> {
        self.destination_root.as_ref().map(user_action_waiting)
    }

    /// After a user's resume found nothing to resume: whether to try once
    /// more. A resume sent while a pause was settling (still pausing, or
    /// paused with its worker not yet exited) waits, until the resume's
    /// `deadline`, for the download to settle paused or failed with its
    /// worker gone, and is tried again. A download already settled when
    /// first looked at may have settled just after the first try looked, so
    /// it is tried again only while the root is free. One owned by a
    /// recovery, cancel or admission transition is not retried.
    pub(super) async fn resume_retry(
        &self,
        download_id: &str,
        deadline: Instant,
        worker_before: bool,
    ) -> ResumeRetry {
        // A worker present before the first try means that try may have met a
        // pause still settling, even if it has settled by now.
        let mut settling = worker_before;
        loop {
            // Subscribed before the check, so a change in between wakes the wait.
            let mut updates = self.download_updates.subscribe();
            match self.resumability(download_id).await {
                Resumability::Pausing => settling = true,
                Resumability::Resumable => match self.worker_state(download_id) {
                    WorkerState::Gone if settling => return ResumeRetry::Retry,
                    WorkerState::Gone => return ResumeRetry::RetryIfFree,
                    WorkerState::WindingDown => settling = true,
                    WorkerState::Other => return ResumeRetry::No,
                },
                Resumability::Absent | Resumability::NotResumable => return ResumeRetry::No,
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() || self.download_tasks.is_closed() {
                return ResumeRetry::No;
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
        user_deadline: Option<Instant>,
    ) -> Result<ResumeProtection> {
        if let Some(deadline) = user_deadline {
            return self
                .protect_user_resume(context, download_id, deadline)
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
    /// while other work holds it, until the request's `deadline`.
    ///
    /// The uncontended path reads no download state, so it keeps the resume's
    /// lock order. Nothing is held while waiting. While waiting, background
    /// work on the library root gives way to this resume between its changes.
    /// A download that is absent keeps the immediate busy refusal, and one
    /// that goes away during the wait is not resumable; one that is neither
    /// paused, failed nor still pausing is not resumable, busy root or not.
    async fn protect_user_resume(
        &self,
        context: &DownloadInvocationContext,
        download_id: &str,
        deadline: Instant,
    ) -> Result<ResumeProtection> {
        // Marks the library root as awaited by this resume once it is refused,
        // so background work on it gives way; dropped on return, once the
        // resume holds the root or gives up.
        let mut waiting_mark = None;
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
                Resumability::Absent if waiting_mark.is_none() => {
                    return Err(PumasError::DownloadRootBusy)
                }
                Resumability::Absent => return Ok(ResumeProtection::NotResumable),
                Resumability::NotResumable => return Ok(ResumeProtection::NotResumable),
                Resumability::Pausing | Resumability::Resumable => {}
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            // Only a resume that will wait asks background work to give way.
            if waiting_mark.is_none() && !remaining.is_zero() {
                waiting_mark = Some(user_action_waiting(&busy_root));
            }
            if remaining.is_zero() {
                // Named right after the refused grant, while its holder most
                // likely still has it. A holder here marks the root just after
                // locking it and unmarks it just before unlocking, so an
                // unmarked root is looked at once more, and tried once more,
                // before it is blamed on another process: a holder here may
                // just have released it.
                let mut holder = describe_root_holder(&busy_root);
                if holder == ANOTHER_PROCESS {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    if busy_root.held_in_this_process() {
                        holder = describe_root_holder(&busy_root);
                    } else {
                        match self.protect_download_mutation(context).await {
                            Ok(protected) => return Ok(ResumeProtection::Protected(protected)),
                            Err(PumasError::DownloadRootBusy) => {}
                            Err(error) => return Err(error),
                        }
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
