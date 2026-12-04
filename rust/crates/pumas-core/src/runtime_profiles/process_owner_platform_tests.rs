//! The managed-process lifecycle of a trellis.cpp profile on each platform.
//!
//! The test executable stands in for `trellis-server`: it starts a descendant,
//! listens on the profile's endpoint, prints the server's ready line and
//! answers every request (`/health`) with `ok`. The owner must launch it,
//! attribute the listener to it, and on stop leave neither it nor its
//! descendant running; a restart (stop, then launch again) owns a new process.
//! On a platform that does not qualify trellis.cpp the launch is refused with
//! the reason.

use super::*;
use crate::models::{RuntimePort, RuntimeProviderId, RuntimeProviderMode};
use crate::runtime_profiles::{RuntimeProfileBinaryLaunchKind, RuntimeProfileLaunchStrategy};
use std::collections::HashSet;
use std::io::{Read, Write};
use std::time::Instant;

const STUB_ADDRESS: &str = "PUMAS_STUB_TRELLIS_ADDRESS";
const STUB_DESCENDANT_FILE: &str = "PUMAS_STUB_TRELLIS_DESCENDANT_FILE";
const STUB_DESCENDANT: &str = "PUMAS_STUB_TRELLIS_DESCENDANT";
/// Fixture processes end on their own after this, even if a test is killed.
const STUB_LIFETIME: Duration = Duration::from_secs(60);
const WAIT: Duration = Duration::from_secs(15);

fn entry(name: &str) -> String {
    format!("runtime_profiles::process_owner::platform_tests::{name}")
}

/// The stand-in `trellis-server` (a no-op unless launched by the test below).
/// It never waits for its descendant: the process owner's stop must end it.
#[test]
#[allow(clippy::zombie_processes)]
fn stub_trellis_server_entry() {
    let Ok(address) = std::env::var(STUB_ADDRESS) else {
        return;
    };
    let descendant = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &entry("stub_descendant_entry"), "--nocapture"])
        .env(STUB_DESCENDANT, "1")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    std::fs::write(
        std::env::var(STUB_DESCENDANT_FILE).unwrap(),
        descendant.id().to_string(),
    )
    .unwrap();
    let listener = std::net::TcpListener::bind(&address).unwrap();
    listener.set_nonblocking(true).unwrap();
    eprintln!("[trellis-server] models=stub gpu=0 listening on http://{address}");
    let deadline = Instant::now() + STUB_LIFETIME;
    while Instant::now() < deadline {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let mut request = [0_u8; 1024];
                let _ = stream.read(&mut request);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                );
            }
            Err(_) => std::thread::sleep(OBSERVATION_INTERVAL),
        }
    }
}

/// The stub server's descendant (a no-op unless the stub starts it).
#[test]
fn stub_descendant_entry() {
    if std::env::var_os(STUB_DESCENDANT).is_some() {
        std::thread::sleep(STUB_LIFETIME);
    }
}

struct Launch {
    config: BinaryLaunchConfig,
    spec: RuntimeProfileLaunchSpec,
    guard: RuntimeProfileOperationGuard,
}

fn trellis_launch(root: &Path, address: std::net::SocketAddr) -> Launch {
    let id = RuntimeProfileId::parse("trellis-platform-fixture").unwrap();
    let endpoint = RuntimeEndpointUrl::parse(format!("http://{address}")).unwrap();
    let spec = RuntimeProfileLaunchSpec {
        profile_id: id.clone(),
        provider: RuntimeProviderId::TrellisCpp,
        provider_mode: RuntimeProviderMode::TrellisServe,
        launch_strategy: RuntimeProfileLaunchStrategy::BinaryProcess(
            RuntimeProfileBinaryLaunchKind::TrellisServe,
        ),
        endpoint_url: endpoint.clone(),
        port: RuntimePort::parse(address.port()).unwrap(),
        extra_args: vec![],
        env_vars: HashMap::new(),
        runtime_dir: root.to_path_buf(),
        pid_file: root.join("trellis-server.pid"),
        log_file: root.join("trellis-server.log"),
        health_check_url: RuntimeEndpointUrl::parse(format!("http://{address}/health")).unwrap(),
        device: Default::default(),
    };
    let config = BinaryLaunchConfig {
        tag: "fixture+vulkan".into(),
        version_dir: root.to_path_buf(),
        binary_path: std::env::current_exe().unwrap(),
        command: None,
        extra_args: vec![
            "--exact".into(),
            entry("stub_trellis_server_entry"),
            "--nocapture".into(),
        ],
        env_vars: HashMap::from([
            (STUB_ADDRESS.to_string(), address.to_string()),
            (
                STUB_DESCENDANT_FILE.to_string(),
                root.join("descendant.pid").to_string_lossy().into_owned(),
            ),
        ]),
        pid_file: spec.pid_file.clone(),
        log_file: Some(spec.log_file.clone()),
        ready_timeout: Duration::ZERO,
        health_check_url: None,
    };
    let guard = RuntimeProfileOperationGuard {
        profile_id: id.clone(),
        operation_locks: Arc::new(Mutex::new(HashSet::from([id]))),
    };
    Launch {
        config,
        spec,
        guard,
    }
}

async fn launch(
    owner: &RuntimeProfileProcessOwner,
    launch: Launch,
) -> Result<OwnedRuntimeProfileLaunchReceipt> {
    owner
        .launch_observed(
            launch.config,
            launch.spec,
            Some(PathBuf::from("models")),
            None,
            launch.guard,
            #[cfg(target_os = "linux")]
            None,
        )
        .await
}

fn vacant_address() -> std::net::SocketAddr {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
}

fn get(address: std::net::SocketAddr, path: &str) -> String {
    let mut stream = std::net::TcpStream::connect(address).unwrap();
    stream.set_read_timeout(Some(WAIT)).unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    reply
        .split_once("\r\n\r\n")
        .map(|(_, body)| body.to_string())
        .unwrap_or_default()
}

async fn eventually(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting: {what}");
        tokio::time::sleep(OBSERVATION_INTERVAL).await;
    }
}

#[test]
fn each_platform_names_the_managed_runtimes_it_qualifies() {
    use RuntimeProviderId as Provider;
    let all = [
        Provider::Torch,
        Provider::Ollama,
        Provider::LlamaCpp,
        Provider::OnnxRuntime,
        Provider::Basalt,
        Provider::TrellisCpp,
    ];
    assert!(all
        .iter()
        .all(|provider| platform_launch_refusal(*provider, "linux").is_none()));
    for provider in [Provider::Torch, Provider::OnnxRuntime, Provider::TrellisCpp] {
        assert_eq!(platform_launch_refusal(provider, "windows"), None);
    }
    let llama = platform_launch_refusal(Provider::LlamaCpp, "windows").unwrap();
    assert!(
        llama.starts_with("llama.cpp profiles cannot be launched as managed processes on Windows")
            && llama.ends_with("Torch, ONNX Runtime, trellis.cpp"),
        "{llama}"
    );
    for provider in [Provider::Torch, Provider::OnnxRuntime] {
        assert_eq!(platform_launch_refusal(provider, "macos"), None);
    }
    let trellis = platform_launch_refusal(Provider::TrellisCpp, "macos").unwrap();
    assert!(
        trellis
            .starts_with("trellis.cpp profiles cannot be launched as managed processes on macOS"),
        "{trellis}"
    );
    assert!(platform_launch_refusal(Provider::Torch, "freebsd")
        .unwrap()
        .ends_with("are: none"));
}

#[tokio::test]
async fn trellis_profile_starts_listens_restarts_and_stops_its_whole_tree() {
    let root = tempfile::tempdir().unwrap();
    let owner = RuntimeProfileProcessOwner::default();
    let address = vacant_address();
    if let Some(reason) =
        platform_launch_refusal(RuntimeProviderId::TrellisCpp, std::env::consts::OS)
    {
        let refused = launch(&owner, trellis_launch(root.path(), address))
            .await
            .unwrap_err();
        assert_eq!(refused.to_string(), failure(reason).to_string());
        return;
    }
    let descendant_file = root.path().join("descendant.pid");
    let mut generations = Vec::new();
    // The second round is a restart: the stop of the first, then a new launch.
    for _ in 0..2 {
        let _ = std::fs::remove_file(&descendant_file);
        let receipt = launch(&owner, trellis_launch(root.path(), address))
            .await
            .unwrap();
        assert!(receipt.response.success, "{:?}", receipt.response.error);
        let owned = receipt.observation.unwrap();
        assert_eq!(owned.state, RuntimeLifecycleState::Running);
        let id = RuntimeProfileId::parse("trellis-platform-fixture").unwrap();
        let leader = owned.pid.unwrap();

        // Readiness as the serving adapter sees it: the listener is the
        // launched process's, its log has the ready line, `/health` answers.
        eventually("listener owned by the launched process", || {
            owner.owns_current_listener(&id, &owned).unwrap_or(false)
        })
        .await;
        let log = root.path().join("trellis-server.log");
        eventually("ready line in the log", || {
            std::fs::read_to_string(&log).is_ok_and(|text| text.contains("listening on http://"))
        })
        .await;
        assert_eq!(get(address, "/health"), "ok");
        eventually("descendant started", || {
            std::fs::read_to_string(&descendant_file).is_ok_and(|text| text.parse::<u32>().is_ok())
        })
        .await;
        let descendant: u32 = std::fs::read_to_string(&descendant_file)
            .unwrap()
            .parse()
            .unwrap();
        assert!(crate::platform::process::is_process_alive(descendant));

        // Stop the generation, as a restart does: the whole tree ends, the
        // PID record goes, the port is free.
        let (stopped, outcome) = owner
            .stop_if_generation_with_receipt(&id, owned.generation)
            .await
            .unwrap()
            .expect("the launched generation is owned");
        assert_eq!(stopped.generation, owned.generation);
        assert!(outcome.unwrap());
        eventually("leader and descendant gone", || {
            !crate::platform::process::is_process_alive(leader)
                && !crate::platform::process::is_process_alive(descendant)
        })
        .await;
        assert!(!root.path().join("trellis-server.pid").exists());
        assert_eq!(
            owner.snapshot(&id).unwrap().unwrap().state,
            RuntimeLifecycleState::Stopped
        );
        eventually("endpoint released", || {
            std::net::TcpListener::bind(address).is_ok()
        })
        .await;
        generations.push(owned.generation);
    }
    assert!(generations[1] > generations[0]);
}
