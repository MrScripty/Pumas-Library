//! Explicit offline browse/search of every Hugging Face record Pumas has kept:
//! detail observations (anonymous and token-seen) and search-cache rows.
use super::{budget, budget_slots, invalid, parse_body, Observation};
use crate::{
    model_library::{types::HfSeenWith, CachedRepoDetails, HfSearchParams},
    models::HuggingFaceModel,
    Result,
};
use chrono::{DateTime, Utc};
use std::collections::BTreeMap;

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum Gated {
    Flag(bool),
    // The Hub reports gating mode as a string, e.g. "auto" or "manual".
    Mode(String),
}

#[derive(serde::Deserialize)]
struct Visibility {
    private: Option<bool>,
    gated: Option<Gated>,
    disabled: Option<bool>,
}

impl Visibility {
    /// What the record said about access when it was observed.
    fn observed(&self) -> &'static str {
        let gated = match &self.gated {
            Some(Gated::Flag(flag)) => Some(*flag),
            Some(Gated::Mode(mode)) => Some(!mode.is_empty() && mode != "false"),
            None => None,
        };
        match (self.private, gated) {
            (Some(true), _) => "private",
            (_, Some(true)) => "gated",
            (Some(false), Some(false)) => "public-ungated",
            _ => "unknown",
        }
    }
}

/// Offline query terms shared by both stores.
struct Filter {
    tokens: Vec<String>,
    kind: Option<String>,
    format: Option<String>,
}

impl Filter {
    fn new(params: &HfSearchParams) -> Self {
        let kind = params.kind.as_deref().map(|kind| {
            match kind {
                "llm" => "text-generation",
                "reranker" => "text-ranking",
                "diffusion" => "text-to-image",
                "audio" => "automatic-speech-recognition",
                other => other,
            }
            .to_owned()
        });
        Self {
            tokens: params
                .query
                .to_lowercase()
                .split_whitespace()
                .map(str::to_owned)
                .collect(),
            kind,
            format: params.format.clone(),
        }
    }

    fn matches(&self, model: &HuggingFaceModel, tags: &str) -> bool {
        let searchable = format!(
            "{} {} {} {} {}",
            model.repo_id, model.name, model.developer, model.kind, tags
        )
        .to_lowercase();
        self.tokens.iter().all(|token| searchable.contains(token))
            && self.kind.as_ref().is_none_or(|kind| &model.kind == kind)
            && self
                .format
                .as_ref()
                .is_none_or(|format| model.formats.contains(format))
    }
}

fn freshness(observed_at: DateTime<Utc>, now: DateTime<Utc>, ttl_seconds: u64) -> &'static str {
    if observed_at <= now
        && (now - observed_at).num_seconds() < i64::try_from(ttl_seconds).unwrap_or(i64::MAX)
    {
        "fresh"
    } else {
        "stale"
    }
}

// A threshold too large to add gives no end time rather than a panic.
fn fresh_until(observed_at: DateTime<Utc>, ttl_seconds: u64) -> Option<DateTime<Utc>> {
    i64::try_from(ttl_seconds)
        .ok()
        .and_then(chrono::TimeDelta::try_seconds)
        .and_then(|ttl| observed_at.checked_add_signed(ttl))
}

fn seen_with_value(seen_with: Option<HfSeenWith>) -> serde_json::Value {
    seen_with.map_or(serde_json::Value::Null, |seen| seen.as_str().into())
}

impl super::HuggingFaceClient {
    /// Search or browse every retained repository record without HTTP or hydration.
    ///
    /// Covers detail observations, anonymous and token-seen, and the search
    /// cache's repository rows. Gated and private records seen with a token
    /// stay listed after sign-out. Empty query browses; all whitespace-separated
    /// tokens must match the local repository/name/task/tags projection.
    /// Results are ordered by repository ID. `model_card.pumas_discovery` states
    /// source, how the record was seen, observation freshness, observed
    /// visibility and revision; that revision is advisory and never supplies
    /// acquisition authority.
    pub async fn search_cached_model_details(
        &self,
        params: &HfSearchParams,
    ) -> Result<Vec<HuggingFaceModel>> {
        let limit = params.limit.unwrap_or(20);
        // Not capped: the view spans the search cache too, so paging must be
        // able to reach every retained row. Past the end returns no rows.
        let offset = params.offset.unwrap_or(0);
        if params.query.len() > 256
            || params.kind.as_ref().is_some_and(|kind| kind.len() > 128)
            || params
                .format
                .as_ref()
                .is_some_and(|format| format.len() > 128)
            || limit > 100
        {
            return Err(invalid("HF detail discovery query exceeds capacity"));
        }
        if limit == 0 {
            return Ok(Vec::new());
        }
        let filter = Filter::new(params);
        let source_prefix = format!("{}/models/", self.api_base_url());
        let root = self.cache_dir.clone();
        let search_cache = self.search_cache.clone();
        let guard = budget_slots().acquire(&root)?.lock_owned().await;
        self.store_lifetime
            .spawn_blocking(move || {
                let now = Utc::now();
                // Pick each repository's record first (anonymous detail, then
                // token detail, then search row) and only then apply the
                // listing rules, so a record that is left out never falls
                // back to a lesser record of the same repository.
                let mut details: BTreeMap<String, Observation> = BTreeMap::new();
                budget::visit_observations(&root, |observation| {
                    let Some(repo) = observation.url.strip_prefix(&source_prefix) else {
                        return Ok(());
                    };
                    if observation.body.is_none() || observation.validated_at.is_none() {
                        return Ok(());
                    }
                    let repo = repo.to_string();
                    if details
                        .get(&repo)
                        .is_none_or(|kept| kept.seen_with() != HfSeenWith::Anonymous)
                    {
                        details.insert(repo, observation);
                    }
                    Ok(())
                })?;
                // The directory admission covers only the detail files.
                drop(guard);
                let mut found: BTreeMap<String, HuggingFaceModel> = BTreeMap::new();
                for (repo, observation) in &details {
                    if let Some(model) = detail_model(repo, observation, &filter, now)? {
                        found.insert(model.repo_id.clone(), model);
                    }
                }
                if let Some(cache) = search_cache {
                    let ttl_seconds = cache.get_config()?.last_modified_check_threshold;
                    for row in cache.list_repo_summaries()? {
                        if details.contains_key(&row.repo_id) || found.contains_key(&row.repo_id) {
                            continue;
                        }
                        if let Some(model) =
                            search_row_model(row, &source_prefix, &filter, now, ttl_seconds)
                        {
                            found.insert(model.repo_id.clone(), model);
                        }
                    }
                }
                Ok(found.into_values().skip(offset).take(limit).collect())
            })
            .await
            .map_err(|_| invalid("HF detail discovery effect failed"))?
    }
}

/// Project a detail observation into the offline view, or `None` when it is
/// not listed: a disabled repository, unreadable visibility, or no match.
fn detail_model(
    repo: &str,
    observation: &Observation,
    filter: &Filter,
    now: DateTime<Utc>,
) -> Result<Option<HuggingFaceModel>> {
    let (Some(body), Some(observed_at)) = (&observation.body, observation.validated_at) else {
        return Ok(None);
    };
    // Typed fields reject duplicates instead of last-field-wins; a body whose
    // visibility cannot be read is not listed.
    let Ok(visibility) = serde_json::from_str::<Visibility>(body.get()) else {
        return Ok(None);
    };
    if visibility.disabled == Some(true) {
        return Ok(None);
    }
    let parsed = parse_body(body, repo)?;
    let tags = parsed.model.tags.join(" ");
    let mut model = super::HuggingFaceClient::convert_search_result(parsed.model);
    if !filter.matches(&model, &tags) {
        return Ok(None);
    }
    let seen_with = observation.seen_with();
    let source = match seen_with {
        HfSeenWith::Anonymous => "anonymous-hf-detail-cache",
        HfSeenWith::Token => "authenticated-hf-detail-cache",
    };
    model
        .model_card
        .get_or_insert_with(Default::default)
        .insert(
            "pumas_discovery".into(),
            serde_json::json!({
                "source": source,
                "source_url": observation.url,
                "seen_with": seen_with.as_str(),
                "observed_at": observed_at,
                "freshness": freshness(observed_at, now, observation.ttl_seconds),
                "fresh_until": fresh_until(observed_at, observation.ttl_seconds),
                "revision_observed": parsed.sha,
                "discovery_only": true,
                "visibility_observed": visibility.observed(),
            }),
        );
    // Conversion is shared; no tree hydration or inferred runtime grant.
    model.compatible_engines.clear();
    Ok(Some(model))
}

/// Project a search-cache row into the offline view. Search rows record no
/// visibility or revision, so those are reported as unknown/absent.
fn search_row_model(
    row: CachedRepoDetails,
    source_prefix: &str,
    filter: &Filter,
    now: DateTime<Utc>,
    ttl_seconds: u64,
) -> Option<HuggingFaceModel> {
    super::validate_hf_repo_id(&row.repo_id).ok()?;
    let observed_at = row.cached_at;
    let seen_with = row.seen_with;
    let mut model = HuggingFaceModel::from(row);
    if !filter.matches(&model, "") {
        return None;
    }
    model.download_options.clear();
    model.compatible_engines.clear();
    model
        .model_card
        .get_or_insert_with(Default::default)
        .insert(
            "pumas_discovery".into(),
            serde_json::json!({
                "source": "hf-search-cache",
                "source_url": format!("{source_prefix}{}", model.repo_id),
                "seen_with": seen_with_value(seen_with),
                "observed_at": observed_at,
                "freshness": freshness(observed_at, now, ttl_seconds),
                "fresh_until": fresh_until(observed_at, ttl_seconds),
                "revision_observed": null,
                "discovery_only": true,
                "visibility_observed": "unknown",
            }),
        );
    Some(model)
}
