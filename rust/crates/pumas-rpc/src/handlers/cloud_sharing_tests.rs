//! A cloud model shared through a connector, from the owner's settings to the
//! provider: the shipped Community Tokens manifest with a fake ct-agent, the
//! real access policy, ledger, listener and request path, and a provider's
//! server on this machine. The names and prices are invented.

use super::*;
use crate::connector_supervisor::tests::install_fake;
use crate::connector_supervisor::{
    AppConnectorHost, Command, ConnectorSupervisor, SupervisorConfig,
};
use crate::contract::{ConnectorModelPick, SetConnectorPolicyParams};
use crate::handlers::remote_models::tests::{cases, Case, End, ModelAnswer, Pumas, KEY};
use pumas_app_manager::source_build::HostTools;
use pumas_library::access::ModelSelector;
use pumas_library::usage::{Outcome, UsageFilter, UsageReportQuery};
use serde_json::{json, Value};
use std::time::Duration;

const CONNECTOR: &str = "community-tokens";
const PRINCIPAL: &str = "plugin:community-tokens";
/// 2000 tokens at $2 and 2000 at $4 a million.
const MOST: &str = "0.012";

fn case(provider: &str) -> Case {
    let mut cases = cases().into_iter();
    cases.find(|case| case.provider == provider).unwrap()
}

/// A whole answer that OpenRouter says did cost `cost`.
fn answer(cost: f64) -> ModelAnswer {
    let body = json!({
        "id": "gen-1", "provider": "Example Host", "object": "chat.completion", "created": 1,
        "model": "example/one",
        "choices": [{"index": 0, "finish_reason": "stop",
            "message": {"role": "assistant", "content": "hello"}}],
        "usage": {"prompt_tokens": 10, "completion_tokens": 20, "total_tokens": 30, "cost": cost},
    });
    ModelAnswer {
        status: 200,
        headers: vec![
            ("content-type", "application/json".into()),
            ("x-account", "the-owner".into()),
        ],
        pieces: vec![body.to_string()],
        end: End::Closes,
    }
}

/// An answer that starts and then waits.
fn endless() -> ModelAnswer {
    let chunk = json!({"id": "gen-1", "object": "chat.completion.chunk", "created": 1,
        "model": "example/one",
        "choices": [{"index": 0, "delta": {"role": "assistant", "content": "he"}}]});
    ModelAnswer {
        headers: vec![("content-type", "text/event-stream".into())],
        pieces: vec![format!("data: {chunk}\n\n")],
        end: End::Hangs,
        ..answer(0.0)
    }
}

struct Sharing {
    pumas: Pumas,
    supervisor: ConnectorSupervisor,
    client: reqwest::Client,
}

fn supervise(pumas: &Pumas) -> ConnectorSupervisor {
    let state = &pumas.state;
    ConnectorSupervisor::start(
        SupervisorConfig {
            connectors_dir: pumas.root.path().join("connectors"),
            registry: state.plugin_registry.clone(),
            secrets: state.api.secret_store(),
            access: state.api.access_policy().unwrap(),
            usage: state.api.usage_ledger().unwrap(),
            tools: HostTools {
                git: None,
                go: None,
                path: Default::default(),
            },
            github: None,
            download_site: None,
        },
        Arc::new(AppConnectorHost::new(state)),
    )
}

fn budget(amount: &str) -> Value {
    json!({"principal": PRINCIPAL, "limit": {"unit": "usd", "amount": amount}})
}

impl Sharing {
    /// The connector enrolled and sharing nothing.
    async fn start(case: &Case) -> Self {
        let pumas = Pumas::start(case).await;
        pumas.api.answers_with(answer(0.001));
        install_fake(&pumas.root.path().join("connectors").join(CONNECTOR));
        let sharing = Self {
            supervisor: supervise(&pumas),
            pumas,
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
        };
        let version = sharing.status()["policy"]["notice_version"]
            .as_str()
            .unwrap()
            .to_owned();
        sharing.does(Command::AcceptNotice { version }).await;
        let endpoints = json!({"connector_id": CONNECTOR, "allowed_endpoints": ["chat"]});
        let endpoints = serde_json::from_value(endpoints).unwrap();
        sharing.does(Command::SetPolicy(Box::new(endpoints))).await;
        sharing
            .does(Command::StartEnrollment {
                invite_code: "INVITE1".into(),
                server: Some("http://127.0.0.1:9".into()),
            })
            .await;
        sharing
            .wait("enrolment", |it| it["enrolment"]["state"] == "enrolled")
            .await;
        sharing
    }

    /// The case's model shared under a budget of `amount`, as `cloudy`.
    async fn sharing(amount: &str) -> Self {
        let sharing = Self::start(&case("openrouter")).await;
        sharing.accept_notice().await;
        sharing.pumas.set_budget(budget(amount)).await;
        let picked = sharing.pick(Some("cloudy")).await;
        assert_eq!(picked["success"], true, "{picked}");
        sharing.turn(true).await;
        sharing
            .wait("the connector", |it| it["state"]["state"] == "online")
            .await;
        sharing
    }

    async fn turn(&self, enabled: bool) {
        let abort = false;
        self.does(Command::SetSharing { enabled, abort }).await;
    }

    async fn command(&self, command: Command) -> Value {
        serde_json::to_value(self.supervisor.command(CONNECTOR, command).await).unwrap()
    }

    async fn does(&self, command: Command) {
        let outcome = self.command(command).await;
        assert_eq!(outcome["success"], true, "{outcome}");
    }

    async fn pick(&self, alias: Option<&str>) -> Value {
        self.pick_id(&self.pumas.id, alias).await
    }

    async fn pick_id(&self, model_id: &str, alias: Option<&str>) -> Value {
        self.command(Command::SetPolicy(Box::new(SetConnectorPolicyParams {
            connector_id: CONNECTOR.into(),
            picked_models: None,
            picked_cloud_models: Some(vec![ConnectorModelPick {
                model_id: model_id.into(),
                alias: alias.map(str::to_owned),
            }]),
            allowed_endpoints: Some(vec!["chat".into()]),
            allow_tools: None,
            vouched_only: None,
        })))
        .await
    }

    async fn accept_notice(&self) {
        let (providers, _) = overview(&self.pumas.state, CONNECTOR).await.unwrap();
        let params = json!({"provider_id": providers[0].provider_id,
            "accept_sharing_notice": {"connector_id": CONNECTOR,
                "version": providers[0].notice.version}});
        let answer =
            super::super::remote_providers::set_remote_provider(&self.pumas.state, &params);
        let answer = answer.await.unwrap();
        assert_eq!(answer["success"], true, "{answer}");
    }

    fn status(&self) -> Value {
        serde_json::to_value(self.supervisor.status(CONNECTOR).unwrap()).unwrap()
    }

    fn picked(&self) -> Value {
        self.status()["policy"]["picked_cloud_models"][0].clone()
    }

    async fn wait(&self, what: &str, test: impl Fn(&Value) -> bool) {
        for _ in 0..1_500 {
            if test(&self.status()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out waiting for {what}: {:#}", self.status());
    }

    fn connector_file(&self, name: &str) -> String {
        let connectors = self.pumas.root.path().join("connectors");
        let file = connectors.join(CONNECTOR).join("instance").join(name);
        std::fs::read_to_string(file).unwrap_or_default()
    }

    /// A request as the connector sends it.
    fn at_listener(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let listener = self.status()["listener"].as_str().unwrap().to_owned();
        let secrets = self.connector_file("run.secrets");
        self.client
            .request(method, format!("{listener}{path}"))
            .bearer_auth(secrets.lines().nth(1).unwrap())
    }

    async fn listed(&self) -> Value {
        let request = self.at_listener(reqwest::Method::GET, "/v1/models");
        let list: Value = request.send().await.unwrap().json().await.unwrap();
        list["data"].clone()
    }

    async fn is_listed(&self) -> bool {
        !self.listed().await.as_array().unwrap().is_empty()
    }

    async fn call(&self, more: Value) -> (u16, Value) {
        let mut body = json!({"model": "cloudy", "max_tokens": 4096,
            "messages": [{"role": "user", "content": "the-prompt"}]});
        let fields = body.as_object_mut().unwrap();
        fields.extend(more.as_object().unwrap().clone());
        let request = self.at_listener(reqwest::Method::POST, "/v1/chat/completions");
        let answer = request.json(&body).send().await.unwrap();
        let status = answer.status().as_u16();
        (status, answer.json().await.unwrap_or_default())
    }

    async fn spent(&self) -> pumas_library::usage::BudgetStatus {
        let ledger = self.pumas.state.api.usage_ledger().unwrap();
        ledger.flush().await;
        ledger.budgets().await.unwrap().remove(0)
    }
}

fn on_this_host() -> bool {
    cfg!(all(target_os = "linux", target_arch = "x86_64"))
}

/// The exit criterion of ADR 0018's phase R5.
#[tokio::test(flavor = "multi_thread")]
async fn a_cloud_model_is_shared_only_under_the_connectors_own_budget_and_reported_under_it() {
    if !on_this_host() {
        return;
    }
    let sharing = Sharing::start(&case("openrouter")).await;
    let refused = async |code: &str, part: &str| {
        let outcome = sharing.pick(Some("cloudy")).await;
        assert_eq!(outcome["success"], false, "{code}: {outcome}");
        let reason = outcome["reason"].as_str().unwrap();
        assert!(reason.contains(part), "{reason}");
        assert_eq!(
            sharing.status()["policy"]["picked_cloud_models"],
            Value::Null,
            "{code}"
        );
    };
    refused("notice", "have not accepted").await;
    sharing.accept_notice().await;
    refused("budget", "set a budget in US dollars for").await;
    // Neither one for everybody nor one in requests is enough.
    let pumas = &sharing.pumas;
    pumas
        .set_budget(json!({"limit": {"unit": "usd", "amount": "50"}}))
        .await;
    pumas
        .set_budget(json!({"principal": PRINCIPAL, "limit": {"unit": "requests", "amount": 50}}))
        .await;
    refused("budget", "set a budget in US dollars for").await;
    pumas.set_budget(budget("0.011")).await;
    refused("small", "more than the whole budget").await;
    let ledger = pumas.state.api.usage_ledger().unwrap();
    for status in ledger.budgets().await.unwrap() {
        ledger.remove_budget(&status.budget.id).await.unwrap();
    }
    pumas.set_budget(budget("0.02")).await;

    let picked = sharing.pick(Some("cloudy")).await;
    assert_eq!(picked["success"], true, "{picked}");
    assert_eq!(
        sharing.picked(),
        json!({"model_id": pumas.id, "alias": "cloudy", "offered": true,
            "most_per_request": MOST})
    );
    sharing.turn(true).await;
    sharing
        .wait("the connector", |it| it["state"]["state"] == "online")
        .await;
    assert_eq!(sharing.listed().await[0]["id"], "cloudy");

    pumas.api.posted();
    let (status, body) = sharing.call(json!({})).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["choices"][0]["message"]["content"], "hello");
    assert_eq!(body["model"], "cloudy");
    for hidden in ["cost", "gen-1", "Example Host", "example/one"] {
        assert!(!body.to_string().contains(hidden), "{body}");
    }
    let posted = pumas.api.posted();
    assert_eq!(posted.len(), 1);
    // No longer than the answer whose cost was counted.
    assert_eq!(posted[0].body["max_tokens"], 2000, "{}", posted[0].body);

    ledger.flush().await;
    let report = ledger
        .report(UsageReportQuery {
            filter: UsageFilter {
                principal: Some(PRINCIPAL.into()),
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(report.totals.outcomes[&Outcome::Completed], 1);
    // One that is refused is still for a cloud model.
    let (status, _) = sharing.call(json!({"service_tier": "priority"})).await;
    assert_eq!(status, 400);
    ledger.flush().await;
    let refused = ledger
        .report(UsageReportQuery {
            filter: UsageFilter {
                principal: Some(PRINCIPAL.into()),
                execution_location: Some(pumas_library::access::ExecutionLocation::Remote),
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(refused.totals.outcomes[&Outcome::Refused], 1);
    assert_eq!(report.totals.cost[0].amount, "0.001");
    assert_eq!(sharing.spent().await.spent, "0.001");
    sharing
        .wait("the usage", |it| it["session"]["tokens_out"] == 20)
        .await;

    // The connector has its own key and never the provider's.
    let root = pumas.root.path().join("connectors");
    let mut folders = vec![root];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else {
                let bytes = std::fs::read(&path).unwrap();
                let holds = bytes.windows(KEY.len()).any(|part| part == KEY.as_bytes());
                assert!(!holds, "{}", path.display());
                // An earlier Pumas would take it for a library model.
                let named = String::from_utf8_lossy(&bytes).contains(&pumas.id);
                assert!(!named, "{}", path.display());
            }
        }
    }
    sharing.supervisor.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn no_thinking_is_sent_as_openrouter_wants_it_to_models_that_take_it() {
    if !on_this_host() {
        return;
    }
    let sharing = Sharing::sharing("1").await;
    let (path, list) = case("openrouter").list;
    for (facts, sent) in [
        (json!({}), Value::Null),
        (
            json!({"supported_parameters": ["reasoning"], "reasoning": {"mandatory": true}}),
            Value::Null,
        ),
        (
            json!({"supported_parameters": ["reasoning"], "reasoning": {"mandatory": false}}),
            json!({"enabled": false}),
        ),
    ] {
        let mut list = list.clone();
        let entry = list["data"][0].as_object_mut().unwrap();
        entry.extend(facts.as_object().unwrap().clone());
        sharing.pumas.lists(path, list).await;
        sharing.pumas.api.posted();
        let (status, body) = sharing.call(json!({"think": false, "user": "me"})).await;
        assert_eq!(status, 200, "{facts}: {body}");
        let posted = sharing.pumas.api.posted();
        assert_eq!(posted.len(), 1);
        assert_eq!(posted[0].body["reasoning"], sent, "{facts}");
        assert!(posted[0].body.get("user").is_none());
    }
    sharing.supervisor.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_model_leaves_the_network_before_its_budget_refuses_and_returns_with_room() {
    if !on_this_host() {
        return;
    }
    let sharing = Sharing::sharing("0.0125").await;
    let api = &sharing.pumas.api;
    // Two of the longest requests do not fit; one waits for the other.
    api.answers_with(endless());
    let first = sharing.at_listener(reqwest::Method::POST, "/v1/chat/completions");
    let body = json!({"model": "cloudy", "stream": true,
        "messages": [{"role": "user", "content": "x"}]});
    let first = first.json(&body).send().await.unwrap();
    assert_eq!(first.status(), 200);
    let reserved: f64 = sharing.spent().await.reserved.parse().unwrap();
    assert!(reserved > 0.008 && reserved < 0.0125, "{reserved}");
    assert!(sharing.is_listed().await);
    let calls = (0..5).map(|_| sharing.call(json!({})));
    for (status, body) in futures::future::join_all(calls).await {
        assert_eq!((status, &body["error"]["code"]), (503, &json!("box_busy")));
    }
    drop(first);
    for _ in 0..500 {
        if sharing.spent().await.reserved == "0.00" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // What it did cost is not known, so the whole reservation is spent. The
    // longest request no longer fits.
    sharing
        .wait("the withdrawal", |it| {
            it["policy"]["picked_cloud_models"][0]["offered"] == false
        })
        .await;
    assert!(!sharing.is_listed().await);
    let refusal = sharing.picked()["refusal"].clone();
    assert_eq!(refusal["code"], "budget_spent", "{refusal}");
    assert!(refusal["reason"].as_str().unwrap().contains("resets"));
    api.posted();
    let (status, body) = sharing.call(json!({"max_tokens": 1})).await;
    assert_eq!(
        (status, &body["error"]["code"]),
        (503, &json!("model_unavailable"))
    );
    for hidden in ["budget", "$", "spent", "reset"] {
        assert!(!body.to_string().contains(hidden), "{body}");
    }
    assert!(api.posted().is_empty());

    // Room again: the owner raises it here; a reset is the ledger's test.
    let status = sharing.spent().await;
    let mut raised = serde_json::to_value(budget("1")).unwrap();
    raised["id"] = json!(status.budget.id);
    sharing.pumas.set_budget(raised).await;
    sharing
        .wait("the return", |it| {
            it["policy"]["picked_cloud_models"][0]["offered"] == true
        })
        .await;
    assert!(sharing.is_listed().await);
    sharing.supervisor.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn callers_at_once_cannot_spend_more_than_the_budget() {
    if !on_this_host() {
        return;
    }
    let sharing = Sharing::sharing("0.03").await;
    // Each costs all that was reserved for it.
    sharing.pumas.api.answers_with(answer(0.008));
    for _ in 0..4 {
        let calls = (0..8).map(|_| sharing.call(json!({})));
        futures::future::join_all(calls).await;
    }
    let status = sharing.spent().await;
    let spent: f64 = status.spent.parse().unwrap();
    assert!(spent > 0.0 && spent <= 0.03, "{status:?}");
    assert_eq!(status.reserved, "0.00");
    assert!(!sharing.is_listed().await);
    sharing.supervisor.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_running_call_ends_at_once_when_the_owner_takes_something_back() {
    if !on_this_host() {
        return;
    }
    for taken in ["provider", "grant", "budget", "connector"] {
        let sharing = Sharing::sharing("1").await;
        let pumas = &sharing.pumas;
        pumas.api.answers_with(endless());
        let call = sharing.at_listener(reqwest::Method::POST, "/v1/chat/completions");
        let body = json!({"model": "cloudy", "stream": true,
            "messages": [{"role": "user", "content": "x"}]});
        let call = call.json(&body).send().await.unwrap();
        assert_eq!(call.status(), 200, "{taken}");
        let policy = pumas.state.api.access_policy().unwrap();
        match taken {
            "provider" => {
                let off = json!({"provider_id": "openrouter", "enabled": false});
                super::super::remote_providers::set_remote_provider(&pumas.state, &off)
                    .await
                    .unwrap();
            }
            "grant" => {
                let grants = policy.grants_of(&PRINCIPAL.parse().unwrap());
                policy.remove_grant(&grants[0].id).unwrap();
            }
            "budget" => {
                let ledger = pumas.state.api.usage_ledger().unwrap();
                let id = ledger.budgets().await.unwrap()[0].budget.id.clone();
                ledger.remove_budget(&id).await.unwrap();
            }
            _ => sharing.turn(false).await,
        }
        let ended = tokio::time::timeout(Duration::from_secs(5), call.bytes()).await;
        assert!(ended.is_ok(), "{taken}: the call went on");
        assert!(ended.unwrap().is_err(), "{taken}: the answer looks whole");
        for _ in 0..500 {
            if pumas.api.open.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let open = pumas.api.open.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(open, 0, "{taken}: the provider still answers");
        sharing.supervisor.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_keeps_the_limits_and_a_price_that_goes_ends_the_offer() {
    if !on_this_host() {
        return;
    }
    let mut sharing = Sharing::sharing("0.02").await;
    sharing.pumas.api.answers_with(answer(0.009));
    assert_eq!(sharing.call(json!({})).await.0, 200);
    sharing.supervisor.shutdown().await;
    sharing.supervisor = supervise(&sharing.pumas);
    // Sharing never starts by itself.
    assert_ne!(sharing.status()["state"]["state"], "online");
    sharing.turn(true).await;
    sharing
        .wait("the connector", |it| it["state"]["state"] == "online")
        .await;
    assert_eq!(sharing.picked()["refusal"]["code"], "budget_spent");
    assert!(!sharing.is_listed().await);
    sharing
        .pumas
        .set_budget({
            let mut raised = budget("1");
            raised["id"] = json!(sharing.spent().await.budget.id);
            raised
        })
        .await;
    sharing
        .wait("the return", |it| {
            it["policy"]["picked_cloud_models"][0]["offered"] == true
        })
        .await;

    // The provider's list now has the model without a price, then with a
    // price that makes one request dearer than the whole budget, and then
    // not at all.
    let list = |pricing: Value| {
        json!({"data": [{"id": "example/one", "context_length": 2000,
            "architecture": {"input_modalities": ["text"], "output_modalities": ["text"]},
            "pricing": pricing}]})
    };
    for (list, code) in [
        (
            list(json!({"prompt": "-1", "completion": "-1"})),
            "cost_unknown",
        ),
        (
            list(json!({"prompt": "0.01", "completion": "0.01"})),
            "budget_too_small",
        ),
        (json!({"data": []}), "unknown_model"),
    ] {
        sharing.pumas.lists("/api/v1/models", list).await;
        sharing
            .wait(code, |it| {
                it["policy"]["picked_cloud_models"][0]["refusal"]["code"] == code
            })
            .await;
        assert!(!sharing.is_listed().await, "{code}");
        assert_eq!(sharing.call(json!({})).await.0, 503, "{code}");
    }
    sharing.supervisor.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_the_provider_says_about_the_account_does_not_reach_a_caller() {
    if !on_this_host() {
        return;
    }
    let sharing = Sharing::sharing("1").await;
    for (status, told) in [
        (400, 400),
        (401, 502),
        (402, 502),
        (403, 502),
        (429, 503),
        (500, 502),
    ] {
        // Asked anew: a refusal can also set the provider's state.
        sharing.pumas.lists_again().await;
        let error = json!({"error": {"code": status,
            "message": "account the-owner has $3 left for key fixture"}});
        sharing.pumas.api.answers_with(ModelAnswer {
            status,
            pieces: vec![error.to_string()],
            ..answer(0.0)
        });
        let (got, body) = sharing.call(json!({})).await;
        let text = body.to_string();
        for hidden in [
            "the-owner",
            "$3",
            "fixture",
            "OpenRouter",
            "openrouter",
            "budget",
        ] {
            assert!(!text.contains(hidden), "{status}: {text}");
        }
        assert!(got == told || got == 503, "{status}: {got} {text}");
    }
    sharing.supervisor.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_model_that_leads_back_is_never_offered_whatever_the_grants_say() {
    if !on_this_host() {
        return;
    }
    let sharing = Sharing::start(&case("community-tokens-gateway")).await;
    let pumas = &sharing.pumas;
    pumas.set_budget(budget("5")).await;
    sharing.accept_notice().await;
    let outcome = sharing.pick(Some("again")).await;
    assert_eq!(outcome["success"], false, "{outcome}");
    let reason = outcome["reason"].as_str().unwrap();
    assert!(reason.contains("round in a loop"), "{reason}");
    let params = json!({"principal": PRINCIPAL, "selector": {"kind": "model", "model": pumas.id}});
    let answer = super::super::access::set_access_grant(&pumas.state, &params).await;
    let answer = answer.unwrap();
    assert_eq!(answer["success"], false, "{answer}");
    assert!(answer.to_string().contains("round in a loop"), "{answer}");
    // Also when the policy holds such a grant, as one written by hand.
    let selector = ModelSelector::Model {
        model: pumas.id.parse().unwrap(),
    };
    pumas.grant(PRINCIPAL.parse().unwrap(), selector);
    let offer = offer_granted(&pumas.state, CONNECTOR, &pumas.id).await;
    assert_eq!(offer.unwrap_err().code, CloudSharingCode::LeadsBack);
    let policy = pumas.state.api.access_policy().unwrap();
    let model = pumas.state.remote_providers.model(&pumas.id).unwrap();
    let caller = crate::access::Caller::connector(CONNECTOR);
    let denial = remote_models::denied(&pumas.state, &model, &policy, &caller, &[]).unwrap();
    assert!(
        denial.reason.contains("round in a loop"),
        "{}",
        denial.reason
    );
    let (providers, models) = overview(&pumas.state, CONNECTOR).await.unwrap();
    assert!(providers[0].refused.is_some() && models.is_empty());
    sharing.supervisor.shutdown().await;
}

#[tokio::test]
async fn a_provider_at_an_address_the_owner_entered_is_not_shared() {
    let elsewhere = SharingProvider {
        id: "openai".into(),
        name: "Example".into(),
        is_on: true,
        notice: pumas_library::remote_providers::NoticeView {
            version: "1".into(),
            lines: Vec::new(),
            terms_url: String::new(),
            privacy_policy_url: String::new(),
            accepted: true,
            accepted_at: None,
        },
        shared_network: None,
        is_elsewhere: true,
        host: Some("gateway.example.org".into()),
    };
    let pumas = Pumas::start(&case("openai")).await;
    let state = &pumas.state;
    let refused = leads_back(state, &elsewhere).unwrap();
    assert!(refused.reason.contains("another address"), "{refused:?}");
    let own = |host: &str| SharingProvider {
        is_elsewhere: false,
        host: Some(host.into()),
        ..elsewhere.clone()
    };
    assert!(leads_back(state, &own("api.example.org")).is_none());
    let network = leads_back(state, &own("api.communitytokens.org")).unwrap();
    assert_eq!(network.code, CloudSharingCode::LeadsBack);
}

#[tokio::test]
async fn a_model_without_a_largest_request_is_not_shared() {
    for (provider, code) in [
        ("openai", Some(CloudSharingCode::CostUnknown)),
        // This one has a price for images it makes.
        ("gemini", Some(CloudSharingCode::NotTextChat)),
        ("ollama-cloud", Some(CloudSharingCode::CostUnknown)),
        ("anthropic", None),
        ("openrouter", None),
    ] {
        let pumas = Pumas::start(&case(provider)).await;
        let model = pumas.state.remote_providers.model(&pumas.id).unwrap();
        let refused = longest(&pumas.state, &model).err();
        assert_eq!(
            refused.as_ref().map(|it| it.code),
            code,
            "{provider}: {refused:?}"
        );
        let (_, models) = overview(&pumas.state, CONNECTOR).await.unwrap();
        assert_eq!(models[0].eligible, code.is_none(), "{provider}");
        assert_eq!(models[0].most_per_request.is_some(), code.is_none());
        // Gemini's tool calls go back only with a signature of Google's.
        assert_eq!(takes_tools(&pumas.state, &pumas.id), provider != "gemini");
    }
}

#[tokio::test]
async fn what_a_model_can_do_by_itself_has_to_have_a_limit_too() {
    let pumas = Pumas::start(&case("openrouter")).await;
    let state = &pumas.state;
    let is =
        |model: &DiscoveredRemoteModel| longest(state, model).map_err(|it| (it.code, it.reason));
    let list = |pricing: Value| {
        json!({"data": [{"id": "example/one", "context_length": 2000,
            "architecture": {"input_modalities": ["text"], "output_modalities": ["text"]},
            "pricing": pricing}]})
    };
    let model = || state.remote_providers.model(&pumas.id).unwrap();
    is(&model()).unwrap();
    let free = json!({"prompt": "0.000002", "completion": "0.000004", "web_search": "0"});
    pumas.lists("/api/v1/models", list(free)).await;
    is(&model()).unwrap();

    // The last price that could be read says nothing of today.
    let mut old = model();
    old.entry.model.pricing.as_mut().unwrap().stale_reason = Some("no answer".into());
    assert!(is(&old)
        .unwrap_err()
        .1
        .contains("could not be read: no answer"));

    // It may search with every request, and each search costs.
    let searching = json!({"prompt": "0.000002", "completion": "0.000004", "web_search": "0.01"});
    pumas.lists("/api/v1/models", list(searching)).await;
    let (code, reason) = is(&model()).unwrap_err();
    assert_eq!(code, CloudSharingCode::CostUnknown);
    assert!(reason.contains("web search"), "{reason}");
    // The owner's own price does not hide that.
    let own = json!({"provider_id": "openrouter", "owner_prices": {"example/one": {
        "mode": "override", "prices": [{"unit": "input_token", "amount": "2"},
            {"unit": "output_token", "amount": "4"}]}}});
    let answer = super::super::remote_providers::set_remote_provider(state, &own);
    assert_eq!(answer.await.unwrap()["success"], true);
    assert!(is(&model()).unwrap_err().1.contains("web search"));

    // One whose price the provider decides per request can be passed on to
    // any other, whatever price the owner gives.
    let router = json!({"prompt": "-1", "completion": "-1"});
    pumas.lists("/api/v1/models", list(router)).await;
    let (code, reason) = is(&model()).unwrap_err();
    assert_eq!(code, CloudSharingCode::CostUnknown);
    assert!(reason.contains("no fixed price"), "{reason}");
}

#[tokio::test]
async fn a_model_with_a_price_for_images_is_not_shared_as_text() {
    let pumas = Pumas::start(&case("anthropic")).await;
    let mut model = pumas.state.remote_providers.model(&pumas.id).unwrap();
    longest(&pumas.state, &model).unwrap();
    // As Gemini's: the list does not say what it makes, the prices do.
    model.entry.model.output_modalities = None;
    let pricing = model.entry.model.pricing.as_mut().unwrap();
    let output = pricing
        .prices
        .iter()
        .find(|it| it.unit == PriceUnit::OutputToken);
    let mut image = output.unwrap().clone();
    image.condition = Some(
        serde_json::from_value(json!({"description": "images", "modalities": ["image"]})).unwrap(),
    );
    pricing.prices.push(image);
    let refused = longest(&pumas.state, &model).unwrap_err();
    assert_eq!(refused.code, CloudSharingCode::NotTextChat);
}
