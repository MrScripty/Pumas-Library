//! Builder for configuring PumasApi initialization.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;

use crate::api::state::{ApiState, PrimaryState};
use crate::api::status_telemetry::StatusTelemetryService;
use crate::api::RuntimeTasks;
use crate::error::{PumasError, Result};
use crate::{config, conversion, model_library, network, process, registry, system};
use crate::{ApiInner, PumasApi};

use super::{
    start_model_library_watcher, ReconciliationCoordinator, WatcherWriteSuppressor,
    WATCHER_WRITE_SUPPRESSION_TTL,
};

/// Builder for configuring PumasApi initialization.
///
/// Use this for more control over API initialization options.
///
/// # Example
///
/// ```rust,ignore
/// use pumas_library::PumasApi;
///
/// let api = PumasApi::builder("./my-models")
///     .auto_create_dirs(true)
///     .with_hf_client(false)
///     .build()
///     .await?;
/// ```
pub struct PumasApiBuilder {
    launcher_root: PathBuf,
    instance_profile: crate::InstanceProfile,
    catalog_reservation: Option<(
        registry::LibraryRegistry,
        registry::PrimaryInstanceClaim,
        crate::platform::store_lifetime::StoreLifetime,
    )>,
    auto_create_dirs: bool,
    enable_hf_client: bool,
    enable_process_manager: bool,
    enable_connectivity_probe: bool,
    enable_model_library_watcher: bool,
    registry: Option<registry::LibraryRegistry>,
    local_start_authority: Option<crate::discovery::LocalStartAuthority>,
    #[cfg(feature = "test-support")]
    hf_loopback_fixture: Option<model_library::test_support::HfLoopbackFixture>,
    secret_store: crate::secret_store::SecretStore,
    provider_registry: Option<crate::providers::ProviderRegistry>,
    library_volume: Option<PathBuf>,
}

// A failed/cancelled startup retains its claiming row. Constructor blocking
// work is not a cessation receipt; only a promoted owner's ordered coordinator
// may release a ready generation after it has observed all owned work.

/// Open the volume in `folder` alone, after checking its drive.
async fn open_library_volume(
    folder: PathBuf,
    launcher_root: &Path,
    lifetime: crate::platform::store_lifetime::StoreLifetime,
) -> Result<model_library::ModelLibrary> {
    let kept_here = launcher_root.join("launcher-data").join("library-volumes");
    let scratch = kept_here.clone();
    let volume = lifetime
        .spawn_blocking(move || model_library::volumes::alone::AloneVolume::open(&folder, &scratch))
        .await
        .map_err(|error| PumasError::Other(format!("checking the drive stopped: {error}")))?
        .map_err(|refusal| PumasError::Other(refusal.reason))?;
    let kept_here = kept_here.join(volume.volume_id());
    model_library::ModelLibrary::open_volume_alone(volume, kept_here, lifetime).await
}

async fn load_known_download_dirs(
    persistence: Option<Arc<model_library::DownloadPersistence>>,
) -> HashSet<PathBuf> {
    tokio::task::spawn_blocking(move || {
        persistence
            .map(|persistence| {
                persistence
                    .load_all()
                    .into_iter()
                    .map(|entry| entry.dest_dir)
                    .collect()
            })
            .unwrap_or_default()
    })
    .await
    .unwrap_or_default()
}

// The startup shard observer receives no download client or admission authority.
// Persisted authorized recovery and interrupted-download recovery retain their owners.
async fn inspect_startup_shards(
    importer: model_library::ModelImporter,
) -> model_library::ShardRecoveryDiscovery {
    let report = importer.discover_shard_recovery_async().await;
    for diagnostic in &report.diagnostics {
        tracing::warn!(
            path = %diagnostic.path.display(),
            kind = ?diagnostic.kind,
            "Shard discovery: {}", diagnostic.message
        );
    }
    if !report.enumeration_complete {
        tracing::warn!("Shard discovery was incomplete; an empty result is not a clean library");
    }
    for model in &report.model_roots {
        for set in &model.shard_sets {
            if set.status != model_library::ShardSetDiscoveryStatus::CountedOrdinalsPresent {
                tracing::warn!(
                    model_root = %model.model_dir.display(),
                    directory = %set.relative_directory.display(),
                    shard_set = %set.base_name,
                    status = ?set.status,
                    missing_ordinals = ?set.missing_ordinals,
                    "Shard evidence needs review; discovery does not authorize a download"
                );
            }
        }
    }
    report
}

fn start_primary_background_work(
    primary_state: Arc<PrimaryState>,
    known_download_dirs: HashSet<PathBuf>,
    runtime_tasks: RuntimeTasks,
    watch_model_library: bool,
) -> Option<model_library::ModelLibraryWatcher> {
    super::start_intent_reconciliation(primary_state.clone());
    super::start_index_upkeep(&runtime_tasks, &primary_state.model_library);
    // Not before here: it uses the library for moments at a time, and a step of
    // the startup that finds it busy fails the startup.
    if let Some(client) = primary_state.hf_client.clone() {
        let library = primary_state.model_library.clone();
        runtime_tasks.spawn(async move { client.keep_volume_downloads(library).await });
    }
    runtime_tasks.spawn(primary_state.model_library.as_ref().clone().keep_volumes());
    let model_watcher = if watch_model_library {
        match start_model_library_watcher(primary_state.clone()) {
            Ok(watcher) => Some(watcher),
            Err(err) => {
                tracing::warn!("Failed to start model library watcher (non-fatal): {}", err);
                None
            }
        }
    } else {
        None
    };

    {
        let importer = primary_state.model_importer.clone();
        // The blocking scanner must outlive cancellation of background work.
        // Its finite receipt observes the reader before physical-owner release.
        if let Err(error) =
            runtime_tasks.start_owned("inspect startup shards", move |_| async move {
                inspect_startup_shards(importer).await;
                Ok(())
            })
        {
            tracing::debug!(%error, "Startup shard inspection was not admitted");
        }
    }

    {
        let ps = primary_state;
        let importer = ps.model_importer.clone();
        let scan = runtime_tasks.start_owned(
            "inspect interrupted startup downloads",
            move |context| async move {
                context
                    .run_blocking("read interrupted startup downloads", move || {
                        importer.find_interrupted_downloads(&known_download_dirs)
                    })
                    .await
            },
        );
        runtime_tasks.spawn(async move {
            let interrupted = match scan {
                Err(error) => {
                    tracing::warn!("Could not inspect interrupted downloads: {error}");
                    return;
                }
                Ok(scan) => match scan.await {
                    Ok(Ok(interrupted)) => interrupted,
                    Ok(Err(error)) => {
                        tracing::warn!("Could not inspect interrupted downloads: {error}");
                        return;
                    }
                    Err(error) => {
                        tracing::warn!("Interrupted download inspection did not finish: {error}");
                        return;
                    }
                },
            };
            if interrupted.is_empty() {
                return;
            }
            tracing::info!(
                "Found {} interrupted download(s) to recover",
                interrupted.len()
            );
            let Some(ref client) = ps.hf_client else {
                tracing::warn!("Cannot recover interrupted downloads: HF client not available");
                return;
            };
            for item in interrupted {
                // Only a repository recorded by Pumas when the download
                // started authorizes resuming it. A name guessed from the
                // folder could fetch an unrelated repository into it.
                let Some(repo_id) = item.repo_id else {
                    tracing::warn!(
                        "Not resuming partial files in {}: no download record names their repository",
                        crate::platform::platform_display_path(&item.model_dir),
                    );
                    continue;
                };
                let request = model_library::DownloadRequest {
                    repo_id: repo_id.clone(),
                    family: item.family,
                    official_name: item.inferred_name,
                    model_type: item.model_type,
                    quant: None,
                    filename: None,
                    filenames: None,
                    pipeline_tag: None,
                    bundle_format: None,
                    pipeline_class: None,
                    release_date: None,
                    download_url: None,
                    model_card_json: None,
                    license_status: None,
                };
                match client
                    .start_recovered_download(&request, &item.model_dir)
                    .await
                {
                    Ok(id) => {
                        tracing::info!(
                            "Started interrupted download recovery {} for repo {}",
                            id,
                            repo_id,
                        );
                    }
                    Err(e) => {
                        tracing::warn!(
                            "Failed to recover interrupted download for {}: {}",
                            repo_id,
                            e,
                        );
                    }
                }
            }
        });
    }

    model_watcher
}

impl PumasApiBuilder {
    /// Create a new builder with the launcher root directory.
    pub fn new(launcher_root: impl Into<PathBuf>) -> Self {
        Self {
            launcher_root: launcher_root.into(),
            instance_profile: crate::InstanceProfile::Full,
            catalog_reservation: None,
            auto_create_dirs: false,
            enable_hf_client: cfg!(feature = "hf-client"),
            enable_process_manager: cfg!(feature = "process-manager"),
            registry: None,
            local_start_authority: None,
            enable_connectivity_probe: true,
            enable_model_library_watcher: true,
            #[cfg(feature = "test-support")]
            hf_loopback_fixture: None,
            secret_store: crate::secret_store::SecretStore::platform_default(),
            provider_registry: None,
            library_volume: None,
        }
    }

    /// Serve the providers in `providers`, the projection of the plugin
    /// registry the composition root embeds (ADR 0014;
    /// `plugins::ProviderProjection`). Without it the instance serves the
    /// providers this crate's built-in constructors describe, which the
    /// shipped manifests are tested to equal.
    pub fn with_provider_registry(mut self, providers: crate::providers::ProviderRegistry) -> Self {
        self.provider_registry = Some(providers);
        self
    }

    /// Use `store` for the secrets this instance keeps between sessions,
    /// instead of the OS keychain. For tests.
    #[cfg(any(test, feature = "isolated-secrets"))]
    pub fn with_secret_store(mut self, store: crate::secret_store::SecretStore) -> Self {
        self.secret_store = store;
        self
    }

    /// Select the explicit existing-index query-only profile. Optional client,
    /// process/probe flags do not enable services in this profile. Directory/schema
    /// creation is refused; an existing models.db and Linux native lease are required.
    pub fn with_instance_profile(mut self, profile: crate::InstanceProfile) -> Self {
        self.instance_profile = profile;
        self
    }
    pub(crate) fn with_catalog_reservation(
        mut self,
        registry: registry::LibraryRegistry,
        claim: registry::PrimaryInstanceClaim,
        lifetime: crate::platform::store_lifetime::StoreLifetime,
    ) -> Self {
        self.instance_profile = crate::InstanceProfile::CatalogQuery;
        self.catalog_reservation = Some((registry, claim, lifetime));
        self
    }

    /// Use an explicit rendezvous registry (e.g. a host application's isolated registry).
    /// Live Linux/macOS owners also hold the physical launcher root across registries.
    /// An empty alternate registry is not historical-owner cessation evidence.
    pub fn with_registry(mut self, registry: registry::LibraryRegistry) -> Self {
        self.registry = Some(registry);
        self
    }

    pub(crate) fn with_local_start_authority(
        mut self,
        authority: crate::discovery::LocalStartAuthority,
    ) -> Self {
        self.local_start_authority = Some(authority);
        self
    }

    /// Open the library volume in `folder`, the one that holds
    /// `.pumas-volume`, without the library it belongs to (ADR 0019 §4).
    ///
    /// Its models, their details and their files can be changed; what was
    /// changed reaches the library it belongs to when the drive is connected
    /// there. Settings, runtimes, secrets and links into apps stay those of
    /// this launcher root, whose own library is not opened. The drive is
    /// checked first, and refused as a whole with the reason. Downloads and
    /// other volumes wait until the own library is open again.
    pub fn with_library_volume(mut self, folder: impl Into<PathBuf>) -> Self {
        self.library_volume = Some(folder.into());
        self
    }

    /// Control the optional startup upstream connectivity probe.
    pub fn with_connectivity_probe(mut self, enable: bool) -> Self {
        self.enable_connectivity_probe = enable;
        self
    }

    /// Enable or disable the file watcher that reconciles the model library
    /// in the background when its files change.
    ///
    /// The watcher also reacts to the library's own imports and moves, so its
    /// passes (adoption, reclassification, index projection) can run between
    /// a caller's consecutive operations and hold the library root while they
    /// do; a mutation that meets one is refused as busy. A host that drives the
    /// library itself and needs consecutive operations to see only its own
    /// changes can turn it off. Changes made outside Pumas are then picked up
    /// only when an operation reconciles the library.
    ///
    /// Default: `true`
    pub fn with_model_library_watcher(mut self, enable: bool) -> Self {
        self.enable_model_library_watcher = enable;
        self
    }

    /// Auto-create required directories if they don't exist.
    ///
    /// When enabled, the builder will create the following directories:
    /// - `launcher-data/`
    /// - `launcher-data/metadata/`
    /// - `launcher-data/cache/`
    /// - `shared-resources/models/`
    ///
    /// Default: `false` (directories must exist)
    pub fn auto_create_dirs(mut self, enable: bool) -> Self {
        self.auto_create_dirs = enable;
        self
    }

    /// Enable or disable HuggingFace client initialization.
    ///
    /// When disabled, HuggingFace search and download features will not be
    /// available; their operations fail with "HuggingFace client not
    /// initialized". A build without the `hf-client` feature never starts the
    /// client, so enabling it there has no effect.
    ///
    /// Default: `true` when the `hf-client` feature is compiled
    pub fn with_hf_client(mut self, enable: bool) -> Self {
        self.enable_hf_client = enable && cfg!(feature = "hf-client");
        self
    }

    /// Select an explicit, credential-free loopback HF integration fixture.
    /// Absent from default product builds; normal lifecycle owners are retained.
    #[cfg(feature = "test-support")]
    pub fn with_loopback_hf_fixture(
        mut self,
        source: model_library::test_support::HfLoopbackFixture,
    ) -> Self {
        self.enable_hf_client = true;
        self.hf_loopback_fixture = Some(source);
        self
    }

    /// Enable or disable process manager initialization.
    ///
    /// When disabled, inference runtime process management is not initialized.
    ///
    /// Default: `true`
    pub fn with_process_manager(mut self, enable: bool) -> Self {
        self.enable_process_manager = enable && cfg!(feature = "process-manager");
        self
    }

    /// Create the required directory structure.
    async fn create_directory_structure(
        launcher_root: &Path,
        lifetime: &crate::platform::store_lifetime::StoreLifetime,
    ) -> Result<()> {
        let dirs = [
            launcher_root.join("launcher-data"),
            launcher_root.join("launcher-data").join("metadata"),
            launcher_root.join("launcher-data").join("cache"),
            launcher_root.join("launcher-data").join("cache").join("hf"),
            launcher_root.join("launcher-data").join("logs"),
            launcher_root.join("shared-resources"),
            launcher_root.join("shared-resources").join("models"),
        ];

        lifetime
            .spawn_blocking(move || {
                for dir in &dirs {
                    std::fs::create_dir_all(dir).map_err(|e| PumasError::Io {
                        message: format!("Failed to create directory: {}", dir.display()),
                        path: Some(dir.clone()),
                        source: Some(e),
                    })?;
                }
                Ok(())
            })
            .await
            .map_err(|error| {
                PumasError::Other(format!("Directory initialization worker failed: {error}"))
            })?
    }

    /// Build the PumasApi instance.
    pub async fn build(mut self) -> Result<PumasApi> {
        if self.instance_profile == crate::InstanceProfile::CatalogQuery
            && (self.auto_create_dirs || !cfg!(target_os = "linux"))
        {
            return Err(super::catalog::denied_full_operation());
        }
        let reserved = self.catalog_reservation.is_some() || self.local_start_authority.is_some();
        if self.library_volume.is_some()
            && (reserved || self.instance_profile == crate::InstanceProfile::CatalogQuery)
        {
            return Err(PumasError::InvalidParams {
                message: "a volume is opened by itself only by an ordinary start of Pumas".into(),
            });
        }
        let mut volume_library = None;
        self.launcher_root = crate::platform::paths::absolute_launcher_root(&self.launcher_root)?;
        let (store_lifetime, registry, claim) = if let Some((registry, claim, lifetime)) =
            self.catalog_reservation.take()
        {
            lifetime.require_root(&self.launcher_root)?;
            if !registry.matches_primary_claim(&claim)? {
                return Err(super::catalog::denied_full_operation());
            }
            (lifetime, registry, claim)
        } else if let Some(authority) = self.local_start_authority.take() {
            let (root, registry, claim, lifetime) = authority.into_parts()?;
            if self.launcher_root != root {
                return Err(PumasError::InvalidParams {
                    message: "local start authority root changed".into(),
                });
            }
            lifetime.require_root(&root)?;
            if claim.library_path != root {
                return Err(PumasError::InvalidParams {
                    message: "local start claim and selected root differ".into(),
                });
            }
            if !registry.matches_primary_claim(&claim)? {
                return Err(PumasError::InvalidParams {
                    message: "local start authority claim changed".into(),
                });
            }
            (lifetime, registry, claim)
        } else {
            // Creating the root is the only pre-lease filesystem mutation. Do it
            // synchronously so cancellation cannot detach a constructor worker.
            if self.auto_create_dirs {
                std::fs::create_dir_all(&self.launcher_root)
                    .map_err(|error| PumasError::io_with_path(error, &self.launcher_root))?;
            }
            let store_lifetime =
                crate::platform::store_lifetime::StoreLifetime::acquire(&self.launcher_root)?;
            self.launcher_root = self
                .launcher_root
                .canonicalize()
                .map_err(|error| PumasError::io_with_path(error, &self.launcher_root))?;

            // Ordinary HF-enabled owners must reject an unsupported store before
            // claiming the registry or starting workers. No startup effects need
            // custody yet, so this refusal releases the physical lease normally.
            // Reserved constructors retain their existing authority/claim rules.
            let data_dir = self.launcher_root.join("launcher-data");
            if self.instance_profile != crate::InstanceProfile::CatalogQuery
                && self.enable_hf_client
                && data_dir
                    .try_exists()
                    .map_err(|error| PumasError::io_with_path(error, &data_dir))?
            {
                crate::acquisition::store::AcquisitionStore::new_with_store_lifetime(
                    &data_dir,
                    store_lifetime.clone(),
                )
                .require_acquisition_schema()?;
            }
            // Here too: a drive that is refused leaves no claim behind, so the
            // own library can be opened right after.
            if let Some(volume) = self.library_volume.take() {
                volume_library = Some(
                    open_library_volume(volume, &self.launcher_root, store_lifetime.clone())
                        .await?,
                );
            }

            let registry = match self.registry.take() {
                Some(registry) => registry,
                None => registry::LibraryRegistry::open()?,
            };
            let admission = if self.instance_profile == crate::InstanceProfile::CatalogQuery {
                registry.try_claim_catalog_instance(&self.launcher_root, std::process::id())
            } else {
                registry.try_claim_instance(&self.launcher_root, std::process::id())
            };
            let claim = match admission? {
                registry::InstanceClaimResult::Claimed(claim) => claim,
                registry::InstanceClaimResult::Occupied(instance) => {
                    return Err(PumasError::InvalidParams {
                    message: format!(
                        "Pumas library instance is already running for {} (pid {}). Use PumasLocalClient for explicit local-client access. If that process is no longer running (Pumas was killed or crashed), Pumas Library offers to release its entry, or run `pumas-rpc --release-stale-instance --launcher-root <library> --expected-pid {} --expected-started-at {}`.",
                        crate::platform::platform_display_path(&self.launcher_root),
                        instance.pid,
                        instance.pid,
                        instance.started_at
                    ),
                });
                }
            };
            (store_lifetime, registry, claim)
        };
        let library_name = self
            .launcher_root
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("pumas-library");
        if self.instance_profile == crate::InstanceProfile::CatalogQuery {
            registry.register_catalog_library(&self.launcher_root)?;
        } else {
            let _ = registry.register(&self.launcher_root, library_name)?;
        }
        if self.instance_profile == crate::InstanceProfile::CatalogQuery {
            return super::catalog::CatalogState::build(
                self.launcher_root,
                registry,
                claim,
                store_lifetime,
            )
            .await;
        }
        if self.auto_create_dirs {
            Self::create_directory_structure(&self.launcher_root, &store_lifetime).await?;
        }

        let state = Arc::new(RwLock::new(ApiState {
            background_fetch_completed: false,
        }));
        let runtime_tasks = RuntimeTasks::default().with_store_lifetime(store_lifetime.clone());

        // Initialize network manager for connectivity checking
        let network_manager =
            Arc::new(
                network::NetworkManager::new().map_err(|e| PumasError::Config {
                    message: format!("Failed to initialize network manager: {}", e),
                })?,
            );

        // Check initial connectivity (non-blocking, will update state)
        if self.enable_connectivity_probe {
            let nm_clone = network_manager.clone();
            runtime_tasks.spawn(async move {
                nm_clone.check_connectivity().await;
            });
        }

        // Local Ollama was removed: one that an earlier Pumas started and still
        // runs is stopped here, before anything launches. A failure leaves it
        // running and never keeps Pumas from starting.
        if self.enable_process_manager {
            let launcher_root = self.launcher_root.clone();
            match store_lifetime
                .spawn_blocking(move || {
                    crate::local_ollama::stop_recorded_processes(&launcher_root)
                })
                .await
            {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    tracing::warn!(%error, "An old Ollama process could not be recorded");
                }
                Err(error) => {
                    tracing::warn!(%error, "Checking for an old Ollama process stopped");
                }
            }
        }

        // Initialize process manager (if enabled)
        let process_manager = if self.enable_process_manager {
            match process::ProcessManager::new(&self.launcher_root, None) {
                Ok(mgr) => Arc::new(RwLock::new(Some(
                    mgr.with_store_lifetime(store_lifetime.clone()),
                ))),
                Err(e) => {
                    tracing::warn!("Failed to initialize process manager: {}", e);
                    Arc::new(RwLock::new(None))
                }
            }
        } else {
            Arc::new(RwLock::new(None))
        };

        let resource_tracker = Arc::new(system::ResourceTracker::default());
        let status_telemetry = Arc::new(StatusTelemetryService::default());

        // Initialize system utilities
        let system_utils = Arc::new(system::SystemUtils::new(&self.launcher_root));

        // Initialize model library for AI model management
        let own_library_dir = self.launcher_root.join("shared-resources").join("models");

        // Establish the required library before capturing download authority,
        // including when the optional launcher directory setup was disabled.
        let model_library = match volume_library {
            Some(library) => Ok(library),
            None => {
                model_library::ModelLibrary::new_with_store_lifetime(
                    &own_library_dir,
                    store_lifetime.clone(),
                )
                .await
            }
        };
        let model_library = model_library.map_err(|e| PumasError::Config {
            message: format!("Model library initialization failed: {}", e),
        })?;
        let model_library_dir = model_library.library_root().to_path_buf();
        let open_alone = model_library.open_alone_reason();
        let model_library = Arc::new(model_library);

        // Historical download custody applies even when upstream access is disabled.
        let download_persistence =
            Arc::new(model_library::DownloadPersistence::new_with_store_lifetime(
                &self.launcher_root.join("launcher-data"),
                store_lifetime.clone(),
            ));
        let acquisition = Arc::new(crate::acquisition::AcquisitionService::new(
            download_persistence.acquisition_store(),
        ));
        let mutation_root = model_library::DownloadDestinationRoot::open(&model_library_dir)?;
        model_library.install_mutation_authority(
            runtime_tasks.clone(),
            mutation_root,
            download_persistence.clone(),
        )?;
        // Finish or undo library volume moves a previous run left part way.
        // A failure is reported and retried later; it never blocks startup.
        if let Err(error) = model_library.recover_volume_moves().await {
            tracing::warn!(%error, "Library volume move recovery did not finish");
        }

        // Initialize HuggingFace client (if enabled)
        let mut hf_client = if self.enable_hf_client {
            let cache_dir = self
                .launcher_root
                .join("launcher-data")
                .join(config::PathsConfig::CACHE_DIR_NAME);
            let hf_cache_dir = cache_dir.join("hf");

            // Initialize SQLite search cache at shared-resources/cache/search.sqlite
            let search_cache_dir = self.launcher_root.join("shared-resources").join("cache");
            let search_cache_db = search_cache_dir.join("search.sqlite");
            let search_cache_db_for_task = search_cache_db.clone();
            let cache_lifetime = store_lifetime.clone();
            let search_cache = match store_lifetime
                .spawn_blocking(move || {
                    model_library::HfSearchCache::with_config_and_store_lifetime(
                        &search_cache_db_for_task,
                        Default::default(),
                        cache_lifetime,
                    )
                    .map(std::sync::Arc::new)
                })
                .await
            {
                Ok(Ok(cache)) => Some(cache),
                Ok(Err(e)) => {
                    tracing::warn!("Failed to initialize HuggingFace search cache: {}", e);
                    None
                }
                Err(e) => {
                    tracing::warn!(
                        "Failed to join HuggingFace search cache initialization task: {}",
                        e
                    );
                    None
                }
            };

            let hf_cache_dir_for_task = hf_cache_dir.clone();
            let model_library_dir_for_task = model_library_dir.clone();
            #[cfg(feature = "test-support")]
            let fixture_source = self.hf_loopback_fixture.clone();
            let client_lifetime = store_lifetime.clone();
            let hf_secret_store = self.secret_store.clone();
            match store_lifetime.spawn_blocking(move || {
                #[cfg(feature = "test-support")]
                let mut client = match fixture_source {
                    Some(source) => model_library::HuggingFaceClient::new_with_loopback_fixture(hf_cache_dir_for_task, source)?,
                    None => model_library::HuggingFaceClient::new_with_secret_store(&hf_cache_dir_for_task, hf_secret_store)?,
                };
                #[cfg(not(feature = "test-support"))]
                let mut client = model_library::HuggingFaceClient::new_with_secret_store(&hf_cache_dir_for_task, hf_secret_store)?;
                client.set_store_lifetime(client_lifetime);
                if let Err(error) = client.configure_download_destination_root(&model_library_dir_for_task) {
                    tracing::warn!(%error, "Download destination authority unavailable; HuggingFace search remains enabled");
                }
                Ok::<_, PumasError>(client)
            })
            .await
            {
                Ok(Ok(mut client)) => {
                    // The one Hugging Face store; without it nothing is cached
                    match search_cache {
                        Some(cache) => client.set_search_cache(cache),
                        None => client.disable_store(),
                    }
                    // Attach download persistence
                    client.set_persistence(download_persistence.clone());
                    Some(client)
                }
                Ok(Err(e)) => {
                    tracing::warn!("Failed to initialize HuggingFace client: {}", e);
                    None
                }
                Err(e) => {
                    tracing::warn!(
                        "Failed to join HuggingFace client initialization task: {}",
                        e
                    );
                    None
                }
            }
        } else {
            None
        };

        let watcher_write_suppressor =
            Arc::new(WatcherWriteSuppressor::new(WATCHER_WRITE_SUPPRESSION_TTL));
        model_library.set_metadata_write_notifier(Some(Arc::new({
            let suppressor = watcher_write_suppressor.clone();
            move |path| suppressor.record(path)
        })));
        let model_importer = model_library::ModelImporter::new(model_library.clone());

        // Import mutation belongs to the download lifecycle, not an external
        // notification callback. Configure it before restoring completed bytes.
        if let Some(ref mut client) = hf_client {
            client.set_acquisition_service(acquisition.clone())?;
            client.set_download_importer(Arc::new(model_importer.clone()));
            // Download state is one subsystem. Check that it is readable with a
            // plain read before the custody-owned restore: if it is not (for
            // example, fields written by a newer Pumas), keep the library,
            // models and inference available, refuse download changes so the
            // state is not rewritten, and report why through status. A failure
            // inside an admitted restore keeps its fatal custody semantics.
            let store = download_persistence.clone();
            let readable = tokio::task::spawn_blocking(move || {
                store.load_lifecycle_inventory_strict().map(|_| ())
            })
            .await
            .map_err(|error| PumasError::Other(format!("download store check failed: {error}")))?;
            match readable {
                // The ones that wait belong to this computer's own library.
                Ok(()) if open_alone.is_some() => {
                    client.disable_downloads(open_alone.clone().unwrap_or_default());
                }
                Ok(()) => {
                    client.restore_persisted_downloads().await?;
                }
                Err(error) => {
                    tracing::warn!(
                        "Downloads disabled: saved download state is not readable: {error}"
                    );
                    client.disable_downloads(format!(
                        "Downloads are disabled because saved download state could not be read: {error}. \
                         The library, models and inference are available. If this library was opened by a \
                         newer Pumas Library version, use that version or upgrade this one."
                    ));
                }
            }
        }

        // Spawn non-blocking orphan scan to adopt models missing metadata
        {
            let lib_clone = model_library.clone();
            let importer = model_library::ModelImporter::new(lib_clone);
            if importer.has_orphan_candidates_async().await {
                let reader = importer.clone();
                let scan = runtime_tasks.start_owned(
                    "inspect startup orphans",
                    move |context| async move {
                        context
                            .run_blocking("read startup orphan directories", move || {
                                reader.orphan_candidates()
                            })
                            .await
                    },
                );
                runtime_tasks.spawn(async move {
                    let Ok(scan) = scan else {
                        return;
                    };
                    let Ok(Ok(orphan_dirs)) = scan.await else {
                        return;
                    };
                    let result = importer.adopt_orphan_candidates(orphan_dirs, false).await;
                    if result.orphans_found > 0 {
                        tracing::info!(
                            "Startup orphan scan: found={}, adopted={}, errors={}",
                            result.orphans_found,
                            result.adopted,
                            result.errors.len()
                        );
                    }
                });
            }
        }

        // Collect known dest_dirs for interrupted download detection
        // (must happen before hf_client is moved into PrimaryState)
        let known_download_dirs = load_known_download_dirs(
            hf_client
                .as_ref()
                .filter(|_| open_alone.is_none())
                .and_then(|client| client.persistence().cloned()),
        )
        .await;

        let provider_registry = self
            .provider_registry
            .take()
            .unwrap_or_else(crate::providers::ProviderRegistry::builtin);
        let runtime_provider_adapters =
            crate::runtime_profiles::RuntimeProviderAdapters::for_providers(&provider_registry);
        let hf_client = hf_client.map(Arc::new);
        let source_lookup = super::source_lookup::SourceLookupService::new();
        if let Some(client) = hf_client.clone() {
            // Records without an identified source are looked up once, in the
            // background; aborted at shutdown.
            runtime_tasks.spawn(super::source_lookup::run(
                source_lookup.clone(),
                model_library.clone(),
                client,
                super::source_lookup::LookupTiming::default(),
            ));
        }
        if let Some(client) = hf_client.clone() {
            // Models that become complete record their sentence-transformers
            // declarations; best-effort, aborted at shutdown (ADR 0007).
            runtime_tasks.spawn(super::declarations::react_to_library_updates(
                model_library.clone(),
                client,
                super::declarations::scratch_under(&self.launcher_root),
            ));
        }
        let conversion_manager = Arc::new(conversion::ConversionManager::new(
            self.launcher_root.clone(),
            model_library.clone(),
            Arc::new(model_library::ModelImporter::new(model_library.clone())),
        ));
        let intent_service = Arc::new(crate::intent::IntentService::new(
            model_library.clone(),
            hf_client.clone(),
            runtime_tasks.clone(),
        ));
        #[cfg(feature = "isolated-secrets")]
        tracing::warn!(
            "This is a test build: secrets use an in-memory store, not the OS keychain, and HF_TOKEN and the Hugging Face CLI login are not read"
        );
        // The saved GitHub API token serves every GitHub client of this
        // process; a keychain that cannot be read leaves requests anonymous.
        // Product builds load it on its own thread, because a keychain read
        // can wait on an unlock prompt: startup must not wait, and neither
        // may runtime shutdown (a runtime waits for its blocking tasks).
        // Requests are anonymous until then. Test builds load it in place.
        let github_token_store = self.secret_store.clone();
        #[cfg(any(test, feature = "isolated-secrets"))]
        if tokio::task::spawn_blocking(move || {
            super::github_token::load_saved_token(&github_token_store)
        })
        .await
        .is_err()
        {
            tracing::warn!("The saved GitHub token could not be loaded");
        }
        #[cfg(not(any(test, feature = "isolated-secrets")))]
        if let Err(error) = std::thread::Builder::new()
            .name("pumas-github-token".into())
            .spawn(move || super::github_token::load_saved_token(&github_token_store))
        {
            tracing::warn!(
                "The saved GitHub token could not be loaded ({})",
                error.kind()
            );
        }
        let card_media = super::card_media::start(
            &self.launcher_root.join("launcher-data"),
            &model_library,
            hf_client.clone(),
            &runtime_tasks,
        );
        let access_policy = {
            let metadata_dir = self
                .launcher_root
                .join("launcher-data")
                .join(crate::config::PathsConfig::METADATA_DIR_NAME);
            let secrets = self.secret_store.clone();
            let lifetime = store_lifetime.clone();
            tokio::task::spawn_blocking(move || {
                crate::access::AccessPolicy::open_owned(&metadata_dir, secrets, lifetime)
            })
            .await
            .map_err(|error| {
                PumasError::Other(format!("the access policy could not be opened: {error}"))
            })?
        };
        let usage_ledger = {
            let directory = self.launcher_root.join("launcher-data").join("usage");
            let lifetime = store_lifetime.clone();
            tokio::task::spawn_blocking(move || {
                crate::usage::UsageLedger::open_owned(&directory, lifetime)
            })
            .await
            .map_err(|error| {
                PumasError::Other(format!("the usage ledger could not be opened: {error}"))
            })?
        };
        let primary_state = Arc::new(PrimaryState {
            launcher_root: self.launcher_root.clone(),
            _state: state,
            network_manager,
            process_manager,
            resource_tracker,
            status_telemetry,
            system_utils,
            model_library,
            hf_client,
            secret_store: self.secret_store.clone(),
            access_policy,
            usage_ledger,
            acquisition,
            intent_service,
            card_media,
            model_importer,
            conversion_manager,
            runtime_profile_service: Arc::new(
                crate::runtime_profiles::RuntimeProfileService::with_provider_registry_and_adapters(
                    &self.launcher_root,
                    provider_registry.clone(),
                    runtime_provider_adapters,
                ).with_store_lifetime(store_lifetime.clone()),
            ),
            serving_service: Arc::new(crate::serving::ServingService::with_provider_registry(
                provider_registry,
            )),
            runtime_tasks: runtime_tasks.clone(),
            reconciliation: Arc::new(ReconciliationCoordinator::new(
                Duration::from_secs(5),
                Duration::from_secs(5),
            )),
            watcher_write_suppressor,
            source_lookup: source_lookup.clone(),
            server_handle: tokio::sync::Mutex::new(None),
            registry: Some(registry),
            instance_claim: tokio::sync::Mutex::new(Some(claim)),
            ready_instance: std::sync::OnceLock::new(),
            external_service_tasks: RuntimeTasks::default().with_store_lifetime(store_lifetime),
            instance_shutdown: std::sync::OnceLock::new(),
        });
        // Records outside the model index that name a model follow it when the
        // library relocates it: completed downloads, runtime routes and access
        // grants. Weak: the primary owns the library.
        // Not those of a volume that is open alone: these records are about
        // this computer's own library.
        if open_alone.is_none() {
            let relocation_primary = Arc::downgrade(&primary_state);
            primary_state
                .model_library
                .set_model_relocation_notifier(Some(Arc::new(move |old, new| {
                    let primary = relocation_primary.clone();
                    Box::pin(async move {
                        let Some(primary) = primary.upgrade() else {
                            return;
                        };
                        if let Some(client) = primary.hf_client.as_ref() {
                            client.note_model_relocated(&old, &new).await;
                        }
                        if let Err(error) = primary
                            .runtime_profile_service
                            .remap_model_routes(old.clone(), new.clone())
                            .await
                        {
                            tracing::warn!(
                                "Runtime routes for relocated model {old} could not follow it to \
                             {new}: {error}"
                            );
                        }
                        let access = primary.access_policy.clone();
                        let (from, to) = (old.clone(), new.clone());
                        let moved =
                            tokio::task::spawn_blocking(move || access.relocate_model(&from, &to))
                                .await;
                        if !matches!(moved, Ok(Ok(()))) {
                            tracing::warn!(
                                "Access grants for relocated model {old} could not follow it to \
                             {new}: {moved:?}"
                            );
                        }
                    })
                })));
        }
        let intent_primary = Arc::downgrade(&primary_state);
        primary_state
            .intent_service
            .install_reconciliation_wake(Arc::new(move || {
                if let Some(primary) = intent_primary.upgrade() {
                    super::start_intent_reconciliation(primary);
                }
            }))?;
        primary_state.reconciliation.mark_dirty_all().await;

        let mut api = PumasApi {
            launcher_root: self.launcher_root,
            inner: ApiInner::Primary(primary_state),
            model_watcher: None,
            runtime_tasks: runtime_tasks.clone(),
        };
        api.start_ipc_server().await?;
        api.model_watcher = start_primary_background_work(
            api.primary().clone(),
            known_download_dirs,
            runtime_tasks,
            self.enable_model_library_watcher,
        );

        Ok(api)
    }
}

#[cfg(test)]
mod startup_claim_tests {
    use super::*;

    #[test]
    fn hf_client_follows_the_compiled_hf_client_feature() {
        let builder = PumasApi::builder("unused-root");
        assert_eq!(builder.enable_hf_client, cfg!(feature = "hf-client"));
        assert_eq!(
            builder.with_hf_client(true).enable_hf_client,
            cfg!(feature = "hf-client")
        );
        assert!(
            !PumasApi::builder("unused-root")
                .with_hf_client(false)
                .enable_hf_client
        );
    }

    #[tokio::test]
    async fn failed_construction_retains_claim_instead_of_asserting_initializer_cessation() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("shared-resources"), b"blocked fixture").unwrap();
        let registry =
            registry::LibraryRegistry::open_at(&temp.path().join("registry.db")).unwrap();
        let result = PumasApi::builder(&root)
            .with_registry(registry.clone())
            .with_hf_client(false)
            .with_process_manager(false)
            .with_connectivity_probe(false)
            .build()
            .await;
        assert!(result.is_err());
        let claim = registry.get_instance(&root).unwrap().unwrap();
        assert_eq!(claim.status, registry::InstanceStatus::Claiming);
        assert!(matches!(
            registry
                .try_claim_instance(&root, std::process::id())
                .unwrap(),
            registry::InstanceClaimResult::Occupied(_)
        ));
        assert_eq!(
            std::fs::read(root.join("shared-resources")).unwrap(),
            b"blocked fixture"
        );
    }
}

#[cfg(test)]
mod library_volume_tests {
    use super::*;
    use crate::model_library::RegisterVolumeOutcome;

    async fn open(root: &Path, registry: &Path, volume: Option<&Path>) -> Result<PumasApi> {
        let builder = PumasApi::builder(root)
            .with_registry(registry::LibraryRegistry::open_at(registry).unwrap())
            .with_connectivity_probe(false)
            .with_process_manager(false);
        match volume {
            Some(volume) => builder.with_library_volume(volume),
            None => builder,
        }
        .build()
        .await
    }

    #[tokio::test]
    async fn a_volume_opens_in_place_of_the_own_library_and_leaves_it_alone() {
        let temp = tempfile::tempdir().unwrap();
        let (root, drive) = (temp.path().join("root"), temp.path().join("drive"));
        for folder in [&root, &drive] {
            std::fs::create_dir(folder).unwrap();
        }
        let registry = temp.path().join("registry.db");
        // A refused drive leaves nothing that keeps the own library from
        // opening.
        let refused = open(&root, &registry, Some(&drive)).await.err().unwrap();
        assert!(
            refused.to_string().contains("not a library volume"),
            "{refused}"
        );
        let api = open(&root, &registry, None).await.unwrap();
        api.primary()
            .model_library
            .allow_same_filesystem_volumes_for_tests();
        let registered = api
            .register_library_volume(&drive, None, false)
            .await
            .unwrap();
        assert!(matches!(
            registered,
            RegisterVolumeOutcome::Registered { .. }
        ));
        // As moving a first model there does.
        let library = drive.join(".pumas-volume").join("library");
        std::fs::create_dir(&library).unwrap();
        crate::index::VolumeIndex::create(&library, || Ok(())).unwrap();
        assert!(api.primary().model_library.open_alone_reason().is_none());
        api.shutdown_instance().await.unwrap();
        drop(api);

        let own = root.join("shared-resources").join("models");
        let before = std::fs::read(own.join("models.db")).ok();
        let api = open(&root, &registry, Some(&drive)).await.unwrap();
        assert_eq!(api.library_root(), library.canonicalize().unwrap());
        assert_eq!(api.launcher_root(), &root.canonicalize().unwrap());
        assert!(api.list_models().await.unwrap().is_empty());
        let report = api.list_library_volumes().await.unwrap();
        assert!(report.opened_alone.is_some());
        api.shutdown_instance().await.unwrap();
        drop(api);
        assert_eq!(std::fs::read(own.join("models.db")).ok(), before);
    }
}

#[cfg(test)]
mod shard_startup_tests {
    use super::*;

    fn byte_snapshot(root: &Path) -> std::collections::BTreeMap<PathBuf, Option<Vec<u8>>> {
        walkdir::WalkDir::new(root)
            .into_iter()
            .map(|entry| {
                let entry = entry.unwrap();
                let relative = entry.path().strip_prefix(root).unwrap().to_owned();
                let contents = entry
                    .file_type()
                    .is_file()
                    .then(|| std::fs::read(entry.path()).unwrap());
                (relative, contents)
            })
            .collect()
    }

    #[tokio::test]
    async fn startup_shard_observer_returns_evidence_without_writes() {
        let temp = tempfile::tempdir().unwrap();
        let library = Arc::new(
            model_library::ModelLibrary::new(temp.path().join("models"))
                .await
                .unwrap(),
        );
        let model_dir = library.build_model_path("llm", "guessed-publisher", "guessed-repository");
        std::fs::create_dir_all(model_dir.join("nested")).unwrap();
        std::fs::write(model_dir.join("nested/model-1-of-2.gguf"), b"partial").unwrap();
        let before = byte_snapshot(temp.path());
        // Keep the library owner alive so connection shutdown cannot change the
        // SQLite files included in the snapshot when the observer's clone drops.
        let report =
            inspect_startup_shards(model_library::ModelImporter::new(library.clone())).await;
        assert!(report.enumeration_complete);
        assert_eq!(report.model_roots.len(), 1);
        assert_eq!(
            report.model_roots[0].shard_sets[0].status,
            model_library::ShardSetDiscoveryStatus::MissingOrdinals
        );
        assert_eq!(byte_snapshot(temp.path()), before);
        assert!(!model_dir.join(".pumas_download").exists());
        assert!(!model_dir.join("metadata.json").exists());
    }
}
