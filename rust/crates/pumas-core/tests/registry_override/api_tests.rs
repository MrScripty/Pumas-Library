//! Integration tests for the PumasApi public interface.
//!
//! These tests verify that the main API struct works correctly with
//! all its components initialized properly.
//!
//! Note: Version management tests have been moved to pumas-app-manager.
//! PumasApi now focuses on model library and system utilities.
//! Shortcut tests have been moved to pumas-rpc.

use pumas_library::models::{
    ModelArtifactState, ModelEntryPathState, ModelFactFamily, ModelLibraryChangeKind,
    ModelLibraryRefreshScope, ModelLibrarySelectorSnapshotRequest, ModelPackageFactsSummaryStatus,
    RuntimeEndpointUrl, RuntimeLifecycleState, RuntimeManagementMode, RuntimePort,
    RuntimeProfileConfig, RuntimeProfileId, RuntimeProviderId, RuntimeProviderMode,
};
use pumas_library::{AppId, PumasApi, PumasError};
use std::path::Path;
use tempfile::TempDir;
use walkdir::WalkDir;

use crate::support::RegistryOverride;

fn registry_test_guard(root: &Path) -> RegistryOverride {
    RegistryOverride::set(root.join("registry-test").join("registry.db"))
}

/// Create a test environment with proper directory structure.
fn create_test_env() -> TempDir {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");

    // Create required directories
    std::fs::create_dir_all(temp_dir.path().join("launcher-data")).unwrap();
    std::fs::create_dir_all(temp_dir.path().join("launcher-data/metadata")).unwrap();
    std::fs::create_dir_all(temp_dir.path().join("launcher-data/cache")).unwrap();
    std::fs::create_dir_all(temp_dir.path().join("launcher-data/logs")).unwrap();
    std::fs::create_dir_all(temp_dir.path().join("llama-cpp-versions")).unwrap();
    std::fs::create_dir_all(temp_dir.path().join("shared-resources")).unwrap();
    std::fs::create_dir_all(temp_dir.path().join("shared-resources/models")).unwrap();

    temp_dir
}

fn create_indexable_test_model(root: &Path, model_id: &str, official_name: &str) {
    let model_dir = root.join("shared-resources/models").join(model_id);
    std::fs::create_dir_all(&model_dir).unwrap();
    std::fs::write(model_dir.join("config.json"), r#"{"model_type":"llama"}"#).unwrap();
    std::fs::write(model_dir.join("model.safetensors"), b"test").unwrap();
    std::fs::write(
        model_dir.join("metadata.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "model_id": model_id,
            "family": "test",
            "model_type": "llm",
            "official_name": official_name,
            "cleaned_name": official_name.to_ascii_lowercase().replace(' ', "-"),
            "files": [{"name": "model.safetensors"}]
        }))
        .unwrap(),
    )
    .unwrap();
}

#[tokio::test]
async fn disabled_hf_operations_report_unavailable() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let api = PumasApi::builder(temp_dir.path())
        .with_hf_client(false)
        .with_process_manager(false)
        .build()
        .await
        .unwrap();

    assert!(matches!(
        api.get_hf_download_progress("missing").await,
        Err(PumasError::Config { .. })
    ));
    assert!(matches!(
        api.cancel_hf_download("missing").await,
        Err(PumasError::Config { .. })
    ));
    assert!(matches!(
        api.pause_hf_download("missing").await,
        Err(PumasError::Config { .. })
    ));
    assert!(matches!(
        api.resume_hf_download("missing").await,
        Err(PumasError::Config { .. })
    ));
    assert!(matches!(
        api.list_hf_downloads().await,
        Err(PumasError::Config { .. })
    ));
    assert!(matches!(
        api.search_hf_models("model", None, 25).await,
        Err(PumasError::Config { .. })
    ));
    assert!(matches!(
        api.search_hf_models_with_hydration("model", None, 25, 6)
            .await,
        Err(PumasError::Config { .. })
    ));
}

async fn raw_local_ipc_call(port: u16, request: serde_json::Value) -> serde_json::Value {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let request = serde_json::to_vec(&request).unwrap();
    stream
        .write_all(&(request.len() as u32).to_be_bytes())
        .await
        .unwrap();
    stream.write_all(&request).await.unwrap();
    stream.flush().await.unwrap();

    let mut length = [0_u8; 4];
    stream.read_exact(&mut length).await.unwrap();
    let mut response = vec![0_u8; u32::from_be_bytes(length) as usize];
    stream.read_exact(&mut response).await.unwrap();
    serde_json::from_slice(&response).unwrap()
}

#[tokio::test]
async fn test_local_ipc_production_adapter_rejects_unauthorized_and_obsolete_operations() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let api = PumasApi::builder(temp_dir.path())
        .with_hf_client(false)
        .with_process_manager(false)
        .build()
        .await
        .unwrap();
    let port = api.start_ipc_server().await.unwrap();

    let unauthorized = raw_local_ipc_call(
        port,
        serde_json::json!({
            "jsonrpc": "2.0",
            "method": "model_library_selector_snapshot",
            "params": {
                "request": {},
                "connection_token": "synthetic-invalid-local-token",
            },
            "id": 1,
        }),
    )
    .await;
    assert_eq!(unauthorized["error"]["code"], -32602);
    assert_eq!(unauthorized["error"]["data"]["class"], "invalid_params");
    assert_eq!(
        unauthorized["error"]["message"],
        "Invalid local IPC parameters"
    );
    assert!(!unauthorized
        .to_string()
        .contains("synthetic-invalid-local-token"));

    for (id, method) in [
        "list_models",
        "get_hf_download_progress",
        "cancel_hf_download",
        "pause_hf_download",
        "resume_hf_download",
        "list_hf_downloads",
        "list_interrupted_downloads",
    ]
    .into_iter()
    .enumerate()
    {
        let obsolete = raw_local_ipc_call(
            port,
            serde_json::json!({
                "jsonrpc": "2.0",
                "method": method,
                "params": {},
                "id": id + 2,
            }),
        )
        .await;
        assert_eq!(obsolete["error"]["code"], -32601, "method={method}");
        assert_eq!(
            obsolete["error"]["data"]["class"], "method_not_found",
            "method={method}"
        );
        assert!(obsolete.get("result").is_none(), "method={method}");
    }
}

#[tokio::test]
async fn backend_setup_api_reads_and_rejects_without_installing() {
    use pumas_library::conversion::QuantBackend;

    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let api = PumasApi::builder(temp_dir.path()).build().await.unwrap();
    for backend in [
        QuantBackend::PythonConversion,
        QuantBackend::LlamaCpp,
        QuantBackend::Nvfp4,
        QuantBackend::Sherry,
    ] {
        assert!(api.get_backend_setup(backend).unwrap().is_none());
        for token in ["invalid", "00112233-4455-4677-8899-aabbccddeeff"] {
            assert!(matches!(
                api.start_backend_setup(backend, Some(token)).await,
                Err(PumasError::InvalidParams { .. })
            ));
        }
        assert!(api.get_backend_setup(backend).unwrap().is_none());
    }
    assert!(api.get_conversion_setup().is_none());
    assert!(!api
        .launcher_data_dir()
        .join("conversion-setup.lock")
        .exists());
    api.shutdown_conversion_setup().await.unwrap();
    for backend in [
        QuantBackend::PythonConversion,
        QuantBackend::LlamaCpp,
        QuantBackend::Nvfp4,
        QuantBackend::Sherry,
    ] {
        assert!(matches!(
            api.start_backend_setup(backend, None).await,
            Err(PumasError::InstallationCancelled)
        ));
        assert!(api.get_backend_setup(backend).unwrap().is_none());
    }
    api.shutdown_conversion_setup().await.unwrap();
    api.shutdown_conversions().await.unwrap();
    api.shutdown_downloads().await.unwrap();
}

#[tokio::test]
async fn test_api_creation_succeeds() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let api = PumasApi::builder(temp_dir.path()).build().await;
    assert!(api.is_ok());
}

#[tokio::test]
async fn test_api_creation_with_auto_create_dirs() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let _registry = registry_test_guard(temp_dir.path());
    // Don't create directories manually - test auto_create_dirs
    let api = PumasApi::builder(temp_dir.path())
        .auto_create_dirs(true)
        .build()
        .await;
    assert!(api.is_ok());
}

#[tokio::test]
async fn test_api_creation_fails_for_nonexistent_path() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let _registry = registry_test_guard(temp_dir.path());
    let result = PumasApi::builder("/nonexistent/path/that/does/not/exist")
        .build()
        .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_api_paths() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let api = PumasApi::builder(temp_dir.path()).build().await.unwrap();

    // Test path methods
    // The owner works from the canonical root (on macOS /var is /private/var).
    assert_eq!(
        api.launcher_root(),
        &temp_dir.path().canonicalize().unwrap()
    );
    assert!(api.launcher_data_dir().ends_with("launcher-data"));
    assert!(api.metadata_dir().ends_with("metadata"));
    assert!(api.cache_dir().ends_with("cache"));
    assert!(api
        .versions_dir(AppId::LlamaCpp)
        .ends_with("llama-cpp-versions"));
}

#[tokio::test]
async fn test_get_status() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let api = PumasApi::builder(temp_dir.path()).build().await.unwrap();

    let status = api.get_status().await;
    assert!(status.is_ok());

    let status = status.unwrap();
    assert!(status.success);
    assert!(!status.version.is_empty());
    assert_eq!(status.message, "Ready");
}

#[tokio::test]
async fn a_fresh_install_has_no_profile_and_never_reports_a_local_ollama() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let api = PumasApi::builder(temp_dir.path()).build().await.unwrap();

    let snapshot = api.get_runtime_profiles_snapshot().await.unwrap();
    assert!(snapshot.success);
    assert!(snapshot.snapshot.profiles.is_empty());
    assert_eq!(snapshot.snapshot.default_profile_id, None);

    let status = api.get_status().await.unwrap();

    assert!(status.success);
    assert!(!status.ollama_running);
}

// Linux launches every binary runtime. Windows and macOS launch the runtimes
// supported there (llama.cpp on both) and
// refuse the others before anything is spawned, with a reason that names the
// provider and the platform (the exact lists are unit-tested in
// `process_owner_platform_tests`).
fn expect_binary_launch_result(
    result: pumas_library::Result<pumas_library::models::LaunchResponse>,
    provider: &str,
) -> Option<pumas_library::models::LaunchResponse> {
    let launches = cfg!(target_os = "linux") || provider == "llama.cpp";
    if launches {
        return Some(result.unwrap());
    }
    let platform = if cfg!(windows) { "Windows" } else { "macOS" };
    let refusal =
        format!("{provider} profiles cannot be launched as managed processes on {platform};");
    assert!(
        matches!(&result, Err(PumasError::Other(message))
            if message.starts_with(&refusal) && message.contains("the managed runtimes supported there are: ")),
        "expected the {platform} refusal for {provider} profiles, got {result:?}"
    );
    None
}

#[tokio::test]
async fn test_launch_llama_cpp_router_profile_reports_profile_scoped_failure() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let api = PumasApi::builder(temp_dir.path()).build().await.unwrap();

    let profile = RuntimeProfileConfig {
        profile_id: RuntimeProfileId::parse("llama-router-test").unwrap(),
        provider: RuntimeProviderId::LlamaCpp,
        provider_mode: RuntimeProviderMode::LlamaCppRouter,
        management_mode: RuntimeManagementMode::Managed,
        name: "llama.cpp Router Test".to_string(),
        enabled: true,
        endpoint_url: RuntimeEndpointUrl::parse("http://127.0.0.1:18080").ok(),
        port: RuntimePort::parse(18080).ok(),
        device: Default::default(),
        scheduler: Default::default(),
        runtime_version: None,
        options: Default::default(),
    };
    api.upsert_runtime_profile(profile).await.unwrap();

    let version_dir = temp_dir.path().join("launcher-data").join("llama-cpp");
    std::fs::create_dir_all(&version_dir).unwrap();
    let response = api
        .launch_runtime_profile(
            RuntimeProfileId::parse("llama-router-test").unwrap(),
            "local-build",
            &version_dir,
        )
        .await;
    let Some(response) = expect_binary_launch_result(response, "llama.cpp") else {
        return;
    };

    assert!(!response.success);
    assert!(
        response
            .error
            .as_deref()
            .unwrap_or_default()
            .starts_with("Runtime spawn failed:"),
        "unexpected launch failure: {:?}",
        response.error
    );
    let preset_path = temp_dir
        .path()
        .join("launcher-data/runtime-profiles/llama-cpp/llama-router-test/models-preset.ini");
    let preset = std::fs::read_to_string(&preset_path).unwrap();
    assert!(preset.contains("[*]\nload-on-startup = false"));

    let snapshot = api.get_runtime_profiles_snapshot().await.unwrap();
    let status = snapshot
        .snapshot
        .statuses
        .iter()
        .find(|status| status.profile_id.as_str() == "llama-router-test")
        .unwrap();
    assert_eq!(status.state, RuntimeLifecycleState::Failed);
    assert!(status
        .last_error
        .as_deref()
        .unwrap_or_default()
        .starts_with("Runtime spawn failed:"));
}

#[tokio::test]
async fn test_launch_llama_cpp_dedicated_profile_requires_model_binding() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let api = PumasApi::builder(temp_dir.path()).build().await.unwrap();

    let profile = RuntimeProfileConfig {
        profile_id: RuntimeProfileId::parse("llama-dedicated-test").unwrap(),
        provider: RuntimeProviderId::LlamaCpp,
        provider_mode: RuntimeProviderMode::LlamaCppDedicated,
        management_mode: RuntimeManagementMode::Managed,
        name: "llama.cpp Dedicated Test".to_string(),
        enabled: true,
        endpoint_url: RuntimeEndpointUrl::parse("http://127.0.0.1:18081").ok(),
        port: RuntimePort::parse(18081).ok(),
        device: Default::default(),
        scheduler: Default::default(),
        runtime_version: None,
        options: Default::default(),
    };
    api.upsert_runtime_profile(profile).await.unwrap();

    let model_dir = temp_dir
        .path()
        .join("shared-resources/models/llm/test/dedicated-model");
    std::fs::create_dir_all(&model_dir).unwrap();
    let model_path = model_dir.join("dedicated-model.gguf");
    std::fs::write(&model_path, b"gguf").unwrap();

    let version_dir = temp_dir.path().join("launcher-data").join("llama-cpp");
    std::fs::create_dir_all(&version_dir).unwrap();
    let response = api
        .launch_runtime_profile_for_model(
            RuntimeProfileId::parse("llama-dedicated-test").unwrap(),
            "local-build",
            &version_dir,
            Some("llm/test/dedicated-model"),
        )
        .await;
    let Some(response) = expect_binary_launch_result(response, "llama.cpp") else {
        return;
    };

    assert!(!response.success);
    assert!(response
        .error
        .as_deref()
        .unwrap_or_default()
        .starts_with("Runtime spawn failed:"));

    let snapshot = api.get_runtime_profiles_snapshot().await.unwrap();
    let status = snapshot
        .snapshot
        .statuses
        .iter()
        .find(|status| status.profile_id.as_str() == "llama-dedicated-test")
        .unwrap();
    assert_eq!(status.state, RuntimeLifecycleState::Failed);
}

#[tokio::test]
async fn test_stop_runtime_profile_without_pid_is_profile_scoped() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let api = PumasApi::builder(temp_dir.path()).build().await.unwrap();

    let mut profile = RuntimeProfileConfig::managed(
        RuntimeProfileId::parse("llama-stop-profile").unwrap(),
        RuntimeProviderId::LlamaCpp,
        RuntimeProviderMode::LlamaCppRouter,
        "llama.cpp Stop Profile",
    );
    profile.endpoint_url = None;
    profile.port = RuntimePort::parse(12556).ok();
    api.upsert_runtime_profile(profile).await.unwrap();

    let stopped = api
        .stop_runtime_profile(RuntimeProfileId::parse("llama-stop-profile").unwrap())
        .await
        .unwrap();

    assert!(!stopped);
    let snapshot = api.get_runtime_profiles_snapshot().await.unwrap();
    let status = snapshot
        .snapshot
        .statuses
        .iter()
        .find(|status| status.profile_id.as_str() == "llama-stop-profile")
        .unwrap();
    assert_eq!(status.state, RuntimeLifecycleState::Stopped);
    assert!(status.last_error.is_none());
}

#[tokio::test]
async fn test_onnx_profile_without_a_host_is_refused_and_leaves_no_shutdown_work() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let api = PumasApi::builder(temp_dir.path()).build().await.unwrap();
    let profile_id = RuntimeProfileId::parse("onnx-shutdown-profile").unwrap();

    // ONNX Runtime runs in an ONNX host process per profile, never in the
    // backend. A backend that registered no host executable refuses the
    // launch with the reason, so shutdown has no ONNX work to do.
    let profile = RuntimeProfileConfig {
        profile_id: profile_id.clone(),
        provider: RuntimeProviderId::OnnxRuntime,
        provider_mode: RuntimeProviderMode::OnnxServe,
        management_mode: RuntimeManagementMode::Managed,
        name: "ONNX Shutdown Profile".to_string(),
        enabled: true,
        endpoint_url: None,
        port: None,
        device: Default::default(),
        scheduler: Default::default(),
        runtime_version: None,
        options: Default::default(),
    };
    api.upsert_runtime_profile(profile).await.unwrap();
    let refusal = api
        .launch_runtime_profile(profile_id.clone(), "in-process", temp_dir.path())
        .await
        .unwrap_err()
        .to_string();
    // Builds without ONNX Runtime support refuse for that reason instead.
    assert!(
        refusal.contains("registered no ONNX host executable")
            || refusal.contains("no ONNX Runtime support"),
        "{refusal}"
    );

    let summary = api.stop_all_managed_runtime_profiles().await.unwrap();
    assert_eq!(summary.processes_stopped, 0);
    assert!(summary.errors.is_empty());
    let runtime_status = api.get_runtime_profiles_snapshot().await.unwrap();
    assert!(runtime_status
        .snapshot
        .statuses
        .iter()
        .filter(|status| status.profile_id == profile_id)
        .all(|status| status.state != RuntimeLifecycleState::Running));
}

/// A llama.cpp version whose server runs `script`, and a router profile on it.
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
async fn engine_profile(api: &PumasApi, version_dir: &Path, script: &str) -> RuntimeProfileId {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(version_dir).unwrap();
    let server = version_dir.join("llama-server");
    std::fs::write(&server, format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();
    let profile_id = RuntimeProfileId::parse("fake-engine").unwrap();
    let mut profile = RuntimeProfileConfig::managed(
        profile_id.clone(),
        RuntimeProviderId::LlamaCpp,
        RuntimeProviderMode::LlamaCppRouter,
        "Fake engine",
    );
    profile.endpoint_url = None;
    api.upsert_runtime_profile(profile).await.unwrap();
    profile_id
}

#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
async fn wait_for_failed(
    api: &PumasApi,
    profile_id: &RuntimeProfileId,
) -> pumas_library::models::RuntimeProfileStatus {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            let snapshot = api.get_runtime_profiles_snapshot().await.unwrap().snapshot;
            let status = snapshot
                .statuses
                .into_iter()
                .find(|status| &status.profile_id == profile_id)
                .unwrap();
            if status.state == RuntimeLifecycleState::Failed {
                return status;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the engine's end is noticed")
}

#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
fn instance_entries(root: &Path) -> usize {
    pumas_library::registry::LibraryRegistry::open_at(&root.join("registry-test/registry.db"))
        .unwrap()
        .list_instances()
        .unwrap()
        .len()
}

/// An engine that dies by itself can be started again without a stop in
/// between, and closing Pumas afterwards releases the instance entry: no
/// process is left that the entry would guard.
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
#[tokio::test]
async fn a_crashed_engine_starts_again_and_does_not_block_shutdown() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let api = PumasApi::builder(temp_dir.path()).build().await.unwrap();
    let version_dir = temp_dir.path().join("llama-cpp-versions/fake");
    let profile_id = engine_profile(
        &api,
        &version_dir,
        // A signal that leaves no core file, unlike the abort of a real engine.
        "echo 'ggml-cuda.cu:128: CUDA error: out of memory' >&2; kill -USR1 $$",
    )
    .await;
    for _ in 0..2 {
        let launched = api
            .launch_runtime_profile(profile_id.clone(), "fake", &version_dir)
            .await
            .unwrap();
        assert!(launched.success, "{:?}", launched.error);
        let status = wait_for_failed(&api, &profile_id).await;
        let reason = status.last_error.unwrap();
        assert!(reason.contains("ran out of GPU memory"), "{reason}");
    }
    api.shutdown_instance().await.unwrap();
    assert_eq!(instance_entries(temp_dir.path()), 0);
}

/// The entry stays while a process that a launch found running still runs.
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
#[tokio::test]
async fn a_running_process_keeps_the_instance_entry() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let api = PumasApi::builder(temp_dir.path()).build().await.unwrap();
    let version_dir = temp_dir.path().join("llama-cpp-versions/fake");
    let profile_id = engine_profile(&api, &version_dir, "exit 3").await;
    let launched = api
        .launch_runtime_profile(profile_id.clone(), "fake", &version_dir)
        .await
        .unwrap();
    let reason = wait_for_failed(&api, &profile_id).await.last_error.unwrap();
    assert_eq!(reason, "Managed runtime exited: exit status: 3");
    // As an engine that outlived an earlier Pumas would have left it.
    let log_path = launched.log_path.unwrap();
    let pid_file = Path::new(&log_path).parent().unwrap().join("runtime.pid");
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        while pid_file.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    std::fs::write(&pid_file, std::process::id().to_string()).unwrap();
    let refused = api
        .launch_runtime_profile(profile_id.clone(), "fake", &version_dir)
        .await
        .unwrap();
    assert!(!refused.success);
    // Another provider would have another PID file, and lose sight of it.
    let refused = api.delete_runtime_profile(profile_id).await.unwrap_err();
    assert!(refused
        .to_string()
        .contains("may still have a running process"));
    let error = api.shutdown_instance().await.unwrap_err().to_string();
    assert!(error.contains("instance shutdown incomplete"), "{error}");
    assert!(error.contains("not provably stale"), "{error}");
    assert_eq!(instance_entries(temp_dir.path()), 1);
}

/// Once the process that a PID file named is gone, nothing holds the entry.
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
#[tokio::test]
async fn an_older_process_that_ended_meanwhile_does_not_block_shutdown() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let api = PumasApi::builder(temp_dir.path()).build().await.unwrap();
    let version_dir = temp_dir.path().join("llama-cpp-versions/fake");
    let profile_id = engine_profile(&api, &version_dir, "exit 3").await;
    let launched = api
        .launch_runtime_profile(profile_id.clone(), "fake", &version_dir)
        .await
        .unwrap();
    wait_for_failed(&api, &profile_id).await;
    let log_path = launched.log_path.unwrap();
    let pid_file = Path::new(&log_path).parent().unwrap().join("runtime.pid");
    let mut older = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .unwrap();
    std::fs::write(&pid_file, older.id().to_string()).unwrap();
    let refused = api
        .launch_runtime_profile(profile_id, "fake", &version_dir)
        .await
        .unwrap();
    assert!(!refused.success);
    older.kill().unwrap();
    older.wait().unwrap();
    api.shutdown_instance().await.unwrap();
    assert_eq!(instance_entries(temp_dir.path()), 0);
}

/// A launch that never started a process leaves nothing to stop.
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
#[tokio::test]
async fn an_engine_that_could_not_start_does_not_block_shutdown() {
    use std::os::unix::fs::PermissionsExt;
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let api = PumasApi::builder(temp_dir.path()).build().await.unwrap();
    let version_dir = temp_dir.path().join("llama-cpp-versions/fake");
    let profile_id = engine_profile(&api, &version_dir, "exec sleep 30").await;
    let server = version_dir.join("llama-server");
    std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o644)).unwrap();
    let refused = api
        .launch_runtime_profile(profile_id.clone(), "fake", &version_dir)
        .await
        .unwrap();
    assert!(!refused.success);
    assert!(refused.error.unwrap().contains("Runtime spawn failed"));
    // Repaired, the same profile starts without a stop in between.
    std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();
    let launched = api
        .launch_runtime_profile(profile_id, "fake", &version_dir)
        .await
        .unwrap();
    assert!(launched.success, "{:?}", launched.error);
    api.shutdown_instance().await.unwrap();
}

#[tokio::test]
async fn test_get_disk_space() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let api = PumasApi::builder(temp_dir.path()).build().await.unwrap();

    let disk_space = api.get_disk_space().await;
    assert!(disk_space.is_ok());

    let disk_space = disk_space.unwrap();
    assert!(disk_space.success);
    assert!(disk_space.total > 0);
    assert!(disk_space.free <= disk_space.total);
    assert!(disk_space.used <= disk_space.total);
    assert!(disk_space.percent >= 0.0 && disk_space.percent <= 100.0);
}

#[tokio::test]
async fn test_get_system_resources() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let api = PumasApi::builder(temp_dir.path()).build().await.unwrap();

    let resources = api.get_system_resources().await;
    assert!(resources.is_ok());

    let resources = resources.unwrap();
    assert!(resources.success);
    assert!(resources.resources.cpu.usage >= 0.0 && resources.resources.cpu.usage <= 100.0);
    assert!(resources.resources.ram.usage >= 0.0 && resources.resources.ram.usage <= 100.0);
    assert!(resources.resources.disk.usage >= 0.0 && resources.resources.disk.usage <= 100.0);
    assert!(resources.resources.ram.total > 0);
}

#[tokio::test]
async fn test_background_fetch_flag() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let api = PumasApi::builder(temp_dir.path()).build().await.unwrap();

    // Initially should be false
    assert!(!api.has_background_fetch_completed().await);

    // Reset should work
    api.reset_background_fetch_flag().await;
    assert!(!api.has_background_fetch_completed().await);
}

#[tokio::test]
async fn test_open_path_with_invalid_path() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let api = PumasApi::builder(temp_dir.path()).build().await.unwrap();

    // Opening a non-existent path should fail gracefully
    let result = api.open_path("/nonexistent/path/that/does/not/exist").await;
    // This may succeed or fail depending on the system,
    // but it should not panic
    let _ = result;
}

#[tokio::test]
async fn test_open_url_with_invalid_url() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let api = PumasApi::builder(temp_dir.path()).build().await.unwrap();

    // Opening an invalid URL should fail gracefully
    let result = api.open_url("not-a-valid-url").await;
    // This may succeed or fail depending on the system,
    // but it should not panic
    let _ = result;
}

#[tokio::test]
async fn test_open_directory_for_nonexistent_path() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let api = PumasApi::builder(temp_dir.path()).build().await.unwrap();

    // Opening non-existent directory should fail
    let result = api.open_directory(Path::new("/nonexistent/path")).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_model_library_list_with_empty_library() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let api = PumasApi::builder(temp_dir.path()).build().await.unwrap();

    // With no models, list should return empty
    let models = api.list_models().await;
    assert!(models.is_ok());
    assert!(models.unwrap().is_empty());
}

#[tokio::test]
async fn test_model_search_with_empty_library() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let api = PumasApi::builder(temp_dir.path()).build().await.unwrap();

    // Searching empty library should return empty results
    let result = api.search_models("test", 10, 0).await;
    assert!(result.is_ok());
    let search = result.unwrap();
    assert!(search.models.is_empty());
    assert_eq!(search.total_count, 0);
}

#[tokio::test]
async fn test_api_creation_clean_startup_remains_idle() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let api = PumasApi::builder(temp_dir.path())
        .with_hf_client(false)
        .with_process_manager(false)
        .build()
        .await
        .unwrap();

    let models_root = temp_dir.path().join("shared-resources").join("models");
    let db_path = models_root.join("models.db");
    let wal_path = models_root.join("models.db-wal");
    let shm_path = models_root.join("models.db-shm");

    let db_modified_before = std::fs::metadata(&db_path).unwrap().modified().unwrap();
    let wal_modified_before = std::fs::metadata(&wal_path)
        .ok()
        .and_then(|metadata| metadata.modified().ok());
    let shm_modified_before = std::fs::metadata(&shm_path)
        .ok()
        .and_then(|metadata| metadata.modified().ok());

    tokio::time::sleep(std::time::Duration::from_millis(300)).await;

    let db_modified_after = std::fs::metadata(&db_path).unwrap().modified().unwrap();
    let wal_modified_after = std::fs::metadata(&wal_path)
        .ok()
        .and_then(|metadata| metadata.modified().ok());
    let shm_modified_after = std::fs::metadata(&shm_path)
        .ok()
        .and_then(|metadata| metadata.modified().ok());

    assert_eq!(db_modified_before, db_modified_after);
    assert_eq!(wal_modified_before, wal_modified_after);
    assert_eq!(shm_modified_before, shm_modified_after);
    assert_eq!(
        WalkDir::new(&models_root)
            .into_iter()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_type().is_file())
            .filter(|entry| entry.file_name() == "metadata.json")
            .count(),
        0
    );

    drop(api);
}

#[tokio::test]
async fn test_get_model_nonexistent() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let api = PumasApi::builder(temp_dir.path()).build().await.unwrap();

    // Getting non-existent model should return None
    let model = api.get_model("nonexistent-model-id").await;
    assert!(model.is_ok());
    assert!(model.unwrap().is_none());
}

#[tokio::test]
async fn test_get_inference_settings_applies_qwen_diffusion_overrides() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let model_id = "diffusion/qwen/qwen-image-2512";
    let model_dir = temp_dir
        .path()
        .join("shared-resources/models")
        .join(model_id);
    std::fs::create_dir_all(&model_dir).unwrap();
    std::fs::write(model_dir.join("model.safetensors"), b"test").unwrap();
    std::fs::write(
        model_dir.join("metadata.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "model_id": model_id,
            "family": "Qwen",
            "model_type": "diffusion",
            "official_name": "Qwen-Image-2512",
            "cleaned_name": "qwen-image-2512",
            "repo_id": "Qwen/Qwen-Image-2512",
            "inference_settings": null
        }))
        .unwrap(),
    )
    .unwrap();

    let api = PumasApi::builder(temp_dir.path()).build().await.unwrap();
    let settings = api.get_inference_settings(model_id).await.unwrap();
    let keys: Vec<&str> = settings
        .iter()
        .map(|setting| setting.key.as_str())
        .collect();

    assert!(keys.contains(&"num_inference_steps"));
    assert!(keys.contains(&"true_cfg_scale"));
    assert!(keys.contains(&"width"));
    assert!(keys.contains(&"height"));
    assert!(keys.contains(&"seed"));
    assert!(!keys.contains(&"guidance_scale"));
}

/// A GGUF holding only the given string metadata keys.
fn gguf_with_string_keys(keys: &[(&str, &str)]) -> Vec<u8> {
    let mut bytes = b"GGUF".to_vec();
    bytes.extend_from_slice(&3_u32.to_le_bytes());
    bytes.extend_from_slice(&0_u64.to_le_bytes());
    bytes.extend_from_slice(&(keys.len() as u64).to_le_bytes());
    for (key, value) in keys {
        bytes.extend_from_slice(&(key.len() as u64).to_le_bytes());
        bytes.extend_from_slice(key.as_bytes());
        bytes.extend_from_slice(&8_u32.to_le_bytes());
        bytes.extend_from_slice(&(value.len() as u64).to_le_bytes());
        bytes.extend_from_slice(value.as_bytes());
    }
    bytes
}

#[tokio::test]
async fn settings_of_a_gguf_model_that_takes_none_are_kept_for_other_apps() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let model_id = "embedding/test/embedder-gguf";
    let model_dir = temp_dir
        .path()
        .join("shared-resources/models")
        .join(model_id);
    std::fs::create_dir_all(&model_dir).unwrap();
    std::fs::write(model_dir.join("model.gguf"), gguf_with_string_keys(&[])).unwrap();
    std::fs::write(
        model_dir.join("metadata.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "model_id": model_id,
            "model_type": "embedding",
            "inference_settings": [
                {"key": "temperature", "label": "Temperature", "param_type": "Number", "default": 0.7}
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let api = PumasApi::builder(temp_dir.path()).build().await.unwrap();
    // Pumas applies nothing to it, so its settings are edited as stored
    // for other apps, and a save can remove them.
    let view = api.get_inference_settings_view(model_id).await.unwrap();
    assert!(!view.applied_by_pumas);
    assert_eq!(view.settings.len(), 1);
    api.update_inference_settings(model_id, Vec::new())
        .await
        .unwrap();
    let stored: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(model_dir.join("metadata.json")).unwrap())
            .unwrap();
    assert!(stored
        .get("inference_settings")
        .is_none_or(serde_json::Value::is_null));
}

#[tokio::test]
async fn gguf_text_settings_are_owned_validated_and_applied_from_the_saved_revision() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let model_id = "llm/test/thinking-gguf";
    let model_dir = temp_dir
        .path()
        .join("shared-resources/models")
        .join(model_id);
    std::fs::create_dir_all(&model_dir).unwrap();
    std::fs::write(
        model_dir.join("model.gguf"),
        gguf_with_string_keys(&[(
            "tokenizer.chat_template",
            "{%- if enable_thinking is defined and not enable_thinking %}{% endif %}",
        )]),
    )
    .unwrap();
    // Settings the importer wrote before Pumas applied them.
    std::fs::write(
        model_dir.join("metadata.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "model_id": model_id,
            "model_type": "llm",
            "inference_settings": [
                {"key": "gpu_layers", "label": "GPU Layers", "param_type": "Integer", "default": -1},
                {"key": "temperature", "label": "Temperature", "param_type": "Number", "default": 0.7},
                {"key": "top_p", "label": "Top P", "param_type": "Number", "default": 0.8},
                {"key": "top_k", "label": "Top K", "param_type": "Integer", "default": -5},
                {"key": "seed", "label": "Seed", "param_type": "Integer", "default": -1}
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let api = PumasApi::builder(temp_dir.path()).build().await.unwrap();
    let settings = api.get_inference_settings(model_id).await.unwrap();
    let value = |settings: &[pumas_library::models::InferenceParamSchema], key: &str| {
        settings
            .iter()
            .find(|setting| setting.key == key)
            .map(|setting| setting.default.clone())
    };
    // Run options own placement: a stored gpu_layers is listed for other
    // apps, and no runtime receives it.
    let gpu_layers = settings
        .iter()
        .find(|setting| setting.key == "gpu_layers")
        .unwrap();
    assert!(gpu_layers.blank_means.is_none());
    assert!(gpu_layers
        .runtimes
        .as_ref()
        .unwrap()
        .iter()
        .all(|runtime| !runtime.applied));
    assert_eq!(
        value(&settings, "temperature"),
        Some(serde_json::Value::Null)
    );
    assert_eq!(value(&settings, "top_p"), Some(serde_json::json!(0.8)));
    let thinking = settings
        .iter()
        .find(|setting| setting.key == "reasoning_effort")
        .unwrap();
    assert_eq!(
        thinking.constraints.as_ref().unwrap().allowed_values,
        Some(vec![
            serde_json::json!({"value": "none", "label": "Off"}),
            serde_json::json!({"value": "on", "label": "On"}),
        ])
    );
    assert!(thinking
        .runtimes
        .as_ref()
        .is_some_and(|runtimes| runtimes.len() == 2));

    // A level the template cannot honour is refused with its reason.
    let mut refused = settings.clone();
    refused[0].default = serde_json::json!("high");
    let error = api
        .update_inference_settings(model_id, refused)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("reasoning_effort"), "{error}");

    let mut chosen = settings.clone();
    for setting in &mut chosen {
        setting.default = match setting.key.as_str() {
            "reasoning_effort" => serde_json::json!("none"),
            "temperature" => serde_json::json!(0.7),
            _ => setting.default.clone(),
        };
    }
    // A key the runtimes do not take is stored for other apps, not refused.
    chosen.push(pumas_library::models::InferenceParamSchema {
        key: "num_ctx".into(),
        label: "Other app context".into(),
        param_type: pumas_library::models::ParamType::Integer,
        default: serde_json::json!(8192),
        description: None,
        constraints: None,
        blank_means: None,
        runtimes: None,
    });
    api.update_inference_settings(model_id, chosen)
        .await
        .unwrap();

    let stored: serde_json::Value =
        serde_json::from_slice(&std::fs::read(model_dir.join("metadata.json")).unwrap()).unwrap();
    assert_eq!(stored["inference_settings_revision"], 2);
    let stored_settings = stored["inference_settings"].as_array().unwrap();
    assert!(stored_settings
        .iter()
        .all(|setting| setting.get("runtimes").is_none() && setting.get("blank_means").is_none()));
    // A save replaces only what the surface owns: the value stored before
    // it is kept as it was, and still not applied.
    assert!(stored_settings
        .iter()
        .any(|setting| setting["key"] == "gpu_layers" && setting["default"] == -1));
    assert!(stored_settings
        .iter()
        .any(|setting| setting["key"] == "num_ctx" && setting["default"] == 8192));
    // A stored value the surface cannot take was shown blank and left blank:
    // the save keeps it rather than erasing it.
    assert_eq!(value(&settings, "top_k"), Some(serde_json::Value::Null));
    assert!(stored_settings
        .iter()
        .any(|setting| setting["key"] == "top_k" && setting["default"] == -5));
    // The importer's seed -1 was never a choice: the revision 2 record drops it.
    assert!(stored_settings
        .iter()
        .all(|setting| setting["key"] != "seed" || setting["default"].is_null()));

    // At the saved revision 0.7 is a choice, and it is applied.
    let applied = api.get_applied_inference_settings(model_id).await.unwrap();
    assert_eq!(value(&applied, "temperature"), Some(serde_json::json!(0.7)));
    assert_eq!(
        value(&applied, "reasoning_effort"),
        Some(serde_json::json!("none"))
    );
    assert_eq!(value(&applied, "top_p"), Some(serde_json::json!(0.8)));
    assert_eq!(value(&applied, "gpu_layers"), None);

    // A save replaces only what it submits: the other saved values stay.
    let mut temperature = settings
        .iter()
        .find(|setting| setting.key == "temperature")
        .unwrap()
        .clone();
    temperature.default = serde_json::json!(0.5);
    api.update_inference_settings(model_id, vec![temperature])
        .await
        .unwrap();
    let applied = api.get_applied_inference_settings(model_id).await.unwrap();
    assert_eq!(value(&applied, "temperature"), Some(serde_json::json!(0.5)));
    assert_eq!(value(&applied, "top_p"), Some(serde_json::json!(0.8)));
    assert_eq!(
        value(&applied, "reasoning_effort"),
        Some(serde_json::json!("none"))
    );

    // The view and every request read the same template: once the template
    // has no thinking controls, the saved level is not offered or sent. It
    // stays stored, listed as a value no runtime receives.
    std::fs::write(
        model_dir.join("model.gguf"),
        gguf_with_string_keys(&[("tokenizer.chat_template", "{{ messages }} plain")]),
    )
    .unwrap();
    let settings = api.get_inference_settings(model_id).await.unwrap();
    let thinking = settings
        .iter()
        .find(|setting| setting.key == "reasoning_effort")
        .unwrap();
    assert!(thinking.blank_means.is_none());
    assert!(thinking
        .runtimes
        .as_ref()
        .unwrap()
        .iter()
        .all(|runtime| !runtime.applied));
    let applied = api.get_applied_inference_settings(model_id).await.unwrap();
    assert_eq!(value(&applied, "reasoning_effort"), None);
    assert_eq!(value(&applied, "temperature"), Some(serde_json::json!(0.5)));

    // The view saves back as it is; a changed level the template cannot
    // take is refused with the reason; a null removes a setting stored for
    // other apps.
    api.update_inference_settings(model_id, settings.clone())
        .await
        .unwrap();
    let mut changed = settings.clone();
    for setting in &mut changed {
        if setting.key == "reasoning_effort" {
            setting.default = serde_json::json!("high");
        }
    }
    let refused = api
        .update_inference_settings(model_id, changed)
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("no thinking controls"), "{refused}");
    let mut removing = settings.clone();
    for setting in &mut removing {
        if matches!(setting.key.as_str(), "reasoning_effort" | "gpu_layers") {
            setting.default = serde_json::Value::Null;
        }
    }
    api.update_inference_settings(model_id, removing)
        .await
        .unwrap();
    let stored: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(model_dir.join("metadata.json")).unwrap())
            .unwrap();
    let keys: Vec<_> = stored["inference_settings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|setting| setting["key"].as_str().unwrap().to_owned())
        .collect();
    assert!(!keys.contains(&"gpu_layers".to_owned()), "{keys:?}");
    assert!(!keys.contains(&"reasoning_effort".to_owned()), "{keys:?}");
    assert!(keys.contains(&"num_ctx".to_owned()), "{keys:?}");

    // An unreadable template refuses the view with its reason; a request
    // still gets the other saved values, without a thinking level.
    std::fs::write(model_dir.join("model.gguf"), b"not a gguf header at all").unwrap();
    let error = api
        .get_inference_settings(model_id)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("could not be read"), "{error}");
    let applied = api.get_applied_inference_settings(model_id).await.unwrap();
    assert_eq!(value(&applied, "reasoning_effort"), None);
    assert_eq!(value(&applied, "temperature"), Some(serde_json::json!(0.5)));
}

#[tokio::test]
async fn settings_kept_for_other_apps_are_never_applied() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    // A pickle checkpoint: no runtime Pumas serves it with applies saved
    // settings.
    let model_id = "llm/test/pickle-llm";
    let model_dir = temp_dir
        .path()
        .join("shared-resources/models")
        .join(model_id);
    std::fs::create_dir_all(&model_dir).unwrap();
    std::fs::write(model_dir.join("model.bin"), b"test").unwrap();
    std::fs::write(
        model_dir.join("metadata.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "model_id": model_id,
            "model_type": "llm",
            "inference_settings": [
                {"key": "temperature", "label": "Temperature", "param_type": "Number", "default": 0.2}
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let api = PumasApi::builder(temp_dir.path()).build().await.unwrap();
    let settings = api.get_inference_settings(model_id).await.unwrap();
    assert_eq!(settings[0].default, serde_json::json!(0.2));
    assert!(settings[0].runtimes.is_none());
    assert!(api
        .get_applied_inference_settings(model_id)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn test_resolve_model_package_facts_is_lazy_api_surface() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let model_id = "llm/test/lazy-package-facts";
    let model_dir = temp_dir
        .path()
        .join("shared-resources/models")
        .join(model_id);
    std::fs::create_dir_all(&model_dir).unwrap();
    std::fs::write(
        model_dir.join("config.json"),
        r#"{"model_type":"llama","architectures":["LlamaForCausalLM"]}"#,
    )
    .unwrap();
    std::fs::write(
        model_dir.join("generation_config.json"),
        r#"{"max_new_tokens":64}"#,
    )
    .unwrap();
    std::fs::write(model_dir.join("model.safetensors"), b"test").unwrap();
    std::fs::write(
        model_dir.join("metadata.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "model_id": model_id,
            "family": "test",
            "model_type": "llm",
            "official_name": "Lazy Package Facts",
            "cleaned_name": "lazy-package-facts",
            "files": [{"name": "model.safetensors"}],
            "runtime_engine_hints": ["transformers"]
        }))
        .unwrap(),
    )
    .unwrap();

    let api = PumasApi::builder(temp_dir.path())
        .with_hf_client(false)
        .with_process_manager(false)
        .build()
        .await
        .unwrap();

    let facts = api.resolve_model_package_facts(model_id).await.unwrap();

    assert_eq!(facts.model_ref.model_id, model_id);
    // Package facts report the entry path in display form (no Windows \\?\).
    assert_eq!(
        std::path::Path::new(&facts.artifact.entry_path),
        std::path::PathBuf::from(pumas_library::platform::platform_display_path(
            &model_dir.canonicalize().unwrap()
        ))
    );
    assert_eq!(
        facts.artifact.artifact_kind,
        pumas_library::models::PackageArtifactKind::HfCompatibleDirectory
    );
    assert_eq!(
        facts.model_ref.selected_artifact_path.as_deref(),
        Some(facts.artifact.entry_path.as_str())
    );
    assert_eq!(
        facts
            .transformers
            .and_then(|evidence| evidence.config_model_type),
        Some("llama".to_string())
    );
    assert_eq!(
        facts.generation_defaults.source_path.as_deref(),
        Some("generation_config.json")
    );
}

#[tokio::test]
async fn test_model_library_update_feed_api_surface() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let model_id = "llm/test/update-feed";
    let model_dir = temp_dir
        .path()
        .join("shared-resources/models")
        .join(model_id);
    std::fs::create_dir_all(&model_dir).unwrap();
    std::fs::write(
        model_dir.join("config.json"),
        r#"{"model_type":"llama","architectures":["LlamaForCausalLM"]}"#,
    )
    .unwrap();
    std::fs::write(model_dir.join("model.safetensors"), b"test").unwrap();
    std::fs::write(
        model_dir.join("metadata.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "model_id": model_id,
            "family": "test",
            "model_type": "llm",
            "official_name": "Update Feed",
            "cleaned_name": "update-feed",
            "files": [{"name": "model.safetensors"}],
            "runtime_engine_hints": ["transformers"]
        }))
        .unwrap(),
    )
    .unwrap();

    let api = PumasApi::builder(temp_dir.path())
        .with_hf_client(false)
        .with_process_manager(false)
        .build()
        .await
        .unwrap();

    let initial = api
        .list_model_library_updates_since(None, 100)
        .await
        .unwrap();
    assert!(!initial.stale_cursor);
    assert!(initial.events.is_empty());

    let snapshot = api
        .model_package_facts_summary_snapshot(100, 0)
        .await
        .unwrap();
    let item = snapshot
        .items
        .iter()
        .find(|item| item.model_id == model_id)
        .expect("model should appear in summary snapshot");
    assert_eq!(item.status, ModelPackageFactsSummaryStatus::Missing);

    let summary = api
        .resolve_model_package_facts_summary(model_id)
        .await
        .unwrap();
    assert_eq!(summary.model_id, model_id);
    assert_eq!(summary.status, ModelPackageFactsSummaryStatus::Regenerated);
    assert!(summary.summary.is_some());

    let feed = api
        .list_model_library_updates_since(Some(&initial.cursor), 100)
        .await
        .unwrap();

    assert!(feed.events.iter().any(|event| {
        event.model_id == model_id
            && event.change_kind == ModelLibraryChangeKind::PackageFactsModified
            && event.fact_family == ModelFactFamily::PackageFacts
    }));

    let snapshot = api
        .model_package_facts_summary_snapshot(100, 0)
        .await
        .unwrap();
    let item = snapshot
        .items
        .iter()
        .find(|item| item.model_id == model_id)
        .expect("model should appear in summary snapshot");
    assert_eq!(item.status, ModelPackageFactsSummaryStatus::Cached);
    assert!(item.summary.is_some());
}

#[tokio::test]
async fn test_model_library_selector_snapshot_is_direct_and_does_not_regenerate_facts() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let model_id = "llm/test/selector-direct";
    let model_dir = temp_dir
        .path()
        .join("shared-resources/models")
        .join(model_id);
    let entry_path = model_dir.join("model.safetensors");
    std::fs::create_dir_all(&model_dir).unwrap();
    std::fs::write(model_dir.join("config.json"), r#"{"model_type":"llama"}"#).unwrap();
    std::fs::write(&entry_path, b"test").unwrap();
    std::fs::write(
        model_dir.join("metadata.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "model_id": model_id,
            "family": "test",
            "model_type": "llm",
            "official_name": "Selector Direct",
            "cleaned_name": "selector-direct",
            "repo_id": "example/selector-direct",
            "selected_artifact_id": "model.safetensors",
            "entry_path": entry_path.display().to_string(),
            "storage_kind": "library_owned",
            "validation_state": "valid",
            "task_type_primary": "text-generation",
            "runtime_engine_hints": ["transformers"],
            "files": [{"name": "model.safetensors"}]
        }))
        .unwrap(),
    )
    .unwrap();

    let api = PumasApi::builder(temp_dir.path())
        .with_hf_client(false)
        .with_process_manager(false)
        .build()
        .await
        .unwrap();

    let selector = api
        .model_library_selector_snapshot(ModelLibrarySelectorSnapshotRequest {
            limit: Some(100),
            ..ModelLibrarySelectorSnapshotRequest::default()
        })
        .await
        .unwrap();
    let row = selector
        .rows
        .iter()
        .find(|row| row.model_id == model_id)
        .expect("model should appear in selector snapshot");

    assert_eq!(row.repo_id.as_deref(), Some("example/selector-direct"));
    assert_eq!(
        row.selected_artifact_id.as_deref(),
        Some("model.safetensors")
    );
    assert_eq!(row.entry_path_state, ModelEntryPathState::Ready);
    assert_eq!(row.artifact_state, ModelArtifactState::Ready);
    assert!(row.is_executable_reference_ready());
    assert_eq!(
        row.package_facts_summary_status,
        ModelPackageFactsSummaryStatus::Missing
    );

    let package_snapshot = api
        .model_package_facts_summary_snapshot(100, 0)
        .await
        .unwrap();
    let package_item = package_snapshot
        .items
        .iter()
        .find(|item| item.model_id == model_id)
        .expect("model should remain visible in package-facts snapshot");
    assert_eq!(package_item.status, ModelPackageFactsSummaryStatus::Missing);
}

#[tokio::test]
async fn test_subscribe_model_library_updates_since_recovers_snapshot_gap() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let api = PumasApi::builder(temp_dir.path())
        .with_hf_client(false)
        .with_process_manager(false)
        .build()
        .await
        .unwrap();

    let selector = api
        .model_library_selector_snapshot(ModelLibrarySelectorSnapshotRequest::default())
        .await
        .unwrap();

    let model_id = "llm/test/subscription-gap";
    let model_dir = temp_dir
        .path()
        .join("shared-resources/models")
        .join(model_id);
    std::fs::create_dir_all(&model_dir).unwrap();
    std::fs::write(model_dir.join("config.json"), r#"{"model_type":"llama"}"#).unwrap();
    std::fs::write(model_dir.join("model.safetensors"), b"test").unwrap();
    std::fs::write(
        model_dir.join("metadata.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "model_id": model_id,
            "family": "test",
            "model_type": "llm",
            "official_name": "Subscription Gap",
            "cleaned_name": "subscription-gap",
            "files": [{"name": "model.safetensors"}]
        }))
        .unwrap(),
    )
    .unwrap();

    let models = api.list_models().await.unwrap();
    assert!(models.iter().any(|model| model.id == model_id));

    let subscription = api
        .subscribe_model_library_updates_since(&selector.cursor)
        .await
        .unwrap();

    assert!(!subscription.stale_cursor);
    assert!(!subscription.snapshot_required);
    assert_eq!(subscription.requested_cursor, selector.cursor);
    assert!(subscription.recovered_events.iter().any(|event| {
        event.model_id == model_id && event.change_kind == ModelLibraryChangeKind::ModelAdded
    }));
    assert_eq!(
        subscription.cursor_after_recovery,
        subscription
            .recovered_events
            .last()
            .map(|event| event.cursor.clone())
            .unwrap()
    );
}

#[tokio::test]
async fn test_subscribe_model_library_updates_since_reports_stale_cursor() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let api = PumasApi::builder(temp_dir.path())
        .with_hf_client(false)
        .with_process_manager(false)
        .build()
        .await
        .unwrap();

    let subscription = api
        .subscribe_model_library_updates_since("not-a-valid-cursor")
        .await
        .unwrap();

    assert!(subscription.stale_cursor);
    assert!(subscription.snapshot_required);
    assert!(subscription.recovered_events.is_empty());
    assert_eq!(subscription.requested_cursor, "not-a-valid-cursor");
}

#[tokio::test]
async fn test_subscribe_model_library_update_stream_since_recovers_then_delivers_live_events() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let api = PumasApi::builder(temp_dir.path())
        .with_hf_client(false)
        .with_process_manager(false)
        .build()
        .await
        .unwrap();

    let selector = api
        .model_library_selector_snapshot(ModelLibrarySelectorSnapshotRequest::default())
        .await
        .unwrap();

    let recovered_model_id = "llm/test/stream-recovered";
    create_indexable_test_model(temp_dir.path(), recovered_model_id, "Stream Recovered");
    api.rebuild_model_index().await.unwrap();
    assert!(api
        .list_models()
        .await
        .unwrap()
        .iter()
        .any(|model| model.id == recovered_model_id));

    let mut subscriber = api
        .subscribe_model_library_update_stream_since(&selector.cursor)
        .await
        .unwrap();

    assert!(!subscriber.handshake().stale_cursor);
    assert!(!subscriber.handshake().snapshot_required);
    assert!(subscriber.handshake().live_stream_ready);
    assert!(subscriber
        .handshake()
        .recovered_events
        .iter()
        .any(|event| event.model_id == recovered_model_id
            && event.change_kind == ModelLibraryChangeKind::ModelAdded));

    let live_model_id = "llm/test/stream-live";
    create_indexable_test_model(temp_dir.path(), live_model_id, "Stream Live");
    api.rebuild_model_index().await.unwrap();
    assert!(api
        .list_models()
        .await
        .unwrap()
        .iter()
        .any(|model| model.id == live_model_id));

    let mut saw_live_model = false;
    for _ in 0..5 {
        let event =
            tokio::time::timeout(std::time::Duration::from_secs(1), subscriber.next_event())
                .await
                .unwrap()
                .unwrap();
        if event.model_id == live_model_id
            && event.change_kind == ModelLibraryChangeKind::ModelAdded
        {
            saw_live_model = true;
            break;
        }
    }

    assert!(saw_live_model);
}

#[tokio::test]
async fn test_subscribe_model_library_update_stream_since_reports_stale_cursor() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let api = PumasApi::builder(temp_dir.path())
        .with_hf_client(false)
        .with_process_manager(false)
        .build()
        .await
        .unwrap();

    let subscriber = api
        .subscribe_model_library_update_stream_since("not-a-valid-cursor")
        .await
        .unwrap();

    assert!(subscriber.handshake().stale_cursor);
    assert!(subscriber.handshake().snapshot_required);
    assert!(!subscriber.handshake().live_stream_ready);
    assert!(subscriber.handshake().recovered_events.is_empty());
}

#[tokio::test]
async fn test_list_models_reconciliation_advances_update_feed() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let api = PumasApi::builder(temp_dir.path())
        .with_hf_client(false)
        .with_process_manager(false)
        .build()
        .await
        .unwrap();

    let initial = api
        .list_model_library_updates_since(None, 100)
        .await
        .unwrap();

    let model_id = "llm/llama/reconcile-feed";
    let model_dir = temp_dir
        .path()
        .join("shared-resources/models")
        .join(model_id);
    std::fs::create_dir_all(&model_dir).unwrap();
    std::fs::write(
        model_dir.join("config.json"),
        r#"{"model_type":"llama","architectures":["LlamaForCausalLM"]}"#,
    )
    .unwrap();
    std::fs::write(model_dir.join("model.safetensors"), b"test").unwrap();
    std::fs::write(
        model_dir.join("metadata.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "model_id": model_id,
            "family": "llama",
            "model_type": "llm",
            "official_name": "Reconcile Feed",
            "cleaned_name": "reconcile-feed",
            "files": [{"name": "model.safetensors"}],
            "runtime_engine_hints": ["transformers"]
        }))
        .unwrap(),
    )
    .unwrap();

    let models = api.list_models().await.unwrap();
    assert!(models.iter().any(|model| model.id == model_id));

    let feed = api
        .list_model_library_updates_since(Some(&initial.cursor), 100)
        .await
        .unwrap();
    assert!(feed.events.iter().any(|event| {
        event.model_id == model_id
            && event.change_kind == ModelLibraryChangeKind::ModelAdded
            && event.fact_family == ModelFactFamily::ModelRecord
            && event.refresh_scope == ModelLibraryRefreshScope::SummaryAndDetail
    }));
}

#[tokio::test]
async fn test_resolve_pumas_model_ref_api_surface() {
    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let model_id = "llm/test/ref-api";
    let model_dir = temp_dir
        .path()
        .join("shared-resources/models")
        .join(model_id);
    std::fs::create_dir_all(&model_dir).unwrap();
    std::fs::write(model_dir.join("config.json"), r#"{"model_type":"llama"}"#).unwrap();
    std::fs::write(model_dir.join("model.safetensors"), b"test").unwrap();
    std::fs::write(
        model_dir.join("metadata.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "model_id": model_id,
            "family": "test",
            "model_type": "llm",
            "official_name": "Ref API",
            "cleaned_name": "ref-api",
            "files": [{"name": "model.safetensors"}]
        }))
        .unwrap(),
    )
    .unwrap();

    let api = PumasApi::builder(temp_dir.path())
        .with_hf_client(false)
        .with_process_manager(false)
        .build()
        .await
        .unwrap();

    let by_id = api.resolve_pumas_model_ref(model_id).await.unwrap();
    assert_eq!(by_id.model_id, model_id);
    assert!(by_id.migration_diagnostics.is_empty());

    let by_file = api
        .resolve_pumas_model_ref(
            model_dir
                .join("model.safetensors")
                .to_string_lossy()
                .as_ref(),
        )
        .await
        .unwrap();
    assert_eq!(by_file.model_id, model_id);
    assert!(by_file.migration_diagnostics.is_empty());

    let unresolved = api
        .resolve_pumas_model_ref("llm/test/missing")
        .await
        .unwrap();
    assert_eq!(unresolved.model_id, "");
    assert!(unresolved
        .migration_diagnostics
        .iter()
        .any(|diagnostic| diagnostic.code == "unknown_model_id"));
}

/// A field this version does not know (for example one written by a newer
/// Pumas) disables downloads with a reported reason instead of failing startup,
/// and leaves the saved download state byte-for-byte untouched.
// The notice comes from the HuggingFace client, which only `hf-client` builds start.
#[cfg(feature = "hf-client")]
#[tokio::test]
async fn unreadable_download_state_disables_downloads_without_blocking_startup() {
    let temp_dir = TempDir::new().unwrap();
    let _guard = registry_test_guard(temp_dir.path());
    let store = temp_dir.path().join("launcher-data").join("downloads.json");
    std::fs::create_dir_all(store.parent().unwrap()).unwrap();
    let saved = br#"{"schema_version":7,"acquisitions":{},"consumer_receipts":{},"downloads":[],"recovery_revocations":{},"lifecycle_quarantines":{},"admission_attempts":{},"queue_admissions":{},"released_queue_admissions":{},"field_from_a_future_pumas":1}"#;
    std::fs::write(&store, saved).unwrap();

    for _restart in 0..2 {
        let api = PumasApi::builder(temp_dir.path())
            .with_hf_client(true)
            .with_process_manager(false)
            .build()
            .await
            .expect("startup must not fail on unreadable download state");
        let status = api.get_status().await.unwrap();
        assert_eq!(status.notices.len(), 1, "{:?}", status.notices);
        assert!(status.notices[0].contains("Downloads are disabled"));
        assert!(status.notices[0].contains("field_from_a_future_pumas"));
        // A clean shutdown retains no failed owner claim, so the next start works.
        api.shutdown_instance().await.unwrap();
        assert_eq!(std::fs::read(&store).unwrap(), saved);
    }
}

#[tokio::test]
async fn an_injected_provider_registry_decides_which_providers_take_profiles() {
    use pumas_library::providers::{ProviderBehavior, ProviderRegistry};

    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let without_torch = ProviderRegistry::from_behaviors(
        ProviderRegistry::builtin()
            .providers()
            .into_iter()
            .filter(|behavior| behavior.provider != RuntimeProviderId::Torch)
            .cloned()
            .collect::<Vec<ProviderBehavior>>(),
    );
    let api = PumasApi::builder(temp_dir.path())
        .with_provider_registry(without_torch)
        .build()
        .await
        .unwrap();

    let torch = RuntimeProfileConfig::managed(
        RuntimeProfileId::parse("torch-unregistered").unwrap(),
        RuntimeProviderId::Torch,
        RuntimeProviderMode::TorchServe,
        "Torch",
    );
    // The builtin registry accepts this profile; the injected one does not
    // know Torch, so the refusal proves the builder used it.
    let refusal = api.upsert_runtime_profile(torch).await;
    assert!(
        matches!(&refusal, Err(PumasError::InvalidParams { message })
            if message == "runtime profile provider is not registered"),
        "{refusal:?}"
    );
}

#[tokio::test]
async fn an_in_process_launch_target_is_refused_with_its_reason() {
    use pumas_library::providers::{
        ProviderBehavior, ProviderInProcessRuntimeTarget, ProviderManagedLaunchStrategy,
        ProviderManagedLaunchTarget, ProviderRegistry,
    };

    let temp_dir = create_test_env();
    let _registry = registry_test_guard(temp_dir.path());
    let mut in_process = ProviderBehavior::onnx_runtime();
    in_process.managed_launch_strategies = vec![ProviderManagedLaunchStrategy {
        provider_mode: RuntimeProviderMode::OnnxServe,
        target: ProviderManagedLaunchTarget::InProcessRuntime(
            ProviderInProcessRuntimeTarget::OnnxRuntime,
        ),
    }];
    let providers = ProviderRegistry::from_behaviors(
        ProviderRegistry::builtin()
            .providers()
            .into_iter()
            .filter(|behavior| behavior.provider != RuntimeProviderId::OnnxRuntime)
            .cloned()
            .chain([in_process])
            .collect::<Vec<ProviderBehavior>>(),
    );
    let api = PumasApi::builder(temp_dir.path())
        .with_provider_registry(providers)
        .build()
        .await
        .unwrap();

    let profile = RuntimeProfileConfig {
        profile_id: RuntimeProfileId::parse("onnx-in-process").unwrap(),
        provider: RuntimeProviderId::OnnxRuntime,
        provider_mode: RuntimeProviderMode::OnnxServe,
        management_mode: RuntimeManagementMode::Managed,
        name: "ONNX Runtime".to_string(),
        enabled: true,
        endpoint_url: RuntimeEndpointUrl::parse("http://127.0.0.1:19555").ok(),
        port: RuntimePort::parse(19555).ok(),
        device: Default::default(),
        scheduler: Default::default(),
        runtime_version: None,
        options: Default::default(),
    };
    api.upsert_runtime_profile(profile).await.unwrap();
    let version_dir = temp_dir.path().join("launcher-data").join("onnx-runtime");
    std::fs::create_dir_all(&version_dir).unwrap();
    let result = api
        .launch_runtime_profile(
            RuntimeProfileId::parse("onnx-in-process").unwrap(),
            "local-build",
            &version_dir,
        )
        .await;
    assert!(
        matches!(&result, Err(PumasError::InvalidParams { message })
            if message.starts_with("in-process runtime profiles are not supported")),
        "{result:?}"
    );
}
