//! Model search handlers.

use crate::contract::{GetRelatedModelsParams, RelatedModelsOutcome, DEFAULT_RELATED_MODELS_LIMIT};
use crate::handlers::{get_i64_param, get_str_param, parse_params, require_str_param};
use crate::server::AppState;
use serde_json::Value;

pub async fn search_hf_models(state: &AppState, params: &Value) -> pumas_library::Result<Value> {
    let query = require_str_param(params, "query", "query")?;
    let kind = get_str_param(params, "kind", "kind");
    let limit = get_i64_param(params, "limit", "limit").unwrap_or(25) as usize;
    let hydrate_limit = get_i64_param(params, "hydrate_limit", "hydrateLimit")
        .map(|value| value.max(0) as usize)
        .unwrap_or(limit);

    let outcome = match state
        .api
        .search_hf_models_with_hydration(&query, kind, limit, hydrate_limit)
        .await
    {
        Ok(models) => crate::contract::HfModelSearchOutcome::found(models),
        Err(e) => crate::contract::HfModelSearchOutcome::failed(&e),
    };
    Ok(serde_json::to_value(outcome)?)
}

pub async fn get_related_models(state: &AppState, params: &Value) -> pumas_library::Result<Value> {
    let params: GetRelatedModelsParams = parse_params("get_related_models", params)?;
    let limit = params.limit.unwrap_or(DEFAULT_RELATED_MODELS_LIMIT);
    let hydrate_limit = limit.min(6);
    // Use the model's name to search for related models on HuggingFace
    let models = match state.api.get_model(&params.model_id).await {
        Ok(Some(model)) => state
            .api
            .search_hf_models_with_hydration(&model.official_name, None, limit, hydrate_limit)
            .await
            .unwrap_or_default(),
        _ => vec![],
    };
    Ok(serde_json::to_value(RelatedModelsOutcome::new(models))?)
}

pub async fn get_hf_download_details(
    state: &AppState,
    repo_id: &str,
    quants: &[String],
) -> pumas_library::Result<crate::contract::HfDownloadDetailsOutcome> {
    match state.api.get_hf_download_details(repo_id, quants).await {
        Ok(details) => crate::contract::HfDownloadDetailsOutcome::found(repo_id, details),
        Err(e) => Ok(crate::contract::HfDownloadDetailsOutcome::failed(&e)),
    }
}

pub async fn search_models_fts(
    state: &AppState,
    query: &str,
    limit: usize,
    offset: usize,
) -> pumas_library::Result<crate::contract::CatalogSearchOutcome> {
    let search = state.api.search_models(query, limit, offset).await?;
    let root = state.api.launcher_root().join("shared-resources/models");
    state.catalog_projection.search(search, root).await
}
