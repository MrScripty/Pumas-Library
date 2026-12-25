use super::*;
use crate::access::{ModelRef, Principal};

fn ledger() -> (tempfile::TempDir, UsageLedger) {
    let directory = tempfile::tempdir().unwrap();
    let ledger = UsageLedger::open(directory.path());
    assert_eq!(ledger.unavailable(), None);
    (directory, ledger)
}

fn finished(ledger: &UsageLedger, start: RequestStart, outcome: Outcome, code: Option<&str>) {
    let record = ledger.begin(start);
    record.set_model(ModelRef::local("llm/acme/writer").unwrap(), "llama_cpp");
    record.set_operation("chat");
    if outcome != Outcome::Refused {
        record.started();
    }
    if outcome == Outcome::Completed {
        record.report_usage(UsageUnit::InputTokens, 7.0);
        record.report_usage(UsageUnit::OutputTokens, 3.0);
    }
    record.finish(outcome, code);
}

fn grouped(by: &[GroupBy]) -> UsageReportQuery {
    UsageReportQuery {
        group_by: by.to_vec(),
        ..Default::default()
    }
}

#[tokio::test]
async fn each_way_a_request_ends_is_reported_once() {
    let (_directory, ledger) = ledger();
    let start = || RequestStart::new("/v1/chat/completions", Principal::Owner);
    finished(&ledger, start(), Outcome::Completed, None);
    finished(&ledger, start(), Outcome::Completed, None);
    finished(&ledger, start(), Outcome::Failed, Some("operation_failed"));
    finished(&ledger, start(), Outcome::Unknown, None);
    finished(&ledger, start(), Outcome::Refused, Some("access_denied"));
    // Its caller left: the record is dropped, not finished.
    let left = ledger.begin(start());
    left.started();
    drop(left);

    let report = ledger.report(grouped(&[GroupBy::Principal])).await.unwrap();
    assert_eq!(report.rows.len(), 1);
    assert_eq!(report.rows[0].key["principal"].as_deref(), Some("owner"));
    let totals = &report.rows[0].totals;
    assert_eq!(*totals, report.totals);
    assert_eq!(totals.requests, 6);
    assert_eq!(
        totals.outcomes,
        [
            (Outcome::Completed, 2),
            (Outcome::Failed, 1),
            (Outcome::Cancelled, 1),
            (Outcome::Refused, 1),
            (Outcome::Unknown, 1),
        ]
        .into()
    );
    assert_eq!(totals.refusals, [("access_denied".to_owned(), 1)].into());
    assert_eq!(
        totals.usage,
        [
            (UsageUnit::InputTokens, 14.0),
            (UsageUnit::OutputTokens, 6.0)
        ]
        .into()
    );
    // Failed, unknown and cancelled ran without saying what they used.
    assert_eq!(totals.without_usage, 3);
}

#[tokio::test]
async fn a_finish_counts_once_and_the_last_figure_of_a_unit_wins() {
    let (_directory, ledger) = ledger();
    let record = ledger.begin(RequestStart::new("rpc", Principal::Owner));
    record.report_usage(UsageUnit::OutputTokens, 1.0);
    record.report_usage(UsageUnit::OutputTokens, 5.0);
    record.report_usage(UsageUnit::InputTokens, f64::NAN);
    record.report_usage(UsageUnit::Images, -1.0);
    record.finish(Outcome::Completed, None);
    record.finish(Outcome::Failed, Some("later"));
    drop(record);
    let report = ledger.report(grouped(&[])).await.unwrap();
    assert!(report.rows.is_empty());
    assert_eq!(report.totals.requests, 1);
    assert_eq!(report.totals.outcomes, [(Outcome::Completed, 1)].into());
    assert_eq!(report.totals.usage, [(UsageUnit::OutputTokens, 5.0)].into());
}

#[tokio::test]
async fn reports_group_and_filter_by_who_and_what() {
    let (_directory, ledger) = ledger();
    let key: Principal = "endpoint_key:0123456789abcdef".parse().unwrap();
    let keyed = |app: &str| RequestStart {
        user: Some("Ada".into()),
        app: Label::parse(app),
        group: Label::parse("night batch"),
        ..RequestStart::new("/v1/embeddings", key.clone())
    };
    finished(&ledger, keyed("notes"), Outcome::Completed, None);
    finished(&ledger, keyed("mail"), Outcome::Completed, None);
    finished(
        &ledger,
        RequestStart::new("rpc", Principal::Owner),
        Outcome::Completed,
        None,
    );
    let remote = ledger.begin(RequestStart::new("rpc", Principal::Owner));
    remote.set_model("lab:big-1".parse().unwrap(), "lab");
    remote.set_provider_request_id("req-1");
    remote.finish(Outcome::Unknown, None);

    let report = ledger
        .report(grouped(&[GroupBy::User, GroupBy::App, GroupBy::App]))
        .await
        .unwrap();
    let rows: Vec<_> = report
        .rows
        .iter()
        .map(|row| {
            (
                row.key["user"].as_deref(),
                row.key["app"].as_deref(),
                row.totals.requests,
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            (None, None, 2),
            (Some("Ada"), Some("mail"), 1),
            (Some("Ada"), Some("notes"), 1)
        ]
    );

    for (filter, expected) in [
        (
            UsageFilter {
                principal: Some(key.to_string()),
                app: Some("mail".into()),
                ..Default::default()
            },
            1,
        ),
        (
            UsageFilter {
                group: Some("night batch".into()),
                ..Default::default()
            },
            2,
        ),
        (
            UsageFilter {
                model: Some("lab:big-1".into()),
                provider: Some("lab".into()),
                outcome: Some(Outcome::Unknown),
                execution_location: Some(crate::access::ExecutionLocation::Remote),
                ..Default::default()
            },
            1,
        ),
        (
            UsageFilter {
                // A filter is a value, never part of the question.
                operation: Some("chat' OR '1'='1".into()),
                ..Default::default()
            },
            0,
        ),
    ] {
        let report = ledger
            .report(UsageReportQuery {
                filter: filter.clone(),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(report.totals.requests, expected, "{filter:?}");
    }

    let tomorrow = (chrono::Utc::now() + chrono::Duration::days(1)).to_rfc3339();
    let period = |from: Option<String>, to: Option<String>| UsageReportQuery {
        from,
        to,
        group_by: vec![GroupBy::Day],
        ..Default::default()
    };
    let until = ledger
        .report(period(None, Some(tomorrow.clone())))
        .await
        .unwrap();
    assert_eq!(until.totals.requests, 4);
    let day = until.rows[0].key["day"].as_deref().unwrap();
    assert_eq!(day.len(), "2026-12-25".len(), "{day}");
    let after = ledger.report(period(Some(tomorrow), None)).await.unwrap();
    assert_eq!(after.totals.requests, 0);
    assert!(after.oldest.is_some());
    let wrong = ledger
        .report(period(Some("yesterday".into()), None))
        .await
        .unwrap_err();
    assert!(wrong.is_invalid());
    assert!(wrong.to_string().contains("RFC 3339"), "{wrong}");
}

#[tokio::test]
async fn a_request_running_when_pumas_is_killed_is_unknown_and_not_lost() {
    let (directory, ledger) = ledger();
    let record = ledger.begin(RequestStart::new("rpc", Principal::Owner));
    record.started();
    // While it runs it is in the file and in no report.
    assert_eq!(
        ledger.report(grouped(&[])).await.unwrap().totals.requests,
        0
    );
    // Killed: nothing finishes the record.
    std::mem::forget(record);
    let ledger = UsageLedger::open(directory.path());
    let totals = ledger.report(grouped(&[])).await.unwrap().totals;
    assert_eq!(totals.outcomes, [(Outcome::Unknown, 1)].into());
}

#[tokio::test]
async fn records_are_kept_until_the_owner_sets_a_retention_or_clears_them() {
    let (directory, ledger) = ledger();
    let old = CarriedOver {
        start: RequestStart::new("connector", Principal::plugin("sharing").unwrap()),
        since: "2020-01-01T00:00:00Z".into(),
        calls: vec![("chat".into(), Outcome::Completed, None, 5)],
        usage: [(UsageUnit::InputTokens, 50.0)].into(),
    };
    assert!(ledger.carry_over("sharing", old).await.unwrap());
    finished(
        &ledger,
        RequestStart::new("rpc", Principal::Owner),
        Outcome::Completed,
        None,
    );
    drop(ledger);
    let ledger = reopened(directory.path()).await;
    assert_eq!(ledger.settings().await.unwrap().retention_days, None);
    let report = ledger.report(grouped(&[])).await.unwrap();
    assert_eq!(report.totals.requests, 6);
    assert!(report.oldest.unwrap().starts_with("2020-01-01"));

    let zero = UsageSettings {
        retention_days: Some(0),
    };
    assert!(ledger.set_settings(zero).await.unwrap_err().is_invalid());
    let month = UsageSettings {
        retention_days: Some(30),
    };
    ledger.set_settings(month).await.unwrap();
    assert_eq!(ledger.settings().await.unwrap(), month);
    assert_eq!(
        ledger.report(grouped(&[])).await.unwrap().totals.requests,
        1
    );
    ledger.set_settings(UsageSettings::default()).await.unwrap();
    assert_eq!(ledger.settings().await.unwrap(), UsageSettings::default());

    // A request that is running is not cleared.
    let running = ledger.begin(RequestStart::new("rpc", Principal::Owner));
    running.started();
    assert_eq!(ledger.clear().await.unwrap(), 1);
    let empty = ledger.report(grouped(&[])).await.unwrap();
    assert_eq!((empty.totals.requests, empty.oldest.is_some()), (0, true));
    running.finish(Outcome::Completed, None);
    assert_eq!(
        ledger.report(grouped(&[])).await.unwrap().totals.requests,
        1
    );
}

/// Open the ledger again. The last one's thread may still be closing it, and
/// SQLite waits for that.
async fn reopened(directory: &std::path::Path) -> UsageLedger {
    let ledger = UsageLedger::open(directory);
    assert_eq!(ledger.unavailable(), None);
    ledger
}

#[tokio::test]
async fn counters_are_carried_over_once_and_counted_with_new_calls() {
    let (_directory, ledger) = ledger();
    let scope = |session: &str| {
        Some(ConnectorScope {
            enrolment: "enrolment-1".into(),
            session: session.into(),
        })
    };
    let connector = |session: &str| RequestStart {
        connector: scope(session),
        ..RequestStart::new("connector", Principal::plugin("sharing").unwrap())
    };
    let earlier = || CarriedOver {
        start: connector("earlier"),
        since: "2026-12-01T00:00:00Z".into(),
        calls: vec![
            ("chat".into(), Outcome::Completed, None, 4),
            ("chat".into(), Outcome::Refused, Some("busy".into()), 2),
        ],
        usage: [(UsageUnit::OutputTokens, 40.0)].into(),
    };
    assert!(ledger.carry_over("sharing", earlier()).await.unwrap());
    assert!(!ledger.carry_over("sharing", earlier()).await.unwrap());
    finished(&ledger, connector("now"), Outcome::Completed, None);

    let all = ledger.enrolment_totals("enrolment-1").await.unwrap();
    assert_eq!(
        all.calls,
        [
            ConnectorCount {
                operation: "chat".into(),
                outcome: Outcome::Completed,
                code: None,
                count: 5
            },
            ConnectorCount {
                operation: "chat".into(),
                outcome: Outcome::Refused,
                code: Some("busy".into()),
                count: 2
            },
        ]
    );
    assert_eq!(all.usage[&UsageUnit::OutputTokens], 43.0);
    let session = ledger.session_totals("now").await.unwrap();
    assert_eq!(session.calls.len(), 1);
    assert_eq!(session.calls[0].count, 1);
    assert_eq!(session.usage[&UsageUnit::InputTokens], 7.0);
    assert_eq!(
        ledger.enrolment_totals("another").await.unwrap(),
        ConnectorTotals::default()
    );

    let report = ledger.report(grouped(&[])).await.unwrap().totals;
    assert_eq!(report.requests, 7);
    assert_eq!(report.outcomes[&Outcome::Completed], 5);
}

#[test]
fn a_label_is_one_short_line() {
    assert_eq!(Label::parse("  notes ").unwrap().as_str(), "notes");
    for text in ["", "  ", "a\nb", "\u{7}", &"x".repeat(129)] {
        assert_eq!(Label::parse(text), None, "{text:?}");
    }
}

#[tokio::test]
async fn a_code_that_is_not_a_name_is_not_kept() {
    let (directory, ledger) = ledger();
    let record = ledger.begin(RequestStart::new("rpc", Principal::Owner));
    record.finish(
        Outcome::Refused,
        Some("the prompt \"a secret plan\" is too long"),
    );
    let report = ledger.report(grouped(&[])).await.unwrap();
    assert_eq!(report.totals.refusals, [("other".to_owned(), 1)].into());
    for file in std::fs::read_dir(directory.path()).unwrap() {
        let bytes = std::fs::read(file.unwrap().path()).unwrap();
        assert!(!bytes.windows(11).any(|part| part == b"secret plan"));
    }
}

#[tokio::test]
async fn a_ledger_that_cannot_be_used_is_left_alone_and_says_why() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(LEDGER_FILE);
    let newer = rusqlite::Connection::open(&path).unwrap();
    newer.pragma_update(None, "user_version", 2).unwrap();
    newer.close().unwrap();
    let before = std::fs::read(&path).unwrap();
    let ledger = UsageLedger::open(directory.path());
    let reason = ledger.unavailable().unwrap().to_owned();
    assert!(reason.contains("newer Pumas"), "{reason}");
    // Requests go on.
    let record = ledger.begin(RequestStart::new("rpc", Principal::Owner));
    record.started();
    record.finish(Outcome::Completed, None);
    let error = ledger.report(grouped(&[])).await.unwrap_err();
    assert_eq!((error.to_string(), error.is_invalid()), (reason, false));
    assert_eq!(std::fs::read(&path).unwrap(), before);

    std::fs::write(&path, b"not a database, but the owner's").unwrap();
    let ledger = UsageLedger::open(directory.path());
    assert!(ledger.unavailable().is_some());
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"not a database, but the owner's"
    );
}
