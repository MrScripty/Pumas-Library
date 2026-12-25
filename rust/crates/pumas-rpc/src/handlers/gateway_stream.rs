//! Transport ownership for admitted text generation. No detached body pump,
//! duration deadline, queue, or replay is introduced here.

use super::openai_gateway_model_echo::SseModelEcho;
use crate::access::Caller;
use crate::http_transport::RequestDisconnect;
use crate::request_record::RequestRecord;
use crate::server::ShutdownRequest;
use axum::body::{Body, Bytes};
use axum::http::{header, HeaderValue};
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use std::io;
use std::sync::{Arc, OnceLock};
use tokio::sync::{watch, OwnedSemaphorePermit, Semaphore};

/// Generations the gateway runs at once across all runtimes; the gateway's
/// HTTP admission (`gateway_admission`) is sized from it.
pub(crate) const ACTIVE_GENERATIONS: usize = 64;

#[cfg(test)]
tokio::task_local! {
    pub(super) static TEST_ADMISSION: Arc<Semaphore>;
}

pub(super) fn try_admit() -> Result<OwnedSemaphorePermit, ()> {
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
    // Held through headers, streaming body, finite buffering, and disposal.
    pub(super) _permit: OwnedSemaphorePermit,
}

/// A shallow view of cancellation signals; it owns no transport or permit.
#[derive(Clone)]
pub(super) struct GenerationCancellation {
    disconnect: Option<RequestDisconnect>,
    shutdown: ShutdownRequest,
    session_stop: Option<watch::Receiver<bool>>,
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
/// `caller` is told when the lifetime ends the stream.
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
            Some(response.bytes_stream()),
            lifetime,
            0usize,
            echo,
            caller,
        ),
        move |(stream, mut lifetime, count, mut echo, caller)| async move {
            // The provider's end was seen; the echo's held line was flushed.
            let Some(mut stream) = stream else {
                return Ok(None);
            };
            let chunk = tokio::select! {
                biased;
                () = lifetime.cancelled() => {
                    caller.record(RequestRecord::stopped);
                    return Err(transport_error());
                }
                chunk = stream.next() => chunk,
            };
            match chunk {
                None => match echo.as_mut().map(SseModelEcho::finish) {
                    Some(rest) if !rest.is_empty() => Ok(Some((
                        Bytes::from(rest),
                        (None, lifetime, count, echo, caller),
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
                    Ok(Some((chunk, (Some(stream), lifetime, count, echo, caller))))
                }
                Some(_) => Err(transport_error()),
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

fn transport_error() -> io::Error {
    io::Error::other("generation response incomplete; outcome unknown")
}
