//! Tell a caller why its request ended when the engine it ran on is gone.
//!
//! A request sees only a lost connection. The process owner sees the exit and
//! what the engine's output says about it; this waits for that finding and
//! puts it into words a caller of any kind may read: the engine's name and
//! the reason, never a path, an exit status or the engine's output.

use crate::contract::model_operations::{ErrorCode, Rejection};
use crate::server::{AppState, ShutdownRequest};
use axum::body::{to_bytes, Body};
use axum::http::{header, StatusCode};
use axum::response::Response;
use pumas_library::models::{RuntimeEndpointUrl, RuntimeProfileId, ServedModelStatus};
use pumas_library::runtime_profiles::OwnedRuntimeFate;
use pumas_library::PumasApi;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

/// An engine's sockets close before its exit can be observed. A large one
/// takes a moment to give its memory back in between.
const EXIT_WAIT: Duration = Duration::from_secs(5);
const LOOK_AGAIN: Duration = Duration::from_millis(50);

/// The engine a request runs on.
#[derive(Clone)]
pub(super) struct EngineWatch {
    api: Arc<PumasApi>,
    shutdown: ShutdownRequest,
    profile_id: RuntimeProfileId,
    endpoint: Option<RuntimeEndpointUrl>,
    /// How much the engine had said when the request began.
    output_length: u64,
    name: String,
}

impl EngineWatch {
    /// Begin to watch when the request begins, before it reaches the engine.
    pub(super) fn new(state: &AppState, served: &ServedModelStatus) -> Self {
        let name = state
            .provider_registry
            .get(served.provider)
            .map(|behavior| behavior.display_name.clone())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "The engine".into());
        Self {
            api: state.api.clone(),
            shutdown: state.shutdown_request.clone(),
            profile_id: served.profile_id.clone(),
            endpoint: served.endpoint_url.clone(),
            output_length: state
                .api
                .owned_runtime_profile_output_length(&served.profile_id)
                .unwrap_or(0),
            name,
        }
    }

    /// The engine of a profile that no served model stands for.
    #[cfg(test)]
    pub(super) fn of_profile(state: &AppState, profile_id: &str) -> Self {
        Self {
            api: state.api.clone(),
            shutdown: state.shutdown_request.clone(),
            profile_id: RuntimeProfileId::parse(profile_id).unwrap(),
            endpoint: None,
            output_length: 0,
            name: "The engine".into(),
        }
    }

    /// Why the engine is gone, when it ended by itself. `None` when it runs,
    /// when Pumas stopped it, and when it is not Pumas' own.
    pub(super) async fn exit_reason(&self) -> Option<String> {
        let endpoint = self.endpoint.as_ref()?;
        let exit = async {
            let mut running = false;
            loop {
                match self
                    .api
                    .owned_runtime_profile_fate(&self.profile_id, endpoint)
                {
                    Ok(OwnedRuntimeFate::Exited(exit)) => return Some(exit),
                    // An engine that dies may still listen for an instant.
                    Ok(OwnedRuntimeFate::Running) if !running => running = true,
                    Ok(OwnedRuntimeFate::Ending) => {}
                    Ok(_) => return None,
                    Err(error) => {
                        tracing::warn!(%error, "The fate of an engine is unknown");
                        return None;
                    }
                }
                tokio::time::sleep(LOOK_AGAIN).await;
            }
        };
        let exit = tokio::select! {
            biased;
            () = self.shutdown.clone().requested() => None,
            exit = tokio::time::timeout(EXIT_WAIT, exit) => exit.ok().flatten(),
        }?;
        let name = &self.name;
        Some(if exit.out_of_gpu_memory_since(self.output_length) {
            format!(
                "{name} ran out of GPU memory and stopped before it finished this request. \
                 Load the model again before the next request, and send a smaller one or free \
                 GPU memory."
            )
        } else {
            format!(
                "{name} stopped unexpectedly before it finished this request. Load the model \
                 again before the next request; the runtime log in Pumas may say why it stopped."
            )
        })
    }

    /// `rejection`, with the reason when the engine is gone. Its code, which
    /// consumers branch on, stays.
    pub(super) async fn explain(&self, rejection: Rejection) -> Rejection {
        if !matches!(
            rejection.code,
            ErrorCode::TransportLost
                | ErrorCode::ProviderFailure
                | ErrorCode::InvalidProviderResult
        ) {
            return rejection;
        }
        match self.exit_reason().await {
            Some(reason) => Rejection::new(rejection.code, reason),
            None => rejection,
        }
    }

    /// `response`, with the reason as its `error.message` when it reports a
    /// failure of the engine and the engine is gone. Both error shapes, of
    /// the typed operations and of the OpenAI routes, keep it there.
    pub(super) async fn explain_response(&self, response: Response) -> Response {
        const MAX_ERROR_BYTES: usize = 64 * 1024;
        if response.status() != StatusCode::BAD_GATEWAY {
            return response;
        }
        let Some(reason) = self.exit_reason().await else {
            return response;
        };
        let (mut parts, body) = response.into_parts();
        let body = to_bytes(body, MAX_ERROR_BYTES).await.unwrap_or_default();
        let mut value: Value = serde_json::from_slice(&body).unwrap_or_default();
        let body = match value.get_mut("error").and_then(Value::as_object_mut) {
            Some(error) => {
                error.insert("message".into(), reason.into());
                value.to_string().into()
            }
            None => body,
        };
        parts.headers.remove(header::CONTENT_LENGTH);
        Response::from_parts(parts, Body::from(body))
    }
}

// The fake engine is a shell script, which only these hosts run.
#[cfg(all(test, target_os = "linux", not(target_env = "uclibc")))]
#[path = "engine_exit_tests.rs"]
pub(in crate::handlers) mod tests;
