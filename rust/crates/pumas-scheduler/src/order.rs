//! Whose turn it is, and when a loaded model makes way for another.

use crate::request::{Caller, LoadPlan, Millis, Priority, RequestId, ServingKey, Who};
use crate::scheduler::{Scheduler, Waiting};
use std::cmp::Reverse;
use std::collections::BTreeMap;

/// What the rules remember to share the computer out.
#[derive(Debug, Default, Clone)]
pub(crate) struct History {
    /// When a request of each last ran.
    served: BTreeMap<Who, Millis>,
    served_apps: BTreeMap<Caller, Millis>,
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

    /// Forget whom everyone who waits now arrived after.
    pub(crate) fn forget_before(&mut self, then: Millis) {
        self.served.retain(|_, at| *at >= then);
        self.served_apps.retain(|_, at| *at >= then);
    }

    #[cfg(test)]
    pub(crate) fn callers(&self) -> usize {
        self.served.len() + self.served_apps.len()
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
            || self.running.values().any(|(used, _)| used == key)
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
        self.history.forget_before(now.saturating_sub(longest));
        let History {
            served,
            served_apps,
            priorities,
            ..
        } = &mut self.history;
        priorities.insert(key.clone(), priority);
        if let Some(caller) = caller {
            served.insert(caller.who.clone(), now);
            served_apps.insert(caller.clone(), now);
        }
        // Those who need this model to go see one more go ahead of them.
        for waiting in &mut self.waiting {
            let holds_up = self.held_up.get(&waiting.request.plan.key);
            if holds_up.is_some_and(|models| models.contains(key)) {
                waiting.overtaken += 1;
            }
        }
        let who = caller.map(|caller| caller.who.clone());
        self.running.insert(id, (key.clone(), who));
    }

    /// So many went ahead of it that it is its turn, whatever its priority.
    fn is_due(&self, waiting: &Waiting) -> bool {
        waiting.overtaken >= self.settings.may_go_ahead
    }

    /// For whom a loaded model takes no more requests of this priority, so that
    /// it can go once it is idle.
    pub(crate) fn makes_way_for(
        &self,
        now: Millis,
        key: &ServingKey,
        priority: Priority,
    ) -> Option<&ServingKey> {
        let leased = |key: &ServingKey| {
            let mut leases = self.leases.values();
            leases.any(|lease| lease.key == *key && lease.until > now)
        };
        // While something is loaded, nobody can go on but on what is there. So
        // only one whose turn it is keeps others out then.
        let unloads = self.unloading.as_ref().map(|unloading| &unloading.key);
        let loads = self.loading.is_some() || !self.others_are_idle(unloads);
        let first = self.waiting.iter().find(|waiting| {
            let matters_more = !loads && waiting.request.priority > priority;
            let goes_first = self.is_due(waiting) || matters_more;
            let models = self.held_up.get(&waiting.request.plan.key);
            // While a lease is in the way, keeping others out would not help.
            goes_first && models.is_some_and(|all| all.contains(key) && !all.iter().any(leased))
        });
        first.map(|waiting| &waiting.request.plan.key)
    }

    /// Whether a request of this priority has to wait although the model is
    /// loaded.
    pub fn makes_way(&self, now: Millis, key: &ServingKey, priority: Priority) -> bool {
        self.makes_way_for(now, key, priority).is_some()
    }

    /// Those who wait, in the order of their turns: who was overtaken too often;
    /// then the highest priority, the caller served longest ago, and first come
    /// first served. An app only takes turns with other apps of its caller.
    pub(crate) fn turns(&self) -> Vec<&Waiting> {
        let History {
            served,
            served_apps,
            ..
        } = &self.history;
        // In the order they arrived, which sorting keeps.
        let mut turns: Vec<_> = self.waiting.iter().collect();
        turns.sort_by_key(|waiting| {
            let is_due = self.is_due(waiting);
            let caller = &waiting.request.caller;
            let turn = (!is_due).then(|| {
                (
                    Reverse(waiting.request.priority),
                    served.get(&caller.who).copied(),
                    served_apps.get(caller).copied(),
                )
            });
            (!is_due, turn)
        });
        turns
    }

    /// The models that wait to be loaded, in turn, and whether one is due.
    pub(crate) fn to_load(&self) -> Vec<(LoadPlan, bool)> {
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
