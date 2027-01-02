//! Whose model is loaded next, what has to go for it, and what is held back
//! meanwhile. It changes nothing.

use crate::request::{LoadPlan, Memory, Millis, Needs, ServingKey, Why};
use crate::scheduler::{Scheduler, LOOK_AGAIN};
use crate::unload::{Protection, Room, UnloadReason};
use std::collections::BTreeMap;

/// What to do next, once nothing is loaded or unloaded any more.
pub(crate) enum Next {
    /// With the memory that is free before.
    Load(LoadPlan, Memory),
    Unload(ServingKey, UnloadReason),
}

/// What becomes of the models that wait to be loaded.
pub(crate) struct Outlook {
    /// The loaded models that have to go for each of them. None: that cannot be
    /// told now.
    pub(crate) held_up: Option<BTreeMap<ServingKey, Vec<ServingKey>>>,
    pub(crate) next: Option<Next>,
    /// Those there will be no room for.
    pub(crate) never: Vec<(ServingKey, Why)>,
    pub(crate) look_again: Option<Millis>,
}

impl Default for Outlook {
    /// None waits.
    fn default() -> Self {
        Self {
            held_up: Some(BTreeMap::new()),
            next: None,
            never: Vec::new(),
            look_again: None,
        }
    }
}

impl Outlook {
    fn look_again_at(&mut self, at: Millis) {
        self.look_again = Some(self.look_again.map_or(at, |other| other.min(at)));
    }
}

/// A model that waits until others can go.
pub(crate) struct Ahead {
    pub(crate) plan: LoadPlan,
    pub(crate) is_due: bool,
    /// All that have to go for it.
    pub(crate) others: Vec<ServingKey>,
}

impl Scheduler {
    pub(crate) fn outlook(&self, now: Millis, free: Memory) -> Outlook {
        let mut outlook = Outlook::default();
        let mut held_up = BTreeMap::new();
        let mut ahead: Vec<Ahead> = Vec::new();
        for (plan, is_due) in self.to_load() {
            let key = plan.key.clone();
            let waits = |others| Ahead {
                plan: plan.clone(),
                is_due,
                others,
            };
            // The answer comes in a moment. Until then nothing is told of it, or of
            // those behind it, and what is held back stays so.
            if self.asked.contains(&key) {
                outlook.held_up = None;
                return outlook;
            }
            let settles = self.settles_at.is_some_and(|at| now < at) || self.observed.measuring;
            match self.room(now, &plan, free) {
                // What an unload gave back can show late. A model that spills is
                // measured by its load, so it waits although there is room.
                room if (plan.needs.spills || room != Room::Enough) && settles => {
                    if outlook.next.is_none() {
                        outlook.look_again_at(now + LOOK_AGAIN);
                    }
                    outlook.held_up = None;
                    return outlook;
                }
                // Who waits until others can go keeps nobody from loading a
                // model for which there is room, until it is that one's turn.
                Room::Enough | Room::Spills => {
                    let mut due = ahead.iter().filter(|other| other.is_due);
                    if outlook.next.is_none()
                        && !due.any(|other| self.delays(other, &plan, &[], free))
                    {
                        outlook.next = Some(Next::Load(plan, free));
                    }
                }
                Room::After(unload) => {
                    let mut all = ahead.iter();
                    if all.any(|other| self.delays(other, &plan, &unload, free)) {
                        continue;
                    }
                    held_up.insert(key.clone(), unload.clone());
                    let more = self.expects_more_until(now, &key, &unload);
                    if let Some(until) = more.filter(|_| !is_due) {
                        outlook.look_again_at(until);
                        ahead.push(waits(unload));
                    } else if let (None, Some(first)) = (&outlook.next, unload.first()) {
                        let reason = UnloadReason::MakesRoomFor(key);
                        outlook.next = Some(Next::Unload(first.clone(), reason));
                    }
                }
                Room::WhenFree { used, idle } => {
                    let until = self.waits_for_gpu_until(&key);
                    if let Some(until) = until.filter(|at| plan.needs.spills && *at > now) {
                        outlook.look_again_at(until);
                    }
                    // With the idle ones: if they took requests meanwhile,
                    // several models would hardly ever all be idle at once.
                    let others: Vec<_> = used.into_iter().chain(idle).collect();
                    let mut held = others.clone();
                    // Those that were to go before too, or it would wait for one
                    // and then another without end.
                    for key in self.held_up.get(&key).into_iter().flatten() {
                        if !held.contains(key) && self.is_in_use(now, key) {
                            held.push(key.clone());
                        }
                    }
                    held_up.insert(key, held);
                    // One that waits for something else keeps nobody waiting.
                    if !others.iter().any(|key| self.stays_anyway(now, key)) {
                        ahead.push(waits(others));
                    }
                }
                Room::Never(why) => outlook.never.push((key, why)),
            }
        }
        outlook.held_up = Some(held_up);
        outlook
    }

    /// Whether it is loaded, and keeping requests out lets it go.
    fn is_in_use(&self, now: Millis, key: &ServingKey) -> bool {
        self.is_loaded(key)
            && self.protection(now, key) == Some(Protection::InUse)
            && !self.stays_anyway(now, key)
    }

    /// Whether a model that waits longer would find less room than it was to
    /// have, if this one were loaded in place of these.
    pub(crate) fn delays(
        &self,
        first: &Ahead,
        load: &LoadPlan,
        unload: &[ServingKey],
        free: Memory,
    ) -> bool {
        if first.others.iter().any(|key| unload.contains(key)) {
            return true;
        }
        if load.key.profile == first.plan.key.profile
            && (load.takes_whole_profile || first.plan.takes_whole_profile)
        {
            return true;
        }
        let loaded = |keys: &[ServingKey]| -> Vec<_> {
            let loaded = self.observed.loaded.iter();
            loaded.filter(|model| keys.contains(&model.key)).collect()
        };
        let given_back = self.given_back(load, &loaded(unload));
        let add = |free: Option<u64>, back: u64| Some(free?.saturating_add(back));
        let there = Memory {
            gpu: add(free.gpu, given_back.0),
            system: add(free.system, given_back.1),
        };
        let less = match load.needs {
            // It can take any of it.
            Needs {
                gpu: None,
                system: None,
                ..
            } => Memory {
                gpu: there.gpu.map(|_| 0),
                system: there.system.map(|_| 0),
            },
            // None of one kind means that it needs none of that.
            Needs {
                gpu,
                system,
                spills,
            } => {
                let gpu = gpu.unwrap_or(0);
                let beyond = match there.gpu {
                    Some(there) if spills => gpu.saturating_sub(there),
                    _ => 0,
                };
                let system = system.unwrap_or(0).saturating_add(beyond);
                Memory {
                    gpu: there.gpu.map(|there| there.saturating_sub(gpu)),
                    system: there.system.map(|there| there.saturating_sub(system)),
                }
            }
        };
        let gone = loaded(&first.others);
        // On the GPU alone or in both memories, whichever it waits for.
        [false, first.plan.needs.spills].into_iter().any(|spills| {
            let mut plan = first.plan.clone();
            plan.needs.spills = spills;
            self.shortage(&plan, free, &gone).is_none()
                && self.shortage(&plan, less, &gone).is_some()
        })
    }
}
