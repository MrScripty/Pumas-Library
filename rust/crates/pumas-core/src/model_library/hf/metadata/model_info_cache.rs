//! Persistent, advisory model-detail observations. Never revision admission.
//! Kept in the one Hugging Face store (`model_library::hf_cache`).
use super::{validate_hf_repo_id, HfModelInfoResponse, HuggingFaceClient};
use crate::model_library::hf::types::REPO_CACHE_TTL_SECS;
use crate::model_library::hf_cache::{LearnedFrom, RepoFacts, RepoWrite};
use crate::{model_library::types::HfSeenWith, models::HuggingFaceModel, PumasError, Result};
use chrono::{DateTime, Utc};
use reqwest::{header, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
};

const BODY_LIMIT: usize = 4 * 1024 * 1024;
pub(in crate::model_library::hf) const RECORD_LIMIT: usize = BODY_LIMIT + 64 * 1024;
const DEFAULT_COOLDOWN: u64 = 300;
// Bound untrusted reset times to a representable, useful admission deadline.
const MAX_COOLDOWN: u64 = 24 * 60 * 60;
const MAX_REFRESH_PARTICIPANTS: usize = 32;

mod admission;
mod local_discovery;

pub(in crate::model_library::hf) use admission::evictable as detail_record_evictable;

// A narrow registry for observation refreshes. Weak entries cannot retain a
// client, payload, credential or physical store lifetime. The bound applies to
// distinct requests in flight, not to stored repositories.
struct RefreshSlots {
    capacity: usize,
    locks: Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>,
}
impl RefreshSlots {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            locks: Mutex::new(HashMap::new()),
        }
    }
    fn acquire(&self, request: &str) -> Result<Arc<tokio::sync::Mutex<()>>> {
        let mut locks = self
            .locks
            .lock()
            .map_err(|_| invalid("HF metadata refresh registry unavailable"))?;
        locks.retain(|_, value| value.strong_count() > 0);
        if let Some(lock) = locks.get(request).and_then(Weak::upgrade) {
            // This temporary upgrade includes the prospective participant.
            if Arc::strong_count(&lock) > MAX_REFRESH_PARTICIPANTS {
                return Err(PumasError::RateLimited {
                    service: "hf-metadata-local-admission".into(),
                    retry_after_secs: Some(1),
                });
            }
            return Ok(lock);
        }
        if locks.len() >= self.capacity {
            return Err(PumasError::RateLimited {
                service: "hf-metadata-local-admission".into(),
                retry_after_secs: Some(1),
            });
        }
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        locks.insert(request.to_owned(), Arc::downgrade(&lock));
        Ok(lock)
    }
}
fn refresh_slots() -> &'static RefreshSlots {
    static SLOTS: std::sync::OnceLock<RefreshSlots> = std::sync::OnceLock::new();
    SLOTS.get_or_init(|| RefreshSlots::new(64))
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    version: u32,
    url: String,
    // RawValue avoids pretty-print expansion of nested provider payloads.
    body: Option<Box<RawValue>>,
    etag: Option<String>,
    last_modified: Option<String>,
    validated_at: Option<DateTime<Utc>>,
    ttl_seconds: u64,
    blocked_until: Option<DateTime<Utc>>,
    // Absent on every anonymous record, including all written before token
    // records existed, so older builds still read anonymous records. Only a
    // record learned with the user's token carries `"token"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seen_with: Option<HfSeenWith>,
}

impl Observation {
    fn seen_with(&self) -> HfSeenWith {
        self.seen_with.unwrap_or(HfSeenWith::Anonymous)
    }

    fn repo_id(&self) -> Option<&str> {
        self.url.rsplit_once("/models/").map(|(_, repo)| repo)
    }

    /// The model the record describes and what else it says, for the local
    /// catalog. `None` for a record that only holds a cooldown.
    fn describe(&self) -> Option<(HuggingFaceModel, RepoFacts)> {
        let body = self.body.as_ref()?;
        let parsed = parse_body(body, self.repo_id()?).ok()?;
        let facts = RepoFacts {
            tags: parsed.model.tags.clone(),
            visibility: serde_json::from_str::<Visibility>(body.get())
                .map_or("unknown", |visibility| visibility.observed())
                .to_owned(),
            revision: parsed.sha,
        };
        Some((
            HuggingFaceClient::convert_search_result(parsed.model),
            facts,
        ))
    }
}

/// What a response said about access to the repository.
#[derive(Deserialize)]
pub(in crate::model_library::hf) struct Visibility {
    private: Option<bool>,
    gated: Option<Gated>,
    disabled: Option<bool>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Gated {
    Flag(bool),
    // The Hub reports gating mode as a string, e.g. "auto" or "manual".
    Mode(String),
}

impl Visibility {
    pub(in crate::model_library::hf) fn observed(&self) -> &'static str {
        let gated = match &self.gated {
            Some(Gated::Flag(flag)) => Some(*flag),
            Some(Gated::Mode(mode)) => Some(!mode.is_empty() && mode != "false"),
            None => None,
        };
        match (self.private, gated) {
            _ if self.disabled == Some(true) => "disabled",
            (Some(true), _) => "private",
            (_, Some(true)) => "gated",
            (Some(false), Some(false)) => "public-ungated",
            _ => "unknown",
        }
    }
}

/// An earlier build's detail file, admitted under its key.
pub(in crate::model_library::hf) struct AdmittedDetail {
    /// The record as the store keeps it.
    pub(in crate::model_library::hf) record: String,
    pub(in crate::model_library::hf) seen_with: HfSeenWith,
    pub(in crate::model_library::hf) validated_at: Option<DateTime<Utc>>,
    pub(in crate::model_library::hf) model: Option<(HuggingFaceModel, RepoFacts)>,
}

pub(in crate::model_library::hf) fn admitted_detail(
    key: &str,
    text: &str,
) -> Option<AdmittedDetail> {
    let observation = admission::decode(key, text)?;
    Some(AdmittedDetail {
        record: admission::encode(key, &observation).ok()?,
        seen_with: observation.seen_with(),
        validated_at: observation.validated_at,
        model: observation.describe(),
    })
}

/// Whether `name` is an earlier build's detail file.
pub(in crate::model_library::hf) fn is_detail_file_name(name: &str) -> bool {
    name.strip_prefix("hf_")
        .and_then(|name| name.strip_suffix("_metadata_v1.json"))
        .is_some_and(|hash| {
            hash.len() == 64
                && hash
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
}

fn invalid(message: &str) -> PumasError {
    PumasError::Validation {
        field: "hf.metadata".into(),
        message: message.into(),
    }
}
fn parse_body(body: &RawValue, repo: &str) -> Result<HfModelInfoResponse> {
    let parsed: HfModelInfoResponse = serde_json::from_str(body.get())
        .map_err(|_| invalid("Invalid HuggingFace model metadata"))?;
    if parsed.model.model_id != repo {
        return Err(invalid(
            "HuggingFace model metadata identified a different repository",
        ));
    }
    if parsed.sha.as_ref().is_some_and(|sha| {
        crate::model_library::artifact_identity::DownloadRevision::from_commit(sha).is_err()
    }) {
        return Err(invalid(
            "HuggingFace model metadata contains an invalid commit observation",
        ));
    }
    Ok(parsed)
}

fn valid_observation(cached: &Observation, url: &str, repo: &str) -> bool {
    cached.version == 1
        && cached.url == url
        && cached.ttl_seconds <= REPO_CACHE_TTL_SECS
        && cached
            .body
            .as_ref()
            .is_none_or(|body| body.get().len() <= BODY_LIMIT && parse_body(body, repo).is_ok())
        && cached
            .etag
            .as_ref()
            .is_none_or(|value| value.len() <= 1024 && valid_etag(value))
        && cached
            .last_modified
            .as_ref()
            .is_none_or(|value| value.len() <= 1024 && DateTime::parse_from_rfc2822(value).is_ok())
}

// The key separates token-learned records from anonymous ones, so an
// authenticated lookup never replaces the anonymous observation. It is the
// exact endpoint and repository, so neither different repositories nor source
// overrides alias.
fn observation_key(url: &str, seen_with: HfSeenWith) -> String {
    let identity = match seen_with {
        HfSeenWith::Anonymous => std::borrow::Cow::Borrowed(url),
        HfSeenWith::Token => std::borrow::Cow::Owned(format!("token:{url}")),
    };
    hex::encode(Sha256::digest(identity.as_bytes()))
}

/// A detail record this client reads or writes.
#[derive(Clone)]
struct RecordRef {
    repo: String,
    /// How the requests this record keeps are sent.
    access: HfSeenWith,
    key: String,
    /// The key of the same details as seen with the other access.
    other_key: String,
    /// The key within this client's store, for in-process admission.
    slot: String,
}

impl RecordRef {
    fn new(client: &HuggingFaceClient, repo: &str, url: &str, seen_with: HfSeenWith) -> Self {
        let key = observation_key(url, seen_with);
        let other = match seen_with {
            HfSeenWith::Anonymous => HfSeenWith::Token,
            HfSeenWith::Token => HfSeenWith::Anonymous,
        };
        Self {
            other_key: observation_key(url, other),
            repo: repo.to_owned(),
            access: seen_with,
            slot: format!("{}|{key}", client.cache_dir.display()),
            key,
        }
    }
}

fn bounded_header(headers: &header::HeaderMap, key: header::HeaderName) -> Option<String> {
    let mut values = headers.get_all(key).iter();
    let first = values.next()?;
    if values.next().is_some() {
        return None;
    }
    first
        .to_str()
        .ok()
        .filter(|value| value.len() <= 1024)
        .map(str::to_owned)
}
fn valid_etag(value: &str) -> bool {
    let value = value.strip_prefix("W/").unwrap_or(value);
    value.len() >= 2
        && value.starts_with('"')
        && value.ends_with('"')
        && value[1..value.len() - 1]
            .bytes()
            .all(|byte| (0x21..=0x7e).contains(&byte) && byte != b'"')
}

/// A response's usable `ETag`.
pub(in crate::model_library::hf) fn response_etag(headers: &header::HeaderMap) -> Option<String> {
    bounded_header(headers, header::ETAG).filter(|value| valid_etag(value))
}

fn retry_seconds(headers: &header::HeaderMap, now: DateTime<Utc>) -> Option<u64> {
    if let Some(value) = bounded_header(headers, header::RETRY_AFTER) {
        if let Some(seconds) = unsigned_seconds(&value) {
            return Some(seconds);
        }
        if let Ok(date) = DateTime::parse_from_rfc2822(&value) {
            return Some(remaining_seconds(date.with_timezone(&Utc), now));
        }
    }
    // HF's documented API bucket uses e.g. "api|pages|resolvers";r=0;t=56.
    let value = headers.get("RateLimit")?.to_str().ok()?;
    if value.len() > 1024 {
        return None;
    }
    value
        .split(',')
        .filter_map(|entry| {
            let mut parts = entry.trim().split(';');
            let bucket = parts.next()?.trim();
            if bucket.len() < 2
                || !bucket.starts_with('"')
                || !bucket.ends_with('"')
                || !bucket[1..bucket.len() - 1]
                    .split('|')
                    .any(|part| part == "api")
            {
                return None;
            }
            let mut remaining = None;
            let mut reset = None;
            for part in parts {
                let (key, value) = part.trim().split_once('=')?;
                match key {
                    "r" if remaining.is_none() => remaining = Some(unsigned_seconds(value)?),
                    "t" if reset.is_none() => reset = Some(unsigned_seconds(value)?),
                    _ => return None,
                }
            }
            (remaining == Some(0)).then_some(reset).flatten()
        })
        .max()
}
/// Until when a response asks for no further requests, and for how long:
/// `limited` for a 429, else when it says the quota is used up.
pub(in crate::model_library::hf) fn requested_pause(
    headers: &header::HeaderMap,
    limited: bool,
    now: DateTime<Utc>,
) -> Option<(DateTime<Utc>, u64)> {
    let asked = retry_seconds(headers, now).map(|seconds| seconds.min(MAX_COOLDOWN));
    let seconds = asked.or(limited.then_some(DEFAULT_COOLDOWN))?;
    let pause = chrono::TimeDelta::try_seconds(i64::try_from(seconds).ok()?)?;
    Some((now.checked_add_signed(pause)?, seconds))
}
pub(in crate::model_library::hf) fn remaining_seconds(
    until: DateTime<Utc>,
    now: DateTime<Utc>,
) -> u64 {
    let delta = until.signed_duration_since(now);
    let seconds = delta.num_seconds().max(0) as u64;
    seconds + u64::from(delta > chrono::TimeDelta::seconds(seconds as i64))
}

fn unsigned_seconds(value: &str) -> Option<u64> {
    (!value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| value.parse().ok())
        .flatten()
}
// A token record lives only in this user's private cache, so `private` and
// `Vary: Authorization` do not prevent storing it; `no-store` and `Vary: *`
// still do.
fn cache_policy(headers: &header::HeaderMap, authenticated: bool) -> (bool, u64) {
    let mut ttl = REPO_CACHE_TTL_SECS;
    let mut total = 0usize;
    for value in headers.get_all(header::CACHE_CONTROL) {
        let Ok(value) = value.to_str() else {
            return (false, 0);
        };
        total = total.saturating_add(value.len());
        if total > 4096 {
            return (false, 0);
        }
        for directive in value.split(',').map(str::trim) {
            let (key, value) = directive.split_once('=').unwrap_or((directive, ""));
            match key.to_ascii_lowercase().as_str() {
                "private" if !authenticated => return (false, 0),
                "no-store" => return (false, 0),
                "no-cache" => ttl = 0,
                "max-age" => ttl = ttl.min(unsigned_seconds(value.trim_matches('"')).unwrap_or(0)),
                _ => {}
            }
        }
    }
    for value in headers.get_all(header::VARY) {
        let Ok(value) = value.to_str() else {
            return (false, 0);
        };
        total = total.saturating_add(value.len());
        if total > 4096
            || value.split(',').any(|part| {
                let part = part.trim().to_ascii_lowercase();
                part == "*" || (part == "authorization" && !authenticated)
            })
        {
            return (false, 0);
        }
    }
    let mut ages = headers.get_all(header::AGE).iter();
    let age = match ages.next() {
        None => 0,
        Some(value) if ages.next().is_none() => value
            .to_str()
            .ok()
            .and_then(unsigned_seconds)
            .unwrap_or(ttl),
        Some(_) => ttl,
    };
    (true, ttl.saturating_sub(age))
}

impl HuggingFaceClient {
    /// The former detail-record count limit. Detail records now share one
    /// size bound with the other HF cache stores and have no limit of their own.
    #[deprecated(note = "detail records share the HF cache size bound; see `cache_bound`")]
    pub const MODEL_DETAIL_CACHE_RECORD_LIMIT: usize = 256;
    /// The former detail-record byte limit; see `MODEL_DETAIL_CACHE_RECORD_LIMIT`.
    #[deprecated(note = "detail records share the HF cache size bound; see `cache_bound`")]
    pub const MODEL_DETAIL_CACHE_BYTE_LIMIT: u64 = 64 * 1024 * 1024;

    /// Whether the local catalog says `repo` changed on Hugging Face after
    /// `at`. A record learned before that is not reused. `false` without a
    /// store or a readable answer.
    pub(in crate::model_library::hf) async fn changed_upstream_since(
        &self,
        repo: &str,
        at: DateTime<Utc>,
    ) -> bool {
        let repo = repo.to_string();
        self.with_store(move |store| store.changed_upstream_since(&repo, at).unwrap_or(false))
            .await
            .unwrap_or(false)
    }

    /// The detail records' `(record_count, logical_bytes)`, without HTTP.
    /// Zero without a store.
    pub async fn model_detail_cache_usage(&self) -> Result<(usize, u64)> {
        self.with_store(|store| store.detail_usage())
            .await
            .unwrap_or(Ok((0, 0)))
    }

    pub(super) async fn get_model_info_observation(
        &self,
        repo: &str,
        force_refresh: bool,
    ) -> Result<HuggingFaceModel> {
        validate_hf_repo_id(repo)?;
        let url = format!("{}/models/{repo}", self.api_base_url());
        if self.auth_header_value().await.is_some() {
            return self
                .authenticated_model_info(repo, &url, force_refresh)
                .await;
        }
        let record = RecordRef::new(self, repo, &url, HfSeenWith::Anonymous);
        let slot = refresh_slots().acquire(&record.slot)?;
        let guard = slot.lock_owned().await;
        // Recheck authentication and the stored record after admission.
        // Dropping a waiting/HTTP caller releases its slot; blocking mutations
        // retain the owned guard through settlement, even after caller
        // cancellation.
        self.get_model_info_observation_unlocked(repo, force_refresh, record, guard)
            .await
    }

    /// A lookup with a token set: what is already known, else Hugging Face.
    async fn authenticated_model_info(
        &self,
        repo: &str,
        url: &str,
        force_refresh: bool,
    ) -> Result<HuggingFaceModel> {
        if !force_refresh {
            if let Some(model) = self.retained_model_info(repo, url).await {
                return Ok(model);
            }
        }
        self.get_model_info_live(repo).await
    }

    /// What is already known about `repo`, for a lookup with a token: its own
    /// earlier detail, an anonymous one, or what a search listed. `None` when
    /// the repository changed since or nothing describes it.
    async fn retained_model_info(&self, repo: &str, url: &str) -> Option<HuggingFaceModel> {
        for seen_with in [HfSeenWith::Token, HfSeenWith::Anonymous] {
            let key = observation_key(url, seen_with);
            let Some(observation) = self.read_observation(key).await else {
                continue;
            };
            let Some(at) = observation.validated_at else {
                continue;
            };
            if !self.changed_upstream_since(repo, at).await {
                if let Some((model, _)) = observation.describe() {
                    return Some(model);
                }
            }
        }
        self.catalog_model_info(repo, HfSeenWith::Token).await
    }

    /// What a search's answer says about `repo` to a lookup with `access`,
    /// when it carried the repository's card data and so describes it as a
    /// lookup would. An anonymous lookup never answers with what the token
    /// learned. What only a lookup taught is its own record's to answer or,
    /// once that is evicted or withdrawn, to ask again.
    async fn catalog_model_info(&self, repo: &str, access: HfSeenWith) -> Option<HuggingFaceModel> {
        let repo = repo.to_owned();
        self.with_store(move |store| store.repo_row(&repo).ok().flatten())
            .await
            .flatten()
            .filter(|row| row.learned_from == Some(LearnedFrom::Search) && row.describes_model())
            .filter(|row| {
                access == HfSeenWith::Token || row.details.seen_with != Some(HfSeenWith::Token)
            })
            .map(|row| {
                let mut model = row.into_model();
                // As a lookup returns it: download choices come from the tree.
                model.download_options.clear();
                model.total_size_bytes = None;
                model
            })
    }

    async fn read_observation(&self, key: String) -> Option<Observation> {
        self.with_store(move |store| {
            let record = store.read_detail(&key).ok().flatten()?;
            admission::decode(&key, &record)
        })
        .await
        .flatten()
    }

    async fn get_model_info_observation_unlocked(
        &self,
        repo: &str,
        force_refresh: bool,
        record: RecordRef,
        guard: tokio::sync::OwnedMutexGuard<()>,
    ) -> Result<HuggingFaceModel> {
        // Never write anonymous observations from an authenticated request.
        // Capture this decision once; the anonymous request below has no bearer.
        let url = format!("{}/models/{repo}", self.api_base_url());
        if self.auth_header_value().await.is_some() {
            drop(guard);
            return self
                .authenticated_model_info(repo, &url, force_refresh)
                .await;
        }
        let cached = self.read_observation(record.key.clone()).await;
        let now = Utc::now();
        // Reused until evicted, whatever its age, unless the caller forces a
        // refresh or a later search saw the repository change.
        let reusable = match cached.as_ref().and_then(|cached| cached.validated_at) {
            Some(at) if !force_refresh && at <= now => !self.changed_upstream_since(repo, at).await,
            _ => false,
        };
        if let Some(cached) = &cached {
            if reusable {
                if let Some(body) = &cached.body {
                    return Ok(Self::convert_search_result(parse_body(body, repo)?.model));
                }
            }
        }
        if !force_refresh {
            if let Some(model) = self.catalog_model_info(repo, HfSeenWith::Anonymous).await {
                return Ok(model);
            }
        }
        if let Some(cached) = &cached {
            if let Some(until) = cached.blocked_until.filter(|until| *until > now) {
                return Err(PumasError::RateLimited {
                    service: "huggingface".into(),
                    retry_after_secs: Some(remaining_seconds(until, now)),
                });
            }
        }
        let mut request = self.client.get(&url);
        let mut conditional = false;
        if let Some(cached) = &cached {
            if cached.body.is_some() {
                if let Some(etag) = &cached.etag {
                    request = request.header(header::IF_NONE_MATCH, etag);
                    conditional = true;
                } else if let Some(modified) = &cached.last_modified {
                    request = request.header(header::IF_MODIFIED_SINCE, modified);
                    conditional = true;
                }
            }
        }
        let mut response = request.send().await.map_err(|error| PumasError::Network {
            message: "HuggingFace metadata request failed".into(),
            cause: Some(error.to_string()),
        })?;
        let now = Utc::now();
        let mut observation = cached.unwrap_or(Observation {
            version: 1,
            url: url.clone(),
            body: None,
            etag: None,
            last_modified: None,
            validated_at: None,
            ttl_seconds: 0,
            blocked_until: None,
            seen_with: None,
        });
        if response.status() == StatusCode::TOO_MANY_REQUESTS {
            let retry =
                retry_seconds(response.headers(), now).map(|seconds| seconds.min(MAX_COOLDOWN));
            let seconds = retry.unwrap_or(DEFAULT_COOLDOWN);
            observation.blocked_until = i64::try_from(seconds)
                .ok()
                .and_then(chrono::TimeDelta::try_seconds)
                .and_then(|duration| now.checked_add_signed(duration));
            if response.url().as_str() == url {
                self.save_metadata_observation(record, observation, guard)
                    .await;
            }
            return Err(PumasError::RateLimited {
                service: "huggingface".into(),
                retry_after_secs: retry,
            });
        }
        if response.status() != StatusCode::OK && response.status() != StatusCode::NOT_MODIFIED {
            if matches!(response.status().as_u16(), 401 | 403 | 404) {
                self.discard_metadata_observation(record, guard).await;
            }
            return Err(PumasError::Network {
                message: format!("HuggingFace metadata API returned {}", response.status()),
                cause: None,
            });
        }
        let (store, mut ttl) = cache_policy(response.headers(), false);
        let store = store && response.url().as_str() == url;
        let etag = response_etag(response.headers());
        let modified = bounded_header(response.headers(), header::LAST_MODIFIED)
            .filter(|value| DateTime::parse_from_rfc2822(value).is_ok());
        if response.status() == StatusCode::NOT_MODIFIED {
            if response.url().as_str() != url {
                return Err(invalid("HuggingFace 304 came from a different source URL"));
            }
            if !response.headers().contains_key(header::CACHE_CONTROL) {
                ttl = ttl.min(observation.ttl_seconds);
            }
            if !conditional || observation.body.is_none() {
                return Err(invalid(
                    "HuggingFace returned 304 without a matching cached representation",
                ));
            }
            if observation.etag.is_none()
                && modified
                    .as_ref()
                    .zip(observation.last_modified.as_ref())
                    .is_some_and(|(new, old)| {
                        DateTime::parse_from_rfc2822(new).ok()
                            != DateTime::parse_from_rfc2822(old).ok()
                    })
            {
                return Err(invalid(
                    "HuggingFace 304 contradicted the cached Last-Modified validator",
                ));
            }
            if etag
                .as_ref()
                .zip(observation.etag.as_ref())
                .is_some_and(|(new, old)| {
                    new.trim_start_matches("W/") != old.trim_start_matches("W/")
                })
            {
                return Err(invalid("HuggingFace 304 contradicted the cached validator"));
            }
        } else {
            let mut bytes = Vec::new();
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|_| invalid("Failed to read HuggingFace model metadata"))?
            {
                if bytes.len().saturating_add(chunk.len()) > BODY_LIMIT {
                    return Err(invalid("HuggingFace model metadata exceeds 4 MiB limit"));
                }
                bytes.extend_from_slice(&chunk);
            }
            observation.body = Some(
                RawValue::from_string(
                    String::from_utf8(bytes)
                        .map_err(|_| invalid("HuggingFace model metadata is not UTF-8"))?,
                )
                .map_err(|_| invalid("Invalid HuggingFace model metadata JSON"))?,
            );
            observation.etag = None;
            observation.last_modified = None;
        }
        let model = parse_body(
            observation
                .body
                .as_ref()
                .ok_or_else(|| invalid("Missing HuggingFace metadata body"))?,
            repo,
        )?
        .model;
        if etag.is_some() {
            observation.etag = etag;
        }
        if modified.is_some() {
            observation.last_modified = modified;
        }
        observation.validated_at = Some(now);
        observation.ttl_seconds = ttl;
        observation.blocked_until = None;
        if store {
            self.save_metadata_observation(record, observation, guard)
                .await;
        } else {
            self.discard_metadata_observation(record, guard).await;
        }
        Ok(Self::convert_search_result(model))
    }

    // Asks Hugging Face with the token. The credential is read
    // when the request is built: a sign-out since routing sends the request
    // anonymously and records nothing, so this path never touches anonymous
    // observations. A request that carried the token records a separate
    // token-tagged observation for offline browsing.
    async fn get_model_info_live(&self, repo: &str) -> Result<HuggingFaceModel> {
        let url = format!("{}/models/{repo}", self.api_base_url());
        #[cfg(test)]
        metadata_fixture_live_gate(&live_fixture_slot(self, repo)).await;
        let (response, authenticated) = self.send_model_info_request(&url).await?;
        if !response.status().is_success() {
            // The token no longer sees this repository, or it is gone: drop
            // its token-seen record rather than keep listing it offline.
            if authenticated && matches!(response.status().as_u16(), 401 | 403 | 404) {
                self.discard_token_observation(repo, &url).await;
            }
            return Err(super::model_info_status_error(response.status(), repo));
        }
        let (store, ttl) = cache_policy(response.headers(), authenticated);
        let store = authenticated && store && response.url().as_str() == url;
        let etag = response_etag(response.headers());
        let modified = bounded_header(response.headers(), header::LAST_MODIFIED)
            .filter(|value| DateTime::parse_from_rfc2822(value).is_ok());
        let bytes = response
            .bytes()
            .await
            .map_err(super::model_info_transport_error)?;
        let parsed = super::parse_model_info(&bytes)?;
        let model = Self::convert_search_result(parsed.model);
        if model.repo_id != repo {
            return Err(invalid(
                "HuggingFace model metadata identified a different repository",
            ));
        }
        if store && bytes.len() <= BODY_LIMIT {
            self.save_token_observation(repo, url, bytes, etag, modified, ttl)
                .await;
        } else if authenticated {
            // As for anonymous records: a response that may not be stored
            // (`no-store`, `Vary: *`, a redirect) replaces nothing, so the
            // earlier token-seen record goes rather than outlive it.
            self.discard_token_observation(repo, &url).await;
        }
        Ok(model)
    }

    async fn discard_token_observation(&self, repo: &str, url: &str) {
        let record = RecordRef::new(self, repo, url, HfSeenWith::Token);
        let Ok(slot) = refresh_slots().acquire(&record.slot) else {
            tracing::warn!("HuggingFace metadata cache invalidation admission unavailable");
            return;
        };
        let guard = slot.lock_owned().await;
        self.discard_metadata_observation(record, guard).await;
    }

    async fn save_token_observation(
        &self,
        repo: &str,
        url: String,
        bytes: bytes::Bytes,
        etag: Option<String>,
        last_modified: Option<String>,
        ttl_seconds: u64,
    ) {
        let Some(body) = String::from_utf8(bytes.to_vec())
            .ok()
            .and_then(|body| RawValue::from_string(body).ok())
        else {
            return;
        };
        let observation = Observation {
            version: 1,
            url,
            body: Some(body),
            etag,
            last_modified,
            validated_at: Some(Utc::now()),
            ttl_seconds,
            blocked_until: None,
            seen_with: Some(HfSeenWith::Token),
        };
        if !valid_observation(&observation, &observation.url, repo) {
            return;
        }
        let record = RecordRef::new(self, repo, &observation.url, HfSeenWith::Token);
        let Ok(slot) = refresh_slots().acquire(&record.slot) else {
            tracing::warn!(
                "HuggingFace metadata cache admission unavailable; live metadata remains usable"
            );
            return;
        };
        let guard = slot.lock_owned().await;
        self.save_metadata_observation(record, observation, guard)
            .await;
    }

    #[cfg(test)]
    pub(crate) fn hold_metadata_fixture_live(&self, repo: &str) -> Arc<MetadataEffectGate> {
        let gate = self.hold_metadata_fixture_effect(repo);
        let url = format!("{}/models/{repo}", self.api_base_url());
        let slot = RecordRef::new(self, repo, &url, HfSeenWith::Anonymous).slot;
        let mut gates = metadata_effect_gates().lock().unwrap();
        let weak = gates.remove(&slot).unwrap();
        gates.insert(live_fixture_slot(self, repo), weak);
        gate
    }

    #[cfg(test)]
    pub(crate) fn hold_metadata_fixture_effect(&self, repo: &str) -> Arc<MetadataEffectGate> {
        let url = format!("{}/models/{repo}", self.api_base_url());
        let gate = Arc::new(MetadataEffectGate {
            entered: tokio::sync::Notify::new(),
            released: Mutex::new(false),
            wake: std::sync::Condvar::new(),
            async_wake: tokio::sync::Notify::new(),
        });
        metadata_effect_gates().lock().unwrap().insert(
            RecordRef::new(self, repo, &url, HfSeenWith::Anonymous).slot,
            Arc::downgrade(&gate),
        );
        gate
    }

    #[cfg(test)]
    pub(crate) fn metadata_fixture_participants(&self, repo: &str) -> usize {
        let url = format!("{}/models/{repo}", self.api_base_url());
        refresh_slots()
            .locks
            .lock()
            .unwrap()
            .get(&RecordRef::new(self, repo, &url, HfSeenWith::Anonymous).slot)
            .map(Weak::strong_count)
            .unwrap_or(0)
    }

    #[cfg(test)]
    pub(crate) async fn set_metadata_fixture_auth(&self, token: Option<String>) {
        *self.auth_token.write().await = token.map(crate::secret_store::Secret::from);
    }

    async fn save_metadata_observation(
        &self,
        record: RecordRef,
        observation: Observation,
        guard: tokio::sync::OwnedMutexGuard<()>,
    ) {
        let saved = self
            .with_store(move |store| {
                let _admission = guard;
                #[cfg(test)]
                metadata_fixture_effect_gate(&record.slot);
                let text = admission::encode(&record.key, &observation)?;
                let described = observation.describe();
                // Only a record validated now teaches the catalog something:
                // one that gained a cooldown did not observe the repository.
                let repo = described
                    .as_ref()
                    .filter(|_| observation.blocked_until.is_none())
                    .map(|(model, facts)| RepoWrite {
                        model,
                        download_options: None,
                        seen_with: Some(observation.seen_with()),
                        facts: Some(facts),
                        learned_from: LearnedFrom::Detail,
                        observed_at: observation.validated_at,
                    });
                store.store_detail(&record.key, &text, repo.as_ref(), |stored| {
                    admission::may_replace(&record.key, stored)
                })
            })
            .await;
        match saved {
            Some(Ok(())) => self.enforce_cache_bound().await,
            Some(Err(error)) => tracing::warn!(
                %error,
                "HuggingFace metadata cache write unavailable; live metadata remains usable"
            ),
            None => {}
        }
    }

    async fn discard_metadata_observation(
        &self,
        record: RecordRef,
        guard: tokio::sync::OwnedMutexGuard<()>,
    ) {
        let discarded = self
            .with_store(move |store| {
                let _admission = guard;
                #[cfg(test)]
                metadata_fixture_effect_gate(&record.slot);
                store.remove_detail(
                    &record.key,
                    &record.repo,
                    record.access,
                    &record.other_key,
                    |stored| admission::may_discard(&record.key, stored),
                )
            })
            .await;
        if let Some(Err(error)) = discarded {
            tracing::warn!(%error, "HuggingFace metadata cache invalidation unavailable");
        }
    }
}

#[cfg(test)]
fn live_fixture_slot(client: &HuggingFaceClient, repo: &str) -> String {
    format!("{}|{repo}|live", client.cache_dir.display())
}

#[cfg(test)]
pub(crate) struct MetadataEffectGate {
    entered: tokio::sync::Notify,
    released: Mutex<bool>,
    wake: std::sync::Condvar,
    async_wake: tokio::sync::Notify,
}
#[cfg(test)]
impl MetadataEffectGate {
    pub(crate) async fn entered(&self) {
        tokio::time::timeout(std::time::Duration::from_secs(5), self.entered.notified())
            .await
            .unwrap();
    }
    pub(crate) fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.wake.notify_all();
        self.async_wake.notify_one();
    }
}
#[cfg(test)]
fn metadata_effect_gates() -> &'static Mutex<HashMap<String, Weak<MetadataEffectGate>>> {
    static GATES: std::sync::OnceLock<Mutex<HashMap<String, Weak<MetadataEffectGate>>>> =
        std::sync::OnceLock::new();
    GATES.get_or_init(Default::default)
}
#[cfg(test)]
fn metadata_fixture_effect_gate(path: &str) {
    let gate = metadata_effect_gates()
        .lock()
        .unwrap()
        .remove(path)
        .and_then(|gate| gate.upgrade());
    if let Some(gate) = gate {
        gate.entered.notify_one();
        let (released, _) = gate
            .wake
            .wait_timeout_while(
                gate.released.lock().unwrap(),
                std::time::Duration::from_secs(5),
                |released| !*released,
            )
            .unwrap();
        assert!(
            *released,
            "metadata effect gate exceeded owned fixture deadline"
        );
    }
}

#[cfg(test)]
async fn metadata_fixture_live_gate(path: &str) {
    let gate = metadata_effect_gates()
        .lock()
        .unwrap()
        .remove(path)
        .and_then(|gate| gate.upgrade());
    if let Some(gate) = gate {
        gate.entered.notify_one();
        let wait = gate.async_wake.notified();
        let released = *gate.released.lock().unwrap();
        if !released {
            tokio::time::timeout(std::time::Duration::from_secs(5), wait)
                .await
                .unwrap();
        }
    }
}

/// Store an admitted anonymous detail record for `repo`, validated now, for
/// tests outside this module.
#[cfg(test)]
pub(in crate::model_library::hf) async fn seed_test_detail_record(
    client: &HuggingFaceClient,
    repo: &str,
) -> String {
    let url = format!("{}/models/{repo}", client.api_base_url());
    let body = format!(
        r#"{{"modelId":"{repo}","sha":"{}","downloads":1,"pipeline_tag":"text-generation","tags":["safetensors"]}}"#,
        "a".repeat(40)
    );
    let observation = Observation {
        version: 1,
        url: url.clone(),
        body: Some(RawValue::from_string(body).unwrap()),
        etag: Some("\"seed\"".into()),
        last_modified: None,
        validated_at: Some(Utc::now()),
        ttl_seconds: REPO_CACHE_TTL_SECS,
        blocked_until: None,
        seen_with: None,
    };
    let key = observation_key(&url, HfSeenWith::Anonymous);
    client
        .store()
        .await
        .unwrap()
        .put_test_detail(&key, &serde_json::to_string(&observation).unwrap());
    key
}

#[cfg(test)]
mod tests {
    mod budget_tests;
    use super::*;
    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex},
        time::Duration,
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    struct Fixture {
        base: String,
        requests: Arc<Mutex<Vec<String>>>,
        task: tokio::task::JoinHandle<()>,
    }
    /// A detail record's place in a client's store.
    #[derive(Debug, PartialEq)]
    struct Stored {
        db: std::path::PathBuf,
        key: String,
    }
    impl Stored {
        fn store(&self) -> crate::model_library::HfSearchCache {
            crate::model_library::HfSearchCache::new(&self.db).unwrap()
        }
        fn get(&self) -> Option<String> {
            self.store().read_detail(&self.key).unwrap()
        }
        fn read(&self) -> String {
            self.get().unwrap()
        }
        fn exists(&self) -> bool {
            self.get().is_some()
        }
        fn write(&self, record: &str) {
            self.store().put_test_detail(&self.key, record);
        }
        fn put(&self, observation: &Observation) {
            self.write(&serde_json::to_string(observation).unwrap());
        }
    }
    fn stored(client: &HuggingFaceClient, url: &str, seen_with: HfSeenWith) -> Stored {
        Stored {
            db: client.cache_dir.join("search.sqlite"),
            key: observation_key(url, seen_with),
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            self.task.abort();
        }
    }
    impl Fixture {
        async fn new(responses: Vec<(&str, &str, String)>) -> Self {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let mut responses: VecDeque<_> = responses
                .into_iter()
                .map(|(status, headers, body)| (status.to_owned(), headers.to_owned(), body))
                .collect();
            let requests = Arc::new(Mutex::new(Vec::new()));
            let seen = requests.clone();
            let task = tokio::spawn(async move {
                loop {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let mut request = Vec::new();
                    tokio::time::timeout(Duration::from_secs(3), async {
                        while !request.ends_with(b"\r\n\r\n") {
                            assert!(request.len() < 8192);
                            request.push(socket.read_u8().await.unwrap());
                        }
                    })
                    .await
                    .unwrap();
                    seen.lock()
                        .unwrap()
                        .push(String::from_utf8(request).unwrap());
                    let (status, headers, body) =
                        responses.pop_front().expect("unexpected metadata request");
                    socket.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n", body.len()).as_bytes()).await.unwrap();
                    let _ = socket.write_all(body.as_bytes()).await;
                }
            });
            Self {
                base,
                requests,
                task,
            }
        }
        fn count(&self) -> usize {
            self.requests.lock().unwrap().len()
        }
        fn request(&self, index: usize) -> String {
            self.requests.lock().unwrap()[index].to_ascii_lowercase()
        }
        async fn client(&self, root: &std::path::Path) -> HuggingFaceClient {
            let mut client = HuggingFaceClient::new(root).unwrap();
            *client.auth_token.write().await = None; // No ambient token in fixtures.
            client.set_test_download_base_url(self.base.clone());
            client.client = reqwest::Client::builder()
                .timeout(Duration::from_secs(3))
                .build()
                .unwrap();
            client
        }
        fn record(&self, client: &HuggingFaceClient, repo: &str) -> Stored {
            let url = format!("{}/models/{repo}", self.base);
            stored(client, &url, HfSeenWith::Anonymous)
        }
        fn observation(&self, client: &HuggingFaceClient) -> Observation {
            serde_json::from_str(&self.record(client, "acme/model").read()).unwrap()
        }
        /// Age the record by two days. Age alone never expires it; the
        /// tests then refresh explicitly.
        fn expire(&self, client: &HuggingFaceClient) {
            let mut cached = self.observation(client);
            cached.validated_at = Some(Utc::now() - chrono::TimeDelta::days(2));
            self.record(client, "acme/model").put(&cached);
        }
    }
    fn body(repo: &str, commit: char, downloads: u64) -> String {
        format!(
            r#"{{"modelId":"{repo}","sha":"{}","downloads":{downloads},"pipeline_tag":"text-generation","tags":["safetensors"],"cardData":{{"license":"apache-2.0"}},"config":{{"model_type":"llama","architectures":["LlamaForCausalLM"]}}}}"#,
            commit.to_string().repeat(40)
        )
    }

    #[tokio::test]
    async fn persistent_fresh_detail_reuse_preserves_model_card_without_http() {
        let fixture = Fixture::new(vec![(
            "200 OK",
            "ETag: \"a\"\r\n",
            body("acme/model", 'a', 12),
        )])
        .await;
        let root = tempfile::tempdir().unwrap();
        let client = fixture.client(root.path()).await;
        let first = client.get_model_info_cached("acme/model").await.unwrap();
        assert_eq!(first.downloads, Some(12));
        assert_eq!(first.license.as_deref(), Some("apache-2.0"));
        drop(client);
        let reopened = fixture.client(root.path()).await;
        let repeated = reopened.get_model_info_cached("acme/model").await.unwrap();
        assert_eq!(first.model_card, repeated.model_card);
        assert_eq!(first.kind, repeated.kind);
        assert_eq!(fixture.count(), 1);
    }

    #[tokio::test]
    async fn an_aged_detail_is_reused_without_http_until_an_explicit_refresh() {
        let fixture = Fixture::new(vec![
            (
                "200 OK",
                "ETag: \"a\"\r\nCache-Control: max-age=60\r\n",
                body("acme/model", 'a', 12),
            ),
            ("304 Not Modified", "ETag: \"a\"\r\n", String::new()),
        ])
        .await;
        let root = tempfile::tempdir().unwrap();
        let client = fixture.client(root.path()).await;
        client.get_model_info_cached("acme/model").await.unwrap();
        // Two days old, past both its max-age and the former 24-hour TTL.
        fixture.expire(&client);
        for _ in 0..3 {
            assert_eq!(
                client
                    .get_model_info_cached("acme/model")
                    .await
                    .unwrap()
                    .downloads,
                Some(12)
            );
        }
        assert_eq!(fixture.count(), 1);
        assert_eq!(
            client.get_model_info("acme/model").await.unwrap().downloads,
            Some(12)
        );
        assert_eq!(fixture.count(), 2);
        assert!(fixture.request(1).contains("if-none-match: \"a\"\r\n"));
    }

    fn upstream_row(
        repo: &str,
        last_modified: chrono::DateTime<Utc>,
    ) -> crate::models::HuggingFaceModel {
        crate::models::HuggingFaceModel {
            repo_id: repo.into(),
            name: repo.into(),
            developer: "acme".into(),
            kind: "text-generation".into(),
            formats: vec![],
            quants: vec![],
            download_options: vec![],
            url: String::new(),
            release_date: Some(last_modified.to_rfc3339()),
            model_card: None,
            license: None,
            downloads: None,
            total_size_bytes: None,
            quant_sizes: None,
            compatible_engines: vec![],
            runtime_providers: Vec::new(),
            serving_task: None,
            observed_at: None,
            cached: false,
            seen_with: None,
        }
    }

    #[tokio::test]
    async fn a_detail_is_revalidated_only_when_a_search_saw_a_later_change() {
        let fixture = Fixture::new(vec![
            ("200 OK", "ETag: \"a\"\r\n", body("acme/model", 'a', 12)),
            ("304 Not Modified", "ETag: \"a\"\r\n", String::new()),
        ])
        .await;
        let root = tempfile::tempdir().unwrap();
        let search = Arc::new(
            crate::model_library::HfSearchCache::new(root.path().join("search.sqlite")).unwrap(),
        );
        let mut client = fixture.client(root.path()).await;
        client.set_search_cache(search.clone());
        client.get_model_info_cached("acme/model").await.unwrap();
        fixture.expire(&client);
        // Changed before the record was validated: reused, no request.
        search
            .cache_repo_details(&upstream_row(
                "acme/model",
                Utc::now() - chrono::TimeDelta::days(3),
            ))
            .unwrap();
        client.get_model_info_cached("acme/model").await.unwrap();
        assert_eq!(fixture.count(), 1);
        // Changed after it: revalidated with its validator.
        search
            .cache_repo_details(&upstream_row(
                "acme/model",
                Utc::now() - chrono::TimeDelta::days(1),
            ))
            .unwrap();
        client.get_model_info_cached("acme/model").await.unwrap();
        assert_eq!(fixture.count(), 2);
        assert!(fixture.request(1).contains("if-none-match: \"a\"\r\n"));
        // The 304 refreshed the validation time, so the same change does not
        // trigger again.
        client.get_model_info_cached("acme/model").await.unwrap();
        assert_eq!(fixture.count(), 2);
    }

    #[tokio::test]
    async fn etag_304_revalidates_exact_body_and_200_replaces_it() {
        let fixture = Fixture::new(vec![
            ("200 OK", "ETag: \"a\"\r\n", body("acme/model", 'a', 12)),
            ("304 Not Modified", "ETag: W/\"a\"\r\n", String::new()),
            ("200 OK", "ETag: \"b\"\r\n", body("acme/model", 'b', 42)),
        ])
        .await;
        let root = tempfile::tempdir().unwrap();
        let client = fixture.client(root.path()).await;
        client.get_model_info_cached("acme/model").await.unwrap();
        fixture.expire(&client);
        assert_eq!(
            client.get_model_info("acme/model").await.unwrap().downloads,
            Some(12)
        );
        assert!(fixture.request(1).contains("if-none-match: \"a\"\r\n"));
        assert!(!fixture.request(1).contains("if-modified-since:"));
        assert!(
            fixture.observation(&client).validated_at.unwrap()
                > Utc::now() - chrono::TimeDelta::seconds(5)
        );
        fixture.expire(&client);
        assert_eq!(
            client.get_model_info("acme/model").await.unwrap().downloads,
            Some(42)
        );
        assert!(fixture.request(2).contains("if-none-match: w/\"a\"\r\n"));
        assert_eq!(fixture.observation(&client).etag.as_deref(), Some("\"b\""));
    }

    #[tokio::test]
    async fn last_modified_fallback_and_no_cache_policy_survive_304() {
        let headers = "Last-Modified: Wed, 07 Oct 2026 00:00:00 GMT\r\nCache-Control: no-cache\r\n";
        let fixture = Fixture::new(vec![
            ("200 OK", headers, body("acme/model", 'a', 1)),
            ("304 Not Modified", "", String::new()),
            ("304 Not Modified", "", String::new()),
        ])
        .await;
        let root = tempfile::tempdir().unwrap();
        let client = fixture.client(root.path()).await;
        // no-cache does not expire the record: a cached lookup reuses it, and
        // each explicit refresh revalidates with the stored validator.
        for refresh in [false, false, true, true] {
            let model = if refresh {
                client.get_model_info("acme/model").await
            } else {
                client.get_model_info_cached("acme/model").await
            };
            assert_eq!(model.unwrap().downloads, Some(1));
        }
        assert_eq!(fixture.count(), 3);
        assert!(fixture
            .request(1)
            .contains("if-modified-since: wed, 07 oct 2026 00:00:00 gmt\r\n"));
        assert_eq!(fixture.observation(&client).ttl_seconds, 0);
    }

    #[tokio::test]
    async fn source_urls_and_slash_aliases_do_not_share_observations() {
        let first = Fixture::new(vec![
            ("200 OK", "", body("a/b_c", 'a', 1)),
            ("200 OK", "", body("a_b/c", 'b', 2)),
        ])
        .await;
        let second = Fixture::new(vec![("200 OK", "", body("a/b_c", 'c', 3))]).await;
        let root = tempfile::tempdir().unwrap();
        let client = first.client(root.path()).await;
        assert_eq!(
            client
                .get_model_info_cached("a/b_c")
                .await
                .unwrap()
                .downloads,
            Some(1)
        );
        assert_eq!(
            client
                .get_model_info_cached("a_b/c")
                .await
                .unwrap()
                .downloads,
            Some(2)
        );
        let other = second.client(root.path()).await;
        assert_eq!(
            other
                .get_model_info_cached("a/b_c")
                .await
                .unwrap()
                .downloads,
            Some(3)
        );
        assert_ne!(
            first.record(&client, "a/b_c"),
            first.record(&client, "a_b/c")
        );
        assert_ne!(
            first.record(&client, "a/b_c"),
            second.record(&other, "a/b_c")
        );
    }

    #[tokio::test]
    async fn stale_failure_does_not_publish_cached_data_as_fresh() {
        for status in [
            "500 Internal Server Error",
            "403 Forbidden",
            "404 Not Found",
        ] {
            let fixture = Fixture::new(vec![
                ("200 OK", "ETag: \"a\"\r\n", body("acme/model", 'a', 1)),
                (status, "", "{}".into()),
            ])
            .await;
            let root = tempfile::tempdir().unwrap();
            let client = fixture.client(root.path()).await;
            client.get_model_info_cached("acme/model").await.unwrap();
            fixture.expire(&client);
            assert!(client.get_model_info("acme/model").await.is_err());
            if status.starts_with("500") {
                assert!(
                    fixture.observation(&client).validated_at.unwrap()
                        < Utc::now() - chrono::TimeDelta::days(1)
                );
            } else {
                assert!(!fixture.record(&client, "acme/model").exists());
            }
        }
    }

    #[tokio::test]
    async fn the_size_bound_keeps_cooldown_and_unreadable_records_and_evicts_the_rest() {
        let fixture = Fixture::new(vec![
            ("429 Too Many Requests", "Retry-After: 600\r\n", "{}".into()),
            ("200 OK", "", body("other/model", 'b', 2)),
        ])
        .await;
        let root = tempfile::tempdir().unwrap();
        let mut client = fixture.client(root.path()).await;
        client.set_search_cache(Arc::new(
            crate::model_library::HfSearchCache::new(root.path().join("search.sqlite")).unwrap(),
        ));
        assert!(client.get_model_info_cached("acme/model").await.is_err());
        client.get_model_info_cached("other/model").await.unwrap();
        let cooldown = fixture.record(&client, "acme/model");
        let ordinary = fixture.record(&client, "other/model");
        // A record this build cannot read (another version).
        let unreadable = Stored {
            db: root.path().join("search.sqlite"),
            key: "e".repeat(64),
        };
        unreadable.write(r#"{"version":999}"#);
        assert!(cooldown.exists() && ordinary.exists());

        let bound = client.set_cache_max_bytes(1).await.unwrap();
        // The cooldown keeps its backoff and the unknown record is untouched;
        // both still count. The ordinary record goes, with its catalog row.
        assert!(cooldown.exists() && unreadable.exists());
        assert!(!ordinary.exists());
        assert_eq!(bound.evicted_records, 2);
        assert_eq!(
            bound.search_cache_bytes,
            unreadable.store().schema_bytes().unwrap()
        );
        assert_eq!(unreadable.store().detail_usage().unwrap().0, 2);
        assert!(matches!(
            client.get_model_info_cached("acme/model").await,
            Err(PumasError::RateLimited { .. })
        ));
        assert_eq!(fixture.count(), 2);
    }

    #[tokio::test]
    async fn rate_limit_cooldown_is_persistent_repository_scoped_and_expires() {
        let fixture = Fixture::new(vec![
            (
                "429 Too Many Requests",
                "RateLimit: \"api|pages|resolvers\";r=0;t=30\r\n",
                "{}".into(),
            ),
            ("200 OK", "", body("other/model", 'b', 2)),
            ("200 OK", "", body("acme/model", 'a', 3)),
        ])
        .await;
        let root = tempfile::tempdir().unwrap();
        let client = fixture.client(root.path()).await;
        assert!(matches!(
            client.get_model_info_cached("acme/model").await,
            Err(PumasError::RateLimited {
                retry_after_secs: Some(30),
                ..
            })
        ));
        drop(client);
        let reopened = fixture.client(root.path()).await;
        assert!(matches!(
            reopened.get_model_info_cached("acme/model").await,
            Err(PumasError::RateLimited {
                retry_after_secs: Some(1..=30),
                ..
            })
        ));
        assert_eq!(fixture.count(), 1);
        assert_eq!(
            reopened
                .get_model_info_cached("other/model")
                .await
                .unwrap()
                .downloads,
            Some(2)
        );
        let mut cached = fixture.observation(&reopened);
        cached.blocked_until = Some(Utc::now() - chrono::TimeDelta::seconds(1));
        fixture.record(&reopened, "acme/model").put(&cached);
        assert_eq!(
            reopened
                .get_model_info_cached("acme/model")
                .await
                .unwrap()
                .downloads,
            Some(3)
        );
        assert!(fixture.observation(&reopened).blocked_until.is_none());
    }

    #[tokio::test]
    async fn authenticated_requests_keep_anonymous_records_and_record_token_seen_details_apart() {
        let fixture = Fixture::new(vec![
            ("200 OK", "", body("acme/model", 'a', 1)),
            ("200 OK", "", body("acme/model", 'b', 999)),
            ("200 OK", "", body("private/model", 'c', 888)),
        ])
        .await;
        let root = tempfile::tempdir().unwrap();
        let client = fixture.client(root.path()).await;
        client.get_model_info_cached("acme/model").await.unwrap();
        let original = fixture.record(&client, "acme/model").read();
        *client.auth_token.write().await = Some("owned-fixture-token".into());
        // Known already, though from before the sign-in: no request.
        assert_eq!(
            client
                .get_model_info_cached("acme/model")
                .await
                .unwrap()
                .downloads,
            Some(1)
        );
        assert_eq!(fixture.count(), 1);
        assert_eq!(
            client.get_model_info("acme/model").await.unwrap().downloads,
            Some(999)
        );
        // What the token saw answers from then on, also without a request.
        assert_eq!(
            client
                .get_model_info_cached("acme/model")
                .await
                .unwrap()
                .downloads,
            Some(999)
        );
        assert_eq!(
            client
                .get_model_info_cached("private/model")
                .await
                .unwrap()
                .downloads,
            Some(888)
        );
        assert_eq!(fixture.record(&client, "acme/model").read(), original);
        assert!(!fixture.record(&client, "private/model").exists());
        // Each authenticated lookup is recorded apart, tagged as token-seen.
        for repo in ["acme/model", "private/model"] {
            let token_path = stored(
                &client,
                &format!("{}/models/{repo}", fixture.base),
                HfSeenWith::Token,
            );
            let recorded: Observation = serde_json::from_str(&token_path.read()).unwrap();
            assert_eq!(recorded.seen_with, Some(HfSeenWith::Token));
        }
        let anonymous: serde_json::Value = serde_json::from_str(&original).unwrap();
        assert!(anonymous.get("seen_with").is_none());
        assert!(fixture
            .request(1)
            .contains("authorization: bearer owned-fixture-token\r\n"));
        assert!(!fixture.request(0).contains("authorization:"));
        *client.auth_token.write().await = None;
        assert_eq!(
            client
                .get_model_info_cached("acme/model")
                .await
                .unwrap()
                .downloads,
            Some(1)
        );
        assert_eq!(fixture.count(), 3);
    }

    #[tokio::test]
    async fn a_later_unstorable_or_denied_token_response_removes_the_token_record() {
        for (status, headers) in [
            ("200 OK", "Cache-Control: no-store\r\n"),
            ("200 OK", "Vary: *\r\n"),
            ("403 Forbidden", ""),
            ("404 Not Found", ""),
        ] {
            let later = if status.starts_with("200") {
                body("acme/model", 'b', 2)
            } else {
                "{}".into()
            };
            let fixture = Fixture::new(vec![
                ("200 OK", "", body("acme/model", 'a', 1)),
                ("200 OK", "", body("acme/model", 'a', 1)),
                (status, headers, later),
            ])
            .await;
            let root = tempfile::tempdir().unwrap();
            let client = fixture.client(root.path()).await;
            client.get_model_info_cached("acme/model").await.unwrap();
            let anonymous = fixture.record(&client, "acme/model").read();
            *client.auth_token.write().await = Some("owned-fixture-token".into());
            client.get_model_info("acme/model").await.unwrap();
            let token_path = stored(
                &client,
                &format!("{}/models/acme/model", fixture.base),
                HfSeenWith::Token,
            );
            assert!(token_path.exists(), "{status} {headers}");
            let _ = client.get_model_info("acme/model").await;
            assert!(!token_path.exists(), "{status} {headers}");
            // The anonymous record is not touched.
            assert_eq!(fixture.record(&client, "acme/model").read(), anonymous);
        }
    }

    #[tokio::test]
    async fn model_detail_cache_does_not_resolve_or_authorize_download_revisions() {
        let fixture = Fixture::new(vec![
            ("200 OK", "", body("acme/model", 'a', 1)),
            ("200 OK", "", body("acme/model", 'b', 2)),
            ("200 OK", "", body("acme/model", 'c', 3)),
        ])
        .await;
        let root = tempfile::tempdir().unwrap();
        let client = fixture.client(root.path()).await;
        client.get_model_info_cached("acme/model").await.unwrap();
        assert_eq!(
            client
                .get_model_snapshot("acme/model")
                .await
                .unwrap()
                .0
                .downloads,
            Some(2)
        );
        let revision = client
            .resolve_download_revision("acme/model", None)
            .await
            .unwrap();
        assert_eq!(revision.as_str(), "c".repeat(40));
        assert!(fixture
            .request(2)
            .starts_with("get /api/models/acme/model/revision/main "));
        assert_eq!(
            client
                .get_model_info_cached("acme/model")
                .await
                .unwrap()
                .downloads,
            Some(1)
        );
        assert_eq!(fixture.count(), 3);
    }

    #[tokio::test]
    async fn corrupt_future_wrong_source_and_future_timestamp_entries_are_cache_misses() {
        for fault in ["json", "version", "url", "repo", "future"] {
            let fixture = Fixture::new(vec![
                ("200 OK", "", body("acme/model", 'a', 1)),
                ("200 OK", "", body("acme/model", 'b', 2)),
            ])
            .await;
            let root = tempfile::tempdir().unwrap();
            let client = fixture.client(root.path()).await;
            client.get_model_info_cached("acme/model").await.unwrap();
            let path = fixture.record(&client, "acme/model");
            let mut cached = fixture.observation(&client);
            match fault {
                "json" => {
                    path.write("not json");
                }
                "version" => {
                    cached.version = 2;
                    path.put(&cached);
                }
                "url" => {
                    cached.url = "https://other.invalid/models/acme/model".into();
                    path.put(&cached);
                }
                "repo" => {
                    cached.body = Some(RawValue::from_string(body("other/model", 'a', 1)).unwrap());
                    path.put(&cached);
                }
                "future" => {
                    cached.validated_at = Some(Utc::now() + chrono::TimeDelta::days(1));
                    path.put(&cached);
                }
                _ => unreachable!(),
            }
            assert_eq!(
                client
                    .get_model_info_cached("acme/model")
                    .await
                    .unwrap()
                    .downloads,
                Some(2),
                "{fault}"
            );
            assert_eq!(fixture.count(), 2);
        }
    }

    #[tokio::test]
    async fn no_store_and_unavailable_cache_storage_leave_live_metadata_usable() {
        for headers in [
            "Cache-Control: no-store\r\n",
            "Cache-Control: private\r\n",
            "Vary: Authorization\r\n",
        ] {
            let fixture = Fixture::new(vec![
                ("200 OK", headers, body("acme/model", 'a', 1)),
                ("200 OK", headers, body("acme/model", 'a', 1)),
            ])
            .await;
            let root = tempfile::tempdir().unwrap();
            let client = fixture.client(root.path()).await;
            client.get_model_info_cached("acme/model").await.unwrap();
            client.get_model_info_cached("acme/model").await.unwrap();
            assert_eq!(fixture.count(), 2);
            assert!(!fixture.record(&client, "acme/model").exists());
        }
        let fixture = Fixture::new(vec![("200 OK", "", body("acme/model", 'a', 1))]).await;
        let root = tempfile::tempdir().unwrap();
        let client = fixture.client(root.path()).await;
        // The store's place is taken by a directory: nothing can be kept.
        std::fs::create_dir(root.path().join("search.sqlite")).unwrap();
        assert_eq!(
            client
                .get_model_info_cached("acme/model")
                .await
                .unwrap()
                .downloads,
            Some(1)
        );
        assert!(root.path().join("search.sqlite").is_dir());
        assert_eq!(client.model_detail_cache_usage().await.unwrap(), (0, 0));
    }

    #[tokio::test]
    async fn orphan_contradictory_and_nonconditional_304_do_not_extend_observations() {
        let fixture = Fixture::new(vec![("304 Not Modified", "", String::new())]).await;
        let root = tempfile::tempdir().unwrap();
        let client = fixture.client(root.path()).await;
        assert!(client.get_model_info_cached("acme/model").await.is_err());
        assert!(!fixture.record(&client, "acme/model").exists());
        for first_headers in ["ETag: \"a\"\r\n", ""] {
            let fixture = Fixture::new(vec![
                ("200 OK", first_headers, body("acme/model", 'a', 1)),
                ("304 Not Modified", "ETag: \"b\"\r\n", String::new()),
            ])
            .await;
            let root = tempfile::tempdir().unwrap();
            let client = fixture.client(root.path()).await;
            client.get_model_info_cached("acme/model").await.unwrap();
            fixture.expire(&client);
            let before = fixture.record(&client, "acme/model").read();
            assert!(client.get_model_info("acme/model").await.is_err());
            assert_eq!(before, fixture.record(&client, "acme/model").read());
        }
    }

    #[tokio::test]
    async fn wrong_repository_invalid_revision_and_oversized_bodies_never_enter_cache() {
        for bytes in [
            body("other/model", 'a', 1),
            r#"{"modelId":"acme/model","sha":"bad"}"#.into(),
            "x".repeat(BODY_LIMIT + 1),
        ] {
            let fixture = Fixture::new(vec![("200 OK", "", bytes)]).await;
            let root = tempfile::tempdir().unwrap();
            let client = fixture.client(root.path()).await;
            assert!(client.get_model_info_cached("acme/model").await.is_err());
            assert!(!fixture.record(&client, "acme/model").exists());
        }
    }

    #[tokio::test]
    async fn existing_refetch_getter_always_revalidates_even_fresh_observations() {
        let fixture = Fixture::new(vec![
            ("200 OK", "ETag: \"a\"\r\n", body("acme/model", 'a', 1)),
            ("304 Not Modified", "ETag: \"a\"\r\n", String::new()),
            ("200 OK", "ETag: \"b\"\r\n", body("acme/model", 'b', 2)),
        ])
        .await;
        let root = tempfile::tempdir().unwrap();
        let client = fixture.client(root.path()).await;
        client.get_model_info_cached("acme/model").await.unwrap();
        assert_eq!(
            client.get_model_info("acme/model").await.unwrap().downloads,
            Some(1)
        );
        assert!(fixture.request(1).contains("if-none-match: \"a\"\r\n"));
        assert_eq!(
            client.get_model_info("acme/model").await.unwrap().downloads,
            Some(2)
        );
        assert_eq!(
            client
                .get_model_info_cached("acme/model")
                .await
                .unwrap()
                .downloads,
            Some(2)
        );
        assert_eq!(fixture.count(), 3);
    }

    #[tokio::test]
    async fn repeated_header_fields_cannot_hide_storage_or_revalidation_restrictions() {
        for headers in [
            "Cache-Control: max-age=90\r\nCache-Control: no-store\r\n",
            "Cache-Control: max-age=90\r\nCache-Control: private\r\n",
            "Vary: Accept\r\nVary: Authorization\r\n",
            "Vary: Accept\r\nVary: *\r\n",
        ] {
            let fixture = Fixture::new(vec![
                ("200 OK", headers, body("acme/model", 'a', 1)),
                ("200 OK", headers, body("acme/model", 'a', 1)),
            ])
            .await;
            let root = tempfile::tempdir().unwrap();
            let client = fixture.client(root.path()).await;
            client.get_model_info_cached("acme/model").await.unwrap();
            assert!(!fixture.record(&client, "acme/model").exists());
            client.get_model_info_cached("acme/model").await.unwrap();
            assert_eq!(fixture.count(), 2);
        }
        for headers in [
            "Cache-Control: max-age=90\r\nCache-Control: no-cache\r\n",
            "Cache-Control: max-age=90\r\nAge: 0\r\nAge: 100\r\n",
        ] {
            let fixture = Fixture::new(vec![
                ("200 OK", headers, body("acme/model", 'a', 1)),
                ("200 OK", headers, body("acme/model", 'a', 1)),
            ])
            .await;
            let root = tempfile::tempdir().unwrap();
            let client = fixture.client(root.path()).await;
            client.get_model_info_cached("acme/model").await.unwrap();
            assert_eq!(fixture.observation(&client).ttl_seconds, 0);
            // Stored, and reused until evicted whatever its TTL.
            client.get_model_info_cached("acme/model").await.unwrap();
            assert_eq!(fixture.count(), 1);
        }
        let mut headers = header::HeaderMap::new();
        headers.insert(
            header::VARY,
            header::HeaderValue::from_bytes(b"\xff").unwrap(),
        );
        assert_eq!(cache_policy(&headers, false), (false, 0));
    }

    #[tokio::test]
    async fn last_modified_only_304_cannot_replace_validator_for_old_body() {
        let fixture = Fixture::new(vec![
            (
                "200 OK",
                "Last-Modified: Wed, 07 Oct 2026 00:00:00 GMT\r\n",
                body("acme/model", 'a', 1),
            ),
            (
                "304 Not Modified",
                "Last-Modified: Thu, 08 Oct 2026 00:00:00 GMT\r\n",
                String::new(),
            ),
        ])
        .await;
        let root = tempfile::tempdir().unwrap();
        let client = fixture.client(root.path()).await;
        client.get_model_info_cached("acme/model").await.unwrap();
        let before = fixture.record(&client, "acme/model").read();
        assert!(client.get_model_info("acme/model").await.is_err());
        assert!(fixture.request(1).contains("if-modified-since:"));
        assert_eq!(before, fixture.record(&client, "acme/model").read());
    }

    #[tokio::test]
    async fn huge_reset_values_preserve_bounded_cooldown_across_reopen() {
        for headers in [
            "Retry-After: 18446744073709551615\r\n",
            "RateLimit: \"api\";r=0;t=18446744073709551615\r\n",
        ] {
            let fixture =
                Fixture::new(vec![("429 Too Many Requests", headers, String::new())]).await;
            let root = tempfile::tempdir().unwrap();
            let client = fixture.client(root.path()).await;
            let started_at = Utc::now();
            assert!(matches!(
                client.get_model_info_cached("acme/model").await,
                Err(PumasError::RateLimited {
                    retry_after_secs: Some(MAX_COOLDOWN),
                    ..
                })
            ));
            drop(client);
            let reopened = fixture.client(root.path()).await;
            let result = reopened.get_model_info("acme/model").await;
            let elapsed = Utc::now()
                .signed_duration_since(started_at)
                .num_seconds()
                .max(0) as u64;
            let minimum_remaining = MAX_COOLDOWN.saturating_sub(elapsed.saturating_add(1));
            assert!(matches!(
                result,
                Err(PumasError::RateLimited {
                    retry_after_secs: Some(seconds),
                    ..
                }) if (minimum_remaining..=MAX_COOLDOWN).contains(&seconds)
            ));
            assert_eq!(fixture.count(), 1);
        }
    }

    #[test]
    fn refresh_registry_is_bounded_and_reclaims_dropped_slots() {
        let slots = RefreshSlots::new(1);
        let first = slots.acquire("first").unwrap();
        assert!(Arc::ptr_eq(&first, &slots.acquire("first").unwrap()));
        assert!(
            matches!(slots.acquire("second"), Err(PumasError::RateLimited { service, retry_after_secs: Some(1) }) if service == "hf-metadata-local-admission")
        );
        drop(first);
        assert!(slots.acquire("second").is_ok());
    }

    #[test]
    fn refresh_registry_bounds_same_path_participants() {
        let slots = RefreshSlots::new(1);
        let held: Vec<_> = (0..MAX_REFRESH_PARTICIPANTS)
            .map(|_| slots.acquire("first").unwrap())
            .collect();
        assert!(matches!(
            slots.acquire("first"),
            Err(PumasError::RateLimited {
                retry_after_secs: Some(1),
                ..
            })
        ));
        drop(held);
        assert!(slots.acquire("first").is_ok());
    }

    #[test]
    fn response_freshness_and_retry_headers_are_bounded_and_nonblocking() {
        let now = Utc::now();
        let mut headers = header::HeaderMap::new();
        headers.insert(header::CACHE_CONTROL, "max-age=90".parse().unwrap());
        headers.insert(header::AGE, "20".parse().unwrap());
        assert_eq!(cache_policy(&headers, false), (true, 70));
        headers.insert(header::RETRY_AFTER, "10".parse().unwrap());
        assert_eq!(retry_seconds(&headers, now), Some(10));
        headers.insert(
            header::RETRY_AFTER,
            (now + chrono::TimeDelta::seconds(20))
                .format("%a, %d %b %Y %H:%M:%S GMT")
                .to_string()
                .parse()
                .unwrap(),
        );
        assert!(matches!(retry_seconds(&headers, now), Some(19..=20)));
        headers.remove(header::RETRY_AFTER);
        for value in [
            "\"",
            "garbage",
            "\"api\";r=0;t=18446744073709551616",
            "\"resolvers\";r=0;t=20",
            "\"api\";r=0;t=1;t=2",
        ] {
            headers.insert("RateLimit", value.parse().unwrap());
            assert_eq!(retry_seconds(&headers, now), None, "{value}");
        }
    }
}
