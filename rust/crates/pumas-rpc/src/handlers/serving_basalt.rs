//! Managed Basalt serving and model readiness.

use std::time::Duration;

use pumas_library::{
    models::{
        ModelServeErrorCode, RuntimeDeviceSettings, RuntimeLifecycleState, RuntimeProfileId,
        RuntimeProviderId, ServeModelRequest, ServeModelResponse, ServedModelLoadState,
        ServedModelStatus,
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

/// Basalt answers `/health` from its HTTP thread; this bounds one read of it.
const HEALTH_BUDGET: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct BasaltHealth {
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
    probe_health(state, owned).await.flatten()
}

/// `None`: Basalt did not answer within the budget. `Some(None)`: it answered,
/// but not with a health document.
async fn probe_health(
    state: &AppState,
    owned: &OwnedRuntimeProfileObservation,
) -> Option<Option<BasaltHealth>> {
    let url = format!(
        "{}/health",
        owned.endpoint_url.as_str().trim_end_matches('/')
    );
    let response = match state
        .gateway_http_client
        .for_url(&url)
        .get(&url)
        .timeout(HEALTH_BUDGET)
        .send()
        .await
    {
        Ok(response) => response,
        // Nothing listens there: an answer, not a busy runtime.
        Err(error) if error.is_connect() && !error.is_timeout() => return Some(None),
        Err(_) => return None,
    };
    if response.status() != reqwest::StatusCode::OK
        || !response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|mime| mime.to_str().ok())
            .and_then(|mime| mime.split(';').next())
            .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
    {
        return Some(None);
    }
    // An oversized body is an unusable answer; a body cut off in transport is
    // no answer.
    let bytes = match read_bounded(response, 16 * 1024).await {
        Ok(bytes) => bytes,
        Err(crate::provider_clients::BodyReadError::Interrupted) => return None,
        Err(crate::provider_clients::BodyReadError::TooLarge { .. }) => return Some(None),
    };
    Some(serde_json::from_slice(&bytes).ok())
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

/// The owned session's `/health` answer. A busy Basalt may answer late or not
/// at all; that is not a lost model. The process and listener checks around
/// this call decide whether the session is gone, so an unanswered probe keeps
/// this session's last answer. A refusal or unreadable answer is not replaced.
async fn session_health(
    state: &AppState,
    profile: &RuntimeProfileId,
    owned: &OwnedRuntimeProfileObservation,
) -> Option<BasaltHealth> {
    let key = super::runtime_probes::ProbeKey::new(profile, owned, "health");
    let (health, _) = state
        .runtime_probes
        .basalt_health
        .answer(key, HEALTH_BUDGET, probe_health(state, owned))
        .await?;
    health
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
    let health = session_health(state, &status.profile_id, &owned).await?;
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

#[cfg(test)]
mod health_tests {
    use super::*;
    use pumas_library::models::{RuntimeEndpointUrl, RuntimeLifecycleState};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    /// A Basalt `/health` that stops answering while `busy` is set, as a
    /// single-threaded runtime can while it generates.
    async fn fake_basalt(busy: Arc<AtomicBool>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let app = axum::Router::new().route(
            "/health",
            axum::routing::get(move || {
                let busy = busy.clone();
                async move {
                    while busy.load(Ordering::SeqCst) {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    (
                        [(axum::http::header::CONTENT_TYPE, "application/json")],
                        r#"{"service":"basalt","status":"ok","model":"llm/test/basalt","loaded":true,"max_context":8192,"images":true}"#,
                    )
                }
            }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        endpoint
    }

    #[tokio::test]
    async fn a_busy_basalt_keeps_its_loaded_model_and_capabilities() {
        let root = tempfile::tempdir().unwrap();
        let state = crate::handlers::test_support::build_test_app_state(root.path()).await;
        let busy = Arc::new(AtomicBool::new(false));
        let endpoint = fake_basalt(busy.clone()).await;
        let profile = RuntimeProfileId::parse("basalt-profile").unwrap();
        let owned = OwnedRuntimeProfileObservation {
            generation: 1,
            pid: Some(std::process::id()),
            state: RuntimeLifecycleState::Running,
            endpoint_url: RuntimeEndpointUrl::parse(&endpoint).unwrap(),
            model_path: None,
            context_size: None,
        };
        let idle = session_health(&state, &profile, &owned).await.unwrap();
        assert!(idle.loaded && idle.images && idle.max_context == 8192);
        // Generating: /health no longer answers within its budget.
        busy.store(true, Ordering::SeqCst);
        tokio::time::sleep(HEALTH_BUDGET).await;
        let started = tokio::time::Instant::now();
        let answers =
            futures::future::join_all((0..8).map(|_| session_health(&state, &profile, &owned)))
                .await;
        // Concurrent callers share one bounded probe, and each keeps the
        // session's last answer instead of losing the model.
        assert!(
            started.elapsed() < HEALTH_BUDGET * 2,
            "{:?}",
            started.elapsed()
        );
        for answer in answers {
            let answer = answer.expect("a busy Basalt keeps its last health answer");
            assert!(answer.loaded && answer.images && answer.max_context == 8192);
        }
        busy.store(false, Ordering::SeqCst);
        // A new session is never described by the old session's answer.
        let replaced = OwnedRuntimeProfileObservation {
            generation: 2,
            ..owned
        };
        busy.store(true, Ordering::SeqCst);
        assert!(session_health(&state, &profile, &replaced).await.is_none());
        busy.store(false, Ordering::SeqCst);
    }
}
