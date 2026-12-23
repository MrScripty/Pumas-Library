//! The managed-process lifecycle of trellis.cpp, llama.cpp (dedicated and
//! router), Ollama, stable-diffusion.cpp and Strata profiles on each platform.
//!
//! The test executable stands in for `trellis-server`, `llama-server`,
//! `ollama serve`, `sd-server` and `strata serve` (started through Strata's
//! own launcher, as Control's is): it starts a descendant, listens on the
//! profile's endpoint, prints a ready line and answers every request
//! (`/health`) with `ok`. The owner must launch it, attribute the listener to
//! it, and on stop leave neither it nor its descendant running; a restart
//! (stop, then launch again) owns a new process.
//! On a platform that does not qualify the runtime the launch is refused with
//! the reason.

use super::*;
use crate::models::{RuntimePort, RuntimeProviderId, RuntimeProviderMode};
use crate::runtime_profiles::{RuntimeProfileBinaryLaunchKind, RuntimeProfileLaunchStrategy};
use std::collections::HashSet;
use std::io::{Read, Write};
use std::time::Instant;

const STUB_ADDRESS: &str = "PUMAS_STUB_SERVER_ADDRESS";
const STUB_DESCENDANT_FILE: &str = "PUMAS_STUB_SERVER_DESCENDANT_FILE";
const STUB_DESCENDANT: &str = "PUMAS_STUB_SERVER_DESCENDANT";
/// Fixture processes end on their own after this, even if a test is killed.
const STUB_LIFETIME: Duration = Duration::from_secs(60);
const WAIT: Duration = Duration::from_secs(15);

fn entry(name: &str) -> String {
    format!("runtime_profiles::process_owner::platform_tests::{name}")
}

/// The stand-in server (a no-op unless launched by the tests below).
/// It never waits for its descendant: the process owner's stop must end it.
#[test]
#[allow(clippy::zombie_processes)]
fn stub_server_entry() {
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
    eprintln!("[stub-server] listening on http://{address}");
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

/// The runtime a fixture profile stands for.
#[derive(Clone, Copy)]
struct Runtime {
    provider: RuntimeProviderId,
    mode: RuntimeProviderMode,
    kind: RuntimeProfileBinaryLaunchKind,
}

const TRELLIS: Runtime = Runtime {
    provider: RuntimeProviderId::TrellisCpp,
    mode: RuntimeProviderMode::TrellisServe,
    kind: RuntimeProfileBinaryLaunchKind::TrellisServe,
};
const LLAMA_CPP_DEDICATED: Runtime = Runtime {
    provider: RuntimeProviderId::LlamaCpp,
    mode: RuntimeProviderMode::LlamaCppDedicated,
    kind: RuntimeProfileBinaryLaunchKind::LlamaCppDedicated,
};
const LLAMA_CPP_ROUTER: Runtime = Runtime {
    provider: RuntimeProviderId::LlamaCpp,
    mode: RuntimeProviderMode::LlamaCppRouter,
    kind: RuntimeProfileBinaryLaunchKind::LlamaCppRouter,
};
const OLLAMA: Runtime = Runtime {
    provider: RuntimeProviderId::Ollama,
    mode: RuntimeProviderMode::OllamaServe,
    kind: RuntimeProfileBinaryLaunchKind::OllamaServe,
};
const SD_CPP: Runtime = Runtime {
    provider: RuntimeProviderId::SdCpp,
    mode: RuntimeProviderMode::SdServe,
    kind: RuntimeProfileBinaryLaunchKind::SdServe,
};

const STRATA: Runtime = Runtime {
    provider: RuntimeProviderId::Strata,
    mode: RuntimeProviderMode::StrataServe,
    kind: RuntimeProfileBinaryLaunchKind::StrataServe,
};

/// What Strata's stand-in launcher was given, one argument per line on Unix
/// and as the command interpreter received the line on Windows.
const STRATA_ARGS_FILE: &str = "launcher-args.txt";

/// The installed version's own launcher (`bin/strata`, `bin\strata.cmd`),
/// standing in for Control's: it records its arguments and runs the stub
/// server, as Control's runs `strata.py serve`. On Windows the launch goes
/// through the command interpreter, as a real one does.
fn strata_launch_config(root: &Path, address: std::net::SocketAddr) -> BinaryLaunchConfig {
    let mut config = BinaryLaunchConfig::strata_server("v0.2.38", root);
    let launcher = crate::cuda_libraries::join_relative(root, crate::strata_distribution::LAUNCHER);
    std::fs::create_dir_all(launcher.parent().unwrap()).unwrap();
    let exe = std::env::current_exe().unwrap();
    let stub = entry("stub_server_entry");
    #[cfg(windows)]
    std::fs::write(
        &launcher,
        format!(
            "@echo off\r\necho %*> \"%~dp0..\\{STRATA_ARGS_FILE}\"\r\n\"{}\" --exact {stub} --nocapture\r\n",
            exe.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(
            &launcher,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"${{0%/bin/strata}}/{STRATA_ARGS_FILE}\"\nexec '{}' --exact {stub} --nocapture\n",
                exe.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    config.extra_args = vec![
        "serve".into(),
        "--offline".into(),
        "--host".into(),
        address.ip().to_string(),
        "--port".into(),
        address.port().to_string(),
        "--config".into(),
        root.join("strata run.json").to_string_lossy().into_owned(),
    ];
    config
}

struct Launch {
    config: BinaryLaunchConfig,
    spec: RuntimeProfileLaunchSpec,
    guard: RuntimeProfileOperationGuard,
}

fn fixture_id() -> RuntimeProfileId {
    RuntimeProfileId::parse("platform-fixture").unwrap()
}

fn runtime_launch(root: &Path, address: std::net::SocketAddr, runtime: Runtime) -> Launch {
    let id = fixture_id();
    let endpoint = RuntimeEndpointUrl::parse(format!("http://{address}")).unwrap();
    let spec = RuntimeProfileLaunchSpec {
        profile_id: id.clone(),
        provider: runtime.provider,
        provider_mode: runtime.mode,
        launch_strategy: RuntimeProfileLaunchStrategy::BinaryProcess(runtime.kind),
        endpoint_url: endpoint.clone(),
        port: RuntimePort::parse(address.port()).unwrap(),
        extra_args: vec![],
        env_vars: HashMap::new(),
        parallel_requests: None,
        runtime_dir: root.to_path_buf(),
        pid_file: root.join("server.pid"),
        log_file: root.join("server.log"),
        health_check_url: RuntimeEndpointUrl::parse(format!("http://{address}/health")).unwrap(),
        device: Default::default(),
        automatic_placement: true,
        host_slots: Vec::new(),
        preset_choices: Default::default(),
        output_parsers: None,
    };
    let stub_environment = HashMap::from([
        (STUB_ADDRESS.to_string(), address.to_string()),
        (
            STUB_DESCENDANT_FILE.to_string(),
            root.join("descendant.pid").to_string_lossy().into_owned(),
        ),
    ]);
    if runtime.provider == RuntimeProviderId::Strata {
        let mut config = strata_launch_config(root, address);
        config.env_vars = stub_environment;
        config.pid_file = spec.pid_file.clone();
        config.log_file = Some(spec.log_file.clone());
        config.ready_timeout = Duration::ZERO;
        let guard = RuntimeProfileOperationGuard {
            profile_id: id.clone(),
            operation_locks: Arc::new(Mutex::new(HashSet::from([id]))),
        };
        return Launch {
            config,
            spec,
            guard,
        };
    }
    let config = BinaryLaunchConfig {
        tag: "fixture+cpu".into(),
        version_dir: root.to_path_buf(),
        binary_path: std::env::current_exe().unwrap(),
        command: None,
        extra_args: vec![
            "--exact".into(),
            entry("stub_server_entry"),
            "--nocapture".into(),
        ],
        env_vars: stub_environment,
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

/// The body of `GET path`, retried until [`WAIT`] while the connection
/// fails: a connection the kernel queued for a listener whose process is
/// being stopped or replaced is reset (`BrokenPipe`, `ConnectionReset`), and
/// that says nothing about the process now listening.
fn get(address: std::net::SocketAddr, path: &str) -> String {
    let deadline = Instant::now() + WAIT;
    loop {
        match try_get(address, path) {
            Ok(body) => return body,
            Err(error) if Instant::now() < deadline => {
                eprintln!("GET {path} on {address} failed ({error}); retrying");
                std::thread::sleep(OBSERVATION_INTERVAL);
            }
            Err(error) => panic!("GET {path} on {address} kept failing: {error}"),
        }
    }
}

fn try_get(address: std::net::SocketAddr, path: &str) -> std::io::Result<String> {
    let mut stream = std::net::TcpStream::connect(address)?;
    stream.set_read_timeout(Some(WAIT))?;
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
    )?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply)?;
    Ok(reply
        .split_once("\r\n\r\n")
        .map(|(_, body)| body.to_string())
        .unwrap_or_default())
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
        Provider::SdCpp,
        Provider::Strata,
    ];
    assert!(all
        .iter()
        .all(|provider| platform_launch_refusal(*provider, "linux").is_none()));
    for provider in [
        Provider::Torch,
        Provider::OnnxRuntime,
        Provider::TrellisCpp,
        Provider::LlamaCpp,
        Provider::Basalt,
        Provider::Ollama,
        Provider::SdCpp,
        Provider::Strata,
    ] {
        assert_eq!(platform_launch_refusal(provider, "windows"), None);
    }
    for provider in [
        Provider::Torch,
        Provider::OnnxRuntime,
        Provider::LlamaCpp,
        Provider::Ollama,
        Provider::SdCpp,
        Provider::Strata,
    ] {
        assert_eq!(platform_launch_refusal(provider, "macos"), None);
    }

    // Every refusal names the qualified runtimes, and whether the refused
    // runtime is planned there or out of scope, and why.
    let refusal = |provider, os| platform_launch_refusal(provider, os).unwrap();
    assert_eq!(
        refusal(Provider::Vllm, "windows"),
        "vLLM profiles cannot be launched as managed processes on Windows; the managed \
         runtimes supported there are: Torch, ONNX Runtime, trellis.cpp, llama.cpp, Basalt, \
         Ollama, stable-diffusion.cpp, Strata. vLLM is out of scope on Windows: upstream \
         does not support Windows natively; run Pumas under WSL2, which is Linux to Pumas and \
         runs vLLM"
    );
    assert_eq!(
        refusal(Provider::Basalt, "macos"),
        "Basalt profiles cannot be launched as managed processes on macOS; the managed \
         runtimes supported there are: Torch, ONNX Runtime, llama.cpp, Ollama, \
         stable-diffusion.cpp, Strata. Basalt is out of scope on macOS: Basalt publishes no \
         macOS build"
    );
    assert!(refusal(Provider::TrellisCpp, "macos")
        .ends_with("trellis.cpp is out of scope on macOS: trellis.cpp publishes no macOS build"));
    assert!(refusal(Provider::Torch, "freebsd").ends_with("are: none"));
}

/// Launch the runtime's stand-in twice (the second is a restart) and check
/// that each launch owns its listener and answers `/health`, and that each
/// stop ends the whole tree and frees the port.
async fn starts_listens_restarts_and_stops_its_whole_tree(runtime: Runtime) {
    let root = tempfile::tempdir().unwrap();
    // A router launch captures the preset the router was started with.
    std::fs::write(
        root.path().join("models-preset.ini"),
        "version = 1\n\n[*]\nload-on-startup = false\n",
    )
    .unwrap();
    let owner = Arc::new(RuntimeProfileProcessOwner::default());
    let address = vacant_address();
    if let Some(reason) = platform_launch_refusal(runtime.provider, std::env::consts::OS) {
        let refused = launch(&owner, runtime_launch(root.path(), address, runtime))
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
        let receipt = launch(&owner, runtime_launch(root.path(), address, runtime))
            .await
            .unwrap();
        assert!(receipt.response.success, "{:?}", receipt.response.error);
        let owned = receipt.observation.unwrap();
        assert_eq!(owned.state, RuntimeLifecycleState::Running);
        let id = fixture_id();
        let leader = owned.pid.unwrap();

        // Readiness as the serving adapter sees it: the listener is the
        // launched process's, its log has the ready line, `/health` answers.
        eventually("listener owned by the launched process", || {
            owner.owns_current_listener(&id, &owned).unwrap_or(false)
        })
        .await;
        let log = root.path().join("server.log");
        eventually("ready line in the log", || {
            std::fs::read_to_string(&log).is_ok_and(|text| text.contains("listening on http://"))
        })
        .await;
        assert_eq!(get(address, "/health"), "ok");
        if runtime.provider == RuntimeProviderId::Strata {
            // The launcher was given Strata's serve command line whole.
            let given = std::fs::read_to_string(root.path().join(STRATA_ARGS_FILE))
                .unwrap()
                .replace(['\r', '\n'], " ");
            assert!(given.starts_with("serve --offline --host "), "{given}");
            assert!(given.contains("strata run.json"), "{given}");
        }
        eventually("descendant started", || {
            std::fs::read_to_string(&descendant_file).is_ok_and(|text| text.parse::<u32>().is_ok())
        })
        .await;
        let descendant: u32 = std::fs::read_to_string(&descendant_file)
            .unwrap()
            .parse()
            .unwrap();
        assert!(crate::platform::process::is_process_alive(descendant));
        if runtime.mode == RuntimeProviderMode::LlamaCppRouter {
            // The router's preset is captured at launch, and the worker that
            // owns the process commits a model edit to it after checking the
            // listener is still the launched process's.
            let (preset, busy, uncertain) = owner.router_observation_preset(&id, &owned).unwrap();
            assert!(preset.starts_with(b"version = 1"));
            assert!(!busy && !uncertain);
            let mut edited = preset.clone();
            edited.extend_from_slice(b"\n[model/a]\nmodel = a.gguf\n");
            let mut operation = owner.begin_router_model_operation(&id, &owned).unwrap();
            assert!(operation
                .replace_preset(preset, edited.clone())
                .await
                .unwrap());
            operation.finish().unwrap();
            assert_eq!(
                std::fs::read(root.path().join("models-preset.ini")).unwrap(),
                edited
            );
            std::fs::write(
                root.path().join("models-preset.ini"),
                "version = 1\n\n[*]\nload-on-startup = false\n",
            )
            .unwrap();
        }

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
        assert!(!root.path().join("server.pid").exists());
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

#[tokio::test]
async fn trellis_profile_starts_listens_restarts_and_stops_its_whole_tree() {
    starts_listens_restarts_and_stops_its_whole_tree(TRELLIS).await;
}

#[tokio::test]
async fn llama_cpp_dedicated_profile_starts_listens_restarts_and_stops_its_whole_tree() {
    starts_listens_restarts_and_stops_its_whole_tree(LLAMA_CPP_DEDICATED).await;
}

#[tokio::test]
async fn llama_cpp_router_profile_starts_listens_restarts_and_stops_its_whole_tree() {
    starts_listens_restarts_and_stops_its_whole_tree(LLAMA_CPP_ROUTER).await;
}

#[tokio::test]
async fn ollama_profile_starts_listens_restarts_and_stops_its_whole_tree() {
    starts_listens_restarts_and_stops_its_whole_tree(OLLAMA).await;
}

/// The stand-in serves as `sd-server` does: one process per model, owned by
/// the profile, answering on its endpoint, ended whole on stop and restart.
/// Real stable-diffusion.cpp builds and GPUs are not part of this check.
#[tokio::test]
async fn sd_cpp_profile_starts_listens_restarts_and_stops_its_whole_tree() {
    starts_listens_restarts_and_stops_its_whole_tree(SD_CPP).await;
}

#[tokio::test]
async fn strata_profile_starts_through_its_launcher_listens_restarts_and_stops_its_whole_tree() {
    starts_listens_restarts_and_stops_its_whole_tree(STRATA).await;
}

/// A router preset edit is committed only while the launched process still
/// owns the endpoint: once it has exited, the edit is refused with the reason
/// and the preset is left as it was.
#[tokio::test]
async fn llama_cpp_router_refuses_a_preset_edit_once_its_server_has_exited() {
    let root = tempfile::tempdir().unwrap();
    let preset_path = root.path().join("models-preset.ini");
    let preset = b"version = 1\n\n[*]\nload-on-startup = false\n".to_vec();
    std::fs::write(&preset_path, &preset).unwrap();
    let owner = Arc::new(RuntimeProfileProcessOwner::default());
    let address = vacant_address();
    if platform_launch_refusal(LLAMA_CPP_ROUTER.provider, std::env::consts::OS).is_some() {
        return;
    }
    let id = fixture_id();
    let owned = launch(
        &owner,
        runtime_launch(root.path(), address, LLAMA_CPP_ROUTER),
    )
    .await
    .unwrap()
    .observation
    .unwrap();
    let leader = owned.pid.unwrap();
    eventually("listener owned by the launched process", || {
        owner.owns_current_listener(&id, &owned).unwrap_or(false)
    })
    .await;
    let descendant_file = root.path().join("descendant.pid");
    eventually("descendant started", || {
        std::fs::read_to_string(&descendant_file).is_ok_and(|text| text.parse::<u32>().is_ok())
    })
    .await;
    let descendant: u32 = std::fs::read_to_string(&descendant_file)
        .unwrap()
        .parse()
        .unwrap();

    // Hold the worker between taking the edit and committing it, end the
    // server meanwhile, then let the worker commit.
    let (release, gate) = std::sync::mpsc::channel();
    let models = {
        let registry = owner.registry.lock().unwrap();
        Arc::clone(registry.sessions[&id].router_models.as_ref().unwrap())
    };
    RouterModelState::set_command_gate(&models, gate);
    let mut operation = owner.begin_router_model_operation(&id, &owned).unwrap();
    let mut edited = preset.clone();
    edited.extend_from_slice(b"\n[model/a]\nmodel = a.gguf\n");
    let (result, ()) = tokio::join!(operation.replace_preset(preset.clone(), edited), async {
        eventually("worker holds the edit", || {
            RouterModelState::command_gate_taken(&models)
        })
        .await;
        kill_leader(leader);
        eventually("launched process exited", || {
            leader_exited(&owner, &id, &owned, leader)
        })
        .await;
        release.send(()).unwrap();
    });
    let refusal = result.unwrap_err().to_string();
    assert!(
        refusal.contains("Runtime endpoint listener is not owned by the admitted child"),
        "{refusal}"
    );
    assert_eq!(std::fs::read(&preset_path).unwrap(), preset);
    drop(operation);

    let _ = owner
        .stop_if_generation_with_receipt(&id, owned.generation)
        .await;
    eventually("descendant gone", || {
        !crate::platform::process::is_process_alive(descendant)
    })
    .await;
    assert_eq!(std::fs::read(&preset_path).unwrap(), preset);
}

/// Whether the killed leader has exited, as the owner's check observes it:
/// Linux sees the unreaped leader's exit status.
#[cfg(target_os = "linux")]
fn leader_exited(
    _owner: &RuntimeProfileProcessOwner,
    _id: &RuntimeProfileId,
    _owned: &OwnedRuntimeProfileObservation,
    leader: u32,
) -> bool {
    crate::platform::linux_group::observe_exit(leader).is_ok_and(|status| status.is_some())
}

/// Whether the killed leader has exited, as the owner's check observes it:
/// an exited (or unreaped) leader owns no listener.
#[cfg(not(target_os = "linux"))]
fn leader_exited(
    owner: &RuntimeProfileProcessOwner,
    id: &RuntimeProfileId,
    owned: &OwnedRuntimeProfileObservation,
    _leader: u32,
) -> bool {
    matches!(owner.owns_current_listener(id, owned), Ok(false))
}

/// End only the launched process, leaving its descendant to the owner's stop.
fn kill_leader(pid: u32) {
    #[cfg(unix)]
    let status = std::process::Command::new("kill")
        .args(["-KILL", &pid.to_string()])
        .status();
    #[cfg(windows)]
    let status = std::process::Command::new("taskkill")
        .args(["/F", "/PID", &pid.to_string()])
        .status();
    assert!(status.unwrap().success());
}

#[test]
fn platform_table_matches_the_plugin_manifests() {
    // ADR 0014 phase 1: a plugin is launched on Windows or macOS exactly
    // where its manifest has a `qualified` variant, and a refusal ends with
    // the reason its `planned` or `out_of_scope` variant gives.
    use crate::models::RuntimeProviderId as Provider;
    use crate::plugins::manifest::{Qualification, VariantArch};
    for provider in [
        Provider::Ollama,
        Provider::LlamaCpp,
        Provider::OnnxRuntime,
        Provider::Torch,
        Provider::TrellisCpp,
        Provider::SdCpp,
        Provider::Strata,
        Provider::Basalt,
        Provider::Vllm,
        Provider::Sglang,
    ] {
        let app = crate::plugins::PluginId::from(provider)
            .as_str()
            .replace('_', "-");
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../launcher-data/plugins")
            .join(format!("{app}.json"));
        let json = std::fs::read_to_string(&path).unwrap();
        let manifest = crate::plugins::PluginManifest::decode(&app, &json).unwrap();
        let backend = manifest.as_inference_backend().unwrap();
        for (os, name) in [("windows", "windows"), ("macos", "macos")] {
            // Pumas ships Windows on x86_64 and macOS on Apple Silicon only.
            let shipped_arch = if os == "macos" {
                VariantArch::Aarch64
            } else {
                VariantArch::X86_64
            };
            let variant = backend.variants.iter().find(|variant| {
                variant.os.as_str() == name && variant.arch.is_none_or(|arch| arch == shipped_arch)
            });
            let refusal = platform_launch_refusal(provider, os);
            match variant.map(|variant| variant.qualification) {
                Some(Qualification::Qualified) => {
                    assert_eq!(refusal, None, "{app} on {os}")
                }
                _ => {
                    let refusal = refusal.unwrap_or_else(|| panic!("{app} on {os}"));
                    if let Some(reason) = variant.and_then(|variant| variant.reason.as_deref()) {
                        assert!(refusal.ends_with(reason), "{app} on {os}: {refusal}");
                    }
                }
            }
        }
    }
}

/// A Tier 1 server's refusal on a platform is the reason its manifest gives
/// that platform's variant, word for word, so the two never drift apart.
#[test]
fn tier1_platform_refusals_are_their_manifest_variant_reasons() {
    for (plugin, provider) in [
        ("vllm", RuntimeProviderId::Vllm),
        ("sglang", RuntimeProviderId::Sglang),
    ] {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../launcher-data/plugins")
            .join(format!("{plugin}.json"));
        let manifest: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        for variant in manifest["variants"].as_array().unwrap() {
            let os = variant["os"].as_str().unwrap();
            let expected = variant["reason"].as_str();
            assert_eq!(platform_plan(provider, os), expected, "{plugin} on {os}");
        }
    }
}
