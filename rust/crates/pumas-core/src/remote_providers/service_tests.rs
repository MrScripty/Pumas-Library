//! Each provider's list, prices and errors from a local fixture server. The
//! server's names, facts and prices are invented; nothing here contacts a
//! provider.

use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::super::cost::{upper_bound, CacheWrites, Quote, RequestShape};
use super::*;
use crate::plugins::manifest::PluginManifest;
use crate::secret_store::MemorySecrets;

const KEY: &str = "fixture-key-4711";

#[derive(Debug, Clone)]
struct Seen {
    target: String,
    headers: HashMap<String, String>,
}

#[derive(Clone)]
struct Answer {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: String,
    /// Sent only once this is notified.
    hold: Option<Arc<Notify>>,
}

fn ok(body: impl ToString) -> Answer {
    answer(200, body)
}

fn answer(status: u16, body: impl ToString) -> Answer {
    Answer {
        status,
        headers: Vec::new(),
        body: body.to_string(),
        hold: None,
    }
}

/// A server on this machine that answers by path and records what it saw.
struct Fixture {
    origin: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    answers: Arc<Mutex<HashMap<String, Answer>>>,
}

impl Fixture {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
        let answers: Arc<Mutex<HashMap<String, Answer>>> = Arc::default();
        let (record, table) = (seen.clone(), answers.clone());
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let (record, table) = (record.clone(), table.clone());
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut chunk = [0u8; 4096];
                    while !request.windows(4).any(|end| end == b"\r\n\r\n") {
                        match stream.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(read) => request.extend_from_slice(&chunk[..read]),
                        }
                    }
                    let request = String::from_utf8(request).unwrap();
                    let mut lines = request.lines();
                    let target = lines.next().unwrap().split(' ').nth(1).unwrap().to_string();
                    let headers: HashMap<String, String> = lines
                        .filter_map(|line| line.split_once(": "))
                        .map(|(name, value)| (name.to_lowercase(), value.to_string()))
                        .collect();
                    let reply = {
                        let table = table.lock().unwrap();
                        let path = target.split('?').next().unwrap();
                        table
                            .get(&target)
                            .or_else(|| table.get(path))
                            .cloned()
                            .unwrap_or_else(|| answer(404, "{}"))
                    };
                    record.lock().unwrap().push(Seen { target, headers });
                    if let Some(hold) = &reply.hold {
                        hold.notified().await;
                    }
                    let mut head = format!(
                        "HTTP/1.1 {} X\r\ncontent-length: {}\r\nconnection: close\r\n",
                        reply.status,
                        reply.body.len()
                    );
                    for (name, value) in &reply.headers {
                        head.push_str(&format!("{name}: {value}\r\n"));
                    }
                    let _ = stream
                        .write_all(format!("{head}\r\n{}", reply.body).as_bytes())
                        .await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Self {
            origin,
            seen,
            answers,
        }
    }

    fn on(&self, target: &str, answer: Answer) -> &Self {
        self.answers.lock().unwrap().insert(target.into(), answer);
        self
    }

    async fn asked(&self) {
        tokio::time::timeout(Duration::from_secs(20), async {
            while self.seen.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("a request arrives");
    }

    fn seen(&self) -> Vec<Seen> {
        std::mem::take(&mut self.seen.lock().unwrap())
    }
}

macro_rules! shipped {
    ($name:literal) => {
        PluginManifest::decode(
            $name,
            include_str!(concat!(
                "../../../../../launcher-data/plugins/",
                $name,
                ".json"
            )),
        )
        .unwrap()
        .as_remote_provider()
        .unwrap()
        .clone()
    };
}

struct Bench {
    service: RemoteProviders,
    secrets: Arc<MemorySecrets>,
    store: SecretStore,
    /// The provider's API and, apart from it, the site of its price page.
    api: Fixture,
    page: Fixture,
    dir: tempfile::TempDir,
    manifest: RemoteProviderManifest,
    environment: Arc<Mutex<HashMap<String, String>>>,
}

impl Bench {
    /// The shipped manifest with its origin and price page on this machine.
    async fn new(mut manifest: RemoteProviderManifest) -> Self {
        let (api, page) = (Fixture::start().await, Fixture::start().await);
        manifest.remote.base_url = api.origin.clone();
        if let PricingSource::PriceList(list) = &mut manifest.remote.pricing {
            list.url = format!("{}/pricing", page.origin);
        }
        let (store, secrets) = SecretStore::in_memory();
        let dir = tempfile::tempdir().unwrap();
        let environment: Arc<Mutex<HashMap<String, String>>> = Arc::default();
        let service = Self::open(&manifest, &dir, &store, &environment);
        Self {
            service,
            secrets,
            store,
            api,
            page,
            dir,
            manifest,
            environment,
        }
    }

    fn open(
        manifest: &RemoteProviderManifest,
        dir: &tempfile::TempDir,
        store: &SecretStore,
        environment: &Arc<Mutex<HashMap<String, String>>>,
    ) -> RemoteProviders {
        let environment = environment.clone();
        RemoteProviders::with_manifests(
            vec![manifest.clone()],
            dir.path(),
            store.clone(),
            Arc::new(move |name| environment.lock().unwrap().get(name).cloned()),
        )
    }

    /// The same files and keychain in a new process.
    fn restarted(&self) -> RemoteProviders {
        Self::open(&self.manifest, &self.dir, &self.store, &self.environment)
    }

    fn id(&self) -> &str {
        &self.manifest.id
    }

    async fn set(&self, change: RemoteProviderChange) -> Result<RemoteProviderView, String> {
        self.service.set(self.id(), change).await
    }

    fn on_with_key(&self) -> RemoteProviderChange {
        RemoteProviderChange {
            enabled: Some(true),
            accept_notice: Some(notice_version(&self.manifest)),
            credential: Some(CredentialChange::Save(KEY.into())),
            ..Default::default()
        }
    }

    /// Turns the provider on with a key and waits for its first read.
    async fn turned_on(&self) -> RemoteProviderView {
        self.set(self.on_with_key()).await.unwrap();
        self.settled().await
    }

    async fn settled(&self) -> RemoteProviderView {
        let mut changes = self.service.subscribe();
        loop {
            let view = self.view().await;
            if !view.refreshing {
                return view;
            }
            tokio::time::timeout(Duration::from_secs(20), changes.changed())
                .await
                .expect("the read ends")
                .unwrap();
        }
    }

    async fn view(&self) -> RemoteProviderView {
        self.service.list().await.remove(0)
    }

    async fn refreshed(&self) -> RemoteProviderView {
        self.service.refresh(self.id()).await.unwrap()
    }

    fn entry(&self, id: &str) -> RemoteCatalogEntry {
        self.service
            .model(&format!("{}:{id}", self.id()))
            .unwrap_or_else(|| panic!("{id} is in the catalog"))
            .entry
    }

    /// The most that a short text request with `input_images` can cost.
    fn bound(&self, id: &str, input_images: u64) -> Result<String, String> {
        let pricing = self.entry(id).model.pricing;
        let shape = RequestShape {
            input_tokens: Ok(1_000),
            output_tokens: Ok(1_000),
            input_images,
            images: 0,
            media: Default::default(),
            output: Default::default(),
            cache_writes: CacheWrites::Short,
            tier: None,
            uncounted: None,
            unmetered: None,
        };
        let quote = Quote::new(pricing.as_ref(), &shape, chrono::Utc::now());
        upper_bound(quote.as_ref(), &shape, "USD", None)
            .cost
            .map(|cost| cost.to_string())
    }

    fn headline(&self, id: &str) -> (Option<String>, Option<String>) {
        let headline = self.entry(id).headline_price.unwrap_or_else(|| {
            panic!(
                "{id} has a price: {:?}",
                self.entry(id).model.pricing_reason
            )
        });
        (
            headline.input.map(|price| price.amount),
            headline.output.map(|price| price.amount),
        )
    }
}

fn state(view: &RemoteProviderView) -> (ProviderState, String) {
    let status = view.status.clone().unwrap();
    (status.state, status.reason.unwrap_or_default())
}

fn amounts(input: &str, output: &str) -> (Option<String>, Option<String>) {
    (Some(input.into()), Some(output.into()))
}

const ANTHROPIC_PAGE: &str = include_str!("fixtures/anthropic-pricing.md");

fn anthropic_list() -> serde_json::Value {
    json!({"data": [
        {"id": "example-large-1", "display_name": "Example Large 1", "lifecycle": "active",
         "max_input_tokens": 1000},
        {"id": "example-gone-1", "display_name": "Example Gone 1", "lifecycle": "retired"},
    ], "has_more": false, "last_id": "example-gone-1"})
}

async fn anthropic() -> Bench {
    let bench = Bench::new(shipped!("anthropic")).await;
    bench.api.on("/v1/models", ok(anthropic_list()));
    bench.page.on("/pricing", ok(ANTHROPIC_PAGE));
    bench
}

#[tokio::test]
async fn nothing_is_contacted_before_the_notice_is_accepted() {
    let bench = anthropic().await;
    let view = bench.view().await;
    assert!(!view.enabled);
    assert!(view.status.is_none());
    assert!(!view.notice.accepted);
    assert!(view.notice.lines[0].contains("leave this machine"));

    let refused = bench
        .set(RemoteProviderChange {
            enabled: Some(true),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(refused.contains("accept Anthropic's notice"), "{refused}");
    let refused = bench
        .set(RemoteProviderChange {
            accept_notice: Some("0-old".into()),
            enabled: Some(true),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(refused.contains("has changed"), "{refused}");
    let refused = bench.service.refresh("anthropic").await.unwrap_err();
    assert!(refused.contains("does not contact it"), "{refused}");
    // A key can be saved first; that contacts nobody either.
    bench
        .set(RemoteProviderChange {
            credential: Some(CredentialChange::Save(KEY.into())),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(bench.service.models().is_empty());
    assert!(bench.api.seen().is_empty());
    assert!(bench.page.seen().is_empty());
}

#[tokio::test]
async fn anthropic_is_read_with_its_headers_and_its_page_without_the_key() {
    let bench = anthropic().await;
    let view = bench.turned_on().await;
    assert_eq!(state(&view).0, ProviderState::Reachable);
    assert_eq!((view.model_count, view.priced_model_count), (2, 1));
    assert_eq!(view.credential.source, Some(CredentialSource::Saved));

    let api = bench.api.seen();
    assert_eq!(api.len(), 1);
    assert_eq!(api[0].target, "/v1/models?limit=1000");
    assert_eq!(api[0].headers["x-api-key"], KEY);
    assert!(api[0].headers.contains_key("anthropic-version"));
    let page = bench.page.seen();
    assert_eq!(page.len(), 1);
    for seen in api.iter().chain(&page) {
        for name in ["user-agent", "referer", "cookie", "x-title"] {
            assert!(!seen.headers.contains_key(name), "{seen:?}");
        }
    }
    assert!(!format!("{page:?}").contains(KEY));
    assert!(!page[0].headers.contains_key("anthropic-version"));

    assert_eq!(bench.headline("example-large-1"), amounts("7", "35"));
    assert!(bench.bound("example-large-1", 1).is_ok());
    let entry = bench.entry("example-large-1");
    let pricing = entry.model.pricing.unwrap();
    assert_eq!(pricing.source, PriceOrigin::PriceList);
    assert_eq!(
        pricing.source_url.unwrap(),
        format!("{}/pricing", bench.page.origin)
    );
    // The retired model has no row, and says so.
    let gone = bench.service.model("anthropic:example-gone-1").unwrap();
    assert!(gone
        .entry
        .model
        .pricing_reason
        .as_ref()
        .unwrap()
        .contains("no row"));
    assert_eq!(gone.unavailable().unwrap().0, "retired");
}

#[tokio::test]
async fn openai_pages_through_its_list_and_prices_by_id() {
    let bench = Bench::new(shipped!("openai")).await;
    bench
        .api
        .on(
            "/v1/models",
            ok(json!({"data": [{"id": "example-base"}], "has_more": true, "last_id": "example-base"})),
        )
        .on(
            "/v1/models?after=example-base",
            ok(json!({"data": [{"id": "example-mini"}, {"id": "example-new"}], "has_more": false,
                      "last_id": "example-new"})),
        );
    bench
        .page
        .on("/pricing", ok(include_str!("fixtures/openai-pricing.md")));
    let view = bench.turned_on().await;
    assert_eq!(state(&view).0, ProviderState::Reachable);
    assert_eq!((view.model_count, view.priced_model_count), (3, 2));
    assert!(bench
        .api
        .seen()
        .iter()
        .all(|seen| seen.headers["authorization"] == format!("Bearer {KEY}")));
    assert_eq!(bench.headline("example-base"), amounts("3", "12"));
    assert!(bench.entry("example-base").headline_price.unwrap().varies);
    assert_eq!(bench.headline("example-mini"), amounts("0.5", "2"));
    // The page lacks a table that the manifest names, which says nothing of
    // these models: their own prices were read.
    for id in ["example-base", "example-mini"] {
        assert!(bench.bound(id, 0).is_ok(), "{:?}", bench.bound(id, 0));
    }
}

#[tokio::test]
async fn a_list_that_repeats_a_page_ends_with_a_reason() {
    let bench = Bench::new(shipped!("openai")).await;
    bench.api.on(
        "/v1/models",
        ok(json!({"data": [{"id": "example-base"}], "has_more": true, "last_id": "example-base"})),
    );
    let (state, reason) = state(&bench.turned_on().await);
    assert_eq!(state, ProviderState::ProviderError);
    assert!(reason.contains("repeats a page"), "{reason}");
    assert!(bench.service.models().is_empty());
}

#[tokio::test]
async fn gemini_is_read_with_its_family_reader_and_its_invalid_key_status() {
    let bench = Bench::new(shipped!("gemini")).await;
    bench
        .api
        .on(
            "/v1beta/models",
            ok(
                json!({"models": [{"name": "models/example-flash", "displayName": "Example Flash"}],
                      "nextPageToken": "p2"}),
            ),
        )
        .on(
            "/v1beta/models?pageSize=1000&pageToken=p2",
            ok(json!({"models": [{"name": "models/example-song"}]})),
        );
    bench
        .page
        .on("/pricing", ok(include_str!("fixtures/gemini-pricing.md")));
    let view = bench.turned_on().await;
    assert_eq!(state(&view).0, ProviderState::Reachable, "{view:?}");
    assert_eq!((view.model_count, view.priced_model_count), (2, 1));
    assert!(bench
        .api
        .seen()
        .iter()
        .all(|seen| seen.headers["x-goog-api-key"] == KEY && !seen.target.contains(KEY)));
    assert_eq!(bench.headline("example-flash"), amounts("2", "8"));
    // What Google's own search costs says nothing of a request without it.
    for images in [0, 1] {
        let bound = bench.bound("example-flash", images);
        assert!(bound.is_ok(), "{bound:?}");
    }
    let song = bench.entry("example-song").model;
    assert!(song.pricing_reason.unwrap().contains("per song"));

    // Google answers a wrong key with 400, and other bad requests too.
    bench.api.on(
        "/v1beta/models",
        answer(
            400,
            json!({"error": {"details": [{"reason": "API_KEY_INVALID"}]}}),
        ),
    );
    assert_eq!(
        state(&bench.refreshed().await).0,
        ProviderState::MissingCredential
    );
    bench
        .api
        .on("/v1beta/models", answer(400, json!({"error": {}})));
    assert_eq!(
        state(&bench.refreshed().await).0,
        ProviderState::ProviderError
    );
}

fn openrouter_list() -> serde_json::Value {
    json!({"data": [
        {"id": "example/one", "name": "One",
         "pricing": {"prompt": "0.000002", "completion": "0.000004"}},
        {"id": "example/auto", "pricing": {"prompt": "-1", "completion": "-1"}},
    ]})
}

#[tokio::test]
async fn openrouter_reads_its_public_list_without_the_key_and_checks_the_key_apart() {
    let bench = Bench::new(shipped!("openrouter")).await;
    bench
        .api
        .on("/api/v1/models", ok(openrouter_list()))
        .on("/api/v1/key", ok(json!({"data": {}})));
    // Without a key the list is there, and the provider says what is missing.
    bench
        .set(RemoteProviderChange {
            credential: None,
            ..bench.on_with_key()
        })
        .await
        .unwrap();
    let view = bench.settled().await;
    let (missing, reason) = state(&view);
    assert_eq!(missing, ProviderState::MissingCredential);
    assert!(reason.contains("OPENROUTER_API_KEY is not set"), "{reason}");
    assert_eq!((view.model_count, view.priced_model_count), (2, 1));
    let seen = bench.api.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].target, "/api/v1/models?output_modalities=all");

    let view = bench.turned_on().await;
    assert_eq!(state(&view).0, ProviderState::Reachable);
    let seen = bench.api.seen();
    assert!(!seen[0].headers.contains_key("authorization"));
    assert_eq!(seen[1].target, "/api/v1/key");
    assert_eq!(seen[1].headers["authorization"], format!("Bearer {KEY}"));

    assert_eq!(bench.headline("example/one"), amounts("2", "4"));
    let auto = bench.entry("example/auto").model;
    assert!(auto.pricing.is_none());
    assert!(auto.pricing_reason.unwrap().contains("each request"));
    assert!(auto.charges_unasked.unwrap().contains("which models"));

    // A wrong key is found though the list needs none.
    bench
        .api
        .on("/api/v1/key", answer(401, format!("bad key {KEY}")));
    let view = bench.refreshed().await;
    let (rejected, reason) = state(&view);
    assert_eq!(rejected, ProviderState::MissingCredential);
    assert!(reason.contains("rejected the credential"), "{reason}");
    // The provider's words can repeat the key, so they are never shown.
    assert!(!format!("{view:?}").contains(KEY));
    let model = bench.service.model("openrouter:example/one").unwrap();
    assert_eq!(model.unavailable().unwrap().0, "missing_credential");
}

#[tokio::test]
async fn only_a_charge_that_a_request_can_meet_leaves_it_without_a_bound() {
    let bench = Bench::new(shipped!("openrouter")).await;
    let model = |id: &str, output: &str, extra: serde_json::Value| {
        let mut pricing = json!({"prompt": "0.000002", "completion": "0.000004"});
        let extra = extra.as_object().unwrap().clone();
        pricing.as_object_mut().unwrap().extend(extra);
        json!({"id": id, "pricing": pricing, "architecture": {"output_modalities": [output]}})
    };
    let list = json!({"data": [
        model("a/reduced", "text", json!({"discount": 0.2})),
        model("a/unclear", "text", json!({"image": "0.001"})),
        model("a/unknown", "text", json!({"per_message": "0.05"})),
        model("a/searches", "rerank", json!({"request": "0.002"})),
    ]});
    bench
        .api
        .on("/api/v1/models", ok(list))
        .on("/api/v1/key", ok(json!({"data": {}})));
    bench.turned_on().await;
    assert_eq!(bench.bound("a/reduced", 1).unwrap(), "0.006");
    assert_eq!(bench.bound("a/unclear", 0).unwrap(), "0.006");
    for (id, images, why) in [
        ("a/unclear", 1, "image: 0.001"),
        ("a/unknown", 0, "per_message: 0.05"),
        ("a/searches", 0, "search unit"),
    ] {
        let refused = bench.bound(id, images).unwrap_err();
        assert!(refused.contains(why), "{refused}");
    }
}

#[tokio::test]
async fn a_model_is_free_only_while_its_provider_states_no_charge() {
    let bench = Bench::new(shipped!("openrouter")).await;
    let model = |id: &str, pricing: serde_json::Value| json!({"id": id, "pricing": pricing, "architecture": {"output_modalities": ["text"]}});
    let list = json!({"data": [
        model("a/free", json!({"prompt": "0", "completion": "0"})),
        model("a/song", json!({"prompt": "0", "completion": "0", "request": "0.08"})),
        model("a/unknown", json!({"prompt": "0", "completion": "0", "per_message": "0.05"})),
        model("a/router", json!({"prompt": "-1", "completion": "-1"})),
        model("a/paid", json!({"prompt": "0.000001", "completion": "0"})),
    ]});
    bench
        .api
        .on("/api/v1/models", ok(list))
        .on("/api/v1/key", ok(json!({"data": {}})));
    bench.turned_on().await;
    for (id, free) in [
        ("a/free", true),
        ("a/song", false),
        ("a/unknown", false),
        ("a/router", false),
        ("a/paid", false),
    ] {
        assert_eq!(bench.entry(id).free, free, "{id}");
    }

    // Its new price cannot be read, so the old zeros are kept, marked.
    let list = json!({"data": [model("a/free", json!({"prompt": "0.5 USD", "completion": "0"}))]});
    bench.api.on("/api/v1/models", ok(list));
    bench.refreshed().await;
    let entry = bench.entry("a/free");
    assert!(entry.model.pricing.unwrap().stale_reason.is_some());
    assert!(!entry.free);
}

#[tokio::test]
async fn ollama_cloud_reads_tags_prices_and_balance() {
    let bench = Bench::new(shipped!("ollama-cloud")).await;
    bench
        .api
        .on(
            "/api/tags",
            ok(json!({"models": [
                {"name": "example-a:70b", "model": "example-a:70b", "capabilities": ["completion"]},
                {"name": "example-c:1b", "model": "example-c:1b", "capabilities": ["completion"]},
                {"name": "example-c:2b", "model": "example-c:2b", "capabilities": ["completion"]},
            ]})),
        )
        .on("/api/balance", ok("{}"));
    bench
        .page
        .on("/pricing", ok(include_str!("fixtures/ollama-pricing.html")));
    let view = bench.turned_on().await;
    assert_eq!(state(&view).0, ProviderState::Reachable, "{view:?}");
    assert_eq!((view.model_count, view.priced_model_count), (3, 1));
    // The peak price, not the off-peak one.
    assert_eq!(bench.headline("example-a:70b"), amounts("0.4", "1.6"));
    assert!(bench
        .entry("example-c:1b")
        .model
        .pricing_reason
        .unwrap()
        .contains("fits 2 models"));
    bench.api.on("/api/balance", answer(402, "{}"));
    let (refused, reason) = state(&bench.refreshed().await);
    assert_eq!(refused, ProviderState::ProviderError);
    assert!(reason.contains("credit or a payment"), "{reason}");
}

#[tokio::test]
async fn community_tokens_is_free_and_its_gateway_is_the_owners_choice() {
    let bench = Bench::new(shipped!("community-tokens-gateway")).await;
    let list = json!({"object": "list", "data": [
        {"id": "auto", "capabilities": ["chat"]}, {"id": "example-shared", "capabilities": ["chat"]}
    ], "nodes": []});
    bench.api.on("/v1/models", ok(&list));
    let view = bench.turned_on().await;
    assert_eq!(state(&view).0, ProviderState::Reachable);
    assert_eq!(view.price_source, PriceOrigin::Free);
    assert_eq!((view.model_count, view.priced_model_count), (2, 2));
    let pricing = bench.entry("example-shared").model.pricing.unwrap();
    assert_eq!(pricing.source, PriceOrigin::Free);
    assert!(pricing.prices.is_empty());
    assert!(pricing.source_url.unwrap().starts_with("https://"));
    assert!(view
        .notice
        .lines
        .iter()
        .any(|line| line.contains("stranger")));

    // Another gateway: the saved key stays behind, and so does the list.
    let other = Fixture::start().await;
    other.on("/v1/models", ok(&list));
    bench.api.seen();
    bench
        .set(RemoteProviderChange {
            base_url: Some(Some(format!("{}/", other.origin))),
            ..Default::default()
        })
        .await
        .unwrap();
    let view = bench.settled().await;
    let (moved, reason) = state(&view);
    assert_eq!(moved, ProviderState::MissingCredential);
    assert!(reason.contains("was entered for"), "{reason}");
    // It is not in use, and the owner can still see and remove it.
    assert_eq!(view.credential.source, None);
    assert_eq!(view.credential.saved_for, Some(bench.api.origin.clone()));
    assert_eq!(view.model_count, 0);
    assert!(other.seen().is_empty());
    bench
        .set(RemoteProviderChange {
            credential: Some(CredentialChange::Save("other-key".into())),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(state(&bench.settled().await).0, ProviderState::Reachable);
    assert_eq!(other.seen()[0].headers["authorization"], "Bearer other-key");
    assert!(bench.api.seen().is_empty());

    for (address, expected) in [
        ("http://gateway.example.org", "unencrypted"),
        ("https://gateway.example.org/v1", "not a server address"),
        (
            "https://sk-typed-here@gateway.example.org",
            "not a server address",
        ),
        ("sk-typed-here", "not a server address"),
        ("gateway.example.org", "not a server address"),
    ] {
        let refused = bench
            .set(RemoteProviderChange {
                base_url: Some(Some(address.into())),
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert!(refused.contains(expected), "{address}: {refused}");
        assert!(!refused.contains("sk-typed-here"), "{refused}");
    }
}

#[tokio::test]
async fn a_key_for_a_new_gateway_never_reaches_the_old_one_when_saving_fails() {
    let bench = Bench::new(shipped!("community-tokens-gateway")).await;
    bench
        .api
        .on("/v1/models", ok(json!({"object": "list", "data": []})));
    bench.turned_on().await;
    bench.api.seen();
    // The new key is saved, and then the settings cannot be.
    let dir = bench
        .dir
        .path()
        .join("remote-providers/community-tokens-gateway");
    let moved = dir.with_extension("moved");
    let (from, to) = (dir.clone(), moved.clone());
    bench.secrets.before_next_store(move || {
        std::fs::rename(&from, &to).unwrap();
        std::fs::write(&from, "in the way").unwrap();
    });
    let change = RemoteProviderChange {
        base_url: Some(Some("https://gateway.example.org".into())),
        credential: Some(CredentialChange::Save("key-for-the-new-one".into())),
        ..Default::default()
    };
    let refused = bench.set(change).await.unwrap_err();
    assert!(refused.contains("must be entered again"), "{refused}");
    // While the file cannot be written, it is not certain which gateway it
    // names, so the old key is not put back beside it.
    let saved = bench
        .secrets
        .get(SecretKind::ProviderCredential, "community-tokens-gateway");
    assert_eq!(saved.as_deref(), Some("key-for-the-new-one"));
    std::fs::remove_file(&dir).unwrap();
    std::fs::rename(&moved, &dir).unwrap();
    for service in [bench.service.clone(), bench.restarted()] {
        let view = service.refresh(bench.id()).await.unwrap();
        assert_eq!(state(&view).0, ProviderState::MissingCredential);
    }
    assert!(!format!("{:?}", bench.api.seen()).contains("key-for-the-new-one"));
}

#[tokio::test]
async fn only_a_provider_that_allows_it_takes_another_origin() {
    let bench = anthropic().await;
    let refused = bench
        .set(RemoteProviderChange {
            base_url: Some(Some("https://example.org".into())),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(
        refused.contains("another address is not allowed"),
        "{refused}"
    );
}

#[tokio::test]
async fn a_failed_read_keeps_the_last_list_and_prices_with_their_age() {
    let bench = anthropic().await;
    let first = bench.turned_on().await;
    let read_at = first.catalog_observed_at.clone().unwrap();
    let price_at = bench
        .entry("example-large-1")
        .model
        .pricing
        .unwrap()
        .observed_at;

    bench.api.on("/v1/models", answer(503, "{}"));
    let view = bench.refreshed().await;
    assert_eq!(
        state(&view),
        (
            ProviderState::ProviderError,
            "the provider answered HTTP 503".into()
        )
    );
    assert_eq!(view.catalog_observed_at, Some(read_at));
    assert_eq!(view.model_count, 2);
    assert!(view.catalog_failure.is_some());
    // Requests may still be sent: only the provider can say it recovered.
    assert!(bench
        .service
        .model("anthropic:example-large-1")
        .unwrap()
        .unavailable()
        .is_none());

    // The list is back, and the price page is not.
    bench.api.on("/v1/models", ok(anthropic_list()));
    bench.page.on("/pricing", answer(500, ""));
    let view = bench.refreshed().await;
    assert_eq!(state(&view).0, ProviderState::Reachable);
    assert!(view.catalog_failure.is_none());
    assert!(view.pricing_failure.unwrap().reason.contains("HTTP 500"));
    let pricing = bench.entry("example-large-1").model.pricing.unwrap();
    assert_eq!(pricing.observed_at, price_at);
    assert!(pricing.stale_reason.unwrap().contains("HTTP 500"));
    assert_eq!(bench.headline("example-large-1"), amounts("7", "35"));

    // One column changed, so a table is not read: its last prices stay, each
    // with its age, beside those of the other tables.
    bench.page.on(
        "/pricing",
        ok(ANTHROPIC_PAGE.replace("Base input tokens", "Input (new)")),
    );
    let view = bench.refreshed().await;
    assert!(view
        .pricing_failure
        .unwrap()
        .reason
        .contains("does not declare"));
    let pricing = bench.entry("example-large-1").model.pricing.unwrap();
    assert!(pricing.stale_reason.is_none());
    assert_eq!(pricing.prices.len(), 9);
    let old = |price: &Price| price.old.as_ref().map(|old| old.observed_at.clone());
    let tier = |price: &Price| price.condition.as_ref().and_then(|c| c.tier.clone());
    for price in &pricing.prices {
        let expected = tier(price).is_none().then(|| price_at.clone());
        assert_eq!(old(price), expected, "{price:?}");
    }
    assert_eq!(bench.headline("example-large-1"), amounts("7", "35"));

    bench.page.on("/pricing", ok(ANTHROPIC_PAGE));
    let view = bench.refreshed().await;
    assert!(view.pricing_failure.is_none());
    assert!(bench
        .entry("example-large-1")
        .model
        .pricing
        .unwrap()
        .stale_reason
        .is_none());

    // A model the provider no longer lists goes at the next read.
    bench.api.on("/v1/models", ok(json!({"data": []})));
    assert_eq!(bench.refreshed().await.model_count, 0);
}

#[tokio::test]
async fn a_rate_limit_gives_its_retry_time_and_a_network_failure_its_reason() {
    let bench = anthropic().await;
    bench.turned_on().await;
    bench.api.on(
        "/v1/models",
        Answer {
            headers: vec![("retry-after", "120".into())],
            ..answer(429, "{}")
        },
    );
    let view = bench.refreshed().await;
    assert_eq!(state(&view).0, ProviderState::RateLimited);
    let retry = parsed(&view.status.unwrap().retry_at.unwrap()).unwrap();
    let wait = (retry - Utc::now()).num_seconds();
    assert!((100..=121).contains(&wait), "{wait}");
    let provider = bench.service.provider("anthropic").unwrap();
    assert!(provider.due().unwrap() >= retry);
    let limited = bench.service.model("anthropic:example-large-1").unwrap();
    assert_eq!(limited.unavailable().unwrap().0, "rate_limited");
    // A request sent before that may still be answered, or be told less.
    let generation = provider.lock().generation();
    for (state, retry_at) in [
        (ProviderState::Reachable, None),
        (ProviderState::RateLimited, None),
        (
            ProviderState::RateLimited,
            Some(time_text(Utc::now() + chrono::TimeDelta::seconds(5))),
        ),
    ] {
        let status = ProviderStatus {
            state,
            reason: None,
            retry_at,
            observed_at: now_text(),
        };
        assert!(!provider.observe(generation, status.clone()));
        let mut read = provider.lock().catalog.clone();
        read.status = Some(status);
        assert!(bench.service.keep(provider, read, generation).await);
        assert_eq!(provider.lock().catalog.waits_until(), Some(retry));
    }
    // Until then neither a refresh nor turning it off and on contacts it.
    bench.api.seen();
    let refused = bench.service.refresh("anthropic").await.unwrap_err();
    assert!(refused.contains("asked not to be contacted before"));
    for enabled in [false, true] {
        let change = RemoteProviderChange {
            enabled: Some(enabled),
            ..Default::default()
        };
        assert!(!bench.set(change).await.unwrap().refreshing);
    }
    assert!(bench.api.seen().is_empty());

    // Another key does not have to wait, also when it is saved while the
    // provider is off and Pumas starts again before it is on.
    let change = |enabled| RemoteProviderChange {
        enabled: Some(enabled),
        credential: Some(CredentialChange::Save("another-key".into())),
        ..Default::default()
    };
    bench.set(change(false)).await.unwrap();
    let again = bench.restarted();
    let provider = again.provider("anthropic").unwrap();
    assert_eq!(provider.lock().catalog.waits_until(), None);
    bench.api.on("/v1/models", ok("not json"));
    assert!(bench.set(change(true)).await.unwrap().refreshing);
    let (failed, reason) = state(&bench.settled().await);
    assert_eq!(failed, ProviderState::ProviderError);
    assert!(reason.contains("not in a form Pumas knows"), "{reason}");
}

#[tokio::test]
async fn a_price_list_that_cannot_be_fetched_is_asked_for_again_soon() {
    let bench = anthropic().await;
    bench.turned_on().await;
    let provider = bench.service.provider("anthropic").unwrap();
    let wait = || (provider.due().unwrap() - Utc::now()).num_seconds();
    assert!(wait() > 3600);
    bench.page.on("/pricing", answer(503, ""));
    assert_eq!(state(&bench.refreshed().await).0, ProviderState::Reachable);
    assert!((30..=61).contains(&wait()), "{}", wait());
    bench.page.on(
        "/pricing",
        Answer {
            headers: vec![("retry-after", "900".into())],
            ..answer(429, "")
        },
    );
    bench.refreshed().await;
    assert!((800..=901).contains(&wait()), "{}", wait());
    // The wait is the price list's alone.
    bench.page.seen();
    bench.api.seen();
    let view = bench.refreshed().await;
    assert_eq!(state(&view).0, ProviderState::Reachable);
    let reason = view.pricing_failure.unwrap().reason;
    assert!(
        reason.contains("its site asked not to be contacted"),
        "{reason}"
    );
    assert!(bench.page.seen().is_empty());
    assert!(!bench.api.seen().is_empty());
    // A list that fails meanwhile is asked for again soon.
    bench.api.on("/v1/models", answer(500, ""));
    let view = bench.refreshed().await;
    assert_eq!(state(&view).0, ProviderState::ProviderError);
    assert!(wait() < 600, "{}", wait());
}

#[tokio::test]
async fn a_provider_turned_on_and_never_read_is_read_by_the_scheduler() {
    let bench = anthropic().await;
    bench.turned_on().await;
    let path = bench
        .dir
        .path()
        .join("remote-providers/anthropic/catalog.json");
    std::fs::remove_file(path).unwrap();
    bench.api.seen();
    let service = bench.restarted();
    tokio::select! {
        () = service.run(std::future::pending()) => {}
        () = bench.api.asked() => {}
    }
}

#[tokio::test]
async fn a_redirect_to_another_origin_is_not_followed_and_gets_no_key() {
    let bench = anthropic().await;
    let elsewhere = Fixture::start().await;
    elsewhere.on("/v1/models", ok(anthropic_list()));
    elsewhere.on("/pricing", ok(ANTHROPIC_PAGE));
    let redirect = |target: String| Answer {
        headers: vec![("location", target)],
        ..answer(302, "")
    };
    bench.api.on(
        "/v1/models",
        redirect(format!("{}/v1/models", elsewhere.origin)),
    );
    bench.page.on(
        "/pricing",
        redirect(format!("{}/pricing", elsewhere.origin)),
    );
    let (failed, reason) = state(&bench.turned_on().await);
    assert_eq!(failed, ProviderState::ProviderError);
    assert!(
        reason.contains(&elsewhere.origin) && reason.contains("does not follow"),
        "{reason}"
    );
    // Within the origin a redirect is followed, with the key.
    bench
        .api
        .on("/v1/models", redirect("/v1/models-new".into()))
        .on("/v1/models-new", ok(anthropic_list()));
    let view = bench.refreshed().await;
    assert_eq!(state(&view).0, ProviderState::Reachable);
    assert!(view
        .pricing_failure
        .unwrap()
        .reason
        .contains("does not follow"));
    assert!(elsewhere.seen().is_empty());
}

#[tokio::test]
async fn the_key_is_saved_only_in_the_keychain_and_shown_nowhere() {
    let bench = anthropic().await;
    let view = bench.turned_on().await;
    assert_eq!(
        bench
            .secrets
            .get(SecretKind::ProviderCredential, "anthropic")
            .as_deref(),
        Some(KEY)
    );
    assert!(!serde_json::to_string(&view).unwrap().contains(KEY));
    let catalog = bench.service.catalog("anthropic").unwrap();
    assert!(!serde_json::to_string(&catalog).unwrap().contains(KEY));
    let files = bench.dir.path().join("remote-providers/anthropic");
    let mut count = 0;
    for file in std::fs::read_dir(files).unwrap() {
        let text = std::fs::read_to_string(file.unwrap().path()).unwrap();
        assert!(!text.contains(KEY));
        count += 1;
    }
    assert!(count >= 2, "settings and catalog are saved");

    // A key that is no word is refused without repeating it.
    let refused = bench
        .set(RemoteProviderChange {
            credential: Some(CredentialChange::Save("two words".into())),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(!refused.contains("two words"), "{refused}");

    bench
        .set(RemoteProviderChange {
            credential: Some(CredentialChange::Remove),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(
        state(&bench.settled().await).0,
        ProviderState::MissingCredential
    );
    assert!(bench
        .secrets
        .get(SecretKind::ProviderCredential, "anthropic")
        .is_none());
}

#[tokio::test]
async fn without_a_keychain_saving_is_refused_and_the_variable_works() {
    let bench = anthropic().await;
    bench.secrets.set_available(false);
    let refused = bench.set(bench.on_with_key()).await.unwrap_err();
    assert!(refused.contains("environment variable"), "{refused}");
    assert!(
        !bench.view().await.enabled,
        "a refused change changes nothing"
    );
    bench
        .environment
        .lock()
        .unwrap()
        .insert("ANTHROPIC_API_KEY".into(), " env-key ".into());
    bench
        .set(RemoteProviderChange {
            credential: None,
            ..bench.on_with_key()
        })
        .await
        .unwrap();
    let view = bench.settled().await;
    assert_eq!(state(&view).0, ProviderState::Reachable);
    assert_eq!(view.credential.source, Some(CredentialSource::Environment));
    assert!(view.credential.store_unavailable_reason.is_some());
    assert_eq!(bench.api.seen()[0].headers["x-api-key"], "env-key");
}

#[tokio::test]
async fn an_owners_price_overrides_or_fills_in() {
    let bench = anthropic().await;
    bench.turned_on().await;
    let price = |mode, amount: &str| RemoteProviderChange {
        owner_prices: BTreeMap::from([(
            "example-large-1".to_string(),
            Some(OwnerPriceInput {
                mode,
                prices: vec![OwnerAmount {
                    unit: PriceUnit::InputToken,
                    amount: amount.into(),
                }],
            }),
        )]),
        ..Default::default()
    };
    bench
        .set(price(OwnerPriceMode::Override, "1.250"))
        .await
        .unwrap();
    let entry = bench.entry("example-large-1");
    let applied = entry.model.pricing.unwrap();
    assert_eq!(
        (applied.source, applied.prices[0].amount.as_str()),
        (PriceOrigin::Owner, "1.25")
    );
    assert_eq!(
        entry.provider_pricing.unwrap().source,
        PriceOrigin::PriceList,
        "the provider's own price stays visible"
    );

    bench
        .set(price(OwnerPriceMode::Fallback, "2"))
        .await
        .unwrap();
    assert_eq!(bench.headline("example-large-1"), amounts("7", "35"));
    bench.page.on("/pricing", answer(500, ""));
    bench.refreshed().await;
    assert_eq!(
        bench.headline("example-large-1").0.as_deref(),
        Some("2"),
        "it applies while the source cannot be read"
    );

    for (change, expected) in [
        (price(OwnerPriceMode::Override, "-1"), "is not an amount"),
        (price(OwnerPriceMode::Override, "$1"), "is not an amount"),
        (
            price(OwnerPriceMode::Override, "1e-70000"),
            "is not an amount",
        ),
    ] {
        let refused = bench.set(change).await.unwrap_err();
        assert!(refused.contains(expected), "{refused}");
    }
    let unknown = RemoteProviderChange {
        owner_prices: BTreeMap::from([(
            "nope".to_string(),
            Some(OwnerPriceInput {
                mode: OwnerPriceMode::Override,
                prices: Vec::new(),
            }),
        )]),
        ..Default::default()
    };
    assert!(bench.set(unknown).await.is_err());
    bench
        .set(RemoteProviderChange {
            owner_prices: BTreeMap::from([("example-large-1".to_string(), None)]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(bench.entry("example-large-1").owner_price.is_none());
}

#[tokio::test]
async fn the_choices_and_the_list_survive_a_restart() {
    let bench = Bench::new(shipped!("openrouter")).await;
    bench
        .api
        .on("/api/v1/models", ok(openrouter_list()))
        .on("/api/v1/key", ok("{}"));
    bench.turned_on().await;
    bench
        .set(RemoteProviderChange {
            refresh_interval_seconds: Some(Some(3600)),
            data_controls: BTreeMap::from([("data_collection".into(), Some("deny".into()))]),
            ..Default::default()
        })
        .await
        .unwrap();
    for refused in [
        RemoteProviderChange {
            refresh_interval_seconds: Some(Some(5)),
            ..Default::default()
        },
        RemoteProviderChange {
            data_controls: BTreeMap::from([("data_collection".into(), Some("sell".into()))]),
            ..Default::default()
        },
        RemoteProviderChange {
            data_controls: BTreeMap::from([("nope".into(), None)]),
            ..Default::default()
        },
    ] {
        assert!(bench.set(refused).await.is_err());
    }
    bench.api.seen();
    let again = bench.restarted();
    let view = again.list().await.remove(0);
    assert!(view.enabled);
    assert_eq!(state(&view).0, ProviderState::Reachable);
    assert_eq!(view.refresh_interval_seconds, 3600);
    assert_eq!(view.data_controls[0].selected.as_deref(), Some("deny"));
    let models = again.models();
    assert_eq!(models.len(), 2);
    assert_eq!(models[0].data_controls["data_collection"], "deny");
    assert!(bench.api.seen().is_empty(), "opening contacts nobody");

    // The scheduler has nothing due inside the interval.
    tokio::time::timeout(
        Duration::from_secs(5),
        again.run(tokio::time::sleep(Duration::from_millis(200))),
    )
    .await
    .unwrap();
    assert!(bench.api.seen().is_empty());

    // Settings that do not decode are reported and kept.
    let path = bench
        .dir
        .path()
        .join("remote-providers/openrouter/settings.json");
    std::fs::write(&path, "{\"version\": 1, \"enabled\": \"yes\"}").unwrap();
    let broken = bench.restarted();
    let view = broken.list().await.remove(0);
    assert!(!view.enabled);
    assert!(view.unavailable_reason.is_some());
    assert!(broken.set("openrouter", bench.on_with_key()).await.is_err());
    assert!(std::fs::read_to_string(&path).unwrap().contains("yes"));
}

#[tokio::test]
async fn a_wait_for_one_model_is_its_own_and_its_end_is_told() {
    let bench = Bench::new(shipped!("openrouter")).await;
    bench
        .api
        .on("/api/v1/models", ok(openrouter_list()))
        .on("/api/v1/key", ok(json!({"data": {}})));
    bench.turned_on().await;
    let provider = bench.service.provider("openrouter").unwrap();
    let model = |id: &str| {
        let model = bench.service.model(&format!("openrouter:example/{id}"));
        model.unwrap()
    };
    let generation = provider.lock().generation();
    let wait = |millis| ModelWait {
        until: Utc::now() + chrono::TimeDelta::milliseconds(millis),
        reason: "the limit of this model".into(),
    };
    assert!(!provider.model_waits(generation + 1, "example/one", wait(60_000)));
    assert!(!provider.model_waits(generation, "example/one", wait(0)));
    assert!(provider.model_waits(generation, "example/one", wait(60_000)));
    // Nor is it cut short by what another request was told.
    assert!(!provider.model_waits(generation, "example/one", wait(1_000)));
    let limited = model("one");
    assert_eq!(limited.status.state, ProviderState::RateLimited);
    assert_eq!(
        limited.unavailable(),
        Some(("rate_limited", "OpenRouter: the limit of this model".into()))
    );
    assert_eq!(limited.provider_retry_at, None);
    assert_eq!(model("auto").unavailable(), None);
    assert_eq!(state(&bench.view().await).0, ProviderState::Reachable);
    // A list that is read meanwhile does not end it.
    bench.refreshed().await;
    assert!(model("one").unavailable().is_some());

    // The longer of both waits holds, and the provider's is for every model.
    let closed = |seconds| ProviderStatus {
        state: ProviderState::RateLimited,
        reason: Some("all of it".into()),
        retry_at: Some(retry_text(Utc::now() + chrono::TimeDelta::seconds(seconds))),
        observed_at: now_text(),
    };
    for (seconds, reason) in [(20, "the limit of this model"), (600, "all of it")] {
        assert!(provider.observe(generation, closed(seconds)));
        assert_eq!(model("one").status.reason.as_deref(), Some(reason));
        assert!(model("one").provider_retry_at.is_some());
        assert_eq!(model("auto").status.reason.as_deref(), Some("all of it"));
    }

    // Another key has no such wait.
    bench.turned_on().await;
    assert_eq!(model("one").unavailable(), None);

    let generation = provider.lock().generation();
    let mut changes = bench.service.subscribe();
    let ended = async {
        // It is heard of also when the schedule already sleeps.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(provider.model_waits(generation, "example/one", wait(300)));
        changes.mark_unchanged();
        changes.changed().await.unwrap();
        assert!(provider.lock().model_waits.is_empty());
    };
    tokio::time::timeout(Duration::from_secs(20), bench.service.run(ended))
        .await
        .unwrap();
    assert_eq!(model("one").unavailable(), None);
}

#[tokio::test]
async fn the_scheduler_reads_a_provider_that_is_due() {
    let bench = anthropic().await;
    bench.turned_on().await;
    // As if the last read were two days ago.
    let path = bench
        .dir
        .path()
        .join("remote-providers/anthropic/catalog.json");
    let mut stored: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    stored["last_read_at"] = json!("2026-01-01T00:00:00Z");
    std::fs::write(&path, stored.to_string()).unwrap();
    bench.api.seen();
    let again = bench.restarted();
    let mut changes = again.subscribe();
    let done = async {
        while again.models()[0].observed_at == stored["observed_at"]
            && bench.api.seen.lock().unwrap().is_empty()
        {
            changes.changed().await.unwrap();
        }
    };
    tokio::time::timeout(Duration::from_secs(20), again.run(done))
        .await
        .expect("the due provider is read");
    assert!(!bench.api.seen().is_empty());
}

#[tokio::test]
async fn the_end_of_a_models_wait_is_told_while_a_list_is_read() {
    let bench = anthropic().await;
    bench.turned_on().await;
    // As if the last read were long ago, and the next one never ends.
    let path = (bench.dir.path()).join("remote-providers/anthropic/catalog.json");
    let mut stored: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    stored["last_read_at"] = json!("2026-01-01T00:00:00Z");
    std::fs::write(&path, stored.to_string()).unwrap();
    bench.api.seen();
    let held = Answer {
        hold: Some(Arc::new(Notify::new())),
        ..ok(anthropic_list())
    };
    bench.api.on("/v1/models", held);
    let again = bench.restarted();
    let provider = again.provider("anthropic").unwrap();
    let mut changes = again.subscribe();
    let ended = async {
        bench.api.asked().await;
        let generation = provider.lock().generation();
        let wait = ModelWait {
            until: Utc::now() + chrono::TimeDelta::milliseconds(300),
            reason: "the limit of this model".into(),
        };
        assert!(provider.model_waits(generation, "any", wait));
        while !provider.lock().model_waits.is_empty() {
            changes.changed().await.unwrap();
        }
        assert!(provider.lock().refreshing, "the read still runs");
    };
    tokio::time::timeout(Duration::from_secs(20), again.run(ended))
        .await
        .expect("the end is told during the read");
}

#[tokio::test]
async fn a_stop_ends_every_read_and_none_starts_again() {
    let bench = anthropic().await;
    let hold = Arc::new(Notify::new());
    bench.api.on(
        "/v1/models",
        Answer {
            hold: Some(hold.clone()),
            ..ok(anthropic_list())
        },
    );
    // This read is the change's own, not the scheduler's.
    bench.set(bench.on_with_key()).await.unwrap();
    bench.api.asked().await;
    let stop = std::future::ready(());
    tokio::time::timeout(Duration::from_secs(20), bench.service.run(stop))
        .await
        .expect("a held answer holds up no stop");
    assert!(!bench.view().await.refreshing);
    hold.notify_waiters();
    bench.api.seen();
    bench
        .set(RemoteProviderChange {
            credential: Some(CredentialChange::Save("another-key".into())),
            ..Default::default()
        })
        .await
        .unwrap();
    bench.settled().await;
    assert!(bench.api.seen().is_empty());
    assert!(bench.service.models().is_empty());
    let dir = bench.dir.path().join("remote-providers/anthropic");
    assert!(!dir.join("catalog.json").exists());
}

#[tokio::test]
async fn a_changed_notice_turns_the_provider_off_until_it_is_accepted_again() {
    let bench = anthropic().await;
    bench.turned_on().await;
    let mut manifest = bench.manifest.clone();
    manifest.remote.notice.push("Something new.".into());
    let updated = Bench::open(&manifest, &bench.dir, &bench.store, &bench.environment);
    let view = updated.list().await.remove(0);
    assert!(!view.enabled);
    assert!(!view.notice.accepted);
    assert!(updated.models().is_empty());
}

#[tokio::test]
async fn turning_a_provider_off_hides_its_models_and_ends_a_read_in_flight() {
    let bench = anthropic().await;
    bench.turned_on().await;
    let provider = bench.service.provider("anthropic").unwrap().clone();
    bench.api.seen();
    bench.page.seen();
    let hold = Arc::new(Notify::new());
    bench.api.on(
        "/v1/models",
        Answer {
            hold: Some(hold.clone()),
            ..ok(anthropic_list())
        },
    );
    let service = bench.service.clone();
    let reading = tokio::spawn(async move { service.refresh("anthropic").await });
    bench.api.asked().await;
    bench
        .set(RemoteProviderChange {
            enabled: Some(false),
            ..Default::default()
        })
        .await
        .unwrap();
    // The read ends without its answer, and asks for nothing more.
    let view = tokio::time::timeout(Duration::from_secs(20), reading)
        .await
        .expect("the read ends")
        .unwrap()
        .unwrap();
    assert!(!view.refreshing);
    hold.notify_one();
    assert_eq!(bench.api.seen().len(), 1);
    assert!(bench.page.seen().is_empty());
    assert!(bench.service.models().is_empty());
    assert!(bench.service.catalog("anthropic").is_err());
    assert!(provider.due().is_none());
    // The key stays for the next time.
    assert!(bench
        .secrets
        .get(SecretKind::ProviderCredential, "anthropic")
        .is_some());
}

#[tokio::test]
async fn a_key_for_a_new_gateway_never_reaches_the_old_one_from_a_read_in_flight() {
    let bench = Bench::new(shipped!("community-tokens-gateway")).await;
    let list = || ok(json!({"object": "list", "data": []}));
    bench.api.on("/v1/models", list());
    bench.turned_on().await;
    bench.api.seen();
    // A read of the old gateway waits on the keychain while both change.
    let (loading, is_loading) = std::sync::mpsc::channel();
    let (go_on, may_go_on) = std::sync::mpsc::channel::<()>();
    bench.secrets.before_next_load(move || {
        loading.send(()).unwrap();
        let _ = may_go_on.recv();
    });
    let (service, id) = (bench.service.clone(), bench.id().to_string());
    let reading = tokio::spawn(async move { service.refresh(&id).await });
    tokio::task::spawn_blocking(move || is_loading.recv().unwrap())
        .await
        .unwrap();
    let new = Fixture::start().await;
    new.on("/v1/models", list());
    bench
        .set(RemoteProviderChange {
            base_url: Some(Some(new.origin.clone())),
            credential: Some(CredentialChange::Save("key-for-the-new-one".into())),
            ..Default::default()
        })
        .await
        .unwrap();
    go_on.send(()).unwrap();
    reading.await.unwrap().unwrap();
    let view = bench.settled().await;
    assert_eq!(state(&view).0, ProviderState::Reachable);
    assert!(bench.api.seen().is_empty());
    assert!(format!("{:?}", new.seen()).contains("key-for-the-new-one"));
}

#[tokio::test]
async fn a_refused_change_leaves_the_working_key_in_use() {
    let bench = Bench::new(shipped!("community-tokens-gateway")).await;
    bench
        .api
        .on("/v1/models", ok(json!({"object": "list", "data": []})));
    bench.turned_on().await;
    let change = |key: &str| RemoteProviderChange {
        base_url: Some(Some("https://gateway.example.org".into())),
        credential: Some(CredentialChange::Save(key.into())),
        ..Default::default()
    };
    assert!(bench.set(change("two words")).await.is_err());
    bench
        .secrets
        .fail_next(crate::secret_store::MemoryOperation::Store);
    assert!(bench.set(change("another-key")).await.is_err());
    for service in [bench.service.clone(), bench.restarted()] {
        bench.api.seen();
        let view = service.refresh(bench.id()).await.unwrap();
        assert_eq!(state(&view).0, ProviderState::Reachable);
        assert_eq!(view.base_url, bench.api.origin);
        let seen = bench.api.seen();
        assert!(seen
            .iter()
            .all(|seen| seen.headers["authorization"].ends_with(KEY)));
        assert!(!seen.is_empty());
    }
}

#[tokio::test]
async fn a_stop_lets_a_change_that_has_started_finish() {
    let bench = anthropic().await;
    let (storing, is_storing) = tokio::sync::oneshot::channel();
    bench.secrets.before_next_store(move || {
        let _ = storing.send(());
        std::thread::sleep(Duration::from_millis(300));
    });
    // Its caller leaves while the key is on its way to the keychain.
    tokio::select! {
        _ = bench.set(bench.on_with_key()) => panic!("the change ended first"),
        stored = is_storing => stored.unwrap(),
    }
    bench.service.run(std::future::ready(())).await;
    let view = bench.restarted().list().await.remove(0);
    assert!(view.enabled, "the settings were saved with the key");
    assert_eq!(view.credential.source, Some(CredentialSource::Saved));
}

#[tokio::test]
async fn a_keychain_that_does_not_answer_holds_up_no_stop() {
    let bench = anthropic().await;
    bench.turned_on().await;
    let (_kept_open, never) = std::sync::mpsc::channel::<()>();
    bench.secrets.before_next_load(move || {
        let _ = never.recv();
    });
    let service = bench.restarted();
    tokio::time::timeout(
        Duration::from_secs(20),
        service.run(tokio::time::sleep(Duration::from_millis(50))),
    )
    .await
    .expect("the scheduler stops");
}

#[tokio::test]
async fn a_provider_that_is_turned_on_is_read_once_beside_the_scheduler() {
    let bench = anthropic().await;
    let hold = Arc::new(Notify::new());
    bench.api.on(
        "/v1/models",
        Answer {
            hold: Some(hold.clone()),
            ..answer(429, "{}")
        },
    );
    let done = async {
        bench.set(bench.on_with_key()).await.unwrap();
        bench.api.asked().await;
        // Time for the other of the two to queue behind this read.
        tokio::time::sleep(Duration::from_millis(100)).await;
        hold.notify_one();
        bench.settled().await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    tokio::time::timeout(Duration::from_secs(20), bench.service.run(done))
        .await
        .unwrap();
    assert_eq!(bench.api.seen().len(), 1);
}

#[test]
fn the_time_a_provider_gave_is_never_shortened() {
    let at = parsed("2026-12-30T10:00:00Z").unwrap();
    assert_eq!(retry_text(at), "2026-12-30T10:00:00Z");
    let later = at + chrono::TimeDelta::milliseconds(1);
    assert_eq!(retry_text(later), "2026-12-30T10:00:01Z");
}

#[tokio::test]
async fn a_rate_limit_ends_when_its_time_is_over() {
    let bench = anthropic().await;
    bench.turned_on().await;
    let provider = bench.service.provider("anthropic").unwrap();
    let limited = |retry_at: &str| {
        provider.lock().catalog.status = Some(ProviderStatus {
            state: ProviderState::RateLimited,
            reason: Some("wait".into()),
            retry_at: Some(retry_at.into()),
            observed_at: now_text(),
        });
        let model = bench.service.model("anthropic:example-large-1").unwrap();
        (model.status.state, model.unavailable().map(|why| why.0))
    };
    assert_eq!(
        limited("2999-01-01T00:00:00Z"),
        (ProviderState::RateLimited, Some("rate_limited"))
    );
    assert_eq!(
        limited("2020-01-01T00:00:00Z"),
        (ProviderState::Unknown, None)
    );
    // Without a stated time the next request may be sent.
    bench.api.on("/v1/models", answer(429, "{}"));
    let view = bench.refreshed().await;
    assert_eq!(state(&view).0, ProviderState::RateLimited);
    let model = bench.service.model("anthropic:example-large-1").unwrap();
    assert!(model.unavailable().is_none());
}

#[tokio::test]
async fn a_very_long_interval_is_only_a_long_wait() {
    let bench = anthropic().await;
    bench.turned_on().await;
    for seconds in [u64::MAX, i64::MAX as u64, 10_000_000_000_000] {
        bench
            .set(RemoteProviderChange {
                refresh_interval_seconds: Some(Some(seconds)),
                ..Default::default()
            })
            .await
            .unwrap();
        let due = bench.service.provider("anthropic").unwrap().due().unwrap();
        assert!(due > Utc::now() + chrono::Duration::days(365), "{seconds}");
    }
}

#[tokio::test]
async fn a_list_that_cannot_be_read_ages_the_prices_in_it() {
    let bench = Bench::new(shipped!("openrouter")).await;
    bench
        .api
        .on("/api/v1/models", ok(openrouter_list()))
        .on("/api/v1/key", ok(json!({"data": {}})));
    bench.turned_on().await;
    bench
        .set(RemoteProviderChange {
            owner_prices: BTreeMap::from([(
                "example/one".to_string(),
                Some(OwnerPriceInput {
                    mode: OwnerPriceMode::Fallback,
                    prices: vec![OwnerAmount {
                        unit: PriceUnit::InputToken,
                        amount: "3".into(),
                    }],
                }),
            )]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(bench.headline("example/one"), amounts("2", "4"));
    bench.api.on("/api/v1/models", answer(500, "{}"));
    bench.refreshed().await;
    let entry = bench.entry("example/one");
    let old = entry.provider_pricing.unwrap();
    assert!(old.stale_reason.unwrap().contains("HTTP 500"));
    assert_eq!(bench.headline("example/one").0.as_deref(), Some("3"));
    let decides = || bench.entry("example/auto").model.charges_unasked;
    assert!(decides().is_some());

    let mut list = openrouter_list();
    list["data"][1]["pricing"] = json!({"prompt": "0.000001", "completion": "0.000001"});
    bench.api.on("/api/v1/models", ok(list));
    bench.refreshed().await;
    assert_eq!(bench.headline("example/one"), amounts("2", "4"));
    // The list says now that it is a model like the others.
    assert_eq!(decides(), None);
}

#[tokio::test]
async fn an_old_price_ends_once_the_new_one_is_read() {
    let bench = anthropic().await;
    bench.turned_on().await;
    let input = "| Example Large 1 | $7 / MTok |";
    assert!(ANTHROPIC_PAGE.contains(input));
    let prices = || {
        let pricing = bench.entry("example-large-1").model.pricing.unwrap();
        assert!(pricing.stale_reason.is_none());
        let old = pricing.prices.iter().filter_map(|price| price.old.clone());
        (pricing.prices.len(), old.collect::<Vec<_>>())
    };
    // The input price is there and cannot be read; output is new.
    let unreadable = ANTHROPIC_PAGE
        .replace(input, "| Example Large 1 | $7 / 2 MTok |")
        .replace("$35 / MTok |", "$36 / MTok |");
    bench.page.on("/pricing", ok(unreadable));
    for _ in 0..2 {
        bench.refreshed().await;
        let (count, old) = prices();
        assert_eq!((count, old.len()), (9, 1));
        assert!(old[0].reason.contains("$7 / 2 MTok"));
        assert_eq!(bench.headline("example-large-1"), amounts("7", "36"));
    }
    // One price is dropped and one changed: what is stated now holds.
    let changed =
        ANTHROPIC_PAGE.replace("$0.70 / MTok<sup>1</sup> | $35 / MTok |", " | $36 / MTok |");
    bench.page.on("/pricing", ok(&changed));
    bench.refreshed().await;
    assert_eq!(prices(), (8, Vec::new()));
    // A table is no longer found: its prices are old, and no others.
    bench.page.on(
        "/pricing",
        ok(changed
            .replace("### Batch processing", "### Something else")
            .replace("$36 / MTok |", "$37 / MTok |")),
    );
    bench.refreshed().await;
    let (count, old) = prices();
    assert_eq!((count, old.len()), (8, 2));
    assert!(old[0].reason.contains("no table was found"));
    assert_eq!(bench.headline("example-large-1"), amounts("7", "37"));
    // A row with a cell too many leaves the standard prices old, and never
    // shows another tier's as the model's.
    bench.page.on(
        "/pricing",
        ok(ANTHROPIC_PAGE.replace(input, "| Example Large 1 | $1 | $7 / MTok |")),
    );
    bench.refreshed().await;
    assert_eq!(bench.headline("example-large-1"), amounts("7", "37"));
    let headline = bench.entry("example-large-1").headline_price.unwrap();
    assert!(headline.input.unwrap().old.is_some());
}

#[tokio::test]
async fn a_key_change_that_cannot_be_saved_is_undone() {
    let bench = anthropic().await;
    bench.turned_on().await;
    let dir = bench.dir.path().join("remote-providers/anthropic");
    let moved = dir.with_extension("moved");
    let (from, to) = (dir.clone(), moved.clone());
    bench.secrets.before_next_store(move || {
        std::fs::rename(&from, &to).unwrap();
        std::fs::write(&from, "in the way").unwrap();
    });
    let change = RemoteProviderChange {
        credential: Some(CredentialChange::Save("another-key".into())),
        ..Default::default()
    };
    let refused = bench.set(change).await.unwrap_err();
    assert!(refused.contains("cannot be saved"), "{refused}");
    std::fs::remove_file(&dir).unwrap();
    std::fs::rename(&moved, &dir).unwrap();
    let saved = bench
        .secrets
        .get(SecretKind::ProviderCredential, "anthropic");
    assert_eq!(saved.as_deref(), Some(KEY));
    bench.settled().await;
    bench.api.seen();
    assert_eq!(state(&bench.refreshed().await).0, ProviderState::Reachable);
    assert!(bench
        .api
        .seen()
        .iter()
        .all(|seen| seen.headers["x-api-key"] == KEY));
}

#[tokio::test]
async fn a_new_gateways_key_is_never_bound_to_the_old_one() {
    let bench = Bench::new(shipped!("community-tokens-gateway")).await;
    bench
        .api
        .on("/v1/models", ok(json!({"object": "list", "data": []})));
    bench.turned_on().await;
    // The settings file is written and the save fails, and then the old key
    // cannot be put back.
    let provider = bench.service.provider(bench.id()).unwrap();
    let (fail_save, secrets) = (provider.fail_next_save.clone(), bench.secrets.clone());
    bench.secrets.before_next_store(move || {
        fail_save.store(true, Ordering::SeqCst);
        secrets.fail_next(crate::secret_store::MemoryOperation::Load);
    });
    let change = RemoteProviderChange {
        base_url: Some(Some("https://gateway.example.org".into())),
        credential: Some(CredentialChange::Save("key-for-the-new-one".into())),
        ..Default::default()
    };
    let refused = bench.set(change).await.unwrap_err();
    assert!(refused.contains("must be entered again"), "{refused}");
    let saved = bench
        .secrets
        .get(SecretKind::ProviderCredential, bench.id());
    assert_eq!(saved.as_deref(), Some("key-for-the-new-one"));
    let dir = bench.dir.path().join("remote-providers").join(bench.id());
    assert_eq!(load(&dir).unwrap().credential_origin, None);
    bench.settled().await;
    bench.api.seen();
    for service in [bench.service.clone(), bench.restarted()] {
        let view = service.refresh(bench.id()).await.unwrap();
        assert_eq!(state(&view).0, ProviderState::MissingCredential);
    }
    assert!(!format!("{:?}", bench.api.seen()).contains("key-for-the-new-one"));
}

#[tokio::test]
async fn a_key_that_cannot_be_read_can_be_removed_after_the_gateway_changed() {
    let bench = Bench::new(shipped!("community-tokens-gateway")).await;
    bench
        .api
        .on("/v1/models", ok(json!({"object": "list", "data": []})));
    bench.turned_on().await;
    let other = RemoteProviderChange {
        base_url: Some(Some("https://gateway.example.org".into())),
        enabled: Some(false),
        ..Default::default()
    };
    bench.set(other).await.unwrap();
    bench
        .secrets
        .fail_next(crate::secret_store::MemoryOperation::Load);
    let remove = RemoteProviderChange {
        credential: Some(CredentialChange::Remove),
        ..Default::default()
    };
    bench.set(remove).await.unwrap();
    let saved = bench
        .secrets
        .get(SecretKind::ProviderCredential, bench.id());
    assert_eq!(saved, None);
}

#[tokio::test]
async fn a_key_that_cannot_be_read_is_not_replaced_by_one_for_another_gateway() {
    let bench = Bench::new(shipped!("community-tokens-gateway")).await;
    bench
        .api
        .on("/v1/models", ok(json!({"object": "list", "data": []})));
    bench.turned_on().await;
    let change = || RemoteProviderChange {
        base_url: Some(Some("https://gateway.example.org".into())),
        credential: Some(CredentialChange::Save("key-for-the-new-one".into())),
        ..Default::default()
    };
    bench.secrets.set_unreachable(true);
    let refused = bench.set(change()).await.unwrap_err();
    assert!(refused.contains("was not replaced"), "{refused}");
    bench.secrets.set_unreachable(false);
    // The key from before is still in use.
    bench.api.seen();
    assert_eq!(state(&bench.refreshed().await).0, ProviderState::Reachable);
    let seen = bench.api.seen();
    assert!(!seen.is_empty());
    assert!(seen
        .iter()
        .all(|seen| seen.headers["authorization"] == format!("Bearer {KEY}")));
}

#[tokio::test]
async fn a_read_goes_on_when_its_caller_goes_away() {
    let bench = anthropic().await;
    bench.turned_on().await;
    bench.api.seen();
    let hold = Arc::new(Notify::new());
    bench.api.on(
        "/v1/models",
        Answer {
            hold: Some(hold.clone()),
            ..ok(anthropic_list())
        },
    );
    tokio::select! {
        _ = bench.service.refresh("anthropic") => panic!("the answer is held"),
        () = bench.api.asked() => {}
    }
    hold.notify_one();
    assert!(!bench.settled().await.refreshing);
}

#[tokio::test]
async fn settings_edited_by_hand_cannot_make_reads_race() {
    let bench = Bench::new(shipped!("community-tokens-gateway")).await;
    bench
        .api
        .on("/v1/models", ok(json!({"object": "list", "data": []})));
    bench.turned_on().await;
    let path = bench
        .dir
        .path()
        .join("remote-providers/community-tokens-gateway/settings.json");
    let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let edited = |field: &str, value: Value| {
        let mut settings = saved.clone();
        settings[field] = value;
        std::fs::write(&path, settings.to_string()).unwrap();
        bench.restarted()
    };
    let quick = edited("refresh_interval_seconds", json!(0));
    let provider = quick.provider(bench.id()).unwrap();
    assert!(provider.due().unwrap() > Utc::now());
    let wrong = edited("base_url", json!("not an address"));
    let view = wrong.list().await.remove(0);
    assert!(view
        .unavailable_reason
        .unwrap()
        .contains("saved gateway address"));
    assert!(wrong.provider(bench.id()).unwrap().due().is_none());
}

#[tokio::test]
async fn ids_split_at_the_first_colon() {
    let bench = Bench::new(shipped!("ollama-cloud")).await;
    let (provider, model) = bench
        .service
        .split_model_id("ollama-cloud:example-a:70b")
        .unwrap();
    assert_eq!(
        (provider.id.as_str(), model),
        ("ollama-cloud", "example-a:70b")
    );
    assert!(bench.service.split_model_id("example-a:70b").is_none());
    assert!(bench.service.split_model_id("llm/example/one").is_none());
}

#[tokio::test]
async fn sharing_is_accepted_for_each_provider_and_connector_and_kept() {
    let bench = anthropic().await;
    bench.turned_on().await;
    let with = |id: &str| SharedWith {
        id: id.into(),
        network: "Example Network".into(),
    };
    let sharing = |service: &RemoteProviders, id: &str| service.sharing("anthropic", &with(id));
    let before = sharing(&bench.service, "one").unwrap();
    assert!(before.is_on && !before.notice.accepted && !before.is_elsewhere);
    let text = before.notice.lines.join(" ");
    for part in ["under your account", "You pay", "Example Network", "terms"] {
        assert!(text.contains(part), "{text}");
    }
    assert!(before.notice.terms_url.starts_with("https://"));
    let accept = |id: &str, version: &str| RemoteProviderChange {
        accept_sharing_notice: Some((with(id), version.to_owned())),
        ..Default::default()
    };
    let refused = bench.set(accept("one", "1-earlier")).await.unwrap_err();
    assert!(refused.contains("changed since"), "{refused}");
    bench
        .set(accept("one", &before.notice.version))
        .await
        .unwrap();
    assert!(sharing(&bench.service, "one").unwrap().notice.accepted);
    // Another connector asks again, and so does another network behind it.
    assert!(!sharing(&bench.service, "two").unwrap().notice.accepted);
    let renamed = SharedWith {
        network: "Other Network".into(),
        ..with("one")
    };
    let renamed = bench.service.sharing("anthropic", &renamed).unwrap();
    assert!(!renamed.notice.accepted);
    let after = bench.restarted();
    assert!(sharing(&after, "one").unwrap().notice.accepted);
    assert!(bench.service.sharing("nobody", &with("one")).is_none());
}

/// A model that searches by itself is known as one until its provider's list
/// says otherwise, whatever its price is.
#[tokio::test]
async fn what_a_model_is_charged_for_unasked_outlives_its_price() {
    let bench = Bench::new(shipped!("openai")).await;
    let list = json!({"data": [{"id": "example-search"}, {"id": "example-mini"},
        {"id": "example-search-2026-01-31"}], "has_more": false});
    bench.api.on("/v1/models", ok(list));
    let page = include_str!("fixtures/openai-pricing.md");
    bench.page.on("/pricing", ok(page));
    bench.turned_on().await;
    let why = |id: &str| bench.entry(id).model.charges_unasked;
    assert!(why("example-search").unwrap().contains("searches the web"));
    assert_eq!(why("example-mini"), None);
    // A version of it has no row of its own.
    let version = bench.entry("example-search-2026-01-31").model;
    assert!(version.pricing.is_none() && version.charges_unasked.is_some());

    let price = OwnerPriceInput {
        mode: OwnerPriceMode::Override,
        prices: vec![OwnerAmount {
            unit: PriceUnit::InputToken,
            amount: "3".into(),
        }],
    };
    let owner_prices = BTreeMap::from([("example-search".to_string(), Some(price))]);
    let change = RemoteProviderChange {
        owner_prices,
        ..Default::default()
    };
    bench.set(change).await.unwrap();
    assert!(why("example-search").is_some());

    // The page has moved, or no longer has the table.
    let moved = page.replace("specialized-models", "other-models");
    // A version that is new then is known by the model it is one of.
    let list = json!({"data": [{"id": "example-search"}, {"id": "example-mini"},
        {"id": "example-search-2026-02-28"}, {"id": "example-mini-2026-02-28"}],
        "has_more": false});
    bench.api.on("/v1/models", ok(list));
    for answer in [answer(500, ""), ok(moved)] {
        bench.page.on("/pricing", answer);
        bench.refreshed().await;
        assert!(why("example-search").is_some());
        assert!(why("example-search-2026-02-28").is_some());
        assert_eq!(why("example-mini-2026-02-28"), None);
        assert_eq!(why("example-mini"), None);
    }
    // Its row was read, and other tables that the manifest names were not.
    let part = page.replace("| Search |", "| Other |");
    bench.page.on("/pricing", ok(part));
    bench.refreshed().await;
    assert!(why("example-search").is_some());
}
