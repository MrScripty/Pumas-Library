//! Process-owned HTTP/1 connections and request tasks.
//!
//! Axum owns routing and protocol extraction; Hyper owns framing. We retain
//! connections ourselves because a shutdown deadline closes sockets first and
//! stops the handlers that are still running only after they had time to react.

use crate::http_rejection::HttpRejection;
use crate::server::ShutdownRequest;
use axum::{body::Body, response::IntoResponse, Router};
use hyper::{body::Incoming, Request, Response};
use hyper_util::rt::TokioIo;
use std::collections::BTreeSet;
use std::convert::Infallible;
use std::future::Future;
use std::io;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, watch, OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinSet;
use tokio::time::Instant;
use tower::ServiceExt;

const REQUEST_QUEUE_CAPACITY: usize = 64;
/// The `Server` header on every response: an RFC 9110 product token, so a
/// client can tell it is talking to Pumas and which release. A response
/// proxied from a runtime carries it too; Pumas is the server it reached.
pub(crate) const SERVER: &str = concat!("Pumas/", env!("CARGO_PKG_VERSION"));
/// Open-connection bound. It covers the desktop's event streams, up to 64
/// owner-retention bodies and 64 in-flight requests with room to spare; a
/// connection beyond it is refused with a reason instead of being queued.
pub(crate) const MAX_OPEN_CONNECTIONS: usize = 256;
/// Time a connection may take to send a request head, including while it is
/// idle between keep-alive requests. Response streaming is not limited.
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Transport resource bounds for accepted connections.
#[derive(Clone, Copy)]
pub(crate) struct ConnectionPolicy {
    pub(crate) max_connections: usize,
    pub(crate) header_read_timeout: Duration,
    /// The largest request head; Hyper's own bound when absent.
    pub(crate) max_head_bytes: Option<usize>,
}

impl Default for ConnectionPolicy {
    fn default() -> Self {
        Self {
            max_connections: MAX_OPEN_CONNECTIONS,
            header_read_timeout: HEADER_READ_TIMEOUT,
            max_head_bytes: None,
        }
    }
}
// Transport recovery cadence, not an admitted-request or shutdown deadline.
const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_secs(1);
pub(crate) const DEFAULT_HTTP_SHUTDOWN_GRACE_MS: u64 = 10_000;
/// Time a handler whose caller is gone has left once shutdown is requested. It
/// lets one that watches [`RequestDisconnect`] end by itself. With the default
/// grace, shutdown stays well inside the 30 seconds the desktop waits before
/// it kills Pumas.
const HANDLER_STOP_GRACE: Duration = Duration::from_secs(5);

/// Lifecycle policy, not an ordinary request or generation timeout.
#[derive(Clone, Copy)]
pub(crate) struct HttpShutdownPolicy {
    grace: Duration,
}

impl HttpShutdownPolicy {
    pub(crate) fn from_millis(milliseconds: u64) -> anyhow::Result<Self> {
        if !(1..=3_600_000).contains(&milliseconds) {
            anyhow::bail!("HTTP shutdown grace must be between 1 and 3600000 milliseconds");
        }
        Ok(Self {
            grace: Duration::from_millis(milliseconds),
        })
    }
}

impl Default for HttpShutdownPolicy {
    fn default() -> Self {
        Self {
            grace: Duration::from_millis(DEFAULT_HTTP_SHUTDOWN_GRACE_MS),
        }
    }
}

struct OwnedRequest {
    request: Request<Incoming>,
    response: oneshot::Sender<Response<Body>>,
}

/// Request-local notification. Only handlers whose owned work is safe to
/// cancel opt in; the transport continues supervising every admitted handler.
#[derive(Clone)]
pub struct RequestDisconnect {
    _signal: watch::Receiver<bool>,
    /// The owner stops the model that the request runs on. That ends the request
    /// as its caller's leaving does, so every handler that heeds one heeds both.
    _stop: watch::Sender<bool>,
}

impl RequestDisconnect {
    fn new(signal: watch::Receiver<bool>) -> Self {
        Self {
            _signal: signal,
            _stop: watch::Sender::new(false),
        }
    }

    /// End the request, and its clones, because the owner stops its model.
    #[cfg(feature = "inference-plugins")]
    pub(crate) fn stop(&self) {
        self._stop.send_replace(true);
    }

    #[cfg(feature = "inference-plugins")]
    pub(crate) fn is_stopped(&self) -> bool {
        *self._stop.borrow()
    }

    /// A disconnect signal raised by its sender: a connector listener joins
    /// the caller's disconnect with its own cancellation.
    #[cfg(feature = "inference-plugins")]
    pub(crate) fn from_signal(signal: watch::Receiver<bool>) -> Self {
        Self::new(signal)
    }

    #[cfg(any(feature = "inference-plugins", test))]
    pub(crate) async fn disconnected(mut self) {
        let mut stop = self._stop.subscribe();
        let raised = async |signal: &mut watch::Receiver<bool>| {
            // Normal handler completion closes the sender without a loss.
            if signal.wait_for(|raised| *raised).await.is_err() {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            () = raised(&mut self._signal) => {}
            () = raised(&mut stop) => {}
        }
    }
}

/// Run one admitted handler. Losing its caller only tells it so; it is dropped
/// unfinished only when Pumas is also quitting. That drops the handler's wait,
/// not work the core owns. A handler that changes files in several steps runs
/// them in an owned task, which `PumasApi::shutdown_instance` drains.
fn spawn_request(
    tasks: &mut JoinSet<()>,
    app: Router,
    owned: OwnedRequest,
    shutdown: ShutdownRequest,
) {
    tasks.spawn(async move {
        let OwnedRequest {
            mut request,
            mut response,
        } = owned;
        let (disconnected, receiver) = watch::channel(false);
        request
            .extensions_mut()
            .insert(RequestDisconnect::new(receiver));
        let handler = app.oneshot(request.map(Body::new));
        tokio::pin!(handler);
        let result = tokio::select! {
            biased;
            () = response.closed() => {
                disconnected.send_replace(true);
                tokio::select! {
                    biased;
                    result = &mut handler => result,
                    () = async {
                        shutdown.requested().await;
                        tokio::time::sleep(HANDLER_STOP_GRACE).await;
                    } => {
                        tracing::warn!("Stopped a request that was still running at shutdown");
                        return;
                    }
                }
            }
            result = &mut handler => result,
        };
        let result = match result {
            Ok(response) => response,
            Err(never) => match never {},
        };
        let _ = response.send(result);
    });
}

/// The permit is released when the connection ends, whatever its outcome.
async fn serve_admitted_connection(
    _permit: OwnedSemaphorePermit,
    socket: impl Connection,
    requests: mpsc::Sender<OwnedRequest>,
    stopping: watch::Receiver<Option<Instant>>,
    shutdown: ShutdownRequest,
    policy: ConnectionPolicy,
) -> Result<(), &'static str> {
    serve_connection(socket, requests, stopping, shutdown, policy).await
}

async fn serve_connection(
    socket: impl Connection,
    requests: mpsc::Sender<OwnedRequest>,
    mut stopping: watch::Receiver<Option<Instant>>,
    shutdown: ShutdownRequest,
    policy: ConnectionPolicy,
) -> Result<(), &'static str> {
    let facts = socket.facts();
    let ended = socket.ended();
    tokio::pin!(ended);
    let service = hyper::service::service_fn(move |mut request: Request<Incoming>| {
        let requests = requests.clone();
        request.extensions_mut().extend(facts.clone());
        async move {
            let (response, received) = oneshot::channel();
            let response = if requests
                .send(OwnedRequest { request, response })
                .await
                .is_ok()
            {
                received
                    .await
                    .unwrap_or_else(|_| HttpRejection::HandlerLost.into_response())
            } else {
                HttpRejection::ShuttingDown.into_response()
            };
            let mut response = response;
            response.headers_mut().insert(
                hyper::header::SERVER,
                hyper::header::HeaderValue::from_static(SERVER),
            );
            Ok::<_, Infallible>(response)
        }
    });
    let mut builder = hyper::server::conn::http1::Builder::new();
    // Hyper drops its header-read deadline unless it has a timer.
    builder
        .timer(hyper_util::rt::TokioTimer::new())
        .header_read_timeout(policy.header_read_timeout);
    if let Some(bytes) = policy.max_head_bytes {
        builder.max_buf_size(bytes);
    }
    let connection = builder.serve_connection(TokioIo::new(socket), service);
    tokio::pin!(connection);
    let deadline = loop {
        if let Some(deadline) = *stopping.borrow_and_update() {
            break deadline;
        }
        tokio::select! {
            result = &mut connection => {
                if result.is_err() && shutdown.is_requested() {
                    tracing::info!("A caller left before its HTTP response during shutdown");
                }
                return Ok(());
            },
            () = &mut ended => return Ok(()),
            changed = stopping.changed() => {
                // Only the listener owner holds the sender until all tasks join.
                if changed.is_err() { return Err("HTTP connection shutdown owner disappeared"); }
            }
        }
    };
    connection.as_mut().graceful_shutdown();
    // Dropping this exact connection closes only its transport. Admitted handler
    // tasks remain in the supervisor's JoinSet and must still be observed.
    // Whether a caller received its response says nothing about the work behind
    // it, so an undelivered response is logged and never fails the receipt.
    let finished = async {
        tokio::select! {
            result = &mut connection => result,
            () = &mut ended => Ok(()),
        }
    };
    match tokio::time::timeout_at(deadline, finished).await {
        Ok(Ok(())) => {}
        Ok(Err(_)) => tracing::info!("A caller left before its HTTP response during shutdown"),
        Err(_) => {
            tracing::info!("HTTP shutdown grace expired; closed a connection still in use")
        }
    }
    Ok(())
}

/// An accepted connection, and what its listener knows and decides about it.
pub(crate) trait Connection: AsyncRead + AsyncWrite + Unpin + Send + 'static {
    /// Added to the extensions of each request on this connection. Only the
    /// listener can put them there; nothing a caller sends can.
    fn facts(&self) -> axum::http::Extensions {
        axum::http::Extensions::new()
    }

    /// Resolves when the listener ends the connection. It is then closed at
    /// once, and a request on it is told that its caller is gone.
    fn ended(&self) -> impl Future<Output = ()> + Send + 'static {
        std::future::pending()
    }

    /// Close a connection beyond the bound.
    fn refuse(self, limit: usize);
}

impl Connection for TcpStream {
    fn refuse(self, limit: usize) {
        refuse_connection(self, limit);
    }
}

/// An owned accept source: the listener's socket, one that admits and decrypts
/// first, or a test's scripted errors.
pub(crate) trait AcceptSource: Send {
    type Connection: Connection;
    fn accept(&mut self) -> impl Future<Output = io::Result<Self::Connection>> + Send;
    fn check_listener(&self) -> io::Result<()>;
}

impl AcceptSource for TcpListener {
    type Connection = TcpStream;

    async fn accept(&mut self) -> io::Result<TcpStream> {
        TcpListener::accept(self).await.map(|(socket, _)| socket)
    }

    fn check_listener(&self) -> io::Result<()> {
        self.local_addr().map(|_| ())
    }
}

/// Retry connection failures immediately and resource/unknown errors with backoff.
/// Invalid accept state or failed observation of the owned listener is terminal.
/// Even permission
/// or unsupported errors may concern an individual pending socket (for example,
/// Linux EPERM/EOPNOTSUPP), rather than prove the listener itself is unusable.
fn accept_backoff(error: &io::Error, listener: &impl AcceptSource) -> io::Result<Duration> {
    listener.check_listener()?;
    match error.kind() {
        io::ErrorKind::ConnectionRefused
        | io::ErrorKind::ConnectionAborted
        | io::ErrorKind::ConnectionReset
        | io::ErrorKind::Interrupted => Ok(Duration::ZERO),
        // EINVAL/WSAEINVAL identifies an invalid listening socket (or invalid
        // fixed accept arguments), not a pending connection failure.
        io::ErrorKind::InvalidInput => Err(io::Error::new(error.kind(), error.to_string())),
        _ => Ok(ACCEPT_ERROR_BACKOFF),
    }
}

/// Retain both explicit connection outcomes and task panics in every phase.
/// A shutdown request can race the active select after its shutdown arm polls.
fn record_connection_result(
    result: Result<Result<(), &'static str>, tokio::task::JoinError>,
    failures: &mut BTreeSet<String>,
) {
    match result {
        Ok(Ok(())) => {}
        Ok(Err(failure)) => {
            tracing::error!(failure, "HTTP connection reported incomplete cleanup");
            failures.insert(failure.to_string());
        }
        Err(_) => {
            tracing::error!(
                "HTTP connection task failed; final shutdown receipt will report failure"
            );
            failures.insert("HTTP connection task failed".to_string());
        }
    }
}

/// Serve until explicit shutdown or an unrecoverable listener failure.
///
/// Shutdown is bounded: accepted requests may finish until the policy's grace
/// expires, then their connections close, and a handler without a caller is
/// stopped [`HANDLER_STOP_GRACE`] later. Every handler is joined before this
/// returns.
pub(crate) async fn serve(
    listener: TcpListener,
    app: Router,
    shutdown: ShutdownRequest,
    policy: HttpShutdownPolicy,
) -> anyhow::Result<()> {
    serve_owned_listener(listener, app, shutdown, policy, ConnectionPolicy::default()).await
}

/// Refuse a connection beyond the bound without spawning work for it: the
/// reasoned 503 is written into the fresh socket's send buffer and the socket
/// is closed. Delivery is best effort; a client that already sent a large
/// request may observe a reset instead.
fn refuse_connection(socket: TcpStream, limit: usize) {
    let rejection = HttpRejection::ConnectionCapacity { limit };
    let body = rejection.body();
    let response = format!(
        "HTTP/1.1 {} {}\r\nserver: {SERVER}\r\ncontent-type: application/json\r\ncache-control: no-store\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}",
        rejection.status().as_u16(),
        rejection.status().canonical_reason().unwrap_or_default(),
        body.len()
    );
    // Tokio's try_* calls need reactor readiness a fresh socket does not have
    // yet; the plain non-blocking socket writes into the empty send buffer now.
    let Ok(mut socket) = socket.into_std() else {
        return;
    };
    use std::io::{Read, Write};
    // Consume what has already arrived so closing is less likely to reset.
    let mut discard = [0u8; 4096];
    let _ = socket.read(&mut discard);
    let _ = socket.write(response.as_bytes());
}

pub(crate) async fn serve_owned_listener(
    mut listener: impl AcceptSource,
    app: Router,
    shutdown: ShutdownRequest,
    policy: HttpShutdownPolicy,
    connection_policy: ConnectionPolicy,
) -> anyhow::Result<()> {
    let max_connections = connection_policy.max_connections;
    let open_connections = Arc::new(Semaphore::new(max_connections));
    let mut capacity_reported = false;
    let (send_request, mut receive_request) = mpsc::channel(REQUEST_QUEUE_CAPACITY);
    let (stop_connections, stopping) = watch::channel(None);
    let mut connections = JoinSet::new();
    let mut requests = JoinSet::new();
    // Repeated isolated failures must not grow an unbounded receipt.
    let mut failures = BTreeSet::new();
    let mut accept_not_before = Instant::now();
    loop {
        tokio::select! {
            biased;
            _ = shutdown.clone().requested() => break,
            Some(result) = requests.join_next(), if !requests.is_empty() => {
                if result.is_err() {
                    tracing::error!("HTTP handler task failed; final shutdown receipt will report failure");
                    failures.insert("HTTP handler task failed".to_string());
                }
            }
            Some(result) = connections.join_next(), if !connections.is_empty() => {
                record_connection_result(result, &mut failures);
            }
            Some(request) = receive_request.recv() => spawn_request(&mut requests, app.clone(), request, shutdown.clone()),
            accepted = async {
                // The absolute retry time survives other select branches. No
                // resource-error hot loop, and admitted work stays responsive.
                tokio::time::sleep_until(accept_not_before).await;
                listener.accept().await
            } => match accepted {
                Ok(socket) => match open_connections.clone().try_acquire_owned() {
                    Ok(permit) => {
                        capacity_reported = false;
                        connections.spawn(serve_admitted_connection(
                            permit,
                            socket,
                            send_request.clone(),
                            stopping.clone(),
                            shutdown.clone(),
                            connection_policy,
                        ));
                    }
                    Err(_) => {
                        if !std::mem::replace(&mut capacity_reported, true) {
                            tracing::warn!(max_connections, "HTTP connection bound reached; refusing new connections until one closes");
                        }
                        socket.refuse(max_connections);
                    }
                },
                Err(error) => {
                    match accept_backoff(&error, &listener) {
                        Ok(delay) => {
                            tracing::warn!(%error, ?delay, "HTTP accept failed; retaining listener and retrying");
                            accept_not_before = Instant::now() + delay;
                        }
                        Err(observation) => {
                            failures.insert(format!("HTTP listener failed: {error}; listener condition: {observation}"));
                            break;
                        }
                    }
                }
            }
        }
    }
    shutdown.request();
    drop(listener);
    drop(send_request);
    stop_connections.send_replace(Some(Instant::now() + policy.grace));
    let mut request_queue_closed = false;
    while !connections.is_empty() || !requests.is_empty() || !request_queue_closed {
        tokio::select! {
            request = receive_request.recv(), if !request_queue_closed => match request {
                Some(request) => spawn_request(&mut requests, app.clone(), request, shutdown.clone()),
                None => request_queue_closed = true,
            },
            Some(result) = requests.join_next(), if !requests.is_empty() => {
                if result.is_err() {
                    tracing::error!("HTTP handler task failed; final shutdown receipt will report failure");
                    failures.insert("HTTP handler task failed".to_string());
                }
            }
            Some(result) = connections.join_next(), if !connections.is_empty() => {
                record_connection_result(result, &mut failures);
            }
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        anyhow::bail!(failures.into_iter().collect::<Vec<_>>().join("; "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Bytes,
        routing::{get, post},
    };
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::Notify;

    async fn start(
        app: Router,
    ) -> (
        std::net::SocketAddr,
        ShutdownRequest,
        tokio::task::JoinHandle<anyhow::Result<()>>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let shutdown = ShutdownRequest::default();
        let owner = tokio::spawn(serve(
            listener,
            app,
            shutdown.clone(),
            HttpShutdownPolicy::from_millis(100).unwrap(),
        ));
        (address, shutdown, owner)
    }

    #[tokio::test]
    async fn caller_loss_notifies_opted_in_handler_without_aborting_it() {
        let entered = Arc::new(Notify::new());
        let completed = Arc::new(Notify::new());
        let app = Router::new().route(
            "/hold",
            get({
                let entered = entered.clone();
                let completed = completed.clone();
                move |axum::Extension(disconnect): axum::Extension<RequestDisconnect>| {
                    let entered = entered.clone();
                    let completed = completed.clone();
                    async move {
                        entered.notify_one();
                        disconnect.disconnected().await;
                        completed.notify_one();
                        "caller lost"
                    }
                }
            }),
        );
        let (address, shutdown, owner) = start(app).await;
        let mut caller = TcpStream::connect(address).await.unwrap();
        caller
            .write_all(b"GET /hold HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .unwrap();
        drop(caller);
        tokio::time::timeout(Duration::from_secs(5), completed.notified())
            .await
            .expect("HTTP owner did not notify admitted handler of actual socket loss");
        shutdown.request();
        tokio::time::timeout(Duration::from_secs(5), owner)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    /// Script failures around a real listener without changing OS resource limits.
    struct ScriptedListener {
        listener: TcpListener,
        errors: std::collections::VecDeque<Option<io::ErrorKind>>,
        attempts: Arc<std::sync::atomic::AtomicUsize>,
        attempted: Arc<Notify>,
        observation_fails: bool,
        error_gate: Option<Arc<Notify>>,
        failed: Arc<Notify>,
    }

    impl AcceptSource for ScriptedListener {
        type Connection = TcpStream;

        async fn accept(&mut self) -> io::Result<TcpStream> {
            // Keep scripted state intact if another select arm cancels this
            // pending accept. Count only an actually delivered result.
            let result = if let Some(Some(kind)) = self.errors.front().copied() {
                if let Some(gate) = &self.error_gate {
                    gate.notified().await;
                }
                Err(io::Error::from(kind))
            } else {
                self.listener.accept().await.map(|(socket, _)| socket)
            };
            self.errors.pop_front();
            self.attempts.fetch_add(1, Ordering::SeqCst);
            self.attempted.notify_one();
            if result.is_err() {
                self.failed.notify_one();
            }
            result
        }

        fn check_listener(&self) -> io::Result<()> {
            if self.observation_fails {
                Err(io::Error::from(io::ErrorKind::NotConnected))
            } else {
                self.listener.check_listener()
            }
        }
    }

    async fn scripted(errors: &[io::ErrorKind]) -> ScriptedListener {
        ScriptedListener {
            listener: TcpListener::bind("127.0.0.1:0").await.unwrap(),
            errors: errors.iter().copied().map(Some).collect(),
            attempts: Arc::default(),
            attempted: Arc::default(),
            observation_fails: false,
            error_gate: None,
            failed: Arc::default(),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn recoverable_accept_failures_retry_then_serve() {
        let listener = scripted(&[
            io::ErrorKind::ConnectionAborted,
            io::ErrorKind::ConnectionReset,
            io::ErrorKind::ConnectionRefused,
            io::ErrorKind::Interrupted,
            io::ErrorKind::OutOfMemory,
        ])
        .await;
        let mut client = TcpStream::connect(listener.listener.local_addr().unwrap())
            .await
            .unwrap();
        let started = Instant::now();
        let attempts = listener.attempts.clone();
        let attempted = listener.attempted.clone();
        let shutdown = ShutdownRequest::default();
        let owner = tokio::spawn(serve_owned_listener(
            listener,
            Router::new().route("/ok", get(|| async { "complete" })),
            shutdown.clone(),
            HttpShutdownPolicy::default(),
            ConnectionPolicy::default(),
        ));
        while attempts.load(Ordering::SeqCst) < 5 {
            attempted.notified().await;
        }
        assert_eq!(
            Instant::now(),
            started,
            "connection errors acquired a resource delay"
        );
        tokio::time::advance(ACCEPT_ERROR_BACKOFF - Duration::from_millis(1)).await;
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            5,
            "resource backoff was bypassed"
        );
        assert!(!shutdown.is_requested());
        tokio::time::advance(Duration::from_millis(1)).await;
        tokio::time::resume();
        client
            .write_all(b"GET /ok HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut response = Vec::new();
        client.read_to_end(&mut response).await.unwrap();
        assert!(String::from_utf8(response).unwrap().contains("complete"));
        assert!(attempts.load(Ordering::SeqCst) >= 6);
        shutdown.request();
        owner.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn admitted_handler_completes_while_accept_is_backing_off() {
        let mut listener = scripted(&[]).await;
        listener.errors = [None, Some(io::ErrorKind::Other)].into_iter().collect();
        let gate = Arc::new(Notify::new());
        listener.error_gate = Some(gate.clone());
        let failed = listener.failed.clone();
        let attempts = listener.attempts.clone();
        let mut client = TcpStream::connect(listener.listener.local_addr().unwrap())
            .await
            .unwrap();
        client
            .write_all(b"GET /hold HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let completed = Arc::new(Notify::new());
        let app = Router::new().route(
            "/hold",
            get({
                let entered = entered.clone();
                let release = release.clone();
                let completed = completed.clone();
                move || {
                    let entered = entered.clone();
                    let release = release.clone();
                    let completed = completed.clone();
                    async move {
                        entered.notify_one();
                        release.notified().await;
                        completed.notify_one();
                        "complete"
                    }
                }
            }),
        );
        let shutdown = ShutdownRequest::default();
        let owner = tokio::spawn(serve_owned_listener(
            listener,
            app,
            shutdown.clone(),
            HttpShutdownPolicy::default(),
            ConnectionPolicy::default(),
        ));
        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .unwrap();
        // Real I/O is registered and the handler is already admitted. Pause
        // only around notification-driven work, not a kernel readiness wait.
        tokio::time::pause();
        let started = Instant::now();
        gate.notify_one();
        failed.notified().await;
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        release.notify_one();
        completed.notified().await;
        assert_eq!(Instant::now(), started, "handler waited for accept backoff");
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        tokio::time::resume();
        shutdown.request();
        let mut response = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), client.read_to_end(&mut response))
            .await
            .unwrap()
            .unwrap();
        assert!(String::from_utf8(response).unwrap().contains("complete"));
        owner.await.unwrap().unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_interrupts_resource_backoff_without_waiting_or_retrying() {
        let listener = scripted(&[io::ErrorKind::Other]).await;
        let attempts = listener.attempts.clone();
        let attempted = listener.attempted.clone();
        let shutdown = ShutdownRequest::default();
        let started = Instant::now();
        let owner = tokio::spawn(serve_owned_listener(
            listener,
            Router::new(),
            shutdown.clone(),
            HttpShutdownPolicy::default(),
            ConnectionPolicy::default(),
        ));
        attempted.notified().await;
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        shutdown.request();
        owner.await.unwrap().unwrap();
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert_eq!(Instant::now(), started);
    }

    #[tokio::test]
    async fn healthy_listener_retries_ambiguous_pending_socket_errors() {
        let listener = scripted(&[]).await;
        for kind in [
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::NotConnected,
            io::ErrorKind::Unsupported,
        ] {
            assert_eq!(
                accept_backoff(&io::Error::from(kind), &listener).unwrap(),
                ACCEPT_ERROR_BACKOFF
            );
        }
    }

    #[tokio::test]
    async fn invalid_accept_state_fails_receipt() {
        let listener = scripted(&[io::ErrorKind::InvalidInput]).await;
        let shutdown = ShutdownRequest::default();
        let error = serve_owned_listener(
            listener,
            Router::new(),
            shutdown.clone(),
            HttpShutdownPolicy::default(),
            ConnectionPolicy::default(),
        )
        .await
        .unwrap_err();
        assert!(shutdown.is_requested());
        assert!(error.to_string().contains("HTTP listener failed"));
    }

    #[tokio::test]
    async fn unobservable_listener_fails_receipt() {
        let mut listener = scripted(&[io::ErrorKind::Other]).await;
        listener.observation_fails = true;
        let shutdown = ShutdownRequest::default();
        let error = serve_owned_listener(
            listener,
            Router::new(),
            shutdown.clone(),
            HttpShutdownPolicy::default(),
            ConnectionPolicy::default(),
        )
        .await
        .unwrap_err();
        assert!(shutdown.is_requested());
        assert!(error.to_string().contains("HTTP listener failed"));
    }

    #[test]
    fn ready_connection_failure_is_retained_before_or_during_drain() {
        // Both supervisor phases use this same collector. A request becoming
        // ready after the active shutdown arm polls cannot erase an explicit
        // connection error just because its JoinHandle completed successfully.
        let mut failures = BTreeSet::new();
        record_connection_result(Ok(Err("response completion unconfirmed")), &mut failures);
        record_connection_result(Ok(Ok(())), &mut failures);
        record_connection_result(Ok(Err("response completion unconfirmed")), &mut failures);
        assert_eq!(
            failures.into_iter().collect::<Vec<_>>(),
            ["response completion unconfirmed"]
        );
    }

    #[tokio::test]
    async fn connections_beyond_the_bound_are_refused_with_a_reason_and_slow_heads_close() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let shutdown = ShutdownRequest::default();
        let owner = tokio::spawn(serve_owned_listener(
            listener,
            Router::new().route("/ok", get(|| async { "complete" })),
            shutdown.clone(),
            HttpShutdownPolicy::from_millis(100).unwrap(),
            ConnectionPolicy {
                max_connections: 1,
                header_read_timeout: Duration::from_millis(300),
                ..ConnectionPolicy::default()
            },
        ));
        // The first connection holds the only slot by sending a partial head.
        let mut held = TcpStream::connect(address).await.unwrap();
        held.write_all(b"GET /ok HTTP/1.1\r\nHost: 127.0.0.1\r\n")
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let mut refused = TcpStream::connect(address).await.unwrap();
        let mut reply = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), refused.read_to_end(&mut reply))
            .await
            .unwrap()
            .unwrap();
        let reply = String::from_utf8(reply).unwrap();
        assert!(reply.starts_with("HTTP/1.1 503 "), "{reply}");
        assert!(reply.contains("cache-control: no-store"), "{reply}");
        assert!(reply.contains(&format!("server: {SERVER}\r\n")), "{reply}");
        let body: serde_json::Value =
            serde_json::from_str(reply.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(body["error"]["code"], "connection_capacity");
        assert!(body["error"]["message"].as_str().unwrap().contains('1'));
        // The silent head is closed at its deadline, which frees the slot.
        let mut rest = Vec::new();
        let closed =
            tokio::time::timeout(Duration::from_secs(5), held.read_to_end(&mut rest)).await;
        assert!(closed.is_ok(), "a stalled request head must be closed");
        let ok = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(response) = reqwest::Client::builder()
                    .no_proxy()
                    .build()
                    .unwrap()
                    .get(format!("http://{address}/ok"))
                    .send()
                    .await
                {
                    if response.status() == reqwest::StatusCode::OK {
                        return response.text().await.unwrap();
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(ok, "complete");
        shutdown.request();
        owner.await.unwrap().unwrap();
    }

    #[test]
    fn server_header_is_the_pumas_product_token_and_release() {
        // RFC 9110 `product = token ["/" product-version]`; clients match
        // the product exactly.
        let (product, version) = SERVER.split_once('/').unwrap();
        assert_eq!(product, "Pumas");
        assert_eq!(version, env!("CARGO_PKG_VERSION"));
        assert!(!version.is_empty());
        assert!(version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c)));
    }

    #[tokio::test]
    async fn every_response_names_pumas_as_its_server() {
        let app = Router::new().route(
            "/proxied",
            // A runtime's own `Server` header does not reach the client.
            get(|| async { ([(hyper::header::SERVER, "llama.cpp")], "proxied") }),
        );
        let (address, shutdown, owner) = start(app).await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for path in ["/proxied", "/missing"] {
            let response = client
                .get(format!("http://{address}{path}"))
                .send()
                .await
                .unwrap();
            let servers: Vec<_> = response
                .headers()
                .get_all(reqwest::header::SERVER)
                .iter()
                .collect();
            assert_eq!(servers, [SERVER], "{path}");
        }
        shutdown.request();
        owner.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn isolated_handler_panic_keeps_service_and_failed_final_receipt() {
        let app = Router::new()
            .route(
                "/panic",
                get(|| async {
                    panic!("synthetic isolated handler panic");
                    #[allow(unreachable_code)]
                    "unreachable"
                }),
            )
            .route("/ok", get(|| async { "complete" }));
        let (address, shutdown, owner) = start(app).await;
        let client = reqwest::Client::new();
        let response = client
            .get(format!("http://{address}/panic"))
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            axum::http::StatusCode::INTERNAL_SERVER_ERROR
        );
        let body: serde_json::Value = response.json().await.unwrap();
        assert_eq!(body["error"]["code"], "handler_lost");
        assert!(!shutdown.is_requested());
        assert_eq!(
            client
                .get(format!("http://{address}/ok"))
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap(),
            "complete"
        );
        shutdown.request();
        let error = owner.await.unwrap().unwrap_err();
        assert!(error.to_string().contains("HTTP handler task failed"));
    }

    #[tokio::test]
    async fn isolated_connection_panic_keeps_service_and_failed_final_receipt() {
        let app = Router::new()
            .route(
                "/panic",
                get(|| async {
                    Body::from_stream(futures::stream::poll_fn(
                        |_| -> std::task::Poll<Option<Result<Bytes, Infallible>>> {
                            panic!("synthetic isolated response-body panic")
                        },
                    ))
                }),
            )
            .route("/ok", get(|| async { "complete" }));
        let (address, shutdown, owner) = start(app).await;
        let client = reqwest::Client::new();
        if let Ok(response) = client.get(format!("http://{address}/panic")).send().await {
            assert!(response.bytes().await.is_err());
        }
        assert!(!shutdown.is_requested());
        assert_eq!(
            client
                .get(format!("http://{address}/ok"))
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap(),
            "complete"
        );
        shutdown.request();
        let error = owner.await.unwrap().unwrap_err();
        assert!(error.to_string().contains("HTTP connection task failed"));
    }

    #[test]
    fn lifecycle_policy_rejects_zero_and_unbounded_grace() {
        assert!(HttpShutdownPolicy::from_millis(0).is_err());
        assert!(HttpShutdownPolicy::from_millis(3_600_001).is_err());
        assert!(HttpShutdownPolicy::from_millis(10_000).is_ok());
    }

    /// A handler nobody waits for, before or after quitting starts, cannot
    /// keep Pumas running, and stopping it is a clean shutdown.
    #[tokio::test]
    async fn a_running_request_is_stopped_at_shutdown_with_or_without_its_caller() {
        for caller_stays in [false, true] {
            let entered = Arc::new(Notify::new());
            // Dropped with the handler, whether it finished or was stopped.
            let running = Arc::new(());
            let app = Router::new().route(
                "/hold",
                get({
                    let entered = entered.clone();
                    let running = running.clone();
                    move || {
                        let entered = entered.clone();
                        let running = running.clone();
                        async move {
                            entered.notify_one();
                            std::future::pending::<()>().await;
                            drop(running);
                            "unreachable"
                        }
                    }
                }),
            );
            let (address, shutdown, owner) = start(app).await;
            let mut caller = TcpStream::connect(address).await.unwrap();
            caller
                .write_all(b"GET /hold HTTP/1.1\r\nHost: localhost\r\n\r\n")
                .await
                .unwrap();
            tokio::time::timeout(Duration::from_secs(5), entered.notified())
                .await
                .unwrap();
            shutdown.request();
            let caller = caller_stays.then_some(caller);
            tokio::time::timeout(HANDLER_STOP_GRACE + Duration::from_secs(10), owner)
                .await
                .expect("a running request must not hold up shutdown")
                .unwrap()
                .unwrap_or_else(|error| panic!("caller_stays={caller_stays}: {error}"));
            assert_eq!(
                Arc::strong_count(&running),
                1,
                "the handler was left running"
            );
            drop(caller);
        }
    }

    #[tokio::test]
    async fn partial_request_body_is_closed_at_shutdown_grace() {
        let admitted = Arc::new(Notify::new());
        let observed = admitted.clone();
        let app = Router::new()
            .route("/body", post(|_: Bytes| async { "complete" }))
            .layer(axum::middleware::from_fn(
                move |request: axum::extract::Request, next: axum::middleware::Next| {
                    let observed = observed.clone();
                    async move {
                        observed.notify_one();
                        next.run(request).await
                    }
                },
            ));
        let (address, shutdown, owner) = start(app).await;
        let mut client = TcpStream::connect(address).await.unwrap();
        client
            .write_all(b"POST /body HTTP/1.1\r\nHost: localhost\r\nContent-Length: 10\r\n\r\nx")
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), admitted.notified())
            .await
            .unwrap();
        shutdown.request();
        tokio::time::timeout(Duration::from_secs(5), owner)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let mut remaining = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), client.read_to_end(&mut remaining))
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn forced_connection_close_does_not_drop_admitted_handler() {
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let completed = Arc::new(AtomicBool::new(false));
        let app = Router::new().route(
            "/hold",
            get({
                let entered = entered.clone();
                let release = release.clone();
                let completed = completed.clone();
                move || {
                    let entered = entered.clone();
                    let release = release.clone();
                    let completed = completed.clone();
                    async move {
                        entered.notify_one();
                        release.notified().await;
                        completed.store(true, Ordering::Release);
                        "complete"
                    }
                }
            }),
        );
        let (address, shutdown, mut owner) = start(app).await;
        let mut client = TcpStream::connect(address).await.unwrap();
        client
            .write_all(b"GET /hold HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .unwrap();
        shutdown.request();
        // Observe the actual socket closure before releasing the owned handler.
        let mut remaining = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), client.read_to_end(&mut remaining))
            .await
            .unwrap()
            .unwrap();
        assert!(!completed.load(Ordering::Acquire));
        assert!(tokio::time::timeout(Duration::from_millis(25), &mut owner)
            .await
            .is_err());
        release.notify_one();
        tokio::time::timeout(Duration::from_secs(5), owner)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(completed.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn blocked_response_writer_is_closed_at_shutdown_grace() {
        let app = Router::new().route(
            "/stream",
            get(|| async {
                let chunk = Bytes::from(vec![b'x'; 1024 * 1024]);
                Body::from_stream(futures::stream::repeat(Ok::<_, Infallible>(chunk)))
            }),
        );
        let (address, shutdown, owner) = start(app).await;
        let response = reqwest::Client::new()
            .get(format!("http://{address}/stream"))
            .send()
            .await
            .unwrap();
        assert!(response.status().is_success());
        // Keep the body alive without consuming it. The connection must not make
        // shutdown wait forever on this peer's receive window.
        shutdown.request();
        tokio::time::timeout(Duration::from_secs(5), owner)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        drop(response);
    }

    #[tokio::test]
    async fn completed_response_and_idle_connection_drain_successfully() {
        let (address, shutdown, owner) =
            start(Router::new().route("/ok", get(|| async { "complete" }))).await;
        let client = reqwest::Client::new();
        assert_eq!(
            client
                .get(format!("http://{address}/ok"))
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap(),
            "complete"
        );
        shutdown.request();
        tokio::time::timeout(Duration::from_secs(5), owner)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
    #[tokio::test]
    async fn connection_error_already_ready_when_shutdown_starts_ends_cleanly() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (socket, _) = listener.accept().await.unwrap();
        client.write_all(b"\x00\r\n\r\n").await.unwrap();
        let shutdown = ShutdownRequest::default();
        shutdown.request();
        // The supervisor has not yet published a connection deadline. Even if
        // Hyper's ready error wins that notification race, it carries no work.
        let (_stop, stopping) = watch::channel(None);
        let (requests, _received) = mpsc::channel(1);
        tokio::time::timeout(
            Duration::from_secs(5),
            serve_connection(
                socket,
                requests,
                stopping,
                shutdown,
                ConnectionPolicy::default(),
            ),
        )
        .await
        .unwrap()
        .unwrap();
    }
}
