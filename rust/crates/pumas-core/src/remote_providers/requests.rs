//! One model request to a provider (ADR 0018 sections 3, 7 and 9).
//!
//! A request is prepared with the provider's key and sent once, to the
//! provider's own origin: no redirect is followed and nothing is sent again,
//! for it may already have been charged. The key is never repeated: an answer
//! that holds it is given on without it, and the words of a refusal and the
//! id of a request are left out when they hold any part of it.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use chrono::{DateTime, Utc};
use reqwest::header::{HeaderMap, HeaderValue, CONTENT_TYPE};
use serde_json::Value;
use url::Url;

use super::catalog::LIFECYCLE_RETIRED;
use super::service::{
    api_headers, api_url, retry_text, time_text, DiscoveredRemoteModel, Key, ModelWait, Provider,
    ProviderState, ProviderStatus, RemoteProviders,
};
use super::transport::{failed, retry_at};
use crate::plugins::remote_provider::{
    ErrorState, ModelLimit, RemoteProviderManifest, RequestErrorCode,
};
use crate::secret_store::Secret;

/// A refusal's body is read up to here.
const MAX_REFUSAL: usize = 64 * 1024;
/// It is read for no longer than this. The status says enough.
const REFUSAL_WAIT: Duration = Duration::from_secs(10);
/// This many characters of a key in a row count as a part of it. Providers
/// that mask a key in a message leave the first or last few.
const KEY_PART: usize = 4;
/// A model may write a few characters of a key by chance. This many, or more
/// than half of the key, are no chance.
const KEY_RUN: usize = 20;
/// Of a shorter key, only the whole is taken out of an answer. A server of the
/// owner's can have a word as its key, and parts of words are everywhere.
const WHOLE_KEY: usize = 32;

/// A request that is ready to be sent, with the key as it is now.
pub struct ProviderCall {
    service: RemoteProviders,
    provider: Arc<Provider>,
    model: String,
    generation: u64,
    url: Url,
    headers: HeaderMap,
    key: Secret,
    data_controls: Vec<(String, Value)>,
}

/// Why no answer came.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendError {
    pub reason: String,
    /// The provider never had the request, so it cannot charge for it.
    pub unsent: bool,
}

/// Why the provider did not answer the request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderRefusal {
    pub code: RequestErrorCode,
    /// What the refusal means, in Pumas's words.
    pub reason: String,
    /// The provider's own message, for the owner of its account. Absent when
    /// it may hold a part of the key.
    pub detail: Option<String>,
    pub retry_at: Option<DateTime<Utc>>,
    /// A rate limit that is the model's alone. The provider takes requests for
    /// others.
    pub of_model: bool,
    /// The provider says that it did not run the request.
    pub not_run: bool,
    /// The HTTP status it refused with. None for an error inside an answer.
    pub status: Option<u16>,
}

/// An answer whose body is still to be read.
pub struct ProviderAnswer {
    call: Sent,
    status: u16,
    retry_at: Option<DateTime<Utc>>,
    response: reqwest::Response,
}

/// Where a request was sent, and with which key.
struct Sent {
    service: RemoteProviders,
    provider: Arc<Provider>,
    model: String,
    generation: u64,
    host: String,
    key: Secret,
}

impl RemoteProviders {
    /// Get a request to `model` ready. `Err` is why it cannot be sent.
    pub async fn call(
        &self,
        model: &DiscoveredRemoteModel,
        path: &str,
    ) -> Result<ProviderCall, String> {
        let provider = self.provider(&model.provider_id)?.clone();
        let plan = provider.plan()?;
        let key = match self.key(&provider.manifest, &plan.key_place).await {
            Key::Found(key, _) => key,
            Key::Missing(reason) => return Err(reason),
        };
        let mut headers = api_headers(&provider.manifest, Some(&key))?;
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        Ok(ProviderCall {
            url: api_url(&plan.base, path)?,
            data_controls: provider.data_control_fields(),
            service: self.clone(),
            model: model.entry.model.provider_model_id.clone(),
            generation: plan.generation,
            provider,
            headers,
            key,
        })
    }
}

impl ProviderCall {
    /// The request fields the owner's data-handling choices set, each with
    /// its JSON pointer.
    pub fn data_controls(&self) -> &[(String, Value)] {
        &self.data_controls
    }

    /// Send it. This is the only time it is sent.
    pub async fn send(self, body: Vec<u8>) -> Result<ProviderAnswer, SendError> {
        let unsent = |reason| SendError {
            reason,
            unsent: true,
        };
        // The owner may have turned the provider off, or changed its key or
        // address, while the request was prepared.
        if self.provider.plan().map_err(unsent)?.generation != self.generation {
            let name = &self.provider.manifest.display_name;
            return Err(unsent(format!("the settings of {name} changed; try again")));
        }
        let transport = self.service.transport().map_err(unsent)?;
        let call = Sent {
            host: self.url.host_str().unwrap_or_default().to_string(),
            service: self.service.clone(),
            provider: self.provider,
            model: self.model,
            generation: self.generation,
            key: self.key,
        };
        match transport.post(self.url, self.headers, body).await {
            Ok(response) => Ok(ProviderAnswer {
                status: response.status().as_u16(),
                retry_at: retry_at(&response),
                call,
                response,
            }),
            Err(failure) => {
                call.observe(ProviderState::ProviderError, Some(&failure.reason), None);
                Err(SendError {
                    reason: failure.reason,
                    unsent: failure.unsent,
                })
            }
        }
    }
}

impl ProviderAnswer {
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// Whether the answer is an event stream.
    pub fn is_stream(&self) -> bool {
        self.header(CONTENT_TYPE.as_str())
            .is_some_and(|kind| kind.starts_with("text/event-stream"))
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.response.headers().get(name)?.to_str().ok()
    }

    /// The provider's id of the request, when a header holds it.
    pub fn request_id(&self) -> Option<String> {
        let name = &self.call.provider.manifest.pipeline.request_id.header;
        self.call.identifier(self.header(name.as_deref()?)?)
    }

    /// The same, from the answer or one of its events.
    pub fn request_id_in(&self, answer: &Value) -> Option<String> {
        let pointer = &self.call.provider.manifest.pipeline.request_id.pointer;
        self.call
            .identifier(answer.pointer(pointer.as_deref()?)?.as_str()?)
    }

    /// The next bytes of the body. `Err` is why it broke off.
    pub async fn chunk(&mut self) -> Result<Option<Bytes>, String> {
        let broken = |error| failed(&self.call.host, error);
        self.response.chunk().await.map_err(broken)
    }

    /// Takes the key out of this answer, should the provider repeat it.
    pub fn key_guard(&self) -> KeyGuard {
        KeyGuard::new(self.call.key.expose())
    }

    /// The answer is complete: the provider works.
    pub fn succeeded(&self) {
        self.call.observe(ProviderState::Reachable, None, None);
    }

    /// The answer broke off, or was none.
    pub fn broke_off(&self, reason: &str) {
        self.call
            .observe(ProviderState::ProviderError, Some(reason), None);
    }

    /// Why the provider refused, read from its status and its body.
    pub async fn refusal(mut self) -> ProviderRefusal {
        let mut body = Vec::new();
        let read = async {
            while let Ok(Some(chunk)) = self.chunk().await {
                let room = MAX_REFUSAL - body.len();
                body.extend_from_slice(&chunk[..chunk.len().min(room)]);
                if body.len() == MAX_REFUSAL {
                    break;
                }
            }
        };
        // What came by then is used.
        let _ = tokio::time::timeout(REFUSAL_WAIT, read).await;
        let body = String::from_utf8_lossy(&body).into_owned();
        let refusal = refusal_of(
            &self.call.provider.manifest,
            self.status,
            self.retry_at,
            &body,
            self.call.key.expose(),
        );
        self.call.refused(&refusal);
        refusal
    }

    /// What an `error` object inside a successful answer says. The provider
    /// may have run the request.
    pub fn error_inside(&self, error: &Value) -> ProviderRefusal {
        let detail = own_words(error, self.call.key.expose());
        ProviderRefusal {
            code: RequestErrorCode::ProviderError,
            reason: "the provider reported an error in its answer".to_string(),
            detail,
            retry_at: None,
            of_model: false,
            not_run: false,
            status: None,
        }
    }
}

impl Sent {
    /// An id of plain characters that holds no part of the key.
    fn identifier(&self, id: &str) -> Option<String> {
        let plain = |ch: char| ch.is_ascii_alphanumeric() || "-_.:/".contains(ch);
        (!id.is_empty()
            && id.len() <= 200
            && id.chars().all(plain)
            && !shares_part(self.key.expose(), id))
        .then(|| id.to_string())
    }

    fn refused(&self, refusal: &ProviderRefusal) {
        let state = match refusal.code {
            RequestErrorCode::MissingCredential => ProviderState::MissingCredential,
            RequestErrorCode::RateLimited if refusal.of_model => {
                // Without a time, the next request is sent as well.
                let wait = refusal.retry_at.map(|until| ModelWait {
                    until,
                    reason: refusal.reason.clone(),
                });
                if wait.is_some_and(|wait| {
                    (self.provider).model_waits(self.generation, &self.model, wait)
                }) {
                    self.service.changed();
                }
                return;
            }
            RequestErrorCode::RateLimited => ProviderState::RateLimited,
            RequestErrorCode::ProviderError => ProviderState::ProviderError,
            RequestErrorCode::Retired => {
                self.provider.retire(&self.model);
                self.service.changed();
                return;
            }
            // The refusal is about this request alone.
            _ => return,
        };
        self.observe(state, Some(&refusal.reason), refusal.retry_at);
    }

    fn observe(&self, state: ProviderState, reason: Option<&str>, until: Option<DateTime<Utc>>) {
        let status = ProviderStatus {
            state,
            reason: reason.map(str::to_string),
            retry_at: until
                .filter(|_| state == ProviderState::RateLimited)
                .map(retry_text),
            observed_at: time_text(Utc::now()),
        };
        if self.provider.observe(self.generation, status) {
            self.service.changed();
        }
    }
}

impl Provider {
    fn data_control_fields(&self) -> Vec<(String, Value)> {
        let state = self.lock();
        let Ok(settings) = &state.settings else {
            return Vec::new();
        };
        self.manifest
            .remote
            .data_controls
            .iter()
            .filter_map(|control| {
                let chosen = settings.data_controls.get(&control.id)?;
                let option = control.options.iter().find(|option| option.id == *chosen)?;
                Some((control.field.clone(), option.value.clone()))
            })
            .collect()
    }

    /// Takes over what a request showed. `false` when that is nothing new, or
    /// the settings have changed since it was sent.
    pub(super) fn observe(&self, generation: u64, status: ProviderStatus) -> bool {
        let mut state = self.lock();
        let same = |last: &ProviderStatus| {
            (last.state, &last.reason, &last.retry_at)
                == (status.state, &status.reason, &status.retry_at)
        };
        if state.generation() != generation || state.catalog.status.as_ref().is_some_and(same) {
            return false;
        }
        // Another request's answer does not end the wait the provider asked for.
        if state.catalog.waits_until() > super::service::still_ahead(status.retry_at.as_deref()) {
            return false;
        }
        state.catalog.status = Some(status);
        true
    }

    /// Leaves one model alone for a while. `false` when that is nothing new, or
    /// the settings have changed since the request was sent.
    pub(super) fn model_waits(&self, generation: u64, model: &str, wait: ModelWait) -> bool {
        let mut state = self.lock();
        if state.generation() != generation {
            return false;
        }
        // Another request's answer does not cut the wait short.
        let known = state.model_waits.get(model);
        if wait.until <= Utc::now() || known.is_some_and(|known| known.until >= wait.until) {
            return false;
        }
        state.model_waits.insert(model.to_string(), wait);
        // To tell when it is over.
        self.wake.notify_one();
        true
    }

    /// The provider says that it no longer serves the model.
    fn retire(&self, model: &str) {
        let mut state = self.lock();
        let models = state.catalog.models.iter_mut();
        for listed in models.filter(|listed| listed.provider_model_id == model) {
            listed.lifecycle = Some(LIFECYCLE_RETIRED.to_string());
        }
    }
}

fn refusal_of(
    manifest: &RemoteProviderManifest,
    status: u16,
    retry_at: Option<DateTime<Utc>>,
    body: &str,
    key: &str,
) -> ProviderRefusal {
    use RequestErrorCode as Code;
    let holds = |text: &Option<String>| text.as_ref().is_none_or(|text| body.contains(text));
    let pipeline = &manifest.pipeline;
    let of_request = pipeline
        .request_errors
        .iter()
        .find(|rule| rule.status == status && holds(&rule.body_contains))
        .map(|rule| (rule.code, rule.reason.clone()));
    let of_provider = || {
        let mut rules = pipeline.errors.iter();
        let rule = rules.find(|rule| rule.status == status && holds(&rule.body_contains))?;
        let code = match rule.state {
            ErrorState::MissingCredential => Code::MissingCredential,
            ErrorState::RateLimited => Code::RateLimited,
            ErrorState::ProviderError => Code::ProviderError,
        };
        Some((code, rule.reason.clone()))
    };
    let by_status = || {
        let (code, reason) = match status {
            401 => (
                Code::MissingCredential,
                "the provider rejected the credential",
            ),
            403 => (Code::ProviderFailure, "the provider refused this request"),
            404 => (Code::UnknownModel, "the provider does not know this model"),
            410 => (Code::Retired, "the provider has retired this model"),
            429 => (Code::RateLimited, "the provider's rate limit was reached"),
            400 | 405..=407 | 409 | 411..=499 => (
                Code::InvalidRequest,
                "the provider did not accept the request",
            ),
            _ => (Code::ProviderError, "the provider failed"),
        };
        (code, reason.to_string())
    };
    let (code, reason) = of_request.or_else(of_provider).unwrap_or_else(by_status);
    let error: Value = serde_json::from_str(body).unwrap_or_default();
    let of_model = code == Code::RateLimited
        && (pipeline.model_limit.as_ref()).is_some_and(|limit| is_of_model(limit, &error));
    let reason = match of_model {
        true => "the rate limit for this model was reached".to_string(),
        false => reason,
    };
    ProviderRefusal {
        code,
        of_model,
        reason: format!("{reason} (HTTP {status})"),
        detail: own_words(&error, key).filter(|_| code != Code::MissingCredential),
        retry_at: retry_at.filter(|_| code == Code::RateLimited),
        // 408 can come after the model began. 503 and 529 say that the
        // provider did not take the request.
        not_run: (400..500).contains(&status) && status != 408 || matches!(status, 503 | 529),
        status: Some(status),
    }
}

/// Whether the body of a 429 says that the limit is the model's own.
fn is_of_model(limit: &ModelLimit, body: &Value) -> bool {
    let stated = |pointer: &str| body.pointer(pointer).filter(|value| !value.is_null());
    match stated(&limit.source) {
        Some(source) => (source.as_str()).is_some_and(|source| limit.of_model.contains(source)),
        None => (limit.upstream.as_deref()).is_some_and(|pointer| stated(pointer).is_some()),
    }
}

/// The message in an error object, `{"error": {"message"}}` or one part of
/// it, unless it holds a part of the key.
fn own_words(error: &Value, key: &str) -> Option<String> {
    let error = error.get("error").unwrap_or(error);
    let message = error
        .as_str()
        .or_else(|| error.get("message")?.as_str())?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (!message.is_empty() && !shares_part(key, &message))
        .then(|| message.chars().take(500).collect())
}

fn shares_part(key: &str, text: &str) -> bool {
    let key = key.as_bytes();
    key.windows(KEY_PART.min(key.len().max(1)))
        .any(|part| (text.as_bytes().windows(part.len())).any(|text| text == part))
}

/// Takes a key out of the texts of an answer, or of the events of a stream:
/// each text there goes on where the one at the same place ended.
pub struct KeyGuard {
    key: Vec<u8>,
    /// So many characters of the key in a row are taken out.
    run: usize,
    /// Which two bytes follow each other in the key, to look at most text
    /// only once.
    pairs: Vec<bool>,
    /// How the texts so far ended, by their place.
    ends: HashMap<String, Vec<u8>>,
}

impl KeyGuard {
    fn new(key: &str) -> Self {
        let key = key.as_bytes().to_vec();
        let mut pairs = vec![false; 1 << 16];
        for pair in key.windows(2) {
            pairs[usize::from(pair[0]) << 8 | usize::from(pair[1])] = true;
        }
        Self {
            run: match key.len() {
                whole if whole < WHOLE_KEY => whole,
                long => (long / 2 + 1).min(KEY_RUN),
            },
            key,
            pairs,
            ends: HashMap::new(),
        }
    }

    pub fn clean(&mut self, answer: &mut Value) {
        if self.run >= 2 {
            self.clean_at(answer, &mut String::new());
        }
    }

    fn clean_at(&mut self, value: &mut Value, place: &mut String) {
        let length = place.len();
        match value {
            Value::String(text) => {
                let end = self.ends.remove(place.as_str()).unwrap_or_default();
                let clean = self.without_key(&end, text);
                let mut end = [&end, text.as_bytes()].concat();
                end.drain(..end.len().saturating_sub(self.run - 1));
                self.ends.insert(place.clone(), end);
                if let Some(clean) = clean {
                    *text = clean;
                }
            }
            Value::Array(items) => {
                for (position, item) in items.iter_mut().enumerate() {
                    let index = item.get("index").and_then(Value::as_u64);
                    place.push_str(&format!("/{}", index.unwrap_or(position as u64)));
                    self.clean_at(item, place);
                    place.truncate(length);
                }
            }
            Value::Object(fields) => {
                if fields
                    .keys()
                    .any(|name| self.without_key(&[], name).is_some())
                {
                    *fields = std::mem::take(fields)
                        .into_iter()
                        .map(|(name, value)| (self.without_key(&[], &name).unwrap_or(name), value))
                        .collect();
                }
                for (name, value) in fields {
                    place.push('/');
                    place.push_str(name);
                    self.clean_at(value, place);
                    place.truncate(length);
                }
            }
            _ => {}
        }
    }

    /// `text` without what of the key is in it, when it comes after `end`.
    /// `None`: there is nothing of it.
    fn without_key(&self, end: &[u8], text: &str) -> Option<String> {
        let whole = [end, text.as_bytes()].concat();
        let mut clean = Vec::new();
        // How far `whole` was given on, and up to where the key was found.
        let (mut given, mut found) = (end.len(), None::<usize>);
        for (at, part) in whole.windows(self.run).enumerate() {
            if !self.pairs[usize::from(part[0]) << 8 | usize::from(part[1])]
                || !self.key.windows(self.run).any(|key| key == part)
            {
                continue;
            }
            if found.is_none_or(|until| at > until) {
                clean.extend_from_slice(whole.get(given..at).unwrap_or_default());
                clean.extend_from_slice(b"[API key]");
            }
            found = Some(at + self.run);
            given = at + self.run;
        }
        found?;
        clean.extend_from_slice(&whole[given..]);
        Some(String::from_utf8_lossy(&clean).into_owned())
    }
}

#[cfg(test)]
#[path = "requests_tests.rs"]
mod tests;
