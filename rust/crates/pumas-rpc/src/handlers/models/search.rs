//! Model search handlers.

use crate::contract::{
    CardMediaSettingsOutcome, GetRelatedModelsParams, HfCacheSettingsOutcome, HfModelSearchOutcome,
    RelatedModelsOutcome, SearchHfModelsParams, SetCardMediaSettingsParams,
    SetHfCacheSettingsParams, DEFAULT_RELATED_MODELS_LIMIT,
};
use crate::handlers::parse_params;
use crate::server::AppState;
use pumas_library::model_library::{HfSearchOptions, HfSearchParams};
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
    let search = HfSearchParams {
        query: params.query,
        kind: params.kind,
        limit: Some(limit),
        hydrate_limit: Some(params.hydrate_limit.unwrap_or(limit)),
        refresh: params.refresh.unwrap_or(false),
        ..Default::default()
    };
    let options = HfSearchOptions {
        local: params.local.unwrap_or_default(),
        session: params.session,
    };
    let outcome = match state.api.search_hf_models_answer(&search, &options).await {
        Ok(answer) => HfModelSearchOutcome::answered(answer, params.local.is_some()),
        Err(e) => HfModelSearchOutcome::failed(&e),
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

/// `get_card_media_settings`: how much card media each model may store.
pub async fn get_card_media_settings(state: &AppState) -> pumas_library::Result<Value> {
    let outcome = CardMediaSettingsOutcome::from_result(state.api.get_card_media_settings().await);
    Ok(serde_json::to_value(outcome)?)
}

/// `set_card_media_settings`: save the limits. Stored media stays.
pub async fn set_card_media_settings(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: SetCardMediaSettingsParams = parse_params("set_card_media_settings", params)?;
    let limits = pumas_library::model_library::CardMediaLimits {
        max_bytes: params.max_bytes,
        max_files: params.max_files,
    };
    let outcome =
        CardMediaSettingsOutcome::from_result(state.api.set_card_media_settings(limits).await);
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
    async fn card_media_settings_are_saved_and_read_back() {
        let root = tempfile::TempDir::new().unwrap();
        let state = build_test_app_state(root.path()).await;
        let read = get_card_media_settings(&state).await.unwrap();
        let defaults = json!({
            "max_bytes": 200_000_000, "max_files": 200,
            "default_max_bytes": 200_000_000, "default_max_files": 200,
        });
        assert_eq!(read, json!({"success": true, "settings": defaults}));
        let saved = set_card_media_settings(&state, &json!({"max_bytes": 0, "max_files": 5}))
            .await
            .unwrap();
        assert_eq!(saved["settings"]["max_bytes"], 0);
        assert_eq!(get_card_media_settings(&state).await.unwrap(), saved);
        assert!(set_card_media_settings(&state, &json!({"max_bytes": 5}))
            .await
            .is_err());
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
    async fn refresh_reaches_hugging_face_and_a_repeat_without_it_reuses_the_cache() {
        use std::sync::{Arc, Mutex};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let searches = Arc::new(Mutex::new(0_usize));
        let seen = searches.clone();
        let server = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(socket.read_u8().await.unwrap());
                }
                let line = String::from_utf8_lossy(&request).to_string();
                let body = if line.starts_with("GET /models?search=") {
                    *seen.lock().unwrap() += 1;
                    r#"[{"modelId":"acme/tiny","pipeline_tag":"text-generation"}]"#
                } else {
                    "{}"
                };
                let _ = socket
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            }
        });
        let root = tempfile::TempDir::new().unwrap();
        let api = crate::handlers::test_support::build_test_api_with_hf_fixture(
            root.path(),
            pumas_library::model_library::test_support::HfLoopbackFixture::parse(&origin).unwrap(),
        )
        .await;
        let state =
            crate::handlers::test_support::build_test_app_state_with_api(root.path(), api).await;
        let search = |refresh: Value| {
            let state = &state;
            async move {
                let mut params = json!({"query": "tiny", "limit": 5, "hydrate_limit": 0});
                if !refresh.is_null() {
                    params["refresh"] = refresh;
                }
                let found = search_hf_models(state, &params).await.unwrap();
                assert_eq!(found["success"], true, "{found}");
            }
        };
        search(Value::Null).await;
        assert_eq!(*searches.lock().unwrap(), 1);
        // Without refresh (or with a malformed one, ignored like the other
        // optionals) the cached search answers.
        search(Value::Null).await;
        search(json!("yes")).await;
        search(json!(false)).await;
        assert_eq!(*searches.lock().unwrap(), 1);
        search(json!(true)).await;
        assert_eq!(*searches.lock().unwrap(), 2);

        // Known models at once, without a request.
        let ask = |params: Value| {
            let state = &state;
            async move { search_hf_models(state, &params).await.unwrap() }
        };
        let known = ask(json!({"query": "acme", "hydrate_limit": 0, "local": "only"})).await;
        assert_eq!(known["success"], true);
        assert_eq!(known["answered_from"], "catalog");
        assert_eq!(known["models"][0]["repoId"], "acme/tiny");
        assert_eq!(known["models"][0]["cached"], true);
        assert!(known["models"][0]["observedAt"].is_string());
        assert!(known.get("notice").is_none() && known.get("superseded").is_none());
        assert_eq!(*searches.lock().unwrap(), 2);
        // Then the search itself, listing none twice.
        let live = ask(json!({"query": "acme", "hydrate_limit": 0, "local": "include"})).await;
        assert_eq!(live["answered_from"], "huggingface");
        assert_eq!(live["models"].as_array().unwrap().len(), 1);
        assert_eq!(*searches.lock().unwrap(), 3);
        let error = search_hf_models(&state, &json!({"query": "acme", "local": "maybe"}))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("maybe"), "{error}");

        // Hugging Face gone: known matches answer, with a notice. Nothing
        // known is a failure to a caller that asked for nothing local.
        server.abort();
        let offline = ask(json!({"query": "tin", "hydrate_limit": 0})).await;
        assert_eq!(offline["success"], true);
        assert_eq!(offline["answered_from"], "catalog");
        assert_eq!(offline["notice"]["code"], "offline");
        assert_eq!(offline["models"].as_array().unwrap().len(), 1);
        let nothing = ask(json!({"query": "zzz", "hydrate_limit": 0})).await;
        assert_eq!(nothing["success"], false);
        assert_eq!(nothing["error"], "Hugging Face could not be reached.");
        assert_eq!(nothing["notice"]["code"], "offline");
        let nothing = ask(json!({"query": "zzz", "hydrate_limit": 0, "local": "include"})).await;
        assert_eq!(nothing["success"], true);
        assert_eq!(nothing["notice"]["code"], "offline");
    }
}
