use crate::request::{
    LoadPlan, Memory, Millis, Refusal, RefusalCode, Request, RequestId, ServingKey, Who, Why,
};
use std::collections::BTreeMap;

/// What the owner set. The limits are checked when a request arrives, so a
/// change never throws out one that waits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// The longest a request may wait, loading included.
    pub max_wait: Millis,
    /// How many requests may wait at once.
    pub places: usize,
    /// How many of them one caller may have.
    pub places_per_caller: usize,
    /// The same for requests from the network, which count in both.
    pub network_places: usize,
    pub network_places_per_caller: usize,
    /// Memory that is left to other programs.
    pub keep_free: Memory,
}

/// A model that runs now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedModel {
    pub key: ServingKey,
    /// Its runtime profile runs one model at a time.
    pub takes_whole_profile: bool,
}

/// What the serving manager shows now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Observation {
    pub loaded: Vec<LoadedModel>,
    /// Models that are being loaded, by whomever.
    pub loading: Vec<ServingKey>,
    /// Models on their way out. Their memory comes free, so nothing is loaded
    /// meanwhile.
    pub unloading: Vec<ServingKey>,
    /// Models with a load whose outcome is not known.
    pub uncertain: Vec<ServingKey>,
    /// Loads that failed, with the reason.
    pub failed: Vec<(ServingKey, String)>,
    /// Runtime profiles that do not run, so nothing is loaded there.
    pub stopped: Vec<String>,
}

/// How a load ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadOutcome {
    Loaded,
    Failed(String),
    /// Whether the model runs is not known.
    Unknown(String),
}

/// What to do now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// The request runs, on this serving of its model. It counts as running
    /// until [`Scheduler::leave`].
    Admit(RequestId, ServingKey),
    Refuse(RequestId, Refusal),
    /// Load the model, once, and report with [`Scheduler::load_ended`].
    Load(LoadPlan),
    /// Read the free memory now, report it and decide again.
    SampleMemory,
}

#[derive(Debug)]
pub(crate) struct Waiting {
    pub(crate) id: RequestId,
    pub(crate) request: Request,
    pub(crate) deadline: Millis,
}

/// The load that runs.
#[derive(Debug)]
pub(crate) struct Loading {
    pub(crate) plan: LoadPlan,
    pub(crate) since: Millis,
}

impl Loading {
    /// How long it still takes, going by the last time.
    pub(crate) fn remaining(&self, now: Millis) -> Option<Millis> {
        let ran = now.saturating_sub(self.since);
        self.plan
            .usual_time
            .map(|usual| usual.saturating_sub(ran))
            .filter(|remaining| *remaining > 0)
    }
}

/// The least a client is told to wait before it asks again.
const SOON: Millis = 1000;

#[derive(Debug)]
pub struct Scheduler {
    settings: Settings,
    last_id: u64,
    /// In the order they arrived.
    pub(crate) waiting: Vec<Waiting>,
    /// On which model, and whose. A call through a connector is nobody's.
    pub(crate) running: BTreeMap<RequestId, (ServingKey, Option<Who>)>,
    pub(crate) observed: Observation,
    pub(crate) loading: Option<Loading>,
    /// Loads that ended without anyone knowing how, until the model is seen
    /// loaded or its profile stopped.
    unsettled: Vec<ServingKey>,
    /// Free memory, for the next decision.
    free: Option<Memory>,
}

impl Scheduler {
    pub fn new(settings: Settings) -> Self {
        Self {
            settings,
            last_id: 0,
            waiting: Vec::new(),
            running: BTreeMap::new(),
            observed: Observation::default(),
            loading: None,
            unsettled: Vec::new(),
            free: None,
        }
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn set_settings(&mut self, settings: Settings) {
        self.settings = settings;
    }

    fn next_id(&mut self) -> RequestId {
        self.last_id += 1;
        RequestId(self.last_id)
    }

    /// A request that runs on a loaded model without having waited.
    pub fn run(&mut self, key: ServingKey, who: Option<Who>) -> RequestId {
        let id = self.next_id();
        self.running.insert(id, (key, who));
        id
    }

    /// A request for a model that is not loaded. It waits, unless there is no
    /// place for it.
    pub fn arrive(&mut self, now: Millis, request: Request) -> Result<RequestId, Refusal> {
        let max_wait = request.max_wait.map_or(self.settings.max_wait, |own| {
            own.min(self.settings.max_wait)
        });
        let deadline = request.arrived.saturating_add(max_wait);
        let its_own = |other: &&Waiting| other.request.caller.who == request.caller.who;
        let from_network = |other: &&Waiting| other.request.from_network;
        let waiting = self.waiting.iter();
        let mut counts = vec![(
            waiting.clone().count(),
            self.settings.places,
            waiting.clone().filter(its_own).count(),
            self.settings.places_per_caller,
        )];
        if request.from_network {
            let waiting = waiting.filter(from_network);
            counts.push((
                waiting.clone().count(),
                self.settings.network_places,
                waiting.filter(its_own).count(),
                self.settings.network_places_per_caller,
            ));
        }
        let full = counts
            .into_iter()
            .find_map(|(waiting, places, own, per_caller)| {
                if waiting >= places {
                    Some(Why::NoPlace { waiting })
                } else if own >= per_caller {
                    Some(Why::NoPlaceForCaller { waiting: own })
                } else {
                    None
                }
            });
        if let Some(why) = full {
            let again = self.soon(now);
            return Err(Refusal::new(RefusalCode::QueueFull, why).retry_after(again));
        }
        let id = self.next_id();
        let place = self
            .waiting
            .partition_point(|other| other.request.arrived <= request.arrived);
        self.waiting.insert(
            place,
            Waiting {
                id,
                request,
                deadline,
            },
        );
        Ok(id)
    }

    /// The request ended, or its caller left. A load that runs for it goes on.
    pub fn leave(&mut self, id: RequestId) {
        self.running.remove(&id);
        self.waiting.retain(|waiting| waiting.id != id);
    }

    pub fn observe(&mut self, observed: Observation) {
        self.unsettled.retain(|key| {
            !observed.stopped.contains(&key.profile)
                && !observed.loaded.iter().any(|model| model.key == *key)
        });
        let own = self.loading.as_ref().map(|loading| &loading.plan.key);
        for waiting in &mut self.waiting {
            let request = &mut waiting.request;
            let mut others = observed.loading.iter().filter(|key| own != Some(key));
            request.joins |= others.any(|key| request.is_for(key));
        }
        self.observed = observed;
    }

    /// Whether nobody knows what became of the last load of the model.
    pub fn is_unsettled(&self, key: &ServingKey) -> bool {
        self.unsettled.contains(key)
    }

    /// What became of the last load of the model is known now: somebody started
    /// it, or its runtime told.
    pub fn settled(&mut self, key: &ServingKey) {
        self.unsettled.retain(|unsettled| unsettled != key);
    }

    /// The free memory now. It holds for the next [`Scheduler::decide`] only,
    /// because other programs change it without telling.
    pub fn memory_sampled(&mut self, free: Memory) {
        self.free = Some(free);
    }

    /// The load ended. Everyone who waited for a load that failed is refused;
    /// only a new request tries again.
    pub fn load_ended(&mut self, outcome: LoadOutcome) -> Vec<Decision> {
        let Some(Loading { plan, .. }) = self.loading.take() else {
            return Vec::new();
        };
        self.observed.loading.retain(|key| *key != plan.key);
        let refusal = match outcome {
            LoadOutcome::Loaded => {
                self.observed.loaded.retain(|model| model.key != plan.key);
                self.observed.loaded.push(LoadedModel {
                    key: plan.key,
                    takes_whole_profile: plan.takes_whole_profile,
                });
                return Vec::new();
            }
            LoadOutcome::Failed(reason) => {
                let model = plan.key.model.clone();
                Refusal::new(RefusalCode::LoadFailed, Why::LoadFailed { model, reason })
            }
            LoadOutcome::Unknown(reason) => {
                self.unsettled.push(plan.key.clone());
                let model = plan.key.model.clone();
                Refusal::new(
                    RefusalCode::LoadOutcomeUnknown,
                    Why::LoadUnknown { model, reason },
                )
            }
        };
        self.refuse_all(&refusal, |waiting| waiting.request.plan.key == plan.key)
    }

    /// The load that was decided on was not begun after all.
    pub fn load_not_begun(&mut self) {
        self.loading = None;
    }

    fn refuse_all(&mut self, refusal: &Refusal, which: impl Fn(&Waiting) -> bool) -> Vec<Decision> {
        self.waiting
            .extract_if(.., |waiting| which(waiting))
            .map(|waiting| Decision::Refuse(waiting.id, refusal.clone()))
            .collect()
    }

    /// What to do now. Nothing is decided twice: what it answers has happened
    /// as far as the scheduler is concerned.
    pub fn decide(&mut self, now: Millis) -> Vec<Decision> {
        let mut decisions = self.refuse_late(now);
        self.admit_loaded(&mut decisions);
        self.refuse_uncertain(&mut decisions);
        self.refuse_joined(&mut decisions);
        // One at a time, whoever began it: memory is known only while nothing
        // else changes it.
        while self.loading.is_none()
            && self.observed.loading.is_empty()
            && self.observed.unloading.is_empty()
        {
            let Some(next) = self.waiting.first() else {
                break;
            };
            let plan = next.request.plan.clone();
            if let Some(why) = self.profile_in_use(&plan) {
                decisions.extend(self.does_not_fit(&plan.key, why));
                continue;
            }
            let Some(free) = self.free else {
                decisions.push(Decision::SampleMemory);
                break;
            };
            if let Some(why) = self.shortage(&plan, free) {
                decisions.extend(self.does_not_fit(&plan.key, why));
                continue;
            }
            self.loading = Some(Loading {
                plan: plan.clone(),
                since: now,
            });
            decisions.push(Decision::Load(plan));
        }
        self.free = None;
        decisions
    }

    /// When to decide again if nothing happens before.
    pub fn wake_at(&self) -> Option<Millis> {
        self.waiting.iter().map(|waiting| waiting.deadline).min()
    }

    /// Refuse the requests whose time is over, and decide nothing else: for when
    /// what is served cannot be observed. A memory sample is of no use then.
    pub fn expire(&mut self, now: Millis) -> Vec<Decision> {
        self.free = None;
        self.refuse_late(now)
    }

    fn refuse_late(&mut self, now: Millis) -> Vec<Decision> {
        let again = self.soon(now);
        let loading = self.loading.as_ref().map(|loading| {
            let ran = now.saturating_sub(loading.since);
            (loading.plan.key.model.clone(), ran)
        });
        self.waiting
            .extract_if(.., |waiting| waiting.deadline <= now)
            .map(|waiting| {
                let why = Why::WaitedTooLong {
                    model: waiting.request.plan.key.model,
                    waited: now.saturating_sub(waiting.request.arrived),
                    loading: loading.clone(),
                };
                let refusal = Refusal::new(RefusalCode::WaitExpired, why).retry_after(again);
                Decision::Refuse(waiting.id, refusal)
            })
            .collect()
    }

    fn admit_loaded(&mut self, decisions: &mut Vec<Decision>) {
        let mut place = 0;
        while let Some(Waiting { id, request, .. }) = self.waiting.get(place) {
            let loaded = || self.observed.loaded.iter().map(|model| &model.key);
            let serving = loaded()
                .find(|key| **key == request.plan.key)
                .or_else(|| loaded().find(|key| request.is_for(key)));
            let Some(serving) = serving.cloned() else {
                place += 1;
                continue;
            };
            let running = (serving.clone(), Some(request.caller.who.clone()));
            self.running.insert(*id, running);
            decisions.push(Decision::Admit(*id, serving));
            self.waiting.remove(place);
        }
    }

    fn refuse_uncertain(&mut self, decisions: &mut Vec<Decision>) {
        let uncertain: Vec<_> = self
            .observed
            .uncertain
            .iter()
            .chain(&self.unsettled)
            .cloned()
            .collect();
        for key in uncertain {
            let refusal = Refusal::new(
                RefusalCode::LoadOutcomeUnknown,
                Why::StillUnknown { key: key.clone() },
            );
            decisions.extend(self.refuse_all(&refusal, |waiting| {
                waiting.request.plan.key == key && !waiting.request.takes_over
            }));
        }
    }

    /// Refuse those who waited for a load of somebody else, or for one they were
    /// to go on with, that is over and did not load the model.
    fn refuse_joined(&mut self, decisions: &mut Vec<Decision>) {
        let own = self.loading.as_ref().map(|loading| &loading.plan.key);
        let observed = &self.observed;
        let over = self.waiting.extract_if(.., |waiting| {
            let request = &waiting.request;
            let mut loads = observed.loading.iter().chain(own);
            // What is seen now counts, also for a load that was begun here.
            let key = &request.plan.key;
            let failed = observed.failed.iter().any(|(failed, _)| failed == key);
            let unknown = self.unsettled.contains(key) && !failed;
            let goes_on = request.takes_over && (unknown || observed.uncertain.contains(key));
            (request.joins || request.takes_over)
                && !goes_on
                && !loads.any(|key| request.is_for(key))
        });
        for waiting in over {
            let key = waiting.request.plan.key;
            let failed = observed.failed.iter().find(|(failed, _)| *failed == key);
            let why = Why::OtherLoadFailed {
                model: key.model,
                reason: failed.map(|(_, reason)| reason.clone()),
            };
            let refusal = Refusal::new(RefusalCode::LoadFailed, why);
            decisions.push(Decision::Refuse(waiting.id, refusal));
        }
    }

    fn does_not_fit(&mut self, key: &ServingKey, why: Why) -> Vec<Decision> {
        let refusal = Refusal::new(RefusalCode::ModelDoesNotFit, why);
        self.refuse_all(&refusal, |waiting| waiting.request.plan.key == *key)
    }

    /// The requests whose runtime profile is taken by another model.
    pub fn crowded_out(&self) -> Vec<RequestId> {
        let taken = |waiting: &&Waiting| self.profile_in_use(&waiting.request.plan).is_some();
        let waiting = self.waiting.iter().filter(taken);
        waiting.map(|waiting| waiting.id).collect()
    }

    /// Load the model of a waiting request in another way.
    pub fn plan_again(&mut self, id: RequestId, plan: LoadPlan) {
        if let Some(waiting) = self.waiting.iter_mut().find(|waiting| waiting.id == id) {
            waiting.request.plan = plan;
        }
    }

    /// Why the profile cannot take the model, when it runs one at a time and
    /// runs another.
    fn profile_in_use(&self, plan: &LoadPlan) -> Option<Why> {
        let other = self.observed.loaded.iter().find(|model| {
            model.key.profile == plan.key.profile
                && (model.takes_whole_profile || plan.takes_whole_profile)
        })?;
        Some(Why::ProfileInUse {
            key: plan.key.clone(),
            by: other.key.model.clone(),
        })
    }

    /// Why the model does not fit in the memory that is free. What is not
    /// known does not stand in the way: the runtime decides then.
    fn shortage(&self, plan: &LoadPlan, free: Memory) -> Option<Why> {
        let LoadPlan { key, needs, .. } = plan;
        let keep = self.settings.keep_free;
        // Each kind is kept free of its own memory: none is held back in the RAM
        // because the GPU has less left than is to stay free there.
        let of = |free: Option<u64>, keep: Option<u64>| {
            free.map(|free| (free, keep.unwrap_or(0).min(free)))
        };
        let (gpu, system) = (of(free.gpu, keep.gpu), of(free.system, keep.system));
        let kinds = if needs.spills {
            let both = gpu.zip(system).map(|(gpu, system)| {
                (
                    gpu.0.saturating_add(system.0),
                    gpu.1.saturating_add(system.1),
                )
            });
            let needs = (needs.gpu).map(|gpu| gpu.saturating_add(needs.system.unwrap_or(0)));
            vec![("GPU and system", needs, both)]
        } else {
            vec![("GPU", needs.gpu, gpu), ("system", needs.system, system)]
        };
        kinds.into_iter().find_map(|(name, needs, memory)| {
            let (needs, (free, keep)) = (needs?, memory?);
            (needs > free.saturating_sub(keep)).then(|| Why::TooLittleMemory {
                model: key.model.clone(),
                kind: name,
                needs,
                free,
                keep_free: keep,
            })
        })
    }

    /// When a client that finds no place, or waited in vain, can ask again.
    fn soon(&self, now: Millis) -> Millis {
        self.loading
            .as_ref()
            .and_then(|loading| loading.remaining(now))
            .unwrap_or(SOON)
            .max(SOON)
    }
}
