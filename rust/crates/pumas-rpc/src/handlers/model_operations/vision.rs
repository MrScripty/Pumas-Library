//! Read-only readiness of a provider session for non-text input (images, audio). This is backend declaration checking, not model-byte or semantic
//! attestation.
use super::super::openai_gateway;
use super::types::Modality;
use crate::server::AppState;
use pumas_library::models::{RuntimeProviderId, RuntimeProviderMode, ServedModelStatus};

pub(in crate::handlers) async fn supported_profile(
    state: &AppState,
    served: &ServedModelStatus,
) -> bool {
    supported_mode(state, served).await.is_some()
}

/// The enabled llama.cpp profile's mode. Router and dedicated sessions both
/// load the projector and both report its modalities per model, so either
/// serves non-text input.
async fn supported_mode(
    state: &AppState,
    served: &ServedModelStatus,
) -> Option<RuntimeProviderMode> {
    if !matches!(
        served.provider,
        RuntimeProviderId::LlamaCpp | RuntimeProviderId::Basalt
    ) {
        return None;
    }
    let snapshot = state.api.get_runtime_profiles_snapshot().await.ok()?;
    snapshot
        .snapshot
        .profiles
        .iter()
        .find(|profile| {
            profile.profile_id == served.profile_id
                && profile.provider == served.provider
                && matches!(
                    (profile.provider, profile.provider_mode),
                    (
                        RuntimeProviderId::LlamaCpp,
                        RuntimeProviderMode::LlamaCppDedicated
                            | RuntimeProviderMode::LlamaCppRouter
                    ) | (RuntimeProviderId::Basalt, RuntimeProviderMode::BasaltServe)
                )
                && profile.enabled
        })
        .map(|profile| profile.provider_mode)
}

/// The selected llama.cpp session is current and can speak now: the model
/// declares audio output and its loaded session lists voices.
pub(in crate::handlers) async fn speech_ready(
    state: &AppState,
    served: &ServedModelStatus,
) -> bool {
    let current = || async {
        let mode = supported_mode(state, served).await?;
        openai_gateway::generation_session_stop(state, served)
            .await
            .ok()
            .map(|_| mode)
    };
    let Some(mode) = current().await else {
        return false;
    };
    let observation = super::runtime_modalities::observe(
        state,
        served,
        super::runtime_modalities::Hints {
            media_task: true,
            projector: true,
            ..Default::default()
        },
    )
    .await;
    observation.speech_live && current().await == Some(mode)
}

/// The selected llama.cpp session is current and reports every non-text
/// input in `media` ready now.
pub(in crate::handlers) async fn media_ready(
    state: &AppState,
    served: &ServedModelStatus,
    media: &[Modality],
) -> bool {
    let current = || async {
        let mode = supported_mode(state, served).await?;
        openai_gateway::generation_session_stop(state, served)
            .await
            .ok()
            .map(|_| mode)
    };
    let Some(mode) = current().await else {
        return false;
    };
    let observation = super::runtime_modalities::observe(
        state,
        served,
        super::runtime_modalities::Hints {
            // The request carries non-text input, so the session is asked.
            media_task: !media.is_empty(),
            ..Default::default()
        },
    )
    .await;
    // Profile changes and session replacement are checked again after the
    // probe, which can await a slow response; a mode change makes the
    // observation stale.
    media.iter().all(|modality| observation.live(*modality)) && current().await == Some(mode)
}
