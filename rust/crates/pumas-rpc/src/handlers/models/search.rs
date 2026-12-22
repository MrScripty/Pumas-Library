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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::test_support::{build_test_app_state, build_test_app_state_with_hf};
    use serde_json::json;

    #[tokio::test]
    async fn hf_cache_settings_project_the_backend_bound_and_its_refusals() {
        let root = tempfile::TempDir::new().unwrap();
        let state = build_test_app_state_with_hf(root.path()).await;
        let read = get_hf_cache_settings(&state).await.unwrap();
        assert_eq!(read["success"], true);
        assert_eq!(read["settings"]["max_bytes"], 2_000_000_000_u64);
        assert_eq!(read["settings"]["default_max_bytes"], 2_000_000_000_u64);
        assert_eq!(read["settings"]["max_bytes_settable"], true);
        assert!(read["settings"]
            .get("max_bytes_unsettable_reason")
            .is_none());

        let refused = set_hf_cache_settings(&state, &json!({"max_bytes": 0}))
            .await
            .unwrap();
        assert_eq!(refused["success"], false);
        assert!(refused["error"]
            .as_str()
            .unwrap()
            .contains("at least 1 byte"));

        let saved = set_hf_cache_settings(&state, &json!({"max_bytes": 1_000_000}))
            .await
            .unwrap();
        assert_eq!(saved["success"], true);
        assert_eq!(saved["settings"]["max_bytes"], 1_000_000);
        assert_eq!(saved["settings"]["evicted_records"], 0);
        let read = get_hf_cache_settings(&state).await.unwrap();
        assert_eq!(read["settings"]["max_bytes"], 1_000_000);

        // Unknown fields are refused, not ignored.
        assert!(
            set_hf_cache_settings(&state, &json!({"max_bytes": 5, "max_records": 5}))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn hf_cache_settings_without_an_hf_client_fail_with_a_reason() {
        let root = tempfile::TempDir::new().unwrap();
        let state = build_test_app_state(root.path()).await;
        let read = get_hf_cache_settings(&state).await.unwrap();
        assert_eq!(read["success"], false);
        assert!(!read["error"].as_str().unwrap().is_empty());
        let set = set_hf_cache_settings(&state, &json!({"max_bytes": 5}))
            .await
            .unwrap();
        assert_eq!(set["success"], false);
        assert!(!set["error"].as_str().unwrap().is_empty());
    }

    #[tokio::test]
    async fn search_takes_refresh_and_ignores_a_malformed_one() {
        let root = tempfile::TempDir::new().unwrap();
        let state = build_test_app_state_with_hf(root.path()).await;
        // The offline view sends nothing upstream, so either form answers
        // locally; a malformed optional is ignored as for the others.
        for refresh in [json!(true), json!("yes")] {
            let found = search_hf_models(
                &state,
                &json!({"query": "cache:", "limit": 5, "refresh": refresh}),
            )
            .await
            .unwrap();
            assert_eq!(found["success"], true, "{found}");
        }
    }
}
