//! Model search handlers.

use crate::contract::SearchHfModelsParams;
use crate::handlers::{get_i64_param, parse_params, require_str_param};
use crate::server::AppState;
use serde_json::{json, Value};

/// Results returned when a search names no `limit`.
const DEFAULT_HF_SEARCH_LIMIT: usize = 25;

pub async fn search_hf_models(state: &AppState, params: &Value) -> pumas_library::Result<Value> {
    let params: SearchHfModelsParams = parse_params("search_hf_models", params)?;
    let limit = params.limit.unwrap_or(DEFAULT_HF_SEARCH_LIMIT);
    let hydrate_limit = params.hydrate_limit.unwrap_or(limit);

    let outcome = match state
        .api
        .search_hf_models_with_hydration(
            &params.query,
            params.kind.as_deref(),
            limit,
            hydrate_limit,
        )
        .await
    {
        Ok(models) => crate::contract::HfModelSearchOutcome::found(models),
        Err(e) => crate::contract::HfModelSearchOutcome::failed(&e),
    };
    Ok(serde_json::to_value(outcome)?)
}

pub async fn get_related_models(state: &AppState, params: &Value) -> pumas_library::Result<Value> {
    let model_id = require_str_param(params, "model_id", "modelId")?;
    let limit = get_i64_param(params, "limit", "limit").unwrap_or(25) as usize;
    let hydrate_limit = limit.min(6);
    // Use the model's name to search for related models on HuggingFace
    let models = match state.api.get_model(&model_id).await {
        Ok(Some(model)) => state
            .api
            .search_hf_models_with_hydration(&model.official_name, None, limit, hydrate_limit)
            .await
            .unwrap_or_default(),
        _ => vec![],
    };
    Ok(json!({
        "success": true,
        "models": models
    }))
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
