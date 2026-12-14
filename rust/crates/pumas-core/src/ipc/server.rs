//! TCP IPC server for the primary pumas-core instance.
//!
//! Listens on `127.0.0.1:0` (OS-assigned port), accepts connections from
//! client instances, and dispatches JSON-RPC method calls to the primary state.
//!
//! # Thread Safety
//!
//! The server runs on the tokio runtime. Each connection is handled in its own
//! spawned task. The `PrimaryState` is shared via `Arc` and uses internal
//! synchronization (RwLock) for mutable access.

#[cfg(test)]
use super::protocol::read_frame;
use super::protocol::{
    read_frame_within, write_frame, FrameRead, IpcError, IpcRequest, IpcResponse, LocalIpcCommand,
    LocalIpcOperation,
};
use crate::config::RegistryConfig;
use crate::model_library::ModelLibraryUpdateSubscriber;
use crate::models::ModelLibraryUpdateNotification;
use crate::{PumasError, Result};
use futures::FutureExt;
#[cfg(test)]
use std::net::SocketAddr;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::Duration;
use tracing::{debug, error, info, warn};

type ConnectionTasks = Arc<Mutex<Vec<JoinHandle<()>>>>;

/// How long a client has to finish a frame once its first byte arrived.
/// Idle connections between frames are kept: local clients hold one
/// connection open for their lifetime.
const FRAME_COMPLETION_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a refused connection gets to receive its refusal frame.
const REFUSAL_DELIVERY_TIMEOUT: Duration = Duration::from_secs(1);

/// Admission limits for one server.
#[derive(Debug, Clone, Copy)]
struct ConnectionLimits {
    max_connections: usize,
    frame_completion: Duration,
}

impl Default for ConnectionLimits {
    fn default() -> Self {
        Self {
            max_connections: RegistryConfig::MAX_IPC_CONNECTIONS,
            frame_completion: FRAME_COMPLETION_TIMEOUT,
        }
    }
}

/// Send a connection-level error (null id) and close, without waiting
/// longer than `REFUSAL_DELIVERY_TIMEOUT` on an unresponsive peer. Remaining
/// client bytes are drained first so closing does not reset the refusal.
async fn refuse_connection(mut stream: TcpStream, error: IpcError) {
    use tokio::io::AsyncReadExt;
    let Ok(payload) = serde_json::to_vec(&IpcResponse::error(None, error)) else {
        return;
    };
    let _ = tokio::time::timeout(REFUSAL_DELIVERY_TIMEOUT, async {
        write_frame(&mut stream, &payload).await?;
        stream.shutdown().await?;
        let mut sink = [0u8; 1024];
        while stream.read(&mut sink).await? > 0 {}
        Ok::<_, PumasError>(())
    })
    .await;
}

struct ActiveConnectionGuard {
    active_connections: Arc<AtomicUsize>,
}

impl ActiveConnectionGuard {
    fn new(active_connections: Arc<AtomicUsize>) -> Self {
        Self { active_connections }
    }
}

impl Drop for ActiveConnectionGuard {
    fn drop(&mut self) {
        self.active_connections.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Handle to a running IPC server. Dropping shuts down the server.
pub struct IpcServerHandle {
    #[cfg(test)]
    pub addr: SocketAddr,
    pub port: u16,
    shutdown_tx: Option<oneshot::Sender<()>>,
    conn_shutdown_tx: watch::Sender<bool>,
    task_handle: Option<tokio::task::JoinHandle<()>>,
    connection_tasks: ConnectionTasks,
    connection_failed: Arc<AtomicBool>,
}

impl IpcServerHandle {
    /// Get the address the server is listening on.
    #[cfg(test)]
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Shut down the server gracefully.
    ///
    /// Stops accepting new connections and signals all active connection
    /// handlers to close.
    pub fn shutdown(&mut self) {
        // Signal accept loop to stop
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        // Signal all connection handlers to close
        let _ = self.conn_shutdown_tx.send(true);
    }

    /// Observe listener and every accepted dispatch before owner release.
    /// The owning shutdown coordinator must retain this future through completion.
    pub(crate) async fn shutdown_and_wait(mut self) -> Result<()> {
        self.shutdown();
        let mut failures = Vec::new();
        if let Some(task) = self.task_handle.take() {
            if let Err(error) = task.await {
                failures.push(error.to_string());
            }
        }
        let tasks: Vec<_> = self
            .connection_tasks
            .lock()
            .map_err(|_| PumasError::Other("IPC task owner poisoned".into()))?
            .drain(..)
            .collect();
        for task in tasks {
            if let Err(error) = task.await {
                failures.push(error.to_string());
            }
        }
        if self.connection_failed.load(Ordering::Acquire) {
            failures.push("an accepted IPC dispatch panicked".into());
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(PumasError::Other(format!(
                "IPC cessation unconfirmed: {}",
                failures.join("; ")
            )))
        }
    }

    #[cfg(test)]
    fn tracked_connection_tasks(&self) -> usize {
        self.connection_tasks
            .lock()
            .expect("IPC connection task lock poisoned")
            .len()
    }
}

impl Drop for IpcServerHandle {
    fn drop(&mut self) {
        self.shutdown();
        if let Some(handle) = self.task_handle.take() {
            handle.abort();
        }
        abort_connection_tasks(&self.connection_tasks);
    }
}

fn store_connection_task(tasks: &ConnectionTasks, handle: JoinHandle<()>) {
    let mut tasks = tasks.lock().expect("IPC connection task lock poisoned");
    tasks.retain(|handle| !handle.is_finished());
    tasks.push(handle);
}

fn abort_connection_tasks(tasks: &ConnectionTasks) {
    let handles: Vec<JoinHandle<()>> = tasks
        .lock()
        .expect("IPC connection task lock poisoned")
        .drain(..)
        .collect();

    for handle in handles {
        handle.abort();
    }
}

// Response delivery owns no remaining domain effect. Stop blocked transports
// without cancelling the dispatch whose result was already observed.
async fn deliver_or_stop<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    bytes: &[u8],
    shutdown: &mut watch::Receiver<bool>,
) -> Result<bool> {
    if *shutdown.borrow() {
        return Ok(false);
    }
    tokio::select! {
        result = write_frame(writer, bytes) => { result?; Ok(true) },
        _ = shutdown.changed() => Ok(false),
    }
}

/// Trait for dispatching IPC method calls to the primary state.
///
/// Implemented by `PrimaryState` to handle incoming requests.
#[async_trait::async_trait]
pub(crate) trait IpcDispatch: Send + Sync + 'static {
    /// Dispatch a JSON-RPC method call and return the result.
    async fn dispatch(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> std::result::Result<serde_json::Value, PumasError>;

    /// Optionally open a typed model-library update stream.
    async fn subscribe_model_library_update_stream_since(
        &self,
        _cursor: &str,
        _connection_token: Option<&str>,
    ) -> std::result::Result<Option<ModelLibraryUpdateSubscriber>, PumasError> {
        Ok(None)
    }
}

/// IPC server that listens for client connections.
pub(crate) struct IpcServer;

impl IpcServer {
    /// Start the IPC server on a random local port.
    ///
    /// Returns a handle that can be used to get the port and shut down the server.
    /// The server runs in background tokio tasks.
    pub async fn start<D: IpcDispatch>(dispatch: Arc<D>) -> Result<IpcServerHandle> {
        Self::start_with_limits(dispatch, ConnectionLimits::default()).await
    }

    async fn start_with_limits<D: IpcDispatch>(
        dispatch: Arc<D>,
        limits: ConnectionLimits,
    ) -> Result<IpcServerHandle> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let port = addr.port();

        info!("IPC server listening on {}", addr);

        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let (conn_shutdown_tx, conn_shutdown_rx) = watch::channel(false);
        let active_connections = Arc::new(AtomicUsize::new(0));
        let connection_tasks = Arc::new(Mutex::new(Vec::new()));
        let connection_failed = Arc::new(AtomicBool::new(false));

        let task_handle = tokio::spawn(Self::accept_loop(
            listener,
            dispatch,
            limits,
            shutdown_rx,
            conn_shutdown_rx,
            active_connections,
            connection_tasks.clone(),
            connection_failed.clone(),
        ));

        Ok(IpcServerHandle {
            #[cfg(test)]
            addr,
            port,
            shutdown_tx: Some(shutdown_tx),
            conn_shutdown_tx,
            task_handle: Some(task_handle),
            connection_tasks,
            connection_failed,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn accept_loop<D: IpcDispatch>(
        listener: TcpListener,
        dispatch: Arc<D>,
        limits: ConnectionLimits,
        mut shutdown_rx: oneshot::Receiver<()>,
        conn_shutdown_rx: watch::Receiver<bool>,
        active_connections: Arc<AtomicUsize>,
        connection_tasks: ConnectionTasks,
        connection_failed: Arc<AtomicBool>,
    ) {
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => {
                    info!("IPC server shutting down");
                    break;
                }
                accept_result = listener.accept() => {
                    match accept_result {
                        Ok((stream, peer_addr)) => {
                            let current = active_connections.load(Ordering::Relaxed);
                            if current >= limits.max_connections {
                                warn!(
                                    "Rejecting IPC connection from {}: at max capacity ({})",
                                    peer_addr,
                                    limits.max_connections
                                );
                                // Tell the client why instead of a silent EOF.
                                tokio::spawn(refuse_connection(
                                    stream,
                                    IpcError::at_capacity(limits.max_connections),
                                ));
                                continue;
                            }

                            active_connections.fetch_add(1, Ordering::Relaxed);
                            let dispatch = dispatch.clone();
                            let connection_guard = ActiveConnectionGuard::new(active_connections.clone());
                            let mut conn_shutdown = conn_shutdown_rx.clone();
                            let failed = connection_failed.clone();

                            let handle = tokio::spawn(async move {
                                debug!("IPC connection from {}", peer_addr);
                                match AssertUnwindSafe(Self::handle_connection(stream, &*dispatch, &mut conn_shutdown, limits.frame_completion)).catch_unwind().await {
                                    Ok(Ok(())) => {},
                                    Ok(Err(error)) => debug!("IPC connection {} ended: {}", peer_addr, error),
                                    Err(_) => { failed.store(true, Ordering::Release); },
                                }
                                drop(connection_guard);
                            });
                            store_connection_task(&connection_tasks, handle);
                        }
                        Err(e) => {
                            error!("IPC accept error: {}", e);
                        }
                    }
                }
            }
        }
    }

    async fn handle_connection<D: IpcDispatch>(
        mut stream: TcpStream,
        dispatch: &D,
        shutdown_rx: &mut watch::Receiver<bool>,
        frame_completion: Duration,
    ) -> Result<()> {
        let (mut reader, mut writer) = stream.split();

        loop {
            if *shutdown_rx.borrow() {
                return Ok(());
            }
            // Wait for either a frame or a shutdown signal
            let frame = tokio::select! {
                result = read_frame_within(&mut reader, frame_completion) => {
                    match result? {
                        FrameRead::Frame(f) => f,
                        FrameRead::Closed => return Ok(()), // Clean disconnect
                        FrameRead::Stalled => {
                            // Free the slot held by a peer that stopped mid-frame.
                            let response = IpcResponse::error(
                                None,
                                IpcError::stalled_frame(frame_completion),
                            );
                            let _ = tokio::time::timeout(
                                REFUSAL_DELIVERY_TIMEOUT,
                                write_frame(&mut writer, &serde_json::to_vec(&response)?),
                            )
                            .await;
                            return Ok(());
                        }
                    }
                }
                _ = shutdown_rx.changed() => {
                    return Ok(()); // Server shutting down
                }
            };

            let request = match Self::parse_request_frame(frame) {
                Ok(request) => request,
                Err(response) => {
                    let response_bytes = serde_json::to_vec(&response)?;
                    if !deliver_or_stop(&mut writer, &response_bytes, shutdown_rx).await? {
                        return Ok(());
                    }
                    continue;
                }
            };

            if LocalIpcOperation::from_wire_name(&request.method)
                == Some(LocalIpcOperation::SubscribeModelLibraryUpdateStreamSince)
            {
                match LocalIpcCommand::decode(
                    LocalIpcOperation::SubscribeModelLibraryUpdateStreamSince,
                    request.params,
                ) {
                    Ok(LocalIpcCommand::SubscribeModelLibraryUpdateStreamSince {
                        cursor,
                        connection_token,
                    }) => {
                        Self::handle_model_library_update_stream_request(
                            request.id,
                            &cursor,
                            &connection_token,
                            dispatch,
                            &mut writer,
                            shutdown_rx,
                        )
                        .await?;
                        return Ok(());
                    }
                    Ok(_) => unreachable!("stream operation decoded to a non-stream command"),
                    Err(error) => {
                        let response = IpcResponse::error(request.id, error);
                        let response_bytes = serde_json::to_vec(&response)?;
                        if !deliver_or_stop(&mut writer, &response_bytes, shutdown_rx).await? {
                            return Ok(());
                        }
                        continue;
                    }
                }
            }

            let response = Self::process_request(request, dispatch).await;

            if *shutdown_rx.borrow() {
                return Ok(());
            }
            let response_bytes = serde_json::to_vec(&response)?;
            if !deliver_or_stop(&mut writer, &response_bytes, shutdown_rx).await? {
                return Ok(());
            }
        }
    }

    fn parse_request_frame(frame: Vec<u8>) -> std::result::Result<IpcRequest, Box<IpcResponse>> {
        let request_value: serde_json::Value = serde_json::from_slice(&frame)
            .map_err(|_| Box::new(IpcResponse::error(None, IpcError::parse_error())))?;
        let request: IpcRequest = serde_json::from_value(request_value)
            .map_err(|_| Box::new(IpcResponse::error(None, IpcError::invalid_request())))?;

        if request.jsonrpc != "2.0"
            || request
                .id
                .as_ref()
                .and_then(serde_json::Value::as_u64)
                .is_none()
        {
            return Err(Box::new(IpcResponse::error(
                request.id,
                IpcError::invalid_request(),
            )));
        }

        Ok(request)
    }

    async fn process_request<D: IpcDispatch>(request: IpcRequest, dispatch: &D) -> IpcResponse {
        let Some(operation) = LocalIpcOperation::from_wire_name(&request.method) else {
            return IpcResponse::error(request.id, IpcError::method_not_found());
        };
        let command = match LocalIpcCommand::decode(operation, request.params) {
            Ok(command) => command,
            Err(error) => return IpcResponse::error(request.id, error),
        };
        let method = command.operation().wire_name();
        let params = command.into_dispatch_params();

        match dispatch.dispatch(method, params).await {
            Ok(result) => match operation.validate_outcome(result) {
                Ok(outcome) => IpcResponse::success(request.id, outcome),
                Err(error) => IpcResponse::error(request.id, error),
            },
            Err(error) => IpcResponse::error(request.id, IpcError::from_pumas(&error)),
        }
    }

    async fn handle_model_library_update_stream_request<D, W>(
        id: Option<serde_json::Value>,
        cursor: &str,
        connection_token: &str,
        dispatch: &D,
        writer: &mut W,
        shutdown_rx: &mut watch::Receiver<bool>,
    ) -> Result<()>
    where
        D: IpcDispatch,
        W: AsyncWriteExt + Unpin,
    {
        let mut subscriber = match dispatch
            .subscribe_model_library_update_stream_since(cursor, Some(connection_token))
            .await
        {
            Ok(Some(subscriber)) => subscriber,
            Ok(None) => {
                let response = IpcResponse::error(id, IpcError::method_not_found());
                let response_bytes = serde_json::to_vec(&response)?;
                if !deliver_or_stop(writer, &response_bytes, shutdown_rx).await? {
                    return Ok(());
                }
                return Ok(());
            }
            Err(error) => {
                let response = IpcResponse::error(id, IpcError::from_pumas(&error));
                let response_bytes = serde_json::to_vec(&response)?;
                if !deliver_or_stop(writer, &response_bytes, shutdown_rx).await? {
                    return Ok(());
                }
                return Ok(());
            }
        };

        let handshake = subscriber.handshake().clone();
        let response = IpcResponse::success(id.clone(), serde_json::to_value(&handshake)?);
        let response_bytes = serde_json::to_vec(&response)?;
        if !deliver_or_stop(writer, &response_bytes, shutdown_rx).await? {
            return Ok(());
        }

        if !handshake.live_stream_ready {
            return Ok(());
        }

        loop {
            if *shutdown_rx.borrow() {
                return Ok(());
            }
            let update_result = tokio::select! {
                result = subscriber.next_event() => result,
                _ = shutdown_rx.changed() => return Ok(()),
            };
            let update = match update_result {
                Ok(update) => update,
                Err(error) => {
                    let response = IpcResponse::error(id, IpcError::from_pumas(&error));
                    let response_bytes = serde_json::to_vec(&response)?;
                    if !deliver_or_stop(writer, &response_bytes, shutdown_rx).await? {
                        return Ok(());
                    }
                    return Ok(());
                }
            };
            let notification = ModelLibraryUpdateNotification {
                cursor: update.cursor.clone(),
                events: vec![update],
                stale_cursor: false,
                snapshot_required: false,
            };
            let response = IpcResponse::success(id.clone(), serde_json::to_value(notification)?);
            let response_bytes = serde_json::to_vec(&response)?;
            if !deliver_or_stop(writer, &response_bytes, shutdown_rx).await? {
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::ErrorKind;
    use tokio::time::{timeout, Duration};

    struct ContractDispatch;

    #[async_trait::async_trait]
    impl IpcDispatch for ContractDispatch {
        async fn dispatch(
            &self,
            method: &str,
            params: serde_json::Value,
        ) -> std::result::Result<serde_json::Value, PumasError> {
            assert_eq!(method, "model_library_selector_snapshot");
            assert_eq!(params["connection_token"], "test-connection-token");
            match params["request"]["search"].as_str() {
                Some("trigger-failure") => Err(PumasError::Other(
                    "private dispatch failure at /private/model".to_string(),
                )),
                Some("trigger-wrong-outcome") => Ok(serde_json::json!({ "wrong": true })),
                _ => Ok(serde_json::to_value(
                    crate::models::ModelLibrarySelectorSnapshot::empty("model-library-updates:0"),
                )?),
            }
        }
    }

    async fn start_test_server() -> Option<IpcServerHandle> {
        start_test_server_with(ConnectionLimits::default()).await
    }

    async fn start_test_server_with(limits: ConnectionLimits) -> Option<IpcServerHandle> {
        match IpcServer::start_with_limits(Arc::new(ContractDispatch), limits).await {
            Ok(handle) => Some(handle),
            Err(PumasError::Io {
                source: Some(err), ..
            }) if err.kind() == ErrorKind::PermissionDenied => {
                eprintln!("skipping IPC socket test: {}", err);
                None
            }
            Err(err) => panic!("failed to start IPC server: {}", err),
        }
    }

    #[tokio::test]
    async fn test_server_start_and_shutdown() {
        let Some(mut handle) = start_test_server().await else {
            return;
        };

        assert!(handle.port > 0);
        assert_eq!(handle.addr.ip(), std::net::Ipv4Addr::LOCALHOST);

        handle.shutdown();
    }

    #[tokio::test]
    async fn test_server_closed_contract_roundtrip() {
        let Some(mut handle) = start_test_server().await else {
            return;
        };

        // Connect as a client
        let mut stream = TcpStream::connect(handle.addr()).await.unwrap();
        let (mut reader, mut writer) = stream.split();

        let request = IpcRequest::new(
            LocalIpcOperation::ModelLibrarySelectorSnapshot,
            serde_json::json!({
                "request": { "limit": 25 },
                "connection_token": "test-connection-token",
            }),
            1,
        );
        let request_bytes = serde_json::to_vec(&request).unwrap();
        write_frame(&mut writer, &request_bytes).await.unwrap();

        // Read response
        let response_bytes = read_frame(&mut reader).await.unwrap().unwrap();
        let response: IpcResponse = serde_json::from_slice(&response_bytes).unwrap();

        assert!(response.error.is_none());
        let snapshot: crate::models::ModelLibrarySelectorSnapshot =
            serde_json::from_value(response.result.unwrap()).unwrap();
        assert_eq!(snapshot.cursor, "model-library-updates:0");

        handle.shutdown();
    }

    #[tokio::test]
    async fn connection_over_capacity_is_refused_with_a_reason() {
        let Some(mut handle) = start_test_server_with(ConnectionLimits {
            max_connections: 1,
            ..ConnectionLimits::default()
        })
        .await
        else {
            return;
        };
        let held = TcpStream::connect(handle.addr()).await.unwrap();
        // Let the server admit the first connection before the second.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let client = crate::ipc::IpcClient::connect(handle.addr(), std::process::id())
            .await
            .unwrap();
        let error = timeout(
            Duration::from_secs(5),
            client.call(
                LocalIpcOperation::ModelLibrarySelectorSnapshot,
                serde_json::json!({
                    "request": { "limit": 25 },
                    "connection_token": "test-connection-token",
                }),
            ),
        )
        .await
        .unwrap()
        .unwrap_err();
        let message = error.to_string();
        assert!(
            message.contains("limit of 1 concurrent connections"),
            "{message}"
        );
        drop(held);
        handle.shutdown();
    }

    #[tokio::test]
    async fn http_request_on_the_ipc_port_is_closed_at_once_and_frees_its_slot() {
        // The IPC port speaks length-framed JSON-RPC, not HTTP; an HTTP probe
        // reads as an oversized frame. It must be closed promptly (a reset is
        // expected: its request bytes stay unread) and never hold the slot.
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let Some(mut handle) = start_test_server_with(ConnectionLimits {
            max_connections: 1,
            ..ConnectionLimits::default()
        })
        .await
        else {
            return;
        };
        let mut http = TcpStream::connect(handle.addr()).await.unwrap();
        http.write_all(b"GET /v1/models HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .await
            .unwrap();
        let mut buffer = [0u8; 64];
        let closed = timeout(Duration::from_secs(2), http.read(&mut buffer))
            .await
            .expect("the IPC server must close an HTTP request at once");
        assert!(matches!(closed, Ok(0) | Err(_)), "{closed:?}");
        drop(http);
        let client = timeout(Duration::from_secs(5), async {
            loop {
                let client = crate::ipc::IpcClient::connect(handle.addr(), std::process::id())
                    .await
                    .unwrap();
                match client
                    .call(
                        LocalIpcOperation::ModelLibrarySelectorSnapshot,
                        serde_json::json!({
                            "request": { "limit": 25 },
                            "connection_token": "test-connection-token",
                        }),
                    )
                    .await
                {
                    Ok(result) => break result,
                    // The closed HTTP connection's slot is released as its
                    // task ends; capacity refusals before that are retried.
                    Err(error) if error.to_string().contains("concurrent connections") => {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    Err(error) => panic!("{error}"),
                }
            }
        })
        .await
        .expect("a framed client is served after the HTTP probe");
        assert!(client.get("cursor").is_some(), "{client}");
        handle.shutdown();
    }

    #[tokio::test]
    async fn stalled_frame_is_closed_with_a_reason_but_idle_connections_stay_open() {
        let Some(mut handle) = start_test_server_with(ConnectionLimits {
            frame_completion: Duration::from_millis(200),
            ..ConnectionLimits::default()
        })
        .await
        else {
            return;
        };
        // Idle between frames: still served after more than the deadline.
        let mut idle = TcpStream::connect(handle.addr()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
        let request = IpcRequest::new(
            LocalIpcOperation::ModelLibrarySelectorSnapshot,
            serde_json::json!({
                "request": { "limit": 25 },
                "connection_token": "test-connection-token",
            }),
            1,
        );
        let (mut reader, mut writer) = idle.split();
        write_frame(&mut writer, &serde_json::to_vec(&request).unwrap())
            .await
            .unwrap();
        let response: IpcResponse = serde_json::from_slice(
            &super::super::protocol::read_frame(&mut reader)
                .await
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert!(response.error.is_none());

        // A frame started and never finished is closed with a reason.
        let mut stalled = TcpStream::connect(handle.addr()).await.unwrap();
        stalled.write_all(&[0, 0]).await.unwrap();
        let (mut reader, _writer) = stalled.split();
        let response: IpcResponse = serde_json::from_slice(
            &timeout(
                Duration::from_secs(5),
                super::super::protocol::read_frame(&mut reader),
            )
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        )
        .unwrap();
        assert!(response.id.is_none());
        assert!(response
            .error
            .unwrap()
            .message
            .contains("not completed within"));
        handle.shutdown();
    }

    #[tokio::test]
    async fn test_server_error_response() {
        let Some(mut handle) = start_test_server().await else {
            return;
        };

        let mut stream = TcpStream::connect(handle.addr()).await.unwrap();
        let (mut reader, mut writer) = stream.split();

        let request = IpcRequest::new(
            LocalIpcOperation::ModelLibrarySelectorSnapshot,
            serde_json::json!({
                "request": { "search": "trigger-failure" },
                "connection_token": "test-connection-token",
            }),
            2,
        );
        let request_bytes = serde_json::to_vec(&request).unwrap();
        write_frame(&mut writer, &request_bytes).await.unwrap();

        let response_bytes = read_frame(&mut reader).await.unwrap().unwrap();
        let response: IpcResponse = serde_json::from_slice(&response_bytes).unwrap();

        assert!(response.error.is_some());
        let err = response.error.unwrap();
        assert_eq!(err.code, -32603); // Internal error
        assert_eq!(err.message, "Local IPC operation failed");
        let encoded = serde_json::to_string(&err).unwrap();
        assert!(!encoded.contains("private dispatch failure"));
        assert!(!encoded.contains("/private/model"));

        handle.shutdown();
    }

    #[tokio::test]
    async fn test_server_rejects_unknown_operation_before_dispatch() {
        let Some(mut handle) = start_test_server().await else {
            return;
        };
        let mut stream = TcpStream::connect(handle.addr()).await.unwrap();
        let (mut reader, mut writer) = stream.split();
        let request = IpcRequest::new_unchecked("list_models", serde_json::json!({}), 3);
        write_frame(&mut writer, &serde_json::to_vec(&request).unwrap())
            .await
            .unwrap();
        let response: IpcResponse =
            serde_json::from_slice(&read_frame(&mut reader).await.unwrap().unwrap()).unwrap();

        assert_eq!(response.error.unwrap().code, -32601);
        handle.shutdown();
    }

    #[tokio::test]
    async fn test_server_rejects_extra_fields_and_oversized_values() {
        let Some(mut handle) = start_test_server().await else {
            return;
        };
        let mut stream = TcpStream::connect(handle.addr()).await.unwrap();
        let (mut reader, mut writer) = stream.split();

        for (id, params) in [
            (
                4,
                serde_json::json!({
                    "request": { "limit": 25 },
                    "connection_token": "test-connection-token",
                    "unexpected": true,
                }),
            ),
            (
                5,
                serde_json::json!({
                    "request": { "limit": 1001 },
                    "connection_token": "test-connection-token",
                }),
            ),
            (
                6,
                serde_json::json!({
                    "request": { "offset": -1 },
                    "connection_token": "test-connection-token",
                }),
            ),
        ] {
            let request =
                IpcRequest::new(LocalIpcOperation::ModelLibrarySelectorSnapshot, params, id);
            write_frame(&mut writer, &serde_json::to_vec(&request).unwrap())
                .await
                .unwrap();
            let response: IpcResponse =
                serde_json::from_slice(&read_frame(&mut reader).await.unwrap().unwrap()).unwrap();
            assert_eq!(response.error.unwrap().code, -32602);
        }

        handle.shutdown();
    }

    #[tokio::test]
    async fn test_server_rejects_wrong_dispatch_outcome_type() {
        let Some(mut handle) = start_test_server().await else {
            return;
        };
        let mut stream = TcpStream::connect(handle.addr()).await.unwrap();
        let (mut reader, mut writer) = stream.split();
        let request = IpcRequest::new(
            LocalIpcOperation::ModelLibrarySelectorSnapshot,
            serde_json::json!({
                "request": { "search": "trigger-wrong-outcome" },
                "connection_token": "test-connection-token",
            }),
            7,
        );
        write_frame(&mut writer, &serde_json::to_vec(&request).unwrap())
            .await
            .unwrap();
        let response: IpcResponse =
            serde_json::from_slice(&read_frame(&mut reader).await.unwrap().unwrap()).unwrap();

        assert_eq!(response.error.unwrap().code, -32603);
        handle.shutdown();
    }

    #[tokio::test]
    async fn test_server_invalid_json_returns_parse_error() {
        let Some(mut handle) = start_test_server().await else {
            return;
        };

        let mut stream = TcpStream::connect(handle.addr()).await.unwrap();
        let (mut reader, mut writer) = stream.split();

        // Send invalid JSON
        write_frame(&mut writer, b"not valid json").await.unwrap();

        let response_bytes = read_frame(&mut reader).await.unwrap().unwrap();
        let response: IpcResponse = serde_json::from_slice(&response_bytes).unwrap();

        assert!(response.error.is_some());
        assert_eq!(response.error.unwrap().code, -32700);

        handle.shutdown();
    }

    #[tokio::test]
    async fn test_server_distinguishes_invalid_envelope_from_invalid_params() {
        let Some(mut handle) = start_test_server().await else {
            return;
        };
        let mut stream = TcpStream::connect(handle.addr()).await.unwrap();
        let (mut reader, mut writer) = stream.split();
        let cases = [
            (
                serde_json::json!({
                    "jsonrpc": "1.0",
                    "method": "model_library_selector_snapshot",
                    "params": {
                        "request": {},
                        "connection_token": "test-connection-token",
                    },
                    "id": 8,
                }),
                -32600,
            ),
            (
                serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "model_library_selector_snapshot",
                    "params": {
                        "request": {},
                        "connection_token": "test-connection-token",
                    },
                    "id": 9,
                    "unexpected": true,
                }),
                -32600,
            ),
            (
                serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "model_library_selector_snapshot",
                    "params": null,
                    "id": 10,
                }),
                -32602,
            ),
        ];

        for (request, expected_code) in cases {
            write_frame(&mut writer, &serde_json::to_vec(&request).unwrap())
                .await
                .unwrap();
            let response: IpcResponse =
                serde_json::from_slice(&read_frame(&mut reader).await.unwrap().unwrap()).unwrap();
            assert_eq!(response.error.unwrap().code, expected_code);
        }

        handle.shutdown();
    }

    #[tokio::test]
    async fn test_server_drop_aborts_tracked_connection_tasks() {
        let Some(handle) = start_test_server().await else {
            return;
        };

        let mut stream = TcpStream::connect(handle.addr()).await.unwrap();
        timeout(Duration::from_secs(1), async {
            loop {
                if handle.tracked_connection_tasks() > 0 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("connection task should be tracked");

        drop(handle);

        let read_result = timeout(Duration::from_secs(1), read_frame(&mut stream)).await;
        assert!(read_result.is_ok(), "connection should close after drop");
    }
}

#[cfg(test)]
mod shutdown_receipt_tests {
    use super::*;
    use crate::ipc::protocol::LocalIpcOperation;
    use crate::ipc::IpcClient;
    use std::sync::atomic::AtomicBool;

    struct GatedDispatch {
        started: Mutex<Option<oneshot::Sender<()>>>,
        release: tokio::sync::Notify,
        settled: AtomicBool,
    }
    #[async_trait::async_trait]
    impl IpcDispatch for GatedDispatch {
        async fn dispatch(&self, _: &str, _: serde_json::Value) -> Result<serde_json::Value> {
            self.started
                .lock()
                .unwrap()
                .take()
                .unwrap()
                .send(())
                .unwrap();
            self.release.notified().await;
            self.settled.store(true, Ordering::Release);
            Ok(serde_json::to_value(
                crate::models::ModelLibrarySelectorSnapshot::empty("fixture"),
            )?)
        }
    }

    #[tokio::test]
    async fn ipc_cessation_waits_for_admitted_dispatch_and_closes_its_connection() {
        let (started_tx, started_rx) = oneshot::channel();
        let dispatch = Arc::new(GatedDispatch {
            started: Mutex::new(Some(started_tx)),
            release: tokio::sync::Notify::new(),
            settled: AtomicBool::new(false),
        });
        let server = IpcServer::start(dispatch.clone()).await.unwrap();
        let address = server.addr();
        let client = IpcClient::connect(address, std::process::id())
            .await
            .unwrap();
        let request = tokio::spawn(async move {
            client
                .call(
                    LocalIpcOperation::ModelLibrarySelectorSnapshot,
                    serde_json::json!({"request": {}, "connection_token": "fixture"}),
                )
                .await
        });
        started_rx.await.unwrap();
        let mut shutdown = tokio::spawn(server.shutdown_and_wait());
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(25), &mut shutdown)
                .await
                .is_err()
        );
        assert!(!dispatch.settled.load(Ordering::Acquire));
        dispatch.release.notify_one();
        shutdown.await.unwrap().unwrap();
        assert!(dispatch.settled.load(Ordering::Acquire));
        assert!(request.await.unwrap().is_err());
        assert!(TcpStream::connect(address).await.is_err());
    }
}
