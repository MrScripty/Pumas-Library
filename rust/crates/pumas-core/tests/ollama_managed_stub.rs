//! Managed Ollama through Pumas's own profile launch path, on every host,
//! with a stand-in for upstream's server.
//!
//! The stand-in is this test executable, copied into a version directory
//! where Pumas looks for the server (`ollama`, `ollama.exe` on Windows). Pumas
//! launches it as `ollama serve`: libtest reads `serve` as its name filter, so
//! only [`stub_ollama_serve_entry`] runs, and it starts a descendant the same
//! way (`ollama runner`, [`stub_ollama_runner_entry`]) as upstream starts its
//! model runners. No other test name here may contain `serve` or `runner`.
//!
//! The check covers what Pumas owns: the launch binary, command line and
//! environment (`OLLAMA_HOST`, the inherited `OLLAMA_MODELS` store, the
//! telemetry opt-out), readiness, the health and API answers Pumas reads
//! (`/`, `/api/version`, an empty `/api/tags`), and a stop that ends the
//! whole tree and frees the port. It never runs upstream's Ollama or a GPU.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use pumas_library::models::{
    RuntimeLifecycleState, RuntimePort, RuntimeProfileConfig, RuntimeProfileId,
};
use pumas_library::PumasApi;

/// The version the stand-in reports from `/api/version`.
const STUB_VERSION: &str = "0.0.0-pumas-stub";
/// Stand-in processes end on their own after this, even if the test is killed.
const STUB_LIFETIME: Duration = Duration::from_secs(120);
const WAIT: Duration = Duration::from_secs(30);

/// Whether this process is the copy Pumas launched as the Ollama server.
fn running_as_stub() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|path| path.file_stem().map(|stem| stem == "ollama"))
        .unwrap_or(false)
}

/// The stand-in `ollama serve` (a no-op unless launched by Pumas).
#[test]
#[allow(clippy::zombie_processes)]
fn stub_ollama_serve_entry() {
    if !running_as_stub() {
        return;
    }
    let host = std::env::var("OLLAMA_HOST").expect("Pumas sets OLLAMA_HOST");
    // Like upstream's model runners: a descendant the stop must end too.
    let runner = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("runner")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let env = |name: &str| std::env::var(name).ok();
    let launch = serde_json::json!({
        "args": std::env::args().skip(1).collect::<Vec<_>>(),
        "ollama_host": host,
        "ollama_models": env("OLLAMA_MODELS"),
        "do_not_track": env("DO_NOT_TRACK"),
        "cwd": std::env::current_dir().unwrap(),
        "runner_pid": runner.id(),
    })
    .to_string();
    let listener = TcpListener::bind(&host).unwrap();
    listener.set_nonblocking(true).unwrap();
    eprintln!("Listening on {host} (version {STUB_VERSION})");
    let deadline = Instant::now() + STUB_LIFETIME;
    while Instant::now() < deadline {
        let Ok((mut stream, _)) = listener.accept() else {
            std::thread::sleep(Duration::from_millis(20));
            continue;
        };
        let _ = stream.set_nonblocking(false);
        let mut request = [0_u8; 2048];
        let read = stream.read(&mut request).unwrap_or(0);
        let line = String::from_utf8_lossy(&request[..read]);
        let path = line.split_whitespace().nth(1).unwrap_or_default();
        let (status, body) = match path {
            "/" => ("200 OK", "Ollama is running".to_string()),
            "/api/version" => ("200 OK", format!(r#"{{"version":"{STUB_VERSION}"}}"#)),
            "/api/tags" | "/api/ps" => ("200 OK", r#"{"models":[]}"#.to_string()),
            "/pumas-stub/launch" => ("200 OK", launch.clone()),
            _ => ("404 Not Found", String::new()),
        };
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    }
}

/// The stand-in's runner descendant (a no-op unless the stand-in starts it).
#[test]
fn stub_ollama_runner_entry() {
    if running_as_stub() {
        std::thread::sleep(STUB_LIFETIME);
    }
}

fn get(address: SocketAddr, path: &str) -> std::io::Result<(u16, String)> {
    let mut stream = TcpStream::connect(address)?;
    stream.set_read_timeout(Some(WAIT))?;
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
    )?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply)?;
    let (head, body) = reply.split_once("\r\n\r\n").unwrap_or((&reply, ""));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    Ok((status, body.to_string()))
}

/// `GET path`, retried until [`WAIT`] while the stand-in is not listening yet.
fn get_ok(address: SocketAddr, path: &str) -> String {
    let deadline = Instant::now() + WAIT;
    loop {
        match get(address, path) {
            Ok((200, body)) => return body,
            other if Instant::now() < deadline => {
                eprintln!("GET {path} on {address}: {other:?}; retrying");
                std::thread::sleep(Duration::from_millis(100));
            }
            other => panic!("GET {path} on {address} kept failing: {other:?}"),
        }
    }
}

async fn eventually(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting: {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn vacant_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// A launcher root with the directories a primary instance expects.
fn launcher_root(root: &Path) -> PathBuf {
    for relative in [
        "launcher-data/metadata",
        "launcher-data/cache",
        "launcher-data/logs",
        "shared-resources/models",
        "ollama-versions",
    ] {
        std::fs::create_dir_all(root.join(relative)).unwrap();
    }
    root.to_path_buf()
}

#[tokio::test]
#[allow(unsafe_code)]
async fn managed_ollama_launches_answers_and_stops_with_its_whole_tree() {
    let scratch = tempfile::tempdir().unwrap();
    let root = launcher_root(scratch.path());
    let models = root.join("ollama-model-store");
    // SAFETY: set before this test starts the API or any thread of its own.
    // The executable's other tests, run in this process, return at once
    // without touching the environment (they act only in launched copies).
    unsafe {
        std::env::set_var("PUMAS_REGISTRY_DB_PATH", root.join("registry.db"));
        // The model store Pumas's user chose; owned children inherit it.
        std::env::set_var("OLLAMA_MODELS", &models);
    }

    // An installed version, with the server where Pumas launches it from.
    let tag = "v0.0.0-stub";
    let version_dir = root.join("ollama-versions").join(tag);
    std::fs::create_dir_all(version_dir.join("lib").join("ollama")).unwrap();
    let binary = pumas_library::ollama_distribution::launch_binary(&version_dir);
    assert_eq!(
        binary,
        version_dir.join(pumas_library::ollama_distribution::LAUNCH_BINARY_NAME)
    );
    std::fs::copy(std::env::current_exe().unwrap(), &binary).unwrap();

    let api = PumasApi::builder(&root).build().await.unwrap();
    let port = vacant_port();
    let mut profile = RuntimeProfileConfig::default_ollama();
    profile.profile_id = RuntimeProfileId::parse("ollama-stub").unwrap();
    profile.name = "Ollama stand-in".to_string();
    profile.endpoint_url = None;
    profile.port = RuntimePort::parse(port).ok();
    api.upsert_runtime_profile(profile).await.unwrap();
    let id = RuntimeProfileId::parse("ollama-stub").unwrap();

    let launched = api
        .launch_runtime_profile(id.clone(), tag, &version_dir)
        .await;
    let launched = launched.unwrap();
    assert!(launched.success, "{:?}", launched.error);
    let address: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();

    // The health and API answers Pumas reads from a managed Ollama.
    assert_eq!(get_ok(address, "/"), "Ollama is running");
    let version: serde_json::Value =
        serde_json::from_str(&get_ok(address, "/api/version")).unwrap();
    assert_eq!(version["version"], STUB_VERSION);
    let tags: serde_json::Value = serde_json::from_str(&get_ok(address, "/api/tags")).unwrap();
    assert_eq!(tags["models"], serde_json::json!([]));

    // The command line and environment Pumas launched it with.
    let launch: serde_json::Value =
        serde_json::from_str(&get_ok(address, "/pumas-stub/launch")).unwrap();
    assert_eq!(launch["args"], serde_json::json!(["serve"]));
    assert_eq!(launch["ollama_host"], format!("127.0.0.1:{port}"));
    assert_eq!(
        launch["ollama_models"].as_str().map(PathBuf::from),
        Some(models.clone())
    );
    assert_eq!(launch["do_not_track"], "1");
    let cwd = PathBuf::from(launch["cwd"].as_str().unwrap());
    assert_eq!(
        std::fs::canonicalize(cwd).unwrap(),
        std::fs::canonicalize(&version_dir).unwrap()
    );
    let runner = u32::try_from(launch["runner_pid"].as_u64().unwrap()).unwrap();
    assert!(pumas_library::platform::process::is_process_alive(runner));

    let running = api.get_runtime_profiles_snapshot().await.unwrap();
    let status = running
        .snapshot
        .statuses
        .iter()
        .find(|status| status.profile_id == id)
        .unwrap();
    assert_eq!(status.state, RuntimeLifecycleState::Running);

    // Stop: the server and its runner end, and the port is free again.
    assert!(api.stop_runtime_profile(id.clone()).await.unwrap());
    eventually("runner gone", || {
        !pumas_library::platform::process::is_process_alive(runner)
    })
    .await;
    eventually("port released", || TcpListener::bind(address).is_ok()).await;
    let stopped = api.get_runtime_profiles_snapshot().await.unwrap();
    let status = stopped
        .snapshot
        .statuses
        .iter()
        .find(|status| status.profile_id == id)
        .unwrap();
    assert_eq!(status.state, RuntimeLifecycleState::Stopped);
}
