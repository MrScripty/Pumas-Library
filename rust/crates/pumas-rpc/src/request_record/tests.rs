use super::*;
use crate::access::tests::{chat, one, typed, Pumas, WRITER};
use pumas_library::access::GrantRequest;
use pumas_library::usage::{GroupBy, UsageFilter, UsageReport, UsageReportQuery, UsageTotals};
use serde_json::json;
use std::collections::BTreeMap;

/// A record and how its request ended, by the ledger.
struct Fixture {
    _directory: tempfile::TempDir,
    ledger: UsageLedger,
    record: RequestRecord,
    ending: Ending,
}

fn fixture() -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let ledger = UsageLedger::open(directory.path());
    let start = RequestStart::new("/v1/chat/completions", Principal::Owner);
    Fixture {
        record: RequestRecord::begin(&ledger, start),
        ledger,
        _directory: directory,
        ending: Ending::new(None, ShutdownRequest::default()),
    }
}

impl Fixture {
    fn observe(&self, response: Response) -> Response {
        observe(self.record.clone(), self.ending.clone(), response)
    }

    async fn totals(&self) -> UsageTotals {
        let query = UsageReportQuery::default();
        self.ledger.report(query).await.unwrap().totals
    }

    /// The outcome of the one request, and its code when it was refused.
    async fn ended(&self) -> (Outcome, Option<String>) {
        let totals = self.totals().await;
        assert_eq!(totals.requests, 1);
        (
            *totals.outcomes.first_key_value().unwrap().0,
            totals
                .refusals
                .first_key_value()
                .map(|(code, _)| code.clone()),
        )
    }
}

fn answer(status: u16, content_type: &str, body: impl Into<Body>) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .body(body.into())
        .unwrap()
}

/// A body that comes in pieces of `size` bytes.
fn pieces(text: &str, size: usize) -> Body {
    let pieces: Vec<_> = text
        .as_bytes()
        .chunks(size)
        .map(|piece| Ok::<_, std::io::Error>(Bytes::copy_from_slice(piece)))
        .collect();
    Body::from_stream(futures::stream::iter(pieces))
}

async fn read(response: Response) -> Bytes {
    axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap()
}

#[tokio::test]
async fn an_answer_is_passed_on_unchanged_and_its_usage_kept() {
    let usage = json!({
        "prompt_tokens": 10, "completion_tokens": 20,
        "prompt_tokens_details": {"cached_tokens": 4},
        "completion_tokens_details": {"reasoning_tokens": 6},
    });
    let whole = json!({"choices": [{"text": "\"usage\" is a word"}], "usage": usage}).to_string();
    let events = format!(
        "data: {{\"choices\":[{{\"delta\":{{\"content\":\"hi\"}}}}],\"usage\":null}}\r\n\r\n\
         data: {{\"choices\":[],\"usage\":{usage}}}\n\ndata: [DONE]\n\n"
    );
    for size in [1, 7, 4096] {
        for (content_type, text) in [
            ("application/json", &whole),
            ("text/event-stream; charset=utf-8", &events),
        ] {
            let fixture = fixture();
            let response = fixture.observe(answer(200, content_type, pieces(text, size)));
            assert_eq!(read(response).await, text.as_bytes());
            assert_eq!(fixture.ended().await, (Outcome::Completed, None));
            assert_eq!(
                fixture.totals().await.usage,
                BTreeMap::from([
                    (UsageUnit::InputTokens, 10.0),
                    (UsageUnit::OutputTokens, 20.0),
                    (UsageUnit::CachedInputTokens, 4.0),
                    (UsageUnit::ReasoningTokens, 6.0),
                ]),
                "{content_type} in pieces of {size}"
            );
        }
    }
}

#[tokio::test]
async fn a_typed_result_counts_its_images_and_seconds_of_audio() {
    for (result, unit, amount) in [
        (
            json!({"kind": "image", "png_base64": "", "seed": 1}),
            UsageUnit::Images,
            1.0,
        ),
        (
            json!({"kind": "audio", "sample_rate_hz": 24000, "channels": 2, "sample_count": 36000}),
            UsageUnit::AudioSeconds,
            1.5,
        ),
    ] {
        let whole = json!({"result": result}).to_string();
        let event = format!(
            "event: completed\ndata: {}\n\n",
            json!({"kind": "completed", "result": result})
        );
        for (content_type, text) in [("application/json", whole), ("text/event-stream", event)] {
            let fixture = fixture();
            read(fixture.observe(answer(200, content_type, text))).await;
            assert_eq!(fixture.totals().await.usage, [(unit, amount)].into());
        }
    }
}

#[tokio::test]
async fn an_error_is_refused_failed_or_unknown_by_how_far_the_request_got() {
    let plain = json!({"error": {"type": "pumas_error", "code": "endpoint_unavailable", "message": "secret words"}});
    let typed = |code: &str, outcome: &str| json!({"error": {"code": code, "outcome": outcome}});
    type Progress = fn(&RequestRecord);
    let nothing: Progress = |_| {};
    for (progress, error, outcome) in [
        (nothing, plain.clone(), Outcome::Refused),
        (
            RequestRecord::sent as Progress,
            plain.clone(),
            Outcome::Failed,
        ),
        (
            RequestRecord::result_unknown,
            plain.clone(),
            Outcome::Unknown,
        ),
        (RequestRecord::stopped, plain.clone(), Outcome::Cancelled),
        // The typed contract says it itself.
        (
            RequestRecord::sent,
            typed("model_not_found", "not_admitted"),
            Outcome::Refused,
        ),
        (
            nothing,
            typed("provider_failure", "unknown"),
            Outcome::Failed,
        ),
        (
            nothing,
            typed("transport_lost", "unknown"),
            Outcome::Unknown,
        ),
        (
            RequestRecord::sent,
            json!({"error": {"type": "pumas_error", "code": "cancelled"}}),
            Outcome::Cancelled,
        ),
    ] {
        let fixture = fixture();
        progress(&fixture.record);
        let text = error.to_string();
        read(fixture.observe(answer(503, "application/json", text))).await;
        let (ended, code) = fixture.ended().await;
        assert_eq!(ended, outcome, "{error}");
        if outcome == Outcome::Refused {
            assert_eq!(code.as_deref(), error["error"]["code"].as_str());
        }
    }
    // An error without a code of ours is known by its status.
    for (content_type, text) in [
        ("text/plain", "too large"),
        ("application/json", r#"{"error": {"code": "somebody"}}"#),
    ] {
        let fixture = fixture();
        read(fixture.observe(answer(413, content_type, text))).await;
        assert_eq!(
            fixture.ended().await,
            (Outcome::Refused, Some("http_413".into()))
        );
    }
}

#[tokio::test]
async fn a_stream_that_said_it_is_done_is_completed_also_when_nobody_reads_on() {
    use futures::StreamExt;
    for (last, outcome) in [
        ("data: [DONE]\n\n", Outcome::Completed),
        (
            "event: completed\ndata: {\"kind\":\"completed\",\"finish_reason\":\"stop\"}\n\n",
            Outcome::Completed,
        ),
        (
            "data: {\"choices\":[{\"delta\":{\"content\":\"\\\"completed\\\"\"}}]}\n\n",
            Outcome::Cancelled,
        ),
    ] {
        let fixture = fixture();
        let open = Body::from_stream(
            futures::stream::iter([Ok::<_, std::io::Error>(Bytes::from(last))])
                .chain(futures::stream::pending()),
        );
        let answer = fixture.observe(answer(200, "text/event-stream", open));
        let mut body = answer.into_body().into_data_stream();
        body.next().await.unwrap().unwrap();
        drop(body);
        assert_eq!(fixture.ended().await, (outcome, None), "{last}");
    }
}

#[tokio::test]
async fn an_error_inside_a_stream_ends_the_record() {
    let failed = fixture();
    let events = "event: failed\ndata: {\"kind\":\"failed\",\"error\":{\"code\":\"provider_failure\",\"outcome\":\"unknown\"}}\n\n";
    read(failed.observe(answer(200, "text/event-stream", events))).await;
    assert_eq!(failed.ended().await, (Outcome::Failed, None));

    let plain = fixture();
    let events = "data: {\"error\":{\"message\":\"out of memory\"}}\n\ndata: [DONE]\n\n";
    read(plain.observe(answer(200, "text/event-stream", events))).await;
    assert_eq!(plain.ended().await, (Outcome::Failed, None));
}

#[tokio::test]
async fn an_error_that_is_the_whole_answer_is_no_completed_request() {
    for (body, outcome) in [
        (r#"{"error":{"message":"out of memory"}}"#, Outcome::Failed),
        (r#"{"error":null,"choices":[]}"#, Outcome::Completed),
    ] {
        let fixture = fixture();
        read(fixture.observe(answer(200, "application/json", body))).await;
        assert_eq!(fixture.ended().await, (outcome, None));
    }
}

#[tokio::test]
async fn an_answer_that_is_not_read_to_its_end_is_cancelled_or_unknown() {
    use futures::StreamExt;
    // The caller leaves after the first piece.
    let left = fixture();
    let endless = Body::from_stream(
        futures::stream::iter([Ok::<_, std::io::Error>(Bytes::from("data: {}\n\n"))])
            .chain(futures::stream::pending()),
    );
    let mut body = left
        .observe(answer(200, "text/event-stream", endless))
        .into_body()
        .into_data_stream();
    body.next().await.unwrap().unwrap();
    assert_eq!(left.totals().await.requests, 0, "it has not ended");
    drop(body);
    assert_eq!(left.ended().await, (Outcome::Cancelled, None));

    // The runtime's answer breaks off.
    let broken = fixture();
    let body = Body::from_stream(futures::stream::iter([
        Ok(Bytes::from("{")),
        Err(std::io::Error::other("reset")),
    ]));
    let response = broken.observe(answer(200, "application/json", body));
    assert!(axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .is_err());
    assert_eq!(broken.ended().await, (Outcome::Unknown, None));

    // The server asks for no more than the declared length.
    let exact = fixture();
    let mut response = answer(200, "application/json", pieces("{}", 1));
    response
        .headers_mut()
        .insert(header::CONTENT_LENGTH, 2.into());
    let mut body = exact.observe(response).into_body().into_data_stream();
    body.next().await.unwrap().unwrap();
    body.next().await.unwrap().unwrap();
    drop(body);
    assert_eq!(exact.ended().await, (Outcome::Completed, None));

    // Pumas quits.
    let quitting = fixture();
    quitting.record.sent();
    quitting.ending.shutdown.request();
    read(quitting.observe(answer(502, "application/json", "{}"))).await;
    assert_eq!(quitting.ended().await, (Outcome::Cancelled, None));
}

/// A runtime that fails, hangs or breaks off, by what it is asked.
async fn spawn_troubled_runtime() -> String {
    use axum::response::IntoResponse;
    let app = axum::Router::new().fallback(|body: Bytes| async move {
        let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        match body["stop"].as_str() {
            Some("hang") => std::future::pending().await,
            Some("break") => Body::from_stream(futures::stream::iter([
                Ok(Bytes::from("{")),
                Err(std::io::Error::other("reset")),
            ]))
            .into_response(),
            _ => (
                StatusCode::INTERNAL_SERVER_ERROR,
                axum::Json(json!({"error": {"code": 500, "message": SECRET}})),
            )
                .into_response(),
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}")
}

/// Stands for what a caller writes and a model answers.
const SECRET: &str = "the plan to paint the shed turquoise";

async fn report(pumas: &Pumas, by: &[GroupBy], filter: UsageFilter) -> UsageReport {
    let query = UsageReportQuery {
        group_by: by.to_vec(),
        filter,
        ..Default::default()
    };
    pumas.usage.report(query).await.unwrap()
}

/// Requests by operation and outcome.
async fn outcomes(pumas: &Pumas) -> BTreeMap<String, u64> {
    report(pumas, &[GroupBy::Operation], UsageFilter::default())
        .await
        .rows
        .into_iter()
        .flat_map(|row| {
            let operation = row.key["operation"].clone().unwrap_or("-".into());
            row.totals
                .outcomes
                .into_iter()
                .map(move |(outcome, count)| (format!("{operation}:{}", outcome.as_str()), count))
        })
        .collect()
}

#[tokio::test]
async fn every_request_on_every_route_leaves_one_record_and_no_content() {
    let troubled = spawn_troubled_runtime().await;
    let pumas = Pumas::start_with(&[
        (troubled, "llm/acme/troubled", "troubled"),
        ("http://127.0.0.1:1".into(), "llm/acme/gone", "gone"),
    ])
    .await;
    let ask =
        |model: &str| json!({"model": model, "messages": [{"role": "user", "content": SECRET}]});
    let mut ask_typed = typed("writer");
    ask_typed["input"]["messages"][0]["content"] = json!(SECRET);
    let mut streamed = ask_typed.clone();
    streamed["stream"] = json!(true);
    let mut wrong = ask_typed.clone();
    wrong[SECRET] = json!(SECRET);

    let mut breaking = ask("troubled");
    breaking["stop"] = json!("break");

    // Nothing that only reads is recorded.
    for path in ["/v1/models", "/v1/served-models", "/v1/artifacts"] {
        pumas.get(None, path).await;
    }
    assert_eq!(outcomes(&pumas).await, BTreeMap::new());

    for (path, body, status) in [
        ("/v1/chat/completions", ask("writer"), 200),
        (
            "/v1/completions",
            json!({"model": "writer", "prompt": SECRET}),
            200,
        ),
        (
            "/v1/embeddings",
            json!({"model": "vectors", "input": [SECRET]}),
            200,
        ),
        ("/v1/model-operations", ask_typed.clone(), 200),
        ("/v1/model-operations", streamed, 200),
        // Refused before a runtime saw it.
        ("/v1/chat/completions", ask(SECRET), 404),
        ("/v1/chat/completions", json!({"messages": SECRET}), 400),
        ("/v1/model-operations", wrong.clone(), 400),
        (
            "/v1/audio/speech",
            json!({"model": "writer", "input": SECRET}),
            503,
        ),
        // Refused or not answered by the runtime.
        ("/v1/chat/completions", ask("troubled"), 500),
        ("/v1/chat/completions", ask("gone"), 502),
        // The runtime's answer breaks off.
        ("/v1/chat/completions", breaking, 502),
    ] {
        let (got, answer) = pumas.post(None, path, body).await;
        assert_eq!(got, status, "{path}: {answer}");
    }
    pumas
        .rpc("run_model_operation", json!({"request": ask_typed}))
        .await;
    pumas
        .rpc("run_model_operation", json!({"request": wrong}))
        .await;

    // The caller leaves while the runtime works.
    let mut hanging = ask("troubled");
    hanging["stop"] = json!("hang");
    let left = reqwest::Client::new()
        .post(pumas.url("/v1/chat/completions"))
        .json(&hanging)
        .timeout(std::time::Duration::from_millis(500))
        .send()
        .await;
    assert!(left.is_err());

    let expected: BTreeMap<String, u64> = [
        ("chat_generation:completed", 4),
        ("chat_generation:refused", 1),
        ("chat_generation:failed", 2),
        ("chat_generation:cancelled", 1),
        ("chat_generation:unknown", 1),
        ("text_generation:completed", 1),
        ("text_embedding:completed", 1),
        ("speech_generation:refused", 1),
        // Its operation is not known when the body does not decode.
        ("-:refused", 3),
    ]
    .map(|(name, count)| (name.to_owned(), count))
    .into();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let found = outcomes(&pumas).await;
        if found == expected {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{found:#?}");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    let owner = report(
        &pumas,
        &[GroupBy::Model, GroupBy::Provider],
        UsageFilter {
            principal: Some("owner".into()),
            outcome: Some(Outcome::Completed),
            execution_location: Some(pumas_library::access::ExecutionLocation::Local),
            ..Default::default()
        },
    )
    .await;
    let writer = owner
        .rows
        .iter()
        .find(|row| row.key["model"].as_deref() == Some(WRITER))
        .unwrap();
    assert_eq!(writer.key["provider"].as_deref(), Some("llama_cpp"));
    // The stub answers 3 and 2 tokens, and none in a stream.
    assert_eq!(writer.totals.requests, 5);
    assert_eq!(writer.totals.usage[&UsageUnit::InputTokens], 12.0);
    assert_eq!(writer.totals.usage[&UsageUnit::OutputTokens], 8.0);
    assert_eq!(writer.totals.without_usage, 1);

    // No prompt, answer, error text or unknown model name is on the disk.
    let directory = pumas.root.path().join("launcher-data/usage");
    let mut read = 0;
    for file in std::fs::read_dir(directory).unwrap() {
        let bytes = std::fs::read(file.unwrap().path()).unwrap();
        read += bytes.len();
        for text in [SECRET, "hello", "request-1"] {
            assert!(
                !bytes
                    .windows(text.len())
                    .any(|part| part == text.as_bytes()),
                "{text}"
            );
        }
    }
    assert!(read > 0);
}

#[tokio::test]
async fn a_key_and_its_labels_are_on_the_record_also_when_it_is_refused() {
    let pumas = Pumas::start().await;
    let (key, principal) = pumas.key().await;
    let ask = |app: &'static str| {
        reqwest::Client::new()
            .post(pumas.url("/v1/chat/completions"))
            .bearer_auth(&key)
            .header("X-Pumas-App", app)
            .header("X-Pumas-Group", "n\u{e4}chtlich".as_bytes())
            .json(&chat("writer"))
            .send()
    };
    assert_eq!(ask("notes").await.unwrap().status(), 403);
    pumas
        .policy
        .set_grant(GrantRequest::new(principal.clone(), one(WRITER)))
        .unwrap();
    let answered = ask("notes").await.unwrap();
    assert_eq!(answered.status(), 200);
    answered.bytes().await.unwrap();
    // Without a caller there is nobody to record.
    let wrong = format!("pumas_{}_{}", "0".repeat(16), "0".repeat(64));
    pumas
        .post(Some(&wrong), "/v1/chat/completions", chat("writer"))
        .await;

    let found = report(
        &pumas,
        &[
            GroupBy::Principal,
            GroupBy::User,
            GroupBy::App,
            GroupBy::Group,
            GroupBy::Model,
        ],
        UsageFilter::default(),
    )
    .await;
    assert_eq!(found.rows.len(), 1, "{found:#?}");
    let row = &found.rows[0];
    let name = principal.to_string();
    for (by, value) in [
        ("principal", &*name),
        ("user", "Sam"),
        ("app", "notes"),
        ("group", "n\u{e4}chtlich"),
        ("model", WRITER),
    ] {
        assert_eq!(row.key[by].as_deref(), Some(value));
    }
    assert_eq!(
        row.totals.outcomes,
        [(Outcome::Completed, 1), (Outcome::Refused, 1)].into()
    );
    assert_eq!(row.totals.refusals, [("access_denied".into(), 1)].into());
}

#[tokio::test]
async fn the_desktop_reads_the_report_and_sets_how_long_records_are_kept() {
    let pumas = Pumas::start().await;
    pumas
        .post(None, "/v1/chat/completions", chat("writer"))
        .await;
    let query = json!({"group_by": ["model"], "filter": {"principal": "owner"}});
    let answer = pumas.rpc("get_usage_report", query).await;
    assert_eq!(answer["success"], true, "{answer}");
    assert_eq!(answer["report"]["rows"][0]["key"]["model"], WRITER);
    assert_eq!(answer["report"]["totals"]["requests"], 1);
    assert_eq!(answer["settings"]["retention_days"], Value::Null);

    let wrong = pumas
        .rpc("get_usage_report", json!({"from": "yesterday"}))
        .await;
    assert_eq!(wrong["success"], false);
    assert!(wrong["reason"].as_str().unwrap().contains("RFC 3339"));
    let zero = pumas
        .rpc("set_usage_settings", json!({"retention_days": 0}))
        .await;
    assert_eq!(zero["success"], false);
    let month = pumas
        .rpc("set_usage_settings", json!({"retention_days": 30}))
        .await;
    assert_eq!(month["settings"]["retention_days"], 30, "{month}");
    let cleared = pumas.rpc("clear_usage_records", json!({})).await;
    assert_eq!(cleared["cleared"], 1, "{cleared}");
    let answer = pumas.rpc("get_usage_report", json!({})).await;
    assert_eq!(answer["report"]["totals"]["requests"], 0);
    assert_eq!(answer["settings"]["retention_days"], 30);
}

#[tokio::test]
async fn the_desktop_sets_changes_and_removes_budgets() {
    let pumas = Pumas::start().await;
    let monthly = json!({"provider": "openai", "period": {"kind": "month"},
        "limit": {"unit": "usd", "amount": "12.50"}});
    let made = pumas.rpc("set_budget", monthly).await;
    assert_eq!(made["success"], true, "{made}");
    let first = &made["budgets"][0];
    assert_eq!(first["left"], "12.50");
    assert_eq!(first["spent"], "0.00");
    assert!(first["resets_at"].is_string());
    let id = first["budget"]["id"].as_str().unwrap();

    let daily = json!({"id": id, "period": {"kind": "none"},
        "limit": {"unit": "requests", "amount": 3}});
    let changed = pumas.rpc("set_budget", daily).await;
    assert_eq!(changed["budgets"].as_array().unwrap().len(), 1, "{changed}");
    assert_eq!(changed["budgets"][0]["left"], "3");
    assert_eq!(changed["budgets"][0].get("resets_at"), None);
    assert_eq!(pumas.rpc("get_budgets", json!({})).await, changed);

    let wrong = json!({"period": {"kind": "day"}, "limit": {"unit": "usd", "amount": "-1"}});
    let refused = pumas.rpc("set_budget", wrong).await;
    assert_eq!(refused["success"], false);
    assert!(refused["reason"].is_string(), "{refused}");
    let gone = pumas.rpc("remove_budget", json!({"id": id})).await;
    assert_eq!(gone["budgets"], json!([]), "{gone}");
    let again = pumas.rpc("remove_budget", json!({"id": id})).await;
    assert_eq!(again["success"], false);
}
