use crate::cloud::Cloud;
use crate::order::History;
use crate::outlook::{Next, Outlook};
use crate::request::{
    Caller, LoadPlan, Memory, Millis, Needs, Priority, Refusal, RefusalCode, Request, RequestId,
    ServingKey, Who, Why,
};
use crate::unload::{in_the_way, Lease, LeaseId, UnloadReason, Unloading};
use std::collections::{BTreeMap, BTreeSet};

/// What the owner set. The limits are checked when a request arrives, so a
/// change never throws out one that waits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// The longest a request may wait, loading included.
    pub max_wait: Millis,
    /// How many requests may wait at once.
    pub places: usize,
    /// How many of them one endpoint key may have.
    pub places_per_caller: usize,
    /// How many of them the owner may have.
    pub places_of_owner: usize,
    /// The same for requests from the network, which count in both.
    pub network_places: usize,
    pub network_places_per_caller: usize,
    /// Memory that is left to other programs.
    pub keep_free: Memory,
    /// Models that are never unloaded.
    pub pinned: BTreeSet<String>,
    /// Models that somebody else started may be unloaded too.
    pub unload_all: bool,
    /// Unload a model the scheduler loaded that nobody used for so long.
    pub unload_idle_after: Option<Millis>,
    /// The longest a lease lasts unless it is renewed.
    pub longest_lease: Millis,
    /// How many requests may go ahead of one that needs a loaded model to go.
    pub may_go_ahead: u32,
    /// How many requests may run at once at a cloud provider, by its id. None is
    /// said for one without a limit.
    pub provider_limits: BTreeMap<String, usize>,
}

/// A model that runs now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedModel {
    pub key: ServingKey,
    /// Its runtime profile runs one model at a time.
    pub takes_whole_profile: bool,
    /// The memory it is expected to give back, for one that somebody else
    /// started. The scheduler knows what it loaded itself.
    pub holds: Needs,
    /// The owner unloads it: it takes no new requests, and goes once those that
    /// run on it have ended.
    pub leaves: bool,
}

/// What the serving manager shows now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Observation {
    /// When the look began. What happened since may not show in it.
    pub began: Millis,
    pub loaded: Vec<LoadedModel>,
    /// Models that are being loaded, by whomever, and those whose runtime starts
    /// again by itself. They will be there again, so they stay whose they were.
    pub loading: Vec<ServingKey>,
    /// Models that their runtime lets go of now. Their memory comes free, so
    /// nothing is loaded meanwhile.
    pub unloading: Vec<ServingKey>,
    /// Models with a load whose outcome is not known.
    pub uncertain: Vec<ServingKey>,
    /// Loads that failed, with the reason.
    pub failed: Vec<(ServingKey, String)>,
    /// Runtime profiles that do not run, so nothing is loaded there.
    pub stopped: Vec<String>,
    /// What a loaded model holds is still being found out.
    pub measuring: bool,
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
    /// Unload the model, once, and report with [`Scheduler::unload_ended`].
    Unload(ServingKey, UnloadReason),
    /// Read the free memory now, report it and decide again.
    SampleMemory,
}

/// A request that runs. `whose` is none for a call through a connector.
#[derive(Debug, Clone)]
pub(crate) struct Running {
    pub(crate) key: ServingKey,
    pub(crate) whose: Option<Who>,
    pub(crate) since: Millis,
}

#[derive(Debug, Clone)]
pub(crate) struct Waiting {
    pub(crate) id: RequestId,
    pub(crate) request: Request,
    pub(crate) deadline: Millis,
    /// How many went ahead of it.
    pub(crate) overtaken: u32,
}

/// The load that runs.
#[derive(Debug, Clone)]
pub(crate) struct Loading {
    pub(crate) plan: LoadPlan,
    pub(crate) since: Millis,
    /// Free memory before it began.
    free: Memory,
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

/// How soon to look again at what nobody tells of: memory, and requests that
/// did not come through Pumas.
pub(crate) const LOOK_AGAIN: Millis = 500;

/// The least a client is told to wait before it asks again.
pub(crate) const SOON: Millis = 1000;

/// A clone answers what the scheduler would show or decide, without changing it.
#[derive(Debug, Clone)]
pub struct Scheduler {
    pub(crate) settings: Settings,
    last_id: u64,
    /// In the order they arrived.
    pub(crate) waiting: Vec<Waiting>,
    /// On which model, and whose. A call through a connector is nobody's.
    pub(crate) running: BTreeMap<RequestId, Running>,
    pub(crate) observed: Observation,
    pub(crate) loading: Option<Loading>,
    /// Loads that ended without anyone knowing how, until the model is seen
    /// loaded or its profile stopped.
    unsettled: Vec<ServingKey>,
    /// Free memory, for the next decision.
    free: Option<Memory>,
    /// What the scheduler loaded that still runs, and the memory it holds.
    pub(crate) ours: BTreeMap<ServingKey, Needs>,
    /// Servings that somebody else asked to start since the scheduler began to
    /// load them last. They are not its own, whatever it did before or after.
    pub(crate) theirs: BTreeSet<ServingKey>,
    /// When a request last used each loaded model, or it was first seen.
    pub(crate) last_used: BTreeMap<ServingKey, Millis>,
    pub(crate) leases: BTreeMap<LeaseId, Lease>,
    pub(crate) unloading: Option<Unloading>,
    /// Models that the owner is starting now, once for each start.
    starting: Vec<ServingKey>,
    /// When the last such start ended. An earlier look may not show it.
    start_ended: Millis,
    /// Models that the runtime was seen working on for somebody else, until
    /// then.
    pub(crate) in_use_until: BTreeMap<ServingKey, Millis>,
    pub(crate) history: History,
    pub(crate) cloud: Cloud,
    /// The loaded models that have to go for each model that waits, while one of
    /// them is in use or expects more requests.
    pub(crate) held_up: BTreeMap<ServingKey, Vec<ServingKey>>,
    /// Memory that was just given back may not show yet, until then.
    pub(crate) settles_at: Option<Millis>,
    /// When to look again although nothing happened.
    pub(crate) look_again: Option<Millis>,
    /// Models of which it is being asked how, or whether, they can be loaded.
    pub(crate) asked: BTreeSet<ServingKey>,
    /// Models of which that gets no answer, as when their drive hangs.
    pub(crate) silent: BTreeSet<ServingKey>,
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
            ours: BTreeMap::new(),
            theirs: BTreeSet::new(),
            last_used: BTreeMap::new(),
            leases: BTreeMap::new(),
            unloading: None,
            starting: Vec::new(),
            start_ended: 0,
            in_use_until: BTreeMap::new(),
            history: History::default(),
            cloud: Cloud::default(),
            held_up: BTreeMap::new(),
            settles_at: None,
            look_again: None,
            asked: BTreeSet::new(),
            silent: BTreeSet::new(),
        }
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn set_settings(&mut self, settings: Settings) {
        self.settings = settings;
    }

    pub(crate) fn next_number(&mut self) -> u64 {
        self.last_id += 1;
        self.last_id
    }

    pub(crate) fn next_id(&mut self) -> RequestId {
        RequestId(self.next_number())
    }

    /// A request that runs on a loaded model without having waited. None when
    /// that model is being unloaded, or makes way for one that waits longer or
    /// matters more: the request has to wait too. `caller` is none for a call
    /// through a connector.
    pub fn run(
        &mut self,
        now: Millis,
        key: &ServingKey,
        caller: Option<&Caller>,
        priority: Priority,
    ) -> Option<RequestId> {
        if self.is_going(key) || self.makes_way(now, key, priority) {
            return None;
        }
        let id = self.next_id();
        self.asks_for(now, key);
        self.begins(now, id, key, caller, priority);
        Some(id)
    }

    /// A request for a model that is not loaded. It waits, unless there is no
    /// place for it.
    pub fn arrive(&mut self, now: Millis, request: Request) -> Result<RequestId, Refusal> {
        let deadline = self.deadline(request.arrived, request.max_wait);
        if let Some(why) = self.no_place(&request.caller.who, request.from_network) {
            let again = self.soon(now);
            return Err(Refusal::new(RefusalCode::QueueFull, why).retry_after(again));
        }
        let id = self.next_id();
        self.asks_for(request.arrived, &request.plan.key);
        let place = self
            .waiting
            .partition_point(|other| other.request.arrived <= request.arrived);
        self.waiting.insert(
            place,
            Waiting {
                id,
                request,
                deadline,
                overtaken: 0,
            },
        );
        Ok(id)
    }

    /// Until when a request may wait.
    pub(crate) fn deadline(&self, arrived: Millis, own: Option<Millis>) -> Millis {
        let longest = self.settings.max_wait;
        arrived.saturating_add(own.map_or(longest, |own| own.min(longest)))
    }

    /// Why there is no place for one more request to wait, for a local model or
    /// a cloud one: they share the places.
    pub(crate) fn no_place(&self, who: &Who, from_network: bool) -> Option<Why> {
        let settings = &self.settings;
        let local = self.waiting.iter().map(|waiting| {
            let request = &waiting.request;
            (&request.caller.who, request.from_network)
        });
        let waiting = local.chain(self.cloud.who_waits());
        let full = |places, per_caller, only_network: bool| {
            let counted = waiting
                .clone()
                .filter(|(_, network)| *network || !only_network);
            let own = counted.clone().filter(|(other, _)| *other == who).count();
            let waiting = counted.count();
            if waiting >= places {
                Some(Why::NoPlace { waiting })
            } else if own >= per_caller {
                Some(Why::NoPlaceForCaller { waiting: own })
            } else {
                None
            }
        };
        let per_caller = match who {
            Who::Owner => settings.places_of_owner,
            Who::Key(_) => settings.places_per_caller,
        };
        full(settings.places, per_caller, false).or_else(|| {
            let per_caller = settings.network_places_per_caller;
            from_network
                .then(|| full(settings.network_places, per_caller, true))
                .flatten()
        })
    }

    /// The requests that run on this model now.
    pub fn runs_on(&self, key: &ServingKey) -> Vec<RequestId> {
        let running = self.running.iter().filter(|(_, it)| it.key == *key);
        running.map(|(id, _)| *id).collect()
    }

    /// The request ended, or its caller left. A load that runs for it goes on.
    pub fn leave(&mut self, now: Millis, id: RequestId) {
        if let Some(Running { key, .. }) = self.running.remove(&id) {
            self.last_used.insert(key.clone(), now);
            self.history.ended(now, key);
        }
        self.waiting.retain(|waiting| waiting.id != id);
        self.cloud.leave(id);
    }

    /// What is served now. The looks have to be told in the order they were
    /// made, and before the end of a load or unload that they may show: an
    /// older one would take back what is known since.
    pub fn observe(&mut self, now: Millis, observed: Observation) {
        let stays = |key: &ServingKey| {
            observed.loaded.iter().any(|model| model.key == *key)
                || observed.loading.contains(key)
                // It can stay after all.
                || observed.unloading.contains(key)
                || observed.uncertain.contains(key)
        };
        self.ours.retain(|key, _| stays(key));
        self.last_used.retain(|key, _| stays(key));
        self.leases
            .retain(|_, lease| stays(&lease.key) || lease.since >= observed.began);
        for model in &observed.loaded {
            self.last_used.entry(model.key.clone()).or_insert(now);
        }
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

    /// Whether the model is loaded, as far as is known.
    pub fn is_loaded(&self, key: &ServingKey) -> bool {
        self.observed.loaded.iter().any(|model| model.key == *key)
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

    /// Somebody else starts the model here, so it is theirs, also if the
    /// scheduler loaded it before or loads it now. Until this start is over
    /// ([`Scheduler::owner_start_ended`]) nothing else is loaded or unloaded: it
    /// may wait for its turn, and nobody sees it loading meanwhile.
    pub fn started_by_owner(&mut self, key: ServingKey) {
        self.theirs.insert(key.clone());
        self.starting.push(key);
    }

    pub fn owner_start_ended(&mut self, now: Millis, key: &ServingKey) {
        self.start_ended = now;
        if let Some(place) = self.starting.iter().position(|other| other == key) {
            self.starting.swap_remove(place);
        }
    }

    /// Whether something it loaded still runs, or a lease holds a model, going by
    /// the last look.
    pub fn holds_any(&self) -> bool {
        !self.ours.is_empty() || !self.leases.is_empty()
    }

    /// Whose the model is that is loaded now: the scheduler's own, unless this
    /// goes on with a load of somebody else.
    fn claim(&mut self, key: &ServingKey) {
        if self.unsettled.contains(key) {
            // Its own load, or theirs since.
        } else if self.observed.uncertain.contains(key) {
            self.theirs.insert(key.clone());
        } else {
            self.theirs.remove(key);
        }
    }

    /// The free memory now. It holds for the next [`Scheduler::decide`] only,
    /// because other programs change it without telling.
    pub fn memory_sampled(&mut self, free: Memory) {
        self.free = Some(free);
    }

    /// The load ended, and this memory is free now. Everyone who waited for a
    /// load that failed is refused; only a new request tries again.
    pub fn load_ended(&mut self, now: Millis, outcome: LoadOutcome, free: Memory) -> Vec<Decision> {
        let Some(Loading {
            plan,
            free: before,
            since,
        }) = self.loading.take()
        else {
            return Vec::new();
        };
        self.observed.loading.retain(|key| *key != plan.key);
        let refusal = match outcome {
            LoadOutcome::Loaded => {
                let holds = plan.needs.placed(before, free);
                self.ours.insert(plan.key.clone(), holds);
                let took = now.saturating_sub(since);
                self.history.loaded(plan.key.clone(), took);
                self.last_used.insert(plan.key.clone(), now);
                self.observed.loaded.retain(|model| model.key != plan.key);
                self.observed.loaded.push(LoadedModel {
                    key: plan.key,
                    takes_whole_profile: plan.takes_whole_profile,
                    holds,
                    leaves: false,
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

    pub(crate) fn refuse_all(
        &mut self,
        refusal: &Refusal,
        which: impl Fn(&Waiting) -> bool,
    ) -> Vec<Decision> {
        self.waiting
            .extract_if(.., |waiting| which(waiting))
            .map(|waiting| Decision::Refuse(waiting.id, refusal.clone()))
            .collect()
    }

    /// What to do now. Nothing is decided twice: what it answers has happened
    /// as far as the scheduler is concerned.
    pub fn decide(&mut self, now: Millis) -> Vec<Decision> {
        let mut decisions = self.refuse_late(now);
        let longest = self.settings.max_wait;
        self.history
            .served
            .forget_before(now.saturating_sub(longest));
        self.admit_loaded(now, &mut decisions);
        self.refuse_uncertain(&mut decisions);
        self.refuse_joined(&mut decisions);
        self.leases.retain(|_, lease| lease.until > now);
        self.in_use_until.retain(|_, until| *until > now);
        self.look_again = None;
        // One at a time, whoever began it: memory is known only while nothing
        // else changes it.
        if self.is_idle() {
            self.make_room_and_load(now, &mut decisions);
        }
        if self.may_unload_idle() {
            decisions.extend(self.unload_idle(now));
        }
        self.free = None;
        decisions
    }

    /// Nothing is being loaded or unloaded.
    fn is_idle(&self) -> bool {
        self.loading.is_none() && self.unloading.is_none() && self.others_are_idle(None)
    }

    /// Nobody else loads or unloads something, except this.
    pub(crate) fn others_are_idle(&self, except: Option<&ServingKey>) -> bool {
        let mut unloading = self.observed.unloading.iter();
        self.starting.is_empty()
            && self.observed.began >= self.start_ended
            && self.observed.loading.is_empty()
            && unloading.all(|key| Some(key) == except)
    }

    fn may_unload_idle(&self) -> bool {
        self.is_idle() && self.waiting.is_empty()
    }

    /// Load the model whose turn it is, or unload another for it. What has to go
    /// is looked at anew first, and who was held back for nothing runs.
    fn make_room_and_load(&mut self, now: Millis, decisions: &mut Vec<Decision>) {
        let next = loop {
            let outlook = match (self.to_load().is_empty(), self.free) {
                (true, _) => Outlook::default(),
                (false, Some(free)) => self.outlook(now, free),
                (false, None) => {
                    decisions.push(Decision::SampleMemory);
                    return;
                }
            };
            let Outlook {
                held_up,
                next,
                never,
                look_again,
            } = outlook;
            if let Some(at) = look_again {
                self.look_again_at(at);
            }
            if let Some(held_up) = held_up {
                self.held_up = held_up;
            }
            for (key, why) in never {
                decisions.extend(self.does_not_fit(&key, why));
            }
            let before = self.waiting.len();
            self.admit_loaded(now, decisions);
            // Whoever runs now changes what has to go.
            if self.waiting.len() == before {
                break next;
            }
        };
        match next {
            Some(Next::Load(plan, free)) => {
                // Before and after its load tells what it holds.
                self.claim(&plan.key);
                self.goes_first(&plan.key);
                self.loading = Some(Loading {
                    plan: plan.clone(),
                    since: now,
                    free,
                });
                decisions.push(Decision::Load(plan));
            }
            Some(Next::Unload(key, reason)) => decisions.push(self.unload(now, key, reason)),
            None => {}
        }
    }

    fn look_again_at(&mut self, at: Millis) {
        self.look_again = Some(self.look_again.map_or(at, |other| other.min(at)));
    }

    /// When to decide again if nothing happens before.
    pub fn wake_at(&self) -> Option<Millis> {
        let deadlines = self.waiting.iter().map(|waiting| waiting.deadline);
        let leases = self.leases.values().map(|lease| lease.until);
        deadlines
            .chain(leases)
            .chain(self.look_again)
            .chain(self.in_use_until.values().copied())
            // Something else is told of when it ends.
            .chain(self.next_idle().filter(|_| self.may_unload_idle()))
            .min()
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

    fn admit_loaded(&mut self, now: Millis, decisions: &mut Vec<Decision>) {
        let mut place = 0;
        while let Some(waiting) = self.waiting.get(place) {
            let Waiting { id, request, .. } = waiting;
            let loaded = || {
                let keys = self.observed.loaded.iter().map(|model| &model.key);
                keys.filter(|key| self.takes_requests(key))
            };
            let serving = loaded()
                .find(|key| **key == request.plan.key)
                .or_else(|| loaded().find(|key| request.is_for(key)));
            let serving = serving.filter(|key| self.waits_for_way(now, key, waiting).is_none());
            let Some(serving) = serving.cloned() else {
                place += 1;
                continue;
            };
            let (id, caller, priority) = (*id, request.caller.clone(), request.priority);
            self.waiting.remove(place);
            self.begins(now, id, &serving, Some(&caller), priority);
            decisions.push(Decision::Admit(id, serving));
        }
    }

    /// The models with a load whose outcome nobody knows.
    pub(crate) fn uncertain(&self) -> impl Iterator<Item = &ServingKey> {
        self.observed.uncertain.iter().chain(&self.unsettled)
    }

    pub(crate) fn still_unknown(key: &ServingKey) -> Refusal {
        let why = Why::StillUnknown { key: key.clone() };
        Refusal::new(RefusalCode::LoadOutcomeUnknown, why)
    }

    fn refuse_uncertain(&mut self, decisions: &mut Vec<Decision>) {
        let uncertain: Vec<_> = self.uncertain().cloned().collect();
        for key in uncertain {
            let refusal = Self::still_unknown(&key);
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
            let failed_since = failed && !request.failed_before;
            let unknown = self.unsettled.contains(key) && !failed_since;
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

    pub(crate) fn does_not_fit(&mut self, key: &ServingKey, why: Why) -> Vec<Decision> {
        self.refuse_load(key, Refusal::new(RefusalCode::ModelDoesNotFit, why))
    }

    /// This load is not to be. Whoever may use the model where it is loaded waits
    /// for that one.
    pub(crate) fn refuse_load(&mut self, key: &ServingKey, refusal: Refusal) -> Vec<Decision> {
        let loaded: Vec<_> = self
            .observed
            .loaded
            .iter()
            .map(|model| model.key.clone())
            .collect();
        self.refuse_all(&refusal, |waiting| {
            let request = &waiting.request;
            request.plan.key == *key && !loaded.iter().any(|key| request.is_for(key))
        })
    }

    /// The models that requests wait for and that still have to be loaded: not
    /// those that somebody loads now, that are being unloaded and may stay, or
    /// whose last load has an unknown outcome.
    ///
    /// Those that are left aside are among them.
    pub fn still_to_load(&self) -> Vec<ServingKey> {
        let loading = self.loading.iter().map(|loading| &loading.plan.key);
        let unloading = self.unloading.iter().map(|unloading| &unloading.key);
        let open: BTreeSet<_> = loading
            .chain(unloading)
            .chain(&self.observed.loading)
            .chain(&self.observed.unloading)
            .chain(self.uncertain())
            .collect();
        let plans = self.wanted().into_iter().map(|(plan, _)| plan.key);
        plans.filter(|key| !open.contains(key)).collect()
    }

    /// Whether these models can be loaded is being asked, so nothing is loaded or
    /// unloaded for them until the answer. The silent ones have given none for so
    /// long that they are left aside, and the others go on without them.
    pub fn set_unanswered(&mut self, asked: BTreeSet<ServingKey>, silent: BTreeSet<ServingKey>) {
        self.asked = asked;
        self.silent = silent;
    }

    /// This model cannot be loaded any more, so nobody waits for it, unless
    /// somebody loads it after all.
    pub fn cannot_load(&mut self, key: &ServingKey, reason: String) -> Vec<Decision> {
        if !self.still_to_load().contains(key) {
            return Vec::new();
        }
        let model = key.model.clone();
        let refusal = Refusal::new(RefusalCode::NotLoadable, Why::NotLoadable { model, reason });
        self.refuse_load(key, refusal)
    }

    /// The requests of this caller go no further ahead than this any more.
    pub fn lower_priority(&mut self, who: &Who, at_most: Priority) {
        let waiting = self.waiting.iter_mut().map(|waiting| &mut waiting.request);
        for request in waiting.filter(|request| request.caller.who == *who) {
            request.priority = request.priority.min(at_most);
        }
        self.cloud.lower_priority(who, at_most);
    }

    /// The requests whose runtime profile is taken by another model.
    pub fn crowded_out(&self) -> Vec<RequestId> {
        let taken = |waiting: &&Waiting| {
            let plan = &waiting.request.plan;
            self.observed
                .loaded
                .iter()
                .any(|model| in_the_way(model, plan))
        };
        let waiting = self.waiting.iter().filter(taken);
        waiting.map(|waiting| waiting.id).collect()
    }

    /// Load the model of a waiting request in another way.
    pub fn plan_again(&mut self, id: RequestId, plan: LoadPlan) {
        if let Some(waiting) = self.waiting.iter_mut().find(|waiting| waiting.id == id) {
            waiting.request.plan = plan;
        }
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
