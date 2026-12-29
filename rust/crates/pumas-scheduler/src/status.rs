//! What the scheduler shows of itself.

use crate::request::{Caller, Millis, RequestId, ServingKey};
use crate::scheduler::Scheduler;

/// Why a request waits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitingFor {
    /// Its model is being loaded.
    ItsModel,
    /// Another model is being loaded first.
    AnotherLoad(ServingKey),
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

/// The load that runs.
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
    /// How many requests run on each model, those that never waited included.
    pub running: Vec<(ServingKey, usize)>,
}

impl Scheduler {
    pub fn status(&self, now: Millis) -> QueueStatus {
        let mut running: Vec<(ServingKey, usize)> = Vec::new();
        for key in self.running.values() {
            match running.iter_mut().find(|(other, _)| other == key) {
                Some((_, count)) => *count += 1,
                None => running.push((key.clone(), 1)),
            }
        }
        running.sort();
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
                    waiting_for: self.waiting_for(&waiting.request.plan.key),
                })
                .collect(),
            loading: self.loading.as_ref().map(|loading| ActivityStatus {
                key: loading.plan.key.clone(),
                ran: now.saturating_sub(loading.since),
                usual_time: loading.plan.usual_time,
            }),
            running,
        }
    }

    fn waiting_for(&self, key: &ServingKey) -> WaitingFor {
        match &self.loading {
            _ if self.observed.loading.contains(key) => WaitingFor::ItsModel,
            Some(loading) if loading.plan.key == *key => WaitingFor::ItsModel,
            Some(loading) => WaitingFor::AnotherLoad(loading.plan.key.clone()),
            None => match self.observed.loading.first() {
                Some(other) => WaitingFor::AnotherLoad(other.clone()),
                None => WaitingFor::ItsTurn,
            },
        }
    }
}
