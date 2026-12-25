//! Which detail records may be stored, replaced, removed or listed.
//!
//! Detail records have no count or byte limit of their own: they share the
//! one HF cache size bound (`hf::cache_bound`), which evicts the oldest
//! records of any kind after a write.
use super::{invalid, observation_key, valid_observation, Observation, RECORD_LIMIT};
use crate::Result;
use chrono::Utc;

/// The record's stored form.
pub(super) fn encode(key: &str, observation: &Observation) -> Result<String> {
    if !known(key, observation) {
        return Err(invalid(
            "HF metadata cache publication is not an admitted observation",
        ));
    }
    let record = serde_json::to_string(observation)?;
    if record.len() > RECORD_LIMIT {
        return Err(invalid(
            "HF metadata cache record exceeds the record size limit",
        ));
    }
    Ok(record)
}

/// The record stored under `key`, if this build admits it: readable, its own
/// key's, from a repository's metadata URL, and not dated in the future.
pub(in crate::model_library::hf) fn decode(key: &str, record: &str) -> Option<Observation> {
    (record.len() <= RECORD_LIMIT)
        .then(|| serde_json::from_str::<Observation>(record).ok())
        .flatten()
        .filter(|observation| known(key, observation))
}

fn known(key: &str, observation: &Observation) -> bool {
    if key != observation_key(&observation.url, observation.seen_with()) {
        return false;
    }
    let Ok(url) = url::Url::parse(&observation.url) else {
        return false;
    };
    let Some(repo) = observation.repo_id() else {
        return false;
    };
    matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && super::validate_hf_repo_id(repo).is_ok()
        && valid_observation(observation, &observation.url, repo)
        && (observation.body.is_some() || observation.blocked_until.is_some())
        && observation.validated_at.is_none_or(|at| at <= Utc::now())
}

/// Whether the size bound may evict the record: only an admitted one outside
/// an active cooldown, the same rule `may_replace` uses. A record in a
/// cooldown keeps its backoff, and corrupt, foreign or future-version ones
/// are left untouched; they still count against the bound.
pub(in crate::model_library::hf) fn evictable(key: &str, record: &str) -> bool {
    decode(key, record).is_some_and(|observation| {
        observation
            .blocked_until
            .is_none_or(|until| until <= Utc::now())
    })
}

pub(super) fn may_replace(key: &str, stored: Option<&str>) -> Result<()> {
    if stored.is_none_or(|record| evictable(key, record)) {
        Ok(())
    } else {
        Err(invalid(
            "HF metadata cache target is a protected observation",
        ))
    }
}

pub(super) fn may_discard(key: &str, stored: &str) -> Result<()> {
    if decode(key, stored).is_some() {
        Ok(())
    } else {
        Err(invalid(
            "HF metadata cache target is a protected observation",
        ))
    }
}
