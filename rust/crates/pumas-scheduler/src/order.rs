//! Whose turn it is, and when a loaded model makes way for another.

use crate::request::{Caller, LoadPlan, Millis, Priority, Request, RequestId, ServingKey, Who};
use crate::scheduler::{Running, Scheduler, Waiting};
use std::cmp::Reverse;
use std::collections::BTreeMap;

#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct LastRan {
    pub(crate) caller: Option<Millis>,
    pub(crate) app: Option<Millis>,
}

/// When a request of each last ran, on what they take turns for.
#[derive(Debug, Default, Clone)]
pub(crate) struct Served {
    callers: BTreeMap<Who, Millis>,
    apps: BTreeMap<Caller, Millis>,
}

impl Served {
    pub(crate) fn ran(&mut self, now: Millis, caller: &Caller) {
        let who = self.callers.entry(caller.who.clone()).or_default();
        *who = now.max(*who);
        let app = self.apps.entry(caller.clone()).or_default();
        *app = now.max(*app);
    }

    /// When one of the caller last ran, and one of its app.
    pub(crate) fn last(&self, caller: &Caller) -> LastRan {
        LastRan {
            caller: self.callers.get(&caller.who).copied(),
            app: self.apps.get(caller).copied(),
        }
    }

    /// Forget whom everyone who waits now arrived after.
    pub(crate) fn forget_before(&mut self, then: Millis) {
        self.callers.retain(|_, at| *at >= then);
        self.apps.retain(|_, at| *at >= then);
    }

    #[cfg(test)]
    pub(crate) fn callers(&self) -> usize {
        self.callers.len() + self.apps.len()
    }
}

/// What the turns go by: who was overtaken too often; then the highest priority
/// and the caller served longest ago. An app only takes turns with other apps of
/// its caller, so among callers served at the same time the place of their `first`
/// waiting request counts. Of those that are the same, the first come goes first.
pub(crate) fn turn(
    is_due: bool,
    priority: Priority,
    last_ran: LastRan,
    first: Option<usize>,
) -> impl Ord + use<> {
    let last = (!is_due).then_some((Reverse(priority), last_ran.caller, first, last_ran.app));
    (!is_due, last)
}

/// What the rules remember to share the computer out.
#[derive(Debug, Default, Clone)]
pub(crate) struct History {
    pub(crate) served: Served,
    /// When the last request on each model ended.
    ended: BTreeMap<ServingKey, Millis>,
    /// How soon after that the next one usually arrived. Remembered when the
    /// model is unloaded, or it would be switched after each answer.
    pauses: BTreeMap<ServingKey, Millis>,
    /// How long the scheduler took to load each model.
    took: BTreeMap<ServingKey, Millis>,
    /// The priority of the last request on each model.
    priorities: BTreeMap<ServingKey, Priority>,
}

impl History {
    pub(crate) fn loaded(&mut self, key: ServingKey, took: Millis) {
        self.took.insert(key, took);
    }

    pub(crate) fn ended(&mut self, now: Millis, key: ServingKey) {
        self.ended.insert(key, now);
    }

    /// Until when the next request for an idle model is expected: when they have
    /// been following each other faster than it takes to load it again, and no
    /// longer than that takes. Then waiting costs less than switching twice.
    fn expects_more_until(&self, key: &ServingKey) -> Option<Millis> {
        let (pause, took) = (self.pauses.get(key)?, *self.took.get(key)?);
        (*pause < took).then_some(self.ended.get(key)?.saturating_add(took))
    }
}

impl Scheduler {
    /// A request asks for a model, loaded or not.
    pub(crate) fn asks_for(&mut self, now: Millis, key: &ServingKey) {
        let mut waiting = self.waiting.iter();
        if waiting.any(|other| other.request.is_for(key))
            || self.running.values().any(|running| running.key == *key)
        {
            return;
        }
        let History { ended, pauses, .. } = &mut self.history;
        if let Some(ended) = ended.get(key) {
            let pause = now.saturating_sub(*ended);
            pauses
                .entry(key.clone())
                .and_modify(|usual| *usual = usual.midpoint(pause))
                .or_insert(pause);
        }
    }

    /// A request begins to run on a loaded model.
    pub(crate) fn begins(
        &mut self,
        now: Millis,
        id: RequestId,
        key: &ServingKey,
        caller: Option<&Caller>,
        priority: Priority,
    ) {
        // Here too, because nothing is decided while nobody waits.
        let longest = self.settings.max_wait;
        let then = now.saturating_sub(longest);
        self.history.served.forget_before(then);
        self.history.priorities.insert(key.clone(), priority);
        if let Some(caller) = caller {
            self.history.served.ran(now, caller);
        }
        // Those who need this model to go see one more go ahead of them.
        for waiting in &mut self.waiting {
            let holds_up = self.held_up.get(&waiting.request.plan.key);
            if holds_up.is_some_and(|models| models.contains(key)) {
                waiting.overtaken += 1;
            }
        }
        let running = Running {
            key: key.clone(),
            whose: caller.map(|caller| caller.who.clone()),
            since: now,
        };
        self.running.insert(id, running);
    }

    /// So many went ahead of it that it is its turn, whatever its priority.
    fn is_due(&self, waiting: &Waiting) -> bool {
        waiting.overtaken >= self.settings.may_go_ahead
    }

    /// For whom this waiting request may not have its model, which is loaded.
    pub(crate) fn waits_for_way(
        &self,
        now: Millis,
        key: &ServingKey,
        waiting: &Waiting,
    ) -> Option<&ServingKey> {
        match self.is_due(waiting) {
            // Only those whose turn came before go first.
            true => {
                let mut before = self.waiting.iter();
                let before = before.by_ref().take_while(|other| other.id != waiting.id);
                self.needs_it_first(now, key, before.filter(|other| self.is_due(other)))
            }
            false => self.makes_way_for(now, key, waiting.request.priority),
        }
    }

    /// For whom a loaded model takes no more requests of this priority, so that
    /// it can go once it is idle.
    fn makes_way_for(
        &self,
        now: Millis,
        key: &ServingKey,
        priority: Priority,
    ) -> Option<&ServingKey> {
        // While something is loaded, nobody can go on but on what is there. So
        // only one whose turn it is keeps others out then.
        let unloads = self.unloading.as_ref().map(|unloading| &unloading.key);
        let loads = self.loading.is_some() || !self.others_are_idle(unloads);
        let first = self.waiting.iter().filter(|waiting| {
            let matters_more = !loads && waiting.request.priority > priority;
            self.is_due(waiting) || matters_more
        });
        self.needs_it_first(now, key, first)
    }

    /// The first of these that gets on sooner if this model takes no requests.
    fn needs_it_first<'a>(
        &self,
        now: Millis,
        key: &ServingKey,
        mut first: impl Iterator<Item = &'a Waiting>,
    ) -> Option<&'a ServingKey> {
        let first = first.find(|waiting| {
            let models = self.held_up.get(&waiting.request.plan.key);
            models.is_some_and(|all| {
                // One that has gone already is in nobody's way.
                let mut there = all.iter().filter(|key| self.is_loaded(key));
                all.contains(key) && !there.any(|key| self.stays_anyway(now, key))
            })
        });
        first.map(|waiting| &waiting.request.plan.key)
    }

    /// Whether a model stays even if it takes no more requests: it is leased, is
    /// not to be unloaded, or works for somebody whom Pumas does not know. None of
    /// that keeps one that the owner unloads.
    pub(crate) fn stays_anyway(&self, now: Millis, key: &ServingKey) -> bool {
        let stays = self.is_leased(now, key)
            || self.is_used_by_others(now, key)
            || self
                .protection(now, key)
                .is_some_and(|because| !because.passes());
        stays && !self.leaves(key)
    }

    /// Whether a request of this priority has to wait although the model is
    /// loaded.
    pub fn makes_way(&self, now: Millis, key: &ServingKey, priority: Priority) -> bool {
        self.makes_way_for(now, key, priority).is_some()
    }

    /// Those who wait for a local model, in the order of their turns.
    pub(crate) fn turns(&self) -> Vec<&Waiting> {
        // In the order they arrived, which sorting keeps.
        let mut turns: Vec<_> = self.waiting.iter().collect();
        turns.sort_by_key(|waiting| {
            let Request {
                caller, priority, ..
            } = &waiting.request;
            let last_ran = self.history.served.last(caller);
            let its = |other: &Waiting| other.request.caller.who == caller.who;
            let first = self.waiting.iter().position(its);
            turn(self.is_due(waiting), *priority, last_ran, first)
        });
        turns
    }

    /// The models that wait to be loaded, in turn, and whether one is due. Not
    /// those that give no answer.
    pub(crate) fn to_load(&self) -> Vec<(LoadPlan, bool)> {
        let mut plans = self.wanted();
        plans.retain(|(plan, _)| !self.silent.contains(&plan.key));
        plans
    }

    /// The same, with all of them.
    pub(crate) fn wanted(&self) -> Vec<(LoadPlan, bool)> {
        let mut plans: Vec<(LoadPlan, bool)> = Vec::new();
        for waiting in self.turns() {
            let request = &waiting.request;
            let mut loaded = self.observed.loaded.iter();
            // One that is loaded makes way for another first.
            if !loaded.any(|model| request.is_for(&model.key))
                && !plans.iter().any(|(plan, _)| plan.key == request.plan.key)
            {
                plans.push((request.plan.clone(), self.is_due(waiting)));
            }
        }
        plans
    }

    /// A model gets its turn, ahead of all who came before and need another.
    pub(crate) fn goes_first(&mut self, key: &ServingKey) {
        let first = self.turns().into_iter();
        let mut first = first.filter(|waiting| waiting.request.plan.key == *key);
        let Some(id) = first.next().map(|waiting| waiting.id) else {
            return;
        };
        let before = self.waiting.iter_mut().take_while(|other| other.id != id);
        for waiting in before.filter(|other| other.request.plan.key != *key) {
            waiting.overtaken += 1;
        }
    }

    /// Until when those who wait for this model wait for a place on the GPU, if
    /// there would be one in both memories: for half the time that the first of
    /// them may wait. Loading it there after all takes time too.
    pub(crate) fn waits_for_gpu_until(&self, key: &ServingKey) -> Option<Millis> {
        let its = self.waiting.iter();
        let its = its.filter(|waiting| waiting.request.plan.key == *key);
        its.map(|waiting| waiting.request.arrived.midpoint(waiting.deadline))
            .min()
    }

    /// Until when it is worth waiting for more requests on these idle models,
    /// before one goes for `next`. Requests that matter less are none: they are
    /// kept out.
    pub(crate) fn expects_more_until(
        &self,
        now: Millis,
        next: &ServingKey,
        models: &[ServingKey],
    ) -> Option<Millis> {
        let its = self.waiting.iter().map(|waiting| &waiting.request);
        let its = its.filter(|request| request.plan.key == *next);
        let priority = its.map(|request| request.priority).max();
        let last = |key| self.history.priorities.get(key).copied();
        let until = models
            .iter()
            .filter(|key| last(key) >= priority)
            .filter_map(|key| self.history.expects_more_until(key));
        until.max().filter(|until| *until > now)
    }
}
