//! One model request to a provider (ADR 0018 sections 3, 7 and 9).
//!
//! A request is prepared with the provider's key and sent once, to the
//! provider's own origin: no redirect is followed and nothing is sent again,
//! for it may already have been charged. The key is never repeated: an answer
//! that holds it is given on without it, and the words of a refusal are left
//! out when they hold any part of it.

use std::sync::Arc;

use bytes::Bytes;
use chrono::{DateTime, Utc};
use reqwest::header::{HeaderMap, HeaderValue, CONTENT_TYPE};
use serde_json::Value;
use url::Url;

use super::catalog::LIFECYCLE_RETIRED;
use super::service::{
    api_headers, api_url, time_text, DiscoveredRemoteModel, Key, Provider, ProviderState,
    ProviderStatus, RemoteProviders,
};
use super::transport::{failed, retry_at};
use crate::plugins::remote_provider::{ErrorState, RemoteProviderManifest, RequestErrorCode};
use crate::secret_store::Secret;

/// A refusal's body is read up to here.
const MAX_REFUSAL: usize = 64 * 1024;
/// This many characters of a key in a row count as a part of it. Providers
/// that mask a key in a message leave the first or last few.
const KEY_PART: usize = 4;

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
    /// The provider says that it did not run the request.
    pub not_run: bool,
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

    /// `text` without the key, should the provider repeat it.
    pub fn without_key(&self, text: String) -> String {
        let key = self.call.key.expose();
        if text.contains(key) {
            text.replace(key, "[API key]")
        } else {
            text
        }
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
        while let Ok(Some(chunk)) = self.chunk().await {
            let room = MAX_REFUSAL - body.len();
            body.extend_from_slice(&chunk[..chunk.len().min(room)]);
            if body.len() == MAX_REFUSAL {
                break;
            }
        }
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
            not_run: false,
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
            && !id.contains(self.key.expose()))
        .then(|| id.to_string())
    }

    fn refused(&self, refusal: &ProviderRefusal) {
        let state = match refusal.code {
            RequestErrorCode::MissingCredential => ProviderState::MissingCredential,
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
                .map(time_text),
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
    fn observe(&self, generation: u64, status: ProviderStatus) -> bool {
        let mut state = self.lock();
        let same = |last: &ProviderStatus| {
            (last.state, &last.reason, &last.retry_at)
                == (status.state, &status.reason, &status.retry_at)
        };
        if state.generation() != generation || state.catalog.status.as_ref().is_some_and(same) {
            return false;
        }
        state.catalog.status = Some(status);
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
    ProviderRefusal {
        code,
        reason: format!("{reason} (HTTP {status})"),
        detail: own_words(&error, key).filter(|_| code != Code::MissingCredential),
        retry_at: retry_at.filter(|_| code == Code::RateLimited),
        // 408 can come after the model began. 503 and 529 say that the
        // provider did not take the request.
        not_run: (400..500).contains(&status) && status != 408 || matches!(status, 503 | 529),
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
    let key = key.as_bytes();
    let shared = key.windows(KEY_PART.min(key.len().max(1))).any(|part| {
        message
            .as_bytes()
            .windows(part.len())
            .any(|text| text == part)
    });
    (!message.is_empty() && !shared).then(|| message.chars().take(500).collect())
}

#[cfg(test)]
#[path = "requests_tests.rs"]
mod tests;
