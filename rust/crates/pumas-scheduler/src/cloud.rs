//! When a request goes to a cloud provider. Nothing is loaded for it: it waits
//! for the provider, for the owner's limit there, or for money that running
//! requests hold. It never waits for a local model or for another provider.

use crate::order::{turn, LastRan, Served};
use crate::request::{
    Caller, Millis, Priority, Refusal, RefusalCode, RequestId, ServingKey, Who, Why,
};
use crate::scheduler::{Decision, Scheduler, SOON};
use crate::status::WaitingFor;
use std::collections::{BTreeMap, BTreeSet};

/// A request for a cloud model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudRequest {
    pub caller: Caller,
    /// The model, with its provider as the profile it runs on.
    pub key: ServingKey,
    /// The longest it may wait, when it says so. The owner's limit holds too.
    pub max_wait: Option<Millis>,
    /// When it first arrived, if it waited before.
    pub arrived: Millis,
    /// It came through the network listener, which has fewer places.
    pub from_network: bool,
    pub priority: Priority,
    /// Running requests hold the money it needs. The count of
    /// [`Scheduler::money_changed`] from before it found that.
    pub money: Option<u64>,
    /// The turn it had and could not use. If it waited for that one, it keeps
    /// its place.
    pub former: Option<RequestId>,
}

/// What becomes of a cloud request that arrives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloudTurn {
    /// It goes to the provider now, and counts until [`Scheduler::leave`].
    Runs(RequestId),
    Waits(RequestId),
}

#[derive(Debug, Clone)]
struct CloudWaiting {
    id: RequestId,
    request: CloudRequest,
    deadline: Millis,
    /// How many went ahead of it.
    overtaken: u32,
}

/// One that had its turn, and has not said yet that it was sent.
#[derive(Debug, Clone)]
struct Trying {
    request: CloudRequest,
    since: Millis,
    waited: bool,
    overtaken: u32,
}

/// How long one that tries for money keeps the others from it. It may have to
/// wait for the keychain, which can ask the owner something.
const PAYS_WITHIN: Millis = 5_000;

#[derive(Debug, Default, Clone)]
struct Provider {
    /// It asked to be left alone until then.
    opens_at: Option<Millis>,
    /// The same for one of its models.
    models_open_at: BTreeMap<String, Millis>,
    running: BTreeSet<RequestId>,
    served: Served,
}

impl Provider {
    fn closed_until(&self, now: Millis) -> Option<Millis> {
        self.opens_at.filter(|at| *at > now)
    }

    /// Until when `model` alone is closed.
    fn model_closed_until(&self, now: Millis, model: &str) -> Option<Millis> {
        let at = self.models_open_at.get(model).copied();
        at.filter(|at| *at > now)
    }

    /// Until when no request for `model` can go there.
    fn closed_for(&self, now: Millis, model: &str) -> Option<Millis> {
        self.closed_until(now)
            .max(self.model_closed_until(now, model))
    }

    /// Whether the provider takes requests for other models sooner.
    fn is_only(&self, now: Millis, model: &str) -> bool {
        self.model_closed_until(now, model) > self.closed_until(now)
    }

    fn is_full(&self, limit: Option<usize>) -> bool {
        limit.is_some_and(|limit| self.running.len() >= limit)
    }

    fn has_room(&self, now: Millis, model: &str, limit: Option<usize>) -> bool {
        self.closed_for(now, model).is_none() && !self.is_full(limit)
    }
}

/// The cloud side of the queue.
#[derive(Debug, Default, Clone)]
pub(crate) struct Cloud {
    providers: BTreeMap<String, Provider>,
    /// In the order they arrived.
    waiting: Vec<CloudWaiting>,
    trying: BTreeMap<RequestId, Trying>,
    /// The latest count of [`Scheduler::money_changed`].
    money: u64,
}

impl Cloud {
    /// Whose requests wait, and whether they came from the network.
    pub(crate) fn who_waits(&self) -> impl Iterator<Item = (&Who, bool)> + Clone {
        let waiting = self.waiting.iter();
        waiting.map(|waiting| (&waiting.request.caller.who, waiting.request.from_network))
    }

    /// Nothing changed since it found too little money.
    fn lacks_money(&self, request: &CloudRequest) -> bool {
        request.money.is_some_and(|seen| seen >= self.money)
    }

    /// Until when the provider asked that no request for the model is sent.
    fn closed_for(&self, now: Millis, key: &ServingKey) -> Option<Millis> {
        self.providers
            .get(&key.profile)?
            .closed_for(now, &key.model)
    }

    /// Whether the provider closed the model of the request.
    fn waits_for_model(&self, now: Millis, key: &ServingKey) -> bool {
        let state = self.providers.get(&key.profile);
        state.is_some_and(|state| state.model_closed_until(now, &key.model).is_some())
    }

    /// Whether the provider asked that for this model alone.
    fn is_closed_alone(&self, now: Millis, key: &ServingKey) -> bool {
        let state = self.providers.get(&key.profile);
        state.is_some_and(|state| state.is_only(now, &key.model))
    }

    /// Why it is in vain to wait until the deadline, if the provider asked to be
    /// left alone for longer.
    fn opens_too_late(&self, now: Millis, key: &ServingKey, deadline: Millis) -> Option<Refusal> {
        let until = self.closed_for(now, key)?;
        (until >= deadline).then(|| {
            let left = until - now;
            let provider = key.profile.clone();
            let why = Why::ProviderClosed {
                provider,
                of_model: self.is_closed_alone(now, key),
                left,
            };
            Refusal::new(RefusalCode::RateLimited, why).retry_after(left)
        })
    }

    pub(crate) fn lower_priority(&mut self, who: &Who, at_most: Priority) {
        let waiting = self.waiting.iter_mut().map(|waiting| &mut waiting.request);
        for request in waiting.filter(|request| request.caller.who == *who) {
            request.priority = request.priority.min(at_most);
        }
    }

    #[cfg(test)]
    pub(crate) fn callers(&self) -> usize {
        self.providers
            .values()
            .map(|state| state.served.callers())
            .sum()
    }

    pub(crate) fn leave(&mut self, id: RequestId) {
        for provider in self.providers.values_mut() {
            provider.running.remove(&id);
        }
        self.waiting.retain(|waiting| waiting.id != id);
        self.trying.remove(&id);
    }

    /// When the provider last had one of the caller. One that tries counts for as
    /// long as it does.
    fn last_ran(&self, provider: &str, caller: &Caller) -> LastRan {
        let state = self.providers.get(provider);
        let mut last = state.map_or_else(LastRan::default, |state| state.served.last(caller));
        for Trying { request, since, .. } in self.trying.values() {
            if request.key.profile == provider && request.caller.who == caller.who {
                last.caller = last.caller.max(Some(*since));
                if request.caller == *caller {
                    last.app = last.app.max(Some(*since));
                }
            }
        }
        last
    }
}

/// A provider that is used, or asked to be left alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderStatus {
    pub provider: String,
    pub running: usize,
    pub limit: Option<usize>,
    /// How much longer it asked to be left alone.
    pub closed_for: Option<Millis>,
}

/// A cloud request that waits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CloudWait<'a> {
    pub(crate) id: RequestId,
    pub(crate) request: &'a CloudRequest,
    pub(crate) deadline: Millis,
    pub(crate) waiting_for: WaitingFor,
}

impl Scheduler {
    fn limit_of(&self, provider: &str) -> Option<usize> {
        self.settings.provider_limits.get(provider).copied()
    }

    /// Whether a request for the provider can go now without passing anyone who
    /// waits for the same. Those that wait for money, or for a model that the
    /// provider closed, do not wait for the provider.
    fn may_go_to(&self, now: Millis, key: &ServingKey) -> bool {
        let provider = &key.profile;
        let mut waiting = self.cloud.waiting.iter();
        let is_ahead = |other: &CloudRequest| {
            other.key.profile == *provider
                && other.money.is_none()
                && !self.cloud.waits_for_model(now, &other.key)
        };
        !waiting.any(|other| is_ahead(&other.request))
            && self
                .cloud
                .providers
                .get(provider)
                .is_none_or(|state| state.has_room(now, &key.model, self.limit_of(provider)))
    }

    /// The provider asked to be left alone until then.
    pub fn provider_closed(&mut self, provider: &str, until: Millis) {
        let state = self.cloud.providers.entry(provider.to_owned());
        state.or_default().opens_at = Some(until);
    }

    /// The provider can be asked again, whatever it said before.
    pub fn provider_open(&mut self, provider: &str) {
        if let Some(state) = self.cloud.providers.get_mut(provider) {
            state.opens_at = None;
        }
    }

    /// The provider asked to leave one model alone until then. None: no longer.
    pub fn model_closed(&mut self, key: &ServingKey, until: Option<Millis>) {
        let state = self.cloud.providers.entry(key.profile.clone()).or_default();
        match until {
            Some(until) => state.models_open_at.insert(key.model.clone(), until),
            None => state.models_open_at.remove(&key.model),
        };
    }

    /// A request that never waits goes to the provider: any while scheduling is
    /// off, or a call through a connector. None when `keeps_limit` and it would
    /// break the owner's limit or pass one that waits.
    pub fn run_in_cloud(
        &mut self,
        now: Millis,
        key: &ServingKey,
        keeps_limit: bool,
    ) -> Option<RequestId> {
        if keeps_limit && !self.may_go_to(now, key) {
            return None;
        }
        let id = self.next_id();
        self.runs_at(&key.profile, id);
        Some(id)
    }

    /// A request for a cloud model. It goes at once when it can, or waits,
    /// unless that is in vain or there is no place for it.
    pub fn arrive_for_cloud(
        &mut self,
        now: Millis,
        request: CloudRequest,
    ) -> Result<CloudTurn, Refusal> {
        let tried = request.former.and_then(|former| {
            let tried = self.cloud.trying.remove(&former);
            self.cloud.leave(former);
            tried.filter(|tried| tried.waited)
        });
        if request.money.is_none() && self.may_go_to(now, &request.key) {
            let id = self.next_id();
            self.tries(now, id, request, tried.map(|tried| tried.overtaken));
            return Ok(CloudTurn::Runs(id));
        }
        let deadline = self.deadline(request.arrived, request.max_wait);
        if let Some(refusal) = self.cloud.opens_too_late(now, &request.key, deadline) {
            return Err(refusal);
        }
        let is_new = tried.is_none();
        let no_place = is_new.then(|| self.no_place(&request.caller.who, request.from_network));
        if let Some(why) = no_place.flatten() {
            return Err(Refusal::new(RefusalCode::QueueFull, why).retry_after(SOON));
        }
        let id = self.next_id();
        let place = self
            .cloud
            .waiting
            .partition_point(|other| other.request.arrived <= request.arrived);
        self.cloud.waiting.insert(
            place,
            CloudWaiting {
                id,
                request,
                deadline,
                overtaken: tried.map_or(0, |tried| tried.overtaken),
            },
        );
        Ok(CloudTurn::Waits(id))
    }

    fn runs_at(&mut self, provider: &str, id: RequestId) {
        let state = self.cloud.providers.entry(provider.to_owned());
        state.or_default().running.insert(id);
    }

    /// It may go, if it has all it needs. `overtaken` is None for one that did not
    /// wait.
    fn tries(&mut self, now: Millis, id: RequestId, request: CloudRequest, overtaken: Option<u32>) {
        self.runs_at(&request.key.profile, id);
        let trying = Trying {
            request,
            since: now,
            waited: overtaken.is_some(),
            overtaken: overtaken.unwrap_or_default(),
        };
        self.cloud.trying.insert(id, trying);
    }

    /// Money that running requests held may have come free. `count` rises each
    /// time. Those that wait for it try again one after the other, because only
    /// the ledger knows whether it is enough.
    pub fn money_changed(&mut self, count: u64) {
        self.cloud.money = self.cloud.money.max(count);
    }

    /// The request has all it needs and goes to its provider. That was its
    /// caller's turn, and it went ahead of those that came before it.
    pub fn sent(&mut self, id: RequestId) {
        let Some(Trying { request, since, .. }) = self.cloud.trying.remove(&id) else {
            return;
        };
        let state = self.cloud.providers.entry(request.key.profile.clone());
        let served = &mut state.or_default().served;
        // Here, because nothing is decided while nobody waits.
        served.forget_before(since.saturating_sub(self.settings.max_wait));
        served.ran(since, &request.caller);
        for passed in &mut self.cloud.waiting {
            if passed.request.key.profile == request.key.profile
                && (passed.request.arrived, passed.id) < (request.arrived, id)
            {
                passed.overtaken += 1;
            }
        }
    }

    /// Who goes to a provider now, and whose time is over. It needs nothing
    /// observed, so no local runtime can hold it up.
    pub fn decide_cloud(&mut self, now: Millis) -> Vec<Decision> {
        let late = self
            .cloud
            .waiting
            .extract_if(.., |waiting| waiting.deadline <= now);
        let mut decisions: Vec<_> = late
            .map(|CloudWaiting { id, request, .. }| {
                let why = Why::WaitedForCloud {
                    model: request.key.model,
                    waited: now.saturating_sub(request.arrived),
                    for_money: request.money.is_some(),
                };
                let refusal = Refusal::new(RefusalCode::WaitExpired, why);
                Decision::Refuse(id, refusal.retry_after(SOON))
            })
            .collect();
        // It may have asked for that while they waited.
        let waiting = self.cloud.waiting.iter();
        let in_vain: Vec<_> = waiting
            .filter_map(
                |CloudWaiting {
                     id,
                     request,
                     deadline,
                     ..
                 }| {
                    let refusal = self.cloud.opens_too_late(now, &request.key, *deadline)?;
                    Some((*id, refusal))
                },
            )
            .collect();
        for (id, refusal) in in_vain {
            self.cloud.waiting.retain(|waiting| waiting.id != id);
            decisions.push(Decision::Refuse(id, refusal));
        }
        while let Some(place) = self.next_for_cloud(now) {
            let waiting = self.cloud.waiting.remove(place);
            let CloudWaiting {
                id,
                request,
                overtaken,
                ..
            } = waiting;
            decisions.push(Decision::Admit(id, request.key.clone()));
            self.tries(now, id, request, Some(overtaken));
        }
        decisions
    }

    /// The first in turn whose provider can be asked, by its place.
    fn next_for_cloud(&self, now: Millis) -> Option<usize> {
        // The next one would only race it for the same money.
        let mut trying = self.cloud.trying.values();
        let one_pays = trying.any(|trying| {
            trying.request.money.is_some() && now < trying.since.saturating_add(PAYS_WITHIN)
        });
        let waiting = self.cloud.waiting.iter().enumerate();
        let can_go = waiting.filter(|(_, waiting)| {
            let ServingKey {
                model,
                profile: provider,
                ..
            } = &waiting.request.key;
            let state = self.cloud.providers.get(provider);
            !self.cloud.lacks_money(&waiting.request)
                && !(one_pays && waiting.request.money.is_some())
                && state.is_none_or(|state| state.has_room(now, model, self.limit_of(provider)))
        });
        can_go
            .min_by_key(|(place, waiting)| (self.cloud_turn(waiting), *place))
            .map(|(place, _)| place)
    }

    fn cloud_turn(&self, waiting: &CloudWaiting) -> impl Ord {
        let CloudRequest {
            caller,
            key,
            priority,
            ..
        } = &waiting.request;
        let is_due = waiting.overtaken >= self.settings.may_go_ahead;
        let last_ran = self.cloud.last_ran(&key.profile, caller);
        let its = |other: &CloudWaiting| {
            other.request.caller.who == caller.who && other.request.key.profile == key.profile
        };
        let first = self.cloud.waiting.iter().position(its);
        turn(is_due, *priority, last_ran, first)
    }

    /// When to decide again for this request if nothing happens before.
    pub fn cloud_wakes_at(&self, now: Millis, id: RequestId) -> Option<Millis> {
        let waiting = self.cloud.waiting.iter().find(|waiting| waiting.id == id)?;
        let opens = self.cloud.closed_for(now, &waiting.request.key);
        // Another one may be trying for the money.
        let can_pay = waiting.request.money.is_some() && !self.cloud.lacks_money(&waiting.request);
        let next_try = can_pay.then(|| now.saturating_add(PAYS_WITHIN));
        let wakes = [opens, next_try].into_iter().flatten().min();
        Some(wakes.map_or(waiting.deadline, |at| at.min(waiting.deadline)))
    }

    /// The cloud requests that wait, in the order of their turns.
    pub(crate) fn cloud_waits(&self, now: Millis) -> Vec<CloudWait<'_>> {
        let mut waits: Vec<_> = self.cloud.waiting.iter().collect();
        waits.sort_by_key(|waiting| self.cloud_turn(waiting));
        let status = |waiting: &'_ CloudWaiting| {
            let provider = &waiting.request.key.profile;
            let limit = self.limit_of(provider);
            let state = self.cloud.providers.get(provider);
            if self.cloud.lacks_money(&waiting.request) {
                WaitingFor::Money
            } else if let Some(until) = self.cloud.closed_for(now, &waiting.request.key) {
                WaitingFor::ProviderOpens {
                    provider: provider.clone(),
                    of_model: self.cloud.is_closed_alone(now, &waiting.request.key),
                    left: until - now,
                }
            } else {
                match limit.filter(|_| state.is_some_and(|state| state.is_full(limit))) {
                    Some(limit) => WaitingFor::ProviderLimit {
                        provider: provider.clone(),
                        limit,
                    },
                    None => WaitingFor::ItsTurn,
                }
            }
        };
        let waits = waits.into_iter().map(|waiting| CloudWait {
            id: waiting.id,
            request: &waiting.request,
            deadline: waiting.deadline,
            waiting_for: status(waiting),
        });
        waits.collect()
    }

    pub fn providers(&self, now: Millis) -> Vec<ProviderStatus> {
        let providers = self.cloud.providers.iter();
        let used = providers.map(|(provider, state)| ProviderStatus {
            provider: provider.clone(),
            running: state.running.len(),
            limit: self.limit_of(provider),
            closed_for: state.closed_until(now).map(|until| until - now),
        });
        used.filter(|status| status.running > 0 || status.closed_for.is_some())
            .collect()
    }
}
