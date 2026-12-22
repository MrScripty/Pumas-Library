//! Model search handlers.

use crate::contract::{
    GetRelatedModelsParams, HfCacheSettingsOutcome, RelatedModelsOutcome, SearchHfModelsParams,
    SetHfCacheSettingsParams, DEFAULT_RELATED_MODELS_LIMIT,
};
use crate::handlers::parse_params;
use crate::server::AppState;
use serde_json::Value;

/// Results returned when a search names no `limit`.
const DEFAULT_HF_SEARCH_LIMIT: usize = 25;

pub async fn search_hf_models(state: &AppState, params: &Value) -> pumas_library::Result<Value> {
    let params: SearchHfModelsParams = parse_params(
        "search_hf_models",
        &crate::handlers::ignoring_malformed_optionals(
            "search_hf_models",
            params,
            &[
                ("kind", crate::handlers::OptionalParam::Text),
                ("limit", crate::handlers::OptionalParam::Count),
                ("hydrate_limit", crate::handlers::OptionalParam::Count),
                ("hydrateLimit", crate::handlers::OptionalParam::Count),
                ("refresh", crate::handlers::OptionalParam::Bool),
            ],
        ),
    )?;
    let limit = params.limit.unwrap_or(DEFAULT_HF_SEARCH_LIMIT);
    let hydrate_limit = params.hydrate_limit.unwrap_or(limit);

    let outcome = match state
        .api
        .search_hf_models_with_options(
            &params.query,
            params.kind.as_deref(),
            limit,
            hydrate_limit,
            params.refresh.unwrap_or(false),
        )
        .await
    {
        Ok(models) => crate::contract::HfModelSearchOutcome::found(models),
        Err(e) => crate::contract::HfModelSearchOutcome::failed(&e),
    };
    Ok(serde_json::to_value(outcome)?)
}

/// `get_hf_cache_settings`: the size bound over the Hugging Face caches and
/// what each store holds.
pub async fn get_hf_cache_settings(state: &AppState) -> pumas_library::Result<Value> {
    let outcome = HfCacheSettingsOutcome::from_result(state.api.get_hf_cache_bound().await);
    Ok(serde_json::to_value(outcome)?)
}

/// `set_hf_cache_settings`: save the bound and evict the oldest records at
/// once until the caches fit it.
pub async fn set_hf_cache_settings(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: SetHfCacheSettingsParams = parse_params("set_hf_cache_settings", params)?;
    let outcome = HfCacheSettingsOutcome::from_result(
        state.api.set_hf_cache_max_bytes(params.max_bytes).await,
    );
    Ok(serde_json::to_value(outcome)?)
}

pub async fn get_related_models(state: &AppState, params: &Value) -> pumas_library::Result<Value> {
    let params: GetRelatedModelsParams = parse_params(
        "get_related_models",
        &crate::handlers::ignoring_malformed_optionals(
            "get_related_models",
            params,
            &[("limit", crate::handlers::OptionalParam::Count)],
        ),
    )?;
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
