//! What the scheduler shows of itself.

use crate::cloud::ProviderStatus;
use crate::request::{Caller, Millis, Priority, RequestId, ServingKey, Who};
use crate::scheduler::{Scheduler, Waiting};
use crate::unload::{Lease, LeaseId, Protection, UnloadReason};

/// Why a request waits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitingFor {
    /// Its model is being loaded.
    ItsModel,
    /// Another model is being loaded first.
    AnotherLoad(ServingKey),
    /// This model is being unloaded, for it or for one before it.
    Unload(ServingKey),
    /// These models are in use or leased, or expect more requests, and it needs
    /// their memory.
    InUse(Vec<ServingKey>),
    /// These have to go first. They are idle, but more requests for them are
    /// expected any moment.
    ExpectsMore(Vec<ServingKey>),
    /// Its model is loaded, and makes way for this one first.
    MakesWay(ServingKey),
    /// Whether its model can be loaded gets no answer, as when a drive hangs.
    NoAnswer,
    /// Its cloud provider asked to be left alone for so long.
    ProviderOpens {
        provider: String,
        /// With requests for this model only.
        of_model: bool,
        left: Millis,
    },
    /// As many requests run at its cloud provider as the owner allows.
    ProviderLimit { provider: String, limit: usize },
    /// What is left of a budget is held by running requests.
    Money,
    /// The next decision.
    ItsTurn,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingStatus {
    pub id: RequestId,
    pub caller: Caller,
    pub key: ServingKey,
    pub waited: Millis,
    /// How much longer it may wait.
    pub left: Millis,
    pub waiting_for: WaitingFor,
    pub priority: Priority,
}

/// A model that runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedStatus {
    pub key: ServingKey,
    /// The scheduler loaded it.
    pub ours: bool,
    /// Whose requests run on it, those that never waited included. A call
    /// through a connector is nobody's.
    pub requests: Vec<Option<Who>>,
    /// How long nobody used it.
    pub idle: Millis,
    /// Why it is not unloaded now when its memory is needed.
    pub protection: Option<Protection>,
}

/// The load or unload that runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityStatus {
    pub key: ServingKey,
    pub ran: Millis,
    pub usual_time: Option<Millis>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueueStatus {
    pub waiting: Vec<WaitingStatus>,
    pub loading: Option<ActivityStatus>,
    pub unloading: Option<(ActivityStatus, UnloadReason)>,
    pub loaded: Vec<LoadedStatus>,
    pub leases: Vec<(LeaseId, Lease)>,
    pub providers: Vec<ProviderStatus>,
}

impl Scheduler {
    pub fn status(&self, now: Millis) -> QueueStatus {
        let loaded = self.observed.loaded.iter().map(|model| {
            let key = &model.key;
            let running = self.running.values().filter(|running| running.key == *key);
            let requests: Vec<_> = running.map(|running| running.whose.clone()).collect();
            let since = match requests.is_empty() {
                true => self.last_used.get(key).copied().unwrap_or(now),
                false => now,
            };
            LoadedStatus {
                key: key.clone(),
                ours: self.is_ours(key),
                requests,
                idle: now.saturating_sub(since),
                protection: self.protection(now, key),
            }
        });
        let cloud = self.cloud_waits(now).into_iter().map(|wait| WaitingStatus {
            id: wait.id,
            caller: wait.request.caller.clone(),
            key: wait.request.key.clone(),
            waited: now.saturating_sub(wait.request.arrived),
            left: wait.deadline.saturating_sub(now),
            waiting_for: wait.waiting_for,
            priority: wait.request.priority,
        });
        QueueStatus {
            waiting: self
                .turns()
                .into_iter()
                .map(|waiting| WaitingStatus {
                    id: waiting.id,
                    caller: waiting.request.caller.clone(),
                    key: waiting.request.plan.key.clone(),
                    waited: now.saturating_sub(waiting.request.arrived),
                    left: waiting.deadline.saturating_sub(now),
                    waiting_for: self.waiting_for(now, waiting),
                    priority: waiting.request.priority,
                })
                .chain(cloud)
                .collect(),
            loading: self.loading.as_ref().map(|loading| ActivityStatus {
                key: loading.plan.key.clone(),
                ran: now.saturating_sub(loading.since),
                usual_time: loading.plan.usual_time,
            }),
            unloading: self.unloading.as_ref().map(|unloading| {
                let activity = ActivityStatus {
                    key: unloading.key.clone(),
                    ran: now.saturating_sub(unloading.since),
                    usual_time: None,
                };
                (activity, unloading.reason.clone())
            }),
            loaded: loaded.collect(),
            leases: (self.leases.iter())
                .filter(|(_, lease)| lease.until > now)
                .map(|(id, lease)| (*id, lease.clone()))
                .collect(),
            providers: self.providers(now),
        }
    }

    fn waiting_for(&self, now: Millis, waiting: &Waiting) -> WaitingFor {
        let request = &waiting.request;
        let mut loaded = self.observed.loaded.iter();
        if let Some(left) = loaded.find(|model| model.leaves && request.is_for(&model.key)) {
            return WaitingFor::Unload(left.key.clone());
        }
        let mut loaded = self.observed.loaded.iter().map(|model| &model.key);
        let first = loaded
            .find(|key| request.is_for(key))
            .and_then(|key| self.waits_for_way(now, key, waiting));
        if let Some(first) = first {
            return WaitingFor::MakesWay(first.clone());
        }
        let own = self.loading.iter().map(|loading| &loading.plan.key);
        let mut loads = own.chain(&self.observed.loading);
        match &self.loading {
            _ if loads.any(|key| request.is_for(key)) => WaitingFor::ItsModel,
            _ if self.silent.contains(&request.plan.key) => WaitingFor::NoAnswer,
            Some(loading) => WaitingFor::AnotherLoad(loading.plan.key.clone()),
            None => match (self.observed.loading.first(), &self.unloading) {
                (Some(other), _) => WaitingFor::AnotherLoad(other.clone()),
                (None, Some(unloading)) => WaitingFor::Unload(unloading.key.clone()),
                (None, None) => match self.held_up.get(&request.plan.key) {
                    Some(all) => {
                        let used = |key: &&ServingKey| self.protection(now, key).is_some();
                        let used: Vec<_> = all.iter().filter(used).cloned().collect();
                        match used.is_empty() {
                            true => WaitingFor::ExpectsMore(all.clone()),
                            false => WaitingFor::InUse(used),
                        }
                    }
                    None => WaitingFor::ItsTurn,
                },
            },
        }
    }
}
