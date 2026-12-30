//! What the scheduler shows of itself.

use crate::request::{Caller, Millis, Request, RequestId, ServingKey, Who};
use crate::scheduler::Scheduler;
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
    /// These models are in use or leased, and it needs their memory.
    InUse(Vec<ServingKey>),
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
}

impl Scheduler {
    pub fn status(&self, now: Millis) -> QueueStatus {
        let loaded = self.observed.loaded.iter().map(|model| {
            let key = &model.key;
            let running = self.running.values().filter(|(used, _)| used == key);
            let requests: Vec<_> = running.map(|(_, whose)| whose.clone()).collect();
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
        QueueStatus {
            waiting: self
                .waiting
                .iter()
                .map(|waiting| WaitingStatus {
                    id: waiting.id,
                    caller: waiting.request.caller.clone(),
                    key: waiting.request.plan.key.clone(),
                    waited: now.saturating_sub(waiting.request.arrived),
                    left: waiting.deadline.saturating_sub(now),
                    waiting_for: self.waiting_for(&waiting.request),
                })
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
        }
    }

    fn waiting_for(&self, request: &Request) -> WaitingFor {
        let own = self.loading.iter().map(|loading| &loading.plan.key);
        let mut loads = own.chain(&self.observed.loading);
        match &self.loading {
            _ if loads.any(|key| request.is_for(key)) => WaitingFor::ItsModel,
            Some(loading) => WaitingFor::AnotherLoad(loading.plan.key.clone()),
            None => match (self.observed.loading.first(), &self.unloading) {
                (Some(other), _) => WaitingFor::AnotherLoad(other.clone()),
                (None, Some(unloading)) => WaitingFor::Unload(unloading.key.clone()),
                (None, None) => match self.held_up.get(&request.plan.key) {
                    Some(used) => WaitingFor::InUse(used.clone()),
                    None => WaitingFor::ItsTurn,
                },
            },
        }
    }
}
