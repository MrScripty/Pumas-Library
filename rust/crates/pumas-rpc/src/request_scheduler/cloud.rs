//! When a request goes to its cloud provider. It does without the driver: each
//! request that waits looks at the clock itself, so nothing that is read of the
//! local runtimes can hold it up.

use super::{
    quitting, refusal_for, slot, who, Answer, Core, RequestScheduler, ScheduleRefusal, QUITTING,
};
use crate::access::Caller;
use crate::contract::model_operations::ErrorCode;
use crate::handlers::remote_models;
use crate::request_record::RequestRecord;
use crate::server::AppState;
use chrono::{DateTime, TimeDelta, Utc};
use pumas_library::access::OperationName;
use pumas_library::remote_providers::DiscoveredRemoteModel;
use pumas_scheduler::{
    CloudRequest, CloudTurn, Decision, Millis, Priority, RequestId, ServingKey, Who, Why,
};
use std::time::Duration;
use tokio::sync::{oneshot, watch};

/// What is kept of a waiting cloud request beside the rules.
pub(super) struct CloudWaiter {
    pub(super) who: Who,
    pub(super) group: Option<String>,
    pub(super) priority: Priority,
    pub(super) answer: oneshot::Sender<Answer>,
}

/// How long it is until then, if that is still ahead.
fn left_until(time: Option<&str>) -> Option<Millis> {
    let left = DateTime::parse_from_rfc3339(time?).ok()?.to_utc() - Utc::now();
    // Both clocks are read in whole milliseconds, and it must not end early.
    (left > TimeDelta::zero()).then(|| left.num_milliseconds() as Millis + 2)
}

/// Why the caller may no longer use the model, once that is so.
async fn loses_access(
    state: &AppState,
    caller: &Caller,
    model: &DiscoveredRemoteModel,
    operation: &[OperationName],
) -> String {
    let Ok(policy) = state.api.access_policy() else {
        return std::future::pending().await;
    };
    let mut changes = policy.subscribe();
    loop {
        if let Some(denial) = remote_models::denied(state, model, &policy, caller, operation) {
            return caller.told(denial).reason;
        }
        if changes.changed().await.is_err() {
            return std::future::pending().await;
        }
    }
}

impl Core {
    /// Take over whether the provider asked to be left alone, or to leave the
    /// model alone for longer.
    fn look_at_provider(&mut self, now: Millis, model: &DiscoveredRemoteModel) {
        let provider = &model.provider_id;
        let name = model.provider_name.clone();
        self.provider_names.insert(provider.clone(), name);
        let whole = model.provider_retry_at.as_deref();
        match left_until(whole) {
            Some(left) => self.rules.provider_closed(provider, now + left),
            None => self.rules.provider_open(provider),
        }
        let its_own = (model.status.retry_at.as_deref()).filter(|at| Some(*at) != whole);
        let key = ServingKey::new(&model.entry.model.id, provider);
        let until = left_until(its_own).map(|left| now + left);
        self.rules.model_closed(&key, until);
    }

    /// Send the cloud requests whose turn it is, and refuse those that waited
    /// too long.
    pub(super) fn cloud_goes_on(&mut self, now: Millis) {
        for decision in self.rules.decide_cloud(now) {
            let (id, answer) = match decision {
                Decision::Admit(id, serving) => {
                    let priority = self.cloud_waiters.get(&id).map(|it| it.priority);
                    let answer = Answer::Admitted {
                        loaded: false,
                        serving,
                        priority: priority.unwrap_or_default(),
                    };
                    (id, answer)
                }
                Decision::Refuse(id, refusal) => (id, Answer::Refused(refusal)),
                // Nothing is loaded or unloaded for a cloud request.
                _ => continue,
            };
            if let Some(waiter) = self.cloud_waiters.remove(&id) {
                // An answer nobody takes is of a request that ends now.
                let _ = waiter.answer.send(answer);
            }
        }
    }
}

impl RequestScheduler {
    /// Whether requests of this caller to cloud models may wait. A connector's
    /// calls never do.
    pub(crate) fn schedules_cloud(&self, caller: &Caller) -> bool {
        self.is_on()
            && who(caller).is_some()
            && caller
                .open_record()
                .is_some_and(|record| record.slot().hints().is_some())
    }

    /// Wait until the request may go to the model's provider, and count it there
    /// until it ends. `money` changes when a budget may have room again, for a
    /// request that waits for that, and comes with its count from before the
    /// request found too little. Whether it waited, so that what allowed it has
    /// to be looked at again.
    pub(crate) async fn cloud_turn(
        &self,
        state: &AppState,
        caller: &Caller,
        model: &DiscoveredRemoteModel,
        operation: &[OperationName],
        money: Option<(u64, watch::Receiver<u64>)>,
    ) -> Result<bool, ScheduleRefusal> {
        let Some(record) = caller.open_record() else {
            return Ok(false);
        };
        let slot = record.slot();
        let key = ServingKey::new(&model.entry.model.id, &model.provider_id);
        let now = self.now();
        // `is_on` takes the lock of the settings, which is taken before that of
        // the core wherever both are held. So it is asked before this.
        let goes_now = |keeps_limit: bool| {
            let runs = {
                let mut core = self.core();
                core.look_at_provider(now, model);
                core.rules.run_in_cloud(now, &key, keeps_limit)
            };
            match runs {
                Some(id) => {
                    slot.set_turn(slot::Turn::new(self.clone(), id, key.clone()));
                    Ok(false)
                }
                None => Err(ScheduleRefusal {
                    retry_after: Some(1000),
                    ..ScheduleRefusal::new(
                        ErrorCode::RateLimited,
                        format!(
                            "as many requests run at {} as the owner of this Pumas allows",
                            model.provider_name
                        ),
                    )
                }),
            }
        };
        let (Some(who), Some(hints), true) =
            (who(caller), slot.hints(), self.schedules_cloud(caller))
        else {
            return goes_now(self.is_on());
        };
        let policy = state.api.access_policy().ok();
        let refuse = |waited, refusal: ScheduleRefusal| {
            slot.refused(waited, refusal.clone());
            Err(refusal)
        };
        let refused = |mut refusal: pumas_scheduler::Refusal| {
            if let Why::ProviderClosed { provider, .. } = &mut refusal.why {
                provider.clone_from(&model.provider_name);
            }
            refusal_for(caller, policy.as_ref(), refusal)
        };
        if let Some(reason) = hints.unusable {
            let refusal = ScheduleRefusal::new(ErrorCode::InvalidRequest, reason);
            return refuse(None, refusal);
        }
        let priority = self.priority_of(slot, caller);
        slot.has_priority(priority);
        // The same for all its waits, so that together they last no longer than
        // one may.
        let arrived = slot.arrived_at(now);
        let request = CloudRequest {
            caller: pumas_scheduler::Caller {
                who: who.clone(),
                app: hints.app.as_ref().map(|app| app.as_str().to_owned()),
            },
            key: key.clone(),
            max_wait: hints.max_wait,
            arrived,
            from_network: hints.from_network,
            priority,
            money: money.as_ref().map(|(count, _)| *count),
            former: slot.turn(),
        };
        let (answer, answered) = oneshot::channel();
        let entered = {
            let mut core = self.core();
            if core.closed {
                Err(quitting())
            } else if core.may_load.is_none() {
                // The owner turned it off since this began.
                drop(core);
                return goes_now(false);
            } else {
                core.look_at_provider(now, model);
                match core.rules.arrive_for_cloud(now, request) {
                    Ok(turn) => {
                        if let CloudTurn::Waits(id) = turn {
                            let group = hints.group.as_ref();
                            let group = group.map(|group| group.as_str().to_owned());
                            let waiter = CloudWaiter {
                                who,
                                group,
                                priority,
                                answer,
                            };
                            core.cloud_waiters.insert(id, waiter);
                        }
                        Ok(turn)
                    }
                    Err(refusal) => Err(refused(refusal)),
                }
            }
        };
        // From here on, dropping it is leaving.
        let turn = |id| slot.set_turn(slot::Turn::new(self.clone(), id, key.clone()));
        let id = match entered {
            Ok(CloudTurn::Runs(id)) => {
                turn(id);
                return Ok(false);
            }
            Ok(CloudTurn::Waits(id)) => {
                turn(id);
                // The owner can have taken the leave to go first away meanwhile.
                self.lower_if_not_allowed(slot, caller, priority);
                id
            }
            Err(refusal) => return refuse(None, refusal),
        };
        let gone = async {
            match hints.disconnect {
                Some(disconnect) => disconnect.disconnected().await,
                None => std::future::pending().await,
            }
        };
        let answer = tokio::select! {
            // What was decided stands, also when the caller leaves now.
            biased;
            answer = answered => answer.unwrap_or(Answer::Cancelled(QUITTING)),
            () = state.shutdown_request.clone().requested() => Answer::Cancelled(QUITTING),
            () = gone => Answer::Cancelled("the caller left while the request waited"),
            reason = loses_access(state, caller, model, operation) => Answer::Denied(reason),
            reason = self.watch_cloud(state, caller, model, id, money.map(|(_, money)| money)) => {
                return refuse(
                    Some(self.now().saturating_sub(arrived)),
                    ScheduleRefusal::new(ErrorCode::CapabilityUnavailable, reason),
                );
            }
        };
        let waited = self.now().saturating_sub(arrived);
        match answer {
            Answer::Admitted { priority, .. } => {
                slot.has_priority(priority);
                slot.waited_for_cloud(waited);
                Ok(true)
            }
            Answer::Refused(refusal) => refuse(Some(waited), refused(refusal)),
            Answer::Denied(reason) => refuse(
                Some(waited),
                ScheduleRefusal::new(ErrorCode::AccessDenied, reason),
            ),
            Answer::Cancelled(reason) => {
                record.stopped();
                refuse(
                    Some(waited),
                    ScheduleRefusal::new(ErrorCode::Cancelled, reason),
                )
            }
        }
    }

    /// Have it decided again when a time comes that this request waits for, money
    /// comes free, or something changes at the provider. It ends with the wait, or
    /// with why the model cannot be used any more.
    async fn watch_cloud(
        &self,
        state: &AppState,
        caller: &Caller,
        model: &DiscoveredRemoteModel,
        id: RequestId,
        mut money: Option<watch::Receiver<u64>>,
    ) -> String {
        let mut changes = state.remote_providers.subscribe();
        // Something can have changed before this looks.
        changes.mark_changed();
        loop {
            let wake = self.core().rules.cloud_wakes_at(self.now(), id);
            let due = async {
                match wake {
                    Some(at) => {
                        let at = self.0.began + Duration::from_millis(at);
                        tokio::time::sleep_until(at).await
                    }
                    // Its answer is on the way.
                    None => std::future::pending().await,
                }
            };
            let freed = async {
                if let Some(money) = &mut money {
                    if money.changed().await.is_ok() {
                        return *money.borrow();
                    }
                }
                // Nothing comes free without a ledger. The wait still ends.
                std::future::pending().await
            };
            let changed = async {
                if changes.changed().await.is_err() {
                    std::future::pending::<()>().await;
                }
            };
            let (freed, changed) = tokio::select! {
                () = due => (None, false),
                count = freed => (Some(count), false),
                () = changed => (None, true),
            };
            let latest = changed.then(|| state.remote_providers.model(&model.entry.model.id));
            if let Some(latest) = &latest {
                let Some(latest) = latest else {
                    return remote_models::GONE.to_owned();
                };
                match remote_models::unavailable(latest, caller) {
                    Some((code, reason)) if code != "rate_limited" => return reason,
                    _ => {}
                }
            }
            let now = self.now();
            let mut core = self.core();
            if let Some(latest) = latest.flatten() {
                core.look_at_provider(now, &latest);
            }
            if let Some(count) = freed {
                core.rules.money_changed(count);
            }
            core.cloud_goes_on(now);
        }
    }

    /// The request has all it needs and goes to its provider. The next one can
    /// try for what is left of the money.
    pub(crate) fn sent_to_cloud(&self, record: &RequestRecord) {
        if let Some(id) = record.slot().turn() {
            let mut core = self.core();
            core.rules.sent(id);
            core.cloud_goes_on(self.now());
        }
    }

    /// How many requests wait for a provider, as far as the caller may know: how
    /// many others wait is for the owner.
    pub(super) fn waiting_at(&self, provider: &str, caller: &Caller) -> u32 {
        let its_own = who(caller);
        let core = self.core();
        let status = core.rules.status(self.now());
        let waiting = status.waiting.iter().filter(|wait| {
            let waiter = core.cloud_waiters.get(&wait.id);
            wait.key.profile == provider
                && waiter.is_some_and(|it| caller.is_owner() || its_own.as_ref() == Some(&it.who))
        });
        waiting.count() as u32
    }

    /// How long the provider asked that nothing is sent to the model, for a
    /// preview.
    pub(super) fn model_wait(model: &DiscoveredRemoteModel) -> Option<Millis> {
        left_until(model.status.retry_at.as_deref())
    }
}
