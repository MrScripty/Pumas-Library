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
        money: None,
        former: None,
    }
}

fn ask(scheduler: &mut Scheduler, now: Millis, caller: &Caller) -> CloudTurn {
    let request = cloud(caller, "alpha", now);
    let turn = scheduler.arrive_for_cloud(now, request).unwrap();
    if let CloudTurn::Runs(id) = turn {
        scheduler.sent(id);
    }
    turn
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

/// Who goes to a provider now, and is sent.
fn go(scheduler: &mut Scheduler, now: Millis) -> Vec<RequestId> {
    let ids = tries(scheduler, now);
    ids.iter().for_each(|id| scheduler.sent(*id));
    ids
}

/// Whose turn it is now. Whether it can be sent is not known yet.
fn tries(scheduler: &mut Scheduler, now: Millis) -> Vec<RequestId> {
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
        of_model: false,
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
fn a_closed_model_holds_up_only_its_own_requests() {
    let mut scheduler = limited(1);
    let small = CloudRequest {
        key: ServingKey::new("alpha/small", "alpha"),
        ..cloud(&owner(), "alpha", 0)
    };
    let large = cloud(&owner(), "alpha", 0).key;
    scheduler.model_closed(&large, Some(MINUTE));
    let waiting = waits(ask(&mut scheduler, 0, &owner()));
    let opens = WaitingFor::ProviderOpens {
        provider: "alpha".into(),
        of_model: true,
        left: MINUTE,
    };
    assert_eq!(waiting_for(&scheduler, 0), [opens]);
    assert_eq!(scheduler.cloud_wakes_at(0, waiting), Some(MINUTE));
    assert_eq!(scheduler.status(0).providers, [], "the provider is open");
    // Others go past it, also one that never waits.
    let shared = scheduler.run_in_cloud(0, &small.key, true).unwrap();
    assert_eq!(scheduler.run_in_cloud(0, &large, true), None);
    scheduler.leave(0, shared);
    let first = runs(scheduler.arrive_for_cloud(0, small.clone()).unwrap());
    scheduler.sent(first);
    // The owner's limit still holds for all models together.
    let second = waits(scheduler.arrive_for_cloud(0, small.clone()).unwrap());
    assert!(go(&mut scheduler, 0).is_empty());
    scheduler.leave(0, first);
    assert_eq!(go(&mut scheduler, 0), [second]);
    scheduler.leave(0, second);
    assert!(go(&mut scheduler, MINUTE - 1).is_empty());
    assert_eq!(go(&mut scheduler, MINUTE), [waiting]);
    scheduler.leave(MINUTE, waiting);

    // The provider's own pause holds for every model, and the longer one counts.
    scheduler.model_closed(&large, Some(3 * MINUTE));
    scheduler.provider_closed("alpha", 2 * MINUTE);
    let small = waits(scheduler.arrive_for_cloud(MINUTE, small).unwrap());
    let large_one = waits(ask(&mut scheduler, MINUTE, &owner()));
    let of_model = |scheduler: &Scheduler, now| -> Vec<bool> {
        let waits = waiting_for(scheduler, now).into_iter();
        waits
            .map(|waits| matches!(waits, WaitingFor::ProviderOpens { of_model: true, .. }))
            .collect()
    };
    assert_eq!(of_model(&scheduler, MINUTE), [false, true]);
    assert!(go(&mut scheduler, 2 * MINUTE - 1).is_empty());
    assert_eq!(go(&mut scheduler, 2 * MINUTE), [small]);
    scheduler.leave(2 * MINUTE, small);
    // It can be asked again before that, such as with another key.
    scheduler.model_closed(&large, None);
    assert_eq!(go(&mut scheduler, 2 * MINUTE), [large_one]);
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
        money: Some(0),
        ..cloud(&owner(), "alpha", 0)
    };
    let waiting = waits(scheduler.arrive_for_cloud(0, poor.clone()).unwrap());
    assert_eq!(waiting_for(&scheduler, 0), [WaitingFor::Money]);
    let other = runs(ask(&mut scheduler, SECOND, &owner()));
    scheduler.money_changed(1);
    assert!(
        go(&mut scheduler, SECOND).is_empty(),
        "the limit still holds"
    );
    scheduler.leave(SECOND, other);
    assert_eq!(go(&mut scheduler, SECOND), [waiting]);
    // It was not enough: it waits again, and no longer than in all it may.
    let still_poor = CloudRequest {
        money: Some(1),
        former: Some(waiting),
        ..poor
    };
    let again = waits(scheduler.arrive_for_cloud(MINUTE, still_poor).unwrap());
    assert_eq!(scheduler.status(MINUTE).providers, []);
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

fn poor(caller: &Caller, arrived: Millis, count: u64) -> CloudRequest {
    CloudRequest {
        money: Some(count),
        ..cloud(caller, "alpha", arrived)
    }
}

/// Those who came meanwhile took all places, and it waited already.
#[test]
fn who_tried_in_vain_after_a_wait_keeps_its_place() {
    let mut scheduler = Scheduler::new(settings());
    let laptop = key("laptop");
    let first = waits(scheduler.arrive_for_cloud(0, poor(&laptop, 0, 0)).unwrap());
    scheduler.money_changed(1);
    assert_eq!(tries(&mut scheduler, SECOND), [first]);
    let full = loop {
        match scheduler.arrive_for_cloud(SECOND, poor(&laptop, SECOND, 1)) {
            Ok(turn) => waits(turn),
            Err(refusal) => break refusal,
        };
    };
    assert_eq!(full.code, RefusalCode::QueueFull);
    let again = CloudRequest {
        former: Some(first),
        ..poor(&laptop, 0, 1)
    };
    let again = waits(scheduler.arrive_for_cloud(SECOND, again).unwrap());
    scheduler.money_changed(2);
    assert_eq!(tries(&mut scheduler, SECOND), [again], "it came first");
    // One that went without a wait has no place to keep.
    scheduler.leave(SECOND, again);
    let elsewhere = cloud(&owner(), "beta", SECOND);
    let went = runs(scheduler.arrive_for_cloud(SECOND, elsewhere).unwrap());
    let new = CloudRequest {
        former: Some(went),
        ..poor(&laptop, SECOND, 2)
    };
    let full = scheduler.arrive_for_cloud(SECOND, new).unwrap_err();
    assert_eq!(full.code, RefusalCode::QueueFull);
}

/// Only one tries at a time, or the fastest would get the money.
#[test]
fn money_that_comes_free_is_offered_in_the_order_of_turns() {
    let mut scheduler = Scheduler::new(settings());
    let arrives = |scheduler: &mut Scheduler, arrived, priority| {
        let request = CloudRequest {
            priority,
            ..poor(&owner(), arrived, 0)
        };
        waits(scheduler.arrive_for_cloud(arrived, request).unwrap())
    };
    let background = arrives(&mut scheduler, 0, Priority::Background);
    let normal = arrives(&mut scheduler, 1, Priority::Normal);
    let urgent = arrives(&mut scheduler, 2, Priority::Interactive);
    scheduler.money_changed(1);
    assert_eq!(tries(&mut scheduler, 3), [urgent]);
    assert_eq!(tries(&mut scheduler, 3), [], "one at a time");
    // Not enough for that one, but for the next.
    let again = CloudRequest {
        priority: Priority::Interactive,
        former: Some(urgent),
        ..poor(&owner(), 2, 1)
    };
    let urgent = waits(scheduler.arrive_for_cloud(4, again).unwrap());
    assert_eq!(tries(&mut scheduler, 4), [normal]);
    scheduler.sent(normal);
    assert_eq!(tries(&mut scheduler, 5), [background]);
    // It leaves instead. Nobody tries twice for the same change.
    scheduler.leave(6, background);
    assert_eq!(tries(&mut scheduler, 6), []);
    scheduler.money_changed(2);
    assert_eq!(tries(&mut scheduler, 7), [urgent]);
}

/// A try in vain is no turn: neither for its caller nor for those it passed.
#[test]
fn only_a_request_that_is_sent_had_its_turn() {
    let mut scheduler = Scheduler::new(settings());
    let (one, two) = (key("one"), key("two"));
    let first = waits(scheduler.arrive_for_cloud(0, poor(&one, 0, 0)).unwrap());
    let second = waits(scheduler.arrive_for_cloud(1, poor(&two, 1, 0)).unwrap());
    scheduler.money_changed(1);
    assert_eq!(tries(&mut scheduler, 2), [first]);
    let again = CloudRequest {
        former: Some(first),
        ..poor(&one, 0, 1)
    };
    let first = waits(scheduler.arrive_for_cloud(2, again).unwrap());
    assert_eq!(tries(&mut scheduler, 2), [second]);
    let again = CloudRequest {
        former: Some(second),
        ..poor(&two, 1, 1)
    };
    let second = waits(scheduler.arrive_for_cloud(3, again).unwrap());
    scheduler.money_changed(2);
    assert_eq!(tries(&mut scheduler, 4), [first], "it still came first");
    scheduler.sent(first);
    let next = waits(scheduler.arrive_for_cloud(5, poor(&one, 0, 2)).unwrap());
    assert_eq!(tries(&mut scheduler, 5), [second]);
    scheduler.sent(second);
    scheduler.money_changed(3);
    assert_eq!(tries(&mut scheduler, 6), [next]);
}

/// The first try comes before anyone knows that the money is not enough.
#[test]
fn a_first_try_in_vain_is_no_turn_either() {
    let mut scheduler = Scheduler::new(settings());
    let (one, two) = (key("one"), key("two"));
    let quiet = CloudRequest {
        priority: Priority::Background,
        ..poor(&one, 0, 0)
    };
    let quiet = waits(scheduler.arrive_for_cloud(0, quiet).unwrap());
    let first = waits(scheduler.arrive_for_cloud(1, poor(&one, 1, 0)).unwrap());
    let second = waits(scheduler.arrive_for_cloud(2, poor(&two, 2, 0)).unwrap());
    // More than may go ahead of one that waits, if they counted.
    for now in 3..20 {
        let new = scheduler.arrive_for_cloud(now, cloud(&one, "alpha", now));
        scheduler.leave(now, runs(new.unwrap()));
    }
    scheduler.money_changed(1);
    assert_eq!(tries(&mut scheduler, 20), [first]);
    scheduler.sent(first);
    assert_eq!(tries(&mut scheduler, 21), [second]);
    scheduler.sent(second);
    assert_eq!(tries(&mut scheduler, 22), [quiet]);
}

/// Whichever of them ends first, and also when they began at the same time.
#[test]
fn of_tries_side_by_side_only_those_that_were_sent_count() {
    let (one, two) = (key("one"), key("two"));
    for sent in [None, Some(0), Some(1)] {
        let mut scheduler = Scheduler::new(settings());
        let first = waits(scheduler.arrive_for_cloud(0, poor(&one, 0, 0)).unwrap());
        let second = waits(scheduler.arrive_for_cloud(1, poor(&two, 1, 0)).unwrap());
        let new = [2, 2, 3].map(|now| {
            let new = scheduler.arrive_for_cloud(now, cloud(&one, "alpha", now));
            runs(new.unwrap())
        });
        for (place, id) in new.into_iter().enumerate() {
            if sent == Some(place) {
                scheduler.sent(id);
            }
            scheduler.leave(4, id);
        }
        scheduler.money_changed(1);
        let next = if sent.is_some() { second } else { first };
        assert_eq!(tries(&mut scheduler, 5), [next], "{sent:?}");
    }
}

/// The keychain may ask the owner something, and nobody answers.
#[test]
fn one_that_hangs_while_it_tries_keeps_the_others_from_the_money_for_seconds_only() {
    let mut scheduler = Scheduler::new(settings());
    let first = waits(scheduler.arrive_for_cloud(0, poor(&owner(), 0, 0)).unwrap());
    let second = waits(scheduler.arrive_for_cloud(1, poor(&owner(), 1, 0)).unwrap());
    scheduler.money_changed(1);
    assert_eq!(tries(&mut scheduler, SECOND), [first]);
    let wakes = scheduler.cloud_wakes_at(SECOND, second).unwrap();
    assert!(wakes <= 10 * SECOND, "{wakes}");
    assert_eq!(tries(&mut scheduler, wakes - 1), []);
    assert_eq!(tries(&mut scheduler, wakes), [second]);
}

/// Who waits for money does not wait for the provider.
#[test]
fn a_shared_call_passes_those_that_wait_for_money() {
    let mut scheduler = Scheduler::new(settings());
    for arrived in [0, 1] {
        waits(
            scheduler
                .arrive_for_cloud(arrived, poor(&owner(), arrived, 0))
                .unwrap(),
        );
    }
    scheduler.money_changed(1);
    assert_eq!(tries(&mut scheduler, 2).len(), 1);
    let model = cloud(&owner(), "alpha", 0).key;
    assert!(scheduler.run_in_cloud(2, &model, true).is_some());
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
