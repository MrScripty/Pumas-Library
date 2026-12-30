//! Turns at cloud providers, with simulated time.

use crate::tests::{key, owner, reason, request_for, settings};
use crate::*;

const SECOND: Millis = 1000;
const MINUTE: Millis = 60 * SECOND;

/// The scheduler with this limit at `alpha`.
fn limited(limit: usize) -> Scheduler {
    let mut settings = settings();
    settings.provider_limits.insert("alpha".into(), limit);
    Scheduler::new(settings)
}

fn cloud(caller: &Caller, provider: &str, arrived: Millis) -> CloudRequest {
    CloudRequest {
        caller: caller.clone(),
        key: ServingKey::new(format!("{provider}/large"), provider),
        max_wait: None,
        arrived,
        from_network: false,
        priority: Priority::Normal,
        needs_money: false,
    }
}

fn ask(scheduler: &mut Scheduler, now: Millis, caller: &Caller) -> CloudTurn {
    let request = cloud(caller, "alpha", now);
    scheduler.arrive_for_cloud(now, request).unwrap()
}

fn runs(turn: CloudTurn) -> RequestId {
    match turn {
        CloudTurn::Runs(id) => id,
        CloudTurn::Waits(id) => panic!("{id:?} waits"),
    }
}

fn waits(turn: CloudTurn) -> RequestId {
    match turn {
        CloudTurn::Waits(id) => id,
        CloudTurn::Runs(id) => panic!("{id:?} runs"),
    }
}

/// Who goes to a provider now.
fn go(scheduler: &mut Scheduler, now: Millis) -> Vec<RequestId> {
    let decisions = scheduler.decide_cloud(now).into_iter();
    decisions
        .map(|decision| match decision {
            Decision::Admit(id, _) => id,
            other => panic!("{other:?}"),
        })
        .collect()
}

fn waiting_for(scheduler: &Scheduler, now: Millis) -> Vec<WaitingFor> {
    let waiting = scheduler.status(now).waiting.into_iter();
    waiting.map(|waiting| waiting.waiting_for).collect()
}

#[test]
fn without_a_limit_every_request_goes_at_once() {
    let mut scheduler = Scheduler::new(settings());
    for _ in 0..100 {
        runs(ask(&mut scheduler, 0, &owner()));
    }
    let status = scheduler.status(0);
    assert!(status.waiting.is_empty());
    assert_eq!(status.providers[0].running, 100);
}

#[test]
fn the_owners_limit_holds_for_one_provider_only() {
    let mut scheduler = limited(2);
    let first = runs(ask(&mut scheduler, 0, &owner()));
    runs(ask(&mut scheduler, 0, &owner()));
    let third = waits(ask(&mut scheduler, 0, &owner()));
    let limit = WaitingFor::ProviderLimit {
        provider: "alpha".into(),
        limit: 2,
    };
    assert_eq!(waiting_for(&scheduler, 0), [limit]);
    let other = scheduler.arrive_for_cloud(0, cloud(&owner(), "beta", 0));
    runs(other.unwrap());
    assert!(go(&mut scheduler, SECOND).is_empty());
    scheduler.leave(SECOND, first);
    // Nobody passes the one that waits.
    let late = waits(ask(&mut scheduler, SECOND, &owner()));
    assert_eq!(go(&mut scheduler, SECOND), [third]);
    scheduler.leave(SECOND, third);
    assert_eq!(go(&mut scheduler, SECOND), [late]);
}

#[test]
fn callers_take_turns_and_one_with_many_requests_does_not_crowd_out_another() {
    let mut scheduler = limited(1);
    let mut runs_now = runs(ask(&mut scheduler, 0, &key("busy")));
    let many = [(); 3].map(|()| waits(ask(&mut scheduler, 1, &key("busy"))));
    let one = waits(ask(&mut scheduler, 2, &key("quiet")));
    for (at, next) in [(3, one), (4, many[0]), (5, many[1]), (6, many[2])] {
        scheduler.leave(at, runs_now);
        assert_eq!(go(&mut scheduler, at), [next]);
        runs_now = next;
    }
}

#[test]
fn priority_goes_first_but_nobody_starves() {
    let mut scheduler = limited(1);
    let with = |priority, arrived| CloudRequest {
        priority,
        ..cloud(&owner(), "alpha", arrived)
    };
    let mut running = runs(ask(&mut scheduler, 0, &owner()));
    let quiet = with(Priority::Background, 0);
    let quiet = waits(scheduler.arrive_for_cloud(0, quiet).unwrap());
    let mut ahead = 0;
    for now in 1.. {
        let chat = with(Priority::Interactive, now);
        waits(scheduler.arrive_for_cloud(now, chat).unwrap());
        scheduler.leave(now, running);
        running = go(&mut scheduler, now)[0];
        if running == quiet {
            break;
        }
        ahead += 1;
    }
    assert_eq!(ahead, 8);
}

#[test]
fn a_provider_that_asked_to_wait_is_left_alone_until_then() {
    let mut scheduler = Scheduler::new(settings());
    scheduler.provider_closed("alpha", MINUTE);
    let waiting = waits(ask(&mut scheduler, 0, &owner()));
    let opens = WaitingFor::ProviderOpens {
        provider: "alpha".into(),
        left: MINUTE,
    };
    assert_eq!(waiting_for(&scheduler, 0), [opens]);
    assert_eq!(scheduler.cloud_wakes_at(0, waiting), Some(MINUTE));
    assert!(go(&mut scheduler, MINUTE - 1).is_empty());
    // It said so again meanwhile.
    scheduler.provider_closed("alpha", 2 * MINUTE);
    assert!(go(&mut scheduler, MINUTE).is_empty());
    assert_eq!(go(&mut scheduler, 2 * MINUTE), [waiting]);
}

#[test]
fn a_request_that_would_wait_in_vain_is_refused_at_once() {
    let mut scheduler = Scheduler::new(settings());
    scheduler.provider_closed("alpha", 11 * MINUTE);
    let refusal = scheduler.arrive_for_cloud(0, cloud(&owner(), "alpha", 0));
    let refusal = refusal.unwrap_err();
    assert_eq!(refusal.code, RefusalCode::RateLimited);
    assert_eq!(refusal.retry_after, Some(11 * MINUTE));
    // The same for one that would not wait that long itself.
    scheduler.provider_closed("alpha", MINUTE);
    let hasty = CloudRequest {
        max_wait: Some(0),
        ..cloud(&owner(), "alpha", 0)
    };
    let refusal = scheduler.arrive_for_cloud(0, hasty.clone()).unwrap_err();
    assert!(reason(&refusal).contains("longer than this request may wait"));
    scheduler.provider_open("alpha");
    runs(scheduler.arrive_for_cloud(0, hasty).unwrap());
}

#[test]
fn a_request_waits_for_money_without_holding_up_others() {
    let mut scheduler = limited(1);
    let poor = CloudRequest {
        needs_money: true,
        ..cloud(&owner(), "alpha", 0)
    };
    let waiting = waits(scheduler.arrive_for_cloud(0, poor.clone()).unwrap());
    assert_eq!(waiting_for(&scheduler, 0), [WaitingFor::Money]);
    let other = runs(ask(&mut scheduler, SECOND, &owner()));
    scheduler.money_changed(waiting);
    assert!(
        go(&mut scheduler, SECOND).is_empty(),
        "the limit still holds"
    );
    scheduler.leave(SECOND, other);
    assert_eq!(go(&mut scheduler, SECOND), [waiting]);
    // It was not enough: it waits again, and no longer than in all it may.
    scheduler.leave(MINUTE, waiting);
    let again = waits(scheduler.arrive_for_cloud(MINUTE, poor).unwrap());
    assert_eq!(scheduler.cloud_wakes_at(MINUTE, again), Some(10 * MINUTE));
    let ended = scheduler.decide_cloud(10 * MINUTE);
    let [Decision::Refuse(id, refusal)] = &ended[..] else {
        panic!("{ended:?}")
    };
    assert_eq!((*id, refusal.code), (again, RefusalCode::WaitExpired));
    assert!(reason(refusal).contains("what is left of a budget"));
}

#[test]
fn a_shared_call_never_waits_and_never_passes_one_that_does() {
    let mut scheduler = limited(1);
    let model = cloud(&owner(), "alpha", 0).key;
    let shared = scheduler.run_in_cloud(0, &model, true).unwrap();
    assert_eq!(scheduler.run_in_cloud(0, &model, true), None);
    let waiting = waits(ask(&mut scheduler, 0, &owner()));
    scheduler.leave(0, shared);
    assert_eq!(scheduler.run_in_cloud(0, &model, true), None);
    assert_eq!(go(&mut scheduler, 0), [waiting]);
    // While scheduling is off it only counts.
    assert!(scheduler.run_in_cloud(0, &model, false).is_some());
    assert_eq!(scheduler.status(0).providers[0].running, 2);
}

#[test]
fn local_and_cloud_requests_share_the_places() {
    let mut scheduler = Scheduler::new(settings());
    scheduler.provider_closed("alpha", MINUTE);
    let laptop = key("laptop");
    let first = waits(ask(&mut scheduler, 0, &laptop));
    for _ in 0..2 {
        let local = Request {
            caller: laptop.clone(),
            ..request_for("a")
        };
        scheduler.arrive(0, local).unwrap();
    }
    let request = cloud(&laptop, "alpha", 0);
    let full = scheduler.arrive_for_cloud(0, request.clone()).unwrap_err();
    assert_eq!(full.code, RefusalCode::QueueFull);
    scheduler.leave(0, first);
    waits(scheduler.arrive_for_cloud(0, request).unwrap());
}

#[test]
fn a_cloud_request_does_not_wait_for_a_local_load() {
    let mut scheduler = limited(1);
    scheduler.arrive(0, request_for("a")).unwrap();
    scheduler.decide(0);
    scheduler.memory_sampled(Memory::default());
    assert!(matches!(scheduler.decide(0)[..], [Decision::Load(_)]));
    let running = runs(ask(&mut scheduler, 0, &owner()));
    let next = waits(ask(&mut scheduler, 0, &owner()));
    scheduler.leave(SECOND, running);
    assert_eq!(go(&mut scheduler, SECOND), [next]);
    assert_eq!(scheduler.status(SECOND).waiting.len(), 1);
}

#[test]
fn a_caller_whose_leave_is_taken_away_goes_first_no_more_in_the_cloud() {
    let mut scheduler = limited(1);
    let running = runs(ask(&mut scheduler, 0, &owner()));
    let first = waits(ask(&mut scheduler, 1, &key("one")));
    let urgent = CloudRequest {
        priority: Priority::Interactive,
        ..cloud(&key("chat"), "alpha", 2)
    };
    waits(scheduler.arrive_for_cloud(2, urgent).unwrap());
    scheduler.lower_priority(&Who::Key("chat".into()), Priority::Normal);
    scheduler.leave(3, running);
    assert_eq!(go(&mut scheduler, 3), [first]);
}

#[test]
fn who_was_served_long_ago_is_forgotten_although_nobody_waits() {
    let mut scheduler = Scheduler::new(settings());
    for session in 0..1000 {
        let caller = Caller {
            app: Some(session.to_string()),
            ..key("k")
        };
        let now = session * MINUTE;
        let id = runs(ask(&mut scheduler, now, &caller));
        scheduler.leave(now, id);
    }
    assert!(scheduler.cloud.callers() <= 12);
}

#[test]
fn a_provider_that_closes_or_opens_during_the_wait_is_obeyed_at_once() {
    let mut scheduler = Scheduler::new(settings());
    scheduler.provider_closed("alpha", MINUTE);
    let short = CloudRequest {
        max_wait: Some(2 * MINUTE),
        ..cloud(&owner(), "alpha", 0)
    };
    let short = waits(scheduler.arrive_for_cloud(0, short).unwrap());
    let long = waits(ask(&mut scheduler, 0, &owner()));
    // One that was sent before is told to wait for longer.
    scheduler.provider_closed("alpha", 3 * MINUTE);
    let decisions = scheduler.decide_cloud(1);
    let [Decision::Refuse(id, refusal)] = &decisions[..] else {
        panic!("{decisions:?}")
    };
    assert_eq!((*id, refusal.code), (short, RefusalCode::RateLimited));
    assert_eq!(scheduler.cloud_wakes_at(1, long), Some(3 * MINUTE));
    // Another key does not have to wait.
    scheduler.provider_open("alpha");
    assert_eq!(go(&mut scheduler, 2), [long]);
}
