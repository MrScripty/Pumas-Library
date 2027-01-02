//! Release metadata, sizing, and cache handlers.

use crate::contract::{
    CalculateReleaseSizeParams, GetAvailableVersionsParams, RuntimeAppParams, RuntimeVersionParams,
};
use crate::handlers::{get_i64_param, get_version_manager, parse_params, require_str_param};
use crate::server::AppState;
use serde_json::{json, Value};
use tracing::warn;

/// v1 read `force_refresh` leniently: a wrong type or `null` meant false.
fn available_versions_params(params: &Value) -> pumas_library::Result<GetAvailableVersionsParams> {
    parse_params(
        "get_available_versions",
        &crate::handlers::ignoring_malformed_optionals(
            "get_available_versions",
            params,
            &[
                ("force_refresh", crate::handlers::OptionalParam::Bool),
                ("forceRefresh", crate::handlers::OptionalParam::Bool),
            ],
        ),
    )
}

/// v1 read `archive_size` (default 0) and `requirements` leniently.
fn release_size_params(params: &Value) -> pumas_library::Result<CalculateReleaseSizeParams> {
    parse_params(
        "calculate_release_size",
        &crate::handlers::ignoring_malformed_optionals(
            "calculate_release_size",
            params,
            &[
                ("archive_size", crate::handlers::OptionalParam::Count),
                ("archiveSize", crate::handlers::OptionalParam::Count),
                ("requirements", crate::handlers::OptionalParam::TextList),
            ],
        ),
    )
}

pub async fn get_available_versions(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<crate::contract::AvailableVersionsOutcome> {
    let GetAvailableVersionsParams {
        app_id: app_id_str,
        force_refresh,
    } = available_versions_params(params)?;

    if let Some(vm) = get_version_manager(state, app_id_str).await {
        // Handle rate limit errors specially to return structured response
        match vm.get_release_listing(force_refresh).await {
            Ok(listing) => {
                // The backend decides which releases are offered, and
                // whether a newer one than those installed is out.
                let installed = vm.get_installed_versions().await.unwrap_or_else(|error| {
                    warn!(
                        "Could not read the installed versions to compare releases with: {error}"
                    );
                    Vec::new()
                });
                let versions =
                    pumas_library::models::version_release_listing(listing.releases, &installed);
                crate::contract::AvailableVersionsOutcome::listing(
                    versions,
                    listing.refresh_failure,
                    listing.refresh_pending,
                )
            }
            Err(pumas_library::PumasError::RateLimited {
                service,
                retry_after_secs,
            }) => {
                warn!("Rate limited by {} when fetching versions", service);
                crate::contract::AvailableVersionsOutcome::rate_limited(retry_after_secs)
            }
            Err(e) => Err(e),
        }
    } else {
        crate::contract::AvailableVersionsOutcome::available(vec![])
    }
}

pub async fn get_version_status(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<crate::contract::VersionStatusOutcome> {
    use crate::contract::{
        RuntimeVersionDependencies, RuntimeVersionEntry, RuntimeVersionStatus, VersionStatusOutcome,
    };

    let app_id_str = parse_params::<RuntimeAppParams>("get_version_status", params)?.app_id;
    let Some(vm) = get_version_manager(state, app_id_str).await else {
        return VersionStatusOutcome::new(RuntimeVersionStatus::default());
    };
    let active = vm.get_active_version().await?;
    let default = vm.get_default_version().await?;
    let installed = vm.get_installed_versions().await?;
    let mut versions = std::collections::BTreeMap::new();
    for tag in &installed {
        // Preserve the existing empty dependency lists when a check fails.
        let deps = vm.check_dependencies(tag).await.ok().unwrap_or_default();
        versions.insert(
            tag.clone(),
            RuntimeVersionEntry {
                is_active: active.as_ref() == Some(tag),
                dependencies: RuntimeVersionDependencies {
                    installed: deps.installed,
                    missing: deps.missing,
                },
            },
        );
    }
    VersionStatusOutcome::new(RuntimeVersionStatus {
        installed_count: installed.len(),
        active_version: active,
        default_version: default,
        versions,
    })
}

pub async fn get_version_info(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<crate::contract::VersionInfoOutcome> {
    let RuntimeVersionParams {
        app_id: app_id_str,
        tag,
    } = parse_params("get_version_info", params)?;
    if let Some(vm) = get_version_manager(state, app_id_str).await {
        let installed = vm.get_installed_versions().await?;
        let is_installed = installed.contains(&tag);
        Ok(crate::contract::VersionInfoOutcome::new(tag, is_installed))
    } else {
        Ok(crate::contract::VersionInfoOutcome::new(tag, false))
    }
}

pub async fn get_release_size_info(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let tag = require_str_param(params, "tag", "tag")?;
    let archive_size = get_i64_param(params, "archive_size", "archiveSize").unwrap_or(0) as u64;

    // Calculate release size using size_calculator from state
    let mut calc = state.size_calculator.lock().await;
    let result = calc
        .calculate_release_size(&tag, archive_size, None)
        .await?;
    Ok(serde_json::to_value(result)?)
}

pub async fn get_release_size_breakdown(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let tag = require_str_param(params, "tag", "tag")?;

    // Get cached size breakdown
    let calc = state.size_calculator.lock().await;
    if let Some(breakdown) = calc.get_size_breakdown(&tag) {
        Ok(serde_json::to_value(breakdown)?)
    } else {
        Ok(json!({
            "tag": tag,
            "error": "No cached size data available"
        }))
    }
}

pub async fn calculate_release_size(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let CalculateReleaseSizeParams {
        tag,
        archive_size,
        requirements,
    } = release_size_params(params)?;
    let mut calc = state.size_calculator.lock().await;
    let result = calc
        .calculate_release_size(&tag, archive_size, requirements.as_deref())
        .await?;
    Ok(serde_json::to_value(result)?)
}

pub async fn calculate_all_release_sizes(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    // Get all available versions and calculate sizes
    let app_id_str = require_str_param(params, "app_id", "appId")?;
    let versions = if let Some(vm) = get_version_manager(state, app_id_str).await {
        let releases = vm.get_available_releases(false).await?;
        releases
            .into_iter()
            .map(pumas_library::models::VersionReleaseInfo::from)
            .collect::<Vec<_>>()
    } else {
        vec![]
    };

    let mut results = serde_json::Map::new();
    let mut calc = state.size_calculator.lock().await;

    for version in versions.iter().take(20) {
        // Limit to avoid too many calculations
        let archive_size = version.archive_size.unwrap_or(0);
        if let Ok(size_info) = calc
            .calculate_release_size(&version.tag_name, archive_size, None)
            .await
        {
            if let Ok(value) = serde_json::to_value(&size_info) {
                results.insert(version.tag_name.clone(), value);
            }
        }
    }

    Ok(json!(results))
}

pub async fn has_background_fetch_completed(
    state: &AppState,
    _params: &Value,
) -> pumas_library::Result<Value> {
    let completed = state.api.has_background_fetch_completed().await;
    Ok(serde_json::to_value(completed)?)
}

pub async fn reset_background_fetch_flag(
    state: &AppState,
    _params: &Value,
) -> pumas_library::Result<Value> {
    state.api.reset_background_fetch_flag().await;
    Ok(json!(true))
}

pub async fn get_github_cache_status(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<crate::contract::GithubCacheStatusOutcome> {
    let app_id_str = parse_params::<RuntimeAppParams>("get_github_cache_status", params)?.app_id;
    // Return cache status in format expected by frontend
    if let Some(vm) = get_version_manager(state, app_id_str).await {
        let cache_status = vm.get_github_cache_status().await;
        crate::contract::GithubCacheStatusOutcome::snapshot(cache_status)
    } else {
        Ok(crate::contract::GithubCacheStatusOutcome::no_manager())
    }
}

#[cfg(test)]
mod tests {
    use super::{available_versions_params, release_size_params};
    use crate::contract::RuntimeAppParams;
    use crate::handlers::parse_params;
    use serde_json::json;

    /// Inputs v1 accepted stay accepted (additive-only rule): `null`, a wrong
    /// type, and both spellings of one field (the snake_case key wins).
    #[test]
    fn version_requests_keep_v1_leniency() {
        for params in [
            json!({"app_id": "llama-cpp", "force_refresh": null}),
            json!({"app_id": "llama-cpp", "forceRefresh": "yes"}),
            json!({"app_id": "llama-cpp", "appId": "torch", "force_refresh": false, "forceRefresh": true}),
        ] {
            let decoded = available_versions_params(&params).unwrap();
            assert_eq!(decoded.app_id, "llama-cpp", "{params}");
            assert!(!decoded.force_refresh, "{params}");
        }
        let both = json!({"app_id": "llama-cpp", "appId": "torch", "force_refresh": true, "forceRefresh": false});
        assert!(available_versions_params(&both).unwrap().force_refresh);

        for params in [
            json!({"tag": "v1", "archive_size": null, "requirements": null}),
            json!({"tag": "v1", "archive_size": -4, "requirements": "torch"}),
            json!({"tag": "v1", "archiveSize": "big", "requirements": ["torch", 2]}),
        ] {
            let decoded = release_size_params(&params).unwrap();
            assert_eq!(decoded.archive_size, 0, "{params}");
            assert_eq!(decoded.requirements, None, "{params}");
        }
        let both =
            json!({"tag": "v1", "archive_size": 7, "archiveSize": 9, "requirements": ["torch"]});
        let decoded = release_size_params(&both).unwrap();
        assert_eq!(decoded.archive_size, 7);
        assert_eq!(
            decoded.requirements.as_deref(),
            Some(&["torch".to_string()][..])
        );

        let app: RuntimeAppParams = parse_params(
            "get_installed_versions",
            &json!({"app_id": "llama-cpp", "appId": "torch"}),
        )
        .unwrap();
        assert_eq!(app.app_id, "llama-cpp");
        // A required field is still required.
        assert!(available_versions_params(&json!({"force_refresh": true})).is_err());
    }
}
