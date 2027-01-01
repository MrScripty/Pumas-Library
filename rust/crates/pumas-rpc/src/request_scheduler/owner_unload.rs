//! Unloads the owner asks for, scheduling on or off: one at a time for a model,
//! and the requests that still run on it. What is done for one is in
//! `handlers::serving_unload`.

use super::{lock, RequestScheduler};
use pumas_scheduler::ServingKey;
use serde_json::Value;
use tokio::sync::{futures::Notified, watch};

/// One that goes on.
pub(super) struct Running {
    force: watch::Sender<bool>,
    told: watch::Receiver<Option<Value>>,
}

/// What an owner's wish to unload a model comes to.
pub(crate) enum OwnerUnloads {
    /// It is to be carried out.
    Begun(OwnerUnload),
    /// The model is being unloaded already.
    Joined(Joined),
}

/// The right to unload a model for the owner, until this is dropped.
#[must_use]
pub(crate) struct OwnerUnload {
    scheduler: RequestScheduler,
    key: ServingKey,
    forced: watch::Receiver<bool>,
    told: watch::Sender<Option<Value>>,
}

impl OwnerUnload {
    pub(crate) fn is_forced(&self) -> bool {
        *self.forced.borrow()
    }

    /// Resolves once the owner does not want to wait.
    pub(crate) async fn forced(&self) {
        // The sender lives as long as this.
        let _ = self.forced.clone().wait_for(|forced| *forced).await;
    }

    /// Everyone who asked for it is told this.
    pub(crate) fn ended(self, told: Value) {
        self.told.send_replace(Some(told));
    }

    /// How many requests run on the model.
    pub(crate) fn running(&self) -> usize {
        self.scheduler.core().rules.runs_on(&self.key).len()
    }

    /// The end of any request from here on.
    pub(crate) fn a_request_ends(&self) -> Notified<'_> {
        self.scheduler.0.left.notified()
    }

    /// End the requests that run on the model.
    pub(crate) fn stop_requests(&self) {
        let ends: Vec<_> = {
            let core = self.scheduler.core();
            let running = core.rules.runs_on(&self.key).into_iter();
            running
                .filter_map(|id| core.ends.get(&id).cloned())
                .collect()
        };
        ends.iter().for_each(|end| end.stop());
    }
}

impl Drop for OwnerUnload {
    fn drop(&mut self) {
        lock(&self.scheduler.0.owner_unloads).remove(&self.key);
    }
}

/// An unload that somebody else asked for before.
pub(crate) struct Joined(watch::Receiver<Option<Value>>);

impl Joined {
    /// What it came to. None when it broke off.
    pub(crate) async fn ended(mut self) -> Option<Value> {
        self.0.wait_for(Option::is_some).await.ok()?.clone()
    }
}

impl RequestScheduler {
    /// The owner wants the model unloaded; `force`: without waiting for its
    /// requests, also if an unload waits for them already.
    pub(crate) fn unload_by_owner(&self, key: ServingKey, force: bool) -> OwnerUnloads {
        let mut unloads = lock(&self.0.owner_unloads);
        if let Some(running) = unloads.get(&key) {
            if force {
                running.force.send_replace(true);
            }
            return OwnerUnloads::Joined(Joined(running.told.clone()));
        }
        let (force, forced) = watch::channel(force);
        let (tell, told) = watch::channel(None);
        unloads.insert(key.clone(), Running { force, told });
        OwnerUnloads::Begun(OwnerUnload {
            scheduler: self.clone(),
            key,
            forced,
            told: tell,
        })
    }
}
