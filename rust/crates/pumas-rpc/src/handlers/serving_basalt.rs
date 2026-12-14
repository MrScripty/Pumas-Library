//! Managed Basalt serving and model readiness.

use std::time::Duration;

use pumas_library::{
    models::{
        ModelServeErrorCode, RuntimeDeviceSettings, RuntimeLifecycleState, RuntimeProviderId,
        ServeModelRequest, ServeModelResponse, ServedModelLoadState, ServedModelStatus,
    },
    runtime_profiles::{OwnedRuntimeProfileObservation, RuntimeProfileLaunchOverrides},
    serving::ServingLoadOperation,
};
use serde::Deserialize;
use serde_json::Value;

use super::serving::{
    decorate_serving_snapshot, effective_gateway_alias_from_config, non_critical_failure_response,
    serving_error,
};
use crate::{provider_clients::read_bounded, server::AppState};

#[derive(Deserialize)]
pub(super) struct BasaltHealth {
    service: String,
    status: String,
    model: String,
    loaded: bool,
    pub(super) max_context: u32,
    pub(super) images: bool,
}

impl BasaltHealth {
    fn matches_model(&self, model: &str) -> bool {
        self.service == "basalt" && self.status == "ok" && self.model == model
    }
}

pub(super) async fn read_health(
    state: &AppState,
    owned: &OwnedRuntimeProfileObservation,
) -> Option<BasaltHealth> {
    let url = format!(
        "{}/health",
        owned.endpoint_url.as_str().trim_end_matches('/')
    );
    let response = state
        .gateway_http_client
        .for_url(&url)
        .get(&url)
        .timeout(Duration::from_secs(2))
        .send()
        .await
        .ok()?;
    if response.status() != reqwest::StatusCode::OK
        || !response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|mime| mime.to_str().ok())
            .and_then(|mime| mime.split(';').next())
            .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
    {
        return None;
    }
    let bytes = read_bounded(response, 16 * 1024).await.ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub(super) async fn serve_basalt_model(
    state: &AppState,
    request: ServeModelRequest,
    operation: &ServingLoadOperation,
) -> pumas_library::Result<Value> {
    let profile = &request.config.profile_id;
    let refusal = |code, message: String| serving_error(code, message, &request);
    let Some(manager) = super::get_version_manager(state, "basalt").await else {
        return non_critical_failure_response(
            state,
            refusal(
                ModelServeErrorCode::MissingRuntime,
                "Basalt version manager is unavailable".into(),
            ),
        )
        .await;
    };
    let lease = manager.lifecycle_lease().await;
    let (tag, version_dir) =
        match super::resolve_profile_runtime_version(state, &manager, profile, None).await? {
            Ok(version) => version,
            Err(reason) => {
                let message = match reason {
                    super::ProfileRuntimeVersionRefusal::NoActiveVersion => {
                        "Install and activate a Basalt version first".into()
                    }
                    super::ProfileRuntimeVersionRefusal::NotInstalled(message) => message,
                };
                return non_critical_failure_response(
                    state,
                    refusal(ModelServeErrorCode::MissingRuntime, message),
                )
                .await;
            }
        };
    let launch = state
        .api
        .launch_runtime_profile_for_model_with_receipt(
            profile.clone(),
            &tag,
            &version_dir,
            Some(&request.model_id),
            Some(RuntimeProfileLaunchOverrides {
                device: Some(RuntimeDeviceSettings {
                    mode: request.config.device_mode,
                    device_id: request.config.device_id.clone(),
                    gpu_layers: None,
                    tensor_split: None,
                    cpu_moe_layers: None,
                    fit_target_mib: None,
                    fit_min_context: None,
                    ubatch_size: None,
                }),
                context_size: request.config.context_size,
            }),
        )
        .await;
    drop(lease);

    let owned = match launch {
        Ok(receipt) if receipt.response.success => receipt.observation,
        Ok(receipt) => {
            let message = receipt
                .response
                .error
                .unwrap_or_else(|| "Could not start the Basalt profile".into());
            return non_critical_failure_response(
                state,
                refusal(ModelServeErrorCode::ProviderLoadFailed, message),
            )
            .await;
        }
        Err(pumas_library::PumasError::DeviceNotAvailable { device }) => {
            return non_critical_failure_response(
                state,
                refusal(ModelServeErrorCode::DeviceUnavailable, device),
            )
            .await;
        }
        Err(pumas_library::PumasError::InvalidParams { message }) => {
            return non_critical_failure_response(
                state,
                refusal(ModelServeErrorCode::ProviderLoadFailed, message),
            )
            .await;
        }
        Err(error) => return Err(error),
    };
    let Some(owned) = owned else {
        return non_critical_failure_response(
            state,
            refusal(
                ModelServeErrorCode::ProviderLoadFailed,
                "Basalt launch did not establish process ownership".into(),
            ),
        )
        .await;
    };

    let ready = tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            let current = state.api.observe_owned_runtime_profile(profile)?;
            if current.as_ref() != Some(&owned) || owned.state != RuntimeLifecycleState::Running {
                return Ok::<_, pumas_library::PumasError>(None);
            }
            if state
                .api
                .owned_runtime_profile_has_listener(profile, &owned)?
            {
                let health = read_health(state, &owned).await.filter(|health| {
                    health.matches_model(&request.model_id)
                        && health.loaded
                        && health.max_context > 0
                });
                if health.is_some()
                    && state
                        .api
                        .owned_runtime_profile_has_listener(profile, &owned)?
                {
                    return Ok(health);
                }
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await;

    let health = match ready {
        Ok(Ok(Some(health))) => health,
        failure => {
            let stopped = state
                .api
                .stop_runtime_profile_if_generation(profile.clone(), owned.generation)
                .await;
            if let Err(error) = stopped {
                tracing::warn!(%error, "Could not finish cleanup after Basalt readiness failure");
            }
            if let Ok(Err(error)) = failure {
                return Err(error);
            }
            return non_critical_failure_response(state, refusal(ModelServeErrorCode::ProviderLoadFailed, "The owned Basalt process did not load the selected model. Check its runtime log.".into())).await;
        }
    };
    let status = ServedModelStatus {
        model_id: request.model_id.clone(),
        model_alias: Some(effective_gateway_alias_from_config(&request)),
        provider: RuntimeProviderId::Basalt,
        profile_id: profile.clone(),
        load_state: ServedModelLoadState::Loaded,
        device_mode: request.config.device_mode,
        device_id: request.config.device_id.clone(),
        gpu_layers: None,
        tensor_split: None,
        context_size: Some(health.max_context),
        keep_loaded: request.config.keep_loaded,
        endpoint_url: Some(owned.endpoint_url.clone()),
        memory_bytes: None,
        loaded_at: None,
        last_error: None,
    };
    let mut snapshot = match state
        .api
        .record_served_model_for_operation_and_owned_profile(operation, status.clone(), &owned)
    {
        Ok(snapshot) => snapshot,
        Err(error) => {
            state
                .api
                .stop_runtime_profile_if_generation(profile.clone(), owned.generation)
                .await?;
            return Err(error);
        }
    };
    decorate_serving_snapshot(state, &mut snapshot);
    Ok(serde_json::to_value(ServeModelResponse {
        success: true,
        error: None,
        loaded: true,
        loaded_models_unchanged: false,
        status: Some(status),
        load_error: None,
        snapshot: Some(snapshot),
    })?)
}

pub(super) async fn model_health(
    state: &AppState,
    status: &ServedModelStatus,
) -> Option<BasaltHealth> {
    let owned = state
        .api
        .observe_owned_runtime_profile(&status.profile_id)
        .ok()??;
    if status.endpoint_url.as_ref() != Some(&owned.endpoint_url)
        || !state
            .api
            .owned_runtime_profile_has_listener(&status.profile_id, &owned)
            .ok()?
    {
        return None;
    }
    let health = read_health(state, &owned).await?;
    if !health.matches_model(&status.model_id)
        || !health.loaded
        || health.max_context == 0
        || !state
            .api
            .owned_runtime_profile_has_listener(&status.profile_id, &owned)
            .ok()?
    {
        return None;
    }
    Some(health)
}
