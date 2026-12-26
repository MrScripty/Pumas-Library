//! Admission for the OpenAI-compatible `/v1/*` routes, separate from the
//! desktop's `/rpc` and event streams.
//!
//! Every HTTP/1.1 request in flight occupies one of the listener's open
//! connections, which the desktop and gateway clients share. The gateway holds
//! an admission permit from the moment a request is routed until its response
//! body is fully delivered (a streamed generation or an artifact download
//! included), so gateway requests in flight never occupy more connections than
//! its bound. The bound leaves room for the desktop's bounded work: its `/rpc`
//! requests, owner-retention bodies and one stream per event route. The
//! desktop's other routes (health, discovery) keep their own per-route bounds
//! and answer at once; they are not counted. It does not reserve connections:
//! idle keep-alive connections of either kind count against the transport's
//! connection bound until its header timeout closes them. A request beyond
//! its bound is refused at once with a reason and `Retry-After`; it is never
//! queued silently.
//!
//! The gateway's bound is split between two admissions so that neither kind
//! of work can starve the other: inference requests (generations, model
//! listings and capability reads) and artifact transfers (`/v1/artifacts*`,
//! whose downloads can be large and slow). Both shares are derived from the
//! gateway's bound and its generation capacity.

use crate::http_rejection::HttpRejection;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{header, HeaderValue};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Router;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use tokio::sync::Semaphore;

/// Event streams the desktop holds open: one per `/events/*` route.
const DESKTOP_EVENT_STREAMS: usize = 5;

/// Gateway requests in flight at once, both admissions together: the
/// listener's open connections less the desktop's bounded work (its in-flight
/// `/rpc` requests, owner-retention bodies and event streams).
pub(crate) const GATEWAY_IN_FLIGHT: usize = crate::http_transport::MAX_OPEN_CONNECTIONS
    - crate::server::MAX_IN_FLIGHT_RPC_REQUESTS
    - crate::owner_retention::MAX_ACTIVE_RETENTIONS
    - DESKTOP_EVENT_STREAMS;

/// What the gateway can admit beside a full set of streaming generations.
const GATEWAY_HEADROOM: usize = GATEWAY_IN_FLIGHT - crate::handlers::ACTIVE_GENERATIONS;

/// Artifact transfers in flight at once. Artifact transfers and the short
/// inference requests a client sends beside its streams both live in the
/// headroom beyond a full set of generations, so each has half of it.
pub(crate) const ARTIFACT_TRANSFERS_IN_FLIGHT: usize = GATEWAY_HEADROOM / 2;

/// Inference requests in flight at once: the rest of the gateway's bound.
pub(crate) const INFERENCE_IN_FLIGHT: usize = GATEWAY_IN_FLIGHT - ARTIFACT_TRANSFERS_IN_FLIGHT;

// A full set of active generations (each holding its stream open) must leave
// room for the short requests a client sends beside them, and an artifact
// must always be transferable.
const _: () = assert!(INFERENCE_IN_FLIGHT > crate::handlers::ACTIVE_GENERATIONS);
const _: () = assert!(ARTIFACT_TRANSFERS_IN_FLIGHT > 0);

/// A permit frees as soon as any gateway response completes, so a client is
/// told to retry after the smallest whole-second interval `Retry-After` has.
pub(crate) const GATEWAY_RETRY_AFTER_SECONDS: u32 = 1;

/// The kinds of gateway work, each with its own admission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GatewayTraffic {
    /// Every `/v1/*` route except the artifact routes.
    Inference,
    /// `/v1/artifacts` and `/v1/artifacts/{id}`.
    ArtifactTransfers,
}

impl GatewayTraffic {
    /// How many requests of this kind may be in flight at once.
    pub(crate) const fn in_flight(self) -> usize {
        match self {
            Self::Inference => INFERENCE_IN_FLIGHT,
            Self::ArtifactTransfers => ARTIFACT_TRANSFERS_IN_FLIGHT,
        }
    }

    /// What a refusal says the full admission is serving.
    const fn unit(self) -> &'static str {
        match self {
            Self::Inference => "requests",
            Self::ArtifactTransfers => "artifact transfers",
        }
    }
}

/// One kind of gateway work's admission, shared by its routes.
#[derive(Clone)]
struct GatewayAdmission {
    permits: Arc<Semaphore>,
    limit: usize,
    traffic: GatewayTraffic,
}

impl GatewayAdmission {
    fn new(traffic: GatewayTraffic) -> Self {
        Self::with_limit(traffic, traffic.in_flight())
    }

    fn with_limit(traffic: GatewayTraffic, limit: usize) -> Self {
        Self {
            permits: Arc::new(Semaphore::new(limit)),
            limit,
            traffic,
        }
    }
}

/// The gateway's routes: `inference` and `artifacts`, each under its own
/// admission.
pub(crate) fn admitted<S>(inference: Router<S>, artifacts: Router<S>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    admitted_under(
        inference,
        GatewayAdmission::new(GatewayTraffic::Inference),
        artifacts,
        GatewayAdmission::new(GatewayTraffic::ArtifactTransfers),
    )
}

fn admitted_under<S>(
    inference: Router<S>,
    inference_admission: GatewayAdmission,
    artifacts: Router<S>,
    artifact_admission: GatewayAdmission,
) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    let admit = |routes: Router<S>, admission: GatewayAdmission| {
        routes.route_layer(axum::middleware::from_fn_with_state(
            admission,
            admit_gateway_request,
        ))
    };
    admit(inference, inference_admission).merge(admit(artifacts, artifact_admission))
}

async fn admit_gateway_request(
    State(admission): State<GatewayAdmission>,
    request: Request,
    next: Next,
) -> Response {
    let Ok(permit) = admission.permits.clone().try_acquire_owned() else {
        let mut response = HttpRejection::GatewayCapacity {
            limit: admission.limit,
            traffic: admission.traffic.unit(),
        }
        .into_response();
        response.headers_mut().insert(
            header::RETRY_AFTER,
            HeaderValue::from(GATEWAY_RETRY_AFTER_SECONDS),
        );
        return response;
    };
    held_until_delivered(next.run(request).await, permit)
}

/// `response`, holding `held` until its body is delivered or dropped.
pub(crate) fn held_until_delivered(
    response: Response,
    held: impl Send + Unpin + 'static,
) -> Response {
    response.map(|body| Body::new(HoldingBody { body, _held: held }))
}

/// A response body that holds something, such as its admission permit, until
/// it is delivered or dropped.
struct HoldingBody<T> {
    body: Body,
    _held: T,
}

impl<T: Send + Unpin + 'static> http_body::Body for HoldingBody<T> {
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
    use tower::ServiceExt;

    /// A body that never ends: a streaming generation, or an artifact
    /// download the client reads slowly.
    fn endless() -> Body {
        Body::from_stream(futures::stream::pending::<
            Result<axum::body::Bytes, std::io::Error>,
        >())
    }

    fn app(inference_limit: usize, artifact_limit: usize) -> Router {
        let inference = Router::new()
            .route("/v1/stream", get(|| async { endless() }))
            .route("/v1/models", get(|| async { "models" }));
        let artifacts = Router::new()
            .route("/v1/artifacts", get(|| async { "listing" }))
            .route("/v1/artifacts/{id}", get(|| async { endless() }));
        Router::new()
            .route("/rpc", get(|| async { "rpc" }))
            .merge(admitted_under(
                inference,
                GatewayAdmission::with_limit(GatewayTraffic::Inference, inference_limit),
                artifacts,
                GatewayAdmission::with_limit(GatewayTraffic::ArtifactTransfers, artifact_limit),
            ))
    }

    async fn call(app: &Router, path: &str) -> Response {
        app.clone()
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    async fn refusal(response: Response) -> serde_json::Value {
        assert_eq!(response.status(), 503);
        assert_eq!(response.headers()[header::RETRY_AFTER], "1");
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["error"]["code"], "gateway_capacity");
        body
    }

    #[tokio::test]
    async fn streaming_bodies_hold_admission_and_overload_is_refused_with_retry_after() {
        let app = app(2, 2);
        let first = call(&app, "/v1/stream").await;
        let second = call(&app, "/v1/stream").await;
        assert_eq!(first.status(), 200);
        assert_eq!(second.status(), 200);
        // Both streams are still being delivered: inference is full.
        let body = refusal(call(&app, "/v1/models").await).await;
        assert_eq!(
            body["error"]["message"],
            "The model gateway is already serving 2 requests; retry when one completes."
        );
        // The desktop's routes are not part of the gateway's admission.
        assert_eq!(call(&app, "/rpc").await.status(), 200);
        // A finished (dropped) stream frees its permit at once.
        drop(first);
        assert_eq!(call(&app, "/v1/models").await.status(), 200);
        drop(second);
    }

    #[tokio::test]
    async fn artifact_transfers_and_inference_never_take_each_others_admission() {
        let app = app(2, 2);
        // Slow artifact downloads fill the artifact admission.
        let downloads = [
            call(&app, "/v1/artifacts/a").await,
            call(&app, "/v1/artifacts/b").await,
        ];
        assert!(downloads.iter().all(|response| response.status() == 200));
        let body = refusal(call(&app, "/v1/artifacts/c").await).await;
        assert_eq!(
            body["error"]["message"],
            "The model gateway is already serving 2 artifact transfers; retry when one completes."
        );
        // Inference is untouched by them: every inference permit is free.
        let streams = [
            call(&app, "/v1/stream").await,
            call(&app, "/v1/stream").await,
        ];
        assert!(streams.iter().all(|response| response.status() == 200));
        // Inference is now full, yet artifact requests are admitted as soon
        // as an artifact transfer ends.
        refusal(call(&app, "/v1/models").await).await;
        drop(downloads);
        assert_eq!(call(&app, "/v1/artifacts").await.status(), 200);
        drop(streams);
    }

    #[test]
    fn both_admissions_are_derived_from_the_gateway_bound() {
        // The crate README and the CHANGELOG state these figures.
        assert_eq!(
            (
                GATEWAY_IN_FLIGHT,
                INFERENCE_IN_FLIGHT,
                ARTIFACT_TRANSFERS_IN_FLIGHT
            ),
            (123, 94, 29)
        );
        assert_eq!(
            INFERENCE_IN_FLIGHT + ARTIFACT_TRANSFERS_IN_FLIGHT,
            GATEWAY_IN_FLIGHT
        );
        assert_eq!(
            GatewayAdmission::new(GatewayTraffic::Inference).limit,
            INFERENCE_IN_FLIGHT
        );
        assert_eq!(
            GatewayAdmission::new(GatewayTraffic::ArtifactTransfers).limit,
            ARTIFACT_TRANSFERS_IN_FLIGHT
        );
        // The short requests beside a full set of generations and the
        // artifact transfers share the headroom equally.
        let beside_generations = INFERENCE_IN_FLIGHT - crate::handlers::ACTIVE_GENERATIONS;
        assert!(beside_generations.abs_diff(ARTIFACT_TRANSFERS_IN_FLIGHT) <= 1);
    }

    #[tokio::test]
    async fn short_requests_beside_every_active_generation_are_admitted() {
        let app = app(INFERENCE_IN_FLIGHT, ARTIFACT_TRANSFERS_IN_FLIGHT);
        // Every generation slot is streaming, and every artifact transfer.
        let mut streams = Vec::new();
        for _ in 0..crate::handlers::ACTIVE_GENERATIONS {
            streams.push(call(&app, "/v1/stream").await);
        }
        for _ in 0..ARTIFACT_TRANSFERS_IN_FLIGHT {
            streams.push(call(&app, "/v1/artifacts/a").await);
        }
        assert!(streams.iter().all(|response| response.status() == 200));
        let headroom = INFERENCE_IN_FLIGHT - crate::handlers::ACTIVE_GENERATIONS;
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
