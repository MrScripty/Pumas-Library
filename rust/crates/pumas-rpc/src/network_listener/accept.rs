//! From an incoming connection to one that carries requests: the bounds, the
//! check that plain HTTP stays on this computer, and the TLS handshake.

use super::addresses::LocalNetworks;
use super::admission::{Admission, Place};
use super::settings::Listen;
use crate::http_transport::{AcceptSource, Connection};
use std::future::Future as _;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Sleep;
use tokio_rustls::server::TlsStream;

/// How long a client may take for the TLS handshake.
const HANDSHAKE_WAIT: Duration = Duration::from_secs(10);
/// How long one look at this computer's networks counts for new connections.
const NETWORKS_KNOWN_FOR: Duration = Duration::from_secs(1);
/// How long a connection may go on without showing a right key. Longer than a
/// delayed answer to a wrong one, and than a look in a keychain.
const STRANGER_WAIT: Duration = Duration::from_secs(20);
/// How long a client may take nothing of its answer.
const STALL_WAIT: Duration = Duration::from_secs(30);
const ACCEPT_ERROR_WAIT: Duration = Duration::from_millis(100);
/// Closed connections are counted into one log line in this time.
const REPORT_EVERY: Duration = Duration::from_secs(60);

/// How connections are read, and the check plain ones must pass.
#[derive(Clone)]
pub(super) enum Security {
    Tls(Arc<rustls::ServerConfig>),
    /// Plain HTTP, only while neither the address nor the caller could be
    /// reached from outside this computer.
    Plain,
}

pub(super) enum Stream {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

macro_rules! either {
    ($self:ident, $stream:ident => $do:expr) => {
        match &mut $self.stream {
            Stream::Plain($stream) => $do,
            Stream::Tls($stream) => $do,
        }
    };
}

/// A connection that was admitted and can carry requests. Its place is given
/// up when it is dropped.
pub(super) struct Admitted {
    stream: Stream,
    place: Place,
    /// Runs while the client takes none of what is written.
    stalled: Option<Pin<Box<Sleep>>>,
}

impl Admitted {
    fn new(stream: Stream, place: Place) -> Self {
        Self {
            stream,
            place,
            stalled: None,
        }
    }

    /// Fail a write that has waited for too long: a client that does not read
    /// its answer would keep its model's turn from the others.
    fn unless_stalled<T>(
        &mut self,
        cx: &mut Context<'_>,
        written: Poll<io::Result<T>>,
    ) -> Poll<io::Result<T>> {
        if written.is_ready() {
            self.stalled = None;
            return written;
        }
        let stalled = self
            .stalled
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(STALL_WAIT)));
        match stalled.as_mut().poll(cx) {
            Poll::Ready(()) => Poll::Ready(Err(io::ErrorKind::TimedOut.into())),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl AsyncRead for Admitted {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        either!(this, stream => Pin::new(stream).poll_read(cx, buffer))
    }
}

impl AsyncWrite for Admitted {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let written = either!(this, stream => Pin::new(stream).poll_write(cx, buffer));
        this.unless_stalled(cx, written)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffers: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let written = either!(this, stream => Pin::new(stream).poll_write_vectored(cx, buffers));
        this.unless_stalled(cx, written)
    }

    fn is_write_vectored(&self) -> bool {
        match &self.stream {
            Stream::Plain(stream) => stream.is_write_vectored(),
            Stream::Tls(stream) => stream.is_write_vectored(),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let written = either!(this, stream => Pin::new(stream).poll_flush(cx));
        this.unless_stalled(cx, written)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        either!(this, stream => Pin::new(stream).poll_shutdown(cx))
    }
}

impl Connection for Admitted {
    fn facts(&self) -> axum::http::Extensions {
        let mut facts = axum::http::Extensions::new();
        facts.insert(self.place.control().clone());
        facts
    }

    fn ended(&self) -> impl std::future::Future<Output = ()> + Send + 'static {
        let control = self.place.control().clone();
        async move {
            let mut ended = std::pin::pin!(control.ended());
            tokio::select! {
                () = &mut ended => return,
                () = tokio::time::sleep(STRANGER_WAIT) => {}
            }
            if !control.is_strange() {
                ended.await;
            }
        }
    }

    /// The transport's bound is above this listener's own, so this does not
    /// happen; dropping the connection closes it.
    fn refuse(self, _limit: usize) {}
}

/// Connections ready to carry requests. A task of its own accepts and
/// handshakes, so a slow one holds up nobody.
pub(super) struct Incoming {
    ready: mpsc::Receiver<Admitted>,
    accepting: JoinHandle<()>,
}

impl Incoming {
    pub(super) fn new(
        listener: TcpListener,
        security: Security,
        listen: &Listen,
        admission: Arc<Admission>,
    ) -> Self {
        let (send, ready) = mpsc::channel(1);
        Self {
            ready,
            accepting: tokio::spawn(accept(listener, security, listen.clone(), admission, send)),
        }
    }
}

impl Drop for Incoming {
    fn drop(&mut self) {
        // Also frees the port, and ends the handshakes under way.
        self.accepting.abort();
    }
}

impl AcceptSource for Incoming {
    type Connection = Admitted;

    async fn accept(&mut self) -> io::Result<Admitted> {
        self.ready
            .recv()
            .await
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))
    }

    fn check_listener(&self) -> io::Result<()> {
        if self.accepting.is_finished() {
            return Err(io::Error::other("the network listener stopped"));
        }
        Ok(())
    }
}

async fn accept(
    listener: TcpListener,
    security: Security,
    listen: Listen,
    admission: Arc<Admission>,
    ready: mpsc::Sender<Admitted>,
) {
    let mut handshakes = JoinSet::new();
    let mut networks = Networks::default();
    let mut closed = Closed::default();
    loop {
        while handshakes.try_join_next().is_some() {}
        let (socket, peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(error) => {
                // One connection's failure, or too many open files: neither
                // ends the listener.
                tracing::debug!(%error, "a network connection was not accepted");
                tokio::time::sleep(ACCEPT_ERROR_WAIT).await;
                continue;
            }
        };
        let peer = peer.ip().to_canonical();
        let Some(place) = admission.connect(peer) else {
            closed.report("too many connections had not shown an endpoint key");
            continue;
        };
        // Linux answers for a bridge's address on its other interfaces too,
        // and only callers on this computer were promised to reach it there.
        let known = networks.now().await;
        let virtual_only = known
            .plain_http_refusal(&listen.interface, listen.address)
            .is_none();
        if virtual_only && !known.is_on_this_computer(peer) {
            closed.report("only callers on this computer can use this address");
            continue;
        }
        match &security {
            Security::Tls(config) => {
                let acceptor = tokio_rustls::TlsAcceptor::from(config.clone());
                let ready = ready.clone();
                handshakes.spawn(async move {
                    let handshake = tokio::time::timeout(HANDSHAKE_WAIT, acceptor.accept(socket));
                    let shaken = tokio::select! {
                        shaken = handshake => shaken,
                        () = place.control().ended() => return,
                    };
                    if let Ok(Ok(stream)) = shaken {
                        let stream = Stream::Tls(Box::new(stream));
                        let _ = ready.send(Admitted::new(stream, place)).await;
                    }
                });
            }
            Security::Plain => {
                if !virtual_only {
                    closed.report("plain HTTP is only for callers on this computer");
                    continue;
                }
                let stream = Stream::Plain(socket);
                if ready.send(Admitted::new(stream, place)).await.is_err() {
                    return;
                }
            }
        }
    }
}

/// This computer's networks as they were a moment ago.
#[derive(Default)]
struct Networks(Option<(Arc<LocalNetworks>, Instant)>);

impl Networks {
    async fn now(&mut self) -> Arc<LocalNetworks> {
        if let Some((networks, read)) = &self.0 {
            if read.elapsed() < NETWORKS_KNOWN_FOR {
                return networks.clone();
            }
        }
        let networks = Arc::new(super::read_networks().await);
        self.0 = Some((networks.clone(), Instant::now()));
        networks
    }
}

/// Says in the log why connections were closed without an answer, at most
/// once in [`REPORT_EVERY`]: a stranger must not fill it.
#[derive(Default)]
struct Closed {
    count: u64,
    reported: Option<Instant>,
}

impl Closed {
    fn report(&mut self, why: &'static str) {
        self.count += 1;
        if self.reported.is_none_or(|at| at.elapsed() >= REPORT_EVERY) {
            tracing::warn!(count = self.count, "Closed network connections: {why}");
            self.reported = Some(Instant::now());
            self.count = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt as _;

    #[tokio::test(start_paused = true)]
    async fn a_client_that_does_not_read_its_answer_is_dropped() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap());
        let (client, accepted) = tokio::join!(client, listener.accept());
        let (socket, peer) = accepted.unwrap();
        let place = Arc::new(Admission::default()).connect(peer.ip()).unwrap();
        let mut admitted = Admitted::new(Stream::Plain(socket), place);
        let begun = tokio::time::Instant::now();
        let piece = vec![0; 1024 * 1024];
        let error = loop {
            if let Err(error) = admitted.write_all(&piece).await {
                break error;
            }
        };
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(begun.elapsed() >= STALL_WAIT);
        drop(client);
    }
}
