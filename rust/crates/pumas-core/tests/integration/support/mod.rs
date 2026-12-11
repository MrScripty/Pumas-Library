//! Helpers shared by the integration test modules.

#[cfg(feature = "s3")]
pub mod store_refusal;

/// The libtest name of `name` in the module that called this, for running
/// one test of this executable in a child process with `--exact`.
///
/// Pass `module_path!()`. It starts with the test target's crate name, which
/// libtest names leave out.
pub fn exact_test_name(module_path: &str, name: &str) -> String {
    let module = module_path
        .split_once("::")
        .map(|(_, module)| module)
        .expect("a test module path below the crate root");
    format!("{module}::{name}")
}

/// Opens a physical store that this process has just released.
///
/// Other tests in this executable spawn child processes. A child forked while
/// this test still held the store's lock descriptor keeps an inherited copy,
/// and so the lock, until it execs. Only that refusal is retried, for a bounded
/// time; any other error, or a lock still held at the deadline, is returned.
/// This never changes production acquisition or recovery authority.
// Compiled only where a caller is.
#[cfg(any(
    target_os = "linux",
    feature = "s3",
    all(target_os = "macos", feature = "test-support")
))]
pub async fn after_fork_release<T, F, Fut>(mut acquire: F) -> pumas_library::Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = pumas_library::Result<T>>,
{
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        match acquire().await {
            Err(pumas_library::PumasError::InvalidParams { message })
                if message.starts_with(
                    "Pumas library instance is already running for physical store",
                ) && tokio::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            result => return result,
        }
    }
}

/// Overwrite the registry's instance row for `root` with a fabricated ready
/// owner, bypassing the claim protocol.
///
/// Corruption fixture only: it writes the row directly with SQL because the
/// library deliberately exposes no public way to do this.
// Compiled only where a caller is.
#[cfg(target_os = "linux")]
pub fn inject_foreign_ready_instance(
    db_path: &std::path::Path,
    root: &std::path::Path,
    pid: u32,
    port: u16,
) {
    let conn = rusqlite::Connection::open(db_path).unwrap();
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    let library_path = root.canonicalize().unwrap().to_string_lossy().to_string();
    conn.execute(
        "INSERT INTO instances (
             library_path, pid, port, started_at, version, status, claim_token,
             transport_kind, endpoint, connection_token
         )
         VALUES (?1, ?2, ?3, ?4, ?5, 'ready', NULL, 'loopback_tcp', ?6, ?7)
         ON CONFLICT(library_path) DO UPDATE SET
             pid=excluded.pid,
             port=excluded.port,
             started_at=excluded.started_at,
             version=excluded.version,
             status=excluded.status,
             claim_token=NULL,
             transport_kind=excluded.transport_kind,
             endpoint=excluded.endpoint,
             connection_token=excluded.connection_token",
        rusqlite::params![
            library_path,
            pid,
            port,
            chrono::Utc::now().to_rfc3339(),
            env!("CARGO_PKG_VERSION"),
            format!("127.0.0.1:{port}"),
            uuid::Uuid::new_v4().to_string(),
        ],
    )
    .unwrap();
}

/// Wait until the client closes a loopback fixture connection.
///
/// Linux reports that close as end of stream. macOS reports ECONNRESET when
/// the client discards response bytes it never read. Both prove the close;
/// received data or any other error fails with `context`.
#[cfg(feature = "s3")]
pub async fn assert_peer_closed<S>(socket: &mut S, context: &str)
where
    S: tokio::io::AsyncRead + Unpin,
{
    let mut byte = [0];
    match tokio::io::AsyncReadExt::read(socket, &mut byte).await {
        Ok(0) => {}
        Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {}
        other => panic!("{context}: expected the client to close, got {other:?}"),
    }
}

/// Test-harness deadline for the phases of one test.
///
/// A phase that makes no progress within the deadline prints the test and
/// the phase it stopped in, then ends the test process, so a hang fails with
/// its place instead of holding a CI job until the job limit. It watches from
/// its own thread, so a runtime blocked inside the test cannot hide the hang.
/// This bounds the test harness only; it is not a product limit. The
/// deadline is 120 s per phase unless `PUMAS_TEST_PHASE_DEADLINE_SECS` says
/// otherwise. Clones share one deadline, so a fixture handed the test's
/// watchdog reports the test's current phase; it stops watching when the
/// last clone is dropped.
#[cfg(feature = "s3")]
#[derive(Clone)]
pub struct PhaseWatchdog {
    watch: std::sync::Arc<Watch>,
}

#[cfg(feature = "s3")]
struct Watch {
    state: std::sync::Arc<(std::sync::Mutex<WatchedPhase>, std::sync::Condvar)>,
}

#[cfg(feature = "s3")]
struct WatchedPhase {
    name: String,
    started: std::time::Instant,
    finished: bool,
}

#[cfg(feature = "s3")]
impl PhaseWatchdog {
    pub fn start(test: &str) -> Self {
        let deadline = std::time::Duration::from_secs(
            std::env::var("PUMAS_TEST_PHASE_DEADLINE_SECS")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(120),
        );
        let state = std::sync::Arc::new((
            std::sync::Mutex::new(WatchedPhase {
                name: "start".into(),
                started: std::time::Instant::now(),
                finished: false,
            }),
            std::sync::Condvar::new(),
        ));
        let watched = state.clone();
        let test = test.to_owned();
        std::thread::spawn(move || {
            let (lock, changed) = &*watched;
            let mut phase = lock.lock().unwrap_or_else(|poison| poison.into_inner());
            while !phase.finished {
                let elapsed = phase.started.elapsed();
                if elapsed >= deadline {
                    // Write to the process's stderr directly: this thread
                    // inherits libtest's output capture, and the exit below
                    // would discard a captured `eprintln!`.
                    use std::io::Write;
                    let _ = writeln!(
                        std::io::stderr().lock(),
                        "{test}: phase `{}` made no progress for {} s; ending the test process",
                        phase.name,
                        elapsed.as_secs()
                    );
                    std::process::exit(124);
                }
                phase = changed
                    .wait_timeout(phase, deadline - elapsed)
                    .unwrap_or_else(|poison| poison.into_inner())
                    .0;
            }
        });
        Self {
            watch: std::sync::Arc::new(Watch { state }),
        }
    }

    /// Enter the next phase; its deadline starts now.
    pub fn phase(&self, name: &str) {
        let (lock, changed) = &*self.watch.state;
        let mut phase = lock.lock().unwrap_or_else(|poison| poison.into_inner());
        phase.name = name.to_owned();
        phase.started = std::time::Instant::now();
        changed.notify_all();
    }
}

#[cfg(feature = "s3")]
impl Drop for Watch {
    fn drop(&mut self) {
        let (lock, changed) = &*self.state;
        lock.lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .finished = true;
        changed.notify_all();
    }
}
