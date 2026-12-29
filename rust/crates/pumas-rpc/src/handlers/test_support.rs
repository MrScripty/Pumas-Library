#[cfg(feature = "inference-plugins")]
use crate::provider_clients::LlamaCppRouterClient;
use crate::server::AppState;
#[cfg(feature = "inference-plugins")]
use pumas_app_manager::SizeCalculator;
use pumas_library::PumasApi;
#[cfg(feature = "inference-plugins")]
use pumas_library::{OnnxEmbeddingBackendKind, OnnxSessionManager, ProviderRegistry};
use std::path::Path;
#[cfg(feature = "inference-plugins")]
use std::sync::Arc;
use std::sync::OnceLock;
use tokio::sync::Mutex;
#[cfg(feature = "inference-plugins")]
use tokio::sync::RwLock;

static REGISTRY_TEST_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

pub(crate) async fn build_test_api(launcher_root: &Path) -> PumasApi {
    build_test_api_with_services(launcher_root, false, false, None).await
}

/// A test API whose secrets are in `secrets` instead of nowhere.
#[cfg(feature = "inference-plugins")]
pub(crate) async fn build_test_api_with_secrets(
    launcher_root: &Path,
    secrets: pumas_library::secret_store::SecretStore,
) -> PumasApi {
    build_test_api_with(launcher_root, false, false, None, Some(secrets)).await
}

pub(crate) async fn build_test_api_with_hf(launcher_root: &Path) -> PumasApi {
    build_test_api_with_services(launcher_root, true, true, None).await
}

pub(crate) async fn build_test_api_with_hf_fixture(
    launcher_root: &Path,
    source: pumas_library::model_library::test_support::HfLoopbackFixture,
) -> PumasApi {
    build_test_api_with_services(launcher_root, true, false, Some(source)).await
}

async fn build_test_api_with_services(
    launcher_root: &Path,
    with_hf_client: bool,
    with_process_manager: bool,
    fixture: Option<pumas_library::model_library::test_support::HfLoopbackFixture>,
) -> PumasApi {
    build_test_api_with(
        launcher_root,
        with_hf_client,
        with_process_manager,
        fixture,
        None,
    )
    .await
}

async fn build_test_api_with(
    launcher_root: &Path,
    with_hf_client: bool,
    with_process_manager: bool,
    fixture: Option<pumas_library::model_library::test_support::HfLoopbackFixture>,
    secrets: Option<pumas_library::secret_store::SecretStore>,
) -> PumasApi {
    std::fs::create_dir_all(launcher_root.join("launcher-data")).unwrap();
    let registry_path = launcher_root.join("registry-test").join("registry.db");
    let _registry_guard = REGISTRY_TEST_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .await;
    std::env::set_var("PUMAS_REGISTRY_DB_PATH", &registry_path);
    let mut builder = PumasApi::builder(launcher_root)
        .auto_create_dirs(true)
        .with_connectivity_probe(false)
        .with_hf_client(with_hf_client)
        .with_process_manager(with_process_manager);
    if let Some(source) = fixture {
        builder = builder.with_loopback_hf_fixture(source);
    }
    if let Some(secrets) = secrets {
        builder = builder.with_secret_store(secrets);
    }
    let api = builder.build().await;
    std::env::remove_var("PUMAS_REGISTRY_DB_PATH");
    api.unwrap()
}

pub(crate) async fn build_test_app_state(launcher_root: &Path) -> AppState {
    let api = build_test_api(launcher_root).await;
    build_test_app_state_with_api(launcher_root, api).await
}

/// App state over a test API with the Hugging Face client (and its search
/// cache) enabled. No request leaves the machine unless a test sends one.
pub(crate) async fn build_test_app_state_with_hf(launcher_root: &Path) -> AppState {
    let api = build_test_api_with_services(launcher_root, true, false, None).await;
    build_test_app_state_with_api(launcher_root, api).await
}

pub(crate) async fn build_test_app_state_with_api(
    #[cfg_attr(not(feature = "inference-plugins"), allow(unused_variables))] launcher_root: &Path,
    api: PumasApi,
) -> AppState {
    #[cfg(not(feature = "inference-plugins"))]
    {
        AppState {
            #[cfg(feature = "s3")]
            s3_imports: crate::s3_imports::S3Imports::unavailable(),
            shutdown_request: crate::server::ShutdownRequest::default(),
            api: api.into(),
            catalog_projection: crate::catalog_projection::CatalogProjection::unavailable(),
        }
    }

    #[cfg(feature = "inference-plugins")]
    {
        let onnx_session_manager =
            OnnxSessionManager::new(OnnxEmbeddingBackendKind::fake(), 2).unwrap();

        let remote_providers = pumas_library::remote_providers::RemoteProviders::new(
            &crate::plugins::registry(),
            &api.launcher_data_dir(),
            api.secret_store(),
        );
        let request_scheduler =
            crate::request_scheduler::RequestScheduler::open(&api.metadata_dir());
        AppState {
            #[cfg(feature = "s3")]
            s3_imports: crate::s3_imports::S3Imports::unavailable(),
            shutdown_request: crate::server::ShutdownRequest::default(),
            request_scheduler,
            catalog_projection: crate::catalog_projection::CatalogProjection::unavailable(),
            api: api.into(),
            version_managers: Arc::new(RwLock::new(Default::default())),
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
        }
    }
}
