//! The rules, with simulated time and a simulated computer.

use super::*;
use crate::request::Why;
use crate::scheduler::LOOK_AGAIN;
use std::collections::{BTreeMap, BTreeSet};

const SECOND: Millis = 1000;
const MINUTE: Millis = 60 * SECOND;
const HOUR: Millis = 60 * MINUTE;
const GIB: u64 = 1 << 30;

fn settings() -> Settings {
    Settings {
        max_wait: 10 * MINUTE,
        places: 6,
        places_per_caller: 3,
        network_places: 2,
        network_places_per_caller: 1,
        keep_free: Memory::default(),
        pinned: BTreeSet::new(),
        unload_all: false,
        unload_idle_after: None,
        longest_lease: 15 * MINUTE,
    }
}

fn owner() -> Caller {
    Caller {
        who: Who::Owner,
        app: None,
    }
}

fn key(id: &str) -> Caller {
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
fn reason(refusal: &Refusal) -> String {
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

    // Nobody waits for one that is in use, and nothing is taken from the owner.
    let (mut pc, _) = ready(settings());
    pc.ask(owner(), "b");
    assert_eq!((pc.unloads.len(), pc.loads.len()), (0, 2));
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
    let direct = pc.scheduler.run(key.clone(), Some(theirs.clone()));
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
    pc.scheduler.leave(pc.now, direct.unwrap());
    assert_eq!(running(&pc), [(key.clone(), vec![owner])]);
    pc.scheduler.leave(pc.now, waited);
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
        .run(pc.model("a").plan.key.clone(), Some(Who::Owner))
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
    assert!(pc.scheduler.run(a, Some(Who::Owner)).is_some());
}

#[test]
fn a_model_in_use_or_leased_is_waited_for() {
    let models = [model("a", 20), model("b", 20)];
    let mut pc = after_using(settings(), 24, &models, &["a"]);
    let a = pc.model("a").plan.key.clone();
    let running = pc.scheduler.run(a.clone(), Some(Who::Owner)).unwrap();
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
        .run(pc.model("a").plan.key.clone(), Some(Who::Owner))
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
    assert!(pc.scheduler.run(a.clone(), Some(Who::Owner)).is_none());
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
    pc.scheduler.run(a.clone(), Some(Who::Owner)).unwrap();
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
fn request_for(name: &str) -> Request {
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
    }
}

/// A model loaded here, and one that is on its way.
fn seen(loaded: &[ServingKey], loading: &[ServingKey]) -> Observation {
    let loaded = loaded.iter().map(|key| LoadedModel {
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
