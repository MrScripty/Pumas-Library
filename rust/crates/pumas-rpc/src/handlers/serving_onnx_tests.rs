use super::*;
use crate::provider_clients::LlamaCppRouterClient;
use pumas_app_manager::SizeCalculator;
use pumas_library::models::{ModelServingConfig, RuntimeDeviceMode};
use pumas_library::{OnnxEmbeddingBackendKind, OnnxSessionManager};
use std::{collections::HashMap, sync::Arc};
use tempfile::TempDir;
use tokio::sync::{Mutex, RwLock};

async fn serving_test_state() -> (TempDir, AppState) {
    let temp_dir = TempDir::new().unwrap();
    let launcher_root = temp_dir.path().to_path_buf();
    let api = crate::handlers::test_support::build_test_api(&launcher_root).await;
    let onnx_session_manager =
        OnnxSessionManager::new(OnnxEmbeddingBackendKind::fake(), 2).unwrap();
    let remote_providers = pumas_library::remote_providers::RemoteProviders::new(
        &crate::plugins::registry(),
        &api.launcher_data_dir(),
        api.secret_store(),
    );
    let request_scheduler = crate::request_scheduler::RequestScheduler::open(&api.metadata_dir());
    (
        temp_dir,
        AppState {
            request_scheduler,
            #[cfg(feature = "s3")]
            s3_imports: crate::s3_imports::S3Imports::unavailable(),
            shutdown_request: crate::server::ShutdownRequest::default(),
            catalog_projection: crate::catalog_projection::CatalogProjection::unavailable(),
            api: api.into(),
            version_managers: Arc::new(RwLock::new(HashMap::new())),
            size_calculator: Arc::new(Mutex::new(
                SizeCalculator::new_with_cache(launcher_root.join("launcher-data/cache")).await,
            )),
            plugin_registry: Arc::new(crate::plugins::registry()),
            gateway_http_client: reqwest::Client::new().into(),
            gateway_base_url: pumas_library::models::RuntimeEndpointUrl::parse(
                "http://127.0.0.1:3456/v1",
            )
            .unwrap(),
            provider_registry: ProviderRegistry::builtin(),
            llama_cpp_router_client: LlamaCppRouterClient::new(reqwest::Client::new()),
            onnx_session_manager,
            runtime_probes: Default::default(),
            owner_activity: Default::default(),
            #[cfg(feature = "inference-plugins")]
            connectors: Default::default(),
            remote_providers,
            network: Default::default(),
            trellis_runtimes: crate::trellis_runtime::TrellisRuntimes::new(
                reqwest::Client::new().into(),
                crate::trellis_runtime::RestartPolicy::resolve(None, || Ok(1 << 30)),
            ),
            sd_cpp_runtimes: crate::sd_cpp_runtime::SdCppRuntimes::new(
                reqwest::Client::new().into(),
            ),
        },
    )
}

fn onnx_serving_request() -> ServeModelRequest {
    ServeModelRequest {
        model_id: "embeddings/nomic/model".to_string(),
        config: ModelServingConfig {
            provider: RuntimeProviderId::OnnxRuntime,
            profile_id: RuntimeProfileId::parse("onnx-cpu").unwrap(),
            device_mode: RuntimeDeviceMode::Cpu,
            device_id: None,
            gpu_layers: None,
            tensor_split: None,
            cpu_moe_layers: None,
            context_size: None,
            parallel_requests: None,
            keep_loaded: true,
            model_alias: Some("public-nomic".to_string()),
        },
    }
}

fn create_onnx_model_fixture(state: &AppState, model_id: &str) {
    let model_dir = state.api.model_library().library_root().join(model_id);
    std::fs::create_dir_all(&model_dir).unwrap();
    std::fs::write(model_dir.join("model.onnx"), b"fake").unwrap();
}

#[test]
fn onnx_provider_request_model_id_uses_provider_behavior_policy() {
    let request = onnx_serving_request();

    assert_eq!(
        onnx_provider_request_model_id(&request, &ProviderRegistry::builtin()),
        "embeddings/nomic/model"
    );
}

#[tokio::test]
async fn serve_onnx_model_is_idempotent_for_loaded_session() {
    let (_temp_dir, state) = serving_test_state().await;
    let request = onnx_serving_request();
    create_onnx_model_fixture(&state, &request.model_id);

    let operation = state.api.begin_serving_load(&request).unwrap();
    let first = serve_onnx_model_inner(&state, request.clone(), &operation, Some(fake_host()))
        .await
        .unwrap();
    assert_eq!(first["loaded"], true);
    assert_eq!(first["loaded_models_unchanged"], false);
    assert_eq!(
        first
            .pointer("/snapshot/endpoint/endpoint_url")
            .and_then(serde_json::Value::as_str),
        Some("http://127.0.0.1:3456/v1")
    );
    let first_cursor = first
        .pointer("/snapshot/cursor")
        .and_then(serde_json::Value::as_str)
        .unwrap()
        .to_string();

    let second = serve_onnx_model_inner(&state, request, &operation, Some(fake_host()))
        .await
        .unwrap();
    assert_eq!(second["loaded"], true);
    assert_eq!(second["loaded_models_unchanged"], true);
    assert_eq!(
        second
            .pointer("/snapshot/cursor")
            .and_then(serde_json::Value::as_str),
        Some(first_cursor.as_str())
    );
    assert_eq!(state.onnx_session_manager.list().await.unwrap().len(), 1);
}

/// Any loopback endpoint: the fake backend keeps sessions itself.
fn fake_host() -> OnnxHostEndpoint {
    OnnxHostEndpoint::parse("http://127.0.0.1:9").unwrap()
}

#[tokio::test]
async fn serving_without_an_installed_onnx_runtime_is_refused_with_the_reason() {
    let (_temp_dir, state) = serving_test_state().await;
    let request = onnx_serving_request();
    create_onnx_model_fixture(&state, &request.model_id);
    state
        .api
        .upsert_runtime_profile(pumas_library::models::RuntimeProfileConfig {
            profile_id: request.config.profile_id.clone(),
            provider: RuntimeProviderId::OnnxRuntime,
            provider_mode: pumas_library::models::RuntimeProviderMode::OnnxServe,
            management_mode: pumas_library::models::RuntimeManagementMode::Managed,
            name: "ONNX CPU".into(),
            enabled: true,
            endpoint_url: None,
            port: None,
            device: Default::default(),
            scheduler: Default::default(),
            runtime_version: None,
            options: Default::default(),
        })
        .await
        .unwrap();

    let operation = state.api.begin_serving_load(&request).unwrap();
    let response = serve_onnx_model(&state, request, &operation).await.unwrap();

    assert_eq!(response["loaded"], false);
    let message = response
        .pointer("/load_error/message")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    assert!(
        message.contains("Version manager not initialized for ONNX Runtime"),
        "{response}"
    );
    assert!(state.onnx_session_manager.list().await.unwrap().is_empty());
}

#[tokio::test]
async fn unserve_onnx_model_removes_stale_status_when_session_is_absent() {
    let (_temp_dir, state) = serving_test_state().await;
    let request = onnx_serving_request();
    state
        .api
        .record_served_model(ServedModelStatus {
            model_id: request.model_id.clone(),
            model_alias: request.config.model_alias.clone(),
            provider: RuntimeProviderId::OnnxRuntime,
            profile_id: request.config.profile_id.clone(),
            load_state: ServedModelLoadState::Loaded,
            device_mode: request.config.device_mode,
            device_id: None,
            gpu_layers: None,
            tensor_split: None,
            context_size: Some(8),
            keep_loaded: true,
            endpoint_url: None,
            memory_bytes: None,
            loaded_at: None,
            last_error: None,
            tool_calls: None,
            reasoning: None,
        })
        .await
        .unwrap();

    let response = unserve_onnx_model(
        &state,
        UnserveModelRequest {
            model_id: request.model_id,
            provider: Some(RuntimeProviderId::OnnxRuntime),
            profile_id: Some(request.config.profile_id.clone()),
            model_alias: request.config.model_alias.clone(),
            force: false,
        },
        request.config.profile_id,
        "public-nomic".to_string(),
    )
    .await
    .unwrap();

    assert_eq!(response["success"], true);
    assert_eq!(response["unloaded"], true);
    assert!(response.get("error").is_none_or(serde_json::Value::is_null));
    assert!(state
        .api
        .get_serving_status()
        .await
        .unwrap()
        .snapshot
        .served_models
        .is_empty());
}

#[test]
fn load_refusals_carry_pumas_reasons_but_not_backend_internals() {
    let refused = OnnxRuntimeError::validation(
        "graph",
        "the graph takes `pixel_values`, which text models cannot supply",
    );
    assert_eq!(
        onnx_load_failure_message(&refused),
        "ONNX Runtime could not load the selected model: the graph takes `pixel_values`, which text models cannot supply"
    );
    let backend = OnnxRuntimeError {
        code: OnnxRuntimeErrorCode::Backend,
        field: None,
        message: "ort internal: /tmp/xyz CUDA failure".into(),
    };
    assert!(!onnx_load_failure_message(&backend).contains("ort internal"));
}
