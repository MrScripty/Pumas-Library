//! Admission for the OpenAI-compatible `/v1/*` routes, separate from the
//! desktop's `/rpc` and event streams.
//!
//! Every HTTP/1.1 request in flight occupies one of the listener's open
//! connections, which the desktop and gateway clients share. The gateway holds
//! an admission permit from the moment a request is routed until its response
//! body is fully delivered (a streamed generation included), so gateway
//! requests in flight never occupy more connections than its bound. The bound
//! leaves room for the desktop's main bounded work: its `/rpc` requests,
//! owner-retention bodies and one stream per event route. It does not reserve
//! connections: idle keep-alive connections of either kind count against the
//! transport's connection bound until its header timeout closes them. A
//! request beyond the gateway's bound is refused at once with a reason and
//! `Retry-After`; it is never queued silently.

use crate::http_rejection::HttpRejection;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{header, HeaderValue};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Event streams the desktop holds open: one per `/events/*` route.
const DESKTOP_EVENT_STREAMS: usize = 5;

/// Gateway requests in flight at once: the listener's open connections less
/// everything the desktop may hold at once (its in-flight `/rpc` requests,
/// owner-retention bodies and event streams).
pub(crate) const GATEWAY_IN_FLIGHT: usize = crate::http_transport::MAX_OPEN_CONNECTIONS
    - crate::server::MAX_IN_FLIGHT_RPC_REQUESTS
    - crate::owner_retention::MAX_ACTIVE_RETENTIONS
    - DESKTOP_EVENT_STREAMS;

// A full set of active generations (each holding its stream open) must leave
// room for the short requests a client sends beside them.
const _: () = assert!(GATEWAY_IN_FLIGHT > crate::handlers::ACTIVE_GENERATIONS);

/// A permit frees as soon as any gateway response completes, so a client is
/// told to retry after the smallest whole-second interval `Retry-After` has.
pub(crate) const GATEWAY_RETRY_AFTER_SECONDS: u32 = 1;

/// Shared by every `/v1/*` route.
#[derive(Clone)]
pub(crate) struct GatewayAdmission {
    permits: Arc<Semaphore>,
    limit: usize,
}

impl GatewayAdmission {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            permits: Arc::new(Semaphore::new(limit)),
            limit,
        }
    }
}

pub(crate) async fn admit_gateway_request(
    State(admission): State<GatewayAdmission>,
    request: Request,
    next: Next,
) -> Response {
    let Ok(permit) = admission.permits.clone().try_acquire_owned() else {
        let mut response = HttpRejection::GatewayCapacity {
            limit: admission.limit,
        }
        .into_response();
        response.headers_mut().insert(
            header::RETRY_AFTER,
            HeaderValue::from(GATEWAY_RETRY_AFTER_SECONDS),
        );
        return response;
    };
    next.run(request).await.map(|body| {
        Body::new(PermitBody {
            body,
            _permit: permit,
        })
    })
}

/// A response body that holds its admission permit until it is delivered or
/// dropped.
struct PermitBody {
    body: Body,
    _permit: OwnedSemaphorePermit,
}

impl http_body::Body for PermitBody {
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
    use axum::routing::get;
    use axum::Router;
    use tower::ServiceExt;

    fn app(admission: GatewayAdmission) -> Router {
        let gateway = Router::new()
            .route(
                "/v1/stream",
                get(|| async {
                    // A body that never ends: a streaming generation.
                    Body::from_stream(futures::stream::pending::<
                        Result<axum::body::Bytes, std::io::Error>,
                    >())
                }),
            )
            .route("/v1/models", get(|| async { "models" }))
            .route_layer(axum::middleware::from_fn_with_state(
                admission,
                admit_gateway_request,
            ));
        Router::new()
            .route("/rpc", get(|| async { "rpc" }))
            .merge(gateway)
    }

    async fn call(app: &Router, path: &str) -> Response {
        app.clone()
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn streaming_bodies_hold_admission_and_overload_is_refused_with_retry_after() {
        let app = app(GatewayAdmission::new(2));
        let first = call(&app, "/v1/stream").await;
        let second = call(&app, "/v1/stream").await;
        assert_eq!(first.status(), 200);
        assert_eq!(second.status(), 200);
        // Both streams are still being delivered: the gateway is full.
        let refused = call(&app, "/v1/models").await;
        assert_eq!(refused.status(), 503);
        assert_eq!(refused.headers()[header::RETRY_AFTER], "1");
        let body = axum::body::to_bytes(refused.into_body(), 4096)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["error"]["code"], "gateway_capacity");
        // The desktop's routes are not part of the gateway's admission.
        assert_eq!(call(&app, "/rpc").await.status(), 200);
        // A finished (dropped) stream frees its permit at once.
        drop(first);
        assert_eq!(call(&app, "/v1/models").await.status(), 200);
        drop(second);
    }

    #[tokio::test]
    async fn short_requests_beside_every_active_generation_are_admitted() {
        let app = app(GatewayAdmission::new(GATEWAY_IN_FLIGHT));
        // Every generation slot is streaming.
        let mut streams = Vec::new();
        for _ in 0..crate::handlers::ACTIVE_GENERATIONS {
            streams.push(call(&app, "/v1/stream").await);
        }
        let headroom = GATEWAY_IN_FLIGHT - crate::handlers::ACTIVE_GENERATIONS;
        let answers = futures::future::join_all((0..headroom).map(|_| {
            let app = app.clone();
            async move {
                let response = call(&app, "/v1/models").await;
                let status = response.status();
                axum::body::to_bytes(response.into_body(), 64)
                    .await
                    .unwrap();
                status
            }
        }))
        .await;
        assert!(answers.iter().all(|status| *status == 200), "{answers:?}");
        drop(streams);
    }
}
