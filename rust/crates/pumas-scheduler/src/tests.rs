//! The rules, with simulated time and a simulated computer.

use super::*;
use crate::request::Why;
use std::collections::BTreeMap;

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
            any_profile: true,
        };
        let id = self.scheduler.arrive(self.now, request)?;
        self.drive();
        Ok(id)
    }

    fn free(&self) -> u64 {
        let taken = self.others + self.loaded.values().sum::<u64>();
        self.gpu.saturating_sub(taken)
    }

    fn drive(&mut self) {
        loop {
            let loaded = self.loaded.keys().map(|key| LoadedModel {
                key: key.clone(),
                takes_whole_profile: self.model(&key.model).plan.takes_whole_profile,
            });
            let observed = Observation {
                loaded: loaded.collect(),
                loading: (self.ends_at.iter())
                    .map(|(_, model)| model.plan.key.clone())
                    .collect(),
                stopped: self.stopped.clone(),
                failed: self.failed.clone(),
                ..Observation::default()
            };
            self.scheduler.observe(observed);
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
            let due = [load, self.scheduler.wake_at()].into_iter().flatten().min();
            let Some(due) = due.filter(|due| *due <= until) else {
                break;
            };
            self.now = self.now.max(due);
            if load.is_some_and(|at| at <= self.now) {
                let (_, model) = self.ends_at.take().unwrap();
                if model.outcome == LoadOutcome::Loaded {
                    self.loaded.insert(model.plan.key.clone(), model.takes);
                }
                for decision in self.scheduler.load_ended(model.outcome) {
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
    pc.scheduler.leave(id);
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
    pc.scheduler.leave(b);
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
    let both = [(key.clone(), Some(Who::Owner)), (key.clone(), Some(theirs))];
    assert_eq!(pc.scheduler.status(0).running, both);
    pc.scheduler.leave(direct);
    assert_eq!(pc.scheduler.status(0).running, both[..1]);
    pc.scheduler.leave(waited);
    assert!(pc.scheduler.status(0).running.is_empty());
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
    scheduler.observe(theirs_loads);
    // Free memory changes while it loads, so nothing is planned from it.
    assert_eq!(scheduler.decide(0), []);
    let status = scheduler.status(0);
    let reasons: Vec<_> = status.waiting.iter().map(|w| &w.waiting_for).collect();
    let theirs = WaitingFor::AnotherLoad(key("theirs"));
    assert_eq!(reasons, [&WaitingFor::ItsModel, &theirs]);

    let loaded = LoadedModel {
        key: key("theirs"),
        takes_whole_profile: false,
    };
    scheduler.observe(Observation {
        loaded: vec![loaded],
        ..Observation::default()
    });
    assert_eq!(
        scheduler.decide(1),
        [Decision::Admit(its, key("theirs")), Decision::SampleMemory]
    );
    scheduler.memory_sampled(Memory::default());
    let [Decision::Load(plan)] = &scheduler.decide(1)[..] else {
        panic!("the other one is loaded next");
    };
    assert_eq!(plan.key, key("other"));
    scheduler.leave(other);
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
        any_profile: true,
    };
    scheduler.arrive(0, request).unwrap();
    scheduler.observe(Observation {
        unloading: vec![ServingKey::new("a", "profile of a")],
        ..Observation::default()
    });
    assert_eq!(scheduler.decide(0), []);
    // It is not taken for a load that failed.
    scheduler.observe(Observation::default());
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
        any_profile: true,
    }
}

/// A model loaded here, and one that is on its way.
fn seen(loaded: &[ServingKey], loading: &[ServingKey]) -> Observation {
    let loaded = loaded.iter().map(|key| LoadedModel {
        key: key.clone(),
        takes_whole_profile: true,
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
    scheduler.observe(seen(&[], std::slice::from_ref(&elsewhere)));
    assert_eq!(scheduler.decide(0), []);
    assert_eq!(
        scheduler.status(0).waiting[0].waiting_for,
        WaitingFor::ItsModel
    );
    scheduler.observe(seen(std::slice::from_ref(&elsewhere), &[]));
    // One that names a profile gets its model there and nowhere else.
    assert_eq!(
        scheduler.decide(0),
        [
            Decision::Admit(any, elsewhere.clone()),
            Decision::SampleMemory
        ]
    );
    assert_eq!(scheduler.status(0).running, [(elsewhere, Some(Who::Owner))]);
    scheduler.leave(named);
}

#[test]
fn a_request_whose_profile_was_taken_can_be_planned_again() {
    let mut scheduler = Scheduler::new(settings());
    let id = scheduler.arrive(0, request_for("a")).unwrap();
    assert_eq!(scheduler.crowded_out(), []);
    let other = ServingKey::new("b", "profile of a");
    scheduler.observe(seen(&[other], &[]));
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
    scheduler.observe(Observation::default());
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
    scheduler.observe(unknown);
    let decided = scheduler.decide(0);
    assert!(matches!(&decided[0], Decision::Refuse(id, refusal)
        if *id == blind && refusal.code == RefusalCode::LoadOutcomeUnknown));
    assert_eq!(scheduler.status(0).waiting[0].id, takes_over);
    scheduler.memory_sampled(Memory::default());
    assert_eq!(scheduler.decide(0), [Decision::Load(plan.plan.clone())]);

    // When it is known by then that the load failed, it is not begun again, also
    // if it was one of the scheduler's own.
    scheduler.load_ended(LoadOutcome::Unknown("silence".into()));
    assert!(scheduler.is_unsettled(&plan.plan.key));
    let late = scheduler.arrive(0, plan.clone()).unwrap();
    scheduler.observe(Observation {
        failed: vec![(plan.plan.key.clone(), "no memory".into())],
        ..Observation::default()
    });
    let decided = scheduler.decide(0);
    assert!(matches!(&decided[..], [Decision::Refuse(id, refusal)]
        if *id == late && refusal.code == RefusalCode::LoadFailed));
}
