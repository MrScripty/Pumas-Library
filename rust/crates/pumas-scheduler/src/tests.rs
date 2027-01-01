//! The rules, with simulated time and a simulated computer.

use super::*;
use crate::request::Why;
use crate::scheduler::LOOK_AGAIN;
use crate::unload::SETTLING;
use std::collections::{BTreeMap, BTreeSet};

mod random;

const SECOND: Millis = 1000;
const MINUTE: Millis = 60 * SECOND;
const HOUR: Millis = 60 * MINUTE;
const GIB: u64 = 1 << 30;

pub(crate) fn settings() -> Settings {
    Settings {
        max_wait: 10 * MINUTE,
        places: 6,
        places_of_owner: 4,
        places_per_caller: 3,
        network_places: 2,
        network_places_per_caller: 1,
        keep_free: Memory::default(),
        pinned: BTreeSet::new(),
        unload_all: false,
        unload_idle_after: None,
        may_go_ahead: 8,
        provider_limits: BTreeMap::new(),
        longest_lease: 15 * MINUTE,
    }
}

pub(crate) fn owner() -> Caller {
    Caller {
        who: Who::Owner,
        app: None,
    }
}

pub(crate) fn key(id: &str) -> Caller {
    Caller {
        who: Who::Key(id.into()),
        app: None,
    }
}

/// A model as the simulated computer runs it.
#[derive(Clone)]
struct Model {
    plan: LoadPlan,
    load_time: Millis,
    /// What it takes when it runs, if not what was expected.
    takes: u64,
    outcome: LoadOutcome,
}

fn model(name: &str, gib: u64) -> Model {
    Model {
        plan: LoadPlan {
            key: ServingKey::new(name, format!("profile of {name}")),
            needs: Needs {
                gpu: Some(gib * GIB),
                system: None,
                spills: false,
            },
            takes_whole_profile: false,
            usual_time: None,
        },
        load_time: 20 * SECOND,
        takes: gib * GIB,
        outcome: LoadOutcome::Loaded,
    }
}

impl Model {
    fn on_profile(mut self, profile: &str) -> Self {
        self.plan.key.profile = profile.into();
        self.plan.takes_whole_profile = true;
        self
    }

    fn loads_in(mut self, time: Millis) -> Self {
        self.load_time = time;
        self
    }

    fn ends(mut self, outcome: LoadOutcome) -> Self {
        self.outcome = outcome;
        self
    }
}

/// A computer with a GPU, other programs on it, and the scheduler's driver.
struct Computer {
    now: Millis,
    scheduler: Scheduler,
    gpu: u64,
    others: u64,
    system: Option<u64>,
    models: Vec<Model>,
    /// What runs, and how much it takes.
    loaded: BTreeMap<ServingKey, u64>,
    /// Profiles that do not run.
    stopped: Vec<String>,
    failed: Vec<(ServingKey, String)>,
    ends_at: Option<(Millis, Model)>,
    /// Every load that began, in order.
    loads: Vec<String>,
    /// Every unload that began, in order.
    unloads: Vec<String>,
    unload_ends_at: Option<(Millis, ServingKey, UnloadOutcome)>,
    /// How the next unloads end, if not well.
    unload_outcomes: Vec<UnloadOutcome>,
    /// How long after an unload its memory shows as free.
    frees_after: Millis,
    lingers: Vec<(Millis, u64)>,
    ended: BTreeMap<RequestId, Result<Millis, Refusal>>,
}

impl Computer {
    fn new(gpu: u64, models: &[Model]) -> Self {
        Self::with(settings(), gpu, models)
    }

    fn with(settings: Settings, gpu: u64, models: &[Model]) -> Self {
        Self {
            now: 0,
            scheduler: Scheduler::new(settings),
            gpu: gpu * GIB,
            others: 0,
            system: None,
            models: models.to_vec(),
            loaded: BTreeMap::new(),
            stopped: Vec::new(),
            failed: Vec::new(),
            ends_at: None,
            loads: Vec::new(),
            unloads: Vec::new(),
            unload_ends_at: None,
            unload_outcomes: Vec::new(),
            frees_after: 0,
            lingers: Vec::new(),
            ended: BTreeMap::new(),
        }
    }

    fn model(&self, name: &str) -> &Model {
        let found = self.models.iter().find(|m| m.plan.key.model == name);
        found.unwrap()
    }

    /// Somebody else started the model.
    fn already_runs(&mut self, name: &str) {
        let model = self.model(name).clone();
        self.loaded.insert(model.plan.key, model.takes);
    }

    fn ask(&mut self, caller: Caller, name: &str) -> RequestId {
        self.try_ask(caller, name, None).unwrap()
    }

    fn try_ask(
        &mut self,
        caller: Caller,
        name: &str,
        max_wait: Option<Millis>,
    ) -> Result<RequestId, Refusal> {
        let request = Request {
            caller,
            plan: self.model(name).plan.clone(),
            max_wait,
            arrived: self.now,
            from_network: false,
            joins: false,
            takes_over: false,
            failed_before: false,
            any_profile: true,
            priority: Priority::Normal,
        };
        let id = self.scheduler.arrive(self.now, request)?;
        self.drive();
        Ok(id)
    }

    fn free(&self) -> u64 {
        let lingers = self.lingers.iter().filter(|(until, _)| *until > self.now);
        let taken = self.others
            + self.loaded.values().sum::<u64>()
            + lingers.map(|(_, bytes)| bytes).sum::<u64>();
        self.gpu.saturating_sub(taken)
    }

    fn memory(&self) -> Memory {
        Memory {
            gpu: Some(self.free()),
            system: self.system,
        }
    }

    /// What is asked immediately before an unload begins.
    fn confirm(&mut self) -> bool {
        let (memory, seen) = (self.memory(), self.look());
        self.scheduler.confirm_unload(self.now, memory, seen)
    }

    fn look(&self) -> Observation {
        let loaded = self.loaded.keys().map(|key| LoadedModel {
            leaves: false,
            key: key.clone(),
            takes_whole_profile: self.model(&key.model).plan.takes_whole_profile,
            holds: self.model(&key.model).plan.needs,
        });
        Observation {
            began: self.now,
            loaded: loaded.collect(),
            loading: (self.ends_at.iter())
                .map(|(_, model)| model.plan.key.clone())
                .collect(),
            stopped: self.stopped.clone(),
            failed: self.failed.clone(),
            ..Observation::default()
        }
    }

    fn drive(&mut self) {
        loop {
            self.scheduler.observe(self.now, self.look());
            let mut again = false;
            for decision in self.scheduler.decide(self.now) {
                match decision {
                    Decision::SampleMemory => {
                        self.scheduler.memory_sampled(Memory {
                            gpu: Some(self.free()),
                            system: self.system,
                        });
                        again = true;
                    }
                    Decision::Load(plan) => {
                        assert!(self.ends_at.is_none(), "one load at a time");
                        assert!(!self.loaded.contains_key(&plan.key), "loaded twice");
                        let model = self.model(&plan.key.model).clone();
                        self.loads.push(plan.key.model);
                        self.ends_at = Some((self.now + model.load_time, model));
                    }
                    Decision::Unload(key, _) => {
                        assert!(self.ends_at.is_none() && self.unload_ends_at.is_none());
                        assert!(self.loaded.contains_key(&key), "unloads what runs");
                        self.unloads.push(key.model.clone());
                        let outcome = match self.unload_outcomes.is_empty() {
                            true => UnloadOutcome::Unloaded,
                            false => self.unload_outcomes.remove(0),
                        };
                        use UnloadOutcome::{Failed, Unloaded};
                        if matches!(outcome, Unloaded | Failed(_)) {
                            assert!(self.confirm(), "nothing changed since");
                        }
                        self.unload_ends_at = Some((self.now + SECOND, key, outcome));
                    }
                    other => self.answer(other),
                }
            }
            if !again {
                break;
            }
        }
    }

    fn answer(&mut self, decision: Decision) {
        let (id, end) = match decision {
            Decision::Admit(id, _) => (id, Ok(self.now)),
            Decision::Refuse(id, refusal) => (id, Err(refusal)),
            other => panic!("{other:?}"),
        };
        assert!(
            self.ended.insert(id, end).is_none(),
            "{id:?} answered twice"
        );
    }

    /// Let time pass, stopping at each moment something is due.
    fn pass(&mut self, time: Millis) {
        let until = self.now + time;
        loop {
            let load = self.ends_at.as_ref().map(|(at, _)| *at);
            let unload = self.unload_ends_at.as_ref().map(|(at, ..)| *at);
            let due = [load, unload, self.scheduler.wake_at()]
                .into_iter()
                .flatten()
                .min();
            let Some(due) = due.filter(|due| *due <= until) else {
                break;
            };
            self.now = self.now.max(due);
            if load.is_some_and(|at| at <= self.now) {
                let (_, model) = self.ends_at.take().unwrap();
                if model.outcome == LoadOutcome::Loaded {
                    self.loaded.insert(model.plan.key.clone(), model.takes);
                }
                let free = Memory {
                    gpu: Some(self.free()),
                    system: self.system,
                };
                for decision in self.scheduler.load_ended(self.now, model.outcome, free) {
                    self.answer(decision);
                }
            }
            if unload.is_some_and(|at| at <= self.now) {
                let (_, key, outcome) = self.unload_ends_at.take().unwrap();
                if outcome == UnloadOutcome::Unloaded {
                    let held = self.loaded.remove(&key).unwrap();
                    self.lingers.push((self.now + self.frees_after, held));
                }
                for decision in self.scheduler.unload_ended(self.now, outcome) {
                    self.answer(decision);
                }
            }
            self.drive();
        }
        self.now = until;
    }

    fn refusal(&self, id: RequestId) -> &Refusal {
        self.ended[&id].as_ref().unwrap_err()
    }

    fn reason(&self, id: RequestId) -> String {
        reason(self.refusal(id))
    }

    /// When the request ran.
    fn ran_at(&self, id: RequestId) -> Millis {
        *self.ended[&id].as_ref().unwrap()
    }
}

/// What the owner is told.
pub(crate) fn reason(refusal: &Refusal) -> String {
    refusal.why.text(|_| true, str::to_owned)
}

#[test]
fn requests_for_one_model_share_a_load() {
    let mut pc = Computer::new(24, &[model("a", 10)]);
    let first = pc.ask(owner(), "a");
    pc.pass(5 * SECOND);
    let second = pc.ask(key("k"), "a");
    assert!(pc.ended.is_empty());
    pc.pass(MINUTE);
    assert_eq!(pc.ran_at(first), 20 * SECOND);
    assert_eq!(pc.ran_at(second), 20 * SECOND);
    assert_eq!(pc.loads, ["a"]);
}

#[test]
fn two_models_are_loaded_one_after_the_other_in_the_order_asked() {
    let mut pc = Computer::new(24, &[model("a", 10), model("b", 10)]);
    let b = pc.ask(owner(), "b");
    let a = pc.ask(owner(), "a");
    let status = pc.scheduler.status(SECOND);
    assert_eq!(status.waiting[0].waiting_for, WaitingFor::ItsModel);
    assert_eq!(
        status.waiting[1].waiting_for,
        WaitingFor::AnotherLoad(pc.model("b").plan.key.clone())
    );
    pc.pass(MINUTE);
    assert_eq!((pc.ran_at(b), pc.ran_at(a)), (20 * SECOND, 40 * SECOND));
}

#[test]
fn a_model_that_does_not_fit_is_refused_at_once_with_the_figures() {
    let mut pc = Computer::new(24, &[model("a", 10), model("big", 20)]);
    pc.already_runs("a");
    let big = pc.ask(owner(), "big");
    assert_eq!(pc.refusal(big).code, RefusalCode::ModelDoesNotFit);
    let reason = pc.reason(big);
    assert!(
        reason.contains("needs about 20.0 GiB of GPU memory, and 14.0 GiB are free"),
        "{reason}"
    );
    assert_eq!(pc.loads.len(), 0);
}

#[test]
fn memory_of_other_programs_and_what_is_kept_free_count_as_taken() {
    let mut pc = Computer::new(24, &[model("a", 10)]);
    pc.others = 14 * GIB + 1;
    let refused = pc.ask(owner(), "a");
    assert_eq!(pc.refusal(refused).code, RefusalCode::ModelDoesNotFit);
    // The other program ends: the next request sees it.
    pc.others = 0;
    let fits = pc.ask(owner(), "a");
    pc.pass(MINUTE);
    pc.ran_at(fits);

    let keep = Memory {
        gpu: Some(15 * GIB),
        system: None,
    };
    let settings = Settings {
        keep_free: keep,
        ..settings()
    };
    let mut pc = Computer::with(settings, 24, &[model("a", 10)]);
    let refused = pc.ask(owner(), "a");
    assert!(pc.reason(refused).contains("15.0 GiB are to stay free"));
}

#[test]
fn what_is_not_known_is_tried() {
    let mut unknown = model("a", 10);
    unknown.plan.needs = Needs::default();
    let mut pc = Computer::new(1, &[unknown]);
    let id = pc.ask(owner(), "a");
    pc.pass(MINUTE);
    pc.ran_at(id);
}

#[test]
fn a_model_that_can_spill_counts_both_memories() {
    let mut model = model("a", 30);
    model.plan.needs.spills = true;
    let mut pc = Computer::new(24, &[model]);
    pc.system = Some(4 * GIB);
    let refused = pc.ask(owner(), "a");
    assert!(pc.reason(refused).contains("GPU and system memory"));
    pc.system = Some(8 * GIB);
    pc.ask(owner(), "a");
    assert_eq!(pc.loads, ["a"]);
}

/// The system memory would hold all of them, at a fraction of the speed.
#[test]
fn an_unused_model_leaves_the_gpu_to_one_that_could_spill() {
    let spilling = |name: &str, gib: u64| {
        let mut model = model(name, gib);
        model.plan.needs.spills = true;
        model
    };
    let models = [spilling("a", 16), spilling("b", 16), spilling("huge", 40)];
    let ready = |settings: Settings| {
        let mut pc = Computer::with(settings, 24, &models);
        pc.system = Some(60 * GIB);
        let a = pc.ask(owner(), "a");
        pc.pass(MINUTE);
        pc.ran_at(a);
        (pc, a)
    };
    let (mut pc, a) = ready(settings());
    pc.scheduler.leave(pc.now, a);
    // The driver takes a while to show it as free.
    pc.frees_after = 3 * SECOND;
    let (asked, b) = (pc.now, pc.ask(owner(), "b"));
    pc.pass(3 * SECOND);
    assert_eq!((pc.unloads.len(), pc.loads.len()), (1, 1));
    pc.pass(MINUTE);
    assert!(pc.ran_at(b) >= asked + 4 * SECOND);
    assert_eq!(pc.unloads, ["a"]);
    // It would not fit on the GPU without b either, so b stays.
    pc.scheduler.leave(pc.now, b);
    pc.ask(owner(), "huge");
    assert_eq!((pc.unloads.len(), pc.loads.len()), (1, 3));

    // A model that filled the GPU, whatever was expected of it, gives that back.
    let mut greedy = spilling("a", 10);
    greedy.takes = 23 * GIB;
    let models = [greedy, spilling("b", 16), spilling("huge", 40)];
    let ready = |settings: Settings| {
        let mut pc = Computer::with(settings, 24, &models);
        pc.system = Some(60 * GIB);
        let a = pc.ask(owner(), "a");
        pc.pass(MINUTE);
        pc.ran_at(a);
        (pc, a)
    };
    let (mut pc, a) = ready(settings());
    pc.scheduler.leave(pc.now, a);
    pc.ask(owner(), "b");
    pc.pass(MINUTE);
    assert_eq!((pc.unloads.len(), pc.loads.len()), (1, 2));

    // One that is in use is waited for, and then makes room.
    let (mut pc, a) = ready(settings());
    let b = pc.ask(owner(), "b");
    pc.pass(MINUTE);
    assert_eq!((pc.unloads.len(), pc.loads.len()), (0, 1));
    pc.scheduler.leave(pc.now, a);
    pc.drive();
    pc.pass(MINUTE);
    pc.ran_at(b);
    assert_eq!(pc.unloads, ["a"]);
    // For half the time the request may wait. A lease is not waited for.
    let (mut pc, _) = ready(settings());
    let half = pc.now + settings().max_wait / 2;
    let b = pc.ask(owner(), "b");
    pc.pass(settings().max_wait);
    assert!((half..half + MINUTE).contains(&pc.ran_at(b)));
    assert!(pc.unloads.is_empty());
    let (mut pc, a) = ready(settings());
    let key = pc.model("a").plan.key.clone();
    pc.scheduler
        .lease(pc.now, owner(), key, None, true)
        .unwrap();
    pc.scheduler.leave(pc.now, a);
    pc.ask(owner(), "b");
    assert_eq!((pc.unloads.len(), pc.loads.len()), (0, 2));
    // Nothing is taken from the owner.
    let mut pinned = settings();
    pinned.pinned.insert("a".into());
    let (mut pc, a) = ready(pinned);
    pc.scheduler.leave(pc.now, a);
    pc.ask(owner(), "b");
    assert_eq!((pc.unloads.len(), pc.loads.len()), (0, 2));
}

#[test]
fn a_profile_that_runs_one_model_is_not_taken_from_it() {
    let models = [model("a", 1).on_profile("p"), model("b", 1).on_profile("p")];
    let mut pc = Computer::new(24, &models);
    pc.already_runs("a");
    let b = pc.ask(owner(), "b");
    assert_eq!(pc.refusal(b).code, RefusalCode::ModelDoesNotFit);
    assert!(pc.reason(b).contains("has a loaded"), "{}", pc.reason(b));
    // Who may not see the other model is not told its name.
    let told = pc.refusal(b).why.text(|_| false, str::to_owned);
    assert!(told.contains("has another model loaded"), "{told}");
}

#[test]
fn a_failed_load_is_told_to_everyone_who_waits_and_not_repeated() {
    let failed = LoadOutcome::Failed("out of memory".into());
    let mut pc = Computer::new(24, &[model("a", 10).ends(failed)]);
    let ids = [pc.ask(owner(), "a"), pc.ask(key("k"), "a")];
    pc.pass(10 * MINUTE);
    for id in ids {
        let refusal = pc.refusal(id);
        assert_eq!(refusal.code, RefusalCode::LoadFailed);
        assert!(reason(refusal).contains("out of memory"));
        assert_eq!(refusal.retry_after, None);
    }
    assert_eq!(pc.loads, ["a"]);
    // Only a new request tries again.
    pc.ask(owner(), "a");
    assert_eq!(pc.loads, ["a", "a"]);
}

#[test]
fn memory_taken_by_another_program_during_a_load_fails_it_once() {
    let mut pc = Computer::new(24, &[model("a", 10), model("b", 10)]);
    pc.already_runs("b");
    // It fits when it is asked for, and no longer when it is loaded.
    let failed = LoadOutcome::Failed("the GPU ran out of memory".into());
    pc.models[0].outcome = failed;
    let id = pc.ask(owner(), "a");
    pc.others = 14 * GIB;
    pc.pass(10 * MINUTE);
    assert_eq!(pc.refusal(id).code, RefusalCode::LoadFailed);
    assert_eq!(pc.loads, ["a"]);
    assert_eq!(pc.loaded.len(), 1, "b still runs");
    // The next request sees the memory as it is now.
    let next = pc.ask(owner(), "a");
    assert_eq!(pc.refusal(next).code, RefusalCode::ModelDoesNotFit);
    assert_eq!(pc.loads, ["a"]);
}

#[test]
fn a_load_whose_outcome_is_unknown_is_never_repeated() {
    let unknown = LoadOutcome::Unknown("the runtime stopped answering".into());
    let mut pc = Computer::new(24, &[model("a", 10).ends(unknown)]);
    let first = pc.ask(owner(), "a");
    pc.pass(MINUTE);
    let next = pc.ask(owner(), "a");
    for id in [first, next] {
        assert_eq!(pc.refusal(id).code, RefusalCode::LoadOutcomeUnknown);
    }
    assert_eq!(pc.loads, ["a"]);
    // Its profile was stopped, which settles it.
    let key = pc.model("a").plan.key.clone();
    pc.stopped = vec![key.profile.clone()];
    pc.ask(owner(), "a");
    assert_eq!(pc.loads, ["a", "a"]);
    // It was loaded after all, and unloaded later.
    pc.stopped.clear();
    pc.pass(MINUTE);
    pc.loaded.insert(key, 10 * GIB);
    pc.drive();
    pc.loaded.clear();
    pc.ask(owner(), "a");
    assert_eq!(pc.loads, ["a", "a", "a"]);
}

#[test]
fn a_load_that_takes_longer_than_the_wait_goes_on_and_serves_the_next_request() {
    let slow = model("a", 10).loads_in(25 * MINUTE);
    let mut pc = Computer::new(24, &[slow]);
    let mut waited = 0;
    // A client that asks again as soon as it is refused.
    let last = loop {
        let id = pc.ask(owner(), "a");
        pc.pass(10 * MINUTE);
        match &pc.ended[&id] {
            Ok(_) => break id,
            Err(refusal) => {
                assert_eq!(refusal.code, RefusalCode::WaitExpired);
                assert!(reason(refusal).contains("goes on"), "{}", reason(refusal));
                assert!(refusal.retry_after.is_some());
                waited += 1;
            }
        }
    };
    assert_eq!(waited, 2);
    assert_eq!(pc.ran_at(last), 25 * MINUTE);
    assert_eq!(pc.loads, ["a"], "one load for all of them");
}

#[test]
fn a_refusal_during_a_load_says_when_to_ask_again() {
    let mut slow = model("a", 10).loads_in(5 * MINUTE);
    slow.plan.usual_time = Some(5 * MINUTE);
    let mut pc = Computer::new(24, &[slow]);
    let id = pc.try_ask(owner(), "a", Some(2 * MINUTE)).unwrap();
    let status = pc.scheduler.status(MINUTE);
    let loading = status.loading.unwrap();
    assert_eq!(
        (loading.ran, loading.usual_time),
        (MINUTE, Some(5 * MINUTE))
    );
    pc.pass(2 * MINUTE);
    assert_eq!(pc.refusal(id).retry_after, Some(3 * MINUTE));
}

#[test]
fn a_load_goes_on_when_everyone_who_asked_has_left() {
    let mut pc = Computer::new(24, &[model("a", 10)]);
    let id = pc.ask(owner(), "a");
    pc.scheduler.leave(pc.now, id);
    pc.pass(10 * SECOND);
    let next = pc.ask(owner(), "a");
    pc.pass(MINUTE);
    assert_eq!(pc.ran_at(next), 20 * SECOND);
    assert_eq!(pc.loads, ["a"]);
    assert!(!pc.ended.contains_key(&id));
}

#[test]
fn a_request_that_leaves_before_its_turn_causes_no_load() {
    let mut pc = Computer::new(24, &[model("a", 10), model("b", 10)]);
    pc.ask(owner(), "a");
    let b = pc.ask(owner(), "b");
    pc.scheduler.leave(pc.now, b);
    pc.pass(MINUTE);
    assert_eq!(pc.loads, ["a"]);
}

#[test]
fn places_are_bounded_and_one_key_leaves_some_for_others() {
    let mut pc = Computer::new(24, &[model("a", 10)]);
    for _ in 0..3 {
        pc.ask(key("greedy"), "a");
    }
    let refusal = pc.try_ask(key("greedy"), "a", None).unwrap_err();
    assert_eq!(refusal.code, RefusalCode::QueueFull);
    assert!(reason(&refusal).contains("this caller"));
    assert!(refusal.retry_after.is_some());
    for _ in 0..3 {
        pc.ask(owner(), "a");
    }
    let refusal = pc.try_ask(owner(), "a", None).unwrap_err();
    assert_eq!(refusal.code, RefusalCode::QueueFull);
    pc.pass(MINUTE);
    assert_eq!(pc.ended.len(), 6);
    pc.ask(owner(), "a");
}

#[test]
fn a_request_can_ask_for_a_shorter_wait_but_not_for_a_longer_one() {
    let mut pc = Computer::new(24, &[model("a", 10).loads_in(60 * MINUTE)]);
    let short = pc.try_ask(owner(), "a", Some(SECOND)).unwrap();
    let long = pc.try_ask(owner(), "a", Some(60 * MINUTE)).unwrap();
    pc.pass(SECOND);
    pc.refusal(short);
    assert!(!pc.ended.contains_key(&long));
    pc.pass(10 * MINUTE);
    pc.refusal(long);
    // One that does not want to wait at all causes no load.
    let mut pc = Computer::new(24, &[model("a", 10)]);
    let none = pc.try_ask(owner(), "a", Some(0)).unwrap();
    pc.refusal(none);
    assert_eq!(pc.loads.len(), 0);
}

#[test]
fn a_model_somebody_else_loads_is_waited_for_and_not_loaded_twice() {
    let mut pc = Computer::new(24, &[model("a", 10)]);
    pc.ends_at = Some((30 * SECOND, pc.model("a").clone()));
    let id = pc.ask(owner(), "a");
    assert_eq!(
        pc.scheduler.status(0).waiting[0].waiting_for,
        WaitingFor::ItsModel
    );
    pc.pass(MINUTE);
    assert_eq!(pc.ran_at(id), 30 * SECOND);
    assert_eq!(pc.loads.len(), 0);
}

#[test]
fn running_requests_are_counted_until_they_leave() {
    let mut pc = Computer::new(24, &[model("a", 10)]);
    let waited = pc.ask(owner(), "a");
    pc.pass(MINUTE);
    let key = pc.model("a").plan.key.clone();
    let theirs = Who::Key("laptop".into());
    let direct = pc
        .scheduler
        .run(pc.now, &key, Some(&self::key("laptop")), Priority::Normal);
    let running = |pc: &Computer| -> Vec<_> {
        let loaded = pc.scheduler.status(pc.now).loaded;
        loaded
            .into_iter()
            .map(|model| (model.key, model.requests))
            .collect()
    };
    let owner = Some(Who::Owner);
    let both = vec![owner.clone(), Some(theirs)];
    assert_eq!(running(&pc), [(key.clone(), both)]);
    let mut ids = pc.scheduler.runs_on(&key);
    ids.sort();
    let mut expected = vec![waited, *direct.as_ref().unwrap()];
    expected.sort();
    assert_eq!(ids, expected);
    pc.scheduler.leave(pc.now, direct.unwrap());
    assert_eq!(running(&pc), [(key.clone(), vec![owner])]);
    pc.scheduler.leave(pc.now, waited);
    assert!(pc.scheduler.runs_on(&key).is_empty());
    assert_eq!(running(&pc), [(key, Vec::new())]);
}

#[test]
fn a_load_somebody_else_began_is_waited_for() {
    let key = |name: &str| ServingKey::new(name, "p");
    let mut scheduler = Scheduler::new(settings());
    let ask = |scheduler: &mut Scheduler, name| {
        let request = Request {
            caller: owner(),
            plan: LoadPlan {
                key: key(name),
                needs: Needs::default(),
                takes_whole_profile: false,
                usual_time: None,
            },
            max_wait: None,
            arrived: 0,
            from_network: false,
            joins: false,
            takes_over: false,
            failed_before: false,
            any_profile: true,
            priority: Priority::Normal,
        };
        scheduler.arrive(0, request).unwrap()
    };
    let its = ask(&mut scheduler, "theirs");
    let other = ask(&mut scheduler, "other");
    let theirs_loads = Observation {
        loading: vec![key("theirs")],
        ..Observation::default()
    };
    scheduler.observe(0, theirs_loads);
    // Free memory changes while it loads, so nothing is planned from it.
    assert_eq!(scheduler.decide(0), []);
    let status = scheduler.status(0);
    let reasons: Vec<_> = status.waiting.iter().map(|w| &w.waiting_for).collect();
    let theirs = WaitingFor::AnotherLoad(key("theirs"));
    assert_eq!(reasons, [&WaitingFor::ItsModel, &theirs]);

    let loaded = LoadedModel {
        leaves: false,
        key: key("theirs"),
        takes_whole_profile: false,
        holds: Needs::default(),
    };
    scheduler.observe(
        0,
        Observation {
            loaded: vec![loaded],
            ..Observation::default()
        },
    );
    assert_eq!(
        scheduler.decide(1),
        [Decision::Admit(its, key("theirs")), Decision::SampleMemory]
    );
    scheduler.memory_sampled(Memory::default());
    let [Decision::Load(plan)] = &scheduler.decide(1)[..] else {
        panic!("the other one is loaded next");
    };
    assert_eq!(plan.key, key("other"));
    scheduler.leave(0, other);
}

/// The computer after the scheduler loaded these, one after the other, and
/// their requests ended.
fn after_using(settings: Settings, gpu: u64, models: &[Model], used: &[&str]) -> Computer {
    let mut pc = Computer::with(settings, gpu, models);
    for name in used {
        let id = pc.ask(owner(), name);
        pc.pass(MINUTE);
        pc.ran_at(id);
        pc.scheduler.leave(pc.now, id);
    }
    pc
}

#[test]
fn the_least_recently_used_model_makes_room() {
    let models = [model("a", 10), model("b", 10), model("c", 10)];
    let mut pc = after_using(settings(), 24, &models, &["a", "b"]);
    // Used again, so b is the one that was not used for longest.
    let again = pc
        .scheduler
        .run(
            pc.now,
            &pc.model("a").plan.key.clone(),
            Some(&owner()),
            Priority::Normal,
        )
        .unwrap();
    pc.scheduler.leave(pc.now + 1, again);
    let c = pc.ask(owner(), "c");
    let status = pc.scheduler.status(pc.now);
    let b = pc.model("b").plan.key.clone();
    assert_eq!(status.waiting[0].waiting_for, WaitingFor::Unload(b.clone()));
    let (unloading, reason) = status.unloading.unwrap();
    assert_eq!(unloading.key, b);
    assert_eq!(
        reason,
        UnloadReason::MakesRoomFor(pc.model("c").plan.key.clone())
    );
    pc.pass(MINUTE);
    pc.ran_at(c);
    assert_eq!(pc.unloads, ["b"]);
}

#[test]
fn a_small_model_is_not_unloaded_when_a_later_one_has_to_go_anyway() {
    let models = [model("small", 2), model("large", 18), model("c", 20)];
    let mut pc = after_using(settings(), 24, &models, &["small", "large"]);
    let c = pc.ask(owner(), "c");
    pc.pass(MINUTE);
    pc.ran_at(c);
    assert_eq!(pc.unloads, ["large"]);
}

#[test]
fn nothing_is_unloaded_unless_the_model_fits_then() {
    let models = [model("a", 10), model("big", 20)];
    let mut pc = after_using(settings(), 24, &models, &["a"]);
    // Another program holds what is missing.
    pc.others = 8 * GIB;
    let big = pc.ask(owner(), "big");
    assert_eq!(pc.refusal(big).code, RefusalCode::ModelDoesNotFit);
    assert!(pc.unloads.is_empty());
}

#[test]
fn what_the_owner_started_or_pinned_stays_and_the_reason_says_so() {
    let models = [model("a", 10), model("b", 20)];
    let mut pc = Computer::new(24, &models);
    pc.already_runs("a");
    let b = pc.ask(owner(), "b");
    let reason = pc.reason(b);
    assert!(
        reason.contains("Not unloaded for it: a (the owner of this Pumas started it)"),
        "{reason}"
    );
    // A caller who may not know of it is told of no other model.
    let told = pc.refusal(b).why.text(|model| model == "b", str::to_owned);
    assert!(!told.contains("Not unloaded"), "{told}");

    let mut allowed = settings();
    allowed.unload_all = true;
    let mut pc = Computer::with(allowed.clone(), 24, &models);
    pc.already_runs("a");
    let b = pc.ask(owner(), "b");
    pc.pass(MINUTE);
    pc.ran_at(b);
    assert_eq!(pc.unloads, ["a"]);

    allowed.pinned.insert("a".into());
    let mut pc = after_using(allowed, 24, &models, &["a"]);
    let b = pc.ask(owner(), "b");
    assert!(pc.reason(b).contains("a (it is to stay loaded)"));
    assert!(pc.unloads.is_empty());
}

#[test]
fn a_model_that_somebody_starts_again_is_no_longer_the_schedulers() {
    let models = [model("a", 20), model("b", 20)];
    let mut idle = settings();
    idle.unload_idle_after = Some(5 * MINUTE);
    let mut pc = after_using(idle, 24, &models, &["a"]);
    let a = pc.model("a").plan.key.clone();
    assert!(pc.scheduler.status(pc.now).loaded[0].ours);
    // It was away in between, which nobody looked at.
    pc.scheduler.started_by_owner(a.clone());
    pc.scheduler.owner_start_ended(pc.now, &a);
    pc.pass(10 * MINUTE);
    assert!(!pc.scheduler.status(pc.now).loaded[0].ours);
    let b = pc.ask(owner(), "b");
    assert!(pc
        .reason(b)
        .contains("a (the owner of this Pumas started it)"));
    assert!(pc.unloads.is_empty());

    // Once it is gone and a request has it loaded, it is the scheduler's.
    pc.loaded.clear();
    let again = pc.ask(owner(), "a");
    pc.pass(MINUTE);
    pc.ran_at(again);
    pc.scheduler.leave(pc.now, again);
    let b = pc.ask(owner(), "b");
    pc.pass(MINUTE);
    pc.ran_at(b);
    assert_eq!(pc.unloads, ["a"]);
}

#[test]
fn a_load_of_somebody_else_stays_theirs_when_a_request_goes_on_with_it() {
    let load = |begun_here: bool, asked_meanwhile: bool| {
        let mut scheduler = Scheduler::new(settings());
        let ask = |scheduler: &mut Scheduler, takes_over: bool| {
            let request = Request {
                takes_over,
                ..request_for("a")
            };
            scheduler.arrive(0, request).unwrap();
            scheduler.decide(0);
            scheduler.memory_sampled(Memory::default());
            let decided = scheduler.decide(0);
            assert!(matches!(&decided[..], [Decision::Load(_)]), "{decided:?}");
        };
        let key = request_for("a").plan.key;
        if begun_here {
            ask(&mut scheduler, false);
            let unknown = LoadOutcome::Unknown("silence".into());
            scheduler.load_ended(0, unknown, Memory::default());
        }
        let uncertain = Observation {
            uncertain: vec![key.clone()],
            ..Observation::default()
        };
        scheduler.observe(0, uncertain);
        ask(&mut scheduler, true);
        if asked_meanwhile {
            scheduler.started_by_owner(key);
        }
        scheduler.load_ended(0, LoadOutcome::Loaded, Memory::default());
        scheduler.status(0).loaded[0].ours
    };
    assert!(load(true, false));
    assert!(!load(false, false));
    assert!(!load(true, true));
}

#[test]
fn a_wait_is_told_as_long_as_it_was() {
    let told = |waited, ran| {
        let why = Why::WaitedTooLong {
            model: "a".into(),
            waited,
            loading: Some(("a".into(), ran)),
        };
        why.text(|_| true, str::to_owned)
    };
    let text = told(2_001, 1_002);
    assert!(text.starts_with("waited 2 seconds for a, which"), "{text}");
    assert!(text.contains("loading for 1 second and"), "{text}");
    assert!(told(90_010, 300).starts_with("waited 1 min 30 s for a"));
    assert!(told(90_010, 300).contains("loading for less than a second and"));
}

/// An unload by hand can fail, and nothing may be known of a router for a while.
#[test]
fn a_model_that_is_not_seen_as_loaded_for_a_while_stays_its_own() {
    let key = request_for("a").plan.key;
    let keys = || vec![key.clone()];
    for meanwhile in [
        Observation {
            unloading: keys(),
            ..Observation::default()
        },
        Observation {
            uncertain: keys(),
            ..Observation::default()
        },
    ] {
        let mut scheduler = Scheduler::new(settings());
        scheduler.arrive(0, request_for("a")).unwrap();
        scheduler.decide(0);
        scheduler.memory_sampled(Memory::default());
        let decided = scheduler.decide(0);
        assert!(matches!(&decided[..], [Decision::Load(_)]), "{decided:?}");
        scheduler.load_ended(0, LoadOutcome::Loaded, Memory::default());
        scheduler.observe(0, meanwhile);
        assert!(!scheduler.is_loaded(&key));
        let loaded = LoadedModel {
            leaves: false,
            key: key.clone(),
            takes_whole_profile: false,
            holds: Needs::default(),
        };
        let loaded = Observation {
            loaded: vec![loaded],
            ..Observation::default()
        };
        scheduler.observe(0, loaded);
        assert!(scheduler.status(0).loaded[0].ours);
    }
}

#[test]
fn nothing_is_unloaded_for_a_model_that_cannot_be_loaded_any_more() {
    let models = [model("a", 20), model("b", 20)];
    let mut pc = after_using(settings(), 24, &models, &["a"]);
    pc.unload_outcomes = vec![UnloadOutcome::InVain("its drive is away".into())];
    let b = pc.ask(owner(), "b");
    pc.pass(MINUTE);
    assert_eq!(pc.refusal(b).code, RefusalCode::NotLoadable);
    assert_eq!(pc.reason(b), "b cannot be loaded: its drive is away");
    assert_eq!((pc.loaded.len(), pc.loads.len()), (1, 1));
}

/// Only who still needs the load is told that it cannot be.
#[test]
fn a_model_that_cannot_be_loaded_any_more_keeps_nobody_waiting() {
    let mut pc = Computer::new(24, &[model("a", 20), model("b", 20)]);
    let first = pc.ask(owner(), "a");
    let b = pc.ask(key("one"), "b");
    let of = |pc: &Computer, name: &str| pc.model(name).plan.key.clone();
    let (a_key, b_key) = (of(&pc, "a"), of(&pc, "b"));
    // The load that runs is not given up.
    assert_eq!(pc.scheduler.still_to_load(), std::slice::from_ref(&b_key));
    let gone = || "its drive is away".to_owned();
    assert!(pc.scheduler.cannot_load(&a_key, gone()).is_empty());
    pc.pass(20 * SECOND);
    assert!(pc.ended.contains_key(&first));
    // Nor is a model that is loaded, whatever became of its files.
    assert!(pc.scheduler.cannot_load(&a_key, gone()).is_empty());
    let told = pc.scheduler.cannot_load(&b_key, gone());
    let [Decision::Refuse(id, refusal)] = &told[..] else {
        panic!("{told:?}");
    };
    assert_eq!((*id, refusal.code), (b, RefusalCode::NotLoadable));
    assert!(pc.scheduler.still_to_load().is_empty());
    pc.leave(first);
}

/// What was decided on is asked again before the runtime is told.
#[test]
fn an_unload_is_withdrawn_when_something_speaks_against_it_meanwhile() {
    type Change = fn(&mut Computer, RequestId);
    let nothing: Change = |_, _| ();
    let changes: [(Change, bool); 9] = [
        (nothing, true),
        (
            |pc, _| {
                pc.scheduler
                    .started_by_owner(pc.model("a").plan.key.clone())
            },
            false,
        ),
        (
            |pc, _| {
                let mut settings = settings();
                settings.pinned.insert("a".into());
                pc.scheduler.set_settings(settings);
            },
            false,
        ),
        // Everyone who needed the memory has left.
        (|pc, b| pc.scheduler.leave(pc.now, b), false),
        // It would not fit any more, also without a.
        (|pc, _| pc.others = 3 * GIB, false),
        // It fits beside it now.
        (|pc, _| pc.gpu = 48 * GIB, false),
        // Others may change without a difference.
        (|pc, _| pc.others = GIB, true),
        (
            |pc, _| {
                let a = pc.ask(owner(), "a");
                assert!(pc.ran_at(a) == pc.now, "it is still only a plan");
            },
            false,
        ),
        // Somebody else began a load, or an unload.
        (|pc, _| pc.ends_at = Some((MINUTE, model("c", 1))), false),
    ];
    for (number, (change, goes)) in changes.into_iter().enumerate() {
        let models = [model("a", 20), model("b", 22)];
        let mut pc = after_using(settings(), 24, &models, &["a"]);
        pc.unload_outcomes = vec![UnloadOutcome::Withdrawn];
        let b = pc.ask(owner(), "b");
        assert_eq!(pc.unloads, ["a"]);
        change(&mut pc, b);
        assert_eq!(pc.confirm(), goes, "{number}");
    }

    // One the owner started goes only while the setting says so.
    let models = [model("a", 20), model("b", 20)];
    let all = Settings {
        unload_all: true,
        ..settings()
    };
    let mut pc = Computer::with(all, 24, &models);
    pc.already_runs("a");
    pc.ask(owner(), "b");
    assert_eq!(pc.unloads, ["a"]);
    assert!(pc.confirm());
    pc.scheduler.set_settings(settings());
    assert!(!pc.confirm());
}

/// An unload that was withdrawn is as good as never decided on.
#[test]
fn a_withdrawn_unload_is_decided_anew() {
    let models = [model("a", 20), model("b", 20)];
    let mut pc = after_using(settings(), 24, &models, &["a"]);
    pc.unload_outcomes = vec![UnloadOutcome::Withdrawn];
    let b = pc.ask(owner(), "b");
    pc.pass(MINUTE);
    pc.ran_at(b);
    assert_eq!(pc.unloads, ["a", "a"]);

    let mut pc = after_using(settings(), 24, &models, &["a"]);
    pc.unload_outcomes = vec![UnloadOutcome::Withdrawn];
    let b = pc.ask(owner(), "b");
    let a = pc.model("a").plan.key.clone();
    pc.scheduler.started_by_owner(a.clone());
    pc.scheduler.owner_start_ended(pc.now, &a);
    pc.pass(MINUTE);
    assert_eq!(pc.refusal(b).code, RefusalCode::ModelDoesNotFit);
    assert_eq!(pc.unloads, ["a"], "not asked for again");
    assert!(pc
        .scheduler
        .run(pc.now, &a, Some(&owner()), Priority::Normal)
        .is_some());
}

#[test]
fn a_model_in_use_or_leased_is_waited_for() {
    let models = [model("a", 20), model("b", 20)];
    let mut pc = after_using(settings(), 24, &models, &["a"]);
    let a = pc.model("a").plan.key.clone();
    let running = pc
        .scheduler
        .run(pc.now, &a, Some(&owner()), Priority::Normal)
        .unwrap();
    let b = pc.ask(owner(), "b");
    pc.pass(MINUTE);
    assert_eq!(
        pc.scheduler.status(pc.now).waiting[0].waiting_for,
        WaitingFor::InUse(vec![a.clone()])
    );
    let (_, lease) = pc
        .scheduler
        .lease(pc.now, key("k"), a.clone(), Some(2 * MINUTE), true)
        .unwrap();
    pc.scheduler.leave(pc.now, running);
    pc.drive();
    assert!(pc.unloads.is_empty(), "it is leased");
    pc.pass(3 * MINUTE);
    // One second to unload, twenty to load.
    assert_eq!(pc.ran_at(b), lease.until + 21 * SECOND);
    assert_eq!(pc.unloads, ["a"]);
}

#[test]
fn a_model_that_fits_does_not_wait_behind_one_that_waits() {
    let models = [model("a", 14), model("b", 20), model("small", 5)];
    let mut pc = after_using(settings(), 24, &models, &["a"]);
    let running = pc
        .scheduler
        .run(
            pc.now,
            &pc.model("a").plan.key.clone(),
            Some(&owner()),
            Priority::Normal,
        )
        .unwrap();
    let b = pc.ask(owner(), "b");
    let small = pc.ask(owner(), "small");
    pc.pass(MINUTE);
    pc.ran_at(small);
    assert!(!pc.ended.contains_key(&b));
    pc.scheduler.leave(pc.now, small);
    pc.scheduler.leave(pc.now, running);
    pc.drive();
    pc.pass(MINUTE);
    pc.ran_at(b);
}

#[test]
fn a_request_for_a_model_that_is_being_unloaded_waits() {
    let models = [model("a", 20), model("b", 20)];
    let mut pc = after_using(settings(), 24, &models, &["a"]);
    let b = pc.ask(owner(), "b");
    assert_eq!(pc.unloads, ["a"]);
    let a = pc.model("a").plan.key.clone();
    assert!(pc
        .scheduler
        .run(pc.now, &a, Some(&owner()), Priority::Normal)
        .is_none());
    let preview = (pc.scheduler).preview(pc.now, &pc.model("a").plan, Memory::default());
    assert_eq!(preview, Preview::default(), "it is loaded again");
    assert!(pc.scheduler.lease(pc.now, owner(), a, None, true).is_err());
    let again = pc.ask(owner(), "a");
    pc.pass(MINUTE);
    pc.ran_at(b);
    assert!(!pc.ended.contains_key(&again), "b is in use");
    pc.scheduler.leave(pc.now, b);
    pc.drive();
    pc.pass(MINUTE);
    pc.ran_at(again);
    assert_eq!(pc.loads, ["a", "b", "a"]);
}

#[test]
fn memory_that_shows_late_is_waited_for_and_a_thief_unloads_nothing_more() {
    let models = [model("a", 10), model("b", 10), model("c", 14)];
    let mut pc = after_using(settings(), 24, &models, &["a", "b"]);
    pc.frees_after = 2 * SECOND;
    let c = pc.ask(owner(), "c");
    pc.pass(MINUTE);
    pc.ran_at(c);
    assert_eq!(pc.unloads, ["a"]);

    // Another program takes the memory that a gave back, and more.
    let mut pc = after_using(settings(), 24, &models, &["a", "b"]);
    let c = pc.ask(owner(), "c");
    assert_eq!(pc.unloads, ["a"]);
    pc.others = 12 * GIB;
    pc.pass(MINUTE);
    assert_eq!(pc.refusal(c).code, RefusalCode::ModelDoesNotFit);
    assert_eq!(pc.unloads, ["a"]);
}

#[test]
fn a_load_that_fails_for_memory_unloads_nothing_more() {
    let failed = LoadOutcome::Failed("out of memory".into());
    let models = [model("a", 10), model("b", 10), model("c", 14).ends(failed)];
    let mut pc = after_using(settings(), 24, &models, &["a", "b"]);
    let c = pc.ask(owner(), "c");
    pc.pass(10 * MINUTE);
    assert_eq!(pc.refusal(c).code, RefusalCode::LoadFailed);
    assert_eq!((pc.unloads.len(), pc.loads.len()), (1, 3));
}

#[test]
fn a_runtime_that_works_for_somebody_else_is_left_alone() {
    let models = [model("a", 20), model("b", 20)];
    let mut pc = after_using(settings(), 24, &models, &["a"]);
    pc.unload_outcomes = vec![UnloadOutcome::InUse; 3];
    let b = pc.ask(owner(), "b");
    pc.pass(MINUTE);
    pc.ran_at(b);
    assert_eq!(pc.unloads, ["a"; 4]);
}

#[test]
fn an_unload_that_fails_is_told_and_not_repeated() {
    let models = [model("a", 20), model("b", 20)];
    let mut pc = after_using(settings(), 24, &models, &["a"]);
    pc.unload_outcomes = vec![UnloadOutcome::Failed("it does not stop".into())];
    let b = pc.ask(owner(), "b");
    pc.pass(MINUTE);
    let reason = pc.reason(b);
    assert!(reason.contains("a, which could not be unloaded: it does not stop"));
    assert_eq!(pc.unloads, ["a"]);
}

#[test]
fn a_profile_for_one_model_is_emptied_for_the_next() {
    let models = [
        model("a", 4).on_profile("one"),
        model("b", 4).on_profile("one"),
        model("c", 4),
    ];
    let mut pc = after_using(settings(), 24, &models, &["a", "c"]);
    let b = pc.ask(owner(), "b");
    pc.pass(MINUTE);
    pc.ran_at(b);
    assert_eq!(pc.unloads, ["a"]);
}

#[test]
fn an_idle_model_is_unloaded_after_the_time_the_owner_set() {
    let mut settings = settings();
    settings.unload_idle_after = Some(10 * MINUTE);
    settings.pinned.insert("pinned".into());
    let models = [model("a", 4), model("pinned", 4), model("owners", 4)];
    let mut pc = after_using(settings, 24, &models, &["a", "pinned"]);
    pc.already_runs("owners");
    pc.drive();
    let a = pc.model("a").plan.key.clone();
    let (id, _) = pc.scheduler.lease(pc.now, owner(), a, None, true).unwrap();
    pc.pass(14 * MINUTE);
    assert!(pc.unloads.is_empty(), "it is leased");
    assert!(!pc.scheduler.release(id, |caller| *caller == key("k")));
    assert!(pc.scheduler.release(id, |caller| *caller == owner()));
    pc.drive();
    pc.pass(60 * MINUTE);
    assert_eq!(pc.unloads, ["a"]);
}

#[test]
fn a_lease_lasts_no_longer_than_allowed_and_is_renewed_by_asking_again() {
    let mut pc = after_using(settings(), 24, &[model("a", 4)], &["a"]);
    let a = pc.model("a").plan.key.clone();
    let now = pc.now;
    let rules = &mut pc.scheduler;
    let (id, lease) = rules
        .lease(now, key("k"), a.clone(), Some(60 * MINUTE), true)
        .unwrap();
    assert_eq!(lease.until, now + 15 * MINUTE);
    let (same, renewed) = rules
        .lease(now + MINUTE, key("k"), a.clone(), None, true)
        .unwrap();
    assert_eq!((same, renewed.until), (id, now + 16 * MINUTE));
    // The names an app gives itself get it no more than its share.
    let mut named = |name: String| {
        let mut caller = key("k");
        caller.app = Some(name);
        rules.lease(now, caller, a.clone(), None, true)
    };
    for number in 1..6 {
        named(format!("app {number}")).unwrap();
    }
    assert_eq!(
        named("more".into()).unwrap_err().code,
        RefusalCode::QueueFull
    );
    // One that has ended takes no place, although nothing was decided since.
    let later = now + 15 * MINUTE;
    assert_eq!(rules.status(later).leases.len(), 1, "the renewed one");
    let mut more = key("k");
    more.app = Some("more".into());
    rules.lease(later, more, a.clone(), None, true).unwrap();
    let missing = ServingKey::new("gone", "nowhere");
    let refused = rules.lease(now, owner(), missing, None, false).unwrap_err();
    assert_eq!(refused.code, RefusalCode::NotLoaded);
}

#[test]
fn a_preview_says_what_a_request_would_take_and_changes_nothing() {
    let models = [
        model("a", 14),
        model("b", 20),
        model("c", 5),
        model("d", 30),
    ];
    let mut pc = after_using(settings(), 24, &models, &["a"]);
    let free = Memory {
        gpu: Some(pc.free()),
        system: None,
    };
    let a = pc.model("a").plan.key.clone();
    let preview = |pc: &Computer, name: &str| {
        let plan = pc.model(name).plan.clone();
        pc.scheduler.preview(pc.now, &plan, free)
    };
    assert!(preview(&pc, "a").loaded);
    assert_eq!(preview(&pc, "b").unloads, std::slice::from_ref(&a));
    assert_eq!(preview(&pc, "c"), Preview::default());
    assert!(preview(&pc, "d").refusal.is_some());
    pc.scheduler
        .run(pc.now, &a, Some(&owner()), Priority::Normal)
        .unwrap();
    assert_eq!(preview(&pc, "b").waits_for, [a]);
    pc.drive();
    assert!(pc.unloads.is_empty());
}

#[test]
fn how_a_model_was_split_between_the_memories_is_remembered() {
    let spills = Needs {
        gpu: Some(20 * GIB),
        system: None,
        spills: true,
    };
    let memory = |gpu: u64, system: u64| Memory {
        gpu: Some(gpu * GIB),
        system: Some(system * GIB),
    };
    let placed = spills.placed(memory(12, 60), memory(0, 52));
    assert_eq!(placed.gpu, Some(12 * GIB));
    assert_eq!(placed.system, Some(8 * GIB));
    // It took more than expected, so it gives back more.
    let placed = spills.placed(memory(40, 60), memory(10, 60));
    assert_eq!((placed.gpu, placed.system), (Some(30 * GIB), Some(0)));
    assert_eq!(spills.placed(Memory::default(), memory(1, 1)), spills);
}

#[test]
fn a_load_of_somebody_else_that_fails_is_not_repeated_for_those_who_waited_for_it() {
    let mut pc = Computer::new(24, &[model("a", 10), model("b", 4)]);
    let mut theirs = pc.model("a").clone();
    theirs.outcome = LoadOutcome::Failed("unused".into());
    pc.ends_at = Some((30 * SECOND, theirs));
    let (joined, other) = (pc.ask(owner(), "a"), pc.ask(key("laptop"), "b"));
    let its_key = pc.model("a").plan.key.clone();
    pc.failed = vec![(its_key, "out of memory".into())];
    pc.pass(MINUTE);
    assert_eq!(pc.refusal(joined).code, RefusalCode::LoadFailed);
    assert_eq!(
        pc.reason(joined),
        "the load of a that this request waited for did not succeed: out of memory"
    );
    // The next in line goes on, and a new request tries again.
    assert_eq!(pc.ran_at(other), 50 * SECOND);
    assert_eq!(pc.loads, ["b"]);
    let again = pc.ask(owner(), "a");
    pc.pass(MINUTE);
    pc.ran_at(again);
    assert_eq!(pc.loads, ["b", "a"]);
}

#[test]
fn requests_from_the_network_have_fewer_places() {
    let mut scheduler = Scheduler::new(settings());
    let mut arrive = |caller: Caller, from_network| {
        let request = Request {
            caller,
            plan: model("a", 1).plan,
            max_wait: None,
            arrived: 0,
            from_network,
            joins: false,
            takes_over: false,
            failed_before: false,
            any_profile: true,
            priority: Priority::Normal,
        };
        scheduler.arrive(0, request).map_err(|refusal| refusal.why)
    };
    arrive(key("one"), true).unwrap();
    let full = Why::NoPlaceForCaller { waiting: 1 };
    assert_eq!(arrive(key("one"), true), Err(full));
    arrive(key("two"), true).unwrap();
    let full = Why::NoPlace { waiting: 2 };
    assert_eq!(arrive(key("three"), true), Err(full));
    // From this computer there are places left, also for the same key.
    arrive(key("one"), false).unwrap();
    arrive(owner(), false).unwrap();
}

#[test]
fn a_wait_ends_in_time_also_when_nothing_can_be_observed() {
    let mut pc = Computer::new(24, &[model("a", 10)]);
    pc.ends_at = Some((HOUR, pc.model("a").clone()));
    let id = pc.ask(owner(), "a");
    let at = pc.scheduler.wake_at().unwrap();
    assert_eq!(pc.scheduler.expire(at - 1), []);
    let [Decision::Refuse(refused, _)] = &pc.scheduler.expire(at)[..] else {
        panic!("its time is over");
    };
    assert_eq!(*refused, id);
    assert_eq!(pc.scheduler.wake_at(), None);
}

#[test]
fn nothing_is_loaded_while_a_model_is_on_its_way_out() {
    let mut scheduler = Scheduler::new(settings());
    let request = Request {
        caller: owner(),
        plan: model("a", 1).plan,
        max_wait: None,
        arrived: 0,
        from_network: false,
        joins: false,
        takes_over: false,
        failed_before: false,
        any_profile: true,
        priority: Priority::Normal,
    };
    scheduler.arrive(0, request).unwrap();
    scheduler.observe(
        0,
        Observation {
            unloading: vec![ServingKey::new("a", "profile of a")],
            ..Observation::default()
        },
    );
    assert_eq!(scheduler.decide(0), []);
    // It is not taken for a load that failed.
    scheduler.observe(0, Observation::default());
    assert_eq!(scheduler.decide(0), [Decision::SampleMemory]);
}

#[test]
fn memory_to_keep_free_can_be_any_number() {
    let mut settings = settings();
    let all = Some(u64::MAX);
    settings.keep_free = Memory {
        gpu: all,
        system: all,
    };
    let mut spills = model("a", 10);
    spills.plan.needs.system = all;
    spills.plan.needs.spills = true;
    let mut pc = Computer::with(settings, 24, &[spills]);
    pc.system = Some(GIB);
    let id = pc.ask(owner(), "a");
    assert_eq!(pc.refusal(id).code, RefusalCode::ModelDoesNotFit);
}

#[test]
fn what_stays_free_on_the_gpu_is_not_held_back_in_the_ram() {
    let mut settings = settings();
    settings.keep_free.gpu = Some(8 * GIB);
    let mut spills = model("a", 30);
    spills.plan.needs.spills = true;
    let mut pc = Computer::with(settings.clone(), 2, &[spills.clone()]);
    pc.system = Some(32 * GIB);
    let id = pc.ask(owner(), "a");
    pc.pass(MINUTE);
    pc.ran_at(id);

    settings.keep_free.system = Some(4 * GIB);
    let mut pc = Computer::with(settings, 2, &[spills]);
    pc.system = Some(32 * GIB);
    let id = pc.ask(owner(), "a");
    assert_eq!(pc.refusal(id).code, RefusalCode::ModelDoesNotFit);
    // Only what is there can be kept free.
    let reason = pc.reason(id);
    assert!(
        reason.contains("34.0 GiB are free, of which 6.0 GiB"),
        "{reason}"
    );
}

/// A request for `name`, planned on its own profile.
pub(crate) fn request_for(name: &str) -> Request {
    Request {
        caller: owner(),
        plan: model(name, 1).plan,
        max_wait: None,
        arrived: 0,
        from_network: false,
        joins: false,
        takes_over: false,
        failed_before: false,
        any_profile: true,
        priority: Priority::Normal,
    }
}

/// A model loaded here, and one that is on its way.
fn seen(loaded: &[ServingKey], loading: &[ServingKey]) -> Observation {
    let loaded = loaded.iter().map(|key| LoadedModel {
        leaves: false,
        key: key.clone(),
        takes_whole_profile: true,
        holds: Needs::default(),
    });
    Observation {
        loaded: loaded.collect(),
        loading: loading.to_vec(),
        ..Observation::default()
    }
}

#[test]
fn a_model_that_was_started_elsewhere_meanwhile_is_used_there() {
    let elsewhere = ServingKey::new("a", "another profile");
    let mut scheduler = Scheduler::new(settings());
    let any = scheduler.arrive(0, request_for("a")).unwrap();
    let named = Request {
        any_profile: false,
        ..request_for("a")
    };
    let named = scheduler.arrive(0, named).unwrap();
    // It is waited for there, and not loaded a second time.
    scheduler.observe(0, seen(&[], std::slice::from_ref(&elsewhere)));
    assert_eq!(scheduler.decide(0), []);
    assert_eq!(
        scheduler.status(0).waiting[0].waiting_for,
        WaitingFor::ItsModel
    );
    scheduler.observe(0, seen(std::slice::from_ref(&elsewhere), &[]));
    // One that names a profile gets its model there and nowhere else.
    assert_eq!(
        scheduler.decide(0),
        [
            Decision::Admit(any, elsewhere.clone()),
            Decision::SampleMemory
        ]
    );
    let loaded = scheduler.status(0).loaded.remove(0);
    assert_eq!(
        (loaded.key, loaded.requests),
        (elsewhere, vec![Some(Who::Owner)])
    );
    scheduler.leave(0, named);
}

#[test]
fn a_request_whose_profile_was_taken_can_be_planned_again() {
    let mut scheduler = Scheduler::new(settings());
    let id = scheduler.arrive(0, request_for("a")).unwrap();
    assert_eq!(scheduler.crowded_out(), []);
    let other = ServingKey::new("b", "profile of a");
    scheduler.observe(0, seen(&[other], &[]));
    assert_eq!(scheduler.crowded_out(), [id]);
    let mut plan = model("a", 1).plan;
    plan.key.profile = "a free one".into();
    scheduler.plan_again(id, plan.clone());
    assert_eq!(scheduler.crowded_out(), []);
    scheduler.memory_sampled(Memory::default());
    assert_eq!(scheduler.decide(0), [Decision::Load(plan)]);
}

#[test]
fn a_memory_sample_is_not_kept_while_nothing_can_be_observed() {
    let mut scheduler = Scheduler::new(settings());
    scheduler.arrive(0, request_for("a")).unwrap();
    scheduler.observe(0, Observation::default());
    scheduler.memory_sampled(Memory::default());
    assert_eq!(scheduler.expire(SECOND), []);
    assert_eq!(scheduler.decide(MINUTE), [Decision::SampleMemory]);
}

/// A load with an unknown outcome is gone on with by those who heard from the
/// runtime that the model is there, and by nobody else.
#[test]
fn an_uncertain_load_is_taken_over_only_by_who_asked_the_runtime() {
    let mut scheduler = Scheduler::new(settings());
    let plan = Request {
        plan: LoadPlan {
            needs: Needs::default(),
            ..request_for("a").plan
        },
        takes_over: true,
        ..request_for("a")
    };
    let key = plan.plan.key.clone();
    let unknown = Observation {
        uncertain: vec![key],
        ..Observation::default()
    };
    let blind = scheduler.arrive(0, request_for("a")).unwrap();
    let takes_over = scheduler.arrive(0, plan.clone()).unwrap();
    scheduler.observe(0, unknown);
    let decided = scheduler.decide(0);
    assert!(matches!(&decided[0], Decision::Refuse(id, refusal)
        if *id == blind && refusal.code == RefusalCode::LoadOutcomeUnknown));
    assert_eq!(scheduler.status(0).waiting[0].id, takes_over);
    scheduler.memory_sampled(Memory::default());
    assert_eq!(scheduler.decide(0), [Decision::Load(plan.plan.clone())]);

    // When it is known by then that the load failed, it is not begun again, also
    // if it was one of the scheduler's own.
    scheduler.load_ended(0, LoadOutcome::Unknown("silence".into()), Memory::default());
    assert!(scheduler.is_unsettled(&plan.plan.key));
    let late = scheduler.arrive(0, plan.clone()).unwrap();
    scheduler.observe(
        0,
        Observation {
            failed: vec![(plan.plan.key.clone(), "no memory".into())],
            ..Observation::default()
        },
    );
    let decided = scheduler.decide(0);
    assert!(matches!(&decided[..], [Decision::Refuse(id, refusal)]
        if *id == late && refusal.code == RefusalCode::LoadFailed));

    // Unless that was known already when the runtime told that it has the model.
    let again = Request {
        failed_before: true,
        ..plan.clone()
    };
    scheduler.arrive(0, again).unwrap();
    assert_eq!(scheduler.decide(0), [Decision::SampleMemory]);
    scheduler.memory_sampled(Memory::default());
    assert_eq!(scheduler.decide(0), [Decision::Load(plan.plan)]);
}

/// The runtime of some models starts again by itself after its work. The model is
/// not there meanwhile, and nobody unloaded it.
#[test]
fn a_model_whose_runtime_starts_again_stays_the_schedulers() {
    let models = [model("a", 20), model("b", 20)];
    let mut pc = after_using(settings(), 24, &models, &["a"]);
    let a = pc.model("a").plan.key.clone();
    let rules = &mut pc.scheduler;
    let (lease, _) = rules
        .lease(pc.now, key("k"), a.clone(), None, true)
        .unwrap();
    rules.observe(pc.now + 1, looked(pc.now + 1, &[], &[&a]));
    rules.arrive(pc.now, request_for("b")).unwrap();
    assert_eq!(rules.decide(pc.now + 1), [], "its memory is on the move");
    rules.observe(pc.now + 2, looked(pc.now + 2, &[&a], &[]));
    let row = rules.status(pc.now + 2).loaded.remove(0);
    assert_eq!((row.ours, row.idle), (true, 2));
    assert_eq!(row.protection, Some(Protection::Leased));
    assert!(rules.release(lease, |_| true));
    // One that does not come back is gone.
    rules.observe(pc.now + 3, looked(pc.now + 3, &[], &[&a]));
    rules.observe(pc.now + 4, looked(pc.now + 4, &[], &[]));
    rules.observe(pc.now + 5, looked(pc.now + 5, &[&a], &[]));
    assert!(!rules.status(pc.now + 5).loaded[0].ours);
}

#[test]
fn an_unload_is_withdrawn_when_the_runtime_starts_again_by_itself() {
    for idle in [true, false] {
        let mut settings = settings();
        settings.unload_idle_after = idle.then_some(MINUTE);
        let models = [model("a", 20), model("b", 20)];
        let mut pc = after_using(settings, 24, &models, &["a"]);
        let a = pc.model("a").plan.key.clone();
        let now = pc.now + 2 * MINUTE;
        let rules = &mut pc.scheduler;
        if !idle {
            let request = Request {
                arrived: now,
                ..request_for("b")
            };
            rules.arrive(now, request).unwrap();
        }
        let little = Memory {
            gpu: Some(0),
            system: None,
        };
        rules.memory_sampled(little);
        let decided = rules.decide(now);
        assert!(matches!(&decided[..], [Decision::Unload(key, _)] if *key == a));
        assert!(rules.confirm_unload(now, little, looked(now, &[&a], &[])));
        let restarts = looked(now, &[], &[&a]);
        assert!(!rules.confirm_unload(now, little, restarts), "idle: {idle}");
    }
}

/// The driver looks before it tells that the load ended.
#[test]
fn a_model_that_shows_as_loaded_before_its_load_ended_is_the_schedulers() {
    let mut pc = Computer::new(24, &[model("a", 10)]);
    pc.ask(owner(), "a");
    let a = pc.model("a").plan.key.clone();
    pc.scheduler.observe(SECOND, looked(SECOND, &[&a], &[]));
    assert!(pc.scheduler.status(SECOND).loaded[0].ours);
}

/// An app can take a lease before the scheduler has looked at the model, and
/// while it looks.
#[test]
fn a_lease_outlives_a_look_that_began_before_it() {
    let mut rules = Scheduler::new(settings());
    let a = model("a", 1).plan.key;
    rules.lease(5, key("k"), a.clone(), None, true).unwrap();
    rules.observe(6, looked(4, &[], &[]));
    assert_eq!(rules.status(6).leases.len(), 1);
    rules.observe(7, looked(7, &[], &[]));
    assert_eq!(rules.status(7).leases.len(), 0);
}

fn request_of(model: &Model, arrived: Millis) -> Request {
    Request {
        plan: model.plan.clone(),
        arrived,
        ..request_for("unused")
    }
}

/// What a look that began then shows.
fn looked(began: Millis, loaded: &[&ServingKey], loading: &[&ServingKey]) -> Observation {
    let keys = |keys: &[&ServingKey]| -> Vec<_> { keys.iter().map(|key| (*key).clone()).collect() };
    Observation {
        began,
        ..seen(&keys(loaded), &keys(loading))
    }
}

/// The owner's start waits for its turn, and nothing shows it.
#[test]
fn while_the_owner_starts_a_model_nothing_else_is_loaded_or_unloaded() {
    let mut pc = after_using(settings(), 24, &[model("a", 20), model("b", 20)], &["a"]);
    let b = pc.model("b").plan.key.clone();
    pc.scheduler.started_by_owner(b.clone());
    pc.scheduler.started_by_owner(b.clone());
    let waits = pc.ask(owner(), "b");
    pc.scheduler.owner_start_ended(pc.now, &b);
    pc.pass(MINUTE);
    assert!(pc.unloads.is_empty() && pc.loads == ["a"]);
    // The owner's start made room by itself.
    pc.loaded.clear();
    pc.already_runs("b");
    let earlier = looked(pc.now - 1, &[], &[]);
    pc.scheduler.owner_start_ended(pc.now, &b);
    pc.scheduler.observe(pc.now, earlier);
    pc.scheduler.memory_sampled(pc.memory());
    let decided = pc.scheduler.decide(pc.now);
    assert_eq!(decided, [], "this look is from before the start ended");
    pc.drive();
    assert_eq!(pc.ran_at(waits), pc.now);
    assert!(!pc.scheduler.status(pc.now).loaded[0].ours);
}

/// Either would make enough room, and both work for another program, which their
/// runtimes say at once.
#[test]
fn two_busy_runtimes_are_not_asked_in_turns_without_a_pause() {
    for busy in [UnloadOutcome::InUse, UnloadOutcome::NotThere] {
        let models = [model("a", 10), model("b", 10), model("c", 12)];
        let mut pc = after_using(settings(), 24, &models, &["a", "b"]);
        let (now, memory, seen) = (pc.now, pc.memory(), pc.look());
        let rules = &mut pc.scheduler;
        rules.arrive(now, request_of(&models[2], now)).unwrap();
        let mut asked = Vec::new();
        for _ in 0..4 {
            rules.observe(now, seen.clone());
            rules.memory_sampled(memory);
            for decision in rules.decide(now) {
                let Decision::Unload(key, _) = decision else {
                    panic!("{decision:?}");
                };
                asked.push(key.model);
                rules.unload_ended(now, busy.clone());
            }
        }
        assert_eq!(asked, ["a", "b"]);
        assert!(rules.wake_at().unwrap() <= now + 2 * LOOK_AGAIN);
    }
}

/// A model that cannot be reached now keeps nobody from loading another one that
/// fits, and an idle one is not asked again at once.
#[test]
fn a_model_that_cannot_be_reached_holds_up_nobody_else() {
    let models = [model("a", 20), model("b", 20), model("c", 2)];
    let mut pc = after_using(settings(), 24, &models, &["a"]);
    pc.unload_outcomes = vec![UnloadOutcome::NotThere; 100];
    pc.ask(owner(), "b");
    pc.pass(2 * SECOND);
    let asked = pc.now;
    let c = pc.ask(owner(), "c");
    pc.pass(MINUTE);
    assert!(pc.ran_at(c) <= asked + 23 * SECOND, "{}", pc.ran_at(c));

    let mut idle = settings();
    idle.unload_idle_after = Some(5 * MINUTE);
    let mut pc = after_using(idle, 24, &models, &["a"]);
    pc.unload_outcomes = vec![UnloadOutcome::NotThere; 100];
    pc.pass(12 * MINUTE);
    assert_eq!(pc.unloads, ["a", "a"]);
}

#[test]
fn a_preview_knows_of_the_load_that_a_request_would_join() {
    let mut pc = Computer::new(24, &[model("a", 15), model("b", 20)]);
    pc.ask(owner(), "a");
    // Its own load has taken most of the memory already.
    let little = Memory {
        gpu: Some(GIB),
        system: None,
    };
    let plan = pc.model("a").plan.clone();
    assert_eq!(
        pc.scheduler.preview(pc.now, &plan, little),
        Preview::default()
    );

    let mut rules = Scheduler::new(settings());
    rules.observe(0, looked(0, &[], &[&plan.key]));
    assert_eq!(rules.preview(0, &plan, little), Preview::default());
    rules.observe(
        1,
        Observation {
            uncertain: vec![plan.key.clone()],
            ..Observation::default()
        },
    );
    let refusal = rules.preview(1, &plan, pc.memory()).refusal.unwrap();
    assert_eq!(refusal.code, RefusalCode::LoadOutcomeUnknown);
}

/// Two models of which only one fits, each loaded in 20 seconds.
fn two_that_exclude_each_other() -> Computer {
    Computer::new(24, &[model("a", 20), model("b", 20)])
}

impl Computer {
    /// A request for a loaded model that has room for one more, which then ends.
    fn runs(&mut self, caller: &Caller, name: &str, takes: Millis) -> bool {
        self.runs_as(caller, name, takes, Priority::Normal)
    }

    fn runs_as(&mut self, caller: &Caller, name: &str, takes: Millis, priority: Priority) -> bool {
        let key = self.model(name).plan.key.clone();
        if !self.loaded.contains_key(&key) {
            return false;
        }
        let run = self.scheduler.run(self.now, &key, Some(caller), priority);
        let Some(id) = run else {
            return false;
        };
        self.drive();
        self.pass(takes);
        self.leave(id);
        true
    }

    fn leave(&mut self, id: RequestId) {
        self.scheduler.leave(self.now, id);
        self.drive();
    }

    fn ask_as(&mut self, caller: Caller, name: &str, priority: Priority) -> RequestId {
        let request = Request {
            caller,
            priority,
            ..request_of(self.model(name), self.now)
        };
        let id = self.scheduler.arrive(self.now, request).unwrap();
        self.drive();
        id
    }
}

#[test]
fn an_app_that_keeps_asking_for_the_loaded_model_is_overtaken_in_the_end() {
    let mut pc = two_that_exclude_each_other();
    let (steady, other) = (key("steady"), key("other"));
    let first = pc.ask(steady.clone(), "a");
    pc.pass(20 * SECOND);
    pc.leave(first);
    // They follow each other faster than the model loads.
    assert!(pc.runs(&steady, "a", SECOND));
    pc.pass(SECOND);
    let waits = pc.ask(other, "b");
    let ahead = (0..20)
        .take_while(|_| {
            pc.pass(SECOND);
            pc.runs(&steady, "a", SECOND)
        })
        .count();
    assert_eq!(ahead, 8);
    let again = pc.ask(steady, "a");
    let status = pc.scheduler.status(pc.now).waiting;
    assert_eq!(status[0].id, waits, "the turn is shown first");
    pc.pass(21 * SECOND);
    pc.leave(waits);
    pc.pass(MINUTE);
    // One switch there and one back: nobody starves.
    assert_eq!(pc.loads, ["a", "b", "a"]);
    assert!(pc.ran_at(waits) < pc.ran_at(again));
}

#[test]
fn a_model_whose_requests_come_seldom_is_switched_at_once() {
    let mut pc = two_that_exclude_each_other();
    let first = pc.ask(owner(), "a");
    pc.pass(20 * SECOND);
    pc.leave(first);
    pc.pass(MINUTE);
    assert!(pc.runs(&owner(), "a", SECOND), "after a minute's pause");
    pc.ask(key("other"), "b");
    assert_eq!(pc.unloads, ["a"]);
}

#[test]
fn the_switch_waits_no_longer_for_more_requests_than_a_load_takes() {
    let mut pc = two_that_exclude_each_other();
    let first = pc.ask(owner(), "a");
    pc.pass(20 * SECOND);
    pc.leave(first);
    pc.pass(SECOND);
    assert!(pc.runs(&owner(), "a", SECOND));
    let ended = pc.now;
    let waits = pc.ask(key("other"), "b");
    let reason = &pc.scheduler.status(pc.now).waiting[0].waiting_for;
    assert_eq!(
        reason,
        &WaitingFor::ExpectsMore(vec![pc.model("a").plan.key.clone()])
    );
    pc.pass(MINUTE);
    // 20 s in vain, then the unload and the load.
    assert_eq!(pc.ran_at(waits), ended + 41 * SECOND);
}

#[test]
fn two_apps_that_alternate_cause_few_switches_and_both_get_on() {
    let mut pc = two_that_exclude_each_other();
    let apps = [(key("one"), "a"), (key("two"), "b")];
    let mut waits: [Option<RequestId>; 2] = [None, None];
    let mut runs: [Option<(RequestId, Millis)>; 2] = [None, None];
    let mut done = [0, 0];
    // Each asks again two seconds after its answer, which takes two seconds.
    let mut asks_at = [0, 0];
    while pc.now < 60 * MINUTE {
        for (i, (caller, name)) in apps.iter().enumerate() {
            if let Some((id, ends)) = runs[i].filter(|(_, ends)| *ends <= pc.now) {
                pc.leave(id);
                done[i] += 1;
                asks_at[i] = ends + 2 * SECOND;
                runs[i] = None;
            }
            if let Some(id) = waits[i].filter(|id| pc.ended.contains_key(id)) {
                runs[i] = Some((id, pc.ran_at(id) + 2 * SECOND));
                waits[i] = None;
            }
            if runs[i].is_none() && waits[i].is_none() && asks_at[i] <= pc.now {
                let key = pc.model(name).plan.key.clone();
                let run = match pc.loaded.contains_key(&key) {
                    true => pc
                        .scheduler
                        .run(pc.now, &key, Some(caller), Priority::Normal),
                    false => None,
                };
                match run {
                    Some(id) => runs[i] = Some((id, pc.now + 2 * SECOND)),
                    None => waits[i] = Some(pc.ask(caller.clone(), name)),
                }
            }
        }
        pc.pass(SECOND / 2);
    }
    let [one, two]: [usize; 2] = done;
    assert!(one > 200 && two > 200, "{done:?}");
    assert!(one.abs_diff(two) <= 20, "{done:?}");
    // About nine answers for each load, not one.
    assert!(
        (one + two) / pc.loads.len() >= 8,
        "{done:?} {}",
        pc.loads.len()
    );
}

#[test]
fn the_highest_priority_goes_first_but_not_for_ever() {
    let mut pc = Computer::new(24, &[model("a", 20), model("b", 20), model("c", 20)]);
    let first = pc.ask(owner(), "a");
    pc.pass(20 * SECOND);
    let quiet = pc.ask_as(key("batch"), "b", Priority::Background);
    let chat = pc.ask_as(key("chat"), "c", Priority::Interactive);
    // One that matters less does not go ahead of it on the loaded model.
    assert!(!pc.runs(&key("other"), "a", SECOND));
    let status = pc.scheduler.status(pc.now).waiting;
    assert_eq!([status[0].id, status[1].id], [chat, quiet]);
    pc.leave(first);
    pc.pass(21 * SECOND);
    assert!(pc.ended.contains_key(&chat));
    assert_eq!(pc.loads, ["a", "c"]);
    // Interactive requests go on for ever, and the quiet one still has its turn.
    let mut last = chat;
    for turn in 0..12 {
        let name = ["a", "c"][turn % 2];
        let next = pc.ask_as(key("chat"), name, Priority::Interactive);
        pc.leave(last);
        pc.pass(21 * SECOND);
        if pc.ended.contains_key(&quiet) {
            assert!(turn >= 6, "{turn}");
            return;
        }
        last = next;
    }
    panic!("it starved");
}

/// Small models are in use all the time, by requests that overlap, and a new
/// small one is asked for again and again. A large one needs all their memory.
#[test]
fn a_steady_stream_for_small_models_does_not_starve_a_large_one() {
    let small: Vec<String> = (0..12).map(|number| format!("small {number}")).collect();
    let mut models: Vec<_> = small.iter().map(|name| model(name, 5)).collect();
    models.push(model("large", 22));
    let settings = Settings {
        places: 1000,
        places_per_caller: 1000,
        ..settings()
    };
    let mut pc = Computer::with(settings, 24, &models);
    let (steady, other) = (key("steady"), key("other"));
    let mut waiting: Vec<RequestId> = Vec::new();
    let mut running: Vec<(RequestId, Millis)> = Vec::new();
    let mut large = Vec::new();
    for second in 0..3600 {
        let now = pc.now;
        for (id, _) in running.extract_if(.., |(_, ends)| *ends <= now) {
            pc.leave(id);
        }
        // Three small ones without a pause, and every 20 seconds yet another.
        let name = match second % 20 {
            0 => &small[3 + second / 20 % 9],
            _ => &small[second % 3],
        };
        let its_key = pc.model(name).plan.key.clone();
        let runs = pc.loaded.contains_key(&its_key).then(|| {
            pc.scheduler
                .run(now, &its_key, Some(&steady), Priority::Normal)
        });
        match runs.flatten() {
            Some(id) => running.push((id, now + 8 * SECOND)),
            None => waiting.push(pc.ask(steady.clone(), name)),
        }
        if second % 600 == 60 {
            let id = pc.ask(other.clone(), "large");
            large.push((id, now));
            waiting.push(id);
        }
        pc.pass(SECOND);
        for id in waiting.extract_if(.., |id| pc.ended.contains_key(id)) {
            running.push((id, pc.ran_at(id) + 8 * SECOND));
        }
    }
    assert_eq!(large.len(), 6);
    for (id, asked) in large {
        let waited = pc.ran_at(id) - asked;
        assert!(waited <= 3 * MINUTE, "{waited}");
    }
    // Nor does the large one starve the small ones, not even those that are
    // asked for seldom. `ran_at` would have failed for one that was refused.
    for id in waiting {
        let waits = pc.scheduler.status(pc.now).waiting;
        let waits = waits.iter().find(|waiting| waiting.id == id).unwrap();
        assert!(waits.waited <= 5 * MINUTE, "{}", waits.waited);
    }
}

/// Models of 10, on a GPU with room for two, that were loaded for `users` and
/// are in use by them.
fn in_use(names: &[&str], models: &[Model]) -> (Computer, Vec<RequestId>) {
    let mut pc = Computer::new(24, models);
    let ids = names.iter().map(|name| {
        let id = pc.ask(key(&format!("user of {name}")), name);
        pc.pass(20 * SECOND);
        pc.ran_at(id);
        id
    });
    let ids = ids.collect();
    (pc, ids)
}

#[test]
fn a_model_that_stays_after_all_is_no_longer_held_back() {
    // Either would do. The one that is held back at first is used longer than
    // expected: the other one's request began before.
    let models = ["m", "n", "x"].map(|name| model(name, 10));
    let (mut pc, uses) = in_use(&["m", "n"], &models);
    let urgent = pc.ask_as(owner(), "x", Priority::Interactive);
    assert!(!pc.runs(&key("other"), "n", 0));
    pc.leave(uses[0]);
    assert_eq!(pc.unloads, ["m"]);
    assert!(pc.runs(&key("other"), "n", 0), "during the unload");
    pc.pass(5 * SECOND);
    assert_eq!(pc.loads, ["m", "n", "x"]);
    assert!(pc.runs(&key("other"), "n", 0), "during the load");
    pc.pass(MINUTE);
    pc.ran_at(urgent);

    // It takes RAM too in the end, so nothing has to go for it.
    let mut spills = model("x", 20);
    spills.plan.needs.spills = true;
    let (mut pc, _) = in_use(&["m"], &[model("m", 20), spills]);
    pc.system = Some(64 * GIB);
    pc.ask_as(owner(), "x", Priority::Interactive);
    assert!(!pc.runs(&key("other"), "m", 0));
    pc.pass(5 * MINUTE + SECOND);
    assert_eq!(pc.loads, ["m", "x"]);
    assert!(pc.runs(&key("other"), "m", 0));
}

/// Whoever was held back runs in the moment that another model turns out to go.
#[test]
fn nobody_sleeps_while_the_model_can_be_used() {
    let models = ["m", "n", "x"].map(|name| model(name, 10));
    let (mut pc, uses) = in_use(&["m", "n"], &models);
    pc.ask_as(owner(), "x", Priority::Interactive);
    let held = pc.ask(key("two"), "n");
    assert!(!pc.ended.contains_key(&held));
    pc.leave(uses[0]);
    assert_eq!(pc.unloads, ["m"]);
    assert_eq!(pc.ran_at(held), pc.now);
}

/// Nobody could go on but on the idle model.
#[test]
fn a_model_is_used_while_another_one_loads() {
    let models = [
        model("m", 14),
        model("x", 14),
        model("y", 4).loads_in(5 * MINUTE),
    ];
    let (mut pc, uses) = in_use(&["m"], &models);
    let urgent = pc.ask_as(owner(), "x", Priority::Interactive);
    assert!(!pc.runs(&key("other"), "m", 0));
    pc.ask(key("one"), "y");
    assert_eq!(pc.loads, ["m", "y"]);
    pc.leave(uses[0]);
    let ahead = (0..20).take_while(|_| pc.runs(&key("other"), "m", SECOND));
    // But not for ever: with the model that loads, eight went ahead.
    assert_eq!(ahead.count(), 7);
    pc.pass(6 * MINUTE);
    pc.ran_at(urgent);
}

/// More requests are expected, but they are not let in.
#[test]
fn a_switch_does_not_wait_for_requests_that_matter_less() {
    for (priority, waits) in [(Priority::Interactive, false), (Priority::Normal, true)] {
        let mut pc = two_that_exclude_each_other();
        let first = pc.ask(owner(), "a");
        pc.pass(20 * SECOND);
        pc.leave(first);
        pc.pass(SECOND);
        assert!(pc.runs(&owner(), "a", SECOND));
        pc.ask_as(key("other"), "b", priority);
        assert_eq!(pc.unloads.is_empty(), waits, "{priority:?}");
    }
}

#[test]
fn who_ran_long_ago_is_forgotten_although_nobody_waits() {
    let mut pc = Computer::new(24, &[model("a", 10)]);
    let first = pc.ask(owner(), "a");
    pc.pass(20 * SECOND);
    pc.leave(first);
    let a = pc.model("a").plan.key.clone();
    for session in 0..1000 {
        let caller = Caller {
            app: Some(session.to_string()),
            ..key("k")
        };
        let now = pc.now + session * MINUTE;
        let id = pc.scheduler.run(now, &a, Some(&caller), Priority::Normal);
        pc.scheduler.leave(now, id.unwrap());
    }
    assert!(pc.scheduler.history.served.callers() <= 12);
}

#[test]
fn a_leased_model_is_the_last_choice() {
    // Either would do, and the leased one was not used for longer.
    let models = ["m", "n", "x"].map(|name| model(name, 10));
    let (mut pc, uses) = in_use(&["m", "n"], &models);
    let m = pc.model("m").plan.key.clone();
    let lease = pc.scheduler.lease(pc.now, key("app"), m, None, true);
    lease.unwrap();
    pc.leave(uses[0]);
    pc.ask(owner(), "x");
    let mut ahead = 0;
    while pc.runs(&key("steady"), "n", 0) {
        ahead += 1;
        assert!(ahead <= 8, "it takes its turns");
    }
    pc.leave(uses[1]);
    pc.pass(MINUTE);
    assert_eq!(
        (&pc.unloads[..], &pc.loads[2..]),
        (&["n".into()][..], &["x".into()][..])
    );
}

/// The first one waits for a lease, and the second needs another model to go.
#[test]
fn who_cannot_go_on_keeps_nobody_from_what_he_does_not_need() {
    let models = [model("m", 14), model("n", 4), model("x", 14), model("y", 4)];
    let (mut pc, uses) = in_use(&["m", "n"], &models);
    pc.others = 4 * GIB;
    let m = pc.model("m").plan.key.clone();
    let lease = pc.scheduler.lease(pc.now, key("app"), m, None, true);
    lease.unwrap();
    uses.iter().for_each(|id| pc.leave(*id));
    let x = pc.ask_as(owner(), "x", Priority::Interactive);
    let y = pc.ask(key("one"), "y");
    pc.pass(MINUTE);
    assert_eq!(
        (&pc.unloads[..], pc.loads.last()),
        (&["n".into()][..], Some(&"y".into()))
    );
    pc.ran_at(y);
    assert!(!pc.ended.contains_key(&x));
}

/// Loading what fits would take the memory that comes free for the other one.
#[test]
fn what_comes_free_is_for_the_one_whose_turn_it_is() {
    let mut settings = settings();
    settings.may_go_ahead = 0;
    let models = [model("m", 14), model("x", 20), model("s", 5)];
    let mut pc = Computer::with(settings, 24, &models);
    let uses = pc.ask(owner(), "m");
    pc.pass(20 * SECOND);
    let x = pc.ask(key("one"), "x");
    let small = pc.ask(key("two"), "s");
    pc.pass(MINUTE);
    assert_eq!(pc.loads, ["m"]);
    pc.leave(uses);
    pc.pass(MINUTE);
    pc.ran_at(x);
    assert_eq!(pc.loads, ["m", "x"]);
    pc.leave(x);
    pc.pass(MINUTE);
    pc.ran_at(small);
}

#[test]
fn a_caller_whose_leave_is_taken_away_goes_first_no_more() {
    let models = ["m", "x", "y"].map(|name| model(name, 20));
    let (mut pc, _) = in_use(&["m"], &models);
    let first = pc.ask(owner(), "x");
    let urgent = pc.ask_as(key("chat"), "y", Priority::Interactive);
    let turns = |pc: &Computer| pc.scheduler.status(pc.now).waiting[0].id;
    assert_eq!(turns(&pc), urgent);
    let who = Who::Key("chat".into());
    pc.scheduler.lower_priority(&who, Priority::Normal);
    assert_eq!(turns(&pc), first);
}

#[test]
fn callers_take_turns_and_a_label_gives_no_more() {
    let names = ["a", "b", "c", "d", "e"];
    let models = names.map(|name| model(name, 20));
    let mut pc = Computer::new(24, &models);
    let app = |who: &str, app: &str| Caller {
        app: Some(app.into()),
        ..key(who)
    };
    let first = pc.ask(app("greedy", "1"), "a");
    pc.pass(20 * SECOND);
    let second = pc.ask(app("greedy", "2"), "b");
    let third = pc.ask(app("greedy", "1"), "c");
    let fourth = pc.ask(app("greedy", "3"), "d");
    let modest = pc.ask(key("modest"), "e");
    let turns = pc.scheduler.status(pc.now).waiting;
    let turns: Vec<_> = turns.iter().map(|waiting| waiting.id).collect();
    // The caller that had nothing yet; then the apps that had nothing yet.
    assert_eq!(turns, [modest, second, fourth, third]);
    pc.leave(first);
}

#[test]
fn a_lease_in_the_way_keeps_nobody_out() {
    let mut settings = settings();
    settings.may_go_ahead = 1;
    let mut pc = Computer::with(settings, 24, &[model("a", 20), model("b", 20)]);
    let first = pc.ask(owner(), "a");
    pc.pass(20 * SECOND);
    let its_key = pc.model("a").plan.key.clone();
    let lease = pc
        .scheduler
        .lease(pc.now, owner(), its_key, None, true)
        .unwrap();
    pc.ask(key("other"), "b");
    for _ in 0..4 {
        assert!(pc.runs(&owner(), "a", SECOND));
    }
    pc.scheduler.release(lease.0, |_| true);
    pc.drive();
    assert!(!pc.runs(&owner(), "a", SECOND));
    pc.leave(first);
    pc.pass(MINUTE);
    assert_eq!(pc.loads, ["a", "b"]);
}

#[test]
fn whoever_was_held_back_goes_on_when_the_other_gives_up() {
    let mut settings = settings();
    settings.may_go_ahead = 0;
    let mut pc = Computer::with(settings, 24, &[model("a", 20), model("b", 20)]);
    let first = pc.ask(owner(), "a");
    pc.pass(20 * SECOND);
    let waits = pc.ask(key("other"), "b");
    let held_back = pc.ask(owner(), "a");
    let turns = pc.scheduler.status(pc.now).waiting;
    let its = turns
        .iter()
        .find(|waiting| waiting.id == held_back)
        .unwrap();
    let other = pc.model("b").plan.key.clone();
    assert_eq!(its.waiting_for, WaitingFor::MakesWay(other));
    assert!(!pc.ended.contains_key(&held_back));
    pc.leave(waits);
    assert!(pc.ended.contains_key(&held_back));
    assert_eq!(pc.loads, ["a"]);
    pc.leave(first);
}

/// Runs in RAM only.
fn in_ram(name: &str, gib: u64) -> Model {
    let mut model = model(name, 0);
    model.plan.needs = Needs {
        gpu: None,
        system: Some(gib * GIB),
        spills: false,
    };
    model
}

/// Models that were used and are idle, on a GPU of 24.
fn idle(names: &[&str], models: &[Model]) -> Computer {
    let (mut pc, uses) = in_use(names, models);
    uses.into_iter().for_each(|id| pc.leave(id));
    pc.pass(MINUTE);
    pc
}

impl Computer {
    fn leases(&mut self, name: &str) {
        let key = self.model(name).plan.key.clone();
        let lease = self.scheduler.lease(self.now, owner(), key, None, true);
        lease.unwrap();
        self.drive();
    }

    /// So often that it is the turn of whoever waits for its memory.
    fn runs_eight_times(&mut self, name: &str) {
        for _ in 0..8 {
            assert!(self.runs(&owner(), name, 0));
        }
    }
}

#[test]
fn who_waits_for_a_lease_keeps_nobody_waiting() {
    // It needs both, and the other one only the idle one.
    let models = [
        model("m", 10),
        model("n", 10),
        model("x", 22),
        model("w", 10),
    ];
    let mut pc = idle(&["m", "n"], &models);
    pc.leases("m");
    let x = pc.ask(key("one"), "x");
    let asked = pc.now;
    let w = pc.ask(key("two"), "w");
    pc.pass(MINUTE);
    // The other one's memory could have shown late.
    assert_eq!(pc.ran_at(w), asked + 21 * SECOND + SETTLING);
    assert!(!pc.ended.contains_key(&x));

    // Its turn has come, and the other one fits as it is.
    let models = [model("m", 14), model("x", 20), model("s", 5)];
    let mut pc = idle(&["m"], &models);
    pc.leases("m");
    pc.ask(key("one"), "x");
    pc.runs_eight_times("m");
    let asked = pc.now;
    let s = pc.ask(key("two"), "s");
    pc.pass(MINUTE);
    assert_eq!(pc.ran_at(s), asked + 20 * SECOND);
}

#[test]
fn a_model_in_ram_does_not_wait_for_one_on_the_gpu() {
    let models = [model("m", 20), model("x", 20), in_ram("c", 1)];
    let (mut pc, _) = in_use(&["m"], &models);
    pc.system = Some(64 * GIB);
    pc.ask(key("one"), "x");
    pc.runs_eight_times("m");
    let asked = pc.now;
    let c = pc.ask(key("two"), "c");
    pc.pass(MINUTE);
    assert_eq!(pc.ran_at(c), asked + 20 * SECOND);
}

/// Either would do. The requests on one follow each other without a pause, and
/// the other one works at one for long.
#[test]
fn a_long_answer_and_a_steady_stream_do_not_keep_a_model_out_together() {
    for (stream, long, leased) in [("m", "n", ""), ("n", "m", ""), ("n", "m", "m")] {
        let models = ["m", "n", "x"].map(|name| model(name, 10));
        let (mut pc, uses) = in_use(&["m", "n"], &models);
        if !leased.is_empty() {
            pc.leases(leased);
        }
        let mut last = uses[usize::from(stream == "n")];
        let urgent = pc.ask_as(key("one"), "x", Priority::Interactive);
        let stream = pc.model(stream).plan.key.clone();
        let asked = pc.now;
        while !pc.ended.contains_key(&urgent) {
            assert!(pc.now < asked + MINUTE, "{long} answers, {leased} leased");
            // The next one begins before the last one ends.
            pc.pass(SECOND);
            let caller = key("steady");
            let next = (pc.loaded.contains_key(&stream)).then(|| {
                pc.scheduler
                    .run(pc.now, &stream, Some(&caller), Priority::Normal)
            });
            pc.pass(SECOND);
            pc.leave(last);
            last = next.flatten().unwrap_or(last);
        }
        pc.ran_at(urgent);
    }
}

#[test]
fn the_name_of_an_app_puts_nobody_ahead_of_another_caller() {
    for app in [None, Some("new".to_owned())] {
        let models = ["a", "b", "c"].map(|name| model(name, 20));
        let mut pc = Computer::new(24, &models);
        // Served at the same time.
        pc.ask(owner(), "a");
        pc.ask(key("k"), "a");
        pc.pass(20 * SECOND);
        let first = pc.ask(owner(), "b");
        pc.ask(Caller { app, ..key("k") }, "c");
        assert_eq!(pc.scheduler.status(pc.now).waiting[0].id, first);
    }
}

/// Its runtime works for somebody whom Pumas does not know, and says so.
#[test]
fn nobody_waits_for_a_model_that_others_use_without_pumas() {
    let mut pc = idle(&["m"], &[model("m", 20), model("x", 20)]);
    pc.unload_outcomes = vec![UnloadOutcome::InUse; 100];
    pc.ask_as(key("one"), "x", Priority::Interactive);
    pc.pass(SECOND / 2);
    let asked = pc.now;
    let own = pc.ask(owner(), "m");
    pc.pass(MINUTE);
    assert!(pc.ran_at(own) <= asked + 2 * SECOND);
}

#[test]
fn a_pinned_model_makes_way_for_nobody() {
    let models = [model("m", 14), model("x", 14), model("y", 4).loads_in(HOUR)];
    let (mut pc, uses) = in_use(&["m"], &models);
    pc.ask(key("one"), "x");
    pc.ask(key("one"), "y");
    assert_eq!((0..20).take_while(|_| pc.runs(&owner(), "m", 0)).count(), 7);
    pc.leave(uses[0]);
    assert!(!pc.runs(&owner(), "m", 0));
    let mut pinned = settings();
    pinned.pinned.insert("m".into());
    pc.scheduler.set_settings(pinned);
    assert!(pc.runs(&owner(), "m", 0));
}

#[test]
fn whose_turn_it_is_makes_way_for_nobody_who_came_later() {
    let small = |i| model(&format!("small {i}"), 1).loads_in(SECOND);
    let mut models = vec![model("a", 8), model("b", 8), model("x", 20)];
    models.extend((0..8).map(small));
    let (mut pc, uses) = in_use(&["a", "b"], &models);
    pc.leave(uses[0]);
    let first = pc.ask_as(key("one"), "x", Priority::Interactive);
    let waits = pc.ask(owner(), "a");
    for i in 0..8 {
        let id = pc.ask_as(key("two"), &format!("small {i}"), Priority::Interactive);
        pc.pass(SECOND);
        pc.leave(id);
    }
    assert!(!pc.ended.contains_key(&waits), "it came later than x");
    pc.ask_as(key("three"), "x", Priority::Interactive);
    pc.leave(first);
    assert_eq!(pc.ran_at(waits), pc.now);
}

#[test]
fn who_can_use_the_model_elsewhere_is_not_refused_with_its_load() {
    let mut models = vec![model("a", 10), model("b", 20)];
    let mut elsewhere = model("a", 10);
    elsewhere.plan.key.profile = "another".into();
    let (mut pc, _) = in_use(&["a"], &models);
    pc.ask_as(owner(), "b", Priority::Interactive);
    models.push(elsewhere.clone());
    let ids = [true, false].map(|any_profile| {
        let request = Request {
            any_profile,
            ..request_of(&elsewhere, pc.now)
        };
        pc.scheduler.arrive(pc.now, request).unwrap()
    });
    let refused = pc
        .scheduler
        .cannot_load(&elsewhere.plan.key, "its drive is away".into());
    let [Decision::Refuse(id, _)] = &refused[..] else {
        panic!("{refused:?}");
    };
    assert_eq!(*id, ids[1]);
}

/// Whether loading this now takes what the one before it waits for.
#[test]
fn what_a_load_takes_from_the_one_before_it() {
    let needs = |gpu: Option<u64>, system: Option<u64>, spills| Needs {
        gpu: gpu.map(|gib| gib * GIB),
        system: system.map(|gib| gib * GIB),
        spills,
    };
    let plan = |name: &str, needs| {
        let mut plan = model(name, 0).plan;
        plan.needs = needs;
        plan
    };
    let free = |gpu: Option<u64>, system: Option<u64>| Memory {
        gpu: gpu.map(|gib| gib * GIB),
        system: system.map(|gib| gib * GIB),
    };
    // Two that are loaded, with 10 each.
    let pc = idle(&["m", "n"], &[model("m", 10), model("n", 10)]);
    let [m, n] = ["m", "n"].map(|name| pc.model(name).plan.key.clone());
    let there = free(Some(4), Some(16));
    let on_gpu = |gib| needs(Some(gib), None, false);
    let check =
        |first: LoadPlan, others: &[ServingKey], load: LoadPlan, unload: &[ServingKey], free| {
            let ahead = crate::outlook::Ahead {
                plan: first,
                is_due: true,
                others: others.to_vec(),
            };
            pc.scheduler.delays(&ahead, &load, unload, free)
        };
    let (ms, ns, none) = ([m], [n], []);
    let first = || plan("x", on_gpu(12));
    let load = |needs| plan("w", needs);
    assert!(
        check(first(), &ms, load(on_gpu(3)), &none, there),
        "14 are to come, 11 are left"
    );
    assert!(
        !check(first(), &ms, load(on_gpu(2)), &none, there),
        "12 are left"
    );
    assert!(
        !check(first(), &ms, load(on_gpu(12)), &ns, there),
        "in place of the other one"
    );
    assert!(
        check(first(), &ms, load(on_gpu(13)), &ns, there),
        "and of some that is free"
    );
    assert!(
        check(first(), &ms, load(on_gpu(1)), &ms, there),
        "it was to have that memory"
    );
    assert!(
        check(first(), &ms, load(needs(None, None, false)), &none, there),
        "not known"
    );
    assert!(!check(
        first(),
        &ms,
        load(needs(None, None, false)),
        &none,
        free(None, None)
    ));
    let for_a_profile = plan("x", needs(None, None, false));
    assert!(!check(
        for_a_profile,
        &ms,
        load(needs(None, None, false)),
        &none,
        there
    ));
    assert!(
        !check(
            first(),
            &ms,
            load(needs(None, Some(9), false)),
            &none,
            there
        ),
        "RAM only"
    );
    let in_ram = || plan("x", needs(None, Some(12), false));
    assert!(check(
        in_ram(),
        &ms,
        load(needs(None, Some(5), false)),
        &none,
        there
    ));
    assert!(!check(
        in_ram(),
        &ms,
        load(needs(None, Some(4), false)),
        &none,
        there
    ));
    // Of 9, 4 go to the GPU and 5 into RAM.
    assert!(check(
        in_ram(),
        &ms,
        load(needs(Some(9), None, true)),
        &none,
        there
    ));
    assert!(!check(
        in_ram(),
        &ms,
        load(needs(Some(8), None, true)),
        &none,
        there
    ));
    let in_both = |gib| plan("x", needs(Some(gib), None, true));
    assert!(
        check(in_both(12), &ms, load(on_gpu(3)), &none, there),
        "it would not fit on the GPU"
    );
    assert!(
        !check(in_both(20), &ms, load(on_gpu(3)), &none, there),
        "it did not before"
    );
    assert!(
        check(in_both(30), &ms, load(on_gpu(1)), &none, there),
        "nor in both"
    );
    let mut whole = load(on_gpu(1));
    whole.key.profile = first().key.profile;
    assert!(!check(first(), &ms, whole.clone(), &none, there));
    whole.takes_whole_profile = true;
    assert!(
        check(first(), &ms, whole, &none, there),
        "it would fill the profile"
    );
}

/// Either would do, and both are in use without a pause.
#[test]
fn two_steady_streams_do_not_keep_a_model_out_together() {
    let models = ["m", "n", "x"].map(|name| model(name, 10));
    let (mut pc, uses) = in_use(&["m", "n"], &models);
    uses.into_iter().for_each(|id| pc.leave(id));
    let streams = ["m", "n"].map(|name| pc.model(name).plan.key.clone());
    let mut running: Vec<(RequestId, Millis)> = Vec::new();
    let mut urgent = None;
    for tick in 0..100 {
        // Each takes a request every two seconds and works at it for three.
        let stream = &streams[tick % 2];
        if pc.loaded.contains_key(stream) {
            let caller = key("steady");
            let run = pc
                .scheduler
                .run(pc.now, stream, Some(&caller), Priority::Normal);
            running.extend(run.map(|id| (id, pc.now + 3 * SECOND)));
            pc.drive();
        }
        if tick == 10 {
            urgent = Some(pc.ask_as(owner(), "x", Priority::Interactive));
        }
        pc.pass(SECOND);
        let now = pc.now;
        for (id, _) in running.extract_if(.., |(_, until)| *until <= now) {
            pc.leave(id);
        }
    }
    // The first of them to end its work goes: 3 s, the unload and the load.
    assert!(pc.ran_at(urgent.unwrap()) <= pc.now - 90 * SECOND + 25 * SECOND);
}

/// It waits for one that works, and with that needs one that is idle.
#[test]
fn nobody_takes_what_the_one_before_him_waits_for() {
    let models = [
        model("m", 10),
        model("n", 10),
        model("x", 20),
        model("w", 10),
    ];
    let (mut pc, uses) = in_use(&["m", "n"], &models);
    pc.leave(uses[1]);
    pc.pass(MINUTE);
    let first = pc.ask(key("one"), "x");
    let second = pc.ask(key("two"), "w");
    pc.pass(MINUTE);
    assert_eq!(pc.loads, ["m", "n"]);
    pc.leave(uses[0]);
    pc.pass(MINUTE);
    pc.ran_at(first);
    pc.leave(first);
    pc.pass(MINUTE);
    pc.ran_at(second);
}

/// It waits a moment, because more requests are expected on the model that has to
/// go. With the memory that is free as well it has room then.
#[test]
fn nobody_takes_it_while_more_requests_are_expected() {
    let models = [
        model("n", 12),
        model("m", 8),
        model("x", 12),
        model("w", 16),
    ];
    let mut pc = Computer::new(24, &models);
    for name in ["n", "m"] {
        let id = pc.ask(owner(), name);
        pc.pass(20 * SECOND);
        pc.leave(id);
    }
    pc.pass(SECOND);
    assert!(pc.runs(&owner(), "m", SECOND));
    assert!(pc.runs(&owner(), "n", SECOND));
    let first = pc.ask(key("one"), "x");
    let second = pc.ask(key("two"), "w");
    assert!(pc.unloads.is_empty(), "{:?}", pc.unloads);
    pc.pass(MINUTE);
    pc.ran_at(first);
    pc.leave(first);
    pc.pass(MINUTE);
    assert!(pc.ran_at(first) < pc.ran_at(second));
}

/// In the same moment one model is no longer needed by the first, begins to
/// work again for the second, and would have to go for the third.
#[test]
fn a_model_does_not_go_for_one_when_it_has_just_begun_to_work_for_another() {
    let models = [
        model("n", 4),
        model("k", 12),
        model("m", 8),
        model("x", 12),
        model("y", 4),
    ];
    let mut pc = Computer::new(24, &models);
    let ids = ["n", "k"].map(|name| {
        let id = pc.ask(owner(), name);
        pc.pass(20 * SECOND);
        id
    });
    ids.into_iter().for_each(|id| pc.leave(id));
    let long = pc.ask(owner(), "m");
    pc.pass(20 * SECOND);
    let k = pc.model("k").plan.key.clone();
    // Its requests follow each other fast.
    for _ in 0..4 {
        assert!(pc.runs(&owner(), "k", 0));
        pc.pass(SECOND);
    }
    let last = pc
        .scheduler
        .run(pc.now, &k, Some(&owner()), Priority::Normal);
    pc.pass(SECOND);
    // What the other one works at began later.
    let m = pc.model("m").plan.key.clone();
    pc.scheduler
        .run(pc.now, &m, Some(&owner()), Priority::Normal);
    pc.leave(long);
    pc.ask(key("one"), "x");
    let works = pc.ask_as(key("two"), "n", Priority::Background);
    pc.ask_as(key("three"), "y", Priority::Background);
    assert!(!pc.ended.contains_key(&works), "it makes way");
    pc.leave(last.unwrap());
    assert_eq!(pc.ran_at(works), pc.now);
    assert!(pc.unloads.is_empty(), "{:?}", pc.unloads);
}

#[test]
fn what_somebody_works_at_is_not_still_to_load() {
    let a = model("a", 10).plan.key;
    let still = |observed: Observation| {
        let mut pc = Computer::new(24, &[model("a", 10)]);
        let request = request_of(pc.model("a"), 0);
        pc.scheduler.arrive(0, request).unwrap();
        pc.scheduler.observe(0, observed);
        pc.scheduler.still_to_load()
    };
    let none = Observation::default();
    let is = || vec![a.clone()];
    assert_eq!(still(none.clone()), is());
    let changed = |change: fn(&mut Observation, Vec<ServingKey>)| {
        let mut observed = none.clone();
        change(&mut observed, is());
        still(observed)
    };
    assert!(changed(|seen, a| seen.loading = a).is_empty());
    assert!(changed(|seen, a| seen.unloading = a).is_empty());
    assert!(changed(|seen, a| seen.uncertain = a).is_empty());

    let mut pc = Computer::new(24, &[model("a", 10)]);
    pc.ask(owner(), "a");
    pc.scheduler.observe(0, none);
    assert!(pc.scheduler.still_to_load().is_empty(), "its own load");

    let mut pc = idle(&["a"], &[model("a", 20), model("b", 20)]);
    let b = pc.model("b").plan.key.clone();
    pc.ask(owner(), "b");
    let request = request_of(pc.model("a"), pc.now);
    pc.scheduler.arrive(pc.now, request).unwrap();
    pc.scheduler.observe(pc.now, Observation::default());
    assert_eq!(pc.scheduler.still_to_load(), [b], "its own unload");
}

/// How soon requests follow each other says whether a switch waits for more.
#[test]
fn pauses_are_measured_from_idle_to_the_next_request() {
    let used = || {
        let mut pc = two_that_exclude_each_other();
        let first = pc.ask(owner(), "a");
        pc.pass(20 * SECOND);
        pc.leave(first);
        pc
    };
    let waits = |mut pc: Computer| {
        let before = pc.unloads.len();
        pc.ask(key("other"), "b");
        pc.unloads.len() == before
    };
    // The usual one counts, not the last one alone.
    let mut pc = used();
    for pause in [SECOND, 30 * SECOND] {
        pc.pass(pause);
        pc.runs(&owner(), "a", SECOND);
    }
    assert!(waits(pc));

    // One that comes while another one runs follows no pause.
    let mut pc = used();
    pc.pass(MINUTE);
    let a = pc.model("a").plan.key.clone();
    let caller = owner();
    let long = pc
        .scheduler
        .run(pc.now, &a, Some(&caller), Priority::Normal);
    for _ in 0..10 {
        pc.runs(&owner(), "a", 0);
    }
    pc.leave(long.unwrap());
    assert!(!waits(pc));

    // Nor does one that comes while another one waits.
    let mut pc = used();
    pc.pass(SECOND);
    assert!(pc.runs(&owner(), "a", 0));
    let other = pc.ask(key("other"), "b");
    pc.pass(20 * SECOND);
    assert_eq!(pc.unloads, ["a"]);
    let first = pc.ask(owner(), "a");
    pc.pass(MINUTE);
    let second = pc.ask(owner(), "a");
    pc.leave(other);
    pc.pass(MINUTE);
    pc.leave(first);
    pc.leave(second);
    assert!(waits(pc));
}

/// The first of them to go must not let everybody back onto the other one.
#[test]
fn what_is_held_back_stays_so_until_all_have_gone() {
    for late in [0, 2 * SECOND] {
        let models = [model("m", 10), model("n", 10), model("x", 22)];
        let (mut pc, uses) = in_use(&["m", "n"], &models);
        pc.frees_after = late;
        let urgent = pc.ask_as(owner(), "x", Priority::Interactive);
        let waits = pc.ask(key("steady"), "n");
        uses.into_iter().for_each(|id| pc.leave(id));
        while !pc.ended.contains_key(&urgent) {
            assert!(!pc.runs(&key("steady"), "n", 0), "{late}, at {}", pc.now);
            assert!(!pc.ended.contains_key(&waits), "{late}, at {}", pc.now);
            assert!(pc.now < 3 * MINUTE);
            pc.pass(SECOND / 2);
        }
        pc.ran_at(urgent);
        assert_eq!(pc.unloads, ["m", "n"]);
    }
}

#[test]
fn what_a_request_waits_for_is_named_once() {
    let (mut pc, _) = in_use(&["m"], &[model("m", 20), model("x", 20)]);
    pc.ask(key("one"), "x");
    let m = pc.model("m").plan.key.clone();
    for _ in 0..5 {
        pc.pass(SECOND);
        pc.drive();
        let waiting = pc.scheduler.status(pc.now).waiting;
        assert_eq!(waiting[0].waiting_for, WaitingFor::InUse(vec![m.clone()]));
    }
}

/// A model that can lie in RAM in part is measured by the free memory before and
/// after its load. What the one before it held must not come free during that.
#[test]
fn memory_that_shows_late_counts_for_the_next_model() {
    let mut spills = model("x", 8);
    spills.plan.needs.spills = true;
    let models = [model("m", 12), spills, model("w", 22)];
    let mut pc = idle(&["m"], &models);
    pc.others = 2 * GIB;
    pc.system = Some(64 * GIB);
    pc.frees_after = 3 * SECOND;
    // It goes because nobody uses it.
    let mut soon = settings();
    soon.unload_idle_after = Some(MINUTE);
    pc.scheduler.set_settings(soon);
    pc.drive();
    pc.pass(2 * SECOND);
    assert_eq!(pc.unloads, ["m"]);
    pc.scheduler.set_settings(settings());
    let x = pc.ask(key("one"), "x");
    assert_eq!(pc.loads, ["m"], "there is room, but more to come");
    pc.pass(MINUTE);
    pc.leave(x);
    pc.pass(MINUTE);
    let w = pc.ask(key("two"), "w");
    pc.pass(MINUTE);
    pc.ran_at(w);
}

#[test]
fn an_estimate_that_was_too_high_is_not_counted_for_the_next_model() {
    let mut less = model("m", 16);
    less.takes = 10 * GIB;
    let mut spills = model("w", 12);
    spills.plan.needs.spills = true;
    let mut pc = Computer::with(settings(), 24, &[less, spills, model("x", 22)]);
    pc.others = 4 * GIB;
    pc.system = Some(64 * GIB);
    for name in ["m", "w"] {
        let id = pc.ask(owner(), name);
        pc.pass(MINUTE);
        pc.leave(id);
        pc.pass(MINUTE);
    }
    assert_eq!(pc.unloads, ["m"]);
    let x = pc.ask(key("one"), "x");
    pc.pass(MINUTE);
    let refused = pc.ended[&x].as_ref().unwrap_err();
    assert_eq!(refused.code, RefusalCode::ModelDoesNotFit);
    assert_eq!(pc.unloads, ["m"], "nothing goes in vain");
}

/// How its model can be loaded is being asked, as after its drive was away.
#[test]
fn a_model_that_gives_no_answer_holds_up_nobody_else() {
    let mut pc = Computer::with(settings(), 24, &[model("a", 20), model("b", 6)]);
    let b_key = pc.model("b").plan.key.clone();
    let keys = |keys: &[&ServingKey]| keys.iter().map(|key| (*key).clone()).collect();
    pc.scheduler.set_unanswered(keys(&[&b_key]), keys(&[]));
    let b = pc.ask(owner(), "b");
    let a = pc.ask(key("one"), "a");
    pc.pass(SECOND);
    assert!(pc.loads.is_empty(), "the answer comes in a moment");
    pc.scheduler.set_unanswered(keys(&[]), keys(&[&b_key]));
    pc.drive();
    pc.pass(MINUTE);
    pc.ran_at(a);
    assert_eq!(pc.scheduler.still_to_load(), std::slice::from_ref(&b_key));
    let status = pc.scheduler.status(pc.now);
    assert_eq!(status.waiting[0].waiting_for, WaitingFor::NoAnswer);
    // It is where it was when the answer comes.
    pc.scheduler.set_unanswered(keys(&[]), keys(&[]));
    pc.leave(a);
    pc.pass(MINUTE);
    pc.ran_at(b);
}

/// What the owner's model holds is being found out.
#[test]
fn nothing_is_refused_or_unloaded_before_what_is_loaded_is_measured() {
    let mut all = settings();
    all.unload_all = true;
    let mut scheduler = Scheduler::new(all);
    let theirs = model("theirs", 20).plan;
    let looked = |measuring: bool| Observation {
        loaded: vec![LoadedModel {
            leaves: false,
            key: theirs.key.clone(),
            takes_whole_profile: false,
            holds: match measuring {
                true => Needs::default(),
                false => theirs.needs,
            },
        }],
        measuring,
        ..Observation::default()
    };
    scheduler.observe(0, looked(true));
    let next = Request {
        plan: model("next", 10).plan,
        ..request_for("next")
    };
    scheduler.arrive(0, next).unwrap();
    let free = Memory {
        gpu: Some(4 * GIB),
        system: Some(64 * GIB),
    };
    scheduler.memory_sampled(free);
    assert_eq!(scheduler.decide(1), []);
    scheduler.observe(2, looked(false));
    scheduler.memory_sampled(free);
    let decisions = scheduler.decide(2);
    let goes = matches!(&decisions[..], [Decision::Unload(key, _)] if *key == theirs.key);
    assert!(goes, "{decisions:?}");
}

/// A small model that loads in between changes nothing about memory that is
/// still on its way back.
#[test]
fn memory_settles_on_while_another_model_loads() {
    for spills in [true, false] {
        let mut w = model("w", 20);
        w.plan.needs.spills = spills;
        let small = model("x", 2).loads_in(SECOND);
        let mut soon = settings();
        soon.unload_idle_after = Some(MINUTE);
        let mut pc = Computer::with(soon, 24, &[model("m", 16), small, w]);
        pc.system = Some(64 * GIB);
        pc.frees_after = 4 * SECOND;
        let m = pc.ask(owner(), "m");
        pc.pass(MINUTE);
        pc.leave(m);
        while pc.unloads.is_empty() || pc.unload_ends_at.is_some() {
            pc.pass(100);
        }
        let x = pc.ask(owner(), "x");
        pc.pass(1100);
        pc.ran_at(x);
        pc.leave(x);
        let w = pc.ask(owner(), "w");
        pc.pass(MINUTE);
        pc.ran_at(w);
        let key = pc.model("w").plan.key.clone();
        assert_eq!(pc.scheduler.ours[&key].gpu, Some(20 * GIB), "{spills}");
    }
}

/// The owner unloads a model that still answers. Others go on meanwhile, one that
/// needs its memory waits for it, and nobody new gets it, pinned or not.
#[test]
fn a_model_the_owner_unloads_keeps_nobody_else_waiting() {
    let pinned = Settings {
        pinned: ["a".to_owned()].into(),
        ..settings()
    };
    let known = model("a", 10).plan.needs;
    // What it gives back is not always known before it is gone.
    for (settings, holds) in [
        (settings(), known),
        (pinned, known),
        (settings(), Needs::default()),
    ] {
        let mut scheduler = Scheduler::new(settings);
        let plan = |name: &str, gb| request_of(&model(name, gb), 0);
        let look = |leaves| Observation {
            loaded: vec![LoadedModel {
                leaves,
                key: plan("a", 10).plan.key,
                takes_whole_profile: false,
                holds,
            }],
            ..Observation::default()
        };
        scheduler.observe(0, look(true));
        let again = scheduler.arrive(0, plan("a", 10)).unwrap();
        scheduler.arrive(0, plan("large", 20)).unwrap();
        let free = Memory {
            gpu: Some(14 * GIB),
            system: None,
        };
        assert_eq!(scheduler.decide(0), [Decision::SampleMemory]);
        scheduler.memory_sampled(free);
        assert_eq!(scheduler.decide(0), [], "large waits for the memory of a");
        let status = scheduler.status(0);
        let reasons: Vec<_> = status.waiting.iter().map(|w| &w.waiting_for).collect();
        let a = plan("a", 10).plan.key;
        assert_eq!(
            reasons,
            [
                &WaitingFor::Unload(a.clone()),
                &WaitingFor::InUse(vec![a.clone()])
            ]
        );

        scheduler.arrive(0, plan("small", 10)).unwrap();
        scheduler.memory_sampled(free);
        let [Decision::Load(small)] = &scheduler.decide(0)[..] else {
            panic!("there is room for the small one");
        };
        assert_eq!(small.key.model, "small");
        // The unload failed, so it is there again.
        scheduler.observe(1, look(false));
        assert_eq!(scheduler.decide(1), [Decision::Admit(again, a)]);
    }
}
