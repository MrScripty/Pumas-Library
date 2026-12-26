//! What a connector's budget leaves it: spending, holding, resets, a restart,
//! a crash and a clock that is changed.

use super::*;
use crate::access::{ModelRef, Principal};
use chrono::{DateTime, Local, Months};
use std::path::Path;

fn shared() -> Principal {
    Principal::Plugin("community-tokens".into())
}

fn bound(cost: &str) -> UpperBound {
    UpperBound {
        cost: Ok(Nanos::parse(cost).unwrap()),
        currency: "USD".into(),
        tokens: Ok(1_000),
        images: Ok(0),
    }
}

fn budget(principal: Option<Principal>, provider: Option<&str>, limit: BudgetLimit) -> BudgetInput {
    BudgetInput {
        id: None,
        provider: provider.map(str::to_owned),
        principal: principal.map(|principal| principal.to_string()),
        user: None,
        period: BudgetPeriod::Month,
        limit,
    }
}

fn dollars(amount: &str) -> BudgetLimit {
    BudgetLimit::Usd {
        amount: amount.into(),
    }
}

async fn send(ledger: &UsageLedger, cost: &str) -> Result<OpenRecord, SpendRefusal> {
    let record = ledger.begin(RequestStart::new("connector", shared()));
    let model = ModelRef::Remote {
        provider: "openrouter".into(),
        model: "example/one".into(),
    };
    record.set_model(model, "openrouter");
    record
        .reserve(bound(cost), SpendCaps::default(), false)
        .await?;
    record.may_be_charged();
    Ok(record)
}

async fn room_at(ledger: &UsageLedger, cost: &str, at: DateTime<Local>) -> Result<(), Shortfall> {
    let caller = shared();
    let allowance = ledger.allowance_at(&caller, "openrouter", move || at);
    allowance.await.unwrap().room_for(&bound(cost))
}

async fn room(ledger: &UsageLedger, cost: &str) -> Result<(), Shortfall> {
    room_at(ledger, cost, Local::now()).await
}

fn used(cost: &str) -> Settlement {
    Settlement::Used {
        cost: RequestCost {
            amount: Nanos::parse(cost),
            unit: "USD".into(),
            source: CostSource::ProviderReported,
            prices: None,
        },
        tokens: Some(1),
        images: Some(0),
    }
}

async fn with_budget(directory: &Path, limit: &str) -> UsageLedger {
    let ledger = UsageLedger::open(directory);
    let input = budget(Some(shared()), None, dollars(limit));
    ledger.set_budget(input).await.unwrap();
    ledger
}

#[tokio::test]
async fn only_a_budget_in_money_for_the_connector_itself_lets_it_share() {
    for (principal, provider, limit, enough) in [
        (Some(shared()), None, dollars("5"), true),
        (Some(shared()), Some("openrouter"), dollars("5"), true),
        (Some(shared()), Some("anthropic"), dollars("5"), false),
        (None, None, dollars("5"), false),
        (Some(Principal::Owner), None, dollars("5"), false),
        (
            Some(shared()),
            None,
            BudgetLimit::Requests { amount: 5 },
            false,
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let ledger = UsageLedger::open(directory.path());
        assert!(ledger.own_budget_missing(&shared(), "openrouter").is_some());
        let input = budget(principal, provider, limit);
        let shown = format!("{input:?}");
        ledger.set_budget(input).await.unwrap();
        let missing = ledger.own_budget_missing(&shared(), "openrouter");
        assert_eq!(missing.is_none(), enough, "{shown}: {missing:?}");
    }
}

#[tokio::test]
async fn room_ends_with_what_is_spent_not_with_what_is_held() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = with_budget(directory.path(), "1").await;
    let mut changes = ledger.subscribe_spending();
    let first = send(&ledger, "0.60").await.unwrap();
    assert!(changes.has_changed().unwrap());
    // Another one does not fit now, and will when the first has ended.
    assert!(send(&ledger, "0.60").await.is_err());
    assert_eq!(room(&ledger, "0.60").await, Ok(()));
    changes.mark_unchanged();
    first.settle(used("0.50"));
    first.finish(Outcome::Completed, None);
    ledger.flush().await;
    assert!(changes.has_changed().unwrap());
    assert!(matches!(
        room(&ledger, "0.60").await,
        Err(Shortfall::Spent(reason)) if reason.contains("It resets at")
    ));
    assert_eq!(room(&ledger, "0.50").await, Ok(()));
    // Waiting does not help one that is larger than the whole budget.
    let never = room(&ledger, "1.50").await.unwrap_err();
    assert!(matches!(&never, Shortfall::Never(_)), "{never:?}");
    assert!(never.reason().contains("up to $1.50"), "{never:?}");
    // Nor one whose cost has no bound.
    let unknown = UpperBound {
        cost: Err("no price".into()),
        ..bound("0")
    };
    let allowance = ledger.allowance(&shared(), "openrouter").await.unwrap();
    assert!(matches!(
        allowance.room_for(&unknown),
        Err(Shortfall::Never(reason)) if reason.contains("no price")
    ));
}

#[tokio::test]
async fn every_budget_that_covers_the_connector_has_to_have_room() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = with_budget(directory.path(), "10").await;
    let everyone = budget(None, None, dollars("0.40"));
    ledger.set_budget(everyone).await.unwrap();
    assert!(matches!(
        room(&ledger, "0.50").await,
        Err(Shortfall::Never(_))
    ));
    assert_eq!(room(&ledger, "0.40").await, Ok(()));
}

#[tokio::test]
async fn room_comes_back_when_the_budget_resets() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = with_budget(directory.path(), "1").await;
    let record = send(&ledger, "0.90").await.unwrap();
    record.settle(used("0.90"));
    record.finish(Outcome::Completed, None);
    ledger.flush().await;
    let now = Local::now();
    assert!(room_at(&ledger, "0.50", now).await.is_err());
    let next_month = now.checked_add_months(Months::new(1)).unwrap();
    assert_eq!(room_at(&ledger, "0.50", next_month).await, Ok(()));
    // The clock goes back to before the budget was made: what was spent
    // since then still counts.
    assert!(room_at(&ledger, "0.50", now).await.is_err());
    let last_month = now.checked_sub_months(Months::new(1)).unwrap();
    assert!(room_at(&ledger, "0.50", last_month).await.is_err());
}

#[tokio::test]
async fn what_a_crash_left_open_stays_spent_after_the_restart() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = with_budget(directory.path(), "1").await;
    let record = send(&ledger, "0.80").await.unwrap();
    // The process ends here: the record never does.
    std::mem::forget(record);
    ledger.flush().await;
    let copy = tempfile::tempdir().unwrap();
    for entry in std::fs::read_dir(directory.path()).unwrap() {
        let entry = entry.unwrap();
        std::fs::copy(entry.path(), copy.path().join(entry.file_name())).unwrap();
    }
    let after = UsageLedger::open(copy.path());
    assert_eq!(after.own_budget_missing(&shared(), "openrouter"), None);
    assert!(matches!(
        room(&after, "0.50").await,
        Err(Shortfall::Spent(_))
    ));
    assert!(send(&after, "0.50").await.is_err());
    assert_eq!(room(&after, "0.20").await, Ok(()));
}

#[tokio::test]
async fn a_lowered_budget_is_overdrawn_by_what_is_held() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = with_budget(directory.path(), "1").await;
    let _running = send(&ledger, "0.80").await.unwrap();
    let overdrawn = async || {
        let allowance = ledger.allowance(&shared(), "openrouter").await.unwrap();
        allowance.is_overdrawn()
    };
    assert!(!overdrawn().await);
    let id = ledger.budgets().await.unwrap()[0].budget.id.clone();
    let lower = BudgetInput {
        id: Some(id),
        ..budget(Some(shared()), None, dollars("0.50"))
    };
    ledger.set_budget(lower).await.unwrap();
    assert!(overdrawn().await);
}
