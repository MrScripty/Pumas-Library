//! Model Library - Manages canonical model storage, metadata, and HuggingFace integration.
//!
//! This module provides the core model management functionality:
//! - Local model registry with JSON metadata persistence
//! - Model import with content-based type detection
//! - HuggingFace search, download, and metadata lookup
//! - Model mapping to application directories via symlinks/hardlinks
//! - Full-text search via SQLite FTS5 integration
//!
//! # Architecture
//!
//! ```text
//! ModelLibrary (Registry)
//!     │
//!     ├── ModelImporter - Import local files with hash verification
//!     │
//!     ├── ModelMapper - Link models to app directories
//!     │
//!     ├── HuggingFaceClient - Search/download/metadata
//!     │
//!     └── ModelIndex (FTS5) - Full-text search
//! ```

pub(crate) mod artifact_identity;
mod artifact_load_target;
pub(crate) mod card_assets;
pub(crate) mod card_media;
mod card_svg;
pub(crate) mod companion_files;
pub use card_assets::{CardAssetContent, OpenedCardAsset};
pub use card_media::CardMediaLimits;
pub mod components;
pub mod declarations;
mod dependencies;
pub(crate) mod dependency_pins;
pub(crate) mod diffusers_pipeline;
mod directory_import;
mod download_recovery;
pub(crate) mod source_identification;
#[cfg(windows)]
pub(crate) use download_recovery::volume_from_uuid;
pub(crate) use download_recovery::STABLE_VOLUME;
#[cfg(unix)]
pub(crate) use download_recovery::{current_stable_volume, recorded_volume, stable_volume};
mod download_resolution;
pub use download_resolution::{
    DownloadLocalAcceptance, DownloadLocalCandidate, DownloadLocationReport,
    DownloadLocationStatus, DownloadResolutionRequest,
};
pub mod download_store;
mod external_assets;
mod hashing;
mod hf;
#[cfg(test)]
pub(crate) use hf::download_transport_builder;
pub(crate) use hf::{DownloadInvocationContext, DownloadPlace, HF_HUB_BASE};
mod basalt_pack;
pub(crate) use hf::FileToDownload as SelectedDownloadFile;
pub(crate) use package_selection::is_weight_index;
mod hf_cache;
mod identifier;
mod importer;
mod library;
pub(crate) mod library_activity;
mod link_registry;
mod mapper;
pub mod merge;
mod metadata_v2;
pub(crate) mod model_card;
mod model_type_resolver;
mod mutation_authority;
mod naming;
mod package_facts;
mod package_selection;
pub(crate) mod part_files;
pub mod parts;
mod read_only;
pub mod sharding;
mod task_signature;
#[cfg(feature = "test-support")]
pub mod test_support;
mod types;
pub mod voices;
pub mod volumes;
mod watcher;

pub(crate) use artifact_identity::versioned_architecture_family_from_text;
pub use artifact_identity::{
    apply_download_artifact_metadata, infer_architecture_family_for_download,
    normalize_architecture_family, normalize_artifact_path_slug, ArtifactSelectionKind,
    SelectedArtifactIdentity,
};
pub use dependencies::{
    DependencyPinAuditBindingIssue, DependencyPinAuditProfileIssue, DependencyPinAuditReport,
    DependencyValidationError, DependencyValidationErrorScope, DependencyValidationState,
    ModelDependencyBindingRequirements, ModelDependencyRequiredPin, ModelDependencyRequirement,
    ModelDependencyRequirementsResolution, DEPENDENCY_CONTRACT_VERSION,
};
pub use directory_import::classify_import_path;
pub use download_recovery::{
    assess_download_recovery, issue_download_recovery_ticket, DownloadRecoveryAssessment,
    DownloadRecoveryModelId, DownloadRecoveryTicket, DownloadRecoveryToken,
    DownloadRecoveryUnavailable,
};
pub(crate) use download_recovery::{
    canonical_managed_model_dir, library_id_at, verify_download_recovery_ticket,
    DownloadDestinationRoot, DownloadRecoveryDestination, DownloadRecoveryVerification,
    RecoveryDownloadAdmission, RootExecutionGrant, VerifiedDownloadRecovery,
};
pub use download_store::{DownloadPersistence, DownloadVolume};
pub(crate) use external_assets::get_diffusers_bundle_lookup_hints;
pub use external_assets::{get_diffusers_component_manifest, MODEL_EXECUTION_CONTRACT_VERSION};
pub use hashing::{compute_dual_hash, compute_fast_hash, compute_sha256, DualHash};
pub(crate) use hf::gguf_header::GgufHeaderEvidence;
#[cfg(test)]
pub(crate) use hf::gguf_header::{HttpGgufHeaderReader, ScriptedGgufHeaderReader};
pub(crate) use hf::IntentDownloadObservation;
pub(crate) use hf::{
    companion_plan_key, file_quant_token, place_companions, CompanionBackfillTarget,
    CompanionFetchPlan, CompanionPlanOutcome, LocalWeight, COMPANION_STAGE_PREFIX,
};
pub use hf::{
    AuxFilesCompleteCallback, AuxFilesCompleteInfo, DownloadCompletionCallback,
    DownloadCompletionInfo, HfAuthStatus, HfLegacyTokenFile, HuggingFaceClient,
};
pub use hf_cache::{
    CacheStats, CachedRepoDetails, HfCacheConfig, HfSearchCache, HF_CACHE_DEFAULT_MAX_BYTES,
};
pub use identifier::{extract_gguf_metadata, identify_model_type, ModelTypeInfo};
#[cfg(feature = "s3")]
pub(crate) use importer::publication::AcquiredPublication;
#[cfg(feature = "s3")]
pub(crate) use importer::DownloadHints;
#[cfg(feature = "s3")]
pub(crate) use importer::StagedDownloadSpec;
pub(crate) use importer::{apply_pipeline_task_semantics, SourceDeclarations, TEMP_IMPORT_PREFIX};
pub use importer::{
    AcquiredGgufVisionSpec, AcquiredGgufVisionTask, InPlaceImportSpec, IncompleteShardRecovery,
    InterruptedDownload, MissingShardRange, ModelImporter, OrphanScanResult, ShardIndexDiscovery,
    ShardModelDiscovery, ShardRecoveryDiagnostic, ShardRecoveryDiagnosticKind,
    ShardRecoveryDiscovery, ShardSetDiscovery, ShardSetDiscoveryStatus,
};
#[cfg(test)]
pub(crate) use library::is_weak_category_source;
pub use library::license_status_unresolved;
pub(crate) use library::MetadataRewrite;
pub(crate) use library::{has_download_leftovers, has_importable_model_files};
pub use library::{
    ConsistencyBlockCode, ConsistencyRepair, ConsistencyRepairAction, ConsistencyRepairOutcome,
    DownloadWithoutModel, LibraryConsistencyReport, MisfiledModel,
    LIBRARY_CONSISTENCY_CONTRACT_VERSION,
};
pub use library::{
    MetadataProjectionCleanupDryRunItem, MetadataProjectionCleanupDryRunReport,
    MetadataProjectionCleanupExecutionReport, MigrationDryRunItem, MigrationDryRunReport,
    MigrationExecutionItem, MigrationExecutionReport, MigrationPlannedMove,
    MigrationReportArtifact, ModelLibrary, ModelLibraryUpdateSubscriber,
    PackageFactsCacheMigrationDryRunItem, PackageFactsCacheMigrationDryRunReport,
    PackageFactsCacheMigrationExecutionItem, PackageFactsCacheMigrationExecutionReport,
    PackageFactsCacheMigrationPlannedWork, PackageFactsCacheMigrationValidationReport,
    ReclassifyResult, RetainedImportOutcome,
};
pub(crate) use library::{ReclassifyPlacement, ScanReclassification};
pub use link_registry::LinkRegistry;
pub use mapper::ModelMapper;
pub use merge::{LibraryMerger, MergeResult};
pub use metadata_v2::{
    normalize_recommended_backend, normalize_review_reasons, push_review_reason,
    validate_metadata_v2, validate_metadata_v2_with_index,
};
pub(crate) use model_type_resolver::resolve_model_type_with_rules_named;
pub use model_type_resolver::{
    resolve_model_type_from_huggingface_evidence, resolve_model_type_with_rules,
    ModelTypeResolution,
};
pub(crate) use mutation_authority::{CustodyRefusal, MutationTargets, ANOTHER_MODELS_FOLDER};
pub use naming::normalize_name;
#[cfg(test)]
pub(crate) use package_facts::gguf::test_gguf_with_string_keys;
#[cfg(test)]
pub(crate) use package_facts::gguf::LayerBytes;
pub(crate) use package_facts::gguf::{
    gguf_chat_template_thinking, gguf_declares_decision_head, gguf_layout,
    gguf_package_has_ranking_head, gguf_serving_facts, gguf_tensor_placement, is_primary_gguf_name,
    probe_gguf_decision_head, GgufDecisionHeadProbe, GgufLayout, GgufTensorPlacement,
    MAX_GGUF_METADATA_PREFIX_BYTES,
};
pub use read_only::PumasReadOnlyLibrary;
pub use task_signature::{
    normalize_task_signature, NormalizedTaskSignature, TaskNormalizationStatus,
};
pub use types::*;
pub use volumes::{
    CheckVolumeOutcome, DismissFoundVolumeOutcome, ForgetVolumeOutcome, FoundLeftOut, FoundModel,
    FoundModelFile, FoundModelFileState, FoundVolume, FoundVolumeCode, FoundVolumeContents,
    FoundVolumeKind, FoundVolumeOwner, FoundVolumeSearch, FoundVolumeSearchState, HeldBackModel,
    KeptModel, LibraryVolume, LibraryVolumeIssue, LibraryVolumeIssueCode, LibraryVolumeKind,
    LibraryVolumeState, LibraryVolumesReport, MainDriveMarker, MainDriveMarkerState,
    ModelMoveDirection, ModelMoveOutcome, ModelMovePhase, ModelMoveStatus, ModelPlacement,
    ModelPlacementState, MountSource, OpenFoundVolumeOutcome, RegisterVolumeOutcome,
    UncheckedDrive, UnregisterVolumeOutcome, VolumeCompletion, VolumeOfflineCategory,
    VolumeOfflineCode, VolumeRecordsChoice, VolumeRecordsOutcome, VolumeRefusal, VolumeRefusalCode,
    LIBRARY_VOLUMES_CONTRACT_VERSION, PRIMARY_VOLUME_ID,
};
pub use watcher::{ChangeCallback, ModelLibraryWatcher};

/// Model-file extensions recognized by library discovery, import and recovery.
pub(crate) const MODEL_FILE_EXTENSIONS: &[&str] = &[
    "gguf",
    "safetensors",
    "pt",
    "pth",
    "ckpt",
    "bin",
    "onnx",
    "basalt",
];

/// Weight formats that load by executing Python pickle code. Runtimes refuse
/// them when the same weights exist in a safe format.
const PICKLE_WEIGHT_EXTENSIONS: &[&str] = &["bin", "pt", "pth", "ckpt"];

/// The key that picks a package's primary weight file: the greatest key
/// wins. A safe weight format (safetensors, GGUF, ONNX, Basalt) outranks a
/// pickle-based one, which outranks any other file; within a tier the larger
/// file wins. A repository that ships `model.safetensors` beside
/// `pytorch_model.bin` is recorded with the safetensors file as its primary.
/// Every place that names a primary file or attributes its digest uses this
/// key, so they agree.
pub(crate) fn primary_file_key(name: &str, size: u64) -> (u8, u64) {
    let extension = std::path::Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let tier = if PICKLE_WEIGHT_EXTENSIONS.contains(&extension.as_str()) {
        1
    } else if MODEL_FILE_EXTENSIONS.contains(&extension.as_str()) {
        2
    } else {
        0
    };
    (tier, size)
}
