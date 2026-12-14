//! Long-running library work in this process, named while it runs, and the
//! user actions waiting for it.
//!
//! Library work takes the library root's execution grant for each change it
//! makes. A user action that finds the root held waits for it, and background
//! work that sees a user action waiting gives way between changes. A user
//! action still refused after waiting names what held the root from this
//! registry, instead of a generic "busy".

use super::download_recovery::{DownloadDestinationRoot, FilesystemIdentity};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, PoisonError};

/// Background library work that can hold the library root while it runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LibraryActivity {
    /// Reconciliation of the library with the files on disk.
    Scan,
    /// Fetching a model's missing companion files (card, license, code).
    CompanionBackfill,
    /// Repairing where models are filed.
    ConsistencyRepair,
}

impl LibraryActivity {
    fn description(self) -> &'static str {
        match self {
            Self::Scan => "a library scan",
            Self::CompanionBackfill => "a companion file backfill",
            Self::ConsistencyRepair => "a library consistency repair",
        }
    }
}

type Running = Vec<(u64, FilesystemIdentity, LibraryActivity)>;
static RUNNING: LazyLock<Mutex<Running>> = LazyLock::new(Default::default);
static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// Marks an activity as running until dropped.
#[must_use = "the activity is running only while the guard is held"]
pub(crate) struct LibraryActivityGuard(u64);

impl Drop for LibraryActivityGuard {
    fn drop(&mut self) {
        RUNNING
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(id, _, _)| *id != self.0);
    }
}

/// Record `activity` as running on `root` until the returned guard is
/// dropped.
pub(crate) fn begin(
    activity: LibraryActivity,
    root: &DownloadDestinationRoot,
) -> LibraryActivityGuard {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    RUNNING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push((id, root.root_identity(), activity));
    LibraryActivityGuard(id)
}

/// [`begin`] on `library`'s root. A library without a mutation authority
/// changes nothing, so nothing is recorded.
pub(crate) fn begin_on(
    activity: LibraryActivity,
    library: &super::ModelLibrary,
) -> Option<LibraryActivityGuard> {
    let authority = library.mutation_authority().ok()?;
    Some(begin(activity, authority.root()))
}

/// User actions waiting for each library root in this process.
static USER_ACTIONS_WAITING: LazyLock<Mutex<HashMap<FilesystemIdentity, usize>>> =
    LazyLock::new(Default::default);

/// Marks a user action as waiting for a library root until dropped.
#[must_use = "the action is waiting only while the guard is held"]
pub(crate) struct UserActionWaiting(FilesystemIdentity);

impl Drop for UserActionWaiting {
    fn drop(&mut self) {
        let mut waiting = USER_ACTIONS_WAITING
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = waiting.get_mut(&self.0) {
            *count -= 1;
            if *count == 0 {
                waiting.remove(&self.0);
            }
        }
    }
}

/// Record that a user action is waiting for `root`, until the returned guard
/// is dropped.
pub(crate) fn user_action_waiting(root: &DownloadDestinationRoot) -> UserActionWaiting {
    let identity = root.root_identity();
    *USER_ACTIONS_WAITING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(identity)
        .or_default() += 1;
    UserActionWaiting(identity)
}

/// Whether background work on `root` should give way: a user action in this
/// process is waiting for it. Background work checks this between the
/// changes it makes and defers what is left, as it does for a busy root.
pub(crate) fn should_yield_to_user(root: &DownloadDestinationRoot) -> bool {
    USER_ACTIONS_WAITING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains_key(&root.root_identity())
}

/// The most recently started activity still running on `root`.
fn latest_on(root: &DownloadDestinationRoot) -> Option<LibraryActivity> {
    let identity = root.root_identity();
    RUNNING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .rev()
        .find(|(_, running_on, _)| *running_on == identity)
        .map(|(_, _, activity)| *activity)
}

/// The holder named when `root` is held in this process by work that is not
/// a registered activity, such as a metadata edit or an import.
pub(crate) const OTHER_LIBRARY_WORK: &str = "other library work";
/// The holder named when `root` is held by another process.
pub(crate) const ANOTHER_PROCESS: &str = "another Pumas process";

/// What most likely holds `root`, for a user action that found it busy.
/// Read right after the refused grant: a holder can release at any time, and
/// a registered activity can be between the changes it holds the root for.
pub(crate) fn describe_root_holder(root: &DownloadDestinationRoot) -> &'static str {
    if !root.held_in_this_process() {
        ANOTHER_PROCESS
    } else {
        latest_on(root).map_or(OTHER_LIBRARY_WORK, LibraryActivity::description)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_latest_activity_on_the_held_root_is_named_until_its_guard_drops() {
        let temp = tempfile::TempDir::new().unwrap();
        let other = tempfile::TempDir::new().unwrap();
        let root = DownloadDestinationRoot::open(temp.path()).unwrap();
        let other = DownloadDestinationRoot::open(other.path()).unwrap();
        assert_eq!(describe_root_holder(&root), ANOTHER_PROCESS);

        let grant = root.try_acquire_execution_grant().unwrap();
        assert_eq!(describe_root_holder(&root), OTHER_LIBRARY_WORK);
        let scan = begin(LibraryActivity::Scan, &root);
        let backfill = begin(LibraryActivity::CompanionBackfill, &root);
        let elsewhere = begin(LibraryActivity::ConsistencyRepair, &other);
        assert_eq!(describe_root_holder(&root), "a companion file backfill");
        drop(backfill);
        assert_eq!(describe_root_holder(&root), "a library scan");
        drop(scan);
        assert_eq!(describe_root_holder(&root), OTHER_LIBRARY_WORK);
        drop(elsewhere);
        drop(grant);
        assert_eq!(describe_root_holder(&root), ANOTHER_PROCESS);
    }

    #[test]
    fn background_work_on_a_root_yields_while_a_user_action_waits_for_it() {
        let temp = tempfile::TempDir::new().unwrap();
        let other = tempfile::TempDir::new().unwrap();
        let root = DownloadDestinationRoot::open(temp.path()).unwrap();
        let other = DownloadDestinationRoot::open(other.path()).unwrap();
        assert!(!should_yield_to_user(&root));

        let first = user_action_waiting(&root);
        let second = user_action_waiting(&root);
        assert!(should_yield_to_user(&root));
        assert!(
            !should_yield_to_user(&other),
            "only work on that root yields"
        );
        drop(first);
        assert!(
            should_yield_to_user(&root),
            "until every waiting action is done"
        );
        drop(second);
        assert!(!should_yield_to_user(&root));
    }
}
