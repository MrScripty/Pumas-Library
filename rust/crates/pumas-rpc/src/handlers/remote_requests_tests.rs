//! Requests to cloud models, for the six shipped manifests against servers on
//! this machine. The answers have the forms the providers' public
//! documentation gives. Names, figures and prices are invented.

use super::*;
use crate::handlers::remote_models::tests::{cases, Case, End, ModelAnswer, Pumas, KEY};
use pumas_library::access::{ModelSelector, Principal};
use pumas_library::usage::{Outcome, UsageReport, UsageReportQuery};
use std::time::Duration;

const PROMPT: &str = "the-prompt-nobody-records";
const ANSWER: &str = "the-answer-nobody-records";

fn case(provider: &str) -> Case {
    let mut cases = cases().into_iter();
    cases.find(|case| case.provider == provider).unwrap()
}

/// 10 tokens in and 20 out, as each provider reports them.
fn answered(provider: &str) -> ModelAnswer {
    let half = ANSWER.len() / 2;
    let body = match provider {
        "anthropic" => json!({
            "id": "msg_01", "type": "message", "role": "assistant", "model": "example",
            "content": [{"type": "text", "text": ANSWER}],
            "stop_reason": "end_turn", "stop_sequence": null,
            "usage": {"input_tokens": 6, "cache_read_input_tokens": 4,
                "cache_creation_input_tokens": 0, "output_tokens": 20,
                "service_tier": "standard", "inference_geo": "global"},
        }),
        "gemini" => json!({
            "candidates": [{"content": {"role": "model", "parts": [
                {"text": &ANSWER[..half]}, {"text": &ANSWER[half..]}]},
                "finishReason": "STOP", "index": 0}],
            "usageMetadata": {"promptTokenCount": 10, "candidatesTokenCount": 15,
                "thoughtsTokenCount": 5, "totalTokenCount": 30},
            "modelVersion": "example", "responseId": "resp-01",
        }),
        _ => json!({
            "id": "chatcmpl-01", "object": "chat.completion", "created": 1, "model": "example",
            "choices": [{"index": 0, "finish_reason": "stop",
                "message": {"role": "assistant", "content": ANSWER, "refusal": null}}],
            "usage": openai_usage(provider),
        }),
    };
    ModelAnswer {
        status: 200,
        headers: vec![
            ("content-type", "application/json".into()),
            // OpenAI and Anthropic give their id of a request here.
            ("x-request-id", "header-id".into()),
            ("request-id", "header-id".into()),
        ],
        pieces: vec![body.to_string()],
        end: End::Closes,
    }
}

fn openai_usage(provider: &str) -> Value {
    let mut usage = json!({"prompt_tokens": 10, "completion_tokens": 20, "total_tokens": 30});
    if provider == "openrouter" {
        usage["cost"] = json!(0.00123);
    }
    usage
}

/// The same answer as events.
fn streamed(provider: &str) -> ModelAnswer {
    let half = ANSWER.len() / 2;
    let (one, two) = ANSWER.split_at(half);
    let events = match provider {
        "anthropic" => vec![
            json!({"type": "message_start", "message": {"id": "msg_01", "type": "message",
                "role": "assistant", "content": [], "usage": {"input_tokens": 6,
                "cache_read_input_tokens": 4, "output_tokens": 1, "service_tier": "standard"}}}),
            json!({"type": "content_block_start", "index": 0,
                "content_block": {"type": "text", "text": ""}}),
            json!({"type": "ping"}),
            json!({"type": "content_block_delta", "index": 0,
                "delta": {"type": "text_delta", "text": one}}),
            json!({"type": "content_block_delta", "index": 0,
                "delta": {"type": "text_delta", "text": two}}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
                "usage": {"output_tokens": 20}}),
            json!({"type": "message_stop"}),
        ],
        "gemini" => vec![
            json!({"candidates": [{"content": {"role": "model", "parts": [{"text": one}]},
                "index": 0}], "usageMetadata": {"promptTokenCount": 10}, "responseId": "resp-01"}),
            json!({"candidates": [{"content": {"role": "model", "parts": [{"text": two}]},
                "finishReason": "STOP", "index": 0}],
                "usageMetadata": {"promptTokenCount": 10, "candidatesTokenCount": 15,
                "thoughtsTokenCount": 5}, "responseId": "resp-01"}),
        ],
        _ => {
            let chunk = |delta: Value, finish: Value| {
                json!({"id": "chatcmpl-01", "object": "chat.completion.chunk", "created": 1,
                    "model": "example",
                    "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
            };
            let mut usage = chunk(json!({}), Value::Null);
            usage["choices"] = json!([]);
            usage["usage"] = openai_usage(provider);
            vec![
                chunk(json!({"role": "assistant", "content": one}), Value::Null),
                chunk(json!({"content": two}), Value::Null),
                chunk(json!({}), json!("stop")),
                usage,
            ]
        }
    };
    let mut pieces: Vec<_> = events
        .iter()
        .map(|event| match event["type"].as_str() {
            Some(name) => format!("event: {name}\r\ndata: {event}\r\n\r\n"),
            None => format!(": a comment\n\ndata: {event}\n\n"),
        })
        .collect();
    if !matches!(provider, "anthropic" | "gemini") {
        pieces.push("data: [DONE]\n\n".into());
    }
    ModelAnswer {
        headers: vec![
            ("content-type", "text/event-stream; charset=utf-8".into()),
            ("x-request-id", "header-id".into()),
            ("request-id", "header-id".into()),
        ],
        pieces,
        ..answered(provider)
    }
}

/// The provider's id of the request, where its documentation has it.
fn request_id(provider: &str) -> &'static str {
    match provider {
        "openai" | "anthropic" => "header-id",
        "gemini" => "resp-01",
        _ => "chatcmpl-01",
    }
}

fn chat(model: &str) -> Value {
    json!({"model": model, "max_tokens": 100,
        "messages": [{"role": "user", "content": PROMPT}]})
}

fn with(mut request: Value, field: &str, value: Value) -> Value {
    request[field] = value;
    request
}

fn typed(model: &str) -> Value {
    json!({"contract_version": 1, "request_id": "r1", "model": model, "output": "text",
        "input": {"kind": "messages", "messages": [{"role": "user", "content": PROMPT}]}})
}

const CHAT: &str = "/v1/chat/completions";

impl Pumas {
    async fn granted(case: &Case) -> Self {
        let pumas = Self::start(case).await;
        pumas.grant_to_owner();
        pumas
    }

    async fn ask(&self, request: Value) -> (u16, Value) {
        self.send(None, CHAT, Some(request)).await
    }

    /// A streamed answer's text, once it has ended.
    async fn stream(&self, path: &str, request: Value) -> String {
        let response = self.request(None, &[], path, Some(request)).await;
        assert_eq!(response.status(), 200);
        read(response).await
    }

    async fn report(&self) -> UsageReport {
        let ledger = self.state.api.usage_ledger().unwrap();
        ledger.flush().await;
        ledger.report(UsageReportQuery::default()).await.unwrap()
    }

    async fn budget(&self) -> pumas_library::usage::BudgetStatus {
        let ledger = self.state.api.usage_ledger().unwrap();
        ledger.flush().await;
        ledger.budgets().await.unwrap().remove(0)
    }

    /// Every byte Pumas has written.
    fn files(&self) -> Vec<u8> {
        fn read(directory: &std::path::Path, into: &mut Vec<u8>) {
            for entry in std::fs::read_dir(directory).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    read(&path, into);
                } else if let Ok(bytes) = std::fs::read(&path) {
                    into.extend(bytes);
                }
            }
        }
        let mut bytes = Vec::new();
        read(self.root.path(), &mut bytes);
        bytes
    }
}

async fn read(response: Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX);
    String::from_utf8(bytes.await.unwrap().to_vec()).unwrap()
}

fn events(text: &str) -> Vec<Value> {
    text.lines()
        .filter_map(|line| serde_json::from_str(line.strip_prefix("data: ")?).ok())
        .collect()
}

fn holds(bytes: &[u8], text: &str) -> bool {
    bytes
        .windows(text.len())
        .any(|part| part == text.as_bytes())
}

#[tokio::test]
async fn every_provider_answers_on_each_way_in_and_is_metered() {
    for case in cases() {
        let pumas = Pumas::granted(&case).await;
        let (provider, id) = (case.provider, pumas.id.clone());
        let sent = |posted: &crate::handlers::remote_models::tests::Posted| {
            // The key goes where the manifest says, and nothing tells the
            // provider who asked.
            let key = posted
                .headers
                .values()
                .filter(|value| value.to_str().is_ok_and(|value| value.contains(KEY)));
            assert_eq!(key.count(), 1, "{provider}");
            let told = format!("{:?}{}", posted.headers, posted.body).to_lowercase();
            for word in ["x-pumas", "owner", "my-app", "my-group", "referer"] {
                assert!(!told.contains(word), "{provider}: {told}");
            }
            assert!(!posted.uri.contains(KEY));
            assert!(posted.uri.contains(case.model) || posted.body["model"] == case.model);
        };

        // Whole.
        pumas.api.answers_with(answered(provider));
        let labels = [("x-pumas-app", "my-app"), ("x-pumas-group", "my-group")];
        let response = pumas.request(None, &labels, CHAT, Some(chat(&id))).await;
        assert_eq!(response.status(), 200, "{provider}");
        let body: Value = serde_json::from_str(&read(response).await).unwrap();
        assert_eq!(body["model"], id);
        assert_eq!(body["object"], "chat.completion");
        assert_eq!(body["choices"][0]["message"]["content"], ANSWER, "{body}");
        assert_eq!(body["choices"][0]["finish_reason"], "stop");
        assert_eq!(body["usage"]["prompt_tokens"], 10, "{body}");
        assert_eq!(body["usage"]["completion_tokens"], 20, "{body}");
        let posted = pumas.api.posted();
        assert_eq!(posted.len(), 1);
        sent(&posted[0]);

        // Typed, and from the app's own Try panel.
        let (status, body) = pumas
            .send(None, "/v1/model-operations", Some(typed(&id)))
            .await;
        assert_eq!(status, 200, "{provider}: {body}");
        assert_eq!(
            body["result"],
            json!({"kind": "text", "text": ANSWER, "finish_reason": "stop"})
        );
        let body = crate::handlers::model_operations::rpc(
            pumas.state.clone(),
            None,
            crate::handlers::model_operations::RpcOperation::Run,
            &json!({"request": typed(&id)}),
        )
        .await;
        assert_eq!(body["result"]["text"], ANSWER, "{provider}: {body}");
        assert_eq!(pumas.api.posted().len(), 2);

        // Streamed.
        pumas.api.answers_with(streamed(provider));
        let request = with(chat(&id), "stream", json!(true));
        let text = pumas
            .stream(
                CHAT,
                with(
                    request.clone(),
                    "stream_options",
                    json!({"include_usage": true}),
                ),
            )
            .await;
        assert!(text.ends_with("data: [DONE]\n\n"), "{provider}: {text}");
        let chunks = events(&text);
        let said: String = chunks
            .iter()
            .filter_map(|chunk| chunk["choices"][0]["delta"]["content"].as_str())
            .collect();
        assert_eq!(said, ANSWER, "{provider}: {text}");
        assert!(chunks.iter().all(|chunk| chunk["model"] == id), "{text}");
        let finished = chunks
            .iter()
            .filter(|chunk| chunk["choices"][0]["finish_reason"] == "stop");
        assert_eq!(finished.count(), 1, "{text}");
        assert_eq!(
            chunks.last().unwrap()["usage"]["completion_tokens"],
            20,
            "{text}"
        );
        sent(&pumas.api.posted()[0]);
        // The figures are an extra chunk only for a caller that asks.
        let text = pumas.stream(CHAT, request).await;
        assert!(!text.contains("prompt_tokens"), "{provider}: {text}");
        let text = pumas
            .stream(
                "/v1/model-operations",
                with(typed(&id), "stream", json!(true)),
            )
            .await;
        let last = events(&text).pop().unwrap();
        assert_eq!(last["finish_reason"], "stop", "{provider}: {text}");
        let said: String = events(&text)
            .iter()
            .filter_map(|event| event["text"].as_str())
            .collect();
        assert_eq!(said, ANSWER, "{provider}: {text}");

        // Six requests, each with its usage, cost and source.
        let totals = pumas.report().await.totals;
        assert_eq!(totals.requests, 6, "{provider}");
        assert_eq!(
            totals.outcomes,
            [(Outcome::Completed, 6)].into(),
            "{provider}"
        );
        assert_eq!(totals.unsettled, None, "{provider}");
        assert_eq!(totals.unknown_cost, 0, "{provider}");
        assert_eq!(totals.cost.len(), 1, "{provider}: {:?}", totals.cost);
        let cost = &totals.cost[0];
        // Six times 10 tokens in and 20 out at the fixture's prices.
        let (source, amount) = match provider {
            "openrouter" => (CostSource::ProviderReported, "0.00738"),
            "community-tokens-gateway" => (CostSource::Free, "0.00"),
            // Four of Anthropic's ten are read from its cache, at 0.7.
            "anthropic" => (CostSource::Computed, "0.0044688"),
            "openai" => (CostSource::Computed, "0.00027"),
            "gemini" => (CostSource::Computed, "0.00108"),
            _ => (CostSource::Computed, cost.amount.as_str()),
        };
        assert_eq!(
            (cost.source, cost.amount.as_str()),
            (source, amount),
            "{provider}"
        );
        assert_eq!(
            cost.prices.is_some(),
            source == CostSource::Computed,
            "{provider}"
        );
        assert_eq!(cost.requests, 6);

        // The record has the provider's id. No file has the key or a word of
        // what was asked and answered.
        let files = pumas.files();
        assert!(holds(&files, request_id(provider)), "{provider}");
        for secret in [KEY, PROMPT, ANSWER] {
            assert!(!holds(&files, secret), "{provider}: {secret}");
        }
    }
}

#[tokio::test]
async fn concurrent_requests_cannot_together_pass_a_limit() {
    for case in cases() {
        let pumas = Pumas::granted(&case).await;
        let provider = case.provider;
        // An answer that does not say what it used stays charged in full.
        let mut silent = answered(provider);
        let mut body: Value = serde_json::from_str(&silent.pieces[0]).unwrap();
        body.as_object_mut().unwrap().remove("usage");
        body.as_object_mut().unwrap().remove("usageMetadata");
        silent.pieces = vec![body.to_string()];
        pumas.api.answers_with(silent);
        let free = provider == "community-tokens-gateway";
        let unit = if free { "requests" } else { "usd" };
        let any = if free { json!(100) } else { json!("100") };
        pumas
            .set_budget(json!({"limit": {"unit": unit, "amount": any}}))
            .await;
        assert_eq!(pumas.ask(chat(&pumas.id)).await.0, 200, "{provider}");
        let budget = pumas.budget().await;
        let one: f64 = budget.spent.parse().unwrap();
        assert!(one > 0.0, "{provider}: {budget:?}");

        // Room for two and a half more.
        let limit = one * 3.5;
        let amount = if free {
            json!(3)
        } else {
            json!(format!("{limit:.9}"))
        };
        pumas
            .set_budget(json!({"id": budget.budget.id, "limit": {"unit": unit, "amount": amount}}))
            .await;
        pumas.api.posted();
        let asked = futures::future::join_all((0..8).map(|_| pumas.ask(chat(&pumas.id)))).await;
        let admitted = asked.iter().filter(|(status, _)| *status == 200).count();
        assert_eq!(admitted, 2, "{provider}: {asked:?}");
        assert_eq!(pumas.api.posted().len(), 2, "{provider}");
        for (_, body) in asked.iter().filter(|(status, _)| *status != 200) {
            assert_eq!(
                body["error"]["code"], "budget_exceeded",
                "{provider}: {body}"
            );
            let reason = body["error"]["message"].as_str().unwrap();
            for part in ["left", "per month", "resets at"] {
                assert!(reason.contains(part), "{provider}: {reason}");
            }
        }
        let budget = pumas.budget().await;
        assert!(budget.spent.parse::<f64>().unwrap() <= limit, "{budget:?}");
        if !free {
            let totals = pumas.report().await.totals;
            assert_eq!(
                totals.unsettled.map(|unsettled| unsettled.requests),
                Some(3)
            );
        }
    }
}

#[tokio::test]
async fn a_cap_holds_its_group_and_app_and_admits_nothing_a_budget_refuses() {
    for case in cases() {
        if case.provider == "community-tokens-gateway" {
            continue; // It is free, so no cost can pass a cap.
        }
        let pumas = Pumas::granted(&case).await;
        let mut silent = streamed(case.provider);
        silent.pieces.truncate(1);
        silent.end = End::Breaks;
        pumas.api.answers_with(silent);
        pumas
            .set_budget(json!({"limit": {"unit": "usd", "amount": "100"}}))
            .await;
        let request = with(chat(&pumas.id), "stream", json!(true));
        pumas.stream(CHAT, request.clone()).await;
        let budget = pumas.budget().await;
        let one: f64 = budget.spent.parse().unwrap();
        let ask = |headers: Vec<(&'static str, String)>| {
            let (pumas, request) = (&pumas, request.clone());
            async move {
                let headers: Vec<_> = headers.iter().map(|(n, v)| (*n, v.as_str())).collect();
                let response = pumas.request(None, &headers, CHAT, Some(request)).await;
                let status = response.status().as_u16();
                (status, read(response).await)
            }
        };
        let two = format!("{:.9}", one * 2.5);
        for (cap, value, label) in [
            ("x-pumas-group-max-cost", two.clone(), "x-pumas-group"),
            (
                "x-pumas-app-max-cost",
                format!("{two}; period=day"),
                "x-pumas-app",
            ),
        ] {
            let headers = vec![(cap, value), (label, "batch".to_owned())];
            let asked = futures::future::join_all((0..6).map(|_| ask(headers.clone()))).await;
            let admitted = asked.iter().filter(|(status, _)| *status == 200).count();
            assert_eq!(admitted, 2, "{} {cap}: {asked:?}", case.provider);
            let refused = asked.iter().filter(|(status, _)| *status == 402).count();
            assert_eq!(refused, 4, "{} {cap}: {asked:?}", case.provider);
        }
        // One request's own.
        pumas.api.posted();
        let less = format!("{:.9}", one / 2.0);
        let (status, body) = ask(vec![("x-pumas-max-cost", less)]).await;
        assert_eq!(status, 402, "{body}");
        assert!(body.contains("x-pumas-max-cost"), "{body}");
        let (status, body) = ask(vec![("x-pumas-max-cost", "lots".into())]).await;
        assert_eq!(status, 400, "{body}");
        // A generous cap opens nothing.
        let limit = json!({"unit": "usd", "amount": "0.000000001"});
        pumas
            .set_budget(json!({"id": budget.budget.id, "limit": limit}))
            .await;
        let (status, body) = ask(vec![("x-pumas-max-cost", "50".into())]).await;
        assert_eq!(status, 402, "{body}");
        assert!(pumas.api.posted().is_empty());
    }
}

#[tokio::test]
async fn what_cannot_be_bounded_is_refused_under_a_cost_budget_before_any_call() {
    for mut case in cases() {
        if case.provider == "community-tokens-gateway" {
            continue;
        }
        // The price list has gone, or the entry has no price.
        case.page = case.page.map(|_| "<p>Moved</p>");
        if case.provider == "openrouter" {
            let entry = case.list.1["data"][0].as_object_mut().unwrap();
            entry.remove("pricing");
        }
        let pumas = Pumas::granted(&case).await;
        pumas.api.answers_with(answered(case.provider));
        pumas
            .set_budget(json!({"limit": {"unit": "usd", "amount": "100"}}))
            .await;
        let (status, body) = pumas.ask(chat(&pumas.id)).await;
        assert_eq!(status, 402, "{}: {body}", case.provider);
        assert_eq!(body["error"]["code"], "budget_exceeded");
        assert!(!body.to_string().contains("max_tokens"), "{body}");
        let reason = body["error"]["message"].as_str().unwrap();
        assert!(reason.contains("no bound"), "{}: {reason}", case.provider);
        assert!(pumas.api.posted().is_empty());

        // Without a budget the owner may send it. Its cost is unknown, not
        // zero, unless the provider reports it.
        let id = pumas.budget().await.budget.id;
        let ledger = pumas.state.api.usage_ledger().unwrap();
        ledger.remove_budget(&id).await.unwrap();
        assert_eq!(pumas.ask(chat(&pumas.id)).await.0, 200);
        let totals = pumas.report().await.totals;
        if case.provider == "openrouter" {
            assert_eq!(totals.cost[0].source, CostSource::ProviderReported);
        } else {
            assert_eq!((totals.unknown_cost, totals.cost.len()), (1, 0));
        }
    }
}

#[tokio::test]
async fn a_broken_stream_says_so_and_stays_charged() {
    for case in cases() {
        let provider = case.provider;
        let pumas = Pumas::granted(&case).await;
        let whole = streamed(provider);
        let mut attempts = 0;
        for end in [End::Closes, End::Breaks] {
            // After the first event, and in the middle of one.
            let first = whole.pieces[0].clone();
            for pieces in [
                vec![],
                vec![first.clone()],
                vec![first[..first.len() / 2].into()],
            ] {
                pumas.api.answers_with(ModelAnswer {
                    pieces: pieces.clone(),
                    end,
                    ..whole.clone()
                });
                let request = with(chat(&pumas.id), "stream", json!(true));
                let response = pumas.request(None, &[], CHAT, Some(request)).await;
                let text = read(response).await;
                assert!(!text.contains("[DONE]"), "{provider} {end:?}: {text}");
                let last = events(&text).pop().unwrap();
                assert_eq!(last["error"]["type"], "pumas_error", "{provider}: {text}");
                assert_eq!(
                    last["error"]["code"], "transport_lost",
                    "{provider}: {text}"
                );
                attempts += 1;
                assert_eq!(pumas.api.posted().len(), 1, "it is sent once");
            }
        }
        // A whole answer that breaks off is no answer either.
        pumas.api.answers_with(ModelAnswer {
            pieces: vec![answered(provider).pieces[0][..20].into()],
            end: End::Breaks,
            ..answered(provider)
        });
        let response = pumas.request(None, &[], CHAT, Some(chat(&pumas.id))).await;
        assert_eq!(response.status(), 502);
        assert_eq!(response.headers()["x-should-retry"], "false");
        read(response).await;
        assert_eq!(pumas.api.posted().len(), 1);
        attempts += 1;

        let totals = pumas.report().await.totals;
        assert_eq!(
            totals.outcomes,
            [(Outcome::Unknown, attempts)].into(),
            "{provider}"
        );
        if provider != "community-tokens-gateway" {
            let unsettled = totals.unsettled.unwrap();
            assert_eq!(unsettled.requests, attempts, "{provider}");
            assert!(unsettled.amounts["USD"].parse::<f64>().unwrap() > 0.0);
        }
        assert!(totals.cost.is_empty(), "{provider}: {:?}", totals.cost);
    }
}

#[tokio::test]
async fn a_refusal_is_told_once_without_the_key_and_with_when_to_come_back() {
    for case in cases() {
        let provider = case.provider;
        let pumas = Pumas::granted(&case).await;
        let ledger = pumas.state.api.usage_ledger().unwrap();
        for (status, retry_after, expected, code, released) in [
            (400, None, 400, "invalid_request", true),
            (401, None, 503, "capability_unavailable", true),
            (404, None, 404, "model_not_found", true),
            (410, None, 503, "capability_unavailable", true),
            (500, None, 502, "provider_failure", false),
            (503, None, 502, "provider_failure", true),
            // The last: until its time the model list is not read again.
            (429, Some("90"), 429, "rate_limited", true),
        ] {
            let words = format!("Incorrect API key provided: {KEY}. See your account");
            pumas.api.answers_with(ModelAnswer {
                status,
                headers: [("content-type", "application/json".to_owned())]
                    .into_iter()
                    .chain(retry_after.map(|after| ("retry-after", after.to_owned())))
                    .collect(),
                pieces: vec![json!({"error": {"message": words, "code": KEY}}).to_string()],
                end: End::Closes,
            });
            let response = pumas.request(None, &[], CHAT, Some(chat(&pumas.id))).await;
            let what = format!("{provider} HTTP {status}");
            assert_eq!(response.status(), expected, "{what}");
            let headers = response.headers().clone();
            let body = read(response).await;
            assert!(
                !body.contains(KEY) && !format!("{headers:?}").contains(KEY),
                "{what}: {body}"
            );
            let error: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(error["error"]["code"], code, "{what}: {body}");
            assert_eq!(pumas.api.posted().len(), 1, "{what}: it is sent once");
            if retry_after.is_some() {
                let after: u64 = headers["retry-after"].to_str().unwrap().parse().unwrap();
                assert!((80..=90).contains(&after), "{after}");
                // Until then no request is sent.
                let (again, body) = pumas.ask(chat(&pumas.id)).await;
                assert_eq!(again, 429, "{body}");
                assert!(pumas.api.posted().is_empty());
            } else {
                assert_eq!(headers["x-should-retry"], "false", "{what}");
            }
            let totals = pumas.report().await.totals;
            assert!(totals.cost.is_empty(), "{what}");
            if provider != "community-tokens-gateway" {
                assert_eq!(totals.unsettled.is_none(), released, "{what}");
            }
            assert!(!holds(&pumas.files(), KEY), "{what}");
            let said = format!("\"refused_with\":{status}");
            assert_eq!(holds(&pumas.files(), &said), released, "{what}");
            let shown = format!("{:?}", pumas.state.remote_providers.list().await);
            assert!(!shown.contains(KEY), "{what}: {shown}");
            // A read that works ends the state the refusal left.
            let read = pumas.state.remote_providers.refresh(provider).await;
            assert_eq!(read.is_err(), retry_after.is_some(), "{what}");
            ledger.clear().await.unwrap();
        }
    }
}

#[tokio::test]
async fn an_error_or_false_figures_inside_an_answer_leave_it_unsettled() {
    let case = case("openrouter");
    let good = || serde_json::from_str::<Value>(&answered("openrouter").pieces[0]).unwrap();
    let usage = |usage: Value| with(good(), "usage", usage);
    for (body, status) in [
        (
            json!({"error": {"message": format!("no {KEY}"), "code": 502}}),
            502,
        ),
        // One choice failed, and says so in the provider's words.
        (
            json!({"choices": [{"index": 0, "finish_reason": "error",
                "message": {"role": "assistant", "content": "half"},
                "error": {"code": 502, "message": format!("no {KEY}")}}],
                "usage": openai_usage("openrouter")}),
            502,
        ),
        (json!({"choices": []}), 502),
        (json!([]), 502),
        // Paid on the owner's account with the model's host, which only that
        // host knows.
        (
            usage(
                json!({"prompt_tokens": 10, "completion_tokens": 20, "cost": 0,
                "is_byok": true, "cost_details": {"upstream_inference_cost": null}}),
            ),
            200,
        ),
        (
            usage(json!({"prompt_tokens": 0, "completion_tokens": 0, "cost": 0})),
            200,
        ),
        (
            usage(json!({"prompt_tokens": -1, "completion_tokens": 20})),
            200,
        ),
        (
            usage(json!({"prompt_tokens": "10", "completion_tokens": "20"})),
            200,
        ),
        (
            usage(json!({"prompt_tokens": 10, "completion_tokens": 0})),
            200,
        ),
        (usage(Value::Null), 200),
    ] {
        let pumas = Pumas::granted(&case).await;
        pumas.api.answers_with(ModelAnswer {
            pieces: vec![body.to_string()],
            ..answered("openrouter")
        });
        let (answered, reply) = pumas.ask(chat(&pumas.id)).await;
        assert_eq!(answered, status, "{body}: {reply}");
        assert!(!reply.to_string().contains(KEY), "{reply}");
        let totals = pumas.report().await.totals;
        assert_eq!(
            totals.unsettled.map(|unsettled| unsettled.requests),
            Some(1),
            "{body}"
        );
        assert!(totals.cost.is_empty(), "{body}");
    }

    // In the middle of a stream.
    let pumas = Pumas::granted(&case).await;
    let mut broken = streamed("openrouter");
    let error = json!({"id": "gen-1", "error": {"code": 502, "message": format!("it broke {KEY}")},
        "choices": [{"index": 0, "delta": {"content": ""}, "finish_reason": "error"}]});
    broken.pieces.truncate(2);
    broken.pieces.push(format!("data: {error}\n\n"));
    pumas.api.answers_with(broken);
    let request = with(chat(&pumas.id), "stream", json!(true));
    let text = pumas.stream(CHAT, request).await;
    assert!(!text.contains(KEY) && !text.contains("[DONE]"), "{text}");
    let last = events(&text).pop().unwrap();
    assert_eq!(last["error"]["code"], "provider_failure", "{text}");
    assert!(pumas.report().await.totals.unsettled.is_some());
    // The typed way tells the same reason.
    let text = pumas
        .stream(
            "/v1/model-operations",
            with(typed(&pumas.id), "stream", json!(true)),
        )
        .await;
    let last = events(&text).pop().unwrap();
    let reason = last["error"]["message"].as_str().unwrap();
    assert!(reason.contains("reported an error"), "{text}");
}

#[tokio::test]
async fn a_figure_above_the_reservation_is_kept_with_both() {
    let pumas = Pumas::granted(&case("openai")).await;
    let mut more = serde_json::from_str::<Value>(&answered("openai").pieces[0]).unwrap();
    more["usage"] = json!({"prompt_tokens": 10, "completion_tokens": 5000});
    pumas.api.answers_with(ModelAnswer {
        pieces: vec![more.to_string()],
        ..answered("openai")
    });
    assert_eq!(pumas.ask(chat(&pumas.id)).await.0, 200);
    let overruns = pumas.report().await.totals.overruns.unwrap();
    assert_eq!(overruns.requests, 1);
    assert_eq!(overruns.charged["USD"], "0.010005");
    assert_ne!(overruns.reserved["USD"], overruns.charged["USD"]);
}

#[tokio::test]
async fn a_stream_without_an_end_is_broken_off_and_a_caller_that_leaves_ends_it() {
    let pumas = Pumas::granted(&case("openai")).await;
    let mut endless = streamed("openai");
    let filler = format!(
        "data: {}\n\n",
        json!({"choices": [], "filler": "x".repeat(1 << 20)})
    );
    endless.pieces = vec![filler];
    endless.end = End::Repeats;
    pumas.api.answers_with(endless);
    let request = with(chat(&pumas.id), "stream", json!(true));
    let text = pumas.stream(CHAT, request.clone()).await;
    let last = events(&text).pop().unwrap();
    assert_eq!(last["error"]["code"], "response_limit");
    closed(&pumas).await;

    // One line that never ends.
    let mut endless = streamed("openai");
    endless.pieces = vec!["x".repeat(1 << 20)];
    endless.end = End::Repeats;
    pumas.api.answers_with(endless);
    let text = pumas.stream(CHAT, request.clone()).await;
    let last = events(&text).pop().unwrap();
    assert_eq!(last["error"]["code"], "response_limit");
    closed(&pumas).await;

    // The caller leaves while the provider is silent: before the first byte
    // of the answer, and after it.
    let mut silent = streamed("openai");
    silent.pieces.truncate(1);
    silent.end = End::Hangs;
    pumas.api.answers_with(silent);
    let response = pumas.request(None, &[], CHAT, Some(request)).await;
    let mut body = response.into_body().into_data_stream();
    use futures::StreamExt;
    let first = body.next().await.unwrap().unwrap();
    assert!(!first.is_empty());
    drop(body);
    closed(&pumas).await;
    let totals = pumas.report().await.totals;
    assert_eq!(totals.requests, 3);
    assert_eq!(totals.unsettled.unwrap().requests, 3);
}

/// Wait until the provider's server has no answer to send any more.
async fn closed(pumas: &Pumas) {
    let open = || pumas.api.open.load(std::sync::atomic::Ordering::SeqCst);
    for _ in 0..500 {
        if open() == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the request to the provider goes on");
}

#[tokio::test]
async fn a_key_spends_only_its_own_budget_and_a_connector_nothing() {
    let pumas = Pumas::granted(&case("openrouter")).await;
    pumas.api.answers_with(answered("openrouter"));
    let policy = pumas.state.api.access_policy().unwrap();
    let issued = policy.create_endpoint_key("Laptop", None).await.unwrap();
    let key = issued.key.expose();
    let principal = Principal::EndpointKey(issued.record.id.clone());
    pumas.grant(principal.clone(), ModelSelector::AllRemote {});
    let ask = |request: Value| pumas.send(Some(key), CHAT, Some(request));
    let (status, body) = ask(chat(&pumas.id)).await;
    assert_eq!(
        (status, &body["error"]["code"]),
        (403, &json!("access_denied")),
        "{body}"
    );
    let limit = json!({"unit": "requests", "amount": 1});
    pumas
        .set_budget(json!({"principal": principal.to_string(), "limit": limit}))
        .await;
    // Only the owner may send what Pumas cannot price.
    let (status, body) = ask(with(chat(&pumas.id), "plugins", json!([{"id": "web"}]))).await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(ask(chat(&pumas.id)).await.0, 200);
    let (status, body) = ask(chat(&pumas.id)).await;
    assert_eq!(status, 402, "{body}");
    // The owner's own requests are not held to it.
    assert_eq!(pumas.ask(chat(&pumas.id)).await.0, 200);

    // Another model than the one that was granted cannot be reached through
    // a field of the request, by anyone.
    for (field, value) in [
        ("models", json!(["example/other"])),
        ("route", json!("fallback")),
        ("preset", json!("other")),
    ] {
        let (status, body) = pumas.ask(with(chat(&pumas.id), field, value)).await;
        assert_eq!(status, 400, "{field}: {body}");
    }
    // The price the request was reserved at is the most it may cost.
    let posted = pumas.api.posted();
    assert_eq!(posted.len(), 2);
    let cap = json!({"prompt": 2.0, "completion": 4.0, "request": 0.0});
    let sent = &posted[0].body["provider"]["max_price"];
    assert_eq!(
        (&sent["prompt"], &sent["completion"]),
        (&cap["prompt"], &cap["completion"])
    );

    // A connector needs more than a grant and a budget.
    let connector = Principal::Plugin("community-tokens".into());
    policy.set_plugin("community-tokens", None).unwrap();
    let one = pumas.id.parse().unwrap();
    pumas.grant(connector.clone(), ModelSelector::Model { model: one });
    let limit = json!({"unit": "usd", "amount": "5"});
    pumas
        .set_budget(json!({"principal": connector.to_string(), "limit": limit}))
        .await;
    let caller = Caller::from(connector);
    let model = pumas.state.remote_providers.model(&pumas.id).unwrap();
    let denial = remote_models::denied(&pumas.state, &model, &policy, &caller, &[]).unwrap();
    assert!(denial.reason.contains("not accepted"), "{}", denial.reason);
    assert!(remote_models::granted(&pumas.state, &policy, &caller).is_empty());
}

#[tokio::test]
async fn embeddings_images_and_completions_go_to_their_endpoints() {
    let pumas = Pumas::granted(&case("openai")).await;
    let mut answer = answered("openai");
    answer.pieces = vec![json!({"object": "list", "model": "example",
        "data": [{"object": "embedding", "index": 0, "embedding": [0.5, 0.25]}],
        "usage": {"prompt_tokens": 10, "total_tokens": 10}})
    .to_string()];
    pumas.api.answers_with(answer.clone());
    let request = json!({"model": pumas.id, "input": PROMPT});
    let (status, body) = pumas.send(None, "/v1/embeddings", Some(request)).await;
    assert_eq!(
        (status, &body["data"][0]["embedding"]),
        (200, &json!([0.5, 0.25])),
        "{body}"
    );
    let operation = json!({"contract_version": 1, "request_id": "r1", "model": pumas.id,
        "input": {"kind": "text", "text": PROMPT}, "output": "embeddings_float32"});
    let (status, body) = pumas
        .send(None, "/v1/model-operations", Some(operation))
        .await;
    assert_eq!(
        (status, &body["result"]["vectors"]),
        (200, &json!([[0.5, 0.25]])),
        "{body}"
    );
    assert!(pumas
        .api
        .posted()
        .iter()
        .all(|posted| posted.uri == "/v1/embeddings"));

    answer.pieces = vec![json!({"id": "cmpl-1", "object": "text_completion",
        "choices": [{"index": 0, "text": ANSWER, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 10, "completion_tokens": 20}})
    .to_string()];
    pumas.api.answers_with(answer.clone());
    let request = json!({"model": pumas.id, "prompt": PROMPT, "max_tokens": 5});
    let (status, body) = pumas.send(None, "/v1/completions", Some(request)).await;
    assert_eq!(
        (status, &body["choices"][0]["text"]),
        (200, &json!(ANSWER)),
        "{body}"
    );
    assert_eq!(pumas.api.posted()[0].uri, "/v1/completions");

    answer.pieces = vec![
        json!({"created": 1, "data": [{"b64_json": "iVBORw0KGgoAAA=="}],
        "usage": {"input_tokens": 10, "output_tokens": 20, "total_tokens": 30}})
        .to_string(),
    ];
    pumas.api.answers_with(answer);
    let request = json!({"model": pumas.id, "prompt": PROMPT, "size": "512x512"});
    let (status, body) = pumas
        .send(None, "/v1/images/generations", Some(request))
        .await;
    assert_eq!(status, 200, "{body}");
    let operation = json!({"contract_version": 1, "request_id": "r1", "model": pumas.id,
        "input": {"kind": "text", "text": PROMPT}, "output": "png_base64",
        "options": {"kind": "image_generation", "width": 512, "height": 256}});
    let (status, body) = pumas
        .send(None, "/v1/model-operations", Some(operation))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["result"],
        json!({"kind": "image", "png_base64": "iVBORw0KGgoAAA=="})
    );
    let posted = pumas.api.posted();
    assert_eq!(posted[1].body["size"], "512x256");
    let totals = pumas.report().await.totals;
    assert_eq!(totals.requests, 5);
    assert_eq!(totals.usage[&pumas_library::usage::UsageUnit::Images], 2.0);
}

#[tokio::test]
async fn a_redirect_is_not_followed_and_the_key_stays_with_the_provider() {
    for case in cases() {
        let pumas = Pumas::granted(&case).await;
        let elsewhere = crate::handlers::remote_models::tests::Fixture::default();
        let origin = elsewhere.start().await;
        for status in [301, 302, 307, 308] {
            pumas.api.answers_with(ModelAnswer {
                status,
                headers: vec![("location", format!("{origin}/v1/chat/completions"))],
                pieces: vec![],
                end: End::Closes,
            });
            let (answered, body) = pumas.ask(chat(&pumas.id)).await;
            assert_eq!(answered, 502, "{} {status}: {body}", case.provider);
            assert_eq!(pumas.api.posted().len(), 1);
            assert!(elsewhere.posted().is_empty() && elsewhere.seen().is_empty());
        }
    }
}

#[tokio::test]
async fn what_a_request_cost_on_the_owners_own_account_counts() {
    let pumas = Pumas::granted(&case("openrouter")).await;
    let mut answer = serde_json::from_str::<Value>(&answered("openrouter").pieces[0]).unwrap();
    answer["usage"]["cost"] = json!(0.0001);
    answer["usage"]["is_byok"] = json!(true);
    answer["usage"]["cost_details"] = json!({"upstream_inference_cost": 0.002});
    pumas.api.answers_with(ModelAnswer {
        pieces: vec![answer.to_string()],
        ..answered("openrouter")
    });
    assert_eq!(pumas.ask(chat(&pumas.id)).await.0, 200);
    let totals = pumas.report().await.totals;
    assert_eq!(totals.known_cost["USD"], "0.0021");
}

#[tokio::test]
async fn a_stream_that_breaks_after_its_figures_stays_unsettled() {
    let error = json!({"error": {"code": 502, "message": "gone"}});
    for (last, end) in [
        (Some(format!("data: {error}\n\n")), End::Closes),
        (None, End::Breaks),
    ] {
        let pumas = Pumas::granted(&case("openrouter")).await;
        let mut answer = streamed("openrouter");
        assert!(answer.pieces.pop().unwrap().contains("[DONE]"));
        answer.pieces.extend(last);
        answer.end = end;
        pumas.api.answers_with(answer);
        let request = with(chat(&pumas.id), "stream", json!(true));
        let text = pumas.stream(CHAT, request).await;
        assert!(text.contains("pumas_error"), "{text}");
        let totals = pumas.report().await.totals;
        assert_eq!(totals.unsettled.unwrap().requests, 1);
        assert!(totals.cost.is_empty(), "{:?}", totals.cost);
    }
}

#[tokio::test]
async fn an_answer_that_never_finished_leaves_a_stream_unsettled() {
    let other = |finish: Value| {
        let choice = json!({"index": 1, "delta": {"content": "b"}, "finish_reason": finish});
        format!("data: {}\n\n", json!({"choices": [choice]}))
    };
    for (second, whole) in [
        (Some(other(Value::Null)), false),
        (Some(other(json!("stop"))), true),
        // Some providers give one answer however many are asked for.
        (None, true),
    ] {
        let pumas = Pumas::granted(&case("openrouter")).await;
        let mut answer = streamed("openrouter");
        if let Some(second) = second {
            answer.pieces.insert(0, second);
        }
        pumas.api.answers_with(answer);
        let request = with(with(chat(&pumas.id), "stream", json!(true)), "n", json!(2));
        let text = pumas.stream(CHAT, request).await;
        assert_eq!(text.contains("[DONE]"), whole, "{text}");
        assert_eq!(text.contains("pumas_error"), !whole, "{text}");
        let totals = pumas.report().await.totals;
        assert_eq!(totals.unsettled.is_none(), whole);
    }
}

#[tokio::test]
async fn images_in_an_answer_are_counted() {
    let image = json!({"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}});
    let pumas = Pumas::granted(&case("openrouter")).await;
    let mut whole = serde_json::from_str::<Value>(&answered("openrouter").pieces[0]).unwrap();
    whole["choices"][0]["message"]["images"] = json!([image, image]);
    pumas.api.answers_with(ModelAnswer {
        pieces: vec![whole.to_string()],
        ..answered("openrouter")
    });
    assert_eq!(pumas.ask(chat(&pumas.id)).await.0, 200);
    let mut answer = streamed("openrouter");
    let chunk = json!({"choices": [{"index": 0, "delta": {"images": [image]}}]});
    answer.pieces.insert(0, format!("data: {chunk}\n\n"));
    pumas.api.answers_with(answer);
    let request = with(chat(&pumas.id), "stream", json!(true));
    assert!(pumas.stream(CHAT, request).await.contains("[DONE]"));
    let totals = pumas.report().await.totals;
    assert_eq!(totals.usage[&pumas_library::usage::UsageUnit::Images], 3.0);
    assert!(totals.unsettled.is_none());
}

#[tokio::test]
async fn figures_that_turn_false_leave_a_stream_unsettled() {
    let pumas = Pumas::granted(&case("openrouter")).await;
    let mut answer = streamed("openrouter");
    let end = answer.pieces.pop().unwrap();
    let wrong = json!({"choices": [], "usage": {"prompt_tokens": 10, "completion_tokens": -1}});
    answer.pieces.push(format!("data: {wrong}\n\n"));
    answer.pieces.push(end);
    pumas.api.answers_with(answer);
    let request = with(chat(&pumas.id), "stream", json!(true));
    assert!(pumas.stream(CHAT, request).await.contains("[DONE]"));
    let totals = pumas.report().await.totals;
    assert_eq!(totals.unsettled.unwrap().requests, 1);
    assert!(totals.cost.is_empty(), "{:?}", totals.cost);
}

#[tokio::test]
async fn a_key_an_answer_repeats_reaches_nobody() {
    let pumas = Pumas::granted(&case("openrouter")).await;
    let escaped: String = KEY
        .chars()
        .map(|ch| format!("\\u{:04x}", ch as u32))
        .collect();
    let whole = answered("openrouter").pieces[0]
        .replace(ANSWER, &escaped)
        .replace("chatcmpl-01", KEY);
    pumas.api.answers_with(ModelAnswer {
        pieces: vec![whole],
        ..answered("openrouter")
    });
    let (status, body) = pumas.ask(chat(&pumas.id)).await;
    assert_eq!(status, 200);
    assert_eq!(body["choices"][0]["message"]["content"], "[API key]");
    assert!(!body.to_string().contains(KEY), "{body}");

    let mut answer = streamed("openrouter");
    let half = ANSWER.len() / 2;
    let cut = KEY.len() / 2;
    answer.pieces[0] = answer.pieces[0].replace(&ANSWER[..half], &KEY[..cut]);
    answer.pieces[1] = answer.pieces[1].replace(&ANSWER[half..], &KEY[cut..]);
    pumas.api.answers_with(answer);
    let request = with(chat(&pumas.id), "stream", json!(true));
    let text = pumas.stream(CHAT, request).await;
    let said: String = events(&text)
        .iter()
        .filter_map(|chunk| chunk["choices"][0]["delta"]["content"].as_str())
        .collect();
    assert!(said.contains("[API key]") && !said.contains(KEY), "{said}");
    pumas.report().await;
    assert!(!holds(&pumas.files(), KEY));
}

#[tokio::test]
async fn a_refusal_that_never_ends_is_told_and_others_hear_no_address() {
    let pumas = Pumas::granted(&case("openai")).await;
    pumas.api.answers_with(ModelAnswer {
        status: 500,
        pieces: vec!["{".into()],
        end: End::Hangs,
        ..answered("openai")
    });
    let asked = tokio::time::timeout(Duration::from_secs(60), pumas.ask(chat(&pumas.id)));
    assert_eq!(asked.await.unwrap().0, 502);
    closed(&pumas).await;

    let policy = pumas.state.api.access_policy().unwrap();
    let issued = policy.create_endpoint_key("Laptop", None).await.unwrap();
    let principal = Principal::EndpointKey(issued.record.id.clone());
    pumas.grant(principal.clone(), ModelSelector::AllRemote {});
    let limit = json!({"unit": "requests", "amount": 9});
    pumas
        .set_budget(json!({"principal": principal.to_string(), "limit": limit}))
        .await;
    let elsewhere = "http://elsewhere.example";
    let redirect = ModelAnswer {
        status: 307,
        headers: vec![("location", elsewhere.into())],
        pieces: vec![],
        end: End::Closes,
    };
    let breaks = ModelAnswer {
        pieces: vec!["{".into()],
        end: End::Breaks,
        ..answered("openai")
    };
    for answer in [redirect, breaks] {
        pumas.api.answers_with(answer);
        let key = Some(issued.key.expose());
        let (status, body) = pumas.send(key, CHAT, Some(chat(&pumas.id))).await;
        assert_eq!(status, 502, "{body}");
        let told = body.to_string();
        assert!(
            !told.contains("127.0.0.1") && !told.contains("elsewhere"),
            "{told}"
        );
    }
}

#[tokio::test]
async fn quitting_ends_a_request_and_keeps_what_it_may_cost() {
    // Before the first byte of an answer, and in the middle of one.
    for pieces in [0, 1] {
        let pumas = Pumas::granted(&case("openai")).await;
        pumas
            .set_budget(json!({"limit": {"unit": "usd", "amount": "100"}}))
            .await;
        let mut silent = streamed("openai");
        silent.pieces.truncate(pieces);
        silent.end = End::Hangs;
        pumas.api.answers_with(silent);
        let request = with(chat(&pumas.id), "stream", json!(true));
        let asked = async {
            let response = pumas.request(None, &[], CHAT, Some(request)).await;
            // A stream breaks off, for it has no end to tell.
            axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .is_ok()
        };
        let quit = async {
            while pumas.api.open.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            let held = pumas.budget().await;
            assert_ne!(held.reserved, "0.00");
            pumas.state.shutdown_request.request();
        };
        let both = async { tokio::join!(asked, quit) };
        let (whole, ()) = tokio::time::timeout(Duration::from_secs(20), both)
            .await
            .expect("quitting waits for no provider");
        assert!(!whole, "{pieces}");
        closed(&pumas).await;
        let totals = pumas.report().await.totals;
        assert_eq!(totals.outcomes, [(Outcome::Cancelled, 1)].into());
        assert_eq!(totals.unsettled.unwrap().requests, 1);
        // Nothing is held for it any more, and all of it is charged.
        let budget = pumas.budget().await;
        assert_eq!(budget.reserved, "0.00");
        assert!(budget.spent.parse::<f64>().unwrap() > 0.0, "{budget:?}");

        // A request that quitting stops before it is sent costs nothing.
        let (status, body) = pumas.ask(chat(&pumas.id)).await;
        assert_eq!(status, 502, "{body}");
        assert_eq!(pumas.budget().await.spent, budget.spent);
        assert_eq!(pumas.api.posted().len(), 1);
    }
}

#[tokio::test]
async fn a_text_operation_says_when_the_model_only_drew() {
    let image = json!([{"inlineData": {"mimeType": "image/png", "data": "AAAA"}}]);
    let answer = |stream: bool, parts: Value| {
        let mut answer = match stream {
            true => streamed("gemini"),
            false => answered("gemini"),
        };
        let mut event: Value = serde_json::from_str(&answered("gemini").pieces[0]).unwrap();
        event["candidates"][0]["content"] = json!({"role": "model", "parts": parts});
        event["candidates"][0]["finishReason"] = json!("STOP");
        event["usageMetadata"]["candidatesTokensDetails"] =
            json!([{"modality": "IMAGE", "tokenCount": 0}]);
        answer.pieces = vec![match stream {
            true => format!("data: {event}\n\n"),
            false => event.to_string(),
        }];
        answer
    };
    let pumas = Pumas::granted(&case("gemini")).await;
    let path = "/v1/model-operations";
    pumas.api.answers_with(answer(false, image.clone()));
    let (status, body) = pumas.send(None, path, Some(typed(&pumas.id))).await;
    assert_eq!(status, 502, "{body}");
    assert!(body.to_string().contains("no text"), "{body}");

    pumas.api.answers_with(answer(true, image));
    let request = with(typed(&pumas.id), "stream", json!(true));
    let text = pumas.stream(path, request).await;
    assert!(text.contains("no text"), "{text}");
    // Both were charged.
    assert_eq!(pumas.report().await.totals.requests, 2);
}

#[tokio::test]
async fn a_refusal_by_a_budget_says_that_no_limit_was_set() {
    let pumas = Pumas::granted(&case("openrouter")).await;
    pumas
        .set_budget(json!({"limit": {"unit": "usd", "amount": "0.0000001"}}))
        .await;
    let asked = |request| pumas.ask(request);
    let mut open = chat(&pumas.id);
    open.as_object_mut().unwrap().remove("max_tokens");
    let (status, body) = asked(open.clone()).await;
    assert_eq!(status, 402, "{body}");
    assert!(body.to_string().contains("sets no max_tokens"), "{body}");
    let (status, body) = asked(with(open.clone(), "max_tokens", json!(5))).await;
    assert_eq!(status, 402, "{body}");
    assert!(!body.to_string().contains("max_tokens"), "{body}");

    // A shorter answer is a request too.
    let pumas = Pumas::granted(&case("openrouter")).await;
    pumas
        .set_budget(json!({"limit": {"unit": "requests", "amount": 1}}))
        .await;
    pumas.api.answers_with(answered("openrouter"));
    assert_eq!(pumas.ask(chat(&pumas.id)).await.0, 200);
    open["model"] = json!(pumas.id);
    let (status, body) = pumas.ask(open).await;
    assert_eq!(status, 402, "{body}");
    assert!(!body.to_string().contains("max_tokens"), "{body}");
}

/// OpenRouter's list of the one model `example/one`, which has a price for web
/// searches and takes `parameters`.
fn searching(parameters: Value) -> Case {
    let mut case = case("openrouter");
    let entry = &mut case.list.1["data"][0];
    entry["pricing"]["web_search"] = json!("0.01");
    entry["supported_parameters"] = parameters;
    case
}

fn answers(pumas: &Pumas, provider: &str, edit: impl FnOnce(&mut Value)) {
    let mut answer = serde_json::from_str(&answered(provider).pieces[0]).unwrap();
    edit(&mut answer);
    pumas.api.answers_with(ModelAnswer {
        pieces: vec![answer.to_string()],
        ..answered(provider)
    });
}

#[tokio::test]
async fn a_search_price_alone_does_not_stop_a_budget_and_no_search_is_added() {
    let pumas = Pumas::granted(&searching(json!(["max_tokens", "tools"]))).await;
    pumas.api.answers_with(answered("openrouter"));
    pumas
        .set_budget(json!({"limit": {"unit": "usd", "amount": "1"}}))
        .await;
    let policy = pumas.state.api.access_policy().unwrap();
    let issued = policy.create_endpoint_key("Laptop", None).await.unwrap();
    let principal = Principal::EndpointKey(issued.record.id.clone());
    pumas.grant(principal.clone(), ModelSelector::AllRemote {});
    let limit = json!({"unit": "usd", "amount": "1"});
    pumas
        .set_budget(json!({"principal": principal.to_string(), "limit": limit}))
        .await;
    for key in [None, Some(issued.key.expose())] {
        let (status, body) = pumas.send(key, CHAT, Some(chat(&pumas.id))).await;
        assert_eq!(status, 200, "{body}");
    }
    let posted = pumas.api.posted();
    assert_eq!(posted.len(), 2);
    for request in &posted {
        let off = json!([{"id": "web", "enabled": false}]);
        assert_eq!(request.body["plugins"], off);
    }
    // A search that is asked for has no bound.
    for (field, value) in [
        ("plugins", json!([{"id": "web"}])),
        ("tools", json!([{"type": "openrouter:web_search"}])),
        ("web_search_options", json!({})),
    ] {
        let (status, body) = pumas.ask(with(chat(&pumas.id), field, value)).await;
        assert_eq!(status, 402, "{field}: {body}");
    }
    assert!(pumas.api.posted().is_empty());
}

#[tokio::test]
async fn a_model_that_searches_by_itself_is_refused_under_a_cost_budget() {
    let mut openai = case("openai");
    openai.list.1 = json!({"data": [{"id": "example-search", "created": 1_700_000_000}]});
    openai.model = "example-search";
    let openrouter = searching(json!(["max_tokens", "web_search_options"]));
    for case in [openai, openrouter] {
        let pumas = Pumas::granted(&case).await;
        answers(&pumas, case.provider, |answer| {
            let source = json!([{"type": "url_citation",
                "url_citation": {"url": "https://example.com", "title": "Example"}}]);
            answer["choices"][0]["message"]["annotations"] = source;
            if case.provider == "openrouter" {
                answer["usage"]["cost"] = json!(0.05);
            }
        });
        // The owner's own price does not make the searches free.
        let own = json!({"provider_id": case.provider, "owner_prices": {case.model: {
            "mode": "override", "prices": [{"unit": "input_token", "amount": "2"},
                {"unit": "output_token", "amount": "4"}]}}});
        for owner_price in [false, true] {
            if owner_price {
                let answer =
                    super::super::remote_providers::set_remote_provider(&pumas.state, &own);
                assert_eq!(answer.await.unwrap()["success"], true);
            }
            for limit in [
                json!({"unit": "usd", "amount": "100"}),
                json!({"unit": "tokens", "amount": 1_000_000}),
            ] {
                pumas.set_budget(json!({"limit": limit})).await;
                let (status, body) = pumas.ask(chat(&pumas.id)).await;
                assert_eq!(status, 402, "{}: {body}", case.provider);
                let reason = body["error"]["message"].as_str().unwrap();
                assert!(reason.contains("searches the web"), "{reason}");
                let id = pumas.budget().await.budget.id;
                let ledger = pumas.state.api.usage_ledger().unwrap();
                ledger.remove_budget(&id).await.unwrap();
            }
        }
        assert!(pumas.api.posted().is_empty());

        // A limit on the number of requests still works. What the searches
        // cost is recorded where the provider says so, and unknown elsewhere.
        pumas
            .set_budget(json!({"limit": {"unit": "requests", "amount": 1}}))
            .await;
        assert_eq!(pumas.ask(chat(&pumas.id)).await.0, 200);
        assert_eq!(pumas.ask(chat(&pumas.id)).await.0, 402);
        let totals = pumas.report().await.totals;
        if case.provider == "openrouter" {
            assert_eq!(totals.known_cost["USD"], "0.05");
        } else {
            assert_eq!((totals.unknown_cost, totals.cost.len()), (1, 0));
        }
    }
}

/// A search nobody asked for, by a model of which it is not known, is never
/// taken for a request that cost only its tokens.
#[tokio::test]
async fn a_search_that_happened_all_the_same_is_not_left_out_of_the_cost() {
    type Edit = fn(&mut Value);
    let ways: [(&str, Edit); 4] = [
        ("openrouter", |answer| {
            answer["usage"]["server_tool_use_details"] = json!({"web_search_requests": 2});
            answer["usage"].as_object_mut().unwrap().remove("cost");
        }),
        ("openai", |answer| {
            answer["choices"][0]["message"]["annotations"] = json!([{"type": "url_citation"}]);
        }),
        ("anthropic", |answer| {
            answer["usage"]["server_tool_use"] = json!({"web_search_requests": 1});
        }),
        ("gemini", |answer| {
            answer["candidates"][0]["groundingMetadata"] = json!({"webSearchQueries": ["a"]});
        }),
    ];
    for (provider, edit) in ways {
        let pumas = Pumas::granted(&case(provider)).await;
        pumas
            .set_budget(json!({"limit": {"unit": "usd", "amount": "1"}}))
            .await;
        answers(&pumas, provider, edit);
        assert_eq!(pumas.ask(chat(&pumas.id)).await.0, 200, "{provider}");
        let totals = pumas.report().await.totals;
        assert_eq!(totals.unsettled.unwrap().requests, 1, "{provider}");
        assert!(totals.known_cost.is_empty(), "{provider}");
    }
    // With the cost it states, all of it counts, above what was held too.
    let pumas = Pumas::granted(&case("openrouter")).await;
    answers(&pumas, "openrouter", |answer| {
        answer["usage"]["server_tool_use_details"] = json!({"web_search_requests": 2});
        answer["usage"]["cost"] = json!(0.05);
    });
    assert_eq!(pumas.ask(chat(&pumas.id)).await.0, 200);
    let totals = pumas.report().await.totals;
    assert_eq!(totals.known_cost["USD"], "0.05");
    assert_eq!(totals.overruns.unwrap().requests, 1);
}

/// A router can ask several models and let them search, whatever the owner
/// says it costs.
#[tokio::test]
async fn a_router_is_refused_under_a_budget_in_dollars_or_tokens() {
    let mut case = case("openrouter");
    case.list.1["data"][0]["pricing"] = json!({"prompt": "-1", "completion": "-1"});
    let pumas = Pumas::granted(&case).await;
    pumas.api.answers_with(answered("openrouter"));
    let own = json!({"provider_id": "openrouter", "owner_prices": {case.model: {
        "mode": "override", "prices": [{"unit": "input_token", "amount": "2"},
            {"unit": "output_token", "amount": "4"}]}}});
    let answer = super::super::remote_providers::set_remote_provider(&pumas.state, &own);
    assert_eq!(answer.await.unwrap()["success"], true);
    let ledger = pumas.state.api.usage_ledger().unwrap();
    for limit in [
        json!({"unit": "usd", "amount": "100"}),
        json!({"unit": "tokens", "amount": 1_000_000}),
    ] {
        pumas.set_budget(json!({"limit": limit})).await;
        let (status, body) = pumas.ask(chat(&pumas.id)).await;
        assert_eq!(status, 402, "{body}");
        assert!(body.to_string().contains("which models"), "{body}");
        let id = pumas.budget().await.budget.id;
        ledger.remove_budget(&id).await.unwrap();
    }
    assert!(pumas.api.posted().is_empty());
    assert_eq!(pumas.ask(chat(&pumas.id)).await.0, 200);
}
