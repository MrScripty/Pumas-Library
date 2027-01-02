use super::*;
use crate::access::{ModelRef, Principal};
use crate::remote_providers::pricing::PriceOrigin;
use std::future::Future;
use std::path::Path;

fn open(directory: &Path) -> UsageLedger {
    let ledger = UsageLedger::open(directory);
    assert_eq!(ledger.unavailable(), None);
    ledger
}

fn usd(text: &str) -> Nanos {
    Nanos::parse(text).unwrap()
}

fn bound(cost: &str) -> UpperBound {
    UpperBound {
        cost: Ok(usd(cost)),
        currency: "USD".into(),
        tokens: Ok(1_000),
        images: Ok(0),
    }
}

fn unbounded(reason: &str) -> UpperBound {
    UpperBound {
        cost: Err(reason.into()),
        ..bound("0")
    }
}

fn key(id: char) -> Principal {
    Principal::EndpointKey(id.to_string().repeat(16))
}

fn request(ledger: &UsageLedger, start: RequestStart) -> OpenRecord {
    let record = ledger.begin(start);
    let model = ModelRef::Remote {
        provider: "openai".into(),
        model: "small".into(),
    };
    record.set_model(model, "openai");
    record.set_operation("chat");
    record
}

fn from(principal: Principal) -> RequestStart {
    RequestStart::new("/v1/chat/completions", principal)
}

fn used(cost: &str) -> Settlement {
    Settlement::Used {
        cost: RequestCost {
            amount: Some(usd(cost)),
            unit: "USD".into(),
            source: CostSource::Computed,
            prices: Some(PriceBasis {
                origin: PriceOrigin::PriceList,
                observed_at: "2026-12-25T00:00:00Z".into(),
            }),
        },
        tokens: Some(100),
        images: Some(0),
    }
}

fn budget(period: BudgetPeriod, limit: BudgetLimit) -> BudgetInput {
    BudgetInput {
        id: None,
        provider: None,
        principal: None,
        user: None,
        period,
        limit,
    }
}

fn dollars(amount: &str) -> BudgetLimit {
    BudgetLimit::Usd {
        amount: amount.into(),
    }
}

async fn send(
    ledger: &UsageLedger,
    principal: Principal,
    cost: &str,
) -> Result<OpenRecord, SpendRefusal> {
    let record = request(ledger, from(principal));
    let caps = SpendCaps::default();
    record.reserve(bound(cost), caps, false).await?;
    record.may_be_charged();
    Ok(record)
}

async fn totals(ledger: &UsageLedger) -> UsageTotals {
    let report = ledger.report(UsageReportQuery::default()).await.unwrap();
    report.totals
}

#[tokio::test]
async fn requests_at_once_cannot_pass_a_limit_together() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    ledger
        .set_budget(budget(BudgetPeriod::Month, dollars("1")))
        .await
        .unwrap();
    let all = (0..20).map(|_| send(&ledger, Principal::Owner, "0.30"));
    let mut sent = Vec::new();
    let mut refused = Vec::new();
    for result in futures::future::join_all(all).await {
        match result {
            Ok(record) => sent.push(record),
            Err(refusal) => refused.push(refusal),
        }
    }
    assert_eq!((sent.len(), refused.len()), (3, 17));
    assert_eq!(refused[0].kind, SpendRefusalKind::BudgetExceeded);
    let reason = &refused[0].reason;
    for part in [
        "can use up to $0.30",
        "budget of $1.00 per month for all cloud models",
        "$0.10 left",
        "$0.00 spent and $0.90 reserved",
        "It resets at ",
    ] {
        assert!(reason.contains(part), "{reason}");
    }
    let status = &ledger.budgets().await.unwrap()[0];
    assert_eq!((&*status.spent, &*status.reserved), ("0.00", "0.90"));
    assert_eq!(totals(&ledger).await.held.unwrap().requests, 3);

    // What they did not use is free again.
    for record in sent {
        record.settle(used("0.01"));
        record.finish(Outcome::Completed, None);
    }
    let status = &ledger.budgets().await.unwrap()[0];
    assert_eq!(
        (&*status.spent, &*status.reserved, &*status.left),
        ("0.03", "0.00", "0.97")
    );
    let totals = totals(&ledger).await;
    assert_eq!((totals.held, totals.unsettled), (None, None));
    assert_eq!(
        totals.cost,
        [CostTotal {
            unit: "USD".into(),
            source: CostSource::Computed,
            prices: Some(PriceOrigin::PriceList),
            amount: "0.03".into(),
            requests: 3,
        }]
    );
    assert_eq!(totals.known_cost["USD"], "0.03");
    assert!(send(&ledger, Principal::Owner, "0.97").await.is_ok());
}

#[tokio::test]
async fn a_request_that_ends_without_usage_stays_charged() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    let limit = budget(BudgetPeriod::Day, dollars("1"));
    ledger.set_budget(limit).await.unwrap();
    // Broken off, and its caller left.
    let broken = send(&ledger, Principal::Owner, "0.25").await.unwrap();
    broken.finish(Outcome::Unknown, None);
    drop(send(&ledger, Principal::Owner, "0.25").await.unwrap());
    // Refused by the provider, and never sent.
    let refused = send(&ledger, Principal::Owner, "0.25").await.unwrap();
    refused.settle(Settlement::Released {
        refused_with: Some(400),
    });
    refused.finish(Outcome::Failed, Some("provider_failure"));
    let unsent = request(&ledger, from(Principal::Owner));
    unsent
        .reserve(bound("0.25"), SpendCaps::default(), false)
        .await
        .unwrap();
    drop(unsent);

    let status = &ledger.budgets().await.unwrap()[0];
    assert_eq!((&*status.spent, &*status.reserved), ("0.50", "0.00"));
    let totals = totals(&ledger).await;
    let unsettled = totals.unsettled.unwrap();
    assert_eq!(unsettled.requests, 2);
    assert_eq!(unsettled.amounts["USD"], "0.50");
    assert_eq!((totals.cost, totals.unknown_cost), (vec![], 0));
}

#[tokio::test]
async fn limits_hold_across_a_restart_and_after_a_crash() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    let limit = budget(BudgetPeriod::None, dollars("1"));
    ledger.set_budget(limit).await.unwrap();
    let settled = send(&ledger, Principal::Owner, "0.50").await.unwrap();
    settled.settle(used("0.20"));
    settled.finish(Outcome::Completed, None);
    let running = send(&ledger, Principal::Owner, "0.70").await.unwrap();
    ledger.flush().await;
    // What the disk holds when Pumas is killed now.
    let killed = tempfile::tempdir().unwrap();
    for file in std::fs::read_dir(directory.path()).unwrap() {
        let file = file.unwrap();
        std::fs::copy(file.path(), killed.path().join(file.file_name())).unwrap();
    }
    drop(running);
    let ledger = open(killed.path());
    let status = &ledger.budgets().await.unwrap()[0];
    assert_eq!((&*status.spent, &*status.left), ("0.90", "0.10"));
    assert_eq!(status.resets_at, None);
    let refusal = send(&ledger, Principal::Owner, "0.11").await.unwrap_err();
    assert!(refusal.reason.contains("does not reset"), "{refusal:?}");
    assert_eq!(totals(&ledger).await.unsettled.unwrap().requests, 1);
    assert!(send(&ledger, Principal::Owner, "0.10").await.is_ok());
}

#[tokio::test]
async fn only_the_owner_may_do_without_a_budget() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    assert!(send(&ledger, Principal::Owner, "9").await.is_ok());
    let refusal = send(&ledger, key('a'), "0.01").await.unwrap_err();
    assert_eq!(refusal.kind, SpendRefusalKind::NoBudget);
    assert!(ledger.budget_missing(&key('a'), None, "openai").is_some());

    let one_key = BudgetInput {
        provider: Some("openai".into()),
        principal: Some(key('a').to_string()),
        ..budget(BudgetPeriod::Day, dollars("1"))
    };
    ledger.set_budget(one_key).await.unwrap();
    assert!(send(&ledger, key('a'), "0.60").await.is_ok());
    assert!(ledger.budget_missing(&key('a'), None, "openai").is_none());
    assert!(ledger.budget_missing(&key('a'), None, "gemini").is_some());
    // Not another key's.
    let refusal = send(&ledger, key('b'), "0.01").await.unwrap_err();
    assert_eq!(refusal.kind, SpendRefusalKind::NoBudget);
    // The dropped request was charged, so the key's own budget is used up.
    let refusal = send(&ledger, key('a'), "0.60").await.unwrap_err();
    assert!(refusal.reason.contains("$0.60 spent"), "{refusal:?}");

    // Every budget that covers a request must have room, and a caller is not
    // told what others spent.
    let all = budget(BudgetPeriod::Day, dollars("9.70"));
    ledger.set_budget(all).await.unwrap();
    let refusal = send(&ledger, key('a'), "0.20").await.unwrap_err();
    assert!(refusal.reason.contains("$0.10 left"), "{refusal:?}");
    assert!(!refusal.reason.contains("spent"), "{refusal:?}");
}

#[tokio::test]
async fn a_budget_for_a_user_label_covers_all_their_keys() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    let anna = BudgetInput {
        user: Some("anna".into()),
        ..budget(BudgetPeriod::Week, BudgetLimit::Requests { amount: 2 })
    };
    ledger.set_budget(anna).await.unwrap();
    let send = |key: Principal, user: &str| {
        let start = RequestStart {
            user: Some(user.into()),
            ..from(key)
        };
        let record = request(&ledger, start);
        async move {
            let caps = SpendCaps::default();
            record.reserve(bound("0"), caps, false).await?;
            record.may_be_charged();
            Ok::<_, SpendRefusal>(())
        }
    };
    send(key('a'), "anna").await.unwrap();
    send(key('b'), "anna").await.unwrap();
    let refusal = send(key('a'), "anna").await.unwrap_err();
    assert!(refusal.reason.contains("0 requests left"), "{refusal:?}");
    let refusal = send(key('a'), "ben").await.unwrap_err();
    assert_eq!(refusal.kind, SpendRefusalKind::NoBudget);
}

#[tokio::test]
async fn what_has_no_bound_fits_no_budget_in_money() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    let reserve = |bound: UpperBound| {
        let record = request(&ledger, from(Principal::Owner));
        async move { record.reserve(bound, SpendCaps::default(), false).await }
    };
    reserve(unbounded("no price")).await.unwrap();
    let tokens = budget(BudgetPeriod::Day, BudgetLimit::Tokens { amount: 1_500 });
    ledger.set_budget(tokens).await.unwrap();
    reserve(unbounded("no price")).await.unwrap();
    let money = budget(BudgetPeriod::Day, dollars("100"));
    let id = ledger.set_budget(money).await.unwrap()[1].budget.id.clone();
    let refusal = reserve(unbounded("it is not on the list"))
        .await
        .unwrap_err();
    assert_eq!(refusal.kind, SpendRefusalKind::BudgetExceeded);
    let reason = refusal.reason;
    assert!(
        reason.contains("no bound: it is not on the list"),
        "{reason}"
    );
    let euros = UpperBound {
        currency: "EUR".into(),
        ..bound("0.01")
    };
    let reason = reserve(euros).await.unwrap_err().reason;
    assert!(reason.contains("in EUR"), "{reason}");
    ledger.remove_budget(&id).await.unwrap();
    assert!(ledger.remove_budget(&id).await.unwrap_err().is_invalid());
    reserve(unbounded("no price")).await.unwrap();
}

#[tokio::test]
async fn a_group_that_is_forgotten_no_longer_counts() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    let caps = SpendCaps::read(|name| (name == GROUP_MAX_COST_HEADER).then_some(b"1")).unwrap();
    let send = || async {
        let start = RequestStart {
            group: Label::parse("night"),
            ..from(Principal::Owner)
        };
        let record = request(&ledger, start);
        record.reserve(bound("0.90"), caps.clone(), false).await?;
        record.may_be_charged();
        record.finish(Outcome::Unknown, None);
        Ok::<_, SpendRefusal>(())
    };
    send().await.unwrap();
    assert!(send().await.is_err());
    let days = |days| chrono::Local::now() + chrono::TimeDelta::days(days);
    ledger.tidy_as_at(days(399)).await;
    assert!(send().await.is_err());
    ledger.tidy_as_at(days(402)).await;
    send().await.unwrap();
}

#[tokio::test]
async fn caps_only_tighten_and_hold_for_requests_at_once() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    let caps = |headers: &[(&str, &str)]| {
        let headers: Vec<(String, Vec<u8>)> = headers
            .iter()
            .map(|(name, value)| (name.to_string(), value.as_bytes().to_vec()))
            .collect();
        SpendCaps::read(|name| {
            let (_, value) = headers.iter().find(|(header, _)| header == name)?;
            Some(value.as_slice())
        })
    };
    let labelled = |principal| RequestStart {
        app: Label::parse("editor"),
        group: Label::parse("run 7"),
        ..from(principal)
    };
    let send = |caps: SpendCaps, principal: Principal| {
        let record = request(&ledger, labelled(principal));
        async move {
            record.reserve(bound("0.40"), caps, false).await?;
            record.may_be_charged();
            Ok::<_, SpendRefusal>(record)
        }
    };
    let group = caps(&[(GROUP_MAX_COST_HEADER, "1")]).unwrap();
    let all = (0..8).map(|_| send(group.clone(), Principal::Owner));
    let mut sent: Vec<_> = futures::future::join_all(all).await;
    assert_eq!(sent.iter().filter(|sent| sent.is_ok()).count(), 2);
    let app = caps(&[(APP_MAX_COST_HEADER, "1.00; period=day")]).unwrap();
    let refusal = send(app.clone(), Principal::Owner).await.unwrap_err();
    assert_eq!(refusal.kind, SpendRefusalKind::BudgetExceeded);
    let reason = refusal.reason;
    assert!(reason.contains("leaves $0.20 of $1.00"), "{reason}");
    assert!(reason.contains("resets at"), "{reason}");
    let one = caps(&[(MAX_COST_HEADER, "0.39")]).unwrap();
    assert!(send(one, Principal::Owner).await.is_err());
    // The cap was one request's, and no one else's total.
    sent.push(send(SpendCaps::default(), Principal::Owner).await);
    assert!(sent.pop().unwrap().is_ok());
    let budget = budget(BudgetPeriod::Day, dollars("1.30"));
    ledger.set_budget(budget).await.unwrap();
    // Another principal under the same labels has a total of its own, and a
    // cap gives no more than the budget.
    let large = caps(&[(MAX_COST_HEADER, "500")]).unwrap();
    let refusal = send(large, key('a')).await.unwrap_err();
    assert!(refusal.reason.contains("budget"), "{refusal:?}");

    for wrong in [
        (MAX_COST_HEADER, "much"),
        (MAX_COST_HEADER, "-1"),
        (APP_MAX_COST_HEADER, "5"),
        (APP_MAX_COST_HEADER, "5; period=year"),
    ] {
        let refusal = caps(&[wrong]).unwrap_err();
        assert_eq!(refusal.kind, SpendRefusalKind::InvalidCap);
    }
    let bare = request(&ledger, from(Principal::Owner));
    let refusal = bare.reserve(bound("0"), group, false).await.unwrap_err();
    assert_eq!(refusal.kind, SpendRefusalKind::InvalidCap);
}

#[tokio::test]
async fn an_overrun_is_counted_and_shown_with_both_figures() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    let limit = budget(BudgetPeriod::Day, dollars("1"));
    ledger.set_budget(limit).await.unwrap();
    let record = send(&ledger, Principal::Owner, "0.10").await.unwrap();
    record.settle(used("1.20"));
    record.finish(Outcome::Completed, None);
    let status = &ledger.budgets().await.unwrap()[0];
    assert_eq!((&*status.spent, &*status.left), ("1.20", "0.00"));
    assert_eq!(status.used_fraction, 1.0);
    let overruns = totals(&ledger).await.overruns.unwrap();
    assert_eq!(overruns.requests, 1);
    assert_eq!(overruns.reserved["USD"], "0.10");
    assert_eq!(overruns.charged["USD"], "1.20");
}

#[tokio::test]
async fn a_free_provider_that_charges_is_no_longer_free() {
    // Also when no request can cost what it states.
    for stated in ["0.02", "1000000"] {
        a_free_provider_charges(stated).await;
    }
}

async fn a_free_provider_charges(stated: &str) {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    let limit = budget(BudgetPeriod::Day, dollars("1"));
    ledger.set_budget(limit).await.unwrap();
    let send = || {
        let record = request(&ledger, from(Principal::Owner));
        async move {
            let caps = SpendCaps::default();
            record.reserve(bound("0"), caps, true).await?;
            record.may_be_charged();
            Ok::<_, SpendRefusal>(record)
        }
    };
    let free = send().await.unwrap();
    free.settle(used("0"));
    free.finish(Outcome::Completed, None);
    let charged = send().await.unwrap();
    charged.settle(used(stated));
    charged.finish(Outcome::Completed, None);
    let refusal = send().await.unwrap_err();
    assert!(refusal.reason.contains("charges nothing"), "{refusal:?}");
}

#[tokio::test]
async fn deleting_records_gives_a_budget_no_room() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    let limit = budget(BudgetPeriod::Month, dollars("1"));
    ledger.set_budget(limit).await.unwrap();
    for principal in [Principal::Owner, Principal::Owner] {
        drop(send(&ledger, principal, "0.30").await.unwrap());
    }
    for _ in 0..2 {
        ledger.clear().await.unwrap();
        let empty = ledger.report(UsageReportQuery::default()).await.unwrap();
        assert_eq!(empty.totals, UsageTotals::default());
        assert_eq!(empty.oldest, None);
        assert_eq!(ledger.budgets().await.unwrap()[0].spent, "0.60");
    }
    drop(ledger);
    let ledger = open(directory.path());
    assert!(send(&ledger, Principal::Owner, "0.41").await.is_err());
    // Without a budget nothing is kept.
    let id = ledger.budgets().await.unwrap()[0].budget.id.clone();
    ledger.remove_budget(&id).await.unwrap();
    ledger.clear().await.unwrap();
    let again = ledger
        .set_budget(budget(BudgetPeriod::Month, dollars("1")))
        .await
        .unwrap();
    assert_eq!(again[0].spent, "0.00");
}

#[tokio::test]
async fn budgets_that_cannot_be_read_stop_cloud_requests() {
    let directory = tempfile::tempdir().unwrap();
    drop(open(directory.path()));
    let file = rusqlite::Connection::open(directory.path().join(LEDGER_FILE)).unwrap();
    file.execute(
        "INSERT INTO settings (name, value) VALUES ('budgets', '[{\"period\": \"year\"}]')",
        [],
    )
    .unwrap();
    drop(file);
    let ledger = open(directory.path());
    let refusal = send(&ledger, Principal::Owner, "0").await.unwrap_err();
    assert_eq!(refusal.kind, SpendRefusalKind::Unavailable);
    assert!(ledger.budgets().await.is_err());
    let new = budget(BudgetPeriod::Day, dollars("1"));
    assert!(ledger.set_budget(new).await.is_err());
}

#[tokio::test]
async fn a_budget_says_what_it_covers_and_when_it_resets() {
    use chrono::{Local, TimeZone};
    let at = |day, hour| Local.with_ymd_and_hms(2026, 12, day, hour, 30, 0).unwrap();
    let since = at(3, 4).timestamp_millis();
    let around = |period: BudgetPeriod, now| {
        let (start, next) = period.around(now, since);
        let text = |time: chrono::DateTime<Local>| time.format("%m-%d %H:%M").to_string();
        (text(start), next.map(text))
    };
    // 2026-12-25 is a Friday.
    let now = at(25, 13);
    let next = |text: &str| Some(text.to_owned());
    assert_eq!(
        around(BudgetPeriod::Day, now),
        ("12-25 00:00".into(), next("12-26 00:00"))
    );
    assert_eq!(
        around(BudgetPeriod::Week, now),
        ("12-21 00:00".into(), next("12-28 00:00"))
    );
    assert_eq!(
        around(BudgetPeriod::Month, now),
        ("12-01 00:00".into(), next("01-01 00:00"))
    );
    assert_eq!(
        around(BudgetPeriod::RollingDays { days: 10 }, now),
        ("12-16 00:00".into(), next("12-26 00:00"))
    );
    assert_eq!(
        around(BudgetPeriod::None, now),
        ("12-03 04:30".into(), None)
    );

    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    let both = BudgetInput {
        principal: Some("owner".into()),
        user: Some("anna".into()),
        ..budget(BudgetPeriod::Day, dollars("1"))
    };
    let nobody = BudgetInput {
        principal: Some("somebody".into()),
        ..budget(BudgetPeriod::Day, dollars("1"))
    };
    for wrong in [
        both,
        nobody,
        budget(BudgetPeriod::Day, dollars("a lot")),
        budget(BudgetPeriod::RollingDays { days: 0 }, dollars("1")),
        BudgetInput {
            id: Some("gone".into()),
            ..budget(BudgetPeriod::Day, dollars("1"))
        },
    ] {
        let error = ledger.set_budget(wrong).await.unwrap_err();
        assert!(error.is_invalid(), "{error}");
    }
    assert_eq!(ledger.budgets().await.unwrap(), []);
}

#[tokio::test]
async fn deleting_records_keeps_the_spend_of_periods_that_began_the_same_day() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    let spend = |cost: &'static str| async {
        let record = send(&ledger, Principal::Owner, cost).await.unwrap();
        record.settle(used(cost));
        record.finish(Outcome::Completed, None);
        ledger.flush().await;
        // The next request, or budget, is of a later millisecond.
        std::thread::sleep(std::time::Duration::from_millis(3));
    };
    let set = |period| ledger.set_budget(budget(period, dollars("10")));
    spend("1").await;
    set(BudgetPeriod::Month).await.unwrap();
    set(BudgetPeriod::None).await.unwrap();
    spend("2").await;
    for _ in 0..2 {
        let budgets = ledger.budgets().await.unwrap();
        assert_eq!(budgets[0].spent, "3.00");
        assert_eq!(budgets[1].spent, "2.00");
        ledger.clear().await.unwrap();
    }
}

#[tokio::test]
async fn a_clock_that_was_set_back_gives_no_room() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    let set = budget(BudgetPeriod::None, dollars("1"));
    ledger.set_budget(set).await.unwrap();
    drop(ledger);
    let file = rusqlite::Connection::open(directory.path().join(LEDGER_FILE)).unwrap();
    let later = (chrono::Utc::now() + chrono::Duration::days(3)).to_rfc3339();
    file.execute(
        "UPDATE settings SET value = json_replace(value, '$[0].created_at', ?1)
         WHERE name = 'budgets'",
        [later],
    )
    .unwrap();
    drop(file);
    let ledger = open(directory.path());
    let first = send(&ledger, Principal::Owner, "0.90").await.unwrap();
    first.settle(used("0.90"));
    first.finish(Outcome::Completed, None);
    assert!(send(&ledger, Principal::Owner, "0.90").await.is_err());
    let budgets = ledger.budgets().await.unwrap();
    assert_eq!(budgets[0].spent, "0.90");
    // It counts from then on, also once the clock passes the old start.
    let start = chrono::DateTime::parse_from_rfc3339(&budgets[0].period_start).unwrap();
    assert!(start <= chrono::Utc::now());
    drop(ledger);
    let ledger = open(directory.path());
    let budgets = ledger.budgets().await.unwrap();
    assert_eq!(budgets[0].spent, "0.90");
    assert_eq!(budgets[0].period_start, start.to_rfc3339());
}

#[tokio::test]
async fn a_request_counts_from_when_it_is_sent() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    let waiting = request(&ledger, from(Principal::Owner));
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let set = budget(BudgetPeriod::None, dollars("1"));
    ledger.set_budget(set).await.unwrap();
    // It came before the budget was made.
    let caps = SpendCaps::default();
    waiting.reserve(bound("0.90"), caps, false).await.unwrap();
    assert!(send(&ledger, Principal::Owner, "0.90").await.is_err());
    waiting.settle(used("0.90"));
    waiting.finish(Outcome::Completed, None);
    for _ in 0..2 {
        assert_eq!(ledger.budgets().await.unwrap()[0].spent, "0.90");
        assert!(send(&ledger, Principal::Owner, "0.90").await.is_err());
        ledger.clear().await.unwrap();
    }
}

#[tokio::test]
async fn a_cost_in_another_unit_is_charged_as_reserved() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    let set = budget(BudgetPeriod::Month, dollars("1"));
    ledger.set_budget(set).await.unwrap();
    let record = send(&ledger, Principal::Owner, "0.90").await.unwrap();
    let Settlement::Used { cost, .. } = used("0.01") else {
        unreachable!()
    };
    record.settle(Settlement::Used {
        cost: RequestCost {
            unit: "EUR".into(),
            ..cost
        },
        tokens: None,
        images: None,
    });
    record.finish(Outcome::Completed, None);
    assert_eq!(ledger.budgets().await.unwrap()[0].spent, "0.90");
    assert!(send(&ledger, Principal::Owner, "0.90").await.is_err());
    // The report says what it did cost.
    let costs = totals(&ledger).await.known_cost;
    assert_eq!(
        costs.into_iter().collect::<Vec<_>>(),
        [("EUR".to_owned(), "0.01".to_owned())]
    );
    // Without a bound in dollars, a budget says that it cannot count it.
    let record = request(&ledger, from(Principal::Owner));
    ledger
        .remove_budget(&ledger.budgets().await.unwrap()[0].budget.id)
        .await
        .unwrap();
    record
        .reserve(unbounded("no price"), SpendCaps::default(), false)
        .await
        .unwrap();
    record.settle(Settlement::Used {
        cost: RequestCost {
            amount: Nanos::parse("3"),
            unit: "EUR".into(),
            source: CostSource::ProviderReported,
            prices: None,
        },
        tokens: None,
        images: None,
    });
    record.finish(Outcome::Completed, None);
    let set = budget(BudgetPeriod::Month, dollars("5"));
    let budgets = ledger.set_budget(set).await.unwrap();
    assert_eq!(
        (budgets[0].spent.as_str(), budgets[0].unknown_cost),
        ("0.90", 1)
    );
}

#[tokio::test]
async fn a_reservation_given_up_while_it_waits_holds_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    let set = budget(BudgetPeriod::None, dollars("1"));
    ledger.set_budget(set).await.unwrap();
    let record = request(&ledger, from(Principal::Owner));
    {
        let first = record.reserve(bound("0.90"), SpendCaps::default(), false);
        let second = record.reserve(bound("0.80"), SpendCaps::default(), false);
        // The second is refused while the first waits, which is given up.
        let (first, second) = (std::pin::pin!(first), std::pin::pin!(second));
        let waker = std::task::Waker::noop();
        let mut context = std::task::Context::from_waker(waker);
        let _ = first.poll(&mut context);
        let second = second.poll(&mut context);
        assert!(matches!(second, std::task::Poll::Ready(Err(_))));
    }
    let again = record.reserve(bound("0.10"), SpendCaps::default(), false);
    assert!(again.await.is_err());
    record.finish(Outcome::Cancelled, None);
    ledger.flush().await;
    let budgets = ledger.budgets().await.unwrap();
    assert_eq!(
        (budgets[0].spent.as_str(), budgets[0].reserved.as_str()),
        ("0.00", "0.00")
    );
}

#[tokio::test]
async fn clearing_works_with_any_number_of_budgets() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    let made = ledger
        .set_budget(budget(BudgetPeriod::None, dollars("1")))
        .await
        .unwrap();
    let record = send(&ledger, Principal::Owner, "0.40").await.unwrap();
    record.settle(used("0.40"));
    record.finish(Outcome::Completed, None);
    ledger.flush().await;
    drop(ledger);
    let begun = chrono::Utc::now() - chrono::Duration::hours(1);
    let many: Vec<_> = (0..3_000)
        .map(|at| {
            let mut budget = serde_json::to_value(&made[0].budget).unwrap();
            budget["id"] = format!("budget-{at}").into();
            budget["created_at"] = (begun + chrono::Duration::milliseconds(at))
                .to_rfc3339()
                .into();
            budget
        })
        .collect();
    let file = rusqlite::Connection::open(directory.path().join(LEDGER_FILE)).unwrap();
    let many = serde_json::Value::from(many).to_string();
    let changed = file.execute(
        "UPDATE settings SET value = ?1 WHERE name = 'budgets'",
        [many],
    );
    assert_eq!(changed.unwrap(), 1);
    drop(file);
    let ledger = open(directory.path());
    assert_eq!(ledger.clear().await.unwrap(), 1);
    let budgets = ledger.budgets().await.unwrap();
    assert!(budgets.iter().all(|budget| budget.spent == "0.40"));
}

#[tokio::test]
async fn an_absurd_count_does_not_stop_the_ledger() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    for period in [BudgetPeriod::Month, BudgetPeriod::None] {
        let set = budget(period, dollars("10"));
        ledger.set_budget(set).await.unwrap();
    }
    for tokens in [u64::MAX, i64::MAX as u64, i64::MAX as u64] {
        let record = request(&ledger, from(Principal::Owner));
        let most = UpperBound {
            tokens: Ok(tokens),
            images: Ok(tokens),
            ..bound("1")
        };
        let caps = SpendCaps::default();
        record.reserve(most, caps, false).await.unwrap();
        record.may_be_charged();
        let Settlement::Used { cost, .. } = used("1") else {
            unreachable!()
        };
        record.settle(Settlement::Used {
            cost,
            tokens: Some(tokens),
            images: Some(tokens),
        });
        record.finish(Outcome::Completed, None);
    }
    drop(ledger);
    let ledger = open(directory.path());
    let tokens = BudgetLimit::Tokens { amount: u64::MAX };
    let set = budget(BudgetPeriod::Month, tokens);
    let budgets = ledger.set_budget(set).await.unwrap();
    let all = (3 * charge::MOST_COUNTED).to_string();
    assert_eq!(
        (budgets[0].spent.as_str(), &budgets[2].spent),
        ("3.00", &all)
    );
    assert_eq!(ledger.clear().await.unwrap(), 3);
    drop(ledger);
    let ledger = open(directory.path());
    let budgets = ledger.budgets().await.unwrap();
    assert_eq!(
        (budgets[0].spent.as_str(), &budgets[2].spent),
        ("3.00", &all)
    );
}

#[tokio::test]
async fn a_cost_nothing_states_is_charged_as_reserved() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    let set = budget(BudgetPeriod::Month, dollars("1"));
    ledger.set_budget(set).await.unwrap();
    let record = send(&ledger, Principal::Owner, "0.90").await.unwrap();
    // It is held once.
    let again = record.reserve(bound("0.01"), SpendCaps::default(), false);
    assert_eq!(again.await.unwrap_err().kind, SpendRefusalKind::Unavailable);
    record.settle(Settlement::Used {
        cost: RequestCost {
            amount: None,
            unit: "USD".into(),
            source: CostSource::Unknown,
            prices: None,
        },
        tokens: Some(5),
        images: None,
    });
    record.finish(Outcome::Completed, None);
    assert!(send(&ledger, Principal::Owner, "0.90").await.is_err());
    let totals = totals(&ledger).await;
    assert_eq!((totals.unknown_cost, totals.cost.len()), (1, 0));
}

#[tokio::test]
async fn a_budget_covers_what_its_text_names_and_a_closed_ledger_says_so() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    let spaced = BudgetInput {
        provider: Some(" openai ".into()),
        ..budget(BudgetPeriod::Month, dollars("1"))
    };
    ledger.set_budget(spaced).await.unwrap();
    assert_eq!(ledger.budget_missing(&key('a'), None, "openai"), None);
    drop(ledger);
    let file = directory.path().join("file");
    std::fs::write(&file, "not a directory").unwrap();
    let closed = UsageLedger::open(&file);
    let reason = closed.budget_missing(&key('a'), None, "openai").unwrap();
    assert!(reason.contains("cannot be used"), "{reason}");
}

/// Whether waiting for running requests can help.
#[tokio::test]
async fn a_refusal_says_whether_only_running_requests_are_in_the_way() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    let limit = budget(BudgetPeriod::Day, dollars("1.00"));
    ledger.set_budget(limit).await.unwrap();
    let ask = async |record: &OpenRecord, cost: &str, caps: SpendCaps| {
        record.reserve(bound(cost), caps, false).await
    };
    let none = SpendCaps::default;
    let running = request(&ledger, from(Principal::Owner));
    ask(&running, "0.80", none()).await.unwrap();
    let mut spending = ledger.subscribe_spending();
    let next = request(&ledger, from(Principal::Owner));
    let refusal = ask(&next, "0.50", none()).await.unwrap_err();
    assert_eq!(refusal.kind, SpendRefusalKind::BudgetExceeded);
    assert!(refusal.only_held);
    // More than the whole budget never fits, and neither does what is over a
    // cap of its own, whatever else is held.
    assert!(!ask(&next, "1.50", none()).await.unwrap_err().only_held);
    let cap = SpendCaps {
        request: Some(usd("0.10")),
        ..none()
    };
    let both = ask(&next, "0.50", cap).await.unwrap_err();
    assert!(!both.only_held);
    assert_eq!(both.reason, refusal.reason, "the first one is told");
    // It is told when the money comes free, and can ask again.
    assert!(!spending.has_changed().unwrap());
    running.settle(used("0.10"));
    running.finish(Outcome::Completed, None);
    ledger.flush().await;
    assert!(spending.has_changed().unwrap());
    spending.mark_unchanged();
    ask(&next, "0.50", none()).await.unwrap();
    // What is spent does not come back.
    next.settle(used("0.50"));
    next.finish(Outcome::Completed, None);
    ledger.flush().await;
    let last = request(&ledger, from(Principal::Owner));
    assert!(!ask(&last, "0.50", none()).await.unwrap_err().only_held);
}
