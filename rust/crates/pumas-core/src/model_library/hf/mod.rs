//! HuggingFace client for model search, download, and metadata lookup.
//!
//! Provides integration with the HuggingFace Hub API:
//! - Model search with filters
//! - Repository metadata and file listing
//! - Download with progress tracking
//! - Metadata lookup by filename/hash
//!
//! # Module Organization
//!
//! - [`types`] - Shared types, API response structs, and constants
//! - [`search`] - Model search with caching and enrichment
//! - [`metadata`] - Direct model info, repo file trees, and metadata lookup
//! - [`download`] - Download management with pause/resume/cancel
//! - [`auth`] - Authentication token management

mod acquisition_source;
mod auth;
mod bundles;
pub(crate) mod cache_bound;
mod companion_backfill;
mod companion_history;
mod companions;
mod download;
pub(crate) use download::DownloadPlace;
pub(crate) mod gguf_header;
mod legacy_cache;
mod lifecycle;
mod metadata;
mod package_selection;
mod search;
pub(crate) use search::{file_carries_quant, file_quant_token};
mod st_package;
mod store;
mod transfer_rate;
mod types;
mod user_resume;
mod volume_downloads;

pub use auth::{HfAuthStatus, HfLegacyTokenFile};
pub(crate) use companion_backfill::{
    companion_plan_key, place_companions, CompanionBackfillTarget, CompanionFetchPlan,
    CompanionPlanOutcome, LocalWeight, COMPANION_STAGE_PREFIX,
};
pub(crate) use lifecycle::TaskContext as DownloadInvocationContext;
pub(crate) use types::{infer_pipeline_tag_from_config, HfModelConfig};
pub use types::{
    AuxFilesCompleteCallback, AuxFilesCompleteInfo, DownloadCompletionCallback,
    DownloadCompletionInfo,
};
use types::{DownloadState, REPO_CACHE_TTL_SECS};
pub(crate) use types::{FileToDownload, HF_HUB_BASE};

use download::DownloadPublicationOwner;
use lifecycle::{DestinationExecutionOwner, DownloadTaskOwner};

use crate::error::{PumasError, Result};
use crate::model_library::download_store::DownloadPersistence;
use crate::model_library::hf_cache::HfSearchCache;
use crate::network::{CacheStrategy, WebSource, WebSourceId};
use crate::secret_store::SecretStoreStatus;
use async_trait::async_trait;
use reqwest::Client;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, Mutex, RwLock};
use tracing::{debug, info, warn};

/// A model download connection that delivers no bytes for this long is
/// treated as lost: the attempt fails and is retried from the bytes already
/// received. It bounds silence, not transfer time; a slow link that keeps
/// sending finishes. Torch wheels use the same bound.
const DOWNLOAD_STALL_TIMEOUT: Duration = Duration::from_secs(60);

/// The transport for model file downloads. There is no total timeout, which
/// would kill multi-gigabyte downloads; a read that delivers no bytes for
/// `stall` fails the attempt instead, so a connection left dead by a suspend
/// or a network change is retried from the bytes received rather than waited
/// on forever.
pub(crate) fn download_transport_builder(stall: Duration) -> reqwest::ClientBuilder {
    Client::builder()
        .connect_timeout(Duration::from_secs(30))
        .read_timeout(stall)
        .user_agent("pumas-library/1.0")
}

/// An observation of this live owner's downloads, without reconciliation or I/O.
/// Absence here does not establish the absence of persisted acquisition custody.
#[derive(Debug, Clone)]
pub(crate) struct IntentDownloadSnapshot {
    pub(crate) owner_closed: bool,
    pub(crate) downloads: Vec<IntentDownloadObservation>,
}

#[derive(Debug, Clone)]
pub(crate) struct IntentDownloadObservation {
    pub(crate) download_id: String,
    pub(crate) model_ref: Option<crate::models::PumasModelRef>,
    pub(crate) repo_id: String,
    pub(crate) status: crate::models::DownloadStatus,
    pub(crate) downloaded_bytes: u64,
    pub(crate) total_bytes: Option<u64>,
    pub(crate) blocked: bool,
}

/// Transfer effects may be long-lived. Admission exclusion is separate so
/// another download can queue without waiting for that transfer to finish.
#[derive(Default)]
pub(super) struct DestinationLocks {
    effects: Arc<Mutex<()>>,
    admission: Arc<RwLock<()>>,
}

/// Client for HuggingFace Hub API operations.
pub struct HuggingFaceClient {
    pub(super) store_lifetime: crate::platform::store_lifetime::StoreLifetime,
    /// Configured mutation authority; absent for standalone search-only clients.
    pub(super) destination_root: Option<super::download_recovery::DownloadDestinationRoot>,
    /// HTTP client for API requests (has total timeout)
    pub(super) client: Client,
    /// HTTP client for downloads (connect timeout only, no total timeout)
    pub(super) download_client: crate::acquisition::AcquisitionHttpClient,
    /// Where earlier builds kept trees and details as files, and where a
    /// client without an attached store keeps its own.
    pub(super) cache_dir: PathBuf,
    /// Active downloads
    pub(super) downloads: Arc<RwLock<HashMap<String, DownloadState>>>,
    /// Monotonic revision for download-state snapshots.
    pub(super) download_revision: Arc<AtomicU64>,
    /// Broadcast channel for download-state updates.
    pub(super) download_updates: broadcast::Sender<crate::models::ModelDownloadUpdateNotification>,
    /// Serializes download snapshot capture, revision assignment, and dispatch.
    pub(super) download_publications: Arc<DownloadPublicationOwner>,
    /// Owner of background download tasks and their blocking filesystem work.
    download_tasks: Arc<DownloadTaskOwner>,
    pub(crate) acquisition: Arc<crate::acquisition::AcquisitionService>,
    /// Only the public client requests closure on Drop; invocation snapshots
    /// borrow its configuration while their work belongs to `download_tasks`.
    owns_lifecycle: bool,
    /// Generation-scoped serialization of shared destination effects.
    destination_executions: Arc<DestinationExecutionOwner>,
    /// Per-destination transfer effects and deletion/admission exclusion.
    pub(super) dest_locks:
        Arc<RwLock<HashMap<super::download_recovery::DestinationIdentity, Arc<DestinationLocks>>>>,
    /// The store the application attached (see `store`)
    pub(super) search_cache: Option<Arc<HfSearchCache>>,
    ready_store: store::ReadyStore,
    /// Searches under way, to share requests and settle typing.
    searches: Arc<search::SearchCoordination>,
    /// Download persistence for crash recovery (optional)
    pub(super) persistence: Option<Arc<DownloadPersistence>>,
    /// Required metadata/index mutation for configured ordinary downloads.
    download_importer: Option<Arc<super::ModelImporter>>,
    /// Held while a download is admitted: alone by one to a volume, shared by
    /// those to the main drive.
    volume_starts: Arc<tokio::sync::RwLock<()>>,
    volume_waits: Arc<volume_downloads::VolumeWaits>,
    /// Optional callback invoked when a download completes successfully.
    pub(super) completion_callback: Option<DownloadCompletionCallback>,
    /// Optional callback invoked after auxiliary files download but before weight files.
    pub(super) aux_complete_callback: Option<AuxFilesCompleteCallback>,
    /// Authentication token for accessing gated/private models.
    pub(super) auth_token: Arc<RwLock<Option<crate::secret_store::Secret>>>,
    /// How the token in use was obtained, for the auth status.
    auth_provenance: Arc<RwLock<auth::HfTokenProvenance>>,
    /// Where the token is found and kept.
    credentials: auth::HfCredentials,
    /// Bumped whenever the token in use is set by the user, so a resolution
    /// that started earlier does not replace it.
    auth_generation: Arc<AtomicU64>,
    /// Held across a whole save or sign-out (keychain change and in-memory
    /// update), so concurrent ones cannot interleave.
    auth_changes: Arc<Mutex<()>>,
    /// Set while a status request resolves the saved token again.
    auth_resolving: Arc<AtomicBool>,
    /// Why download mutations are refused, when persisted download state could
    /// not be restored. Search, library and inference stay available; refusing
    /// writes keeps state this version cannot interpret from being rewritten.
    downloads_unavailable: Arc<std::sync::RwLock<Option<String>>>,
    /// Replaces [`user_resume::USER_RESUME_ROOT_WAIT`] in tests.
    #[cfg(test)]
    user_resume_root_wait: Arc<std::sync::Mutex<Option<std::time::Duration>>>,
    #[cfg(any(test, feature = "test-support"))]
    download_base_url: Option<String>,
    /// Reads a remote GGUF header for the download preflight.
    pub(super) gguf_header_reader: Arc<dyn gguf_header::GgufHeaderReader>,
}

impl std::fmt::Debug for HuggingFaceClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HuggingFaceClient")
            .field("cache_dir", &self.cache_dir)
            .field("has_search_cache", &self.search_cache.is_some())
            .field("has_persistence", &self.persistence.is_some())
            .field("has_auth_token", &"<redacted>")
            .finish()
    }
}

/// A resolution's provenance, keeping "a saved entry may remain" from a
/// refused sign-out when the keychain was not read.
fn merged_provenance(
    mut resolved: auth::HfTokenProvenance,
    current: &auth::HfTokenProvenance,
) -> auth::HfTokenProvenance {
    if matches!(
        resolved.token_store,
        Some(SecretStoreStatus::Unavailable { .. })
    ) {
        resolved.saved_entry_may_remain |= current.saved_entry_may_remain;
    }
    resolved
}

/// How long an auth status waits for the saved token to be resolved again.
const STATUS_RESOLUTION_WAIT: Duration = Duration::from_secs(5);

/// The token in use and how it is changed, apart from the rest of the client.
#[derive(Clone)]
struct AuthHandles {
    token: Arc<RwLock<Option<crate::secret_store::Secret>>>,
    provenance: Arc<RwLock<auth::HfTokenProvenance>>,
    generation: Arc<AtomicU64>,
    changes: Arc<Mutex<()>>,
    credentials: auth::HfCredentials,
}

impl AuthHandles {
    /// Use `token`, unless the user set or cleared one since `generation`.
    async fn replace_if_current(&self, generation: u64, resolved: auth::ResolvedHfToken) {
        let mut in_use = self.token.write().await;
        if self.generation.load(Ordering::SeqCst) == generation {
            *in_use = resolved.token;
            let mut current = self.provenance.write().await;
            *current = merged_provenance(resolved.provenance, &current);
        }
    }

    /// Use `token` as set by the user now.
    async fn replace(
        &self,
        token: Option<crate::secret_store::Secret>,
        provenance: auth::HfTokenProvenance,
    ) {
        // Both under the token lock, so a status never pairs the new token
        // with the old provenance.
        let mut in_use = self.token.write().await;
        self.generation.fetch_add(1, Ordering::SeqCst);
        *in_use = token;
        *self.provenance.write().await = provenance;
    }

    async fn set(self, token: crate::secret_store::Secret) -> Result<()> {
        let _changes = self.changes.lock().await;
        let credentials = self.credentials.clone();
        let stored = token.clone();
        let legacy_token_file =
            crate::secret_store::off_runtime(move || auth::save(&credentials, &stored))
                .await?
                .map_err(auth::HfTokenChangeError::into_error)?;
        self.replace(
            Some(token),
            auth::HfTokenProvenance {
                source: Some(auth::HfTokenSource::PumasKeychain),
                legacy_token_file,
                token_store: Some(SecretStoreStatus::Available),
                saved_entry_may_remain: false,
            },
        )
        .await;
        info!("HuggingFace auth token saved in the OS keychain");
        Ok(())
    }

    async fn clear(self) -> Result<()> {
        let _changes = self.changes.lock().await;
        // No generation bump before the change: a failed change must not
        // discard a resolution in flight (the startup one); a successful one
        // replaces it.
        let credentials = self.credentials.clone();
        let cleared = crate::secret_store::off_runtime(move || auth::clear(&credentials)).await?;
        // What is in use now, after any resolution that landed meanwhile.
        let previous = self.provenance.read().await.clone();
        let remaining = match cleared {
            Ok(remaining) => remaining,
            Err(failure) => {
                if let Some(without_file) = failure.without_file.map(|rest| *rest) {
                    // The plain-text file is gone even though the keychain
                    // refused: a token read from it is no longer in use.
                    if matches!(
                        previous.source,
                        Some(
                            auth::HfTokenSource::PumasLegacyFile
                                | auth::HfTokenSource::PumasLegacyFileUnverified
                        )
                    ) {
                        // The keychain refused, so an entry may remain: the
                        // status says so (keeping sign-out on offer) and
                        // resolves again.
                        let token_store = match previous.token_store {
                            unavailable @ Some(SecretStoreStatus::Unavailable { .. }) => unavailable,
                            _ => Some(SecretStoreStatus::Unavailable {
                                reason: "the OS keychain did not complete the last sign-out, so a token saved there may remain".into(),
                            }),
                        };
                        self.replace(
                            without_file.token,
                            auth::HfTokenProvenance {
                                token_store,
                                saved_entry_may_remain: true,
                                ..without_file.provenance
                            },
                        )
                        .await;
                    } else {
                        let mut provenance = self.provenance.write().await;
                        // The file is gone; a link to the CLI login that
                        // could not be removed is still reported.
                        provenance.legacy_token_file = without_file.provenance.legacy_token_file;
                        // Unless the keychain was read and held nothing, the
                        // refused delete may have left an entry.
                        if !matches!(previous.token_store, Some(SecretStoreStatus::Available)) {
                            provenance.saved_entry_may_remain = true;
                        }
                    }
                }
                return Err(failure.error.into_error());
            }
        };
        let token_store = remaining
            .provenance
            .token_store
            .clone()
            .or(previous.token_store);
        self.replace(
            remaining.token,
            auth::HfTokenProvenance {
                token_store,
                ..remaining.provenance
            },
        )
        .await;
        info!("HuggingFace auth token cleared");
        Ok(())
    }
}

/// Resolve the saved token (and migrate a legacy file) on its own thread, and
/// use it unless the user set or cleared a token meanwhile.
#[cfg_attr(any(test, feature = "isolated-secrets"), allow(dead_code))]
fn resolve_in_background(
    credentials: auth::HfCredentials,
    auth_token: Arc<RwLock<Option<crate::secret_store::Secret>>>,
    auth_provenance: Arc<RwLock<auth::HfTokenProvenance>>,
    auth_generation: Arc<AtomicU64>,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    let generation = auth_generation.load(Ordering::SeqCst);
    std::thread::Builder::new()
        .name("pumas-hf-token".into())
        .spawn(move || {
            let resolved = auth::resolve(&credentials);
            let mut in_use = auth_token.blocking_write();
            if auth_generation.load(Ordering::SeqCst) == generation {
                *in_use = resolved.token;
                let mut current = auth_provenance.blocking_write();
                *current = merged_provenance(resolved.provenance, &current);
            }
        })
}

impl HuggingFaceClient {
    /// Observe only existing live state; unlike operational download reads this
    /// never reconciles workers, opens persistence, or publishes a snapshot.
    pub(crate) async fn intent_download_snapshot(&self) -> IntentDownloadSnapshot {
        let states = self.downloads.read().await;
        let mut downloads = states
            .values()
            .map(|state| {
                let model_ref = state.destination.as_ref().map(|destination| {
                    let selected_artifact_id = state.download_request.as_ref().map(|request| {
                        super::artifact_identity::SelectedArtifactIdentity::from_download_request_at_revision(
                            request,
                            Some(state.files.iter().map(|file| file.filename.clone()).collect()),
                            &state.revision,
                        )
                        .artifact_id
                    });
                    crate::models::PumasModelRef {
                        model_ref_contract_version: crate::models::PUMAS_MODEL_REF_CONTRACT_VERSION,
                        model_id: destination.library_model_id(),
                        revision: state.revision.as_persisted().map(str::to_owned),
                        selected_artifact_id,
                        selected_artifact_path: None,
                        migration_diagnostics: Vec::new(),
                    }
                });
                IntentDownloadObservation {
                    download_id: state.download_id.clone(),
                    model_ref,
                    repo_id: state.repo_id.clone(),
                    status: state.status,
                    downloaded_bytes: state.downloaded_bytes,
                    total_bytes: state.total_bytes,
                    blocked: state.ambient_authority_blocked
                        || state.lifecycle_failure_unverified
                        || state.recovery_destination().is_some(),
                }
            })
            .collect::<Vec<_>>();
        downloads.sort_by(|left, right| left.download_id.cmp(&right.download_id));
        IntentDownloadSnapshot {
            owner_closed: self.download_tasks.is_closed(),
            downloads,
        }
    }

    pub(super) fn hub_base_url(&self) -> &str {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(base) = self.download_base_url.as_deref() {
            return base;
        }
        types::HF_HUB_BASE
    }

    pub(super) fn api_base_url(&self) -> &str {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(base) = self.download_base_url.as_deref() {
            return base;
        }
        types::HF_API_BASE
    }

    fn clone_for_invocation(&self) -> Self {
        Self {
            store_lifetime: self.store_lifetime.clone(),
            destination_root: self.destination_root.clone(),
            client: self.client.clone(),
            download_client: self.download_client.clone(),
            cache_dir: self.cache_dir.clone(),
            downloads: self.downloads.clone(),
            download_revision: self.download_revision.clone(),
            download_updates: self.download_updates.clone(),
            download_publications: self.download_publications.clone(),
            download_tasks: self.download_tasks.clone(),
            acquisition: self.acquisition.clone(),
            owns_lifecycle: false,
            destination_executions: self.destination_executions.clone(),
            dest_locks: self.dest_locks.clone(),
            search_cache: self.search_cache.clone(),
            ready_store: self.ready_store.clone(),
            searches: self.searches.clone(),
            persistence: self.persistence.clone(),
            download_importer: self.download_importer.clone(),
            volume_starts: self.volume_starts.clone(),
            volume_waits: self.volume_waits.clone(),
            completion_callback: self.completion_callback.clone(),
            aux_complete_callback: self.aux_complete_callback.clone(),
            auth_token: self.auth_token.clone(),
            auth_provenance: self.auth_provenance.clone(),
            credentials: self.credentials.clone(),
            auth_generation: self.auth_generation.clone(),
            auth_changes: self.auth_changes.clone(),
            auth_resolving: self.auth_resolving.clone(),
            downloads_unavailable: self.downloads_unavailable.clone(),
            #[cfg(test)]
            user_resume_root_wait: self.user_resume_root_wait.clone(),
            #[cfg(any(test, feature = "test-support"))]
            download_base_url: self.download_base_url.clone(),
            gguf_header_reader: self.gguf_header_reader.clone(),
        }
    }

    pub(crate) async fn run_download_invocation<T, F, Fut>(&self, operation: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(DownloadInvocationContext) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T>> + Send + 'static,
    {
        self.download_tasks.run_invocation(operation).await
    }

    /// Refuse every later download mutation with `reason`. Used when persisted
    /// download state could not be restored at startup.
    pub fn disable_downloads(&self, reason: impl Into<String>) {
        let mut guard = self
            .downloads_unavailable
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(reason.into());
    }

    /// Why downloads are disabled, if they are.
    pub fn downloads_unavailable_reason(&self) -> Option<String> {
        self.downloads_unavailable
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Protect one download mutation phase without retaining exclusion in idle clients.
    pub(crate) async fn protect_download_mutation(
        &self,
        context: &DownloadInvocationContext,
    ) -> Result<DownloadInvocationContext> {
        if let Some(reason) = self.downloads_unavailable_reason() {
            return Err(crate::PumasError::Config { message: reason });
        }
        match self.destination_root.clone() {
            Some(root) => context.with_root_grant(root).await,
            None => Err(crate::PumasError::Config {
                message: "Download mutation requires a configured library root".into(),
            }),
        }
    }

    #[cfg(test)]
    pub(crate) fn set_gguf_header_reader(
        &mut self,
        reader: Arc<dyn gguf_header::GgufHeaderReader>,
    ) {
        self.gguf_header_reader = reader;
    }

    /// What a cancel holds while it removes files on a volume.
    #[cfg(test)]
    pub(crate) async fn hold_removals(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.volume_waits.removes.lock().await
    }

    /// The jobs that a cancel needs to work at all.
    #[cfg(test)]
    pub(crate) async fn hold_cancel_jobs(&self) -> tokio::sync::OwnedSemaphorePermit {
        self.download_tasks.take_rescue_jobs().await
    }

    /// Called with the step that the start of a download has come to.
    #[cfg(test)]
    pub(crate) fn at_download_starts(&self, hook: impl Fn(&str) + Send + Sync + 'static) {
        self.download_tasks
            .set_ambient_admission_observer(Some(Arc::new(move |step, _| hook(step))));
    }

    /// Point the client at a scripted fixture. Fixtures script every request,
    /// so the GGUF header read answers "no decision head" from a script
    /// instead of the network; a test of the header read installs its own
    /// reader afterwards.
    #[cfg(test)]
    pub(crate) fn set_test_download_base_url(&mut self, base_url: String) {
        self.download_base_url = Some(base_url);
        self.gguf_header_reader = gguf_header::ScriptedGgufHeaderReader::new(|_| {
            Ok(gguf_header::GgufHeaderEvidence::NoDecisionHead)
        });
    }

    pub(crate) fn configure_download_destination_root(
        &mut self,
        path: &std::path::Path,
    ) -> Result<()> {
        let root = super::download_recovery::DownloadDestinationRoot::open(path)?;
        self.set_download_destination_root(root);
        Ok(())
    }

    pub(crate) fn set_store_lifetime(
        &mut self,
        lifetime: crate::platform::store_lifetime::StoreLifetime,
    ) {
        self.store_lifetime = lifetime;
    }

    pub(crate) fn set_download_destination_root(
        &mut self,
        root: super::download_recovery::DownloadDestinationRoot,
    ) {
        self.destination_root = Some(root);
    }

    /// Create a new HuggingFace client.
    ///
    /// Standalone clients support search and inspection. Download mutation
    /// requires held model-root authority configured by the `PumasApi` builder;
    /// supplying persistence alone does not grant that authority.
    ///
    /// # Arguments
    ///
    /// * `cache_dir` - Directory for caching API responses
    ///
    /// The token comes from the build's default secret store (the OS
    /// keychain), `HF_TOKEN` or the Hugging Face CLI login; a plain-text token
    /// file of an earlier Pumas is moved into the keychain first. Test builds do
    /// this in place; product builds do it on a background thread, so this
    /// never waits on the keychain.
    pub fn new(cache_dir: impl Into<PathBuf>) -> Result<Self> {
        Self::new_with_secret_store(
            cache_dir,
            crate::secret_store::SecretStore::platform_default(),
        )
    }

    /// [`Self::new`] keeping the token in `store`.
    pub(crate) fn new_with_secret_store(
        cache_dir: impl Into<PathBuf>,
        store: crate::secret_store::SecretStore,
    ) -> Result<Self> {
        Self::new_with_options(
            cache_dir,
            DOWNLOAD_STALL_TIMEOUT,
            auth::HfCredentials::ambient(store),
        )
    }

    /// [`Self::new`] with the longest silence a download connection may show
    /// before its attempt fails and is retried.
    #[cfg(test)]
    pub(crate) fn new_with_download_stall(
        cache_dir: impl Into<PathBuf>,
        stall: Duration,
    ) -> Result<Self> {
        Self::new_with_options(
            cache_dir,
            stall,
            auth::HfCredentials::ambient(crate::secret_store::SecretStore::platform_default()),
        )
    }

    fn new_with_options(
        cache_dir: impl Into<PathBuf>,
        stall: Duration,
        credentials: auth::HfCredentials,
    ) -> Result<Self> {
        let cache_dir = cache_dir.into();
        create_private_cache_dir(&cache_dir)?;

        let client = Client::builder()
            .timeout(Duration::from_secs(30))
            .user_agent("pumas-library/1.0")
            .build()
            .map_err(|e| PumasError::Network {
                message: format!("Failed to create HTTP client: {}", e),
                cause: None,
            })?;

        // Separate client for downloads; see `download_transport_builder`.
        let download_client =
            crate::acquisition::AcquisitionHttpClient::https(download_transport_builder(stall))
                .map_err(|e| PumasError::Network {
                    message: format!("Failed to create download HTTP client: {}", e),
                    cause: None,
                })?;

        #[cfg(test)]
        let download_client = download_client.with_loopback_fixture(
            download_transport_builder(stall).build().map_err(|error| {
                PumasError::Other(format!("Fixture HTTP client failed: {error}"))
            })?,
        );

        // Test builds never reach a keychain, so they resolve in place and
        // stay deterministic. Product builds start without reading the
        // keychain, which can wait on an unlock prompt, and resolve the saved
        // token (and migrate a legacy file) in the background.
        #[cfg(any(test, feature = "isolated-secrets"))]
        let initial = auth::resolve(&credentials);
        #[cfg(not(any(test, feature = "isolated-secrets")))]
        let initial = auth::resolve_without_keychain(&credentials);

        let client =
            Self::from_transport(cache_dir, client, download_client, credentials, initial)?;
        #[cfg(not(any(test, feature = "isolated-secrets")))]
        client.resolve_saved_token_in_background();
        Ok(client)
    }

    #[cfg(not(any(test, feature = "isolated-secrets")))]
    fn resolve_saved_token_in_background(&self) {
        if let Err(error) = resolve_in_background(
            self.credentials.clone(),
            self.auth_token.clone(),
            self.auth_provenance.clone(),
            self.auth_generation.clone(),
        ) {
            warn!(
                "The saved Hugging Face token could not be resolved in the background ({})",
                error.kind()
            );
            // The next status resolves it instead.
            if let Ok(mut provenance) = self.auth_provenance.try_write() {
                if provenance.token_store.is_none() {
                    provenance.token_store = Some(SecretStoreStatus::Unavailable {
                        reason: "the saved token could not be read at startup; it is read again on the next status".into(),
                    });
                }
            }
        }
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn new_with_loopback_fixture(
        cache_dir: PathBuf,
        source: super::test_support::HfLoopbackFixture,
    ) -> Result<Self> {
        let client = source.api_transport()?;
        let download_client = source.transport()?;
        create_private_cache_dir(&cache_dir)?;
        // Unlike ordinary construction, this explicit fixture never invokes
        // an environment/disk credential loader. Its transport follows no redirect.
        let mut fixture = Self::from_transport(
            cache_dir,
            client,
            crate::acquisition::AcquisitionHttpClient::from(download_client),
            auth::HfCredentials::isolated(crate::secret_store::SecretStore::platform_default()),
            auth::ResolvedHfToken::default(),
        )?;
        fixture.download_base_url = Some(source.origin().to_owned());
        Ok(fixture)
    }

    fn from_transport(
        cache_dir: PathBuf,
        client: Client,
        download_client: crate::acquisition::AcquisitionHttpClient,
        credentials: auth::HfCredentials,
        initial: auth::ResolvedHfToken,
    ) -> Result<Self> {
        let downloads = Arc::new(RwLock::new(HashMap::new()));
        let download_revision = Arc::new(AtomicU64::new(0));
        let download_updates = broadcast::channel(64).0;
        let download_publications = Arc::new(DownloadPublicationOwner::new(
            downloads.clone(),
            download_revision.clone(),
            download_updates.clone(),
        ));

        let acquisition = Arc::new(crate::acquisition::AcquisitionService::new(Arc::new(
            crate::acquisition::AcquisitionStore::new(&cache_dir),
        )));
        Ok(Self {
            store_lifetime: Default::default(),
            destination_root: None,
            client,
            download_client,
            cache_dir,
            downloads: downloads.clone(),
            download_revision,
            download_updates,
            download_publications: download_publications.clone(),
            acquisition: acquisition.clone(),
            download_tasks: Arc::new(DownloadTaskOwner::with_supervisor(
                acquisition.supervisor(),
                {
                    let downloads = downloads.clone();
                    let publications = download_publications.clone();
                    move || download::project_download_shutdown(downloads, publications)
                },
            )?),
            owns_lifecycle: true,
            destination_executions: Arc::new(DestinationExecutionOwner::new()),
            dest_locks: Arc::new(RwLock::new(HashMap::new())),
            search_cache: None,
            ready_store: Default::default(),
            searches: Default::default(),
            persistence: None,
            download_importer: None,
            volume_starts: Arc::default(),
            volume_waits: Arc::default(),
            completion_callback: None,
            aux_complete_callback: None,
            auth_token: Arc::new(RwLock::new(initial.token)),
            auth_provenance: Arc::new(RwLock::new(initial.provenance)),
            credentials,
            auth_generation: Arc::new(AtomicU64::new(0)),
            auth_changes: Arc::new(Mutex::new(())),
            auth_resolving: Arc::new(AtomicBool::new(false)),
            downloads_unavailable: Arc::new(std::sync::RwLock::new(None)),
            #[cfg(test)]
            user_resume_root_wait: Arc::default(),
            #[cfg(any(test, feature = "test-support"))]
            download_base_url: None,
            gguf_header_reader: Arc::new(gguf_header::HttpGgufHeaderReader),
        })
    }

    /// Create a new HuggingFace client with SQLite search cache.
    ///
    /// # Arguments
    ///
    /// * `cache_dir` - Directory whose earlier cache files are imported
    /// * `search_cache` - The Hugging Face store
    pub fn with_cache(
        cache_dir: impl Into<PathBuf>,
        search_cache: Arc<HfSearchCache>,
    ) -> Result<Self> {
        let mut client = Self::new(cache_dir)?;
        client.set_search_cache(search_cache);
        Ok(client)
    }

    /// Set the search cache after construction.
    pub fn set_search_cache(&mut self, cache: Arc<HfSearchCache>) {
        self.search_cache = Some(cache);
        self.ready_store = Default::default();
    }

    /// Get a reference to the search cache if available.
    pub fn search_cache(&self) -> Option<&Arc<HfSearchCache>> {
        self.search_cache.as_ref()
    }

    /// Set the download persistence store.
    pub fn set_persistence(&mut self, persistence: Arc<DownloadPersistence>) {
        self.acquisition = Arc::new(self.acquisition.with_store(persistence.acquisition_store()));
        self.persistence = Some(persistence);
    }

    pub(crate) fn set_acquisition_service(
        &mut self,
        acquisition: Arc<crate::acquisition::AcquisitionService>,
    ) -> Result<()> {
        self.download_tasks = Arc::new(DownloadTaskOwner::with_supervisor(
            acquisition.supervisor(),
            {
                let downloads = self.downloads.clone();
                let publications = self.download_publications.clone();
                move || download::project_download_shutdown(downloads, publications)
            },
        )?);
        self.acquisition = acquisition;
        Ok(())
    }

    pub(crate) fn set_download_importer(&mut self, importer: Arc<super::ModelImporter>) {
        self.download_importer = Some(importer);
    }

    /// Get a reference to the download persistence store if available.
    pub fn persistence(&self) -> Option<&Arc<DownloadPersistence>> {
        self.persistence.as_ref()
    }

    /// Set a callback that fires when a download completes successfully.
    ///
    /// Used to trigger in-place import (metadata creation + indexing) after download.
    pub fn set_completion_callback(&mut self, callback: DownloadCompletionCallback) {
        self.completion_callback = Some(callback);
    }

    /// Set a callback that fires after auxiliary files download but before weight files begin.
    ///
    /// Used to create a preliminary metadata stub so the model appears in the library
    /// index while weights are still downloading.
    pub fn set_aux_complete_callback(&mut self, callback: AuxFilesCompleteCallback) {
        self.aux_complete_callback = Some(callback);
    }

    // ========================================
    // Authentication
    // ========================================

    /// Save the HuggingFace authentication token in the OS keychain and use it.
    ///
    /// Without a keychain the save is refused with the reason and the
    /// alternatives (`HF_TOKEN`, the Hugging Face CLI login); the token is
    /// never written to a file. A plain-text token file of an earlier Pumas
    /// is deleted, since this token replaces it.
    pub async fn set_auth_token(&self, token: &str) -> Result<()> {
        let token = token.trim();
        if token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(PumasError::Validation {
                field: "token_format".into(),
                message: "a Hugging Face token is visible ASCII without spaces".into(),
            });
        }
        let token = crate::secret_store::Secret::new(token);
        // A task of its own, so a caller that stops waiting cannot leave the
        // keychain changed but the token in use unchanged.
        tokio::spawn(self.auth().set(token))
            .await
            .map_err(|_| PumasError::Other("the Hugging Face token task failed".into()))?
    }

    /// Remove every Hugging Face token Pumas keeps (the keychain entry and a
    /// plain-text file of an earlier Pumas). The session then uses `HF_TOKEN`
    /// or the Hugging Face CLI login if present; Pumas does not own those.
    pub async fn clear_auth_token(&self) -> Result<()> {
        tokio::spawn(self.auth().clear())
            .await
            .map_err(|_| PumasError::Other("the Hugging Face token task failed".into()))?
    }

    /// Resolve the saved token again when the keychain refused last time.
    ///
    /// One resolution at a time, and the status waits for it only briefly: a
    /// keychain read can wait on an unlock prompt, and the status must not.
    /// A resolution still running then finishes on its own.
    async fn resolve_again_if_refused(&self) -> Result<()> {
        // Retried when the keychain refused, or a legacy file could not be
        // moved into it yet (a refused store or verify).
        let retry = {
            let provenance = self.auth_provenance.read().await;
            provenance.token_store.is_some()
                && (matches!(
                    provenance.token_store,
                    Some(SecretStoreStatus::Unavailable { .. })
                ) || provenance.source == Some(auth::HfTokenSource::PumasLegacyFile))
        };
        if !retry || self.auth_resolving.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        let auth = self.auth();
        let resolving = self.auth_resolving.clone();
        let resolution = tokio::spawn(async move {
            let generation = auth.generation.load(Ordering::SeqCst);
            let credentials = auth.credentials.clone();
            // Only when a keychain is configured at all: a refusal from the
            // store setup (no backend, a test build, or a Linux store that
            // failed to start, which is kept for the process) cannot clear.
            let resolved = crate::secret_store::off_runtime(move || {
                matches!(
                    credentials.configured_store_status(),
                    SecretStoreStatus::Available
                )
                .then(|| auth::resolve(&credentials))
            })
            .await;
            if let Ok(Some(resolved)) = resolved {
                auth.replace_if_current(generation, resolved).await;
            }
            resolving.store(false, Ordering::SeqCst);
        });
        let _ = tokio::time::timeout(STATUS_RESOLUTION_WAIT, resolution).await;
        Ok(())
    }

    fn auth(&self) -> AuthHandles {
        AuthHandles {
            token: self.auth_token.clone(),
            provenance: self.auth_provenance.clone(),
            generation: self.auth_generation.clone(),
            changes: self.auth_changes.clone(),
            credentials: self.credentials.clone(),
        }
    }

    /// Get current authentication status by calling the HF whoami endpoint.
    ///
    /// Makes a lightweight API call to validate the token and retrieve
    /// the associated username. Returns unauthenticated status if no
    /// token is configured or if the token is invalid. Also reports whether
    /// a token can be saved here and any plain-text token file of an earlier
    /// Pumas still on disk.
    pub async fn get_auth_status(&self) -> Result<HfAuthStatus> {
        // The status found when the token was resolved, set or cleared, so
        // the keychain is not read (and cannot prompt) for every status. When
        // the keychain refused, the saved token is resolved again, so one
        // unlocked since is used (and a legacy file migrated) this session.
        self.resolve_again_if_refused().await?;
        // The token checked and its provenance are read together (token
        // first, as every writer locks them), so the status never pairs one
        // token's source with another's check.
        let (provenance, header) = {
            let token = self.auth_token.read().await;
            let provenance = self.auth_provenance.read().await.clone();
            let header = token
                .as_ref()
                .map(|token| zeroize::Zeroizing::new(format!("Bearer {}", token.expose())));
            (provenance, header)
        };
        let token_store = match provenance.token_store.clone() {
            Some(status) => status,
            None => {
                // Before the startup resolution has finished; the keychain
                // setup it waits on is bounded here too.
                let credentials = self.credentials.clone();
                let status =
                    crate::secret_store::off_runtime(move || credentials.configured_store_status());
                match tokio::time::timeout(STATUS_RESOLUTION_WAIT, status).await {
                    Ok(status) => status?,
                    Err(_) => SecretStoreStatus::Unavailable {
                        reason: "the OS keychain did not answer in time (it may be waiting for an unlock prompt); try again shortly".into(),
                    },
                }
            }
        };
        let unauthenticated = HfAuthStatus {
            authenticated: false,
            username: None,
            token_source: None,
            token_store: Some(token_store),
            legacy_token_file: provenance.legacy_token_file.clone(),
            pumas_token_saved: provenance.pumas_token_saved(),
        };
        let Some(header) = header else {
            return Ok(unauthenticated);
        };
        let Ok(mut header) = reqwest::header::HeaderValue::from_str(header.as_str()) else {
            return Ok(unauthenticated);
        };
        header.set_sensitive(true);

        let response = self
            .client
            .get(auth::HF_WHOAMI_URL)
            .header(reqwest::header::AUTHORIZATION, header)
            .send()
            .await;

        match response {
            Ok(resp) if resp.status().is_success() => {
                let body: serde_json::Value = resp.json().await.unwrap_or_default();
                let username = body.get("name").and_then(|v| v.as_str()).map(String::from);
                Ok(HfAuthStatus {
                    authenticated: true,
                    username,
                    token_source: provenance.source.map(|source| source.label().to_owned()),
                    ..unauthenticated
                })
            }
            _ => Ok(unauthenticated),
        }
    }

    /// Hugging Face's address and the user's access to it.
    pub(crate) async fn hub_access(&self) -> crate::Result<crate::network::HubAccess> {
        crate::network::HubAccess::new(
            self.hub_base_url(),
            self.auth_header_value().await.as_deref(),
        )
    }

    /// Get the current Bearer header value for authenticated requests.
    pub(super) async fn auth_header_value(&self) -> Option<String> {
        let guard = self.auth_token.read().await;
        guard
            .as_ref()
            .map(|token| format!("Bearer {}", token.expose()))
    }
}

/// Create the cache directory readable by this user only. It holds details
/// and trees learned with the user's token, which can describe private or
/// gated repositories.
fn create_private_cache_dir(cache_dir: &std::path::Path) -> Result<()> {
    std::fs::create_dir_all(cache_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // A volume without POSIX modes, or a directory owned by another
        // account, still caches; it just cannot be made owner-only.
        if let Err(error) =
            std::fs::set_permissions(cache_dir, std::fs::Permissions::from_mode(0o700))
        {
            warn!(
                path = %cache_dir.display(),
                %error,
                "Could not make the Hugging Face cache directory owner-only"
            );
        }
    }
    Ok(())
}

impl Drop for HuggingFaceClient {
    fn drop(&mut self) {
        if self.owns_lifecycle {
            self.download_tasks.request_shutdown();
        }
    }
}

// === WebSource trait implementations ===

impl WebSourceId for HuggingFaceClient {
    fn id(&self) -> &'static str {
        "huggingface"
    }

    fn domains(&self) -> &[&'static str] {
        &["huggingface.co"]
    }
}

impl CacheStrategy for HuggingFaceClient {
    fn default_ttl(&self) -> Duration {
        Duration::from_secs(REPO_CACHE_TTL_SECS)
    }
}

#[async_trait]
impl WebSource for HuggingFaceClient {
    fn has_cache(&self, key: &str) -> bool {
        self.has_stored_tree(key)
    }

    fn is_cache_fresh(&self, key: &str) -> bool {
        // Cached trees do not expire by age; they are reused until the HF
        // cache size bound evicts them.
        self.has_stored_tree(key)
    }

    async fn on_network_restored(&self) {
        debug!("HuggingFace source: network restored");
        // Could trigger cache refresh here if needed
    }

    fn on_circuit_open(&self, domain: &str) {
        warn!("HuggingFace source: circuit breaker opened for {}", domain);
    }
}

#[cfg(test)]
mod tests {
    use super::types::HfSearchResult;
    use super::*;
    use tempfile::TempDir;

    fn setup() -> (TempDir, HuggingFaceClient) {
        let temp_dir = TempDir::new().unwrap();
        let client = HuggingFaceClient::new(temp_dir.path()).unwrap();
        (temp_dir, client)
    }

    fn client_with_memory_store(
        root: &TempDir,
    ) -> (
        HuggingFaceClient,
        std::sync::Arc<crate::secret_store::MemorySecrets>,
    ) {
        let (store, memory) = crate::secret_store::SecretStore::in_memory();
        let credentials = auth::HfCredentials::with_files(
            store,
            root.path().join("config").join("hf_token"),
            root.path().join("hf-cli-token"),
        );
        let client = HuggingFaceClient::new_with_options(
            root.path().join("cache"),
            DOWNLOAD_STALL_TIMEOUT,
            credentials,
        )
        .unwrap();
        (client, memory)
    }

    #[tokio::test]
    async fn a_keychain_unlocked_after_startup_can_save_again() {
        let root = TempDir::new().unwrap();
        let (client, memory) = {
            // Refused at resolution (as a dismissed unlock prompt would be).
            let (store, memory) = crate::secret_store::SecretStore::in_memory();
            memory.set_unreachable(true);
            let credentials = auth::HfCredentials::with_files(
                store,
                root.path().join("hf_token"),
                root.path().join("hf-cli-token"),
            );
            let client = HuggingFaceClient::new_with_options(
                root.path().join("cache"),
                DOWNLOAD_STALL_TIMEOUT,
                credentials,
            )
            .unwrap();
            (client, memory)
        };
        let status = client.get_auth_status().await.unwrap();
        assert!(matches!(
            status.token_store,
            Some(SecretStoreStatus::Unavailable { .. })
        ));

        memory.set_unreachable(false);
        let status = client.get_auth_status().await.unwrap();
        assert_eq!(status.token_store, Some(SecretStoreStatus::Available));
    }

    #[tokio::test]
    async fn a_saved_token_is_used_once_the_keychain_is_unlocked() {
        let root = TempDir::new().unwrap();
        let (store, memory) = crate::secret_store::SecretStore::in_memory();
        memory.put(
            crate::secret_store::SecretKind::HuggingFaceToken,
            "default",
            "hf_saved",
        );
        memory.set_unreachable(true);
        let credentials = auth::HfCredentials::with_files(
            store,
            root.path().join("hf_token"),
            root.path().join("hf-cli-token"),
        );
        let client = HuggingFaceClient::new_with_options(
            root.path().join("cache"),
            DOWNLOAD_STALL_TIMEOUT,
            credentials,
        )
        .unwrap();
        assert!(client.auth_token.read().await.is_none());
        assert!(!client.auth_provenance.read().await.pumas_token_saved());

        memory.set_unreachable(false);
        client.resolve_again_if_refused().await.unwrap();
        assert_eq!(
            client
                .auth_token
                .read()
                .await
                .as_ref()
                .map(|token| token.expose().to_owned())
                .as_deref(),
            Some("hf_saved")
        );
        let provenance = client.auth_provenance.read().await.clone();
        assert!(provenance.pumas_token_saved());
        assert_eq!(provenance.token_store, Some(SecretStoreStatus::Available));
    }

    #[tokio::test]
    async fn a_migration_refused_at_startup_is_retried_on_status() {
        let root = TempDir::new().unwrap();
        let legacy = root.path().join("config").join("hf_token");
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(&legacy, "hf_legacy").unwrap();
        let (store, memory) = crate::secret_store::SecretStore::in_memory();
        // The store of the migration is refused once (a dismissed prompt).
        memory.fail_next(crate::secret_store::MemoryOperation::Store);
        let credentials = auth::HfCredentials::with_files(
            store,
            legacy.clone(),
            root.path().join("hf-cli-token"),
        );
        let client = HuggingFaceClient::new_with_options(
            root.path().join("cache"),
            DOWNLOAD_STALL_TIMEOUT,
            credentials,
        )
        .unwrap();
        assert_eq!(
            client.auth_provenance.read().await.source,
            Some(auth::HfTokenSource::PumasLegacyFile)
        );
        assert!(legacy.exists());

        client.resolve_again_if_refused().await.unwrap();
        let provenance = client.auth_provenance.read().await.clone();
        assert_eq!(provenance.source, Some(auth::HfTokenSource::PumasKeychain));
        assert!(provenance.legacy_token_file.is_none());
        assert!(!legacy.exists());
        assert_eq!(
            memory
                .get(crate::secret_store::SecretKind::HuggingFaceToken, "default")
                .as_deref(),
            Some("hf_legacy")
        );
    }

    #[tokio::test]
    async fn a_refused_keychain_delete_keeps_sign_out_on_offer() {
        let root = TempDir::new().unwrap();
        let legacy = root.path().join("config").join("hf_token");
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(&legacy, "hf_legacy").unwrap();
        let (store, memory) = crate::secret_store::SecretStore::in_memory();
        memory.fail_next(crate::secret_store::MemoryOperation::Store);
        let credentials = auth::HfCredentials::with_files(
            store,
            legacy.clone(),
            root.path().join("hf-cli-token"),
        );
        let client = HuggingFaceClient::new_with_options(
            root.path().join("cache"),
            DOWNLOAD_STALL_TIMEOUT,
            credentials,
        )
        .unwrap();
        memory.fail_next(crate::secret_store::MemoryOperation::Delete);

        assert!(client.clear_auth_token().await.is_err());
        assert!(!legacy.exists());
        // An entry may remain: the status says the keychain refused, which
        // also makes the next status resolve the saved token again.
        assert!(matches!(
            client.auth_provenance.read().await.token_store,
            Some(SecretStoreStatus::Unavailable { .. })
        ));
        assert!(client.auth_provenance.read().await.pumas_token_saved());

        // A status whose resolution the keychain refuses again keeps it so.
        memory.fail_next(crate::secret_store::MemoryOperation::Load);
        assert!(client.get_auth_status().await.unwrap().pumas_token_saved);
        // Once the keychain is read (nothing was saved here), it is cleared.
        assert!(!client.get_auth_status().await.unwrap().pumas_token_saved);
    }

    #[tokio::test]
    async fn a_sign_out_that_reaches_the_keychain_puts_saving_back_on_offer() {
        let root = TempDir::new().unwrap();
        let legacy = root.path().join("config").join("hf_token");
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(&legacy, "hf_legacy").unwrap();
        let (store, memory) = crate::secret_store::SecretStore::in_memory();
        memory.fail_next(crate::secret_store::MemoryOperation::Store);
        let credentials = auth::HfCredentials::with_files(
            store,
            legacy.clone(),
            root.path().join("hf-cli-token"),
        );
        let client = HuggingFaceClient::new_with_options(
            root.path().join("cache"),
            DOWNLOAD_STALL_TIMEOUT,
            credentials,
        )
        .unwrap();
        memory.fail_next(crate::secret_store::MemoryOperation::Delete);
        assert!(client.clear_auth_token().await.is_err());
        assert!(matches!(
            client.auth_provenance.read().await.token_store,
            Some(SecretStoreStatus::Unavailable { .. })
        ));

        client.clear_auth_token().await.unwrap();

        assert_eq!(
            client.auth_provenance.read().await.token_store,
            Some(SecretStoreStatus::Available)
        );
        assert!(!client.auth_provenance.read().await.pumas_token_saved());
    }

    #[tokio::test]
    async fn a_cancelled_sign_out_still_stops_using_the_token() {
        let root = TempDir::new().unwrap();
        let (client, memory) = client_with_memory_store(&root);
        client.set_auth_token("hf_saved").await.unwrap();
        // The caller stops waiting after the first poll; the sign-out, which
        // started then, still completes.
        let cleared = client.clear_auth_token();
        futures::FutureExt::now_or_never(Box::pin(cleared));
        for _ in 0..500 {
            if client.auth_token.read().await.is_none() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(client.auth_token.read().await.is_none());
        assert_eq!(
            memory.get(crate::secret_store::SecretKind::HuggingFaceToken, "default"),
            None
        );
    }

    #[tokio::test]
    async fn concurrent_saves_and_sign_outs_end_consistent() {
        let root = TempDir::new().unwrap();
        let (client, memory) = client_with_memory_store(&root);
        for round in 0..20 {
            let token = format!("hf_round_{round}");
            let (saved, cleared) =
                tokio::join!(client.set_auth_token(&token), client.clear_auth_token());
            saved.unwrap();
            cleared.unwrap();
            let in_use = client
                .auth_token
                .read()
                .await
                .as_ref()
                .map(|token| token.expose().to_owned());
            assert_eq!(
                in_use,
                memory.get(crate::secret_store::SecretKind::HuggingFaceToken, "default")
            );
        }
    }

    #[cfg(feature = "test-support")]
    #[tokio::test]
    async fn fixture_api_timeout_preserves_connect_only_downloads() {
        use futures::FutureExt;
        use std::panic::AssertUnwindSafe;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use tokio::sync::oneshot;

        let root = TempDir::new().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let fixture = super::super::test_support::HfLoopbackFixture::parse(&origin).unwrap();
        let client =
            HuggingFaceClient::new_with_loopback_fixture(root.path().into(), fixture).unwrap();
        let (ready_tx, ready_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        let mut release = Some(release_tx);
        let mut server = tokio::spawn(async move {
            let mut peers = Vec::new();
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    assert!(request.len() < 8192);
                    request.push(stream.read_u8().await.unwrap());
                }
                let request = String::from_utf8(request).unwrap();
                assert!(!request.to_ascii_lowercase().contains("authorization:"));
                let download = request.starts_with("GET /payload ");
                if download {
                    // Headers and first byte arrive; hold the rest of the body.
                    stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nA",
                        )
                        .await
                        .unwrap();
                } else {
                    assert!(request
                        .starts_with("GET /api/models/fixture/model/tree/main?recursive=true "));
                    // Keep the accepted API connection open without any response.
                }
                peers.push((stream, download));
            }
            ready_tx.send(()).unwrap();
            let _ = release_rx.await;
            for (mut stream, download) in peers {
                if download {
                    let _ = stream.write_all(b"B").await;
                }
            }
        });

        // Observe failures after dropping request futures and draining both owners.
        let outcome = AssertUnwindSafe(async {
            assert!(client.auth_token.read().await.is_none());
            let api = client.get_repo_files("fixture/model");
            let url = format!("{origin}/payload");
            let download = async {
                client.download_client.for_request(&url, false).unwrap()
                    .get(&url).send().await.unwrap().bytes().await
            };
            tokio::pin!(api, download);
            tokio::time::timeout(Duration::from_secs(5), async {
                tokio::select! {
                    result = &mut api => panic!("API settled before its held response: {result:?}"),
                    result = &mut download => panic!("Download settled before its held body: {result:?}"),
                    ready = ready_rx => ready.unwrap(),
                }
            }).await.expect("both literal-loopback peers must accept requests");
            // A real 31-second body hold proves absence of the 30-second total
            // download deadline. Do not shorten the fixture API's real deadline.
            let body_release_at = tokio::time::Instant::now() + Duration::from_secs(31);
            let refusal = tokio::time::timeout(Duration::from_secs(45), async {
                tokio::select! {
                    result = &mut api => result,
                    result = &mut download => panic!("Download acquired a total transfer deadline: {result:?}"),
                }
            }).await.expect("stalled fixture API must obey its total request deadline");
            assert!(matches!(refusal, Err(PumasError::Network { .. })), "{refusal:?}");
            tokio::select! {
                result = &mut download => panic!("Download body settled before release: {result:?}"),
                _ = tokio::time::sleep_until(body_release_at) => {},
            }
            release.take().unwrap().send(()).unwrap();
            let bytes = tokio::time::timeout(Duration::from_secs(5), &mut download)
                .await.unwrap().unwrap();
            assert_eq!(bytes.as_ref(), b"AB");
        }).catch_unwind().await;

        if let Some(release) = release.take() {
            let _ = release.send(());
        }
        let source_cleanup = tokio::time::timeout(Duration::from_secs(5), &mut server).await;
        if source_cleanup.is_err() {
            server.abort();
            let _ = server.await;
        }
        let owner_cleanup =
            tokio::time::timeout(Duration::from_secs(5), client.shutdown_downloads()).await;
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
        source_cleanup.expect("loopback peer must drain").unwrap();
        owner_cleanup
            .expect("fixture download owner must drain")
            .unwrap();
    }

    /// The client's download transport carries the injected stall bound: a
    /// body that goes silent fails instead of waiting forever.
    #[tokio::test]
    async fn download_connections_fail_after_the_injected_silence() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let root = TempDir::new().unwrap();
        let client =
            HuggingFaceClient::new_with_download_stall(root.path(), Duration::from_millis(300))
                .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/payload", listener.local_addr().unwrap());
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(stream.read_u8().await.unwrap());
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nA")
                .await
                .unwrap();
            let _ = release_rx.await;
        });
        let transfer = async {
            client
                .download_client
                .for_request(&url, false)
                .unwrap()
                .get(&url)
                .send()
                .await
                .unwrap()
                .bytes()
                .await
        };
        let result = tokio::time::timeout(Duration::from_secs(10), transfer)
            .await
            .expect("a silent download connection must not wait forever");
        assert!(result.is_err(), "{result:?}");
        let _ = release_tx.send(());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn intent_snapshot_does_not_open_store_reconcile_or_publish() {
        let (temp, mut client) = setup();
        client
            .configure_download_destination_root(temp.path())
            .unwrap();
        client.set_persistence(Arc::new(DownloadPersistence::new(temp.path())));
        let store_path = temp.path().join("downloads.json");
        std::fs::write(&store_path, b"deliberately invalid store").unwrap();
        let mut notifications = client.subscribe_download_updates();
        let revision = client
            .download_revision
            .load(std::sync::atomic::Ordering::SeqCst);
        let observed = client.intent_download_snapshot().await;
        assert!(!observed.owner_closed);
        assert!(observed.downloads.is_empty());
        assert_eq!(
            std::fs::read(&store_path).unwrap(),
            b"deliberately invalid store"
        );
        assert!(!temp.path().join(".downloads.lock").exists());
        assert_eq!(
            client
                .download_revision
                .load(std::sync::atomic::Ordering::SeqCst),
            revision
        );
        assert!(matches!(
            notifications.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));
        assert!(client.download_tasks.is_empty());
    }

    #[test]
    fn test_filename_confidence() {
        let (_temp, _client) = setup();

        // Exact match
        assert_eq!(
            HuggingFaceClient::compute_filename_confidence("llama", "llama"),
            1.0
        );

        // Substring match
        let confidence = HuggingFaceClient::compute_filename_confidence("llama", "llama-2-7b");
        assert!(confidence > 0.7);

        // Partial word match
        let confidence =
            HuggingFaceClient::compute_filename_confidence("llama-7b", "llama-2-7b-chat");
        assert!(confidence > 0.3); // Lower threshold for partial matches

        // No match
        let confidence = HuggingFaceClient::compute_filename_confidence("gpt", "llama");
        assert!(confidence < 0.3);
    }

    #[tokio::test]
    async fn test_search_converts_results() {
        // This test verifies the conversion logic without making actual API calls
        let (_temp, _client) = setup();

        let mock_result = HfSearchResult {
            model_id: "TheBloke/Llama-2-7B-GGUF".to_string(),
            tags: vec![
                "gguf".to_string(),
                "Q4_K_M".to_string(),
                "llama".to_string(),
            ],
            pipeline_tag: Some("text-generation".to_string()),
            last_modified: Some("2024-01-01".to_string()),
            downloads: Some(10000),
            siblings: vec![],
            config: None,
            card_data: None,
        };

        let model = HuggingFaceClient::convert_search_result(mock_result);

        assert_eq!(model.repo_id, "TheBloke/Llama-2-7B-GGUF");
        assert_eq!(model.name, "Llama-2-7B-GGUF");
        assert_eq!(model.developer, "TheBloke");
        assert!(model.formats.contains(&"gguf".to_string()));
        assert!(model.quants.contains(&"Q4_K_M".to_string()));
    }
}
