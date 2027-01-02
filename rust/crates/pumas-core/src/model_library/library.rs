//! Core ModelLibrary implementation.
//!
//! The ModelLibrary is the central registry for managing canonical model storage.
//! It handles:
//! - Directory structure management
//! - Metadata persistence (JSON files)
//! - SQLite indexing with FTS5 full-text search
//! - Model enumeration and querying

#[cfg(test)]
mod category_tests;
mod consistency;
mod download_presence;
#[cfg(test)]
pub(crate) use consistency::is_weak_category_source;
#[cfg(test)]
mod consistency_tests;
pub use consistency::{
    ConsistencyBlockCode, ConsistencyRepair, ConsistencyRepairAction, ConsistencyRepairOutcome,
    DownloadWithoutModel, LibraryConsistencyReport, MisfiledModel,
    LIBRARY_CONSISTENCY_CONTRACT_VERSION,
};
mod migration;
mod missing_files;
pub(crate) use missing_files::{has_download_leftovers, has_importable_model_files};
mod projection;
mod publication_observation;
mod retained_publication;
pub use retained_publication::RetainedImportOutcome;
mod volume_moves;
pub(crate) use volume_moves::{
    change_refusal, is_volume_refusal, DownloadedHome, ExpectedFile, FreshDownload,
    PendingVolumeDownload, VolumeDownloadStage, VolumeService,
};
#[cfg(test)]
mod record_durability_tests;
#[cfg(test)]
mod review_tests;

use crate::error::{PumasError, Result};
use crate::index::{
    DependencyProfileRecord, ModelDependencyBindingRecord, ModelIndex,
    ModelPackageFactsCacheRecord, ModelPackageFactsCacheRowState, ModelPackageFactsCacheScope,
    ModelRecord, SearchResult,
};
use crate::metadata::{atomic_read_json, atomic_write_json};
use crate::model_library::artifact_load_target::{
    library_unavailable_response, resolve_artifact_load_target_from_index,
};
use crate::model_library::card_media::is_model_content;
use crate::model_library::download_store::{
    canonical_json_sha256, HfCompletionOutputProof, HfPackageFactsProof,
};
use crate::model_library::external_assets::{
    get_diffusers_bundle_lookup_hints, is_diffusers_bundle, is_external_reference,
    refresh_external_metadata_validation, MODEL_EXECUTION_CONTRACT_VERSION,
};
use crate::model_library::hashing::{verify_blake3, verify_sha256};
use crate::model_library::identifier::{identify_model_type, ModelTypeInfo};
use crate::model_library::importer::detect_dllm_from_config_json;
use crate::model_library::mutation_authority::{
    authority_unavailable, left_claim_reason, owned_mutation_outcome, CustodyRefusal,
    LibraryImportGuard, LibraryMutationAuthority, MutationTargets, ANOTHER_MODELS_FOLDER,
};
use crate::model_library::naming::normalize_name;
use crate::model_library::package_facts::{
    artifact_logical_size_facts, auto_map_sources_from_config, backend_hint_facts,
    companion_artifacts, custom_generate_dependency_manifests, custom_generate_sources,
    diffusers_package_evidence, generation_default_facts, gguf_package_evidence,
    invalid_gguf_package_evidence, merge_string_lists, package_artifact_kind,
    package_class_references, package_component_facts, package_facts_summary,
    transformers_package_evidence, PackageInspectionContext,
};
use crate::model_library::types::{
    HuggingFaceEvidence, ModelMetadata, ModelOverrides, ModelReviewFilter, ModelReviewItem,
    ModelType, SubmitModelReviewResult,
};
use crate::model_library::volumes::look::recorded_file;
use crate::model_library::{
    normalize_architecture_family, normalize_artifact_path_slug, normalize_recommended_backend,
    normalize_review_reasons, normalize_task_signature, push_review_reason,
    resolve_model_type_with_rules, validate_metadata_v2_with_index,
    versioned_architecture_family_from_text, LinkRegistry, ModelTypeResolution,
    SelectedArtifactIdentity, TaskNormalizationStatus,
};
use crate::models::{
    AssetValidationState, CustomCodeFacts, ModelExecutionDescriptor,
    ModelExecutionDescriptorBatchItem, ModelFactFamily, ModelLibraryChangeKind,
    ModelLibraryRefreshScope, ModelPackageFactsSummaryBatchItem, ModelPackageFactsSummaryResult,
    ModelPackageFactsSummarySnapshot, ModelPackageFactsSummaryStatus, ModelRefMigrationDiagnostic,
    PackageArtifactKind, PumasArtifactLoadTargetResolutionMode, PumasModelRef,
    ResolveModelArtifactLoadTargetRequest, ResolveModelArtifactLoadTargetResponse,
    ResolvedArtifactFacts, ResolvedModelPackageFacts, ResolvedModelPackageFactsSummary,
    StorageKind, TaskEvidence, PACKAGE_FACTS_CONTRACT_VERSION,
};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::io::{BufReader, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::sync::{Arc, Mutex as StdMutex};
use tokio::sync::broadcast;
use tokio::sync::{Mutex, RwLock};
use walkdir::WalkDir;

use migration::{
    MigrationCheckpointState, MigrationReportIndex, MigrationReportIndexEntry,
    PackageFactsCacheMigrationCheckpointState,
};
pub use migration::{
    MigrationDryRunItem, MigrationDryRunReport, MigrationExecutionItem, MigrationExecutionReport,
    MigrationPlannedMove, MigrationReportArtifact, PackageFactsCacheMigrationDryRunItem,
    PackageFactsCacheMigrationDryRunReport, PackageFactsCacheMigrationExecutionItem,
    PackageFactsCacheMigrationExecutionReport, PackageFactsCacheMigrationPlannedWork,
    PackageFactsCacheMigrationValidationReport,
};
pub use projection::MetadataProjectionCleanupExecutionReport;
use projection::{
    canonicalize_display_path, cleanup_metadata_projection_record,
    metadata_projection_cleanup_dry_run_report, metadata_to_record, payload_filesystem_is_newer,
    project_display_fields_for_record,
};
pub use projection::{MetadataProjectionCleanupDryRunItem, MetadataProjectionCleanupDryRunReport};

pub struct ModelLibraryUpdateSubscriber {
    handshake: crate::models::ModelLibraryUpdateSubscription,
    buffered_events: VecDeque<crate::models::ModelLibraryUpdateEvent>,
    receiver: broadcast::Receiver<crate::models::ModelLibraryUpdateEvent>,
}

impl ModelLibraryUpdateSubscriber {
    pub fn handshake(&self) -> &crate::models::ModelLibraryUpdateSubscription {
        &self.handshake
    }

    pub fn into_handshake(self) -> crate::models::ModelLibraryUpdateSubscription {
        self.handshake
    }

    pub async fn next_event(&mut self) -> Result<crate::models::ModelLibraryUpdateEvent> {
        if let Some(event) = self.buffered_events.pop_front() {
            return Ok(event);
        }

        self.receiver
            .recv()
            .await
            .map_err(|err| PumasError::Other(format!("model-library update stream closed: {err}")))
    }
}

fn parse_model_card_json(model_card_json: Option<&str>) -> Option<HashMap<String, Value>> {
    let raw = model_card_json?.trim();
    if raw.is_empty() {
        return None;
    }

    match serde_json::from_str::<HashMap<String, Value>>(raw) {
        Ok(card) if !card.is_empty() => Some(card),
        Ok(_) => None,
        Err(err) => {
            tracing::warn!("Failed to parse HuggingFace model card JSON: {}", err);
            None
        }
    }
}

use super::MODEL_FILE_EXTENSIONS as MODEL_EXTENSIONS;

/// Filename for model metadata in each model directory.
const METADATA_FILENAME: &str = "metadata.json";
/// Filename for user overrides in each model directory.
const OVERRIDES_FILENAME: &str = "overrides.json";
/// SQLite database filename.
const DB_FILENAME: &str = "models.db";
/// Checkpoint file used by metadata v2 migration runner.
const MIGRATION_CHECKPOINT_FILENAME: &str = ".metadata_v2_migration_checkpoint.json";
/// Checkpoint file used by package-facts cache migration runner.
const PACKAGE_FACTS_CACHE_MIGRATION_CHECKPOINT_FILENAME: &str =
    ".package_facts_cache_migration_checkpoint.json";
/// Directory for migration report artifacts.
const MIGRATION_REPORTS_DIR: &str = "migration-reports";
/// Index file for generated migration report artifacts.
const MIGRATION_REPORT_INDEX_FILENAME: &str = "index.json";
/// Indexed metadata key indicating duplicate artifact records within one repo_id.
const INTEGRITY_ISSUE_DUPLICATE_REPO_ID: &str = "integrity_issue_duplicate_repo_id";
/// Indexed metadata key indicating how many paths contain the same repository artifact.
const INTEGRITY_ISSUE_DUPLICATE_REPO_ID_COUNT: &str = "integrity_issue_duplicate_repo_id_count";
/// Indexed metadata key listing alternate paths for the same repository artifact.
const INTEGRITY_ISSUE_DUPLICATE_REPO_ID_OTHERS: &str = "integrity_issue_duplicate_repo_id_others";
const MODEL_LIBRARY_REFRESH_EVENT_MODEL_ID: &str = "__library__/model-library-refresh";
const PRIMARY_FORMAT_METADATA_KEY: &str = "primary_format";
const QUANTIZATION_METADATA_KEY: &str = "quantization";
const KITTENTTS_PROFILE_ID: &str = "kittentts-runtime";
const KITTENTTS_PROFILE_VERSION: i64 = 1;
const KITTENTTS_BACKEND_KEY: &str = "onnx-runtime";
const SD_TURBO_PROFILE_ID: &str = "sd-turbo-diffusers-runtime";
const SD_TURBO_PROFILE_VERSION: i64 = 1;
const SD_TURBO_BACKEND_KEY: &str = "diffusers";
const SD_TURBO_BASE_MODEL_ID: &str = "stabilityai/sd-turbo";
const SD_TURBO_DIFFUSERS_VERSION: &str = "0.32.0";

type MetadataWriteNotifier = Arc<dyn Fn(PathBuf) + Send + Sync>;
/// Told `(old_model_id, new_model_id)` after the library relocates a model, so
/// owners of records that name it (completed downloads) follow it.
pub type ModelRelocationNotifier =
    Arc<dyn Fn(String, String) -> futures::future::BoxFuture<'static, ()> + Send + Sync>;
/// Told the id of each model that an import or a download just added.
pub(crate) type ModelImportedNotifier = Arc<dyn Fn(&str) + Send + Sync>;
#[cfg(feature = "test-support")]
type BlockingEffectObserver = Arc<dyn Fn(&'static str) + Send + Sync>;
#[cfg(test)]
type ImportReadHook = Arc<dyn Fn(&'static str) + Send + Sync>;
#[cfg(test)]
type HfCompletionValidationHook = Arc<dyn Fn() + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CustomRuntimeKind {
    Kittentts,
    SdTurboDiffusers,
}

#[derive(Debug, Clone)]
pub(crate) struct CustomRuntimeProjection {
    kind: CustomRuntimeKind,
    binding_id: String,
    metadata_changed: bool,
}

/// Where a reclassified model is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReclassifyPlacement {
    /// The storage bucket (first ID segment) stays; only a family change
    /// moves the model. Ordinary re-detection (reconcile, `reclassify_model`).
    KeepBucket,
    /// The storage bucket follows the recorded category, so placement and
    /// record agree. The consistency repair, which a person runs explicitly.
    FollowCategory,
}

/// What a reclassification would change, decided before anything changes.
#[derive(Debug, Clone)]
pub(crate) struct ReclassificationPlan {
    pub(crate) model_id: String,
    pub(crate) model_dir: PathBuf,
    pub(crate) original_metadata: ModelMetadata,
    pub(crate) metadata: ModelMetadata,
    pub(crate) current_type: String,
    pub(crate) new_type: String,
    pub(crate) new_family: String,
    pub(crate) action: ReclassificationAction,
}

#[derive(Debug, Clone)]
pub(crate) enum ReclassificationAction {
    /// Rewrite the model's metadata in place. `result` is the ID reported
    /// when the identity fields changed without moving the directory.
    WriteMetadata { result: Option<String> },
    /// Move the model to a new identity.
    Relocate {
        new_model_id: String,
        new_dir: PathBuf,
    },
}

/// The core model library registry.
///
/// Manages a canonical storage location for AI models with:
/// - Organized directory structure: {model_type}/{family}/{cleaned_name}/
/// - JSON metadata files per model
/// - SQLite FTS5 index for fast search
/// - Thread-safe operations
#[derive(Clone)]
pub struct ModelLibrary {
    store_lifetime: crate::platform::store_lifetime::StoreLifetime,
    /// Root directory of the library
    library_root: PathBuf,
    /// Display spelling of the canonical root, captured before snapshot reads.
    library_display_root: PathBuf,
    /// SQLite model index with FTS5
    index: ModelIndex,
    /// Link registry for tracking symlinks
    link_registry: Arc<RwLock<LinkRegistry>>,
    /// Write lock for metadata operations (exclusive access only)
    write_lock: Arc<Mutex<()>>,
    /// Per-model locks for package-facts cache read/regenerate/write cycles.
    package_facts_locks: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
    /// Optional callback used by primaries to suppress watcher feedback from
    /// Pumas-owned metadata projection writes.
    metadata_write_notifier: Arc<StdMutex<Option<MetadataWriteNotifier>>>,
    /// Optional callback the composition owner installs to follow relocations.
    relocation_notifier: Arc<StdMutex<Option<ModelRelocationNotifier>>>,
    imported_notifier: Arc<StdMutex<Option<ModelImportedNotifier>>>,
    /// Installed once by the composition owner. Standalone libraries remain
    /// read-only for destructive operations until trusted authority is supplied.
    mutation_authority: Arc<OnceLock<LibraryMutationAuthority>>,
    /// Present only on the private clone used by one admitted importer effect.
    import_guard: Option<Arc<LibraryImportGuard>>,
    /// Registered volumes and moves of model payloads between them.
    volumes: Arc<VolumeService>,
    #[cfg(feature = "test-support")]
    blocking_effect_observer: Arc<StdMutex<Option<BlockingEffectObserver>>>,
    #[cfg(test)]
    hf_completion_validation_hook: Arc<StdMutex<Option<HfCompletionValidationHook>>>,
    /// Called with the name of each step of an import that only reads.
    #[cfg(test)]
    pub(crate) import_read_hook: Arc<StdMutex<Option<ImportReadHook>>>,
}

impl ModelLibrary {
    /// Create a new ModelLibrary instance.
    ///
    /// Automatically rebuilds the index from existing metadata files on disk.
    ///
    /// # Arguments
    ///
    /// * `library_root` - Root directory for the model library
    pub async fn new(library_root: impl Into<PathBuf>) -> Result<Self> {
        Self::new_with_store_lifetime(library_root, Default::default()).await
    }

    pub(crate) async fn new_with_store_lifetime(
        library_root: impl Into<PathBuf>,
        store_lifetime: crate::platform::store_lifetime::StoreLifetime,
    ) -> Result<Self> {
        Self::open(library_root.into(), None, store_lifetime).await
    }

    /// Open the library on `volume` without the library it belongs to (ADR
    /// 0019 §4). What belongs to this computer goes to `on_this_computer`.
    pub(crate) async fn open_volume_alone(
        volume: super::volumes::alone::AloneVolume,
        on_this_computer: PathBuf,
        store_lifetime: crate::platform::store_lifetime::StoreLifetime,
    ) -> Result<Self> {
        Self::open(
            volume.library(),
            Some((volume, on_this_computer)),
            store_lifetime,
        )
        .await
    }

    async fn open(
        library_root: PathBuf,
        alone: Option<(super::volumes::alone::AloneVolume, PathBuf)>,
        store_lifetime: crate::platform::store_lifetime::StoreLifetime,
    ) -> Result<Self> {
        let effect_lifetime = store_lifetime.clone();
        let link_folder = alone.as_ref().map(|(_, folder)| folder.clone());
        let (library_root, library_display_root, index, link_registry) = store_lifetime
            .spawn_blocking(move || {
                match &link_folder {
                    Some(folder) => std::fs::create_dir_all(folder)?,
                    None => std::fs::create_dir_all(&library_root)?,
                }
                let library_root = library_root.canonicalize()?;
                if link_folder.is_none()
                    && crate::index::is_volume_index(&library_root.join(DB_FILENAME))
                {
                    return Err(PumasError::Validation {
                        field: "library_volumes".into(),
                        message: format!(
                            "{} is one volume of a library. Pumas opens it by itself only after \
                             checking the drive",
                            library_root.display()
                        ),
                    });
                }
                let library_display_root =
                    PathBuf::from(crate::platform::platform_display_path(&library_root));
                let db_path = library_root.join(DB_FILENAME);
                // Links into apps are this computer's.
                let registry_path = link_folder
                    .as_deref()
                    .unwrap_or(&library_root)
                    .join("link_registry.json");
                let index = ModelIndex::new_with_store_lifetime(&db_path, effect_lifetime.clone())?;
                if link_folder.is_some() {
                    index.forget_what_is_not_a_volumes()?;
                }
                let link_registry =
                    LinkRegistry::new_with_store_lifetime(registry_path, effect_lifetime);
                Ok::<_, PumasError>((library_root, library_display_root, index, link_registry))
            })
            .await
            .map_err(|err| {
                PumasError::Other(format!(
                    "Failed to join model library startup initialization task: {}",
                    err
                ))
            })??;

        link_registry.load().await?;

        let volumes = Arc::new(match alone {
            None => VolumeService::new(&library_root),
            Some((volume, folder)) => VolumeService::for_alone(volume, &folder),
        });
        index.install_home_volumes(volumes.clone());
        let library = Self {
            store_lifetime,
            library_root,
            library_display_root,
            index,
            link_registry: Arc::new(RwLock::new(link_registry)),
            write_lock: Arc::new(Mutex::new(())),
            package_facts_locks: Arc::new(Mutex::new(HashMap::new())),
            metadata_write_notifier: Arc::new(StdMutex::new(None)),
            relocation_notifier: Arc::new(StdMutex::new(None)),
            imported_notifier: Arc::default(),
            mutation_authority: Arc::new(OnceLock::new()),
            import_guard: None,
            volumes,
            #[cfg(feature = "test-support")]
            blocking_effect_observer: Arc::new(StdMutex::new(None)),
            #[cfg(test)]
            hf_completion_validation_hook: Arc::new(StdMutex::new(None)),
            #[cfg(test)]
            import_read_hook: Arc::new(StdMutex::new(None)),
        };

        // Rebuild index from existing metadata files on disk
        // This ensures models are available immediately on startup
        if let Err(e) = library.rebuild_index().await {
            tracing::warn!("Failed to rebuild model index on startup: {}", e);
        }

        Ok(library)
    }

    /// Get the library root directory.
    pub fn library_root(&self) -> &Path {
        &self.library_root
    }

    /// Get the database path.
    pub fn db_path(&self) -> PathBuf {
        self.library_root.join(DB_FILENAME)
    }

    /// Get a reference to the link registry.
    pub fn link_registry(&self) -> &Arc<RwLock<LinkRegistry>> {
        &self.link_registry
    }

    /// Register the callback told about every model this library relocates.
    pub fn set_model_relocation_notifier(&self, notifier: Option<ModelRelocationNotifier>) {
        let mut slot = match self.relocation_notifier.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        *slot = notifier;
    }

    pub(crate) fn set_model_imported_notifier(&self, notifier: ModelImportedNotifier) {
        *self
            .imported_notifier
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(notifier);
    }

    /// Tell the installed owner that a person's import or download added
    /// `model_id`. Models found in the library by a scan are not reported.
    pub(crate) fn notify_model_imported(&self, model_id: &str) {
        let notifier = self
            .imported_notifier
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(notifier) = notifier {
            notifier(model_id);
        }
    }

    /// Tell the installed owner that `old_model_id` now lives at `new_model_id`.
    pub(crate) async fn notify_model_relocated(&self, old_model_id: &str, new_model_id: &str) {
        let notifier = match self.relocation_notifier.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        };
        if let Some(notifier) = notifier {
            notifier(old_model_id.to_string(), new_model_id.to_string()).await;
        }
    }

    /// Register a callback for Pumas-owned metadata writes.
    pub fn set_metadata_write_notifier(&self, notifier: Option<MetadataWriteNotifier>) {
        let mut slot = match self.metadata_write_notifier.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        *slot = notifier;
    }

    /// Get a reference to the model index.
    pub fn index(&self) -> &ModelIndex {
        &self.index
    }

    pub(crate) fn install_mutation_authority(
        &self,
        tasks: crate::api::RuntimeTasks,
        root: crate::model_library::DownloadDestinationRoot,
        downloads: Arc<crate::model_library::DownloadPersistence>,
    ) -> Result<()> {
        let authority = LibraryMutationAuthority::new(&self.library_root, tasks, root, downloads)?;
        self.mutation_authority
            .set(authority)
            .map_err(|_| authority_unavailable("mutation authority was already configured"))
    }

    pub(crate) fn mutation_authority(&self) -> Result<LibraryMutationAuthority> {
        self.mutation_authority
            .get()
            .cloned()
            .ok_or_else(|| authority_unavailable("trusted composition was not installed"))
    }

    pub(crate) fn with_import_guard(&self, guard: Arc<LibraryImportGuard>) -> Self {
        let mut library = self.clone();
        library.import_guard = Some(guard);
        library
    }

    pub(crate) async fn issue_managed_hf_completion_receipt(
        &self,
        model_id: &str,
        require_package_facts: bool,
    ) -> Result<()> {
        let Some(guard) = self.import_guard.as_ref() else {
            return Ok(());
        };
        if !guard.has_managed_final_import_proof() {
            return Ok(());
        }
        guard
            .publish_hf_completion_receipt(self, model_id, require_package_facts)
            .await?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn set_hf_completion_validation_hook(
        &self,
        hook: Option<HfCompletionValidationHook>,
    ) {
        *self.hf_completion_validation_hook.lock().unwrap() = hook;
    }

    pub(crate) async fn validate_hf_completion_receipt(
        &self,
        model_dir: &Path,
        receipt: &crate::model_library::download_store::HfCompletionReceipt,
        record: &crate::acquisition::AcquisitionRecord,
        grant: Arc<crate::model_library::RootExecutionGrant>,
    ) -> Result<()> {
        let authority = self.mutation_authority()?;
        receipt.validate_for_record(record)?;
        let model_dir = model_dir.to_path_buf();
        let receipt = receipt.clone();
        let require_package_facts = receipt.outputs.package_facts.is_some();
        let model_id = receipt.model_id.clone();
        let expected_outputs = receipt.outputs.clone();
        let validation_grant = grant.clone();
        let destination = self
            .run_import_blocking("validate HF completion destination", move || {
                authority.validate_hf_completion_destination(
                    &model_dir,
                    &receipt,
                    validation_grant.as_ref(),
                )
            })
            .await??;
        #[cfg(test)]
        {
            let hook = self.hf_completion_validation_hook.lock().unwrap().clone();
            if let Some(hook) = hook {
                // This hook owns no grant: it proves the surrounding async
                // protocol retains custody after the held-read worker returns.
                self.run_import_blocking("pause HF receipt validation boundary", move || hook())
                    .await?;
            }
        }
        let outputs = self
            .hf_completion_output_proof(
                &destination,
                &model_id,
                require_package_facts,
                grant.clone(),
            )
            .await?;
        // Keep the caller's root custody through every output observation;
        // the destination capability alone does not own execution exclusion.
        drop(grant);
        if outputs != expected_outputs {
            return Err(PumasError::Validation {
                field: "downloads.hf_completion_receipts".into(),
                message: "Current model outputs do not match the issued completion proof".into(),
            });
        }
        Ok(())
    }

    /// Revalidate both current model outputs and the exact receipt before
    /// committing acquisition adoption and queue release through one store
    /// transaction. Callers cannot bypass output proof validation at the
    /// persistence settlement boundary.
    pub(crate) async fn settle_hf_completion_receipt(
        &self,
        model_dir: &Path,
        record: &crate::acquisition::AcquisitionRecord,
        receipt: &crate::model_library::download_store::HfCompletionReceipt,
        grant: Arc<crate::model_library::RootExecutionGrant>,
    ) -> Result<bool> {
        self.validate_hf_completion_receipt(model_dir, receipt, record, grant.clone())
            .await?;
        let persistence = self.mutation_authority()?.downloads();
        let record = record.clone();
        let receipt = receipt.clone();
        self.run_import_blocking("settle validated HF completion receipt", move || {
            let _grant = grant;
            persistence.settle_hf_completion(&record, &receipt)
        })
        .await?
    }

    /// Observe the actual blocking leaf in isolated lifecycle tests. Absent
    /// from normal builds; the observer supplies no mutation or owner authority.
    #[cfg(feature = "test-support")]
    pub fn set_blocking_effect_observer_for_test(
        &self,
        observer: Option<Arc<dyn Fn(&'static str) + Send + Sync>>,
    ) {
        *self
            .blocking_effect_observer
            .lock()
            .expect("blocking effect observer poisoned") = observer;
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn observe_blocking_read_for_test(&self, operation: &'static str) {
        let observer = self
            .blocking_effect_observer
            .lock()
            .expect("blocking effect observer poisoned")
            .clone();
        if let Some(observer) = observer {
            observer(operation);
        }
    }

    pub(crate) async fn remove_link_file(&self, target: &Path) -> Result<()> {
        let target = target.to_path_buf();
        self.run_import_blocking("remove model link", move || {
            std::fs::remove_file(&target).map_err(|error| PumasError::io_with_path(error, &target))
        })
        .await?
    }

    pub(crate) async fn run_import_blocking<T: Send + 'static>(
        &self,
        operation: &'static str,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T> {
        #[cfg(feature = "test-support")]
        let work = {
            let observer = self
                .blocking_effect_observer
                .lock()
                .expect("blocking effect observer poisoned")
                .clone();
            move || {
                if let Some(observer) = observer {
                    observer(operation);
                }
                work()
            }
        };
        let work = self.store_lifetime.retain_for_effect(work);
        if let Some(guard) = &self.import_guard {
            return guard.run_blocking(operation, work).await;
        }
        tokio::task::spawn_blocking(work)
            .await
            .map_err(|error| PumasError::Other(format!("Library blocking effect failed: {error}")))
    }

    /// Like [`Self::run_import_blocking`], for work that only reads. Files can
    /// be anything, and a panic over them changed nothing: it fails the read,
    /// and the import decides whether something is half done.
    pub(crate) async fn run_import_read<T: Send + 'static>(
        &self,
        operation: &'static str,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T> {
        #[cfg(test)]
        let work = {
            let hook = self.import_read_hook.lock().unwrap().clone();
            move || {
                if let Some(hook) = hook {
                    hook(operation);
                }
                work()
            }
        };
        let work = move || {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).map_err(|panic| {
                PumasError::Other(format!(
                    "Import step `{operation}` panicked: {}",
                    crate::api::panic_message(panic)
                ))
            })
        };
        self.run_import_blocking(operation, work).await?
    }

    async fn validate_import_effect_async(&self, model_dir: &Path) -> Result<()> {
        if self.import_guard.is_none() {
            return Ok(());
        }
        let library = self.clone();
        let path = model_dir.to_path_buf();
        self.run_import_blocking("validate import binding", move || {
            library.validate_import_effect(&path)
        })
        .await?
    }

    fn validate_import_effect(&self, model_dir: &Path) -> Result<()> {
        if let Some(guard) = &self.import_guard {
            guard.validate(model_dir)?;
        }
        Ok(())
    }

    /// Return the canonical SQLite-backed model count.
    pub fn model_count(&self) -> Result<usize> {
        self.index.count()
    }

    // ========================================
    // Directory Structure
    // ========================================

    /// Build the canonical path for a model.
    ///
    /// Structure: library_root/{model_type}/{family}/{cleaned_name}/
    ///
    /// # Arguments
    ///
    /// * `model_type` - Type of model (llm, diffusion)
    /// * `family` - Model family/architecture
    /// * `cleaned_name` - Normalized model name
    pub fn build_model_path(&self, model_type: &str, family: &str, cleaned_name: &str) -> PathBuf {
        let type_normalized = normalize_name(model_type);
        let family_normalized = normalize_name(family);
        let name_normalized = normalize_name(cleaned_name);

        self.library_root
            .join(&type_normalized)
            .join(&family_normalized)
            .join(&name_normalized)
    }

    /// Build the canonical path for a selected repository artifact.
    ///
    /// Structure: library_root/{model_type}/{family}/{artifact_slug}/
    pub fn build_artifact_model_path(
        &self,
        model_type: &str,
        family: &str,
        artifact_id: &str,
    ) -> PathBuf {
        self.library_root
            .join(normalize_name(model_type))
            .join(normalize_name(family))
            .join(normalize_artifact_path_slug(artifact_id))
    }

    /// Build the canonical model id for a selected repository artifact.
    pub fn build_artifact_model_id(
        &self,
        model_type: &str,
        family: &str,
        artifact_id: &str,
    ) -> String {
        format!(
            "{}/{}/{}",
            normalize_name(model_type),
            normalize_name(family),
            normalize_artifact_path_slug(artifact_id)
        )
    }

    /// Return the destination for a selected artifact download, moving an
    /// earlier unknown partial entry into the resolved artifact path when safe.
    pub fn prepare_artifact_download_destination(
        &self,
        model_type: &str,
        family: &str,
        artifact_id: &str,
    ) -> Result<PathBuf> {
        let target_dir = self.build_artifact_model_path(model_type, family, artifact_id);
        if target_dir.exists() || normalize_name(model_type) == "unknown" {
            return Ok(target_dir);
        }

        let artifact_key = artifact_id.trim().to_lowercase();
        if artifact_key.is_empty() {
            return Ok(target_dir);
        }

        let authority = self.mutation_authority()?;
        let grant = Arc::new(authority.root().try_acquire_execution_grant()?);
        self.prepare_artifact_download_destination_under_grant(
            model_type,
            family,
            artifact_id,
            grant,
        )
    }

    pub(crate) fn prepare_artifact_download_destination_under_grant(
        &self,
        model_type: &str,
        family: &str,
        artifact_id: &str,
        grant: Arc<crate::model_library::RootExecutionGrant>,
    ) -> Result<PathBuf> {
        let target_dir = self.build_artifact_model_path(model_type, family, artifact_id);
        if target_dir.exists() || normalize_name(model_type) == "unknown" {
            return Ok(target_dir);
        }
        let artifact_key = artifact_id.trim().to_lowercase();
        if artifact_key.is_empty() {
            return Ok(target_dir);
        }
        let authority = self.mutation_authority()?;
        grant.validate_root(authority.root())?;

        let model_dirs: Vec<PathBuf> = self.model_dirs().collect();
        for source_dir in model_dirs {
            if source_dir == target_dir {
                continue;
            }
            let source_candidate = authority.root().resolve(&source_dir)?;
            let Some(mut metadata) = source_candidate.read_model_metadata()? else {
                continue;
            };
            if metadata
                .selected_artifact_id
                .as_deref()
                .map(str::trim)
                .map(str::to_lowercase)
                .as_deref()
                != Some(artifact_key.as_str())
            {
                continue;
            }
            if metadata.match_source.as_deref() != Some("download_partial") {
                continue;
            }
            let Some(source_model_id) = self.get_model_id(&source_dir) else {
                continue;
            };
            if source_model_id.split('/').next() != Some("unknown") {
                continue;
            }

            let target_model_id = self.build_artifact_model_id(model_type, family, artifact_id);
            self.require_finalized_import_edit(&source_dir, Some(&metadata))?;
            let expected_publication = if metadata.import_publication.is_some() {
                self.index.get(&source_model_id)?
            } else {
                None
            };
            let original_metadata = metadata.clone();
            let mut mutation = authority.acquire_under_grant(
                &self.index,
                &[
                    (source_model_id.clone(), source_dir.clone()),
                    (target_model_id.clone(), target_dir.clone()),
                ],
                grant,
            )?;
            if target_dir.exists() || !source_dir.exists() {
                mutation.finish_unstarted()?;
                return Err(PumasError::Validation {
                    field: "model_library.mutation".into(),
                    message: "Artifact relocation preconditions changed while acquiring custody"
                        .into(),
                });
            }
            let source_destination = authority.root().resolve(&source_dir)?;
            let target_destination = authority.root().resolve(&target_dir)?;
            let held_metadata = match source_destination.read_model_metadata() {
                Ok(metadata) => metadata,
                Err(error) => {
                    mutation.finish_unstarted()?;
                    return Err(error);
                }
            };
            let Some(held_metadata) = held_metadata else {
                mutation.finish_unstarted()?;
                return Err(PumasError::Validation {
                    field: "model_library.mutation".into(),
                    message: "Artifact relocation source metadata disappeared".into(),
                });
            };
            let metadata_matches = match (
                serde_json::to_value(held_metadata),
                serde_json::to_value(original_metadata),
            ) {
                (Ok(held), Ok(original)) => held == original,
                (Err(error), _) | (_, Err(error)) => {
                    mutation.finish_unstarted()?;
                    return Err(error.into());
                }
            };
            if !metadata_matches {
                mutation.finish_unstarted()?;
                return Err(PumasError::Validation {
                    field: "model_library.mutation".into(),
                    message: "Artifact relocation source changed after preflight".into(),
                });
            }
            // A missing model at the target is the one this download brings
            // back, unless both hold something a person recorded.
            let resumes_missing = expected_publication.is_none()
                && self
                    .index
                    .get(&target_model_id)?
                    .is_some_and(|record| record.files_missing())
                && !self.index.holds_person_records(&source_model_id)?;
            if !resumes_missing && !self.identity_is_free(&target_model_id)? {
                mutation.finish_unstarted()?;
                return Err(stale_target_row(&target_model_id));
            }
            mutation.mark_started();
            self.index.delete(if resumes_missing {
                &source_model_id
            } else {
                &target_model_id
            })?;
            source_destination.rename_model_directory_noreplace(&target_destination)?;
            metadata.model_id = Some(target_model_id.clone());
            metadata.model_type = Some(normalize_name(model_type));
            metadata.family = Some(normalize_name(family));
            metadata.architecture_family = Some(normalize_name(family));
            metadata.cleaned_name = Some(normalize_artifact_path_slug(artifact_id));
            metadata.updated_date = Some(chrono::Utc::now().to_rfc3339());
            self.normalize_owned_move_metadata(&source_dir, &target_destination, &mut metadata)?;
            self.notify_metadata_projection_write(&target_dir.join(METADATA_FILENAME));
            target_destination.write_model_metadata(&metadata)?;

            let record = metadata_to_record(&target_model_id, &target_dir, &metadata);
            if let Some(expected) = expected_publication {
                self.project_owned_import_move(&expected, &target_destination, &metadata)?;
            } else if self.index.get(&source_model_id)?.is_some() {
                let _ = self
                    .index
                    .replace_model_id_preserving_references(&source_model_id, &record)?;
            } else {
                let _ = self.index.upsert(&record)?;
            }
            mutation.finish_success()?;
            return Ok(target_dir);
        }

        Ok(target_dir)
    }

    /// Iterate over all model directories in the library.
    ///
    /// Yields paths to model directories (directories containing metadata.json).
    /// Recursively searches all depths to match Python backend behavior.
    pub fn model_dirs(&self) -> impl Iterator<Item = PathBuf> + '_ {
        let mut seen = HashSet::new();
        WalkDir::new(&self.library_root)
            .min_depth(1)
            .into_iter()
            .filter_entry(|entry| {
                // What the library keeps about its volumes holds details of
                // models that are not in it.
                !entry.file_type().is_dir()
                    || !(entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with(super::importer::TEMP_IMPORT_PREFIX)
                        || entry.depth() == 1
                            && entry.file_name() == super::volumes::LIBRARY_STATE_DIR)
            })
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_type().is_file()
                    && (e.file_name() == METADATA_FILENAME
                        || e.file_name() == super::importer::publication::RECEIPT_FILENAME)
            })
            .map(|e| e.path().parent().unwrap().to_path_buf())
            .filter(move |path| seen.insert(path.clone()))
    }

    /// Get the relative path from library root for a model directory.
    pub fn get_relative_path(&self, model_dir: &Path) -> Option<PathBuf> {
        let normalized_model_dir = model_dir
            .canonicalize()
            .unwrap_or_else(|_| model_dir.to_path_buf());
        normalized_model_dir
            .strip_prefix(&self.library_root)
            .ok()
            .map(|p| p.to_path_buf())
    }

    /// Get the model ID from a model directory path.
    ///
    /// The model ID is the relative path from the library root.
    pub fn get_model_id(&self, model_dir: &Path) -> Option<String> {
        self.get_relative_path(model_dir).map(|path| {
            path.components()
                .map(|component| component.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/")
        })
    }

    // ========================================
    // Metadata Operations
    // ========================================

    /// Load metadata from a model directory.
    ///
    /// # Arguments
    ///
    /// * `model_dir` - Path to the model directory
    pub fn load_metadata(&self, model_dir: &Path) -> Result<Option<ModelMetadata>> {
        let path = model_dir.join(METADATA_FILENAME);
        let indexed_claim = self
            .get_model_id(model_dir)
            .map(|id| self.index.get(&id))
            .transpose()?
            .flatten()
            .is_some_and(|record| {
                record
                    .metadata
                    .get("import_publication")
                    .is_some_and(|value| !value.is_null())
            });
        let claimed = indexed_claim || self.import_receipt_claimed(model_dir)?;
        let read = if let Some(guard) = &self.import_guard {
            guard.read_metadata(model_dir)
        } else if claimed {
            self.read_import_metadata(model_dir)
        } else {
            atomic_read_json::<ModelMetadata>(&path)
        };
        let mut metadata = match read {
            Ok(metadata) => metadata,
            Err(_) if claimed => Some(ModelMetadata::default()),
            Err(error) => return Err(error),
        };
        if claimed && metadata.is_none() {
            metadata = Some(ModelMetadata::default());
        }
        if let (Some(metadata), Some(_), Some(id)) = (
            &mut metadata,
            self.volumes.alone(),
            self.get_model_id(model_dir),
        ) {
            // The file may come from another computer, or from anyone.
            for path in [&mut metadata.source_path, &mut metadata.entry_path] {
                *path = path
                    .take()
                    .and_then(|path| crate::index::located_path(&id, &path, &self.library_root));
            }
        }
        if let Some(metadata) = &mut metadata {
            self.observe_import_readiness(model_dir, metadata)?;
        }
        Ok(metadata)
    }

    fn import_receipt_claimed(&self, model_dir: &Path) -> Result<bool> {
        match &self.import_guard {
            Some(guard) => Ok(guard
                .held_destination(model_dir)?
                .import_receipt_claimed()?),
            None => Ok(super::importer::publication::receipt_path_claimed(
                model_dir,
            )),
        }
    }

    fn read_import_metadata(&self, model_dir: &Path) -> Result<Option<ModelMetadata>> {
        match &self.import_guard {
            Some(guard) => super::importer::publication::read_held_canonical_import_metadata(
                guard.held_destination(model_dir)?,
            ),
            None => super::importer::publication::read_canonical_import_metadata(
                &self.library_root,
                model_dir,
            ),
        }
    }

    fn import_receipt_matches(
        &self,
        model_dir: &Path,
        metadata: &ModelMetadata,
        verify_payload: bool,
    ) -> Result<bool> {
        match &self.import_guard {
            Some(guard) => super::importer::publication::held_confirmed_receipt_matches(
                guard.held_destination(model_dir)?,
                metadata,
                verify_payload,
            ),
            None => super::importer::publication::confirmed_receipt_matches(
                &self.library_root,
                model_dir,
                metadata,
                verify_payload,
            ),
        }
    }

    fn observe_import_readiness(
        &self,
        model_dir: &Path,
        metadata: &mut ModelMetadata,
    ) -> Result<()> {
        self.observe_import_readiness_with_io_policy(model_dir, metadata, false)
    }

    fn observe_import_readiness_with_io_policy(
        &self,
        model_dir: &Path,
        metadata: &mut ModelMetadata,
        preserve_io_errors: bool,
    ) -> Result<()> {
        let record = self
            .get_model_id(model_dir)
            .map(|id| self.index.get(&id))
            .transpose()?
            .flatten();
        let indexed_identity = record
            .as_ref()
            .and_then(|record| record.metadata.get("import_publication"))
            .filter(|value| !value.is_null());
        if metadata.import_publication.is_none()
            && indexed_identity.is_none()
            && !self.import_receipt_claimed(model_dir)?
        {
            return Ok(());
        }
        let canonical = publication_observation::evidence_or_unavailable(
            self.read_import_metadata(model_dir),
            None,
            preserve_io_errors,
        )?;
        let Some(canonical) = canonical.filter(|metadata| metadata.import_publication.is_some())
        else {
            metadata.import_publication = indexed_identity
                .and_then(|value| serde_json::from_value(value.clone()).ok())
                .or_else(|| metadata.import_publication.clone())
                .or(Some(crate::models::ImportPublicationIdentity {
                    version: 0,
                    id: String::new(),
                    confirmed: false,
                }));
            mark_import_unavailable(metadata, model_dir, "import_publication_metadata_unavailable", "Canonical copied-import metadata is missing, unreadable, or its identity was erased; retained publication requires manual diagnosis");
            return Ok(());
        };
        // Presentation overlays may customize ordinary fields, never these gates.
        metadata.import_publication = canonical.import_publication.clone();
        metadata.import_state = canonical.import_state;
        metadata.validation_state = canonical.validation_state;
        metadata.validation_errors = canonical.validation_errors.clone();
        if let Some(record) = &record {
            if record
                .metadata
                .pointer("/import_publication/id")
                .and_then(Value::as_str)
                != canonical
                    .import_publication
                    .as_ref()
                    .map(|identity| identity.id.as_str())
            {
                mark_import_unavailable(metadata, model_dir, "import_publication_identity_mismatch", "Canonical and indexed publication identities disagree; neither may replace the other");
                return Ok(());
            }
            if !crate::models::copied_import_ready_value(&record.metadata) {
                if canonical.copied_import_ready() {
                    mark_import_unavailable(metadata, model_dir, "import_publication_finalization_pending", "The copied publication is Ready on disk, but its final index commit was never acknowledged; finish it with finish_retained_import, which re-verifies the confirmed receipt and rehashes the payload");
                }
                return Ok(());
            }
        }
        if record.is_none() {
            if let Some(identity) = &canonical.import_publication {
                if let Some(owner) = self.index.import_publication_owner(&identity.id)? {
                    if Some(owner.id) != self.get_model_id(model_dir) {
                        mark_import_unavailable(metadata, model_dir, "import_publication_move_pending", "This physical publication still belongs to another indexed model ID; only its owned conditional move may transfer that identity");
                        return Ok(());
                    }
                }
            }
        }
        if canonical.copied_import_ready()
            && !publication_observation::evidence_or_unavailable(
                self.import_receipt_matches(model_dir, &canonical, record.is_none()),
                false,
                preserve_io_errors,
            )?
        {
            mark_import_unavailable(metadata, model_dir, "import_publication_receipt_unverified", "Confirmed receipt or exact copied payload could not be verified; left unavailable without automatic promotion");
        }
        Ok(())
    }

    /// A watcher observing an unacknowledged Ready file is not explicit import
    /// finalization. Keep this producer's existing Pending index gate intact.
    fn preserve_pending_import_index(
        &self,
        model_id: &str,
        metadata: &mut ModelMetadata,
    ) -> Result<()> {
        let Some(identity) = metadata.import_publication.as_ref() else {
            return Ok(());
        };
        if let Some(record) = self.index.get(model_id)? {
            if record
                .metadata
                .pointer("/import_publication/id")
                .and_then(Value::as_str)
                == Some(identity.id.as_str())
                && !crate::models::copied_import_ready_value(&record.metadata)
            {
                metadata.import_state = Some(crate::models::ImportState::Pending);
                metadata.validation_state = Some(AssetValidationState::Invalid);
                if let Some(identity) = &mut metadata.import_publication {
                    identity.confirmed = false;
                }
            }
        }
        Ok(())
    }

    /// Discovery cannot rewrite the Pending snapshot owned by a live copied
    /// publisher. Reuse its native root exclusion, then let the caller reread
    /// evidence and retain the grant through conditional projection. Terminal
    /// publications remain observable; legacy and acknowledged Ready paths do
    /// not acquire another grant inside an already-owned reclassification.
    fn protect_unacknowledged_publication_observation(
        &self,
        expected: Option<&ModelRecord>,
        metadata: Option<&ModelMetadata>,
    ) -> Result<Option<crate::model_library::RootExecutionGrant>> {
        if self.import_guard.is_some()
            || expected
                .is_some_and(|record| crate::models::copied_import_ready_value(&record.metadata))
            || !(expected.is_some_and(|record| {
                publication_observation::claims_publication(&record.metadata)
            }) || metadata.is_some_and(|metadata| metadata.import_publication.is_some()))
        {
            return Ok(None);
        }
        self.mutation_authority
            .get()
            .map(|authority| authority.root().try_acquire_execution_grant())
            .transpose()
    }

    pub(crate) fn require_finalized_import_edit(
        &self,
        model_dir: &Path,
        metadata: Option<&ModelMetadata>,
    ) -> Result<()> {
        let model_id = self.get_model_id(model_dir);
        let record = model_id
            .as_ref()
            .map(|id| self.index.get(id))
            .transpose()?
            .flatten();
        let primary_claim = metadata.is_none()
            && self
                .read_import_metadata(model_dir)
                .ok()
                .flatten()
                .is_some_and(|metadata| metadata.import_publication.is_some());
        let claimed = primary_claim
            || metadata.is_some_and(|metadata| metadata.import_publication.is_some())
            || self.import_receipt_claimed(model_dir)?
            || record.as_ref().is_some_and(|record| {
                record
                    .metadata
                    .get("import_publication")
                    .is_some_and(|value| !value.is_null())
            });
        let ready = if claimed {
            match record.as_ref() {
                Some(record) if crate::models::copied_import_ready_value(&record.metadata) => {
                    match self.read_import_metadata(model_dir)? {
                        Some(mut canonical) => {
                            self.observe_import_readiness(model_dir, &mut canonical)?;
                            canonical.copied_import_ready()
                        }
                        None => false,
                    }
                }
                _ => false,
            }
        } else {
            true
        };
        if let Some(model_id) = model_id.as_deref() {
            self.refuse_another_models_folder(model_id, model_dir)?;
        }
        if !ready {
            return Err(PumasError::Validation { field: "import_publication".into(), message: format!("Copied publication at {} has no verified, acknowledged Ready index. Edits and in-place retry cannot finalize it. If it is Ready on disk, finish_retained_import re-verifies and finishes it; otherwise retain it for manual diagnosis", model_dir.display()) });
        }
        Ok(())
    }

    /// Hold the metadata write lock, as a concurrent writer would.
    #[cfg(test)]
    pub(crate) async fn hold_metadata_write_lock_for_test(
        &self,
    ) -> tokio::sync::OwnedMutexGuard<()> {
        self.write_lock.clone().lock_owned().await
    }

    /// Save metadata to a model directory.
    ///
    /// # Arguments
    ///
    /// * `model_dir` - Path to the model directory
    /// * `metadata` - Metadata to save
    ///
    /// Refused, with the reason, while the model's volume cannot take a
    /// change.
    pub async fn save_metadata(&self, model_dir: &Path, metadata: &ModelMetadata) -> Result<()> {
        self.require_changeable_dir(model_dir).await?;
        let _lock = self.write_lock.lock().await;
        match tokio::fs::metadata(model_dir).await {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Err(PumasError::NotADirectory(model_dir.to_path_buf())),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(PumasError::NotADirectory(model_dir.to_path_buf()));
            }
            Err(err) => return Err(PumasError::io_with_path(err, model_dir)),
        }
        save_metadata_projection_async(self.clone(), model_dir.to_path_buf(), metadata.clone())
            .await
    }

    /// Change one model's metadata in place: read the current record and
    /// save `change`'s edit of it under the library's write lock, so fields
    /// written concurrently through [`Self::save_metadata`] are kept.
    pub async fn update_metadata(
        &self,
        model_dir: &Path,
        change: impl FnOnce(&mut ModelMetadata) + Send + 'static,
    ) -> Result<()> {
        self.change_metadata(model_dir, change, MetadataProjectionEffect::Write)
            .await
            .map(|_| ())
    }

    /// [`Self::update_metadata`], returning the `metadata.json` rewrite it
    /// made, or `None` when the record was already current.
    pub(crate) async fn update_metadata_reporting(
        &self,
        model_dir: &Path,
        change: impl FnOnce(&mut ModelMetadata) + Send + 'static,
    ) -> Result<Option<MetadataRewrite>> {
        self.change_metadata(model_dir, change, MetadataProjectionEffect::WriteReporting)
            .await
    }

    /// The rewrite [`Self::update_metadata_reporting`] would make now with
    /// the same `change`, computed through the same normalization and checks
    /// without writing anything.
    pub(crate) async fn preview_metadata_update(
        &self,
        model_dir: &Path,
        change: impl FnOnce(&mut ModelMetadata) + Send + 'static,
    ) -> Result<Option<MetadataRewrite>> {
        self.change_metadata(model_dir, change, MetadataProjectionEffect::Preview)
            .await
    }

    async fn change_metadata(
        &self,
        model_dir: &Path,
        change: impl FnOnce(&mut ModelMetadata) + Send + 'static,
        effect: MetadataProjectionEffect,
    ) -> Result<Option<MetadataRewrite>> {
        if effect != MetadataProjectionEffect::Preview {
            self.require_changeable_dir(model_dir).await?;
        }
        let _lock = self.write_lock.lock().await;
        match tokio::fs::metadata(model_dir).await {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Err(PumasError::NotADirectory(model_dir.to_path_buf())),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(PumasError::NotADirectory(model_dir.to_path_buf()));
            }
            Err(err) => return Err(PumasError::io_with_path(err, model_dir)),
        }
        let mut metadata = load_model_metadata_async(self.clone(), model_dir.to_path_buf())
            .await?
            .unwrap_or_default();
        change(&mut metadata);
        project_metadata_async(self.clone(), model_dir.to_path_buf(), metadata, effect).await
    }

    /// Load user overrides from a model directory.
    pub fn load_overrides(&self, model_dir: &Path) -> Result<Option<ModelOverrides>> {
        let path = model_dir.join(OVERRIDES_FILENAME);
        atomic_read_json(&path)
    }

    /// Save user overrides to a model directory.
    pub async fn save_overrides(&self, model_dir: &Path, overrides: &ModelOverrides) -> Result<()> {
        self.require_changeable_dir(model_dir).await?;
        {
            let _lock = self.write_lock.lock().await;
            self.require_finalized_import_edit(model_dir, None)?;
            save_overrides_projection_async(
                self.store_lifetime.clone(),
                model_dir.to_path_buf(),
                overrides.clone(),
            )
            .await?;
        }
        self.keep_home_up_to_date(model_dir).await
    }

    // ========================================
    // Index Operations
    // ========================================

    /// Index a single model directory.
    ///
    /// Reads the metadata and adds/updates the model in the SQLite index.
    ///
    /// # Arguments
    ///
    /// * `model_dir` - Path to the model directory
    ///
    /// A model whose volume cannot take a change now is left as it is: its
    /// row is the copy of the one on its volume.
    pub async fn index_model_dir(&self, model_dir: &Path) -> Result<()> {
        if self.its_volume_refuses(model_dir).await? {
            return Ok(());
        }
        self.validate_import_effect_async(model_dir).await?;
        let prepared = self.prepare_index_projection_async(model_dir).await?;
        self.persist_index_projection(model_dir, prepared).await?;
        self.keep_home_up_to_date(model_dir).await
    }

    pub async fn model_scope_is_current(&self, model_dir: &Path) -> Result<bool> {
        let prepared = self.prepare_index_projection_async(model_dir).await?;
        let existing = self.index.get(&prepared.model_id)?;
        let Some(existing) = existing else {
            return Ok(false);
        };

        if payload_filesystem_is_newer(model_dir, &existing.updated_at) {
            return Ok(false);
        }

        if !crate::index::same_model(&existing, &prepared.record) {
            return Ok(false);
        }

        if let Some(projection) = prepared.projection.as_ref() {
            return self.custom_runtime_binding_is_current(&prepared.model_id, projection);
        }

        Ok(true)
    }

    /// Upsert a model index record directly from in-memory metadata.
    ///
    /// This keeps SQLite as the source of truth when metadata is being
    /// staged early (for example at download start) before JSON projection.
    pub fn upsert_index_from_metadata(
        &self,
        model_dir: &Path,
        metadata: &ModelMetadata,
    ) -> Result<()> {
        let model_id = self.get_model_id(model_dir).ok_or_else(|| {
            PumasError::Other(format!("Could not determine model ID for {:?}", model_dir))
        })?;
        self.validate_import_effect(model_dir)?;
        let expected = self.index.get(&model_id)?;
        let existing = self.load_metadata(model_dir)?;
        self.require_finalized_import_edit(model_dir, existing.as_ref())?;
        ensure_import_publication_unchanged(existing.as_ref(), metadata)?;
        let mut metadata = metadata.clone();
        self.preserve_pending_import_index(&model_id, &mut metadata)?;
        let record = metadata_to_record(&model_id, model_dir, &metadata);
        if self
            .index
            .upsert_projection_if_unchanged(&record, expected.as_ref())?
            == crate::index::ProjectionCommit::Conflict
        {
            return Err(PumasError::Other(
                "Metadata projection changed concurrently; newer index state preserved".into(),
            ));
        }
        Ok(())
    }

    /// Prepare copied-import runtime projections through the held workspace,
    /// keeping generated binding IDs tied to the intended published identity.
    pub(crate) fn prepare_import_metadata(
        &self,
        model_id: &str,
        stage: &crate::model_library::DownloadRecoveryDestination,
        metadata: &mut ModelMetadata,
    ) -> Result<Option<CustomRuntimeProjection>> {
        apply_task_projection_from_persisted_evidence(metadata);
        let config = stage.read_import_json("config.json")?;
        let kitten_config = match config.as_ref().and_then(kittentts_config_files) {
            Some((model, voices)) => {
                stage.file_len(model)?.is_some() && stage.file_len(voices)?.is_some()
            }
            None => false,
        };
        if kittentts_metadata_candidate(metadata) || kitten_config {
            // Inside the import stage only config.json is read; a voices
            // archive's entries are read once the package is published.
            let settings = kittentts_settings_from_choices(
                config
                    .as_ref()
                    .and_then(super::voices::voices_from_config)
                    .map(|declared| declared.voices)
                    .unwrap_or_default(),
            );
            return Ok(self.apply_kittentts_runtime_projection(model_id, metadata, settings));
        }
        if is_diffusers_bundle(metadata) {
            if let Some(index) = stage.read_import_json("model_index.json")? {
                let hints = super::external_assets::diffusers_bundle_lookup_hints_from_json(
                    metadata
                        .cleaned_name
                        .clone()
                        .unwrap_or_else(|| model_id.to_string()),
                    &index,
                );
                if is_sd_turbo_hints(&hints) {
                    return Ok(self.apply_sd_turbo_runtime_projection(model_id, metadata));
                }
            }
        }
        Ok(None)
    }

    /// Apply the same generic normalization and watcher notification as the
    /// path-backed save owner, while using the capability for every effect.
    /// The final model ID was already assigned by copied-import admission.
    pub(crate) fn write_import_metadata(
        &self,
        destination: &crate::model_library::DownloadRecoveryDestination,
        metadata: &mut ModelMetadata,
    ) -> Result<()> {
        self.prepare_import_metadata_write(destination, metadata)?;
        destination.write_copied_import_metadata(metadata)
    }

    pub(crate) fn prepare_import_metadata_write(
        &self,
        destination: &crate::model_library::DownloadRecoveryDestination,
        metadata: &mut ModelMetadata,
    ) -> Result<()> {
        self.normalize_metadata_projection(metadata)?;
        self.notify_metadata_projection_write(&destination.display_path().join(METADATA_FILENAME));
        Ok(())
    }

    pub(crate) fn prepare_import_index_projection(
        &self,
        model_id: &str,
        metadata: &mut ModelMetadata,
        projection: Option<&CustomRuntimeProjection>,
    ) -> Result<()> {
        if let Some(projection) = projection {
            self.ensure_custom_runtime_binding(model_id, projection)?;
            self.project_active_dependency_refs(model_id, metadata)?;
        }
        Ok(())
    }

    fn normalize_metadata_projection(&self, metadata: &mut ModelMetadata) -> Result<()> {
        let active_bindings = metadata
            .model_id
            .as_deref()
            .map(|model_id| {
                self.index
                    .list_active_model_dependency_bindings(model_id, None)
            })
            .transpose()?
            .unwrap_or_default();
        apply_recommended_backend_hint(metadata, &active_bindings);
        Ok(())
    }

    /// Admit this producer's diagnostic Pending index snapshot. Final Ready
    /// requires the separate conditional commit using this returned snapshot.
    pub(crate) fn index_import_metadata(
        &self,
        model_id: &str,
        target: &crate::model_library::DownloadRecoveryDestination,
        metadata: &ModelMetadata,
    ) -> Result<ModelRecord> {
        if !target.model_directory_exists()? {
            return Err(PumasError::ModelNotFound {
                model_id: model_id.into(),
            });
        }
        let expected = self.index.get(model_id)?;
        if expected.as_ref().is_some_and(|current| {
            let vacant = current.files_missing()
                && !publication_observation::claims_publication(&current.metadata);
            !vacant
                && current
                    .metadata
                    .pointer("/import_publication/id")
                    .and_then(Value::as_str)
                    != metadata
                        .import_publication
                        .as_ref()
                        .map(|identity| identity.id.as_str())
        }) {
            return Err(PumasError::Other(
                "Import identity is already indexed by another asset; existing record preserved"
                    .into(),
            ));
        }
        let record = metadata_to_record(model_id, target.display_path(), metadata);
        if self
            .index
            .upsert_projection_if_unchanged(&record, expected.as_ref())?
            == crate::index::ProjectionCommit::Conflict
        {
            return Err(PumasError::Other("Import Pending index admission changed concurrently; retained publication requires diagnosis".into()));
        }
        Ok(record)
    }

    pub(crate) fn finalize_import_index(
        &self,
        expected: &ModelRecord,
        target: &crate::model_library::DownloadRecoveryDestination,
        metadata: &ModelMetadata,
    ) -> Result<()> {
        let record = metadata_to_record(&expected.id, target.display_path(), metadata);
        let mut expected = expected.clone();
        // Another writer (a metadata refresh, a watcher) may re-project the
        // Pending row while the import hashes its payload. A row that still
        // holds this same Pending publication is no newer evidence about it:
        // commit against the current row instead of stranding a verified
        // publication Ready on disk and Pending in the index.
        for _ in 0..3 {
            if self
                .index
                .finalize_import_if_unchanged(&record, &expected)?
                != crate::index::ProjectionCommit::Conflict
            {
                return Ok(());
            }
            match self.index.get(&expected.id)? {
                Some(current) if same_pending_publication(&current, metadata) => expected = current,
                _ => break,
            }
        }
        Err(PumasError::Other("Import final index commit conflicted with a newer observation; payload and metadata retained, finalization not acknowledged".into()))
    }

    /// Explicit owned same-root move: preserve the receipt's physical identity
    /// and atomically remap the observed Ready generation and its references.
    /// Its recorded original model ID is provenance, not pathname authority.
    pub(crate) fn project_owned_import_move(
        &self,
        expected: &ModelRecord,
        destination: &crate::model_library::DownloadRecoveryDestination,
        metadata: &ModelMetadata,
    ) -> Result<()> {
        if !super::importer::publication::held_confirmed_receipt_matches(
            destination,
            metadata,
            false,
        )? {
            return Err(PumasError::Validation { field: "import_publication".into(), message: format!("Moved copied publication at {} no longer matches its original physical receipt; retain it for manual diagnosis", destination.display_path().display()) });
        }
        let id = self
            .get_model_id(destination.display_path())
            .ok_or_else(|| PumasError::Other("Moved publication has no model ID".into()))?;
        let record = metadata_to_record(&id, destination.display_path(), metadata);
        self.index
            .replace_import_model_id_if_unchanged(expected, &record)?;
        Ok(())
    }

    pub(crate) fn normalize_owned_move_metadata(
        &self,
        source: &Path,
        destination: &crate::model_library::DownloadRecoveryDestination,
        metadata: &mut ModelMetadata,
    ) -> Result<()> {
        super::importer::publication::normalize_owned_acquired_primary_entry(
            self,
            source,
            destination,
            metadata,
        )?;
        let target = destination.display_path();
        metadata.model_id = self.get_model_id(target);
        normalize_library_owned_bundle_paths(target, metadata);
        self.normalize_metadata_projection(metadata)
    }

    fn apply_custom_runtime_metadata_projection(
        &self,
        model_id: &str,
        model_dir: &Path,
        metadata: &mut ModelMetadata,
    ) -> Option<CustomRuntimeProjection> {
        if is_kittentts_runtime_candidate(model_dir, metadata) {
            return self.apply_kittentts_runtime_projection(
                model_id,
                metadata,
                kittentts_inference_settings(model_dir),
            );
        }

        if is_sd_turbo_runtime_candidate(model_dir, metadata) {
            return self.apply_sd_turbo_runtime_projection(model_id, metadata);
        }

        None
    }

    fn apply_kittentts_runtime_projection(
        &self,
        model_id: &str,
        metadata: &mut ModelMetadata,
        inference_settings: Vec<crate::models::InferenceParamSchema>,
    ) -> Option<CustomRuntimeProjection> {
        let binding_id = kittentts_runtime_binding_id(model_id);
        let mut metadata_changed = false;

        if metadata.requires_custom_code != Some(true) {
            metadata.requires_custom_code = Some(true);
            metadata_changed = true;
        }
        if metadata.recommended_backend.as_deref() != Some(KITTENTTS_BACKEND_KEY) {
            metadata.recommended_backend = Some(KITTENTTS_BACKEND_KEY.to_string());
            metadata_changed = true;
        }

        let mut engine_hints = metadata.runtime_engine_hints.clone().unwrap_or_default();
        if !engine_hints
            .iter()
            .any(|hint| hint.eq_ignore_ascii_case(KITTENTTS_BACKEND_KEY))
        {
            engine_hints.push(KITTENTTS_BACKEND_KEY.to_string());
        }
        engine_hints.sort();
        engine_hints.dedup();
        let next_engine_hints = if engine_hints.is_empty() {
            None
        } else {
            Some(engine_hints)
        };
        if metadata.runtime_engine_hints != next_engine_hints {
            metadata.runtime_engine_hints = next_engine_hints;
            metadata_changed = true;
        }

        let mut code_sources = metadata.custom_code_sources.clone().unwrap_or_default();
        for source in [
            "https://github.com/KittenML/KittenTTS",
            "https://github.com/KittenML/KittenTTS/releases/download/0.8.1/kittentts-0.8.1-py3-none-any.whl",
        ] {
            if !code_sources.iter().any(|existing| existing == source) {
                code_sources.push(source.to_string());
            }
        }
        code_sources.sort();
        code_sources.dedup();
        let next_code_sources = if code_sources.is_empty() {
            None
        } else {
            Some(code_sources)
        };
        if metadata.custom_code_sources != next_code_sources {
            metadata.custom_code_sources = next_code_sources;
            metadata_changed = true;
        }

        if metadata.inference_settings.is_none() {
            metadata.inference_settings = Some(inference_settings);
            metadata_changed = true;
        }

        let mut binding_refs = metadata.dependency_bindings.clone().unwrap_or_default();
        let has_kittentts_ref = binding_refs.iter().any(|binding| {
            binding.profile_id.as_deref() == Some(KITTENTTS_PROFILE_ID)
                && binding.profile_version == Some(KITTENTTS_PROFILE_VERSION)
        });
        if !has_kittentts_ref {
            binding_refs.push(crate::models::DependencyBindingRef {
                binding_id: Some(binding_id.clone()),
                profile_id: Some(KITTENTTS_PROFILE_ID.to_string()),
                profile_version: Some(KITTENTTS_PROFILE_VERSION),
                binding_kind: Some("required_core".to_string()),
                backend_key: Some(KITTENTTS_BACKEND_KEY.to_string()),
                platform_selector: None,
            });
            metadata_changed = true;
        }
        if !binding_refs.is_empty() {
            metadata.dependency_bindings = Some(binding_refs);
        }

        Some(CustomRuntimeProjection {
            kind: CustomRuntimeKind::Kittentts,
            binding_id,
            metadata_changed,
        })
    }

    fn apply_sd_turbo_runtime_projection(
        &self,
        model_id: &str,
        metadata: &mut ModelMetadata,
    ) -> Option<CustomRuntimeProjection> {
        let binding_id = sd_turbo_runtime_binding_id(model_id);
        let mut metadata_changed = false;

        if metadata.requires_custom_code != Some(false) {
            metadata.requires_custom_code = Some(false);
            metadata_changed = true;
        }
        if metadata.recommended_backend.as_deref() != Some(SD_TURBO_BACKEND_KEY) {
            metadata.recommended_backend = Some(SD_TURBO_BACKEND_KEY.to_string());
            metadata_changed = true;
        }

        let mut engine_hints = metadata.runtime_engine_hints.clone().unwrap_or_default();
        for hint in [SD_TURBO_BACKEND_KEY, "pytorch"] {
            if !engine_hints
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(hint))
            {
                engine_hints.push(hint.to_string());
            }
        }
        engine_hints.sort();
        engine_hints.dedup();
        let next_engine_hints = if engine_hints.is_empty() {
            None
        } else {
            Some(engine_hints)
        };
        if metadata.runtime_engine_hints != next_engine_hints {
            metadata.runtime_engine_hints = next_engine_hints;
            metadata_changed = true;
        }

        let mut binding_refs = metadata.dependency_bindings.clone().unwrap_or_default();
        let has_sd_turbo_ref = binding_refs.iter().any(|binding| {
            binding.profile_id.as_deref() == Some(SD_TURBO_PROFILE_ID)
                && binding.profile_version == Some(SD_TURBO_PROFILE_VERSION)
                && binding.backend_key.as_deref() == Some(SD_TURBO_BACKEND_KEY)
        });
        if !has_sd_turbo_ref {
            binding_refs.push(crate::models::DependencyBindingRef {
                binding_id: Some(binding_id.clone()),
                profile_id: Some(SD_TURBO_PROFILE_ID.to_string()),
                profile_version: Some(SD_TURBO_PROFILE_VERSION),
                binding_kind: Some("required_core".to_string()),
                backend_key: Some(SD_TURBO_BACKEND_KEY.to_string()),
                platform_selector: None,
            });
            metadata_changed = true;
        }
        if !binding_refs.is_empty() {
            metadata.dependency_bindings = Some(binding_refs);
        }

        Some(CustomRuntimeProjection {
            kind: CustomRuntimeKind::SdTurboDiffusers,
            binding_id,
            metadata_changed,
        })
    }

    fn ensure_kittentts_runtime_binding(&self, model_id: &str, binding_id: &str) -> Result<bool> {
        let created_at = chrono::Utc::now().to_rfc3339();
        let attached_by = Some(crate::index::AUTOMATIC_BINDING_ACTOR.to_string());
        let profile_spec = serde_json::json!({
            "python_packages": [
                {
                    "name": "kittentts",
                    "version": "==0.8.1",
                    "python_requires": ">=3.12,<3.13",
                    "source": "https://github.com/KittenML/KittenTTS/releases/download/0.8.1/kittentts-0.8.1-py3-none-any.whl"
                },
                {
                    "name": "misaki",
                    "version": "==0.9.4",
                    "source": "https://github.com/hexgrad/misaki"
                }
            ],
            "pin_policy": {
                "required_packages": [
                    { "name": "kittentts" },
                    { "name": "misaki" }
                ]
            }
        })
        .to_string();

        let profile_changed = self
            .index
            .upsert_dependency_profile(&DependencyProfileRecord {
                profile_id: KITTENTTS_PROFILE_ID.to_string(),
                profile_version: KITTENTTS_PROFILE_VERSION,
                profile_hash: None,
                environment_kind: "python-venv".to_string(),
                spec_json: profile_spec,
                created_at: created_at.clone(),
            })?;

        let attached_at = match self.index.get_model_dependency_binding(binding_id)? {
            Some(existing)
                if runtime_binding_matches(
                    &existing,
                    model_id,
                    KITTENTTS_PROFILE_ID,
                    KITTENTTS_PROFILE_VERSION,
                    Some(KITTENTTS_BACKEND_KEY),
                    attached_by.as_deref(),
                ) =>
            {
                return Ok(profile_changed);
            }
            Some(existing) => existing.attached_at,
            None => created_at.clone(),
        };

        let binding_changed =
            self.index
                .upsert_model_dependency_binding(&ModelDependencyBindingRecord {
                    binding_id: binding_id.to_string(),
                    model_id: model_id.to_string(),
                    profile_id: KITTENTTS_PROFILE_ID.to_string(),
                    profile_version: KITTENTTS_PROFILE_VERSION,
                    binding_kind: "required_core".to_string(),
                    backend_key: Some(KITTENTTS_BACKEND_KEY.to_string()),
                    platform_selector: None,
                    status: "active".to_string(),
                    priority: 100,
                    attached_by,
                    attached_at,
                    profile_hash: None,
                    environment_kind: None,
                    spec_json: None,
                })?;

        Ok(profile_changed || binding_changed)
    }

    fn ensure_sd_turbo_runtime_binding(&self, model_id: &str, binding_id: &str) -> Result<bool> {
        let created_at = chrono::Utc::now().to_rfc3339();
        let attached_by = Some(crate::index::AUTOMATIC_BINDING_ACTOR.to_string());
        let profile_spec = serde_json::json!({
            "python_packages": [
                {
                    "name": "accelerate",
                    "version": "==0.31.0",
                    "source": "https://raw.githubusercontent.com/huggingface/diffusers/v0.32.0/src/diffusers/dependency_versions_table.py"
                },
                {
                    "name": "diffusers",
                    "version": "==0.32.0",
                    "source": "https://raw.githubusercontent.com/huggingface/diffusers/v0.32.0/src/diffusers/dependency_versions_table.py"
                },
                {
                    "name": "safetensors",
                    "version": "==0.3.1",
                    "source": "https://raw.githubusercontent.com/huggingface/diffusers/v0.32.0/src/diffusers/dependency_versions_table.py"
                },
                {
                    "name": "torch",
                    "version": "==2.5.1"
                },
                {
                    "name": "transformers",
                    "version": "==4.41.2",
                    "source": "https://raw.githubusercontent.com/huggingface/diffusers/v0.32.0/src/diffusers/dependency_versions_table.py"
                }
            ],
            "pin_policy": {
                "required_packages": [
                    { "name": "accelerate" },
                    { "name": "diffusers" },
                    { "name": "safetensors" },
                    { "name": "torch" },
                    { "name": "transformers" }
                ]
            }
        })
        .to_string();

        let profile_changed = self
            .index
            .upsert_dependency_profile(&DependencyProfileRecord {
                profile_id: SD_TURBO_PROFILE_ID.to_string(),
                profile_version: SD_TURBO_PROFILE_VERSION,
                profile_hash: None,
                environment_kind: "python-venv".to_string(),
                spec_json: profile_spec,
                created_at: created_at.clone(),
            })?;

        let attached_at = match self.index.get_model_dependency_binding(binding_id)? {
            Some(existing)
                if runtime_binding_matches(
                    &existing,
                    model_id,
                    SD_TURBO_PROFILE_ID,
                    SD_TURBO_PROFILE_VERSION,
                    Some(SD_TURBO_BACKEND_KEY),
                    attached_by.as_deref(),
                ) =>
            {
                return Ok(profile_changed);
            }
            Some(existing) => existing.attached_at,
            None => created_at.clone(),
        };

        let binding_changed =
            self.index
                .upsert_model_dependency_binding(&ModelDependencyBindingRecord {
                    binding_id: binding_id.to_string(),
                    model_id: model_id.to_string(),
                    profile_id: SD_TURBO_PROFILE_ID.to_string(),
                    profile_version: SD_TURBO_PROFILE_VERSION,
                    binding_kind: "required_core".to_string(),
                    backend_key: Some(SD_TURBO_BACKEND_KEY.to_string()),
                    platform_selector: None,
                    status: "active".to_string(),
                    priority: 100,
                    attached_by,
                    attached_at,
                    profile_hash: None,
                    environment_kind: None,
                    spec_json: None,
                })?;

        Ok(profile_changed || binding_changed)
    }

    fn ensure_custom_runtime_binding(
        &self,
        model_id: &str,
        projection: &CustomRuntimeProjection,
    ) -> Result<bool> {
        match projection.kind {
            CustomRuntimeKind::Kittentts => {
                self.ensure_kittentts_runtime_binding(model_id, &projection.binding_id)
            }
            CustomRuntimeKind::SdTurboDiffusers => {
                self.ensure_sd_turbo_runtime_binding(model_id, &projection.binding_id)
            }
        }
    }

    /// Bring the index up to date with the metadata files on disk.
    ///
    /// Derived rows are updated in place. A model whose files are gone stays,
    /// marked as missing, with what a person recorded about it.
    ///
    /// Existing finalized copied assets use bounded canonical/receipt checks.
    /// Cold adoption of an already Ready copied asset verifies its full payload.
    pub async fn rebuild_index(&self) -> Result<usize> {
        self.replay_pending_review_projections(false).await?;
        let existing = self.index.list_all()?;
        let mut discovered = HashSet::new();
        let mut count = 0;
        for directory in self.model_dirs() {
            if let Some(id) = self.get_model_id(&directory) {
                discovered.insert(id);
            }
            if self.waits_for_its_volume(&directory).await? {
                continue;
            }
            match self.prepare_index_projection_async(&directory).await {
                Ok(prepared) => {
                    match self.persist_index_projection(&directory, prepared).await {
                        // Its volume went away, or was changed elsewhere,
                        // since it was asked above.
                        Err(error) if is_volume_refusal(&error) => {
                            tracing::info!(path = %directory.display(), %error, "A model waits for its volume");
                            continue;
                        }
                        persisted => persisted?,
                    };
                    if let Err(error) = self.keep_home_up_to_date(&directory).await {
                        // Reading the volume does it again.
                        tracing::warn!(path = %directory.display(), %error, "A model's files on its volume were not brought up to date");
                    }
                    count += 1;
                }
                Err(PumasError::DownloadRootBusy) => return Err(PumasError::DownloadRootBusy),
                Err(error) => {
                    tracing::warn!(path = %directory.display(), %error, "Model projection was not adopted")
                }
            }
        }
        for record in existing {
            if !discovered.contains(&record.id) {
                self.settle_unfound_model(&record).await?;
            }
        }
        self.index.checkpoint_wal()?;
        Ok(count)
    }

    async fn refresh_external_asset_state(&self, record: &ModelRecord) -> Result<bool> {
        if publication_observation::claims_publication(&record.metadata) {
            return self.refresh_retained_publication_record_async(record).await;
        }
        if record.files_missing() {
            return Ok(false);
        }
        let model_dir = self.indexed_model_dir(record)?;
        let Some(mut metadata) = load_model_metadata_async(self.clone(), model_dir.clone()).await?
        else {
            return Ok(false);
        };

        if metadata.import_publication.is_some() && !metadata.copied_import_ready() {
            let diagnostic = metadata_to_record(&record.id, &model_dir, &metadata);
            let changed = self
                .index
                .upsert_projection_if_unchanged(&diagnostic, Some(record))?
                .changed();
            if changed {
                self.index.delete_model_package_facts_cache(&record.id)?;
            }
            return Ok(changed);
        }
        if !metadata.copied_import_ready() || !is_external_reference(&metadata) {
            return Ok(false);
        }

        let validation_changed = self
            .store_lifetime
            .spawn_blocking(move || {
                let changed = refresh_external_metadata_validation(&mut metadata);
                (changed, metadata)
            })
            .await
            .map_err(|err| {
                PumasError::Other(format!(
                    "Failed to join external asset refresh task: {}",
                    err
                ))
            })?;
        let (validation_changed, metadata) = validation_changed;

        if validation_changed {
            self.save_metadata(&model_dir, &metadata).await?;
            self.upsert_index_from_metadata(&model_dir, &metadata)?;
        }

        Ok(validation_changed)
    }

    async fn refresh_external_asset_state_by_model_id(&self, model_id: &str) -> Result<bool> {
        let Some(record) = self.index.get(model_id)? else {
            return Ok(false);
        };
        Box::pin(self.refresh_external_asset_state(&record)).await
    }

    fn indexed_model_dir(&self, record: &ModelRecord) -> Result<PathBuf> {
        let raw_path = PathBuf::from(&record.path);
        let candidate = if raw_path.is_absolute() {
            raw_path
        } else {
            self.library_root.join(raw_path)
        };

        if candidate
            .components()
            .any(|component| matches!(component, Component::ParentDir))
        {
            return Err(PumasError::InvalidParams {
                message: format!(
                    "indexed model path for {} contains parent directory traversal",
                    record.id
                ),
            });
        }

        let root = self.library_root.canonicalize()?;
        match candidate.canonicalize() {
            Ok(canonical) if canonical.starts_with(&root) => Ok(canonical),
            Ok(_) => Err(PumasError::InvalidParams {
                message: format!(
                    "indexed model path for {} escapes the library root",
                    record.id
                ),
            }),
            Err(_) if candidate.starts_with(&self.library_root) => Ok(candidate),
            Err(_) => Err(PumasError::InvalidParams {
                message: format!(
                    "indexed model path for {} is outside the library root",
                    record.id
                ),
            }),
        }
    }

    fn external_asset_cache_should_be_invalidated(
        record: &ModelRecord,
        validation_changed: bool,
    ) -> bool {
        if validation_changed {
            return true;
        }

        let storage_kind = record
            .metadata
            .get("storage_kind")
            .and_then(Value::as_str)
            .and_then(|value| {
                serde_json::from_value::<StorageKind>(Value::String(value.to_string())).ok()
            });
        if storage_kind != Some(StorageKind::ExternalReference) {
            return false;
        }

        let validation_state = record
            .metadata
            .get("validation_state")
            .and_then(Value::as_str)
            .and_then(|value| {
                serde_json::from_value::<AssetValidationState>(Value::String(value.to_string()))
                    .ok()
            });

        validation_state != Some(AssetValidationState::Valid)
    }

    /// Deep scan and rebuild with optional hash verification.
    ///
    /// This is a slower operation that can optionally recompute hashes
    /// for verification.
    ///
    /// # Arguments
    ///
    /// * `verify_hashes` - Whether to recompute and verify file hashes
    /// * `progress_callback` - Optional callback for progress updates
    pub async fn deep_scan_rebuild<F>(
        &self,
        verify_hashes: bool,
        mut progress_callback: Option<F>,
    ) -> Result<DeepScanResult>
    where
        F: FnMut(DeepScanProgress),
    {
        tracing::info!("Starting deep scan (verify_hashes={})", verify_hashes);

        // Collect all model directories first
        let model_dirs = collect_model_dirs_async(self.clone()).await?;
        let total = model_dirs.len();

        let mut result = DeepScanResult {
            total_models: total,
            indexed: 0,
            hash_verified: 0,
            hash_mismatches: Vec::new(),
            errors: Vec::new(),
        };

        let existing = self.index.list_all()?;
        let mut discovered = HashSet::new();

        for (idx, model_dir) in model_dirs.iter().enumerate() {
            // Report progress
            if let Some(ref mut callback) = progress_callback {
                callback(DeepScanProgress {
                    current: idx + 1,
                    total,
                    current_model: model_dir.display().to_string(),
                    stage: if verify_hashes {
                        "Verifying"
                    } else {
                        "Indexing"
                    },
                });
            }

            discovered.extend(self.get_model_id(model_dir));
            let mut expected = self
                .get_model_id(model_dir)
                .map(|id| self.index.get(&id))
                .transpose()?
                .flatten();
            // Load metadata
            let mut metadata =
                match load_model_metadata_async(self.clone(), model_dir.clone()).await {
                    Ok(Some(m)) => m,
                    Ok(None) => {
                        result
                            .errors
                            .push((model_dir.clone(), "No metadata".to_string()));
                        continue;
                    }
                    Err(e) => {
                        result.errors.push((model_dir.clone(), e.to_string()));
                        continue;
                    }
                };

            if let Some(id) = self.get_model_id(model_dir) {
                let moved = match self
                    .follow_moved_folder(&id, model_dir, &mut metadata)
                    .await
                {
                    Ok(moved) => moved,
                    // Its volume takes no change now. The others go on.
                    Err(error) if is_volume_refusal(&error) => {
                        result.errors.push((model_dir.clone(), error.to_string()));
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                if moved {
                    expected = self.index.get(&id)?;
                } else if let Some(other) = self.another_models_folder(&id, model_dir, &metadata)? {
                    let error = Self::another_models_folder_error(&id, &other);
                    result.errors.push((model_dir.clone(), error.to_string()));
                    continue;
                }
            }
            let _publication_grant = match self
                .protect_unacknowledged_publication_observation(expected.as_ref(), Some(&metadata))
            {
                Ok(grant) => grant,
                Err(error) => {
                    result.errors.push((model_dir.clone(), error.to_string()));
                    continue;
                }
            };
            if _publication_grant.is_some() {
                expected = self
                    .get_model_id(model_dir)
                    .map(|id| self.index.get(&id))
                    .transpose()?
                    .flatten();
                match load_model_metadata_async(self.clone(), model_dir.clone()).await {
                    Ok(Some(observed)) => metadata = observed,
                    Ok(None) => {
                        result
                            .errors
                            .push((model_dir.clone(), "No metadata".into()));
                        continue;
                    }
                    Err(error) => {
                        result.errors.push((model_dir.clone(), error.to_string()));
                        continue;
                    }
                }
            }

            if let Some(id) = self.get_model_id(model_dir) {
                self.preserve_pending_import_index(&id, &mut metadata)?;
            }
            if cold_import_observation_unadoptable(expected.as_ref(), &metadata) {
                result.errors.push((
                    model_dir.clone(),
                    "Copied publication could not be verified; left unadopted".into(),
                ));
                continue;
            }
            // Optionally verify hashes
            if verify_hashes {
                match verify_model_hash(self, model_dir, &metadata) {
                    Ok(true) => {
                        result.hash_verified += 1;
                    }
                    Ok(false) => {
                        // Hash mismatch - record it
                        let model_name = metadata
                            .official_name
                            .clone()
                            .unwrap_or_else(|| model_dir.display().to_string());
                        result.hash_mismatches.push((
                            model_dir.clone(),
                            format!("Hash mismatch for {}", model_name),
                        ));
                    }
                    Err(e) => {
                        // Verification error - record as error but continue
                        result.errors.push((model_dir.clone(), e));
                    }
                }
            }

            // Index the model
            if let Some(model_id) = self.get_model_id(model_dir) {
                let record = metadata_to_record(&model_id, model_dir, &metadata);
                match self
                    .index
                    .upsert_projection_if_unchanged(&record, expected.as_ref())
                {
                    Ok(crate::index::ProjectionCommit::Conflict) => result.errors.push((
                        model_dir.clone(),
                        "Index changed during rebuild; newer row preserved".into(),
                    )),
                    Ok(_) => result.indexed += 1,
                    // Its volume takes no change now. The others go on.
                    Err(error) if is_volume_refusal(&error) => {
                        result.errors.push((model_dir.clone(), error.to_string()));
                    }
                    Err(error) => return Err(error),
                }
            }
        }

        for record in existing {
            if !discovered.contains(&record.id) {
                self.settle_unfound_model(&record).await?;
            }
        }

        // Checkpoint WAL
        self.index.checkpoint_wal()?;

        tracing::info!(
            "Deep scan complete: {} indexed, {} verified, {} errors",
            result.indexed,
            result.hash_verified,
            result.errors.len()
        );

        Ok(result)
    }

    // ========================================
    // Query Operations
    // ========================================

    /// List all models in the library.
    pub async fn list_models(&self) -> Result<Vec<ModelRecord>> {
        let library = self.clone();
        self.store_lifetime
            .spawn_blocking(move || library.list_models_sync())
            .await
            .map_err(|err| PumasError::Other(format!("Failed to join list_models task: {}", err)))?
    }

    /// Generate a non-mutating report for SQLite metadata projection cleanup.
    pub fn generate_metadata_projection_cleanup_dry_run_report(
        &self,
    ) -> Result<MetadataProjectionCleanupDryRunReport> {
        let rows = self.raw_index_rows()?;
        Ok(metadata_projection_cleanup_dry_run_report(&rows))
    }

    /// Apply SQLite metadata projection cleanup to existing index rows.
    pub fn execute_metadata_projection_cleanup(
        &self,
    ) -> Result<MetadataProjectionCleanupExecutionReport> {
        let rows = self.raw_index_rows()?;
        let dry_run = metadata_projection_cleanup_dry_run_report(&rows);
        let mut updated_models = 0;

        for mut record in rows {
            let expected = record.clone();
            if !cleanup_metadata_projection_record(&mut record) {
                continue;
            }
            match self
                .index
                .upsert_projection_if_unchanged(&record, Some(&expected))
            {
                Ok(commit) => updated_models += usize::from(commit.changed()),
                Err(error) if is_volume_refusal(&error) => {
                    tracing::info!(model_id = record.id, %error, "A model waits for its volume");
                }
                Err(error) => return Err(error),
            }
        }

        Ok(MetadataProjectionCleanupExecutionReport {
            generated_at: chrono::Utc::now().to_rfc3339(),
            total_models: dry_run.total_models,
            planned_models_with_cleanup: dry_run.models_with_cleanup,
            updated_models,
            dry_run,
        })
    }

    fn raw_index_rows(&self) -> Result<Vec<ModelRecord>> {
        let total = self.index.count()?;
        if total == 0 {
            return Ok(Vec::new());
        }
        Ok(self.index.search("", None, None, total, 0)?.models)
    }

    /// Get a single model by ID.
    ///
    /// # Arguments
    ///
    /// * `model_id` - Relative path from library root (e.g., "llm/llama/llama-2-7b")
    pub async fn get_model(&self, model_id: &str) -> Result<Option<ModelRecord>> {
        self.refresh_external_asset_state_by_model_id(model_id)
            .await?;
        let library = self.clone();
        let model_id = model_id.to_string();
        self.store_lifetime
            .spawn_blocking(move || library.get_model_sync(&model_id))
            .await
            .map_err(|err| PumasError::Other(format!("Failed to join get_model task: {}", err)))?
    }

    /// Search models using FTS5 full-text search.
    ///
    /// # Arguments
    ///
    /// * `query` - Search query
    /// * `limit` - Maximum number of results
    /// * `offset` - Offset for pagination
    pub async fn search_models(
        &self,
        query: &str,
        limit: usize,
        offset: usize,
    ) -> Result<SearchResult> {
        let library = self.clone();
        let query = query.to_string();
        self.store_lifetime
            .spawn_blocking(move || library.search_models_sync(&query, limit, offset))
            .await
            .map_err(|err| {
                PumasError::Other(format!("Failed to join search_models task: {}", err))
            })?
    }

    /// Search with additional filters.
    ///
    /// # Arguments
    ///
    /// * `query` - Search query
    /// * `limit` - Maximum number of results
    /// * `offset` - Offset for pagination
    /// * `model_type` - Optional model type filter
    /// * `tags` - Optional tags filter (any match)
    pub async fn search_models_filtered(
        &self,
        query: &str,
        limit: usize,
        offset: usize,
        model_type: Option<&str>,
        tags: Option<&[String]>,
    ) -> Result<SearchResult> {
        let model_types = model_type.map(|t| vec![t.to_string()]);
        let tags_owned = tags.map(|t| t.to_vec());
        let library = self.clone();
        let query = query.to_string();
        self.store_lifetime
            .spawn_blocking(move || {
                library.search_models_filtered_sync(
                    &query,
                    limit,
                    offset,
                    model_types.as_deref(),
                    tags_owned.as_deref(),
                )
            })
            .await
            .map_err(|err| {
                PumasError::Other(format!(
                    "Failed to join search_models_filtered task: {}",
                    err
                ))
            })?
    }

    /// List models currently requiring metadata review.
    pub async fn list_models_needing_review(
        &self,
        filter: Option<ModelReviewFilter>,
    ) -> Result<Vec<ModelReviewItem>> {
        let filter = filter.unwrap_or_default();
        let reason_filter = filter.reason.map(|r| r.trim().to_lowercase());
        let status_filter = filter.review_status.map(|s| s.trim().to_lowercase());
        let all_models = self.list_models().await?;
        let library = self.clone();

        self.store_lifetime
            .spawn_blocking(move || {
                library.collect_models_needing_review(all_models, reason_filter, status_filter)
            })
            .await
            .map_err(|err| {
                PumasError::Other(format!("Failed to join model review listing task: {}", err))
            })?
    }

    /// Load effective model metadata (`baseline + active overlay`) for a model ID.
    pub fn get_effective_metadata(&self, model_id: &str) -> Result<Option<ModelMetadata>> {
        self.load_effective_metadata_by_id(model_id)
    }

    /// Submit a metadata review patch for a model.
    ///
    /// The patch is applied as JSON Merge Patch against the current effective metadata.
    /// A new overlay row is created and any prior active overlay is superseded.
    pub async fn submit_model_review(
        &self,
        model_id: &str,
        patch: Value,
        reviewer: &str,
        reason: Option<&str>,
    ) -> Result<SubmitModelReviewResult> {
        let reviewer = reviewer.trim();
        if reviewer.is_empty() {
            return Err(PumasError::Validation {
                field: "reviewer".to_string(),
                message: "reviewer must be non-empty".to_string(),
            });
        }
        if !patch.is_object() {
            return Err(PumasError::Validation {
                field: "patch".to_string(),
                message: "patch must be a JSON object (merge patch document)".to_string(),
            });
        }

        self.require_changeable(model_id).await?;
        let model_dir = self.library_root.join(model_id);
        let current = self.load_effective_metadata_by_id(model_id)?;
        self.require_finalized_import_edit(&model_dir, current.as_ref())?;
        if !tokio::fs::try_exists(&model_dir).await? {
            return Err(PumasError::ModelNotFound {
                model_id: model_id.to_string(),
            });
        }

        let baseline_value = load_baseline_metadata_value_async(
            self.clone(),
            model_id.to_string(),
            model_dir.clone(),
        )
        .await?;
        let mut target_value = self
            .index
            .get_effective_metadata_json(model_id)?
            .map(|json| serde_json::from_str::<Value>(&json))
            .transpose()?
            .unwrap_or_else(|| baseline_value.clone());
        apply_merge_patch_value(&mut target_value, &patch);

        // Stamp review provenance and defaults unless explicitly overridden by patch.
        let patch_fields = patch.as_object().ok_or_else(|| PumasError::Validation {
            field: "patch".to_string(),
            message: "patch must be a JSON object (merge patch document)".to_string(),
        })?;
        let now = chrono::Utc::now().to_rfc3339();
        if !patch_fields.contains_key("review_status") {
            set_object_field(
                &mut target_value,
                "review_status",
                Value::String("reviewed".to_string()),
            )?;
        } else {
            ensure_object_field(
                &mut target_value,
                "review_status",
                Value::String("reviewed".to_string()),
            )?;
        }
        if !patch_fields.contains_key("metadata_needs_review") {
            set_object_field(
                &mut target_value,
                "metadata_needs_review",
                Value::Bool(false),
            )?;
        } else {
            ensure_object_field(
                &mut target_value,
                "metadata_needs_review",
                Value::Bool(false),
            )?;
        }
        if !patch_fields.contains_key("review_reasons") {
            set_object_field(
                &mut target_value,
                "review_reasons",
                Value::Array(Vec::new()),
            )?;
        } else {
            ensure_object_field(
                &mut target_value,
                "review_reasons",
                Value::Array(Vec::new()),
            )?;
        }
        set_object_field(
            &mut target_value,
            "reviewed_by",
            Value::String(reviewer.to_string()),
        )?;
        set_object_field(&mut target_value, "reviewed_at", Value::String(now.clone()))?;

        if let Some(record) = self.index.get(model_id)? {
            hydrate_column_owned_metadata_fields(&record, &mut target_value)?;
        }

        let mut target_metadata: ModelMetadata = serde_json::from_value(target_value.clone())?;
        let current = self.load_effective_metadata_by_id(model_id)?;
        ensure_import_publication_unchanged(current.as_ref(), &target_metadata)?;
        if let Some(ref mut reasons) = target_metadata.review_reasons {
            normalize_review_reasons(reasons);
        }
        validate_metadata_v2_with_index(&target_metadata, self.index())?;

        // Re-serialize so overlay rows remain canonical after normalization.
        target_value = serde_json::to_value(&target_metadata)?;
        let overlay_patch = build_merge_patch_diff(&baseline_value, &target_value)
            .unwrap_or_else(|| Value::Object(Default::default()));

        let overlay_id = uuid::Uuid::new_v4().to_string();
        // The overlay is authoritative. If writing metadata.json or the
        // index row fails after it commits, the pending projection is
        // replayed from the overlay on the next index rebuild.
        let projection_token = self.index.apply_metadata_overlay_pending_projection(
            model_id,
            &overlay_id,
            &overlay_patch,
            reviewer,
            reason,
        )?;
        self.save_metadata(&model_dir, &target_metadata).await?;
        self.index_model_dir(&model_dir).await?;
        self.index
            .confirm_metadata_projection(model_id, &projection_token)?;

        let review_status = target_metadata
            .review_status
            .unwrap_or_else(|| "reviewed".to_string());
        let metadata_needs_review = target_metadata.metadata_needs_review.unwrap_or(false);
        let review_reasons = target_metadata.review_reasons.unwrap_or_default();

        Ok(SubmitModelReviewResult {
            model_id: model_id.to_string(),
            overlay_id,
            review_status,
            metadata_needs_review,
            review_reasons,
        })
    }

    /// Reset model metadata edits to baseline by reverting the active overlay.
    pub async fn reset_model_review(
        &self,
        model_id: &str,
        reviewer: &str,
        reason: Option<&str>,
    ) -> Result<bool> {
        let reviewer = reviewer.trim();
        if reviewer.is_empty() {
            return Err(PumasError::Validation {
                field: "reviewer".to_string(),
                message: "reviewer must be non-empty".to_string(),
            });
        }

        self.require_changeable(model_id).await?;
        let model_dir = self.library_root.join(model_id);
        let current = self.load_effective_metadata_by_id(model_id)?;
        self.require_finalized_import_edit(&model_dir, current.as_ref())?;
        if !tokio::fs::try_exists(&model_dir).await? {
            return Err(PumasError::ModelNotFound {
                model_id: model_id.to_string(),
            });
        }

        let projection_token = self
            .index
            .reset_metadata_overlay_pending_projection(model_id, reviewer, reason)?;
        let reset = projection_token.is_some();
        if let Some(token) = projection_token {
            self.project_reviewed_metadata(model_id, &token, true)
                .await?;
        }

        Ok(reset)
    }

    /// Re-derive `metadata.json` (and, with `reindex`, the index row) from
    /// the authoritative overlay state, then confirm the projection.
    async fn project_reviewed_metadata(
        &self,
        model_id: &str,
        token: &str,
        reindex: bool,
    ) -> Result<()> {
        let model_dir = self.library_root.join(model_id);
        if let Some(metadata) =
            load_effective_metadata_by_id_async(self.clone(), model_id.to_string()).await?
        {
            self.save_metadata(&model_dir, &metadata).await?;
            if reindex {
                self.index_model_dir(&model_dir).await?;
            }
        }
        self.index.confirm_metadata_projection(model_id, token)
    }

    /// Finish review projections a failure or crash interrupted after the
    /// overlay committed. Each failure is logged and stays pending for the
    /// next rebuild. `reindex` is false when a rebuild of the index follows.
    pub(super) async fn replay_pending_review_projections(&self, reindex: bool) -> Result<()> {
        for (model_id, token) in self.index.list_pending_metadata_projections()? {
            if let Err(error) = self
                .project_reviewed_metadata(&model_id, &token, reindex)
                .await
            {
                tracing::warn!(%model_id, %error, "Review projection stays pending");
            }
        }
        Ok(())
    }

    /// Get models pending online lookup.
    ///
    /// Returns models that haven't been matched with HuggingFace metadata yet.
    pub async fn get_pending_lookups(&self) -> Result<Vec<ModelRecord>> {
        let all_models = self.list_models().await?;

        Ok(all_models
            .into_iter()
            .filter(|m| !m.files_missing())
            .filter(|m| {
                // Check if pending_online_lookup is true in metadata
                if let Some(metadata) = m.metadata.as_object() {
                    metadata
                        .get("pending_online_lookup")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true) // Default to true if not set
                } else {
                    true
                }
            })
            .collect())
    }

    /// Mark a model's metadata lookup as failed.
    pub async fn mark_lookup_failed(&self, model_id: &str) -> Result<()> {
        let model_dir = self.library_root.join(model_id);
        if !tokio::fs::try_exists(&model_dir).await? {
            return Err(PumasError::ModelNotFound {
                model_id: model_id.to_string(),
            });
        }
        let mut metadata = load_model_metadata_async(self.clone(), model_dir.clone())
            .await?
            .unwrap_or_default();

        let attempts = metadata.lookup_attempts.unwrap_or(0) + 1;
        metadata.lookup_attempts = Some(attempts);
        metadata.last_lookup_attempt = Some(chrono::Utc::now().to_rfc3339());

        self.save_metadata(&model_dir, &metadata).await?;
        self.index_model_dir(&model_dir).await?;

        Ok(())
    }

    fn load_effective_metadata_by_id(&self, model_id: &str) -> Result<Option<ModelMetadata>> {
        if let Some(effective_json) = self.index.get_effective_metadata_json(model_id)? {
            let mut effective_value: Value = serde_json::from_str(&effective_json)?;
            if let Some(record) = self.index.get(model_id)? {
                hydrate_column_owned_metadata_fields(&record, &mut effective_value)?;
                if record
                    .metadata
                    .get("import_publication")
                    .is_some_and(|value| !value.is_null())
                {
                    if let Some(object) = effective_value.as_object_mut() {
                        for field in ["import_publication", "import_state", "validation_state"] {
                            object.insert(
                                field.into(),
                                record.metadata.get(field).cloned().unwrap_or(Value::Null),
                            );
                        }
                    }
                }
            }
            let mut metadata: ModelMetadata = serde_json::from_value(effective_value)?;
            self.observe_import_readiness(&self.library_root.join(model_id), &mut metadata)?;
            self.preserve_pending_import_index(model_id, &mut metadata)?;
            self.project_active_dependency_refs(model_id, &mut metadata)?;
            Ok(Some(metadata))
        } else {
            let model_dir = self.library_root.join(model_id);
            let mut metadata = match self.load_metadata(&model_dir)? {
                Some(metadata) => metadata,
                None => return Ok(None),
            };
            self.observe_import_readiness(&self.library_root.join(model_id), &mut metadata)?;
            self.preserve_pending_import_index(model_id, &mut metadata)?;
            self.project_active_dependency_refs(model_id, &mut metadata)?;
            Ok(Some(metadata))
        }
    }

    fn collect_models_needing_review(
        &self,
        all_models: Vec<ModelRecord>,
        reason_filter: Option<String>,
        status_filter: Option<String>,
    ) -> Result<Vec<ModelReviewItem>> {
        let mut review_items = Vec::new();
        // A missing model cannot be reviewed before its files are back.
        for model in all_models
            .into_iter()
            .filter(|model| !model.files_missing())
        {
            let Some(metadata) = self.load_effective_metadata_by_id(&model.id)? else {
                continue;
            };
            if metadata.metadata_needs_review != Some(true) {
                continue;
            }

            let mut reasons = metadata.review_reasons.clone().unwrap_or_default();
            normalize_review_reasons(&mut reasons);

            if let Some(ref reason) = reason_filter {
                if !reasons.iter().any(|value| value == reason) {
                    continue;
                }
            }

            if let Some(ref status) = status_filter {
                let current_status = metadata
                    .review_status
                    .as_deref()
                    .unwrap_or("")
                    .trim()
                    .to_lowercase();
                if current_status != *status {
                    continue;
                }
            }

            review_items.push(ModelReviewItem {
                model_id: model.id,
                model_type: metadata.model_type,
                family: metadata.family,
                official_name: metadata.official_name,
                metadata_needs_review: true,
                review_status: metadata.review_status,
                review_reasons: reasons,
            });
        }

        review_items.sort_by(|a, b| a.model_id.cmp(&b.model_id));
        Ok(review_items)
    }

    fn list_models_sync(&self) -> Result<Vec<ModelRecord>> {
        let mut models = self.index.list_all()?;
        self.observe_publication_records(&mut models)?;
        self.project_dependency_bindings_for_records(&mut models)?;
        self.project_display_fields_for_records(&mut models);
        annotate_and_dedupe_records_by_artifact(&mut models);
        Ok(models)
    }

    fn get_model_sync(&self, model_id: &str) -> Result<Option<ModelRecord>> {
        let mut record = match self.index.get(model_id)? {
            Some(record) => record,
            None => return Ok(None),
        };
        self.observe_publication_records(std::slice::from_mut(&mut record))?;
        self.project_active_dependency_refs_value(model_id, &mut record.metadata)?;
        project_display_fields_for_record(&mut record);
        Ok(Some(record))
    }

    fn search_models_sync(&self, query: &str, limit: usize, offset: usize) -> Result<SearchResult> {
        self.search_models_filtered_sync(query, limit, offset, None, None)
    }

    fn search_models_filtered_sync(
        &self,
        query: &str,
        limit: usize,
        offset: usize,
        model_types: Option<&[String]>,
        tags: Option<&[String]>,
    ) -> Result<SearchResult> {
        let mut result = self.index.search(query, model_types, tags, limit, offset)?;
        self.observe_publication_records(&mut result.models)?;
        self.project_dependency_bindings_for_records(&mut result.models)?;
        self.project_display_fields_for_records(&mut result.models);
        annotate_and_dedupe_records_by_artifact(&mut result.models);
        result.total_count = result.models.len();
        Ok(result)
    }

    fn project_active_dependency_refs(
        &self,
        model_id: &str,
        metadata: &mut ModelMetadata,
    ) -> Result<()> {
        let active_bindings = self
            .index()
            .list_active_model_dependency_bindings(model_id, None)?;
        metadata.dependency_bindings = Some(
            active_bindings
                .iter()
                .cloned()
                .map(|binding| crate::models::DependencyBindingRef {
                    binding_id: Some(binding.binding_id),
                    profile_id: Some(binding.profile_id),
                    profile_version: Some(binding.profile_version),
                    binding_kind: Some(binding.binding_kind),
                    backend_key: binding.backend_key,
                    platform_selector: binding.platform_selector,
                })
                .collect(),
        );
        apply_recommended_backend_hint(metadata, &active_bindings);

        Ok(())
    }

    fn project_dependency_bindings_for_records(&self, records: &mut [ModelRecord]) -> Result<()> {
        for record in records {
            self.project_active_dependency_refs_value(&record.id, &mut record.metadata)?;
        }
        Ok(())
    }

    fn project_display_fields_for_records(&self, records: &mut [ModelRecord]) {
        for record in records {
            project_display_fields_for_record(record);
        }
    }

    fn project_active_dependency_refs_value(
        &self,
        model_id: &str,
        metadata: &mut Value,
    ) -> Result<()> {
        let active_bindings = self
            .index()
            .list_active_model_dependency_bindings(model_id, None)?;
        if publication_observation::claims_publication(metadata)
            && !crate::models::copied_import_ready_value(metadata)
        {
            // A diagnostic publication cannot supply runtime facts. Preserve
            // its raw evidence instead of reparsing it as executable metadata.
            return Ok(());
        }
        if !metadata.is_object() {
            *metadata = Value::Object(Default::default());
        }

        let refs = active_bindings
            .iter()
            .cloned()
            .map(|binding| {
                let mut value = serde_json::Map::new();
                value.insert("binding_id".to_string(), Value::String(binding.binding_id));
                value.insert("profile_id".to_string(), Value::String(binding.profile_id));
                value.insert(
                    "profile_version".to_string(),
                    Value::Number(binding.profile_version.into()),
                );
                value.insert(
                    "binding_kind".to_string(),
                    Value::String(binding.binding_kind),
                );
                value.insert(
                    "backend_key".to_string(),
                    binding
                        .backend_key
                        .map(Value::String)
                        .unwrap_or(Value::Null),
                );
                value.insert(
                    "platform_selector".to_string(),
                    binding
                        .platform_selector
                        .map(Value::String)
                        .unwrap_or(Value::Null),
                );
                Value::Object(value)
            })
            .collect::<Vec<_>>();

        let obj = metadata
            .as_object_mut()
            .ok_or_else(|| PumasError::Other("metadata must be a JSON object".to_string()))?;
        obj.insert("dependency_bindings".to_string(), Value::Array(refs));

        let mut metadata_typed = serde_json::from_value::<ModelMetadata>(metadata.clone())?;
        apply_recommended_backend_hint(&mut metadata_typed, &active_bindings);
        let obj = metadata
            .as_object_mut()
            .ok_or_else(|| PumasError::Other("metadata must be a JSON object".to_string()))?;
        obj.insert(
            "recommended_backend".to_string(),
            metadata_typed
                .recommended_backend
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
        Ok(())
    }

    fn load_baseline_metadata_value(&self, model_id: &str, model_dir: &Path) -> Result<Value> {
        if let Some(baseline_json) = self.index.get_baseline_metadata_json(model_id)? {
            return Ok(serde_json::from_str(&baseline_json)?);
        }

        let metadata = self
            .load_metadata(model_dir)?
            .ok_or_else(|| PumasError::ModelNotFound {
                model_id: model_id.to_string(),
            })?;
        Ok(serde_json::to_value(metadata)?)
    }

    /// Update model metadata from HuggingFace.
    ///
    /// When `force` is true, updates even if the metadata was manually set.
    /// This is used for explicit user-initiated refetches.
    pub async fn update_metadata_from_hf(
        &self,
        model_id: &str,
        hf_metadata: &crate::model_library::types::HfMetadataResult,
        force: bool,
    ) -> Result<()> {
        let model_dir = self.library_root.join(model_id);
        if !tokio::fs::try_exists(&model_dir).await? {
            return Err(PumasError::ModelNotFound {
                model_id: model_id.to_string(),
            });
        }
        let mut metadata = load_model_metadata_async(self.clone(), model_dir.clone())
            .await?
            .unwrap_or_default();

        // Don't overwrite manual metadata unless forced
        if !force && metadata.match_source.as_deref() == Some("manual") {
            return Ok(());
        }
        self.apply_hf_result(model_id, &mut metadata, hf_metadata)
            .await?;

        self.save_metadata(&model_dir, &metadata).await?;
        self.index_model_dir(&model_dir).await?;

        Ok(())
    }

    /// The fields a Hugging Face lookup result sets on a record, including
    /// marking its online lookup done.
    async fn apply_hf_result(
        &self,
        model_id: &str,
        metadata: &mut ModelMetadata,
        hf_metadata: &crate::model_library::types::HfMetadataResult,
    ) -> Result<()> {
        if let Some(ref name) = hf_metadata.official_name {
            metadata.official_name = Some(name.clone());
        }
        if let Some(ref family) = hf_metadata.family {
            metadata.family = Some(family.clone());
        }
        if let Some(ref model_type) = hf_metadata.model_type {
            if let Some(translated) =
                translate_model_type_hint(self.index.clone(), model_type.clone()).await?
            {
                metadata.model_type = Some(translated);
            } else {
                tracing::warn!(
                    "No active SQLite model_type rule for HF hint '{}'; keeping existing model_type for {}",
                    model_type,
                    model_id
                );
            }
        }
        if let Some(ref subtype) = hf_metadata.subtype {
            metadata.subtype = Some(subtype.clone());
        }
        if let Some(ref base_model) = hf_metadata.base_model {
            metadata.base_model = Some(vec![base_model.clone()]);
        }
        if !hf_metadata.tags.is_empty() {
            metadata.tags = Some(hf_metadata.tags.clone());
        }
        if let Some(ref release_date) = hf_metadata.release_date {
            metadata.release_date = Some(release_date.clone());
        }
        if let Some(model_card) = parse_model_card_json(hf_metadata.model_card_json.as_deref()) {
            metadata.model_card = Some(model_card);
        }
        if let Some(ref license_status) = hf_metadata.license_status {
            metadata.license_status = Some(license_status.clone());
        }

        // Update repo_id if previously missing
        if metadata.repo_id.is_none() {
            metadata.repo_id = Some(hf_metadata.repo_id.clone());
        }

        // Set match info
        metadata.match_source = Some("hf".to_string());
        metadata.match_method = Some(hf_metadata.match_method.clone());
        metadata.match_confidence = Some(hf_metadata.match_confidence);
        metadata.pending_online_lookup = Some(false);
        if let Some(ref download_url) = hf_metadata.download_url {
            metadata.download_url = Some(download_url.clone());
        }
        metadata.updated_date = Some(chrono::Utc::now().to_rfc3339());
        Ok(())
    }

    /// Record a refetch of a model's source repository in one write: the
    /// lookup's fields, the repository's task tag and Hugging Face evidence,
    /// and the model re-detected from its files with them, as a download of
    /// the repository is classified. Indexing re-projects the task from the
    /// tag.
    ///
    /// A refetch is not a confirmation. A person's chosen category survives;
    /// and when only weak evidence (a fallback or a lone task tag) gives
    /// another category, the record keeps its category and asks for a
    /// person's choice (`set_model_category`) with a review reason. Only
    /// strong evidence changes the category.
    pub(crate) async fn record_source_refetch(
        &self,
        model_id: &str,
        hf_metadata: crate::model_library::types::HfMetadataResult,
        pipeline_tag: Option<String>,
        evidence: crate::model_library::types::HuggingFaceEvidence,
    ) -> Result<()> {
        // An owned task of its own: re-detection and indexing then run from
        // the root of a task's stack instead of below an RPC call's (debug
        // builds overflowed it), and shutdown drains them.
        let tasks = self.mutation_authority()?.tasks();
        let library = self.clone();
        let model_id = model_id.to_string();
        tasks
            .run_owned("record source refetch", move |_context| async move {
                owned_mutation_outcome(
                    library
                        .record_source_refetch_owned(&model_id, hf_metadata, pipeline_tag, evidence)
                        .await,
                )
            })
            .await?
    }

    async fn record_source_refetch_owned(
        &self,
        model_id: &str,
        hf_metadata: crate::model_library::types::HfMetadataResult,
        pipeline_tag: Option<String>,
        evidence: crate::model_library::types::HuggingFaceEvidence,
    ) -> Result<()> {
        let model_dir = self.library_root.join(model_id);
        if !tokio::fs::try_exists(&model_dir).await? {
            return Err(PumasError::ModelNotFound {
                model_id: model_id.to_string(),
            });
        }
        let mut metadata = load_model_metadata_async(self.clone(), model_dir.clone())
            .await?
            .unwrap_or_default();
        self.apply_hf_result(model_id, &mut metadata, &hf_metadata)
            .await?;
        metadata.pipeline_tag = pipeline_tag;
        metadata.huggingface_evidence = Some(evidence);
        if !is_external_reference(&metadata) {
            let recorded_type = metadata.model_type.clone();
            let recorded_subtype = metadata.subtype.clone();
            let recorded_source = metadata.model_type_resolution_source.clone();
            let recorded_confidence = metadata.model_type_resolution_confidence;
            let redetected = self
                .redetected_metadata(model_id, &model_dir, metadata.clone())
                .await?;
            let category_changes = recorded_type
                .as_deref()
                .is_some_and(|recorded| Some(recorded) != redetected.model_type.as_deref());
            if category_changes
                && consistency::is_weak_category_source(
                    redetected.model_type_resolution_source.as_deref(),
                )
            {
                // Weak evidence never restates a recorded category.
                let mut kept = redetected;
                let declared = kept.model_type.clone().unwrap_or_default();
                kept.model_type = recorded_type.clone();
                kept.subtype = recorded_subtype;
                kept.model_type_resolution_source = recorded_source;
                kept.model_type_resolution_confidence = recorded_confidence;
                push_review_reason(
                    &mut kept,
                    &format!(
                        "{CATEGORY_CONFIRMATION_REASON} only weak evidence says {declared}; the \
                         record keeps {} until a person chooses the category \
                         (set_model_category)",
                        recorded_type.unwrap_or_default()
                    ),
                );
                kept.metadata_needs_review = Some(true);
                kept.review_status = Some("pending".to_string());
                metadata = kept;
            } else {
                metadata = redetected;
                // Strong evidence (or a person's choice) settles the category.
                if !consistency::is_weak_category_source(
                    metadata.model_type_resolution_source.as_deref(),
                ) {
                    settle_category_confirmation(&mut metadata);
                }
            }
        }
        metadata.updated_date = Some(chrono::Utc::now().to_rfc3339());
        validate_metadata_v2_with_index(&metadata, self.index())?;
        self.save_metadata(&model_dir, &metadata).await?;
        self.index_model_dir(&model_dir).await
    }

    // ========================================
    // Model Management
    // ========================================

    /// Delete a model from the library.
    ///
    /// This removes the model directory, cleans up all associated links and
    /// removes what a person recorded about the model. A model whose files are
    /// missing is removed from the index the same way.
    ///
    /// # Arguments
    ///
    /// * `model_id` - Model ID to delete
    /// * `cascade` - Whether to remove all symlinks pointing to this model
    pub async fn delete_model(&self, model_id: &str, cascade: bool) -> Result<()> {
        self.delete_model_with_execution(model_id, cascade, None)
            .await
    }

    /// The primary API may share its HF native root grant while retaining the
    /// exact destination's mutation lock. Durable custody and intent checks
    /// still belong to this library's mutation authority.
    pub(crate) async fn delete_model_with_execution(
        &self,
        model_id: &str,
        cascade: bool,
        execution: Option<crate::model_library::mutation_authority::ModelDeletionExecution>,
    ) -> Result<()> {
        self.delete_model_forgetting(model_id, cascade, execution, None)
            .await
    }

    /// As [`Self::delete_model_with_execution`]. `forgotten` is the volume a
    /// person forgets: nothing of the model there is changed, and its details
    /// here are saved first.
    pub(crate) async fn delete_model_forgetting(
        &self,
        model_id: &str,
        cascade: bool,
        execution: Option<crate::model_library::mutation_authority::ModelDeletionExecution>,
        forgotten: Option<super::volumes::ForgottenVolume>,
    ) -> Result<()> {
        let authority = self.mutation_authority()?;
        let tasks = authority.tasks();
        let library = self.clone();
        let model_id = model_id.to_string();
        tasks
            .run_owned("delete model", move |context| async move {
                owned_mutation_outcome(
                    library
                        .delete_model_owned(
                            &model_id, cascade, authority, context, execution, forgotten,
                        )
                        .await,
                )
            })
            .await?
    }

    async fn delete_model_owned(
        &self,
        model_id: &str,
        cascade: bool,
        authority: LibraryMutationAuthority,
        context: crate::api::RuntimeTaskContext,
        execution: Option<crate::model_library::mutation_authority::ModelDeletionExecution>,
        forgotten: Option<super::volumes::ForgottenVolume>,
    ) -> Result<()> {
        let delete_records = {
            let index = self.index.clone();
            let model_id = model_id.to_string();
            let forgotten = forgotten.clone();
            move || match &forgotten {
                Some(forgotten) => {
                    index.delete_with_forgotten_home(&model_id, &forgotten.volume_id)
                }
                None => index.delete_with_records(&model_id),
            }
        };
        let execution = execution.map(Arc::new);
        let retained_execution = execution.clone();
        let model_dir = self.library_root.join(model_id);
        let mutation_index = self.index.clone();
        let mutation_model_id = model_id.to_string();
        let mutation_dir = model_dir.clone();
        let deletion_root = authority.root().clone();
        let volume_library = self.clone();
        let (mut mutation, destination, storage_kind, placed_payloads) = context
            .run_blocking("claim and inspect model deletion", move || {
                let destination = deletion_root.resolve(&mutation_dir)?;
                let targets = [(mutation_model_id, mutation_dir)];
                let mut mutation = match retained_execution.as_ref() {
                    Some(execution) => authority.acquire_under_grant(
                        &mutation_index,
                        &targets,
                        execution.grant_for(&destination)?,
                    )?,
                    None => authority.acquire(&mutation_index, &targets)?,
                };
                mutation.retain_deletion_execution(retained_execution);
                let metadata = match destination.read_model_metadata() {
                    Ok(metadata) => metadata,
                    Err(error) => {
                        mutation.finish_unstarted()?;
                        return Err(error);
                    }
                };
                let storage_kind = metadata
                    .and_then(|metadata| metadata.storage_kind)
                    .unwrap_or(StorageKind::LibraryOwned);
                // Refuse while the placed payload's volume is offline or a
                // move holds the model; otherwise journal its removal.
                let placed_payloads = match volume_library.prepare_placed_payload_delete(
                    &targets[0].0,
                    &targets[0].1,
                    forgotten.as_ref(),
                ) {
                    Ok(journals) => journals,
                    Err(error) => {
                        mutation.finish_unstarted()?;
                        return Err(error);
                    }
                };
                Ok::<_, PumasError>((mutation, destination, storage_kind, placed_payloads))
            })
            .await??;
        // Another model's folder may stand in this one's place. It stays, and
        // the next scan gives that model the ID that is free then.
        let has_folder = model_dir.exists()
            && match load_model_metadata_async(self.clone(), model_dir.clone()).await {
                Ok(Some(metadata)) => self
                    .another_models_folder(model_id, &model_dir, &metadata)?
                    .is_none(),
                _ => true,
            };
        if !has_folder && self.index.get(model_id)?.is_none() {
            context
                .run_blocking("release unstarted model deletion", move || {
                    mutation.finish_unstarted()
                })
                .await??;
            return Err(PumasError::ModelNotFound {
                model_id: model_id.to_string(),
            });
        }
        if !has_folder {
            let library = self.clone();
            let displaced = model_id.to_string();
            mutation = context
                .run_blocking("check where the model's folder is", move || {
                    match library.refuse_delete_of_displaced_model(&displaced) {
                        Ok(()) => Ok(mutation),
                        Err(error) => {
                            mutation.finish_unstarted()?;
                            Err(error)
                        }
                    }
                })
                .await??;
        }

        // Remove from index first
        let deletion_index = self.index.clone();
        let deletion_model_id = model_id.to_string();
        let volume_library = self.clone();
        let delete_first = delete_records.clone();
        let aside;
        (mutation, aside) = context
            .run_blocking("remove model index entry", move || {
                let aside = match has_folder
                    .then(|| volume_library.set_deleted_model_aside(&deletion_model_id))
                    .transpose()
                {
                    Ok(aside) => aside.flatten(),
                    Err(error) => {
                        mutation.finish_unstarted()?;
                        return Err(error);
                    }
                };
                match delete_first() {
                    Ok(_) => {
                        mutation.mark_started();
                        Ok((mutation, aside))
                    }
                    // Its volume could not take the change, for example. The
                    // model is as it was, and can be deleted later.
                    Err(error) => {
                        // A database that does not answer has not deleted it.
                        if !matches!(deletion_index.get(&deletion_model_id), Ok(None)) {
                            if let Some(aside) = &aside {
                                volume_library.put_deleted_model_back(&deletion_model_id, aside)?;
                            }
                            mutation.finish_unstarted()?;
                        }
                        Err(error)
                    }
                }
            })
            .await??;

        // Cascade delete symlinks if requested
        if cascade {
            let registry = self.link_registry.read().await.clone();
            let link_targets = registry.remove_all_for_model(model_id).await?;

            // Actually delete the symlinks
            for target in link_targets {
                if path_is_symlink_async(&target).await? {
                    let target_for_effect = target.clone();
                    if let Err(e) = context
                        .run_blocking("remove cascaded model link", move || {
                            std::fs::remove_file(target_for_effect)
                        })
                        .await?
                    {
                        tracing::warn!("Failed to remove symlink {:?}: {}", target, e);
                    }
                }
            }
        }

        // Delete the library-owned registry artifact directory only. A model
        // whose files are missing has none.
        if has_folder {
            let volume_library = self.clone();
            let deleted = model_id.to_string();
            context
                .run_blocking("remove model directory", move || match aside {
                    Some(aside) => volume_library.remove_deleted_model(&deleted, &aside),
                    None => destination.remove_model_directory_all(),
                })
                .await??;
            // A scan may have found the folder before it was gone.
            context
                .run_blocking("remove a rescanned model index entry", delete_records)
                .await??;
        }
        {
            let volume_library = self.clone();
            let deleted = model_id.to_string();
            context
                .run_blocking("remove placed model payload", move || {
                    volume_library.finish_placed_payload_delete(&deleted, &placed_payloads)
                })
                .await?;
        }

        if storage_kind == StorageKind::ExternalReference {
            tracing::info!("Unregistered external model: {}", model_id);
        } else {
            tracing::info!("Deleted model: {}", model_id);
        }
        context
            .run_blocking("settle model deletion claim", move || {
                mutation.finish_success()
            })
            .await??;
        Ok(())
    }

    /// Get the total size of all models in the library.
    pub async fn total_size(&self) -> Result<u64> {
        let model_dirs = collect_model_dirs_async(self.clone()).await?;
        calculate_total_size_async(model_dirs).await
    }

    /// Get statistics about the library.
    pub async fn get_stats(&self) -> Result<LibraryStats> {
        let all_models = self.list_models().await?;

        let mut stats = LibraryStats {
            total_models: all_models.len(),
            ..LibraryStats::default()
        };

        for model in all_models {
            // Count by type
            *stats.by_type.entry(model.model_type.clone()).or_insert(0) += 1;

            // Count by family
            if let Some(metadata) = model.metadata.as_object() {
                if let Some(family) = metadata.get("family").and_then(|v| v.as_str()) {
                    *stats.by_family.entry(family.to_string()).or_insert(0) += 1;
                }
            }
        }

        // Get total size
        stats.total_size_bytes = self.total_size().await?;

        Ok(stats)
    }

    // ========================================
    // Type Detection
    // ========================================

    /// Re-detect model type for a single model and update its metadata.
    ///
    /// This is useful when the type detection logic has been improved and
    /// existing models need to be re-classified.
    ///
    /// # Arguments
    ///
    /// * `model_id` - Model ID to re-detect type for
    ///
    /// # Returns
    ///
    /// The new model type if it changed, None if unchanged or model not found.
    pub async fn redetect_model_type(&self, model_id: &str) -> Result<Option<String>> {
        let model_dir = self.library_root.join(model_id);

        if !tokio::fs::try_exists(&model_dir).await? {
            return Err(PumasError::ModelNotFound {
                model_id: model_id.to_string(),
            });
        }

        let metadata = match load_model_metadata_async(self.clone(), model_dir.clone()).await? {
            Some(m) => m,
            None => return Ok(None),
        };

        if is_external_reference(&metadata) {
            return Ok(None);
        }

        let current_type = metadata.model_type.clone().unwrap_or_default();
        let current_family = metadata.family.clone();
        let current_subtype = metadata.subtype.clone();
        let current_resolution_source = metadata.model_type_resolution_source.clone();
        let current_resolution_confidence = metadata.model_type_resolution_confidence;
        let current_review_reasons = metadata.review_reasons.clone();
        let current_metadata_needs_review = metadata.metadata_needs_review;
        let current_review_status = metadata.review_status.clone();

        let metadata = self
            .redetected_metadata(model_id, &model_dir, metadata)
            .await?;
        let new_type = metadata.model_type.clone().unwrap_or_default();
        let mut metadata = metadata;

        let type_or_family_changed = metadata.model_type.as_deref().unwrap_or_default()
            != current_type
            || metadata.family != current_family
            || metadata.subtype != current_subtype;
        if !type_or_family_changed
            && metadata.model_type_resolution_source == current_resolution_source
            && metadata.model_type_resolution_confidence == current_resolution_confidence
            && metadata.review_reasons == current_review_reasons
            && metadata.metadata_needs_review == current_metadata_needs_review
            && metadata.review_status == current_review_status
        {
            return Ok(None);
        }

        metadata.updated_date = Some(chrono::Utc::now().to_rfc3339());
        validate_metadata_v2_with_index(&metadata, self.index())?;

        // Save and re-index
        self.save_metadata(&model_dir, &metadata).await?;
        self.index_model_dir(&model_dir).await?;

        tracing::info!(
            "Re-detected model type for {}: {} -> {}",
            model_id,
            current_type,
            new_type
        );

        if type_or_family_changed {
            Ok(Some(new_type))
        } else {
            Ok(None)
        }
    }

    /// A record re-detected from its model's files and its persisted hints:
    /// category, family, subtype and resolution. Nothing is written.
    async fn redetected_metadata(
        &self,
        model_id: &str,
        model_dir: &Path,
        mut metadata: ModelMetadata,
    ) -> Result<ModelMetadata> {
        let model_dir = model_dir.to_path_buf();
        // Keep file-signature detection independent from resolver rules and use it as fallback.
        let library_for_type = self.clone();
        let model_id_for_type = model_id.to_owned();
        let type_info = self
            .run_import_blocking("classify imported model", move || {
                library_for_type
                    .get_primary_model_file(&model_id_for_type)
                    .as_ref()
                    .and_then(|f| identify_model_type(f).ok())
            })
            .await
            .map_err(|err| {
                PumasError::Other(format!(
                    "Failed to join redetect type inspection task: {}",
                    err
                ))
            })?;
        let resolved = resolve_local_model_type_with_persisted_hints_async(
            self.index().clone(),
            self.library_root.clone(),
            model_dir.clone(),
            metadata.clone(),
            type_info.clone(),
        )
        .await?;
        let new_type = resolved.model_type.as_str().to_string();

        let detected_family = type_info
            .as_ref()
            .and_then(|ti| ti.family.as_ref())
            .map(|f| f.as_str().to_string());
        let new_subtype = if resolved.model_type == ModelType::Llm {
            let model_dir_for_subtype = model_dir.clone();
            let is_dllm = self
                .run_import_blocking("classify imported model", move || {
                    detect_dllm_from_config_json(&model_dir_for_subtype)
                })
                .await
                .map_err(|err| {
                    PumasError::Other(format!(
                        "Failed to join redetect dLLM subtype task: {}",
                        err
                    ))
                })?;
            if is_dllm {
                Some("dllm".to_string())
            } else {
                None
            }
        } else {
            None
        };

        // Update metadata
        metadata.model_type = Some(new_type.clone());
        if let Some(family) = detected_family {
            metadata.family = Some(family);
        }
        metadata.subtype = new_subtype;
        apply_model_type_resolution(&mut metadata, &resolved);
        Ok(metadata)
    }

    /// Re-detect types for all models in the library.
    ///
    /// This is useful for migrating existing libraries after type detection
    /// logic has been improved.
    ///
    /// # Returns
    ///
    /// The number of models whose types were updated.
    pub async fn redetect_all_model_types(&self) -> Result<usize> {
        tracing::info!("Re-detecting model types for all models in library");

        let mut updated_count = 0;
        let model_dirs = collect_model_dirs_async(self.clone()).await?;
        let total = model_dirs.len();

        for (idx, model_dir) in model_dirs.iter().enumerate() {
            if let Some(model_id) = self.get_model_id(model_dir) {
                match self.redetect_model_type(&model_id).await {
                    Ok(Some(_)) => {
                        updated_count += 1;
                    }
                    Ok(None) => {
                        // Type unchanged
                    }
                    Err(e) => {
                        tracing::warn!("Failed to re-detect type for {}: {}", model_id, e);
                    }
                }
            }

            if (idx + 1) % 10 == 0 || idx + 1 == total {
                tracing::debug!("Re-detection progress: {}/{}", idx + 1, total);
            }
        }

        tracing::info!(
            "Re-detection complete: {} of {} models updated",
            updated_count,
            total
        );

        Ok(updated_count)
    }

    /// Get the primary model file path for a model.
    ///
    /// Uses an acquired publication's exact primary role when present; legacy
    /// unselected models retain their largest-file compatibility behavior.
    pub fn get_primary_model_file(&self, model_id: &str) -> Option<PathBuf> {
        if self.placed_files_problem(model_id).is_some() {
            return None;
        }
        let model_dir = self.library_root.join(model_id);
        match super::importer::publication::acquired_primary_model_file(self, &model_dir) {
            Ok(Some(primary)) => Some(primary),
            Ok(None) => find_primary_model_file(&model_dir),
            Err(_) => None,
        }
    }

    /// Resolve a versioned execution descriptor for a model.
    pub async fn resolve_model_execution_descriptor(
        &self,
        model_id: &str,
    ) -> Result<ModelExecutionDescriptor> {
        self.resolve_model_execution_descriptor_internal(model_id, true)
            .await
    }

    async fn resolve_model_execution_descriptor_internal(
        &self,
        model_id: &str,
        include_dependency_resolution: bool,
    ) -> Result<ModelExecutionDescriptor> {
        self.refresh_external_asset_state_by_model_id(model_id)
            .await?;

        self.resolve_model_execution_descriptor_read_only(model_id, include_dependency_resolution)
            .await
    }

    // Shared descriptor construction without external-asset reconciliation or writes.
    async fn resolve_model_execution_descriptor_read_only(
        &self,
        model_id: &str,
        include_dependency_resolution: bool,
    ) -> Result<ModelExecutionDescriptor> {
        let model_dir = self.library_root.join(model_id);
        if !tokio::fs::try_exists(&model_dir).await? {
            return Err(PumasError::ModelNotFound {
                model_id: model_id.to_string(),
            });
        }

        let metadata = load_effective_metadata_by_id_async(self.clone(), model_id.to_string())
            .await?
            .ok_or_else(|| PumasError::ModelNotFound {
                model_id: model_id.to_string(),
            })?;

        if !metadata.copied_import_ready() {
            return Err(PumasError::Validation {
                field: "import_publication".into(),
                message: format!("model '{model_id}' has an unconfirmed copied import publication and is unavailable"),
            });
        }
        let problem = self
            .store_lifetime
            .spawn_blocking({
                let library = self.clone();
                let model_id = model_id.to_string();
                move || library.placed_files_problem(&model_id)
            })
            .await
            .map_err(|error| {
                PumasError::Other(format!("Failed to check a model's files: {error}"))
            })?;
        if let Some(problem) = problem {
            return Err(PumasError::Validation {
                field: "model_files".into(),
                message: format!("model '{model_id}' cannot be used: {problem}"),
            });
        }
        let storage_kind = metadata.storage_kind.unwrap_or(StorageKind::LibraryOwned);
        let mut validation_state = metadata.validation_state.unwrap_or(
            if is_diffusers_bundle(&metadata) || storage_kind == StorageKind::ExternalReference {
                AssetValidationState::Invalid
            } else {
                AssetValidationState::Valid
            },
        );

        if is_diffusers_bundle(&metadata) && validation_state != AssetValidationState::Valid {
            return Err(PumasError::Validation {
                field: "validation_state".to_string(),
                message: format!(
                    "model '{}' is not executable because asset validation_state is {}",
                    model_id,
                    serde_json::to_string(&validation_state)
                        .unwrap_or_else(|_| "\"invalid\"".to_string())
                ),
            });
        }

        let manifest =
            super::package_facts::manifest::PackageInspectionManifest::build(&model_dir, &metadata)
                .await?;
        let artifact_kind =
            package_artifact_kind(&model_dir, &metadata, manifest.selected_files()).await?;
        if artifact_kind == PackageArtifactKind::HfCompatibleDirectory
            && manifest
                .entries()
                .iter()
                .any(|entry| entry.status() == crate::models::PackageFactStatus::Missing)
            && validation_state == AssetValidationState::Valid
        {
            validation_state = AssetValidationState::Degraded;
        }
        let acquired_primary = self
            .store_lifetime
            .spawn_blocking({
                let library = self.clone();
                let model_dir = model_dir.clone();
                move || {
                    super::importer::publication::acquired_primary_model_file(&library, &model_dir)
                }
            })
            .await
            .map_err(|error| {
                PumasError::Other(format!("Failed acquired primary observation: {error}"))
            })??;
        let entry_path = if let Some(primary) = acquired_primary {
            primary.display().to_string()
        } else if artifact_kind == PackageArtifactKind::HfCompatibleDirectory
            && storage_kind == StorageKind::LibraryOwned
        {
            model_dir.display().to_string()
        } else if is_diffusers_bundle(&metadata) {
            match storage_kind {
                StorageKind::LibraryOwned => model_dir.display().to_string(),
                StorageKind::ExternalReference => {
                    metadata
                        .entry_path
                        .clone()
                        .ok_or_else(|| PumasError::Validation {
                            field: "entry_path".to_string(),
                            message: "bundle metadata is missing entry_path".to_string(),
                        })?
                }
            }
        } else if let Some(primary_file) = self
            .store_lifetime
            .spawn_blocking({
                let model_dir = model_dir.clone();
                let selected_files = metadata.selected_artifact_files.clone();
                move || {
                    let selected_paths = selected_files
                        .map(|files| {
                            files
                                .iter()
                                .map(|name| {
                                    super::external_assets::normalized_component_relative_path(name)
                                })
                                .collect::<Result<std::collections::HashSet<_>>>()
                        })
                        .transpose()?;
                    Ok::<_, PumasError>(find_primary_model_file_in_selection(
                        &model_dir,
                        selected_paths.as_ref(),
                    ))
                }
            })
            .await
            .map_err(|err| {
                PumasError::Other(format!(
                    "Failed to join execution descriptor primary file task: {}",
                    err
                ))
            })??
        {
            primary_file.display().to_string()
        } else {
            model_dir.display().to_string()
        };
        let entry_path = canonicalize_display_path(&entry_path);

        let recommended_backend = metadata.recommended_backend.clone();
        let dependency_resolution = if include_dependency_resolution {
            self.resolve_model_dependency_requirements(
                model_id,
                crate::platform::current_platform(),
                recommended_backend.as_deref(),
            )
            .await
            .ok()
            .map(|resolution| serde_json::to_value(resolution).unwrap_or(Value::Null))
            .filter(|value| !value.is_null())
        } else {
            None
        };

        Ok(ModelExecutionDescriptor {
            execution_contract_version: MODEL_EXECUTION_CONTRACT_VERSION,
            model_id: model_id.to_string(),
            entry_path,
            model_type: metadata
                .model_type
                .clone()
                .unwrap_or_else(|| "unknown".to_string()),
            task_type_primary: metadata
                .task_type_primary
                .clone()
                .unwrap_or_else(|| "unknown".to_string()),
            recommended_backend,
            runtime_engine_hints: metadata.runtime_engine_hints.clone().unwrap_or_default(),
            storage_kind,
            validation_state,
            dependency_resolution,
        })
    }

    /// Resolve cheap execution descriptors for multiple models.
    ///
    /// Batch descriptor hydration intentionally omits dependency resolution so
    /// list and multi-select paths do not trigger expensive runtime-fit work.
    pub async fn resolve_model_execution_descriptors_batch(
        &self,
        model_ids: &[String],
    ) -> Result<Vec<ModelExecutionDescriptorBatchItem>> {
        let mut items = Vec::with_capacity(model_ids.len());
        for model_id in model_ids {
            match self
                .resolve_model_execution_descriptor_internal(model_id, false)
                .await
            {
                Ok(descriptor) => items.push(ModelExecutionDescriptorBatchItem {
                    model_id: model_id.clone(),
                    descriptor: Some(descriptor),
                    error: None,
                }),
                Err(err) => items.push(ModelExecutionDescriptorBatchItem {
                    model_id: model_id.clone(),
                    descriptor: None,
                    error: Some(err.to_string()),
                }),
            }
        }
        Ok(items)
    }

    /// Check cached detail facts against current local source state without refreshing
    /// assets, inspecting upstream sources, or publishing index/cache updates.
    pub(crate) async fn cached_model_package_facts_are_current(
        &self,
        cached: &ModelPackageFactsCacheRecord,
        observed_ref: Option<&crate::models::PumasModelRef>,
        observed_repo_id: Option<&str>,
    ) -> Result<bool> {
        if cached.cache_scope != ModelPackageFactsCacheScope::Detail
            || self.index.get(&cached.model_id)?.is_none()
        {
            return Ok(false);
        }
        let Some(metadata) =
            load_effective_metadata_by_id_async(self.clone(), cached.model_id.clone()).await?
        else {
            return Ok(false);
        };
        let descriptor = self
            .resolve_model_execution_descriptor_read_only(&cached.model_id, true)
            .await?;
        let dependency_bindings = self
            .index
            .list_active_model_dependency_bindings(&cached.model_id, None)?;
        let context = PackageInspectionContext::build(
            cached.model_id.clone(),
            self.library_root.join(&cached.model_id),
            descriptor,
            metadata,
            dependency_bindings,
        )
        .await?;
        let fingerprint = context.source_fingerprint().await?;
        let (_, facts) =
            crate::index::classify_package_facts_cache_record::<ResolvedModelPackageFacts>(
                context.selected_artifact_id(),
                Some(&fingerprint),
                Some(cached),
            );
        let Some(facts) = facts else {
            return Ok(false);
        };
        let current_revision = context.metadata().upstream_revision.as_deref();
        let revision_coheres = |revision: Option<&str>| {
            revision.is_none_or(|revision| Some(revision) == current_revision)
        };
        if !revision_coheres(facts.model_ref.revision.as_deref())
            || observed_ref.is_some_and(|observed| {
                observed.model_id != context.model_id()
                    || observed_repo_id != context.metadata().repo_id.as_deref()
                    || !revision_coheres(observed.revision.as_deref())
            })
        {
            return Ok(false);
        }
        Ok(context.facts_are_coherent(&facts))
    }

    /// Read the final model outputs through the held destination and canonical
    /// index. This path never repairs metadata, refreshes facts, or upserts an
    /// index row; callers retain root custody through comparison/publication.
    pub(crate) async fn hf_completion_output_proof(
        &self,
        destination: &crate::model_library::DownloadRecoveryDestination,
        model_id: &str,
        require_package_facts: bool,
        grant: Arc<crate::model_library::RootExecutionGrant>,
    ) -> Result<HfCompletionOutputProof> {
        grant.validate_root(&destination.execution_root())?;
        let output_grant = grant.clone();
        let held_destination = destination.clone();
        let index = self.index.clone();
        let model_id_owned = model_id.to_string();
        let (metadata_value, metadata, record, package_facts) = self
            .run_import_blocking("observe HF completion output projections", move || {
                let _grant = output_grant;
                let metadata_value =
                    held_destination
                        .read_model_metadata_value()?
                        .ok_or_else(|| PumasError::Validation {
                            field: "downloads.hf_completion_receipts".into(),
                            message: "Receipt model metadata is missing".into(),
                        })?;
                let metadata = serde_json::from_value::<ModelMetadata>(metadata_value.clone())?;
                if metadata.import_publication.is_some()
                    || held_destination.import_receipt_claimed()?
                {
                    return Err(PumasError::Validation {
                        field: "downloads.hf_completion_receipts".into(),
                        message: "Copied-publication evidence cannot certify managed HF completion"
                            .into(),
                    });
                }
                if metadata.model_id.as_deref() != Some(model_id_owned.as_str()) {
                    return Err(PumasError::Validation {
                        field: "downloads.hf_completion_receipts".into(),
                        message: "Receipt metadata identifies another model".into(),
                    });
                }
                let record = index
                    .get(&model_id_owned)?
                    .ok_or_else(|| PumasError::Validation {
                        field: "downloads.hf_completion_receipts".into(),
                        message: "Receipt model index projection is missing".into(),
                    })?;
                if publication_observation::claims_publication(&record.metadata) {
                    return Err(PumasError::Validation {
                        field: "downloads.hf_completion_receipts".into(),
                        message:
                            "Copied-publication index evidence cannot certify managed HF completion"
                                .into(),
                    });
                }
                if record.id != model_id_owned {
                    return Err(PumasError::Validation {
                        field: "downloads.hf_completion_receipts".into(),
                        message: "Receipt index projection identifies another model".into(),
                    });
                }
                let package_facts = if require_package_facts {
                    Some(
                        index
                            .get_model_package_facts_cache(
                                &model_id_owned,
                                metadata.selected_artifact_id.as_deref(),
                                ModelPackageFactsCacheScope::Detail,
                            )?
                            .ok_or_else(|| PumasError::Validation {
                                field: "downloads.hf_completion_receipts".into(),
                                message: "Required pinned package-facts output is missing".into(),
                            })?,
                    )
                } else {
                    None
                };
                Ok((metadata_value, metadata, record, package_facts))
            })
            .await??;

        let index_projection = serde_json::json!({
            "id": record.id,
            "path": record.path,
            "cleaned_name": record.cleaned_name,
            "official_name": record.official_name,
            "model_type": record.model_type,
            "tags": record.tags,
            "hashes": record.hashes,
            "metadata": record.metadata,
        });
        let package_facts = match package_facts {
            Some(row) => {
                if row.package_facts_contract_version != i64::from(PACKAGE_FACTS_CONTRACT_VERSION)
                    || !self
                        .cached_model_package_facts_are_current(&row, None, None)
                        .await?
                {
                    return Err(PumasError::Validation {
                        field: "downloads.hf_completion_receipts".into(),
                        message: "Required pinned package-facts output is stale or unsupported"
                            .into(),
                    });
                }
                let facts: Value = serde_json::from_str(&row.facts_json)?;
                Some(HfPackageFactsProof {
                    contract_version: row.package_facts_contract_version,
                    content_sha256: canonical_json_sha256(&facts)?,
                })
            }
            None => None,
        };
        let _ = metadata;
        drop(grant);
        Ok(HfCompletionOutputProof {
            metadata_sha256: canonical_json_sha256(&metadata_value)?,
            // `updated_at` records index maintenance time, not the semantic
            // imported model projection, so it is deliberately excluded.
            index_sha256: canonical_json_sha256(&index_projection)?,
            package_facts,
        })
    }

    /// Resolve versioned package facts for a model without selecting a runtime.
    pub async fn resolve_model_package_facts(
        &self,
        model_id: &str,
    ) -> Result<ResolvedModelPackageFacts> {
        self.resolve_model_package_facts_with_observation(model_id)
            .await
            .map(|(facts, _)| facts)
    }

    async fn resolve_model_package_facts_with_observation(
        &self,
        model_id: &str,
    ) -> Result<(ResolvedModelPackageFacts, String)> {
        if let Some(guard) = &self.import_guard {
            guard.require_package_facts()?;
        }
        let descriptor = self.resolve_model_execution_descriptor(model_id).await?;
        let model_dir = self.library_root.join(model_id);
        let metadata = load_effective_metadata_by_id_async(self.clone(), model_id.to_string())
            .await?
            .ok_or_else(|| PumasError::ModelNotFound {
                model_id: model_id.to_string(),
            })?;
        let dependency_bindings = self
            .index
            .list_active_model_dependency_bindings(model_id, None)?;
        let context = PackageInspectionContext::build(
            model_id.to_string(),
            model_dir,
            descriptor,
            metadata,
            dependency_bindings,
        )
        .await?;
        let package_facts_lock = self
            .package_facts_lock(context.model_id(), context.selected_artifact_id())
            .await;
        let _package_facts_guard = package_facts_lock.lock().await;
        let selected_files = context.selected_files();
        let source_fingerprint = context.source_fingerprint().await?;
        let can_persist_package_facts = self.index.get(model_id)?.is_some();
        if can_persist_package_facts {
            if let Some(cached) = self.index.get_model_package_facts_cache(
                context.model_id(),
                context.selected_artifact_id(),
                ModelPackageFactsCacheScope::Detail,
            )? {
                if cached.package_facts_contract_version
                    == i64::from(PACKAGE_FACTS_CONTRACT_VERSION)
                    && cached.source_fingerprint == source_fingerprint
                {
                    match serde_json::from_str::<ResolvedModelPackageFacts>(&cached.facts_json) {
                        Ok(facts) if context.facts_are_coherent(&facts) => {
                            self.validate_import_effect_async(context.model_dir())
                                .await?;
                            self.upsert_model_package_facts_summary_cache(
                                &context,
                                &source_fingerprint,
                                &facts,
                            )?;
                            return Ok((facts, source_fingerprint));
                        }
                        Ok(_) => {
                            tracing::debug!(
                                model_id,
                                "Reobserving incoherent cached package facts"
                            );
                        }
                        Err(err) => {
                            tracing::warn!(
                                model_id,
                                error = %err,
                                "Ignoring invalid cached model package facts"
                            );
                        }
                    }
                }
            }
        }

        let artifact_kind =
            package_artifact_kind(context.model_dir(), context.metadata(), selected_files).await?;
        let component_facts = package_component_facts(context.model_dir(), selected_files).await?;
        let transformers =
            transformers_package_evidence(context.model_dir(), context.metadata(), selected_files)
                .await?;
        let class_references = package_class_references(&component_facts, transformers.as_ref());
        let generation_defaults = generation_default_facts(context.model_dir()).await?;
        let diffusers_extraction = if artifact_kind == PackageArtifactKind::DiffusersBundle {
            Some(diffusers_package_evidence(context.model_dir()).await?)
        } else {
            None
        };
        let gguf = if artifact_kind == PackageArtifactKind::Gguf {
            let companion_artifacts = companion_artifacts(selected_files);
            selected_files
                .iter()
                .find(|file| {
                    file.to_lowercase().ends_with(".gguf")
                        && !file.to_lowercase().contains("mmproj")
                })
                .map(|file| context.model_dir().join(file))
                .filter(|path| path.is_file())
                .map(
                    |path| match gguf_package_evidence(&path, &companion_artifacts) {
                        Ok(evidence) => Ok::<_, PumasError>(evidence),
                        Err(err) => {
                            tracing::warn!(
                                model_id = context.model_id(),
                                path = %path.display(),
                                error = %err,
                                "Failed to parse GGUF package metadata"
                            );
                            Ok(invalid_gguf_package_evidence(&companion_artifacts))
                        }
                    },
                )
                .transpose()?
        } else {
            None
        };
        let auto_map_sources = auto_map_sources_from_config(context.model_dir()).await?;
        let custom_generate_sources = custom_generate_sources(context.model_dir()).await?;
        let custom_generate_dependency_manifests =
            custom_generate_dependency_manifests(context.model_dir()).await?;
        let requires_custom_code = context.metadata().requires_custom_code.unwrap_or(false)
            || !auto_map_sources.is_empty()
            || !custom_generate_sources.is_empty();
        let companion_artifacts = companion_artifacts(selected_files);
        let logical_size = artifact_logical_size_facts(
            context.metadata(),
            artifact_kind,
            selected_files,
            &companion_artifacts,
            &component_facts,
            context.manifest(),
        );

        let facts = ResolvedModelPackageFacts {
            package_facts_contract_version: PACKAGE_FACTS_CONTRACT_VERSION,
            model_ref: context.model_ref(),
            artifact: ResolvedArtifactFacts {
                artifact_kind,
                entry_path: context.descriptor().entry_path.clone(),
                storage_kind: context.descriptor().storage_kind,
                validation_state: context.descriptor().validation_state,
                validation_errors: context
                    .metadata()
                    .validation_errors
                    .clone()
                    .unwrap_or_default(),
                companion_artifacts,
                sibling_files: context
                    .metadata()
                    .huggingface_evidence
                    .as_ref()
                    .and_then(|evidence| evidence.sibling_filenames.clone())
                    .unwrap_or_default(),
                selected_files: selected_files.to_vec(),
                logical_size: Some(logical_size),
            },
            components: component_facts,
            transformers,
            diffusers: diffusers_extraction
                .as_ref()
                .and_then(|extraction| extraction.evidence.clone()),
            gguf,
            inspection_manifest: Some(context.inspection_manifest()),
            task: TaskEvidence {
                pipeline_tag: context.metadata().pipeline_tag.clone().or_else(|| {
                    context
                        .metadata()
                        .huggingface_evidence
                        .as_ref()
                        .and_then(|evidence| evidence.pipeline_tag.clone())
                }),
                task_type_primary: context.metadata().task_type_primary.clone(),
                input_modalities: context
                    .metadata()
                    .input_modalities
                    .clone()
                    .unwrap_or_default(),
                output_modalities: context
                    .metadata()
                    .output_modalities
                    .clone()
                    .unwrap_or_default(),
            },
            generation_defaults,
            custom_code: CustomCodeFacts {
                requires_custom_code,
                custom_code_sources: merge_string_lists(
                    context
                        .metadata()
                        .custom_code_sources
                        .clone()
                        .unwrap_or_default(),
                    custom_generate_sources,
                ),
                auto_map_sources,
                class_references,
                dependency_manifests: merge_string_lists(
                    selected_files
                        .iter()
                        .filter(|path| path.as_str() == "requirements.txt")
                        .cloned()
                        .collect(),
                    custom_generate_dependency_manifests,
                ),
            },
            backend_hints: backend_hint_facts(
                context.metadata().recommended_backend.as_deref(),
                context
                    .metadata()
                    .runtime_engine_hints
                    .as_deref()
                    .unwrap_or(&[]),
            ),
            diagnostics: diffusers_extraction
                .map(|extraction| extraction.diagnostics)
                .unwrap_or_default(),
        };
        if can_persist_package_facts {
            self.validate_import_effect_async(context.model_dir())
                .await?;
            self.upsert_model_package_facts_summary_cache(&context, &source_fingerprint, &facts)?;
            let now = chrono::Utc::now().to_rfc3339();
            self.index
                .upsert_model_package_facts_cache(&ModelPackageFactsCacheRecord {
                    model_id: context.model_id().to_string(),
                    selected_artifact_id: context.cache_selected_artifact_id().to_string(),
                    cache_scope: ModelPackageFactsCacheScope::Detail,
                    package_facts_contract_version: i64::from(PACKAGE_FACTS_CONTRACT_VERSION),
                    producer_revision: context.metadata().updated_date.clone(),
                    source_fingerprint: source_fingerprint.clone(),
                    facts_json: serde_json::to_string(&facts)?,
                    cached_at: now.clone(),
                    updated_at: now,
                })?;
        }

        Ok((facts, source_fingerprint))
    }

    fn upsert_model_package_facts_summary_cache(
        &self,
        context: &PackageInspectionContext,
        source_fingerprint: &str,
        facts: &ResolvedModelPackageFacts,
    ) -> Result<()> {
        let now = chrono::Utc::now().to_rfc3339();
        let summary = package_facts_summary(facts);
        self.index
            .upsert_model_package_facts_cache(&ModelPackageFactsCacheRecord {
                model_id: context.model_id().to_string(),
                selected_artifact_id: context.cache_selected_artifact_id().to_string(),
                cache_scope: ModelPackageFactsCacheScope::Summary,
                package_facts_contract_version: i64::from(PACKAGE_FACTS_CONTRACT_VERSION),
                producer_revision: context.metadata().updated_date.clone(),
                source_fingerprint: source_fingerprint.to_string(),
                facts_json: serde_json::to_string(&summary)?,
                cached_at: now.clone(),
                updated_at: now,
            })?;
        Ok(())
    }

    /// Resolve a compact package-facts summary for a single model.
    ///
    /// Fresh summary cache rows are returned directly. Missing or stale summary
    /// rows are repaired from a fresh detail row when possible, otherwise the
    /// full detail resolver regenerates the facts for this targeted model.
    pub async fn resolve_model_package_facts_summary(
        &self,
        model_id: &str,
    ) -> Result<ModelPackageFactsSummaryResult> {
        self.resolve_model_package_facts_summary_internal(model_id)
            .await
    }

    async fn resolve_model_package_facts_summary_internal(
        &self,
        model_id: &str,
    ) -> Result<ModelPackageFactsSummaryResult> {
        let descriptor = self.resolve_model_execution_descriptor(model_id).await?;
        let model_dir = self.library_root.join(model_id);
        let metadata = load_effective_metadata_by_id_async(self.clone(), model_id.to_string())
            .await?
            .ok_or_else(|| PumasError::ModelNotFound {
                model_id: model_id.to_string(),
            })?;
        let dependency_bindings = self
            .index
            .list_active_model_dependency_bindings(model_id, None)?;
        let context = PackageInspectionContext::build(
            model_id.to_string(),
            model_dir,
            descriptor,
            metadata,
            dependency_bindings,
        )
        .await?;
        let source_fingerprint = context.source_fingerprint().await?;

        if let Some(cached) = self.index.get_model_package_facts_cache(
            context.model_id(),
            context.selected_artifact_id(),
            ModelPackageFactsCacheScope::Summary,
        )? {
            if cached.package_facts_contract_version == i64::from(PACKAGE_FACTS_CONTRACT_VERSION)
                && cached.source_fingerprint == source_fingerprint
            {
                if let Some(summary) =
                    serde_json::from_str::<ResolvedModelPackageFactsSummary>(&cached.facts_json)
                        .ok()
                        .filter(|summary| context.summary_is_coherent(summary))
                {
                    return Ok(ModelPackageFactsSummaryResult {
                        model_id: model_id.to_string(),
                        status: ModelPackageFactsSummaryStatus::Fresh,
                        summary: Some(summary),
                    });
                }
            }
        }

        if let Some(cached) = self.index.get_model_package_facts_cache(
            context.model_id(),
            context.selected_artifact_id(),
            ModelPackageFactsCacheScope::Detail,
        )? {
            if cached.package_facts_contract_version == i64::from(PACKAGE_FACTS_CONTRACT_VERSION)
                && cached.source_fingerprint == source_fingerprint
            {
                if let Some(facts) =
                    serde_json::from_str::<ResolvedModelPackageFacts>(&cached.facts_json)
                        .ok()
                        .filter(|facts| context.facts_are_coherent(facts))
                {
                    self.upsert_model_package_facts_summary_cache(
                        &context,
                        &source_fingerprint,
                        &facts,
                    )?;
                    return Ok(ModelPackageFactsSummaryResult {
                        model_id: model_id.to_string(),
                        status: ModelPackageFactsSummaryStatus::DetailDerived,
                        summary: Some(package_facts_summary(&facts)),
                    });
                }
            }
        }

        let facts = self.resolve_model_package_facts(model_id).await?;
        Ok(ModelPackageFactsSummaryResult {
            model_id: model_id.to_string(),
            status: ModelPackageFactsSummaryStatus::Regenerated,
            summary: Some(package_facts_summary(&facts)),
        })
    }

    /// Resolve compact package-facts summaries for multiple models.
    pub async fn resolve_model_package_facts_summaries(
        &self,
        model_ids: &[String],
    ) -> Result<Vec<ModelPackageFactsSummaryBatchItem>> {
        let mut items = Vec::with_capacity(model_ids.len());
        for model_id in model_ids {
            match self
                .resolve_model_package_facts_summary_internal(model_id)
                .await
            {
                Ok(result) => items.push(ModelPackageFactsSummaryBatchItem {
                    model_id: model_id.clone(),
                    result: Some(result),
                    error: None,
                }),
                Err(err) => items.push(ModelPackageFactsSummaryBatchItem {
                    model_id: model_id.clone(),
                    result: None,
                    error: Some(err.to_string()),
                }),
            }
        }
        Ok(items)
    }

    /// Return a bounded startup snapshot of cached package-facts summaries.
    ///
    /// This method does not regenerate missing summaries or deserialize detail
    /// blobs. Copied-publication gates add bounded canonical/receipt observations.
    /// Missing or invalid cached summaries are surfaced explicitly so
    /// consumers can decide whether to request targeted summary/detail refresh.
    pub async fn model_package_facts_summary_snapshot(
        &self,
        limit: usize,
        offset: usize,
    ) -> Result<ModelPackageFactsSummarySnapshot> {
        let library = self.clone();
        self.store_lifetime
            .spawn_blocking(move || {
                let (mut snapshot, indexed) = library
                    .index
                    .list_summary_snapshot_with_publication(limit, offset)?;
                super::importer::publication::observe_summary_snapshot(
                    &library.library_root,
                    &mut snapshot,
                    &indexed,
                );
                Ok(snapshot)
            })
            .await
            .map_err(|error| {
                PumasError::Other(format!("Summary publication observation failed: {error}"))
            })?
    }

    /// Return a fast selector snapshot from indexed model/cache state.
    ///
    /// This method does not scan model directories, regenerate package facts,
    /// resolve dependencies, or hydrate per-model details. Missing and invalid
    /// cache facts are represented in each row so consumers can decide whether
    /// to hydrate a selected model. Copied-publication evidence is checked with
    /// bounded document reads after the SQL snapshot lock has been released.
    pub async fn model_library_selector_snapshot(
        &self,
        request: crate::models::ModelLibrarySelectorSnapshotRequest,
    ) -> Result<crate::models::ModelLibrarySelectorSnapshot> {
        let library = self.clone();
        self.store_lifetime
            .spawn_blocking(move || {
                let (mut snapshot, indexed) = library
                    .index
                    .list_selector_snapshot_with_publication(&request)?;
                super::importer::publication::observe_selector_snapshot(
                    &library.library_root,
                    &mut snapshot,
                    &indexed,
                );
                Ok(snapshot)
            })
            .await
            .map_err(|error| {
                PumasError::Other(format!("Selector publication observation failed: {error}"))
            })?
    }

    /// Resolve a selected artifact into an approved runtime load target.
    ///
    /// Owner-fresh resolution reobserves managed packages through the existing
    /// facts producer. Indexed resolution only projects the stored observation.
    pub async fn resolve_model_artifact_load_target(
        &self,
        request: ResolveModelArtifactLoadTargetRequest,
    ) -> Result<ResolveModelArtifactLoadTargetResponse> {
        if !super::artifact_load_target::model_id_is_library_relative(&request.model_ref.model_id)
            || !request.model_ref.migration_diagnostics.is_empty()
        {
            return Ok(super::artifact_load_target::invalid_model_reference_response());
        }
        let mut observed_fingerprint = None;
        if request.resolution_mode == PumasArtifactLoadTargetResolutionMode::OwnerFresh {
            // A missing model has no files to observe; the index says so.
            let indexed = self.index.get(&request.model_ref.model_id)?;
            if let Some(record) = indexed.filter(|record| !record.files_missing()) {
                if record
                    .metadata
                    .get("import_publication")
                    .is_some_and(|value| !value.is_null())
                    && load_effective_metadata_by_id_async(self.clone(), record.id.clone())
                        .await?
                        .is_none_or(|metadata| !metadata.copied_import_ready())
                {
                    return Ok(super::artifact_load_target::unconfirmed_import_response());
                }
                let validation_changed = match self.refresh_external_asset_state(&record).await {
                    Ok(validation_changed) => validation_changed,
                    Err(_) => return Ok(library_unavailable_response()),
                };
                let current_record = if validation_changed {
                    self.index.get(&request.model_ref.model_id)?
                } else {
                    Some(record)
                };
                if current_record
                    .as_ref()
                    .map(|record| {
                        Self::external_asset_cache_should_be_invalidated(record, validation_changed)
                    })
                    .unwrap_or(validation_changed)
                {
                    self.index
                        .delete_model_package_facts_cache(&request.model_ref.model_id)?;
                }
                if current_record.as_ref().is_some_and(|record| {
                    record.metadata.get("storage_kind").and_then(Value::as_str)
                        != Some("external_reference")
                }) {
                    // This is the existing owner producer, including publication
                    // gates, observation comparison, and contextual cache validation.
                    observed_fingerprint = match self
                        .resolve_model_package_facts_with_observation(&request.model_ref.model_id)
                        .await
                    {
                        Ok((_, fingerprint)) => Some(fingerprint),
                        Err(_) => return Ok(library_unavailable_response()),
                    };
                }
            }
        }
        let index = self.index.clone();
        let root = self.library_root.clone();
        let display_root = self.library_display_root.clone();
        self.store_lifetime
            .spawn_blocking(move || {
                resolve_artifact_load_target_from_index(
                    &index,
                    &root,
                    &display_root,
                    request,
                    observed_fingerprint.as_deref(),
                )
            })
            .await
            .map_err(|error| {
                PumasError::Other(format!("Artifact publication observation failed: {error}"))
            })?
    }

    /// List model-library update events after a producer cursor.
    pub async fn list_model_library_updates_since(
        &self,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<crate::models::ModelLibraryUpdateFeed> {
        self.index.list_model_library_updates_since(cursor, limit)
    }

    /// Recover model-library updates after a snapshot cursor before live delivery.
    ///
    /// This establishes the subscription handoff contract without pretending a
    /// live bus exists yet. Later live-stream work can attach after this
    /// recovery result and perform a final durable catch-up from
    /// `cursor_after_recovery`.
    pub async fn subscribe_model_library_updates_since(
        &self,
        cursor: &str,
    ) -> Result<crate::models::ModelLibraryUpdateSubscription> {
        const RECOVERY_PAGE_LIMIT: usize = 250;

        let requested_cursor = cursor.to_string();
        let mut next_cursor = requested_cursor.clone();
        let mut recovered_events = Vec::new();

        loop {
            let feed = self
                .index
                .list_model_library_updates_since(Some(&next_cursor), RECOVERY_PAGE_LIMIT)?;
            if feed.stale_cursor || feed.snapshot_required {
                return Ok(crate::models::ModelLibraryUpdateSubscription {
                    requested_cursor,
                    cursor_after_recovery: feed.cursor,
                    recovered_events,
                    stale_cursor: feed.stale_cursor,
                    snapshot_required: feed.snapshot_required,
                    live_stream_ready: false,
                });
            }

            next_cursor = feed.cursor.clone();
            let event_count = feed.events.len();
            recovered_events.extend(feed.events);

            if event_count < RECOVERY_PAGE_LIMIT {
                return Ok(crate::models::ModelLibraryUpdateSubscription {
                    requested_cursor,
                    cursor_after_recovery: next_cursor,
                    recovered_events,
                    stale_cursor: false,
                    snapshot_required: false,
                    live_stream_ready: false,
                });
            }
        }
    }

    pub fn subscribe_model_library_update_events(
        &self,
    ) -> broadcast::Receiver<crate::models::ModelLibraryUpdateEvent> {
        self.index.subscribe_model_library_update_events()
    }

    /// Subscribe to live model-library updates with durable cursor recovery.
    ///
    /// The receiver attaches before durable recovery starts. Events already
    /// covered by recovery are drained from the live receiver before the handle
    /// is returned, so consumers can process `handshake.recovered_events` first
    /// and then call `next_event()` without duplicate cursors.
    pub async fn subscribe_model_library_update_stream_since(
        &self,
        cursor: &str,
    ) -> Result<ModelLibraryUpdateSubscriber> {
        let mut receiver = self.index.subscribe_model_library_update_events();
        let mut handshake = self.subscribe_model_library_updates_since(cursor).await?;
        let recovered_cursor =
            ModelIndex::parse_model_library_update_cursor(&handshake.cursor_after_recovery)
                .unwrap_or_default();
        let mut buffered_events = VecDeque::new();

        loop {
            match receiver.try_recv() {
                Ok(event) => {
                    let event_cursor = ModelIndex::parse_model_library_update_cursor(&event.cursor)
                        .unwrap_or_default();
                    if event_cursor > recovered_cursor {
                        buffered_events.push_back(event);
                    }
                }
                Err(broadcast::error::TryRecvError::Empty) => break,
                Err(broadcast::error::TryRecvError::Lagged(_)) => {
                    handshake.snapshot_required = true;
                    handshake.stale_cursor = true;
                    break;
                }
                Err(broadcast::error::TryRecvError::Closed) => {
                    return Err(PumasError::Other(
                        "model-library update stream closed before handoff".to_string(),
                    ));
                }
            }
        }
        handshake.live_stream_ready = !handshake.snapshot_required;

        Ok(ModelLibraryUpdateSubscriber {
            handshake,
            buffered_events,
            receiver,
        })
    }

    /// Append a library-wide refresh event for consumers with cached model lists.
    ///
    /// Some list annotations are computed at read time instead of persisted in
    /// the model index. Backend maintenance flows call this after completing so
    /// renderers discard stale projections even when no individual row changed.
    pub fn notify_model_library_refresh(&self, reason: &str) -> Result<i64> {
        self.index.append_model_library_update_event(
            MODEL_LIBRARY_REFRESH_EVENT_MODEL_ID,
            ModelLibraryChangeKind::MetadataModified,
            ModelFactFamily::SearchIndex,
            ModelLibraryRefreshScope::SummaryAndDetail,
            None,
            Some(reason.to_string()),
        )
    }

    /// Resolve a canonical model id or legacy local path into a Pumas model ref.
    ///
    /// Unresolved path inputs return a ref with migration diagnostics instead
    /// of guessing a replacement model.
    pub async fn resolve_pumas_model_ref(&self, input: &str) -> Result<PumasModelRef> {
        if self.index.get(input)?.is_some() {
            return Ok(PumasModelRef {
                model_ref_contract_version: crate::models::PUMAS_MODEL_REF_CONTRACT_VERSION,
                model_id: input.to_string(),
                revision: None,
                selected_artifact_id: None,
                selected_artifact_path: Some(self.library_root.join(input).display().to_string()),
                migration_diagnostics: Vec::new(),
            });
        }

        let path = PathBuf::from(input);
        if path.components().count() == 0 {
            return Ok(unresolved_model_ref(
                input,
                "empty_model_ref",
                "model reference input is empty",
            ));
        }

        // A relative input names a path under the library root, never under
        // the process's working directory, and must stay inside the library.
        let library_root = tokio::fs::canonicalize(&self.library_root)
            .await
            .unwrap_or_else(|_| self.library_root.clone());
        let relative = !path.is_absolute();
        let path = if relative {
            self.library_root.join(&path)
        } else {
            path
        };
        if relative && !tokio::fs::try_exists(&path).await.unwrap_or(false) {
            return Ok(unresolved_model_ref(
                input,
                "unknown_model_id",
                "input does not match a known Pumas model id",
            ));
        }

        let canonical_input = match tokio::fs::canonicalize(&path).await {
            Ok(path) => path,
            Err(_) => {
                return Ok(unresolved_model_ref(
                    input,
                    "legacy_path_unresolved",
                    "legacy path does not resolve to an existing local model path",
                ));
            }
        };
        if relative && !canonical_input.starts_with(&library_root) {
            return Ok(unresolved_model_ref(
                input,
                "relative_path_outside_library",
                "a relative model reference is resolved against the Pumas library and must \
                 stay inside it",
            ));
        }

        for model_id in self.index.get_all_ids()? {
            let Some(record) = self.index.get(&model_id)? else {
                continue;
            };
            let Ok(record_path) = tokio::fs::canonicalize(&record.path).await else {
                continue;
            };
            if canonical_input == record_path || canonical_input.starts_with(&record_path) {
                return Ok(PumasModelRef {
                    model_ref_contract_version: crate::models::PUMAS_MODEL_REF_CONTRACT_VERSION,
                    model_id,
                    revision: None,
                    selected_artifact_id: None,
                    selected_artifact_path: Some(canonical_input.display().to_string()),
                    migration_diagnostics: Vec::new(),
                });
            }
        }

        if canonical_input.starts_with(&library_root) {
            return Ok(unresolved_model_ref(
                input,
                "legacy_path_not_indexed",
                "legacy path is inside the Pumas library but does not match an indexed model",
            ));
        }

        Ok(unresolved_model_ref(
            input,
            "legacy_path_outside_library",
            "legacy path is outside the Pumas library and requires user model selection",
        ))
    }

    async fn package_facts_lock(
        &self,
        model_id: &str,
        selected_artifact_id: Option<&str>,
    ) -> Arc<Mutex<()>> {
        let key = format!("{}::{}", model_id, selected_artifact_id.unwrap_or_default());
        let mut locks = self.package_facts_locks.lock().await;
        locks
            .entry(key)
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    /// Record a person's choice of category for a model, or clear it.
    ///
    /// A chosen category is kept by every later re-detection (reclassify,
    /// redetect, migration). Clearing it re-detects the category. The model
    /// never moves and keeps its ID. Returns the category now recorded.
    pub async fn set_model_category(
        &self,
        model_id: &str,
        category: Option<ModelType>,
    ) -> Result<ModelType> {
        if category == Some(ModelType::Unknown) {
            return Err(PumasError::InvalidParams {
                message: "Choose a category, or clear the choice to re-detect it".into(),
            });
        }
        self.require_changeable(model_id).await?;
        let model_dir = self.library_root.join(model_id);
        let authority = self.mutation_authority()?;
        let destination = authority.root().resolve(&model_dir)?;
        let metadata = self
            .store_lifetime
            .spawn_blocking(move || destination.read_model_metadata())
            .await
            .map_err(|error| {
                PumasError::Other(format!("Failed to join model category read: {error}"))
            })??
            .ok_or_else(|| PumasError::ModelNotFound {
                model_id: model_id.to_string(),
            })?;
        self.require_finalized_import_edit(&model_dir, Some(&metadata))?;

        let Some(category) = category else {
            if user_chosen_category(&metadata).is_none() {
                return Ok(metadata
                    .model_type
                    .as_deref()
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(ModelType::Unknown));
            }
            // Re-detect the category only, in place: clearing a choice never
            // re-detects the family, so it never moves the model or changes
            // its ID. One guarded write records the detected category.
            let original_metadata = metadata.clone();
            let mut cleared = metadata;
            cleared.model_type_resolution_source = None;
            let library_for_type = self.clone();
            let model_id_for_type = model_id.to_owned();
            let file_type_info = self
                .store_lifetime
                .spawn_blocking(move || {
                    library_for_type
                        .get_primary_model_file(&model_id_for_type)
                        .as_ref()
                        .and_then(|file| identify_model_type(file).ok())
                })
                .await
                .map_err(|error| {
                    PumasError::Other(format!("Failed to join category detection: {error}"))
                })?;
            let resolved = resolve_local_model_type_with_persisted_hints_async(
                self.index().clone(),
                self.library_root.clone(),
                model_dir.clone(),
                cleared.clone(),
                file_type_info,
            )
            .await?;
            cleared.model_type = Some(resolved.model_type.as_str().to_string());
            apply_model_type_resolution(&mut cleared, &resolved);
            cleared.updated_date = Some(chrono::Utc::now().to_rfc3339());
            validate_metadata_v2_with_index(&cleared, self.index())?;
            self.write_reclassification_metadata_owned(
                model_id.to_string(),
                model_dir,
                original_metadata,
                cleared,
                None,
                CustodyRefusal::default(),
            )
            .await?;
            return Ok(resolved.model_type);
        };

        let original_metadata = metadata.clone();
        let mut chosen = metadata;
        chosen.model_type = Some(category.as_str().to_string());
        chosen.model_type_resolution_source = Some(USER_CATEGORY_SOURCE.to_string());
        chosen.model_type_resolution_confidence = Some(1.0);
        settle_category_confirmation(&mut chosen);
        chosen.updated_date = Some(chrono::Utc::now().to_rfc3339());
        validate_metadata_v2_with_index(&chosen, self.index())?;
        self.write_reclassification_metadata_owned(
            model_id.to_string(),
            model_dir,
            original_metadata,
            chosen,
            None,
            CustodyRefusal::default(),
        )
        .await?;
        Ok(category)
    }

    /// Reclassify a model: re-detect its category and family.
    ///
    /// The category is metadata and never moves the model here: it keeps its
    /// storage bucket (first ID segment). Only a family change relocates the
    /// directory, to `<bucket>/<new family>/<basename>`. The library
    /// consistency repair places a model under its category through the same
    /// path ([`ReclassifyPlacement::FollowCategory`]).
    ///
    /// # Returns
    ///
    /// The model's ID after reclassification (unchanged unless the family
    /// moved it) when its category or family changed, `None` if nothing changed.
    pub async fn reclassify_model(&self, model_id: &str) -> Result<Option<String>> {
        self.reclassify_model_with_placement(model_id, ReclassifyPlacement::KeepBucket)
            .await
    }

    /// Reclassify a model with an explicit placement rule.
    pub(crate) async fn reclassify_model_with_placement(
        &self,
        model_id: &str,
        placement: ReclassifyPlacement,
    ) -> Result<Option<String>> {
        self.reclassify_model_noting(model_id, placement, &CustodyRefusal::default())
            .await
    }

    /// Reclassify a model, recording in `refusal` the targets download
    /// custody held if it refused the change (`DownloadRootBusy` either way).
    pub(crate) async fn reclassify_model_noting(
        &self,
        model_id: &str,
        placement: ReclassifyPlacement,
        refusal: &CustodyRefusal,
    ) -> Result<Option<String>> {
        // Boxed: both futures are large, and callers nest them deeply.
        match Box::pin(self.plan_reclassification(model_id, placement)).await? {
            Some(plan) => Box::pin(self.apply_reclassification_noting(plan, refusal)).await,
            None => Ok(None),
        }
    }

    /// Decide what reclassifying `model_id` would change, without changing
    /// anything. `None` when nothing would change. The consistency check
    /// reports these plans; [`Self::apply_reclassification`] carries them out.
    pub(crate) async fn plan_reclassification(
        &self,
        model_id: &str,
        placement: ReclassifyPlacement,
    ) -> Result<Option<ReclassificationPlan>> {
        let model_dir = self.library_root.join(model_id);

        if !tokio::fs::try_exists(&model_dir).await? {
            return Err(PumasError::ModelNotFound {
                model_id: model_id.to_string(),
            });
        }

        // A model a library volume move holds, or whose placed files are
        // offline (no evidence to classify by), is left where it is.
        let held_library = self.clone();
        let (held_id, held_dir) = (model_id.to_string(), model_dir.clone());
        if self
            .store_lifetime
            .spawn_blocking(move || held_library.volume_move_holds(&held_id, &held_dir))
            .await
            .map_err(|error| {
                PumasError::Other(format!(
                    "Failed to join the library volume check of reclassification: {error}"
                ))
            })?
        {
            tracing::info!(model_id, "Reclassification deferred: a library volume move holds the model or its placed files are offline");
            return Ok(None);
        }

        // Configured primaries read through held authority. Standalone callers
        // retain legacy read-only classification, but relocation still refuses
        // later unless destructive authority is installed.
        let configured_authority = self.mutation_authority().ok();
        let mut metadata = match if let Some(authority) = configured_authority {
            let destination = authority.root().resolve(&model_dir)?;
            self.store_lifetime
                .spawn_blocking(move || destination.read_model_metadata())
                .await
                .map_err(|error| {
                    PumasError::Other(format!(
                        "Failed to join held reclassification metadata read: {error}"
                    ))
                })??
        } else {
            load_model_metadata_async(self.clone(), model_dir.clone()).await?
        } {
            Some(m) => m,
            None => return Ok(None),
        };
        self.require_finalized_import_edit(&model_dir, Some(&metadata))?;
        let original_metadata = metadata.clone();

        let current_type = metadata.model_type.clone().unwrap_or_default();
        let current_family = metadata.family.clone().unwrap_or_default();
        let model_id_parts: Vec<&str> = model_id.split('/').collect();
        let current_bucket = model_id_parts
            .first()
            .copied()
            .unwrap_or_default()
            .to_string();
        let current_path_family = model_id_parts
            .get(1)
            .copied()
            .unwrap_or_default()
            .to_string();
        let current_subtype = metadata.subtype.clone();
        let current_resolution_source = metadata.model_type_resolution_source.clone();
        let current_resolution_confidence = metadata.model_type_resolution_confidence;
        let current_review_reasons = metadata.review_reasons.clone();
        let current_metadata_needs_review = metadata.metadata_needs_review;
        let current_review_status = metadata.review_status.clone();

        // Keep family detection from file metadata (independent from model_type resolver).
        let library_for_type = self.clone();
        let model_id_for_type = model_id.to_owned();
        let file_type_info = self
            .store_lifetime
            .spawn_blocking(move || {
                library_for_type
                    .get_primary_model_file(&model_id_for_type)
                    .as_ref()
                    .and_then(|f| identify_model_type(f).ok())
            })
            .await
            .map_err(|err| {
                PumasError::Other(format!(
                    "Failed to join reclassify type inspection task: {}",
                    err
                ))
            })?;
        let resolved = resolve_local_model_type_with_persisted_hints_async(
            self.index().clone(),
            self.library_root.clone(),
            model_dir.clone(),
            metadata.clone(),
            file_type_info.clone(),
        )
        .await?;
        let new_type = resolved.model_type;
        let new_type_str = new_type.as_str().to_string();

        // Detect dLLM subtype
        let new_subtype = if new_type == ModelType::Llm {
            let model_dir_for_subtype = model_dir.clone();
            let is_dllm = self
                .store_lifetime
                .spawn_blocking(move || detect_dllm_from_config_json(&model_dir_for_subtype))
                .await
                .map_err(|err| {
                    PumasError::Other(format!(
                        "Failed to join reclassify dLLM subtype task: {}",
                        err
                    ))
                })?;
            if is_dllm {
                Some("dllm".to_string())
            } else {
                None
            }
        } else {
            None
        };

        let new_family = file_type_info
            .as_ref()
            .and_then(|ti| ti.family.as_ref())
            .map(|f| f.as_str().to_string())
            .unwrap_or_else(|| current_family.clone());

        // Update metadata fields
        metadata.model_type = Some(new_type_str.clone());
        metadata.family = Some(new_family.clone());
        metadata.subtype = new_subtype;
        let resolution_changed = apply_model_type_resolution(&mut metadata, &resolved);

        // With the bucket kept, the category is compared with the recorded
        // category, never with the storage bucket, so a model filed under
        // another bucket stays settled. Following the category, a bucket
        // that disagrees with it is a change of identity.
        let misplaced = placement == ReclassifyPlacement::FollowCategory
            && normalize_name(&current_bucket) != normalize_name(&new_type_str);
        let identity_changed = normalize_name(&new_type_str) != normalize_name(&current_type)
            || normalize_name(&new_family) != normalize_name(&current_path_family)
            || metadata.subtype != current_subtype
            || misplaced;
        let plan = |metadata: ModelMetadata, action: ReclassificationAction| {
            Some(ReclassificationPlan {
                model_id: model_id.to_string(),
                model_dir: model_dir.clone(),
                original_metadata: original_metadata.clone(),
                metadata,
                current_type: current_type.clone(),
                new_type: new_type_str.clone(),
                new_family: new_family.clone(),
                action,
            })
        };
        if !identity_changed
            && !resolution_changed
            && metadata.model_type_resolution_source == current_resolution_source
            && metadata.model_type_resolution_confidence == current_resolution_confidence
            && metadata.review_reasons == current_review_reasons
            && metadata.metadata_needs_review == current_metadata_needs_review
            && metadata.review_status == current_review_status
        {
            return Ok(None);
        }

        metadata.updated_date = Some(chrono::Utc::now().to_rfc3339());
        validate_metadata_v2_with_index(&metadata, self.index())?;

        if !identity_changed {
            // Classification metadata changed, but canonical path did not.
            return Ok(plan(
                metadata,
                ReclassificationAction::WriteMetadata { result: None },
            ));
        }

        // Reclassification changes the category, not the stored artifact identity.
        // Display names may be shared by multiple repositories or quantizations.
        let basename = model_dir
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| PumasError::InvalidParams {
                message: "Model directory must have a UTF-8 basename".into(),
            })?;
        let storage_bucket = match placement {
            // The category is metadata: the model keeps its storage bucket
            // (first ID segment), so only a family change can move it.
            ReclassifyPlacement::KeepBucket => Some(current_bucket.as_str())
                .filter(|bucket| !bucket.is_empty())
                .map(normalize_name)
                .unwrap_or_else(|| normalize_name(&new_type_str)),
            ReclassifyPlacement::FollowCategory => normalize_name(&new_type_str),
        };
        let new_dir = self
            .library_root
            .join(&storage_bucket)
            .join(normalize_name(&new_family))
            .join(basename);
        let new_model_id = format!(
            "{}/{}/{}",
            storage_bucket,
            normalize_name(&new_family),
            basename
        );

        if new_dir == model_dir {
            // Path didn't change (directory already correct)
            metadata.model_id = Some(new_model_id.clone());
            metadata.model_type = Some(normalize_name(&new_type_str));
            metadata.family = Some(normalize_name(&new_family));
            metadata.architecture_family = Some(normalize_name(&new_family));
            return Ok(plan(
                metadata,
                ReclassificationAction::WriteMetadata {
                    result: Some(new_model_id),
                },
            ));
        }
        Ok(plan(
            metadata,
            ReclassificationAction::Relocate {
                new_model_id,
                new_dir,
            },
        ))
    }

    /// Carry out a reclassification plan through the owned mutation paths.
    pub(crate) async fn apply_reclassification(
        &self,
        plan: ReclassificationPlan,
    ) -> Result<Option<String>> {
        self.apply_reclassification_noting(plan, &CustodyRefusal::default())
            .await
    }

    async fn apply_reclassification_noting(
        &self,
        plan: ReclassificationPlan,
        refusal: &CustodyRefusal,
    ) -> Result<Option<String>> {
        let ReclassificationPlan {
            model_id,
            model_dir,
            original_metadata,
            mut metadata,
            current_type,
            new_type,
            new_family,
            action,
        } = plan;
        self.require_changeable(&model_id).await?;
        metadata.model_id = Some(model_id.clone());
        // Before the old ID in the metadata of a hand-moved folder is gone.
        self.carry_records_of_moved_folder(&model_id, &model_dir, &original_metadata)?;
        let (new_model_id, new_dir) = match action {
            ReclassificationAction::WriteMetadata { result } => {
                return self
                    .write_reclassification_metadata_owned(
                        model_id,
                        model_dir,
                        original_metadata,
                        metadata,
                        result,
                        refusal.clone(),
                    )
                    .await;
            }
            ReclassificationAction::Relocate {
                new_model_id,
                new_dir,
            } => (new_model_id, new_dir),
        };

        let authority = self.mutation_authority()?;
        // This is only an early diagnostic. The owned operation revalidates
        // both paths after acquiring native and durable custody.
        if tokio::fs::try_exists(&new_dir).await? {
            return Err(PumasError::io_with_path(
                std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "Reclassification destination already exists",
                ),
                &new_dir,
            ));
        }
        if !self.identity_is_free(&new_model_id)? {
            return Err(stale_target_row(&new_model_id));
        }
        let tasks = authority.tasks();
        let library = self.clone();
        let refusal = refusal.clone();
        tasks
            .run_owned("reclassify model relocation", move |context| async move {
                let unchanged = AtomicBool::new(true);
                let moving_id = model_id.clone();
                let outcome = owned_mutation_outcome(
                    library
                        .reclassify_model_relocation_owned(
                            model_id,
                            model_dir,
                            new_model_id,
                            new_dir,
                            original_metadata,
                            metadata,
                            current_type,
                            new_type,
                            new_family,
                            authority,
                            context,
                            refusal,
                            &unchanged,
                        )
                        .await,
                );
                match outcome {
                    // Nothing is half done, so this must not fail shutdown.
                    Err(error) if unchanged.load(Ordering::Acquire) => {
                        tracing::warn!("Could not move {moving_id}, it stays in place: {error}");
                        Ok(Err(error))
                    }
                    outcome => outcome,
                }
            })
            .await?
    }

    async fn write_reclassification_metadata_owned(
        &self,
        model_id: String,
        model_dir: PathBuf,
        original_metadata: ModelMetadata,
        metadata: ModelMetadata,
        result: Option<String>,
        refusal: CustodyRefusal,
    ) -> Result<Option<String>> {
        self.require_finalized_import_edit(&model_dir, Some(&original_metadata))?;
        let authority = self.mutation_authority()?;
        let tasks = authority.tasks();
        let library = self.clone();
        tasks
            .run_owned(
                "write model reclassification metadata",
                move |context| async move {
                    let unchanged = AtomicBool::new(false);
                    let changed_id = model_id.clone();
                    let outcome = owned_mutation_outcome(
                        async {
                            let mutation_target = [(model_id, model_dir.clone())];
                            let metadata_root = authority.root().clone();
                            let metadata_path = model_dir.clone();
                            let (mut mutation, destination, original) = context
                                .run_blocking("protect reclassification metadata", move || {
                                    let destination = metadata_root.resolve(&metadata_path)?;
                                    let mutation = authority
                                        .protect_metadata_noting(&mutation_target, &refusal)?;
                                    let held_metadata = match destination.read_model_metadata() {
                                        Ok(metadata) => metadata,
                                        Err(error) => {
                                            mutation.finish_unstarted()?;
                                            return Err(error);
                                        }
                                    };
                                    let Some(held_metadata) = held_metadata else {
                                        mutation.finish_unstarted()?;
                                        return Err(PumasError::Validation {
                                            field: "model_library.mutation".into(),
                                            message: "Reclassification metadata disappeared".into(),
                                        });
                                    };
                                    let (held, original) = match (
                                        serde_json::to_value(held_metadata),
                                        serde_json::to_value(original_metadata),
                                    ) {
                                        (Ok(held), Ok(original)) => (held, original),
                                        (Err(error), _) | (_, Err(error)) => {
                                            mutation.finish_unstarted()?;
                                            return Err(error.into());
                                        }
                                    };
                                    if held != original {
                                        mutation.finish_unstarted()?;
                                        return Err(PumasError::Validation {
                                            field: "model_library.mutation".into(),
                                            message:
                                                "Reclassification metadata changed after preflight"
                                                    .into(),
                                        });
                                    }
                                    Ok::<_, PumasError>((mutation, destination, original))
                                })
                                .await??;
                            mutation.mark_started();
                            library.notify_metadata_projection_write(
                                &model_dir.join(METADATA_FILENAME),
                            );
                            let (written, kept) = context
                                .run_blocking("publish reclassification metadata", move || {
                                    let written = destination.write_model_metadata(&metadata);
                                    let kept = written.is_err()
                                        && matches!(
                                            destination.read_model_metadata(),
                                            Ok(Some(record)) if serde_json::to_value(&record)
                                                .is_ok_and(|record| record == original)
                                        );
                                    (written, kept)
                                })
                                .await?;
                            unchanged.store(kept, Ordering::Release);
                            written?;
                            library.index_model_dir(&model_dir).await?;
                            context
                                .run_blocking("settle reclassification metadata guard", move || {
                                    mutation.finish_success()
                                })
                                .await??;
                            Ok(result)
                        }
                        .await,
                    );
                    match outcome {
                        // The record is replaced in one step and before the
                        // index. The old one is still there, such as in a
                        // folder that Pumas cannot write to: nothing is half
                        // done, so this must not fail shutdown.
                        Err(error) if unchanged.load(Ordering::Acquire) => {
                            tracing::warn!("Could not update the record of {changed_id}: {error}");
                            Ok(Err(error))
                        }
                        outcome => outcome,
                    }
                },
            )
            .await?
    }

    #[allow(clippy::too_many_arguments)]
    async fn reclassify_model_relocation_owned(
        &self,
        old_model_id: String,
        old_dir: PathBuf,
        new_model_id: String,
        new_dir: PathBuf,
        original_metadata: ModelMetadata,
        mut metadata: ModelMetadata,
        current_type: String,
        new_type: String,
        new_family: String,
        authority: LibraryMutationAuthority,
        context: crate::api::RuntimeTaskContext,
        refusal: CustodyRefusal,
        unchanged: &AtomicBool,
    ) -> Result<Option<String>> {
        self.require_finalized_import_edit(&old_dir, Some(&original_metadata))?;
        let expected_publication = if original_metadata.import_publication.is_some() {
            self.index.get(&old_model_id)?
        } else {
            None
        };
        let mutation_index = self.index.clone();
        let claim_targets = [
            (old_model_id.clone(), old_dir.clone()),
            (new_model_id.clone(), new_dir.clone()),
        ];
        let relocation_root = authority.root().clone();
        let relocation_source_path = old_dir.clone();
        let relocation_target_path = new_dir.clone();
        let claimed = context
            .run_blocking("claim model reclassification", move || {
                let source_destination = relocation_root.resolve(&relocation_source_path)?;
                let target_destination = relocation_root.resolve(&relocation_target_path)?;
                let mutation = authority.acquire_move_noting(
                    &mutation_index,
                    &claim_targets,
                    &source_destination,
                    &target_destination,
                    &refusal,
                )?;
                let held_metadata = match source_destination.read_model_metadata() {
                    Ok(metadata) => metadata,
                    Err(error) => {
                        mutation.finish_unstarted()?;
                        return Err(error);
                    }
                };
                let Some(held_metadata) = held_metadata else {
                    mutation.finish_unstarted()?;
                    return Err(PumasError::Validation {
                        field: "model_library.mutation".into(),
                        message: "Reclassification source metadata disappeared".into(),
                    });
                };
                let (held, original) = match (
                    serde_json::to_value(&held_metadata),
                    serde_json::to_value(&original_metadata),
                ) {
                    (Ok(held), Ok(original)) => (held, original),
                    (Err(error), _) | (_, Err(error)) => {
                        mutation.finish_unstarted()?;
                        return Err(error.into());
                    }
                };
                if held != original {
                    mutation.finish_unstarted()?;
                    return Err(PumasError::Validation {
                        field: "model_library.mutation".into(),
                        message: "Reclassification source changed after preflight".into(),
                    });
                }
                Ok::<_, PumasError>((mutation, source_destination, target_destination, original))
            })
            .await?;
        let (mut mutation, source_destination, target_destination, original) = match claimed {
            Ok(claimed) => claimed,
            Err(error) => {
                // Nothing is touched yet. Only a claim could stay behind.
                let free = self
                    .index
                    .list_intent_model_deletion_claims()
                    .is_ok_and(|claims| {
                        !claims
                            .iter()
                            .any(|claim| [&old_model_id, &new_model_id].contains(&&claim.model_id))
                    });
                unchanged.store(free, Ordering::Release);
                return Err(error);
            }
        };
        unchanged.store(false, Ordering::Release);
        let rename_source = source_destination.clone();
        let rename_target = target_destination.clone();
        let moved = async {
            if !tokio::fs::try_exists(&old_dir).await? || tokio::fs::try_exists(&new_dir).await? {
                return Err(PumasError::Validation {
                    field: "model_library.mutation".into(),
                    message: "Reclassification paths changed while acquiring custody".into(),
                });
            }
            if !self.identity_is_free(&new_model_id)? {
                // A row at the target would make the index move drop the rows
                // that name this model; refuse before anything moves.
                return Err(stale_target_row(&new_model_id));
            }
            if let Some(expected) = &expected_publication {
                if serde_json::to_value(self.index.get(&old_model_id)?)?
                    != serde_json::to_value(Some(expected))?
                {
                    return Err(PumasError::Validation {
                        field: "import_publication".into(),
                        message: "Source publication generation changed before reclassification"
                            .into(),
                    });
                }
            }
            mutation.mark_started();
            context
                .run_blocking("move reclassified model", move || {
                    rename_source.rename_model_directory_noreplace(&rename_target)
                })
                .await?
        }
        .await;
        if let Err(error) = moved {
            let settled = context
                .run_blocking("settle failed model move", move || {
                    if mutation.started() {
                        if !source_destination.move_changed_nothing(&target_destination, &original)
                        {
                            return Ok(false);
                        }
                        // The move may have made the folder above the new place.
                        if let Err(error) = target_destination.remove_empty_parents() {
                            tracing::debug!("An empty folder of a failed move stays: {error}");
                        }
                    }
                    mutation.finish_unchanged()?;
                    Ok::<_, PumasError>(true)
                })
                .await??;
            unchanged.store(settled, Ordering::Release);
            return Err(error);
        }

        metadata.model_id = Some(new_model_id.clone());
        metadata.model_type = Some(normalize_name(&new_type));
        metadata.family = Some(normalize_name(&new_family));
        metadata.architecture_family = Some(normalize_name(&new_family));
        self.normalize_owned_move_metadata(&old_dir, &target_destination, &mut metadata)?;
        let moved_metadata = metadata.clone();
        let moved_destination = target_destination.clone();
        self.notify_metadata_projection_write(&new_dir.join(METADATA_FILENAME));
        context
            .run_blocking("write reclassified model metadata", move || {
                target_destination.write_model_metadata(&metadata)
            })
            .await??;
        if let Some(expected) = expected_publication {
            // Only a missing model that nobody recorded anything about is left.
            self.index.delete(&new_model_id)?;
            self.project_owned_import_move(&expected, &moved_destination, &moved_metadata)?;
        } else {
            self.settle_relocated_index(&old_model_id, &new_model_id, &new_dir, &moved_metadata)
                .await?;
        }
        // The move is published; parents it emptied are removed while the
        // claims are still held. A failure leaves only an empty directory.
        match context
            .run_blocking("remove emptied model parents", move || {
                source_destination.remove_empty_parents()
            })
            .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => tracing::warn!(
                "Reclassified {old_model_id}, but its emptied parent directories stay: {error}"
            ),
            Err(error) => tracing::warn!(
                "Reclassified {old_model_id}, but its emptied parent directories stay: {error}"
            ),
        }
        context
            .run_blocking("settle model reclassification claims", move || {
                mutation.finish_success()
            })
            .await??;
        self.notify_model_relocated(&old_model_id, &new_model_id)
            .await;

        tracing::info!(
            "Reclassified model: {} ({}) -> {} ({})",
            old_model_id,
            current_type,
            new_model_id,
            new_type
        );
        Ok(Some(new_model_id))
    }

    /// Move a relocated model's index identity. The rows that name it (metadata
    /// overlays and history, dependency bindings and their history, link
    /// exclusions) move with it in one transaction; then its projection is
    /// refreshed from the moved metadata.
    async fn settle_relocated_index(
        &self,
        old_model_id: &str,
        new_model_id: &str,
        new_dir: &Path,
        metadata: &ModelMetadata,
    ) -> Result<()> {
        // The relocation refused a stale row at the target before it moved
        // anything: only a missing model that nobody recorded anything about is
        // left there. Without the old row, a scan that saw the moved folder has
        // carried it over already, and the row at the target is the model's own.
        if self.index.get(old_model_id)?.is_some() {
            self.index.delete(new_model_id)?;
            let record = projection::metadata_to_record(new_model_id, new_dir, metadata);
            self.index
                .replace_model_id_preserving_references(old_model_id, &record)?;
        }
        self.index_model_dir(new_dir).await
    }

    /// Reclassify all models in the library: re-detect types and relocate directories.
    ///
    /// Scans every model, re-detects its type from file content, and moves
    /// any misclassified models to the correct directory.
    pub async fn reclassify_all_models(&self) -> Result<ReclassifyResult> {
        Ok(self.reclassify_all_models_yielding(false).await?.result)
    }

    /// [`Self::reclassify_all_models`] for a library pass, reporting whether a
    /// model it deferred waits for the library root's release. With `yields`
    /// (a background scan) it gives way to a user action waiting for the
    /// library root: the models it has not reached are deferred, and the
    /// scan's after-release pass reclassifies them.
    pub(crate) async fn reclassify_all_models_for_scan(
        &self,
        yields: bool,
    ) -> Result<ScanReclassification> {
        self.reclassify_all_models_yielding(yields).await
    }

    async fn reclassify_all_models_yielding(&self, yields: bool) -> Result<ScanReclassification> {
        tracing::info!("Reclassifying all models in library");

        let mut result = ReclassifyResult::default();
        let mut waits_for_root = false;
        let mut custody_held = Vec::new();
        // Collect model_dirs first to avoid iterator invalidation during moves
        let model_dirs = collect_model_dirs_async(self.clone()).await?;
        result.total = model_dirs.len();
        let authority = yields.then(|| self.mutation_authority().ok()).flatten();
        let yield_to_user = || {
            authority.as_ref().is_some_and(|authority| {
                super::library_activity::should_yield_to_user(authority.root())
            })
        };

        for model_dir in &model_dirs {
            if let Some(model_id) = self.get_model_id(model_dir) {
                // A user action waiting for the library goes first: the
                // models left are deferred, as a busy root defers them.
                if yield_to_user() {
                    tracing::debug!(
                        "Deferred reclassifying {}: a user action is waiting for the library root",
                        model_id
                    );
                    result.deferred.push((
                        model_id,
                        "A user action is waiting for the library root; reclassified after it"
                            .to_string(),
                    ));
                    waits_for_root = true;
                    continue;
                }
                let refusal = CustodyRefusal::default();
                match self
                    .reclassify_model_noting(&model_id, ReclassifyPlacement::KeepBucket, &refusal)
                    .await
                {
                    Ok(Some(new_id)) => {
                        result.reclassified += 1;
                        result.changes.push((model_id, new_id));
                    }
                    Ok(None) => { /* unchanged */ }
                    // Refused once the change held the library root, so by
                    // download custody: of the model's folder or its
                    // relocation target (a queued, paused or running
                    // download, a resolution awaiting confirmation) or a
                    // quarantine. The root's release does not end that, so
                    // the scan reports the custody held, to be waited on
                    // until it ends, instead of waiting for the root.
                    Err(PumasError::DownloadRootBusy) if refusal.held_targets().is_some() => {
                        tracing::debug!(
                            "Deferred reclassifying {}: download custody holds the model",
                            model_id
                        );
                        result.deferred.push((
                            model_id,
                            "Download custody holds the model; it can be reclassified once that custody ends"
                                .to_string(),
                        ));
                        custody_held.extend(refusal.held_targets());
                    }
                    // Refused before it could take the library root: a
                    // download holds the root, and its release ends this.
                    Err(PumasError::DownloadRootBusy) => {
                        tracing::info!(
                            "Deferred reclassifying {}: a download holds the library root",
                            model_id
                        );
                        result.deferred.push((
                            model_id,
                            "A download holds the library root; reclassified after it finishes"
                                .to_string(),
                        ));
                        waits_for_root = true;
                    }
                    Err(e) => {
                        tracing::warn!("Failed to reclassify {}: {}", model_id, e);
                        result.errors.push((model_id, e.to_string()));
                    }
                }
            }
        }

        tracing::info!(
            "Reclassify complete: {}/{} reclassified, {} deferred, {} errors",
            result.reclassified,
            result.total,
            result.deferred.len(),
            result.errors.len()
        );

        Ok(ScanReclassification {
            result,
            waits_for_root,
            custody_held,
        })
    }

    /// The deferrals in `held` (each the targets download custody refused)
    /// that custody still holds. A deferral whose custody cannot be read is
    /// left out, as ended, so a pass retries it and reports what it meets.
    pub(crate) async fn custody_still_held(
        &self,
        held: Vec<MutationTargets>,
    ) -> Vec<MutationTargets> {
        let Ok(authority) = self.mutation_authority() else {
            return Vec::new();
        };
        self.store_lifetime
            .spawn_blocking(move || {
                let Ok(holds) = authority.download_custody_holds_each(&held) else {
                    return Vec::new();
                };
                held.into_iter()
                    .zip(holds)
                    .filter_map(|(targets, holds)| holds.then_some(targets))
                    .collect()
            })
            .await
            .unwrap_or_default()
    }

    /// The IDs that changes which did not finish still claim, each with the
    /// reason why Pumas changes nothing there. Fails while the library is in
    /// use, since the claims can belong to a change that runs.
    pub(crate) fn unfinished_changes(&self) -> Result<Vec<(String, String)>> {
        let _grant = self
            .mutation_authority()?
            .root()
            .try_acquire_execution_grant()?;
        let claims = self.index.list_intent_model_deletion_claims()?;
        Ok(claims
            .into_iter()
            .map(|claim| {
                let reason = left_claim_reason(&claim.model_id);
                (claim.model_id, reason)
            })
            .collect())
    }

    /// Cleanup duplicate model directories that share the same repo_id.
    ///
    /// The pass is conservative:
    /// - metadata-only duplicate stubs are removed automatically
    /// - byte-identical duplicate payload directories are deduped automatically
    /// - non-identical payload collisions are preserved and reported
    ///
    /// The retained entry is re-indexed and metadata `model_id` is normalized to path.
    pub fn cleanup_duplicate_repo_entries(&self) -> Result<DuplicateRepoCleanupReport> {
        self.cleanup_duplicate_repo_entries_noting(None)
    }

    /// [`Self::cleanup_duplicate_repo_entries`]. Given `custody_held`, a
    /// group download custody holds is left unresolved instead of failing
    /// the cleanup there: its targets are added to `custody_held`, to be
    /// cleaned up once that custody ends. A held library root still fails
    /// the cleanup.
    pub(crate) fn cleanup_duplicate_repo_entries_noting(
        &self,
        mut custody_held: Option<&mut Vec<MutationTargets>>,
    ) -> Result<DuplicateRepoCleanupReport> {
        let authority = self.mutation_authority()?;
        let root_grant = Arc::new(authority.root().try_acquire_execution_grant()?);
        let mut report = DuplicateRepoCleanupReport::default();
        let mut mutated = false;
        let mut by_repo: HashMap<String, Vec<DuplicateRepoEntry>> = HashMap::new();
        let model_dirs: Vec<PathBuf> = self.model_dirs().collect();
        // The library root is held, so no running change owns these claims.
        let left_claims = self
            .index
            .list_intent_model_deletion_claims()?
            .into_iter()
            .map(|claim| claim.model_id)
            .collect::<HashSet<_>>();

        for model_dir in model_dirs {
            let Some(model_id) = self.get_model_id(&model_dir) else {
                continue;
            };
            let destination = authority.root().resolve(&model_dir)?;
            let Some(metadata) = destination.read_model_metadata()? else {
                continue;
            };

            let Some(repo_key) = normalized_repo_key_from_metadata(&metadata) else {
                continue;
            };
            match self.require_finalized_import_edit(&model_dir, Some(&metadata)) {
                Ok(()) => {}
                Err(PumasError::Validation { field, message })
                    if field == "import_publication" || field == ANOTHER_MODELS_FOLDER =>
                {
                    let error = PumasError::Validation { field, message };
                    tracing::warn!(model_id, path = %model_dir.display(), %error, "Duplicate cleanup left a model as it is");
                    report.blocked_models.push((model_id, error.to_string()));
                    continue;
                }
                Err(error) => return Err(error),
            }
            if let Some(refusal) = self.volume_refusal(&model_id)? {
                tracing::info!(
                    model_id,
                    reason = refusal.reason,
                    "Duplicate cleanup passes over a model that waits for its volume"
                );
                continue;
            }
            let payload_file_count = count_payload_files_in_model_dir(&model_dir);
            let payload_size_bytes = payload_size_bytes_in_model_dir(&model_dir);
            let download_incomplete = metadata.match_source.as_deref() == Some("download_partial")
                || download_projection_status(&model_dir, &metadata).incomplete;
            let artifact_key = duplicate_artifact_key_from_metadata(&metadata);

            by_repo
                .entry(repo_key)
                .or_default()
                .push(DuplicateRepoEntry {
                    model_id,
                    model_dir,
                    path_type: metadata
                        .model_id
                        .as_deref()
                        .and_then(|id| id.split('/').next())
                        .unwrap_or("unknown")
                        .to_string(),
                    metadata_type: metadata.model_type.unwrap_or_else(|| "unknown".to_string()),
                    artifact_key,
                    payload_file_count,
                    payload_size_bytes,
                    download_incomplete,
                });
        }

        for repo_entries in by_repo.values() {
            for mut entries in duplicate_entry_groups(repo_entries) {
                if entries.len() <= 1 {
                    continue;
                }
                report.duplicate_repo_groups += 1;

                entries.sort_by(|a, b| {
                    duplicate_preference_score(b)
                        .cmp(&duplicate_preference_score(a))
                        .then_with(|| a.model_id.cmp(&b.model_id))
                });

                let Some(preferred) = entries.first().cloned() else {
                    continue;
                };
                // One such model must not stop the scan of all the others.
                let claimed = entries
                    .iter()
                    .filter(|entry| left_claims.contains(&entry.model_id))
                    .map(|entry| (entry.model_id.clone(), left_claim_reason(&entry.model_id)))
                    .collect::<Vec<_>>();
                if !claimed.is_empty() {
                    tracing::debug!(
                        "Duplicate cleanup passes over the copies of {}: an earlier change of one did not finish",
                        preferred.model_id
                    );
                    report.blocked_models.extend(claimed);
                    report.unresolved_duplicate_dirs += entries.len() - 1;
                    report.unresolved_duplicate_groups += 1;
                    continue;
                }
                let claim_targets = entries
                    .iter()
                    .map(|entry| (entry.model_id.clone(), entry.model_dir.clone()))
                    .collect::<Vec<_>>();
                let refusal = CustodyRefusal::default();
                let mut mutation = match authority.acquire_under_grant_noting(
                    &self.index,
                    &claim_targets,
                    root_grant.clone(),
                    &refusal,
                ) {
                    Ok(mutation) => mutation,
                    Err(PumasError::DownloadRootBusy)
                        if custody_held.is_some() && refusal.held_targets().is_some() =>
                    {
                        tracing::debug!(
                            "Duplicate cleanup left {} copies of {} while download custody holds them",
                            entries.len(),
                            preferred.model_id
                        );
                        report.unresolved_duplicate_dirs += entries.len() - 1;
                        report.unresolved_duplicate_groups += 1;
                        if let Some(held) = custody_held.as_mut() {
                            held.extend(refusal.held_targets());
                        }
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                mutation.mark_started();
                let mut unresolved = false;

                // Before a copy is judged by its records, and before the old ID
                // in its metadata is gone.
                let mut waits = false;
                for entry in entries.iter().filter(|entry| entry.model_dir.exists()) {
                    let folder = authority.root().resolve(&entry.model_dir)?;
                    if let Some(metadata) = folder.read_model_metadata()? {
                        match self.carry_records_of_moved_folder(
                            &entry.model_id,
                            &entry.model_dir,
                            &metadata,
                        ) {
                            Ok(carried) => mutated |= carried,
                            Err(error) if is_volume_refusal(&error) => {
                                tracing::info!(model_id = entry.model_id, %error, "Duplicate cleanup passes over a model that waits for its volume");
                                waits = true;
                            }
                            Err(error) => return Err(error),
                        }
                    }
                }
                if waits {
                    report.unresolved_duplicate_dirs += entries.len() - 1;
                    report.unresolved_duplicate_groups += 1;
                    mutation.finish_success()?;
                    continue;
                }

                for duplicate in entries.iter().skip(1) {
                    if !duplicate.model_dir.exists() {
                        if let Some(record) = self.index.get(&duplicate.model_id)? {
                            mutated |=
                                self.mark_files_missing(&record, "its folder is not there")?;
                        }
                        continue;
                    }

                    let same_artifact = preferred.artifact_key.is_some()
                        && preferred.artifact_key == duplicate.artifact_key;
                    if same_artifact
                        && preferred.download_incomplete
                        && duplicate.download_incomplete
                    {
                        // A safe partial merge needs held per-file source and
                        // destination capabilities. Preserve both entries until
                        // that narrower operation exists.
                        unresolved = true;
                        report.unresolved_duplicate_dirs += 1;
                        continue;
                    }

                    // A copy whose payload is placed on another volume is
                    // never removed here: its volume may be offline, which
                    // would make it look empty or incomplete, and removing
                    // it would orphan the placed bytes. Delete it
                    // explicitly instead.
                    if crate::model_library::volumes::placement::has_placed_payload(
                        &duplicate.model_dir,
                    ) {
                        unresolved = true;
                        report.unresolved_duplicate_dirs += 1;
                        continue;
                    }

                    // Only a person removes one of two copies on different
                    // volumes.
                    if duplicate.payload_file_count > 0
                        && crate::model_library::volumes::placement::has_placed_payload(
                            &preferred.model_dir,
                        )
                    {
                        unresolved = true;
                        report.unresolved_duplicate_dirs += 1;
                        continue;
                    }

                    // What a person recorded about this copy would go with it.
                    if self.index.holds_person_records(&duplicate.model_id)? {
                        unresolved = true;
                        report.unresolved_duplicate_dirs += 1;
                        continue;
                    }

                    let removable = if duplicate.payload_file_count == 0
                        || (duplicate.download_incomplete && !preferred.download_incomplete)
                        || (same_artifact && duplicate.download_incomplete)
                    {
                        true
                    } else if preferred.payload_file_count == 0 {
                        // Preferred candidate should normally be payload-bearing due score ordering.
                        false
                    } else {
                        directories_have_identical_contents(
                            &duplicate.model_dir,
                            &preferred.model_dir,
                        )?
                    };

                    if removable {
                        mutated |= self.index.delete(&duplicate.model_id)?;
                        authority
                            .root()
                            .resolve(&duplicate.model_dir)?
                            .remove_model_directory_all()?;
                        report.removed_duplicate_dirs += 1;
                    } else {
                        unresolved = true;
                        report.unresolved_duplicate_dirs += 1;
                    }
                }

                for retained in &entries {
                    if !retained.model_dir.exists() {
                        continue;
                    }
                    let destination = authority.root().resolve(&retained.model_dir)?;
                    let Some(mut metadata) = destination.read_model_metadata()? else {
                        continue;
                    };
                    let expected_index = self.index.get(&retained.model_id)?;
                    if metadata.model_id.as_deref() != Some(&retained.model_id) {
                        metadata.model_id = Some(retained.model_id.clone());
                        metadata.updated_date = Some(chrono::Utc::now().to_rfc3339());
                        self.notify_metadata_projection_write(
                            &retained.model_dir.join(METADATA_FILENAME),
                        );
                        destination.write_model_metadata(&metadata)?;
                        mutated = true;
                        report.normalized_metadata_ids += 1;
                    }
                    if retained.model_id == preferred.model_id {
                        let record =
                            metadata_to_record(&retained.model_id, &retained.model_dir, &metadata);
                        match self
                            .index
                            .upsert_projection_if_unchanged(&record, expected_index.as_ref())
                        {
                            Ok(commit) => mutated |= commit.changed(),
                            // Its volume left since it was asked above.
                            Err(error) if is_volume_refusal(&error) => unresolved = true,
                            Err(error) => return Err(error),
                        }
                    }
                }

                if unresolved {
                    report.unresolved_duplicate_groups += 1;
                }
                mutation.finish_success()?;
            }
        }

        if mutated {
            self.index.checkpoint_wal()?;
        }
        report
            .blocked_models
            .sort_by(|left, right| left.0.cmp(&right.0));
        Ok(report)
    }
}

async fn translate_model_type_hint(
    index: ModelIndex,
    model_type_hint: String,
) -> Result<Option<String>> {
    tokio::task::spawn_blocking(move || index.resolve_model_type_hint(&model_type_hint))
        .await
        .map_err(|err| {
            PumasError::Other(format!(
                "Failed to join HF model-type translation task: {}",
                err
            ))
        })?
}

async fn load_model_metadata_async(
    library: ModelLibrary,
    model_dir: PathBuf,
) -> Result<Option<ModelMetadata>> {
    library
        .clone()
        .run_import_blocking("import library metadata effect", move || {
            library.load_metadata(&model_dir)
        })
        .await
        .map_err(|err| PumasError::Other(format!("Failed to join metadata load task: {}", err)))?
}

async fn load_effective_metadata_by_id_async(
    library: ModelLibrary,
    model_id: String,
) -> Result<Option<ModelMetadata>> {
    library
        .clone()
        .run_import_blocking("import library metadata effect", move || {
            library.load_effective_metadata_by_id(&model_id)
        })
        .await
        .map_err(|err| {
            PumasError::Other(format!(
                "Failed to join effective metadata load task: {}",
                err
            ))
        })?
}

async fn load_baseline_metadata_value_async(
    library: ModelLibrary,
    model_id: String,
    model_dir: PathBuf,
) -> Result<Value> {
    tokio::task::spawn_blocking(move || library.load_baseline_metadata_value(&model_id, &model_dir))
        .await
        .map_err(|err| {
            PumasError::Other(format!(
                "Failed to join baseline metadata load task: {}",
                err
            ))
        })?
}

/// One rewrite of a model's `metadata.json`: the stored document and the one
/// written in its place. A key of `before` that is absent from `after` is
/// dropped by the rewrite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MetadataRewrite {
    /// The stored document, `None` when there was none.
    pub before: Option<Value>,
    pub after: Value,
}

/// What a metadata projection does with the document it computes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MetadataProjectionEffect {
    Write,
    /// Write, and return the rewrite.
    WriteReporting,
    /// Return the rewrite that `WriteReporting` would make; write nothing.
    Preview,
}

async fn save_metadata_projection_async(
    library: ModelLibrary,
    model_dir: PathBuf,
    metadata: ModelMetadata,
) -> Result<()> {
    project_metadata_async(
        library,
        model_dir,
        metadata,
        MetadataProjectionEffect::Write,
    )
    .await
    .map(|_| ())
}

/// Normalize `metadata` for `model_dir` and, unless it equals the stored
/// record, write it (or, for a preview, only report it). Every effect runs the
/// same checks, so a preview fails where the write would.
async fn project_metadata_async(
    library: ModelLibrary,
    model_dir: PathBuf,
    metadata: ModelMetadata,
    effect: MetadataProjectionEffect,
) -> Result<Option<MetadataRewrite>> {
    library.clone().run_import_blocking("import library metadata effect", move || {
        let mut normalized = metadata;
        if let Some(model_id) = library.get_model_id(&model_dir) {
            normalized.model_id = Some(model_id);
        }
        library.normalize_metadata_projection(&mut normalized)?;
        library.require_finalized_import_edit(&model_dir, None)?;
        let existing = library.load_metadata(&model_dir)?;
        library.require_finalized_import_edit(&model_dir, existing.as_ref())?;
        if library.import_receipt_claimed(&model_dir)?
            && existing.as_ref().is_none_or(|value| value.import_publication.is_none())
        {
            return Err(PumasError::Validation { field: "import_publication".into(), message: "A copied-import receipt requires explicit diagnosis; metadata refresh cannot erase its publication identity".into() });
        }
        ensure_import_publication_unchanged(existing.as_ref(), &normalized)?;
        let active_bindings = normalized.model_id.as_deref().map(|model_id| {
            library.index.list_active_model_dependency_bindings(model_id, None)
        }).transpose()?.unwrap_or_default();
        apply_recommended_backend_hint(&mut normalized, &active_bindings);
        let after = serde_json::to_value(&normalized)?;
        if let Some(existing) = &existing {
            if serde_json::to_value(existing)? == after {
                return Ok(None);
            }
        }
        // Checked here, not only in the write, so a preview fails where the
        // write would.
        if normalized.import_publication.is_some() {
            super::download_recovery::require_import_document_size(&normalized)?;
        }
        let path = model_dir.join(METADATA_FILENAME);
        let rewrite = match effect {
            MetadataProjectionEffect::Write => None,
            MetadataProjectionEffect::WriteReporting | MetadataProjectionEffect::Preview => {
                Some(MetadataRewrite {
                    before: atomic_read_json::<Value>(&path)?,
                    after,
                })
            }
        };
        if effect != MetadataProjectionEffect::Preview {
            // Before the old ID in the metadata of a hand-moved folder is gone.
            if let (Some(model_id), Some(existing)) = (normalized.model_id.as_deref(), &existing) {
                library.carry_records_of_moved_folder(model_id, &model_dir, existing)?;
            }
            library.write_metadata_projection(&path, &normalized)?;
        }
        Ok(rewrite)
    }).await?
}

/// Ordinary metadata editing and refresh cannot manufacture producer-owned
/// copied-import confirmation, clear its gate, or advance Pending to Ready.
fn ensure_import_publication_unchanged(
    existing: Option<&ModelMetadata>,
    next: &ModelMetadata,
) -> Result<()> {
    let previous = existing.and_then(|metadata| metadata.import_publication.as_ref());
    if previous != next.import_publication.as_ref()
        || previous.is_some_and(|_| {
            existing.is_some_and(|existing| {
                existing.import_state != next.import_state
                    || existing.validation_state != next.validation_state
            })
        })
    {
        return Err(PumasError::Validation {
            field: "import_publication".into(),
            message: "Copied import publication state is producer-owned; metadata edits and refresh cannot confirm, replace or clear it".into(),
        });
    }
    Ok(())
}

async fn save_overrides_projection_async(
    lifetime: crate::platform::store_lifetime::StoreLifetime,
    model_dir: PathBuf,
    overrides: ModelOverrides,
) -> Result<()> {
    lifetime
        .spawn_blocking(move || {
            let path = model_dir.join(OVERRIDES_FILENAME);
            atomic_write_json(&path, &overrides, false)
        })
        .await
        .map_err(|err| {
            PumasError::Other(format!(
                "Failed to join overrides projection save task: {}",
                err
            ))
        })?
}

async fn resolve_local_model_type_with_persisted_hints_async(
    index: ModelIndex,
    library_root: PathBuf,
    model_dir: PathBuf,
    metadata: ModelMetadata,
    file_type_info: Option<ModelTypeInfo>,
) -> Result<ModelTypeResolution> {
    tokio::task::spawn_blocking(move || {
        resolve_local_model_type_with_persisted_hints(
            &index,
            &library_root,
            &model_dir,
            &metadata,
            file_type_info.as_ref(),
        )
    })
    .await
    .map_err(|err| {
        PumasError::Other(format!(
            "Failed to join redetect model-type resolution task: {}",
            err
        ))
    })?
}

async fn refresh_external_metadata_validation_async(
    metadata: ModelMetadata,
) -> Result<(bool, ModelMetadata)> {
    tokio::task::spawn_blocking(move || {
        let mut metadata = metadata;
        let changed = refresh_external_metadata_validation(&mut metadata);
        (changed, metadata)
    })
    .await
    .map_err(|err| {
        PumasError::Other(format!(
            "Failed to join external metadata validation task: {}",
            err
        ))
    })
}

async fn apply_custom_runtime_metadata_projection_async(
    library: ModelLibrary,
    model_id: String,
    model_dir: PathBuf,
    metadata: ModelMetadata,
) -> Result<(Option<CustomRuntimeProjection>, ModelMetadata)> {
    tokio::task::spawn_blocking(move || {
        let mut metadata = metadata;
        let projection =
            library.apply_custom_runtime_metadata_projection(&model_id, &model_dir, &mut metadata);
        (projection, metadata)
    })
    .await
    .map_err(|err| {
        PumasError::Other(format!(
            "Failed to join custom runtime projection task: {}",
            err
        ))
    })
}

async fn calculate_total_size_async(model_dirs: Vec<PathBuf>) -> Result<u64> {
    tokio::task::spawn_blocking(move || {
        let mut total = 0_u64;

        for model_dir in model_dirs {
            let entries = WalkDir::new(&model_dir)
                .into_iter()
                .filter_entry(|entry| entry.file_name() != super::card_media::CARD_MEDIA_DIR);
            for entry in entries.filter_map(|e| e.ok()) {
                if entry.file_type().is_file() {
                    let filename = entry.file_name().to_string_lossy();
                    if filename == METADATA_FILENAME || filename == OVERRIDES_FILENAME {
                        continue;
                    }
                    if let Ok(meta) = entry.metadata() {
                        total += meta.len();
                    }
                }
            }
        }

        Ok(total)
    })
    .await
    .map_err(|err| {
        PumasError::Other(format!(
            "Failed to join total size calculation task: {}",
            err
        ))
    })?
}

async fn collect_model_dirs_async(library: ModelLibrary) -> Result<Vec<PathBuf>> {
    tokio::task::spawn_blocking(move || library.model_dirs().collect())
        .await
        .map_err(|err| {
            PumasError::Other(format!(
                "Failed to join model directory enumeration task: {}",
                err
            ))
        })
}

async fn path_is_symlink_async(path: &Path) -> Result<bool> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(metadata) => Ok(metadata.file_type().is_symlink()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(PumasError::io_with_path(err, path)),
    }
}

impl ModelLibrary {
    async fn prepare_index_projection_async(
        &self,
        model_dir: &Path,
    ) -> Result<PreparedIndexProjection> {
        let model_id = self
            .get_model_id(model_dir)
            .ok_or_else(|| PumasError::Other("Model directory has no library ID".into()))?;
        let mut expected = self.index.get(&model_id)?;
        let mut metadata = load_model_metadata_async(self.clone(), model_dir.to_path_buf())
            .await?
            .ok_or_else(|| PumasError::ModelNotFound {
                model_id: model_dir.display().to_string(),
            })?;
        if self
            .follow_moved_folder(&model_id, model_dir, &mut metadata)
            .await?
        {
            expected = self.index.get(&model_id)?;
        } else if let Some(other) = self.another_models_folder(&model_id, model_dir, &metadata)? {
            return Err(Self::another_models_folder_error(&model_id, &other));
        }
        let mut publication_grant = self
            .protect_unacknowledged_publication_observation(expected.as_ref(), Some(&metadata))?;
        if publication_grant.is_some() {
            expected = self.index.get(&model_id)?;
            metadata = load_model_metadata_async(self.clone(), model_dir.to_path_buf())
                .await?
                .ok_or_else(|| PumasError::ModelNotFound {
                    model_id: model_dir.display().to_string(),
                })?;
            if expected
                .as_ref()
                .is_some_and(|record| crate::models::copied_import_ready_value(&record.metadata))
            {
                // The producer completed before exclusion was acquired. Its
                // acknowledged row now has the ordinary Ready/CAS protection.
                publication_grant = None;
            }
        }

        self.preserve_pending_import_index(&model_id, &mut metadata)?;
        if cold_import_observation_unadoptable(expected.as_ref(), &metadata) {
            return Err(PumasError::Validation {
                field: "import_publication".into(),
                message: "Copied publication could not be verified; left unadopted for diagnosis"
                    .into(),
            });
        }
        if !metadata.copied_import_ready() {
            // Discovery may expose Pending diagnostically, but never promotes it,
            // creates execution bindings or rewrites its producer-owned state.
            return Ok(PreparedIndexProjection {
                expected,
                model_id: model_id.clone(),
                record: metadata_to_record(&model_id, model_dir, &metadata),
                metadata,
                projection: None,
                metadata_changed: false,
                _publication_grant: publication_grant,
            });
        }
        let mut metadata_changed = normalize_library_owned_bundle_paths(model_dir, &mut metadata);
        if is_external_reference(&metadata) {
            let (validation_changed, refreshed_metadata) =
                refresh_external_metadata_validation_async(metadata).await?;
            metadata = refreshed_metadata;
            metadata_changed |= validation_changed;
        }
        metadata_changed |= apply_task_projection_from_persisted_evidence(&mut metadata);

        let (projection, projected_metadata) = apply_custom_runtime_metadata_projection_async(
            self.clone(),
            model_id.clone(),
            model_dir.to_path_buf(),
            metadata,
        )
        .await?;
        metadata = projected_metadata;
        metadata_changed |= projection
            .as_ref()
            .is_some_and(|projection| projection.metadata_changed);

        let mut record = metadata_to_record(&model_id, model_dir, &metadata);
        let metadata_type_missing = metadata
            .model_type
            .as_deref()
            .map(str::trim)
            .map(str::is_empty)
            .unwrap_or(true);
        if metadata_type_missing {
            if let Some(existing) = self.index.get(&model_id)? {
                record.model_type = existing.model_type;
            }
        }

        Ok(PreparedIndexProjection {
            expected,
            model_id,
            metadata,
            record,
            projection,
            metadata_changed,
            _publication_grant: publication_grant,
        })
    }

    async fn persist_index_projection(
        &self,
        model_dir: &Path,
        mut prepared: PreparedIndexProjection,
    ) -> Result<bool> {
        // A cold copied asset must have passed complete receipt verification
        // and obtained its conditional index admission before ordinary edits.
        // This preserves normal path/runtime projection for identity-safe moves.
        if prepared.expected.is_none()
            && prepared.metadata.import_publication.is_some()
            && prepared.metadata.copied_import_ready()
            && prepared.metadata_changed
        {
            let admission = self
                .index
                .upsert_projection_if_unchanged(&prepared.record, None)?;
            if admission == crate::index::ProjectionCommit::Conflict {
                return Ok(false);
            }
            prepared.expected = Some(prepared.record.clone());
            // Admission is now acknowledged Ready. Ordinary metadata refresh
            // follows its existing ownership path; no discovery grant is left
            // solely in a cancellable future while that write runs elsewhere.
            prepared._publication_grant = None;
        }
        if prepared.metadata_changed {
            self.save_metadata(model_dir, &prepared.metadata).await?;
            if let Some(updated) =
                load_model_metadata_async(self.clone(), model_dir.to_path_buf()).await?
            {
                prepared.metadata = updated;
            }
            prepared.record = metadata_to_record(&prepared.model_id, model_dir, &prepared.metadata);
            let metadata_type_missing = prepared
                .metadata
                .model_type
                .as_deref()
                .map(str::trim)
                .map(str::is_empty)
                .unwrap_or(true);
            if metadata_type_missing {
                if let Some(existing) = self.index.get(&prepared.model_id)? {
                    prepared.record.model_type = existing.model_type;
                }
            }
        }

        self.validate_import_effect_async(model_dir).await?;
        let outcome = self
            .index
            .upsert_projection_if_unchanged(&prepared.record, prepared.expected.as_ref())?;
        if outcome == crate::index::ProjectionCommit::Conflict {
            return Ok(false);
        }
        // The guarded observation is committed. Any subsequent Ready metadata
        // or binding work follows the existing acknowledged projection path.
        prepared._publication_grant = None;
        let mut mutated = outcome.changed();
        if let Some(projection) = prepared.projection.as_ref() {
            mutated |= self.ensure_custom_runtime_binding(&prepared.model_id, projection)?;
            mutated |= self
                .sync_active_dependency_projection(model_dir, &prepared.model_id)
                .await?;
        }
        Ok(mutated)
    }

    async fn sync_active_dependency_projection(
        &self,
        model_dir: &Path,
        model_id: &str,
    ) -> Result<bool> {
        let expected = self.index.get(model_id)?;
        let Some(mut metadata) =
            load_model_metadata_async(self.clone(), model_dir.to_path_buf()).await?
        else {
            return Ok(false);
        };
        let before = serde_json::to_value(&metadata).unwrap_or(Value::Null);
        self.project_active_dependency_refs(model_id, &mut metadata)?;
        let after = serde_json::to_value(&metadata).unwrap_or(Value::Null);
        if before == after {
            return Ok(false);
        }

        self.save_metadata(model_dir, &metadata).await?;

        let mut record = metadata_to_record(model_id, model_dir, &metadata);
        let metadata_type_missing = metadata
            .model_type
            .as_deref()
            .map(str::trim)
            .map(str::is_empty)
            .unwrap_or(true);
        if metadata_type_missing {
            if let Some(existing) = self.index.get(model_id)? {
                record.model_type = existing.model_type;
            }
        }

        Ok(self
            .index
            .upsert_projection_if_unchanged(&record, expected.as_ref())?
            .changed())
    }

    fn custom_runtime_binding_is_current(
        &self,
        model_id: &str,
        projection: &CustomRuntimeProjection,
    ) -> Result<bool> {
        let (profile_id, profile_version, backend_key) = runtime_binding_expectation(projection);
        if !self
            .index
            .dependency_profile_exists(profile_id, profile_version)?
        {
            return Ok(false);
        }

        let Some(existing) = self
            .index
            .get_model_dependency_binding(&projection.binding_id)?
        else {
            return Ok(false);
        };

        Ok(runtime_binding_matches(
            &existing,
            model_id,
            profile_id,
            profile_version,
            Some(backend_key),
            Some("model-runtime-autobind"),
        ))
    }

    fn write_metadata_projection(&self, path: &Path, metadata: &ModelMetadata) -> Result<()> {
        if metadata.import_publication.is_some() {
            super::download_recovery::require_import_document_size(metadata)?;
        }
        self.notify_metadata_projection_write(path);
        if let Some(guard) = &self.import_guard {
            let model_dir = path
                .parent()
                .ok_or_else(|| authority_unavailable("import metadata has no parent"))?;
            return guard.write_metadata(model_dir, metadata);
        }
        atomic_write_json(path, metadata, true)
    }

    /// An owned move that maintains the index itself must not reach the
    /// watcher as an external change at its destination.
    pub(crate) fn notify_owned_move_destination(&self, model_dir: &Path) {
        self.notify_metadata_projection_write(&model_dir.join(METADATA_FILENAME));
    }

    /// Files this library places in a model directory and indexes itself
    /// (companion backfill) must not reach the watcher as an external
    /// change, or its reconcile of the model would contend for the library
    /// with the placement that follows.
    pub(crate) fn notify_owned_model_write(&self, model_dir: &Path) {
        self.notify_metadata_projection_write(&model_dir.join(METADATA_FILENAME));
    }

    /// Tell the watcher that this library wrote `path` (a model's metadata
    /// file), so the write and its directory are not treated as external.
    fn notify_metadata_projection_write(&self, path: &Path) {
        let notifier = match self.metadata_write_notifier.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        };
        if let Some(notifier) = notifier {
            notifier(path.to_path_buf());
        }
    }
}

fn mark_import_unavailable(
    metadata: &mut ModelMetadata,
    model_dir: &Path,
    code: &str,
    message: &str,
) {
    metadata.import_state = Some(crate::models::ImportState::Pending);
    metadata.validation_state = Some(AssetValidationState::Invalid);
    metadata.validation_errors = Some(vec![crate::models::AssetValidationError {
        code: code.into(),
        message: message.into(),
        path: Some(model_dir.display().to_string()),
    }]);
}

fn cold_import_observation_unadoptable(
    expected: Option<&ModelRecord>,
    metadata: &ModelMetadata,
) -> bool {
    expected.is_none()
        && metadata
            .import_publication
            .as_ref()
            .is_some_and(|identity| identity.confirmed)
        && !metadata.copied_import_ready()
}

struct PreparedIndexProjection {
    expected: Option<ModelRecord>,
    model_id: String,
    metadata: ModelMetadata,
    record: ModelRecord,
    projection: Option<CustomRuntimeProjection>,
    metadata_changed: bool,
    _publication_grant: Option<crate::model_library::RootExecutionGrant>,
}

fn runtime_binding_expectation(
    projection: &CustomRuntimeProjection,
) -> (&'static str, i64, &'static str) {
    match projection.kind {
        CustomRuntimeKind::Kittentts => (
            KITTENTTS_PROFILE_ID,
            KITTENTTS_PROFILE_VERSION,
            KITTENTTS_BACKEND_KEY,
        ),
        CustomRuntimeKind::SdTurboDiffusers => (
            SD_TURBO_PROFILE_ID,
            SD_TURBO_PROFILE_VERSION,
            SD_TURBO_BACKEND_KEY,
        ),
    }
}

/// A library scan's reclassification, and what the models it deferred wait
/// for: the library root's release, or the end of download custody.
#[derive(Debug, Default)]
pub(crate) struct ScanReclassification {
    pub(crate) result: ReclassifyResult,
    /// A model was deferred because the library root was held or a user
    /// action was waiting for it. Models deferred only by download custody
    /// leave this false: the root's release does not end that custody.
    pub(crate) waits_for_root: bool,
    /// For each model deferred by download custody, the targets custody
    /// held when it refused the change (the model, and a relocation's
    /// target). The model can be reclassified once custody holds none.
    pub(crate) custody_held: Vec<MutationTargets>,
}

/// Result of a library-wide reclassification operation.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ReclassifyResult {
    /// Total number of models scanned.
    pub total: usize,
    /// Number of models that were reclassified and moved.
    pub reclassified: usize,
    /// List of (old_model_id, new_model_id) for reclassified models.
    pub changes: Vec<(String, String)>,
    /// List of (model_id, error_message) for models that failed.
    pub errors: Vec<(String, String)>,
    /// List of (model_id, reason) for models left for a later pass, such as
    /// while a download holds the library root.
    #[serde(default)]
    pub deferred: Vec<(String, String)>,
}

/// Report for duplicate repo_id cleanup pass.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct DuplicateRepoCleanupReport {
    /// Number of repo_id groups with >1 model directory.
    pub duplicate_repo_groups: usize,
    /// Number of duplicate directories removed.
    pub removed_duplicate_dirs: usize,
    /// Number of duplicate directories that require manual resolution.
    pub unresolved_duplicate_dirs: usize,
    /// Number of repo_id groups that still have unresolved duplicates.
    pub unresolved_duplicate_groups: usize,
    /// Number of metadata files whose `model_id` was normalized to on-disk path.
    pub normalized_metadata_ids: usize,
    /// Eligible model IDs retained because copied publication is not finalized,
    /// or because an earlier change did not finish, with the actionable
    /// per-model refusal. These are not removed duplicates.
    #[serde(default)]
    pub blocked_models: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
struct DuplicateRepoEntry {
    model_id: String,
    model_dir: PathBuf,
    path_type: String,
    metadata_type: String,
    artifact_key: Option<String>,
    payload_file_count: usize,
    payload_size_bytes: u64,
    download_incomplete: bool,
}

#[derive(Debug, Clone, Default)]
struct DownloadMarkerHints {
    model_type: Option<String>,
    pipeline_tag: Option<String>,
    huggingface_evidence: Option<HuggingFaceEvidence>,
    selected_artifact_id: Option<String>,
    selected_artifact_files: Option<Vec<String>>,
    selected_artifact_quant: Option<String>,
    upstream_revision: Option<String>,
}

fn apply_merge_patch_value(target: &mut Value, patch: &Value) {
    match patch {
        Value::Object(patch_map) => {
            if !target.is_object() {
                *target = Value::Object(serde_json::Map::new());
            }
            let target_map = target
                .as_object_mut()
                .expect("target must be object after initialization");

            for (key, patch_value) in patch_map {
                if patch_value.is_null() {
                    target_map.remove(key);
                    continue;
                }

                match target_map.get_mut(key) {
                    Some(current) => apply_merge_patch_value(current, patch_value),
                    None => {
                        target_map.insert(key.clone(), patch_value.clone());
                    }
                }
            }
        }
        _ => {
            *target = patch.clone();
        }
    }
}

fn build_merge_patch_diff(source: &Value, target: &Value) -> Option<Value> {
    if source == target {
        return None;
    }

    match (source, target) {
        (Value::Object(source_map), Value::Object(target_map)) => {
            let mut patch = serde_json::Map::new();

            for (key, source_value) in source_map {
                match target_map.get(key) {
                    Some(target_value) => {
                        if let Some(child_patch) =
                            build_merge_patch_diff(source_value, target_value)
                        {
                            patch.insert(key.clone(), child_patch);
                        }
                    }
                    None => {
                        patch.insert(key.clone(), Value::Null);
                    }
                }
            }

            for (key, target_value) in target_map {
                if !source_map.contains_key(key) {
                    patch.insert(key.clone(), target_value.clone());
                }
            }

            Some(Value::Object(patch))
        }
        _ => Some(target.clone()),
    }
}

fn ensure_object_field(target: &mut Value, key: &str, default_value: Value) -> Result<()> {
    let object = target
        .as_object_mut()
        .ok_or_else(|| PumasError::Validation {
            field: "patch".to_string(),
            message: "effective metadata must be a JSON object".to_string(),
        })?;

    if !object.contains_key(key) {
        object.insert(key.to_string(), default_value);
    }
    Ok(())
}

fn set_object_field(target: &mut Value, key: &str, value: Value) -> Result<()> {
    let object = target
        .as_object_mut()
        .ok_or_else(|| PumasError::Validation {
            field: "patch".to_string(),
            message: "effective metadata must be a JSON object".to_string(),
        })?;
    object.insert(key.to_string(), value);
    Ok(())
}

fn hydrate_column_owned_metadata_fields(record: &ModelRecord, target: &mut Value) -> Result<()> {
    ensure_object_field(target, "model_id", Value::String(record.id.clone()))?;
    ensure_object_field(
        target,
        "model_type",
        Value::String(record.model_type.clone()),
    )?;
    ensure_object_field(
        target,
        "cleaned_name",
        Value::String(record.cleaned_name.clone()),
    )?;
    ensure_object_field(
        target,
        "official_name",
        Value::String(record.official_name.clone()),
    )?;
    Ok(())
}

fn normalized_repo_key_from_metadata(metadata: &ModelMetadata) -> Option<String> {
    metadata
        .repo_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.to_lowercase())
}

fn duplicate_artifact_key_from_metadata(metadata: &ModelMetadata) -> Option<String> {
    metadata
        .selected_artifact_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.to_lowercase())
        .or_else(|| {
            let mut files = metadata.expected_files.clone().unwrap_or_default();
            if files.is_empty() {
                files = metadata.selected_artifact_files.clone().unwrap_or_default();
            }
            if files.is_empty() {
                return metadata
                    .selected_artifact_quant
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(|value| format!("quant:{}", value.to_lowercase()));
            }

            files.sort();
            files.dedup();
            Some(format!(
                "files:{}",
                files
                    .into_iter()
                    .map(|value| value.trim().to_lowercase())
                    .collect::<Vec<_>>()
                    .join("\x1f")
            ))
        })
}

fn duplicate_entry_groups(entries: &[DuplicateRepoEntry]) -> Vec<Vec<DuplicateRepoEntry>> {
    if entries.iter().any(|entry| entry.artifact_key.is_none()) {
        return vec![entries.to_vec()];
    }

    let mut by_artifact: HashMap<String, Vec<DuplicateRepoEntry>> = HashMap::new();
    for entry in entries {
        if let Some(artifact_key) = entry.artifact_key.as_ref() {
            by_artifact
                .entry(artifact_key.clone())
                .or_default()
                .push(entry.clone());
        }
    }

    by_artifact.into_values().collect()
}

fn normalized_repo_key_from_value(metadata: &Value) -> Option<String> {
    metadata
        .as_object()
        .and_then(|obj| obj.get("repo_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.to_lowercase())
}

fn duplicate_artifact_key_from_value(metadata: &Value) -> Option<String> {
    let obj = metadata.as_object()?;
    if let Some(artifact_id) = obj
        .get("selected_artifact_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return Some(artifact_id.to_lowercase());
    }

    for field in ["expected_files", "selected_artifact_files"] {
        let mut files = obj
            .get(field)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_lowercase)
            .collect::<Vec<_>>();
        if !files.is_empty() {
            files.sort();
            files.dedup();
            return Some(format!("files:{}", files.join("\x1f")));
        }
    }

    obj.get("selected_artifact_quant")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| format!("quant:{}", value.to_lowercase()))
}

fn kittentts_runtime_binding_id(model_id: &str) -> String {
    format!(
        "kittentts-runtime-{}",
        sanitize_binding_id_fragment(model_id)
    )
}

fn sd_turbo_runtime_binding_id(model_id: &str) -> String {
    format!(
        "sd-turbo-runtime-{}",
        sanitize_binding_id_fragment(model_id)
    )
}

fn runtime_binding_matches(
    binding: &ModelDependencyBindingRecord,
    model_id: &str,
    profile_id: &str,
    profile_version: i64,
    backend_key: Option<&str>,
    attached_by: Option<&str>,
) -> bool {
    binding.model_id == model_id
        && binding.profile_id == profile_id
        && binding.profile_version == profile_version
        && binding.binding_kind == "required_core"
        && binding.backend_key.as_deref() == backend_key
        && binding.platform_selector.is_none()
        && binding.status == "active"
        && binding.priority == 100
        && binding.attached_by.as_deref() == attached_by
}

fn sanitize_binding_id_fragment(value: &str) -> String {
    value
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
        .collect::<String>()
}

fn kittentts_metadata_candidate(metadata: &ModelMetadata) -> bool {
    let looks_like_kittentts = |value: &str| {
        let token = value.trim().to_lowercase();
        token.contains("kitten-tts") || token.contains("kitten_tts") || token.contains("kittentts")
    };

    if metadata
        .repo_id
        .as_deref()
        .is_some_and(looks_like_kittentts)
    {
        return true;
    }
    if metadata
        .official_name
        .as_deref()
        .is_some_and(looks_like_kittentts)
    {
        return true;
    }
    if metadata
        .cleaned_name
        .as_deref()
        .is_some_and(looks_like_kittentts)
    {
        return true;
    }
    if metadata
        .model_id
        .as_deref()
        .is_some_and(looks_like_kittentts)
    {
        return true;
    }

    false
}

fn is_kittentts_runtime_candidate(model_dir: &Path, metadata: &ModelMetadata) -> bool {
    if kittentts_metadata_candidate(metadata) {
        return true;
    }
    let config_path = model_dir.join("config.json");
    let Ok(contents) = std::fs::read_to_string(config_path) else {
        return false;
    };
    let Ok(config) = serde_json::from_str::<Value>(&contents) else {
        return false;
    };

    kittentts_config_files(&config).is_some_and(|(model, voices)| {
        model_dir.join(model).is_file() && model_dir.join(voices).is_file()
    })
}

fn kittentts_config_files(config: &Value) -> Option<(&str, &str)> {
    let model_file = config
        .get("model_file")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .filter(|value| value.to_lowercase().ends_with(".onnx"));
    let voices_file = config
        .get("voices")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .filter(|value| value.to_lowercase().ends_with(".npz"));

    model_file.zip(voices_file)
}

fn is_sd_turbo_runtime_candidate(model_dir: &Path, metadata: &ModelMetadata) -> bool {
    if !is_diffusers_bundle(metadata) {
        return false;
    }

    let bundle_root = if model_dir.join("model_index.json").is_file() {
        model_dir.to_path_buf()
    } else {
        metadata
            .entry_path
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_else(|| model_dir.to_path_buf())
    };
    let Some(hints) = get_diffusers_bundle_lookup_hints(&bundle_root) else {
        return false;
    };

    is_sd_turbo_hints(&hints)
}

fn is_sd_turbo_hints(hints: &super::external_assets::DiffusersBundleLookupHints) -> bool {
    if hints.pipeline_class.as_deref() != Some("StableDiffusionPipeline") {
        return false;
    }

    hints.name_or_path.as_deref() == Some(SD_TURBO_BASE_MODEL_ID)
        && hints.diffusers_version.as_deref() == Some(SD_TURBO_DIFFUSERS_VERSION)
}

fn normalize_library_owned_bundle_paths(model_dir: &Path, metadata: &mut ModelMetadata) -> bool {
    if metadata.storage_kind.unwrap_or(StorageKind::LibraryOwned) != StorageKind::LibraryOwned {
        return false;
    }
    if !is_diffusers_bundle(metadata) {
        return false;
    }

    let canonical_path = model_dir.display().to_string();
    let mut changed = false;
    if metadata.source_path.as_deref() != Some(canonical_path.as_str()) {
        metadata.source_path = Some(canonical_path.clone());
        changed = true;
    }
    if metadata.entry_path.as_deref() != Some(canonical_path.as_str()) {
        metadata.entry_path = Some(canonical_path);
        changed = true;
    }

    changed
}

/// The voices a KittenTTS package declares in its own files (`voice_aliases`,
/// or its voices archive's entries); see `model_library::voices`.
fn kittentts_inference_settings(model_dir: &Path) -> Vec<crate::models::InferenceParamSchema> {
    kittentts_settings_from_choices(
        super::voices::declared_voices(model_dir)
            .map(|declared| declared.voices)
            .unwrap_or_default(),
    )
}

/// Settings for a KittenTTS package. The voice choices are only the ones the
/// package declares; a package that declares none takes its runtime's
/// default voice and offers no choice. The first declared voice by label is
/// the default.
fn kittentts_settings_from_choices(
    allowed_voices: Vec<super::voices::VoiceOption>,
) -> Vec<crate::models::InferenceParamSchema> {
    let mut settings = Vec::new();
    if let Some(default_voice) = allowed_voices.first().map(|voice| voice.value.clone()) {
        settings.push(crate::models::InferenceParamSchema {
            key: "voice".to_string(),
            label: "Voice".to_string(),
            param_type: crate::models::ParamType::String,
            default: serde_json::Value::String(default_voice),
            description: Some(
                "Voice label and the value the model takes, as the package declares them"
                    .to_string(),
            ),
            constraints: Some(crate::models::ParamConstraints {
                min: None,
                max: None,
                allowed_values: Some(
                    allowed_voices
                        .into_iter()
                        .map(|voice| {
                            serde_json::json!({
                                "label": voice.label,
                                "value": voice.value
                            })
                        })
                        .collect(),
                ),
            }),
            blank_means: None,
            runtimes: None,
        });
    }
    settings.extend([
        crate::models::InferenceParamSchema {
            key: "speed".to_string(),
            label: "Speed".to_string(),
            param_type: crate::models::ParamType::Number,
            default: serde_json::json!(1.0),
            description: Some("Speech rate multiplier (1.0 is default speed)".to_string()),
            constraints: Some(crate::models::ParamConstraints {
                min: Some(0.5),
                max: Some(2.0),
                allowed_values: None,
            }),
            blank_means: None,
            runtimes: None,
        },
        crate::models::InferenceParamSchema {
            key: "clean_text".to_string(),
            label: "Clean Text".to_string(),
            param_type: crate::models::ParamType::Boolean,
            default: serde_json::json!(true),
            description: Some("Apply KittenTTS text normalization before synthesis".to_string()),
            constraints: None,
            blank_means: None,
            runtimes: None,
        },
        crate::models::InferenceParamSchema {
            key: "sample_rate".to_string(),
            label: "Sample Rate".to_string(),
            param_type: crate::models::ParamType::Integer,
            default: serde_json::json!(24000),
            description: Some("Output WAV sample rate used by KittenTTS".to_string()),
            constraints: Some(crate::models::ParamConstraints {
                min: Some(8000.0),
                max: Some(96000.0),
                allowed_values: None,
            }),
            blank_means: None,
            runtimes: None,
        },
    ]);
    settings
}

fn is_metadata_artifact_filename(name: &str) -> bool {
    name == "metadata.json"
        || name == "metadata.json.bak"
        || (name.starts_with("metadata.json.") && name.ends_with(".tmp"))
        || name == "overrides.json"
        || name == ".pumas_download"
        // In the folder of a model on a volume.
        || name == crate::model_library::volumes::journal::PAYLOAD_RECORD
}

fn count_payload_files_in_model_dir(model_dir: &Path) -> usize {
    // A placed payload counts even while its volume is offline: the model
    // is on another volume, not empty.
    WalkDir::new(model_dir)
        .min_depth(1)
        .into_iter()
        .filter_entry(is_model_content)
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            crate::model_library::volumes::placement::is_payload_file(
                entry.path(),
                entry.file_type(),
            )
        })
        .filter(|entry| {
            let name = entry.file_name().to_string_lossy();
            !is_metadata_artifact_filename(&name)
        })
        .count()
}

fn payload_size_bytes_in_model_dir(model_dir: &Path) -> u64 {
    WalkDir::new(model_dir)
        .min_depth(1)
        .into_iter()
        .filter_entry(is_model_content)
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            crate::model_library::volumes::placement::is_payload_file(
                entry.path(),
                entry.file_type(),
            )
        })
        .filter(|entry| {
            let name = entry.file_name().to_string_lossy();
            !is_metadata_artifact_filename(&name)
        })
        .filter_map(|entry| {
            std::fs::metadata(entry.path())
                .ok()
                .map(|metadata| metadata.len())
        })
        .sum()
}

fn duplicate_preference_score(entry: &DuplicateRepoEntry) -> i64 {
    let has_payload = usize::from(entry.payload_file_count > 0) as i64;
    let complete_bonus = usize::from(!entry.download_incomplete) as i64;
    let path_known = usize::from(entry.path_type != "unknown") as i64;
    let metadata_known = usize::from(entry.metadata_type.to_lowercase() != "unknown") as i64;
    let payload_mib = (entry.payload_size_bytes / (1024 * 1024)).min(999) as i64;
    (has_payload * 100_000)
        + (complete_bonus * 10_000)
        + (path_known * 1_000)
        + (metadata_known * 100)
        + payload_mib
        + entry.payload_file_count as i64
}

fn annotate_and_dedupe_records_by_artifact(records: &mut Vec<ModelRecord>) {
    let mut by_repo: HashMap<String, Vec<ModelRecord>> = HashMap::new();
    let mut passthrough = Vec::new();

    for record in records.drain(..) {
        // A conversion output is a new artifact derived from its source, never
        // a second copy of the source's publication, whatever lineage it names.
        // A model without files is no copy of anything either.
        if record_is_download_incomplete(&record)
            || record_is_conversion_output(&record)
            || record.files_missing()
        {
            passthrough.push(record);
            continue;
        }

        if let Some(repo_key) = normalized_repo_key_from_value(&record.metadata) {
            by_repo.entry(repo_key).or_default().push(record);
        } else {
            passthrough.push(record);
        }
    }

    let mut deduped = passthrough;
    for repo_group in by_repo.into_values() {
        for group in duplicate_record_groups(repo_group) {
            if group.len() == 1 {
                deduped.extend(group);
                continue;
            }

            let mut ranked = group;
            ranked.sort_by(|a, b| {
                record_duplicate_preference_score(b)
                    .cmp(&record_duplicate_preference_score(a))
                    .then_with(|| a.id.cmp(&b.id))
            });

            let mut keep = ranked.remove(0);
            let duplicate_ids: Vec<String> = ranked.into_iter().map(|item| item.id).collect();

            if !keep.metadata.is_object() {
                keep.metadata = Value::Object(serde_json::Map::new());
            }
            if let Some(metadata_obj) = keep.metadata.as_object_mut() {
                metadata_obj.insert(
                    INTEGRITY_ISSUE_DUPLICATE_REPO_ID.to_string(),
                    Value::Bool(true),
                );
                metadata_obj.insert(
                    INTEGRITY_ISSUE_DUPLICATE_REPO_ID_COUNT.to_string(),
                    Value::Number(serde_json::Number::from((duplicate_ids.len() + 1) as u64)),
                );
                metadata_obj.insert(
                    INTEGRITY_ISSUE_DUPLICATE_REPO_ID_OTHERS.to_string(),
                    Value::Array(duplicate_ids.into_iter().map(Value::String).collect()),
                );
            }

            deduped.push(keep);
        }
    }

    deduped.sort_by(|a, b| a.id.cmp(&b.id));
    *records = deduped;
}

fn duplicate_record_groups(entries: Vec<ModelRecord>) -> Vec<Vec<ModelRecord>> {
    if entries
        .iter()
        .any(|entry| duplicate_artifact_key_from_value(&entry.metadata).is_none())
    {
        return vec![entries];
    }

    let mut by_artifact: HashMap<String, Vec<ModelRecord>> = HashMap::new();
    for entry in entries {
        if let Some(artifact_key) = duplicate_artifact_key_from_value(&entry.metadata) {
            by_artifact.entry(artifact_key).or_default().push(entry);
        }
    }
    by_artifact.into_values().collect()
}

fn record_duplicate_preference_score(record: &ModelRecord) -> i64 {
    let path_type = record.id.split('/').next().unwrap_or("unknown");
    let model_type = record.model_type.to_lowercase();
    let download_incomplete = record_is_download_incomplete(record);

    let path_known = usize::from(path_type != "unknown") as i64;
    let type_known = usize::from(model_type != "unknown") as i64;
    let complete_bonus = usize::from(!download_incomplete) as i64;
    (path_known * 10_000) + (type_known * 1_000) + (complete_bonus * 100)
}

/// Conversion outputs are recorded with `match_source` "conversion"; the
/// index projection keeps that field, not `conversion_source` itself.
/// The indexed row still holds `metadata`'s publication, unacknowledged.
fn same_pending_publication(current: &ModelRecord, metadata: &ModelMetadata) -> bool {
    let Some(identity) = metadata.import_publication.as_ref() else {
        return false;
    };
    current
        .metadata
        .pointer("/import_publication/id")
        .and_then(Value::as_str)
        == Some(identity.id.as_str())
        && !crate::models::copied_import_ready_value(&current.metadata)
}

fn record_is_conversion_output(record: &ModelRecord) -> bool {
    record.metadata.get("match_source").and_then(Value::as_str) == Some("conversion")
}

fn record_is_download_incomplete(record: &ModelRecord) -> bool {
    record
        .metadata
        .as_object()
        .is_some_and(metadata_object_is_download_incomplete)
}

fn metadata_object_is_download_incomplete(obj: &serde_json::Map<String, Value>) -> bool {
    obj.get("download_incomplete")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || obj
            .get("match_source")
            .and_then(Value::as_str)
            .is_some_and(|source| source == "download_partial")
}

/// The review reason that asks a person to choose a model's category.
const CATEGORY_CONFIRMATION_REASON: &str = "needs-confirmation:";

/// The category is settled (a person chose it, or strong evidence gave it):
/// the request to choose it is dropped, and review follows what remains.
fn settle_category_confirmation(metadata: &mut ModelMetadata) {
    let Some(reasons) = metadata.review_reasons.as_mut() else {
        return;
    };
    let before = reasons.len();
    reasons.retain(|reason| !reason.starts_with(CATEGORY_CONFIRMATION_REASON));
    if reasons.len() != before && reasons.is_empty() {
        metadata.metadata_needs_review = Some(false);
        metadata.review_status = Some("not_required".to_string());
    }
}

/// Apply resolver provenance/review fields and report whether resolution metadata changed.
fn apply_model_type_resolution(
    metadata: &mut ModelMetadata,
    resolution: &ModelTypeResolution,
) -> bool {
    let prev_source = metadata.model_type_resolution_source.clone();
    let prev_confidence = metadata
        .model_type_resolution_confidence
        .map(normalize_confidence_score);
    let prev_reasons = metadata.review_reasons.clone();
    let prev_needs_review = metadata.metadata_needs_review;
    let prev_review_status = metadata.review_status.clone();

    metadata.model_type_resolution_source = Some(resolution.source.clone());
    metadata.model_type_resolution_confidence =
        Some(normalize_confidence_score(resolution.confidence));
    for reason in &resolution.review_reasons {
        push_review_reason(metadata, reason);
    }
    if !resolution.review_reasons.is_empty() {
        metadata.metadata_needs_review = Some(true);
        metadata.review_status = Some("pending".to_string());
    }

    metadata.model_type_resolution_source != prev_source
        || metadata.model_type_resolution_confidence != prev_confidence
        || metadata.review_reasons != prev_reasons
        || metadata.metadata_needs_review != prev_needs_review
        || metadata.review_status != prev_review_status
}

/// The task a model's recorded category implies, when that category came from
/// a strong source (architecture/config rules, a GGUF decision head, a
/// disambiguation guard, or a person's choice) and the source task tag
/// contradicts it. Inputs and outputs then follow the category, as the
/// category itself does; weak fallbacks never override the tag.
fn category_task_override(metadata: &ModelMetadata, tag: &str) -> Option<&'static str> {
    let category = ModelType::from_canonical(metadata.model_type.as_deref()?)?;
    if metadata.model_type_resolution_source.as_deref()
        == Some(crate::model_library::diffusers_pipeline::DIFFUSERS_PIPELINE_SOURCE)
    {
        // The package's pipeline declares its task, inputs included: a tag
        // of the same category (`text-to-video` on an image-to-video
        // pipeline) does not replace it.
        return strong_category_task(metadata)
            .filter(|task| *task != tag && ModelType::from_pipeline_tag(task) == category);
    }
    let tag_category = ModelType::from_pipeline_tag(tag);
    if tag_category == category || tag_category == ModelType::Unknown {
        return None;
    }
    strong_category_task(metadata)
}

/// For a model with no task tag: the category's task when the recorded task
/// contradicts a strongly sourced category (for example a tagless GGUF with a
/// decision head recorded as text generation). A model with no recorded task
/// is left alone; nothing contradicts the category.
fn untagged_category_task(metadata: &ModelMetadata) -> Option<&'static str> {
    category_task_override(metadata, metadata.task_type_primary.as_deref()?)
}

/// The task implied by a category recorded from a strong source.
fn strong_category_task(metadata: &ModelMetadata) -> Option<&'static str> {
    let category = ModelType::from_canonical(metadata.model_type.as_deref()?)?;
    let source = metadata.model_type_resolution_source.as_deref()?;
    if source == crate::model_library::diffusers_pipeline::DIFFUSERS_PIPELINE_SOURCE {
        // The package's own pipeline declares the task; a repository tag
        // (LTX-2's `text-to-audio`) does not.
        return crate::model_library::diffusers_pipeline::diffusers_category_task(
            category,
            metadata.pipeline_class.as_deref(),
            metadata.task_type_primary.as_deref(),
            metadata.input_modalities.as_deref(),
        );
    }
    let strong = matches!(
        source,
        USER_CATEGORY_SOURCE
            | "model-type-gguf-decision-head"
            | "model-type-resolver-arch-rules"
            | "model-type-resolver-config-rules"
            | "model-type-resolver-arch-config-rules"
    ) || source.ends_with("-disambiguation-guard");
    if !strong {
        return None;
    }
    let names_speech_synthesis = [
        metadata.official_name.as_deref(),
        metadata.repo_id.as_deref(),
    ]
    .into_iter()
    .flatten()
    .map(str::to_ascii_lowercase)
    .any(|name| {
        name.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|token| token == "tts")
            || name.contains("text-to-speech")
    });
    Some(match category {
        ModelType::Llm => "text-generation",
        ModelType::Vlm => "image-text-to-text",
        ModelType::Decision => "text-classification",
        ModelType::Embedding => "feature-extraction",
        ModelType::Reranker => "text-ranking",
        ModelType::Diffusion => "text-to-image",
        ModelType::Video => "text-to-video",
        ModelType::Vision => "image-classification",
        ModelType::Audio if names_speech_synthesis => "text-to-speech",
        ModelType::Audio => "automatic-speech-recognition",
        ModelType::Unknown => return None,
    })
}

fn apply_task_projection_from_persisted_evidence(metadata: &mut ModelMetadata) -> bool {
    let source_tag = preferred_pipeline_tag(metadata);
    let category_task = match source_tag.as_deref() {
        Some(tag) => category_task_override(metadata, tag),
        None => untagged_category_task(metadata),
    };
    let Some(task) = category_task
        .map(str::to_string)
        .or_else(|| source_tag.clone())
    else {
        return false;
    };

    let normalized = normalize_task_signature(&task);
    let previous_pipeline_tag = metadata.pipeline_tag.clone();
    let previous_task_type = metadata.task_type_primary.clone();
    let previous_inputs = metadata.input_modalities.clone();
    let previous_outputs = metadata.output_modalities.clone();
    let previous_source = metadata.task_classification_source.clone();
    let previous_confidence = metadata.task_classification_confidence;
    let previous_review_reasons = metadata.review_reasons.clone();
    let previous_needs_review = metadata.metadata_needs_review;
    let previous_review_status = metadata.review_status.clone();

    // The source tag stays recorded as evidence; the task follows the category.
    if source_tag.is_some() {
        metadata.pipeline_tag = source_tag;
    }
    metadata.task_type_primary = Some(task);
    metadata.input_modalities = Some(normalized.input_modalities.clone());
    metadata.output_modalities = Some(normalized.output_modalities.clone());

    match normalized.normalization_status {
        TaskNormalizationStatus::Ok | TaskNormalizationStatus::Warning => {
            metadata.task_classification_source = Some(
                if category_task.is_some() {
                    "model-category"
                } else {
                    "hf-pipeline-tag"
                }
                .to_string(),
            );
            metadata.task_classification_confidence = Some(match normalized.normalization_status {
                TaskNormalizationStatus::Ok => 1.0,
                TaskNormalizationStatus::Warning => 0.8,
                TaskNormalizationStatus::Error => 0.0,
            });
        }
        TaskNormalizationStatus::Error => {
            metadata.task_classification_source = Some("invalid-task-signature".to_string());
            metadata.task_classification_confidence = Some(0.0);
        }
    }

    let mut review_reasons = metadata.review_reasons.clone().unwrap_or_default();
    review_reasons.retain(|reason| reason != "unknown-task-signature");
    review_reasons.retain(|reason| reason != "invalid-task-signature");
    for warning in &normalized.normalization_warnings {
        if !review_reasons.iter().any(|existing| existing == warning) {
            review_reasons.push(warning.clone());
        }
    }
    if normalized.normalization_status == TaskNormalizationStatus::Error
        && !review_reasons
            .iter()
            .any(|reason| reason == "invalid-task-signature")
    {
        review_reasons.push("invalid-task-signature".to_string());
    }
    normalize_review_reasons(&mut review_reasons);

    metadata.review_reasons = if review_reasons.is_empty() {
        None
    } else {
        Some(review_reasons.clone())
    };
    metadata.metadata_needs_review = Some(!review_reasons.is_empty());
    if metadata.review_status.as_deref() != Some("reviewed") {
        metadata.review_status = Some(if review_reasons.is_empty() {
            "not_required".to_string()
        } else {
            "pending".to_string()
        });
    }

    let changed = metadata.pipeline_tag != previous_pipeline_tag
        || metadata.task_type_primary != previous_task_type
        || metadata.input_modalities != previous_inputs
        || metadata.output_modalities != previous_outputs
        || metadata.task_classification_source != previous_source
        || metadata.task_classification_confidence != previous_confidence
        || metadata.review_reasons != previous_review_reasons
        || metadata.metadata_needs_review != previous_needs_review
        || metadata.review_status != previous_review_status;
    if changed {
        metadata.updated_date = Some(chrono::Utc::now().to_rfc3339());
    }
    changed
}

fn preferred_pipeline_tag(metadata: &ModelMetadata) -> Option<String> {
    metadata
        .pipeline_tag
        .as_deref()
        .or_else(|| {
            metadata
                .huggingface_evidence
                .as_ref()
                .and_then(|evidence| evidence.pipeline_tag.as_deref())
        })
        .or_else(|| {
            metadata
                .huggingface_evidence
                .as_ref()
                .and_then(|evidence| evidence.remote_kind.as_deref())
        })
        .map(str::trim)
        .filter(|value| !value.is_empty() && !value.eq_ignore_ascii_case("unknown"))
        .map(str::to_string)
}

fn normalize_confidence_score(confidence: f64) -> f64 {
    let rounded = (confidence * 1_000_000_000.0).round() / 1_000_000_000.0;
    if (rounded - 1.0).abs() <= f64::EPSILON {
        1.0
    } else if rounded == -0.0 {
        0.0
    } else {
        rounded.clamp(0.0, 1.0)
    }
}

/// Whether a recorded `license_status` names no license: absent, empty, or a
/// placeholder such as `license_unknown`, `pending` or `unresolved` that the
/// library writes while the license is unknown.
pub fn license_status_unresolved(status: Option<&str>) -> bool {
    let Some(value) = status.map(|s| s.trim().to_lowercase()) else {
        return true;
    };
    if value.is_empty() {
        return true;
    }

    matches!(
        value.as_str(),
        "license_unknown" | "unknown" | "missing" | "unresolved" | "pending"
    ) || value.contains("unknown")
        || value.contains("unresolved")
        || value.contains("missing")
        || value.contains("pending")
}

fn load_migration_checkpoint(path: &Path) -> Result<Option<MigrationCheckpointState>> {
    atomic_read_json(path)
}

fn save_migration_checkpoint(path: &Path, checkpoint: &MigrationCheckpointState) -> Result<()> {
    atomic_write_json(path, checkpoint, true)
}

fn load_package_facts_cache_migration_checkpoint(
    path: &Path,
) -> Result<Option<PackageFactsCacheMigrationCheckpointState>> {
    atomic_read_json(path)
}

fn save_package_facts_cache_migration_checkpoint(
    path: &Path,
    checkpoint: &PackageFactsCacheMigrationCheckpointState,
) -> Result<()> {
    atomic_write_json(path, checkpoint, true)
}

/// Apply the family and name a move gives a model. The first ID segment is
/// only the storage bucket; the category stays whatever was resolved.
fn apply_target_identity_to_metadata(metadata: &mut ModelMetadata, target_model_id: &str) {
    let parts = target_model_id.split('/').collect::<Vec<_>>();
    if parts.len() < 3 {
        return;
    }

    metadata.family = Some(parts[1].to_string());
    metadata.architecture_family = Some(parts[1].to_string());
    if let Some(cleaned_name) = parts.last() {
        metadata.cleaned_name = Some((*cleaned_name).to_string());
    }
}

fn directories_have_identical_contents(left: &Path, right: &Path) -> Result<bool> {
    let left_files = collect_relative_file_paths(left)?;
    let right_files = collect_relative_file_paths(right)?;
    if left_files != right_files {
        return Ok(false);
    }

    for relative_path in left_files {
        let left_file = left.join(&relative_path);
        let right_file = right.join(&relative_path);

        let left_meta = std::fs::metadata(&left_file)?;
        let right_meta = std::fs::metadata(&right_file)?;
        if left_meta.len() != right_meta.len() {
            return Ok(false);
        }

        if !files_have_identical_contents(&left_file, &right_file)? {
            return Ok(false);
        }
    }

    Ok(true)
}

fn collect_relative_file_paths(root: &Path) -> Result<BTreeSet<PathBuf>> {
    let mut files = BTreeSet::new();
    for entry in WalkDir::new(root)
        .min_depth(1)
        .into_iter()
        .filter_entry(is_model_content)
        .filter_map(|e| e.ok())
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy();
        if is_metadata_artifact_filename(&name) {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(root)
            .map_err(|err| PumasError::Other(err.to_string()))?;
        files.insert(rel.to_path_buf());
    }
    Ok(files)
}

fn files_have_identical_contents(left: &Path, right: &Path) -> Result<bool> {
    let mut left_reader = BufReader::new(std::fs::File::open(left)?);
    let mut right_reader = BufReader::new(std::fs::File::open(right)?);
    let mut left_buf = [0_u8; 8192];
    let mut right_buf = [0_u8; 8192];

    loop {
        let left_read = left_reader.read(&mut left_buf)?;
        let right_read = right_reader.read(&mut right_buf)?;
        if left_read != right_read {
            return Ok(false);
        }
        if left_read == 0 {
            return Ok(true);
        }
        if left_buf[..left_read] != right_buf[..right_read] {
            return Ok(false);
        }
    }
}

fn migration_report_paths(library_root: &Path, kind: &str) -> (PathBuf, PathBuf) {
    let reports_dir = library_root.join(MIGRATION_REPORTS_DIR);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let json = reports_dir.join(format!("metadata-v2-{}-{}.json", kind, nonce));
    let markdown = reports_dir.join(format!("metadata-v2-{}-{}.md", kind, nonce));
    (json, markdown)
}

fn package_facts_cache_migration_report_paths(
    library_root: &Path,
    kind: &str,
) -> (PathBuf, PathBuf) {
    let reports_dir = library_root.join(MIGRATION_REPORTS_DIR);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let json = reports_dir.join(format!("package-facts-cache-{}-{}.json", kind, nonce));
    let markdown = reports_dir.join(format!("package-facts-cache-{}-{}.md", kind, nonce));
    (json, markdown)
}

fn migration_report_index_path(library_root: &Path) -> PathBuf {
    library_root
        .join(MIGRATION_REPORTS_DIR)
        .join(MIGRATION_REPORT_INDEX_FILENAME)
}

fn load_migration_report_index(library_root: &Path) -> Result<MigrationReportIndex> {
    let index_path = migration_report_index_path(library_root);
    Ok(atomic_read_json(&index_path)?.unwrap_or_default())
}

fn save_migration_report_index(library_root: &Path, index: &MigrationReportIndex) -> Result<()> {
    let index_path = migration_report_index_path(library_root);
    if let Some(parent) = index_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    atomic_write_json(&index_path, index, true)
}

fn append_migration_report_index_entry(
    library_root: &Path,
    entry: MigrationReportIndexEntry,
) -> Result<()> {
    let mut index = load_migration_report_index(library_root)?;
    index.entries.push(entry);
    save_migration_report_index(library_root, &index)
}

fn remove_migration_report_artifact_files(
    library_root: &Path,
    entry: &MigrationReportIndexEntry,
) -> Result<()> {
    let json_path = resolve_migration_report_artifact_path(library_root, &entry.json_report_path)?;
    let markdown_path =
        resolve_migration_report_artifact_path(library_root, &entry.markdown_report_path)?;

    remove_report_file_if_exists(&json_path)?;
    remove_report_file_if_exists(&markdown_path)?;
    Ok(())
}

fn resolve_migration_report_artifact_path(library_root: &Path, raw_path: &str) -> Result<PathBuf> {
    let raw = PathBuf::from(raw_path);
    let resolved = if raw.is_absolute() {
        raw
    } else {
        library_root.join(raw)
    };

    if resolved
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(PumasError::Validation {
            field: "report_path".to_string(),
            message: format!("report path must not contain '..': {}", resolved.display()),
        });
    }

    let reports_dir = library_root.join(MIGRATION_REPORTS_DIR);
    if !resolved.starts_with(&reports_dir) {
        return Err(PumasError::Validation {
            field: "report_path".to_string(),
            message: format!(
                "report path must be within migration reports directory: {}",
                resolved.display()
            ),
        });
    }

    Ok(resolved)
}

fn remove_report_file_if_exists(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(PumasError::Io {
            message: format!("failed to remove report file: {}", err),
            path: Some(path.to_path_buf()),
            source: Some(err),
        }),
    }
}

fn write_migration_dry_run_reports(
    library_root: &Path,
    report: &MigrationDryRunReport,
) -> Result<()> {
    let json_path = report
        .machine_readable_report_path
        .as_ref()
        .map(PathBuf::from)
        .ok_or_else(|| PumasError::Validation {
            field: "machine_readable_report_path".to_string(),
            message: "missing JSON report path for migration dry-run report".to_string(),
        })?;
    let markdown_path = report
        .human_readable_report_path
        .as_ref()
        .map(PathBuf::from)
        .ok_or_else(|| PumasError::Validation {
            field: "human_readable_report_path".to_string(),
            message: "missing Markdown report path for migration dry-run report".to_string(),
        })?;

    let reports_dir = library_root.join(MIGRATION_REPORTS_DIR);
    std::fs::create_dir_all(&reports_dir)?;
    atomic_write_json(&json_path, report, true)?;
    std::fs::write(&markdown_path, render_migration_dry_run_markdown(report))?;
    Ok(())
}

fn write_migration_execution_reports(
    library_root: &Path,
    report: &MigrationExecutionReport,
) -> Result<()> {
    let json_path = report
        .machine_readable_report_path
        .as_ref()
        .map(PathBuf::from)
        .ok_or_else(|| PumasError::Validation {
            field: "machine_readable_report_path".to_string(),
            message: "missing JSON report path for migration execution report".to_string(),
        })?;
    let markdown_path = report
        .human_readable_report_path
        .as_ref()
        .map(PathBuf::from)
        .ok_or_else(|| PumasError::Validation {
            field: "human_readable_report_path".to_string(),
            message: "missing Markdown report path for migration execution report".to_string(),
        })?;

    let reports_dir = library_root.join(MIGRATION_REPORTS_DIR);
    std::fs::create_dir_all(&reports_dir)?;
    atomic_write_json(&json_path, report, true)?;
    std::fs::write(&markdown_path, render_migration_execution_markdown(report))?;
    Ok(())
}

fn write_package_facts_cache_migration_dry_run_reports(
    library_root: &Path,
    report: &PackageFactsCacheMigrationDryRunReport,
) -> Result<()> {
    let json_path = report
        .machine_readable_report_path
        .as_ref()
        .map(PathBuf::from)
        .ok_or_else(|| PumasError::Validation {
            field: "machine_readable_report_path".to_string(),
            message: "missing JSON report path for package-facts migration dry-run report"
                .to_string(),
        })?;
    let markdown_path = report
        .human_readable_report_path
        .as_ref()
        .map(PathBuf::from)
        .ok_or_else(|| PumasError::Validation {
            field: "human_readable_report_path".to_string(),
            message: "missing Markdown report path for package-facts migration dry-run report"
                .to_string(),
        })?;

    let reports_dir = library_root.join(MIGRATION_REPORTS_DIR);
    std::fs::create_dir_all(&reports_dir)?;
    atomic_write_json(&json_path, report, true)?;
    std::fs::write(
        &markdown_path,
        render_package_facts_cache_migration_dry_run_markdown(report),
    )?;
    Ok(())
}

fn write_package_facts_cache_migration_execution_reports(
    library_root: &Path,
    report: &PackageFactsCacheMigrationExecutionReport,
) -> Result<()> {
    let json_path = report
        .machine_readable_report_path
        .as_ref()
        .map(PathBuf::from)
        .ok_or_else(|| PumasError::Validation {
            field: "machine_readable_report_path".to_string(),
            message: "missing JSON report path for package-facts migration execution report"
                .to_string(),
        })?;
    let markdown_path = report
        .human_readable_report_path
        .as_ref()
        .map(PathBuf::from)
        .ok_or_else(|| PumasError::Validation {
            field: "human_readable_report_path".to_string(),
            message: "missing Markdown report path for package-facts migration execution report"
                .to_string(),
        })?;

    let reports_dir = library_root.join(MIGRATION_REPORTS_DIR);
    std::fs::create_dir_all(&reports_dir)?;
    atomic_write_json(&json_path, report, true)?;
    std::fs::write(
        &markdown_path,
        render_package_facts_cache_migration_execution_markdown(report),
    )?;
    Ok(())
}

fn render_migration_dry_run_markdown(report: &MigrationDryRunReport) -> String {
    let mut output = String::new();
    output.push_str("# Metadata v2 Migration Dry-Run Report\n\n");
    output.push_str(&format!("- Generated At: `{}`\n", report.generated_at));
    output.push_str(&format!("- Total Models: `{}`\n", report.total_models));
    output.push_str(&format!(
        "- Move Candidates: `{}`\n",
        report.move_candidates
    ));
    output.push_str(&format!(
        "- Keep Candidates: `{}`\n",
        report.keep_candidates
    ));
    output.push_str(&format!("- Collisions: `{}`\n", report.collision_count));
    output.push_str(&format!(
        "- Blocked Partial Downloads: `{}`\n",
        report.blocked_partial_count
    ));
    output.push_str(&format!(
        "- Blocked Reference Remaps: `{}`\n",
        report.blocked_reference_count
    ));
    output.push_str(&format!("- Errors: `{}`\n", report.error_count));
    output.push_str(&format!(
        "- Models With Findings: `{}`\n",
        report.models_with_findings
    ));
    if let Some(path) = &report.machine_readable_report_path {
        output.push_str(&format!("- JSON Report Path: `{}`\n", path));
    }
    if let Some(path) = &report.human_readable_report_path {
        output.push_str(&format!("- Markdown Report Path: `{}`\n", path));
    }
    output.push('\n');
    output.push_str("## Items\n\n");
    output.push_str(
        "| Model ID | Target Model ID | Action | Action Kind | Artifact ID | Block Reason | Reference Counts | Findings | Error |\n",
    );
    output.push_str("| --- | --- | --- | --- | --- | --- | --- | --- | --- |\n");
    for item in &report.items {
        let findings = if item.findings.is_empty() {
            String::new()
        } else {
            item.findings.join(",")
        };
        let error = item.error.as_deref().unwrap_or("");
        let target = item.target_model_id.as_deref().unwrap_or("");
        let action_kind = item.action_kind.as_deref().unwrap_or("");
        let artifact_id = item.selected_artifact_id.as_deref().unwrap_or("");
        let block_reason = item.block_reason.as_deref().unwrap_or("");
        let reference_counts = format!(
            "active_bindings={},binding_history={},package_facts={},conversion_sources={},link_exclusions={}",
            item.active_dependency_binding_count,
            item.dependency_binding_history_count,
            item.package_facts_cache_row_count,
            item.conversion_source_ref_count,
            item.link_exclusion_count
        );
        output.push_str(&format!(
            "| `{}` | `{}` | `{}` | `{}` | `{}` | `{}` | `{}` | `{}` | `{}` |\n",
            item.model_id,
            target,
            item.action,
            action_kind,
            artifact_id,
            block_reason,
            reference_counts,
            findings,
            error
        ));
    }

    output
}

fn render_package_facts_cache_migration_dry_run_markdown(
    report: &PackageFactsCacheMigrationDryRunReport,
) -> String {
    let mut output = String::new();
    output.push_str("# Package-Facts Cache Migration Dry-Run Report\n\n");
    output.push_str(&format!("- Generated At: `{}`\n", report.generated_at));
    output.push_str(&format!(
        "- Target Package-Facts Contract Version: `{}`\n",
        report.target_package_facts_contract_version
    ));
    output.push_str(&format!("- Total Models: `{}`\n", report.total_models));
    output.push_str(&format!("- Fresh Models: `{}`\n", report.fresh_count));
    output.push_str(&format!("- Missing Rows: `{}`\n", report.missing_count));
    output.push_str(&format!(
        "- Stale Contract Rows: `{}`\n",
        report.stale_contract_count
    ));
    output.push_str(&format!(
        "- Stale Fingerprint Rows: `{}`\n",
        report.stale_fingerprint_count
    ));
    output.push_str(&format!(
        "- Invalid JSON Rows: `{}`\n",
        report.invalid_json_count
    ));
    output.push_str(&format!(
        "- Wrong Selected Artifact Rows: `{}`\n",
        report.wrong_selected_artifact_count
    ));
    output.push_str(&format!(
        "- Blocked Partial Downloads: `{}`\n",
        report.blocked_partial_download_count
    ));
    output.push_str(&format!(
        "- Regenerate Detail Rows: `{}`\n",
        report.regenerate_detail_count
    ));
    output.push_str(&format!(
        "- Regenerate Summary Rows: `{}`\n",
        report.regenerate_summary_count
    ));
    output.push_str(&format!(
        "- Delete Obsolete Rows: `{}`\n",
        report.delete_obsolete_row_count
    ));
    output.push_str(&format!("- Errors: `{}`\n", report.error_count));
    if let Some(path) = &report.machine_readable_report_path {
        output.push_str(&format!("- JSON Report Path: `{}`\n", path));
    }
    if let Some(path) = &report.human_readable_report_path {
        output.push_str(&format!("- Markdown Report Path: `{}`\n", path));
    }
    output.push('\n');
    output.push_str("## Items\n\n");
    output.push_str(
        "| Model ID | Artifact ID | Artifact Path | Detail State | Summary State | Regenerate Detail | Regenerate Summary | Delete Obsolete Rows | Obsolete Row Count | Blocked Partial | Error |\n",
    );
    output.push_str("| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |\n");
    for item in &report.items {
        output.push_str(&format!(
            "| `{}` | `{}` | `{}` | `{}` | `{}` | `{}` | `{}` | `{}` | `{}` | `{}` | `{}` |\n",
            item.model_id,
            item.selected_artifact_id.as_deref().unwrap_or(""),
            item.selected_artifact_path.as_deref().unwrap_or(""),
            package_facts_cache_row_state_label(item.detail_state),
            package_facts_cache_row_state_label(item.summary_state),
            item.will_regenerate_detail,
            item.will_regenerate_summary,
            item.will_delete_obsolete_rows,
            item.obsolete_empty_selected_artifact_rows,
            item.blocked_partial_download,
            item.error.as_deref().unwrap_or("")
        ));
    }

    output
}

fn package_facts_cache_row_state_label(state: ModelPackageFactsCacheRowState) -> &'static str {
    match state {
        ModelPackageFactsCacheRowState::Fresh => "fresh",
        ModelPackageFactsCacheRowState::Missing => "missing",
        ModelPackageFactsCacheRowState::StaleContract => "stale_contract",
        ModelPackageFactsCacheRowState::StaleFingerprint => "stale_fingerprint",
        ModelPackageFactsCacheRowState::InvalidJson => "invalid_json",
        ModelPackageFactsCacheRowState::WrongSelectedArtifact => "wrong_selected_artifact",
    }
}

fn render_package_facts_cache_migration_execution_markdown(
    report: &PackageFactsCacheMigrationExecutionReport,
) -> String {
    let mut output = String::new();
    output.push_str("# Package-Facts Cache Migration Execution Report\n\n");
    output.push_str(&format!("- Generated At: `{}`\n", report.generated_at));
    output.push_str(&format!(
        "- Completed At: `{}`\n",
        report.completed_at.as_deref().unwrap_or("not_completed")
    ));
    output.push_str(&format!(
        "- Resumed From Checkpoint: `{}`\n",
        report.resumed_from_checkpoint
    ));
    output.push_str(&format!(
        "- Planned Work: `{}`\n",
        report.planned_work_count
    ));
    output.push_str(&format!(
        "- Regenerated Detail Rows: `{}`\n",
        report.regenerated_detail_count
    ));
    output.push_str(&format!(
        "- Regenerated Summary Rows: `{}`\n",
        report.regenerated_summary_count
    ));
    output.push_str(&format!(
        "- Deleted Obsolete Rows: `{}`\n",
        report.deleted_obsolete_row_count
    ));
    output.push_str(&format!(
        "- Skipped Partial Downloads: `{}`\n",
        report.skipped_partial_download_count
    ));
    output.push_str(&format!("- Errors: `{}`\n", report.error_count));
    output.push_str(&format!(
        "- Checkpoint Path: `{}`\n",
        report.checkpoint_path
    ));
    if let Some(path) = &report.machine_readable_report_path {
        output.push_str(&format!("- JSON Report Path: `{}`\n", path));
    }
    if let Some(path) = &report.human_readable_report_path {
        output.push_str(&format!("- Markdown Report Path: `{}`\n", path));
    }
    output.push('\n');
    output.push_str("## Results\n\n");
    output.push_str(
        "| Model ID | Artifact ID | Action | Regenerated Detail | Regenerated Summary | Deleted Obsolete Rows | Skipped Partial | Error |\n",
    );
    output.push_str("| --- | --- | --- | --- | --- | --- | --- | --- |\n");
    for result in &report.results {
        output.push_str(&format!(
            "| `{}` | `{}` | `{}` | `{}` | `{}` | `{}` | `{}` | `{}` |\n",
            result.model_id,
            result.selected_artifact_id.as_deref().unwrap_or(""),
            result.action,
            result.regenerated_detail,
            result.regenerated_summary,
            result.deleted_obsolete_rows,
            result.skipped_partial_download,
            result.error.as_deref().unwrap_or("")
        ));
    }

    output
}

fn render_migration_execution_markdown(report: &MigrationExecutionReport) -> String {
    let mut output = String::new();
    output.push_str("# Metadata v2 Migration Execution Report\n\n");
    output.push_str(&format!("- Generated At: `{}`\n", report.generated_at));
    output.push_str(&format!(
        "- Completed At: `{}`\n",
        report.completed_at.as_deref().unwrap_or("not_completed")
    ));
    output.push_str(&format!(
        "- Resumed From Checkpoint: `{}`\n",
        report.resumed_from_checkpoint
    ));
    output.push_str(&format!(
        "- Planned Moves: `{}`\n",
        report.planned_move_count
    ));
    output.push_str(&format!(
        "- Completed Moves: `{}`\n",
        report.completed_move_count
    ));
    output.push_str(&format!(
        "- Skipped Moves: `{}`\n",
        report.skipped_move_count
    ));
    output.push_str(&format!("- Errors: `{}`\n", report.error_count));
    output.push_str(&format!(
        "- Reindexed Models: `{}`\n",
        report.reindexed_model_count
    ));
    output.push_str(&format!(
        "- Metadata Directory Count: `{}`\n",
        report.metadata_dir_count
    ));
    output.push_str(&format!(
        "- Index Model Count: `{}`\n",
        report.index_model_count
    ));
    output.push_str(&format!(
        "- Index Metadata Model Count: `{}`\n",
        report.index_metadata_model_count
    ));
    output.push_str(&format!(
        "- Index Partial Download Count: `{}`\n",
        report.index_partial_download_count
    ));
    output.push_str(&format!(
        "- Index Stale Model Count: `{}`\n",
        report.index_stale_model_count
    ));
    output.push_str(&format!(
        "- Orphan Payload Directory Count: `{}`\n",
        report.orphan_payload_dir_count
    ));
    output.push_str(&format!(
        "- Referential Integrity OK: `{}`\n",
        report.referential_integrity_ok
    ));
    output.push_str(&format!(
        "- Checkpoint Path: `{}`\n",
        report.checkpoint_path
    ));
    if let Some(path) = &report.machine_readable_report_path {
        output.push_str(&format!("- JSON Report Path: `{}`\n", path));
    }
    if let Some(path) = &report.human_readable_report_path {
        output.push_str(&format!("- Markdown Report Path: `{}`\n", path));
    }
    output.push('\n');
    output.push_str("## Results\n\n");
    output.push_str("| Model ID | Target Model ID | Action | Error |\n");
    output.push_str("| --- | --- | --- | --- |\n");
    for row in &report.results {
        let error = row.error.as_deref().unwrap_or("");
        output.push_str(&format!(
            "| `{}` | `{}` | `{}` | `{}` |\n",
            row.model_id, row.target_model_id, row.action, error
        ));
    }

    if !report.referential_integrity_errors.is_empty() {
        output.push_str("\n## Integrity Validation Errors\n\n");
        for error in &report.referential_integrity_errors {
            output.push_str(&format!("- `{}`\n", error));
        }
    }

    if !report.orphan_payload_dirs.is_empty() {
        output.push_str("\n## Orphan Payload Directories\n\n");
        for path in &report.orphan_payload_dirs {
            output.push_str(&format!("- `{}`\n", path));
        }
    }

    output
}

/// Find the primary model file in a directory: the model file that is not a
/// multimodal projector, in a safe weight format before a pickle-based one,
/// and the largest among those (`primary_file_key`). A directory holding only a projector still
/// returns it, so the caller can report what it found.
///
/// This is used for hash verification - the hashes in metadata correspond to the
/// primary model file in the directory, chosen by the same key.
fn find_primary_model_file(model_dir: &Path) -> Option<PathBuf> {
    find_primary_model_file_in_selection(model_dir, None)
}

/// The primary file of a record written before safe formats outranked
/// pickle: the largest model file that is not a projector. A stored hash of
/// such a record may belong to it rather than to [`find_primary_model_file`].
fn find_largest_model_file(model_dir: &Path) -> Option<PathBuf> {
    find_model_file_ranked(model_dir, None, |_, size| (0, size))
}

fn find_primary_model_file_in_selection(
    model_dir: &Path,
    selected_paths: Option<&std::collections::HashSet<PathBuf>>,
) -> Option<PathBuf> {
    find_model_file_ranked(
        model_dir,
        selected_paths,
        crate::model_library::primary_file_key,
    )
}

fn find_model_file_ranked(
    model_dir: &Path,
    selected_paths: Option<&std::collections::HashSet<PathBuf>>,
    rank: fn(&str, u64) -> (u8, u64),
) -> Option<PathBuf> {
    // Ranked by `primary_file_key`: a safe weight format before a
    // pickle-based one, then the largest.
    let mut largest: Option<(PathBuf, (u8, u64))> = None;
    let mut largest_projector: Option<(PathBuf, (u8, u64))> = None;

    // Packages keep their layout, so weights can sit at any depth
    // (`weights/quant/model.gguf`). Hidden entries are Pumas's own or
    // repository plumbing, never weights.
    for entry in WalkDir::new(model_dir)
        .min_depth(1)
        .into_iter()
        .filter_entry(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
        .filter_map(|e| e.ok())
    {
        // A weight on another volume is a placed link; it ranks by
        // its target's size, and while the volume is away by the size its
        // manifest recorded is not known here, so it ranks as empty but is
        // still found.
        if !crate::model_library::volumes::placement::is_payload_file(
            entry.path(),
            entry.file_type(),
        ) {
            continue;
        }

        if selected_paths.is_some_and(|paths| {
            entry
                .path()
                .strip_prefix(model_dir)
                .is_ok_and(|relative| !paths.contains(relative))
        }) {
            continue;
        }
        let filename = entry.file_name().to_string_lossy();
        // Skip metadata files
        if filename == METADATA_FILENAME || filename == OVERRIDES_FILENAME {
            continue;
        }

        let ext = entry
            .path()
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();

        // Only consider model files
        if !MODEL_EXTENSIONS.contains(&ext.as_str()) {
            continue;
        }

        let size = std::fs::metadata(entry.path()).map_or(0, |meta| meta.len());
        {
            let key = rank(&filename, size);
            let slot = if crate::runtime_profiles::mmproj::is_projector_file_name(&filename) {
                &mut largest_projector
            } else {
                &mut largest
            };
            if slot.as_ref().is_none_or(|(path, previous)| {
                key > *previous || (key == *previous && entry.path() < path.as_path())
            }) {
                *slot = Some((entry.path().to_path_buf(), key));
            }
        }
    }

    largest.or(largest_projector).map(|(path, _)| path)
}

fn resolve_local_model_type_with_persisted_hints(
    index: &ModelIndex,
    library_root: &Path,
    model_dir: &Path,
    metadata: &ModelMetadata,
    file_type_info: Option<&ModelTypeInfo>,
) -> Result<ModelTypeResolution> {
    // A person's explicit category survives every re-detection: reclassify,
    // redetect and migration all resolve through here.
    if let Some(chosen) = user_chosen_category(metadata) {
        return Ok(ModelTypeResolution {
            model_type: chosen,
            source: USER_CATEGORY_SOURCE.to_string(),
            confidence: 1.0,
            review_reasons: Vec::new(),
        });
    }
    let (pipeline_tag, spec_model_type, huggingface_evidence) =
        classification_hints_from_persisted_sources(model_dir, metadata);

    let resolved = resolve_model_type_with_rules(
        index,
        model_dir,
        pipeline_tag.as_deref(),
        spec_model_type.as_deref(),
        huggingface_evidence.as_ref(),
    )?;
    let resolved =
        apply_unresolved_model_type_fallbacks(resolved, model_dir, library_root, file_type_info);

    Ok(apply_name_token_disambiguation(
        resolved,
        model_dir,
        library_root,
    ))
}

fn classification_hints_from_persisted_sources(
    model_dir: &Path,
    metadata: &ModelMetadata,
) -> (Option<String>, Option<String>, Option<HuggingFaceEvidence>) {
    let marker_hints = load_download_marker_hints(model_dir);
    let metadata_pipeline_tag = metadata
        .pipeline_tag
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);
    let marker_pipeline_tag = marker_hints
        .as_ref()
        .and_then(|marker| marker.pipeline_tag.as_deref())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);
    let metadata_huggingface_evidence = metadata.huggingface_evidence.clone();
    let marker_huggingface_evidence = marker_hints
        .as_ref()
        .and_then(|marker| marker.huggingface_evidence.clone());
    let huggingface_evidence =
        metadata_huggingface_evidence.or(marker_huggingface_evidence.clone());

    let pipeline_tag = metadata_pipeline_tag
        .or(marker_pipeline_tag)
        .or_else(|| {
            huggingface_evidence
                .as_ref()
                .and_then(|evidence| evidence.pipeline_tag.as_deref())
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(ToOwned::to_owned)
        })
        .or_else(|| {
            huggingface_evidence
                .as_ref()
                .and_then(|evidence| evidence.remote_kind.as_deref())
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(ToOwned::to_owned)
        });

    let spec_model_type = marker_hints
        .and_then(|marker| marker.model_type)
        .map(|value| value.trim().to_lowercase())
        .filter(|value| !value.is_empty() && value != "unknown" && value != "llm");

    (pipeline_tag, spec_model_type, huggingface_evidence)
}

fn load_download_marker_hints(model_dir: &Path) -> Option<DownloadMarkerHints> {
    let marker_path = model_dir.join(".pumas_download");
    let marker = match atomic_read_json::<Value>(&marker_path) {
        Ok(Some(value)) => value,
        Ok(None) => return None,
        Err(err) => {
            tracing::warn!(
                "Failed to read persisted download marker for {}: {}",
                model_dir.display(),
                err
            );
            return None;
        }
    };

    let object = match marker {
        Value::Object(object) => object,
        _ => return None,
    };

    let model_type = object
        .get("model_type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);
    let pipeline_tag = object
        .get("pipeline_tag")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);
    let huggingface_evidence = object
        .get("huggingface_evidence")
        .cloned()
        .and_then(|value| serde_json::from_value::<HuggingFaceEvidence>(value).ok());
    let selected_artifact = object
        .get("selected_artifact")
        .cloned()
        .and_then(|value| serde_json::from_value::<SelectedArtifactIdentity>(value).ok());
    let selected_artifact_id = selected_artifact
        .as_ref()
        .map(|artifact| artifact.artifact_id.clone());
    let selected_artifact_files = selected_artifact
        .as_ref()
        .map(|artifact| artifact.selected_filenames.clone())
        .filter(|files| !files.is_empty());
    let selected_artifact_quant = selected_artifact
        .as_ref()
        .and_then(|artifact| artifact.selected_quant.clone());
    let upstream_revision = selected_artifact
        .as_ref()
        .map(|artifact| artifact.revision.clone());

    if model_type.is_none()
        && pipeline_tag.is_none()
        && huggingface_evidence.is_none()
        && selected_artifact_id.is_none()
    {
        return None;
    }

    Some(DownloadMarkerHints {
        model_type,
        pipeline_tag,
        huggingface_evidence,
        selected_artifact_id,
        selected_artifact_files,
        selected_artifact_quant,
        upstream_revision,
    })
}

fn apply_name_token_disambiguation(
    mut resolved: ModelTypeResolution,
    model_dir: &Path,
    library_root: &Path,
) -> ModelTypeResolution {
    let Some(token_type) = detect_model_type_from_name_tokens(model_dir, library_root) else {
        return resolved;
    };

    if token_type == ModelType::Unknown || token_type == resolved.model_type {
        return resolved;
    }

    let should_override = matches!(
        (resolved.model_type, token_type),
        (ModelType::Llm, ModelType::Reranker)
    ) || matches!(
        (resolved.model_type, token_type),
        (ModelType::Llm, ModelType::Diffusion)
    ) && resolved.confidence <= 0.70;

    if should_override {
        apply_fallback_resolution(
            &mut resolved,
            token_type,
            "model-type-name-tokens",
            0.60,
            "model-type-fallback-name-tokens",
        );
    }

    resolved
}

/// Apply deterministic local fallbacks when rule-based resolver is unresolved.
fn apply_unresolved_model_type_fallbacks(
    mut resolved: ModelTypeResolution,
    model_dir: &Path,
    library_root: &Path,
    file_type_info: Option<&ModelTypeInfo>,
) -> ModelTypeResolution {
    if resolved.model_type != ModelType::Unknown || resolved.source != "unresolved" {
        return resolved;
    }

    if let Some(layout_type) = detect_model_type_from_directory_layout(model_dir) {
        apply_fallback_resolution(
            &mut resolved,
            layout_type,
            "model-type-directory-layout",
            0.75,
            "model-type-fallback-directory-layout",
        );
        return resolved;
    }

    let Some(file_type_info) = file_type_info.filter(|info| info.model_type != ModelType::Unknown)
    else {
        if let Some(token_type) = detect_model_type_from_name_tokens(model_dir, library_root) {
            apply_fallback_resolution(
                &mut resolved,
                token_type,
                "model-type-name-tokens",
                0.60,
                "model-type-fallback-name-tokens",
            );
        } else if let Some(bucket_type) = storage_bucket_category(model_dir, library_root) {
            // Nothing else describes the model, so the folder a person placed
            // it in is the only stated intent.
            apply_fallback_resolution(
                &mut resolved,
                bucket_type,
                "model-type-storage-bucket",
                0.55,
                "model-type-fallback-storage-bucket",
            );
        }
        return resolved;
    };

    apply_fallback_resolution(
        &mut resolved,
        file_type_info.model_type,
        "model-type-file-signature",
        0.65,
        "model-type-fallback-file-signature",
    );
    resolved
}

/// The refusal for a relocation whose target identity a stale index row holds.
fn stale_target_row(new_model_id: &str) -> PumasError {
    PumasError::Validation {
        field: "model_library.mutation".into(),
        message: format!(
            "An index row already holds {new_model_id} without its files; refresh the model \
             index, or delete that missing model, before moving a model there"
        ),
    }
}

/// The fallback the record of a package takes when its rules resolve nothing:
/// the primary file's format signature. A package that is placed before its
/// record is written (a staged download) is placed by the same fallback, so its
/// placement and its record state one category.
pub(crate) fn apply_file_signature_fallback(
    mut resolved: ModelTypeResolution,
    file_type_info: Option<&ModelTypeInfo>,
) -> ModelTypeResolution {
    if resolved.model_type != ModelType::Unknown || resolved.source != "unresolved" {
        return resolved;
    }
    if let Some(info) = file_type_info.filter(|info| info.model_type != ModelType::Unknown) {
        apply_fallback_resolution(
            &mut resolved,
            info.model_type,
            "model-type-file-signature",
            0.65,
            "model-type-fallback-file-signature",
        );
    }
    resolved
}

fn apply_fallback_resolution(
    resolved: &mut ModelTypeResolution,
    model_type: ModelType,
    source: &str,
    confidence: f64,
    fallback_reason: &str,
) {
    let mut review_reasons = std::mem::take(&mut resolved.review_reasons);
    review_reasons.retain(|reason| reason != "model-type-unresolved");
    review_reasons.push(fallback_reason.to_string());
    review_reasons.push("model-type-low-confidence".to_string());
    normalize_review_reasons(&mut review_reasons);

    resolved.model_type = model_type;
    resolved.source = source.to_string();
    resolved.confidence = confidence;
    resolved.review_reasons = review_reasons;
}

fn detect_model_type_from_directory_layout(model_dir: &Path) -> Option<ModelType> {
    let model_index = model_dir.join("model_index.json");
    if let Ok(data) = std::fs::read_to_string(&model_index) {
        if let Ok(json) = serde_json::from_str::<Value>(&data) {
            if let Some(class_name) = json.get("_class_name").and_then(|v| v.as_str()) {
                let class_name = class_name.trim().to_lowercase();
                if class_name.contains("pipeline")
                    || class_name.contains("flux")
                    || class_name.contains("diffusion")
                {
                    return Some(ModelType::Diffusion);
                }
                if class_name.contains("audio")
                    || class_name.contains("speech")
                    || class_name.contains("music")
                {
                    return Some(ModelType::Audio);
                }
                if class_name.contains("visionencoderdecoder")
                    || class_name.contains("florence")
                    || class_name.contains("paligemma")
                    || class_name.contains("idefics")
                    || class_name.contains("blip")
                    || class_name.contains("llava")
                    || class_name.contains("vlm")
                {
                    return Some(ModelType::Vlm);
                }
                if class_name.contains("vision")
                    || class_name.contains("image-classification")
                    || class_name.contains("segmentation")
                {
                    return Some(ModelType::Vision);
                }
            }
        }
    }

    let mut has_transformer = false;
    let mut has_vae = false;
    let mut has_text_encoder = false;
    let mut has_tokenizer = false;
    let mut has_processor = false;
    let mut has_vision_language_encoder = false;

    if let Ok(entries) = std::fs::read_dir(model_dir) {
        for entry in entries.filter_map(|e| e.ok()) {
            let name = entry.file_name().to_string_lossy().to_lowercase();
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if !is_dir {
                continue;
            }
            match name.as_str() {
                "transformer" => has_transformer = true,
                "vae" => has_vae = true,
                "text_encoder" | "text_encoder_2" => has_text_encoder = true,
                "tokenizer" | "tokenizer_2" => has_tokenizer = true,
                "processor" => has_processor = true,
                "vision_language_encoder" => has_vision_language_encoder = true,
                _ => {}
            }
        }
    }

    if has_transformer
        && has_vae
        && (has_text_encoder || has_tokenizer || has_processor || has_vision_language_encoder)
    {
        return Some(ModelType::Diffusion);
    }

    if has_transformer && (has_processor || has_vision_language_encoder) {
        return Some(ModelType::Vlm);
    }

    None
}

/// `model_type_resolution_source` recorded when a person chose the category.
pub(crate) const USER_CATEGORY_SOURCE: &str = "user";

/// The category a person chose for this model, if any.
pub(crate) fn user_chosen_category(metadata: &ModelMetadata) -> Option<ModelType> {
    if metadata.model_type_resolution_source.as_deref() != Some(USER_CATEGORY_SOURCE) {
        return None;
    }
    metadata
        .model_type
        .as_deref()
        .and_then(|value| value.parse::<ModelType>().ok())
        .filter(|category| *category != ModelType::Unknown)
}

/// The category named by a model's storage bucket (its first library-relative
/// folder), when that folder is a category name.
fn storage_bucket_category(model_dir: &Path, library_root: &Path) -> Option<ModelType> {
    let relative = model_dir.strip_prefix(library_root).ok()?;
    if relative.components().count() < 2 {
        return None;
    }
    let bucket = relative.components().next()?.as_os_str().to_str()?;
    match bucket.parse::<ModelType>() {
        Ok(category) if category != ModelType::Unknown && category.as_str() == bucket => {
            Some(category)
        }
        _ => None,
    }
}

fn detect_model_type_from_name_tokens(model_dir: &Path, library_root: &Path) -> Option<ModelType> {
    // Host/library ancestors are not model evidence (and temporary directory
    // names can contain classification tokens). Preserve only library-relative
    // type/family/name hints plus immediate members; external paths use basename.
    // The first library segment is the storage bucket chosen at import, not
    // evidence: counting it would keep re-confirming a stale category.
    let mut token_pool = model_dir
        .strip_prefix(library_root)
        .ok()
        .filter(|relative| {
            !relative.as_os_str().is_empty()
                && relative
                    .components()
                    .all(|part| matches!(part, Component::Normal(_)))
        })
        .map(|relative| {
            let mut parts = relative.components();
            if relative.components().count() > 1 {
                parts.next();
            }
            parts.as_path().to_string_lossy().to_lowercase()
        })
        .or_else(|| {
            model_dir
                .file_name()
                .map(|name| name.to_string_lossy().to_lowercase())
        })
        .unwrap_or_default();
    if let Ok(entries) = std::fs::read_dir(model_dir) {
        for entry in entries.filter_map(|e| e.ok()) {
            let name = entry.file_name().to_string_lossy().to_lowercase();
            token_pool.push(' ');
            token_pool.push_str(&name);
        }
    }

    let contains_any = |needles: &[&str]| needles.iter().any(|needle| token_pool.contains(needle));

    if contains_any(&[
        "stable-audio",
        "soundeffect",
        "sound_effect",
        "musicgen",
        "text-to-speech",
        "text_to_speech",
        "speech-synthesis",
        "speech_synthesis",
        "kitten-tts",
        "kitten_tts",
        "-tts-",
        "_tts_",
        "tts-",
        "tts_",
        "whisper",
        "audio",
        "speech",
        "bark",
    ]) {
        return Some(ModelType::Audio);
    }

    if contains_any(&[
        "qwen-image",
        "image-edit",
        "image-turbo",
        "image_turbo",
        "flux",
        "stable-diffusion",
        "stable_diffusion",
        "sd-turbo",
        "sd_turbo",
        "sdxl",
        "diffusion",
        "inpaint",
        "unblur",
        "upscale",
        "glm-image",
    ]) {
        return Some(ModelType::Diffusion);
    }

    if contains_any(&[
        "llava",
        "florence",
        "paligemma",
        "idefics",
        "vlm",
        "-vl",
        "_vl",
        "vision-language",
        "vision_language",
    ]) {
        return Some(ModelType::Vlm);
    }

    if contains_any(&["depthpro", "depth_pro", "depth-anything", "vision"]) {
        return Some(ModelType::Vision);
    }

    if contains_any(&["reranker", "re-ranker", "text-ranking", "text_ranking"]) {
        return Some(ModelType::Reranker);
    }

    if contains_any(&["embedding", "sentence-transformers", "bge", "e5", "gte"]) {
        return Some(ModelType::Embedding);
    }

    if contains_any(&[
        "gguf",
        ".gguf.part",
        "nemotron",
        "llama",
        "mistral",
        "qwen",
        "glm-",
        "gpt",
    ]) {
        return Some(ModelType::Llm);
    }

    None
}

/// Verify the hash of a model file against stored metadata.
///
/// Returns Ok(true) if hash matches or no hash stored, Ok(false) if mismatch,
/// or Err if verification failed due to I/O error.
fn verify_model_hash(
    library: &ModelLibrary,
    model_dir: &Path,
    metadata: &ModelMetadata,
) -> std::result::Result<bool, String> {
    // Find the primary model file
    let selected = super::importer::publication::acquired_primary_model_file(library, model_dir)
        .map_err(|error| error.to_string())?;
    // A record written before safe formats outranked pickle hashed its
    // largest file; that file is the hash's owner when the primary differs.
    let legacy = if selected.is_some() {
        None
    } else {
        find_largest_model_file(model_dir)
    };
    let primary_file = match selected.or_else(|| find_primary_model_file(model_dir)) {
        Some(path) => path,
        None => return Ok(true), // No model file found, nothing to verify
    };

    // Get stored hashes from metadata
    let hashes = match &metadata.hashes {
        Some(h) => h,
        None => return Ok(true), // No hashes stored, nothing to verify
    };
    if let Some(legacy) = legacy.filter(|legacy| *legacy != primary_file) {
        let matches = |path: &Path| -> std::result::Result<bool, String> {
            if let Some(expected) = hashes.sha256.as_deref().filter(|hash| !hash.is_empty()) {
                return match verify_sha256(path, expected) {
                    Ok(()) => Ok(true),
                    Err(PumasError::HashMismatch { .. }) => Ok(false),
                    Err(e) => Err(format!("Failed to verify SHA256: {}", e)),
                };
            }
            if let Some(expected) = hashes.blake3.as_deref().filter(|hash| !hash.is_empty()) {
                return match verify_blake3(path, expected) {
                    Ok(()) => Ok(true),
                    Err(PumasError::HashMismatch { .. }) => Ok(false),
                    Err(e) => Err(format!("Failed to verify BLAKE3: {}", e)),
                };
            }
            Ok(true)
        };
        if matches(&primary_file)? || matches(&legacy)? {
            return Ok(true);
        }
        tracing::warn!(
            "Stored hash matches neither {:?} nor {:?}",
            primary_file,
            legacy
        );
        return Ok(false);
    }

    // Prefer SHA256 if available, fall back to BLAKE3
    if let Some(ref expected_sha256) = hashes.sha256 {
        if !expected_sha256.is_empty() {
            return match verify_sha256(&primary_file, expected_sha256) {
                Ok(()) => Ok(true),
                Err(PumasError::HashMismatch { expected, actual }) => {
                    tracing::warn!(
                        "SHA256 mismatch for {:?}: expected {}, got {}",
                        primary_file,
                        expected,
                        actual
                    );
                    Ok(false)
                }
                Err(e) => Err(format!("Failed to verify SHA256: {}", e)),
            };
        }
    }

    if let Some(ref expected_blake3) = hashes.blake3 {
        if !expected_blake3.is_empty() {
            return match verify_blake3(&primary_file, expected_blake3) {
                Ok(()) => Ok(true),
                Err(PumasError::HashMismatch { expected, actual }) => {
                    tracing::warn!(
                        "BLAKE3 mismatch for {:?}: expected {}, got {}",
                        primary_file,
                        expected,
                        actual
                    );
                    Ok(false)
                }
                Err(e) => Err(format!("Failed to verify BLAKE3: {}", e)),
            };
        }
    }

    // No hashes to verify
    Ok(true)
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct DownloadProjectionStatus {
    incomplete: bool,
    has_part_files: bool,
    missing_expected_files: usize,
    downloaded_size_bytes: u64,
    progress: Option<f64>,
}

/// Compute download state from the selected artifact's expected files on disk.
fn download_projection_status(
    model_dir: &Path,
    metadata: &ModelMetadata,
) -> DownloadProjectionStatus {
    let has_part_files = has_pending_download_artifacts(model_dir);

    let expected_files = metadata.expected_files.as_deref().unwrap_or(&[]);
    let missing_expected_files = if expected_files.is_empty() {
        0
    } else {
        expected_files
            .iter()
            // A placed file whose volume is away is not missing.
            .filter(|relative_path| {
                !recorded_file(model_dir, relative_path).is_some_and(|path| {
                    crate::model_library::volumes::placement::exists_or_placed(&path)
                })
            })
            .count()
    };
    let has_complete_gguf_outside_partial_selection = metadata.match_source.as_deref()
        == Some("download_partial")
        && has_complete_gguf_payload_outside_expected_files(model_dir, expected_files);

    let incomplete = (has_part_files || missing_expected_files > 0)
        && !has_complete_gguf_outside_partial_selection;
    let downloaded_size_bytes = downloaded_artifact_size_bytes(model_dir, expected_files);
    let progress = metadata.size_bytes.filter(|total| *total > 0).map(|total| {
        let projected = (downloaded_size_bytes as f64 / total as f64).clamp(0.0, 1.0);
        if incomplete {
            projected.min(0.99)
        } else {
            projected
        }
    });

    DownloadProjectionStatus {
        incomplete,
        has_part_files,
        missing_expected_files,
        downloaded_size_bytes,
        progress,
    }
}

fn downloaded_artifact_size_bytes(model_dir: &Path, expected_files: &[String]) -> u64 {
    if expected_files.is_empty() {
        return payload_size_bytes_in_model_dir(model_dir);
    }

    expected_files
        .iter()
        .filter_map(|relative_path| {
            let complete_path = recorded_file(model_dir, relative_path)?;
            if complete_path.is_file() {
                return complete_path.metadata().ok().map(|metadata| metadata.len());
            }

            model_dir
                .join(format!("{relative_path}.part"))
                .metadata()
                .ok()
                .filter(|metadata| metadata.is_file())
                .map(|metadata| metadata.len())
        })
        .sum()
}

fn has_complete_gguf_payload_outside_expected_files(
    model_dir: &Path,
    expected_files: &[String],
) -> bool {
    if expected_files.is_empty() {
        return false;
    }

    let expected = expected_files
        .iter()
        .map(|value| value.replace('\\', "/"))
        .collect::<HashSet<_>>();

    WalkDir::new(model_dir)
        .min_depth(1)
        .max_depth(2)
        .into_iter()
        .filter_map(|entry| entry.ok())
        .any(|entry| {
            if !entry.file_type().is_file() {
                return false;
            }
            let name = entry.file_name().to_string_lossy();
            if name.ends_with(".part")
                || !name
                    .rsplit_once('.')
                    .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("gguf"))
            {
                return false;
            }

            let Ok(relative) = entry.path().strip_prefix(model_dir) else {
                return false;
            };
            let relative = relative.to_string_lossy().replace('\\', "/");
            !expected.contains(&relative)
        })
}

fn has_pending_download_artifacts(model_dir: &Path) -> bool {
    WalkDir::new(model_dir)
        .min_depth(1)
        .max_depth(6)
        .into_iter()
        .filter_map(|e| e.ok())
        .any(|entry| {
            if !entry.file_type().is_file() {
                return false;
            }
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                return false;
            };
            let Some(complete_name) = name.strip_suffix(".part") else {
                return false;
            };
            let complete = path.with_file_name(complete_name);
            !complete.is_file()
                && crate::model_library::volumes::placement::placed_payload(&complete).is_none()
        })
}

fn extract_string_array(metadata: &Value, key: &str) -> Vec<String> {
    metadata
        .get(key)
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum BackendSignal {
    None,
    Single(String),
    Ambiguous,
}

fn apply_recommended_backend_hint(
    metadata: &mut ModelMetadata,
    active_bindings: &[ModelDependencyBindingRecord],
) {
    if let Some(explicit) = metadata.recommended_backend.as_deref() {
        metadata.recommended_backend =
            normalize_recommended_backend(Some(explicit)).or_else(|| {
                let trimmed = explicit.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                }
            });
        return;
    }

    metadata.recommended_backend = derive_recommended_backend(metadata, active_bindings);
}

fn derive_recommended_backend(
    metadata: &ModelMetadata,
    active_bindings: &[ModelDependencyBindingRecord],
) -> Option<String> {
    match resolve_backend_signal(
        active_bindings
            .iter()
            .filter_map(|binding| normalize_recommended_backend(binding.backend_key.as_deref())),
    ) {
        BackendSignal::Single(backend) => return Some(backend),
        BackendSignal::Ambiguous => return None,
        BackendSignal::None => {}
    }

    match resolve_backend_signal(
        metadata
            .runtime_engine_hints
            .iter()
            .flatten()
            .filter_map(|engine| normalize_recommended_backend(Some(engine.as_str()))),
    ) {
        BackendSignal::Single(backend) => return Some(backend),
        BackendSignal::Ambiguous => return None,
        BackendSignal::None => {}
    }

    let formats = collect_format_hints(metadata);
    if formats.is_empty() {
        return None;
    }
    match resolve_backend_signal(
        crate::models::detect_compatible_engines(&formats)
            .into_iter()
            .filter_map(|engine| normalize_recommended_backend(Some(engine.as_str()))),
    ) {
        BackendSignal::Single(backend) => Some(backend),
        BackendSignal::Ambiguous | BackendSignal::None => None,
    }
}

fn resolve_backend_signal<I>(candidates: I) -> BackendSignal
where
    I: IntoIterator<Item = String>,
{
    let unique = candidates.into_iter().collect::<BTreeSet<_>>();
    match unique.len() {
        0 => BackendSignal::None,
        1 => BackendSignal::Single(unique.into_iter().next().unwrap_or_default()),
        _ => BackendSignal::Ambiguous,
    }
}

fn collect_format_hints(metadata: &ModelMetadata) -> Vec<String> {
    let mut formats = BTreeSet::new();

    for tag in metadata.tags.iter().flatten() {
        match tag.trim().to_lowercase().as_str() {
            "gguf" | "ggml" | "safetensors" | "pytorch" | "onnx" | "basalt" | "tensorrt"
            | "bin" => {
                formats.insert(tag.trim().to_lowercase());
            }
            _ => {}
        }
    }

    for file in metadata.files.iter().flatten() {
        let ext = Path::new(&file.name)
            .extension()
            .and_then(|ext| ext.to_str())
            .map(str::to_lowercase);
        match ext.as_deref() {
            Some("gguf") => {
                formats.insert("gguf".to_string());
            }
            Some("ggml") => {
                formats.insert("ggml".to_string());
            }
            Some("safetensors") => {
                formats.insert("safetensors".to_string());
            }
            Some("onnx") => {
                formats.insert("onnx".to_string());
            }
            Some("basalt") => {
                formats.insert("basalt".to_string());
            }
            Some("bin") | Some("pt") | Some("pth") => {
                formats.insert("pytorch".to_string());
            }
            Some("trt") | Some("engine") => {
                formats.insert("tensorrt".to_string());
            }
            _ => {}
        }
    }

    formats.into_iter().collect()
}

fn unresolved_model_ref(input: &str, code: &str, message: &str) -> PumasModelRef {
    PumasModelRef {
        model_ref_contract_version: crate::models::PUMAS_MODEL_REF_CONTRACT_VERSION,
        model_id: String::new(),
        revision: None,
        selected_artifact_id: None,
        selected_artifact_path: None,
        migration_diagnostics: vec![ModelRefMigrationDiagnostic {
            code: code.to_string(),
            message: message.to_string(),
            input: Some(input.to_string()),
        }],
    }
}

/// Result of a deep scan operation.
#[derive(Debug, Clone, Default)]
pub struct DeepScanResult {
    /// Total number of model directories found
    pub total_models: usize,
    /// Number of models successfully indexed
    pub indexed: usize,
    /// Number of models with verified hashes
    pub hash_verified: usize,
    /// Models with hash mismatches
    pub hash_mismatches: Vec<(PathBuf, String)>,
    /// Errors encountered
    pub errors: Vec<(PathBuf, String)>,
}

/// Progress update for deep scan.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct DeepScanProgress {
    /// Current model number (1-indexed)
    pub current: usize,
    /// Total models to process
    pub total: usize,
    /// Current model being processed
    pub current_model: String,
    /// Current stage
    pub stage: &'static str,
}

/// Library statistics.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct LibraryStats {
    /// Total number of models
    pub total_models: usize,
    /// Total size in bytes
    pub total_size_bytes: u64,
    /// Count by model type
    pub by_type: HashMap<String, usize>,
    /// Count by family
    pub by_family: HashMap<String, usize>,
}

#[cfg(test)]
mod tests {
    mod hf_load_target_tests {
        include!("hf_load_target_tests.rs");
    }

    use super::*;
    use crate::intent::{AcquisitionPolicy, ModelRequirement, ModelSelector};
    use crate::models::{
        BackendHintFacts, ModelArtifactState, ModelEntryPathState, ModelFactFamily,
        ModelLibraryChangeKind, ModelLibraryRefreshScope, PackageFactStatus, PumasArtifactConsumer,
        PumasArtifactLoadTargetDiagnosticCode, PumasArtifactLoadTargetResolutionMode,
        PACKAGE_FACTS_CONTRACT_VERSION,
    };
    use std::io::Write;
    use tempfile::TempDir;

    async fn setup_library() -> (TempDir, ModelLibrary) {
        let temp_dir = TempDir::new().unwrap();
        let library = ModelLibrary::new(temp_dir.path()).await.unwrap();
        (temp_dir, library)
    }

    async fn setup_library_relative_to_cwd() -> (TempDir, ModelLibrary) {
        let temp_dir = tempfile::Builder::new()
            .prefix("pumas-library-relative-")
            .tempdir_in(".")
            .unwrap();
        let cwd = std::env::current_dir().unwrap();
        let relative_root = temp_dir.path().strip_prefix(&cwd).unwrap().to_path_buf();
        let library = ModelLibrary::new(relative_root).await.unwrap();
        (temp_dir, library)
    }

    fn install_test_mutation_authority(temp_dir: &TempDir, library: &ModelLibrary) {
        let root =
            crate::model_library::DownloadDestinationRoot::open(library.library_root()).unwrap();
        let download_state = temp_dir.path().join("download-state");
        std::fs::create_dir_all(&download_state).unwrap();
        let downloads = Arc::new(crate::model_library::DownloadPersistence::new(
            &download_state,
        ));
        library
            .install_mutation_authority(crate::api::RuntimeTasks::new(), root, downloads)
            .unwrap();
    }

    #[tokio::test]
    async fn list_models_returns_every_record_beyond_legacy_search_cap() {
        const MODEL_COUNT: usize = 10_001;
        let (_temp_dir, library) = setup_library().await;

        let mut connection = rusqlite::Connection::open(library.index().db_path()).unwrap();
        let transaction = connection.transaction().unwrap();
        {
            let mut insert = transaction
                .prepare(
                    "INSERT INTO models (
                        id, path, cleaned_name, official_name, model_type,
                        tags_json, hashes_json, metadata_json, updated_at
                    ) VALUES (?1, ?2, ?3, ?4, 'llm', '[]', '{}', '{}', ?5)",
                )
                .unwrap();
            for index in 0..MODEL_COUNT {
                let id = format!("llm/catalog/model-{index:05}");
                insert
                    .execute(rusqlite::params![
                        id,
                        format!("/library/llm/catalog/model-{index:05}"),
                        format!("model-{index:05}"),
                        format!("Model {index:05}"),
                        format!("2026-09-03T00:00:{:02}Z", index % 60),
                    ])
                    .unwrap();
            }
        }
        transaction.commit().unwrap();

        let models = library.list_models().await.unwrap();
        assert_eq!(models.len(), MODEL_COUNT);
        assert_eq!(
            models.first().map(|model| model.id.as_str()),
            Some("llm/catalog/model-00000")
        );
        assert_eq!(
            models.last().map(|model| model.id.as_str()),
            Some("llm/catalog/model-10000")
        );
    }

    #[tokio::test]
    async fn list_models_propagates_corrupt_row_decode_failure() {
        let (_temp_dir, library) = setup_library().await;
        let connection = rusqlite::Connection::open(library.index().db_path()).unwrap();
        connection
            .execute_batch(
                "DROP TRIGGER model_search_ai;
                 DROP TRIGGER model_search_au;
                 DROP TRIGGER model_search_ad;",
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO models (
                    id, path, cleaned_name, official_name, model_type,
                    tags_json, hashes_json, metadata_json, updated_at
                ) VALUES (?1, ?2, ?3, ?4, 'llm', ?5, '{}', '{}', ?6)",
                rusqlite::params![
                    "llm/catalog/corrupt",
                    "/library/llm/catalog/corrupt",
                    "corrupt",
                    "Corrupt",
                    rusqlite::types::Value::Blob(vec![0xff]),
                    "2026-09-03T00:00:00Z",
                ],
            )
            .unwrap();

        // Paginated search and the complete list both surface the damaged
        // row rather than presenting a partial catalog as success.
        assert!(library.index().search("", None, None, 10, 0).is_err());
        assert!(library.list_models().await.is_err());
    }

    fn write_min_safetensors(path: &Path) {
        let header = b"{}";
        let header_size: u64 = header.len() as u64;
        let mut content = header_size.to_le_bytes().to_vec();
        content.extend_from_slice(header);
        content.extend_from_slice(&[0u8; 64]);

        let mut file = std::fs::File::create(path).unwrap();
        file.write_all(&content).unwrap();
    }

    fn create_external_diffusers_bundle(root: &Path) -> PathBuf {
        let bundle_root = root.join("tiny-sd-turbo");
        std::fs::create_dir_all(bundle_root.join("unet")).unwrap();
        std::fs::create_dir_all(bundle_root.join("vae")).unwrap();
        std::fs::create_dir_all(bundle_root.join("text_encoder")).unwrap();
        std::fs::create_dir_all(bundle_root.join("tokenizer")).unwrap();
        write_min_safetensors(
            &bundle_root
                .join("unet")
                .join("diffusion_pytorch_model.safetensors"),
        );
        write_min_safetensors(
            &bundle_root
                .join("vae")
                .join("diffusion_pytorch_model.safetensors"),
        );
        write_min_safetensors(&bundle_root.join("text_encoder").join("model.safetensors"));
        std::fs::write(
            bundle_root.join("tokenizer").join("tokenizer.json"),
            r#"{"tokenizer":"tiny-sd-turbo"}"#,
        )
        .unwrap();
        std::fs::write(
            bundle_root.join("model_index.json"),
            r#"{
  "_class_name": "StableDiffusionPipeline",
  "unet": ["diffusers", "UNet2DConditionModel"],
  "vae": ["diffusers", "AutoencoderKL"],
  "text_encoder": ["transformers", "CLIPTextModel"],
  "tokenizer": ["transformers", "CLIPTokenizer"]
}"#,
        )
        .unwrap();
        bundle_root
    }

    fn create_sd_turbo_bundle(root: &Path) -> PathBuf {
        let bundle_root = create_external_diffusers_bundle(root);
        std::fs::write(
            bundle_root.join("model_index.json"),
            r#"{
  "_class_name": "StableDiffusionPipeline",
  "_diffusers_version": "0.32.0",
  "_name_or_path": "stabilityai/sd-turbo",
  "scheduler": ["diffusers", "EulerDiscreteScheduler"],
  "unet": ["diffusers", "UNet2DConditionModel"],
  "vae": ["diffusers", "AutoencoderTiny"],
  "text_encoder": ["transformers", "CLIPTextModel"],
  "tokenizer": ["transformers", "CLIPTokenizer"]
}"#,
        )
        .unwrap();
        std::fs::create_dir_all(bundle_root.join("scheduler")).unwrap();
        std::fs::write(
            bundle_root.join("scheduler").join("scheduler_config.json"),
            r#"{"scheduler":"euler"}"#,
        )
        .unwrap();
        bundle_root
    }

    fn artifact_target_request(
        model_id: &str,
        selected_artifact_id: &str,
        resolution_mode: PumasArtifactLoadTargetResolutionMode,
    ) -> ResolveModelArtifactLoadTargetRequest {
        ResolveModelArtifactLoadTargetRequest {
            model_ref: PumasModelRef {
                model_id: model_id.to_string(),
                selected_artifact_id: Some(selected_artifact_id.to_string()),
                selected_artifact_path: Some(format!("{model_id}/{selected_artifact_id}")),
                ..PumasModelRef::default()
            },
            expected_artifact_kind: Some(PackageArtifactKind::DiffusersBundle),
            caller_observed_entry_path: None,
            caller_observed_package_facts_contract_version: None,
            resolution_mode,
            consumer: PumasArtifactConsumer {
                consumer_name: "pantograph-test".to_string(),
                task_kind: Some("image_generation".to_string()),
                runtime_family: Some("pytorch.diffusers".to_string()),
            },
        }
    }

    fn external_diffusers_cache_summary(
        model_id: &str,
        selected_artifact_id: &str,
        entry_path: &Path,
    ) -> ModelPackageFactsCacheRecord {
        let summary = ResolvedModelPackageFactsSummary {
            package_facts_contract_version: PACKAGE_FACTS_CONTRACT_VERSION,
            model_ref: PumasModelRef {
                model_id: model_id.to_string(),
                selected_artifact_id: Some(selected_artifact_id.to_string()),
                selected_artifact_path: Some(format!("{model_id}/{selected_artifact_id}")),
                ..PumasModelRef::default()
            },
            artifact_kind: PackageArtifactKind::DiffusersBundle,
            entry_path: entry_path.display().to_string(),
            storage_kind: StorageKind::ExternalReference,
            validation_state: AssetValidationState::Valid,
            task: TaskEvidence {
                task_type_primary: Some("text-to-image".to_string()),
                ..TaskEvidence::default()
            },
            backend_hints: BackendHintFacts::default(),
            requires_custom_code: false,
            config_status: PackageFactStatus::Uninspected,
            tokenizer_status: PackageFactStatus::Uninspected,
            processor_status: PackageFactStatus::Uninspected,
            generation_config_status: PackageFactStatus::Uninspected,
            generation_defaults_status: PackageFactStatus::Uninspected,
            image_generation_family_evidence: Vec::new(),
            diffusers_pipeline_class: Some("StableDiffusionPipeline".to_string()),
            gguf_architecture: None,
            diagnostic_codes: Vec::new(),
        };

        ModelPackageFactsCacheRecord {
            model_id: model_id.to_string(),
            selected_artifact_id: selected_artifact_id.to_string(),
            cache_scope: ModelPackageFactsCacheScope::Summary,
            package_facts_contract_version: i64::from(PACKAGE_FACTS_CONTRACT_VERSION),
            producer_revision: None,
            source_fingerprint: "external-diffusers-fixture".to_string(),
            facts_json: serde_json::to_string(&summary).unwrap(),
            cached_at: "2026-05-17T00:00:00Z".to_string(),
            updated_at: "2026-05-17T00:00:00Z".to_string(),
        }
    }

    fn normalize_path_separators(value: &str) -> String {
        value.replace('\\', "/")
    }

    #[tokio::test]
    async fn test_indexed_metadata_marks_partial_download_when_part_exists() {
        let (_, library) = setup_library().await;
        let model_dir = library.build_model_path("llm", "test", "partial-model");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("weights.gguf.part"), b"partial").unwrap();

        let metadata = ModelMetadata {
            model_id: Some("llm/test/partial-model".to_string()),
            family: Some("test".to_string()),
            model_type: Some("llm".to_string()),
            official_name: Some("Partial Model".to_string()),
            cleaned_name: Some("partial-model".to_string()),
            expected_files: Some(vec!["weights.gguf".to_string()]),
            size_bytes: Some(20),
            ..Default::default()
        };

        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let record = library
            .get_model("llm/test/partial-model")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.metadata["download_incomplete"].as_bool(), Some(true));
        assert_eq!(
            record.metadata["download_has_part_files"].as_bool(),
            Some(true)
        );
        assert_eq!(
            record.metadata["download_missing_expected_files"].as_u64(),
            Some(1)
        );
        assert_eq!(record.metadata["downloaded_size_bytes"].as_u64(), Some(7));
        assert_eq!(record.metadata["download_progress"].as_f64(), Some(0.35));
        assert_eq!(
            record.metadata[PRIMARY_FORMAT_METADATA_KEY].as_str(),
            Some("gguf")
        );
    }

    #[tokio::test]
    async fn test_incomplete_projection_never_reports_complete_progress() {
        let (_, library) = setup_library().await;
        let model_dir = library.build_model_path("llm", "test", "not-yet-finalized");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("weights.gguf.part"), b"complete").unwrap();

        let metadata = ModelMetadata {
            model_id: Some("llm/test/not-yet-finalized".to_string()),
            family: Some("test".to_string()),
            model_type: Some("llm".to_string()),
            official_name: Some("Not Yet Finalized".to_string()),
            cleaned_name: Some("not-yet-finalized".to_string()),
            expected_files: Some(vec!["weights.gguf".to_string()]),
            size_bytes: Some(8),
            ..Default::default()
        };

        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let record = library
            .get_model("llm/test/not-yet-finalized")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.metadata["download_incomplete"], true);
        assert_eq!(record.metadata["download_progress"], 0.99);
    }

    #[tokio::test]
    async fn test_partial_download_projection_keeps_complete_gguf_variant_available() {
        let (_, library) = setup_library().await;
        let model_dir = library.build_model_path("vlm", "test", "mixed-gguf-partial");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("model-Q4_K_M.gguf.part"), b"partial").unwrap();
        std::fs::write(model_dir.join("model-Q5_K_M.gguf"), b"complete").unwrap();

        let metadata = ModelMetadata {
            model_id: Some("vlm/test/mixed-gguf-partial".to_string()),
            family: Some("test".to_string()),
            model_type: Some("vlm".to_string()),
            official_name: Some("Mixed GGUF Partial".to_string()),
            cleaned_name: Some("mixed-gguf-partial".to_string()),
            match_source: Some("download_partial".to_string()),
            expected_files: Some(vec!["model-Q4_K_M.gguf".to_string()]),
            files: Some(vec![crate::models::ModelFileInfo {
                name: "model-Q5_K_M.gguf".to_string(),
                original_name: None,
                size: Some(10_000),
                sha256: None,
                blake3: None,
            }]),
            ..Default::default()
        };

        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let record = library
            .get_model("vlm/test/mixed-gguf-partial")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            record.metadata["download_incomplete"].as_bool(),
            Some(false)
        );
        assert_eq!(
            record.metadata["download_has_part_files"].as_bool(),
            Some(true)
        );
        assert_eq!(
            record.metadata[QUANTIZATION_METADATA_KEY].as_str(),
            Some("Q5_K_M")
        );
    }

    #[tokio::test]
    async fn test_partial_download_format_projection_ignores_json_sidecars() {
        let (_, library) = setup_library().await;
        let model_dir = library.build_model_path("llm", "test", "json-sidecar-partial");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("config.json"), b"{}").unwrap();
        std::fs::write(model_dir.join("tokenizer.json"), b"{}").unwrap();
        std::fs::write(model_dir.join("weights-Q4_K_M.gguf.part"), b"partial").unwrap();

        let metadata = ModelMetadata {
            model_id: Some("llm/test/json-sidecar-partial".to_string()),
            family: Some("test".to_string()),
            model_type: Some("llm".to_string()),
            official_name: Some("JSON Sidecar Partial".to_string()),
            cleaned_name: Some("json-sidecar-partial".to_string()),
            files: Some(vec![
                crate::models::ModelFileInfo {
                    name: "config.json".to_string(),
                    original_name: None,
                    size: Some(10_000),
                    sha256: None,
                    blake3: None,
                },
                crate::models::ModelFileInfo {
                    name: "weights-Q4_K_M.gguf.part".to_string(),
                    original_name: None,
                    size: Some(2_000),
                    sha256: None,
                    blake3: None,
                },
            ]),
            expected_files: Some(vec![
                "config.json".to_string(),
                "weights-Q4_K_M.gguf".to_string(),
            ]),
            ..Default::default()
        };

        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let record = library
            .get_model("llm/test/json-sidecar-partial")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            record.metadata[PRIMARY_FORMAT_METADATA_KEY].as_str(),
            Some("gguf")
        );
        assert_ne!(
            record.metadata[PRIMARY_FORMAT_METADATA_KEY].as_str(),
            Some("json")
        );
    }

    #[tokio::test]
    async fn test_partial_download_quant_projection_detects_nvfp4() {
        let (_, library) = setup_library().await;
        let partial_dir = library.build_model_path("llm", "forturne", "qwen3-reranker-4b-nvfp4");
        std::fs::create_dir_all(&partial_dir).unwrap();
        std::fs::write(
            partial_dir.join("config.json"),
            r#"{"architectures":["Qwen3ForRewardModel"],"model_type":"qwen3"}"#,
        )
        .unwrap();
        std::fs::write(partial_dir.join("model.safetensors.part"), b"partial").unwrap();

        let partial_metadata = ModelMetadata {
            model_id: Some("llm/forturne/qwen3-reranker-4b-nvfp4".to_string()),
            family: Some("forturne".to_string()),
            model_type: Some("reranker".to_string()),
            cleaned_name: Some("qwen3-reranker-4b-nvfp4".to_string()),
            official_name: Some("Qwen3-Reranker-4B-NVFP4".to_string()),
            match_source: Some("download_partial".to_string()),
            pipeline_tag: Some("text-generation".to_string()),
            ..Default::default()
        };

        library
            .upsert_index_from_metadata(&partial_dir, &partial_metadata)
            .unwrap();

        let record = library
            .get_model("llm/forturne/qwen3-reranker-4b-nvfp4")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            record.metadata[QUANTIZATION_METADATA_KEY].as_str(),
            Some("NVFP4")
        );
    }

    #[tokio::test]
    async fn test_indexed_metadata_ignores_stale_part_beside_complete_file() {
        let (_, library) = setup_library().await;
        let model_dir = library.build_model_path("llm", "test", "complete-model");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("weights.gguf"), b"complete").unwrap();
        std::fs::write(model_dir.join("weights.gguf.part"), b"stale").unwrap();

        let metadata = ModelMetadata {
            model_id: Some("llm/test/complete-model".to_string()),
            family: Some("test".to_string()),
            model_type: Some("llm".to_string()),
            official_name: Some("Complete Model".to_string()),
            cleaned_name: Some("complete-model".to_string()),
            expected_files: Some(vec!["weights.gguf".to_string()]),
            ..Default::default()
        };

        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let record = library
            .get_model("llm/test/complete-model")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            record.metadata["download_incomplete"].as_bool(),
            Some(false)
        );
        assert_eq!(
            record.metadata["download_has_part_files"].as_bool(),
            Some(false)
        );
        assert_eq!(
            record.metadata["download_missing_expected_files"].as_u64(),
            Some(0)
        );
    }

    #[tokio::test]
    async fn test_startup_preserves_byte_complete_partial_artifact_until_download_owner() {
        let (temp_dir, library) = setup_library().await;
        let model_dir = library.build_model_path("llm", "test", "ready-model");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("weights.gguf.part"), b"complete").unwrap();
        std::fs::write(model_dir.join(".pumas_download"), b"{}").unwrap();

        let metadata = ModelMetadata {
            model_id: Some("llm/test/ready-model".to_string()),
            model_type: Some("llm".to_string()),
            family: Some("test".to_string()),
            official_name: Some("Ready Model".to_string()),
            cleaned_name: Some("ready-model".to_string()),
            expected_files: Some(vec!["weights.gguf".to_string()]),
            size_bytes: Some(8),
            match_source: Some("download_partial".to_string()),
            review_reasons: Some(vec!["download-partial".to_string()]),
            metadata_needs_review: Some(true),
            review_status: Some("pending".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        drop(library);

        let reopened = ModelLibrary::new(temp_dir.path()).await.unwrap();

        assert!(!model_dir.join("weights.gguf").exists());
        assert_eq!(
            std::fs::read(model_dir.join("weights.gguf.part")).unwrap(),
            b"complete"
        );
        assert!(model_dir.join(".pumas_download").exists());

        let partial_metadata = reopened.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(
            partial_metadata.match_source.as_deref(),
            Some("download_partial")
        );
        assert_eq!(partial_metadata.metadata_needs_review, Some(true));
        assert_eq!(partial_metadata.review_status.as_deref(), Some("pending"));
        assert_eq!(
            partial_metadata.review_reasons,
            Some(vec!["download-partial".to_string()])
        );

        let record = reopened
            .index()
            .get("llm/test/ready-model")
            .unwrap()
            .unwrap();
        assert_eq!(record.metadata["download_incomplete"], true);
        assert_eq!(record.metadata["download_progress"], 0.99);
    }

    #[tokio::test]
    async fn test_startup_preserves_byte_complete_multi_file_partial_until_download_owner() {
        let (temp_dir, library) = setup_library().await;
        let model_dir = library.build_model_path("diffusion", "test", "ready-bundle");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("weights.safetensors"), b"main").unwrap();
        std::fs::write(model_dir.join("embedding.safetensors.part"), b"done").unwrap();

        let metadata = ModelMetadata {
            model_id: Some("diffusion/test/ready-bundle".to_string()),
            model_type: Some("diffusion".to_string()),
            family: Some("test".to_string()),
            official_name: Some("Ready Bundle".to_string()),
            cleaned_name: Some("ready-bundle".to_string()),
            expected_files: Some(vec![
                "weights.safetensors".to_string(),
                "embedding.safetensors".to_string(),
            ]),
            size_bytes: Some(8),
            match_source: Some("download_partial".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        drop(library);

        let reopened = ModelLibrary::new(temp_dir.path()).await.unwrap();

        assert!(!model_dir.join("embedding.safetensors").exists());
        assert_eq!(
            std::fs::read(model_dir.join("embedding.safetensors.part")).unwrap(),
            b"done"
        );
        let record = reopened
            .index()
            .get("diffusion/test/ready-bundle")
            .unwrap()
            .unwrap();
        assert_eq!(record.metadata["download_incomplete"], true);
    }

    #[tokio::test]
    async fn test_startup_keeps_short_partial_artifact_incomplete() {
        let (temp_dir, library) = setup_library().await;
        let model_dir = library.build_model_path("llm", "test", "short-model");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("weights.gguf.part"), b"short").unwrap();

        let metadata = ModelMetadata {
            model_id: Some("llm/test/short-model".to_string()),
            model_type: Some("llm".to_string()),
            family: Some("test".to_string()),
            official_name: Some("Short Model".to_string()),
            cleaned_name: Some("short-model".to_string()),
            expected_files: Some(vec!["weights.gguf".to_string()]),
            size_bytes: Some(10),
            match_source: Some("download_partial".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        drop(library);

        let reopened = ModelLibrary::new(temp_dir.path()).await.unwrap();

        assert!(!model_dir.join("weights.gguf").exists());
        assert_eq!(
            std::fs::read(model_dir.join("weights.gguf.part")).unwrap(),
            b"short"
        );
        let record = reopened
            .index()
            .get("llm/test/short-model")
            .unwrap()
            .unwrap();
        assert_eq!(record.metadata["download_incomplete"], true);
        assert_eq!(record.metadata["download_progress"], 0.5);
    }

    #[tokio::test]
    async fn test_startup_does_not_infer_partial_size_from_auxiliary_bytes() {
        let (temp_dir, library) = setup_library().await;
        let model_dir = library.build_model_path("llm", "test", "auxiliary-model");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("config.json"), b"{}").unwrap();
        std::fs::write(model_dir.join("weights.gguf.part"), b"12345678").unwrap();

        let metadata = ModelMetadata {
            model_id: Some("llm/test/auxiliary-model".to_string()),
            model_type: Some("llm".to_string()),
            family: Some("test".to_string()),
            official_name: Some("Auxiliary Model".to_string()),
            cleaned_name: Some("auxiliary-model".to_string()),
            expected_files: Some(vec!["config.json".to_string(), "weights.gguf".to_string()]),
            // Download totals contain known LFS bytes, not regular auxiliary bytes.
            size_bytes: Some(10),
            match_source: Some("download_partial".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        drop(library);

        let reopened = ModelLibrary::new(temp_dir.path()).await.unwrap();

        assert!(!model_dir.join("weights.gguf").exists());
        assert!(model_dir.join("weights.gguf.part").is_file());
        let record = reopened
            .index()
            .get("llm/test/auxiliary-model")
            .unwrap()
            .unwrap();
        assert_eq!(record.metadata["download_incomplete"], true);
        assert_eq!(record.metadata["download_progress"], 0.99);
    }

    #[tokio::test]
    async fn test_indexed_metadata_treats_download_marker_as_complete_when_files_exist() {
        let (_, library) = setup_library().await;
        let model_dir = library.build_model_path("audio", "kittenml", "kitten-tts-mini-0_8");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("config.json"), b"{}").unwrap();
        std::fs::write(model_dir.join("kitten_tts_mini_v0_8.onnx"), b"onnx").unwrap();
        std::fs::write(model_dir.join("voices.npz"), b"voices").unwrap();
        std::fs::write(
            model_dir.join(".pumas_download"),
            r#"{"repo_id":"KittenML/kitten-tts-mini-0.8"}"#,
        )
        .unwrap();

        let metadata = ModelMetadata {
            model_id: Some("audio/kittenml/kitten-tts-mini-0_8".to_string()),
            family: Some("kittenml".to_string()),
            model_type: Some("audio".to_string()),
            official_name: Some("kitten-tts-mini-0.8".to_string()),
            cleaned_name: Some("kitten-tts-mini-0_8".to_string()),
            expected_files: Some(vec![
                "config.json".to_string(),
                "kitten_tts_mini_v0_8.onnx".to_string(),
                "voices.npz".to_string(),
            ]),
            ..Default::default()
        };

        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let record = library
            .get_model("audio/kittenml/kitten-tts-mini-0_8")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            record.metadata["download_incomplete"].as_bool(),
            Some(false)
        );
        assert_eq!(
            record.metadata["download_has_part_files"].as_bool(),
            Some(false)
        );
        assert_eq!(
            record.metadata["download_missing_expected_files"].as_u64(),
            Some(0)
        );
    }

    #[tokio::test]
    async fn test_library_creation() {
        let (temp_dir, library) = setup_library().await;
        let actual_root = canonicalize_display_path(&library.library_root().display().to_string());
        let expected_root = canonicalize_display_path(&temp_dir.path().display().to_string());
        assert_eq!(actual_root, expected_root);
        assert!(library.db_path().exists());
    }

    #[tokio::test]
    async fn test_build_model_path() {
        let (_, library) = setup_library().await;

        let path = library.build_model_path("llm", "llama", "Llama 2 7B");
        assert!(path.ends_with("llm/llama/llama_2_7b"));
    }

    #[tokio::test]
    async fn test_get_model_id_is_forward_slash_canonical() {
        let (_, library) = setup_library().await;
        let model_dir = library
            .library_root()
            .join("llm")
            .join("llama")
            .join("canonical-id");
        std::fs::create_dir_all(&model_dir).unwrap();

        let model_id = library.get_model_id(&model_dir).unwrap();
        assert_eq!(model_id, "llm/llama/canonical-id");
    }

    #[tokio::test]
    async fn test_metadata_operations() {
        let (_, library) = setup_library().await;

        // Create a model directory
        let model_dir = library.build_model_path("llm", "llama", "test-model");
        std::fs::create_dir_all(&model_dir).unwrap();

        // Save metadata
        let metadata = ModelMetadata {
            model_id: Some("llm/llama/test-model".to_string()),
            family: Some("llama".to_string()),
            model_type: Some("llm".to_string()),
            official_name: Some("Test Model".to_string()),
            ..Default::default()
        };

        library.save_metadata(&model_dir, &metadata).await.unwrap();

        // Load metadata
        let loaded = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(loaded.family, Some("llama".to_string()));
    }

    #[tokio::test]
    async fn test_index_and_search() {
        let (_, library) = setup_library().await;

        // Create and index a model
        let model_dir = library.build_model_path("llm", "llama", "test-model");
        std::fs::create_dir_all(&model_dir).unwrap();

        let metadata = ModelMetadata {
            model_id: Some("llm/llama/test-model".to_string()),
            family: Some("llama".to_string()),
            model_type: Some("llm".to_string()),
            official_name: Some("Llama Test Model".to_string()),
            tags: Some(vec!["test".to_string(), "llama".to_string()]),
            ..Default::default()
        };

        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        // Search for the model
        let results = library.search_models("llama", 10, 0).await.unwrap();
        assert!(!results.models.is_empty());
    }

    #[tokio::test]
    async fn test_rebuild_index() {
        let (_, library) = setup_library().await;

        // Create multiple models
        for i in 0..3 {
            let model_dir = library.build_model_path("llm", "llama", &format!("model-{}", i));
            std::fs::create_dir_all(&model_dir).unwrap();

            let metadata = ModelMetadata {
                model_id: Some(format!("llm/llama/model-{}", i)),
                family: Some("llama".to_string()),
                model_type: Some("llm".to_string()),
                ..Default::default()
            };

            library.save_metadata(&model_dir, &metadata).await.unwrap();
        }

        // Rebuild index
        let count = library.rebuild_index().await.unwrap();
        assert_eq!(count, 3);

        // Verify all models are indexed
        let all_models = library.list_models().await.unwrap();
        assert_eq!(all_models.len(), 3);
    }

    #[tokio::test]
    async fn test_rebuild_index_preserves_db_model_type_when_metadata_omits_type() {
        let (_, library) = setup_library().await;

        let model_dir = library.build_model_path("llm", "llama", "db-source-of-truth");
        std::fs::create_dir_all(&model_dir).unwrap();

        let metadata = ModelMetadata {
            model_id: Some("llm/llama/db-source-of-truth".to_string()),
            family: Some("llama".to_string()),
            model_type: Some("embedding".to_string()),
            official_name: Some("DB Source Of Truth".to_string()),
            cleaned_name: Some("db-source-of-truth".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let mut metadata_without_type = metadata.clone();
        metadata_without_type.model_type = None;
        library
            .save_metadata(&model_dir, &metadata_without_type)
            .await
            .unwrap();

        let _ = library.rebuild_index().await.unwrap();

        let model = library
            .get_model("llm/llama/db-source-of-truth")
            .await
            .unwrap()
            .expect("model should exist after rebuild");
        assert_eq!(model.model_type, "embedding");
    }

    #[tokio::test]
    async fn test_rebuild_index_preserves_updated_at_when_metadata_lacks_updated_date() {
        let (_, library) = setup_library().await;

        let model_dir = library.build_model_path("llm", "llama", "stable-updated-at");
        std::fs::create_dir_all(&model_dir).unwrap();

        let metadata = ModelMetadata {
            model_id: Some("llm/llama/stable-updated-at".to_string()),
            family: Some("llama".to_string()),
            model_type: Some("llm".to_string()),
            official_name: Some("Stable Updated At".to_string()),
            cleaned_name: Some("stable-updated-at".to_string()),
            updated_date: None,
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();

        let _ = library.rebuild_index().await.unwrap();
        let first = library
            .get_model("llm/llama/stable-updated-at")
            .await
            .unwrap()
            .expect("model should exist after first rebuild")
            .updated_at;

        std::thread::sleep(std::time::Duration::from_millis(25));

        let _ = library.rebuild_index().await.unwrap();
        let second = library
            .get_model("llm/llama/stable-updated-at")
            .await
            .unwrap()
            .expect("model should exist after second rebuild")
            .updated_at;

        assert_eq!(first, second);
    }

    #[tokio::test]
    async fn test_rebuild_index_repairs_task_projection_from_pipeline_tag() {
        let (_, library) = setup_library().await;

        let model_dir = library.build_model_path("vision", "vit", "repair-task-projection");
        std::fs::create_dir_all(&model_dir).unwrap();

        let metadata = ModelMetadata {
            model_id: Some("vision/vit/repair-task-projection".to_string()),
            family: Some("vit".to_string()),
            model_type: Some("vision".to_string()),
            official_name: Some("Repair Task Projection".to_string()),
            cleaned_name: Some("repair-task-projection".to_string()),
            pipeline_tag: Some("image-segmentation".to_string()),
            task_type_primary: Some("unknown".to_string()),
            input_modalities: Some(vec!["text".to_string()]),
            output_modalities: Some(vec!["text".to_string()]),
            task_classification_source: Some("runtime-discovered-signature".to_string()),
            task_classification_confidence: Some(0.0),
            metadata_needs_review: Some(true),
            review_status: Some("pending".to_string()),
            review_reasons: Some(vec!["unknown-task-signature".to_string()]),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();

        let count = library.rebuild_index().await.unwrap();
        assert_eq!(count, 1);

        let repaired = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(
            repaired.task_type_primary.as_deref(),
            Some("image-segmentation")
        );
        assert_eq!(
            repaired.input_modalities.as_deref(),
            Some(&["image".to_string()][..])
        );
        assert_eq!(
            repaired.output_modalities.as_deref(),
            Some(&["mask".to_string()][..])
        );
        assert_eq!(
            repaired.task_classification_source.as_deref(),
            Some("hf-pipeline-tag")
        );
        assert_eq!(repaired.task_classification_confidence, Some(1.0));
        assert_eq!(repaired.metadata_needs_review, Some(false));
        assert_eq!(repaired.review_status.as_deref(), Some("not_required"));
        assert_eq!(repaired.review_reasons, None);
    }

    #[tokio::test]
    async fn test_model_scope_is_current_returns_true_after_indexing() {
        let (_, library) = setup_library().await;

        let model_dir = library.build_model_path("llm", "llama", "scope-current");
        std::fs::create_dir_all(&model_dir).unwrap();

        let metadata = ModelMetadata {
            model_id: Some("llm/llama/scope-current".to_string()),
            family: Some("llama".to_string()),
            model_type: Some("llm".to_string()),
            official_name: Some("Scope Current".to_string()),
            ..Default::default()
        };

        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        assert!(library.model_scope_is_current(&model_dir).await.unwrap());
    }

    #[tokio::test]
    async fn test_model_scope_is_current_ignores_metadata_projection_mtime_when_payload_unchanged()
    {
        let (_, library) = setup_library().await;

        let model_dir = library.build_model_path("llm", "llama", "scope-current-stamped");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("weights.gguf"), b"v1").unwrap();
        let updated_date = chrono::Utc::now().to_rfc3339();

        let metadata = ModelMetadata {
            model_id: Some("llm/llama/scope-current-stamped".to_string()),
            family: Some("llama".to_string()),
            model_type: Some("llm".to_string()),
            official_name: Some("Scope Current Stamped".to_string()),
            updated_date: Some(updated_date),
            ..Default::default()
        };

        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        assert!(library.model_scope_is_current(&model_dir).await.unwrap());
    }

    #[tokio::test]
    async fn test_model_count_reads_canonical_index_rows() {
        let (_, library) = setup_library().await;

        for (family, name) in [("llama", "count-one"), ("mistral", "count-two")] {
            let model_dir = library.build_model_path("llm", family, name);
            std::fs::create_dir_all(&model_dir).unwrap();
            let metadata = ModelMetadata {
                model_id: Some(format!("llm/{family}/{name}")),
                family: Some(family.to_string()),
                model_type: Some("llm".to_string()),
                official_name: Some(name.to_string()),
                ..Default::default()
            };
            library.save_metadata(&model_dir, &metadata).await.unwrap();
            library.index_model_dir(&model_dir).await.unwrap();
        }

        assert_eq!(library.model_count().unwrap(), 2);
    }

    #[tokio::test]
    async fn test_model_scope_is_current_returns_false_after_metadata_change() {
        let (_, library) = setup_library().await;

        let model_dir = library.build_model_path("llm", "llama", "scope-dirty");
        std::fs::create_dir_all(&model_dir).unwrap();

        let metadata = ModelMetadata {
            model_id: Some("llm/llama/scope-dirty".to_string()),
            family: Some("llama".to_string()),
            model_type: Some("llm".to_string()),
            official_name: Some("Scope Dirty".to_string()),
            ..Default::default()
        };

        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let mut changed = metadata.clone();
        changed.official_name = Some("Scope Dirty Updated".to_string());
        library.save_metadata(&model_dir, &changed).await.unwrap();

        assert!(!library.model_scope_is_current(&model_dir).await.unwrap());
    }

    #[tokio::test]
    async fn test_model_scope_is_current_returns_false_after_payload_file_change() {
        let (_, library) = setup_library().await;

        let model_dir = library.build_model_path("llm", "llama", "scope-payload-dirty");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("weights.gguf"), b"v1").unwrap();

        let metadata = ModelMetadata {
            model_id: Some("llm/llama/scope-payload-dirty".to_string()),
            family: Some("llama".to_string()),
            model_type: Some("llm".to_string()),
            official_name: Some("Scope Payload Dirty".to_string()),
            updated_date: Some("2026-03-11T00:00:00Z".to_string()),
            ..Default::default()
        };

        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(model_dir.join("weights.gguf"), b"v2").unwrap();

        assert!(!library.model_scope_is_current(&model_dir).await.unwrap());
    }

    #[tokio::test]
    async fn test_save_metadata_notifies_only_when_projection_changes() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (_, library) = setup_library().await;
        let writes = Arc::new(AtomicUsize::new(0));
        let write_counter = writes.clone();
        library.set_metadata_write_notifier(Some(Arc::new(move |_| {
            write_counter.fetch_add(1, Ordering::SeqCst);
        })));

        let model_dir = library.build_model_path("llm", "llama", "notify-on-change");
        std::fs::create_dir_all(&model_dir).unwrap();

        let metadata = ModelMetadata {
            model_id: Some("llm/llama/notify-on-change".to_string()),
            family: Some("llama".to_string()),
            model_type: Some("llm".to_string()),
            official_name: Some("Notify On Change".to_string()),
            ..Default::default()
        };

        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.save_metadata(&model_dir, &metadata).await.unwrap();

        assert_eq!(writes.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn test_list_models_does_not_refresh_external_metadata_on_read() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (temp_dir, library) = setup_library().await;
        let external_root = temp_dir.path().join("external");
        std::fs::create_dir_all(&external_root).unwrap();
        let bundle_root = create_external_diffusers_bundle(&external_root);

        let model_id = "diffusion/test/read-only-list";
        let model_dir = library.build_model_path("diffusion", "test", "read-only-list");
        std::fs::create_dir_all(&model_dir).unwrap();

        let stale_metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some(model_id.to_string()),
            family: Some("test".to_string()),
            model_type: Some("diffusion".to_string()),
            official_name: Some("read-only-list".to_string()),
            cleaned_name: Some("read-only-list".to_string()),
            source_path: Some(bundle_root.display().to_string()),
            entry_path: Some(bundle_root.display().to_string()),
            storage_kind: Some(StorageKind::ExternalReference),
            bundle_format: Some(crate::models::BundleFormat::DiffusersDirectory),
            pipeline_class: Some("StableDiffusionPipeline".to_string()),
            import_state: Some(crate::models::ImportState::Failed),
            validation_state: Some(AssetValidationState::Invalid),
            validation_errors: Some(vec![crate::models::AssetValidationError {
                code: "stale".to_string(),
                message: "stale validation state".to_string(),
                path: None,
            }]),
            ..Default::default()
        };
        library
            .save_metadata(&model_dir, &stale_metadata)
            .await
            .unwrap();
        library
            .upsert_index_from_metadata(&model_dir, &stale_metadata)
            .unwrap();

        let writes = Arc::new(AtomicUsize::new(0));
        let write_counter = writes.clone();
        library.set_metadata_write_notifier(Some(Arc::new(move |_| {
            write_counter.fetch_add(1, Ordering::SeqCst);
        })));

        let listed = library.list_models().await.unwrap();
        assert!(listed.iter().any(|model| model.id == model_id));
        assert_eq!(writes.load(Ordering::SeqCst), 0);

        let persisted = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(
            persisted.validation_state,
            Some(AssetValidationState::Invalid)
        );
        assert_eq!(
            persisted.import_state,
            Some(crate::models::ImportState::Failed)
        );
    }

    #[tokio::test]
    async fn artifact_owner_fresh_validates_index_before_external_refresh() {
        let (temp_dir, library) = setup_library().await;
        let response = library
            .resolve_model_artifact_load_target(ResolveModelArtifactLoadTargetRequest {
                model_ref: PumasModelRef {
                    model_id: "../outside-library".to_string(),
                    selected_artifact_id: Some("artifact".to_string()),
                    selected_artifact_path: Some("../outside-library/artifact".to_string()),
                    ..PumasModelRef::default()
                },
                expected_artifact_kind: Some(PackageArtifactKind::DiffusersBundle),
                caller_observed_entry_path: None,
                caller_observed_package_facts_contract_version: None,
                resolution_mode: PumasArtifactLoadTargetResolutionMode::OwnerFresh,
                consumer: PumasArtifactConsumer {
                    consumer_name: "pantograph-test".to_string(),
                    task_kind: Some("image_generation".to_string()),
                    runtime_family: Some("pytorch.diffusers".to_string()),
                },
            })
            .await
            .unwrap();

        assert_eq!(response.artifact_state, ModelArtifactState::Missing);
        assert_eq!(response.entry_path_state, ModelEntryPathState::Missing);
        assert_eq!(
            response.diagnostics[0].code,
            PumasArtifactLoadTargetDiagnosticCode::MissingModel
        );
        assert!(!temp_dir.path().join("..").join("outside-library").exists());
    }

    #[tokio::test]
    async fn artifact_owner_fresh_reports_invalid_index_path_as_library_unavailable() {
        let (_, library) = setup_library().await;
        let model_id = "diffusion/test/corrupt-index-path";
        library
            .index()
            .upsert(&ModelRecord {
                id: model_id.to_string(),
                path: "../outside-library".to_string(),
                cleaned_name: "corrupt-index-path".to_string(),
                official_name: "Corrupt Index Path".to_string(),
                model_type: "diffusion".to_string(),
                tags: Vec::new(),
                hashes: HashMap::new(),
                metadata: serde_json::json!({
                    "storage_kind": "external_reference",
                    "validation_state": "valid"
                }),
                updated_at: "2026-05-17T00:00:00Z".to_string(),
            })
            .unwrap();

        let response = library
            .resolve_model_artifact_load_target(artifact_target_request(
                model_id,
                "diffusers",
                PumasArtifactLoadTargetResolutionMode::OwnerFresh,
            ))
            .await
            .unwrap();

        assert!(!response.is_ready());
        assert_eq!(
            response.diagnostics[0].code,
            PumasArtifactLoadTargetDiagnosticCode::LibraryUnavailable
        );
    }

    #[tokio::test]
    async fn artifact_owner_fresh_invalidates_cache_after_external_drift() {
        let (temp_dir, library) = setup_library().await;
        let external_root = temp_dir.path().join("external");
        std::fs::create_dir_all(&external_root).unwrap();
        let bundle_root = create_external_diffusers_bundle(&external_root);
        let model_id = "diffusion/stable-diffusion/tiny-sd-target";
        let artifact_id = "diffusers";
        let model_dir = library.build_model_path("diffusion", "stable-diffusion", "tiny-sd-target");
        std::fs::create_dir_all(&model_dir).unwrap();

        let metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some(model_id.to_string()),
            family: Some("stable-diffusion".to_string()),
            model_type: Some("diffusion".to_string()),
            official_name: Some("tiny-sd-target".to_string()),
            cleaned_name: Some("tiny-sd-target".to_string()),
            source_path: Some(bundle_root.display().to_string()),
            entry_path: Some(bundle_root.display().to_string()),
            storage_kind: Some(StorageKind::ExternalReference),
            bundle_format: Some(crate::models::BundleFormat::DiffusersDirectory),
            pipeline_class: Some("StableDiffusionPipeline".to_string()),
            import_state: Some(crate::models::ImportState::Ready),
            validation_state: Some(AssetValidationState::Valid),
            task_type_primary: Some("text-to-image".to_string()),
            input_modalities: Some(vec!["text".to_string()]),
            output_modalities: Some(vec!["image".to_string()]),
            recommended_backend: Some("diffusers".to_string()),
            runtime_engine_hints: Some(vec!["diffusers".to_string(), "pytorch".to_string()]),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();
        library
            .index()
            .upsert_model_package_facts_cache(&external_diffusers_cache_summary(
                model_id,
                artifact_id,
                &bundle_root,
            ))
            .unwrap();
        std::fs::remove_dir_all(&bundle_root).unwrap();

        let response = library
            .resolve_model_artifact_load_target(artifact_target_request(
                model_id,
                artifact_id,
                PumasArtifactLoadTargetResolutionMode::OwnerFresh,
            ))
            .await
            .unwrap();

        assert!(!response.is_ready());
        assert_eq!(response.artifact_state, ModelArtifactState::NeedsDetail);
        assert_eq!(response.entry_path_state, ModelEntryPathState::NeedsDetail);
        assert_eq!(
            response.diagnostics[0].code,
            PumasArtifactLoadTargetDiagnosticCode::ArtifactNeedsDetail
        );
        assert!(library
            .index()
            .get_model_package_facts_cache(
                model_id,
                Some(artifact_id),
                ModelPackageFactsCacheScope::Summary,
            )
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn test_search_models_does_not_refresh_external_metadata_on_read() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (temp_dir, library) = setup_library().await;
        let external_root = temp_dir.path().join("external");
        std::fs::create_dir_all(&external_root).unwrap();
        let bundle_root = create_external_diffusers_bundle(&external_root);

        let model_id = "diffusion/test/read-only-search";
        let model_dir = library.build_model_path("diffusion", "test", "read-only-search");
        std::fs::create_dir_all(&model_dir).unwrap();

        let stale_metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some(model_id.to_string()),
            family: Some("test".to_string()),
            model_type: Some("diffusion".to_string()),
            official_name: Some("read-only-search".to_string()),
            cleaned_name: Some("read-only-search".to_string()),
            source_path: Some(bundle_root.display().to_string()),
            entry_path: Some(bundle_root.display().to_string()),
            storage_kind: Some(StorageKind::ExternalReference),
            bundle_format: Some(crate::models::BundleFormat::DiffusersDirectory),
            pipeline_class: Some("StableDiffusionPipeline".to_string()),
            import_state: Some(crate::models::ImportState::Failed),
            validation_state: Some(AssetValidationState::Invalid),
            validation_errors: Some(vec![crate::models::AssetValidationError {
                code: "stale".to_string(),
                message: "stale validation state".to_string(),
                path: None,
            }]),
            ..Default::default()
        };
        library
            .save_metadata(&model_dir, &stale_metadata)
            .await
            .unwrap();
        library
            .upsert_index_from_metadata(&model_dir, &stale_metadata)
            .unwrap();

        let writes = Arc::new(AtomicUsize::new(0));
        let write_counter = writes.clone();
        library.set_metadata_write_notifier(Some(Arc::new(move |_| {
            write_counter.fetch_add(1, Ordering::SeqCst);
        })));

        let search = library
            .search_models("read-only-search", 10, 0)
            .await
            .unwrap();
        assert!(search.models.iter().any(|model| model.id == model_id));
        assert_eq!(writes.load(Ordering::SeqCst), 0);

        let persisted = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(
            persisted.validation_state,
            Some(AssetValidationState::Invalid)
        );
        assert_eq!(
            persisted.import_state,
            Some(crate::models::ImportState::Failed)
        );
    }

    #[tokio::test]
    async fn test_redetect_model_type_uses_rule_resolver() {
        let (_, library) = setup_library().await;

        let model_dir = library.build_model_path("unknown", "test", "resolver-model");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("model.safetensors"));
        std::fs::write(
            model_dir.join("config.json"),
            r#"{"architectures":["UNet2DConditionModel"]}"#,
        )
        .unwrap();

        let metadata = ModelMetadata {
            model_id: Some("unknown/test/resolver-model".to_string()),
            family: Some("test".to_string()),
            model_type: Some("unknown".to_string()),
            official_name: Some("Resolver Model".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let changed = library
            .redetect_model_type("unknown/test/resolver-model")
            .await
            .unwrap();
        assert_eq!(changed, Some("diffusion".to_string()));

        let updated = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(updated.model_type, Some("diffusion".to_string()));
        assert_eq!(
            updated.model_type_resolution_source,
            Some("model-type-resolver-arch-rules".to_string())
        );
        assert_eq!(updated.model_type_resolution_confidence, Some(0.7));
        assert!(updated
            .review_reasons
            .unwrap_or_default()
            .contains(&"model-type-low-confidence".to_string()));
    }

    #[tokio::test]
    async fn test_reclassify_model_uses_rule_resolver_in_place() {
        let (temp_dir, library) = setup_library().await;
        install_test_mutation_authority(&temp_dir, &library);

        let model_dir = library.build_model_path("llm", "llama", "resolver-move");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("model.safetensors"));
        std::fs::write(
            model_dir.join("config.json"),
            r#"{"architectures":["UNet2DConditionModel"]}"#,
        )
        .unwrap();

        let metadata = ModelMetadata {
            model_id: Some("llm/llama/resolver-move".to_string()),
            family: Some("llama".to_string()),
            model_type: Some("llm".to_string()),
            official_name: Some("Resolver Move".to_string()),
            cleaned_name: Some("resolver-move".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        // The category is metadata: the model keeps its `llm` storage bucket.
        let reclassified = library
            .reclassify_model("llm/llama/resolver-move")
            .await
            .unwrap();
        assert_eq!(
            reclassified.as_deref().map(normalize_path_separators),
            Some("llm/llama/resolver-move".to_string())
        );

        assert!(model_dir.exists());
        assert!(!library
            .build_model_path("diffusion", "llama", "resolver-move")
            .exists());

        let updated = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(updated.model_type, Some("diffusion".to_string()));
        assert_eq!(
            updated.model_type_resolution_source,
            Some("model-type-resolver-arch-rules".to_string())
        );
        let record = library
            .get_model("llm/llama/resolver-move")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.model_type, "diffusion");
    }

    #[tokio::test]
    async fn test_reclassify_model_noop_does_not_rewrite_metadata() {
        let (_, library) = setup_library().await;

        let model_dir = library.build_model_path("diffusion", "llama", "steady-reclassify");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("model.safetensors"));
        std::fs::write(
            model_dir.join("config.json"),
            r#"{"architectures":["UNet2DConditionModel"]}"#,
        )
        .unwrap();

        let metadata = ModelMetadata {
            model_id: Some("diffusion/llama/steady-reclassify".to_string()),
            family: Some("llama".to_string()),
            model_type: Some("diffusion".to_string()),
            official_name: Some("Steady Reclassify".to_string()),
            cleaned_name: Some("steady-reclassify".to_string()),
            updated_date: Some("2026-03-11T00:00:00Z".to_string()),
            model_type_resolution_source: Some("model-type-resolver-arch-rules".to_string()),
            model_type_resolution_confidence: Some(0.7),
            metadata_needs_review: Some(true),
            review_status: Some("pending".to_string()),
            review_reasons: Some(vec!["model-type-low-confidence".to_string()]),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let metadata_path = model_dir.join("metadata.json");
        let before_modified = std::fs::metadata(&metadata_path)
            .unwrap()
            .modified()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));

        let changed = library
            .reclassify_model("diffusion/llama/steady-reclassify")
            .await
            .unwrap();
        assert!(changed.is_none());

        let after = library.load_metadata(&model_dir).unwrap().unwrap();
        let after_modified = std::fs::metadata(&metadata_path)
            .unwrap()
            .modified()
            .unwrap();

        assert_eq!(after.updated_date.as_deref(), Some("2026-03-11T00:00:00Z"));
        assert_eq!(before_modified, after_modified);
    }

    #[tokio::test]
    async fn test_reclassify_model_preserves_family_casing_when_path_family_differs_only_by_case() {
        let (temp_dir, library) = setup_library().await;
        install_test_mutation_authority(&temp_dir, &library);

        let model_dir = library.build_model_path("diffusion", "qwen", "case-family-noop");
        std::fs::create_dir_all(model_dir.join("transformer")).unwrap();
        std::fs::create_dir_all(model_dir.join("vae")).unwrap();
        std::fs::create_dir_all(model_dir.join("text_encoder")).unwrap();
        std::fs::write(
            model_dir.join("model_index.json"),
            r#"{"_class_name":"FluxPipeline"}"#,
        )
        .unwrap();

        let metadata = ModelMetadata {
            model_id: Some("diffusion/qwen/case-family-noop".to_string()),
            family: Some("Qwen".to_string()),
            model_type: Some("diffusion".to_string()),
            official_name: Some("Case Family Noop".to_string()),
            cleaned_name: Some("case-family-noop".to_string()),
            pipeline_tag: Some("text-to-image".to_string()),
            task_type_primary: Some("text-to-image".to_string()),
            input_modalities: Some(vec!["text".to_string()]),
            output_modalities: Some(vec!["image".to_string()]),
            task_classification_source: Some("manual-review".to_string()),
            task_classification_confidence: Some(1.0),
            model_type_resolution_source: Some("model-type-directory-layout".to_string()),
            model_type_resolution_confidence: Some(0.75),
            metadata_needs_review: Some(true),
            review_status: Some("pending".to_string()),
            review_reasons: Some(vec![
                "model-type-fallback-directory-layout".to_string(),
                "model-type-low-confidence".to_string(),
            ]),
            updated_date: Some("2026-03-11T00:00:00Z".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let metadata_path = model_dir.join("metadata.json");
        let before_modified = std::fs::metadata(&metadata_path)
            .unwrap()
            .modified()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));

        let changed = library
            .reclassify_model("diffusion/qwen/case-family-noop")
            .await
            .unwrap();
        assert!(changed.is_none());

        let after = library.load_metadata(&model_dir).unwrap().unwrap();
        let after_modified = std::fs::metadata(&metadata_path)
            .unwrap()
            .modified()
            .unwrap();

        assert_eq!(after.family.as_deref(), Some("Qwen"));
        assert_ne!(after.updated_date.as_deref(), Some("2026-03-11T00:00:00Z"));
        assert!(after_modified > before_modified);
    }

    #[test]
    fn test_apply_model_type_resolution_normalizes_equivalent_confidence_scores() {
        let mut metadata = ModelMetadata {
            model_type_resolution_source: Some("resolver".to_string()),
            model_type_resolution_confidence: Some(1.0),
            review_reasons: Some(Vec::new()),
            metadata_needs_review: Some(false),
            review_status: Some("accepted".to_string()),
            ..Default::default()
        };
        let resolution = ModelTypeResolution {
            model_type: ModelType::Audio,
            source: "resolver".to_string(),
            confidence: 0.9999999999999999,
            review_reasons: Vec::new(),
        };

        let changed = apply_model_type_resolution(&mut metadata, &resolution);

        assert!(!changed);
        assert_eq!(metadata.model_type_resolution_confidence, Some(1.0));
    }

    #[tokio::test]
    async fn test_redetect_model_type_falls_back_to_file_signature_when_unresolved() {
        let (_, library) = setup_library().await;

        let model_dir = library.build_model_path("unknown", "test", "resolver-fallback-embedding");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("model.safetensors"));

        let metadata = ModelMetadata {
            model_id: Some("unknown/test/resolver-fallback-embedding".to_string()),
            family: Some("test".to_string()),
            model_type: Some("unknown".to_string()),
            official_name: Some("Resolver Fallback Embedding".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let changed = library
            .redetect_model_type("unknown/test/resolver-fallback-embedding")
            .await
            .unwrap();
        assert_eq!(changed, Some("embedding".to_string()));

        let updated = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(updated.model_type, Some("embedding".to_string()));
        assert_eq!(
            updated.model_type_resolution_source,
            Some("model-type-file-signature".to_string())
        );
        assert_eq!(updated.model_type_resolution_confidence, Some(0.65));
        assert!(updated
            .review_reasons
            .unwrap_or_default()
            .contains(&"model-type-fallback-file-signature".to_string()));
    }

    #[tokio::test]
    async fn test_redetect_model_type_noop_does_not_rewrite_metadata() {
        let (_, library) = setup_library().await;

        let model_dir = library.build_model_path("unknown", "test", "resolver-fallback-embedding");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("model.safetensors"));

        let metadata = ModelMetadata {
            model_id: Some("unknown/test/resolver-fallback-embedding".to_string()),
            family: Some("test".to_string()),
            model_type: Some("unknown".to_string()),
            official_name: Some("Steady Redetect".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let initial = library
            .redetect_model_type("unknown/test/resolver-fallback-embedding")
            .await
            .unwrap();
        assert_eq!(initial, Some("embedding".to_string()));

        let settled = library.load_metadata(&model_dir).unwrap().unwrap();
        let expected_updated_date = settled
            .updated_date
            .clone()
            .expect("first redetect should stamp updated_date");

        let metadata_path = model_dir.join("metadata.json");
        let before_modified = std::fs::metadata(&metadata_path)
            .unwrap()
            .modified()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));

        let changed = library
            .redetect_model_type("unknown/test/resolver-fallback-embedding")
            .await
            .unwrap();
        assert!(changed.is_none());

        let after = library.load_metadata(&model_dir).unwrap().unwrap();
        let after_modified = std::fs::metadata(&metadata_path)
            .unwrap()
            .modified()
            .unwrap();

        assert_eq!(
            after.updated_date.as_deref(),
            Some(expected_updated_date.as_str())
        );
        assert_eq!(before_modified, after_modified);
    }

    #[tokio::test]
    async fn test_reclassify_model_falls_back_to_file_signature_in_place() {
        let (temp_dir, library) = setup_library().await;
        install_test_mutation_authority(&temp_dir, &library);

        let model_dir = library.build_model_path("llm", "test", "resolver-fallback-embedding");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("model.safetensors"));

        let metadata = ModelMetadata {
            model_id: Some("llm/test/resolver-fallback-embedding".to_string()),
            family: Some("test".to_string()),
            model_type: Some("llm".to_string()),
            official_name: Some("Resolver Fallback Embedding".to_string()),
            cleaned_name: Some("resolver-fallback-embedding".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let reclassified = library
            .reclassify_model("llm/test/resolver-fallback-embedding")
            .await
            .unwrap();
        assert_eq!(
            reclassified.as_deref().map(normalize_path_separators),
            Some("llm/test/resolver-fallback-embedding".to_string())
        );

        assert!(model_dir.exists());
        assert!(!library
            .build_model_path("embedding", "test", "resolver-fallback-embedding")
            .exists());

        let updated = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(updated.model_type, Some("embedding".to_string()));
        assert_eq!(
            updated.model_type_resolution_source,
            Some("model-type-file-signature".to_string())
        );
        let record = library
            .get_model("llm/test/resolver-fallback-embedding")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.model_type, "embedding");
    }

    #[tokio::test]
    async fn test_reclassify_model_settles_in_bucket_when_metadata_already_records_category() {
        let (temp_dir, library) = setup_library().await;
        install_test_mutation_authority(&temp_dir, &library);

        let model_dir = library.build_model_path("unknown", "test", "stale-path-embedding");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("model.safetensors"));

        // Metadata already updated by prior redetect pass. The model stays under its
        // `unknown/` storage bucket because the bucket is not the category.
        let metadata = ModelMetadata {
            model_id: Some("unknown/test/stale-path-embedding".to_string()),
            family: Some("test".to_string()),
            model_type: Some("embedding".to_string()),
            official_name: Some("Stale Path".to_string()),
            cleaned_name: Some("stale-path-embedding".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        // The recorded category already matches the detected one and the family is
        // unchanged, so only resolution fields are recorded and no ID is reported.
        let changed = library
            .reclassify_model("unknown/test/stale-path-embedding")
            .await
            .unwrap();
        assert_eq!(changed, None);

        assert!(model_dir.exists());
        assert!(!library
            .build_model_path("embedding", "test", "stale-path-embedding")
            .exists());
        let updated = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(
            updated.model_id.as_deref(),
            Some("unknown/test/stale-path-embedding")
        );
        assert_eq!(updated.model_type.as_deref(), Some("embedding"));
        assert_eq!(
            updated.model_type_resolution_source.as_deref(),
            Some("model-type-file-signature")
        );

        let settled = library
            .reclassify_model("unknown/test/stale-path-embedding")
            .await
            .unwrap();
        assert_eq!(settled, None);
    }

    #[tokio::test]
    async fn test_reclassify_model_classifies_whisper_style_unknown_dir_as_audio_in_place() {
        let (temp_dir, library) = setup_library().await;
        install_test_mutation_authority(&temp_dir, &library);

        let model_dir = library.build_model_path("unknown", "openai", "whisper-large-v3-turbo");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("model.safetensors"));
        std::fs::write(
            model_dir.join("config.json"),
            r#"{"architectures":["WhisperForConditionalGeneration"],"model_type":"whisper"}"#,
        )
        .unwrap();

        let metadata = ModelMetadata {
            model_id: Some("unknown/openai/whisper-large-v3-turbo".to_string()),
            family: Some("openai".to_string()),
            model_type: Some("unknown".to_string()),
            official_name: Some("whisper-large-v3-turbo".to_string()),
            cleaned_name: Some("whisper-large-v3-turbo".to_string()),
            repo_id: Some("openai/whisper-large-v3-turbo".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let resolved =
            resolve_model_type_with_rules(library.index(), &model_dir, None, None, None).unwrap();
        assert_eq!(resolved.model_type, ModelType::Audio);

        let reclassified = library
            .reclassify_model("unknown/openai/whisper-large-v3-turbo")
            .await
            .unwrap();
        assert_eq!(
            reclassified.as_deref().map(normalize_path_separators),
            Some("unknown/openai/whisper-large-v3-turbo".to_string())
        );

        assert!(model_dir.exists());
        assert!(!library
            .build_model_path("audio", "openai", "whisper-large-v3-turbo")
            .exists());

        let updated = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(
            updated.model_id.as_deref(),
            Some("unknown/openai/whisper-large-v3-turbo")
        );
        assert_eq!(updated.model_type.as_deref(), Some("audio"));
        assert_eq!(
            updated.model_type_resolution_source.as_deref(),
            Some("model-type-audio-disambiguation-guard")
        );
        let record = library
            .get_model("unknown/openai/whisper-large-v3-turbo")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.model_type, "audio");
    }

    #[tokio::test]
    async fn test_reclassify_model_moves_with_relative_library_root() {
        let (temp_dir, library) = setup_library_relative_to_cwd().await;
        install_test_mutation_authority(&temp_dir, &library);

        // Only a family change moves a model: the path family is stale.
        let old_dir = library.build_model_path("unknown", "old-family", "whisper-large-v3-turbo");
        std::fs::create_dir_all(&old_dir).unwrap();
        write_min_safetensors(&old_dir.join("model.safetensors"));
        std::fs::write(
            old_dir.join("config.json"),
            r#"{"architectures":["WhisperForConditionalGeneration"],"model_type":"whisper"}"#,
        )
        .unwrap();

        let metadata = ModelMetadata {
            model_id: Some("unknown/old-family/whisper-large-v3-turbo".to_string()),
            family: Some("openai".to_string()),
            model_type: Some("unknown".to_string()),
            official_name: Some("whisper-large-v3-turbo".to_string()),
            cleaned_name: Some("whisper-large-v3-turbo".to_string()),
            repo_id: Some("openai/whisper-large-v3-turbo".to_string()),
            ..Default::default()
        };
        library.save_metadata(&old_dir, &metadata).await.unwrap();
        library.index_model_dir(&old_dir).await.unwrap();

        let moved = library
            .reclassify_model("unknown/old-family/whisper-large-v3-turbo")
            .await
            .unwrap();
        assert_eq!(
            moved.as_deref().map(normalize_path_separators),
            Some("unknown/openai/whisper-large-v3-turbo".to_string())
        );

        let new_dir = library.build_model_path("unknown", "openai", "whisper-large-v3-turbo");
        assert!(new_dir.exists());
        assert!(!old_dir.exists());
        let updated = library.load_metadata(&new_dir).unwrap().unwrap();
        assert_eq!(updated.model_type.as_deref(), Some("audio"));
    }

    #[tokio::test]
    async fn test_redetect_model_type_prefers_persisted_reranker_marker_hint() {
        let (_, library) = setup_library().await;

        let model_dir = library.build_model_path("llm", "forturne", "qwen3-reranker-4b-nvfp4");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("model.safetensors"));
        std::fs::write(
            model_dir.join("config.json"),
            r#"{"architectures":["Qwen3ForCausalLM"],"model_type":"qwen3"}"#,
        )
        .unwrap();
        std::fs::write(
            model_dir.join(".pumas_download"),
            serde_json::to_string_pretty(&serde_json::json!({
                "repo_id": "Forturne/Qwen3-Reranker-4B-NVFP4",
                "model_type": "reranker"
            }))
            .unwrap(),
        )
        .unwrap();

        let metadata = ModelMetadata {
            model_id: Some("llm/forturne/qwen3-reranker-4b-nvfp4".to_string()),
            family: Some("forturne".to_string()),
            model_type: Some("llm".to_string()),
            official_name: Some("Qwen3-Reranker-4B-NVFP4".to_string()),
            cleaned_name: Some("qwen3-reranker-4b-nvfp4".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let changed = library
            .redetect_model_type("llm/forturne/qwen3-reranker-4b-nvfp4")
            .await
            .unwrap();
        assert_eq!(changed, Some("reranker".to_string()));

        let updated = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(updated.model_type, Some("reranker".to_string()));
        assert_eq!(
            updated.model_type_resolution_source,
            Some("model-type-reranker-disambiguation-guard".to_string())
        );
        assert!(updated.review_reasons.unwrap_or_default().is_empty());
    }

    #[tokio::test]
    async fn test_reclassify_model_promotes_qwen_image_name_over_qwen_llm_config() {
        let (temp_dir, library) = setup_library().await;
        install_test_mutation_authority(&temp_dir, &library);

        let model_dir = library.build_model_path("llm", "catplusplus", "qwen-image-2512-heretic");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("model.safetensors"));
        std::fs::write(
            model_dir.join("config.json"),
            r#"{"architectures":["Qwen2_5_VLForConditionalGeneration"],"model_type":"qwen2_5_vl"}"#,
        )
        .unwrap();

        let metadata = ModelMetadata {
            model_id: Some("llm/catplusplus/qwen-image-2512-heretic".to_string()),
            family: Some("catplusplus".to_string()),
            model_type: Some("llm".to_string()),
            official_name: Some("Qwen-Image-2512-Heretic".to_string()),
            cleaned_name: Some("qwen-image-2512-heretic".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let reclassified = library
            .reclassify_model("llm/catplusplus/qwen-image-2512-heretic")
            .await
            .unwrap();
        assert_eq!(
            reclassified.as_deref().map(normalize_path_separators),
            Some("llm/catplusplus/qwen-image-2512-heretic".to_string())
        );

        assert!(model_dir.exists());
        let updated = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(updated.model_type, Some("diffusion".to_string()));
        assert_eq!(
            updated.model_type_resolution_source,
            Some("model-type-diffusion-disambiguation-guard".to_string())
        );
        let record = library
            .get_model("llm/catplusplus/qwen-image-2512-heretic")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.model_type, "diffusion");
    }

    #[tokio::test]
    async fn test_reclassify_model_promotes_image_turbo_name_over_file_signature_llm() {
        let (temp_dir, library) = setup_library().await;
        install_test_mutation_authority(&temp_dir, &library);

        let model_dir = library.build_model_path("llm", "nunchaku-ai", "nunchaku-z-image-turbo");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("svdq-int4_r256-z-image-turbo.safetensors"));
        std::fs::write(
            model_dir.join(".pumas_download"),
            serde_json::to_string_pretty(&serde_json::json!({
                "repo_id": "nunchaku-ai/nunchaku-z-image-turbo",
                "model_type": "llm"
            }))
            .unwrap(),
        )
        .unwrap();

        let metadata = ModelMetadata {
            model_id: Some("llm/nunchaku-ai/nunchaku-z-image-turbo".to_string()),
            family: Some("nunchaku-ai".to_string()),
            model_type: Some("llm".to_string()),
            official_name: Some("nunchaku-z-image-turbo".to_string()),
            cleaned_name: Some("nunchaku-z-image-turbo".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let reclassified = library
            .reclassify_model("llm/nunchaku-ai/nunchaku-z-image-turbo")
            .await
            .unwrap();
        assert_eq!(
            reclassified.as_deref().map(normalize_path_separators),
            Some("llm/nunchaku-ai/nunchaku-z-image-turbo".to_string())
        );

        assert!(model_dir.exists());
        let updated = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(updated.model_type, Some("diffusion".to_string()));
        assert_eq!(
            updated.model_type_resolution_source,
            Some("model-type-name-tokens".to_string())
        );
        let record = library
            .get_model("llm/nunchaku-ai/nunchaku-z-image-turbo")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.model_type, "diffusion");
    }

    #[tokio::test]
    async fn test_reclassify_model_classifies_florence_as_vlm_in_place() {
        let (temp_dir, library) = setup_library().await;
        install_test_mutation_authority(&temp_dir, &library);

        let model_dir = library.build_model_path("embedding", "microsoft", "florence-2-large");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("model.safetensors"));
        std::fs::write(
            model_dir.join("config.json"),
            r#"{"architectures":["Florence2ForConditionalGeneration"],"model_type":"florence2","vision_config":{"model_type":"davit"}}"#,
        )
        .unwrap();
        std::fs::write(
            model_dir.join(".pumas_download"),
            serde_json::to_string_pretty(&serde_json::json!({
                "repo_id": "microsoft/Florence-2-large",
                "model_type": "llm",
                "pipeline_tag": "image-text-to-text",
                "huggingface_evidence": {
                    "repo_id": "microsoft/Florence-2-large",
                    "pipeline_tag": "image-text-to-text",
                    "remote_kind": "image-text-to-text",
                    "architectures": ["Florence2ForConditionalGeneration"],
                    "config_model_type": "florence2",
                    "tags": ["vision", "image-text-to-text"]
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let metadata = ModelMetadata {
            model_id: Some("embedding/microsoft/florence-2-large".to_string()),
            family: Some("microsoft".to_string()),
            model_type: Some("embedding".to_string()),
            official_name: Some("Florence-2-large".to_string()),
            cleaned_name: Some("florence-2-large".to_string()),
            pipeline_tag: Some("image-text-to-text".to_string()),
            task_type_primary: Some("image-text-to-text".to_string()),
            input_modalities: Some(vec!["text".to_string(), "image".to_string()]),
            output_modalities: Some(vec!["text".to_string()]),
            huggingface_evidence: Some(HuggingFaceEvidence {
                repo_id: Some("microsoft/Florence-2-large".to_string()),
                pipeline_tag: Some("image-text-to-text".to_string()),
                remote_kind: Some("image-text-to-text".to_string()),
                architectures: Some(vec!["Florence2ForConditionalGeneration".to_string()]),
                config_model_type: Some("florence2".to_string()),
                tags: Some(vec!["vision".to_string(), "image-text-to-text".to_string()]),
                ..Default::default()
            }),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let reclassified = library
            .reclassify_model("embedding/microsoft/florence-2-large")
            .await
            .unwrap();
        assert_eq!(
            reclassified.as_deref().map(normalize_path_separators),
            Some("embedding/microsoft/florence-2-large".to_string())
        );

        assert!(model_dir.exists());
        assert!(!library
            .build_model_path("vlm", "microsoft", "florence-2-large")
            .exists());
        let record = library
            .get_model("embedding/microsoft/florence-2-large")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.model_type, "vlm");
        let updated = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(updated.model_type, Some("vlm".to_string()));
        assert_eq!(
            updated.model_type_resolution_source,
            Some("model-type-vlm-disambiguation-guard".to_string())
        );
        assert_eq!(
            updated.task_type_primary,
            Some("image-text-to-text".to_string())
        );
    }

    #[tokio::test]
    async fn test_reclassify_model_preserves_quant_basename_and_display_metadata() {
        let (temp_dir, library) = setup_library().await;
        install_test_mutation_authority(&temp_dir, &library);
        // Only a family change moves a model: the source path family is stale, and
        // the moved directory keeps its artifact basename instead of the shared
        // cleaned name that an existing entry already occupies.
        let source_id = "unknown/old-family/qwen--qwen3-embedding-8b-gguf__q4_k_m";
        let existing_id = "unknown/qwen3/qwen3-embedding-8b-gguf";
        let expected_id = "unknown/qwen3/qwen--qwen3-embedding-8b-gguf__q4_k_m";
        for (id, quant, payload) in [(source_id, "Q4_K_M", b"q4"), (existing_id, "Q8_0", b"q8")] {
            let directory = library.library_root().join(id);
            std::fs::create_dir_all(&directory).unwrap();
            write_min_safetensors(&directory.join("model.safetensors"));
            std::fs::write(directory.join("quant.bin"), payload).unwrap();
            let metadata = ModelMetadata {
                model_id: Some(id.into()),
                model_type: Some("embedding".into()),
                family: Some("qwen3".into()),
                official_name: Some("Qwen3 Embedding 8B GGUF".into()),
                cleaned_name: Some("qwen3-embedding-8b-gguf".into()),
                repo_id: Some("Qwen/Qwen3-Embedding-8B-GGUF".into()),
                selected_artifact_id: Some(format!(
                    "qwen--qwen3-embedding-8b-gguf__{}",
                    quant.to_lowercase()
                )),
                selected_artifact_files: Some(vec!["model.safetensors".into()]),
                selected_artifact_quant: Some(quant.into()),
                ..Default::default()
            };
            library.save_metadata(&directory, &metadata).await.unwrap();
            library.index_model_dir(&directory).await.unwrap();
        }
        let existing_dir = library.library_root().join(existing_id);
        let existing_metadata = std::fs::read(existing_dir.join("metadata.json")).unwrap();
        let moved = library.reclassify_model(source_id).await.unwrap();
        assert_eq!(moved.as_deref(), Some(expected_id));
        let moved_dir = library.library_root().join(expected_id);
        assert_eq!(std::fs::read(moved_dir.join("quant.bin")).unwrap(), b"q4");
        assert_eq!(
            std::fs::read(existing_dir.join("quant.bin")).unwrap(),
            b"q8"
        );
        assert_eq!(
            std::fs::read(existing_dir.join("metadata.json")).unwrap(),
            existing_metadata
        );
        assert!(!library.library_root().join(source_id).exists());
        let metadata = library.load_metadata(&moved_dir).unwrap().unwrap();
        assert_eq!(
            metadata.cleaned_name.as_deref(),
            Some("qwen3-embedding-8b-gguf")
        );
        assert_eq!(
            metadata.official_name.as_deref(),
            Some("Qwen3 Embedding 8B GGUF")
        );
        assert_eq!(
            metadata.repo_id.as_deref(),
            Some("Qwen/Qwen3-Embedding-8B-GGUF")
        );
        assert_eq!(metadata.selected_artifact_quant.as_deref(), Some("Q4_K_M"));
        assert_eq!(
            metadata.selected_artifact_id.as_deref(),
            Some("qwen--qwen3-embedding-8b-gguf__q4_k_m")
        );
        assert!(library.get_model(source_id).await.unwrap().is_none());
        assert!(library.get_model(expected_id).await.unwrap().is_some());
        assert!(library.get_model(existing_id).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn test_reclassify_model_preserves_identical_payloads_from_different_repos() {
        let (temp_dir, library) = setup_library().await;
        install_test_mutation_authority(&temp_dir, &library);

        // Only a family change moves a model: the source path family is stale and
        // the family-corrected destination already holds another repository's entry.
        let source_dir = library.build_model_path("unknown", "old-family", "collision-dedupe");
        let target_dir = library.build_model_path("unknown", "test", "collision-dedupe");
        std::fs::create_dir_all(&source_dir).unwrap();
        std::fs::create_dir_all(&target_dir).unwrap();

        let metadata = ModelMetadata {
            model_id: Some("unknown/old-family/collision-dedupe".to_string()),
            family: Some("test".to_string()),
            model_type: Some("llm".to_string()),
            official_name: Some("Collision Dedupe".to_string()),
            cleaned_name: Some("collision-dedupe".to_string()),
            repo_id: Some("first/model".into()),
            ..Default::default()
        };

        let metadata_json = serde_json::to_string_pretty(&metadata).unwrap();
        std::fs::write(source_dir.join("metadata.json"), &metadata_json).unwrap();
        let mut target_metadata = metadata.clone();
        target_metadata.model_id = Some("unknown/test/collision-dedupe".into());
        target_metadata.model_type = Some("diffusion".into());
        target_metadata.repo_id = Some("second/model".into());
        library
            .save_metadata(&target_dir, &target_metadata)
            .await
            .unwrap();
        write_min_safetensors(&source_dir.join("model.safetensors"));
        write_min_safetensors(&target_dir.join("model.safetensors"));
        std::fs::write(
            source_dir.join("config.json"),
            r#"{"architectures":["UNet2DConditionModel"]}"#,
        )
        .unwrap();
        std::fs::write(
            target_dir.join("config.json"),
            r#"{"architectures":["UNet2DConditionModel"]}"#,
        )
        .unwrap();

        library.index_model_dir(&source_dir).await.unwrap();
        library.index_model_dir(&target_dir).await.unwrap();

        let source_before = std::fs::read(source_dir.join("metadata.json")).unwrap();
        let target_before = std::fs::read(target_dir.join("metadata.json")).unwrap();
        let payload_before = std::fs::read(source_dir.join("model.safetensors")).unwrap();
        let error = library
            .reclassify_model("unknown/old-family/collision-dedupe")
            .await
            .expect_err("reclassification must not merge separate library entries");
        assert!(matches!(error, PumasError::Io { source: Some(error), .. }
            if error.kind() == std::io::ErrorKind::AlreadyExists));
        assert_eq!(
            std::fs::read(source_dir.join("metadata.json")).unwrap(),
            source_before
        );
        assert_eq!(
            std::fs::read(target_dir.join("metadata.json")).unwrap(),
            target_before
        );
        assert_eq!(
            std::fs::read(source_dir.join("model.safetensors")).unwrap(),
            payload_before
        );
        assert_eq!(
            std::fs::read(target_dir.join("model.safetensors")).unwrap(),
            payload_before
        );
        assert!(library
            .get_model("unknown/old-family/collision-dedupe")
            .await
            .unwrap()
            .is_some());
        assert!(library
            .get_model("unknown/test/collision-dedupe")
            .await
            .unwrap()
            .is_some());
    }

    const LEFT: &str = "audio/old/whisper";
    const WANTED: &str = "audio/openai/whisper";

    /// The library after a scan of v0.9.0 or v0.9.1 failed to move `LEFT` to
    /// `WANTED`, as the next start finds it. These versions took both claims,
    /// failed to rename the folder and left the claims. `changed` is what happened to the files since then.
    async fn library_with_left_claims(
        claimed: &[&str],
        changed: impl FnOnce(&Path),
    ) -> (TempDir, ModelLibrary) {
        let (temp_dir, library) = setup_library().await;
        let root = library.library_root().to_path_buf();
        let model_dir = root.join(LEFT);
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("model.safetensors"));
        std::fs::write(
            model_dir.join("config.json"),
            r#"{"architectures":["WhisperForConditionalGeneration"],"model_type":"whisper"}"#,
        )
        .unwrap();
        let metadata = ModelMetadata {
            model_id: Some(LEFT.into()),
            model_type: Some("audio".into()),
            family: Some("openai".into()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();
        library
            .index()
            .set_link_exclusion(LEFT, "comfyui", true)
            .unwrap();
        drop(library);
        let database = rusqlite::Connection::open(root.join("models.db")).unwrap();
        for model_id in claimed {
            database
                .execute(
                    "INSERT INTO intent_deletion_claims(model_id, claim_token, created_at)
                     VALUES (?1, ?2, ?3)",
                    [
                        *model_id,
                        &uuid::Uuid::new_v4().to_string(),
                        "2026-12-24T10:11:12.131415+00:00",
                    ],
                )
                .unwrap();
        }
        drop(database);
        changed(&root);
        let library = ModelLibrary::new(&root).await.unwrap();
        install_test_mutation_authority(&temp_dir, &library);
        (temp_dir, library)
    }

    fn left_claims(library: &ModelLibrary) -> Vec<String> {
        let claims = library.index().list_intent_model_deletion_claims().unwrap();
        claims.into_iter().map(|claim| claim.model_id).collect()
    }

    #[tokio::test]
    async fn a_move_that_v0_9_left_undone_is_done_by_the_next_scan() {
        let (_temp_dir, library) = library_with_left_claims(&[LEFT, WANTED], |_| {}).await;
        let result = library.reclassify_all_models().await.unwrap();
        assert_eq!(result.errors, []);
        assert_eq!(result.changes, [(LEFT.to_string(), WANTED.to_string())]);
        let root = library.library_root();
        assert!(!root.join(LEFT).exists());
        assert!(root.join(WANTED).join("model.safetensors").exists());
        assert!(library.index().get(LEFT).unwrap().is_none());
        assert!(library.index().is_link_excluded(WANTED, "comfyui").unwrap());
        assert!(left_claims(&library).is_empty());
        library.delete_model(WANTED, false).await.unwrap();
    }

    #[tokio::test]
    async fn claims_stay_unless_the_disk_shows_that_nothing_was_moved() {
        fn rename(root: &Path, to: &str) {
            std::fs::create_dir_all(root.join(to).parent().unwrap()).unwrap();
            std::fs::rename(root.join(LEFT), root.join(to)).unwrap();
        }
        const ELSEWHERE: &str = "audio/mine/whisper";
        const BOTH: &[&str] = &[LEFT, WANTED];
        // What is claimed, what changed, and the model that a scan refuses.
        type Case = (
            &'static str,
            &'static [&'static str],
            fn(&Path),
            Option<&'static str>,
        );
        let cases: [Case; 6] = [
            // A deletion that did not finish claims one model.
            ("only the model", &[LEFT], |_| {}, Some(LEFT)),
            ("only the new ID", &[WANTED], |_| {}, Some(LEFT)),
            // The move got as far as the record. Then a person moved it back.
            (
                "the record has the new ID",
                BOTH,
                |root| {
                    let record = root.join(LEFT).join(METADATA_FILENAME);
                    let text = std::fs::read_to_string(&record).unwrap();
                    assert!(text.contains(LEFT));
                    std::fs::write(&record, text.replace(LEFT, WANTED)).unwrap();
                },
                Some(LEFT),
            ),
            (
                "something is at the new place",
                BOTH,
                |root| std::fs::create_dir_all(root.join(WANTED)).unwrap(),
                Some(LEFT),
            ),
            // By hand, or by a move that stopped before the record. The model
            // is where it belongs, so a scan has nothing to move.
            (
                "moved to the new place",
                BOTH,
                |root| rename(root, WANTED),
                None,
            ),
            (
                "moved by hand to another family",
                BOTH,
                |root| rename(root, ELSEWHERE),
                Some(ELSEWHERE),
            ),
        ];
        for (case, claimed, change, refused) in cases {
            let (_temp_dir, library) = library_with_left_claims(claimed, change).await;
            let result = library.reclassify_all_models().await.unwrap();
            assert_eq!(result.changes, [], "{case}");
            let errors = result.errors;
            assert_eq!(errors.first().map(|(id, _)| id.as_str()), refused, "{case}");
            if let Some((_, reason)) = errors.first() {
                assert!(
                    reason.contains("did not finish") || reason.contains("already exists"),
                    "{case}: {reason}"
                );
            }
            assert_eq!(left_claims(&library), claimed, "{case}");
            let place = refused.unwrap_or(WANTED);
            let weights = library.library_root().join(place).join("model.safetensors");
            assert!(weights.exists(), "{case}");
            // The scan says so for each of them, also where nothing is to move.
            let unfinished = library.unfinished_changes().unwrap();
            assert_eq!(unfinished.len(), claimed.len(), "{case}");
            for ((model_id, reason), claim) in unfinished.iter().zip(claimed) {
                assert_eq!(model_id, claim, "{case}");
                assert!(reason.contains("did not finish"), "{case}: {reason}");
            }
        }
    }

    #[tokio::test]
    async fn claims_of_a_move_that_still_runs_are_left_alone() {
        let (_temp_dir, library) = library_with_left_claims(&[LEFT, WANTED], |_| {}).await;
        // As another process does, which holds the library for the whole move.
        let other =
            crate::model_library::DownloadDestinationRoot::open(library.library_root()).unwrap();
        let running = other.try_acquire_execution_grant().unwrap();
        let result = library.reclassify_all_models().await.unwrap();
        assert_eq!(result.deferred.len(), 1);
        assert_eq!(left_claims(&library), [LEFT, WANTED]);
        assert!(library.library_root().join(LEFT).exists());
        drop(running);
        let result = library.reclassify_all_models().await.unwrap();
        assert_eq!(result.changes.len(), 1);
        assert!(left_claims(&library).is_empty());
    }

    /// The checks that the move itself makes, without the early ones of a scan.
    #[tokio::test]
    async fn left_claims_are_taken_over_only_if_disk_and_downloads_allow_it() {
        for (case, taken) in [
            ("nothing was moved", true),
            ("something is at the new place", false),
            ("the download state cannot be read", false),
        ] {
            let (temp_dir, library) = library_with_left_claims(&[LEFT, WANTED], |_| {}).await;
            let root = library.library_root().to_path_buf();
            match case {
                "something is at the new place" => {
                    std::fs::create_dir_all(root.join(WANTED)).unwrap()
                }
                "the download state cannot be read" => std::fs::write(
                    temp_dir.path().join("download-state/downloads.json"),
                    r#"{"schema_version":4,"downloads":{}}"#,
                )
                .unwrap(),
                _ => {}
            }
            let authority = library.mutation_authority().unwrap();
            let acquired = authority.acquire_move_noting(
                library.index(),
                &[LEFT, WANTED].map(|id| (id.to_string(), root.join(id))),
                &authority.root().resolve(&root.join(LEFT)).unwrap(),
                &authority.root().resolve(&root.join(WANTED)).unwrap(),
                &CustodyRefusal::default(),
            );
            assert_eq!(left_claims(&library), [LEFT, WANTED], "{case}");
            match acquired {
                Ok(mutation) => {
                    assert!(taken, "{case}");
                    mutation.finish_unchanged().unwrap();
                    assert!(left_claims(&library).is_empty());
                }
                Err(error) => {
                    assert!(!taken, "{case}: {error}");
                    let unreadable = case == "the download state cannot be read";
                    let error = error.to_string();
                    assert_eq!(error.contains("must be an array"), unreadable, "{error}");
                    assert_eq!(error.contains("did not finish"), !unreadable, "{error}");
                }
            }
        }
    }

    #[tokio::test]
    async fn a_left_claim_does_not_stop_the_cleanup_of_other_duplicates() {
        let (_temp_dir, library) = library_with_left_claims(&[LEFT, WANTED], |_| {}).await;
        let root = library.library_root().to_path_buf();
        let repo_of = |model_id: &str| match model_id {
            LEFT | "audio/other/whisper" => "openai/whisper",
            _ => "acme/tiny",
        };
        for model_id in [
            LEFT,
            "audio/other/whisper",
            "llm/acme/tiny",
            "llm/copy/tiny",
        ] {
            let model_dir = root.join(model_id);
            std::fs::create_dir_all(&model_dir).unwrap();
            if model_id != "llm/copy/tiny" {
                write_min_safetensors(&model_dir.join("model.safetensors"));
            }
            let mut metadata = library
                .load_metadata(&model_dir)
                .unwrap()
                .unwrap_or_default();
            metadata.model_id = Some(model_id.into());
            metadata.repo_id = Some(repo_of(model_id).into());
            library.save_metadata(&model_dir, &metadata).await.unwrap();
            library.index_model_dir(&model_dir).await.unwrap();
        }
        let report = library.cleanup_duplicate_repo_entries().unwrap();
        assert_eq!(report.duplicate_repo_groups, 2);
        assert_eq!(report.removed_duplicate_dirs, 1);
        assert_eq!(report.unresolved_duplicate_dirs, 1);
        assert_eq!(report.unresolved_duplicate_groups, 1);
        assert_eq!(report.blocked_models.len(), 1);
        assert_eq!(report.blocked_models[0].0, LEFT);
        assert!(!root.join("llm/copy/tiny").exists());
        assert!(root.join(LEFT).exists() && root.join("audio/other/whisper").exists());
        assert_eq!(left_claims(&library), [LEFT, WANTED]);
    }

    #[tokio::test]
    async fn test_reclassify_model_collision_non_identical_still_errors() {
        let (temp_dir, library) = setup_library().await;
        install_test_mutation_authority(&temp_dir, &library);

        // Only a family change moves a model: the source path family is stale and
        // the family-corrected destination is occupied by different content.
        let source_dir = library.build_model_path("unknown", "old-family", "collision-blocked");
        let target_dir = library.build_model_path("unknown", "test", "collision-blocked");
        std::fs::create_dir_all(&source_dir).unwrap();
        std::fs::create_dir_all(&target_dir).unwrap();

        let source_metadata = ModelMetadata {
            model_id: Some("unknown/old-family/collision-blocked".to_string()),
            family: Some("test".to_string()),
            model_type: Some("llm".to_string()),
            cleaned_name: Some("collision-blocked".to_string()),
            ..Default::default()
        };
        let target_metadata = ModelMetadata {
            model_id: Some("unknown/test/collision-blocked".to_string()),
            family: Some("test".to_string()),
            model_type: Some("embedding".to_string()),
            cleaned_name: Some("collision-blocked".to_string()),
            ..Default::default()
        };
        library
            .save_metadata(&source_dir, &source_metadata)
            .await
            .unwrap();
        library
            .save_metadata(&target_dir, &target_metadata)
            .await
            .unwrap();
        std::fs::write(source_dir.join("model.safetensors"), b"left").unwrap();
        std::fs::write(target_dir.join("model.safetensors"), b"right").unwrap();
        std::fs::write(
            source_dir.join("config.json"),
            r#"{"architectures":["UNet2DConditionModel"]}"#,
        )
        .unwrap();
        std::fs::write(
            target_dir.join("config.json"),
            r#"{"architectures":["UNet2DConditionModel"]}"#,
        )
        .unwrap();

        library.index_model_dir(&source_dir).await.unwrap();
        library.index_model_dir(&target_dir).await.unwrap();

        let err = library
            .reclassify_model("unknown/old-family/collision-blocked")
            .await
            .expect_err("non-identical collision should still fail");
        assert!(matches!(err, PumasError::Io { source: Some(error), .. }
            if error.kind() == std::io::ErrorKind::AlreadyExists));
        assert!(source_dir.exists());
        assert!(target_dir.exists());
    }

    #[tokio::test]
    async fn test_cleanup_duplicate_repo_entries_removes_metadata_stub_duplicate() {
        let (temp_dir, library) = setup_library().await;
        install_test_mutation_authority(&temp_dir, &library);

        let canonical_dir = library.build_model_path("llm", "dup-test", "repo-cleanup");
        let unknown_dir = library.build_model_path("unknown", "dup-test", "repo-cleanup");
        std::fs::create_dir_all(&canonical_dir).unwrap();
        std::fs::create_dir_all(&unknown_dir).unwrap();
        write_min_safetensors(&canonical_dir.join("model.safetensors"));

        let canonical_metadata = ModelMetadata {
            model_id: Some("llm/dup-test/repo-cleanup".to_string()),
            model_type: Some("llm".to_string()),
            family: Some("dup-test".to_string()),
            cleaned_name: Some("repo-cleanup".to_string()),
            repo_id: Some("example/repo-cleanup".to_string()),
            ..Default::default()
        };
        let unknown_metadata = ModelMetadata {
            model_id: Some("unknown/dup-test/repo-cleanup".to_string()),
            model_type: Some("unknown".to_string()),
            family: Some("dup-test".to_string()),
            cleaned_name: Some("repo-cleanup".to_string()),
            repo_id: Some("example/repo-cleanup".to_string()),
            ..Default::default()
        };
        library
            .save_metadata(&canonical_dir, &canonical_metadata)
            .await
            .unwrap();
        library
            .save_metadata(&unknown_dir, &unknown_metadata)
            .await
            .unwrap();
        library.index_model_dir(&canonical_dir).await.unwrap();
        library.index_model_dir(&unknown_dir).await.unwrap();

        let report = library.cleanup_duplicate_repo_entries().unwrap();
        assert_eq!(report.duplicate_repo_groups, 1);
        assert_eq!(report.removed_duplicate_dirs, 1);
        assert!(report.unresolved_duplicate_groups == 0);
        assert!(!unknown_dir.exists());
        assert!(canonical_dir.exists());

        let unknown_row = library
            .index()
            .get("unknown/dup-test/repo-cleanup")
            .unwrap();
        assert!(unknown_row.is_none());
        let canonical_row = library.index().get("llm/dup-test/repo-cleanup").unwrap();
        assert!(canonical_row.is_some());
    }

    #[tokio::test]
    async fn test_cleanup_duplicate_repo_entries_ignores_metadata_artifact_differences() {
        let (temp_dir, library) = setup_library().await;
        install_test_mutation_authority(&temp_dir, &library);

        let canonical_dir = library.build_model_path("audio", "dup-test", "artifact-dedupe");
        let unknown_dir = library.build_model_path("unknown", "dup-test", "artifact-dedupe");
        std::fs::create_dir_all(&canonical_dir).unwrap();
        std::fs::create_dir_all(&unknown_dir).unwrap();
        std::fs::write(canonical_dir.join("model.onnx"), b"same-payload").unwrap();
        std::fs::write(unknown_dir.join("model.onnx"), b"same-payload").unwrap();
        std::fs::write(canonical_dir.join("config.json"), b"{}").unwrap();
        std::fs::write(unknown_dir.join("config.json"), b"{}").unwrap();
        std::fs::write(
            canonical_dir.join(".pumas_download"),
            br#"{"repo_id":"example/artifact-dedupe","model_type":"audio"}"#,
        )
        .unwrap();
        std::fs::write(
            unknown_dir.join(".pumas_download"),
            br#"{"repo_id":"example/artifact-dedupe","model_type":"unknown"}"#,
        )
        .unwrap();

        let canonical_metadata = ModelMetadata {
            model_id: Some("audio/dup-test/artifact-dedupe".to_string()),
            model_type: Some("audio".to_string()),
            family: Some("dup-test".to_string()),
            cleaned_name: Some("artifact-dedupe".to_string()),
            repo_id: Some("example/artifact-dedupe".to_string()),
            ..Default::default()
        };
        let unknown_metadata = ModelMetadata {
            model_id: Some("unknown/dup-test/artifact-dedupe".to_string()),
            model_type: Some("unknown".to_string()),
            family: Some("dup-test".to_string()),
            cleaned_name: Some("artifact-dedupe".to_string()),
            repo_id: Some("example/artifact-dedupe".to_string()),
            ..Default::default()
        };
        library
            .save_metadata(&canonical_dir, &canonical_metadata)
            .await
            .unwrap();
        library
            .save_metadata(&unknown_dir, &unknown_metadata)
            .await
            .unwrap();
        library.index_model_dir(&canonical_dir).await.unwrap();
        library.index_model_dir(&unknown_dir).await.unwrap();

        let report = library.cleanup_duplicate_repo_entries().unwrap();
        assert_eq!(report.duplicate_repo_groups, 1);
        assert_eq!(report.removed_duplicate_dirs, 1);
        assert!(!unknown_dir.exists());
        assert!(canonical_dir.exists());
    }

    #[tokio::test]
    async fn test_cleanup_duplicate_repo_entries_removes_partial_duplicate_against_complete_copy() {
        let (temp_dir, library) = setup_library().await;
        install_test_mutation_authority(&temp_dir, &library);

        let canonical_dir = library.build_model_path("audio", "dup-test", "partial-dedupe");
        let partial_dir = library.build_model_path("unknown", "dup-test", "partial-dedupe");
        std::fs::create_dir_all(&canonical_dir).unwrap();
        std::fs::create_dir_all(&partial_dir).unwrap();

        std::fs::write(canonical_dir.join("config.json"), b"{}").unwrap();
        std::fs::write(canonical_dir.join("model.safetensors"), b"complete-payload").unwrap();
        std::fs::write(partial_dir.join("config.json"), b"{}").unwrap();
        std::fs::write(
            partial_dir.join(".pumas_download"),
            br#"{"repo_id":"example/partial-dedupe","model_type":"audio","pipeline_tag":"automatic-speech-recognition"}"#,
        )
        .unwrap();

        let canonical_metadata = ModelMetadata {
            model_id: Some("audio/dup-test/partial-dedupe".to_string()),
            model_type: Some("audio".to_string()),
            family: Some("dup-test".to_string()),
            cleaned_name: Some("partial-dedupe".to_string()),
            repo_id: Some("example/partial-dedupe".to_string()),
            ..Default::default()
        };
        let partial_metadata = ModelMetadata {
            model_id: Some("unknown/dup-test/partial-dedupe".to_string()),
            model_type: Some("unknown".to_string()),
            family: Some("dup-test".to_string()),
            cleaned_name: Some("partial-dedupe".to_string()),
            repo_id: Some("example/partial-dedupe".to_string()),
            match_source: Some("download_partial".to_string()),
            expected_files: Some(vec![
                "config.json".to_string(),
                "model.safetensors".to_string(),
            ]),
            ..Default::default()
        };
        library
            .save_metadata(&canonical_dir, &canonical_metadata)
            .await
            .unwrap();
        library
            .save_metadata(&partial_dir, &partial_metadata)
            .await
            .unwrap();
        library.index_model_dir(&canonical_dir).await.unwrap();
        library.index_model_dir(&partial_dir).await.unwrap();

        let report = library.cleanup_duplicate_repo_entries().unwrap();
        assert_eq!(report.duplicate_repo_groups, 1);
        assert_eq!(report.removed_duplicate_dirs, 1);
        assert_eq!(report.unresolved_duplicate_groups, 0);
        assert!(!partial_dir.exists());
        assert!(canonical_dir.exists());
    }

    #[tokio::test]
    async fn test_cleanup_duplicate_repo_entries_preserves_same_artifact_partial_downloads() {
        let (temp_dir, library) = setup_library().await;
        install_test_mutation_authority(&temp_dir, &library);

        let artifact_id = "mradermacher--gpt-oss-20b-heretic-v2-gguf__q4_k_m";
        let filename = "gpt-oss-20b-heretic-v2.Q4_K_M.gguf";
        let canonical_dir = library.build_artifact_model_path("llm", "mradermacher", artifact_id);
        let unknown_dir = library.build_artifact_model_path("unknown", "mradermacher", artifact_id);
        std::fs::create_dir_all(&canonical_dir).unwrap();
        std::fs::create_dir_all(&unknown_dir).unwrap();
        std::fs::write(
            canonical_dir.join(format!("{filename}.part")),
            b"small-part",
        )
        .unwrap();
        std::fs::write(
            unknown_dir.join(format!("{filename}.part")),
            b"larger-partial-payload",
        )
        .unwrap();

        let canonical_metadata = ModelMetadata {
            model_id: Some(format!("llm/mradermacher/{artifact_id}")),
            model_type: Some("llm".to_string()),
            family: Some("mradermacher".to_string()),
            cleaned_name: Some(artifact_id.to_string()),
            repo_id: Some("mradermacher/gpt-oss-20b-heretic-v2-GGUF".to_string()),
            match_source: Some("download_partial".to_string()),
            selected_artifact_id: Some(artifact_id.to_string()),
            selected_artifact_files: Some(vec![filename.to_string()]),
            selected_artifact_quant: Some("q4_k_m".to_string()),
            expected_files: Some(vec![filename.to_string()]),
            ..Default::default()
        };
        let unknown_metadata = ModelMetadata {
            model_id: Some(format!("unknown/mradermacher/{artifact_id}")),
            model_type: Some("unknown".to_string()),
            family: Some("mradermacher".to_string()),
            cleaned_name: Some(artifact_id.to_string()),
            repo_id: Some("mradermacher/gpt-oss-20b-heretic-v2-GGUF".to_string()),
            match_source: Some("download_partial".to_string()),
            selected_artifact_id: Some(artifact_id.to_string()),
            selected_artifact_files: Some(vec![filename.to_string()]),
            selected_artifact_quant: Some("q4_k_m".to_string()),
            expected_files: Some(vec![filename.to_string()]),
            ..Default::default()
        };
        library
            .save_metadata(&canonical_dir, &canonical_metadata)
            .await
            .unwrap();
        library
            .save_metadata(&unknown_dir, &unknown_metadata)
            .await
            .unwrap();
        library.index_model_dir(&canonical_dir).await.unwrap();
        library.index_model_dir(&unknown_dir).await.unwrap();

        let report = library.cleanup_duplicate_repo_entries().unwrap();
        assert_eq!(report.duplicate_repo_groups, 1);
        assert_eq!(report.removed_duplicate_dirs, 0);
        assert_eq!(report.unresolved_duplicate_dirs, 1);
        assert_eq!(report.unresolved_duplicate_groups, 1);
        assert!(unknown_dir.exists());
        assert_eq!(
            std::fs::read(canonical_dir.join(format!("{filename}.part"))).unwrap(),
            b"small-part"
        );
        assert_eq!(
            std::fs::read(unknown_dir.join(format!("{filename}.part"))).unwrap(),
            b"larger-partial-payload"
        );
        assert!(library
            .index()
            .get(&format!("unknown/mradermacher/{artifact_id}"))
            .unwrap()
            .is_some());
        assert!(library
            .index()
            .get(&format!("llm/mradermacher/{artifact_id}"))
            .unwrap()
            .is_some());
    }

    #[tokio::test]
    async fn test_prepare_artifact_download_destination_moves_unknown_partial_to_resolved_path() {
        let (temp_dir, library) = setup_library().await;
        install_test_mutation_authority(&temp_dir, &library);

        let artifact_id = "owner--repo__q4_k_m";
        let unknown_dir = library.build_artifact_model_path("unknown", "owner", artifact_id);
        let target_dir = library.build_artifact_model_path("llm", "owner", artifact_id);
        std::fs::create_dir_all(&unknown_dir).unwrap();
        std::fs::write(unknown_dir.join("model.Q4_K_M.gguf.part"), b"partial").unwrap();

        let metadata = ModelMetadata {
            model_id: Some(format!("unknown/owner/{artifact_id}")),
            model_type: Some("unknown".to_string()),
            family: Some("owner".to_string()),
            cleaned_name: Some(artifact_id.to_string()),
            repo_id: Some("owner/repo".to_string()),
            match_source: Some("download_partial".to_string()),
            selected_artifact_id: Some(artifact_id.to_string()),
            selected_artifact_files: Some(vec!["model.Q4_K_M.gguf".to_string()]),
            selected_artifact_quant: Some("q4_k_m".to_string()),
            expected_files: Some(vec!["model.Q4_K_M.gguf".to_string()]),
            ..Default::default()
        };
        library
            .save_metadata(&unknown_dir, &metadata)
            .await
            .unwrap();
        library.index_model_dir(&unknown_dir).await.unwrap();

        let prepared = library
            .prepare_artifact_download_destination("llm", "owner", artifact_id)
            .unwrap();
        assert_eq!(prepared, target_dir);
        assert!(!unknown_dir.exists());
        assert!(target_dir.join("model.Q4_K_M.gguf.part").exists());

        let moved = library.load_metadata(&target_dir).unwrap().unwrap();
        assert_eq!(
            moved.model_id.as_deref(),
            Some("llm/owner/owner--repo__q4_k_m")
        );
        assert_eq!(moved.model_type.as_deref(), Some("llm"));
        assert!(library
            .index()
            .get("unknown/owner/owner--repo__q4_k_m")
            .unwrap()
            .is_none());
        assert!(library
            .index()
            .get("llm/owner/owner--repo__q4_k_m")
            .unwrap()
            .is_some());
    }

    #[tokio::test]
    async fn standalone_library_refuses_unknown_partial_relocation_and_deletion() {
        let (_, library) = setup_library().await;
        let artifact_id = "owner--repo__q4_k_m";
        let model_id = format!("unknown/owner/{artifact_id}");
        let unknown_dir = library.build_artifact_model_path("unknown", "owner", artifact_id);
        std::fs::create_dir_all(&unknown_dir).unwrap();
        std::fs::write(unknown_dir.join("model.Q4_K_M.gguf.part"), b"partial").unwrap();
        let metadata = ModelMetadata {
            model_id: Some(model_id.clone()),
            model_type: Some("unknown".to_string()),
            family: Some("owner".to_string()),
            cleaned_name: Some(artifact_id.to_string()),
            match_source: Some("download_partial".to_string()),
            selected_artifact_id: Some(artifact_id.to_string()),
            expected_files: Some(vec!["model.Q4_K_M.gguf".to_string()]),
            ..Default::default()
        };
        library
            .save_metadata(&unknown_dir, &metadata)
            .await
            .unwrap();
        library.index_model_dir(&unknown_dir).await.unwrap();

        let relocate_error = library
            .prepare_artifact_download_destination("llm", "owner", artifact_id)
            .expect_err("standalone library must not relocate model bytes");
        assert!(matches!(relocate_error, PumasError::Config { .. }));
        assert!(unknown_dir.join("model.Q4_K_M.gguf.part").exists());

        let delete_error = library
            .delete_model(&model_id, false)
            .await
            .expect_err("standalone library must not delete model bytes");
        assert!(matches!(delete_error, PumasError::Config { .. }));
        assert!(unknown_dir.join("model.Q4_K_M.gguf.part").exists());
        assert!(library.index().get(&model_id).unwrap().is_some());
    }

    #[tokio::test]
    async fn test_list_models_keeps_distinct_artifacts_and_repositories_visible() {
        let (_, library) = setup_library().await;

        let fixtures = [
            (
                "llm/owner/repo-q4",
                "owner/repo",
                "owner--repo__q4_k_m",
                "model-Q4_K_M.safetensors",
            ),
            (
                "llm/owner/repo-q8",
                "owner/repo",
                "owner--repo__q8_0",
                "model-Q8_0.safetensors",
            ),
            (
                "llm/mirror/repo-q4",
                "mirror/repo",
                "mirror--repo__q4_k_m",
                "model-Q4_K_M.safetensors",
            ),
        ];

        for (model_id, repo_id, artifact_id, filename) in fixtures {
            let mut parts = model_id.split('/');
            let model_type = parts.next().unwrap();
            let family = parts.next().unwrap();
            let name = parts.next().unwrap();
            let model_dir = library.build_model_path(model_type, family, name);
            std::fs::create_dir_all(&model_dir).unwrap();
            write_min_safetensors(&model_dir.join(filename));
            let metadata = ModelMetadata {
                model_id: Some(model_id.to_string()),
                model_type: Some(model_type.to_string()),
                family: Some(family.to_string()),
                cleaned_name: Some("same-model-name".to_string()),
                repo_id: Some(repo_id.to_string()),
                selected_artifact_id: Some(artifact_id.to_string()),
                selected_artifact_files: Some(vec![filename.to_string()]),
                ..Default::default()
            };
            library.save_metadata(&model_dir, &metadata).await.unwrap();
            library.index_model_dir(&model_dir).await.unwrap();
        }

        let models = library.list_models().await.unwrap();
        assert_eq!(models.len(), 3, "{models:?}");
        assert!(models.iter().all(|model| {
            model
                .metadata
                .get(INTEGRITY_ISSUE_DUPLICATE_REPO_ID)
                .and_then(Value::as_bool)
                != Some(true)
        }));
    }

    #[tokio::test]
    async fn test_list_models_dedupes_duplicate_repo_ids_and_marks_integrity_issue() {
        let (_, library) = setup_library().await;

        let canonical_dir = library.build_model_path("llm", "dup-test", "repo-visibility");
        let unknown_dir = library.build_model_path("unknown", "dup-test", "repo-visibility");
        std::fs::create_dir_all(&canonical_dir).unwrap();
        std::fs::create_dir_all(&unknown_dir).unwrap();
        write_min_safetensors(&canonical_dir.join("model.safetensors"));
        write_min_safetensors(&unknown_dir.join("model.safetensors"));

        let canonical_metadata = ModelMetadata {
            model_id: Some("llm/dup-test/repo-visibility".to_string()),
            model_type: Some("llm".to_string()),
            family: Some("dup-test".to_string()),
            cleaned_name: Some("repo-visibility".to_string()),
            repo_id: Some("example/repo-visibility".to_string()),
            ..Default::default()
        };
        let unknown_metadata = ModelMetadata {
            model_id: Some("unknown/dup-test/repo-visibility".to_string()),
            model_type: Some("unknown".to_string()),
            family: Some("dup-test".to_string()),
            cleaned_name: Some("repo-visibility".to_string()),
            repo_id: Some("example/repo-visibility".to_string()),
            ..Default::default()
        };
        library
            .save_metadata(&canonical_dir, &canonical_metadata)
            .await
            .unwrap();
        library
            .save_metadata(&unknown_dir, &unknown_metadata)
            .await
            .unwrap();
        library.index_model_dir(&canonical_dir).await.unwrap();
        library.index_model_dir(&unknown_dir).await.unwrap();

        let models = library.list_models().await.unwrap();
        assert_eq!(models.len(), 1);
        let only = &models[0];
        assert_eq!(
            normalize_path_separators(&only.id),
            "llm/dup-test/repo-visibility"
        );
        assert_eq!(
            only.metadata
                .get(INTEGRITY_ISSUE_DUPLICATE_REPO_ID)
                .and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            only.metadata
                .get(INTEGRITY_ISSUE_DUPLICATE_REPO_ID_COUNT)
                .and_then(Value::as_u64),
            Some(2)
        );
    }

    #[tokio::test]
    async fn test_list_models_keeps_a_conversion_output_beside_its_source() {
        let (_, library) = setup_library().await;
        let source_dir = library.build_model_path("reranker", "qwen3", "source");
        let derived_dir = library.build_model_path("reranker", "qwen3", "source-ranking");
        // Different bytes: the derived file is not a hash duplicate either.
        for (dir, content) in [
            (&source_dir, b"source".as_slice()),
            (&derived_dir, b"derived"),
        ] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("model-Q8_0.gguf"), content).unwrap();
        }
        let source = ModelMetadata {
            model_id: Some("reranker/qwen3/source".to_string()),
            model_type: Some("reranker".to_string()),
            family: Some("qwen3".to_string()),
            cleaned_name: Some("source".to_string()),
            repo_id: Some("example/source-gguf".to_string()),
            selected_artifact_quant: Some("Q8_0".to_string()),
            ..Default::default()
        };
        // An output recorded with its source's lineage, as derived ranking
        // heads once were, is still its own model.
        let derived = ModelMetadata {
            model_id: Some("reranker/qwen3/source-ranking".to_string()),
            cleaned_name: Some("source-ranking".to_string()),
            match_source: Some("conversion".to_string()),
            conversion_source: Some(crate::conversion::ConversionSource {
                source_model_id: "reranker/qwen3/source".to_string(),
                source_format: "gguf".to_string(),
                source_quant: Some("Q8_0".to_string()),
                target_format: "gguf".to_string(),
                target_quant: Some("Q8_0".to_string()),
                was_dequantized: false,
                conversion_date: "2026-11-10T00:00:00Z".to_string(),
            }),
            ..source.clone()
        };
        library.save_metadata(&source_dir, &source).await.unwrap();
        library.save_metadata(&derived_dir, &derived).await.unwrap();
        library.index_model_dir(&source_dir).await.unwrap();
        library.index_model_dir(&derived_dir).await.unwrap();

        let mut ids = library
            .list_models()
            .await
            .unwrap()
            .into_iter()
            .map(|model| normalize_path_separators(&model.id))
            .collect::<Vec<_>>();
        ids.sort();
        assert_eq!(
            ids,
            ["reranker/qwen3/source", "reranker/qwen3/source-ranking"]
        );
    }

    #[tokio::test]
    async fn test_list_models_does_not_mark_partial_downloads_as_duplicate_repo_issues() {
        let (_, library) = setup_library().await;

        let complete_dir = library.build_model_path("vlm", "qwen3_6", "repo-q5");
        let partial_dir = library.build_model_path("vlm", "qwen3_6", "repo-q4-partial");
        std::fs::create_dir_all(&complete_dir).unwrap();
        std::fs::create_dir_all(&partial_dir).unwrap();
        write_min_safetensors(&complete_dir.join("model-Q5_K_M.gguf"));
        std::fs::write(partial_dir.join("model-Q4_K_M.gguf.part"), b"partial").unwrap();

        let complete_metadata = ModelMetadata {
            model_id: Some("vlm/qwen3_6/repo-q5".to_string()),
            model_type: Some("vlm".to_string()),
            family: Some("qwen3_6".to_string()),
            cleaned_name: Some("repo-q5".to_string()),
            repo_id: Some("example/repo".to_string()),
            selected_artifact_id: Some("example--repo__q5_k_m".to_string()),
            selected_artifact_files: Some(vec!["model-Q5_K_M.gguf".to_string()]),
            ..Default::default()
        };
        let partial_metadata = ModelMetadata {
            model_id: Some("vlm/qwen3_6/repo-q4-partial".to_string()),
            model_type: Some("vlm".to_string()),
            family: Some("qwen3_6".to_string()),
            cleaned_name: Some("repo-q4-partial".to_string()),
            repo_id: Some("example/repo".to_string()),
            match_source: Some("download_partial".to_string()),
            selected_artifact_id: Some("example--repo__q4_k_m".to_string()),
            selected_artifact_files: Some(vec!["model-Q4_K_M.gguf".to_string()]),
            expected_files: Some(vec!["model-Q4_K_M.gguf".to_string()]),
            ..Default::default()
        };
        library
            .save_metadata(&complete_dir, &complete_metadata)
            .await
            .unwrap();
        library
            .save_metadata(&partial_dir, &partial_metadata)
            .await
            .unwrap();
        library.index_model_dir(&complete_dir).await.unwrap();
        library.index_model_dir(&partial_dir).await.unwrap();

        let models = library.list_models().await.unwrap();
        assert_eq!(models.len(), 2, "{:?}", models);
        assert!(models.iter().all(|model| {
            model
                .metadata
                .get(INTEGRITY_ISSUE_DUPLICATE_REPO_ID)
                .and_then(Value::as_bool)
                != Some(true)
        }));
        assert!(models.iter().any(|model| {
            model.id == "vlm/qwen3_6/repo-q4-partial"
                && model
                    .metadata
                    .get("download_incomplete")
                    .and_then(Value::as_bool)
                    == Some(true)
        }));
    }

    #[tokio::test]
    async fn test_redetect_model_type_falls_back_to_directory_layout_for_diffusers() {
        let (_, library) = setup_library().await;

        let model_dir = library.build_model_path("unknown", "test", "layout-diffuser");
        std::fs::create_dir_all(model_dir.join("transformer")).unwrap();
        std::fs::create_dir_all(model_dir.join("vae")).unwrap();
        std::fs::create_dir_all(model_dir.join("text_encoder")).unwrap();
        std::fs::write(
            model_dir.join("model_index.json"),
            r#"{"_class_name":"FluxPipeline"}"#,
        )
        .unwrap();

        let metadata = ModelMetadata {
            model_id: Some("unknown/test/layout-diffuser".to_string()),
            family: Some("test".to_string()),
            model_type: Some("unknown".to_string()),
            official_name: Some("Layout Diffuser".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let changed = library
            .redetect_model_type("unknown/test/layout-diffuser")
            .await
            .unwrap();
        assert_eq!(changed, Some("diffusion".to_string()));

        let updated = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(updated.model_type, Some("diffusion".to_string()));
        assert_eq!(
            updated.model_type_resolution_source,
            Some("model-type-directory-layout".to_string())
        );
    }

    #[tokio::test]
    async fn test_redetect_model_type_falls_back_to_name_tokens_for_vision() {
        let (_, library) = setup_library().await;

        let model_dir = library.build_model_path("unknown", "apple", "depthpro");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("depth_pro.pt"), b"not-a-real-pt").unwrap();

        let metadata = ModelMetadata {
            model_id: Some("unknown/apple/depthpro".to_string()),
            family: Some("apple".to_string()),
            model_type: Some("unknown".to_string()),
            official_name: Some("DepthPro".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let changed = library
            .redetect_model_type("unknown/apple/depthpro")
            .await
            .unwrap();
        assert_eq!(changed, Some("vision".to_string()));

        let updated = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(updated.model_type, Some("vision".to_string()));
        assert_eq!(
            updated.model_type_resolution_source,
            Some("model-type-name-tokens".to_string())
        );
    }

    #[tokio::test]
    async fn test_redetect_model_type_falls_back_to_name_tokens_for_reranker() {
        let (_, library) = setup_library().await;

        let model_dir = library.build_model_path("unknown", "qwen3", "qwen3-reranker-4b");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("qwen3-reranker-4b.pt"), b"not-a-real-model").unwrap();

        let metadata = ModelMetadata {
            model_id: Some("unknown/qwen3/qwen3-reranker-4b".to_string()),
            family: Some("qwen3".to_string()),
            model_type: Some("unknown".to_string()),
            official_name: Some("Qwen3-Reranker-4B".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let changed = library
            .redetect_model_type("unknown/qwen3/qwen3-reranker-4b")
            .await
            .unwrap();
        assert_eq!(changed, Some("reranker".to_string()));

        let updated = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(updated.model_type, Some("reranker".to_string()));
        assert_eq!(
            updated.model_type_resolution_source,
            Some("model-type-name-tokens".to_string())
        );
    }

    #[test]
    fn test_name_token_fallback_ignores_host_directory_categories() {
        let temp = TempDir::new().unwrap();
        for ancestor in ["vlm", "audio", "diffusion", "vision", "embedding"] {
            let library_root = temp.path().join(ancestor);
            let model_dir = library_root.join("unknown/qwen3/qwen3-reranker-4b");
            std::fs::create_dir_all(&model_dir).unwrap();
            std::fs::write(model_dir.join("qwen3-reranker-4b.pt"), b"synthetic").unwrap();
            assert_eq!(
                detect_model_type_from_name_tokens(&model_dir, &library_root),
                Some(ModelType::Reranker),
                "host ancestor {ancestor} must not change model classification"
            );
        }
        let unresolved = || ModelTypeResolution {
            model_type: ModelType::Unknown,
            source: "unresolved".to_string(),
            confidence: 0.0,
            review_reasons: vec!["model-type-unresolved".to_string()],
        };
        for (relative, expected) in [
            ("audio/vendor/generic-model", ModelType::Audio),
            ("vlm/vendor/generic-model", ModelType::Vlm),
            ("reranker/vendor/generic-model", ModelType::Reranker),
        ] {
            let model_dir = temp.path().join(relative);
            // The storage bucket is not name evidence.
            assert_eq!(
                detect_model_type_from_name_tokens(&model_dir, temp.path()),
                None,
                "storage bucket of {relative} must not count as a name token"
            );
            assert_eq!(
                storage_bucket_category(&model_dir, temp.path()),
                Some(expected),
                "storage bucket of {relative} names a category"
            );
            // With nothing else describing the model, the bucket is the last fallback.
            let resolved =
                apply_unresolved_model_type_fallbacks(unresolved(), &model_dir, temp.path(), None);
            assert_eq!(resolved.model_type, expected, "{relative}");
            assert_eq!(resolved.source, "model-type-storage-bucket", "{relative}");
            assert!(resolved
                .review_reasons
                .contains(&"model-type-fallback-storage-bucket".to_string()));
        }

        // Name evidence below the bucket still outranks the bucket.
        let named_dir = temp.path().join("audio/qwen3/qwen3-reranker-4b");
        assert_eq!(
            detect_model_type_from_name_tokens(&named_dir, temp.path()),
            Some(ModelType::Reranker)
        );
        let resolved =
            apply_unresolved_model_type_fallbacks(unresolved(), &named_dir, temp.path(), None);
        assert_eq!(resolved.model_type, ModelType::Reranker);
        assert_eq!(resolved.source, "model-type-name-tokens");

        // A bucket that is not a category name, or a model without a bucket,
        // gives no fallback.
        assert_eq!(
            storage_bucket_category(&temp.path().join("models/vendor/generic"), temp.path()),
            None
        );
        assert_eq!(
            storage_bucket_category(&temp.path().join("audio"), temp.path()),
            None
        );
    }

    #[tokio::test]
    async fn test_redetect_model_type_falls_back_to_name_tokens_for_audio_tts() {
        let (_, library) = setup_library().await;

        let model_dir = library.build_model_path("unknown", "kittenml", "kitten-tts-mini-0_8");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(
            model_dir.join("kitten_tts_mini_v0_8.onnx"),
            b"not-a-real-model",
        )
        .unwrap();

        let metadata = ModelMetadata {
            model_id: Some("unknown/kittenml/kitten-tts-mini-0_8".to_string()),
            family: Some("kittenml".to_string()),
            model_type: Some("unknown".to_string()),
            official_name: Some("kitten-tts-mini-0.8".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let changed = library
            .redetect_model_type("unknown/kittenml/kitten-tts-mini-0_8")
            .await
            .unwrap();
        assert_eq!(changed, Some("audio".to_string()));

        let updated = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(updated.model_type, Some("audio".to_string()));
        assert_eq!(
            updated.model_type_resolution_source,
            Some("model-type-name-tokens".to_string())
        );
    }

    #[tokio::test]
    async fn test_list_models_needing_review_and_submit_review() {
        let (_, library) = setup_library().await;
        let model_dir = library.build_model_path("llm", "llama", "review-model");
        std::fs::create_dir_all(&model_dir).unwrap();

        let metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some("llm/llama/review-model".to_string()),
            family: Some("llama".to_string()),
            model_type: Some("llm".to_string()),
            official_name: Some("Review Model".to_string()),
            task_type_primary: Some("unknown".to_string()),
            input_modalities: Some(vec!["text".to_string()]),
            output_modalities: Some(vec!["text".to_string()]),
            task_classification_source: Some("runtime-discovered-signature".to_string()),
            task_classification_confidence: Some(0.0),
            model_type_resolution_source: Some("model-type-resolver-arch-rules".to_string()),
            model_type_resolution_confidence: Some(0.7),
            metadata_needs_review: Some(true),
            review_status: Some("pending".to_string()),
            review_reasons: Some(vec!["unknown-task-signature".to_string()]),
            ..Default::default()
        };

        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let queue = library.list_models_needing_review(None).await.unwrap();
        assert_eq!(queue.len(), 1);
        assert_eq!(
            normalize_path_separators(&queue[0].model_id),
            "llm/llama/review-model"
        );

        let result = library
            .submit_model_review(
                "llm/llama/review-model",
                serde_json::json!({
                    "task_type_primary": "text-generation",
                    "task_classification_source": "task-signature-mapping",
                    "task_classification_confidence": 1.0
                }),
                "alice",
                Some("manual-review"),
            )
            .await
            .unwrap();
        assert_eq!(
            normalize_path_separators(&result.model_id),
            "llm/llama/review-model"
        );
        assert_eq!(result.review_status, "reviewed");
        assert!(!result.metadata_needs_review);
        assert!(result.review_reasons.is_empty());

        let queue_after = library.list_models_needing_review(None).await.unwrap();
        assert!(queue_after.is_empty());

        let effective = library
            .index()
            .get_effective_metadata_json("llm/llama/review-model")
            .unwrap()
            .unwrap();
        let effective: Value = serde_json::from_str(&effective).unwrap();
        assert_eq!(
            effective
                .get("task_type_primary")
                .and_then(|value| value.as_str()),
            Some("text-generation")
        );
        assert_eq!(
            effective
                .get("reviewed_by")
                .and_then(|value| value.as_str()),
            Some("alice")
        );
    }

    /// Make a model directory unwritable, as a failure between the overlay
    /// commit and the metadata.json write would. Returns false when the
    /// process can write regardless (for example as root).
    #[cfg(unix)]
    fn block_metadata_writes(model_dir: &Path, blocked: bool) -> bool {
        use std::os::unix::fs::PermissionsExt;
        let mode = if blocked { 0o555 } else { 0o755 };
        std::fs::set_permissions(model_dir, std::fs::Permissions::from_mode(mode)).unwrap();
        if !blocked {
            return true;
        }
        let probe = model_dir.join(".write-probe");
        let writable = std::fs::write(&probe, b"probe").is_ok();
        let _ = std::fs::remove_file(probe);
        !writable
    }

    /// Valid v2 metadata waiting for review.
    fn review_fixture_metadata(model_id: &str, name: &str) -> ModelMetadata {
        ModelMetadata {
            schema_version: Some(2),
            model_id: Some(model_id.to_string()),
            family: Some("llama".to_string()),
            model_type: Some("llm".to_string()),
            official_name: Some(name.to_string()),
            task_type_primary: Some("text-generation".to_string()),
            input_modalities: Some(vec!["text".to_string()]),
            output_modalities: Some(vec!["text".to_string()]),
            task_classification_source: Some("task-signature-mapping".to_string()),
            task_classification_confidence: Some(1.0),
            model_type_resolution_source: Some("model-type-resolver-arch-rules".to_string()),
            model_type_resolution_confidence: Some(0.7),
            metadata_needs_review: Some(true),
            review_status: Some("pending".to_string()),
            review_reasons: Some(vec!["unknown-task-signature".to_string()]),
            ..Default::default()
        }
    }

    #[cfg(unix)]
    fn metadata_json_review_status(model_dir: &Path) -> Option<String> {
        let raw = std::fs::read(model_dir.join(METADATA_FILENAME)).unwrap();
        let value: Value = serde_json::from_slice(&raw).unwrap();
        value
            .get("review_status")
            .and_then(Value::as_str)
            .map(str::to_string)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_interrupted_review_projection_is_replayed_from_the_overlay() {
        let (_temp, library) = setup_library().await;
        let model_id = "llm/llama/interrupted-review";
        let model_dir = library.build_model_path("llm", "llama", "interrupted-review");
        std::fs::create_dir_all(&model_dir).unwrap();
        let metadata = review_fixture_metadata(model_id, "Interrupted Review");
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();
        let index_review_status = |library: &ModelLibrary| {
            library.index().get(model_id).unwrap().unwrap().metadata["review_status"].clone()
        };

        // Submit: the overlay commits, then writing metadata.json fails.
        if !block_metadata_writes(&model_dir, true) {
            return;
        }
        let submitted = library
            .submit_model_review(model_id, serde_json::json!({}), "alice", None)
            .await;
        block_metadata_writes(&model_dir, false);
        assert!(submitted.is_err());
        let effective = library.get_effective_metadata(model_id).unwrap().unwrap();
        assert_eq!(effective.review_status.as_deref(), Some("reviewed"));
        assert_eq!(
            metadata_json_review_status(&model_dir).as_deref(),
            Some("pending")
        );
        assert_eq!(index_review_status(&library), "pending");
        assert_eq!(
            library
                .index()
                .list_pending_metadata_projections()
                .unwrap()
                .len(),
            1
        );

        // The next rebuild re-derives the file and the index row.
        library.rebuild_index().await.unwrap();
        assert_eq!(
            metadata_json_review_status(&model_dir).as_deref(),
            Some("reviewed")
        );
        assert_eq!(index_review_status(&library), "reviewed");
        assert!(library
            .list_models_needing_review(None)
            .await
            .unwrap()
            .is_empty());
        assert!(library
            .index()
            .list_pending_metadata_projections()
            .unwrap()
            .is_empty());

        // Reset: the overlay is reverted, then writing metadata.json fails.
        assert!(block_metadata_writes(&model_dir, true));
        let reset = library.reset_model_review(model_id, "alice", None).await;
        block_metadata_writes(&model_dir, false);
        assert!(reset.is_err());
        assert_eq!(
            metadata_json_review_status(&model_dir).as_deref(),
            Some("reviewed")
        );

        library.rebuild_index().await.unwrap();
        assert_eq!(
            metadata_json_review_status(&model_dir).as_deref(),
            Some("pending")
        );
        assert_eq!(index_review_status(&library), "pending");
        assert!(library
            .index()
            .list_pending_metadata_projections()
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn a_completed_review_leaves_no_pending_projection() {
        let (_temp, library) = setup_library().await;
        let model_id = "llm/llama/completed-review";
        let model_dir = library.build_model_path("llm", "llama", "completed-review");
        std::fs::create_dir_all(&model_dir).unwrap();
        let metadata = review_fixture_metadata(model_id, "Completed Review");
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        library
            .submit_model_review(model_id, serde_json::json!({}), "alice", None)
            .await
            .unwrap();
        assert!(library
            .index()
            .list_pending_metadata_projections()
            .unwrap()
            .is_empty());
        assert!(library
            .reset_model_review(model_id, "alice", None)
            .await
            .unwrap());
        assert!(library
            .index()
            .list_pending_metadata_projections()
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn test_submit_model_review_rejects_non_object_patch() {
        let (_, library) = setup_library().await;
        let model_dir = library.build_model_path("llm", "llama", "bad-patch");
        std::fs::create_dir_all(&model_dir).unwrap();

        let metadata = ModelMetadata {
            model_id: Some("llm/llama/bad-patch".to_string()),
            family: Some("llama".to_string()),
            model_type: Some("llm".to_string()),
            official_name: Some("Bad Patch".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let err = library
            .submit_model_review("llm/llama/bad-patch", Value::Bool(true), "alice", None)
            .await
            .unwrap_err();
        match err {
            PumasError::Validation { field, .. } => assert_eq!(field, "patch"),
            _ => panic!("expected validation error"),
        }
    }

    #[tokio::test]
    async fn test_reset_model_review_restores_baseline_review_state() {
        let (_, library) = setup_library().await;
        let model_dir = library.build_model_path("llm", "llama", "reset-review");
        std::fs::create_dir_all(&model_dir).unwrap();

        let metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some("llm/llama/reset-review".to_string()),
            family: Some("llama".to_string()),
            model_type: Some("llm".to_string()),
            official_name: Some("Reset Review".to_string()),
            task_type_primary: Some("unknown".to_string()),
            input_modalities: Some(vec!["text".to_string()]),
            output_modalities: Some(vec!["text".to_string()]),
            task_classification_source: Some("runtime-discovered-signature".to_string()),
            task_classification_confidence: Some(0.0),
            model_type_resolution_source: Some("model-type-resolver-arch-rules".to_string()),
            model_type_resolution_confidence: Some(0.7),
            metadata_needs_review: Some(true),
            review_status: Some("pending".to_string()),
            review_reasons: Some(vec!["unknown-task-signature".to_string()]),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        library
            .submit_model_review(
                "llm/llama/reset-review",
                serde_json::json!({
                    "task_type_primary": "text-generation",
                    "task_classification_source": "task-signature-mapping",
                    "task_classification_confidence": 1.0
                }),
                "alice",
                Some("approve"),
            )
            .await
            .unwrap();
        assert!(library
            .list_models_needing_review(None)
            .await
            .unwrap()
            .is_empty());

        let reset = library
            .reset_model_review("llm/llama/reset-review", "bob", Some("revert"))
            .await
            .unwrap();
        assert!(reset);

        let queue_after = library.list_models_needing_review(None).await.unwrap();
        assert_eq!(queue_after.len(), 1);
        assert_eq!(
            normalize_path_separators(&queue_after[0].model_id),
            "llm/llama/reset-review"
        );
        assert_eq!(queue_after[0].review_status.as_deref(), Some("pending"));
        assert!(queue_after[0]
            .review_reasons
            .contains(&"unknown-task-signature".to_string()));
    }

    #[tokio::test]
    async fn test_generate_migration_dry_run_report_detects_move_and_findings() {
        let (_, library) = setup_library().await;

        let model_dir = library.build_model_path("llm", "llama", "dry-run-move");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("model.safetensors"));
        std::fs::write(
            model_dir.join("config.json"),
            r#"{"architectures":["UNet2DConditionModel"]}"#,
        )
        .unwrap();

        // Only a family change moves a model: the recorded architecture family
        // differs from the path family. The `llm` storage bucket is kept.
        let metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some("llm/llama/dry-run-move".to_string()),
            family: Some("llama".to_string()),
            architecture_family: Some("unet".to_string()),
            model_type: Some("llm".to_string()),
            cleaned_name: Some("dry-run-move".to_string()),
            metadata_needs_review: Some(true),
            review_reasons: Some(vec!["unknown-task-signature".to_string()]),
            license_status: Some("license_unknown".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let report = library.generate_migration_dry_run_report().unwrap();
        assert_eq!(report.total_models, 1);
        assert_eq!(report.move_candidates, 1);
        assert_eq!(report.collision_count, 0);
        assert_eq!(report.error_count, 0);
        assert_eq!(report.items.len(), 1);

        let item = &report.items[0];
        assert_eq!(
            normalize_path_separators(&item.model_id),
            "llm/llama/dry-run-move"
        );
        assert_eq!(item.action, "move");
        assert_eq!(
            item.target_model_id
                .as_deref()
                .map(normalize_path_separators),
            Some("llm/unet/dry-run-move".to_string())
        );
        assert_eq!(item.resolved_model_type.as_deref(), Some("diffusion"));
        assert!(item.findings.contains(&"metadata_needs_review".to_string()));
        assert!(item.findings.contains(&"license_unresolved".to_string()));
    }

    #[tokio::test]
    async fn test_migration_remaps_model_id_references_for_ordinary_move() {
        let (temp_dir, library) = setup_library().await;
        install_test_mutation_authority(&temp_dir, &library);
        // Only a family change moves a model: the recorded architecture family
        // differs from the path family. The `llm` storage bucket is kept.
        let model_id = "llm/llama/bound-move";
        let target_model_id = "llm/unet/bound-move";
        let model_dir = library.build_model_path("llm", "llama", "bound-move");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("model.safetensors"));
        std::fs::write(
            model_dir.join("config.json"),
            r#"{"architectures":["UNet2DConditionModel"]}"#,
        )
        .unwrap();

        let metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some(model_id.to_string()),
            family: Some("llama".to_string()),
            architecture_family: Some("unet".to_string()),
            model_type: Some("llm".to_string()),
            cleaned_name: Some("bound-move".to_string()),
            task_type_primary: Some("text-generation".to_string()),
            input_modalities: Some(vec!["text".to_string()]),
            output_modalities: Some(vec!["text".to_string()]),
            task_classification_source: Some("test-fixture".to_string()),
            task_classification_confidence: Some(1.0),
            model_type_resolution_source: Some("test-fixture".to_string()),
            model_type_resolution_confidence: Some(1.0),
            dependency_bindings: Some(vec![crate::models::DependencyBindingRef {
                binding_id: Some("bound-move-binding".to_string()),
                profile_id: Some("bound-move-profile".to_string()),
                profile_version: Some(1),
                binding_kind: Some("required_core".to_string()),
                backend_key: Some("pytorch".to_string()),
                platform_selector: None,
            }]),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let now = chrono::Utc::now().to_rfc3339();
        library
            .index()
            .upsert_dependency_profile(&crate::index::DependencyProfileRecord {
                profile_id: "bound-move-profile".to_string(),
                profile_version: 1,
                profile_hash: Some("bound-move-profile-hash".to_string()),
                environment_kind: "python-venv".to_string(),
                spec_json: serde_json::json!({
                    "python_packages": [
                        {"name": "torch", "version": "==2.5.1"}
                    ]
                })
                .to_string(),
                created_at: now.clone(),
            })
            .unwrap();
        library
            .index()
            .upsert_model_dependency_binding(&crate::index::ModelDependencyBindingRecord {
                binding_id: "bound-move-binding".to_string(),
                model_id: model_id.to_string(),
                profile_id: "bound-move-profile".to_string(),
                profile_version: 1,
                binding_kind: "required_core".to_string(),
                backend_key: Some("pytorch".to_string()),
                platform_selector: None,
                status: "active".to_string(),
                priority: 100,
                attached_by: Some("test".to_string()),
                attached_at: now.clone(),
                profile_hash: None,
                environment_kind: None,
                spec_json: None,
            })
            .unwrap();
        library
            .index()
            .set_link_exclusion(model_id, "test-app", true)
            .unwrap();
        library
            .index()
            .upsert_model_package_facts_cache(&ModelPackageFactsCacheRecord {
                model_id: model_id.to_string(),
                selected_artifact_id: String::new(),
                cache_scope: ModelPackageFactsCacheScope::Summary,
                package_facts_contract_version: i64::from(PACKAGE_FACTS_CONTRACT_VERSION),
                producer_revision: None,
                source_fingerprint: "source-fingerprint".to_string(),
                facts_json: serde_json::json!({
                    "model_id": model_id,
                    "status": "resolved"
                })
                .to_string(),
                cached_at: now.clone(),
                updated_at: now.clone(),
            })
            .unwrap();

        let converted_dir = library.build_model_path("diffusion", "llama", "bound-move-converted");
        std::fs::create_dir_all(&converted_dir).unwrap();
        write_min_safetensors(&converted_dir.join("model.safetensors"));
        let converted_metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some("diffusion/llama/bound-move-converted".to_string()),
            family: Some("llama".to_string()),
            model_type: Some("diffusion".to_string()),
            cleaned_name: Some("bound-move-converted".to_string()),
            task_type_primary: Some("image-generation".to_string()),
            input_modalities: Some(vec!["text".to_string()]),
            output_modalities: Some(vec!["image".to_string()]),
            task_classification_source: Some("test-fixture".to_string()),
            task_classification_confidence: Some(1.0),
            model_type_resolution_source: Some("test-fixture".to_string()),
            model_type_resolution_confidence: Some(1.0),
            conversion_source: Some(crate::conversion::ConversionSource {
                source_model_id: model_id.to_string(),
                source_format: "safetensors".to_string(),
                source_quant: None,
                target_format: "safetensors".to_string(),
                target_quant: None,
                was_dequantized: false,
                conversion_date: now,
            }),
            ..Default::default()
        };
        library
            .save_metadata(&converted_dir, &converted_metadata)
            .await
            .unwrap();
        library.index_model_dir(&converted_dir).await.unwrap();

        let report = library.generate_migration_dry_run_report().unwrap();
        assert_eq!(report.blocked_reference_count, 0);
        let row = report
            .items
            .iter()
            .find(|item| item.model_id == model_id)
            .unwrap();

        assert_eq!(row.action, "move");
        assert_eq!(row.action_kind.as_deref(), Some("move_directory"));
        assert_eq!(row.block_reason.as_deref(), None);
        assert_eq!(row.target_model_id.as_deref(), Some(target_model_id));
        assert_eq!(row.declared_dependency_binding_count, 1);
        assert_eq!(row.active_dependency_binding_count, 1);
        assert_eq!(row.dependency_binding_history_count, 1);
        assert_eq!(row.package_facts_cache_row_count, 1);
        assert_eq!(row.package_facts_without_selected_artifact_count, 1);
        assert_eq!(row.conversion_source_ref_count, 1);
        assert_eq!(row.link_exclusion_count, 1);
        assert!(row
            .findings
            .iter()
            .any(|finding| finding == "active_dependency_bindings_require_model_id_remap"));

        let execution = library.execute_migration_with_checkpoint().await.unwrap();
        assert_eq!(execution.planned_move_count, 1);
        assert_eq!(execution.completed_move_count, 1, "{:?}", execution.results);
        assert_eq!(
            execution.error_count, 0,
            "{:?} {:?}",
            execution.results, execution.referential_integrity_errors
        );
        assert!(
            execution.referential_integrity_ok,
            "{:?}",
            execution.referential_integrity_errors
        );

        let binding = library
            .index()
            .get_model_dependency_binding("bound-move-binding")
            .unwrap()
            .unwrap();
        assert_eq!(binding.model_id, target_model_id);
        assert_eq!(
            library
                .index()
                .list_dependency_binding_history(target_model_id)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            library
                .index()
                .count_model_package_facts_cache_rows(target_model_id)
                .unwrap(),
            0
        );
        assert!(library
            .index()
            .is_link_excluded(target_model_id, "test-app")
            .unwrap());

        let converted_metadata = library.load_metadata(&converted_dir).unwrap().unwrap();
        assert_eq!(
            converted_metadata
                .conversion_source
                .as_ref()
                .map(|source| source.source_model_id.as_str()),
            Some(target_model_id)
        );
    }

    #[tokio::test]
    async fn test_generate_migration_dry_run_report_detects_collision() {
        let (_, library) = setup_library().await;

        // Only a family change moves a model: the source's recorded architecture
        // family points at a destination that another entry already occupies.
        let source_dir = library.build_model_path("llm", "llama", "dry-run-collision");
        let target_dir = library.build_model_path("llm", "unet", "dry-run-collision");
        std::fs::create_dir_all(&source_dir).unwrap();
        std::fs::create_dir_all(&target_dir).unwrap();
        write_min_safetensors(&source_dir.join("model.safetensors"));
        std::fs::write(
            source_dir.join("config.json"),
            r#"{"architectures":["UNet2DConditionModel"]}"#,
        )
        .unwrap();

        let source_metadata = ModelMetadata {
            model_id: Some("llm/llama/dry-run-collision".to_string()),
            family: Some("llama".to_string()),
            architecture_family: Some("unet".to_string()),
            model_type: Some("llm".to_string()),
            cleaned_name: Some("dry-run-collision".to_string()),
            ..Default::default()
        };
        let target_metadata = ModelMetadata {
            model_id: Some("llm/unet/dry-run-collision".to_string()),
            family: Some("unet".to_string()),
            model_type: Some("diffusion".to_string()),
            cleaned_name: Some("dry-run-collision".to_string()),
            ..Default::default()
        };
        library
            .save_metadata(&source_dir, &source_metadata)
            .await
            .unwrap();
        library
            .save_metadata(&target_dir, &target_metadata)
            .await
            .unwrap();
        library.index_model_dir(&source_dir).await.unwrap();
        library.index_model_dir(&target_dir).await.unwrap();

        let report = library.generate_migration_dry_run_report().unwrap();
        assert_eq!(report.total_models, 2);
        assert_eq!(report.collision_count, 1);
        assert!(report.items.iter().any(|item| {
            item.action == "blocked_collision"
                && item.model_id == "llm/llama/dry-run-collision"
                && item.target_model_id.as_deref() == Some("llm/unet/dry-run-collision")
        }));
    }

    #[tokio::test]
    async fn test_generate_migration_dry_run_report_with_artifacts_writes_reports_and_index() {
        let (temp_dir, library) = setup_library().await;
        let model_dir = library.build_model_path("llm", "llama", "dry-run-artifacts");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("model.safetensors"));
        std::fs::write(
            model_dir.join("config.json"),
            r#"{"architectures":["UNet2DConditionModel"]}"#,
        )
        .unwrap();

        let metadata = ModelMetadata {
            model_id: Some("llm/llama/dry-run-artifacts".to_string()),
            family: Some("llama".to_string()),
            model_type: Some("llm".to_string()),
            cleaned_name: Some("dry-run-artifacts".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let report = library
            .generate_migration_dry_run_report_with_artifacts()
            .unwrap();
        assert!(report.machine_readable_report_path.is_some());
        assert!(report.human_readable_report_path.is_some());

        let json_report_path = PathBuf::from(report.machine_readable_report_path.unwrap());
        let markdown_report_path = PathBuf::from(report.human_readable_report_path.unwrap());
        assert!(json_report_path.exists());
        assert!(markdown_report_path.exists());
        let markdown = std::fs::read_to_string(markdown_report_path).unwrap();
        assert!(markdown.contains("Metadata v2 Migration Dry-Run Report"));

        let index_path = temp_dir
            .path()
            .join(MIGRATION_REPORTS_DIR)
            .join(MIGRATION_REPORT_INDEX_FILENAME);
        assert!(index_path.exists());
        let index: MigrationReportIndex = atomic_read_json(&index_path).unwrap().unwrap();
        assert!(!index.entries.is_empty());
        assert!(index
            .entries
            .iter()
            .any(|entry| entry.report_kind == "dry_run"));
    }

    #[tokio::test]
    async fn test_list_migration_reports_returns_empty_without_index() {
        let (_, library) = setup_library().await;
        let reports = library.list_migration_reports().unwrap();
        assert!(reports.is_empty());
    }

    #[tokio::test]
    async fn test_list_migration_reports_returns_newest_first() {
        let (_, library) = setup_library().await;
        let model_dir = library.build_model_path("llm", "llama", "report-history");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("model.safetensors"));
        std::fs::write(
            model_dir.join("config.json"),
            r#"{"architectures":["UNet2DConditionModel"]}"#,
        )
        .unwrap();

        let metadata = ModelMetadata {
            model_id: Some("llm/llama/report-history".to_string()),
            family: Some("llama".to_string()),
            model_type: Some("llm".to_string()),
            cleaned_name: Some("report-history".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let first = library
            .generate_migration_dry_run_report_with_artifacts()
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        let second = library
            .generate_migration_dry_run_report_with_artifacts()
            .unwrap();

        let reports = library.list_migration_reports().unwrap();
        assert_eq!(reports.len(), 2);
        assert_eq!(reports[0].report_kind, "dry_run");
        assert_eq!(
            reports[0].json_report_path,
            second.machine_readable_report_path.unwrap()
        );
        assert_eq!(
            reports[1].json_report_path,
            first.machine_readable_report_path.unwrap()
        );
    }

    #[tokio::test]
    async fn test_delete_migration_report_removes_artifacts_and_index_entry() {
        let (_, library) = setup_library().await;
        let model_dir = library.build_model_path("llm", "llama", "report-delete");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("model.safetensors"));
        std::fs::write(
            model_dir.join("config.json"),
            r#"{"architectures":["UNet2DConditionModel"]}"#,
        )
        .unwrap();

        let metadata = ModelMetadata {
            model_id: Some("llm/llama/report-delete".to_string()),
            family: Some("llama".to_string()),
            model_type: Some("llm".to_string()),
            cleaned_name: Some("report-delete".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let report = library
            .generate_migration_dry_run_report_with_artifacts()
            .unwrap();
        let json_path = PathBuf::from(report.machine_readable_report_path.unwrap());
        let markdown_path = PathBuf::from(report.human_readable_report_path.unwrap());
        assert!(json_path.exists());
        assert!(markdown_path.exists());

        let removed = library
            .delete_migration_report(markdown_path.to_string_lossy().as_ref())
            .unwrap();
        assert!(removed);
        assert!(!json_path.exists());
        assert!(!markdown_path.exists());
        assert!(library.list_migration_reports().unwrap().is_empty());

        let removed_again = library
            .delete_migration_report(markdown_path.to_string_lossy().as_ref())
            .unwrap();
        assert!(!removed_again);
    }

    #[tokio::test]
    async fn test_delete_migration_report_normalizes_report_lookup_path() {
        let (_, library) = setup_library().await;
        let model_dir = library.build_model_path("llm", "llama", "report-delete-normalized");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("model.safetensors"));
        std::fs::write(
            model_dir.join("config.json"),
            r#"{"architectures":["UNet2DConditionModel"]}"#,
        )
        .unwrap();

        let metadata = ModelMetadata {
            model_id: Some("llm/llama/report-delete-normalized".to_string()),
            family: Some("llama".to_string()),
            model_type: Some("llm".to_string()),
            cleaned_name: Some("report-delete-normalized".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let report = library
            .generate_migration_dry_run_report_with_artifacts()
            .unwrap();
        let markdown_path = PathBuf::from(report.human_readable_report_path.unwrap());
        let normalized_lookup_path = markdown_path
            .parent()
            .unwrap()
            .join(".")
            .join(markdown_path.file_name().unwrap());

        let removed = library
            .delete_migration_report(normalized_lookup_path.to_string_lossy().as_ref())
            .unwrap();

        assert!(removed);
        assert!(library.list_migration_reports().unwrap().is_empty());
    }

    #[tokio::test]
    async fn test_prune_migration_reports_keeps_newest_entries() {
        let (_, library) = setup_library().await;
        let model_dir = library.build_model_path("llm", "llama", "report-prune");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("model.safetensors"));
        std::fs::write(
            model_dir.join("config.json"),
            r#"{"architectures":["UNet2DConditionModel"]}"#,
        )
        .unwrap();

        let metadata = ModelMetadata {
            model_id: Some("llm/llama/report-prune".to_string()),
            family: Some("llama".to_string()),
            model_type: Some("llm".to_string()),
            cleaned_name: Some("report-prune".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let first = library
            .generate_migration_dry_run_report_with_artifacts()
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        let second = library
            .generate_migration_dry_run_report_with_artifacts()
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        let third = library
            .generate_migration_dry_run_report_with_artifacts()
            .unwrap();

        let first_json = PathBuf::from(first.machine_readable_report_path.unwrap());
        let second_json = PathBuf::from(second.machine_readable_report_path.unwrap());
        let third_json = PathBuf::from(third.machine_readable_report_path.unwrap());

        let removed = library.prune_migration_reports(1).unwrap();
        assert_eq!(removed, 2);
        assert!(!first_json.exists());
        assert!(!second_json.exists());
        assert!(third_json.exists());

        let reports = library.list_migration_reports().unwrap();
        assert_eq!(reports.len(), 1);
        assert_eq!(
            reports[0].json_report_path,
            third_json.display().to_string()
        );
        assert_eq!(library.prune_migration_reports(10).unwrap(), 0);
    }

    #[tokio::test]
    async fn test_execute_migration_with_checkpoint_moves_and_clears_checkpoint() {
        let (temp_dir, library) = setup_library().await;
        install_test_mutation_authority(&temp_dir, &library);
        let source_dir = library.build_model_path("llm", "llama", "exec-move");
        std::fs::create_dir_all(&source_dir).unwrap();
        write_min_safetensors(&source_dir.join("model.safetensors"));
        std::fs::create_dir_all(source_dir.join("nested/assets")).unwrap();
        std::fs::write(source_dir.join("nested/assets/adapter.json"), b"adapter").unwrap();
        std::fs::write(
            source_dir.join("config.json"),
            r#"{"architectures":["UNet2DConditionModel"]}"#,
        )
        .unwrap();

        // Only a family change moves a model: the recorded architecture family
        // differs from the path family. The `llm` storage bucket is kept.
        let metadata = ModelMetadata {
            model_id: Some("llm/llama/exec-move".to_string()),
            family: Some("llama".to_string()),
            architecture_family: Some("unet".to_string()),
            model_type: Some("llm".to_string()),
            cleaned_name: Some("exec-move".to_string()),
            ..Default::default()
        };
        library.save_metadata(&source_dir, &metadata).await.unwrap();
        library.index_model_dir(&source_dir).await.unwrap();

        // The mover maintains the index itself, so it must tell the watcher
        // about the moved model's metadata like every other owned move.
        let recorded = Arc::new(StdMutex::new(Vec::new()));
        library.set_metadata_write_notifier(Some(Arc::new({
            let recorded = recorded.clone();
            move |path| recorded.lock().unwrap().push(path)
        })));
        let report = library.execute_migration_with_checkpoint().await.unwrap();
        library.set_metadata_write_notifier(None);
        let moved_dir = library.build_model_path("llm", "unet", "exec-move");
        let recorded = recorded.lock().unwrap().clone();
        assert!(
            recorded.contains(&moved_dir.join(METADATA_FILENAME)),
            "the migrated model's metadata was not suppressed: {recorded:?}"
        );
        assert_eq!(report.planned_move_count, 1);
        assert_eq!(report.completed_move_count, 1);
        assert_eq!(report.error_count, 0);
        assert_eq!(report.reindexed_model_count, 1);
        assert_eq!(report.index_model_count, 1);
        assert!(report.referential_integrity_ok);
        assert!(report.referential_integrity_errors.is_empty());
        assert!(report.results.iter().any(|row| row.action == "moved"));
        assert!(report.machine_readable_report_path.is_some());
        assert!(report.human_readable_report_path.is_some());

        assert!(moved_dir.exists());
        assert!(moved_dir.join("model.safetensors").is_file());
        assert!(moved_dir.join("config.json").is_file());
        assert!(moved_dir.join("nested/assets/adapter.json").is_file());
        assert!(!source_dir.exists());
        let moved_record = library.index().get("llm/unet/exec-move").unwrap();
        assert_eq!(
            moved_record.map(|record| record.model_type).as_deref(),
            Some("diffusion")
        );
        let moved_metadata = library.load_metadata(&moved_dir).unwrap().unwrap();
        assert_eq!(
            moved_metadata.model_id.as_deref(),
            Some("llm/unet/exec-move")
        );
        assert_eq!(moved_metadata.model_type.as_deref(), Some("diffusion"));
        assert_eq!(moved_metadata.family.as_deref(), Some("unet"));
        assert!(library
            .index()
            .get("llm/llama/exec-move")
            .unwrap()
            .is_none());
        assert!(!temp_dir.path().join(MIGRATION_CHECKPOINT_FILENAME).exists());

        let json_report_path = PathBuf::from(report.machine_readable_report_path.unwrap());
        let markdown_report_path = PathBuf::from(report.human_readable_report_path.unwrap());
        assert!(json_report_path.exists());
        assert!(markdown_report_path.exists());
        let markdown = std::fs::read_to_string(markdown_report_path).unwrap();
        assert!(markdown.contains("Metadata v2 Migration Execution Report"));
        assert!(markdown.contains("Referential Integrity OK"));
        let index_path = temp_dir
            .path()
            .join(MIGRATION_REPORTS_DIR)
            .join(MIGRATION_REPORT_INDEX_FILENAME);
        assert!(index_path.exists());
        let index: MigrationReportIndex = atomic_read_json(&index_path).unwrap().unwrap();
        assert!(index
            .entries
            .iter()
            .any(|entry| entry.report_kind == "execution"));
    }

    #[tokio::test]
    async fn test_execute_migration_with_checkpoint_advances_update_feed_for_move() {
        let (temp_dir, library) = setup_library().await;
        install_test_mutation_authority(&temp_dir, &library);
        // Only a family change moves a model: the recorded architecture family
        // differs from the path family. The `llm` storage bucket is kept.
        let source_model_id = "llm/llama/feed-move";
        let target_model_id = "llm/unet/feed-move";
        let source_dir = library.build_model_path("llm", "llama", "feed-move");
        std::fs::create_dir_all(&source_dir).unwrap();
        write_min_safetensors(&source_dir.join("model.safetensors"));
        std::fs::write(
            source_dir.join("config.json"),
            r#"{"architectures":["UNet2DConditionModel"]}"#,
        )
        .unwrap();

        let metadata = ModelMetadata {
            model_id: Some(source_model_id.to_string()),
            family: Some("llama".to_string()),
            architecture_family: Some("unet".to_string()),
            model_type: Some("llm".to_string()),
            cleaned_name: Some("feed-move".to_string()),
            ..Default::default()
        };
        library.save_metadata(&source_dir, &metadata).await.unwrap();
        library.index_model_dir(&source_dir).await.unwrap();

        let baseline = library
            .list_model_library_updates_since(None, 100)
            .await
            .unwrap()
            .cursor;

        let report = library.execute_migration_with_checkpoint().await.unwrap();
        assert_eq!(report.completed_move_count, 1);
        assert_eq!(report.error_count, 0, "{:?}", report.results);

        let feed = library
            .list_model_library_updates_since(Some(&baseline), 100)
            .await
            .unwrap();
        assert_eq!(feed.events.len(), 2, "{:?}", feed.events);
        assert!(feed.events.iter().any(|event| {
            event.model_id == source_model_id
                && event.change_kind == ModelLibraryChangeKind::ModelRemoved
                && event.fact_family == ModelFactFamily::ModelRecord
                && event.refresh_scope == ModelLibraryRefreshScope::SummaryAndDetail
        }));
        assert!(feed.events.iter().any(|event| {
            event.model_id == target_model_id
                && event.change_kind == ModelLibraryChangeKind::ModelAdded
                && event.fact_family == ModelFactFamily::ModelRecord
                && event.refresh_scope == ModelLibraryRefreshScope::SummaryAndDetail
        }));
    }

    #[tokio::test]
    async fn test_execute_migration_with_checkpoint_resumes_existing_checkpoint() {
        let (temp_dir, library) = setup_library().await;
        install_test_mutation_authority(&temp_dir, &library);
        let source_dir = library.build_model_path("llm", "llama", "resume-move");
        std::fs::create_dir_all(&source_dir).unwrap();
        write_min_safetensors(&source_dir.join("model.safetensors"));
        std::fs::write(
            source_dir.join("config.json"),
            r#"{"architectures":["UNet2DConditionModel"]}"#,
        )
        .unwrap();

        let metadata = ModelMetadata {
            model_id: Some("llm/llama/resume-move".to_string()),
            family: Some("llama".to_string()),
            model_type: Some("llm".to_string()),
            cleaned_name: Some("resume-move".to_string()),
            ..Default::default()
        };
        library.save_metadata(&source_dir, &metadata).await.unwrap();
        library.index_model_dir(&source_dir).await.unwrap();

        let checkpoint_path = temp_dir.path().join(MIGRATION_CHECKPOINT_FILENAME);
        let checkpoint = MigrationCheckpointState {
            created_at: chrono::Utc::now().to_rfc3339(),
            updated_at: chrono::Utc::now().to_rfc3339(),
            pending_moves: vec![MigrationPlannedMove {
                model_id: "llm/llama/resume-move".to_string(),
                target_model_id: "diffusion/llama/resume-move".to_string(),
                current_path: source_dir.display().to_string(),
                target_path: library
                    .build_model_path("diffusion", "llama", "resume-move")
                    .display()
                    .to_string(),
                selected_artifact_id: Some("resume-move-artifact".to_string()),
                selected_artifact_files: vec!["model.safetensors".to_string()],
                action_kind: Some("move".to_string()),
                resolved_model_type: None,
            }],
            completed_results: vec![],
        };
        save_migration_checkpoint(&checkpoint_path, &checkpoint).unwrap();

        let report = library.execute_migration_with_checkpoint().await.unwrap();
        assert!(report.resumed_from_checkpoint);
        assert_eq!(report.planned_move_count, 1);
        assert_eq!(report.completed_move_count, 1);
        assert_eq!(report.error_count, 0);
        assert_eq!(report.reindexed_model_count, 1);
        assert_eq!(report.index_model_count, 1);
        assert!(report.referential_integrity_ok);
        assert!(report.referential_integrity_errors.is_empty());
        let target_dir = library.build_model_path("diffusion", "llama", "resume-move");
        let moved_metadata = library.load_metadata(&target_dir).unwrap().unwrap();
        assert_eq!(moved_metadata.architecture_family.as_deref(), Some("llama"));
        assert_eq!(
            moved_metadata.selected_artifact_id.as_deref(),
            Some("resume-move-artifact")
        );
        assert_eq!(
            moved_metadata.selected_artifact_files.as_deref(),
            Some(&["model.safetensors".to_string()][..])
        );
        assert!(report.machine_readable_report_path.is_some());
        assert!(report.human_readable_report_path.is_some());
        assert!(!checkpoint_path.exists());

        let index_path = temp_dir
            .path()
            .join(MIGRATION_REPORTS_DIR)
            .join(MIGRATION_REPORT_INDEX_FILENAME);
        assert!(index_path.exists());
        let index: MigrationReportIndex = atomic_read_json(&index_path).unwrap().unwrap();
        assert!(index
            .entries
            .iter()
            .any(|entry| entry.report_kind == "execution"));
    }

    #[tokio::test]
    async fn test_execute_migration_with_checkpoint_reports_post_validation_errors() {
        let (temp_dir, library) = setup_library().await;
        install_test_mutation_authority(&temp_dir, &library);
        let model_dir = library.build_model_path("llm", "llama", "validation-error");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("model.safetensors"));
        std::fs::write(
            model_dir.join("config.json"),
            r#"{"architectures":["LlamaForCausalLM"]}"#,
        )
        .unwrap();

        let metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some("llm/llama/validation-error".to_string()),
            family: Some("llama".to_string()),
            model_type: Some("llm".to_string()),
            cleaned_name: Some("validation-error".to_string()),
            task_type_primary: Some("text-generation".to_string()),
            input_modalities: Some(vec!["text".to_string()]),
            output_modalities: Some(vec!["text".to_string()]),
            task_classification_source: Some("task-signature-mapping".to_string()),
            task_classification_confidence: Some(1.0),
            model_type_resolution_source: Some("model-type-resolver-arch-rules".to_string()),
            model_type_resolution_confidence: Some(1.0),
            dependency_bindings: Some(vec![crate::models::DependencyBindingRef {
                binding_id: Some("binding-missing-profile".to_string()),
                profile_id: Some("missing-profile".to_string()),
                profile_version: Some(1),
                binding_kind: Some("required_core".to_string()),
                backend_key: Some("transformers".to_string()),
                platform_selector: None,
            }]),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let report = library.execute_migration_with_checkpoint().await.unwrap();
        assert!(!report.referential_integrity_ok);
        assert!(report
            .referential_integrity_errors
            .iter()
            .any(|error| error.contains("metadata validation failed")));
        assert!(report.error_count >= 1);
    }

    #[tokio::test]
    async fn test_generate_migration_dry_run_keeps_metadata_backed_reranker_with_marker_hint() {
        let (_, library) = setup_library().await;
        let model_dir = library.build_model_path("reranker", "qwen3", "qwen3-reranker-4b-gguf");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("qwen3-reranker-4b-q4.gguf"));
        std::fs::write(
            model_dir.join(".pumas_download"),
            serde_json::to_string_pretty(&serde_json::json!({
                "repo_id": "QuantFactory/Qwen3-Reranker-4B-GGUF",
                "model_type": "reranker"
            }))
            .unwrap(),
        )
        .unwrap();

        let metadata = ModelMetadata {
            model_id: Some("reranker/qwen3/qwen3-reranker-4b-gguf".to_string()),
            family: Some("qwen3".to_string()),
            model_type: Some("reranker".to_string()),
            cleaned_name: Some("qwen3-reranker-4b-gguf".to_string()),
            official_name: Some("Qwen3-Reranker-4B-GGUF".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let report = library.generate_migration_dry_run_report().unwrap();
        let row = report
            .items
            .iter()
            .find(|item| item.model_id == "reranker/qwen3/qwen3-reranker-4b-gguf")
            .unwrap();
        assert_eq!(row.action, "keep");
        assert_eq!(row.resolved_model_type.as_deref(), Some("reranker"));
        assert_eq!(
            row.resolver_source.as_deref(),
            Some("model-type-reranker-disambiguation-guard")
        );
    }

    #[tokio::test]
    async fn test_generate_migration_dry_run_reports_artifact_identity_target() {
        let (_, library) = setup_library().await;
        let model_dir = library.build_model_path("vlm", "qwen35", "legacy-qwen-artifact");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("Qwen3.6-27B-Q4_K_M.gguf"));

        let metadata = ModelMetadata {
            model_id: Some("vlm/qwen35/legacy-qwen-artifact".to_string()),
            family: Some("qwen35".to_string()),
            architecture_family: Some("qwen3_6".to_string()),
            model_type: Some("vlm".to_string()),
            cleaned_name: Some("legacy-qwen-artifact".to_string()),
            repo_id: Some("Owner/Qwen3.6-27B-GGUF".to_string()),
            selected_artifact_id: Some("owner--qwen3_6-27b-gguf__q4_k_m".to_string()),
            selected_artifact_files: Some(vec!["Qwen3.6-27B-Q4_K_M.gguf".to_string()]),
            selected_artifact_quant: Some("q4_k_m".to_string()),
            upstream_revision: Some("main".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let report = library.generate_migration_dry_run_report().unwrap();
        let row = report
            .items
            .iter()
            .find(|item| item.model_id == "vlm/qwen35/legacy-qwen-artifact")
            .unwrap();

        assert_eq!(row.action, "move");
        assert_eq!(row.action_kind.as_deref(), Some("move_directory"));
        assert_eq!(row.current_family.as_deref(), Some("qwen35"));
        assert_eq!(row.resolved_family.as_deref(), Some("qwen3_6"));
        assert_eq!(
            row.target_model_id.as_deref(),
            Some("vlm/qwen3_6/owner--qwen3_6-27b-gguf__q4_k_m")
        );
        assert_eq!(
            row.selected_artifact_id.as_deref(),
            Some("owner--qwen3_6-27b-gguf__q4_k_m")
        );
        assert!(row
            .findings
            .iter()
            .any(|finding| finding == "legacy_compact_family_token"));
    }

    #[tokio::test]
    async fn test_generate_migration_dry_run_prefers_versioned_repo_family_over_legacy_compact_metadata(
    ) {
        let (_, library) = setup_library().await;
        let model_dir = library.build_model_path("vlm", "arch35", "arch3_6-example-artifact-gguf");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("Arch3.6-Example-IQ4_XS.gguf"));

        let metadata = ModelMetadata {
            model_id: Some("vlm/arch35/arch3_6-example-artifact-gguf".to_string()),
            family: Some("arch35".to_string()),
            architecture_family: Some("arch35".to_string()),
            model_type: Some("vlm".to_string()),
            cleaned_name: Some("arch3_6-example-artifact-gguf".to_string()),
            repo_id: Some("ExampleOrg/Arch3.6-Example-Artifact-GGUF".to_string()),
            expected_files: Some(vec!["Arch3.6-Example-IQ4_XS.gguf".to_string()]),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let report = library.generate_migration_dry_run_report().unwrap();
        let row = report
            .items
            .iter()
            .find(|item| item.model_id == "vlm/arch35/arch3_6-example-artifact-gguf")
            .unwrap();

        assert_eq!(row.action, "move");
        assert_eq!(row.resolved_family.as_deref(), Some("arch3_6"));
        assert!(row
            .target_model_id
            .as_deref()
            .is_some_and(|model_id| model_id.contains("/arch3_6/")));
    }

    #[tokio::test]
    async fn test_generate_migration_dry_run_keeps_transformers_config_family_over_product_name() {
        let (_, library) = setup_library().await;
        let model_dir = library.build_model_path("llm", "publisher", "arch3_6-product-artifact");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(
            model_dir.join("config.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "model_type": "arch3_5",
                "architectures": ["Arch3_5ForConditionalGeneration"]
            }))
            .unwrap(),
        )
        .unwrap();
        write_min_safetensors(&model_dir.join("model.safetensors"));

        let artifact_id = "publisher--arch3_6-product-artifact__files_448f569c86c8";
        let metadata = ModelMetadata {
            model_id: Some("llm/publisher/arch3_6-product-artifact".to_string()),
            family: Some("publisher".to_string()),
            architecture_family: Some("arch3_5".to_string()),
            config_model_type: Some("arch3_5".to_string()),
            model_type: Some("llm".to_string()),
            cleaned_name: Some("arch3_6-product-artifact".to_string()),
            repo_id: Some("Publisher/Arch3.6-Product-Artifact".to_string()),
            selected_artifact_id: Some(artifact_id.to_string()),
            selected_artifact_files: Some(vec!["model.safetensors".to_string()]),
            expected_files: Some(vec!["model.safetensors".to_string()]),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let report = library.generate_migration_dry_run_report().unwrap();
        let row = report
            .items
            .iter()
            .find(|item| item.model_id == "llm/publisher/arch3_6-product-artifact")
            .unwrap();

        assert_eq!(row.action, "move");
        assert_eq!(row.resolved_family.as_deref(), Some("arch3_5"));
        assert!(row.target_model_id.as_deref().is_some_and(|model_id| {
            model_id.contains("/arch3_5/") && model_id.ends_with(artifact_id)
        }));
    }

    #[tokio::test]
    async fn test_generate_migration_dry_run_does_not_move_from_marker_only_config_family() {
        let (_, library) = setup_library().await;
        let model_dir = library.build_model_path("vision", "publisher", "arch3-product");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(
            model_dir.join(".pumas_download"),
            serde_json::to_string_pretty(&serde_json::json!({
                "family": "publisher",
                "model_type": "vision",
                "repo_id": "Publisher/Arch3-Product",
                "official_name": "Arch3-Product",
                "huggingface_evidence": {
                    "config_model_type": "arch3",
                    "architectures": ["Arch3ForVisionTask"],
                    "pipeline_tag": "image-classification",
                    "repo_id": "Publisher/Arch3-Product"
                }
            }))
            .unwrap(),
        )
        .unwrap();
        write_min_safetensors(&model_dir.join("model.safetensors"));

        let metadata = ModelMetadata {
            model_id: Some("vision/publisher/arch3-product".to_string()),
            family: Some("publisher".to_string()),
            model_type: Some("vision".to_string()),
            cleaned_name: Some("arch3-product".to_string()),
            official_name: Some("Arch3-Product".to_string()),
            repo_id: Some("Publisher/Arch3-Product".to_string()),
            expected_files: Some(vec!["model.safetensors".to_string()]),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let report = library.generate_migration_dry_run_report().unwrap();
        let row = report
            .items
            .iter()
            .find(|item| item.model_id == "vision/publisher/arch3-product")
            .unwrap();

        assert_eq!(row.action, "keep");
        assert_eq!(row.resolved_family.as_deref(), Some("publisher"));
        assert_eq!(
            row.target_model_id.as_deref(),
            Some("vision/publisher/arch3-product")
        );
    }

    #[tokio::test]
    async fn test_generate_migration_dry_run_ignores_versioned_product_name_as_family() {
        let (_, library) = setup_library().await;
        let model_dir = library.build_model_path("audio", "vendor", "product-suite-0_8");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("product_suite_v0_8.onnx"), b"onnx").unwrap();

        let metadata = ModelMetadata {
            model_id: Some("audio/vendor/product-suite-0_8".to_string()),
            family: Some("vendor".to_string()),
            model_type: Some("audio".to_string()),
            cleaned_name: Some("product-suite-0_8".to_string()),
            official_name: Some("product-suite-0.8".to_string()),
            repo_id: Some("Vendor/product-suite-0.8".to_string()),
            expected_files: Some(vec!["product_suite_v0_8.onnx".to_string()]),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let report = library.generate_migration_dry_run_report().unwrap();
        let row = report
            .items
            .iter()
            .find(|item| item.model_id == "audio/vendor/product-suite-0_8")
            .unwrap();

        assert_eq!(row.action, "keep");
        assert_eq!(row.resolved_family.as_deref(), Some("vendor"));
    }

    #[tokio::test]
    async fn test_generate_migration_dry_run_ignores_quant_token_as_family() {
        let (_, library) = setup_library().await;
        let model_dir = library.build_model_path("reranker", "arch3", "ranker-arch3-artifact");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("Ranker-Arch3.Q4_0.gguf"));

        let metadata = ModelMetadata {
            model_id: Some("reranker/arch3/ranker-arch3-artifact".to_string()),
            family: Some("arch3".to_string()),
            model_type: Some("reranker".to_string()),
            cleaned_name: Some("ranker-arch3-artifact".to_string()),
            official_name: Some("Ranker-Arch3-GGUF".to_string()),
            repo_id: Some("QuantFactory/Ranker-Arch3-GGUF".to_string()),
            expected_files: Some(vec!["Ranker-Arch3.Q4_0.gguf".to_string()]),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let report = library.generate_migration_dry_run_report().unwrap();
        let row = report
            .items
            .iter()
            .find(|item| item.model_id == "reranker/arch3/ranker-arch3-artifact")
            .unwrap();

        assert_eq!(row.action, "keep");
        assert_eq!(row.resolved_family.as_deref(), Some("arch3"));
    }

    #[tokio::test]
    async fn test_generate_migration_dry_run_preserves_compact_family_suffix() {
        let (_, library) = setup_library().await;
        let model_dir = library.build_model_path("vlm", "arch35moe", "arch3_6-example-gguf");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("Arch3.6-Example-Q4_K_M.gguf"));

        let metadata = ModelMetadata {
            model_id: Some("vlm/arch35moe/arch3_6-example-gguf".to_string()),
            family: Some("arch35moe".to_string()),
            model_type: Some("vlm".to_string()),
            cleaned_name: Some("arch3_6-example-gguf".to_string()),
            official_name: Some("Arch3.6-Example-GGUF".to_string()),
            repo_id: Some("Owner/Arch3.6-Example-GGUF".to_string()),
            expected_files: Some(vec!["Arch3.6-Example-Q4_K_M.gguf".to_string()]),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let report = library.generate_migration_dry_run_report().unwrap();
        let row = report
            .items
            .iter()
            .find(|item| item.model_id == "vlm/arch35moe/arch3_6-example-gguf")
            .unwrap();

        assert_eq!(row.action, "move");
        assert_eq!(row.resolved_family.as_deref(), Some("arch3_6_moe"));
        assert!(row
            .target_model_id
            .as_deref()
            .is_some_and(|model_id| model_id.contains("/arch3_6_moe/")));
    }

    #[tokio::test]
    async fn test_generate_migration_dry_run_uses_transformers_config_model_type_for_moe_family() {
        let (_, library) = setup_library().await;
        let model_dir = library.build_model_path("vlm", "arch35moe", "arch3_5-example-gguf");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(
            model_dir.join("config.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "model_type": "arch3_5_moe",
                "architectures": ["Arch3_5MoeForConditionalGeneration"]
            }))
            .unwrap(),
        )
        .unwrap();
        write_min_safetensors(&model_dir.join("Arch3.5-Example-UD-IQ4_XS.gguf"));

        let metadata = ModelMetadata {
            model_id: Some("vlm/arch35moe/arch3_5-example-gguf".to_string()),
            family: Some("arch35moe".to_string()),
            config_model_type: Some("arch3_5_moe".to_string()),
            model_type: Some("vlm".to_string()),
            cleaned_name: Some("arch3_5-example-gguf".to_string()),
            official_name: Some("Arch3.5-Example-GGUF".to_string()),
            repo_id: Some("Owner/Arch3.5-Example-GGUF".to_string()),
            expected_files: Some(vec!["Arch3.5-Example-UD-IQ4_XS.gguf".to_string()]),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let report = library.generate_migration_dry_run_report().unwrap();
        let row = report
            .items
            .iter()
            .find(|item| item.model_id == "vlm/arch35moe/arch3_5-example-gguf")
            .unwrap();

        assert_eq!(row.action, "move");
        assert_eq!(row.resolved_family.as_deref(), Some("arch3_5_moe"));
        assert!(row
            .target_model_id
            .as_deref()
            .is_some_and(|model_id| model_id.contains("/arch3_5_moe/")));
    }

    #[tokio::test]
    async fn test_generate_migration_dry_run_reports_mixed_artifact_directory() {
        let (_, library) = setup_library().await;
        let model_dir =
            library.build_artifact_model_path("vlm", "qwen3_6", "owner--qwen3_6-27b-gguf__q5_k_m");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("Qwen3.6-27B-Q5_K_M.gguf"));
        std::fs::write(model_dir.join("Qwen3.6-27B-Q4_K_M.gguf.part"), b"partial").unwrap();

        let metadata = ModelMetadata {
            model_id: Some("vlm/qwen3_6/owner--qwen3_6-27b-gguf__q5_k_m".to_string()),
            family: Some("qwen3_6".to_string()),
            architecture_family: Some("qwen3_6".to_string()),
            model_type: Some("vlm".to_string()),
            cleaned_name: Some("owner--qwen3_6-27b-gguf__q5_k_m".to_string()),
            repo_id: Some("Owner/Qwen3.6-27B-GGUF".to_string()),
            selected_artifact_id: Some("owner--qwen3_6-27b-gguf__q5_k_m".to_string()),
            selected_artifact_files: Some(vec!["Qwen3.6-27B-Q5_K_M.gguf".to_string()]),
            expected_files: Some(vec!["Qwen3.6-27B-Q5_K_M.gguf".to_string()]),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let report = library.generate_migration_dry_run_report().unwrap();
        let row = report
            .items
            .iter()
            .find(|item| item.model_id == "vlm/qwen3_6/owner--qwen3_6-27b-gguf__q5_k_m")
            .unwrap();

        assert_eq!(row.action, "split_artifact_directory");
        assert_eq!(row.action_kind.as_deref(), Some("split_artifact_directory"));
        assert_eq!(
            row.block_reason.as_deref(),
            Some("directory_contains_multiple_artifacts")
        );
        assert!(row
            .findings
            .iter()
            .any(|finding| finding == "mixed_gguf_artifact_files"));
        assert!(row
            .findings
            .iter()
            .any(|finding| finding == "partial_file_outside_expected_artifact"));
    }

    #[tokio::test]
    async fn test_execute_migration_with_checkpoint_skips_partial_split_directories() {
        let (temp_dir, library) = setup_library().await;
        install_test_mutation_authority(&temp_dir, &library);
        let model_dir =
            library.build_artifact_model_path("vlm", "qwen3_6", "owner--qwen3_6-27b-gguf__q5_k_m");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("Qwen3.6-27B-Q5_K_M.gguf"));
        std::fs::write(model_dir.join("Qwen3.6-27B-Q4_K_M.gguf.part"), b"partial").unwrap();

        let metadata = ModelMetadata {
            model_id: Some("vlm/qwen3_6/owner--qwen3_6-27b-gguf__q5_k_m".to_string()),
            family: Some("qwen3_6".to_string()),
            architecture_family: Some("qwen3_6".to_string()),
            model_type: Some("vlm".to_string()),
            cleaned_name: Some("owner--qwen3_6-27b-gguf__q5_k_m".to_string()),
            repo_id: Some("Owner/Qwen3.6-27B-GGUF".to_string()),
            selected_artifact_id: Some("owner--qwen3_6-27b-gguf__q5_k_m".to_string()),
            selected_artifact_files: Some(vec!["Qwen3.6-27B-Q5_K_M.gguf".to_string()]),
            expected_files: Some(vec!["Qwen3.6-27B-Q5_K_M.gguf".to_string()]),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let report = library.execute_migration_with_checkpoint().await.unwrap();
        assert_eq!(report.planned_move_count, 1);
        assert_eq!(report.completed_move_count, 0);
        assert_eq!(report.skipped_move_count, 1);
        assert!(report.error_count >= 1);
        assert!(!report.referential_integrity_ok);
        assert!(report
            .results
            .iter()
            .any(|row| row.action == "skipped_split_directory"));
        assert!(report
            .referential_integrity_errors
            .iter()
            .any(|error| error.contains("mixed_gguf_artifact_files")));
        assert!(model_dir.exists());
        assert!(model_dir.join("Qwen3.6-27B-Q5_K_M.gguf").exists());
        assert!(model_dir.join("Qwen3.6-27B-Q4_K_M.gguf.part").exists());
        assert!(library
            .index()
            .get("vlm/qwen3_6/owner--qwen3_6-27b-gguf__q5_k_m")
            .unwrap()
            .is_some());
    }

    #[tokio::test]
    async fn test_execute_migration_with_checkpoint_splits_complete_artifact_directory() {
        let (temp_dir, library) = setup_library().await;
        install_test_mutation_authority(&temp_dir, &library);
        let source_dir = library.build_model_path("vlm", "qwen35", "legacy-mixed-repo");
        std::fs::create_dir_all(&source_dir).unwrap();
        write_min_safetensors(&source_dir.join("Qwen3.6-27B-Q5_K_M.gguf"));
        write_min_safetensors(&source_dir.join("Qwen3.6-27B-Q4_K_M.gguf"));

        let metadata = ModelMetadata {
            model_id: Some("vlm/qwen35/legacy-mixed-repo".to_string()),
            family: Some("qwen35".to_string()),
            architecture_family: Some("qwen3_6".to_string()),
            model_type: Some("vlm".to_string()),
            cleaned_name: Some("legacy-mixed-repo".to_string()),
            repo_id: Some("Owner/Qwen3.6-27B-GGUF".to_string()),
            selected_artifact_id: Some("owner--qwen3_6-27b-gguf__q5_k_m".to_string()),
            selected_artifact_files: Some(vec!["Qwen3.6-27B-Q5_K_M.gguf".to_string()]),
            expected_files: Some(vec!["Qwen3.6-27B-Q5_K_M.gguf".to_string()]),
            ..Default::default()
        };
        library.save_metadata(&source_dir, &metadata).await.unwrap();
        library.index_model_dir(&source_dir).await.unwrap();

        let report = library.execute_migration_with_checkpoint().await.unwrap();
        assert_eq!(report.planned_move_count, 1);
        assert_eq!(report.completed_move_count, 0);
        assert_eq!(report.skipped_move_count, 1);
        assert!(report
            .results
            .iter()
            .any(|row| row.action == "skipped_split_directory"));

        let target_dir =
            library.build_artifact_model_path("vlm", "qwen3_6", "owner--qwen3_6-27b-gguf__q5_k_m");
        assert!(!target_dir.exists());
        assert!(source_dir.join(METADATA_FILENAME).exists());
        assert!(source_dir.join("Qwen3.6-27B-Q5_K_M.gguf").is_file());
        assert!(source_dir.join("Qwen3.6-27B-Q4_K_M.gguf").is_file());
        assert!(library
            .index()
            .get("vlm/qwen35/legacy-mixed-repo")
            .unwrap()
            .is_some());
        assert!(library
            .index()
            .get("vlm/qwen3_6/owner--qwen3_6-27b-gguf__q5_k_m")
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn test_execute_migration_with_checkpoint_advances_update_feed_for_split() {
        let (temp_dir, library) = setup_library().await;
        install_test_mutation_authority(&temp_dir, &library);
        let source_model_id = "vlm/qwen35/feed-split";
        let target_model_id = "vlm/qwen3_6/owner--qwen3_6-27b-gguf__q5_k_m";
        let source_dir = library.build_model_path("vlm", "qwen35", "feed-split");
        std::fs::create_dir_all(&source_dir).unwrap();
        write_min_safetensors(&source_dir.join("Qwen3.6-27B-Q5_K_M.gguf"));
        write_min_safetensors(&source_dir.join("Qwen3.6-27B-Q4_K_M.gguf"));

        let metadata = ModelMetadata {
            model_id: Some(source_model_id.to_string()),
            family: Some("qwen35".to_string()),
            architecture_family: Some("qwen3_6".to_string()),
            model_type: Some("vlm".to_string()),
            cleaned_name: Some("feed-split".to_string()),
            repo_id: Some("Owner/Qwen3.6-27B-GGUF".to_string()),
            selected_artifact_id: Some("owner--qwen3_6-27b-gguf__q5_k_m".to_string()),
            selected_artifact_files: Some(vec!["Qwen3.6-27B-Q5_K_M.gguf".to_string()]),
            expected_files: Some(vec!["Qwen3.6-27B-Q5_K_M.gguf".to_string()]),
            ..Default::default()
        };
        library.save_metadata(&source_dir, &metadata).await.unwrap();
        library.index_model_dir(&source_dir).await.unwrap();

        let baseline = library
            .list_model_library_updates_since(None, 100)
            .await
            .unwrap()
            .cursor;

        let report = library.execute_migration_with_checkpoint().await.unwrap();
        assert_eq!(report.completed_move_count, 0);
        assert_eq!(report.skipped_move_count, 1);

        let feed = library
            .list_model_library_updates_since(Some(&baseline), 100)
            .await
            .unwrap();
        assert!(feed.events.is_empty(), "{:?}", feed.events);
        assert_eq!(feed.cursor, baseline);
        assert!(source_dir.exists());
        assert!(!library.library_root().join(target_model_id).exists());
    }

    #[tokio::test]
    async fn test_execute_migration_with_checkpoint_no_op_does_not_emit_update_events() {
        let (temp_dir, library) = setup_library().await;
        install_test_mutation_authority(&temp_dir, &library);
        let model_dir = library.build_model_path("llm", "llama", "feed-no-op");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("model.safetensors"));
        std::fs::write(
            model_dir.join("config.json"),
            r#"{"architectures":["LlamaForCausalLM"]}"#,
        )
        .unwrap();

        let metadata = ModelMetadata {
            model_id: Some("llm/llama/feed-no-op".to_string()),
            family: Some("llama".to_string()),
            model_type: Some("llm".to_string()),
            cleaned_name: Some("feed-no-op".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let baseline = library
            .list_model_library_updates_since(None, 100)
            .await
            .unwrap()
            .cursor;

        let report = library.execute_migration_with_checkpoint().await.unwrap();
        assert_eq!(report.planned_move_count, 0);
        assert_eq!(report.completed_move_count, 0);
        assert_eq!(report.error_count, 0, "{:?}", report.results);

        let feed = library
            .list_model_library_updates_since(Some(&baseline), 100)
            .await
            .unwrap();
        assert!(feed.events.is_empty(), "{:?}", feed.events);
        assert_eq!(feed.cursor, baseline);
    }

    #[tokio::test]
    async fn test_execute_migration_with_checkpoint_resumes_split_directory() {
        let (temp_dir, library) = setup_library().await;
        install_test_mutation_authority(&temp_dir, &library);
        let source_dir = library.build_model_path("vlm", "qwen35", "resume-split");
        std::fs::create_dir_all(&source_dir).unwrap();
        write_min_safetensors(&source_dir.join("Qwen3.6-27B-Q5_K_M.gguf"));
        write_min_safetensors(&source_dir.join("Qwen3.6-27B-Q4_K_M.gguf"));

        let metadata = ModelMetadata {
            model_id: Some("vlm/qwen35/resume-split".to_string()),
            family: Some("qwen35".to_string()),
            architecture_family: Some("qwen3_6".to_string()),
            model_type: Some("vlm".to_string()),
            cleaned_name: Some("resume-split".to_string()),
            repo_id: Some("Owner/Qwen3.6-27B-GGUF".to_string()),
            selected_artifact_id: Some("owner--qwen3_6-27b-gguf__q5_k_m".to_string()),
            selected_artifact_files: Some(vec!["Qwen3.6-27B-Q5_K_M.gguf".to_string()]),
            expected_files: Some(vec!["Qwen3.6-27B-Q5_K_M.gguf".to_string()]),
            ..Default::default()
        };
        library.save_metadata(&source_dir, &metadata).await.unwrap();
        library.index_model_dir(&source_dir).await.unwrap();

        let target_dir =
            library.build_artifact_model_path("vlm", "qwen3_6", "owner--qwen3_6-27b-gguf__q5_k_m");
        let checkpoint_path = temp_dir.path().join(MIGRATION_CHECKPOINT_FILENAME);
        let checkpoint = MigrationCheckpointState {
            created_at: chrono::Utc::now().to_rfc3339(),
            updated_at: chrono::Utc::now().to_rfc3339(),
            pending_moves: vec![MigrationPlannedMove {
                model_id: "vlm/qwen35/resume-split".to_string(),
                target_model_id: "vlm/qwen3_6/owner--qwen3_6-27b-gguf__q5_k_m".to_string(),
                current_path: source_dir.display().to_string(),
                target_path: target_dir.display().to_string(),
                selected_artifact_id: Some("owner--qwen3_6-27b-gguf__q5_k_m".to_string()),
                selected_artifact_files: vec!["Qwen3.6-27B-Q5_K_M.gguf".to_string()],
                action_kind: Some("split_artifact_directory".to_string()),
                resolved_model_type: None,
            }],
            completed_results: vec![],
        };
        save_migration_checkpoint(&checkpoint_path, &checkpoint).unwrap();

        let report = library.execute_migration_with_checkpoint().await.unwrap();
        assert!(report.resumed_from_checkpoint);
        assert_eq!(report.planned_move_count, 1);
        assert_eq!(report.completed_move_count, 0);
        assert_eq!(report.skipped_move_count, 1);
        assert!(!checkpoint_path.exists());
        assert!(!target_dir.exists());
        assert!(source_dir.join("Qwen3.6-27B-Q5_K_M.gguf").is_file());
        assert!(source_dir.join("Qwen3.6-27B-Q4_K_M.gguf").is_file());
        assert!(source_dir.join(METADATA_FILENAME).exists());
    }

    #[tokio::test]
    async fn test_generate_migration_dry_run_keeps_metadata_backed_image_turbo_diffusion() {
        let (_, library) = setup_library().await;
        let model_dir =
            library.build_model_path("diffusion", "nunchaku-ai", "nunchaku-z-image-turbo");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("svdq-int4_r256-z-image-turbo.safetensors"));

        let metadata = ModelMetadata {
            model_id: Some("diffusion/nunchaku-ai/nunchaku-z-image-turbo".to_string()),
            family: Some("nunchaku-ai".to_string()),
            model_type: Some("diffusion".to_string()),
            cleaned_name: Some("nunchaku-z-image-turbo".to_string()),
            official_name: Some("nunchaku-z-image-turbo".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let report = library.generate_migration_dry_run_report().unwrap();
        let row = report
            .items
            .iter()
            .find(|item| item.model_id == "diffusion/nunchaku-ai/nunchaku-z-image-turbo")
            .unwrap();
        assert_eq!(row.action, "keep");
        assert_eq!(row.resolved_model_type.as_deref(), Some("diffusion"));
        assert_eq!(
            row.resolver_source.as_deref(),
            Some("model-type-name-tokens")
        );
    }

    #[tokio::test]
    async fn test_generate_migration_dry_run_uses_sqlite_row_for_partial_download() {
        let (_, library) = setup_library().await;
        let partial_dir = library.build_model_path("llm", "forturne", "qwen3-reranker-4b-nvfp4");
        std::fs::create_dir_all(&partial_dir).unwrap();
        std::fs::write(
            partial_dir.join("config.json"),
            r#"{"architectures":["Qwen3ForRewardModel"],"model_type":"qwen3"}"#,
        )
        .unwrap();
        std::fs::write(partial_dir.join("model.safetensors.part"), b"partial").unwrap();
        std::fs::write(
            partial_dir.join(".pumas_download"),
            r#"{"repo_id":"Forturne/Qwen3-Reranker-4B-NVFP4"}"#,
        )
        .unwrap();

        // Only a family change moves a model: the row's architecture family
        // differs from the path family, so the partial download needs a move.
        let partial_metadata = ModelMetadata {
            model_id: Some("llm/forturne/qwen3-reranker-4b-nvfp4".to_string()),
            family: Some("forturne".to_string()),
            architecture_family: Some("qwen3".to_string()),
            model_type: Some("reranker".to_string()),
            cleaned_name: Some("qwen3-reranker-4b-nvfp4".to_string()),
            official_name: Some("Qwen3-Reranker-4B-NVFP4".to_string()),
            match_source: Some("download_partial".to_string()),
            pipeline_tag: Some("text-generation".to_string()),
            ..Default::default()
        };
        library
            .upsert_index_from_metadata(&partial_dir, &partial_metadata)
            .unwrap();

        let report = library.generate_migration_dry_run_report().unwrap();
        let row = report
            .items
            .iter()
            .find(|item| item.model_id == "llm/forturne/qwen3-reranker-4b-nvfp4")
            .unwrap();
        assert_eq!(row.action, "blocked_partial_download");
        assert_eq!(
            row.target_model_id.as_deref(),
            Some("llm/qwen3/qwen3-reranker-4b-nvfp4")
        );
        assert_eq!(row.current_model_type.as_deref(), Some("reranker"));
        assert_eq!(row.resolved_model_type.as_deref(), Some("reranker"));
        assert!(row
            .findings
            .iter()
            .any(|finding| finding == "partial_download_blocked_migration_move"));
    }

    #[tokio::test]
    async fn test_execute_migration_with_checkpoint_reports_skipped_partial_downloads() {
        let (temp_dir, library) = setup_library().await;
        install_test_mutation_authority(&temp_dir, &library);
        let partial_dir = library.build_model_path("llm", "forturne", "qwen3-reranker-4b-nvfp4");
        std::fs::create_dir_all(&partial_dir).unwrap();
        std::fs::write(
            partial_dir.join("config.json"),
            r#"{"architectures":["Qwen3ForRewardModel"],"model_type":"qwen3"}"#,
        )
        .unwrap();
        std::fs::write(partial_dir.join("model.safetensors.part"), b"partial").unwrap();

        // Only a family change moves a model: the row's architecture family
        // differs from the path family, so the partial download needs a move.
        let partial_metadata = ModelMetadata {
            model_id: Some("llm/forturne/qwen3-reranker-4b-nvfp4".to_string()),
            family: Some("forturne".to_string()),
            architecture_family: Some("qwen3".to_string()),
            model_type: Some("reranker".to_string()),
            cleaned_name: Some("qwen3-reranker-4b-nvfp4".to_string()),
            official_name: Some("Qwen3-Reranker-4B-NVFP4".to_string()),
            match_source: Some("download_partial".to_string()),
            pipeline_tag: Some("text-generation".to_string()),
            ..Default::default()
        };
        library
            .upsert_index_from_metadata(&partial_dir, &partial_metadata)
            .unwrap();

        let report = library.execute_migration_with_checkpoint().await.unwrap();
        assert_eq!(report.planned_move_count, 1);
        assert_eq!(report.completed_move_count, 0);
        assert_eq!(report.skipped_move_count, 1);
        assert_eq!(report.error_count, 0);
        assert!(report
            .results
            .iter()
            .any(|row| row.action == "skipped_partial_download"));
    }

    #[tokio::test]
    async fn test_validate_post_migration_integrity_ignores_partial_download_rows() {
        let (_, library) = setup_library().await;
        let model_dir = library.build_model_path("llm", "test", "full-model");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("model.safetensors"));

        let metadata = ModelMetadata {
            model_id: Some("llm/test/full-model".to_string()),
            family: Some("test".to_string()),
            model_type: Some("llm".to_string()),
            cleaned_name: Some("full-model".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let partial_dir = library.build_model_path("llm", "qwen35", "partial-model");
        std::fs::create_dir_all(&partial_dir).unwrap();
        std::fs::write(partial_dir.join("weights.gguf.part"), b"partial").unwrap();
        let partial_metadata = ModelMetadata {
            model_id: Some("llm/qwen35/partial-model".to_string()),
            family: Some("qwen35".to_string()),
            model_type: Some("llm".to_string()),
            cleaned_name: Some("partial-model".to_string()),
            match_source: Some("download_partial".to_string()),
            expected_files: Some(vec!["weights.gguf".to_string()]),
            ..Default::default()
        };
        library
            .save_metadata(&partial_dir, &partial_metadata)
            .await
            .unwrap();
        library
            .upsert_index_from_metadata(&partial_dir, &partial_metadata)
            .unwrap();

        let integrity = library.validate_post_migration_integrity().unwrap();
        assert_eq!(integrity.metadata_dir_count, 2);
        assert_eq!(integrity.index_model_count, 2);
        assert_eq!(integrity.index_metadata_model_count, 2);
        assert_eq!(integrity.index_partial_download_count, 1);
        assert_eq!(integrity.index_stale_model_count, 0);
        assert!(!integrity
            .errors
            .iter()
            .any(|error| error.contains("metadata mismatch")));
        assert!(!integrity
            .errors
            .iter()
            .any(|error| error.contains("expected_artifact_file_missing")));
        assert!(!integrity
            .errors
            .iter()
            .any(|error| error.contains("stale compact family path detected")));
    }

    #[tokio::test]
    async fn test_validate_post_migration_integrity_ignores_expected_files_for_incomplete_artifacts(
    ) {
        let (_, library) = setup_library().await;
        let model_dir = library.build_model_path("audio", "openmoss-team", "partial-sharded");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("model-00001-of-00004.safetensors"));
        std::fs::write(
            model_dir.join("model-00002-of-00004.safetensors.part"),
            b"partial",
        )
        .unwrap();

        let metadata = ModelMetadata {
            model_id: Some("audio/openmoss-team/partial-sharded".to_string()),
            family: Some("openmoss-team".to_string()),
            model_type: Some("audio".to_string()),
            cleaned_name: Some("partial-sharded".to_string()),
            match_source: Some("hf".to_string()),
            expected_files: Some(vec![
                "model-00001-of-00004.safetensors".to_string(),
                "model-00002-of-00004.safetensors".to_string(),
                "model-00003-of-00004.safetensors".to_string(),
                "model-00004-of-00004.safetensors".to_string(),
            ]),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let integrity = library.validate_post_migration_integrity().unwrap();
        assert_eq!(integrity.index_partial_download_count, 1);
        assert!(integrity.errors.is_empty(), "{:?}", integrity.errors);
    }

    #[tokio::test]
    async fn test_validate_post_migration_integrity_flags_stale_index_rows() {
        let (_, library) = setup_library().await;
        let model_dir = library.build_model_path("llm", "test", "good-model");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("model.safetensors"));

        let metadata = ModelMetadata {
            model_id: Some("llm/test/good-model".to_string()),
            family: Some("test".to_string()),
            model_type: Some("llm".to_string()),
            cleaned_name: Some("good-model".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let stale_dir = library.build_model_path("llm", "test", "stale-row");
        std::fs::create_dir_all(&stale_dir).unwrap();
        let stale_metadata = ModelMetadata {
            model_id: Some("llm/test/stale-row".to_string()),
            family: Some("test".to_string()),
            model_type: Some("llm".to_string()),
            cleaned_name: Some("stale-row".to_string()),
            match_source: Some("download".to_string()),
            ..Default::default()
        };
        library
            .upsert_index_from_metadata(&stale_dir, &stale_metadata)
            .unwrap();

        let integrity = library.validate_post_migration_integrity().unwrap();
        assert_eq!(integrity.metadata_dir_count, 1);
        assert_eq!(integrity.index_model_count, 2);
        assert_eq!(integrity.index_metadata_model_count, 1);
        assert_eq!(integrity.index_partial_download_count, 0);
        assert_eq!(integrity.index_stale_model_count, 1);
        assert!(integrity
            .errors
            .iter()
            .any(|error| error.contains("stale index rows detected")));
    }

    #[tokio::test]
    async fn test_validate_post_migration_integrity_flags_mixed_artifact_directories() {
        let (_, library) = setup_library().await;
        let model_dir = library.build_model_path("vlm", "qwen3_6", "mixed-integrity");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("Qwen3.6-27B-Q5_K_M.gguf"));
        write_min_safetensors(&model_dir.join("Qwen3.6-27B-Q4_K_M.gguf"));

        let metadata = ModelMetadata {
            model_id: Some("vlm/qwen3_6/mixed-integrity".to_string()),
            family: Some("qwen3_6".to_string()),
            architecture_family: Some("qwen3_6".to_string()),
            model_type: Some("vlm".to_string()),
            cleaned_name: Some("mixed-integrity".to_string()),
            selected_artifact_id: Some("owner--qwen3_6-27b-gguf__q5_k_m".to_string()),
            selected_artifact_files: Some(vec!["Qwen3.6-27B-Q5_K_M.gguf".to_string()]),
            expected_files: Some(vec!["Qwen3.6-27B-Q5_K_M.gguf".to_string()]),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let integrity = library.validate_post_migration_integrity().unwrap();
        assert!(integrity.errors.iter().any(|error| {
            error.contains("artifact directory validation failed")
                && error.contains("mixed_gguf_artifact_files")
        }));
    }

    #[tokio::test]
    async fn test_validate_post_migration_integrity_allows_full_repo_gguf_sets() {
        let (_, library) = setup_library().await;
        let model_dir = library.build_model_path("reranker", "qwen3", "full-repo-gguf-set");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("Qwen3-Reranker-4B.Q4_K_M.gguf"));
        write_min_safetensors(&model_dir.join("Qwen3-Reranker-4B.Q5_K_M.gguf"));

        let metadata = ModelMetadata {
            model_id: Some("reranker/qwen3/full-repo-gguf-set".to_string()),
            family: Some("qwen3".to_string()),
            model_type: Some("reranker".to_string()),
            cleaned_name: Some("full-repo-gguf-set".to_string()),
            expected_files: Some(vec![
                "Qwen3-Reranker-4B.Q4_K_M.gguf".to_string(),
                "Qwen3-Reranker-4B.Q5_K_M.gguf".to_string(),
            ]),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let integrity = library.validate_post_migration_integrity().unwrap();
        assert!(!integrity
            .errors
            .iter()
            .any(|error| error.contains("mixed_gguf_artifact_files")));
    }

    #[tokio::test]
    async fn test_validate_post_migration_integrity_flags_identity_layout_drift() {
        let (_, library) = setup_library().await;

        let legacy_dir = library.build_model_path("vlm", "qwen35", "legacy-layout");
        std::fs::create_dir_all(&legacy_dir).unwrap();
        write_min_safetensors(&legacy_dir.join("Qwen3.5-7B-Q4_K_M.gguf"));
        let legacy_metadata = ModelMetadata {
            model_id: Some("vlm/qwen35/legacy-layout".to_string()),
            family: Some("qwen35".to_string()),
            architecture_family: Some("qwen3_5".to_string()),
            model_type: Some("vlm".to_string()),
            cleaned_name: Some("legacy-layout".to_string()),
            selected_artifact_id: Some("owner--qwen3_5-7b-gguf__q4_k_m".to_string()),
            selected_artifact_files: Some(vec!["Qwen3.5-7B-Q4_K_M.gguf".to_string()]),
            expected_files: Some(vec!["Qwen3.5-7B-Q4_K_M.gguf".to_string()]),
            ..Default::default()
        };
        library
            .save_metadata(&legacy_dir, &legacy_metadata)
            .await
            .unwrap();
        library.index_model_dir(&legacy_dir).await.unwrap();

        let duplicate_dir = library.build_model_path("vlm", "qwen3_5", "duplicate-artifact");
        std::fs::create_dir_all(&duplicate_dir).unwrap();
        let duplicate_metadata = ModelMetadata {
            model_id: Some("vlm/qwen3_5/duplicate-artifact".to_string()),
            family: Some("qwen3_5".to_string()),
            architecture_family: Some("qwen3_5".to_string()),
            model_type: Some("vlm".to_string()),
            cleaned_name: Some("duplicate-artifact".to_string()),
            selected_artifact_id: Some("owner--qwen3_5-7b-gguf__q4_k_m".to_string()),
            selected_artifact_files: Some(vec!["Qwen3.5-7B-Q4_K_M.gguf".to_string()]),
            expected_files: Some(vec!["Qwen3.5-7B-Q4_K_M.gguf".to_string()]),
            ..Default::default()
        };
        library
            .save_metadata(&duplicate_dir, &duplicate_metadata)
            .await
            .unwrap();
        library.index_model_dir(&duplicate_dir).await.unwrap();

        let integrity = library.validate_post_migration_integrity().unwrap();
        assert!(integrity
            .errors
            .iter()
            .any(|error| error.contains("duplicate selected artifact id detected")));
        assert!(integrity
            .errors
            .iter()
            .any(|error| error.contains("expected_artifact_file_missing")));
        assert!(integrity
            .errors
            .iter()
            .any(|error| error.contains("stale compact family path detected")));
    }

    #[tokio::test]
    async fn test_list_and_search_project_active_dependency_bindings_from_sqlite() {
        let (_temp_dir, library) = setup_library().await;
        let model_id = "llm/llama/projection-check";
        let model_dir = library.build_model_path("llm", "llama", "projection-check");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("model.safetensors"));

        let metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some(model_id.to_string()),
            model_type: Some("llm".to_string()),
            family: Some("llama".to_string()),
            cleaned_name: Some("projection-check".to_string()),
            official_name: Some("Projection Check".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let now = chrono::Utc::now().to_rfc3339();
        library
            .index()
            .upsert_dependency_profile(&crate::index::DependencyProfileRecord {
                profile_id: "projection-profile".to_string(),
                profile_version: 1,
                profile_hash: Some("projection-hash".to_string()),
                environment_kind: "python-venv".to_string(),
                spec_json: serde_json::json!({
                    "python_packages": [
                        {"name": "torch", "version": "==2.5.1"}
                    ]
                })
                .to_string(),
                created_at: now.clone(),
            })
            .unwrap();
        library
            .index()
            .upsert_model_dependency_binding(&crate::index::ModelDependencyBindingRecord {
                binding_id: "projection-binding".to_string(),
                model_id: model_id.to_string(),
                profile_id: "projection-profile".to_string(),
                profile_version: 1,
                binding_kind: "required_core".to_string(),
                backend_key: Some("pytorch".to_string()),
                platform_selector: Some("linux-x86_64".to_string()),
                status: "active".to_string(),
                priority: 100,
                attached_by: Some("test".to_string()),
                attached_at: now,
                profile_hash: None,
                environment_kind: None,
                spec_json: None,
            })
            .unwrap();

        let listed = library.list_models().await.unwrap();
        let listed_model = listed.iter().find(|model| model.id == model_id).unwrap();
        let listed_bindings = listed_model
            .metadata
            .get("dependency_bindings")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        assert_eq!(listed_bindings.len(), 1);
        assert_eq!(
            listed_model
                .metadata
                .get("recommended_backend")
                .and_then(Value::as_str),
            Some("pytorch")
        );
        assert_eq!(
            listed_bindings[0]
                .get("binding_id")
                .and_then(Value::as_str)
                .unwrap_or(""),
            "projection-binding"
        );

        let searched = library.search_models("projection", 10, 0).await.unwrap();
        let searched_model = searched
            .models
            .iter()
            .find(|model| model.id == model_id)
            .unwrap();
        let searched_bindings = searched_model
            .metadata
            .get("dependency_bindings")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        assert_eq!(searched_bindings.len(), 1);
        assert_eq!(
            searched_model
                .metadata
                .get("recommended_backend")
                .and_then(Value::as_str),
            Some("pytorch")
        );

        let fetched = library.get_model(model_id).await.unwrap().unwrap();
        let fetched_bindings = fetched
            .metadata
            .get("dependency_bindings")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        assert_eq!(fetched_bindings.len(), 1);
        assert_eq!(
            fetched
                .metadata
                .get("recommended_backend")
                .and_then(Value::as_str),
            Some("pytorch")
        );
    }

    #[tokio::test]
    async fn list_models_replaces_stale_metadata_dependency_bindings_with_authoritative_empty() {
        let (_temp_dir, library) = setup_library().await;
        let model_id = "llm/llama/stale-dependency-projection";
        let model_dir = library.build_model_path("llm", "llama", "stale-dependency-projection");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("model.safetensors"));

        let metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some(model_id.to_string()),
            model_type: Some("llm".to_string()),
            family: Some("llama".to_string()),
            cleaned_name: Some("stale-dependency-projection".to_string()),
            official_name: Some("Stale Dependency Projection".to_string()),
            dependency_bindings: Some(vec![crate::models::DependencyBindingRef {
                binding_id: Some("stale-binding".to_string()),
                profile_id: Some("stale-profile".to_string()),
                profile_version: Some(1),
                binding_kind: Some("required_core".to_string()),
                backend_key: Some("pytorch".to_string()),
                platform_selector: None,
            }]),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let listed = library.list_models().await.unwrap();
        let listed_model = listed.iter().find(|model| model.id == model_id).unwrap();
        assert_eq!(
            listed_model
                .metadata
                .get("dependency_bindings")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(0)
        );
    }

    #[test]
    fn kittentts_settings_offer_only_the_voices_the_package_declares() {
        let keys = |settings: &[crate::models::InferenceParamSchema]| {
            settings
                .iter()
                .map(|setting| setting.key.clone())
                .collect::<Vec<_>>()
        };
        // No declared voices: the runtime's default voice, no choice.
        let none = kittentts_settings_from_choices(Vec::new());
        assert!(!keys(&none).contains(&"voice".to_string()));
        let declared = kittentts_settings_from_choices(vec![super::super::voices::VoiceOption {
            label: "Kiki".into(),
            value: "expr-voice-5-f".into(),
        }]);
        let voice = declared.iter().find(|s| s.key == "voice").unwrap();
        assert_eq!(voice.default, Value::String("expr-voice-5-f".into()));
    }

    #[tokio::test]
    async fn test_index_model_dir_autobinds_kittentts_runtime_dependencies() {
        let (_temp_dir, library) = setup_library().await;
        let model_id = "audio/kittenml/kitten-tts-mini-0_8";
        let model_dir = library.build_model_path("audio", "kittenml", "kitten-tts-mini-0_8");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(
            model_dir.join("config.json"),
            r#"{
                "name": "Kitten TTS Mini",
                "model_file": "kitten_tts_mini_v0_8.onnx",
                "voices": "voices.npz",
                "voice_aliases": {
                    "Bella": "expr-voice-2-f",
                    "Leo": "expr-voice-5-m"
                }
            }"#,
        )
        .unwrap();
        std::fs::write(model_dir.join("kitten_tts_mini_v0_8.onnx"), b"onnx").unwrap();
        std::fs::write(model_dir.join("voices.npz"), b"voices").unwrap();

        let metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some(model_id.to_string()),
            model_type: Some("audio".to_string()),
            family: Some("kittenml".to_string()),
            cleaned_name: Some("kitten-tts-mini-0_8".to_string()),
            official_name: Some("kitten-tts-mini-0.8".to_string()),
            repo_id: Some("KittenML/kitten-tts-mini-0.8".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let model = library.get_model(model_id).await.unwrap().unwrap();
        assert_eq!(
            model
                .metadata
                .get("requires_custom_code")
                .and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            model
                .metadata
                .get("recommended_backend")
                .and_then(Value::as_str),
            Some("onnx-runtime")
        );
        let settings = model
            .metadata
            .get("inference_settings")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let setting_keys = settings
            .iter()
            .filter_map(|entry| entry.get("key").and_then(Value::as_str))
            .collect::<std::collections::BTreeSet<_>>();
        assert!(setting_keys.contains("voice"));
        assert!(setting_keys.contains("speed"));
        assert!(setting_keys.contains("clean_text"));
        assert!(setting_keys.contains("sample_rate"));
        let voice_setting = settings
            .iter()
            .find(|entry| entry.get("key").and_then(Value::as_str) == Some("voice"))
            .expect("voice setting should exist");
        // The first voice the package declares, by label; Pumas holds no
        // preferred KittenTTS voice.
        assert_eq!(
            voice_setting.get("default").and_then(Value::as_str),
            Some("expr-voice-2-f")
        );
        let voice_allowed_values = voice_setting
            .get("constraints")
            .and_then(Value::as_object)
            .and_then(|obj| obj.get("allowed_values"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        assert!(voice_allowed_values.iter().any(|entry| {
            entry
                .get("label")
                .and_then(Value::as_str)
                .is_some_and(|label| label == "Leo")
                && entry
                    .get("value")
                    .and_then(Value::as_str)
                    .is_some_and(|value| value == "expr-voice-5-m")
        }));

        let bindings = model
            .metadata
            .get("dependency_bindings")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        assert_eq!(bindings.len(), 1);
        assert_eq!(
            bindings[0]
                .get("profile_id")
                .and_then(Value::as_str)
                .unwrap_or(""),
            "kittentts-runtime"
        );

        let resolved = library
            .resolve_model_dependency_requirements(model_id, "linux-x86_64", Some("onnx-runtime"))
            .await
            .unwrap();
        assert_eq!(
            resolved.validation_state,
            crate::model_library::DependencyValidationState::Resolved
        );
        assert_eq!(resolved.bindings.len(), 1);
        let requirement_names = resolved.bindings[0]
            .requirements
            .iter()
            .map(|item| item.name.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        assert!(requirement_names.contains("kittentts"));
        assert!(requirement_names.contains("misaki"));

        let persisted = library.load_metadata(&model_dir).unwrap().unwrap();
        let persisted_settings = persisted.inference_settings.unwrap_or_default();
        let persisted_keys = persisted_settings
            .iter()
            .map(|setting| setting.key.clone())
            .collect::<std::collections::BTreeSet<_>>();
        assert!(persisted_keys.contains("voice"));
        assert!(persisted_keys.contains("speed"));
        assert!(persisted_keys.contains("clean_text"));
        assert!(persisted_keys.contains("sample_rate"));
        let persisted_voice = persisted_settings
            .into_iter()
            .find(|setting| setting.key == "voice")
            .expect("persisted voice setting should exist");
        assert_eq!(persisted_voice.default.as_str(), Some("expr-voice-2-f"));

        let binding_id = kittentts_runtime_binding_id(model_id);
        let initial_binding = library
            .index()
            .get_model_dependency_binding(&binding_id)
            .unwrap()
            .unwrap();
        let initial_history = library
            .index()
            .list_dependency_binding_history(model_id)
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        library.index_model_dir(&model_dir).await.unwrap();
        let rebound = library
            .index()
            .get_model_dependency_binding(&binding_id)
            .unwrap()
            .unwrap();
        let rebound_history = library
            .index()
            .list_dependency_binding_history(model_id)
            .unwrap();
        assert_eq!(initial_history.len(), 1);
        assert_eq!(rebound.attached_at, initial_binding.attached_at);
        assert_eq!(rebound_history.len(), 1);
    }

    #[tokio::test]
    async fn test_save_and_projection_derive_recommended_backend_from_format_hints() {
        let (_temp_dir, library) = setup_library().await;
        let model_id = "vision/onnx/format-derived";
        let model_dir = library.build_model_path("vision", "onnx", "format-derived");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("model.onnx"), b"onnx").unwrap();

        let metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some(model_id.to_string()),
            model_type: Some("vision".to_string()),
            family: Some("onnx".to_string()),
            cleaned_name: Some("format-derived".to_string()),
            official_name: Some("Format Derived".to_string()),
            tags: Some(vec!["onnx".to_string()]),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let loaded = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(loaded.recommended_backend.as_deref(), Some("onnx-runtime"));

        let listed = library.list_models().await.unwrap();
        let listed_model = listed.iter().find(|model| model.id == model_id).unwrap();
        assert_eq!(
            listed_model
                .metadata
                .get("recommended_backend")
                .and_then(Value::as_str),
            Some("onnx-runtime")
        );
    }

    #[tokio::test]
    async fn test_list_models_projects_primary_format_and_quant_from_indexed_metadata() {
        let (_temp_dir, library) = setup_library().await;
        let model_id = "llm/llama/quantized-projection";
        let model_dir = library.build_model_path("llm", "llama", "quantized-projection");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("model-Q4_K_M.gguf"), b"gguf").unwrap();

        let metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some(model_id.to_string()),
            model_type: Some("llm".to_string()),
            family: Some("llama".to_string()),
            official_name: Some("Quantized Projection".to_string()),
            cleaned_name: Some("quantized-projection".to_string()),
            size_bytes: Some(4),
            files: Some(vec![crate::models::ModelFileInfo {
                name: "model-Q4_K_M.gguf".to_string(),
                original_name: None,
                size: Some(4),
                sha256: None,
                blake3: None,
            }]),
            conversion_source: Some(crate::conversion::ConversionSource {
                source_model_id: "llm/llama/source-model".to_string(),
                source_format: "safetensors".to_string(),
                source_quant: None,
                target_format: "gguf".to_string(),
                target_quant: Some("Q4_K_M".to_string()),
                was_dequantized: false,
                conversion_date: chrono::Utc::now().to_rfc3339(),
            }),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let model = library.get_model(model_id).await.unwrap().unwrap();
        assert_eq!(
            model
                .metadata
                .get(PRIMARY_FORMAT_METADATA_KEY)
                .and_then(Value::as_str),
            Some("gguf")
        );
        assert_eq!(
            model
                .metadata
                .get(QUANTIZATION_METADATA_KEY)
                .and_then(Value::as_str),
            Some("Q4_K_M")
        );

        let listed = library.list_models().await.unwrap();
        let listed_model = listed.iter().find(|model| model.id == model_id).unwrap();
        assert_eq!(
            listed_model
                .metadata
                .get(PRIMARY_FORMAT_METADATA_KEY)
                .and_then(Value::as_str),
            Some("gguf")
        );
        assert_eq!(
            listed_model
                .metadata
                .get(QUANTIZATION_METADATA_KEY)
                .and_then(Value::as_str),
            Some("Q4_K_M")
        );
    }

    #[tokio::test]
    async fn test_list_models_projects_primary_format_and_quant_for_legacy_index_rows() {
        let (_temp_dir, library) = setup_library().await;
        let model_id = "llm/llama/legacy-quantized";
        let model_dir = library.build_model_path("llm", "llama", "legacy-quantized");
        std::fs::create_dir_all(&model_dir).unwrap();

        let record = ModelRecord {
            id: model_id.to_string(),
            path: model_dir.display().to_string(),
            cleaned_name: "legacy-quantized".to_string(),
            official_name: "Legacy Quantized".to_string(),
            model_type: "llm".to_string(),
            tags: vec![],
            hashes: HashMap::new(),
            metadata: serde_json::json!({
                "schema_version": 2,
                "model_id": model_id,
                "family": "llama",
                "model_type": "llm",
                "official_name": "Legacy Quantized",
                "cleaned_name": "legacy-quantized",
                "files": [
                    {
                        "name": "model-Q5_K_M.gguf",
                        "size": 1234
                    }
                ]
            }),
            updated_at: chrono::Utc::now().to_rfc3339(),
        };
        library.index().upsert(&record).unwrap();

        let listed = library.list_models().await.unwrap();
        let listed_model = listed.iter().find(|model| model.id == model_id).unwrap();
        assert_eq!(
            listed_model
                .metadata
                .get(PRIMARY_FORMAT_METADATA_KEY)
                .and_then(Value::as_str),
            Some("gguf")
        );
        assert_eq!(
            listed_model
                .metadata
                .get(QUANTIZATION_METADATA_KEY)
                .and_then(Value::as_str),
            Some("Q5_K_M")
        );
    }

    fn legacy_cleanup_record(model_id: &str, model_dir: &Path) -> ModelRecord {
        ModelRecord {
            id: model_id.to_string(),
            path: model_dir.display().to_string(),
            cleaned_name: "legacy-cleanup".to_string(),
            official_name: "Legacy Cleanup".to_string(),
            model_type: "llm".to_string(),
            tags: vec!["gguf".to_string()],
            hashes: HashMap::from([("sha256".to_string(), "abc".to_string())]),
            metadata: serde_json::json!({
                "schema_version": 2,
                "model_id": model_id,
                "model_type": "llm",
                "cleaned_name": "legacy-cleanup",
                "official_name": "Legacy Cleanup",
                "tags": ["gguf"],
                "hashes": {"sha256": "abc"},
                "compatible_apps": [],
                "reviewed_by": "",
                "validation_errors": [],
                "license": "mit",
                "license_status": "allowed",
                "model_card": {"summary": "kept"},
                "notes": "keep me",
                "preview_image": "preview.png"
            }),
            updated_at: chrono::Utc::now().to_rfc3339(),
        }
    }

    #[tokio::test]
    async fn test_metadata_projection_cleanup_dry_run_reports_legacy_index_rows() {
        let (_temp_dir, library) = setup_library().await;
        let model_id = "llm/llama/legacy-cleanup";
        let model_dir = library.build_model_path("llm", "llama", "legacy-cleanup");
        std::fs::create_dir_all(&model_dir).unwrap();

        library
            .index()
            .upsert(&legacy_cleanup_record(model_id, &model_dir))
            .unwrap();

        let report = library
            .generate_metadata_projection_cleanup_dry_run_report()
            .unwrap();

        assert_eq!(report.total_models, 1);
        assert_eq!(report.models_with_cleanup, 1);
        assert!(report.payload_size_reduction_bytes > 0);
        assert_eq!(report.items.len(), 1);
        let item = &report.items[0];
        for field in [
            "model_id",
            "model_type",
            "cleaned_name",
            "official_name",
            "tags",
            "hashes",
            "compatible_apps",
            "reviewed_by",
            "validation_errors",
        ] {
            assert!(
                item.removed_fields.contains(&field.to_string()),
                "{field} should be reported as removed"
            );
        }
        for field in [
            "license",
            "license_status",
            "model_card",
            "notes",
            "preview_image",
        ] {
            assert!(
                item.preserved_exception_fields.contains(&field.to_string()),
                "{field} should be reported as preserved"
            );
        }

        let raw = library.index().get(model_id).unwrap().unwrap();
        assert!(raw.metadata.get("model_id").is_some());
    }

    #[tokio::test]
    async fn test_metadata_projection_cleanup_execution_is_idempotent() {
        let (_temp_dir, library) = setup_library().await;
        let model_id = "llm/llama/legacy-cleanup";
        let model_dir = library.build_model_path("llm", "llama", "legacy-cleanup");
        std::fs::create_dir_all(&model_dir).unwrap();
        library
            .index()
            .upsert(&legacy_cleanup_record(model_id, &model_dir))
            .unwrap();

        let first = library.execute_metadata_projection_cleanup().unwrap();
        assert_eq!(first.total_models, 1);
        assert_eq!(first.planned_models_with_cleanup, 1);
        assert_eq!(first.updated_models, 1);

        let cleaned = library.index().get(model_id).unwrap().unwrap();
        assert!(cleaned.metadata.get("model_id").is_none());
        assert!(cleaned.metadata.get("hashes").is_none());
        assert_eq!(
            cleaned.metadata.get("license").and_then(Value::as_str),
            Some("mit")
        );
        assert_eq!(
            cleaned
                .metadata
                .get("preview_image")
                .and_then(Value::as_str),
            Some("preview.png")
        );

        let second = library.execute_metadata_projection_cleanup().unwrap();
        assert_eq!(second.planned_models_with_cleanup, 0);
        assert_eq!(second.updated_models, 0);
    }

    #[tokio::test]
    async fn test_metadata_projection_cleanup_recovers_from_source_rebuild() {
        let (_temp_dir, library) = setup_library().await;
        let model_id = "llm/llama/legacy-cleanup";
        let model_dir = library.build_model_path("llm", "llama", "legacy-cleanup");
        std::fs::create_dir_all(&model_dir).unwrap();

        let source_metadata = ModelMetadata {
            model_id: Some(model_id.to_string()),
            model_type: Some("llm".to_string()),
            family: Some("llama".to_string()),
            cleaned_name: Some("legacy-cleanup".to_string()),
            official_name: Some("Legacy Cleanup".to_string()),
            tags: Some(vec!["gguf".to_string()]),
            notes: Some("keep me".to_string()),
            preview_image: Some("preview.png".to_string()),
            license_status: Some("allowed".to_string()),
            ..Default::default()
        };
        library
            .save_metadata(&model_dir, &source_metadata)
            .await
            .unwrap();
        library
            .index()
            .upsert(&legacy_cleanup_record(model_id, &model_dir))
            .unwrap();

        let cleanup = library.execute_metadata_projection_cleanup().unwrap();
        assert_eq!(cleanup.updated_models, 1);

        let rebuilt = library.rebuild_index().await.unwrap();
        assert_eq!(rebuilt, 1);
        let raw = library.index().get(model_id).unwrap().unwrap();
        assert!(raw.metadata.get("model_id").is_none());
        assert_eq!(
            raw.metadata.get("notes").and_then(Value::as_str),
            Some("keep me")
        );
        assert_eq!(
            raw.metadata.get("preview_image").and_then(Value::as_str),
            Some("preview.png")
        );
        assert_eq!(
            raw.metadata.get("license_status").and_then(Value::as_str),
            Some("allowed")
        );
    }

    #[tokio::test]
    async fn test_projection_leaves_recommended_backend_unset_when_bindings_conflict() {
        let (_temp_dir, library) = setup_library().await;
        let model_id = "llm/llama/backend-conflict";
        let model_dir = library.build_model_path("llm", "llama", "backend-conflict");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("model.safetensors"));

        let metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some(model_id.to_string()),
            model_type: Some("llm".to_string()),
            family: Some("llama".to_string()),
            cleaned_name: Some("backend-conflict".to_string()),
            official_name: Some("Backend Conflict".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let now = chrono::Utc::now().to_rfc3339();
        library
            .index()
            .upsert_dependency_profile(&crate::index::DependencyProfileRecord {
                profile_id: "conflict-a".to_string(),
                profile_version: 1,
                profile_hash: Some("hash-a".to_string()),
                environment_kind: "python-venv".to_string(),
                spec_json: serde_json::json!({
                    "python_packages": [
                        {"name": "torch", "version": "==2.5.1"}
                    ]
                })
                .to_string(),
                created_at: now.clone(),
            })
            .unwrap();
        library
            .index()
            .upsert_dependency_profile(&crate::index::DependencyProfileRecord {
                profile_id: "conflict-b".to_string(),
                profile_version: 1,
                profile_hash: Some("hash-b".to_string()),
                environment_kind: "python-venv".to_string(),
                spec_json: serde_json::json!({
                    "python_packages": [
                        {"name": "torch", "version": "==2.5.2"}
                    ]
                })
                .to_string(),
                created_at: now.clone(),
            })
            .unwrap();

        library
            .index()
            .upsert_model_dependency_binding(&crate::index::ModelDependencyBindingRecord {
                binding_id: "conflict-binding-a".to_string(),
                model_id: model_id.to_string(),
                profile_id: "conflict-a".to_string(),
                profile_version: 1,
                binding_kind: "required_core".to_string(),
                backend_key: Some("transformers".to_string()),
                platform_selector: Some("linux-x86_64".to_string()),
                status: "active".to_string(),
                priority: 100,
                attached_by: Some("test".to_string()),
                attached_at: now.clone(),
                profile_hash: None,
                environment_kind: None,
                spec_json: None,
            })
            .unwrap();
        library
            .index()
            .upsert_model_dependency_binding(&crate::index::ModelDependencyBindingRecord {
                binding_id: "conflict-binding-b".to_string(),
                model_id: model_id.to_string(),
                profile_id: "conflict-b".to_string(),
                profile_version: 1,
                binding_kind: "required_core".to_string(),
                backend_key: Some("candle".to_string()),
                platform_selector: Some("linux-x86_64".to_string()),
                status: "active".to_string(),
                priority: 100,
                attached_by: Some("test".to_string()),
                attached_at: now,
                profile_hash: None,
                environment_kind: None,
                spec_json: None,
            })
            .unwrap();

        let listed = library.list_models().await.unwrap();
        let listed_model = listed.iter().find(|model| model.id == model_id).unwrap();
        assert_eq!(
            listed_model
                .metadata
                .get("recommended_backend")
                .and_then(Value::as_str),
            None
        );
    }

    #[tokio::test]
    async fn test_resolve_model_execution_descriptor_returns_external_bundle_root() {
        let (temp_dir, library) = setup_library().await;
        let external_root = temp_dir.path().join("external");
        std::fs::create_dir_all(&external_root).unwrap();
        let bundle_root = create_external_diffusers_bundle(&external_root);
        let model_id = "diffusion/stable-diffusion/tiny-sd-turbo";
        let model_dir = library.build_model_path("diffusion", "stable-diffusion", "tiny-sd-turbo");
        std::fs::create_dir_all(&model_dir).unwrap();

        let metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some(model_id.to_string()),
            family: Some("stable-diffusion".to_string()),
            model_type: Some("diffusion".to_string()),
            official_name: Some("tiny-sd-turbo".to_string()),
            cleaned_name: Some("tiny-sd-turbo".to_string()),
            source_path: Some(bundle_root.display().to_string()),
            entry_path: Some(bundle_root.display().to_string()),
            storage_kind: Some(StorageKind::ExternalReference),
            bundle_format: Some(crate::models::BundleFormat::DiffusersDirectory),
            pipeline_class: Some("StableDiffusionPipeline".to_string()),
            import_state: Some(crate::models::ImportState::Ready),
            validation_state: Some(AssetValidationState::Valid),
            task_type_primary: Some("text-to-image".to_string()),
            input_modalities: Some(vec!["text".to_string()]),
            output_modalities: Some(vec!["image".to_string()]),
            task_classification_source: Some("test".to_string()),
            task_classification_confidence: Some(1.0),
            model_type_resolution_source: Some("test".to_string()),
            model_type_resolution_confidence: Some(1.0),
            recommended_backend: Some("diffusers".to_string()),
            runtime_engine_hints: Some(vec!["diffusers".to_string(), "pytorch".to_string()]),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let descriptor = library
            .resolve_model_execution_descriptor(model_id)
            .await
            .unwrap();

        assert_eq!(
            normalize_path_separators(&canonicalize_display_path(&descriptor.entry_path)),
            normalize_path_separators(&canonicalize_display_path(
                &bundle_root.display().to_string()
            ))
        );
        assert_eq!(descriptor.storage_kind, StorageKind::ExternalReference);
        assert_eq!(descriptor.validation_state, AssetValidationState::Valid);
        assert_eq!(
            descriptor.execution_contract_version,
            MODEL_EXECUTION_CONTRACT_VERSION
        );
    }

    #[tokio::test]
    async fn test_list_models_projects_primary_format_for_diffusers_bundle_from_entry_path() {
        let (temp_dir, library) = setup_library().await;
        let external_root = temp_dir.path().join("external");
        std::fs::create_dir_all(&external_root).unwrap();
        let bundle_root = create_external_diffusers_bundle(&external_root);
        let model_id = "diffusion/stable-diffusion/tiny-sd-turbo";
        let model_dir = library.build_model_path("diffusion", "stable-diffusion", "tiny-sd-turbo");
        std::fs::create_dir_all(&model_dir).unwrap();

        let metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some(model_id.to_string()),
            family: Some("stable-diffusion".to_string()),
            model_type: Some("diffusion".to_string()),
            official_name: Some("tiny-sd-turbo".to_string()),
            cleaned_name: Some("tiny-sd-turbo".to_string()),
            source_path: Some(bundle_root.display().to_string()),
            entry_path: Some(bundle_root.display().to_string()),
            storage_kind: Some(StorageKind::ExternalReference),
            bundle_format: Some(crate::models::BundleFormat::DiffusersDirectory),
            pipeline_class: Some("StableDiffusionPipeline".to_string()),
            import_state: Some(crate::models::ImportState::Ready),
            validation_state: Some(AssetValidationState::Valid),
            task_type_primary: Some("text-to-image".to_string()),
            input_modalities: Some(vec!["text".to_string()]),
            output_modalities: Some(vec!["image".to_string()]),
            task_classification_source: Some("test".to_string()),
            task_classification_confidence: Some(1.0),
            model_type_resolution_source: Some("test".to_string()),
            model_type_resolution_confidence: Some(1.0),
            recommended_backend: Some("diffusers".to_string()),
            runtime_engine_hints: Some(vec!["diffusers".to_string(), "pytorch".to_string()]),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let record = library.get_model(model_id).await.unwrap().unwrap();

        assert_eq!(
            record.metadata[PRIMARY_FORMAT_METADATA_KEY].as_str(),
            Some("safetensors")
        );
    }

    #[tokio::test]
    async fn test_resolve_model_execution_descriptor_returns_library_owned_bundle_root() {
        let (_temp_dir, library) = setup_library().await;
        let model_id = "diffusion/stable-diffusion/tiny-sd-turbo";
        let model_dir = library.build_model_path("diffusion", "stable-diffusion", "tiny-sd-turbo");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::create_dir_all(model_dir.join("unet")).unwrap();
        std::fs::create_dir_all(model_dir.join("vae")).unwrap();
        std::fs::create_dir_all(model_dir.join("text_encoder")).unwrap();
        std::fs::create_dir_all(model_dir.join("tokenizer")).unwrap();
        std::fs::write(
            model_dir.join("model_index.json"),
            r#"{
  "_class_name": "StableDiffusionPipeline",
  "unet": ["diffusers", "UNet2DConditionModel"],
  "vae": ["diffusers", "AutoencoderKL"],
  "text_encoder": ["transformers", "CLIPTextModel"],
  "tokenizer": ["transformers", "CLIPTokenizer"]
}"#,
        )
        .unwrap();

        let metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some(model_id.to_string()),
            family: Some("stable-diffusion".to_string()),
            model_type: Some("diffusion".to_string()),
            official_name: Some("tiny-sd-turbo".to_string()),
            cleaned_name: Some("tiny-sd-turbo".to_string()),
            source_path: Some(model_dir.display().to_string()),
            entry_path: Some(model_dir.display().to_string()),
            storage_kind: Some(StorageKind::LibraryOwned),
            bundle_format: Some(crate::models::BundleFormat::DiffusersDirectory),
            pipeline_class: Some("StableDiffusionPipeline".to_string()),
            import_state: Some(crate::models::ImportState::Ready),
            validation_state: Some(AssetValidationState::Valid),
            task_type_primary: Some("text-to-image".to_string()),
            input_modalities: Some(vec!["text".to_string()]),
            output_modalities: Some(vec!["image".to_string()]),
            task_classification_source: Some("test".to_string()),
            task_classification_confidence: Some(1.0),
            model_type_resolution_source: Some("test".to_string()),
            model_type_resolution_confidence: Some(1.0),
            recommended_backend: Some("diffusers".to_string()),
            runtime_engine_hints: Some(vec!["diffusers".to_string(), "pytorch".to_string()]),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let descriptor = library
            .resolve_model_execution_descriptor(model_id)
            .await
            .unwrap();

        assert_eq!(
            normalize_path_separators(&canonicalize_display_path(&descriptor.entry_path)),
            normalize_path_separators(&canonicalize_display_path(&model_dir.display().to_string()))
        );
        assert_eq!(descriptor.storage_kind, StorageKind::LibraryOwned);
        assert_eq!(descriptor.validation_state, AssetValidationState::Valid);
    }

    #[tokio::test]
    async fn test_resolve_model_execution_descriptor_ignores_stale_library_owned_entry_path() {
        let (temp_dir, library) = setup_library().await;
        let bundle_root = create_sd_turbo_bundle(temp_dir.path());
        let stale_root = temp_dir.path().join("stale-entry-path");
        std::fs::create_dir_all(&stale_root).unwrap();
        let model_id = "diffusion/cc-nms/tiny-sd-turbo";
        let model_dir = library.build_model_path("diffusion", "cc-nms", "tiny-sd-turbo");
        std::fs::create_dir_all(model_dir.parent().unwrap()).unwrap();
        std::fs::rename(&bundle_root, &model_dir).unwrap();

        let metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some(model_id.to_string()),
            family: Some("cc-nms".to_string()),
            model_type: Some("diffusion".to_string()),
            official_name: Some("tiny-sd-turbo".to_string()),
            cleaned_name: Some("tiny-sd-turbo".to_string()),
            source_path: Some(stale_root.display().to_string()),
            entry_path: Some(stale_root.display().to_string()),
            storage_kind: Some(StorageKind::LibraryOwned),
            bundle_format: Some(crate::models::BundleFormat::DiffusersDirectory),
            pipeline_class: Some("StableDiffusionPipeline".to_string()),
            import_state: Some(crate::models::ImportState::Ready),
            validation_state: Some(AssetValidationState::Valid),
            task_type_primary: Some("text-to-image".to_string()),
            input_modalities: Some(vec!["text".to_string()]),
            output_modalities: Some(vec!["image".to_string()]),
            task_classification_source: Some("test".to_string()),
            task_classification_confidence: Some(1.0),
            model_type_resolution_source: Some("test".to_string()),
            model_type_resolution_confidence: Some(1.0),
            recommended_backend: Some("diffusers".to_string()),
            runtime_engine_hints: Some(vec!["diffusers".to_string(), "pytorch".to_string()]),
            repo_id: Some("cc-nms/tiny-sd-turbo".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();

        let descriptor = library
            .resolve_model_execution_descriptor(model_id)
            .await
            .unwrap();

        assert_eq!(
            normalize_path_separators(&canonicalize_display_path(&descriptor.entry_path)),
            normalize_path_separators(&canonicalize_display_path(&model_dir.display().to_string()))
        );
    }

    #[tokio::test]
    async fn test_batch_execution_descriptors_omit_dependencies_and_report_errors() {
        let (_temp_dir, library) = setup_library().await;
        let model_id = "llm/batch/descriptor";
        let model_dir = library.build_model_path("llm", "batch", "descriptor");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("model.gguf"), b"GGUF").unwrap();

        let metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some(model_id.to_string()),
            family: Some("batch".to_string()),
            model_type: Some("llm".to_string()),
            official_name: Some("descriptor".to_string()),
            cleaned_name: Some("descriptor".to_string()),
            task_type_primary: Some("text-generation".to_string()),
            recommended_backend: Some("llama.cpp".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let items = library
            .resolve_model_execution_descriptors_batch(&[
                model_id.to_string(),
                "llm/batch/missing".to_string(),
            ])
            .await
            .unwrap();

        assert_eq!(items.len(), 2);
        let descriptor = items[0].descriptor.as_ref().unwrap();
        assert_eq!(descriptor.model_id, model_id);
        assert!(descriptor.dependency_resolution.is_none());
        assert!(items[0].error.is_none());
        assert!(items[1].descriptor.is_none());
        assert!(items[1].error.is_some());
    }

    #[tokio::test]
    async fn cached_package_facts_freshness_is_read_only_and_rejects_source_changes() {
        let (_temp_dir, library) = setup_library().await;
        let model_id = "llm/freshness/model";
        let model_dir = library.build_model_path("llm", "freshness", "model");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("model.safetensors"), b"test").unwrap();
        std::fs::write(model_dir.join("config.json"), r#"{"model_type":"llama"}"#).unwrap();
        let metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some(model_id.to_string()),
            family: Some("freshness".to_string()),
            model_type: Some("llm".to_string()),
            official_name: Some("model".to_string()),
            cleaned_name: Some("model".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();
        library.resolve_model_package_facts(model_id).await.unwrap();
        let cached = library
            .index
            .get_model_package_facts_cache(model_id, None, ModelPackageFactsCacheScope::Detail)
            .unwrap()
            .unwrap();
        let metadata_before = std::fs::read(model_dir.join("metadata.json")).unwrap();
        assert!(library
            .cached_model_package_facts_are_current(&cached, None, None)
            .await
            .unwrap());

        let mut mismatched = cached.clone();
        let mut payload: ResolvedModelPackageFacts =
            serde_json::from_str(&mismatched.facts_json).unwrap();
        payload.model_ref.model_id = "llm/freshness/other".to_string();
        mismatched.facts_json = serde_json::to_string(&payload).unwrap();
        assert!(!library
            .cached_model_package_facts_are_current(&mismatched, None, None)
            .await
            .unwrap());
        mismatched = cached.clone();
        mismatched.selected_artifact_id = "other-artifact".to_string();
        assert!(!library
            .cached_model_package_facts_are_current(&mismatched, None, None)
            .await
            .unwrap());

        library
            .index
            .apply_metadata_overlay(
                model_id,
                "freshness-overlay",
                &serde_json::json!({"recommended_backend": "freshness-test-backend"}),
                "test",
                None,
            )
            .unwrap();
        let cursor = library.index.current_model_library_update_cursor().unwrap();
        let effective = library.index.get_effective_metadata_json(model_id).unwrap();
        assert!(!library
            .cached_model_package_facts_are_current(&cached, None, None)
            .await
            .unwrap());
        assert_eq!(
            library.index.current_model_library_update_cursor().unwrap(),
            cursor
        );
        assert_eq!(
            library.index.get_effective_metadata_json(model_id).unwrap(),
            effective
        );
        library
            .index
            .reset_metadata_overlay(model_id, "test", None)
            .unwrap();
        assert!(library
            .cached_model_package_facts_are_current(&cached, None, None)
            .await
            .unwrap());

        std::fs::write(model_dir.join("config.json"), r#"{"model_type":"other"}"#).unwrap();
        assert!(!library
            .cached_model_package_facts_are_current(&cached, None, None)
            .await
            .unwrap());
        assert_eq!(
            std::fs::read(model_dir.join("metadata.json")).unwrap(),
            metadata_before
        );
        assert_eq!(
            library
                .index
                .get_model_package_facts_cache(model_id, None, ModelPackageFactsCacheScope::Detail)
                .unwrap()
                .unwrap(),
            cached
        );
    }

    #[tokio::test]
    async fn cached_package_facts_reject_observed_repository_from_before_metadata_overlay() {
        let (_temp_dir, library) = setup_library().await;
        let model_id = "llm/freshness/repository";
        let model_dir = library.build_model_path("llm", "freshness", "repository");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("model.safetensors"), b"test").unwrap();
        let metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some(model_id.to_string()),
            family: Some("freshness".to_string()),
            model_type: Some("llm".to_string()),
            official_name: Some("repository".to_string()),
            cleaned_name: Some("repository".to_string()),
            repo_id: Some("example/before".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();
        library
            .index
            .apply_metadata_overlay(
                model_id,
                "repository-overlay",
                &serde_json::json!({"repo_id": "example/after"}),
                "test",
                None,
            )
            .unwrap();
        let facts = library.resolve_model_package_facts(model_id).await.unwrap();
        let cached = library
            .index
            .get_model_package_facts_cache(model_id, None, ModelPackageFactsCacheScope::Detail)
            .unwrap()
            .unwrap();
        let cursor = library.index.current_model_library_update_cursor().unwrap();
        assert!(!library
            .cached_model_package_facts_are_current(
                &cached,
                Some(&facts.model_ref),
                Some("example/before")
            )
            .await
            .unwrap());
        assert!(library
            .cached_model_package_facts_are_current(
                &cached,
                Some(&facts.model_ref),
                Some("example/after")
            )
            .await
            .unwrap());
        assert_eq!(
            library.index.current_model_library_update_cursor().unwrap(),
            cursor
        );
    }

    #[tokio::test]
    async fn test_batch_package_facts_summaries_report_per_model_errors() {
        let (_temp_dir, library) = setup_library().await;
        let model_id = "llm/batch/package-facts";
        let model_dir = library.build_model_path("llm", "batch", "package-facts");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("model.gguf"), b"GGUF").unwrap();

        let metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some(model_id.to_string()),
            family: Some("batch".to_string()),
            model_type: Some("llm".to_string()),
            official_name: Some("package-facts".to_string()),
            cleaned_name: Some("package-facts".to_string()),
            task_type_primary: Some("text-generation".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let items = library
            .resolve_model_package_facts_summaries(&[
                model_id.to_string(),
                "llm/batch/missing".to_string(),
            ])
            .await
            .unwrap();

        assert_eq!(items.len(), 2);
        let result = items[0].result.as_ref().unwrap();
        assert_eq!(result.model_id, model_id);
        assert!(matches!(
            result.status,
            ModelPackageFactsSummaryStatus::Regenerated
                | ModelPackageFactsSummaryStatus::Fresh
                | ModelPackageFactsSummaryStatus::DetailDerived
        ));
        assert!(items[0].error.is_none());
        assert!(items[1].result.is_none());
        assert!(items[1].error.is_some());
    }

    #[tokio::test]
    async fn test_index_model_dir_autobinds_sd_turbo_runtime_dependencies() {
        let (temp_dir, library) = setup_library().await;
        let bundle_root = create_sd_turbo_bundle(temp_dir.path());
        let model_id = "diffusion/cc-nms/tiny-sd-turbo";
        let model_dir = library.build_model_path("diffusion", "cc-nms", "tiny-sd-turbo");
        std::fs::create_dir_all(model_dir.parent().unwrap()).unwrap();
        std::fs::rename(&bundle_root, &model_dir).unwrap();

        let metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some(model_id.to_string()),
            family: Some("cc-nms".to_string()),
            model_type: Some("diffusion".to_string()),
            official_name: Some("tiny-sd-turbo".to_string()),
            cleaned_name: Some("tiny-sd-turbo".to_string()),
            source_path: Some(model_dir.display().to_string()),
            entry_path: Some(model_dir.display().to_string()),
            storage_kind: Some(StorageKind::LibraryOwned),
            bundle_format: Some(crate::models::BundleFormat::DiffusersDirectory),
            pipeline_class: Some("StableDiffusionPipeline".to_string()),
            import_state: Some(crate::models::ImportState::Ready),
            validation_state: Some(AssetValidationState::Valid),
            task_type_primary: Some("text-to-image".to_string()),
            input_modalities: Some(vec!["text".to_string()]),
            output_modalities: Some(vec!["image".to_string()]),
            task_classification_source: Some("test".to_string()),
            task_classification_confidence: Some(1.0),
            model_type_resolution_source: Some("test".to_string()),
            model_type_resolution_confidence: Some(1.0),
            recommended_backend: Some("diffusers".to_string()),
            runtime_engine_hints: Some(vec!["diffusers".to_string(), "pytorch".to_string()]),
            repo_id: Some("cc-nms/tiny-sd-turbo".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let loaded = library.load_metadata(&model_dir).unwrap().unwrap();
        let binding_refs = loaded.dependency_bindings.unwrap_or_default();
        assert!(binding_refs.iter().any(|binding| {
            binding.profile_id.as_deref() == Some(SD_TURBO_PROFILE_ID)
                && binding.profile_version == Some(SD_TURBO_PROFILE_VERSION)
                && binding.backend_key.as_deref() == Some(SD_TURBO_BACKEND_KEY)
        }));

        let requirements = library
            .resolve_model_dependency_requirements(model_id, "linux-x86_64", Some("diffusers"))
            .await
            .unwrap();

        assert_eq!(
            requirements.validation_state,
            crate::model_library::DependencyValidationState::Resolved
        );
        assert_eq!(requirements.bindings.len(), 1);
        let binding = &requirements.bindings[0];
        assert_eq!(binding.profile_id, SD_TURBO_PROFILE_ID);
        assert_eq!(binding.profile_version, SD_TURBO_PROFILE_VERSION);
        assert_eq!(binding.backend_key.as_deref(), Some(SD_TURBO_BACKEND_KEY));
        assert!(binding
            .requirements
            .iter()
            .any(|req| req.name == "diffusers" && req.exact_pin == "==0.32.0"));
        assert!(binding
            .requirements
            .iter()
            .any(|req| req.name == "transformers" && req.exact_pin == "==4.41.2"));
        assert!(binding
            .requirements
            .iter()
            .any(|req| req.name == "accelerate" && req.exact_pin == "==0.31.0"));
        assert!(binding
            .requirements
            .iter()
            .any(|req| req.name == "safetensors" && req.exact_pin == "==0.3.1"));
        assert!(binding
            .requirements
            .iter()
            .any(|req| req.name == "torch" && req.exact_pin == "==2.5.1"));

        let binding_id = sd_turbo_runtime_binding_id(model_id);
        let initial_binding = library
            .index()
            .get_model_dependency_binding(&binding_id)
            .unwrap()
            .unwrap();
        let initial_history = library
            .index()
            .list_dependency_binding_history(model_id)
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        library.index_model_dir(&model_dir).await.unwrap();
        let rebound = library
            .index()
            .get_model_dependency_binding(&binding_id)
            .unwrap()
            .unwrap();
        let rebound_history = library
            .index()
            .list_dependency_binding_history(model_id)
            .unwrap();
        assert_eq!(initial_history.len(), 1);
        assert_eq!(rebound.attached_at, initial_binding.attached_at);
        assert_eq!(rebound_history.len(), 1);
    }

    #[tokio::test]
    async fn test_index_model_dir_autobinds_sd_turbo_with_stale_projected_entry_path() {
        let (temp_dir, library) = setup_library().await;
        let bundle_root = create_sd_turbo_bundle(temp_dir.path());
        let stale_root = temp_dir.path().join("stale-entry-path");
        std::fs::create_dir_all(&stale_root).unwrap();
        let model_id = "diffusion/cc-nms/tiny-sd-turbo";
        let model_dir = library.build_model_path("diffusion", "cc-nms", "tiny-sd-turbo");
        std::fs::create_dir_all(model_dir.parent().unwrap()).unwrap();
        std::fs::rename(&bundle_root, &model_dir).unwrap();

        let metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some(model_id.to_string()),
            family: Some("cc-nms".to_string()),
            model_type: Some("diffusion".to_string()),
            official_name: Some("tiny-sd-turbo".to_string()),
            cleaned_name: Some("tiny-sd-turbo".to_string()),
            source_path: Some(model_dir.display().to_string()),
            entry_path: Some(stale_root.display().to_string()),
            storage_kind: Some(StorageKind::LibraryOwned),
            bundle_format: Some(crate::models::BundleFormat::DiffusersDirectory),
            pipeline_class: Some("StableDiffusionPipeline".to_string()),
            import_state: Some(crate::models::ImportState::Ready),
            validation_state: Some(AssetValidationState::Valid),
            task_type_primary: Some("text-to-image".to_string()),
            input_modalities: Some(vec!["text".to_string()]),
            output_modalities: Some(vec!["image".to_string()]),
            task_classification_source: Some("test".to_string()),
            task_classification_confidence: Some(1.0),
            model_type_resolution_source: Some("test".to_string()),
            model_type_resolution_confidence: Some(1.0),
            recommended_backend: Some("diffusers".to_string()),
            runtime_engine_hints: Some(vec!["diffusers".to_string(), "pytorch".to_string()]),
            repo_id: Some("cc-nms/tiny-sd-turbo".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let requirements = library
            .resolve_model_dependency_requirements(model_id, "linux-x86_64", Some("diffusers"))
            .await
            .unwrap();

        assert_eq!(
            requirements.validation_state,
            crate::model_library::DependencyValidationState::Resolved
        );
        assert_eq!(requirements.bindings.len(), 1);
        assert_eq!(requirements.bindings[0].profile_id, SD_TURBO_PROFILE_ID);
    }

    #[tokio::test]
    async fn test_index_model_dir_reprojects_library_owned_bundle_paths() {
        let (temp_dir, library) = setup_library().await;
        let bundle_root = create_sd_turbo_bundle(temp_dir.path());
        let stale_root = temp_dir.path().join("stale-entry-path");
        std::fs::create_dir_all(&stale_root).unwrap();
        let model_id = "diffusion/cc-nms/tiny-sd-turbo";
        let model_dir = library.build_model_path("diffusion", "cc-nms", "tiny-sd-turbo");
        std::fs::create_dir_all(model_dir.parent().unwrap()).unwrap();
        std::fs::rename(&bundle_root, &model_dir).unwrap();

        let metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some(model_id.to_string()),
            family: Some("cc-nms".to_string()),
            model_type: Some("diffusion".to_string()),
            official_name: Some("tiny-sd-turbo".to_string()),
            cleaned_name: Some("tiny-sd-turbo".to_string()),
            source_path: Some(stale_root.display().to_string()),
            entry_path: Some(stale_root.display().to_string()),
            storage_kind: Some(StorageKind::LibraryOwned),
            bundle_format: Some(crate::models::BundleFormat::DiffusersDirectory),
            pipeline_class: Some("StableDiffusionPipeline".to_string()),
            import_state: Some(crate::models::ImportState::Ready),
            validation_state: Some(AssetValidationState::Valid),
            task_type_primary: Some("text-to-image".to_string()),
            input_modalities: Some(vec!["text".to_string()]),
            output_modalities: Some(vec!["image".to_string()]),
            task_classification_source: Some("test".to_string()),
            task_classification_confidence: Some(1.0),
            model_type_resolution_source: Some("test".to_string()),
            model_type_resolution_confidence: Some(1.0),
            recommended_backend: Some("diffusers".to_string()),
            runtime_engine_hints: Some(vec!["diffusers".to_string(), "pytorch".to_string()]),
            repo_id: Some("cc-nms/tiny-sd-turbo".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let repaired = library.load_metadata(&model_dir).unwrap().unwrap();
        let canonical_path = model_dir.display().to_string();
        assert_eq!(
            repaired.source_path.as_deref(),
            Some(canonical_path.as_str())
        );
        assert_eq!(
            repaired.entry_path.as_deref(),
            Some(canonical_path.as_str())
        );
    }

    #[tokio::test]
    async fn test_rebuild_index_repairs_sd_turbo_binding_projection_from_sqlite() {
        let (temp_dir, library) = setup_library().await;
        let bundle_root = create_sd_turbo_bundle(temp_dir.path());
        let model_id = "diffusion/cc-nms/tiny-sd-turbo";
        let model_dir = library.build_model_path("diffusion", "cc-nms", "tiny-sd-turbo");
        std::fs::create_dir_all(model_dir.parent().unwrap()).unwrap();
        std::fs::rename(&bundle_root, &model_dir).unwrap();

        let stale_binding_id = "stale-sd-turbo-binding";
        let metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some(model_id.to_string()),
            family: Some("cc-nms".to_string()),
            model_type: Some("diffusion".to_string()),
            official_name: Some("tiny-sd-turbo".to_string()),
            cleaned_name: Some("tiny-sd-turbo".to_string()),
            source_path: Some(model_dir.display().to_string()),
            entry_path: Some(model_dir.display().to_string()),
            storage_kind: Some(StorageKind::LibraryOwned),
            bundle_format: Some(crate::models::BundleFormat::DiffusersDirectory),
            pipeline_class: Some("StableDiffusionPipeline".to_string()),
            import_state: Some(crate::models::ImportState::Ready),
            validation_state: Some(AssetValidationState::Valid),
            task_type_primary: Some("text-to-image".to_string()),
            input_modalities: Some(vec!["text".to_string()]),
            output_modalities: Some(vec!["image".to_string()]),
            task_classification_source: Some("test".to_string()),
            task_classification_confidence: Some(1.0),
            model_type_resolution_source: Some("test".to_string()),
            model_type_resolution_confidence: Some(1.0),
            recommended_backend: Some("diffusers".to_string()),
            runtime_engine_hints: Some(vec!["diffusers".to_string(), "pytorch".to_string()]),
            repo_id: Some("cc-nms/tiny-sd-turbo".to_string()),
            dependency_bindings: Some(vec![crate::models::DependencyBindingRef {
                binding_id: Some(stale_binding_id.to_string()),
                profile_id: Some(SD_TURBO_PROFILE_ID.to_string()),
                profile_version: Some(SD_TURBO_PROFILE_VERSION),
                binding_kind: Some("required_core".to_string()),
                backend_key: Some(SD_TURBO_BACKEND_KEY.to_string()),
                platform_selector: None,
            }]),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();

        let count = library.rebuild_index().await.unwrap();
        assert_eq!(count, 1);

        let binding_id = sd_turbo_runtime_binding_id(model_id);
        let binding = library
            .index()
            .get_model_dependency_binding(&binding_id)
            .unwrap()
            .unwrap();
        assert_eq!(binding.status, "active");

        let repaired = library.load_metadata(&model_dir).unwrap().unwrap();
        let repaired_bindings = repaired.dependency_bindings.unwrap_or_default();
        assert_eq!(repaired_bindings.len(), 1);
        assert_eq!(
            repaired_bindings[0].binding_id.as_deref(),
            Some(binding_id.as_str())
        );
        assert_ne!(
            repaired_bindings[0].binding_id.as_deref(),
            Some(stale_binding_id)
        );

        let fetched = library.get_model(model_id).await.unwrap().unwrap();
        let fetched_bindings = fetched
            .metadata
            .get("dependency_bindings")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        assert_eq!(fetched_bindings.len(), 1);
        assert_eq!(
            fetched_bindings[0]
                .get("binding_id")
                .and_then(Value::as_str),
            Some(binding_id.as_str())
        );

        let requirements = library
            .resolve_model_dependency_requirements(model_id, "linux-x86_64", Some("diffusers"))
            .await
            .unwrap();
        assert_eq!(
            requirements.validation_state,
            crate::model_library::DependencyValidationState::Resolved
        );
        assert_eq!(requirements.bindings.len(), 1);

        let initial_history = library
            .index()
            .list_dependency_binding_history(model_id)
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let repeat_count = library.rebuild_index().await.unwrap();
        let repeat_history = library
            .index()
            .list_dependency_binding_history(model_id)
            .unwrap();
        assert_eq!(repeat_count, 1);
        assert_eq!(initial_history.len(), 1);
        assert_eq!(repeat_history.len(), 1);
    }

    #[tokio::test]
    async fn test_index_model_dir_does_not_autobind_generic_diffusers_bundle() {
        let (temp_dir, library) = setup_library().await;
        let bundle_root = create_external_diffusers_bundle(temp_dir.path());
        let model_id = "diffusion/test/generic-bundle";
        let model_dir = library.build_model_path("diffusion", "test", "generic-bundle");
        std::fs::create_dir_all(model_dir.parent().unwrap()).unwrap();
        std::fs::rename(&bundle_root, &model_dir).unwrap();

        let metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some(model_id.to_string()),
            family: Some("test".to_string()),
            model_type: Some("diffusion".to_string()),
            official_name: Some("generic-bundle".to_string()),
            cleaned_name: Some("generic-bundle".to_string()),
            source_path: Some(model_dir.display().to_string()),
            entry_path: Some(model_dir.display().to_string()),
            storage_kind: Some(StorageKind::LibraryOwned),
            bundle_format: Some(crate::models::BundleFormat::DiffusersDirectory),
            pipeline_class: Some("StableDiffusionPipeline".to_string()),
            import_state: Some(crate::models::ImportState::Ready),
            validation_state: Some(AssetValidationState::Valid),
            task_type_primary: Some("text-to-image".to_string()),
            input_modalities: Some(vec!["text".to_string()]),
            output_modalities: Some(vec!["image".to_string()]),
            task_classification_source: Some("test".to_string()),
            task_classification_confidence: Some(1.0),
            model_type_resolution_source: Some("test".to_string()),
            model_type_resolution_confidence: Some(1.0),
            recommended_backend: Some("diffusers".to_string()),
            runtime_engine_hints: Some(vec!["diffusers".to_string(), "pytorch".to_string()]),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        let loaded = library.load_metadata(&model_dir).unwrap().unwrap();
        assert!(loaded
            .dependency_bindings
            .unwrap_or_default()
            .iter()
            .all(|binding| binding.profile_id.as_deref() != Some(SD_TURBO_PROFILE_ID)));
    }

    #[tokio::test]
    async fn test_delete_external_reference_preserves_external_bundle_contents() {
        let (temp_dir, library) = setup_library().await;
        install_test_mutation_authority(&temp_dir, &library);
        let external_root = temp_dir.path().join("external");
        std::fs::create_dir_all(&external_root).unwrap();
        let bundle_root = create_external_diffusers_bundle(&external_root);
        let model_id = "diffusion/stable-diffusion/tiny-sd-turbo";
        let model_dir = library.build_model_path("diffusion", "stable-diffusion", "tiny-sd-turbo");
        std::fs::create_dir_all(&model_dir).unwrap();

        let metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some(model_id.to_string()),
            family: Some("stable-diffusion".to_string()),
            model_type: Some("diffusion".to_string()),
            official_name: Some("tiny-sd-turbo".to_string()),
            cleaned_name: Some("tiny-sd-turbo".to_string()),
            source_path: Some(bundle_root.display().to_string()),
            entry_path: Some(bundle_root.display().to_string()),
            storage_kind: Some(StorageKind::ExternalReference),
            bundle_format: Some(crate::models::BundleFormat::DiffusersDirectory),
            pipeline_class: Some("StableDiffusionPipeline".to_string()),
            import_state: Some(crate::models::ImportState::Ready),
            validation_state: Some(AssetValidationState::Valid),
            task_type_primary: Some("text-to-image".to_string()),
            input_modalities: Some(vec!["text".to_string()]),
            output_modalities: Some(vec!["image".to_string()]),
            task_classification_source: Some("test".to_string()),
            task_classification_confidence: Some(1.0),
            model_type_resolution_source: Some("test".to_string()),
            model_type_resolution_confidence: Some(1.0),
            recommended_backend: Some("diffusers".to_string()),
            runtime_engine_hints: Some(vec!["diffusers".to_string(), "pytorch".to_string()]),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        library.delete_model(model_id, false).await.unwrap();

        assert!(!model_dir.exists());
        assert!(bundle_root.exists());
        assert!(bundle_root.join("model_index.json").exists());
    }

    #[tokio::test]
    async fn test_delete_model_advances_update_feed() {
        let (temp_dir, library) = setup_library().await;
        install_test_mutation_authority(&temp_dir, &library);
        let model_id = "llm/llama/delete-feed";
        let model_dir = library.build_model_path("llm", "llama", "delete-feed");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("model.safetensors"));

        let metadata = ModelMetadata {
            model_id: Some(model_id.to_string()),
            family: Some("llama".to_string()),
            model_type: Some("llm".to_string()),
            official_name: Some("delete-feed".to_string()),
            cleaned_name: Some("delete-feed".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();
        let cursor = library
            .list_model_library_updates_since(None, 100)
            .await
            .unwrap()
            .cursor;

        library.delete_model(model_id, false).await.unwrap();

        let feed = library
            .list_model_library_updates_since(Some(&cursor), 100)
            .await
            .unwrap();
        assert_eq!(feed.events.len(), 1);
        assert_eq!(feed.events[0].model_id, model_id);
        assert_eq!(
            feed.events[0].change_kind,
            ModelLibraryChangeKind::ModelRemoved
        );
        assert_eq!(feed.events[0].fact_family, ModelFactFamily::ModelRecord);
        assert_eq!(
            feed.events[0].refresh_scope,
            ModelLibraryRefreshScope::SummaryAndDetail
        );
    }

    #[tokio::test]
    async fn test_delete_model_preserves_model_retained_by_local_intent() {
        let (temp_dir, library) = setup_library().await;
        install_test_mutation_authority(&temp_dir, &library);
        let model_id = "llm/llama/retained-delete";
        let model_dir = library.build_model_path("llm", "llama", "retained-delete");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("model.safetensors"));
        let metadata = ModelMetadata {
            model_id: Some(model_id.to_string()),
            family: Some("llama".to_string()),
            model_type: Some("llm".to_string()),
            cleaned_name: Some("retained-delete".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();
        let requirement = ModelRequirement {
            selector: ModelSelector::LocalModel {
                model_ref: PumasModelRef {
                    model_id: model_id.to_string(),
                    selected_artifact_id: Some("model.safetensors".to_string()),
                    ..PumasModelRef::default()
                },
            },
            artifact: Default::default(),
            acquisition_policy: AcquisitionPolicy::LocalOnly,
        };
        library
            .index()
            .commit_intent_declaration("retained-delete-consumer", &requirement)
            .unwrap();

        let error = library
            .delete_model(model_id, false)
            .await
            .expect_err("a retained model must refuse deletion");
        assert!(matches!(error, PumasError::Validation { ref message, .. }
            if message.contains("retained by local intent")));
        assert!(model_dir.join("model.safetensors").exists());
        assert!(library.index().get(model_id).unwrap().is_some());
        assert_eq!(
            library
                .index()
                .list_intent_declarations_for_model(model_id)
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn test_update_metadata_from_hf_advances_update_feed() {
        let (_tmp, library) = setup_library().await;
        let model_id = "llm/llama/hf-refresh-feed";
        let model_dir = library.build_model_path("llm", "llama", "hf-refresh-feed");
        std::fs::create_dir_all(&model_dir).unwrap();
        write_min_safetensors(&model_dir.join("model.safetensors"));

        let metadata = ModelMetadata {
            model_id: Some(model_id.to_string()),
            family: Some("llama".to_string()),
            model_type: Some("llm".to_string()),
            official_name: Some("before-refresh".to_string()),
            cleaned_name: Some("hf-refresh-feed".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();
        let cursor = library
            .list_model_library_updates_since(None, 100)
            .await
            .unwrap()
            .cursor;

        let hf_metadata = crate::model_library::types::HfMetadataResult {
            repo_id: "owner/hf-refresh-feed".to_string(),
            official_name: Some("after-refresh".to_string()),
            family: None,
            model_type: None,
            subtype: None,
            variant: None,
            precision: None,
            tags: vec!["refreshed".to_string()],
            base_model: None,
            download_url: None,
            release_date: None,
            model_card_json: None,
            license_status: Some("mit".to_string()),
            description: None,
            match_confidence: 1.0,
            match_method: "repo_id".to_string(),
            requires_confirmation: false,
            hash_mismatch: false,
            matched_filename: None,
            pending_full_verification: false,
            fast_hash: None,
            expected_sha256: None,
        };

        library
            .update_metadata_from_hf(model_id, &hf_metadata, true)
            .await
            .unwrap();

        let feed = library
            .list_model_library_updates_since(Some(&cursor), 100)
            .await
            .unwrap();
        assert_eq!(feed.events.len(), 1);
        assert_eq!(feed.events[0].model_id, model_id);
        assert_eq!(
            feed.events[0].change_kind,
            ModelLibraryChangeKind::MetadataModified
        );
        assert_eq!(feed.events[0].fact_family, ModelFactFamily::ModelRecord);
        assert_eq!(
            feed.events[0].refresh_scope,
            ModelLibraryRefreshScope::SummaryAndDetail
        );
    }

    #[tokio::test]
    async fn test_total_size_sums_model_files() {
        let (_tmp, library) = setup_library().await;
        let first_dir = library.build_model_path("llm", "llama", "size-one");
        let second_dir = library.build_model_path("audio", "kitten", "size-two");

        std::fs::create_dir_all(&first_dir).unwrap();
        std::fs::create_dir_all(second_dir.join("nested")).unwrap();
        std::fs::write(first_dir.join("weights.gguf"), vec![0_u8; 11]).unwrap();
        std::fs::write(second_dir.join("nested").join("voice.onnx"), vec![0_u8; 7]).unwrap();
        // What Pumas saved for the model card is not part of the model.
        let media = second_dir.join(super::super::card_media::CARD_MEDIA_DIR);
        std::fs::create_dir(&media).unwrap();
        std::fs::write(media.join("image.png"), vec![0_u8; 5]).unwrap();
        library
            .save_overrides(
                &first_dir,
                &ModelOverrides {
                    version_ranges: Some(HashMap::from([(
                        "test-runtime".to_string(),
                        ">=0.0.1".to_string(),
                    )])),
                },
            )
            .await
            .unwrap();
        library
            .save_metadata(
                &first_dir,
                &ModelMetadata {
                    model_id: Some("llm/llama/size-one".to_string()),
                    model_type: Some("llm".to_string()),
                    family: Some("llama".to_string()),
                    official_name: Some("size-one".to_string()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        library
            .save_metadata(
                &second_dir,
                &ModelMetadata {
                    model_id: Some("audio/kitten/size-two".to_string()),
                    model_type: Some("audio".to_string()),
                    family: Some("kitten".to_string()),
                    official_name: Some("size-two".to_string()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        assert_eq!(library.total_size().await.unwrap(), 18);
    }

    #[tokio::test]
    async fn test_mark_lookup_failed_updates_lookup_bookkeeping() {
        let (_tmp, library) = setup_library().await;
        let model_id = "llm/llama/lookup-bookkeeping";
        let model_dir = library.build_model_path("llm", "llama", "lookup-bookkeeping");
        std::fs::create_dir_all(&model_dir).unwrap();

        library
            .save_metadata(
                &model_dir,
                &ModelMetadata {
                    model_id: Some(model_id.to_string()),
                    model_type: Some("llm".to_string()),
                    family: Some("llama".to_string()),
                    official_name: Some("lookup-bookkeeping".to_string()),
                    lookup_attempts: Some(2),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        library.mark_lookup_failed(model_id).await.unwrap();

        let updated = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(updated.lookup_attempts, Some(3));
        assert!(updated.last_lookup_attempt.is_some());
    }

    #[tokio::test]
    async fn test_get_model_refreshes_external_validation_to_degraded() {
        let (temp_dir, library) = setup_library().await;
        let external_root = temp_dir.path().join("external");
        std::fs::create_dir_all(&external_root).unwrap();
        let bundle_root = create_external_diffusers_bundle(&external_root);
        let model_id = "diffusion/stable-diffusion/tiny-sd-turbo";
        let model_dir = library.build_model_path("diffusion", "stable-diffusion", "tiny-sd-turbo");
        std::fs::create_dir_all(&model_dir).unwrap();

        let metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some(model_id.to_string()),
            family: Some("stable-diffusion".to_string()),
            model_type: Some("diffusion".to_string()),
            official_name: Some("tiny-sd-turbo".to_string()),
            cleaned_name: Some("tiny-sd-turbo".to_string()),
            source_path: Some(bundle_root.display().to_string()),
            entry_path: Some(bundle_root.display().to_string()),
            storage_kind: Some(StorageKind::ExternalReference),
            bundle_format: Some(crate::models::BundleFormat::DiffusersDirectory),
            pipeline_class: Some("StableDiffusionPipeline".to_string()),
            import_state: Some(crate::models::ImportState::Ready),
            validation_state: Some(AssetValidationState::Valid),
            task_type_primary: Some("text-to-image".to_string()),
            input_modalities: Some(vec!["text".to_string()]),
            output_modalities: Some(vec!["image".to_string()]),
            task_classification_source: Some("test".to_string()),
            task_classification_confidence: Some(1.0),
            model_type_resolution_source: Some("test".to_string()),
            model_type_resolution_confidence: Some(1.0),
            recommended_backend: Some("diffusers".to_string()),
            runtime_engine_hints: Some(vec!["diffusers".to_string(), "pytorch".to_string()]),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        std::fs::remove_dir_all(&bundle_root).unwrap();

        let record = library.get_model(model_id).await.unwrap().unwrap();
        assert_eq!(
            record
                .metadata
                .get("validation_state")
                .and_then(Value::as_str),
            Some("degraded")
        );
    }

    #[tokio::test]
    async fn test_rebuild_index_refreshes_external_validation_to_degraded() {
        let (temp_dir, library) = setup_library().await;
        let external_root = temp_dir.path().join("external");
        std::fs::create_dir_all(&external_root).unwrap();
        let bundle_root = create_external_diffusers_bundle(&external_root);
        let model_id = "diffusion/stable-diffusion/tiny-sd-turbo";
        let model_dir = library.build_model_path("diffusion", "stable-diffusion", "tiny-sd-turbo");
        std::fs::create_dir_all(&model_dir).unwrap();

        let metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some(model_id.to_string()),
            family: Some("stable-diffusion".to_string()),
            model_type: Some("diffusion".to_string()),
            official_name: Some("tiny-sd-turbo".to_string()),
            cleaned_name: Some("tiny-sd-turbo".to_string()),
            source_path: Some(bundle_root.display().to_string()),
            entry_path: Some(bundle_root.display().to_string()),
            storage_kind: Some(StorageKind::ExternalReference),
            bundle_format: Some(crate::models::BundleFormat::DiffusersDirectory),
            pipeline_class: Some("StableDiffusionPipeline".to_string()),
            import_state: Some(crate::models::ImportState::Ready),
            validation_state: Some(AssetValidationState::Valid),
            task_type_primary: Some("text-to-image".to_string()),
            input_modalities: Some(vec!["text".to_string()]),
            output_modalities: Some(vec!["image".to_string()]),
            task_classification_source: Some("test".to_string()),
            task_classification_confidence: Some(1.0),
            model_type_resolution_source: Some("test".to_string()),
            model_type_resolution_confidence: Some(1.0),
            recommended_backend: Some("diffusers".to_string()),
            runtime_engine_hints: Some(vec!["diffusers".to_string(), "pytorch".to_string()]),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();

        std::fs::remove_dir_all(&bundle_root).unwrap();

        let rebuilt = library.rebuild_index().await.unwrap();
        assert_eq!(rebuilt, 1);

        let refreshed = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(
            refreshed.validation_state,
            Some(AssetValidationState::Degraded)
        );
    }

    #[tokio::test]
    async fn test_index_model_dir_refreshes_external_validation_to_degraded() {
        let (temp_dir, library) = setup_library().await;
        let external_root = temp_dir.path().join("external");
        std::fs::create_dir_all(&external_root).unwrap();
        let bundle_root = create_external_diffusers_bundle(&external_root);
        let model_id = "diffusion/stable-diffusion/tiny-sd-turbo";
        let model_dir = library.build_model_path("diffusion", "stable-diffusion", "tiny-sd-turbo");
        std::fs::create_dir_all(&model_dir).unwrap();

        let metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some(model_id.to_string()),
            family: Some("stable-diffusion".to_string()),
            model_type: Some("diffusion".to_string()),
            official_name: Some("tiny-sd-turbo".to_string()),
            cleaned_name: Some("tiny-sd-turbo".to_string()),
            source_path: Some(bundle_root.display().to_string()),
            entry_path: Some(bundle_root.display().to_string()),
            storage_kind: Some(StorageKind::ExternalReference),
            bundle_format: Some(crate::models::BundleFormat::DiffusersDirectory),
            pipeline_class: Some("StableDiffusionPipeline".to_string()),
            import_state: Some(crate::models::ImportState::Ready),
            validation_state: Some(AssetValidationState::Valid),
            task_type_primary: Some("text-to-image".to_string()),
            input_modalities: Some(vec!["text".to_string()]),
            output_modalities: Some(vec!["image".to_string()]),
            task_classification_source: Some("test".to_string()),
            task_classification_confidence: Some(1.0),
            model_type_resolution_source: Some("test".to_string()),
            model_type_resolution_confidence: Some(1.0),
            recommended_backend: Some("diffusers".to_string()),
            runtime_engine_hints: Some(vec!["diffusers".to_string(), "pytorch".to_string()]),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();

        std::fs::remove_dir_all(&bundle_root).unwrap();

        library.index_model_dir(&model_dir).await.unwrap();

        let refreshed = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(
            refreshed.validation_state,
            Some(AssetValidationState::Degraded)
        );
    }

    #[test]
    fn primary_model_file_is_never_a_larger_projector() {
        let temp_dir = TempDir::new().unwrap();
        let model_dir = temp_dir.path();
        std::fs::write(model_dir.join("embeddinggemma-2-Q8_0.gguf"), vec![0u8; 16]).unwrap();
        std::fs::write(model_dir.join("mmproj-Q8_0.gguf"), vec![0u8; 64]).unwrap();
        assert_eq!(
            find_primary_model_file(model_dir),
            Some(model_dir.join("embeddinggemma-2-Q8_0.gguf"))
        );
        // A directory holding only a projector still reports it.
        std::fs::remove_file(model_dir.join("embeddinggemma-2-Q8_0.gguf")).unwrap();
        assert_eq!(
            find_primary_model_file(model_dir),
            Some(model_dir.join("mmproj-Q8_0.gguf"))
        );
    }

    #[tokio::test]
    async fn a_hash_recorded_for_the_former_largest_primary_still_verifies() {
        let (_temp, library) = setup_library().await;
        let model_dir = library.build_model_path("audio", "whisper", "whisper-tiny");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("model.safetensors"), vec![1u8; 60]).unwrap();
        std::fs::write(model_dir.join("pytorch_model.bin"), vec![2u8; 64]).unwrap();
        let hash_of =
            |name: &str| crate::model_library::compute_sha256(model_dir.join(name)).unwrap();
        let with_hash = |sha256: String| ModelMetadata {
            hashes: Some(crate::models::ModelHashes {
                sha256: Some(sha256),
                ..Default::default()
            }),
            ..Default::default()
        };
        // Recorded before safe formats outranked pickle: the pickle's hash.
        assert_eq!(
            verify_model_hash(
                &library,
                &model_dir,
                &with_hash(hash_of("pytorch_model.bin"))
            ),
            Ok(true)
        );
        assert_eq!(
            verify_model_hash(
                &library,
                &model_dir,
                &with_hash(hash_of("model.safetensors"))
            ),
            Ok(true)
        );
        assert_eq!(
            verify_model_hash(&library, &model_dir, &with_hash("0".repeat(64))),
            Ok(false)
        );
    }

    #[test]
    fn primary_model_file_prefers_safe_weights_over_a_larger_pickle() {
        // A full Transformers repository (openai/whisper-tiny) ships the same
        // weights as safetensors and as a slightly larger pickle.
        let temp_dir = TempDir::new().unwrap();
        let model_dir = temp_dir.path();
        std::fs::write(model_dir.join("model.safetensors"), vec![0u8; 60]).unwrap();
        std::fs::write(model_dir.join("pytorch_model.bin"), vec![0u8; 64]).unwrap();
        assert_eq!(
            find_primary_model_file(model_dir),
            Some(model_dir.join("model.safetensors"))
        );
        // Only pickle weights: the pickle is the primary.
        std::fs::remove_file(model_dir.join("model.safetensors")).unwrap();
        assert_eq!(
            find_primary_model_file(model_dir),
            Some(model_dir.join("pytorch_model.bin"))
        );
        assert!(
            crate::model_library::primary_file_key("model.gguf", 1)
                > crate::model_library::primary_file_key("model.ckpt", 1 << 40)
        );
        assert!(
            crate::model_library::primary_file_key("model.pt", 1)
                > crate::model_library::primary_file_key("tokenizer.json", 1 << 40)
        );
    }
}
