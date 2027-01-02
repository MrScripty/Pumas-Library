//! What an install that used local Ollama is told and offered after the
//! upgrade that removed it.

use super::{get_version_manager, parse_params};
use crate::contract::{
    AcceptLocalOllamaProposalParams, LocalOllamaRemovalOutcome, LocalOllamaVersionsRemovedOutcome,
    NoParams, RemoveLocalOllamaVersionsParams, SuccessOutcome,
};
use crate::server::AppState;
use pumas_library::PumasError;
use serde_json::Value;

pub async fn get_local_ollama_removal(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let _: NoParams = parse_params("get_local_ollama_removal", params)?;
    let llama_cpp_installed = match get_version_manager(state, "llama-cpp").await {
        Some(manager) => !manager.get_installed_versions().await?.is_empty(),
        None => false,
    };
    Ok(serde_json::to_value(LocalOllamaRemovalOutcome::new(
        state.api.local_ollama_removal(llama_cpp_installed).await?,
    ))?)
}

pub async fn accept_local_ollama_proposal(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let command: AcceptLocalOllamaProposalParams =
        parse_params("accept_local_ollama_proposal", params)?;
    Ok(serde_json::to_value(
        state
            .api
            .accept_local_ollama_proposal(&command.model_id)
            .await?,
    )?)
}

pub async fn acknowledge_local_ollama_removal(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let _: NoParams = parse_params("acknowledge_local_ollama_removal", params)?;
    state.api.acknowledge_local_ollama_removal().await?;
    Ok(serde_json::to_value(SuccessOutcome::new())?)
}

pub async fn remove_local_ollama_versions(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let command: RemoveLocalOllamaVersionsParams =
        parse_params("remove_local_ollama_versions", params)?;
    if !command.confirm {
        return Err(PumasError::InvalidParams {
            message: "Removing the Ollama versions Pumas installed deletes files; send \
                      `confirm: true` once the person has agreed"
                .into(),
        });
    }
    Ok(serde_json::to_value(
        LocalOllamaVersionsRemovedOutcome::new(state.api.remove_local_ollama_versions().await?),
    )?)
}
