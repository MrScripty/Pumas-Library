//! The serving path shared calls enter: the same handlers and pipeline as
//! `/v1`, without the `/v1` gateway's admission and owner-activity count.

use crate::server::AppState;
use axum::body::Body;
use axum::http::Request;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use futures::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;
use tower::ServiceExt;

/// Where a connector listener sends what it admits.
pub(crate) trait ConnectorServingPath: Send + Sync + 'static {
    /// The `/v1/models` entries of the models profiles serve now, in the
    /// gateway's own shape. Why when they cannot be read.
    fn served_models(&self) -> BoxFuture<'static, Result<Vec<Value>, String>>;

    /// Serve a request on its `/v1` route through the gateway's handler.
    fn serve(&self, request: Request<Body>) -> BoxFuture<'static, Response>;

    /// Whether one more generation of `served_id` can run beside the
    /// `shared_running` shared calls already on it: the profile has a free
    /// slot. False when the profile runs one generation at a time, its slots
    /// are full, or its capacity is unknown.
    fn runs_beside(&self, served_id: &str, shared_running: usize) -> BoxFuture<'static, bool>;
}

/// The production path: the `/v1` handlers on the server's own state.
#[derive(Clone)]
pub(crate) struct GatewayServingPath {
    state: Arc<AppState>,
    routes: Router,
}

impl GatewayServingPath {
    pub(crate) fn new(state: Arc<AppState>) -> Self {
        // The same handlers `/v1` routes to; only the shareable ones, and
        // none of the gateway's admission layers.
        let routes = Router::new()
            .route("/v1/models", get(crate::handlers::handle_openai_models))
            .route(
                "/v1/chat/completions",
                post(crate::handlers::handle_openai_proxy),
            )
            .route(
                "/v1/images/generations",
                post(crate::handlers::handle_openai_proxy),
            )
            .route(
                "/v1/audio/speech",
                post(crate::handlers::handle_audio_speech),
            )
            .route(
                "/v1/audio/transcriptions",
                post(crate::handlers::handle_audio_transcriptions),
            )
            .with_state(state.clone());
        Self { state, routes }
    }
}

impl ConnectorServingPath for GatewayServingPath {
    fn served_models(&self) -> BoxFuture<'static, Result<Vec<Value>, String>> {
        let routes = self.routes.clone();
        Box::pin(async move {
            // What this machine serves, for Pumas itself: the listener lists
            // only what is shared of it.
            let request = Request::get("/v1/models")
                .extension(crate::access::Caller::owner())
                .body(Body::empty())
                .map_err(|error| error.to_string())?;
            let response = routes
                .oneshot(request)
                .await
                .unwrap_or_else(|never| match never {});
            if !response.status().is_success() {
                return Err(format!("the model list answered {}", response.status()));
            }
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .map_err(|error| error.to_string())?;
            let list: Value = serde_json::from_slice(&body).map_err(|error| error.to_string())?;
            Ok(list["data"].as_array().cloned().unwrap_or_default())
        })
    }

    fn serve(&self, request: Request<Body>) -> BoxFuture<'static, Response> {
        let routes = self.routes.clone();
        Box::pin(async move {
            match routes.oneshot(request).await {
                Ok(response) => response,
                Err(never) => match never {},
            }
            .into_response()
        })
    }

    fn runs_beside(&self, served_id: &str, shared_running: usize) -> BoxFuture<'static, bool> {
        let state = self.state.clone();
        let served_id = served_id.to_owned();
        Box::pin(async move {
            let Ok(status) = state.api.get_serving_status().await else {
                return false;
            };
            let served: Vec<_> = status
                .snapshot
                .served_models
                .into_iter()
                .filter(|model| {
                    model.model_alias.as_deref().unwrap_or(&model.model_id) == served_id
                })
                .collect();
            let Ok(capacity) = state.api.served_request_capacity(&served).await else {
                return false;
            };
            capacity
                .iter()
                .any(|capacity| match (capacity.slots, capacity.busy) {
                    (Some(slots), Some(busy)) => busy < slots,
                    // Without a live count, the shared calls running are
                    // the ones known to hold slots.
                    (Some(slots), None) => {
                        u32::try_from(shared_running).is_ok_and(|running| running < slots)
                    }
                    (None, _) => false,
                })
        })
    }
}
