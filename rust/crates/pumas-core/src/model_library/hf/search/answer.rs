//! Answering a search from Hugging Face, from what is stored, or from both.
//!
//! - The same search again is answered from its stored answer.
//! - A new search goes to Hugging Face: once for identical searches at the
//!   same time, once a session's typing pauses, and not while Hugging Face
//!   has asked for no requests.
//! - When Hugging Face does not answer, the local catalog does, and the
//!   answer says so.

use super::super::HuggingFaceClient;
use super::{pipeline_tag, DEFAULT_SEARCH_LIMIT};
use crate::error::{PumasError, Result};
use crate::model_library::hf_cache::CachedSearch;
use crate::model_library::types::{
    HfAnswerSource, HfLocalMatches, HfSearchAnswer, HfSearchNotice, HfSearchNoticeCode,
    HfSearchOptions, HfSearchParams, HfSeenWith, HuggingFaceModel,
};
use chrono::{DateTime, Utc};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// How long a session's searches must pause before one is sent.
const SETTLE: Duration = Duration::from_millis(300);

/// Why Hugging Face gave no usable answer to a search. Cloneable, so every
/// caller of one shared request gets it.
#[derive(Debug, Clone)]
pub(super) enum SearchFailure {
    Unreachable { message: String, cause: String },
    RateLimited { retry_after_secs: Option<u64> },
    Status(reqwest::StatusCode),
    Unreadable(String),
}

impl SearchFailure {
    /// What to tell the user when the local catalog answers instead. `None`
    /// for a refusal of the request itself, which stays an error.
    fn notice(&self) -> Option<HfSearchNotice> {
        let (code, message, retry_after_secs) = match self {
            Self::Unreachable { .. } => (
                HfSearchNoticeCode::Offline,
                "Hugging Face could not be reached. Showing only models Pumas has seen before."
                    .to_owned(),
                None,
            ),
            Self::RateLimited { retry_after_secs } => (
                HfSearchNoticeCode::RateLimited,
                "Hugging Face is limiting requests for now. Showing only models Pumas has seen \
                 before."
                    .to_owned(),
                *retry_after_secs,
            ),
            Self::Status(status) if status.is_server_error() => (
                HfSearchNoticeCode::Unavailable,
                format!(
                    "Hugging Face had a problem ({status}). Showing only models Pumas has \
                     seen before."
                ),
                None,
            ),
            Self::Status(_) => return None,
            Self::Unreadable(_) => (
                HfSearchNoticeCode::Unavailable,
                "Hugging Face's answer could not be read. Showing only models Pumas has seen \
                 before."
                    .to_owned(),
                None,
            ),
        };
        Some(HfSearchNotice {
            code,
            message,
            retry_after_secs,
        })
    }
}

impl From<SearchFailure> for PumasError {
    fn from(failure: SearchFailure) -> Self {
        match failure {
            SearchFailure::Unreachable { message, cause } => Self::Network {
                message,
                cause: Some(cause),
            },
            SearchFailure::RateLimited { retry_after_secs } => Self::RateLimited {
                service: "huggingface".into(),
                retry_after_secs,
            },
            SearchFailure::Status(status) => Self::Network {
                message: format!("HuggingFace API returned {status}"),
                cause: None,
            },
            SearchFailure::Unreadable(message) => Self::Json {
                message,
                source: None,
            },
        }
    }
}

type Outcome = std::result::Result<Vec<HuggingFaceModel>, SearchFailure>;

/// Searches under way, for one client and the snapshots cloned from it.
#[derive(Default)]
pub(in crate::model_library::hf) struct SearchCoordination {
    /// Requests in flight. Weak: an entry lives as long as its callers.
    in_flight: Mutex<HashMap<String, std::sync::Weak<tokio::sync::OnceCell<Outcome>>>>,
    /// The newest search of each session that is still being answered.
    sessions: Mutex<HashMap<String, u64>>,
    next: AtomicU64,
}

impl SearchCoordination {
    fn request(&self, key: &str) -> Arc<tokio::sync::OnceCell<Outcome>> {
        let mut requests = self
            .in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        requests.retain(|_, request| request.strong_count() > 0);
        if let Some(request) = requests.get(key).and_then(std::sync::Weak::upgrade) {
            return request;
        }
        let request = Arc::new(tokio::sync::OnceCell::new());
        requests.insert(key.to_owned(), Arc::downgrade(&request));
        request
    }

    /// Take `session`'s turn: its earlier searches are superseded.
    fn enter(self: &Arc<Self>, session: Option<&str>) -> Option<Turn> {
        let session = session?.to_owned();
        let number = self.next.fetch_add(1, Ordering::Relaxed);
        self.sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(session.clone(), number);
        Some(Turn {
            owner: self.clone(),
            session,
            number,
        })
    }
}

/// A session's search. Dropped, it leaves no entry behind.
struct Turn {
    owner: Arc<SearchCoordination>,
    session: String,
    number: u64,
}

impl Turn {
    fn is_newest(&self) -> bool {
        self.owner
            .sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&self.session)
            == Some(&self.number)
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut sessions = self
            .owner
            .sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if sessions.get(&self.session) == Some(&self.number) {
            sessions.remove(&self.session);
        }
    }
}

impl HuggingFaceClient {
    /// Search for models on Hugging Face, reusing its stored answer to the
    /// same search. Fails when Hugging Face does not answer: callers that act
    /// on the result need its answer, not the catalog's
    /// (see [`Self::search_answer`]).
    ///
    /// `params.refresh` asks Hugging Face again, whatever is stored.
    pub async fn search(&self, params: &HfSearchParams) -> Result<Vec<HuggingFaceModel>> {
        let cached = self.cached_search(params).await;
        if !params.refresh {
            if let Some(cached) = cached {
                return Ok(self.enrich_cached_search(params, cached.models).await);
            }
        }
        Ok(self.ask(params, cached).await?)
    }

    /// Search for a person: always an answer when there is one, saying where
    /// it comes from. Fails only when Hugging Face refuses the request.
    pub async fn search_answer(
        &self,
        params: &HfSearchParams,
        options: &HfSearchOptions,
    ) -> Result<HfSearchAnswer> {
        self.answer(params, options).await.map(|(answer, _)| answer)
    }

    /// The models of [`Self::search_answer`], for callers that cannot be told
    /// where they come from: Hugging Face's failure when nothing known
    /// matches either.
    pub(crate) async fn search_known(
        &self,
        params: &HfSearchParams,
    ) -> Result<Vec<HuggingFaceModel>> {
        match self.answer(params, &HfSearchOptions::default()).await? {
            (answer, Some(failure)) if answer.models.is_empty() => Err(failure.into()),
            (answer, _) => Ok(answer.models),
        }
    }

    async fn answer(
        &self,
        params: &HfSearchParams,
        options: &HfSearchOptions,
    ) -> Result<(HfSearchAnswer, Option<SearchFailure>)> {
        let turn = match options.local {
            // Answers from what is stored; nothing to supersede.
            HfLocalMatches::Only => None,
            _ => self.searches.enter(options.session.as_deref()),
        };
        let cached = self.cached_search(params).await;
        if let (Some(cached), false) = (&cached, params.refresh) {
            let observed_at = cached.searched_at;
            let models = match options.local {
                // As stored: adding file sizes may take a request.
                HfLocalMatches::Only => cached.models.clone(),
                _ => {
                    self.enrich_cached_search(params, cached.models.clone())
                        .await
                }
            };
            let answer = self
                .answered(HfAnswerSource::CachedSearch, Some(observed_at), models)
                .with_known(self, params, options)
                .await;
            return Ok((answer, None));
        }
        if options.local == HfLocalMatches::Only {
            let models = self.known_matches(params).await;
            return Ok((self.answered(HfAnswerSource::Catalog, None, models), None));
        }
        if let (Some(turn), false) = (&turn, params.refresh) {
            tokio::time::sleep(SETTLE).await;
            if !turn.is_newest() {
                let models = match options.local {
                    HfLocalMatches::Include => self.known_matches(params).await,
                    _ => Vec::new(),
                };
                let answer = HfSearchAnswer {
                    superseded: true,
                    ..self.answered(HfAnswerSource::Catalog, None, models)
                };
                return Ok((answer, None));
            }
        }
        let failure = match self.ask(params, cached.clone()).await {
            Ok(models) => {
                let answer = self
                    .answered(HfAnswerSource::HuggingFace, Some(Utc::now()), models)
                    .with_known(self, params, options)
                    .await;
                return Ok((answer, None));
            }
            Err(failure) => failure,
        };
        let Some(notice) = failure.notice() else {
            return Err(failure.into());
        };
        tracing::info!(?failure, "Hugging Face search answered from the cache");
        // A refresh that failed still has Hugging Face's earlier answer.
        let answer = match cached {
            Some(cached) => {
                self.answered(
                    HfAnswerSource::CachedSearch,
                    Some(cached.searched_at),
                    cached.models,
                )
                .with_known(self, params, options)
                .await
            }
            None => {
                let models = self.known_matches(params).await;
                self.answered(HfAnswerSource::Catalog, None, models)
            }
        };
        let answer = HfSearchAnswer {
            notice: Some(notice),
            ..answer
        };
        Ok((answer, Some(failure)))
    }

    fn answered(
        &self,
        answered_from: HfAnswerSource,
        observed_at: Option<DateTime<Utc>>,
        models: Vec<HuggingFaceModel>,
    ) -> HfSearchAnswer {
        HfSearchAnswer {
            models,
            answered_from,
            observed_at: observed_at.map(|at| at.to_rfc3339()),
            notice: None,
            superseded: false,
        }
    }

    /// Models in the local catalog that match the search, best first.
    async fn known_matches(&self, params: &HfSearchParams) -> Vec<HuggingFaceModel> {
        let params = params.clone();
        self.with_store(move |store| {
            store.search_catalog(
                &params.query,
                params.kind.as_deref().map(pipeline_tag),
                params.limit.unwrap_or(DEFAULT_SEARCH_LIMIT),
                params.offset.unwrap_or(0),
            )
        })
        .await
        .and_then(|found| {
            found
                .map_err(|error| tracing::warn!(%error, "Local model catalog unavailable"))
                .ok()
        })
        .unwrap_or_default()
        .into_iter()
        .map(|row| row.into_model())
        .collect()
    }

    /// Hugging Face's answer, stored. Identical searches at the same time
    /// share one request; none is sent while it asked for a pause, unless the
    /// user refreshes.
    async fn ask(&self, params: &HfSearchParams, cached: Option<CachedSearch>) -> Outcome {
        let authenticated = self.auth_header_value().await.is_some();
        let source = format!(
            "{} {}",
            self.api_base_url(),
            HfSeenWith::from_auth(authenticated.then_some(&())).as_str()
        );
        if !params.refresh {
            let now = Utc::now();
            let paused = source.clone();
            let until = self
                .with_store(move |store| store.cooldown(&paused, now).ok().flatten())
                .await
                .flatten();
            if let Some(until) = until {
                return Err(SearchFailure::RateLimited {
                    retry_after_secs: Some(super::super::metadata::remaining_seconds(until, now)),
                });
            }
        }
        let key = format!(
            "{source} {} {} {:?}",
            self.auth_generation.load(Ordering::Relaxed),
            self.search_url(params),
            params.hydrate_limit
        );
        let request = self.searches.request(&key);
        // The first caller asks; if it goes away, the next one does.
        request
            .get_or_init(|| self.search_huggingface(params, cached, source))
            .await
            .clone()
    }
}

impl HfSearchAnswer {
    /// Add the models Pumas knows that the answer does not list, when asked
    /// for. The first page only: later pages would repeat them.
    async fn with_known(
        mut self,
        client: &HuggingFaceClient,
        params: &HfSearchParams,
        options: &HfSearchOptions,
    ) -> Self {
        if options.local == HfLocalMatches::Include && params.offset.unwrap_or(0) == 0 {
            let known = client.known_matches(params).await;
            let listed: HashSet<String> = self
                .models
                .iter()
                .map(|model| model.repo_id.clone())
                .collect();
            self.models.extend(
                known
                    .into_iter()
                    .filter(|model| !listed.contains(&model.repo_id)),
            );
        }
        self
    }
}
