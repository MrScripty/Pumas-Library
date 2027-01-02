//! Pumas Core - Headless library for AI model management and system utilities.
//!
//! This crate provides the core functionality for managing AI models and system
//! utilities. It can be used programmatically without any HTTP/RPC layer.
//!
//! Inference runtime version management lives in the `pumas-app-manager` crate.
//!
//! # Example
//!
//! ```rust,ignore
//! use pumas_library::PumasApi;
//!
//! #[tokio::main]
//! async fn main() -> pumas_library::Result<()> {
//!     let api = PumasApi::new("/path/to/pumas").await?;
//!
//!     // List models in the library
//!     let models = api.list_models().await?;
//!     println!("Found {} models", models.len());
//!
//!     // Search for models
//!     let search = api.search_models("llama", 10, 0).await?;
//!     println!("Search found {} results", search.total_count);
//!
//!     Ok(())
//! }
//! ```

// UniFFI scaffolding - generates the FFI type registry when uniffi feature is enabled
#[cfg(feature = "uniffi")]
uniffi::setup_scaffolding!();

pub mod access;
pub mod acquisition;
pub mod basalt_distribution;
pub mod build_info;
pub mod cache;
pub mod cancel;
pub mod config;
pub mod connectors;
pub mod conversion;
pub mod cuda_libraries;
pub mod discovery;
pub mod error;
pub mod index;
pub mod intent;
pub mod ipc;
pub mod launcher;
pub mod llama_cpp_distribution;
pub mod local_ollama;
pub mod metadata;
pub mod model_library;
pub mod models;
pub mod native_elf;
pub mod native_links;
pub mod network;
#[cfg(feature = "onnx-runtime")]
pub mod onnx_runtime;
pub mod onnx_runtime_distribution;
pub mod platform;
pub mod plugins;
pub mod process;
pub mod providers;
pub mod registry;
pub mod remote_providers;
pub mod runtime_profiles;
pub mod sd_cpp_distribution;
pub mod secret_store;
pub mod serving;
pub mod sha256;
mod sqlite_space;
pub mod strata_distribution;
pub mod system;
#[cfg(any(test, feature = "test-support"))]
pub mod test_http;
#[cfg(any(test, feature = "test-support"))]
pub mod test_logs;
pub mod trellis_cpp_distribution;
pub mod usage;

mod api;

pub use build_info::PumasBuildInfo;

// Re-export commonly used types
pub use cache::{CacheBackend, CacheConfig, CacheEntry, CacheMeta, CacheStats, SqliteCache};
pub use cancel::{CancellationToken, CancelledError};
pub use config::AppId;
pub use error::{PumasError, Result};
pub use index::{ModelIndex, ModelRecord, SearchResult};
pub use ipc::PumasLocalClient;
pub use launcher::{LauncherUpdater, UpdateApplyResult, UpdateCheckResult};
pub use metadata::MetadataManager;
pub use model_library::sharding::{self, ShardValidation};
pub use model_library::{
    BatchImportProgress, DownloadRequest, HfAuthStatus, HfSearchParams, HuggingFaceClient,
    ModelImporter, ModelLibrary, ModelMapper, PumasReadOnlyLibrary,
};
pub use models::{
    BundleComponentManifestEntry, BundleComponentState, BundleFormat, CommitInfo,
    EmbeddedMetadataResponse, LibraryModelMetadataResponse,
};
#[cfg(feature = "onnx-runtime")]
pub use onnx_runtime::{
    FakeOnnxEmbeddingBackend, OnnxEmbedding, OnnxEmbeddingBackend, OnnxEmbeddingBackendKind,
    OnnxEmbeddingLimits, OnnxEmbeddingPooling, OnnxEmbeddingPostprocessConfig,
    OnnxEmbeddingPostprocessor, OnnxEmbeddingRequest, OnnxEmbeddingResponse, OnnxEmbeddingUsage,
    OnnxExecutionProvider, OnnxHostEndpoint, OnnxLoadOptions, OnnxLoadRequest, OnnxModelId,
    OnnxModelPath, OnnxOutputTensorSelection, OnnxRerankRequest, OnnxRerankResponse,
    OnnxRerankScore, OnnxRuntimeError, OnnxRuntimeErrorCode, OnnxRuntimeLibrary,
    OnnxRuntimeSession, OnnxScoreActivation, OnnxSessionManager, OnnxSessionState,
    OnnxSessionStatus, OnnxSessionTask, OnnxTokenizedBatch, OnnxTokenizedInput, OnnxTokenizer,
    RealOnnxEmbeddingBackend, RemoteOnnxEmbeddingBackend,
};
pub use plugins::{
    PluginConfig, PluginId, PluginLoader, PluginManifest, PluginModeId, PluginRegistry,
};
pub use process::ProcessManager;
pub use providers::{
    ExecutableArtifactFormat, OpenAiGatewayEndpoint, ProviderBehavior, ProviderBinaryLaunchTarget,
    ProviderGatewayAliasPolicy, ProviderInProcessRuntimeTarget, ProviderLaunchKind,
    ProviderManagedLaunchStrategy, ProviderManagedLaunchTarget, ProviderModelIdPolicy,
    ProviderRegistry, ProviderServingAdapterKind, ProviderServingPlacementPolicy,
    ProviderUnloadBehavior, ServingRequestControl, ServingTask,
};
pub use runtime_profiles::{
    OnnxRuntimeProviderAdapter, RuntimeProviderAdapter, RuntimeProviderCapabilities,
};
pub use system::{
    check_git, GpuInfo, GpuMonitor, ProcessResources, ResourceTracker, SystemCheckResult,
    SystemResourceSnapshot, SystemUtils,
};

// Re-export builder from api module
#[cfg(feature = "s3")]
pub use api::derived_s3_retry_policy;
pub use api::{
    CardMediaSettings, CatalogOwnerCheckpoint, CatalogQueryRequest, CatalogQueryResponse,
    DeclarationResolution, GitHubTokenStatus, InstanceProfile, PumasApiBuilder,
};
#[cfg(feature = "s3")]
pub use api::{
    S3ConditionalBundleModelImportRequest, S3ConditionalModelImportRequest, S3DiscardOutcome,
    S3DiscardRefusal, S3DiscardRefusalReason, S3ImportLeftover, S3LeftoverState,
    S3ModelBundleProgress, S3ModelImportControl, S3ModelImportError, S3ModelImportPhase,
    S3ModelImportProgress, S3ModelImportRequest, S3PersistedImport, S3PersistedImports,
    S3PersistedPhase, S3PrefixModelImportRequest, S3RecordedModelBinding,
    S3RecordedPublicationState,
};
#[cfg(feature = "s3")]
pub use api::{
    S3KeychainStatus, S3SavedSource, S3SecretUpdate, S3SourceAddressing, S3SourceConfig,
    S3SourceCredentialMode, S3SourceSecret,
};

use std::path::PathBuf;
use std::sync::Arc;

use api::{PrimaryState, RuntimeTasks};

/// Main owning-instance API struct for Pumas operations.
///
/// This is the primary entry point for programmatic access to Pumas functionality.
/// It provides model library and system utilities for integrating Pumas functionality
/// into other applications.
///
/// `PumasApi` owns a Pumas Library instance. Same-device processes that want to
/// attach to an existing owner should use `PumasLocalClient` explicitly.
pub struct PumasApi {
    /// Root directory for launcher data (available in both modes)
    launcher_root: PathBuf,
    /// Internal mode dispatch
    inner: ApiInner,
    /// Keeps the filesystem watcher alive for the lifetime of this API.
    model_watcher: Option<model_library::ModelLibraryWatcher>,
    /// Owns primary background task handles for shutdown.
    runtime_tasks: RuntimeTasks,
}

/// Explicit name for an owning Pumas Library instance.
pub type PumasLibraryInstance = PumasApi;

/// Internal dispatch. `PumasApi` owns primary state; same-device client access
/// is exposed through `PumasLocalClient`.
enum ApiInner {
    Primary(Arc<PrimaryState>),
    Catalog(Arc<api::catalog::CatalogState>),
}

impl PumasApi {
    /// Access transport-independent local model intent operations.
    pub fn intent(&self) -> intent::IntentApi<'_> {
        intent::IntentApi::new(&self.primary().intent_service)
    }

    /// Shared source-neutral artifact acquisition owner used by local consumers.
    pub fn acquisition(&self) -> &Arc<acquisition::AcquisitionService> {
        &self.primary().acquisition
    }

    /// Close the shared acquisition supervisor after consumer-specific shutdown.
    pub async fn shutdown_acquisition(&self) -> Result<()> {
        self.try_primary()?;
        self.primary().acquisition.shutdown().await
    }

    /// Close local intent admission, drain admitted local effects, then drain downloads.
    ///
    /// Dropping this waiter does not cancel admitted work. Repeated calls observe
    /// the same owner settlement. This does not stop inference runtimes.
    pub async fn shutdown_intent(&self) -> Result<()> {
        self.try_primary()?;
        let client = self.primary().hf_client.clone();
        self.runtime_tasks.close();
        self.runtime_tasks
            .shutdown_owned_then(move || async move {
                match client {
                    Some(client) => client.shutdown_downloads().await,
                    None => Ok(()),
                }
            })
            .await
    }

    /// Get a reference to the primary state, or error if in client mode.
    fn try_primary(&self) -> Result<&Arc<PrimaryState>> {
        match &self.inner {
            ApiInner::Primary(state) => Ok(state),
            ApiInner::Catalog(_) => Err(api::catalog::denied_full_operation()),
        }
    }

    /// Get a reference to the primary state. Panics if in client mode.
    /// Use only for methods that are guaranteed primary-only.
    fn primary(&self) -> &Arc<PrimaryState> {
        self.try_primary().expect("operation requires the full instance profile; inspect instance_profile/capabilities before using infallible full-only accessors")
    }

    /// The store of secrets this instance keeps between sessions (ADR 0016).
    pub fn secret_store(&self) -> secret_store::SecretStore {
        match &self.inner {
            ApiInner::Primary(state) => state.secret_store.clone(),
            ApiInner::Catalog(_) => secret_store::SecretStore::platform_default(),
        }
    }

    /// The access policy: who may use which model (ADR 0018 section 6).
    pub fn access_policy(&self) -> Result<access::AccessPolicy> {
        Ok(self.try_primary()?.access_policy.clone())
    }

    /// The usage ledger: a record of each model request (ADR 0018 section 7).
    pub fn usage_ledger(&self) -> Result<usage::UsageLedger> {
        Ok(self.try_primary()?.usage_ledger.clone())
    }

    /// Returns true for an owning instance in either profile. Use
    /// `instance_profile` or capabilities to select supported operations.
    pub fn is_primary(&self) -> bool {
        true
    }

    /// Create a builder for PumasApi.
    ///
    /// Use the builder for more control over initialization options:
    /// - `auto_create_dirs`: Create required directories automatically
    /// - `with_hf_client`: Enable/disable HuggingFace integration
    /// - `with_process_manager`: Enable/disable process management
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let api = PumasApi::builder("./my-models")
    ///     .auto_create_dirs(true)
    ///     .build()
    ///     .await?;
    /// ```
    pub fn builder(launcher_root: impl Into<PathBuf>) -> PumasApiBuilder {
        PumasApiBuilder::new(launcher_root)
    }

    /// Create a PumasApi instance for the given launcher root.
    ///
    /// # Arguments
    ///
    /// * `launcher_root` - Path to the launcher root directory (containing launcher-data, etc.)
    ///
    /// If another process already owns the launcher root, this returns an
    /// error. Use `PumasLocalClient` for explicit same-device client access.
    pub async fn new(launcher_root: impl Into<PathBuf>) -> Result<Self> {
        Self::builder(launcher_root).build().await
    }

    /// Open the default registered library as an owning instance, or return an
    /// error if no libraries are registered or an owner row already exists.
    ///
    /// Prefer `discovery::LocalDiscovery` for read-only observation and
    /// `discovery::attach_or_start` for explicit compatibility-checked bootstrap.
    ///
    /// Host applications that need to attach to an already-running owner should
    /// call `PumasLocalClient::discover_ready_instances` and then
    /// `PumasLocalClient::connect` explicitly.
    pub async fn discover() -> Result<Self> {
        let registry = registry::LibraryRegistry::open().map_err(|e| {
            tracing::warn!("Failed to open registry for discovery: {}", e);
            PumasError::NoLibrariesRegistered
        })?;

        let library = registry
            .get_default()?
            .ok_or(PumasError::NoLibrariesRegistered)?;

        Self::new(&library.path).await
    }

    /// Start the IPC server and promote any pending startup claim to a ready instance row.
    ///
    /// Primary construction already calls this. Repeated calls are idempotent and
    /// return the existing port.
    pub async fn start_ipc_server(&self) -> Result<u16> {
        if let ApiInner::Catalog(state) = &self.inner {
            state.description()?;
            return Ok(state.ready.get().unwrap().port);
        }
        let state = self.try_primary()?;
        let mut server_handle = state.server_handle.lock().await;
        if let Some(existing) = server_handle.as_ref() {
            return Ok(existing.port);
        }

        let handle = ipc::IpcServer::start(state.clone()).await?;
        let port = handle.port;

        if let Some(ref reg) = state.registry {
            let library_name = self
                .launcher_root
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("pumas-library");
            reg.register(&self.launcher_root, library_name)?;

            let mut claim = state.instance_claim.lock().await;
            if let Some(claim) = claim.take() {
                let instance =
                    reg.promote_instance_ready(&claim.library_path, &claim.claim_token, port)?;
                state
                    .ready_instance
                    .set(instance)
                    .map_err(|_| PumasError::Other("instance generation already set".into()))?;
            } else {
                return Err(PumasError::Other(
                    "IPC startup requires its own claim generation".into(),
                ));
            }
        }

        *server_handle = Some(handle);
        tracing::info!("IPC server started on port {}", port);

        Ok(port)
    }

    /// Get the launcher root directory.
    pub fn launcher_root(&self) -> &PathBuf {
        &self.launcher_root
    }

    /// The folder of the library that is open: the launcher root's own, or the
    /// one of a volume that is open alone
    /// ([`PumasApiBuilder::with_library_volume`]).
    pub fn library_root(&self) -> PathBuf {
        match &self.inner {
            ApiInner::Primary(primary) => primary.model_library.library_root().to_path_buf(),
            ApiInner::Catalog(_) => self.launcher_root.join("shared-resources").join("models"),
        }
    }

    /// Get the launcher-data directory path.
    pub fn launcher_data_dir(&self) -> PathBuf {
        self.launcher_root.join("launcher-data")
    }

    /// Get the metadata directory path.
    pub fn metadata_dir(&self) -> PathBuf {
        self.launcher_data_dir()
            .join(config::PathsConfig::METADATA_DIR_NAME)
    }

    /// Get the cache directory path.
    pub fn cache_dir(&self) -> PathBuf {
        self.launcher_data_dir()
            .join(config::PathsConfig::CACHE_DIR_NAME)
    }

    /// Get the shared resources directory path.
    pub fn shared_resources_dir(&self) -> PathBuf {
        self.launcher_root
            .join(config::PathsConfig::SHARED_RESOURCES_DIR_NAME)
    }

    /// Get the versions directory for a specific app.
    pub fn versions_dir(&self, app_id: AppId) -> PathBuf {
        self.launcher_root.join(app_id.versions_dir_name())
    }
}

impl Drop for PumasApi {
    fn drop(&mut self) {
        self.runtime_tasks.shutdown();
        let _ = self.model_watcher.take();
        let ApiInner::Primary(ref state) = self.inner else {
            if let ApiInner::Catalog(ref state) = self.inner {
                let _receipt = state.begin_shutdown();
            }
            return;
        };
        // Drop cannot establish cessation synchronously. The independently
        // retained coordinator releases this row only after observed settlement;
        // runtime loss or failed cleanup leaves it unresolved.
        let _receipt = api::instance_shutdown::begin(state);
    }
}

#[cfg(test)]
mod tests;
