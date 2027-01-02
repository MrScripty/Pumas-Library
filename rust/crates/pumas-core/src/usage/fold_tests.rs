//! Old records are made into daily totals without any answer changing.

use super::*;
use crate::access::{ModelRef, Principal};
use crate::remote_providers::pricing::PriceOrigin;
use rusqlite::Connection;
use std::path::Path;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

fn open(directory: &Path) -> UsageLedger {
    let ledger = UsageLedger::open(directory);
    assert_eq!(ledger.unavailable(), None);
    ledger
}

fn file(directory: &Path) -> Connection {
    Connection::open(directory.join(LEDGER_FILE)).unwrap()
}

fn rows(directory: &Path) -> i64 {
    file(directory)
        .query_row("SELECT COUNT(*) FROM requests", [], |row| row.get(0))
        .unwrap()
}

fn later(days: i64) -> chrono::DateTime<chrono::Local> {
    chrono::Local::now() + chrono::Duration::days(days)
}

fn remote(ledger: &UsageLedger, start: RequestStart) -> OpenRecord {
    let record = ledger.begin(start);
    let model = ModelRef::Remote {
        provider: "openai".into(),
        model: "small".into(),
    };
    record.set_model(model, "openai");
    record.set_operation("chat");
    record.set_provider_request_id("req_0123456789abcdef0123456789abcdef");
    record
}

async fn reserve(record: &OpenRecord, cost: &str) {
    let bound = UpperBound {
        cost: Ok(Nanos::parse(cost).unwrap()),
        currency: "USD".into(),
        tokens: Ok(1_000),
        images: Ok(0),
    };
    record
        .reserve(bound, SpendCaps::default(), false)
        .await
        .unwrap();
    record.may_be_charged();
    record.started();
}

fn used(cost: Option<&str>, source: CostSource) -> Settlement {
    Settlement::Used {
        cost: RequestCost {
            amount: cost.map(|cost| Nanos::parse(cost).unwrap()),
            unit: "USD".into(),
            source,
            prices: (source == CostSource::Computed).then(|| PriceBasis {
                origin: PriceOrigin::PriceList,
                observed_at: "2026-12-25T00:00:00Z".into(),
            }),
        },
        tokens: Some(30),
        images: None,
    }
}

/// One request of each kind that something tells apart.
async fn one_of_each(ledger: &UsageLedger) {
    let key: Principal = "endpoint_key:0123456789abcdef".parse().unwrap();
    for (principal, app, group) in [
        (Principal::Owner, None, None),
        (key.clone(), Some("notes"), Some("night")),
        (key.clone(), Some("notes"), Some("day")),
        (key, None, Some("day")),
    ] {
        let start = || RequestStart {
            user: (principal != Principal::Owner).then(|| "Ada".to_owned()),
            app: app.and_then(Label::parse),
            group: group.and_then(Label::parse),
            ..RequestStart::new("/v1/chat/completions", principal.clone())
        };
        for settlement in [
            Some(used(Some("0.25"), CostSource::Computed)),
            Some(used(Some("0.10"), CostSource::ProviderReported)),
            // More than was reserved.
            Some(used(Some("3"), CostSource::ProviderReported)),
            Some(used(None, CostSource::Unknown)),
            Some(Settlement::Released {
                refused_with: Some(503),
            }),
            // It broke off.
            None,
        ] {
            let record = remote(ledger, start());
            reserve(&record, "1").await;
            let outcome = match &settlement {
                Some(Settlement::Used { .. }) => {
                    record.report_usage(UsageUnit::InputTokens, 10.0);
                    record.report_usage(UsageUnit::OutputTokens, 20.0);
                    Outcome::Completed
                }
                Some(Settlement::Released { .. }) => Outcome::Failed,
                None => Outcome::Unknown,
            };
            if let Some(settlement) = settlement {
                record.settle(settlement);
            }
            record.finish(outcome, None);
        }
        let local = ledger.begin(start());
        local.set_model(ModelRef::local("llm/acme/writer").unwrap(), "llama_cpp");
        local.set_operation("chat");
        local.started();
        local.finish(Outcome::Completed, None);
        ledger
            .begin(start())
            .finish(Outcome::Refused, Some("access_denied"));
    }
    let connector = RequestStart {
        connector: Some(ConnectorScope {
            enrolment: "enrolment".into(),
            session: "session".into(),
        }),
        ..RequestStart::new("connector", Principal::plugin("sharing").unwrap())
    };
    let shared = ledger.begin(connector.clone());
    shared.set_model(ModelRef::local("llm/acme/writer").unwrap(), "llama_cpp");
    shared.set_operation("chat");
    shared.report_usage(UsageUnit::InputTokens, 5.0);
    shared.finish(Outcome::Completed, None);
    for asked_for in [AskedFor::Image, AskedFor::MoreThinking] {
        let refused = ledger.begin(connector.clone());
        refused.set_asked_for(asked_for);
        refused.finish(Outcome::Refused, Some("field_not_allowed"));
    }
}

/// Everything anyone can ask of the ledger, with or without apps and groups.
async fn answers(ledger: &UsageLedger, labels: bool) -> Vec<String> {
    let mut answers = Vec::new();
    let by = [
        GroupBy::Principal,
        GroupBy::User,
        GroupBy::Provider,
        GroupBy::Model,
        GroupBy::Operation,
        GroupBy::Day,
    ];
    let labelled = [GroupBy::App, GroupBy::Group];
    let mut groupings: Vec<Vec<GroupBy>> = by.iter().map(|by| vec![*by]).collect();
    groupings.push(by.to_vec());
    groupings.push(vec![]);
    if labels {
        groupings.push(labelled.to_vec());
        groupings.push(by.into_iter().chain(labelled).collect());
    }
    let mut filters = vec![UsageFilter::default()];
    for outcome in Outcome::ALL {
        filters.push(UsageFilter {
            outcome: Some(outcome),
            ..UsageFilter::default()
        });
    }
    for group_by in groupings {
        for filter in &filters {
            let query = UsageReportQuery {
                group_by: group_by.clone(),
                filter: filter.clone(),
                ..Default::default()
            };
            answers.push(format!("{:?}", ledger.report(query).await.unwrap()));
        }
    }
    answers.push(format!("{:?}", ledger.enrolment_totals("enrolment").await));
    answers.push(format!("{:?}", ledger.session_totals("session").await));
    answers.push(format!("{:?}", ledger.budgets().await));
    answers
}

/// Repeat every record `times`, spread over `days` days that end now.
fn repeat(directory: &Path, times: i64, days: i64) {
    let connection = file(directory);
    connection
        .execute_batch("PRAGMA foreign_keys = OFF; BEGIN;")
        .unwrap();
    let step = 1_000_000_000;
    let back = format!("(({days} * {DAY_MS} / {times}) * n)");
    let copies = format!(
        "WITH RECURSIVE c(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM c WHERE n < {times})"
    );
    connection
        .execute_batch(&format!(
            "CREATE TEMP TABLE kinds AS SELECT * FROM requests;
             CREATE TEMP TABLE figures AS SELECT * FROM usage;
             {copies} INSERT INTO requests
             SELECT id - n * {step}, started_ms - {back}, ended_ms - {back}, calls, route,
                    principal, user_label, app_label, group_label, connector_enrolment,
                    connector_session, model, execution_location, provider,
                    provider_request_id, operation, outcome, code, details
             FROM temp.kinds, c;
             {copies} INSERT INTO usage
             SELECT request - n * {step}, unit, amount FROM temp.figures, c;
             COMMIT;"
        ))
        .unwrap();
}

fn budget(period: BudgetPeriod) -> BudgetInput {
    BudgetInput {
        id: None,
        provider: None,
        principal: None,
        user: None,
        period,
        limit: BudgetLimit::Usd {
            amount: "1000000".into(),
        },
    }
}

#[tokio::test]
async fn old_records_become_daily_totals_and_every_answer_stays_the_same() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    // From long ago, and from the middle of a day.
    ledger.set_budget(budget(BudgetPeriod::None)).await.unwrap();
    ledger
        .set_budget(budget(BudgetPeriod::RollingDays { days: 90 }))
        .await
        .unwrap();
    one_of_each(&ledger).await;
    ledger.flush().await;
    drop(ledger);
    repeat(directory.path(), 40, 4);
    let connection = file(directory.path());
    let middle: i64 = connection
        .query_row(
            "SELECT started_ms FROM requests ORDER BY started_ms LIMIT 1 OFFSET 700",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let time = chrono::DateTime::from_timestamp_millis(middle).unwrap();
    connection
        .execute(
            "UPDATE settings SET value = json_set(value, '$[0].created_at', ?1)
             WHERE name = 'budgets'",
            [time.to_rfc3339()],
        )
        .unwrap();
    drop(connection);

    let ledger = open(directory.path());
    let before = answers(&ledger, true).await;
    let spent = ledger.budgets().await.unwrap()[0].spent.clone();
    let all = ledger.budgets().await.unwrap()[1].spent.clone();
    assert!(spent.parse::<f64>().unwrap() < all.parse::<f64>().unwrap());
    let records = rows(directory.path());
    assert_eq!(records, 35 * 41);

    // Nothing is old yet.
    ledger.tidy_as_at(later(30)).await;
    assert_eq!(rows(directory.path()), records);

    ledger.tidy_as_at(later(36)).await;
    let folded = rows(directory.path());
    // Five or six days, one of them in two parts.
    assert!(folded <= 7 * 35, "{folded}");
    assert_eq!(answers(&ledger, true).await, before);
    // Also when no sum is remembered, and folding it all again changes nothing.
    drop(ledger);
    let ledger = open(directory.path());
    assert_eq!(answers(&ledger, true).await, before);
    ledger.tidy_as_at(later(60)).await;
    assert_eq!(rows(directory.path()), folded);
    assert_eq!(answers(&ledger, true).await, before);

    // A year later only the apps and groups go.
    let unlabelled = answers(&ledger, false).await;
    ledger.tidy_as_at(later(401)).await;
    assert!(rows(directory.path()) < folded);
    drop(ledger);
    let ledger = open(directory.path());
    assert_eq!(answers(&ledger, false).await, unlabelled);
    let by_app = UsageReportQuery {
        group_by: vec![GroupBy::App, GroupBy::Group],
        ..Default::default()
    };
    let report = ledger.report(by_app).await.unwrap();
    assert_eq!(report.rows.len(), 1);
    assert_eq!(report.rows[0].totals, report.totals);
    // What the provider refused can still be found to compare with its bill.
    let refused: i64 = file(directory.path())
        .query_row(
            "SELECT SUM(calls) FROM requests WHERE details ->> 'refused_with' = 503",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(refused, 4 * 41);
    // All of it can still be deleted, and is counted by request.
    let requests = report.totals.requests;
    assert_eq!(ledger.clear().await.unwrap(), requests);
}

fn edit(directory: &Path, sql: &str) -> usize {
    file(directory).execute(sql, []).unwrap()
}

#[tokio::test]
async fn a_busy_day_is_folded_in_steps() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    ledger.set_budget(budget(BudgetPeriod::None)).await.unwrap();
    one_of_each(&ledger).await;
    ledger.flush().await;
    drop(ledger);
    repeat(directory.path(), 150, 1);
    let ledger = open(directory.path());
    let before = answers(&ledger, true).await;
    ledger.tidy_as_at(later(36)).await;
    // Two days, or three where a clock changed.
    assert!(rows(directory.path()) <= 3 * 35);
    drop(ledger);
    let ledger = open(directory.path());
    assert_eq!(answers(&ledger, true).await, before);
}

#[tokio::test]
async fn what_is_not_known_stays_not_known() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    ledger.set_budget(budget(BudgetPeriod::None)).await.unwrap();
    for (amount, unit) in [
        ("0.25", "USD"),
        ("99999999999", "USD"),
        // Nothing is known to be nothing in any currency.
        ("0", "EUR"),
        ("0.25", "EUR"),
    ] {
        let record = remote(&ledger, RequestStart::new("rpc", Principal::Owner));
        let bound = UpperBound {
            cost: Err("it is not known".into()),
            currency: unit.into(),
            tokens: Ok(1_000),
            images: Ok(0),
        };
        let caps = SpendCaps::default();
        // No budget in money may stand in the way.
        if unit == "USD" {
            reserve(&record, "1").await;
        } else {
            let known = UpperBound {
                cost: Ok(Nanos::ZERO),
                ..bound
            };
            record.reserve(known, caps, false).await.unwrap();
            record.may_be_charged();
        }
        record.settle(Settlement::Used {
            cost: RequestCost {
                amount: Nanos::parse(amount),
                unit: unit.into(),
                source: CostSource::ProviderReported,
                prices: None,
            },
            tokens: Some(30),
            images: None,
        });
        record.finish(Outcome::Completed, None);
    }
    let before = answers(&ledger, true).await;
    ledger.tidy_as_at(later(36)).await;
    drop(ledger);
    let ledger = open(directory.path());
    assert_eq!(answers(&ledger, true).await, before);
}

#[tokio::test]
async fn figures_too_large_to_add_up_do_not_stop_the_rest() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    for cost in ["9000000000", "0.10"].repeat(6) {
        let record = remote(&ledger, RequestStart::new("rpc", Principal::Owner));
        reserve(&record, "1").await;
        let Settlement::Used { cost, .. } = used(Some(cost), CostSource::ProviderReported) else {
            unreachable!()
        };
        record.settle(Settlement::Used {
            cost,
            tokens: Some(9_200_000_000_000_000_000),
            images: Some(u64::MAX),
        });
        record.finish(Outcome::Completed, None);
    }
    ledger.flush().await;
    drop(ledger);
    let ledger = open(directory.path());
    let before = answers(&ledger, true).await;
    ledger.tidy_as_at(later(36)).await;
    // Costs that no request has are not known.
    assert_eq!(rows(directory.path()), 2);
    assert_eq!(answers(&ledger, true).await, before);
    drop(ledger);

    // What a record holds all the same is added up as far as it can be.
    repeat(directory.path(), 9, 1);
    edit(
        directory.path(),
        "DELETE FROM settings WHERE name = 'daily_totals_to'",
    );
    for (cost, which) in [("5000000000000000000", 0), ("3000000000000000000", 1)] {
        edit(
            directory.path(),
            &format!(
                "UPDATE requests SET details = json_set(details, '$.charged.cost', {cost})
                 WHERE id % 1000000000 =
                       (SELECT id % 1000000000 FROM requests ORDER BY id DESC LIMIT 1 OFFSET {which})"
            ),
        );
    }
    let ledger = open(directory.path());
    let before = answers(&ledger, true).await;
    let records = rows(directory.path());
    ledger.tidy_as_at(later(37)).await;
    assert!(rows(directory.path()) < records);
    drop(ledger);
    let ledger = open(directory.path());
    assert_eq!(answers(&ledger, true).await, before);
}

#[tokio::test]
async fn a_new_app_for_each_request_makes_no_more_rows_in_the_end() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    ledger
        .begin(RequestStart::new("rpc", Principal::Owner))
        .finish(Outcome::Completed, None);
    ledger.flush().await;
    drop(ledger);
    repeat(directory.path(), 4_000, 1);
    edit(directory.path(), "UPDATE requests SET app_label = id");
    let ledger = open(directory.path());
    ledger.tidy_as_at(later(36)).await;
    assert_eq!(rows(directory.path()), 4_001);
    ledger.tidy_as_at(later(401)).await;
    assert!(rows(directory.path()) <= 3);
    let report = ledger.report(UsageReportQuery::default()).await.unwrap();
    assert_eq!(report.totals.requests, 4_001);
}

#[tokio::test]
async fn what_callers_reserve_makes_no_more_rows() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    let day = BudgetInput {
        limit: BudgetLimit::Requests { amount: 100 },
        ..budget(BudgetPeriod::Day)
    };
    ledger.set_budget(day).await.unwrap();
    for number in 0..40 {
        // More than a sum can hold, and less.
        for cost in ["5000000000", "900000"] {
            let record = remote(&ledger, RequestStart::new("chat", Principal::Owner));
            reserve(&record, cost).await;
            if number % 2 == 0 {
                record.settle(Settlement::Released { refused_with: None });
            }
            record.finish(Outcome::Failed, None);
        }
    }
    // A budget in dollars has no room for such a request.
    ledger.set_budget(budget(BudgetPeriod::None)).await.unwrap();
    let record = remote(&ledger, RequestStart::new("chat", Principal::Owner));
    let bound = UpperBound {
        cost: Ok(Nanos::parse("5000000000").unwrap()),
        currency: "USD".into(),
        tokens: Ok(1_000),
        images: Ok(0),
    };
    let refusal = record.reserve(bound, SpendCaps::default(), false).await;
    let reason = refusal.unwrap_err().reason;
    assert!(reason.contains("any request can cost"), "{reason}");
    record.finish(Outcome::Refused, None);
    ledger.tidy_as_at(later(402)).await;
    let rows = rows(directory.path());
    // Released, unsettled with and without a bound, and the refusal.
    assert!(rows <= 2 * 4, "{rows}");
    let report = ledger.report(UsageReportQuery::default()).await.unwrap();
    assert_eq!(report.totals.requests, 81);
}

#[tokio::test]
async fn a_clock_that_is_behind_does_not_change_what_a_budget_counts() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    let record = remote(&ledger, RequestStart::new("chat", Principal::Owner));
    reserve(&record, "5").await;
    record.finish(Outcome::Completed, None);
    ledger.flush().await;
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let set = ledger.set_budget(budget(BudgetPeriod::None)).await.unwrap();
    assert_eq!(set[0].spent, "0.00");
    ledger.tidy_as_at(later(-365)).await;
    assert_eq!(ledger.budgets().await.unwrap()[0].spent, "0.00");
}

#[tokio::test]
async fn a_budget_made_by_a_clock_that_was_ahead_stops_no_tidying() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    ledger.set_budget(budget(BudgetPeriod::None)).await.unwrap();
    one_of_each(&ledger).await;
    ledger.flush().await;
    drop(ledger);
    repeat(directory.path(), 10, 4);
    // The settings move its start, so it is put there each time.
    let made_in_five_years = || {
        let then = later(5 * 365).to_rfc3339();
        edit(
            directory.path(),
            &format!(
                "UPDATE settings SET value = json_replace(value, '$[0].created_at', '{then}')
                 WHERE name = 'budgets'"
            ),
        );
    };
    made_in_five_years();
    let records = rows(directory.path());
    let ledger = open(directory.path());
    ledger.tidy_as_at(later(50)).await;
    assert!(rows(directory.path()) < records / 2);

    let month = UsageSettings {
        retention_days: Some(30),
    };
    ledger.set_settings(month).await.unwrap();
    drop(ledger);
    made_in_five_years();
    let shift = 90 * DAY_MS;
    let old = "UPDATE requests SET started_ms = started_ms - ?1, ended_ms = ended_ms - ?1";
    file(directory.path()).execute(old, [shift]).unwrap();
    assert!(rows(directory.path()) > 0);
    let ledger = open(directory.path());
    ledger.tidy_as_at(later(0)).await;
    assert_eq!(rows(directory.path()), 0);
}

#[tokio::test]
async fn a_clock_that_was_wrong_makes_nothing_old_and_stops_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    ledger.set_budget(budget(BudgetPeriod::None)).await.unwrap();
    one_of_each(&ledger).await;
    ledger.flush().await;
    drop(ledger);
    repeat(directory.path(), 10, 4);
    // As if the clock were five years ahead.
    let years = 5 * 365 * DAY_MS;
    edit(
        directory.path(),
        &format!(
            "UPDATE requests SET started_ms = started_ms - {years}, ended_ms = ended_ms - {years}"
        ),
    );
    let records = rows(directory.path());
    // Tidying comes first.
    let ledger = open(directory.path());
    ledger.flush().await;
    assert_eq!(rows(directory.path()), records);
    // How far it got then is of no use now.
    edit(
        directory.path(),
        "INSERT INTO settings (name, value) VALUES ('daily_totals_to', '99999999999999')",
    );
    ledger.tidy_as_at(later(0)).await;
    assert!(rows(directory.path()) < records / 2);
}

#[tokio::test]
async fn the_space_of_folded_records_goes_back_to_the_disk() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    ledger.set_budget(budget(BudgetPeriod::None)).await.unwrap();
    one_of_each(&ledger).await;
    ledger.flush().await;
    repeat(directory.path(), 1_000, 10);
    drop(ledger);
    let size = || {
        std::fs::metadata(directory.path().join(LEDGER_FILE))
            .unwrap()
            .len()
    };
    let before = size();
    assert!(before > 8 * 1024 * 1024, "{before}");
    let ledger = open(directory.path());
    ledger.tidy_as_at(later(50)).await;
    assert!(size() < before / 20, "{before} -> {}", size());
}

/// The figures in the ledger's documentation. Run it with `--ignored
/// --nocapture`.
#[tokio::test]
#[ignore = "writes a million records to measure them"]
async fn how_large_a_million_requests_are() {
    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    ledger.set_budget(budget(BudgetPeriod::None)).await.unwrap();
    one_of_each(&ledger).await;
    ledger.flush().await;
    drop(ledger);
    repeat(directory.path(), 1_000_000 / 35, 365);
    let connection = file(directory.path());
    connection
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
        .unwrap();
    drop(connection);
    let size = || {
        std::fs::metadata(directory.path().join(LEDGER_FILE))
            .unwrap()
            .len()
    };
    let (records, before) = (rows(directory.path()), size());
    println!(
        "{records} records: {before} bytes, {} for each",
        before / records as u64
    );
    let ledger = open(directory.path());
    for (days, what) in [
        (0, "with the last 35 days one by one"),
        (36, "all in daily totals"),
        (401, "without apps and groups"),
    ] {
        let started = std::time::Instant::now();
        let step = ledger.tidy_as_at(later(days)).await;
        println!(
            "{what}: {} rows, {} bytes, after {:?}, longest step {step:?}",
            rows(directory.path()),
            size(),
            started.elapsed()
        );
    }

    let directory = tempfile::tempdir().unwrap();
    let ledger = open(directory.path());
    ledger.set_budget(budget(BudgetPeriod::None)).await.unwrap();
    one_of_each(&ledger).await;
    ledger.flush().await;
    drop(ledger);
    repeat(directory.path(), 100_000 / 35, 1);
    let ledger = open(directory.path());
    let started = std::time::Instant::now();
    let step = ledger.tidy_as_at(later(36)).await;
    println!(
        "100,000 of one day: {} rows, after {:?}, longest step {step:?}",
        rows(directory.path()),
        started.elapsed()
    );
}
