//! Requests per path: what reaches Hugging Face for each thing a person does
//! (the "Calls per path" table of issue #376).
use super::*;
use model_library::{
    HfAnswerSource, HfLocalMatches, HfSearchAnswer, HfSearchNoticeCode, HfSearchOptions,
    HfSearchParams,
};
use std::collections::VecDeque;

/// A stand-in for the Hub that answers as the real one does, with a list of
/// repositories to search, and records each request.
struct Hub {
    base: String,
    requests: Arc<StdMutex<Vec<String>>>,
    /// Answers to give instead, first come first served: a status line and
    /// headers.
    instead: Arc<StdMutex<VecDeque<(&'static str, &'static str)>>>,
    /// How long each answer takes.
    delay: Arc<StdMutex<std::time::Duration>>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.server.abort();
    }
}

const REPOS: [(&str, &str, u64); 5] = [
    ("acme/tiny-qwen-GGUF", "text-generation", 50),
    ("acme/qwen-large", "text-generation", 900),
    ("other/qwen-image", "text-to-image", 70),
    ("other/unrelated", "text-generation", 9000),
    ("small/unrelated-too", "text-generation", 1),
];

fn entry(repo: &str, kind: &str, downloads: u64) -> serde_json::Value {
    let mut entry = serde_json::json!({
        "modelId": repo, "sha": "a".repeat(40), "private": false, "gated": false,
        "lastModified": "2026-10-01T00:00:00.000Z", "downloads": downloads,
        "pipeline_tag": kind, "tags": ["gguf", format!("base_model:{repo}")],
        "siblings": [{"rfilename": "Tiny-Q4_K_M.gguf"}],
        "cardData": {"license": "apache-2.0"},
    });
    // The Hub leaves the card out for a repository without one.
    if repo == "other/qwen-image" {
        entry.as_object_mut().unwrap().remove("cardData");
    }
    entry
}

impl Hub {
    async fn new() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(StdMutex::new(Vec::new()));
        let instead: Arc<StdMutex<VecDeque<(&'static str, &'static str)>>> = Arc::default();
        let delay = Arc::new(StdMutex::new(std::time::Duration::ZERO));
        let (seen, replies, wait) = (requests.clone(), instead.clone(), delay.clone());
        let server = tokio::spawn(async move {
            loop {
                let (mut socket, _) = crate::test_http::accept(&listener).await.unwrap();
                let (seen, replies, wait) = (seen.clone(), replies.clone(), wait.clone());
                tokio::spawn(async move {
                    let mut bytes = Vec::new();
                    while !bytes.ends_with(b"\r\n\r\n") {
                        bytes.push(socket.read_u8().await.unwrap());
                    }
                    let request = String::from_utf8(bytes).unwrap();
                    seen.lock().unwrap().push(request.clone());
                    let wait = *wait.lock().unwrap();
                    tokio::time::sleep(wait).await;
                    let instead = replies.lock().unwrap().pop_front();
                    let (status, headers, body) = match instead {
                        Some((status, headers)) => (status, headers, String::new()),
                        None => ("200 OK", "ETag: W/\"v1\"\r\n", body(&request)),
                    };
                    let response = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                });
            }
        });
        Self {
            base,
            requests,
            instead,
            delay,
            server,
        }
    }
    async fn api(&self, root: &std::path::Path) -> Arc<PumasApi> {
        let api = Arc::new(
            super::super::tests::recovery_api_fixture(root, Some(self.base.clone())).await,
        );
        api.primary()
            .hf_client
            .as_ref()
            .unwrap()
            .set_metadata_fixture_auth(None)
            .await;
        api
    }
    /// The requests since the last call, by method and path.
    fn taken(&self) -> Vec<String> {
        std::mem::take(&mut *self.requests.lock().unwrap())
    }
    fn count(&self) -> usize {
        self.taken().len()
    }
    fn answer_instead(&self, status: &'static str, headers: &'static str) {
        self.instead.lock().unwrap().push_back((status, headers));
    }
}

fn body(request: &str) -> String {
    let path = request.split_whitespace().nth(1).unwrap();
    let url = url::Url::parse(&format!("http://hub{path}")).unwrap();
    if path.contains("/tree/") {
        return serde_json::json!([{"type": "file", "path": "Tiny-Q4_K_M.gguf", "size": 24,
            "lfs": {"oid": "c".repeat(64), "size": 24}}])
        .to_string();
    }
    let query: std::collections::HashMap<String, String> = url.query_pairs().into_owned().collect();
    if let Some(search) = query.get("search") {
        let limit: usize = query["limit"].parse().unwrap();
        let search = search.to_lowercase();
        let listed: Vec<_> = REPOS
            .iter()
            .filter(|(repo, kind, _)| {
                repo.contains(&search) && query.get("pipeline_tag").is_none_or(|tag| tag == kind)
            })
            .take(limit)
            .map(|(repo, kind, downloads)| entry(repo, kind, *downloads))
            .collect();
        return serde_json::Value::from(listed).to_string();
    }
    let repo = path
        .trim_start_matches("/api")
        .trim_start_matches("/models/")
        .trim_end_matches("/revision/main");
    entry(repo, "text-generation", 50).to_string()
}

async fn search(api: &PumasApi, query: &str, limit: usize) -> Vec<models::HuggingFaceModel> {
    api.search_hf_models_with_hydration(query, None, limit, 0)
        .await
        .unwrap()
}

async fn answer(
    api: &PumasApi,
    query: &str,
    refresh: bool,
    local: HfLocalMatches,
    session: Option<&str>,
) -> HfSearchAnswer {
    api.search_hf_models_answer(
        &HfSearchParams {
            query: query.into(),
            limit: Some(25),
            hydrate_limit: Some(0),
            refresh,
            ..Default::default()
        },
        &HfSearchOptions {
            local,
            session: session.map(str::to_owned),
        },
    )
    .await
    .unwrap()
}

fn ids(models: &[models::HuggingFaceModel]) -> Vec<&str> {
    models.iter().map(|model| model.repo_id.as_str()).collect()
}

#[tokio::test]
async fn repeating_a_search_and_opening_what_it_listed_ask_nothing_again() {
    let hub = Hub::new().await;
    let root = tempfile::tempdir().unwrap();
    let api = hub.api(root.path()).await;
    let first = search(&api, "qwen", 25).await;
    assert_eq!(first.len(), 3);
    assert_eq!(hub.count(), 1);
    // The same search, one for fewer results, and one for more than there
    // are, are answered by it.
    assert_eq!(ids(&search(&api, " Qwen ", 25).await), ids(&first));
    assert_eq!(ids(&search(&api, "qwen", 2).await), ids(&first)[..2]);
    assert_eq!(ids(&search(&api, "qwen", 60).await), ids(&first));
    assert_eq!(hub.count(), 0);
    // Its details came with it, for anyone signed in or not.
    let client = api.primary().hf_client.as_ref().unwrap();
    let details = client
        .get_model_info_cached("acme/qwen-large")
        .await
        .unwrap();
    assert_eq!(details.license.as_deref(), Some("apache-2.0"));
    let without_card = client
        .get_model_info_cached("other/qwen-image")
        .await
        .unwrap();
    assert_eq!(without_card.model_card, None);
    assert_eq!(hub.count(), 0);
    client
        .set_metadata_fixture_auth(Some("owned-fixture-a".into()))
        .await;
    client
        .get_model_info_cached("acme/qwen-large")
        .await
        .unwrap();
    assert_eq!(hub.count(), 0);
    client.set_metadata_fixture_auth(None).await;
    // Hugging Face's search does not say file sizes: the download menu asks
    // for a repository's files once.
    let menu = api
        .get_hf_download_details("acme/qwen-large", &[])
        .await
        .unwrap();
    assert_eq!(menu.total_size_bytes, Some(24));
    assert_eq!(hub.count(), 1);
    api.get_hf_download_details("acme/qwen-large", &[])
        .await
        .unwrap();
    assert_eq!(hub.count(), 0);
    // All of it holds after a restart.
    api.shutdown_downloads().await.unwrap();
    drop(api);
    let api = hub.api(root.path()).await;
    search(&api, "qwen", 25).await;
    let client = api.primary().hf_client.as_ref().unwrap();
    client
        .get_model_info_cached("acme/qwen-large")
        .await
        .unwrap();
    api.get_hf_download_details("acme/qwen-large", &[])
        .await
        .unwrap();
    assert_eq!(hub.count(), 0);
    api.shutdown_downloads().await.unwrap();
}

#[tokio::test]
async fn a_new_search_shows_what_is_known_then_adds_hugging_faces_own() {
    let hub = Hub::new().await;
    let root = tempfile::tempdir().unwrap();
    let api = hub.api(root.path()).await;
    search(&api, "tiny", 25).await;
    hub.taken();
    // At once, without a request: the known models that match, each saying
    // it is cached and when it was seen.
    let known = answer(&api, "qwen", false, HfLocalMatches::Only, None).await;
    assert_eq!(ids(&known.models), ["acme/tiny-qwen-GGUF"]);
    assert_eq!(known.answered_from, HfAnswerSource::Catalog);
    assert!(known.models[0].cached && known.models[0].observed_at.is_some());
    assert_eq!(hub.count(), 0);
    // Then Hugging Face's answer, asked for because this search is new.
    let live = answer(&api, "qwen", false, HfLocalMatches::Include, None).await;
    assert_eq!(live.answered_from, HfAnswerSource::HuggingFace);
    assert!(live.observed_at.is_some() && live.notice.is_none());
    assert_eq!(live.models.len(), 3);
    assert!(live.models.iter().all(|model| !model.cached));
    assert_eq!(hub.count(), 1);
    // Known models Hugging Face does not list follow its own, once each: a
    // tag matches here, which the stand-in's search ignores.
    let extra = answer(
        &api,
        "base_model acme",
        false,
        HfLocalMatches::Include,
        None,
    )
    .await;
    assert_eq!(
        ids(&extra.models),
        ["acme/qwen-large", "acme/tiny-qwen-GGUF"]
    );
    assert!(extra.models.iter().all(|model| model.cached));
    assert_eq!(hub.count(), 1);
    // Asked for alone they are the same, though that search's own stored
    // answer is empty.
    let alone = answer(&api, "base_model acme", false, HfLocalMatches::Only, None).await;
    assert_eq!(ids(&alone.models), ids(&extra.models));
    assert_eq!(hub.count(), 0);
    // Asked again, both parts come from the store.
    let again = answer(&api, "qwen", false, HfLocalMatches::Include, None).await;
    assert_eq!(again.answered_from, HfAnswerSource::CachedSearch);
    assert_eq!(ids(&again.models), ids(&live.models));
    assert_eq!(hub.count(), 0);
    api.shutdown_downloads().await.unwrap();
}

#[tokio::test]
async fn typing_and_identical_searches_share_one_request() {
    let hub = Hub::new().await;
    let root = tempfile::tempdir().unwrap();
    let api = hub.api(root.path()).await;
    // Four keystrokes of one search box: only the last is sent.
    let typed = ["q", "qw", "qwe", "qwen"].map(|query| {
        let api = api.clone();
        tokio::spawn(async move {
            answer(&api, query, false, HfLocalMatches::Include, Some("box")).await
        })
    });
    let mut superseded = Vec::new();
    for typed in typed {
        superseded.push(typed.await.unwrap().superseded);
    }
    assert_eq!(superseded, [true, true, true, false]);
    let requests = hub.taken();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert!(requests[0].contains("search=qwen&"));
    // Cleared or closed before the search was sent: it is not.
    let abandoned = {
        let api = api.clone();
        tokio::spawn(async move {
            answer(&api, "image", false, HfLocalMatches::Include, Some("box")).await
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    answer(&api, "", false, HfLocalMatches::Only, Some("box")).await;
    assert!(abandoned.await.unwrap().superseded);
    assert_eq!(hub.count(), 0);
    // Another box does not supersede it; identical searches share a request.
    *hub.delay.lock().unwrap() = std::time::Duration::from_millis(200);
    let same = ["a", "b", "c"].map(|session| {
        let api = api.clone();
        tokio::spawn(async move {
            answer(
                &api,
                "unrelated",
                false,
                HfLocalMatches::None,
                Some(session),
            )
            .await
        })
    });
    for same in same {
        let same = same.await.unwrap();
        assert!(!same.superseded);
        assert_eq!(same.models.len(), 2);
    }
    assert_eq!(hub.count(), 1);
    api.shutdown_downloads().await.unwrap();
}

#[tokio::test]
async fn refresh_always_asks_and_says_what_it_has() {
    let hub = Hub::new().await;
    let root = tempfile::tempdir().unwrap();
    let api = hub.api(root.path()).await;
    search(&api, "qwen", 25).await;
    hub.taken();
    hub.answer_instead("304 Not Modified", "ETag: W/\"v1\"\r\n");
    let confirmed = answer(&api, "qwen", true, HfLocalMatches::None, None).await;
    assert_eq!(confirmed.answered_from, HfAnswerSource::HuggingFace);
    assert_eq!(confirmed.models.len(), 3);
    assert!(confirmed.models.iter().all(|model| !model.cached));
    let requests = hub.taken();
    assert_eq!(requests.len(), 1);
    assert!(requests[0]
        .to_ascii_lowercase()
        .contains("if-none-match: w/\"v1\""));
    // Asked also while Hugging Face wants a pause.
    hub.answer_instead("429 Too Many Requests", "Retry-After: 120\r\n");
    answer(&api, "new", false, HfLocalMatches::None, None).await;
    answer(&api, "qwen", true, HfLocalMatches::None, None).await;
    assert_eq!(hub.count(), 2);
    // With a token no validator is sent, and what the token learned is not
    // offered to anyone afterwards.
    let client = api.primary().hf_client.as_ref().unwrap();
    client
        .set_metadata_fixture_auth(Some("owned-fixture-a".into()))
        .await;
    answer(&api, "qwen", true, HfLocalMatches::None, None).await;
    client.set_metadata_fixture_auth(None).await;
    answer(&api, "qwen", true, HfLocalMatches::None, None).await;
    let requests = hub.taken();
    assert_eq!(requests.len(), 2);
    assert!(requests
        .iter()
        .all(|request| !request.to_ascii_lowercase().contains("if-none-match")));
    api.shutdown_downloads().await.unwrap();
}

#[tokio::test]
async fn without_hugging_face_a_search_answers_from_the_catalog_and_says_so() {
    let hub = Hub::new().await;
    let root = tempfile::tempdir().unwrap();
    let api = hub.api(root.path()).await;
    search(&api, "qwen", 25).await;
    hub.taken();
    // Limited: one request learns it, and the next is not sent.
    hub.answer_instead("429 Too Many Requests", "Retry-After: 120\r\n");
    for _ in 0..2 {
        let limited = answer(&api, "tiny", false, HfLocalMatches::None, None).await;
        assert_eq!(limited.answered_from, HfAnswerSource::Catalog);
        assert_eq!(ids(&limited.models), ["acme/tiny-qwen-GGUF"]);
        let notice = limited.notice.unwrap();
        assert_eq!(notice.code, HfSearchNoticeCode::RateLimited);
        assert!((118..=120).contains(&notice.retry_after_secs.unwrap()));
    }
    assert_eq!(hub.count(), 1);
    // A refresh asks although a pause was wanted; answered, it ends it.
    answer(&api, "large", true, HfLocalMatches::None, None).await;
    assert_eq!(hub.count(), 1);
    hub.answer_instead("503 Service Unavailable", "");
    let failed = answer(&api, "tiny", false, HfLocalMatches::None, None).await;
    assert_eq!(failed.notice.unwrap().code, HfSearchNoticeCode::Unavailable);
    // A refusal of the request itself is an error, not an old answer.
    hub.answer_instead("403 Forbidden", "");
    assert!(api
        .search_hf_models_with_hydration("tiny", None, 25, 0)
        .await
        .is_err());
    // No network.
    hub.server.abort();
    let offline = answer(&api, "tiny", false, HfLocalMatches::Include, None).await;
    assert_eq!(ids(&offline.models), ["acme/tiny-qwen-GGUF"]);
    assert_eq!(offline.notice.unwrap().code, HfSearchNoticeCode::Offline);
    // A failed refresh keeps Hugging Face's earlier answer.
    let refreshed = answer(&api, "qwen", true, HfLocalMatches::None, None).await;
    assert_eq!(refreshed.answered_from, HfAnswerSource::CachedSearch);
    assert_eq!(refreshed.models.len(), 3);
    assert!(refreshed.notice.is_some());
    // Callers that take only models get what is known, or the failure.
    assert_eq!(search(&api, "tiny", 25).await.len(), 1);
    assert!(api
        .search_hf_models_with_hydration("nothing like it", None, 25, 0)
        .await
        .is_err());
    // Work that acts on the answer needs Hugging Face's.
    let client = api.primary().hf_client.as_ref().unwrap();
    assert!(client
        .search(&HfSearchParams {
            query: "tiny".into(),
            ..Default::default()
        })
        .await
        .is_err());
    api.shutdown_downloads().await.unwrap();
}

#[tokio::test]
async fn what_one_access_learns_or_loses_leaves_the_others_answers() {
    let hub = Hub::new().await;
    let root = tempfile::tempdir().unwrap();
    let api = hub.api(root.path()).await;
    let client = api.primary().hf_client.as_ref().unwrap();
    let token = || Some("owned-fixture-a".to_owned());
    // Listed anonymously, then refetched with the token: still known after
    // sign-out.
    search(&api, "qwen", 25).await;
    client.set_metadata_fixture_auth(token()).await;
    client.get_model_info("acme/qwen-large").await.unwrap();
    // The token being refused takes nothing the anonymous search learned.
    hub.answer_instead("401 Unauthorized", "");
    assert!(client.get_model_info("acme/tiny-qwen-GGUF").await.is_err());
    client.set_metadata_fixture_auth(None).await;
    hub.taken();
    for repo in ["acme/qwen-large", "acme/tiny-qwen-GGUF"] {
        client.get_model_info_cached(repo).await.unwrap();
    }
    assert_eq!(hub.count(), 0);
    // Gone for the access that listed it, also when no lookup kept a record:
    // its card no longer answers, and the search that listed it still does.
    hub.answer_instead("404 Not Found", "");
    assert!(client.get_model_info("acme/tiny-qwen-GGUF").await.is_err());
    hub.taken();
    assert_eq!(search(&api, "qwen", 25).await.len(), 3);
    assert_eq!(hub.count(), 0);
    client
        .get_model_info_cached("acme/tiny-qwen-GGUF")
        .await
        .unwrap();
    assert_eq!(hub.count(), 1);
    // Known from a lookup of each access: one being refused leaves it
    // findable by the other's.
    client.get_model_info("small/unrelated-too").await.unwrap();
    client.set_metadata_fixture_auth(token()).await;
    client.get_model_info("small/unrelated-too").await.unwrap();
    client.set_metadata_fixture_auth(None).await;
    hub.answer_instead("401 Unauthorized", "");
    assert!(client.get_model_info("small/unrelated-too").await.is_err());
    let known = answer(&api, "unrelated-too", false, HfLocalMatches::Only, None).await;
    assert_eq!(ids(&known.models), ["small/unrelated-too"]);
    // Refused to both, it is gone.
    client.set_metadata_fixture_auth(token()).await;
    hub.answer_instead("404 Not Found", "");
    assert!(client.get_model_info("small/unrelated-too").await.is_err());
    client.set_metadata_fixture_auth(None).await;
    let known = answer(&api, "unrelated-too", false, HfLocalMatches::Only, None).await;
    assert!(known.models.is_empty());
    hub.taken();
    // Listed with the token: signed out, a lookup asks for itself.
    client.set_metadata_fixture_auth(token()).await;
    let live = search(&api, "unrelated", 25).await;
    assert!(live.iter().all(|model| model.seen_with.is_none()));
    client
        .get_model_info_cached("other/unrelated")
        .await
        .unwrap();
    assert_eq!(hub.count(), 1);
    client.set_metadata_fixture_auth(None).await;
    // The saved search still shows it, saying how it was seen.
    let saved = search(&api, "unrelated", 25).await;
    assert_eq!(saved[0].seen_with, Some(model_library::HfSeenWith::Token));
    assert_eq!(hub.count(), 0);
    client
        .get_model_info_cached("other/unrelated")
        .await
        .unwrap();
    assert_eq!(hub.count(), 1);
    api.shutdown_downloads().await.unwrap();
}

#[tokio::test]
async fn adding_file_sizes_to_results_stops_when_hugging_face_wants_a_pause() {
    let hub = Hub::new().await;
    let root = tempfile::tempdir().unwrap();
    let api = hub.api(root.path()).await;
    search(&api, "qwen", 25).await;
    hub.taken();
    // Three results lack their sizes: the first refusal is the last request.
    hub.answer_instead("429 Too Many Requests", "Retry-After: 120\r\n");
    for _ in 0..2 {
        let models = api
            .search_hf_models_with_hydration("qwen", None, 25, 25)
            .await
            .unwrap();
        assert_eq!(models.len(), 3);
    }
    assert_eq!(hub.count(), 1);
    // A new search waits too; a menu a person opens still asks, and its
    // answer ends the pause.
    let waiting = answer(&api, "large", false, HfLocalMatches::None, None).await;
    assert_eq!(
        waiting.notice.unwrap().code,
        HfSearchNoticeCode::RateLimited
    );
    assert_eq!(hub.count(), 0);
    api.get_hf_download_details("acme/qwen-large", &[])
        .await
        .unwrap();
    answer(&api, "large", false, HfLocalMatches::None, None).await;
    assert_eq!(hub.count(), 2);
    api.shutdown_downloads().await.unwrap();
}

#[tokio::test]
async fn a_changed_repository_is_asked_about_again_conditionally() {
    let hub = Hub::new().await;
    let root = tempfile::tempdir().unwrap();
    let api = hub.api(root.path()).await;
    search(&api, "qwen", 25).await;
    api.get_hf_download_details("acme/qwen-large", &[])
        .await
        .unwrap();
    hub.taken();
    // A later search saw a change after the files were fetched.
    rusqlite::Connection::open(root.path().join("cache/search.sqlite"))
        .unwrap()
        .execute(
            "UPDATE repo_details SET last_modified = ?1",
            [(chrono::Utc::now() + chrono::TimeDelta::milliseconds(50)).to_rfc3339()],
        )
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    hub.answer_instead("304 Not Modified", "");
    let menu = api
        .get_hf_download_details("acme/qwen-large", &[])
        .await
        .unwrap();
    assert_eq!(menu.total_size_bytes, Some(24));
    let requests = hub.taken();
    assert_eq!(requests.len(), 1);
    assert!(requests[0]
        .to_ascii_lowercase()
        .contains("if-none-match: w/\"v1\""));
    api.get_hf_download_details("acme/qwen-large", &[])
        .await
        .unwrap();
    assert_eq!(hub.count(), 0);
    api.shutdown_downloads().await.unwrap();
}

#[tokio::test]
async fn matching_a_file_again_checks_only_its_revision_and_a_lost_row_is_asked_for() {
    let hub = Hub::new().await;
    let root = tempfile::tempdir().unwrap();
    let api = hub.api(root.path()).await;
    let path = root.path().join("Tiny-Q4_K_M.gguf");
    std::fs::rename(local_file(root.path()), &path).unwrap();
    let path = path.to_str().unwrap();
    // Besides its searches: the candidate's current revision and the files at
    // it. Its details came with the search.
    lookup(&api, path).await;
    let requests = hub.taken();
    let asked: Vec<_> = requests
        .iter()
        .filter(|request| !request.contains("?search="))
        .collect();
    assert_eq!(asked.len(), 2, "{asked:?}");
    // Again, signed in or not: only the revision, which is always live.
    lookup(&api, path).await;
    let client = api.primary().hf_client.as_ref().unwrap();
    client
        .set_metadata_fixture_auth(Some("owned-fixture-a".into()))
        .await;
    let result = lookup(&api, path).await;
    assert_eq!(result.repo_id, "acme/tiny-qwen-GGUF");
    assert_eq!(result.license_status.as_deref(), Some("apache-2.0"));
    client.set_metadata_fixture_auth(None).await;
    let requests = hub.taken();
    assert_eq!(requests.len(), 2);
    assert!(requests
        .iter()
        .all(|request| request.contains("/revision/main ")));
    // Listed repositories evicted: the search is asked again, not answered
    // without them.
    assert_eq!(search(&api, "qwen", 25).await.len(), 3);
    rusqlite::Connection::open(root.path().join("cache/search.sqlite"))
        .unwrap()
        .execute("DELETE FROM repo_details", [])
        .unwrap();
    hub.taken();
    assert_eq!(search(&api, "qwen", 25).await.len(), 3);
    assert_eq!(hub.count(), 1);
    // Offline, all of it is still there to browse.
    hub.server.abort();
    let browsed = api.search_hf_models("cache:", None, 100).await.unwrap();
    assert_eq!(browsed.len(), 3);
    api.shutdown_downloads().await.unwrap();
}
