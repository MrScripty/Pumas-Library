//! Explicit offline browse/search of every Hugging Face record Pumas has kept:
//! detail observations (anonymous and token-seen) and the local catalog.
use super::{admission, invalid, parse_body, Observation, Visibility};
use crate::{
    model_library::{
        hf_cache::{LearnedFrom, RepoRow},
        types::HfSeenWith,
        HfSearchParams,
    },
    models::HuggingFaceModel,
    Result,
};
use std::collections::BTreeMap;

/// Offline query terms.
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

/// Every retained record is reused until the size bound evicts it, so a
/// listed record is always fresh and has no end time.
const FRESHNESS: &str = "fresh";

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
        self.with_store(move |store| {
            // Pick each repository's record first (anonymous detail, then
            // token detail, then its catalog row) and only then apply the
            // listing rules, so a record that is left out never falls back to
            // a lesser record of the same repository. Each record is projected
            // while it is read, so only the listing entry (not the response
            // body) is held per repository. A record's own error surfaces only
            // if it is the one chosen.
            type Projected = Result<Option<HuggingFaceModel>>;
            let mut details: BTreeMap<String, (HfSeenWith, Projected)> = BTreeMap::new();
            store.visit_details(|key, record| {
                let Some(observation) = admission::decode(key, record) else {
                    return;
                };
                let Some(repo) = observation.url.strip_prefix(&source_prefix) else {
                    return;
                };
                if observation.body.is_none() || observation.validated_at.is_none() {
                    return;
                }
                if details
                    .get(repo)
                    .is_none_or(|(kept, _)| *kept != HfSeenWith::Anonymous)
                {
                    let projected = detail_model(repo, &observation, &filter);
                    details.insert(repo.to_string(), (observation.seen_with(), projected));
                }
            })?;
            let mut found: BTreeMap<String, HuggingFaceModel> = BTreeMap::new();
            let mut chosen = std::collections::BTreeSet::new();
            for (repo, (_, projected)) in details {
                if let Some(model) = projected? {
                    found.insert(model.repo_id.clone(), model);
                }
                chosen.insert(repo);
            }
            for row in store.repo_rows()? {
                if chosen.contains(&row.details.repo_id) {
                    continue;
                }
                if let Some(model) = catalog_row_model(row, &source_prefix, &filter) {
                    found.insert(model.repo_id.clone(), model);
                }
            }
            Ok(found.into_values().skip(offset).take(limit).collect())
        })
        .await
        .unwrap_or_else(|| Ok(Vec::new()))
    }
}

/// Project a detail observation into the offline view, or `None` when it is
/// not listed: a disabled repository, unreadable visibility, or no match.
fn detail_model(
    repo: &str,
    observation: &Observation,
    filter: &Filter,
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
                "freshness": FRESHNESS,
                "fresh_until": null,
                "revision_observed": parsed.sha,
                "discovery_only": true,
                "visibility_observed": visibility.observed(),
            }),
        );
    // Conversion is shared; no tree hydration or inferred runtime grant.
    model.compatible_engines.clear();
    Ok(Some(model))
}

/// Project a catalog row into the offline view. What a row does not record
/// (its visibility or revision, on rows from earlier builds or known only by
/// their files) is reported as unknown or absent.
fn catalog_row_model(
    row: RepoRow,
    source_prefix: &str,
    filter: &Filter,
) -> Option<HuggingFaceModel> {
    super::validate_hf_repo_id(&row.details.repo_id).ok()?;
    let observed_at = row.details.cached_at;
    let seen_with = row.details.seen_with;
    let source = match row.learned_from {
        Some(LearnedFrom::Tree) => "hf-file-tree-cache",
        _ => "hf-search-cache",
    };
    let visibility = row.visibility.clone().unwrap_or_else(|| "unknown".into());
    if visibility == "disabled" {
        return None;
    }
    let revision = row.revision.clone();
    let tags = row.tags.join(" ");
    let mut model = row.into_model();
    if !filter.matches(&model, &tags) {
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
                "source": source,
                "source_url": format!("{source_prefix}{}", model.repo_id),
                "seen_with": seen_with_value(seen_with),
                "observed_at": observed_at,
                "freshness": FRESHNESS,
                "fresh_until": null,
                "revision_observed": revision,
                "discovery_only": true,
                "visibility_observed": visibility,
            }),
        );
    Some(model)
}
