//! Cloud models in the `/v1` discovery routes, for the six shipped manifests
//! against servers on this machine. Names and prices are invented.

use crate::access::{authenticate, Caller};
use crate::handlers::test_support::{build_test_api_with_secrets, build_test_app_state_with_api};
use crate::handlers::FilesFor;
use crate::server::AppState;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use futures::StreamExt;
use pumas_library::access::{GrantRequest, ModelRef, ModelSelector, OperationName, Principal};
use pumas_library::models::{RuntimeEndpointUrl, ServedModelStatus};
use pumas_library::plugins::remote_provider::{PricingSource, RemoteProviderManifest};
use pumas_library::remote_providers::{CredentialChange, RemoteProviderChange, RemoteProviders};
use pumas_library::secret_store::SecretStore;
use pumas_library::usage::{GroupBy, Outcome, UsageReportQuery};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

pub(crate) const KEY: &str = "fixture-key-4711";

type Answers = BTreeMap<&'static str, (u16, Option<&'static str>, String)>;

/// How a provider's server ends an answer to a model request.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum End {
    Closes,
    /// The connection stays open and nothing more comes.
    Hangs,
    /// The connection breaks before the body ends.
    Breaks,
    /// The last piece is sent for ever.
    Repeats,
}

/// A provider's answer to a model request.
#[derive(Debug, Clone)]
pub(crate) struct ModelAnswer {
    pub(crate) status: u16,
    pub(crate) headers: Vec<(&'static str, String)>,
    pub(crate) pieces: Vec<String>,
    pub(crate) end: End,
}

/// A model request as a provider's server got it.
#[derive(Debug, Clone)]
pub(crate) struct Posted {
    pub(crate) uri: String,
    pub(crate) headers: HeaderMap,
    pub(crate) body: Value,
}

/// A provider's server: its answers by path, and the paths asked for.
#[derive(Clone, Default)]
pub(crate) struct Fixture {
    answers: Arc<Mutex<Answers>>,
    seen: Arc<Mutex<Vec<String>>>,
    model: Arc<Mutex<Option<ModelAnswer>>>,
    posted: Arc<Mutex<Vec<Posted>>>,
    /// Answers being sent, whose connection is still open.
    pub(crate) open: Arc<AtomicUsize>,
}

struct Open(Arc<AtomicUsize>);

impl Drop for Open {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl ModelAnswer {
    fn response(self, open: Arc<AtomicUsize>) -> Response {
        open.fetch_add(1, Ordering::SeqCst);
        let open = Open(open);
        let end = self.end;
        let last = self.pieces.last().cloned().unwrap_or_default();
        let pieces = self.pieces.into_iter().map(Ok::<_, std::io::Error>);
        let ending = futures::stream::unfold(open, move |open| {
            let last = last.clone();
            async move {
                match end {
                    End::Closes => None,
                    End::Hangs => std::future::pending().await,
                    End::Breaks => {
                        // What was sent before is read first.
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                        Some((Err(std::io::Error::other("fixture")), open))
                    }
                    End::Repeats => Some((Ok(last), open)),
                }
            }
        });
        let body = Body::from_stream(futures::stream::iter(pieces).chain(ending));
        let mut response = Response::builder().status(self.status);
        for (name, value) in self.headers {
            response = response.header(name, value);
        }
        response.body(body).unwrap()
    }
}

impl Fixture {
    fn on(&self, path: &'static str, body: impl ToString) {
        self.answers
            .lock()
            .unwrap()
            .insert(path, (200, None, body.to_string()));
    }

    fn fails(&self, path: &'static str, status: u16, retry_after: Option<&'static str>) {
        self.answers
            .lock()
            .unwrap()
            .insert(path, (status, retry_after, "{}".into()));
    }

    /// What every model request gets from now on.
    pub(crate) fn answers_with(&self, answer: ModelAnswer) {
        *self.model.lock().unwrap() = Some(answer);
    }

    /// The model requests since the last call.
    pub(crate) fn posted(&self) -> Vec<Posted> {
        std::mem::take(&mut self.posted.lock().unwrap())
    }

    pub(crate) fn seen(&self) -> Vec<String> {
        std::mem::take(&mut self.seen.lock().unwrap())
    }

    pub(crate) async fn start(&self) -> String {
        async fn answer(State(fixture): State<Fixture>, request: Request<Body>) -> Response {
            let (parts, body) = request.into_parts();
            let uri = parts.uri;
            fixture.seen.lock().unwrap().push(uri.path().to_owned());
            if parts.method == Method::POST {
                let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
                fixture.posted.lock().unwrap().push(Posted {
                    uri: uri.to_string(),
                    headers: parts.headers,
                    body: serde_json::from_slice(&body).unwrap(),
                });
                let model = fixture.model.lock().unwrap().clone();
                if let Some(model) = model {
                    return model.response(fixture.open);
                }
            }
            let answer = fixture.answers.lock().unwrap().get(uri.path()).cloned();
            let (status, retry_after, body) = answer.unwrap_or((404, None, "{}".into()));
            let mut response = (StatusCode::from_u16(status).unwrap(), body).into_response();
            if let Some(seconds) = retry_after {
                let headers = response.headers_mut();
                headers.insert("retry-after", seconds.parse().unwrap());
            }
            response
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().fallback(answer).with_state(self.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        origin
    }
}

macro_rules! page {
    ($name:literal) => {
        include_str!(concat!(
            "../../../pumas-core/src/remote_providers/fixtures/",
            $name
        ))
    };
}

pub(crate) struct Case {
    pub(crate) provider: &'static str,
    pub(crate) list: (&'static str, Value),
    pub(crate) page: Option<&'static str>,
    /// The path that checks the key, where the list needs none.
    probe: Option<&'static str>,
    pub(crate) model: &'static str,
    input_price: Option<&'static str>,
    price_source: &'static str,
}

pub(crate) fn cases() -> Vec<Case> {
    let case = |provider, path, list, model, input_price, price_source| Case {
        provider,
        list: (path, list),
        page: None,
        probe: None,
        model,
        input_price,
        price_source,
    };
    vec![
        Case {
            page: Some(page!("openai-pricing.md")),
            ..case(
                "openai",
                "/v1/models",
                json!({"data": [{"id": "example-mini", "created": 1700000000}]}),
                "example-mini",
                Some("0.5"),
                "price_list",
            )
        },
        Case {
            page: Some(page!("anthropic-pricing.md")),
            ..case(
                "anthropic",
                "/v1/models",
                json!({"data": [{"id": "example-large-1", "display_name": "Example Large 1",
                    "lifecycle": "active", "max_input_tokens": 1000, "max_tokens": 500}], "has_more": false}),
                "example-large-1",
                Some("7"),
                "price_list",
            )
        },
        Case {
            page: Some(page!("gemini-pricing.md")),
            ..case(
                "gemini",
                "/v1beta/models",
                json!({"models": [{"name": "models/example-flash", "displayName": "Example Flash",
                    "supportedGenerationMethods": ["generateContent", "countTokens"]}]}),
                "example-flash",
                Some("2"),
                "price_list",
            )
        },
        Case {
            probe: Some("/api/v1/key"),
            ..case(
                "openrouter",
                "/api/v1/models",
                json!({"data": [{"id": "example/one", "name": "One", "context_length": 2000,
                    "architecture": {"input_modalities": ["text", "image"],
                        "output_modalities": ["text"]},
                    "pricing": {"prompt": "0.000002", "completion": "0.000004"}}]}),
                "example/one",
                Some("2"),
                "catalog",
            )
        },
        Case {
            page: Some(page!("ollama-pricing.html")),
            probe: Some("/api/balance"),
            ..case(
                "ollama-cloud",
                "/api/tags",
                json!({"models": [{"name": "example-a:70b", "model": "example-a:70b",
                    "capabilities": ["completion"]}]}),
                "example-a:70b",
                Some("0.4"),
                "price_list",
            )
        },
        case(
            "community-tokens-gateway",
            "/v1/models",
            json!({"object": "list",
                "data": [{"id": "example-shared", "capabilities": ["chat"]}], "nodes": []}),
            "example-shared",
            None,
            "free",
        ),
    ]
}

pub(crate) struct Pumas {
    pub(crate) root: tempfile::TempDir,
    pub(crate) state: Arc<AppState>,
    pub(crate) api: Fixture,
    page: Fixture,
    pub(crate) id: String,
}

fn manifest(id: &str) -> RemoteProviderManifest {
    crate::plugins::registry()
        .remote_providers()
        .find(|manifest| manifest.id == id)
        .unwrap()
        .clone()
}

impl Pumas {
    /// Pumas with the case's provider turned on and read once.
    pub(crate) async fn start(case: &Case) -> Self {
        let root = tempfile::tempdir().unwrap();
        let (api, page) = (Fixture::default(), Fixture::default());
        api.on(case.list.0, &case.list.1);
        if let Some(probe) = case.probe {
            api.on(probe, "{}");
        }
        page.on("/pricing", case.page.unwrap_or_default());
        let mut manifest = manifest(case.provider);
        manifest.remote.base_url = api.start().await;
        if let PricingSource::PriceList(list) = &mut manifest.remote.pricing {
            list.url = format!("{}/pricing", page.start().await);
        }
        let (secrets, _) = SecretStore::in_memory();
        let api_with_secrets = build_test_api_with_secrets(root.path(), secrets).await;
        let mut state = build_test_app_state_with_api(root.path(), api_with_secrets).await;
        state.remote_providers = RemoteProviders::with_manifests(
            vec![manifest],
            &state.api.launcher_data_dir(),
            state.api.secret_store(),
            Arc::new(|_| None),
        );
        let pumas = Self {
            root,
            state: Arc::new(state),
            api,
            page,
            id: format!("{}:{}", case.provider, case.model),
        };
        pumas.turn_on(case.provider).await;
        pumas
    }

    async fn turn_on(&self, provider: &str) {
        let providers = &self.state.remote_providers;
        let notice = providers.list().await.remove(0).notice.version;
        let change = RemoteProviderChange {
            enabled: Some(true),
            accept_notice: Some(notice),
            credential: Some(CredentialChange::Save(KEY.into())),
            ..Default::default()
        };
        providers.set(provider, change).await.unwrap();
        let mut changes = providers.subscribe();
        while providers.list().await[0].refreshing {
            changes.changed().await.unwrap();
        }
    }

    /// The provider's model list is `list` from now on.
    #[cfg(unix)] // As the tests of connectors, which use it.
    pub(crate) async fn lists(&self, path: &'static str, list: Value) {
        self.api.on(path, list);
        self.lists_again().await;
    }

    /// Read the provider's list anew.
    #[cfg(unix)] // As the tests of connectors, which use it.
    pub(crate) async fn lists_again(&self) {
        let providers = &self.state.remote_providers;
        providers.refresh(self.provider()).await.unwrap();
        let mut changes = providers.subscribe();
        while providers.list().await[0].refreshing {
            changes.changed().await.unwrap();
        }
    }

    fn provider(&self) -> &str {
        self.id.split(':').next().unwrap()
    }

    /// An answer of the real routes behind the real caller check.
    pub(crate) async fn send(
        &self,
        key: Option<&str>,
        path: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        let response = self.request(key, &[], path, body).await;
        let status = response.status().as_u16();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    pub(crate) async fn request(
        &self,
        key: Option<&str>,
        headers: &[(&str, &str)],
        path: &str,
        body: Option<Value>,
    ) -> Response {
        let app = Router::new()
            .route("/v1/models", get(super::super::handle_openai_models))
            .route("/v1/served-models", get(super::super::handle_served_models))
            .route("/v1/capabilities", get(super::super::handle_capabilities))
            .route(
                "/v1/model-operations",
                post(super::super::handle_model_operations),
            )
            .route(
                "/v1/chat/completions",
                post(super::super::handle_openai_proxy),
            )
            .route(
                "/v1/images/generations",
                post(super::super::handle_openai_proxy),
            )
            .route("/v1/completions", post(super::super::handle_openai_proxy))
            .route("/v1/embeddings", post(super::super::handle_openai_proxy))
            .route("/v1/rerank", post(super::super::handle_openai_proxy))
            .layer(axum::middleware::from_fn_with_state(
                self.state.clone(),
                crate::request_record::record_request,
            ))
            .layer(axum::middleware::from_fn_with_state(
                self.state.clone(),
                authenticate,
            ))
            .with_state(self.state.clone());
        let mut request = Request::builder()
            .uri(path)
            .method(if body.is_some() { "POST" } else { "GET" })
            .header("content-type", "application/json");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        if let Some(key) = key {
            request = request.header("authorization", format!("Bearer {key}"));
        }
        let body = Body::from(body.map_or_else(String::new, |body| body.to_string()));
        app.oneshot(request.body(body).unwrap()).await.unwrap()
    }

    pub(crate) async fn get(&self, path: &str) -> Value {
        let (status, body) = self.send(None, path, None).await;
        assert_eq!(status, 200, "{path}: {body}");
        body
    }

    async fn capabilities(&self) -> (u16, Value) {
        let path = format!("/v1/capabilities?model={}", self.id);
        self.send(None, &path, None).await
    }

    pub(crate) fn grant(&self, principal: Principal, selector: ModelSelector) -> String {
        let policy = self.state.api.access_policy().unwrap();
        let grant = policy.set_grant(GrantRequest::new(principal, selector));
        grant.unwrap().id
    }

    /// Set a budget for each month, whose other parts `parts` gives.
    pub(crate) async fn set_budget(&self, parts: Value) {
        let mut budget = json!({"period": {"kind": "month"}});
        let fields = budget.as_object_mut().unwrap();
        fields.extend(parts.as_object().unwrap().clone());
        let ledger = self.state.api.usage_ledger().unwrap();
        let budget = serde_json::from_value(budget).unwrap();
        ledger.set_budget(budget).await.unwrap();
    }

    pub(crate) fn grant_to_owner(&self) -> String {
        self.grant(
            Principal::Owner,
            ModelSelector::Model {
                model: self.id.parse::<ModelRef>().unwrap(),
            },
        )
    }
}

fn requests(model: &str) -> [(&'static str, Value); 3] {
    [
        (
            "/v1/chat/completions",
            json!({"model": model, "messages": [{"role": "user", "content": "hi"}]}),
        ),
        (
            "/v1/images/generations",
            json!({"model": model, "prompt": "hi", "width": 512, "height": 512}),
        ),
        (
            "/v1/model-operations",
            json!({"contract_version": 1, "request_id": "r1", "model": model, "output": "text",
                "input": {"kind": "messages", "messages": [{"role": "user", "content": "hi"}]}}),
        ),
    ]
}

#[tokio::test]
async fn each_providers_model_is_listed_only_when_granted_with_its_price_and_source() {
    for case in cases() {
        let pumas = Pumas::start(&case).await;
        let (provider, id) = (case.provider, pumas.id.as_str());

        // On and read, and still in no list: nobody was granted it.
        assert!(pumas.state.remote_providers.model(id).is_some(), "{id}");
        assert_eq!(pumas.get("/v1/models").await["data"], json!([]), "{id}");
        assert_eq!(pumas.get("/v1/served-models").await["models"], json!([]));
        let (status, body) = pumas.capabilities().await;
        assert_eq!(status, 403, "{body}");
        assert_eq!(body["error"]["code"], "access_denied");
        for (path, request) in requests(id) {
            let (status, body) = pumas.send(None, path, Some(request)).await;
            assert_eq!(status, 403, "{path}: {body}");
        }

        let grant = pumas.grant_to_owner();
        let served = pumas.get("/v1/served-models").await["models"].clone();
        assert_eq!(served.as_array().unwrap().len(), 1, "{served}");
        let entry = &served[0];
        for (field, value) in [
            ("model", id),
            ("model_id", id),
            ("profile", provider),
            ("provider", provider),
            ("load_state", "remote"),
            ("execution_location", "remote"),
        ] {
            assert_eq!(entry[field], value, "{id} {field}");
        }
        let remote = &entry["remote"];
        assert_eq!(remote["provider_model_id"], case.model);
        assert_eq!(remote["state"], "reachable");
        assert!(remote["observed_at"].is_string());
        let source = remote["source"].as_str().unwrap();
        assert!(source.starts_with("http://127.0.0.1:"), "{source}");
        assert!(source.contains(case.list.0), "{source}");
        let pricing = &entry["pricing"];
        assert_eq!(pricing["source"], case.price_source, "{id}: {pricing}");
        assert!(pricing["observed_at"].is_string(), "{pricing}");
        let input =
            pricing["prices"].as_array().unwrap().iter().find(|price| {
                price["unit"] == "input_token" && price["condition"]["tier"].is_null()
            });
        assert_eq!(
            input.map(|price| price["amount"].as_str().unwrap()),
            case.input_price,
            "{id}: {pricing}"
        );
        // What can be asked for is what the provider's adapter can send.
        let chat = &entry["capabilities"][0];
        assert_eq!(chat["capability"], "chat_generation", "{id}: {entry}");
        for capability in entry["capabilities"].as_array().unwrap() {
            assert_eq!(capability["availability"]["state"], "available", "{id}");
        }
        assert_eq!(chat["streaming"], true);
        assert!(chat["input_formats"]
            .as_array()
            .unwrap()
            .contains(&json!("messages_text")));
        // OpenAI's list says nothing about what a model does.
        assert_eq!(remote["capabilities_stated"], provider != "openai", "{id}");

        let (status, described) = pumas.capabilities().await;
        assert_eq!(status, 200, "{described}");
        for field in ["remote", "pricing", "capabilities", "modalities", "profile"] {
            assert_eq!(described[field], entry[field], "{id} {field}");
        }

        let list = pumas.get("/v1/models").await;
        assert!(list.get("unavailable").is_none(), "{list}");
        let listed = &list["data"][0];
        assert_eq!(listed["id"], id);
        assert_eq!(listed["owned_by"], provider);
        assert_eq!(listed["provider"], provider);
        assert_eq!(listed["execution_location"], "remote");
        assert!(listed.get("engine").is_none() && listed.get("device").is_none());
        assert_eq!(listed["capabilities"][0], "chat", "{listed}");

        // Work its provider has no endpoint for is refused with the reason,
        // and no provider hears of it.
        pumas.api.seen();
        let rerank = json!({"model": id, "query": "hi", "documents": ["a"]});
        let (status, body) = pumas.send(None, "/v1/rerank", Some(rerank)).await;
        assert_eq!(status, 503, "{body}");
        let reason = body["error"]["message"].as_str().unwrap();
        assert!(reason.contains("no way to ask"), "{reason}");
        assert!(pumas.api.seen().is_empty());
        // The ledger names the model of each refused request.
        let query = UsageReportQuery {
            group_by: vec![GroupBy::Provider, GroupBy::Model],
            ..Default::default()
        };
        let ledger = pumas.state.api.usage_ledger().unwrap();
        let rows = ledger.report(query).await.unwrap().rows;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].key["provider"].as_deref(), Some(provider));
        assert!(rows[0].key["model"].as_deref().unwrap().contains(id));
        // Three before the grant, and the rerank request after it.
        assert_eq!(rows[0].totals.outcomes[&Outcome::Refused], 4, "{rows:?}");
        assert!(pumas.page.seen().iter().all(|path| path == "/pricing"));

        // Taking the grant back takes effect at once.
        let policy = pumas.state.api.access_policy().unwrap();
        policy.remove_grant(&grant).unwrap();
        assert_eq!(pumas.get("/v1/models").await["data"], json!([]));

        // The library knows nothing of it.
        let library = pumas.state.api.model_library();
        assert!(library.get_model(id).await.unwrap().is_none());
        assert!(!pumas
            .root
            .path()
            .join("shared-resources")
            .join(provider)
            .exists());
    }
}

#[tokio::test]
async fn a_key_sees_the_remote_models_and_operations_it_was_granted() {
    let cases = cases();
    let case = cases.iter().find(|case| case.provider == "openrouter");
    let pumas = Pumas::start(case.unwrap()).await;
    let policy = pumas.state.api.access_policy().unwrap();
    let issued = policy.create_endpoint_key("Laptop", None).await.unwrap();
    let key = Some(issued.key.expose());
    let principal = Principal::EndpointKey(issued.record.id.clone());
    pumas.grant_to_owner();
    let models = |body: Value| body["data"].as_array().unwrap().len();
    assert_eq!(models(pumas.send(key, "/v1/models", None).await.1), 0);

    // Every model of the provider, for one thing they do.
    let mut request = GrantRequest::new(
        principal.clone(),
        serde_json::from_value(json!({"kind": "provider", "provider": "openrouter"})).unwrap(),
    );
    request.operations = Some([OperationName::parse("chat").unwrap()].into());
    policy.set_grant(request).unwrap();
    // A grant alone spends nothing: only the owner needs no budget.
    assert_eq!(models(pumas.send(key, "/v1/models", None).await.1), 0);
    let path = "/v1/chat/completions";
    let (status, refused) = pumas
        .send(key, path, Some(requests(&pumas.id)[0].1.clone()))
        .await;
    assert_eq!(status, 403, "{refused}");
    let reason = refused["error"]["message"].as_str().unwrap();
    assert!(reason.contains("budget"), "{reason}");
    pumas
        .set_budget(json!({"limit": {"unit": "usd", "amount": "5"}}))
        .await;
    assert_eq!(models(pumas.send(key, "/v1/models", None).await.1), 1);
    // The files of a request are for the provider's rules, once it is allowed.
    let files_for = async |principal: Principal| {
        let (path, body) = &requests(&pumas.id)[0];
        super::super::files_for(&pumas.state, &principal.into(), path, body).await
    };
    assert!(matches!(files_for(principal).await, FilesFor::Cloud));
    let (_, served) = pumas.send(key, "/v1/served-models", None).await;
    let names = |served: &Value| {
        served["models"][0]["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .map(|capability| capability["capability"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert!(names(&served).contains(&"chat_generation".to_owned()));
    let everything = names(&pumas.get("/v1/served-models").await);
    assert_eq!(everything, ["chat_generation", "image_to_text"]);

    // Work it was not granted is denied before the model's state is told.
    let mut embedding = requests(&pumas.id)[2].1.clone();
    embedding["capability"] = json!("text_embedding");
    embedding["input"] = json!({"kind": "text", "text": "hi"});
    embedding["output"] = json!("embeddings_float32");
    let path = "/v1/model-operations";
    let (status, refused) = pumas.send(key, path, Some(embedding)).await;
    assert_eq!(status, 403, "{refused}");

    // A grant of every local model covers no remote one.
    let other = policy.create_endpoint_key("Phone", None).await.unwrap();
    pumas.grant(
        Principal::EndpointKey(other.record.id.clone()),
        ModelSelector::AllLocal {},
    );
    let refused = files_for(Principal::EndpointKey(other.record.id.clone())).await;
    assert!(matches!(refused, FilesFor::Refused(_)));
    let key = Some(other.key.expose());
    assert_eq!(models(pumas.send(key, "/v1/models", None).await.1), 0);
    // One in the catalog and one in none read the same to it.
    let absent = "/v1/capabilities?model=openrouter:absent";
    let present = format!("/v1/capabilities?model={}", pumas.id);
    let (status, refused) = pumas.send(key, absent, None).await;
    assert_eq!(status, 403, "{refused}");
    assert_eq!(refused["error"]["code"], "access_denied");
    assert_eq!(pumas.send(key, &present, None).await, (status, refused));
}

#[tokio::test]
async fn each_state_is_in_discovery_with_its_reason() {
    let cases = cases();
    let case = cases.iter().find(|case| case.provider == "anthropic");
    let pumas = Pumas::start(case.unwrap()).await;
    pumas.grant_to_owner();
    let policy = pumas.state.api.access_policy().unwrap();
    let issued = policy.create_endpoint_key("Laptop", None).await.unwrap();
    pumas.grant(
        Principal::EndpointKey(issued.record.id.clone()),
        ModelSelector::AllRemote {},
    );
    pumas
        .set_budget(json!({"limit": {"unit": "usd", "amount": "5"}}))
        .await;
    let key = issued.key.expose();
    let refresh = || pumas.state.remote_providers.refresh("anthropic");
    let expect = |code: &'static str| {
        let pumas = &pumas;
        async move {
            let list = pumas.get("/v1/models").await;
            assert_eq!(list["data"], json!([]), "{list}");
            let entry = &list["unavailable"][0];
            assert_eq!(entry["id"], pumas.id);
            assert_eq!(entry["profiles"], json!([pumas.provider()]));
            assert_eq!(entry["code"], code);
            let served = pumas.get("/v1/served-models").await["models"][0].clone();
            assert_eq!(served["remote"]["state"], code, "{served}");
            // The list and its prices stay, with their age.
            assert!(served["remote"]["observed_at"].is_string());
            assert!(served["pricing"]["stale_reason"].is_string(), "{served}");
            let (status, body) = pumas
                .send(
                    None,
                    requests("").map(|r| r.0)[0],
                    Some(json!({
                    "model": pumas.id, "messages": [{"role": "user", "content": "hi"}]})),
                )
                .await;
            assert_eq!(status, if code == "rate_limited" { 429 } else { 503 });
            assert_eq!(body["error"]["message"], entry["reason"]);
            // A key is told the state, and nothing of the owner's setup.
            let (_, theirs) = pumas.send(Some(key), "/v1/served-models", None).await;
            let (_, listed) = pumas.send(Some(key), "/v1/models", None).await;
            assert_eq!(theirs["models"][0]["remote"]["state"], code, "{theirs}");
            assert_eq!(listed["unavailable"][0]["code"], code, "{listed}");
            let told = format!("{theirs}{listed}");
            assert!(!told.contains("HTTP"), "{told}");
            assert!(!told.contains("API_KEY"), "{told}");
            (entry["reason"].clone(), served)
        }
    };

    // A failed read says why, and only the provider can say it is over.
    pumas.api.fails("/v1/models", 500, None);
    refresh().await.unwrap();
    let list = pumas.get("/v1/models").await;
    assert_eq!(list["data"][0]["id"], pumas.id, "{list}");
    let served = pumas.get("/v1/served-models").await["models"][0].clone();
    assert_eq!(served["remote"]["state"], "provider_error");
    assert!(served["remote"]["state_reason"]
        .as_str()
        .unwrap()
        .contains("500"));

    pumas.api.fails("/v1/models", 401, None);
    refresh().await.unwrap();
    let (reason, _) = expect("missing_credential").await;
    assert!(reason.as_str().unwrap().contains("rejected"), "{reason}");

    pumas.api.fails("/v1/models", 429, Some("120"));
    refresh().await.unwrap();
    let (reason, served) = expect("rate_limited").await;
    let until = served["remote"]["retry_at"].as_str().unwrap();
    assert!(reason.as_str().unwrap().contains(until), "{reason}");

    // Turned off, it is gone.
    let off = RemoteProviderChange {
        enabled: Some(false),
        ..Default::default()
    };
    let providers = &pumas.state.remote_providers;
    providers.set("anthropic", off).await.unwrap();
    let list = pumas.get("/v1/models").await;
    assert_eq!((&list["data"], list.get("unavailable")), (&json!([]), None));
    assert_eq!(pumas.capabilities().await.0, 404);
}

#[tokio::test]
async fn work_that_a_provider_names_is_taken_as_named() {
    for (stated, work) in [
        (json!(["chat"]), vec!["chat_generation"]),
        (
            json!(["speech", "transcriptions"]),
            vec!["audio_transcription", "speech_generation"],
        ),
        (
            json!(["chat", "speech"]),
            vec!["chat_generation", "speech_generation"],
        ),
        (json!(["something-new"]), vec![]),
    ] {
        let mut case = cases().pop().unwrap();
        case.list.1["data"][0]["capabilities"] = stated.clone();
        let pumas = Pumas::start(&case).await;
        pumas.grant_to_owner();
        let served = pumas.get("/v1/served-models").await["models"][0].clone();
        let listed: Vec<_> = served["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .map(|capability| capability["capability"].as_str().unwrap())
            .collect();
        assert_eq!(listed, work, "{stated}");
    }
    // Every name in a shipped manifest is one Pumas has a task for.
    for manifest in crate::plugins::registry().remote_providers() {
        let fields = manifest.remote.catalog.fields.capabilities.iter();
        for name in fields.flat_map(|field| field.map.values()) {
            assert!(super::stated_work(name).is_some(), "{name:?}");
        }
    }
}

#[tokio::test]
async fn an_owners_price_comes_without_the_reason_for_a_missing_one() {
    let mut case = cases().remove(3);
    case.list.1["data"][0]["pricing"] = json!({"prompt": "-1", "completion": "-1"});
    let pumas = Pumas::start(&case).await;
    pumas.grant_to_owner();
    let served = || async { pumas.get("/v1/served-models").await["models"][0].clone() };
    let before = served().await;
    assert!(before["pricing_reason"].is_string(), "{before}");
    let price = json!({"mode": "fallback", "prices": [{"unit": "input_token", "amount": "3"}]});
    let change = RemoteProviderChange {
        owner_prices: [(
            case.model.to_owned(),
            Some(serde_json::from_value(price).unwrap()),
        )]
        .into(),
        ..Default::default()
    };
    let providers = &pumas.state.remote_providers;
    providers.set(case.provider, change).await.unwrap();
    let after = served().await;
    assert_eq!(after["pricing"]["source"], "owner", "{after}");
    assert!(after.get("pricing_reason").is_none(), "{after}");
}

#[tokio::test]
async fn the_community_tokens_connector_cannot_share_a_model_of_its_own_gateway() {
    let cases = cases();
    let case = cases.last().unwrap();
    assert_eq!(case.provider, "community-tokens-gateway");
    let pumas = Pumas::start(case).await;
    pumas.grant_to_owner();
    let refused = crate::handlers::access::set_access_grant(
        &pumas.state,
        &json!({"principal": "plugin:community-tokens",
            "selector": {"kind": "model", "model": pumas.id}, "alias": "shared"}),
    )
    .await
    .unwrap();
    assert_eq!(refused["success"], false, "{refused}");
    let reason = refused["reason"].as_str().unwrap();
    assert!(reason.contains("round in a loop"), "{reason}");
    // Nor does its listener's caller see the owner's.
    let policy = pumas.state.api.access_policy().unwrap();
    let connector = Caller::connector("community-tokens");
    assert!(super::granted(&pumas.state, &policy, &connector).is_empty());
}

#[tokio::test]
async fn an_external_server_on_another_machine_is_remote_too() {
    let served = |endpoint: Option<&str>| -> ServedModelStatus {
        let mut served: ServedModelStatus = serde_json::from_value(json!({
            "model_id": "llm/example/one", "provider": "llama_cpp", "profile_id": "p",
            "load_state": "loaded", "device_mode": "auto", "keep_loaded": true,
        }))
        .unwrap();
        served.endpoint_url = endpoint.map(|url| RuntimeEndpointUrl::parse(url).unwrap());
        served
    };
    for (endpoint, location) in [
        (None, "local"),
        (Some("http://127.0.0.1:8080"), "local"),
        (Some("http://localhost:8080"), "local"),
        (Some("http://192.0.2.7:8080"), "remote"),
        (Some("https://models.example.org"), "remote"),
    ] {
        let served = served(endpoint);
        assert_eq!(json!(super::execution_location(&served)), location);
    }
}
