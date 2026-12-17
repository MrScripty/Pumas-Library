//! Plugin system handlers, resolved through the plugin registry (ADR 0014).

use super::plugin_target::{resolve_plugin_target, PluginTarget};
use super::{parse_params, require_str_param, validate_non_empty};
use crate::server::AppState;
use pumas_app_manager::PluginApiProxy;
use pumas_library::plugins::PluginManifest;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;

#[derive(Debug, Deserialize)]
struct CallPluginEndpointParams {
    #[serde(alias = "appId")]
    app_id: String,
    #[serde(alias = "endpointName")]
    endpoint_name: String,
    #[serde(default)]
    params: HashMap<String, String>,
}

/// Why `app_id` resolves to no plugin: the registry's reason when it refused
/// that plugin's manifest, else not found.
fn plugin_not_found(state: &AppState, app_id: &str) -> String {
    match state.plugin_registry.unavailable_reason(app_id) {
        Some(reason) => format!("Plugin {app_id} is unavailable: {reason}"),
        None => format!("Plugin not found: {app_id}"),
    }
}

pub async fn get_plugins(state: &AppState, _params: &Value) -> pumas_library::Result<Value> {
    let plugins = state.plugin_registry.enabled_plugin_configs();
    Ok(serde_json::to_value(crate::contract::PluginsOutcome::new(
        plugins,
    ))?)
}

/// `get_connectors`: each connector plugin's descriptor (ADR 0017).
pub async fn get_connectors(state: &AppState, _params: &Value) -> pumas_library::Result<Value> {
    let supervisor = state.connectors.get();
    Ok(serde_json::to_value(
        crate::contract::ConnectorsOutcome::with_status(&state.plugin_registry, |id| {
            supervisor.and_then(|supervisor| supervisor.status(id))
        }),
    )?)
}

pub async fn get_plugin(state: &AppState, params: &Value) -> pumas_library::Result<Value> {
    let app_id = require_str_param(params, "app_id", "appId")?;
    match state.plugin_registry.plugin_config(&app_id) {
        Some(config) => Ok(json!({
            "success": true,
            "plugin": serde_json::to_value(config)?
        })),
        None => Ok(json!({
            "success": false,
            "error": plugin_not_found(state, &app_id)
        })),
    }
}

/// The running runtime a plugin RPC reaches, or why there is none.
async fn plugin_target(
    state: &AppState,
    plugin: &PluginManifest,
) -> pumas_library::Result<Result<PluginTarget, String>> {
    let snapshot = state.api.get_runtime_profiles_snapshot().await?.snapshot;
    let mut observe_error = None;
    let target = resolve_plugin_target(
        plugin.display_name(),
        &plugin.provider_id(),
        &snapshot.profiles,
        snapshot.default_profile_id.as_ref(),
        |profile| match state.api.observe_owned_runtime_profile(profile) {
            Ok(observation) => observation,
            Err(error) => {
                observe_error.get_or_insert(error);
                None
            }
        },
    );
    match observe_error {
        Some(error) => Err(error),
        None => Ok(target),
    }
}

pub async fn check_plugin_health(state: &AppState, params: &Value) -> pumas_library::Result<Value> {
    let app_id = require_str_param(params, "app_id", "appId")?;
    // `get` resolves inference backends only, which all have a `PluginConfig`.
    let Some((plugin, config)) = state
        .plugin_registry
        .get(&app_id)
        .and_then(|plugin| Some((plugin, plugin.plugin_config()?)))
    else {
        return Ok(json!({
            "success": false,
            "error": plugin_not_found(state, &app_id),
            "healthy": false
        }));
    };
    let Some(connection) = &config.connection else {
        return Ok(json!({
            "success": true,
            "healthy": false,
            "reason": format!("{} has no health endpoint", plugin.display_name())
        }));
    };
    let target = match plugin_target(state, plugin).await? {
        Ok(target) => target,
        Err(reason) => {
            return Ok(json!({
                "success": true,
                "healthy": false,
                "reason": reason
            }))
        }
    };
    let health_endpoint = connection.health_endpoint.as_deref().unwrap_or("/health");
    let url = format!("{}{}", target.base_url, health_endpoint);
    // Plugin health is always a loopback probe; never proxy it.
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(3))
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap_or_default();
    let (healthy, reason) = match client.get(&url).send().await {
        Ok(response) if response.status().is_success() => (true, None),
        Ok(response) => (
            false,
            Some(format!(
                "{} profile {} answered {} at {health_endpoint}",
                plugin.display_name(),
                target.profile_id.as_str(),
                response.status()
            )),
        ),
        Err(error) => (
            false,
            Some(format!(
                "{} profile {} did not answer at {}: {error}",
                plugin.display_name(),
                target.profile_id.as_str(),
                target.base_url
            )),
        ),
    };
    let mut result = json!({
        "success": true,
        "healthy": healthy,
        "profileId": target.profile_id.as_str()
    });
    if let Some(reason) = reason {
        result["reason"] = json!(reason);
    }
    Ok(result)
}

pub async fn call_plugin_endpoint(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let command: CallPluginEndpointParams = parse_params("call_plugin_endpoint", params)?;
    let app_id = validate_non_empty(command.app_id, "app_id")?;
    let endpoint_name = validate_non_empty(command.endpoint_name, "endpoint_name")?;
    // `get` resolves inference backends only, which all have a `PluginConfig`.
    let Some((plugin, config)) = state
        .plugin_registry
        .get(&app_id)
        .and_then(|plugin| Some((plugin, plugin.plugin_config()?)))
    else {
        return Ok(json!({
            "success": false,
            "error": plugin_not_found(state, &app_id)
        }));
    };
    // Endpoint names and request templates come from `legacy.api`.
    if !config.api.contains_key(&endpoint_name) {
        return Ok(json!({
            "success": false,
            "error": format!("Endpoint '{}' not found for app '{}'", endpoint_name, app_id)
        }));
    }
    let target = match plugin_target(state, plugin).await? {
        Ok(target) => target,
        Err(reason) => return Ok(json!({"success": false, "error": reason})),
    };
    let proxy = PluginApiProxy::client()?;
    match proxy
        .call_endpoint_at(&config, &target.base_url, &endpoint_name, command.params)
        .await
    {
        Ok(data) => Ok(json!({
            "success": true,
            "data": data
        })),
        Err(error) => Ok(json!({
            "success": false,
            "error": crate::contract::PublicError::from(&error).message
        })),
    }
}
