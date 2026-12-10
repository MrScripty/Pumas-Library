//! Ollama model management handlers.

use super::parse_params;
use crate::contract::{
    OllamaConnectionParams, OllamaCreateModelOutcome, OllamaCreateModelParams,
    OllamaModelNameParams, OllamaModelsOutcome, OllamaRunningModelsOutcome, SuccessOutcome,
};
use crate::server::AppState;
use pumas_library::models::{RuntimeEndpointUrl, RuntimeProfileId, RuntimeProviderId};
use serde::Deserialize;
use serde_json::{json, Value};

async fn get_primary_model_file(
    library: std::sync::Arc<pumas_library::ModelLibrary>,
    model_id: String,
) -> pumas_library::Result<Option<std::path::PathBuf>> {
    tokio::task::spawn_blocking(move || Ok(library.get_primary_model_file(&model_id)))
        .await
        .map_err(|err| {
            pumas_library::error::PumasError::Other(format!(
                "Failed to join primary model file lookup task: {}",
                err
            ))
        })?
}

pub async fn ollama_list_models(state: &AppState, params: &Value) -> pumas_library::Result<Value> {
    let command: OllamaConnectionParams = parse_params(
        "ollama_list_models",
        &crate::handlers::ignoring_malformed_optionals(
            "ollama_list_models",
            params,
            &[
                ("connection_url", crate::handlers::OptionalParam::Text),
                ("connectionUrl", crate::handlers::OptionalParam::Text),
            ],
        ),
    )?;
    let client = ollama_client_for_connection_url(state, command.connection_url.as_deref())?;
    let models = client.list_models().await?;
    Ok(serde_json::to_value(OllamaModelsOutcome::new(models))?)
}

#[derive(Debug, Deserialize)]
struct OllamaProfileParams {
    profile_id: Option<RuntimeProfileId>,
}

#[derive(Debug, Deserialize)]
struct OllamaProfileModelParams {
    model_name: String,
    model_id: Option<String>,
    profile_id: Option<RuntimeProfileId>,
}

#[derive(Debug, Deserialize)]
struct OllamaProfileCreateModelParams {
    model_id: String,
    model_name: Option<String>,
    profile_id: Option<RuntimeProfileId>,
}

async fn resolve_ollama_profile_endpoint(
    state: &AppState,
    profile_id: Option<RuntimeProfileId>,
) -> pumas_library::Result<pumas_library::models::RuntimeEndpointUrl> {
    state
        .api
        .resolve_runtime_profile_endpoint_for_operation(RuntimeProviderId::Ollama, profile_id)
        .await
}

fn legacy_ollama_endpoint(
    connection_url: Option<&str>,
) -> pumas_library::Result<Option<RuntimeEndpointUrl>> {
    connection_url
        .map(RuntimeEndpointUrl::parse)
        .transpose()
        .map_err(|message| pumas_library::error::PumasError::InvalidParams {
            message: format!("invalid legacy Ollama connection_url: {message}"),
        })
}

fn ollama_client_for_connection_url(
    state: &AppState,
    connection_url: Option<&str>,
) -> pumas_library::Result<pumas_app_manager::OllamaClient> {
    let endpoint = legacy_ollama_endpoint(connection_url)?;
    Ok(state
        .ollama_client_factory
        .client(endpoint.as_ref().map(RuntimeEndpointUrl::as_str)))
}

async fn resolve_ollama_operation_endpoint(
    state: &AppState,
    model_id: Option<&str>,
    profile_id: Option<RuntimeProfileId>,
) -> pumas_library::Result<pumas_library::models::RuntimeEndpointUrl> {
    match model_id {
        Some(model_id) if !model_id.trim().is_empty() => {
            state
                .api
                .resolve_model_runtime_profile_endpoint_for_operation(
                    RuntimeProviderId::Ollama,
                    model_id,
                    profile_id,
                )
                .await
        }
        _ => resolve_ollama_profile_endpoint(state, profile_id).await,
    }
}

async fn resolve_ollama_registration_endpoint(
    state: &AppState,
    model_id: &str,
    profile_id: Option<RuntimeProfileId>,
) -> pumas_library::Result<pumas_library::models::RuntimeEndpointUrl> {
    state
        .api
        .resolve_model_runtime_profile_endpoint_for_operation(
            RuntimeProviderId::Ollama,
            model_id,
            profile_id,
        )
        .await
}

pub async fn ollama_list_models_for_profile(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let command: OllamaProfileParams = parse_params("ollama_list_models_for_profile", params)?;
    let endpoint = resolve_ollama_profile_endpoint(state, command.profile_id).await?;
    let client = state.ollama_client_factory.client(Some(endpoint.as_str()));
    let models = client.list_models().await?;
    Ok(json!({
        "success": true,
        "models": models
    }))
}

pub async fn ollama_load_model_for_profile(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let command: OllamaProfileModelParams = parse_params("ollama_load_model_for_profile", params)?;
    let model_name = command.model_name.trim();
    if model_name.is_empty() {
        return Ok(json!({
            "success": false,
            "error": "model_name is required"
        }));
    }

    let endpoint =
        resolve_ollama_operation_endpoint(state, command.model_id.as_deref(), command.profile_id)
            .await?;
    let client = state.ollama_client_factory.client(Some(endpoint.as_str()));
    client.load_model(model_name).await?;

    Ok(json!({ "success": true }))
}

pub async fn ollama_unload_model_for_profile(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let command: OllamaProfileModelParams =
        parse_params("ollama_unload_model_for_profile", params)?;
    let model_name = command.model_name.trim();
    if model_name.is_empty() {
        return Ok(json!({
            "success": false,
            "error": "model_name is required"
        }));
    }

    let endpoint =
        resolve_ollama_operation_endpoint(state, command.model_id.as_deref(), command.profile_id)
            .await?;
    let client = state.ollama_client_factory.client(Some(endpoint.as_str()));
    client.unload_model(model_name).await?;

    Ok(json!({ "success": true }))
}

pub async fn ollama_delete_model_for_profile(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let command: OllamaProfileModelParams =
        parse_params("ollama_delete_model_for_profile", params)?;
    let model_name = command.model_name.trim();
    if model_name.is_empty() {
        return Ok(json!({
            "success": false,
            "error": "model_name is required"
        }));
    }

    let endpoint = resolve_ollama_profile_endpoint(state, command.profile_id).await?;
    let client = state.ollama_client_factory.client(Some(endpoint.as_str()));
    client.delete_model(model_name).await?;

    Ok(json!({ "success": true }))
}

pub async fn ollama_create_model_for_profile(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let command: OllamaProfileCreateModelParams =
        parse_params("ollama_create_model_for_profile", params)?;
    let endpoint =
        resolve_ollama_registration_endpoint(state, &command.model_id, command.profile_id).await?;
    let auto_load = state
        .api
        .model_runtime_route_auto_load(RuntimeProviderId::Ollama, &command.model_id)
        .await?
        .unwrap_or(true);
    create_ollama_model(
        state,
        command.model_id,
        command.model_name.as_deref(),
        Some(endpoint.as_str()),
        auto_load,
    )
    .await
}

pub async fn ollama_create_model(state: &AppState, params: &Value) -> pumas_library::Result<Value> {
    let command: OllamaCreateModelParams = parse_params(
        "ollama_create_model",
        &crate::handlers::ignoring_malformed_optionals(
            "ollama_create_model",
            params,
            &[
                ("connection_url", crate::handlers::OptionalParam::Text),
                ("connectionUrl", crate::handlers::OptionalParam::Text),
                ("model_name", crate::handlers::OptionalParam::Text),
                ("modelName", crate::handlers::OptionalParam::Text),
            ],
        ),
    )?;
    create_ollama_model(
        state,
        command.model_id,
        command.model_name.as_deref(),
        command.connection_url.as_deref(),
        true,
    )
    .await
}

async fn create_ollama_model(
    state: &AppState,
    model_id: String,
    model_name: Option<&str>,
    connection_url: Option<&str>,
    auto_load: bool,
) -> pumas_library::Result<Value> {
    // Resolve GGUF path from library
    let library = state.api.model_library().clone();
    let primary_file = get_primary_model_file(library.clone(), model_id.clone()).await?;
    let gguf_path = match primary_file {
        Some(path) => {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_lowercase())
                .unwrap_or_default();
            if ext != "gguf" {
                return Ok(serde_json::to_value(OllamaCreateModelOutcome::refused(
                    format!("Model file is not GGUF format (found .{ext})"),
                ))?);
            }
            path
        }
        None => {
            return Ok(serde_json::to_value(OllamaCreateModelOutcome::refused(
                format!("No model file found for '{model_id}'"),
            ))?);
        }
    };

    // Look up model record for name derivation and cached SHA256
    let model_record = library.get_model(&model_id).await?;

    let ollama_name = match model_name {
        Some(name) => name.to_string(),
        None => {
            let display = model_record
                .as_ref()
                .map(|r| r.cleaned_name.clone())
                .unwrap_or_else(|| {
                    model_id
                        .split('/')
                        .next_back()
                        .unwrap_or(&model_id)
                        .to_string()
                });
            pumas_app_manager::derive_ollama_name(&display)
        }
    };

    // Use cached SHA256 from library metadata if available
    let known_sha256 = model_record
        .as_ref()
        .and_then(|r| r.hashes.get("sha256"))
        .cloned();

    let client = ollama_client_for_connection_url(state, connection_url)?;
    client
        .create_model(&ollama_name, &gguf_path, known_sha256.as_deref())
        .await?;

    if auto_load {
        client.load_model(&ollama_name).await?;
    }

    Ok(serde_json::to_value(OllamaCreateModelOutcome::created(
        ollama_name,
    ))?)
}

pub async fn ollama_delete_model(state: &AppState, params: &Value) -> pumas_library::Result<Value> {
    let command: OllamaModelNameParams = parse_params(
        "ollama_delete_model",
        &crate::handlers::ignoring_malformed_optionals(
            "ollama_delete_model",
            params,
            &[
                ("connection_url", crate::handlers::OptionalParam::Text),
                ("connectionUrl", crate::handlers::OptionalParam::Text),
            ],
        ),
    )?;
    let client = ollama_client_for_connection_url(state, command.connection_url.as_deref())?;
    client.delete_model(&command.model_name).await?;
    Ok(serde_json::to_value(SuccessOutcome::new())?)
}

pub async fn ollama_load_model(state: &AppState, params: &Value) -> pumas_library::Result<Value> {
    let command: OllamaModelNameParams = parse_params(
        "ollama_load_model",
        &crate::handlers::ignoring_malformed_optionals(
            "ollama_load_model",
            params,
            &[
                ("connection_url", crate::handlers::OptionalParam::Text),
                ("connectionUrl", crate::handlers::OptionalParam::Text),
            ],
        ),
    )?;
    let client = ollama_client_for_connection_url(state, command.connection_url.as_deref())?;
    client.load_model(&command.model_name).await?;
    Ok(serde_json::to_value(SuccessOutcome::new())?)
}

pub async fn ollama_unload_model(state: &AppState, params: &Value) -> pumas_library::Result<Value> {
    let command: OllamaModelNameParams = parse_params(
        "ollama_unload_model",
        &crate::handlers::ignoring_malformed_optionals(
            "ollama_unload_model",
            params,
            &[
                ("connection_url", crate::handlers::OptionalParam::Text),
                ("connectionUrl", crate::handlers::OptionalParam::Text),
            ],
        ),
    )?;
    let client = ollama_client_for_connection_url(state, command.connection_url.as_deref())?;
    client.unload_model(&command.model_name).await?;
    Ok(serde_json::to_value(SuccessOutcome::new())?)
}

pub async fn ollama_list_running(state: &AppState, params: &Value) -> pumas_library::Result<Value> {
    let command: OllamaConnectionParams = parse_params(
        "ollama_list_running",
        &crate::handlers::ignoring_malformed_optionals(
            "ollama_list_running",
            params,
            &[
                ("connection_url", crate::handlers::OptionalParam::Text),
                ("connectionUrl", crate::handlers::OptionalParam::Text),
            ],
        ),
    )?;
    let client = ollama_client_for_connection_url(state, command.connection_url.as_deref())?;
    let models = client.list_running_models().await?;
    Ok(serde_json::to_value(OllamaRunningModelsOutcome::new(
        models,
    ))?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_connection_url_is_validated_at_rpc_boundary() {
        let err = match legacy_ollama_endpoint(Some("file:///tmp/ollama.sock")) {
            Ok(_) => panic!("legacy connection_url should reject unsupported schemes"),
            Err(err) => err,
        };

        match err {
            pumas_library::error::PumasError::InvalidParams { message } => {
                assert!(message.contains("invalid legacy Ollama connection_url"));
                assert!(message.contains("http or https"));
            }
            other => panic!("expected InvalidParams, got {other:?}"),
        }
    }
}
