//! The owner's generations in flight on `/v1` (ADR 0017 section 3).
//!
//! A `/v1` request without an endpoint key is the owner's; one with a key is
//! not, as with any other caller the owner let in. An owner's generation
//! request holds an [`OwnerGenerationGuard`] from the moment the
//! gateway routes it until its response body is delivered or dropped, the
//! same span as its gateway admission permit. Requests that run no
//! generation (model lists, status, artifacts, embeddings) hold none.
//! Connector listeners read the count at admission and are told of each
//! change through a watch channel; nothing polls.

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::Method;
use axum::middleware::Next;
use axum::response::Response;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use tokio::sync::watch;

/// The count of owner generations in flight, shared by the gateway and
/// every connector listener.
#[derive(Clone)]
pub(crate) struct OwnerActivity {
    in_flight: Arc<watch::Sender<usize>>,
}

impl Default for OwnerActivity {
    fn default() -> Self {
        Self {
            in_flight: Arc::new(watch::Sender::new(0)),
        }
    }
}

impl std::fmt::Debug for OwnerActivity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OwnerActivity")
            .field("in_flight", &self.in_flight())
            .finish()
    }
}

impl OwnerActivity {
    /// Count one owner generation until the guard is dropped.
    pub(crate) fn enter(&self) -> OwnerGenerationGuard {
        self.in_flight.send_modify(|count| *count += 1);
        OwnerGenerationGuard {
            in_flight: self.in_flight.clone(),
        }
    }

    /// Owner generations in flight now.
    pub(crate) fn in_flight(&self) -> usize {
        *self.in_flight.borrow()
    }

    /// Whether the owner is generating now: shared calls are paused.
    pub(crate) fn is_active(&self) -> bool {
        self.in_flight() > 0
    }

    /// Told of every change of the count.
    pub(crate) fn subscribe(&self) -> watch::Receiver<usize> {
        self.in_flight.subscribe()
    }
}

/// One owner generation in flight; dropping it ends it.
pub(crate) struct OwnerGenerationGuard {
    in_flight: Arc<watch::Sender<usize>>,
}

impl Drop for OwnerGenerationGuard {
    fn drop(&mut self) {
        self.in_flight
            .send_modify(|count| *count = count.saturating_sub(1));
    }
}

/// Whether a `/v1` request runs a generation: the generation routes of the
/// OpenAI-compatible gateway, speech, transcription, and model operations
/// (every typed operation runs a model).
pub(crate) fn is_owner_generation(method: &Method, path: &str) -> bool {
    method == Method::POST
        && (crate::handlers::openai_gateway_generates(path)
            || matches!(
                path,
                "/v1/audio/speech" | "/v1/audio/transcriptions" | "/v1/model-operations"
            ))
}

/// Gateway middleware: an owner generation is counted until its response
/// body is delivered or dropped.
pub(crate) async fn track_owner_generation(
    State(activity): State<OwnerActivity>,
    request: Request,
    next: Next,
) -> Response {
    let is_owner = request
        .extensions()
        .get::<crate::access::Caller>()
        .is_none_or(crate::access::Caller::is_owner);
    if !is_owner || !is_owner_generation(request.method(), request.uri().path()) {
        return next.run(request).await;
    }
    let guard = activity.enter();
    next.run(request).await.map(|body| {
        Body::new(GuardedBody {
            body,
            _guard: guard,
        })
    })
}

/// A response body that keeps its owner generation counted until it ends.
struct GuardedBody {
    body: Body,
    _guard: OwnerGenerationGuard,
}

impl http_body::Body for GuardedBody {
    type Data = axum::body::Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        Pin::new(&mut self.body).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.body.size_hint()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::{get, post};
    use axum::Router;
    use tower::ServiceExt;

    fn endless() -> Body {
        Body::from_stream(futures::stream::pending::<
            Result<axum::body::Bytes, std::io::Error>,
        >())
    }

    #[tokio::test]
    async fn only_generations_count_and_only_until_their_body_ends() {
        let activity = OwnerActivity::default();
        let app = Router::new()
            .route("/v1/chat/completions", post(|| async { endless() }))
            .route("/v1/models", get(|| async { endless() }))
            .route("/v1/embeddings", post(|| async { endless() }))
            .route("/v1/model-operations", post(|| async { "done" }))
            .route_layer(axum::middleware::from_fn_with_state(
                activity.clone(),
                track_owner_generation,
            ));
        let call = |method: Method, path: &str| {
            app.clone().oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .body(Body::empty())
                    .unwrap(),
            )
        };
        let changes = activity.subscribe();
        let listing = call(Method::GET, "/v1/models").await.unwrap();
        let embedding = call(Method::POST, "/v1/embeddings").await.unwrap();
        assert_eq!(activity.in_flight(), 0);
        let chat = call(Method::POST, "/v1/chat/completions").await.unwrap();
        assert!(activity.is_active());
        assert!(changes.has_changed().unwrap());
        let operation = call(Method::POST, "/v1/model-operations").await.unwrap();
        assert_eq!(activity.in_flight(), 2);
        let _ = axum::body::to_bytes(operation.into_body(), 64).await;
        assert_eq!(activity.in_flight(), 1);
        drop(chat);
        assert!(!activity.is_active());
        drop((listing, embedding));
        // The holder of an endpoint key is not the owner.
        let mut keyed = Request::post("/v1/chat/completions")
            .body(Body::empty())
            .unwrap();
        keyed
            .extensions_mut()
            .insert(crate::access::Caller::connector("somebody-else"));
        let _keyed = app.clone().oneshot(keyed).await.unwrap();
        assert!(!activity.is_active());
    }
}
