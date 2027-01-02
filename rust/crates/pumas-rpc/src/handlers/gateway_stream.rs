//! Transport ownership for admitted text generation. No detached body pump,
//! duration deadline, queue, or replay is introduced here.

use super::engine_exit::EngineWatch;
use super::openai_gateway_model_echo::SseModelEcho;
use crate::access::Caller;
use crate::http_transport::RequestDisconnect;
use crate::request_record::RequestRecord;
use crate::server::ShutdownRequest;
use axum::body::{Body, Bytes};
use axum::http::{header, HeaderValue};
use axum::response::{IntoResponse, Response};
use futures::stream::BoxStream;
use futures::StreamExt;
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use tokio::sync::{watch, OwnedSemaphorePermit, Semaphore};

/// Generations the gateway runs at once across all runtimes; the gateway's
/// HTTP admission (`gateway_admission`) is sized from it.
pub(crate) const ACTIVE_GENERATIONS: usize = 64;

#[cfg(test)]
tokio::task_local! {
    pub(super) static TEST_ADMISSION: Arc<Semaphore>;
}

/// Where a generation runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Runs {
    Here,
    InCloud,
}

/// How many generations of one kind run at once while scheduling is on. The
/// rest is kept for the other kind, so that neither can block it.
const MOST_OF_ONE_KIND: usize = ACTIVE_GENERATIONS / 4 * 3;

/// How many generations of each kind run. Counted whether or not scheduling is
/// on, so that it is right when it is turned on.
#[derive(Debug, Default)]
pub(super) struct Shares {
    here: AtomicUsize,
    in_cloud: AtomicUsize,
}

impl Shares {
    fn of(&self, kind: Runs) -> &AtomicUsize {
        match kind {
            Runs::Here => &self.here,
            Runs::InCloud => &self.in_cloud,
        }
    }

    /// One more, unless `most` of this kind run already.
    pub(super) fn enter(self: &Arc<Self>, kind: Runs, most: Option<usize>) -> Option<Share> {
        let ran = self.of(kind).fetch_add(1, Ordering::AcqRel);
        // Given back when it is dropped.
        let share = Share(self.clone(), kind);
        most.is_none_or(|most| ran < most).then_some(share)
    }
}

/// One generation in the count of its kind.
#[derive(Debug)]
pub(super) struct Share(Arc<Shares>, Runs);

impl Drop for Share {
    fn drop(&mut self) {
        self.0.of(self.1).fetch_sub(1, Ordering::AcqRel);
    }
}

/// A place among the generations that run at once.
#[derive(Debug)]
pub(super) struct Permit {
    _all: OwnedSemaphorePermit,
    _of_its_kind: Option<Share>,
}

#[cfg(test)]
impl From<OwnedSemaphorePermit> for Permit {
    fn from(all: OwnedSemaphorePermit) -> Self {
        Self {
            _all: all,
            _of_its_kind: None,
        }
    }
}

/// A place for one more generation. `shares`: scheduling is on, so each kind
/// leaves some places to the other.
pub(super) fn try_admit(kind: Runs, shares: bool) -> Result<Permit, ()> {
    static SHARES: OnceLock<Arc<Shares>> = OnceLock::new();
    let most = shares.then_some(MOST_OF_ONE_KIND);
    let share = SHARES.get_or_init(Arc::default).enter(kind, most);
    Ok(Permit {
        _of_its_kind: Some(share.ok_or(())?),
        _all: try_admit_one()?,
    })
}

fn try_admit_one() -> Result<OwnedSemaphorePermit, ()> {
    static ADMISSION: OnceLock<Arc<Semaphore>> = OnceLock::new();
    let semaphore = ADMISSION
        .get_or_init(|| Arc::new(Semaphore::new(ACTIVE_GENERATIONS)))
        .clone();
    #[cfg(test)]
    let semaphore = TEST_ADMISSION.try_with(Clone::clone).unwrap_or(semaphore);
    semaphore.try_acquire_owned().map_err(|_| ())
}

pub(super) struct GenerationTransport {
    pub(super) disconnect: Option<RequestDisconnect>,
    pub(super) shutdown: ShutdownRequest,
    pub(super) session_stop: Option<watch::Receiver<bool>>,
    /// The engine that generates, to say why it is gone if it dies.
    pub(super) engine: Option<EngineWatch>,
    // Held through headers, streaming body, finite buffering, and disposal.
    pub(super) _permit: Permit,
}

/// A shallow view of cancellation signals; it owns no transport or permit.
#[derive(Clone)]
pub(super) struct GenerationCancellation {
    disconnect: Option<RequestDisconnect>,
    shutdown: ShutdownRequest,
    session_stop: Option<watch::Receiver<bool>>,
    pub(super) engine: Option<EngineWatch>,
}
impl GenerationCancellation {
    pub(super) async fn cancelled(&mut self) {
        await_cancellation(
            self.disconnect.clone(),
            self.shutdown.clone(),
            &mut self.session_stop,
        )
        .await;
    }
}

impl GenerationTransport {
    pub(super) fn cancellation(&self) -> GenerationCancellation {
        GenerationCancellation {
            disconnect: self.disconnect.clone(),
            shutdown: self.shutdown.clone(),
            session_stop: self.session_stop.clone(),
            engine: self.engine.clone(),
        }
    }
    pub(super) async fn cancelled(&mut self) {
        await_cancellation(
            self.disconnect.clone(),
            self.shutdown.clone(),
            &mut self.session_stop,
        )
        .await;
    }
}
async fn await_cancellation(
    disconnect: Option<RequestDisconnect>,
    shutdown: ShutdownRequest,
    session_stop: &mut Option<watch::Receiver<bool>>,
) {
    tokio::select! {
        () = async { match disconnect { Some(disconnect) => disconnect.disconnected().await, None => std::future::pending().await } } => {}
        () = shutdown.requested() => {}
        () = async { match session_stop.as_mut() {
            Some(receiver) => loop { if *receiver.borrow_and_update() || receiver.changed().await.is_err() { break; } },
            None => std::future::pending().await,
        } } => {}
    }
}

/// Forward a provider's event stream as it arrives. With `echo`, each
/// `data:` event's `model` becomes the ID the client requested. The record of
/// `caller` is told when the lifetime ends the stream. When the engine died,
/// an `error` event with the reason precedes the broken end.
pub(super) fn progressive_response(
    response: reqwest::Response,
    lifetime: GenerationTransport,
    max_bytes: usize,
    echo: Option<SseModelEcho>,
    caller: Caller,
) -> Response {
    let status = response.status();
    let content_type = response.headers().get(header::CONTENT_TYPE).cloned();
    let stream = futures::stream::try_unfold(
        (
            Upstream::Open(Box::pin(response.bytes_stream())),
            lifetime,
            0usize,
            echo,
            caller,
            SentEnd::default(),
        ),
        move |(upstream, mut lifetime, count, mut echo, caller, mut sent)| async move {
            let mut stream = match upstream {
                Upstream::Open(stream) => stream,
                // The provider's end was seen; the echo's held line was flushed.
                Upstream::Ended => return Ok(None),
                Upstream::Lost => {
                    // The server drops what it has not written when the body
                    // fails, so the last event gets a turn to be written first.
                    tokio::task::yield_now().await;
                    return Err(transport_error());
                }
            };
            let chunk = tokio::select! {
                biased;
                () = lifetime.cancelled() => {
                    caller.record(RequestRecord::stopped);
                    let event = match stopped_event(&lifetime, &sent) {
                        Some(event) => Some(event),
                        None => engine_exit_event(&lifetime, &sent).await,
                    };
                    let Some(event) = event else {
                        return Err(transport_error());
                    };
                    return Ok(Some((event, (Upstream::Lost, lifetime, count, echo, caller, sent))));
                }
                chunk = stream.next() => chunk,
            };
            match chunk {
                None => match echo.as_mut().map(SseModelEcho::finish) {
                    Some(rest) if !rest.is_empty() => Ok(Some((
                        Bytes::from(rest),
                        (Upstream::Ended, lifetime, count, echo, caller, sent),
                    ))),
                    _ => Ok(None),
                },
                // The bound counts the provider's bytes, before any echo.
                Some(Ok(chunk)) if count.saturating_add(chunk.len()) <= max_bytes => {
                    let count = count + chunk.len();
                    let chunk = match echo.as_mut() {
                        Some(echo) => Bytes::from(echo.push(&chunk)),
                        None => chunk,
                    };
                    sent.push(&chunk);
                    let upstream = Upstream::Open(stream);
                    Ok(Some((
                        chunk,
                        (upstream, lifetime, count, echo, caller, sent),
                    )))
                }
                Some(Ok(_)) => Err(transport_error()),
                Some(Err(_)) => match engine_exit_event(&lifetime, &sent).await {
                    Some(event) => Ok(Some((
                        event,
                        (Upstream::Lost, lifetime, count, echo, caller, sent),
                    ))),
                    None => Err(transport_error()),
                },
            }
        },
    );
    let mut response = (status, Body::from_stream(stream)).into_response();
    if let Some(content_type) = content_type {
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, content_type);
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}

/// Where a forwarded event stream stands.
enum Upstream {
    Open(BoxStream<'static, reqwest::Result<Bytes>>),
    Ended,
    Lost,
}

/// The last bytes sent of an event stream, to know whether an event is open.
#[derive(Default)]
pub(super) struct SentEnd(Vec<u8>);

impl SentEnd {
    pub(super) fn push(&mut self, chunk: &[u8]) {
        self.0.extend(&chunk[chunk.len().saturating_sub(4)..]);
        self.0.drain(..self.0.len().saturating_sub(4));
    }

    /// Nothing was sent, or a blank line ended the last event.
    pub(super) fn is_whole(&self) -> bool {
        self.0.is_empty() || self.0.ends_with(b"\n\n") || self.0.ends_with(b"\r\n\r\n")
    }
}

/// The `error` event for a stream that the owner ended with its model. `None`
/// when that is not so, or when it would land inside an unfinished event.
fn stopped_event(lifetime: &GenerationTransport, sent: &SentEnd) -> Option<Bytes> {
    let stopped = lifetime.disconnect.as_ref()?.is_stopped();
    (stopped && sent.is_whole()).then(|| {
        let error = serde_json::json!({"error": {
            "message": "the owner of this Pumas stopped the model before the answer was complete",
            "type": "pumas_error",
            "code": "cancelled",
        }});
        Bytes::from(format!("data: {error}\n\n"))
    })
}

/// The `error` event for a stream whose engine died, in the shape of the
/// OpenAI routes. `None` when the engine is not gone, or when the event would
/// land inside an unfinished one.
async fn engine_exit_event(lifetime: &GenerationTransport, sent: &SentEnd) -> Option<Bytes> {
    let reason = lifetime
        .engine
        .as_ref()
        .filter(|_| sent.is_whole())?
        .exit_reason();
    let error = serde_json::json!({"error": {
        "message": reason.await?,
        "type": "pumas_error",
        "code": "transport_lost",
    }});
    Some(Bytes::from(format!("data: {error}\n\n")))
}

fn transport_error() -> io::Error {
    io::Error::other("generation response incomplete; outcome unknown")
}
