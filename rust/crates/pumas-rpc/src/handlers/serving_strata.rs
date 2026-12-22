//! Managed Strata serving and model readiness (ADR 0012).
//!
//! One Strata API server and engine run per served model, from an installed
//! official release. Chat goes through the gateway to the server's
//! OpenAI-compatible endpoint.

use std::time::Duration;

use pumas_library::{
    models::{ModelServeErrorCode, RuntimeProviderId, ServeModelRequest},
    runtime_profiles::OwnedRuntimeProfileObservation,
    serving::ServingLoadOperation,
};
use serde::Deserialize;
use serde_json::Value;

use super::serving::{non_critical_failure_response, serving_error};
use crate::{provider_clients::read_bounded, server::AppState};

/// What Strata's server reports on `/health`. Its `model` is the build's
/// own name, which Strata reads to tell which build it runs; the library's
/// model id is one of its aliases ([`answers_to`]).
#[derive(Deserialize)]
pub(super) struct StrataHealth {
    service: String,
    status: String,
    loaded: bool,
    pub(super) max_context: u32,
}

impl StrataHealth {
    fn serves(&self) -> bool {
        self.service == "strata" && self.status == "ok" && self.loaded && self.max_context > 0
    }
}

async fn read_health(
    state: &AppState,
    owned: &OwnedRuntimeProfileObservation,
) -> Option<StrataHealth> {
    let url = format!(
        "{}/health",
        owned.endpoint_url.as_str().trim_end_matches('/')
    );
    let response = state
        .gateway_http_client
        .for_url(&url)
        .get(&url)
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .ok()?;
    if response.status() != reqwest::StatusCode::OK {
        return None;
    }
    let bytes = read_bounded(response, 16 * 1024).await.ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Whether the server answers to `model_id`: Strata's `/props` names a
/// model by its own name or one of its aliases, and refuses any other.
async fn answers_to(
    state: &AppState,
    owned: &OwnedRuntimeProfileObservation,
    model_id: &str,
) -> bool {
    let url = format!(
        "{}/props",
        owned.endpoint_url.as_str().trim_end_matches('/')
    );
    state
        .gateway_http_client
        .for_url(&url)
        .get(&url)
        .query(&[("model", model_id)])
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .is_ok_and(|response| response.status() == reqwest::StatusCode::OK)
}

/// [`serve_strata_model`]'s future, boxed in this function's own frame so
/// that the serve dispatch, which every serve uses, holds only the box.
pub(super) fn boxed_serve_strata_model<'a>(
    state: &'a AppState,
    request: ServeModelRequest,
    operation: &'a ServingLoadOperation,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = pumas_library::Result<Value>> + Send + 'a>>
{
    Box::pin(serve_strata_model(state, request, operation))
}

async fn serve_strata_model(
    state: &AppState,
    request: ServeModelRequest,
    operation: &ServingLoadOperation,
) -> pumas_library::Result<Value> {
    use super::serving_owned_server as owned_server;
    let profile = &request.config.profile_id;
    let refusal = |code, message: String| serving_error(code, message, &request);
    let Some(manager) = super::get_version_manager(state, "strata").await else {
        return non_critical_failure_response(
            state,
            refusal(
                ModelServeErrorCode::MissingRuntime,
                "Strata version manager is unavailable".into(),
            ),
        )
        .await;
    };
    let missing_runtime = |reason| {
        refusal(
            ModelServeErrorCode::MissingRuntime,
            owned_server::missing_runtime_message("Strata", reason),
        )
    };
    // The model is prepared first, without the lifecycle lease: the scan and
    // setup can take minutes, and other launches and version changes must
    // not wait on them. Under the lease, only the version is resolved and a
    // record of the preparation is put in its folder, which keeps it from
    // being removed while Strata runs from it. The launch below checks the
    // version again under the lease and reuses the preparation.
    let (version_dir, record) = {
        let _lease = manager.lifecycle_lease().await;
        let (_, version_dir) =
            match super::resolve_profile_runtime_version(state, &manager, profile, None).await? {
                Ok(version) => version,
                Err(reason) => {
                    return non_critical_failure_response(state, missing_runtime(reason)).await;
                }
            };
        let dir = version_dir.clone();
        let held = tokio::task::spawn_blocking(move || {
            pumas_library::strata_distribution::PreparationRecord::hold(&dir)
        })
        .await
        .map_err(|error| {
            pumas_library::PumasError::Other(format!("Strata's preparation record failed: {error}"))
        })
        .and_then(|held| held);
        match held {
            Ok(record) => (version_dir, std::sync::Arc::new(record)),
            Err(error) => {
                return non_critical_failure_response(
                    state,
                    refusal(ModelServeErrorCode::ProviderLoadFailed, error.to_string()),
                )
                .await;
            }
        }
    };
    let prepared = state
        .api
        .prepare_strata_model(
            &version_dir,
            record,
            profile.clone(),
            &request.model_id,
            request.config.context_size,
        )
        .await;
    // Kept through the launch and the readiness wait below, so no other
    // serve prepares the model's folder while its server starts on it.
    let _reservation = match prepared {
        Ok(reservation) => reservation,
        Err(error) => {
            return non_critical_failure_response(
                state,
                refusal(ModelServeErrorCode::ProviderLoadFailed, error.to_string()),
            )
            .await;
        }
    };
    let prepared_with = version_dir;
    let lease = manager.lifecycle_lease().await;
    let (tag, version_dir) =
        match super::resolve_profile_runtime_version(state, &manager, profile, None).await? {
            Ok(version) => version,
            Err(reason) => {
                return non_critical_failure_response(state, missing_runtime(reason)).await;
            }
        };
    // Preparing again under the lease would hold every Strata lifecycle
    // operation for minutes.
    if version_dir != prepared_with {
        drop(lease);
        return non_critical_failure_response(
            state,
            refusal(
                ModelServeErrorCode::ProviderLoadFailed,
                format!(
                    "The Strata version changed to {tag} while {} was being prepared; serve it \
                     again to prepare it for {tag}",
                    request.model_id
                ),
            ),
        )
        .await;
    }
    let launching = state.api.launch_runtime_profile_for_model_with_receipt(
        profile.clone(),
        &tag,
        &version_dir,
        Some(&request.model_id),
        Some(owned_server::launch_overrides(&request)),
    );
    // Under the serve's reservation, its launch reads the folder it prepared;
    // any other launch of that folder finds its lock held.
    let launch = match &_reservation {
        Some(reservation) => reservation.scope(launching).await,
        None => launching.await,
    };
    drop(lease);

    let owned = match owned_server::owned_from_launch(state, &request, "Strata", launch).await? {
        Ok(owned) => owned,
        Err(response) => return Ok(response),
    };

    // Loading streams the model's experts from disk, which takes as long as
    // the disk and the model's size make it: readiness is waited for while
    // the owned process runs, and ends when it stops.
    let (session, model) = (&owned, request.model_id.as_str());
    let ready = owned_server::wait_until_ready(
        state,
        profile,
        &owned,
        Duration::from_millis(500),
        move || async move {
            if let Some(health) = read_health(state, session)
                .await
                .filter(StrataHealth::serves)
            {
                if answers_to(state, session, model).await {
                    return Ok(Some(health));
                }
            }
            Ok(None)
        },
    )
    .await;

    let health = match ready {
        Ok(Some(health)) => health,
        failure => {
            owned_server::stop_unready(state, profile, &owned, "Strata").await;
            failure?;
            let runtime_dir = pumas_library::runtime_profiles::managed_runtime_dir(
                state.api.launcher_root(),
                &pumas_library::providers::ProviderBehavior::strata().managed_runtime_path_segment,
                profile,
            );
            let reason = {
                let runtime_dir = runtime_dir.clone();
                tokio::task::spawn_blocking(move || {
                    pumas_library::strata_distribution::stop_reason(&runtime_dir)
                })
                .await
                .ok()
                .flatten()
            }
            .map(|line| format!(": {line}"))
            .unwrap_or_default();
            return non_critical_failure_response(
                state,
                refusal(
                    ModelServeErrorCode::ProviderLoadFailed,
                    format!(
                        "The owned Strata server stopped before it loaded the model{reason}. \
                         Its logs are in {}",
                        runtime_dir.display()
                    ),
                ),
            )
            .await;
        }
    };
    let status = owned_server::loaded_status(
        &request,
        RuntimeProviderId::Strata,
        &owned,
        Some(health.max_context),
    );
    owned_server::publish_loaded(state, operation, status, &owned).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readiness_needs_the_strata_service_with_this_model_loaded() {
        let health = |service: &str, loaded: bool, max_context: u32| StrataHealth {
            service: service.into(),
            status: "ok".into(),
            loaded,
            max_context,
        };
        assert!(health("strata", true, 32768).serves());
        assert!(!health("strata", false, 32768).serves());
        assert!(!health("basalt", true, 32768).serves());
        assert!(!health("strata", true, 0).serves());
        let parsed: StrataHealth = serde_json::from_value(serde_json::json!({
            "status": "ok", "max_context": 32768, "model": "llm/q/base", "family": "qwen",
            "images": false, "api_key": false, "image_generation": false, "loaded": true,
            "service": "strata"
        }))
        .unwrap();
        assert!(parsed.serves());
    }
}
