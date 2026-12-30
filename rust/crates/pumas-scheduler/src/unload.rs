//! Which model makes room for another, and what keeps one loaded.

use crate::request::{
    Caller, LoadPlan, Memory, Millis, Refusal, RefusalCode, Request, ServingKey, Why,
};
use crate::scheduler::{Decision, LoadedModel, Observation, Scheduler, LOOK_AGAIN};
use serde::Serialize;
use std::cmp::Reverse;

/// The longest that memory a model gave back can take to show as free.
pub(crate) const SETTLING: Millis = 5000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct LeaseId(pub u64);

/// An app's wish to keep a model loaded. It ends by itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lease {
    pub caller: Caller,
    pub key: ServingKey,
    /// When it was asked for last.
    pub since: Millis,
    pub until: Millis,
}

/// Why a loaded model is not unloaded now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Protection {
    /// The owner said it stays.
    Pinned,
    /// The scheduler did not load it.
    StartedByOwner,
    InUse,
    Leased,
}

impl Protection {
    /// It ends without the owner changing anything.
    pub(crate) fn passes(self) -> bool {
        matches!(self, Self::InUse | Self::Leased)
    }

    pub(crate) fn words(self) -> &'static str {
        match self {
            Self::Pinned => "it is to stay loaded",
            Self::StartedByOwner => "the owner of this Pumas started it",
            Self::InUse => "it is in use",
            Self::Leased => "an app asked to keep it loaded",
        }
    }
}

/// Why a model is unloaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnloadReason {
    MakesRoomFor(ServingKey),
    /// Nobody used it for as long as the owner set.
    Idle,
}

/// How an unload ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnloadOutcome {
    Unloaded,
    /// The runtime was at work, so it was left alone: for somebody who did not
    /// come through Pumas, or it still ends what a client that left had asked.
    InUse,
    /// It was not begun: [`Scheduler::confirm_unload`] no longer agreed.
    Withdrawn,
    /// It was not begun: the model was gone already, or its runtime cannot be
    /// reached now.
    NotThere,
    /// It was not begun: the model it was to make room for cannot be loaded any
    /// more, for this reason.
    InVain(String),
    Failed(String),
}

/// The unload that runs.
#[derive(Debug, Clone)]
pub(crate) struct Unloading {
    pub(crate) key: ServingKey,
    pub(crate) reason: UnloadReason,
    pub(crate) since: Millis,
    /// The runtime is told. Until then it is only a plan, and a request that
    /// arrives runs on the model and ends the plan.
    pub(crate) begun: bool,
    /// The GPU memory that is to be free after it, as far as is known.
    pub(crate) leaves_free: Option<u64>,
}

/// Whether a model can be loaded.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Room {
    Enough,
    /// Only with a part of the model in system memory.
    Spills,
    /// Once these are unloaded, in this order.
    After(Vec<ServingKey>),
    /// Once those in use or leased no longer are. The idle ones have to go too.
    WhenFree {
        used: Vec<ServingKey>,
        idle: Vec<ServingKey>,
    },
    Never(Why),
}

/// What loading a model would take now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Preview {
    /// It is loaded already.
    pub loaded: bool,
    /// Models that would be unloaded for it.
    pub unloads: Vec<ServingKey>,
    /// Models it would have to wait for, until they are not in use or leased.
    pub waits_for: Vec<ServingKey>,
    /// Why it would be refused.
    pub refusal: Option<Refusal>,
}

/// Whether the model fills the runtime profile that the plan needs.
pub(crate) fn in_the_way(model: &LoadedModel, plan: &LoadPlan) -> bool {
    model.key.profile == plan.key.profile && (model.takes_whole_profile || plan.takes_whole_profile)
}

impl Scheduler {
    /// Whether the scheduler loaded it, and nobody else asked for it since. The
    /// model can show as loaded a moment before its load is told to have ended.
    pub(crate) fn is_ours(&self, key: &ServingKey) -> bool {
        let loads = self.loading.as_ref().map(|loading| &loading.plan.key);
        (self.ours.contains_key(key) || loads == Some(key)) && !self.theirs.contains(key)
    }

    pub(crate) fn protection(&self, now: Millis, key: &ServingKey) -> Option<Protection> {
        let settings = &self.settings;
        if settings.pinned.contains(&key.model) {
            Some(Protection::Pinned)
        } else if !settings.unload_all && !self.is_ours(key) {
            Some(Protection::StartedByOwner)
        } else if self.is_used_by_others(now, key) || self.used_since(key).is_some() {
            Some(Protection::InUse)
        } else if self.is_leased(now, key) {
            Some(Protection::Leased)
        } else {
            None
        }
    }

    pub(crate) fn is_leased(&self, now: Millis, key: &ServingKey) -> bool {
        let mut leases = self.leases.values();
        leases.any(|lease| lease.key == *key && lease.until > now)
    }

    /// Whether its runtime said a moment ago that it works, for whomever.
    pub(crate) fn is_used_by_others(&self, now: Millis, key: &ServingKey) -> bool {
        self.in_use_until.get(key).is_some_and(|until| now < *until)
    }

    /// Since when the oldest request on the model runs.
    fn used_since(&self, key: &ServingKey) -> Option<Millis> {
        let its = self.running.values().filter(|running| running.key == *key);
        its.map(|running| running.since).min()
    }

    /// Whether there is room for the model, or which others have to go. Nothing
    /// has to go unless the model fits then.
    ///
    /// One that can lie partly in system memory runs many times slower there, so
    /// unused models make room for all of it on the GPU, and for a while it waits
    /// for those in use. When they cannot, it takes what there is of both.
    pub(crate) fn room(&self, now: Millis, plan: &LoadPlan, free: Memory) -> Room {
        if plan.needs.spills {
            let mut on_gpu = plan.clone();
            on_gpu.needs.spills = false;
            let room = self.room_as_planned(now, &on_gpu, free);
            let worth_it = match &room {
                Room::Enough | Room::After(_) => true,
                Room::WhenFree { used, .. } => {
                    let in_use = |key| {
                        self.protection(now, key) == Some(Protection::InUse)
                            && !self.is_leased(now, key)
                    };
                    self.waits_for_gpu_until(&plan.key)
                        .is_none_or(|until| now < until)
                        && used.iter().all(in_use)
                }
                _ => false,
            };
            if worth_it {
                return room;
            }
        }
        match self.room_as_planned(now, plan, free) {
            Room::Enough if plan.needs.spills => Room::Spills,
            room => room,
        }
    }

    fn room_as_planned(&self, now: Millis, plan: &LoadPlan, free: Memory) -> Room {
        // Those on the same profile, when it runs one model at a time.
        let loaded = self.observed.loaded.iter();
        let (mut going, mut others): (Vec<_>, Vec<_>) =
            loaded.partition(|model| in_the_way(model, plan));
        let protection = |model: &&LoadedModel| self.protection(now, &model.key);
        let keys = |models: &[&LoadedModel]| -> Vec<_> {
            models.iter().map(|model| model.key.clone()).collect()
        };
        if let Some((by, because)) = going.iter().find_map(|model| {
            let because = protection(model).filter(|because| !because.passes())?;
            Some((model.key.model.clone(), because))
        }) {
            return Room::Never(Why::ProfileInUse {
                key: plan.key.clone(),
                by,
                because,
            });
        }
        let must_go = going.len();
        let mut shortage = self.shortage(plan, free, &going);
        // Idle ones first, least recently used before others. Then those in use:
        // what began a moment ago is likely over sooner than what runs for long.
        // A lease comes last, because its app can renew it.
        others.sort_by_key(|model| {
            let key = &model.key;
            let used = self.last_used.get(key).copied();
            match protection(model) {
                None => (0, None, used),
                _ if self.stays_anyway(now, key) => (2, None, used),
                Some(_) => (1, self.used_since(key).map(Reverse), used),
            }
        });
        for model in &others {
            if shortage.is_none() {
                break;
            }
            if protection(model).is_none_or(Protection::passes) {
                going.push(model);
                shortage = self.shortage(plan, free, &going);
            }
        }
        if let Some(mut why) = shortage {
            if let Why::TooLittleMemory { kept, .. } = &mut why {
                *kept = others
                    .iter()
                    .filter_map(|model| {
                        let because = protection(model).filter(|because| !because.passes())?;
                        Some((model.key.model.clone(), because))
                    })
                    .collect();
            }
            return Room::Never(why);
        }
        // One that turned out not to be needed stays, the latest used first.
        let mut place = going.len();
        while place > must_go {
            place -= 1;
            let without: Vec<_> = (going.iter().enumerate())
                .filter(|(other, _)| *other != place)
                .map(|(_, model)| *model)
                .collect();
            if self.shortage(plan, free, &without).is_none() {
                going = without;
            }
        }
        let (busy, idle): (Vec<_>, Vec<_>) = going
            .into_iter()
            .partition(|model| protection(model).is_some());
        match (busy.is_empty(), idle.is_empty()) {
            (false, _) => Room::WhenFree {
                used: keys(&busy),
                idle: keys(&idle),
            },
            (true, false) => Room::After(keys(&idle)),
            (true, true) => Room::Enough,
        }
    }

    /// Why the model does not fit in the memory that is free, once these models
    /// have gone. What is not known does not stand in the way: the runtime
    /// decides then.
    pub(crate) fn shortage(
        &self,
        plan: &LoadPlan,
        free: Memory,
        gone: &[&LoadedModel],
    ) -> Option<Why> {
        let LoadPlan { key, needs, .. } = plan;
        let keep = self.settings.keep_free;
        let (gpu_back, system_back) = self.given_back(plan, gone);
        // What is free, what comes free, and what is to stay free. That is kept
        // of its own memory: none is held back in the RAM because the GPU has
        // less than is to stay free there.
        let of = |free: Option<u64>, back: u64, keep: Option<u64>| {
            let free = free?;
            let keep = keep.unwrap_or(0).min(free.saturating_add(back));
            Some((free, back, keep))
        };
        let gpu = of(free.gpu, gpu_back, keep.gpu);
        let system = of(free.system, system_back, keep.system);
        let kinds = if needs.spills {
            let both = gpu.zip(system).map(|(gpu, system)| {
                (
                    gpu.0.saturating_add(system.0),
                    gpu.1.saturating_add(system.1),
                    gpu.2.saturating_add(system.2),
                )
            });
            let needs = (needs.gpu).map(|gpu| gpu.saturating_add(needs.system.unwrap_or(0)));
            vec![("GPU and system", needs, both)]
        } else {
            vec![("GPU", needs.gpu, gpu), ("system", needs.system, system)]
        };
        kinds.into_iter().find_map(|(kind, needs, memory)| {
            let (needs, (free, back, keep_free)) = (needs?, memory?);
            let room = free.saturating_add(back).saturating_sub(keep_free);
            (needs > room).then(|| Why::TooLittleMemory {
                model: key.model.clone(),
                kind,
                needs,
                free,
                keep_free,
                kept: Vec::new(),
            })
        })
    }

    /// The memory that these give back for the plan, on the GPU and in RAM.
    pub(crate) fn given_back(&self, plan: &LoadPlan, gone: &[&LoadedModel]) -> (u64, u64) {
        let holds = gone.iter();
        let holds = holds.map(|model| self.ours.get(&model.key).unwrap_or(&model.holds));
        // Of a model that could lie in either memory, it is not known how much
        // of one it gives back.
        let holds = holds.filter(|holds| plan.needs.spills || !holds.spills);
        holds.fold((0, 0), |(gpu, system): (u64, u64), holds| {
            (
                gpu.saturating_add(holds.gpu.unwrap_or(0)),
                system.saturating_add(holds.system.unwrap_or(0)),
            )
        })
    }

    pub(crate) fn unload(
        &mut self,
        now: Millis,
        key: ServingKey,
        reason: UnloadReason,
    ) -> Decision {
        self.unloading = Some(Unloading {
            key: key.clone(),
            reason: reason.clone(),
            since: now,
            begun: false,
            leaves_free: None,
        });
        Decision::Unload(key, reason)
    }

    /// Whether the model is being unloaded, so nothing new may run on it.
    pub fn is_going(&self, key: &ServingKey) -> bool {
        let mut unloading = self.unloading.iter();
        unloading.any(|gone| gone.begun && gone.key == *key)
    }

    /// Whether the unload that was decided on is still right, with what is served
    /// and this memory free now. To be asked immediately before the runtime is
    /// told: since the decision a request can have begun on the model, the owner
    /// can have started or pinned it or changed the settings, somebody can have
    /// begun another load, those who needed the memory can have left, and other
    /// programs can have taken or freed some. If it is, nothing new runs on the
    /// model from here on.
    pub fn confirm_unload(&mut self, now: Millis, free: Memory, seen: Observation) -> bool {
        // The driver tells of its own looks, in their order.
        let mut then = self.clone();
        then.observe(now, seen);
        let right = then.is_unload_right(now, free);
        // Of an unload before this one the memory can be on its way still.
        let free = self.free_after_unloads(now, free).gpu;
        let given_back = |key: &ServingKey| {
            let model = then.observed.loaded.iter().find(|model| model.key == *key);
            let holds = then.ours.get(key).or(model.map(|model| &model.holds));
            holds.filter(|holds| !holds.spills)?.gpu
        };
        if let Some(unloading) = &mut self.unloading {
            unloading.begun = right;
            let back = given_back(&unloading.key);
            unloading.leaves_free = free.zip(back).map(|(free, back)| free.saturating_add(back));
        }
        right
    }

    /// The free memory, with what an unload gave back a moment ago. That can show
    /// late.
    pub(crate) fn free_after_unloads(&self, now: Millis, free: Memory) -> Memory {
        let settles = self.settles_at.is_some_and(|at| now < at);
        let expected = self.leaves_free.filter(|_| settles).unwrap_or(0);
        Memory {
            gpu: free.gpu.map(|free| free.max(expected)),
            ..free
        }
    }

    fn is_unload_right(&self, now: Millis, free: Memory) -> bool {
        let Some(Unloading { key, reason, .. }) = &self.unloading else {
            return false;
        };
        if !self.others_are_idle(Some(key)) {
            return false;
        }
        match reason {
            UnloadReason::MakesRoomFor(next) => {
                let loaded = |request: &Request| {
                    let mut loaded = self.observed.loaded.iter();
                    loaded.any(|model| request.is_for(&model.key))
                };
                let mut requests = self.waiting.iter().map(|waiting| &waiting.request);
                let needs_it = requests.find(|other| other.plan.key == *next && !loaded(other));
                needs_it.is_some_and(|request| {
                    let room = self.room(now, &request.plan, free);
                    matches!(room, Room::After(keys) if keys.contains(key))
                })
            }
            UnloadReason::Idle => self.idle().any(|(at, idle)| at <= now && idle == key),
        }
    }

    /// The unload ended. When it failed, those who needed the memory are
    /// refused; only a new request tries again.
    pub fn unload_ended(&mut self, now: Millis, outcome: UnloadOutcome) -> Vec<Decision> {
        let Some(Unloading {
            key,
            reason,
            leaves_free,
            ..
        }) = self.unloading.take()
        else {
            return Vec::new();
        };
        match outcome {
            UnloadOutcome::Unloaded => {
                self.observed.loaded.retain(|model| model.key != key);
                self.ours.remove(&key);
                self.last_used.remove(&key);
                self.settles_at = Some(now + SETTLING);
                self.leaves_free = leaves_free;
                Vec::new()
            }
            UnloadOutcome::NotThere if !self.is_loaded(&key) => {
                // Its memory can show late.
                self.settles_at = Some(now + SETTLING);
                self.leaves_free = None;
                Vec::new()
            }
            // One that is still loaded cannot be reached now. Another may go.
            UnloadOutcome::InUse | UnloadOutcome::NotThere => {
                self.last_used.insert(key.clone(), now);
                self.in_use_until.insert(key, now + 2 * LOOK_AGAIN);
                Vec::new()
            }
            UnloadOutcome::Withdrawn => Vec::new(),
            UnloadOutcome::InVain(why) => {
                let UnloadReason::MakesRoomFor(waiting) = reason else {
                    return Vec::new();
                };
                let model = waiting.model.clone();
                let why = Why::NotLoadable { model, reason: why };
                self.refuse_load(&waiting, Refusal::new(RefusalCode::NotLoadable, why))
            }
            UnloadOutcome::Failed(why) => {
                // An idle model is tried again after it was idle as long again.
                self.last_used.insert(key.clone(), now);
                let UnloadReason::MakesRoomFor(waiting) = reason else {
                    return Vec::new();
                };
                self.does_not_fit(
                    &waiting,
                    Why::UnloadFailed {
                        model: waiting.model.clone(),
                        unloading: key.model,
                        reason: why,
                    },
                )
            }
        }
    }

    /// When the first model has been idle for as long as the owner set.
    pub(crate) fn next_idle(&self) -> Option<Millis> {
        self.idle().map(|(at, _)| at).min()
    }

    /// The models the scheduler loaded that nothing keeps loaded, and when each
    /// has been idle for as long as the owner set.
    fn idle(&self) -> impl Iterator<Item = (Millis, &ServingKey)> {
        let after = self.settings.unload_idle_after;
        let ours = self.ours.keys();
        let ours = ours.filter(|key| self.is_ours(key) && self.is_loaded(key));
        ours.filter_map(move |key| {
            let at = self.last_used.get(key)?.saturating_add(after?);
            // Asked for that moment: a lease may have ended by then.
            self.protection(at, key).is_none().then_some((at, key))
        })
    }

    pub(crate) fn unload_idle(&mut self, now: Millis) -> Option<Decision> {
        let (_, key) = self.idle().filter(|(at, _)| *at <= now).min()?;
        let key = key.clone();
        Some(self.unload(now, key, UnloadReason::Idle))
    }

    /// Keep a model for so long, at most as long as the owner allows. `loaded`
    /// says whether the latest look shows it so, which the scheduler may not have
    /// been told of while it had nothing to do. The same app asking again for the
    /// same model renews its lease.
    pub fn lease(
        &mut self,
        now: Millis,
        caller: Caller,
        key: ServingKey,
        time: Option<Millis>,
        loaded: bool,
    ) -> Result<(LeaseId, Lease), Refusal> {
        let loads = self.loading.as_ref().map(|loading| &loading.plan.key);
        if self.is_going(&key) || !(loaded || loads == Some(&key)) {
            let model = key.model;
            return Err(Refusal::new(
                RefusalCode::NotLoaded,
                Why::NotLoaded { model },
            ));
        }
        // While nothing is decided, nobody else ends them.
        self.leases.retain(|_, lease| lease.until > now);
        let longest = self.settings.longest_lease;
        let until = now.saturating_add(time.map_or(longest, |time| time.min(longest)));
        let lease = Lease {
            caller,
            key,
            since: now,
            until,
        };
        let same = self
            .leases
            .iter()
            .find(|(_, other)| other.caller == lease.caller && other.key == lease.key)
            .map(|(id, _)| *id);
        let own = |other: &&Lease| other.caller.who == lease.caller.who;
        let held = self.leases.values().filter(own).count();
        // The app names itself, so its name is no bound.
        if same.is_none() && held >= self.settings.places {
            return Err(Refusal::new(
                RefusalCode::QueueFull,
                Why::TooManyLeases { held },
            ));
        }
        let id = same.unwrap_or_else(|| LeaseId(self.next_number()));
        self.leases.insert(id, lease.clone());
        Ok((id, lease))
    }

    /// End a lease. Whether there was one, for a caller `may_end` allows.
    pub fn release(&mut self, id: LeaseId, may_end: impl Fn(&Caller) -> bool) -> bool {
        let found = self.leases.get(&id);
        if !found.is_some_and(|lease| may_end(&lease.caller)) {
            return false;
        }
        self.leases.remove(&id).is_some()
    }

    /// End the leases that may no longer be kept.
    pub fn end_leases(&mut self, keeps: impl Fn(&Lease) -> bool) {
        self.leases.retain(|_, lease| keeps(lease));
    }

    /// What a request for this model would take now, with this memory free.
    pub fn preview(&self, now: Millis, plan: &LoadPlan, free: Memory) -> Preview {
        if self.is_loaded(&plan.key) {
            // One that is being unloaded is loaded again.
            return Preview {
                loaded: !self.is_going(&plan.key),
                ..Preview::default()
            };
        }
        let own = self.loading.iter().map(|loading| &loading.plan.key);
        if own
            .chain(&self.observed.loading)
            .any(|key| *key == plan.key)
        {
            // It would wait for that load, which has its memory already.
            return Preview::default();
        }
        if self.uncertain().any(|key| *key == plan.key) {
            return Preview {
                refusal: Some(Self::still_unknown(&plan.key)),
                ..Preview::default()
            };
        }
        match self.room(now, plan, free) {
            Room::Enough | Room::Spills => Preview::default(),
            Room::After(unloads) => Preview {
                unloads,
                ..Preview::default()
            },
            Room::WhenFree { used, .. } => Preview {
                waits_for: used,
                ..Preview::default()
            },
            Room::Never(why) => Preview {
                refusal: Some(Refusal::new(RefusalCode::ModelDoesNotFit, why)),
                ..Preview::default()
            },
        }
    }
}
