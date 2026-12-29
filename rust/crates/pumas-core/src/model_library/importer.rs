//! Model importer with atomic operations and hash verification.
//!
//! Handles importing local model files into the canonical library structure
//! with content-based type detection and integrity verification.

use crate::error::{PumasError, Result};
use crate::model_library::artifact_identity::{
    apply_download_artifact_metadata_at_revision, keep_recorded_artifact_identity,
    keep_recorded_download_facts, recorded_source_matches, DownloadRevision,
};
use crate::model_library::card_media::is_model_content;
use crate::model_library::external_assets::{
    build_diffusers_bundle_metadata, build_external_diffusers_metadata,
    validate_diffusers_directory_for_import, DiffusersBundleMetadataSpec,
    DiffusersValidationResult,
};
use crate::model_library::hashing::{compute_dual_hash, DualHash};
use crate::model_library::identifier::{identify_model_type, ModelTypeInfo};
use crate::model_library::library::ModelLibrary;
use crate::model_library::mutation_authority::owned_mutation_outcome;
use crate::model_library::mutation_authority::{
    CustodyRefusal, ModelFinalImportCapability, ModelPartialImportCapability,
};
use crate::model_library::naming::{normalize_filename, normalize_name};
use crate::model_library::sharding;
use crate::model_library::types::{
    BatchImportProgress, ExternalDiffusersImportSpec, HuggingFaceEvidence, ImportStage,
    ModelFileInfo, ModelHashes, ModelImportResult, ModelImportSpec, ModelMetadata, ModelType,
    SecurityTier,
};
use crate::model_library::volumes::placement::is_payload_file;
use crate::model_library::{
    normalize_artifact_path_slug, normalize_task_signature, push_review_reason,
    resolve_model_type_with_rules, validate_metadata_v2_with_index, AuxFilesCompleteInfo,
    DownloadCompletionInfo, ModelTypeResolution, SelectedArtifactIdentity, TaskNormalizationStatus,
};
use crate::models::resolve_inference_settings;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Known dLLM (diffusion LLM) model types from config.json.
pub(crate) const DLLM_MODEL_TYPES: &[&str] = &["llada", "mdlm", "dream", "mercury", "sedd"];

/// Detect dLLM (diffusion LLM) subtype from config.json.
///
/// Returns true if config.json indicates this is a diffusion language model.
pub(crate) fn detect_dllm_from_config_json(model_dir: &Path) -> bool {
    let config_path = model_dir.join("config.json");
    let config_str = match std::fs::read_to_string(&config_path) {
        Ok(s) => s,
        Err(_) => return false,
    };
    let config: serde_json::Value = match serde_json::from_str(&config_str) {
        Ok(v) => v,
        Err(_) => return false,
    };

    // Check model_type field for known dLLM architectures
    if let Some(model_type) = config.get("model_type").and_then(|v| v.as_str()) {
        if DLLM_MODEL_TYPES.contains(&model_type) {
            return true;
        }
    }

    // Check for diffusion-specific configuration fields
    if config.get("parameterization").and_then(|v| v.as_str()) == Some("subs") {
        return true;
    }
    if config.get("denoising_steps").is_some() || config.get("noise_schedule").is_some() {
        return true;
    }

    false
}
use tokio::sync::mpsc;
use walkdir::WalkDir;

/// Prefix for temporary import directories.
pub(crate) const TEMP_IMPORT_PREFIX: &str = ".tmp_import_";

mod acquired;
mod acquired_vision;
mod acquired_vision_gguf;
pub use acquired_vision::{AcquiredGgufVisionSpec, AcquiredGgufVisionTask};
#[cfg(test)]
mod acquisition_integration_tests;
#[cfg(test)]
mod admission_tests;
pub(super) mod publication;
mod recovery;
mod staged_download;
mod staging;
pub(crate) use staged_download::DownloadHints;

/// What the source repository of a copied import declares about it, fetched
/// the way a download of that repository fetches it: its task tag, the
/// Hugging Face evidence, and its card, license, date and URL. A copy that
/// names its repository is classified and recorded from these exactly as a
/// download of the repository is.
#[derive(Clone, Debug, Default)]
pub(crate) struct SourceDeclarations {
    pub pipeline_tag: Option<String>,
    pub evidence: Option<HuggingFaceEvidence>,
    pub model_card_json: Option<String>,
    pub license: Option<String>,
    pub release_date: Option<String>,
    pub download_url: Option<String>,
    /// Why the repository could not be read, when it could not. The import
    /// is then classified from its files alone and carries this reason.
    pub unavailable: Option<String>,
}

impl SourceDeclarations {
    /// A lookup that could not read the repository, with its reason.
    pub(crate) fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            unavailable: Some(reason.into()),
            ..Self::default()
        }
    }
}

/// Record a package's category and task from one classification: the
/// resolved category and its evidence, the source task tag and Hugging Face
/// evidence, and the task those imply. Downloads, in-place and copied
/// imports all record through here, so they agree on every classification
/// field.
pub(super) fn apply_source_classification(
    index: &crate::index::ModelIndex,
    metadata: &mut ModelMetadata,
    pipeline_tag: Option<String>,
    evidence: Option<HuggingFaceEvidence>,
    resolution: &ModelTypeResolution,
) -> Result<()> {
    metadata.model_type = Some(resolution.model_type.as_str().to_string());
    metadata.pipeline_tag = pipeline_tag;
    metadata.huggingface_evidence = evidence;
    metadata.model_type_resolution_source = Some(resolution.source.clone());
    metadata.model_type_resolution_confidence = Some(resolution.confidence);
    metadata.metadata_needs_review = Some(false);
    metadata.review_reasons = Some(Vec::new());
    metadata.review_status = Some("not_required".to_string());

    apply_pipeline_task_semantics(index, metadata, true)?;

    for reason in &resolution.review_reasons {
        push_review_reason(metadata, reason);
    }
    if !resolution.review_reasons.is_empty() {
        metadata.metadata_needs_review = Some(true);
        metadata.review_status = Some("pending".to_string());
    }
    Ok(())
}
#[cfg(feature = "s3")]
pub(crate) use staged_download::StagedDownloadSpec;

fn join_validation_errors(errors: &[crate::models::AssetValidationError]) -> String {
    errors
        .iter()
        .map(|error| error.message.as_str())
        .collect::<Vec<_>>()
        .join("; ")
}

fn parse_model_card_json(
    model_card_json: Option<&str>,
) -> Option<std::collections::HashMap<String, serde_json::Value>> {
    let raw = model_card_json?.trim();
    if raw.is_empty() {
        return None;
    }

    match serde_json::from_str::<std::collections::HashMap<String, serde_json::Value>>(raw) {
        Ok(card) if !card.is_empty() => Some(card),
        Ok(_) => None,
        Err(err) => {
            tracing::warn!("Failed to parse stored model card JSON: {}", err);
            None
        }
    }
}

async fn path_exists(path: &Path) -> Result<bool> {
    tokio::fs::try_exists(path)
        .await
        .map_err(|err| PumasError::io_with_path(err, path))
}

async fn path_is_dir(path: &Path) -> Result<bool> {
    match tokio::fs::metadata(path).await {
        Ok(metadata) => Ok(metadata.is_dir()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(PumasError::io_with_path(err, path)),
    }
}

async fn resolve_model_type_with_rules_async(
    library: Arc<ModelLibrary>,
    model_dir: PathBuf,
    pipeline_tag: Option<String>,
    model_type_hint: Option<String>,
    huggingface_evidence: Option<HuggingFaceEvidence>,
) -> Result<crate::model_library::ModelTypeResolution> {
    let index = library.index().clone();
    library
        .run_import_read("resolve imported model type", move || {
            resolve_model_type_with_rules(
                &index,
                &model_dir,
                pipeline_tag.as_deref(),
                model_type_hint.as_deref(),
                huggingface_evidence.as_ref(),
            )
        })
        .await
        .map_err(|err| {
            PumasError::Other(format!(
                "Failed to join in-place model-type resolution task: {}",
                err
            ))
        })?
}

async fn load_model_metadata_or_default(
    library: Arc<ModelLibrary>,
    model_dir: PathBuf,
) -> Result<ModelMetadata> {
    let execution = library.clone();
    execution
        .run_import_blocking("load importer metadata", move || {
            Ok(library.load_metadata(&model_dir)?.unwrap_or_default())
        })
        .await
        .map_err(|err| {
            PumasError::Other(format!(
                "Failed to join importer metadata load task: {}",
                err
            ))
        })?
}

/// Model importer for bringing local files into the library.
///
/// Features:
/// - Atomic import using temporary directories
/// - Content-based type detection (GGUF, Safetensors, etc.)
/// - Dual hash computation (SHA256 + BLAKE3)
/// - Sharded model set detection
/// - Progress reporting
#[derive(Clone)]
pub struct ModelImporter {
    /// Reference to the model library
    library: Arc<ModelLibrary>,
    #[cfg(test)]
    import_hook: Option<staging::ImportHook>,
}

/// A finalized download is a download whatever its transport: Hugging Face
/// carries a repo ID, other sources (S3) finalize through `FinalizeDownload`.
fn in_place_match_source(spec: &InPlaceImportSpec, mode: InPlaceImportMode) -> &'static str {
    if spec.repo_id.is_some() || mode == InPlaceImportMode::FinalizeDownload {
        "download"
    } else {
        "orphan_recovery"
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InPlaceImportMode {
    PreserveExisting,
    FinalizeDownload,
}

/// Record the model card, license and code stored in `model_dir`. A pinned
/// download records each file's source URL at its commit. Identity fields are
/// not touched.
async fn record_stored_companions(
    library: &ModelLibrary,
    model_dir: &Path,
    metadata: ModelMetadata,
    repo_id: Option<&str>,
    revision: &DownloadRevision,
) -> Result<ModelMetadata> {
    let source = companion_source(repo_id, revision);
    let model_dir = model_dir.to_path_buf();
    library
        .run_import_read("record stored companion files", move || {
            record_stored_companions_blocking(&model_dir, metadata, source.as_ref())
        })
        .await
}

fn companion_source(
    repo_id: Option<&str>,
    revision: &DownloadRevision,
) -> Option<super::companion_files::CompanionSource> {
    repo_id
        .zip(revision.as_persisted())
        .map(
            |(repo_id, commit)| super::companion_files::CompanionSource {
                repo_id: repo_id.to_string(),
                revision: commit.to_string(),
            },
        )
}

/// Blocking body of [`record_stored_companions`]. `model_dir` is where the
/// files are read; the recorded references are relative to it.
fn record_stored_companions_blocking(
    model_dir: &Path,
    metadata: ModelMetadata,
    source: Option<&super::companion_files::CompanionSource>,
) -> ModelMetadata {
    // Best effort: an unreadable card or license must not fail the import of
    // the weights it travels with. The record is retried by the companion
    // backfill, which reports its own reasons.
    let mut recorded = metadata.clone();
    match super::companion_files::scan_companions(model_dir).and_then(|inventory| {
        super::companion_files::record_companions(model_dir, &mut recorded, &inventory, source)
    }) {
        Ok(_) => recorded,
        Err(error) => {
            tracing::warn!(
                "Could not record the model card, license or code stored in {}: {error}",
                model_dir.display()
            );
            metadata
        }
    }
}

/// Facts a finalized download of a diffusers bundle records over the
/// layout-derived base record.
fn apply_bundle_download_finalization(
    metadata: &mut ModelMetadata,
    spec: &InPlaceImportSpec,
    revision: &DownloadRevision,
) {
    metadata.huggingface_evidence = spec.huggingface_evidence.clone();
    metadata.release_date = spec.release_date.clone();
    metadata.download_url = spec.download_url.clone();
    metadata.model_card = parse_model_card_json(spec.model_card_json.as_deref());
    metadata.license_status = spec
        .license_status
        .clone()
        .or_else(|| Some("license_unknown".into()));
    if let Some(request) = &spec.download_request {
        apply_download_artifact_metadata_at_revision(
            metadata,
            request,
            spec.huggingface_evidence.as_ref(),
            revision,
        );
    }
}

/// Facts an in-place import records over the file-derived base record:
/// provenance, the package's declarations, the model-type resolution and the
/// task semantics. A download from a source other than the Hub records the
/// facts its own files declare.
fn apply_in_place_facts(
    index: &crate::index::ModelIndex,
    metadata: &mut ModelMetadata,
    spec: &InPlaceImportSpec,
    mode: InPlaceImportMode,
    revision: &DownloadRevision,
    resolved_model_type: &ModelTypeResolution,
) -> Result<()> {
    // Tag the match source based on origin
    metadata.match_source = Some(in_place_match_source(spec, mode).to_string());

    // Persist download provenance and HF metadata. A record whose
    // repository is known has nothing left to look up online.
    metadata.repo_id = spec.repo_id.clone();
    metadata.pending_online_lookup = Some(spec.repo_id.is_none());
    if spec.download_request.is_some() {
        metadata.family = Some(spec.family.clone());
    }
    metadata.expected_files = spec.expected_files.clone();
    if let Some(download_request) = spec.download_request.as_ref() {
        apply_download_artifact_metadata_at_revision(
            metadata,
            download_request,
            spec.huggingface_evidence.as_ref(),
            revision,
        );
    } else if mode == InPlaceImportMode::FinalizeDownload {
        let evidence = spec.huggingface_evidence.as_ref();
        metadata.config_model_type = evidence.and_then(|value| value.config_model_type.clone());
        metadata.architecture_family = Some(
            crate::model_library::artifact_identity::infer_architecture_family(
                evidence,
                &[Some(spec.official_name.as_str())],
                &spec.family,
            ),
        );
    }
    metadata.release_date = spec.release_date.clone();
    metadata.download_url = spec.download_url.clone();
    metadata.model_card = parse_model_card_json(spec.model_card_json.as_deref());
    metadata.license_status = spec
        .license_status
        .clone()
        .or_else(|| Some("license_unknown".to_string()));
    apply_source_classification(
        index,
        metadata,
        spec.pipeline_tag.clone(),
        spec.huggingface_evidence.clone(),
        resolved_model_type,
    )?;
    if let Some(reason) = spec.source_unavailable.as_deref() {
        record_source_unavailable(metadata, reason);
    }
    Ok(())
}

/// A record classified from its files alone because its repository could not
/// be read says why, and waits for review and the online lookup.
pub(super) fn record_source_unavailable(metadata: &mut ModelMetadata, reason: &str) {
    push_review_reason(
        metadata,
        &format!("source-declarations-unavailable: {reason}"),
    );
    metadata.metadata_needs_review = Some(true);
    metadata.review_status = Some("pending".to_string());
}

impl ModelImporter {
    /// Create a new model importer.
    ///
    /// # Arguments
    ///
    /// * `library` - Reference to the model library
    pub fn new(library: Arc<ModelLibrary>) -> Self {
        Self {
            library,
            #[cfg(test)]
            import_hook: None,
        }
    }

    pub(crate) fn library(&self) -> &Arc<ModelLibrary> {
        &self.library
    }

    /// Import a single model file or directory.
    ///
    /// This is the main entry point for importing local models.
    /// Requires the lifecycle-owned library supplied by `PumasApi` (or its
    /// language binding). Standalone copied imports return `PumasError::Config`.
    /// Before admission, dropping the future has no effects. After admission,
    /// dropping it cancels observation only: the finite import settles under
    /// its runtime owner. Unpublished failures clean only the held workspace;
    /// observed custody loss retains it with an explicit error. Published
    /// outputs are never rolled back for indexing or confirmation failures.
    ///
    /// # Arguments
    ///
    /// * `spec` - Import specification with path and metadata hints
    pub async fn import(&self, spec: &ModelImportSpec) -> Result<ModelImportResult> {
        self.import_owned(spec, None, None).await
    }

    /// [`Self::import`] for a copy whose source repository's declarations
    /// were fetched: it is classified and recorded from them as a download of
    /// that repository is.
    pub(crate) async fn import_with_source(
        &self,
        spec: &ModelImportSpec,
        source: Option<SourceDeclarations>,
    ) -> Result<ModelImportResult> {
        self.import_owned(spec, None, source).await
    }

    /// Copy one verified GGUF input into the model library under the current
    /// acquisition worker. `spec.path` must be its exact selected logical path,
    /// not a filesystem location. Input bytes come only from the verified
    /// descriptor, and the existing copied-import owner settles model readiness.
    /// Call from the acquisition publish callback after receipt issuance, with
    /// its payload equal to this serialized spec. The current issued receipt is
    /// checked before effects; the caller still owns output reconciliation.
    pub async fn import_acquired_gguf(
        &self,
        acquired: &crate::acquisition::AcquiredArtifactUse,
        receipt: &crate::acquisition::AcquisitionConsumerReceipt,
        spec: &ModelImportSpec,
    ) -> Result<ModelImportResult> {
        Self::validate_acquired_gguf_intent(acquired, receipt, spec)?;
        if !matches!(
            acquired.record().phase,
            crate::acquisition::AcquisitionPhase::Using { .. }
        ) {
            return Err(acquired::recovery_required(
                "An adopted model operation cannot be imported again",
            ));
        }
        acquired.require_issued_receipt(receipt).await?;
        let result = self.import_acquired_owned(acquired, receipt, spec).await?;
        if result.success {
            Ok(result)
        } else {
            Err(PumasError::ImportFailed {
                message: result
                    .error
                    .unwrap_or_else(|| "Acquired GGUF model import was refused".into()),
            })
        }
    }

    /// Register an existing external diffusers bundle without copying its contents.
    pub async fn import_external_diffusers_directory(
        &self,
        spec: &ExternalDiffusersImportSpec,
    ) -> Result<ModelImportResult> {
        let source_path = PathBuf::from(&spec.source_path);
        let cleaned_name = normalize_name(&spec.official_name);
        let validation_source_path = source_path.clone();
        let validation = self
            .library
            .run_import_blocking("importer blocking effect", move || {
                validate_diffusers_directory_for_import(&validation_source_path)
            })
            .await
            .map_err(|err| {
                PumasError::Other(format!(
                    "Failed to join external diffusers validation task: {}",
                    err
                ))
            })?;
        // The registration is filed under the category its declared pipeline
        // generates, the category its record states.
        let category = validation
            .classification
            .as_ref()
            .map_or(ModelType::Unknown, |class| class.model_type);
        let target_dir =
            self.library
                .build_model_path(category.as_str(), &spec.family, &cleaned_name);

        if tokio::fs::try_exists(&target_dir).await? {
            return Ok(ModelImportResult {
                path: spec.source_path.clone(),
                success: false,
                model_id: self.library.get_model_id(&target_dir),
                model_path: None,
                error: Some("Model already exists at this location".to_string()),
                security_tier: None,
            });
        }
        let directory_for_effect = target_dir.clone();
        self.library
            .run_import_blocking("create external model registration", move || {
                std::fs::create_dir_all(&directory_for_effect)
                    .map_err(|error| PumasError::io_with_path(error, &directory_for_effect))
            })
            .await??;
        let model_id = self.library.get_model_id(&target_dir).ok_or_else(|| {
            PumasError::Other(format!(
                "Could not determine model ID for external registry artifact {:?}",
                target_dir
            ))
        })?;

        let metadata = build_external_diffusers_metadata(spec, &validation, &model_id);
        self.library.save_metadata(&target_dir, &metadata).await?;
        self.library.index_model_dir(&target_dir).await?;

        let success = validation.validation_state == crate::models::AssetValidationState::Valid;
        Ok(ModelImportResult {
            path: spec.source_path.clone(),
            success,
            model_id: Some(model_id.clone()),
            model_path: Some(model_id),
            error: if success {
                None
            } else {
                Some(join_validation_errors(&validation.validation_errors))
            },
            security_tier: None,
        })
    }

    async fn import_library_owned_diffusers_directory(
        &self,
        spec: &InPlaceImportSpec,
        validation: &DiffusersValidationResult,
        mode: InPlaceImportMode,
        revision: &DownloadRevision,
        changing: &AtomicBool,
    ) -> Result<ModelImportResult> {
        let model_dir = &spec.model_dir;
        let model_id = self.library.get_model_id(model_dir).ok_or_else(|| {
            PumasError::Other(format!(
                "Could not determine model ID for bundle directory {:?}",
                model_dir
            ))
        })?;

        let metadata_spec = DiffusersBundleMetadataSpec {
            family: &spec.family,
            official_name: &spec.official_name,
            repo_id: spec.repo_id.as_deref(),
            tags: None,
            source_path: model_dir,
            storage_kind: crate::models::StorageKind::LibraryOwned,
            match_source: in_place_match_source(spec, mode),
            classification_source: "diffusers-directory-import",
            expected_files: spec.expected_files.as_deref(),
            pipeline_tag: spec.pipeline_tag.as_deref(),
        };
        let mut metadata = build_diffusers_bundle_metadata(&metadata_spec, validation, &model_id);
        if mode == InPlaceImportMode::FinalizeDownload {
            apply_bundle_download_finalization(&mut metadata, spec, revision);
            self.keep_recorded_identity_on_finalize(model_dir, &mut metadata)
                .await;
        }
        let metadata = record_stored_companions(
            &self.library,
            model_dir,
            metadata,
            spec.repo_id.as_deref(),
            revision,
        )
        .await?;
        validate_metadata_v2_with_index(&metadata, self.library.index())?;

        let metadata_path = model_dir.join("metadata.json");
        if mode == InPlaceImportMode::PreserveExisting && path_exists(&metadata_path).await? {
            let model_id = self.library.get_model_id(model_dir);
            return Ok(ModelImportResult {
                path: model_dir.display().to_string(),
                success: true,
                model_id: model_id.clone(),
                model_path: model_id,
                error: None,
                security_tier: None,
            });
        }

        changing.store(true, Ordering::Release);
        self.library.save_metadata(model_dir, &metadata).await?;
        if let Err(err) = self.library.index_model_dir(model_dir).await {
            if mode == InPlaceImportMode::FinalizeDownload {
                return Err(err);
            }
            tracing::warn!("Failed to index in-place diffusers bundle: {}", err);
        }

        Ok(ModelImportResult {
            path: model_dir.display().to_string(),
            success: validation.validation_state == crate::models::AssetValidationState::Valid,
            model_id: Some(model_id.clone()),
            model_path: Some(model_id),
            error: None,
            security_tier: None,
        })
    }

    /// Finalize a completed HuggingFace download with metadata and index proof.
    ///
    /// Success requires both the atomic metadata replacement and indexing to
    /// succeed. Existing metadata is never deleted to force re-import. A retry
    /// rebuilds from the retained download provenance even if an earlier attempt
    /// saved metadata before indexing failed. The caller owns the async operation
    /// through completion and retains download custody until this result settles.
    pub async fn finalize_downloaded_directory(
        &self,
        info: &DownloadCompletionInfo,
    ) -> Result<ModelImportResult> {
        self.finalize_downloaded_directory_at_revision(info, &DownloadRevision::legacy_main())
            .await
    }

    /// Finalize a download using the exact revision that supplied its bytes.
    pub(crate) async fn finalize_downloaded_directory_at_revision(
        &self,
        info: &DownloadCompletionInfo,
        revision: &DownloadRevision,
    ) -> Result<ModelImportResult> {
        self.finalize_downloaded_directory_holding(info, revision, None)
            .await
    }

    /// The same under the library `grant` of the caller, when it has one: a
    /// download to a volume, which can stop after its import and go on.
    pub(crate) async fn finalize_downloaded_directory_holding(
        &self,
        info: &DownloadCompletionInfo,
        revision: &DownloadRevision,
        grant: Option<Arc<crate::model_library::download_recovery::RootExecutionGrant>>,
    ) -> Result<ModelImportResult> {
        let goes_on = grant.is_some();
        let authority = self.library.mutation_authority()?;
        if self.library.get_model_id(&info.dest_dir).is_none() {
            return Err(PumasError::Validation {
                field: "download_finalization".into(),
                message: "Downloaded directory has no library model identity".into(),
            });
        }
        let tasks = authority.tasks();
        let importer = self.clone();
        let info = info.clone();
        let revision = revision.clone();
        tasks
            .run_owned(
                "finalize in-place model import",
                move |context| async move {
                    owned_mutation_outcome(
                        async move {
                            let model_dir = info.dest_dir.clone();
                            let guard_context = context.clone();
                            let guard = context
                                .run_blocking("protect model import", move || match grant {
                                    Some(grant) => authority.protect_import_under_grant(
                                        &model_dir,
                                        guard_context,
                                        &Default::default(),
                                        grant,
                                    ),
                                    None => authority.protect_import(&model_dir, guard_context),
                                })
                                .await??;
                            let importer = Self {
                                library: Arc::new(importer.library.with_import_guard(guard)),
                                #[cfg(test)]
                                import_hook: importer.import_hook.clone(),
                            };
                            importer
                                .finalize_downloaded_directory_guarded(&info, &revision, goes_on)
                                .await
                        }
                        .await,
                    )
                },
            )
            .await?
    }

    /// Only the managed HF owner can supply this exact verified-use proof.
    pub(crate) async fn finalize_downloaded_directory_with_capability(
        &self,
        info: &DownloadCompletionInfo,
        revision: &DownloadRevision,
        context: &crate::acquisition::task_custody::TaskContext,
        capability: ModelFinalImportCapability,
    ) -> Result<ModelImportResult> {
        capability.validate_provenance(
            &info.download_id,
            &info.download_request.repo_id,
            revision.as_str(),
            &info.filenames,
        )?;
        // Re-wrap without broadening the proof's stage; the guard factory owns
        // the coherent current-store decision under its existing root grant.
        let authority = self.library.mutation_authority()?;
        let destination = info.dest_dir.clone();
        let guard_context = context.clone();
        let guard = context
            .run_fallible_blocking_named("protect verified model import", move || {
                authority.protect_final_import(&destination, capability, guard_context)
            })
            .await
            .map_err(|error| {
                PumasError::Other(format!("Model import guard observation failed: {error}"))
            })??;
        guard.claim_final_import_completion().await?;
        let importer = Self {
            library: Arc::new(self.library.with_import_guard(guard)),
            #[cfg(test)]
            import_hook: self.import_hook.clone(),
        };
        importer
            .finalize_downloaded_directory_guarded(info, revision, false)
            .await
    }

    /// Validate a previously issued managed-HF completion receipt without
    /// importing, repairing metadata, or resolving package facts. This is the
    /// cold-reopen path after import effects may already have completed.
    pub(crate) async fn settle_hf_completion_receipt(
        &self,
        info: &DownloadCompletionInfo,
        revision: &DownloadRevision,
        record: &crate::acquisition::AcquisitionRecord,
        receipt: &crate::model_library::download_store::HfCompletionReceipt,
        context: &crate::model_library::hf::DownloadInvocationContext,
    ) -> Result<bool> {
        receipt.validate_for_record(record)?;

        let mut selected = record
            .manifest
            .files()
            .iter()
            .map(|file| file.logical_path().to_string())
            .collect::<Vec<_>>();
        let mut requested = info.filenames.clone();
        selected.sort();
        requested.sort();
        if info.download_id != receipt.download_id
            || selected != requested
            || record.manifest.source().provider() != "huggingface"
            || record.manifest.source().source_id() != info.download_request.repo_id
            || record.manifest.source().revision().value() != revision.as_str()
        {
            return Err(PumasError::Validation {
                field: "downloads.hf_completion_receipts".into(),
                message: "Completion receipt does not match the selected HF download".into(),
            });
        }

        let grant = context.held_root_execution_grant()?;
        self.library
            .settle_hf_completion_receipt(&info.dest_dir, record, receipt, grant)
            .await
    }

    async fn finalize_downloaded_directory_guarded(
        &self,
        info: &DownloadCompletionInfo,
        revision: &DownloadRevision,
        goes_on: bool,
    ) -> Result<ModelImportResult> {
        let model_id =
            self.library
                .get_model_id(&info.dest_dir)
                .ok_or_else(|| PumasError::Validation {
                    field: "download_finalization".into(),
                    message: "Downloaded directory has no library model identity".into(),
                })?;

        let mut spec = InPlaceImportSpec {
            model_dir: info.dest_dir.clone(),
            official_name: info.download_request.official_name.clone(),
            family: info.download_request.family.clone(),
            model_type: info.download_request.model_type.clone(),
            repo_id: Some(info.download_request.repo_id.clone()),
            download_request: Some(info.download_request.clone()),
            known_sha256: info.known_sha256.clone(),
            compute_hashes: false,
            expected_files: Some(info.filenames.clone()),
            pipeline_tag: info.download_request.pipeline_tag.clone(),
            huggingface_evidence: info.huggingface_evidence.clone(),
            release_date: info.download_request.release_date.clone(),
            download_url: info.download_request.download_url.clone(),
            model_card_json: info.download_request.model_card_json.clone(),
            license_status: info.download_request.license_status.clone(),
            source_unavailable: None,
        };
        let imported = if goes_on {
            self.imported_before(&model_id, info, revision).await?
        } else {
            None
        };
        let result = if let Some(imported) = imported {
            imported
        } else {
            self.keep_recorded_facts_on_finalize(&mut spec, revision)
                .await;
            self.import_in_place_effects(
                &spec,
                InPlaceImportMode::FinalizeDownload,
                revision,
                // Not read here: every failed finalization counts.
                &AtomicBool::new(false),
            )
            .await?
        };
        if !result.success || result.model_id.as_deref() != Some(model_id.as_str()) {
            return Err(PumasError::Validation {
                field: "download_finalization".into(),
                message: result.error.unwrap_or_else(|| {
                    "Downloaded model finalization did not establish its model identity".into()
                }),
            });
        }
        if revision.as_persisted().is_some() {
            // The download owner awaits this finalization before publishing
            // completion. Read-only intent observers can then use canonical
            // facts without generating or repairing them during status reads.
            self.library.resolve_model_package_facts(&model_id).await?;
        }
        self.library
            .issue_managed_hf_completion_receipt(&model_id, revision.as_persisted().is_some())
            .await?;
        self.library.notify_model_imported(&model_id);
        Ok(result)
    }

    /// The import of an earlier attempt to finish this download, when the
    /// library has its model. A person may have written to it since, so it is
    /// not made again.
    async fn imported_before(
        &self,
        model_id: &str,
        info: &DownloadCompletionInfo,
        revision: &DownloadRevision,
    ) -> Result<Option<ModelImportResult>> {
        if self.library.index().get(model_id)?.is_none() {
            return Ok(None);
        }
        let library = self.library.clone();
        let model_dir = info.dest_dir.clone();
        let recorded = self
            .library
            .run_import_blocking("load importer metadata", move || {
                library.load_metadata(&model_dir)
            })
            .await
            .map_err(|error| {
                PumasError::Other(format!("The imported model could not be read: {error}"))
            })??;
        let same = recorded.is_some_and(|recorded| {
            recorded.repo_id.as_deref() == Some(info.download_request.repo_id.as_str())
                && recorded.upstream_revision.as_deref() == Some(revision.as_str())
        });
        Ok(same.then(|| ModelImportResult {
            path: info.dest_dir.display().to_string(),
            success: true,
            model_id: Some(model_id.to_string()),
            model_path: Some(model_id.to_string()),
            error: None,
            security_tier: None,
        }))
    }

    /// Persist a preliminary metadata record for a queued/partial download.
    pub async fn upsert_download_metadata_stub(&self, info: &AuxFilesCompleteInfo) -> Result<()> {
        self.upsert_download_metadata_stub_at_revision(info, &DownloadRevision::legacy_main())
            .await
    }

    /// Persist partial-download metadata using its execution revision.
    pub(crate) async fn upsert_download_metadata_stub_at_revision(
        &self,
        info: &AuxFilesCompleteInfo,
        revision: &DownloadRevision,
    ) -> Result<()> {
        let authority = self.library.mutation_authority()?;
        let tasks = authority.tasks();
        let importer = self.clone();
        let info = info.clone();
        let revision = revision.clone();
        tasks
            .run_owned(
                "upsert in-place model metadata",
                move |context| async move {
                    owned_mutation_outcome(
                        async move {
                            let model_dir = info.dest_dir.clone();
                            let guard_context = context.clone();
                            let guard = context
                                .run_blocking("protect partial model metadata", move || {
                                    authority.protect_import(&model_dir, guard_context)
                                })
                                .await??;
                            let importer = Self {
                                library: Arc::new(importer.library.with_import_guard(guard)),
                                #[cfg(test)]
                                import_hook: importer.import_hook.clone(),
                            };
                            importer
                                .upsert_download_metadata_stub_effects(&info, &revision)
                                .await
                        }
                        .await,
                    )
                },
            )
            .await?
    }

    /// A finalized download keeps the artifact identity its folder recorded
    /// while it was transferring (see [`keep_recorded_artifact_identity`]).
    /// When that record cannot be read, the identity derived from the
    /// download request stands, as it did before records were kept.
    async fn keep_recorded_identity_on_finalize(
        &self,
        model_dir: &Path,
        metadata: &mut ModelMetadata,
    ) {
        match load_model_metadata_or_default(self.library.clone(), model_dir.to_path_buf()).await
        {
            Ok(recorded) => keep_recorded_artifact_identity(metadata, &recorded),
            Err(error) => tracing::warn!(
                "Could not read the transferring record in {} to keep its artifact identity: {error}",
                model_dir.display()
            ),
        }
    }

    /// A finalized download keeps the source facts its folder recorded when
    /// its own request does not carry them (see
    /// [`keep_recorded_download_facts`]); recovery rebuilds its request
    /// without them. They are filled in before classification, so the
    /// finalized record is classified from the same facts as the original.
    async fn keep_recorded_facts_on_finalize(
        &self,
        spec: &mut InPlaceImportSpec,
        revision: &DownloadRevision,
    ) {
        let Some(repo_id) = spec.repo_id.clone() else {
            return;
        };
        let recorded = match load_model_metadata_or_default(
            self.library.clone(),
            spec.model_dir.clone(),
        )
        .await
        {
            Ok(recorded) => recorded,
            Err(error) => {
                tracing::warn!(
                        "Could not read the transferring record in {} to keep its source facts: {error}",
                        spec.model_dir.display()
                    );
                return;
            }
        };
        if !recorded_source_matches(&recorded, &repo_id, revision.as_str()) {
            return;
        }
        fn keep<T: Clone>(value: &mut Option<T>, recorded: &Option<T>) {
            if value.is_none() {
                value.clone_from(recorded);
            }
        }
        keep(&mut spec.pipeline_tag, &recorded.pipeline_tag);
        keep(
            &mut spec.huggingface_evidence,
            &recorded.huggingface_evidence,
        );
        keep(&mut spec.release_date, &recorded.release_date);
        keep(&mut spec.download_url, &recorded.download_url);
        keep(&mut spec.license_status, &recorded.license_status);
        if spec.model_card_json.is_none() {
            spec.model_card_json = recorded
                .model_card
                .as_ref()
                .and_then(|card| serde_json::to_string(card).ok());
        }
    }

    pub(crate) async fn upsert_download_metadata_stub_with_capability(
        &self,
        info: &AuxFilesCompleteInfo,
        revision: &DownloadRevision,
        context: &crate::acquisition::task_custody::TaskContext,
        capability: ModelPartialImportCapability,
    ) -> Result<()> {
        capability.validate_provenance(
            &info.download_id,
            &info.download_request.repo_id,
            revision.as_str(),
            &info.filenames,
        )?;
        let authority = self.library.mutation_authority()?;
        let destination = info.dest_dir.clone();
        let guard_context = context.clone();
        let guard = context
            .run_fallible_blocking_named("protect transferring model metadata", move || {
                authority.protect_partial_import(&destination, capability, guard_context)
            })
            .await
            .map_err(|error| {
                PumasError::Other(format!(
                    "Partial metadata guard observation failed: {error}"
                ))
            })??;
        let importer = Self {
            library: Arc::new(self.library.with_import_guard(guard)),
            #[cfg(test)]
            import_hook: self.import_hook.clone(),
        };
        importer
            .upsert_download_metadata_stub_effects(info, revision)
            .await
    }

    async fn upsert_download_metadata_stub_effects(
        &self,
        info: &AuxFilesCompleteInfo,
        revision: &DownloadRevision,
    ) -> Result<()> {
        let model_dir = &info.dest_dir;
        let model_type = info
            .download_request
            .model_type
            .clone()
            .unwrap_or_else(|| "unknown".to_string());
        let selected_artifact = SelectedArtifactIdentity::from_download_request_at_revision(
            &info.download_request,
            Some(info.filenames.clone()),
            revision,
        );
        let model_id = self.library.get_model_id(model_dir).unwrap_or_else(|| {
            self.library.build_artifact_model_id(
                &model_type,
                &info.download_request.family,
                &selected_artifact.artifact_id,
            )
        });
        let cleaned_name = model_id
            .split('/')
            .next_back()
            .map(str::to_string)
            .unwrap_or_else(|| {
                normalize_artifact_path_slug(&selected_artifact.artifact_id)
                    .trim()
                    .to_string()
            });
        let cleaned_name = if cleaned_name.is_empty() {
            normalize_name(&info.download_request.official_name)
        } else {
            cleaned_name
        };

        let mut metadata =
            load_model_metadata_or_default(self.library.clone(), model_dir.to_path_buf()).await?;
        let recorded = metadata.clone();
        let now = chrono::Utc::now().to_rfc3339();
        metadata.schema_version = Some(2);
        metadata.model_id = Some(model_id);
        metadata.family = Some(info.download_request.family.clone());
        metadata.model_type = Some(model_type.clone());
        metadata.official_name = Some(info.download_request.official_name.clone());
        metadata.cleaned_name = Some(cleaned_name);
        metadata.repo_id = Some(info.download_request.repo_id.clone());
        metadata.expected_files = Some(info.filenames.clone());
        metadata.pipeline_tag = info.download_request.pipeline_tag.clone();
        metadata.huggingface_evidence = info.huggingface_evidence.clone();
        apply_download_artifact_metadata_at_revision(
            &mut metadata,
            &info.download_request,
            info.huggingface_evidence.as_ref(),
            revision,
        );
        keep_recorded_artifact_identity(&mut metadata, &recorded);
        metadata.release_date = info.download_request.release_date.clone();
        metadata.download_url = info.download_request.download_url.clone();
        metadata.model_card =
            parse_model_card_json(info.download_request.model_card_json.as_deref());
        keep_recorded_download_facts(&mut metadata, &recorded);
        metadata.size_bytes = info.total_bytes;
        metadata.match_source = Some("download_partial".to_string());
        metadata.match_method = Some("repo_id".to_string());
        metadata.match_confidence = Some(1.0);
        metadata.pending_online_lookup = Some(false);
        metadata.lookup_attempts = Some(0);
        metadata.last_lookup_attempt = None;
        metadata.added_date.get_or_insert_with(|| now.clone());
        metadata.updated_date = Some(now);
        metadata.task_type_primary = Some("unknown".to_string());
        metadata.task_type_secondary = None;
        metadata.input_modalities = Some(vec!["unknown".to_string()]);
        metadata.output_modalities = Some(vec!["unknown".to_string()]);
        metadata.task_classification_source =
            Some("download-partial-no-task-signature".to_string());
        metadata.task_classification_confidence = Some(0.0);
        metadata.model_type_resolution_source = Some("download-preflight".to_string());
        metadata.model_type_resolution_confidence =
            Some(if model_type == "unknown" { 0.0 } else { 0.65 });
        // The auxiliary files, config.json among them, are already stored:
        // record the code its auto_map names now instead of a false flag.
        let scan_dir = model_dir.to_path_buf();
        match self
            .library
            .run_import_blocking("scan stored companion code", move || {
                super::companion_files::scan_companions(&scan_dir)
            })
            .await?
        {
            Ok(inventory) => {
                super::companion_files::CompanionRecord::custom_code(inventory)
                    .apply(&mut metadata);
            }
            Err(error) => tracing::warn!(
                "Could not read the code named by {}: {error}",
                model_dir.join("config.json").display()
            ),
        }
        metadata.requires_custom_code.get_or_insert(false);
        metadata.metadata_needs_review = Some(true);
        metadata.review_status = Some("pending".to_string());
        push_review_reason(&mut metadata, "download-partial");
        if model_type == "unknown" {
            push_review_reason(&mut metadata, "model-type-unresolved");
        }
        metadata.license_status = info
            .download_request
            .license_status
            .clone()
            .or_else(|| metadata.license_status.clone())
            .or_else(|| Some("license_unknown".to_string()));

        validate_metadata_v2_with_index(&metadata, self.library.index())?;
        self.library.save_metadata(model_dir, &metadata).await?;
        self.library.index_model_dir(model_dir).await?;
        Ok(())
    }

    /// Import with progress reporting.
    ///
    /// # Arguments
    ///
    /// * `spec` - Import specification
    /// * `progress_tx` - Channel for progress updates
    pub async fn import_with_progress(
        &self,
        spec: &ModelImportSpec,
        progress_tx: mpsc::Sender<ImportProgress>,
    ) -> Result<ModelImportResult> {
        self.import_owned(spec, Some(progress_tx), None).await
    }

    /// Batch import multiple models.
    ///
    /// # Arguments
    ///
    /// * `specs` - List of import specifications
    /// * `progress_tx` - Optional channel for batch progress updates
    pub async fn batch_import(
        &self,
        specs: Vec<ModelImportSpec>,
        progress_tx: Option<mpsc::Sender<BatchImportProgress>>,
    ) -> Vec<ModelImportResult> {
        let total = specs.len();
        let mut results = Vec::with_capacity(total);
        let mut progress = BatchImportProgress::new(total);

        for (idx, spec) in specs.into_iter().enumerate() {
            // Update progress
            progress.update(idx, Some(spec.path.clone()), ImportStage::Copying);

            if let Some(ref tx) = progress_tx {
                let _ = tx.try_send(progress.clone());
            }

            // Import
            let result = self
                .import(&spec)
                .await
                .unwrap_or_else(|e| ModelImportResult {
                    path: spec.path.clone(),
                    success: false,
                    model_id: None,
                    model_path: None,
                    error: Some(e.to_string()),
                    security_tier: None,
                });

            progress.results.push(result.clone());
            results.push(result);
        }

        // Final progress
        progress.update(total, None, ImportStage::Complete);
        if let Some(ref tx) = progress_tx {
            // Every per-item owner has already settled. Backpressure here only
            // retains this caller's final batch receipt, never payload custody.
            // Receiver closure is explicit observer loss; results still return.
            let _ = tx.send(progress).await;
        }

        results
    }

    // ========================================
    // Internal Methods
    // ========================================

    /// Detect file type from content.
    fn detect_type(&self, path: &Path) -> Result<ModelTypeInfo> {
        if path.is_file() {
            identify_model_type(path)
        } else if path.is_dir() {
            // For directories, find the primary model file
            self.find_primary_and_detect(path)
        } else {
            Ok(ModelTypeInfo::default())
        }
    }

    /// Find primary file in directory and detect its type.
    fn find_primary_and_detect(&self, dir: &Path) -> Result<ModelTypeInfo> {
        match self.choose_primary_file(dir)? {
            Some(path) => identify_model_type(&path),
            None => Ok(ModelTypeInfo::default()),
        }
    }

    /// Choose the primary model file from a directory: a safe weight format
    /// before a pickle-based one, then the largest
    /// ([`crate::model_library::primary_file_key`]).
    fn choose_primary_file(&self, dir: &Path) -> Result<Option<PathBuf>> {
        let mut best: Option<(PathBuf, (u8, u64))> = None;

        for entry in WalkDir::new(dir).into_iter().filter_map(|e| e.ok()) {
            if !is_payload_file(entry.path(), entry.file_type()) {
                continue;
            }

            // Skip metadata files
            let filename = entry.file_name().to_string_lossy();
            if filename == "metadata.json" || filename == "overrides.json" {
                continue;
            }

            let ext = entry
                .path()
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_lowercase();

            // Only model file extensions
            if !crate::model_library::MODEL_FILE_EXTENSIONS.contains(&ext.as_str()) {
                continue;
            }

            if let Ok(meta) = std::fs::metadata(entry.path()) {
                let key = crate::model_library::primary_file_key(&filename, meta.len());
                if best.as_ref().is_none_or(|(_, previous)| key > *previous) {
                    best = Some((entry.path().to_path_buf(), key));
                }
            }
        }

        Ok(best.map(|(path, _)| path))
    }

    /// Create metadata for an imported model.
    fn create_metadata(
        &self,
        spec: &ModelImportSpec,
        type_info: &ModelTypeInfo,
        files: &[ModelFileInfo],
        hashes: Option<DualHash>,
    ) -> Result<ModelMetadata> {
        let now = chrono::Utc::now().to_rfc3339();

        // Resolve through SQLite model-type mapping rules first.
        let model_type = if let Some(hint) = spec.model_type.as_deref() {
            self.library
                .index()
                .resolve_model_type_hint(hint)?
                .unwrap_or_else(|| type_info.model_type.as_str().to_string())
        } else {
            type_info.model_type.as_str().to_string()
        };
        let model_type_resolution_confidence = if model_type == "unknown" { 0.0 } else { 0.7 };

        let family = type_info
            .family
            .as_ref()
            .map(|f| f.to_string())
            .unwrap_or_else(|| spec.family.clone());

        let cleaned_name = normalize_name(&spec.official_name);
        let model_id = format!("{}/{}/{}", model_type, family, cleaned_name);

        // Calculate total size
        let total_size: u64 = files.iter().filter_map(|f| f.size).sum();

        let hashes_struct = hashes.map(|h| ModelHashes {
            sha256: Some(h.sha256),
            blake3: Some(h.blake3),
        });

        let mut metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some(model_id),
            family: Some(family),
            model_type: Some(model_type),
            subtype: spec.subtype.clone(),
            official_name: Some(spec.official_name.clone()),
            cleaned_name: Some(cleaned_name),
            tags: spec.tags.clone(),
            base_model: None,
            preview_image: None,
            release_date: None,
            download_url: None,
            model_card: None,
            inference_settings: None,
            compatible_apps: None,
            hashes: hashes_struct,
            notes: None,
            added_date: Some(now.clone()),
            updated_date: Some(now),
            size_bytes: Some(total_size),
            files: Some(files.to_vec()),
            match_source: Some("import".to_string()),
            match_method: None,
            match_confidence: None,
            pending_online_lookup: Some(true), // Mark for HF lookup
            lookup_attempts: Some(0),
            last_lookup_attempt: None,
            conversion_source: None,
            // The caller's upstream claim; the online lookup can confirm it.
            repo_id: spec.repo_id.clone(),
            expected_files: None, // Set by caller (import_in_place) after creation
            pipeline_tag: None,   // Set by caller (import_in_place) after creation
            task_type_primary: Some("unknown".to_string()),
            task_type_secondary: None,
            input_modalities: Some(vec!["unknown".to_string()]),
            output_modalities: Some(vec!["unknown".to_string()]),
            task_classification_source: Some("local-import-no-task-signature".to_string()),
            task_classification_confidence: Some(0.0),
            model_type_resolution_source: Some("import-resolver".to_string()),
            model_type_resolution_confidence: Some(model_type_resolution_confidence),
            recommended_backend: None,
            runtime_engine_hints: None,
            dependency_bindings: None,
            requires_custom_code: Some(false),
            custom_code_sources: None,
            metadata_needs_review: Some(true),
            review_reasons: Some(vec!["unknown-task-signature".to_string()]),
            review_status: Some("pending".to_string()),
            reviewed_by: None,
            reviewed_at: None,
            model_card_artifact: None,
            license_artifact: None,
            license_status: Some("license_unknown".to_string()),
            ..Default::default()
        };

        metadata.inference_settings =
            resolve_inference_settings(&metadata, type_info.format.as_str());

        Ok(metadata)
    }

    // ========================================
    // In-Place Import (downloads & orphans)
    // ========================================

    /// Import a model in-place (files already in the correct library directory).
    ///
    /// Creates `metadata.json` and indexes the model without copying files.
    /// Idempotent: returns success without overwriting if metadata already exists.
    ///
    /// Used for:
    /// - Post-download finalization (HfClient downloads land in library tree)
    /// - Orphan recovery (directories with model files but no metadata.json)
    pub async fn import_in_place(&self, spec: &InPlaceImportSpec) -> Result<ModelImportResult> {
        self.import_in_place_at_revision(spec, &DownloadRevision::legacy_main())
            .await
    }

    /// Import in place while retaining pinned download provenance when supplied.
    pub(crate) async fn import_in_place_at_revision(
        &self,
        spec: &InPlaceImportSpec,
        revision: &DownloadRevision,
    ) -> Result<ModelImportResult> {
        if revision.as_persisted().is_some() && spec.download_request.is_none() {
            return Err(PumasError::Validation {
                field: "download.revision".into(),
                message: "Pinned in-place import requires download provenance".into(),
            });
        }
        self.import_in_place_with_mode(
            spec,
            InPlaceImportMode::PreserveExisting,
            revision,
            CustodyRefusal::default(),
        )
        .await
    }

    /// [`Self::import_in_place`], recording in `refusal` the import's target
    /// when download custody, not a held root, refuses it.
    pub(crate) async fn import_in_place_noting(
        &self,
        spec: &InPlaceImportSpec,
        refusal: &CustodyRefusal,
    ) -> Result<ModelImportResult> {
        self.import_in_place_with_mode(
            spec,
            InPlaceImportMode::PreserveExisting,
            &DownloadRevision::legacy_main(),
            refusal.clone(),
        )
        .await
    }

    async fn import_in_place_with_mode(
        &self,
        spec: &InPlaceImportSpec,
        mode: InPlaceImportMode,
        revision: &DownloadRevision,
        refusal: CustodyRefusal,
    ) -> Result<ModelImportResult> {
        self.require_model_dir_in_library(&spec.model_dir)?;
        let authority = self.library.mutation_authority()?;
        // An unavailable copied publication is an ordinary read-only refusal,
        // not failed owned work. This grants no authority: the guarded effects
        // still enforce their readiness fence and retain every failure that
        // may leave a change half done.
        self.preflight_in_place_publication(&spec.model_dir).await?;
        let tasks = authority.tasks();
        let importer = self.clone();
        let spec = spec.clone();
        let revision = revision.clone();
        tasks
            .run_owned("import model in place", move |context| async move {
                let changing = AtomicBool::new(false);
                let model_dir = spec.model_dir.clone();
                let outcome = owned_mutation_outcome(
                    async {
                        let model_dir = spec.model_dir.clone();
                        let guard_context = context.clone();
                        let guard = context
                            .run_blocking("protect model import", move || {
                                authority.protect_import_noting(&model_dir, guard_context, &refusal)
                            })
                            .await??;
                        let importer = Self {
                            library: Arc::new(importer.library.with_import_guard(guard)),
                            #[cfg(test)]
                            import_hook: importer.import_hook.clone(),
                        };
                        importer
                            .import_in_place_effects(&spec, mode, &revision, &changing)
                            .await
                    }
                    .await,
                );
                // The record is written in one step and before the index:
                // without it, nothing was changed.
                let unchanged = !changing.load(Ordering::Acquire)
                    || matches!(
                        path_exists(&model_dir.join("metadata.json")).await,
                        Ok(false)
                    );
                match outcome {
                    // Nothing is half done, so this must not fail shutdown. A
                    // scan meets whatever a user puts into the library, such
                    // as a model that is still being copied, or a folder that
                    // it cannot write to.
                    Err(error) if mode == InPlaceImportMode::PreserveExisting && unchanged => {
                        tracing::warn!(
                            "Could not register the model in {}: {error}",
                            model_dir.display()
                        );
                        Ok(Err(error))
                    }
                    outcome => outcome,
                }
            })
            .await?
    }

    /// An in-place import registers files that already live in the library
    /// and never moves them; the library root is its filesystem authority.
    /// A directory elsewhere is refused up front with what to do instead,
    /// rather than with the capability layer's low-level refusal.
    fn require_model_dir_in_library(&self, model_dir: &Path) -> Result<()> {
        let canonical =
            |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let root = canonical(self.library.library_root());
        let directory = canonical(model_dir);
        if directory != root && directory.starts_with(&root) {
            return Ok(());
        }
        Err(PumasError::Validation {
            field: "model_dir".into(),
            message: format!(
                "{} is not inside the library ({}). An in-place import only registers a model \
                 directory that is already in the library; it never adopts files elsewhere. To \
                 import files from another place, copy them in with import_model or import_batch, \
                 or import them as a download of their source with plan_model_import and \
                 start_source_import. A diffusers folder can be registered where it is with \
                 import_external_diffusers_directory.",
                model_dir.display(),
                self.library.library_root().display()
            ),
        })
    }

    /// Observe only rooted, bounded canonical evidence before owner admission.
    /// This read-only destination never acquires mutation custody or authorizes
    /// effects. The admitted guard independently repeats the readiness fence.
    async fn preflight_in_place_publication(&self, model_dir: &Path) -> Result<()> {
        let library = self.library.clone();
        let model_dir = model_dir.to_path_buf();
        self.library
            .run_import_blocking("preflight in-place publication readiness", move || {
                let root = crate::model_library::DownloadDestinationRoot::open_import_read_only(
                    library.library_root(),
                )?;
                let destination = root.resolve(&model_dir)?;
                let canonical = publication::read_held_canonical_import_metadata(&destination)?;
                let record = library.index().get(&destination.library_model_id())?;
                let indexed_identity = record
                    .as_ref()
                    .and_then(|record| record.metadata.get("import_publication"))
                    .filter(|value| !value.is_null());
                let claimed = indexed_identity.is_some()
                    || canonical.as_ref().is_some_and(|metadata| metadata.import_publication.is_some())
                    || destination.import_receipt_claimed()?;
                if !claimed {
                    return Ok(());
                }
                let ready = match canonical.as_ref() {
                    Some(metadata) if metadata.import_publication.is_some() => {
                        metadata.copied_import_ready()
                            && record.as_ref().is_some_and(|record| {
                                crate::models::copied_import_ready_value(&record.metadata)
                            })
                            && indexed_identity.and_then(|identity| identity.get("id"))
                                .and_then(serde_json::Value::as_str)
                                == metadata.import_publication.as_ref().map(|identity| identity.id.as_str())
                            && publication::held_confirmed_receipt_matches(&destination, metadata, false)?
                    }
                    _ => false,
                };
                if !ready {
                    return Err(PumasError::Validation {
                        field: "import_publication".into(),
                        message: "An unconfirmed copied import cannot be adopted or finalized in place; retain it for explicit diagnosis".into(),
                    });
                }
                Ok(())
            })
            .await?
    }

    /// Repeat the readiness fence using the already-admitted guard's held
    /// destination. No preflight observation substitutes for this authority.
    async fn require_in_place_publication_ready(&self, model_dir: &Path) -> Result<()> {
        let library = self.library.clone();
        let model_dir = model_dir.to_path_buf();
        self.library
            .run_import_read("observe in-place publication readiness", move || {
                let metadata_path = model_dir.join("metadata.json");
                if metadata_path
                    .try_exists()
                    .map_err(|error| PumasError::io_with_path(error, &metadata_path))?
                    || publication::receipt_path_claimed(&model_dir)
                {
                    let existing = library.load_metadata(&model_dir)?.unwrap_or_default();
                    library.require_finalized_import_edit(&model_dir, Some(&existing))?;
                    if !existing.copied_import_ready() {
                        return Err(PumasError::Validation {
                            field: "import_publication".into(),
                            message: "An unconfirmed copied import cannot be adopted or finalized in place; retain it for explicit diagnosis".into(),
                        });
                    }
                }
                Ok(())
            })
            .await?
    }

    /// Runs only on a private library clone carrying the admitted effect lease.
    /// Sets `changing` before its first change to the files or the index.
    async fn import_in_place_effects(
        &self,
        spec: &InPlaceImportSpec,
        mode: InPlaceImportMode,
        revision: &DownloadRevision,
        changing: &AtomicBool,
    ) -> Result<ModelImportResult> {
        let model_dir = &spec.model_dir;
        let metadata_path = model_dir.join("metadata.json");

        self.require_in_place_publication_ready(model_dir).await?;

        // Guard: skip if metadata already exists (idempotent)
        if mode == InPlaceImportMode::PreserveExisting && path_exists(&metadata_path).await? {
            if revision.as_persisted().is_some() {
                let existing =
                    load_model_metadata_or_default(self.library.clone(), model_dir.to_path_buf())
                        .await?;
                if existing.upstream_revision.as_deref() != Some(revision.as_str()) {
                    return Err(PumasError::Validation {
                        field: "download.revision".into(),
                        message:
                            "Existing model metadata does not match the pinned download revision"
                                .into(),
                    });
                }
            }
            let model_id = self
                .index_existing_metadata_if_missing(model_dir, changing)
                .await?;
            return Ok(ModelImportResult {
                path: model_dir.display().to_string(),
                success: true,
                model_id: model_id.clone(),
                model_path: model_id,
                error: None,
                security_tier: None,
            });
        }

        if !path_is_dir(model_dir).await? {
            return Err(PumasError::FileNotFound(model_dir.clone()));
        }

        let bundle_validation_dir = model_dir.to_path_buf();
        let bundle_validation = self
            .library
            .run_import_read("read model to import", move || {
                validate_diffusers_directory_for_import(&bundle_validation_dir)
            })
            .await
            .map_err(|err| {
                PumasError::Other(format!(
                    "Failed to join in-place diffusers validation task: {}",
                    err
                ))
            })?;
        if bundle_validation.validation_state == crate::models::AssetValidationState::Valid {
            return self
                .import_library_owned_diffusers_directory(
                    spec,
                    &bundle_validation,
                    mode,
                    revision,
                    changing,
                )
                .await;
        }

        // Find primary model file
        let importer = self.clone();
        let model_dir_for_primary = model_dir.to_path_buf();
        let primary_file = self
            .library
            .run_import_read("read model to import", move || {
                importer.choose_primary_file(&model_dir_for_primary)
            })
            .await
            .map_err(|err| {
                PumasError::Other(format!(
                    "Failed to join in-place primary file selection task: {}",
                    err
                ))
            })??;
        if primary_file.is_none() {
            return Ok(ModelImportResult {
                path: model_dir.display().to_string(),
                success: false,
                model_id: None,
                model_path: None,
                error: Some("No model files found in directory".to_string()),
                security_tier: None,
            });
        }
        let primary_file = primary_file.unwrap();

        // Detect file type from primary file.
        let primary_file_for_type = primary_file.clone();
        let type_info = self
            .library
            .run_import_read("read model to import", move || {
                identify_model_type(&primary_file_for_type)
            })
            .await
            .map_err(|err| {
                PumasError::Other(format!(
                    "Failed to join in-place type detection task: {}",
                    err
                ))
            })??;

        // Resolve model type from hard source signals via SQLite rule tables.
        // Medium hints (pipeline_tag/spec.model_type) only adjust confidence.
        let resolved_model_type = resolve_model_type_with_rules_async(
            self.library.clone(),
            model_dir.to_path_buf(),
            spec.pipeline_tag.clone(),
            spec.model_type.clone(),
            spec.huggingface_evidence.clone(),
        )
        .await?;

        // Detect dLLM subtype from config.json
        let resolved_subtype = if resolved_model_type.model_type == ModelType::Llm {
            let model_dir_for_subtype = model_dir.to_path_buf();
            let is_dllm = self
                .library
                .run_import_read("read model to import", move || {
                    detect_dllm_from_config_json(&model_dir_for_subtype)
                })
                .await
                .map_err(|err| {
                    PumasError::Other(format!(
                        "Failed to join in-place dLLM subtype detection task: {}",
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

        // Enumerate existing files (no copy needed)
        let importer = self.clone();
        let model_dir_for_enumeration = model_dir.to_path_buf();
        let files = self
            .library
            .run_import_read("read model to import", move || {
                importer.enumerate_model_files(&model_dir_for_enumeration)
            })
            .await
            .map_err(|err| {
                PumasError::Other(format!(
                    "Failed to join in-place file enumeration task: {}",
                    err
                ))
            })??;

        if let Err(error) =
            sharding::validate_explicit_shard_sets(files.iter().map(|file| file.name.as_str()))
        {
            return Ok(ModelImportResult {
                path: model_dir.display().to_string(),
                success: false,
                model_id: None,
                model_path: None,
                error: Some(error),
                security_tier: None,
            });
        }

        // Build hashes from known value or compute
        let hashes = if let Some(ref sha256) = spec.known_sha256 {
            Some(DualHash {
                sha256: sha256.clone(),
                blake3: String::new(), // Deferred — can be computed later
            })
        } else if spec.compute_hashes {
            let primary_file_for_hash = primary_file.clone();
            Some(
                self.library
                    .run_import_read("read model to import", move || {
                        compute_dual_hash(&primary_file_for_hash)
                    })
                    .await
                    .map_err(|err| {
                        PumasError::Other(format!(
                            "Failed to join in-place hash computation task: {}",
                            err
                        ))
                    })??,
            )
        } else {
            None
        };

        // Build a synthetic ModelImportSpec for create_metadata
        let import_spec = ModelImportSpec {
            path: model_dir.display().to_string(),
            family: spec.family.clone(),
            official_name: spec.official_name.clone(),
            repo_id: spec.repo_id.clone(),
            model_type: Some(resolved_model_type.model_type.as_str().to_string()),
            subtype: resolved_subtype,
            tags: None,
            security_acknowledged: Some(true),
        };

        let mut metadata = self.create_metadata(&import_spec, &type_info, &files, hashes)?;

        apply_in_place_facts(
            self.library.index(),
            &mut metadata,
            spec,
            mode,
            revision,
            &resolved_model_type,
        )?;
        if mode == InPlaceImportMode::FinalizeDownload {
            self.keep_recorded_identity_on_finalize(model_dir, &mut metadata)
                .await;
        }
        let metadata = record_stored_companions(
            &self.library,
            model_dir,
            metadata,
            spec.repo_id.as_deref(),
            revision,
        )
        .await?;

        validate_metadata_v2_with_index(&metadata, self.library.index())?;

        // Concurrent import paths (download completion callback + reconciliation)
        // can race after the initial idempotency guard. Skip redundant rewrites.
        if mode == InPlaceImportMode::PreserveExisting && path_exists(&metadata_path).await? {
            let model_id = self
                .index_existing_metadata_if_missing(model_dir, changing)
                .await?;
            return Ok(ModelImportResult {
                path: model_dir.display().to_string(),
                success: true,
                model_id: model_id.clone(),
                model_path: model_id,
                error: None,
                security_tier: None,
            });
        }

        // Save metadata.json
        changing.store(true, Ordering::Release);
        self.library.save_metadata(model_dir, &metadata).await?;

        // Index the model
        if let Err(e) = self.library.index_model_dir(model_dir).await {
            if mode == InPlaceImportMode::FinalizeDownload {
                return Err(e);
            }
            tracing::warn!("Failed to index in-place imported model: {}", e);
        }

        let model_id = self.library.get_model_id(model_dir);
        if resolved_model_type.model_type == ModelType::Unknown
            && resolved_model_type.source == "unresolved"
        {
            if let Some(ref id) = model_id {
                if let Err(e) = self.library.redetect_model_type(id).await {
                    if mode == InPlaceImportMode::FinalizeDownload {
                        return Err(e);
                    }
                    tracing::warn!(
                        "Failed to redetect model type after in-place import for {}: {}",
                        id,
                        e
                    );
                }
            }
        }
        let security_tier = type_info.format.security_tier();

        Ok(ModelImportResult {
            path: model_dir.display().to_string(),
            success: true,
            model_id: model_id.clone(),
            model_path: model_id,
            error: None,
            security_tier: Some(security_tier),
        })
    }

    async fn index_existing_metadata_if_missing(
        &self,
        model_dir: &Path,
        changing: &AtomicBool,
    ) -> Result<Option<String>> {
        let model_id = self.library.get_model_id(model_dir);
        if let Some(id) = model_id.as_deref() {
            if !self.library.index().holds_model(id)? {
                changing.store(true, Ordering::Release);
                self.library.index_model_dir(model_dir).await?;
            }
        }
        Ok(model_id)
    }

    /// Enumerate model files as root-relative paths without truncating depth.
    /// Missing metadata or traversal errors cannot establish a complete set.
    fn enumerate_model_files(&self, dir: &Path) -> Result<Vec<ModelFileInfo>> {
        let mut files = Vec::new();
        for entry in WalkDir::new(dir)
            .min_depth(1)
            .into_iter()
            .filter_entry(is_model_content)
        {
            let entry = entry.map_err(|error| PumasError::Io {
                message: "Could not enumerate the complete in-place import".into(),
                path: error.path().map(Path::to_path_buf),
                source: error.into_io_error(),
            })?;
            if !is_payload_file(entry.path(), entry.file_type()) {
                continue;
            }
            let filename = entry.file_name().to_string_lossy();
            if filename == "metadata.json"
                || filename == "overrides.json"
                || filename.ends_with(".part")
            {
                continue;
            }
            let relative = entry
                .path()
                .strip_prefix(dir)
                .map_err(|_| PumasError::Validation {
                    field: "import.filename".into(),
                    message: "Import entry is outside the selected directory".into(),
                })?;
            let name = relative
                .to_str()
                .ok_or_else(|| PumasError::Validation {
                    field: "import.filename".into(),
                    message: "Import filename must be valid UTF-8".into(),
                })?
                .replace(std::path::MAIN_SEPARATOR, "/");
            let size = std::fs::metadata(entry.path())
                .map_err(|error| PumasError::Io {
                    message: "Could not observe an in-place import file".into(),
                    path: Some(entry.path().to_path_buf()),
                    source: Some(error),
                })?
                .len();
            files.push(ModelFileInfo {
                original_name: Some(name.clone()),
                name,
                size: Some(size),
                sha256: None,
                blake3: None,
            });
        }
        files.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(files)
    }
}

/// Specification for in-place import (model files already in final location).
///
/// Unlike `ModelImportSpec` which expects a source path to copy FROM,
/// this describes a directory that already contains model files in the library tree.
/// Used for post-download finalization and orphan recovery.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InPlaceImportSpec {
    /// Directory containing the model files (already in library tree).
    pub model_dir: PathBuf,
    /// Official model name.
    pub official_name: String,
    /// Model family/architecture.
    pub family: String,
    /// Model type (llm, diffusion, etc.) — detected from file if None.
    pub model_type: Option<String>,
    /// HuggingFace repo ID (present for downloads, absent for orphans).
    pub repo_id: Option<String>,
    /// Original resolved download request when this import finalizes a download.
    #[serde(default)]
    pub download_request: Option<crate::model_library::DownloadRequest>,
    /// Known SHA256 hash (e.g. from HF LFS metadata) to avoid recomputation.
    pub known_sha256: Option<String>,
    /// Whether to compute hashes if not provided (can be slow for large files).
    pub compute_hashes: bool,
    /// Expected files for this model (from download manifest).
    /// Stored in metadata to enable incomplete model detection.
    pub expected_files: Option<Vec<String>>,
    /// Raw HuggingFace pipeline_tag hint used as medium signal for confidence scoring.
    pub pipeline_tag: Option<String>,
    /// Normalized HuggingFace evidence captured during download preflight.
    pub huggingface_evidence: Option<HuggingFaceEvidence>,
    /// Release or last-modified date from HuggingFace.
    pub release_date: Option<String>,
    /// URL to the remote model page.
    pub download_url: Option<String>,
    /// Serialized HuggingFace cardData JSON payload.
    pub model_card_json: Option<String>,
    /// Resolved license identifier or fallback status.
    pub license_status: Option<String>,
    /// Why the named repository's declarations could not be read, when they
    /// could not. The record carries it as a review reason, written with the
    /// rest of the import.
    #[serde(default)]
    pub source_unavailable: Option<String>,
}

/// Read-only observations of shards beneath canonical library model roots.
///
/// Neither filename coverage nor this report establishes package completeness,
/// repository identity, download authorization, or a durable filesystem snapshot.
/// Consult diagnostics even when no roots or missing ordinals are returned.
#[derive(Debug, Clone)]
pub struct ShardRecoveryDiscovery {
    pub library_root: PathBuf,
    /// False if any relevant layout, directory, or file could not be inspected.
    pub enumeration_complete: bool,
    pub model_roots: Vec<ShardModelDiscovery>,
    pub diagnostics: Vec<ShardRecoveryDiagnostic>,
}

/// One observed `{model_type}/{family}/{model_or_artifact}` storage root.
#[derive(Debug, Clone)]
pub struct ShardModelDiscovery {
    pub model_dir: PathBuf,
    pub library_relative_root: PathBuf,
    pub has_metadata: bool,
    pub enumeration_complete: bool,
    /// Regular files observed relative to this root, without content validation.
    pub observed_files: Vec<PathBuf>,
    pub shard_sets: Vec<ShardSetDiscovery>,
    pub indexes: Vec<ShardIndexDiscovery>,
}

/// One set identified by its full root-relative directory and base/extension.
#[derive(Debug, Clone)]
pub struct ShardSetDiscovery {
    pub relative_directory: PathBuf,
    /// Includes the file extension, for example `model.safetensors`.
    pub base_name: String,
    pub expected_total: Option<usize>,
    pub found_ordinals: Vec<usize>,
    /// Inclusive ranges, bounded by observed files rather than the declared total.
    pub missing_ordinals: Vec<MissingShardRange>,
    pub files: Vec<PathBuf>,
    pub status: ShardSetDiscoveryStatus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingShardRange {
    pub first: usize,
    pub last: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShardSetDiscoveryStatus {
    /// Only the explicitly counted filename ordinals were observed.
    CountedOrdinalsPresent,
    MissingOrdinals,
    /// Invalid, inconsistent, duplicate, or uncounted names prevent a conclusion.
    Ambiguous,
}

/// Evidence from one weight-map index; paths are relative to the model root.
#[derive(Debug, Clone)]
pub struct ShardIndexDiscovery {
    pub relative_path: PathBuf,
    pub referenced_files: Vec<PathBuf>,
    pub missing_files: Vec<PathBuf>,
    /// Syntax and reference names are valid; does not establish package integrity.
    pub valid: bool,
}

#[derive(Debug, Clone)]
pub struct ShardRecoveryDiagnostic {
    /// Library-relative when available; the configured root on root-open failure.
    pub path: PathBuf,
    pub kind: ShardRecoveryDiagnosticKind,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ShardRecoveryDiagnosticKind {
    EnumerationFailed,
    MetadataFailed,
    /// The held binding no longer matched or could not be re-observed. This is
    /// not proof that an actor replaced the directory.
    BindingChanged,
    SymlinkRefused,
    NonCanonicalLayout,
    InvalidShardName,
    InvalidShardOrdinal,
    InconsistentShardTotals,
    DuplicateShardOrdinal,
    AmbiguousShardNames,
    MissingShardIndex,
    InvalidShardIndex,
    MissingIndexedFile,
    ResourceLimit,
    WorkerFailed,
}

/// Lossy legacy discovery descriptor, not an authorized recovery request.
///
/// Names are unverified path-derived guesses. Use `ShardRecoveryDiscovery` for
/// incomplete enumeration, ambiguity, and root-relative shard/index evidence.
#[derive(Debug, Clone)]
pub struct IncompleteShardRecovery {
    /// Directory containing the partial shard files.
    pub model_dir: PathBuf,
    /// Unverified reconstructed HuggingFace repo ID; never download authorization.
    pub repo_id: String,
    /// Model family (from directory path).
    pub family: String,
    /// Official model name (from directory path).
    pub official_name: String,
    /// Model type (from directory path).
    pub model_type: Option<String>,
    /// Observed model files relative to the canonical model root.
    pub existing_files: Vec<String>,
}

/// Descriptor for an interrupted download found in the library tree.
///
/// These directories have `.part` files (indicating an active download was
/// interrupted) but no download persistence entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InterruptedDownload {
    /// Directory containing the partial download.
    pub model_dir: PathBuf,
    /// Repo ID from `.pumas_download` marker file, if present.
    pub repo_id: Option<String>,
    /// Model type — from marker or inferred from directory path.
    pub model_type: Option<String>,
    /// Family — from marker or inferred from directory path.
    pub family: String,
    /// Official name — from marker or inferred from directory path.
    pub inferred_name: String,
    /// The `.part` files found.
    pub part_files: Vec<String>,
    /// Completed (non-`.part`, non-metadata) files found.
    pub completed_files: Vec<String>,
}

/// Result of an orphan recovery scan.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OrphanScanResult {
    /// Number of orphan directories found.
    pub orphans_found: usize,
    /// Number successfully adopted (metadata created and indexed).
    pub adopted: usize,
    /// Errors encountered (directory path, error message).
    pub errors: Vec<(PathBuf, String)>,
}

/// Progress update during import.
#[derive(Debug, Clone)]
pub struct ImportProgress {
    /// Current stage
    pub stage: ImportStage,
    /// Progress (0.0-1.0)
    pub progress: f32,
    /// Status message
    pub message: String,
}

/// Derive task, modalities and review state from `metadata.pipeline_tag`, the
/// way a download records them. Shared by download finalization and by
/// re-identification of imported records.
///
/// `record_pending_mapping` registers an unknown task signature for review;
/// a preview passes false so it leaves the index unchanged.
pub(crate) fn apply_pipeline_task_semantics(
    index: &crate::index::ModelIndex,
    metadata: &mut ModelMetadata,
    record_pending_mapping: bool,
) -> Result<()> {
    // Resolve task semantics from source task label/signature.
    // This path is source-first: use pipeline_tag when provided, then normalize.
    let raw_task_signature = metadata
        .pipeline_tag
        .as_deref()
        .unwrap_or("unknown->unknown");
    let normalized = normalize_task_signature(raw_task_signature);

    metadata.input_modalities = Some(normalized.input_modalities.clone());
    metadata.output_modalities = Some(normalized.output_modalities.clone());

    let active_mapping = index.get_active_task_signature_mapping(&normalized.signature_key)?;
    if active_mapping.is_none() && record_pending_mapping {
        index.upsert_pending_task_signature_mapping(
            &normalized.signature_key,
            &normalized.input_modalities,
            &normalized.output_modalities,
        )?;
    }

    if let Some(pipeline_tag) = metadata
        .pipeline_tag
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        metadata.task_type_primary = Some(pipeline_tag.to_string());
        metadata.task_classification_source = Some("hf-pipeline-tag".to_string());
        metadata.task_classification_confidence = Some(match normalized.normalization_status {
            TaskNormalizationStatus::Ok => 1.0,
            TaskNormalizationStatus::Warning => 0.8,
            TaskNormalizationStatus::Error => 0.0,
        });
    } else {
        match active_mapping {
            Some(mapping) => {
                metadata.task_type_primary = Some(mapping.task_type_primary);
                metadata.task_classification_source = Some("task-signature-mapping".to_string());
                metadata.task_classification_confidence =
                    Some(match normalized.normalization_status {
                        TaskNormalizationStatus::Ok => 1.0,
                        TaskNormalizationStatus::Warning => 0.8,
                        TaskNormalizationStatus::Error => 0.0,
                    });
            }
            None => {
                metadata.task_type_primary = Some("unknown".to_string());
                metadata.task_classification_source =
                    Some("runtime-discovered-signature".to_string());
                metadata.task_classification_confidence = Some(0.0);
                metadata.metadata_needs_review = Some(true);
                metadata.review_status = Some("pending".to_string());
                push_review_reason(metadata, "unknown-task-signature");
            }
        }
    }

    if normalized.normalization_status == TaskNormalizationStatus::Error {
        metadata.task_type_primary = Some("unknown".to_string());
        metadata.task_classification_source = Some("invalid-task-signature".to_string());
        metadata.task_classification_confidence = Some(0.0);
        metadata.metadata_needs_review = Some(true);
        metadata.review_status = Some("pending".to_string());
        push_review_reason(metadata, "invalid-task-signature");
    } else if normalized.normalization_status == TaskNormalizationStatus::Warning {
        metadata.metadata_needs_review = Some(true);
        metadata.review_status = Some("pending".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;

    async fn setup() -> (TempDir, Arc<ModelLibrary>) {
        let temp_dir = TempDir::new().unwrap();
        std::fs::create_dir(temp_dir.path().join("downloads")).unwrap();
        let library = Arc::new(ModelLibrary::new(temp_dir.path()).await.unwrap());
        library
            .install_mutation_authority(
                crate::api::RuntimeTasks::new(),
                crate::model_library::DownloadDestinationRoot::open(library.library_root())
                    .unwrap(),
                Arc::new(crate::model_library::DownloadPersistence::new(
                    &temp_dir.path().join("downloads"),
                )),
            )
            .unwrap();
        (temp_dir, library)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_unreadable_license_does_not_fail_recording_the_import() {
        use std::os::unix::fs::PermissionsExt;
        let (temp, library) = setup().await;
        let model_dir = temp.path().join("llm/acme/model");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("README.md"), "# card").unwrap();
        let license = model_dir.join("LICENSE");
        std::fs::write(&license, "Apache").unwrap();
        std::fs::set_permissions(&license, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&license).is_ok() {
            // Running with privileges that ignore file modes; nothing to prove.
            return;
        }
        let metadata = ModelMetadata {
            model_id: Some("llm/acme/model".into()),
            ..Default::default()
        };
        let recorded = record_stored_companions(
            &library,
            &model_dir,
            metadata,
            Some("acme/model"),
            &DownloadRevision::legacy_main(),
        )
        .await
        .unwrap();
        std::fs::set_permissions(&license, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(recorded.model_id.as_deref(), Some("llm/acme/model"));
        assert!(recorded.license_artifact.is_none());
    }

    pub(super) async fn custody_fixture() -> (
        TempDir,
        Arc<ModelLibrary>,
        Arc<crate::model_library::download_store::DownloadPersistence>,
        crate::api::RuntimeTasks,
        crate::model_library::download_recovery::DownloadDestinationRoot,
    ) {
        let temp = TempDir::new().unwrap();
        let library = Arc::new(
            ModelLibrary::new(temp.path().join("library"))
                .await
                .unwrap(),
        );
        let downloads =
            Arc::new(crate::model_library::download_store::DownloadPersistence::new(temp.path()));
        let tasks = crate::api::RuntimeTasks::new();
        let root = crate::model_library::download_recovery::DownloadDestinationRoot::open(
            library.library_root(),
        )
        .unwrap();
        library
            .install_mutation_authority(tasks.clone(), root.clone(), downloads.clone())
            .unwrap();
        (temp, library, downloads, tasks, root)
    }

    pub(super) fn orphan_spec(path: &Path) -> InPlaceImportSpec {
        InPlaceImportSpec {
            model_dir: path.into(),
            official_name: "model".into(),
            family: "publisher".into(),
            model_type: Some("vision".into()),
            repo_id: None,
            download_request: None,
            known_sha256: None,
            compute_hashes: false,
            expected_files: None,
            pipeline_tag: None,
            huggingface_evidence: None,
            release_date: None,
            download_url: None,
            model_card_json: None,
            license_status: None,
            source_unavailable: None,
        }
    }

    pub(super) fn real_admission(
        downloads: &crate::model_library::download_store::DownloadPersistence,
        root: &crate::model_library::download_recovery::DownloadDestinationRoot,
        info: &DownloadCompletionInfo,
        id: &str,
    ) -> String {
        use crate::model_library::download_store::*;
        let attempt = uuid::Uuid::new_v4().to_string();
        let request = DownloadAdmissionRequest {
            snapshot: PersistedDownload {
                download_id: id.into(),
                repo_id: info.download_request.repo_id.clone(),
                filename: info.filename.clone(),
                filenames: info.filenames.clone(),
                dest_dir: info.dest_dir.clone(),
                total_bytes: Some(4),
                status: crate::models::DownloadStatus::Queued,
                download_request: info.download_request.clone(),
                revision: None,
                created_at: chrono::Utc::now().to_rfc3339(),
                known_sha256: None,
                huggingface_evidence: None,
                error: None,
                notices: Vec::new(),
                volume: None,
            },
            domain: DownloadAdmissionDomain::Ambient,
            destination: root
                .resolve(&info.dest_dir)
                .unwrap()
                .persisted_identity()
                .unwrap(),
            requested_payload_files: info.filenames.clone(),
            execution_files: info.filenames.clone(),
        };
        downloads
            .admit_download(&attempt, &request)
            .unwrap()
            .into_result()
            .unwrap();
        attempt
    }

    #[tokio::test]
    async fn custody_guard_refuses_unconfigured_direct_import_even_with_metadata() {
        let temp = TempDir::new().unwrap();
        let library = Arc::new(ModelLibrary::new(temp.path()).await.unwrap());
        let model = library.build_model_path("vision", "publisher", "model");
        std::fs::create_dir_all(&model).unwrap();
        std::fs::write(model.join("metadata.json"), b"{}").unwrap();
        let error = ModelImporter::new(library.clone())
            .import_in_place(&orphan_spec(&model))
            .await
            .unwrap_err();
        assert!(matches!(error, PumasError::Config { .. }));
        assert!(error.to_string().contains("authority unavailable"));
        assert_eq!(std::fs::read(model.join("metadata.json")).unwrap(), b"{}");
        assert!(library
            .index()
            .get("vision/publisher/model")
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn custody_guard_precedes_metadata_shortcuts_and_diffusers_for_all_retained_phases() {
        use crate::acquisition::*;
        for phase in [
            AcquisitionPhase::Transferring,
            AcquisitionPhase::FilesReady,
            AcquisitionPhase::Using {
                lease: uuid::Uuid::new_v4(),
            },
        ] {
            for branch in ["plain", "metadata", "diffusers"] {
                let (_temp, library, downloads, tasks, root) = custody_fixture().await;
                let model = if branch == "diffusers" {
                    create_external_diffusers_bundle(
                        &library.library_root().join("diffusion/publisher"),
                    )
                } else {
                    let model = library.build_model_path("vision", "publisher", "model");
                    std::fs::create_dir_all(&model).unwrap();
                    std::fs::write(model.join("detector.onnx"), b"data").unwrap();
                    model
                };
                if branch == "metadata" {
                    std::fs::write(model.join("metadata.json"), b"{}").unwrap();
                }
                let file = if branch == "diffusers" {
                    "model_index.json"
                } else {
                    "detector.onnx"
                };
                let manifest = ArtifactManifest::new(
                    ArtifactSourceIdentity::new(
                        "fixture",
                        "object",
                        ArtifactRevisionEvidence::new(
                            "fixture.rev",
                            "v1",
                            RevisionStrength::Immutable,
                        )
                        .unwrap(),
                    )
                    .unwrap(),
                    vec![ArtifactFile::new(
                        file,
                        file,
                        None,
                        None,
                        FileVerificationRequirement::CompleteRepresentation,
                    )
                    .unwrap()],
                )
                .unwrap();
                let grant = Arc::new(root.try_acquire_execution_grant().unwrap());
                let workspace = root
                    .resolve(&model)
                    .unwrap()
                    .acquisition_workspace(grant.clone())
                    .unwrap();
                let files = if phase == AcquisitionPhase::Transferring {
                    Vec::new()
                } else {
                    workspace.seal(&manifest).unwrap()
                };
                let id = uuid::Uuid::new_v4();
                downloads
                    .acquisition_store()
                    .update_acquisitions(|records| {
                        records.insert(
                            id,
                            AcquisitionRecord {
                                id,
                                demand: AcquisitionDemand {
                                    consumer: "fixture.consumer".into(),
                                    operation: id.to_string(),
                                },
                                manifest,
                                workspace: workspace.identity().clone(),
                                phase: phase.clone(),
                                files,
                            },
                        );
                        Ok(())
                    })
                    .unwrap();
                drop(workspace);
                drop(grant);
                let before = std::fs::read(model.join("metadata.json")).ok();
                assert!(
                    matches!(
                        ModelImporter::new(library.clone())
                            .import_in_place(&orphan_spec(&model))
                            .await,
                        Err(PumasError::DownloadRootBusy)
                    ),
                    "{phase:?}/{branch}"
                );
                assert_eq!(std::fs::read(model.join("metadata.json")).ok(), before);
                assert!(library
                    .index()
                    .get(&library.get_model_id(&model).unwrap())
                    .unwrap()
                    .is_none());
                tasks.shutdown_owned().await.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn custody_guard_retains_metadata_worker_and_shutdown_receipt_after_caller_drop() {
        for (panic_worker, index_shortcut) in [(false, false), (true, false), (false, true)] {
            let (_temp, library, _downloads, tasks, root) = custody_fixture().await;
            let model = library.build_model_path("vision", "publisher", "model");
            std::fs::create_dir_all(&model).unwrap();
            std::fs::write(model.join("detector.onnx"), b"data").unwrap();
            if index_shortcut {
                library
                    .save_metadata(
                        &model,
                        &ModelMetadata {
                            model_id: Some("vision/publisher/model".into()),
                            model_type: Some("vision".into()),
                            pipeline_tag: Some("image-classification".into()),
                            ..Default::default()
                        },
                    )
                    .await
                    .unwrap();
            }
            let (entered_tx, entered) = tokio::sync::oneshot::channel();
            let entered_tx = std::sync::Mutex::new(Some(entered_tx));
            let (release_tx, release) = std::sync::mpsc::channel();
            let release = std::sync::Mutex::new(release);
            library.set_metadata_write_notifier(Some(Arc::new(move |_| {
                if let Some(sender) = entered_tx.lock().unwrap().take() {
                    sender.send(()).unwrap();
                    release.lock().unwrap().recv().unwrap();
                    assert!(!panic_worker, "held import metadata sentinel panic");
                }
            })));
            let importer = ModelImporter::new(library.clone());
            let info = completed_download(&model, false);
            let caller = tokio::spawn(async move {
                if index_shortcut {
                    importer.import_in_place(&orphan_spec(&info.dest_dir)).await
                } else {
                    importer.finalize_downloaded_directory(&info).await
                }
            });
            tokio::time::timeout(std::time::Duration::from_secs(5), entered)
                .await
                .unwrap()
                .unwrap();
            caller.abort();
            assert!(caller.await.unwrap_err().is_cancelled());
            let shutdown_tasks = tasks.clone();
            let shutdown = tokio::spawn(async move { shutdown_tasks.shutdown_owned().await });
            tokio::task::yield_now().await;
            assert!(!shutdown.is_finished());
            assert!(matches!(
                root.try_acquire_execution_grant(),
                Err(PumasError::DownloadRootBusy)
            ));
            release_tx.send(()).unwrap();
            let result = tokio::time::timeout(std::time::Duration::from_secs(5), shutdown)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(result.is_err(), panic_worker);
            assert!(root.try_acquire_execution_grant().is_ok());
            assert_eq!(
                library
                    .index()
                    .get("vision/publisher/model")
                    .unwrap()
                    .is_some(),
                !panic_worker
            );
            assert_eq!(std::fs::read(model.join("detector.onnx")).unwrap(), b"data");
            library.set_metadata_write_notifier(None);
        }
    }

    #[tokio::test]
    async fn custody_guard_refuses_root_and_destination_replacement_at_real_metadata_effect() {
        #[cfg(windows)]
        fn directory_identity(path: &Path) -> (u32, u64) {
            use cap_primitives::fs::_WindowsByHandle;
            // Drop this observation handle before attempting replacement; the
            // fixture must not introduce a new long-lived rename blocker.
            let directory = crate::platform::capability_fs::open_directory(path).unwrap();
            let metadata = directory.dir_metadata().unwrap();
            (
                metadata.volume_serial_number().unwrap(),
                metadata.file_index().unwrap(),
            )
        }

        for replace_root in [false, true] {
            let (temp, library, _downloads, tasks, _root) = custody_fixture().await;
            #[cfg(windows)]
            let root = _root;
            let model = library.build_model_path("vision", "publisher", "model");
            std::fs::create_dir_all(&model).unwrap();
            std::fs::write(model.join("detector.onnx"), b"data").unwrap();
            let library_root = library.library_root().to_path_buf();
            let target = if replace_root {
                library_root.clone()
            } else {
                model.clone()
            };
            let displaced = temp.path().join("displaced");
            let retained_model = if replace_root {
                displaced.join("vision/publisher/model")
            } else {
                displaced.clone()
            };
            let replacement_model = model.clone();
            #[cfg(windows)]
            let original_identity = (
                directory_identity(&library_root),
                directory_identity(&model),
            );
            let replaced = Arc::new(std::sync::Mutex::new(None));
            let observed = replaced.clone();
            let displaced_for_hook = displaced.clone();
            #[cfg(windows)]
            let root_for_hook = root.clone();
            library.set_metadata_write_notifier(Some(Arc::new(move |_| {
                let mut outcome = observed.lock().unwrap();
                if outcome.is_some() { return; }
                match std::fs::rename(&target, &displaced_for_hook) {
                    Ok(()) => {
                        std::fs::create_dir_all(&replacement_model).unwrap();
                        std::fs::write(replacement_model.join("sentinel"), b"replacement").unwrap();
                        *outcome = Some(true);
                    }
                    #[cfg(windows)]
                    Err(error) if matches!(error.raw_os_error(), Some(code)
                        if code == windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED as i32
                            || code == windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION as i32) => {
                        // Windows can prevent replacement while the real owner
                        // holds its root/lock handles. Refusal is valid only if
                        // the original identities and exclusive custody survive.
                        assert_eq!((directory_identity(&library_root), directory_identity(&replacement_model)), original_identity);
                        assert!(!displaced_for_hook.exists());
                        assert!(!replacement_model.join("sentinel").exists());
                        assert_eq!(std::fs::read(replacement_model.join("detector.onnx")).unwrap(), b"data");
                        assert!(matches!(root_for_hook.try_acquire_execution_grant(), Err(PumasError::DownloadRootBusy)));
                        *outcome = Some(false);
                    }
                    Err(error) => panic!("unexpected replacement failure: {error:?}"),
                }
            })));
            let result = ModelImporter::new(library.clone())
                .finalize_downloaded_directory(&completed_download(&model, false))
                .await;
            library.set_metadata_write_notifier(None);
            let replaced = replaced
                .lock()
                .unwrap()
                .expect("real metadata effect was not observed");
            if replaced {
                let error = result.unwrap_err();
                assert!(
                    matches!(&error, PumasError::Io { source: Some(source), .. }
                    if source.kind() == std::io::ErrorKind::PermissionDenied
                        && source.to_string() == "download recovery path is outside its verified filesystem authority"),
                    "{error}"
                );
                assert!(!model.join("metadata.json").exists());
                assert!(!retained_model.join("metadata.json").exists());
                assert_eq!(
                    std::fs::read(model.join("sentinel")).unwrap(),
                    b"replacement"
                );
                assert_eq!(
                    std::fs::read(retained_model.join("detector.onnx")).unwrap(),
                    b"data"
                );
                assert!(library
                    .index()
                    .get("vision/publisher/model")
                    .unwrap()
                    .is_none());
                assert!(tasks.shutdown_owned().await.is_err());
            } else {
                #[cfg(not(windows))]
                panic!("only structured Windows refusal is accepted");
                #[cfg(windows)]
                {
                    assert!(result.unwrap().success);
                    assert!(!displaced.exists());
                    assert!(!model.join("sentinel").exists());
                    assert_eq!(
                        (
                            directory_identity(library.library_root()),
                            directory_identity(&model)
                        ),
                        original_identity
                    );
                    assert_eq!(std::fs::read(model.join("detector.onnx")).unwrap(), b"data");
                    assert!(model.join("metadata.json").is_file());
                    assert!(library
                        .index()
                        .get("vision/publisher/model")
                        .unwrap()
                        .is_some());
                    assert!(root.try_acquire_execution_grant().is_ok());
                    tasks.shutdown_owned().await.unwrap();
                    tasks.shutdown_owned().await.unwrap();
                }
            }
        }
    }

    #[tokio::test]
    async fn custody_guard_hf_stage_proofs_preserve_followers_and_refuse_stale_use() {
        use crate::acquisition::task_custody::TaskRole;
        use crate::acquisition::*;
        use crate::model_library::download_store::DownloadAdmissionDomain;
        let (_temp, library, downloads, tasks, root) = custody_fixture().await;
        let model = library.build_model_path("vision", "publisher", "model");
        std::fs::create_dir_all(&model).unwrap();
        std::fs::write(model.join("detector.onnx"), b"data").unwrap();
        let mut info = completed_download(&model, false);
        info.download_id = "owner".into();
        let attempt = real_admission(&downloads, &root, &info, "owner");
        let follower = real_admission(&downloads, &root, &info, "follower");
        let acquisition = Arc::new(AcquisitionService::new(downloads.acquisition_store()));
        let scope = acquisition
            .supervisor()
            .open_scope(|| async { Ok(()) })
            .unwrap();
        let (result_tx, result) = tokio::sync::oneshot::channel();
        let worker_acquisition = acquisition.clone();
        let worker_library = library.clone();
        let external_store =
            crate::model_library::download_store::DownloadPersistence::new(_temp.path());
        let worker_downloads = downloads.clone();
        let prepared = scope
            .prepare(
                "owner".into(),
                TaskRole::Worker,
                move |context| async move {
                    let result = async {
                        let grant = Arc::new(root.try_acquire_execution_grant()?);
                        let context = context.with_effect_lease(Some(grant.clone()));
                        let workspace =
                            root.resolve(&model)?.acquisition_workspace(grant.clone())?;
                        let manifest = ArtifactManifest::new(
                            ArtifactSourceIdentity::new(
                                "huggingface",
                                &info.download_request.repo_id,
                                ArtifactRevisionEvidence::new(
                                    "huggingface.commit",
                                    "main",
                                    RevisionStrength::Weak,
                                )
                                .unwrap(),
                            )
                            .unwrap(),
                            vec![ArtifactFile::new(
                                "detector.onnx",
                                "detector.onnx",
                                Some(4),
                                None,
                                FileVerificationRequirement::CompleteRepresentation,
                            )
                            .unwrap()],
                        )
                        .unwrap();
                        let operation = worker_acquisition
                            .begin(
                                &context,
                                AcquisitionDemand {
                                    consumer: "hf.model".into(),
                                    operation: attempt.clone(),
                                },
                                manifest,
                                workspace.identity().clone(),
                                None,
                            )
                            .await?;
                        let partial = ModelPartialImportCapability::new(
                            worker_acquisition.transfer_proof(&context, &operation, &workspace)?,
                            "owner",
                            DownloadAdmissionDomain::Ambient,
                            grant.clone(),
                        );
                        let importer = ModelImporter::new(worker_library.clone());
                        let aux = AuxFilesCompleteInfo {
                            download_id: "owner".into(),
                            dest_dir: model.clone(),
                            filenames: info.filenames.clone(),
                            download_request: info.download_request.clone(),
                            total_bytes: Some(4),
                            huggingface_evidence: None,
                        };
                        importer
                            .upsert_download_metadata_stub_with_capability(
                                &aux,
                                &DownloadRevision::legacy_main(),
                                &context,
                                partial,
                            )
                            .await?;
                        assert_eq!(
                            worker_library
                                .load_metadata(&model)?
                                .unwrap()
                                .match_source
                                .as_deref(),
                            Some("download_partial")
                        );
                        assert!(worker_library
                            .index()
                            .get("vision/publisher/model")?
                            .is_some());
                        // Stage isolation is enforced even on the privately scoped clone.
                        let partial = ModelPartialImportCapability::new(
                            worker_acquisition.transfer_proof(&context, &operation, &workspace)?,
                            "owner",
                            DownloadAdmissionDomain::Ambient,
                            grant.clone(),
                        );
                        let guard = worker_library
                            .mutation_authority()?
                            .protect_partial_import(&model, partial, context.clone())?;
                        let scoped = worker_library.with_import_guard(guard);
                        assert!(scoped
                            .resolve_model_package_facts("vision/publisher/model")
                            .await
                            .unwrap_err()
                            .to_string()
                            .contains("Partial metadata authority"));
                        drop(scoped);
                        let lease = worker_acquisition
                            .files_ready(&context, operation, workspace)
                            .await?;
                        // A proof for the right lease cannot authorize another selection.
                        let wrong = ModelFinalImportCapability::new(
                            worker_acquisition.use_proof(&context, &lease)?,
                            "owner",
                            DownloadAdmissionDomain::Ambient,
                            grant.clone(),
                            Arc::new(
                                crate::model_library::mutation_authority::DownloadCancellation::new(
                                ),
                            ),
                        );
                        assert!(wrong
                            .validate_provenance("owner", "other/repo", "main", &info.filenames)
                            .is_err());
                        // Synthetic wrong-token fault on the actual canonical
                        // store: an authentic runtime lease cannot execute if
                        // current durable consumer custody names another use.
                        let proof = worker_acquisition.use_proof(&context, &lease)?;
                        let expected = proof.into_proof().record().clone();
                        let mismatched = ModelFinalImportCapability::new(
                            worker_acquisition.use_proof(&context, &lease)?,
                            "owner",
                            DownloadAdmissionDomain::Ambient,
                            grant.clone(),
                            Arc::new(
                                crate::model_library::mutation_authority::DownloadCancellation::new(
                                ),
                            ),
                        );
                        worker_downloads
                            .acquisition_store()
                            .update_acquisitions(|records| {
                                records.get_mut(&expected.id).unwrap().phase =
                                    AcquisitionPhase::Using {
                                        lease: uuid::Uuid::new_v4(),
                                    };
                                Ok(())
                            })?;
                        let before_wrong_token = std::fs::read(model.join("metadata.json"))?;
                        assert!(importer
                            .finalize_downloaded_directory_with_capability(
                                &info,
                                &DownloadRevision::legacy_main(),
                                &context,
                                mismatched,
                            )
                            .await
                            .unwrap_err()
                            .to_string()
                            .contains("stale"));
                        assert_eq!(
                            std::fs::read(model.join("metadata.json"))?,
                            before_wrong_token
                        );
                        worker_downloads
                            .acquisition_store()
                            .update_acquisitions(|records| {
                                records.insert(expected.id, expected);
                                Ok(())
                            })?;
                        let capability = ModelFinalImportCapability::new(
                            worker_acquisition.use_proof(&context, &lease)?,
                            "owner",
                            DownloadAdmissionDomain::Ambient,
                            grant.clone(),
                            Arc::new(
                                crate::model_library::mutation_authority::DownloadCancellation::new(
                                ),
                            ),
                        );
                        importer
                            .finalize_downloaded_directory_with_capability(
                                &info,
                                &DownloadRevision::legacy_main(),
                                &context,
                                capability,
                            )
                            .await?;
                        assert_ne!(
                            worker_library
                                .load_metadata(&model)?
                                .unwrap()
                                .match_source
                                .as_deref(),
                            Some("download_partial")
                        );
                        let hidden_attempt =
                            real_admission(&external_store, &root, &info, "hidden-follower");
                        assert!(worker_downloads
                            .load_lifecycle_inventory_strict()?
                            .hidden_admissions
                            .contains_key("hidden-follower"));
                        let hidden = ModelFinalImportCapability::new(
                            worker_acquisition.use_proof(&context, &lease)?,
                            "owner",
                            DownloadAdmissionDomain::Ambient,
                            grant.clone(),
                            Arc::new(
                                crate::model_library::mutation_authority::DownloadCancellation::new(
                                ),
                            ),
                        );
                        let before_hidden = std::fs::read(model.join("metadata.json"))?;
                        assert!(matches!(
                            importer
                                .finalize_downloaded_directory_with_capability(
                                    &info,
                                    &DownloadRevision::legacy_main(),
                                    &context,
                                    hidden
                                )
                                .await,
                            Err(PumasError::DownloadRootBusy)
                        ));
                        assert_eq!(std::fs::read(model.join("metadata.json"))?, before_hidden);
                        assert_eq!(
                            external_store
                                .load_lifecycle_inventory_strict()?
                                .queue_admissions["hidden-follower"]
                                .attempt_id,
                            hidden_attempt
                        );
                        let stale = ModelFinalImportCapability::new(
                            worker_acquisition.use_proof(&context, &lease)?,
                            "owner",
                            DownloadAdmissionDomain::Ambient,
                            grant.clone(),
                            Arc::new(
                                crate::model_library::mutation_authority::DownloadCancellation::new(
                                ),
                            ),
                        );
                        // Actual durable settlement invalidates an earlier unconsumed proof.
                        worker_acquisition.acknowledge(&context, lease).await?;
                        let before = std::fs::read(model.join("metadata.json"))?;
                        let error = importer
                            .finalize_downloaded_directory_with_capability(
                                &info,
                                &DownloadRevision::legacy_main(),
                                &context,
                                stale,
                            )
                            .await
                            .unwrap_err();
                        assert!(error.to_string().contains("stale"), "{error}");
                        assert_eq!(std::fs::read(model.join("metadata.json"))?, before);
                        let inventory = worker_downloads.load_lifecycle_inventory_strict()?;
                        assert_eq!(inventory.queue_admissions["follower"].attempt_id, follower);
                        assert_eq!(inventory.queue_admissions["owner"].attempt_id, attempt);
                        Ok::<_, PumasError>(())
                    }
                    .await;
                    result_tx.send(result).unwrap();
                },
            )
            .unwrap();
        scope.install_gated(prepared).unwrap().start();
        // Liveness bound only: the worker performs several real durable-store
        // and metadata writes, which can exceed 5s on Windows CI file systems.
        tokio::time::timeout(std::time::Duration::from_secs(30), result)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        // The negative stale-use probe is a synthetic invocation on real custody;
        // it is deliberately reported as a failed owned effect by this owner.
        assert!(acquisition.shutdown().await.is_err());
        tasks.shutdown_owned().await.unwrap();
        let records = downloads.acquisition_store().acquisitions().unwrap();
        assert!(matches!(
            records.values().next().unwrap().phase,
            AcquisitionPhase::Adopted { .. }
        ));
    }

    #[tokio::test]
    async fn custody_guard_refuses_hidden_pending_and_settled_quarantine_without_effects() {
        use crate::model_library::download_store::*;
        for state in ["hidden", "pending", "quarantine"] {
            let temp = TempDir::new().unwrap();
            let library = Arc::new(
                ModelLibrary::new(temp.path().join("library"))
                    .await
                    .unwrap(),
            );
            let root = crate::model_library::download_recovery::DownloadDestinationRoot::open(
                library.library_root(),
            )
            .unwrap();
            let model = library.build_model_path("vision", "publisher", "model");
            std::fs::create_dir_all(&model).unwrap();
            std::fs::write(model.join("detector.onnx"), b"data").unwrap();
            let original = Arc::new(DownloadPersistence::new(temp.path()));
            let attempt = real_admission(
                &original,
                &root,
                &completed_download(&model, false),
                "retained",
            );
            if state != "hidden" {
                let snapshot = original
                    .load_lifecycle_inventory_strict()
                    .unwrap()
                    .downloads[0]
                    .clone();
                original
                    .begin_lifecycle_quarantine(
                        &snapshot,
                        LifecycleQuarantineDomain::Ambient,
                        state == "quarantine",
                        Some(&attempt),
                    )
                    .unwrap();
                if state == "quarantine" {
                    assert!(original.verify_lifecycle_quarantine("retained").unwrap());
                }
            }
            let downloads = if state == "hidden" {
                Arc::new(DownloadPersistence::new(temp.path()))
            } else {
                original
            };
            let inventory = downloads.load_lifecycle_inventory_strict().unwrap();
            if state == "hidden" {
                assert!(inventory.hidden_admissions.contains_key("retained"));
            } else {
                assert_eq!(
                    inventory.quarantines["retained"].disposition,
                    if state == "pending" {
                        LifecycleCleanupDisposition::Pending
                    } else {
                        LifecycleCleanupDisposition::Verified
                    }
                );
            }
            let tasks = crate::api::RuntimeTasks::new();
            library
                .install_mutation_authority(tasks.clone(), root, downloads)
                .unwrap();
            assert!(
                matches!(
                    ModelImporter::new(library.clone())
                        .import_in_place(&orphan_spec(&model))
                        .await,
                    Err(PumasError::DownloadRootBusy)
                ),
                "{state}"
            );
            assert!(!model.join("metadata.json").exists());
            assert!(library
                .index()
                .get("vision/publisher/model")
                .unwrap()
                .is_none());
            tasks.shutdown_owned().await.unwrap();
        }
    }

    pub(super) fn completed_download(model_dir: &Path, diffusers: bool) -> DownloadCompletionInfo {
        DownloadCompletionInfo {
            download_id: "truthful-finalization".into(),
            dest_dir: model_dir.to_path_buf(),
            filename: if diffusers {
                "model_index.json"
            } else {
                "detector.onnx"
            }
            .into(),
            filenames: vec![if diffusers {
                "model_index.json"
            } else {
                "detector.onnx"
            }
            .into()],
            download_request: crate::model_library::DownloadRequest {
                repo_id: "publisher/finalized-model".into(),
                family: "publisher".into(),
                official_name: "Finalized Model".into(),
                model_type: Some(if diffusers { "diffusion" } else { "vision" }.into()),
                pipeline_tag: Some(
                    if diffusers {
                        "text-to-image"
                    } else {
                        "zero-shot-object-detection"
                    }
                    .into(),
                ),
                bundle_format: diffusers.then_some(crate::models::BundleFormat::DiffusersDirectory),
                release_date: Some("2026-09-05".into()),
                download_url: Some("https://huggingface.co/publisher/finalized-model".into()),
                license_status: Some("apache-2.0".into()),
                quant: None,
                filename: None,
                filenames: Some(vec![if diffusers {
                    "model_index.json"
                } else {
                    "detector.onnx"
                }
                .into()]),
                pipeline_class: None,
                model_card_json: None,
            },
            known_sha256: None,
            huggingface_evidence: Some(HuggingFaceEvidence {
                repo_id: Some("publisher/finalized-model".into()),
                ..Default::default()
            }),
        }
    }

    #[tokio::test]
    async fn downloaded_finalization_retains_metadata_and_retries_real_index_failure() {
        assert_downloaded_finalization_index_retry(false).await;
    }

    #[tokio::test]
    async fn downloaded_diffusers_finalization_retains_provenance_after_index_failure() {
        assert_downloaded_finalization_index_retry(true).await;
    }

    #[tokio::test]
    async fn pinned_download_finalization_records_exact_revision_for_all_import_paths() {
        const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

        for diffusers in [false, true] {
            let (_temp, library) = setup().await;
            let importer = ModelImporter::new(library.clone());
            let model_dir = if diffusers {
                create_external_diffusers_bundle(
                    &library.library_root().join("diffusion/publisher"),
                )
            } else {
                let model_dir = library.build_model_path("vision", "publisher", "finalized-model");
                std::fs::create_dir_all(&model_dir).unwrap();
                std::fs::write(model_dir.join("detector.onnx"), b"downloaded payload").unwrap();
                model_dir
            };
            let info = completed_download(&model_dir, diffusers);
            let revision = DownloadRevision::from_commit(COMMIT).unwrap();
            let connection = rusqlite::Connection::open(library.index().db_path()).unwrap();
            connection
                .execute_batch(
                    "CREATE TRIGGER refuse_pinned_finalization_index BEFORE INSERT ON models BEGIN SELECT RAISE(ABORT, 'injected pinned finalization index failure'); END;",
                )
                .unwrap();

            let error = importer
                .finalize_downloaded_directory_at_revision(&info, &revision)
                .await
                .unwrap_err();

            assert!(error
                .to_string()
                .contains("injected pinned finalization index failure"));
            let metadata = library.load_metadata(&model_dir).unwrap().unwrap();
            assert_eq!(metadata.upstream_revision.as_deref(), Some(COMMIT));
            let model_id = library.get_model_id(&model_dir).unwrap();
            assert!(library.index().get(&model_id).unwrap().is_none());

            connection
                .execute_batch("DROP TRIGGER refuse_pinned_finalization_index;")
                .unwrap();
            let result = importer
                .finalize_downloaded_directory_at_revision(&info, &revision)
                .await
                .unwrap();
            assert!(result.success);
            assert!(library.index().get(&model_id).unwrap().is_some());
            assert_eq!(
                library
                    .load_metadata(&model_dir)
                    .unwrap()
                    .unwrap()
                    .upstream_revision
                    .as_deref(),
                Some(COMMIT)
            );
        }
    }

    #[tokio::test]
    async fn pinned_finalization_requires_canonical_facts_before_success() {
        use crate::index::ModelPackageFactsCacheScope;

        let (_temp, library) = setup().await;
        let importer = ModelImporter::new(library.clone());
        let model_dir = library.build_model_path("vision", "publisher", "facts-model");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("detector.onnx"), b"downloaded payload").unwrap();
        let info = completed_download(&model_dir, false);
        let revision = DownloadRevision::from_commit(&"a".repeat(40)).unwrap();
        let connection = rusqlite::Connection::open(library.index().db_path()).unwrap();
        connection.execute_batch(
            "CREATE TRIGGER refuse_pinned_facts BEFORE INSERT ON model_package_facts_cache BEGIN SELECT RAISE(ABORT, 'injected pinned facts failure'); END;",
        ).unwrap();
        let error = importer
            .finalize_downloaded_directory_at_revision(&info, &revision)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("injected pinned facts failure"));
        assert!(model_dir.join("detector.onnx").is_file());
        connection
            .execute_batch("DROP TRIGGER refuse_pinned_facts;")
            .unwrap();
        assert!(
            importer
                .finalize_downloaded_directory_at_revision(&info, &revision)
                .await
                .unwrap()
                .success
        );
        let metadata = library.load_metadata(&model_dir).unwrap().unwrap();
        let model_id = library.get_model_id(&model_dir).unwrap();
        for scope in [
            ModelPackageFactsCacheScope::Summary,
            ModelPackageFactsCacheScope::Detail,
        ] {
            let cached = library
                .index()
                .get_model_package_facts_cache(
                    &model_id,
                    metadata.selected_artifact_id.as_deref(),
                    scope,
                )
                .unwrap();
            assert!(
                cached.is_some(),
                "pinned completion must retain canonical facts"
            );
        }
    }

    async fn assert_downloaded_finalization_index_retry(diffusers: bool) {
        let (_temp, library) = setup().await;
        let importer = ModelImporter::new(library.clone());
        let model_dir = if diffusers {
            create_external_diffusers_bundle(&library.library_root().join("diffusion/publisher"))
        } else {
            let model_dir = library.build_model_path("vision", "publisher", "finalized-model");
            std::fs::create_dir_all(&model_dir).unwrap();
            std::fs::write(model_dir.join("detector.onnx"), b"downloaded payload").unwrap();
            model_dir
        };
        let info = completed_download(&model_dir, diffusers);
        let payload = std::fs::read(model_dir.join(&info.filename)).unwrap();
        let connection = rusqlite::Connection::open(library.index().db_path()).unwrap();
        connection.execute_batch("CREATE TRIGGER refuse_finalization_index BEFORE INSERT ON models BEGIN SELECT RAISE(ABORT, 'injected finalization index failure'); END;").unwrap();

        let result = importer.finalize_downloaded_directory(&info).await;
        assert!(
            result.is_err(),
            "an index rejection must not become successful finalization: {result:?}"
        );
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("injected finalization index failure"));
        let metadata = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(
            metadata.repo_id.as_deref(),
            Some("publisher/finalized-model")
        );
        assert_eq!(metadata.expected_files, Some(info.filenames.clone()));
        assert_eq!(
            metadata.selected_artifact_files,
            Some(info.filenames.clone())
        );
        assert_eq!(metadata.huggingface_evidence, info.huggingface_evidence);
        assert_eq!(metadata.license_status.as_deref(), Some("apache-2.0"));
        assert_eq!(metadata.release_date.as_deref(), Some("2026-09-05"));
        assert_eq!(metadata.download_url, info.download_request.download_url);
        let model_id = library.get_model_id(&model_dir).unwrap();
        assert!(library.index().get(&model_id).unwrap().is_none());
        assert_eq!(
            std::fs::read(model_dir.join(&info.filename)).unwrap(),
            payload
        );

        connection
            .execute_batch("DROP TRIGGER refuse_finalization_index;")
            .unwrap();
        let result = importer.finalize_downloaded_directory(&info).await.unwrap();
        assert!(result.success);
        assert_eq!(result.model_id.as_deref(), Some(model_id.as_str()));
        let indexed = library.index().get(&model_id).unwrap().unwrap();
        assert_eq!(indexed.official_name, "Finalized Model");
        assert_eq!(
            library.load_metadata(&model_dir).unwrap().unwrap().repo_id,
            metadata.repo_id
        );
        assert_eq!(
            library
                .load_metadata(&model_dir)
                .unwrap()
                .unwrap()
                .selected_artifact_id,
            metadata.selected_artifact_id
        );
    }

    #[tokio::test]
    async fn downloaded_finalization_refuses_metadata_obstruction_and_retries() {
        let (_temp, library) = setup().await;
        let importer = ModelImporter::new(library.clone());
        let model_dir = library.build_model_path("vision", "publisher", "finalized-model");
        std::fs::create_dir_all(&model_dir).unwrap();
        let payload = model_dir.join("detector.onnx");
        std::fs::write(&payload, b"downloaded payload").unwrap();
        let stale = ModelMetadata {
            model_id: library.get_model_id(&model_dir),
            model_type: Some("vision".into()),
            official_name: Some("Old Model".into()),
            repo_id: Some("old/publisher".into()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &stale).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();
        let metadata_path = model_dir.join("metadata.json");
        std::fs::remove_file(&metadata_path).unwrap();
        std::fs::create_dir(&metadata_path).unwrap();
        let sentinel = metadata_path.join("retained-evidence");
        std::fs::write(&sentinel, b"do not remove").unwrap();
        let info = completed_download(&model_dir, false);
        assert!(importer.finalize_downloaded_directory(&info).await.is_err());
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"do not remove");
        assert_eq!(std::fs::read(&payload).unwrap(), b"downloaded payload");
        let model_id = library.get_model_id(&model_dir).unwrap();
        assert_eq!(
            library
                .index()
                .get(&model_id)
                .unwrap()
                .unwrap()
                .official_name,
            "Old Model"
        );

        // Repair only this test's obstruction; finalization never removes it.
        std::fs::remove_file(&sentinel).unwrap();
        std::fs::remove_dir(&metadata_path).unwrap();
        assert!(
            importer
                .finalize_downloaded_directory(&info)
                .await
                .unwrap()
                .success
        );
        assert_eq!(
            library
                .index()
                .get(&model_id)
                .unwrap()
                .unwrap()
                .official_name,
            "Finalized Model"
        );
        assert_eq!(
            library
                .load_metadata(&model_dir)
                .unwrap()
                .unwrap()
                .repo_id
                .as_deref(),
            Some("publisher/finalized-model")
        );
    }

    #[tokio::test]
    async fn downloaded_finalization_refuses_false_success_without_deleting_metadata() {
        let (_temp, library) = setup().await;
        let importer = ModelImporter::new(library.clone());
        let model_dir = library.build_model_path("vision", "publisher", "missing-payload");
        std::fs::create_dir_all(&model_dir).unwrap();
        let metadata = ModelMetadata {
            model_id: library.get_model_id(&model_dir),
            repo_id: Some("publisher/finalized-model".into()),
            expected_files: Some(vec!["detector.onnx".into()]),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        let original = std::fs::read(model_dir.join("metadata.json")).unwrap();
        let result = importer
            .finalize_downloaded_directory(&completed_download(&model_dir, false))
            .await;
        assert!(
            matches!(result, Err(PumasError::Validation { field, message }) if field == "download_finalization" && message == "No model files found in directory")
        );
        assert_eq!(
            std::fs::read(model_dir.join("metadata.json")).unwrap(),
            original
        );
        assert!(library
            .index()
            .get(&library.get_model_id(&model_dir).unwrap())
            .unwrap()
            .is_none());

        let outside = TempDir::new().unwrap();
        let result = importer
            .finalize_downloaded_directory(&completed_download(outside.path(), false))
            .await;
        assert!(
            matches!(result, Err(PumasError::Validation { field, .. }) if field == "download_finalization")
        );
        assert!(std::fs::read_dir(outside.path()).unwrap().next().is_none());
    }

    fn create_test_file(dir: &Path, name: &str, content: &[u8]) -> PathBuf {
        let path = dir.join(name);
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(content).unwrap();
        path
    }

    #[tokio::test]
    async fn test_has_orphan_candidates_detects_missing_metadata_model_dir() {
        let (_temp_dir, library) = setup().await;
        let importer = ModelImporter::new(library.clone());
        let orphan_dir = library
            .library_root()
            .join("llm")
            .join("llama")
            .join("candidate");
        std::fs::create_dir_all(&orphan_dir).unwrap();
        create_test_file(&orphan_dir, "weights.gguf", b"ok");

        assert!(importer.has_orphan_candidates());
    }

    #[tokio::test]
    async fn test_has_orphan_candidates_async_detects_missing_metadata_model_dir() {
        let (_temp_dir, library) = setup().await;
        let importer = ModelImporter::new(library.clone());
        let orphan_dir = library
            .library_root()
            .join("llm")
            .join("llama")
            .join("candidate");
        std::fs::create_dir_all(&orphan_dir).unwrap();
        create_test_file(&orphan_dir, "weights.gguf", b"ok");

        assert!(importer.has_orphan_candidates_async().await);
    }

    #[tokio::test]
    #[allow(deprecated)] // Retained public compatibility projection.
    async fn test_recover_incomplete_shards_async_detects_missing_shard_set() {
        let (_temp_dir, library) = setup().await;
        let importer = ModelImporter::new(library.clone());
        let shard_dir = library
            .library_root()
            .join("llm")
            .join("llama")
            .join("tiny-model");
        std::fs::create_dir_all(&shard_dir).unwrap();
        create_test_file(&shard_dir, "weights-00001-of-00002.gguf", b"partial");

        let recoveries = importer.recover_incomplete_shards_async().await;
        assert_eq!(recoveries.len(), 1);
        assert_eq!(recoveries[0].repo_id, "llama/tiny-model");
        assert_eq!(
            recoveries[0].existing_files,
            vec!["weights-00001-of-00002.gguf"]
        );
    }

    #[tokio::test]
    async fn test_find_interrupted_downloads_async_detects_partial_download_dir() {
        let (_temp_dir, library) = setup().await;
        let importer = ModelImporter::new(library.clone());
        let model_dir = library
            .library_root()
            .join("llm")
            .join("llama")
            .join("partial-model");
        std::fs::create_dir_all(&model_dir).unwrap();
        create_test_file(&model_dir, "weights.gguf.part", b"partial");

        let interrupted = importer
            .find_interrupted_downloads_async(std::collections::HashSet::new())
            .await;
        assert_eq!(interrupted.len(), 1);
        assert_eq!(interrupted[0].family, "llama");
        assert_eq!(interrupted[0].inferred_name, "partial-model");
        assert_eq!(interrupted[0].part_files, vec!["weights.gguf.part"]);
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

    pub(super) fn create_external_diffusers_bundle(dir: &Path) -> PathBuf {
        let bundle_root = dir.join("tiny-sd-turbo");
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

    #[tokio::test]
    async fn in_place_import_refuses_a_second_incomplete_shard_set_before_publication() {
        let (_temp, library) = setup().await;
        let importer = ModelImporter::new(library.clone());
        let directory = library.build_model_path("llm", "fixture", "shards");
        std::fs::create_dir_all(&directory).unwrap();
        write_min_safetensors(&directory.join("complete-1-of-2.safetensors"));
        write_min_safetensors(&directory.join("complete-2-of-2.safetensors"));
        write_min_safetensors(&directory.join("incomplete-1-of-2.safetensors"));
        let spec = InPlaceImportSpec {
            model_dir: directory.clone(),
            official_name: "shards".into(),
            family: "fixture".into(),
            model_type: Some("llm".into()),
            repo_id: None,
            download_request: None,
            known_sha256: None,
            compute_hashes: false,
            expected_files: None,
            pipeline_tag: None,
            huggingface_evidence: None,
            release_date: None,
            download_url: None,
            model_card_json: None,
            license_status: None,
            source_unavailable: None,
        };
        let result = importer.import_in_place(&spec).await.unwrap();
        assert!(!result.success);
        assert!(result
            .error
            .as_deref()
            .unwrap()
            .contains("incomplete.safetensors"));
        assert!(!directory.join("metadata.json").exists());
        assert!(library.index().get("llm/fixture/shards").unwrap().is_none());
        assert!(directory.join("complete-1-of-2.safetensors").is_file());
        assert!(directory.join("complete-2-of-2.safetensors").is_file());
        assert!(directory.join("incomplete-1-of-2.safetensors").is_file());
    }

    #[tokio::test]
    async fn in_place_enumeration_preserves_deep_relative_shard_identity() {
        let (_temp, library) = setup().await;
        let importer = ModelImporter::new(library.clone());
        let directory = library.build_model_path("llm", "fixture", "nested");
        std::fs::create_dir_all(directory.join("left/nested")).unwrap();
        std::fs::create_dir_all(directory.join("right/nested")).unwrap();
        write_min_safetensors(&directory.join("left/nested/model-1-of-2.safetensors"));
        write_min_safetensors(&directory.join("right/nested/model-2-of-2.safetensors"));
        let files = importer.enumerate_model_files(&directory).unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].name, "left/nested/model-1-of-2.safetensors");
        assert_eq!(files[1].name, "right/nested/model-2-of-2.safetensors");
        assert!(sharding::validate_explicit_shard_sets(
            files.iter().map(|file| file.name.as_str())
        )
        .is_err());
    }

    /// In-place import is for directories already in the library. One
    /// elsewhere is refused with what to do instead, and nothing is written.
    #[tokio::test]
    async fn in_place_import_outside_the_library_is_refused_with_alternatives() {
        let (_temp, library) = setup().await;
        let importer = ModelImporter::new(library.clone());
        let elsewhere = TempDir::new().unwrap();
        write_min_safetensors(&elsewhere.path().join("model.safetensors"));

        let error = importer
            .import_in_place(&orphan_spec(elsewhere.path()))
            .await
            .unwrap_err();

        let message = error.to_string();
        assert!(matches!(error, PumasError::Validation { .. }), "{message}");
        assert!(message.contains("is not inside the library"), "{message}");
        assert!(message.contains("import_model"), "{message}");
        assert!(message.contains("start_source_import"), "{message}");
        assert!(!elsewhere.path().join("metadata.json").exists());
        // The library root itself is not a model directory either.
        assert!(importer
            .import_in_place(&orphan_spec(library.library_root()))
            .await
            .is_err());
    }

    #[tokio::test]
    async fn test_import_single_file() {
        let (temp_dir, library) = setup().await;
        let importer = ModelImporter::new(library.clone());

        // Create a test safetensors-like file
        let source_dir = temp_dir.path().join("source");
        std::fs::create_dir_all(&source_dir).unwrap();

        // Create a file with safetensors-like header
        let header = b"{}";
        let header_size: u64 = header.len() as u64;
        let mut content = header_size.to_le_bytes().to_vec();
        content.extend_from_slice(header);
        content.extend_from_slice(&[0u8; 1000]); // Add some data

        let source_file = create_test_file(&source_dir, "model.safetensors", &content);

        let spec = ModelImportSpec {
            path: source_file.display().to_string(),
            family: "test".to_string(),
            official_name: "Test Model".to_string(),
            repo_id: None,
            model_type: Some("llm".to_string()),
            subtype: None,
            tags: Some(vec!["test".to_string()]),
            security_acknowledged: Some(true),
        };

        let result = importer.import(&spec).await.unwrap();
        assert!(result.success);
        assert!(result.model_path.is_some());
    }

    #[tokio::test]
    async fn import_keeps_the_callers_repo_id_for_a_gguf() {
        // A local GGUF import that names its Hugging Face source must keep it,
        // so the pending online lookup can target that repository.
        let (temp_dir, library) = setup().await;
        let importer = ModelImporter::new(library.clone());
        let source_dir = temp_dir.path().join("source");
        std::fs::create_dir_all(&source_dir).unwrap();
        let mut content = b"GGUF".to_vec();
        content.extend_from_slice(&3_u32.to_le_bytes());
        content.extend_from_slice(&0_u64.to_le_bytes());
        content.extend_from_slice(&1_u64.to_le_bytes());
        let (key, value) = ("general.architecture", "qwen3");
        content.extend_from_slice(&(key.len() as u64).to_le_bytes());
        content.extend_from_slice(key.as_bytes());
        content.extend_from_slice(&8_u32.to_le_bytes());
        content.extend_from_slice(&(value.len() as u64).to_le_bytes());
        content.extend_from_slice(value.as_bytes());
        content.extend_from_slice(&[0u8; 512]);
        let source_file = create_test_file(&source_dir, "reranker-q8_0.gguf", &content);

        let spec = ModelImportSpec {
            path: source_file.display().to_string(),
            family: "qwen3".to_string(),
            official_name: "Qwen3 Reranker".to_string(),
            repo_id: Some("ggml-org/Qwen3-Reranker-0.6B-Q8_0-GGUF".to_string()),
            model_type: None,
            subtype: None,
            tags: None,
            security_acknowledged: Some(true),
        };
        let result = importer.import(&spec).await.unwrap();
        assert!(result.success, "{:?}", result.error);
        let model_id = result.model_path.unwrap();
        let metadata = library
            .load_metadata(&library.library_root().join(&model_id))
            .unwrap()
            .unwrap();
        assert_eq!(
            metadata.repo_id.as_deref(),
            Some("ggml-org/Qwen3-Reranker-0.6B-Q8_0-GGUF")
        );
        assert_eq!(metadata.pending_online_lookup, Some(true));
    }

    #[tokio::test]
    async fn test_import_pickle_requires_ack() {
        let (temp_dir, library) = setup().await;
        let importer = ModelImporter::new(library.clone());

        let source_dir = temp_dir.path().join("source");
        std::fs::create_dir_all(&source_dir).unwrap();

        // Create a pickle-like file (ZIP header for .pt)
        let content = [0x50, 0x4B, 0x03, 0x04]; // ZIP magic
        let source_file = create_test_file(&source_dir, "model.pt", &content);

        let spec = ModelImportSpec {
            path: source_file.display().to_string(),
            family: "test".to_string(),
            official_name: "Test Model".to_string(),
            repo_id: None,
            model_type: Some("llm".to_string()),
            subtype: None,
            tags: None,
            security_acknowledged: Some(false), // Not acknowledged
        };

        let result = importer.import(&spec).await.unwrap();
        assert!(!result.success);
        assert!(result.error.as_ref().unwrap().contains("Pickle"));
        assert_eq!(result.security_tier, Some(SecurityTier::Pickle));
    }

    #[tokio::test]
    async fn test_batch_import() {
        let (temp_dir, library) = setup().await;
        let importer = ModelImporter::new(library.clone());

        let source_dir = temp_dir.path().join("source");
        std::fs::create_dir_all(&source_dir).unwrap();

        // Create multiple test files
        let mut specs = Vec::new();
        for i in 0..3 {
            let header = b"{}";
            let header_size: u64 = header.len() as u64;
            let mut content = header_size.to_le_bytes().to_vec();
            content.extend_from_slice(header);
            content.extend_from_slice(&[0u8; 100]);

            let source_file =
                create_test_file(&source_dir, &format!("model{}.safetensors", i), &content);

            specs.push(ModelImportSpec {
                path: source_file.display().to_string(),
                family: "test".to_string(),
                official_name: format!("Test Model {}", i),
                repo_id: None,
                model_type: Some("llm".to_string()),
                subtype: None,
                tags: None,
                security_acknowledged: Some(true),
            });
        }

        let results = importer.batch_import(specs, None).await;
        assert_eq!(results.len(), 3);

        let success_count = results.iter().filter(|r| r.success).count();
        assert_eq!(success_count, 3);
    }

    #[tokio::test]
    async fn test_upsert_download_metadata_stub_persists_hf_evidence() {
        let (_temp_dir, library) = setup().await;
        let importer = ModelImporter::new(library.clone());
        let model_dir = library.build_model_path("reranker", "quantfactory", "qwen3-reranker-4b");
        std::fs::create_dir_all(&model_dir).unwrap();

        let info = AuxFilesCompleteInfo {
            download_id: "dl-qwen3-reranker".to_string(),
            dest_dir: model_dir.clone(),
            filenames: vec![
                "qwen3-reranker-4b-q4_k_m.gguf".to_string(),
                "config.json".to_string(),
            ],
            download_request: crate::model_library::DownloadRequest {
                repo_id: "QuantFactory/Qwen3-Reranker-4B-GGUF".to_string(),
                family: "quantfactory".to_string(),
                official_name: "Qwen3-Reranker-4B".to_string(),
                model_type: Some("reranker".to_string()),
                quant: Some("Q4_K_M".to_string()),
                filename: None,
                filenames: None,
                pipeline_tag: Some("text-ranking".to_string()),
                bundle_format: None,
                pipeline_class: None,
                release_date: Some("2026-02-02T00:00:00Z".to_string()),
                download_url: Some(
                    "https://huggingface.co/QuantFactory/Qwen3-Reranker-4B-GGUF".to_string(),
                ),
                model_card_json: Some(
                    r#"{"license":"apache-2.0","tags":["reranker"]}"#.to_string(),
                ),
                license_status: Some("apache-2.0".to_string()),
            },
            total_bytes: Some(1024),
            huggingface_evidence: Some(HuggingFaceEvidence {
                repo_id: Some("QuantFactory/Qwen3-Reranker-4B-GGUF".to_string()),
                remote_kind: Some("text-ranking".to_string()),
                pipeline_tag: Some("text-ranking".to_string()),
                architectures: Some(vec!["Qwen3ForRewardModel".to_string()]),
                config_model_type: Some("qwen3".to_string()),
                selected_filenames: Some(vec!["qwen3-reranker-4b-q4_k_m.gguf".to_string()]),
                ..Default::default()
            }),
        };

        importer.upsert_download_metadata_stub(&info).await.unwrap();

        let metadata = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(metadata.match_source.as_deref(), Some("download_partial"));
        assert_eq!(
            metadata.repo_id.as_deref(),
            Some("QuantFactory/Qwen3-Reranker-4B-GGUF")
        );
        assert_eq!(metadata.pipeline_tag.as_deref(), Some("text-ranking"));
        assert_eq!(
            metadata
                .huggingface_evidence
                .as_ref()
                .and_then(|value| value.remote_kind.as_deref()),
            Some("text-ranking")
        );
        assert_eq!(
            metadata
                .huggingface_evidence
                .as_ref()
                .and_then(|value| value.architectures.as_ref())
                .map(|values| values.len()),
            Some(1)
        );
        assert_eq!(metadata.publisher.as_deref(), Some("QuantFactory"));
        assert_eq!(metadata.architecture_family.as_deref(), Some("qwen3"));
        assert_eq!(metadata.config_model_type.as_deref(), Some("qwen3"));
        assert_eq!(metadata.selected_artifact_quant.as_deref(), Some("q4_k_m"));
        assert_eq!(
            metadata.selected_artifact_files.as_deref(),
            Some(&["qwen3-reranker-4b-q4_k_m.gguf".to_string()][..])
        );
        assert!(metadata
            .selected_artifact_id
            .as_deref()
            .is_some_and(|id| id.contains("__q4_k_m")));
        assert_eq!(metadata.upstream_revision.as_deref(), Some("main"));
    }

    /// Recovery restarts a pinned quant download from its recorded file
    /// list; the transferring record keeps the identity the folder was
    /// downloaded under instead of being renamed to a file group.
    #[tokio::test]
    async fn a_recovered_download_stub_keeps_the_recorded_artifact_identity_and_facts() {
        let (_temp_dir, library) = setup().await;
        let importer = ModelImporter::new(library.clone());
        let model_dir = library.build_model_path("vlm", "acme", "example-gguf");
        std::fs::create_dir_all(&model_dir).unwrap();
        let revision = DownloadRevision::from_commit(&"8".repeat(40)).unwrap();
        let files = vec![
            "LICENSE".to_string(),
            "README.md".to_string(),
            "example-Q4_K.gguf".to_string(),
        ];
        let original = crate::model_library::DownloadRequest {
            repo_id: "Acme/Example-GGUF".to_string(),
            family: "acme".to_string(),
            official_name: "Example-GGUF".to_string(),
            model_type: Some("vlm".to_string()),
            quant: Some("Q4_K".to_string()),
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
        let mut recorded = ModelMetadata {
            model_id: library.get_model_id(&model_dir),
            repo_id: Some(original.repo_id.clone()),
            expected_files: Some(files.clone()),
            ..Default::default()
        };
        apply_download_artifact_metadata_at_revision(
            &mut recorded,
            &original,
            Some(&HuggingFaceEvidence {
                selected_filenames: Some(files.clone()),
                ..Default::default()
            }),
            &revision,
        );
        recorded.model_card = Some(std::collections::HashMap::from([(
            "license".to_string(),
            serde_json::json!("apache-2.0"),
        )]));
        recorded.release_date = Some("2026-09-05".to_string());
        recorded.download_url = Some("https://huggingface.co/Acme/Example-GGUF".to_string());
        library.save_metadata(&model_dir, &recorded).await.unwrap();

        let info = AuxFilesCompleteInfo {
            download_id: "dl-recovery".to_string(),
            dest_dir: model_dir.clone(),
            filenames: files.clone(),
            download_request: crate::model_library::DownloadRequest {
                quant: None,
                filenames: Some(files.clone()),
                ..original
            },
            total_bytes: Some(1024),
            huggingface_evidence: None,
        };
        importer
            .upsert_download_metadata_stub_at_revision(&info, &revision)
            .await
            .unwrap();

        let metadata = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(metadata.selected_artifact_id, recorded.selected_artifact_id);
        assert!(metadata
            .selected_artifact_id
            .as_deref()
            .is_some_and(|id| id.contains("__q4_k__")));
        assert_eq!(metadata.selected_artifact_quant.as_deref(), Some("q4_k"));
        assert_eq!(
            metadata.upstream_revision.as_deref(),
            Some(revision.as_str())
        );
        assert_eq!(metadata.selected_artifact_files, Some(files));
        // The recovery request carries no card, date or URL; the recorded
        // ones stay.
        assert_eq!(metadata.model_card, recorded.model_card);
        assert_eq!(metadata.release_date, recorded.release_date);
        assert_eq!(metadata.download_url, recorded.download_url);
    }

    #[tokio::test]
    async fn download_metadata_stub_records_the_code_a_stored_config_auto_map_names() {
        let (_temp_dir, library) = setup().await;
        let importer = ModelImporter::new(library.clone());
        let model_dir = library.build_model_path("llm", "acme", "coder");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(
            model_dir.join("config.json"),
            br#"{"auto_map":{"AutoModelForCausalLM":"modeling_acme.AcmeForCausalLM"}}"#,
        )
        .unwrap();
        let info = AuxFilesCompleteInfo {
            download_id: "dl-acme-coder".to_string(),
            dest_dir: model_dir.clone(),
            filenames: vec!["model.safetensors".to_string(), "config.json".to_string()],
            download_request: crate::model_library::DownloadRequest {
                repo_id: "acme/coder".to_string(),
                family: "acme".to_string(),
                official_name: "Coder".to_string(),
                model_type: Some("llm".to_string()),
                quant: None,
                filename: None,
                filenames: None,
                pipeline_tag: Some("text-generation".to_string()),
                bundle_format: None,
                pipeline_class: None,
                release_date: None,
                download_url: None,
                model_card_json: None,
                license_status: None,
            },
            total_bytes: Some(1024),
            huggingface_evidence: None,
        };

        importer.upsert_download_metadata_stub(&info).await.unwrap();

        let metadata = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(metadata.requires_custom_code, Some(true));
        assert_eq!(
            metadata.custom_code_sources.as_deref(),
            Some(&["modeling_acme.py".to_string()][..])
        );
    }

    #[tokio::test]
    async fn pinned_download_metadata_stub_records_exact_revision() {
        const COMMIT: &str = "fedcba9876543210fedcba9876543210fedcba98";

        let (_temp_dir, library) = setup().await;
        let importer = ModelImporter::new(library.clone());
        let model_dir = library.build_model_path("vision", "publisher", "pinned-partial-model");
        std::fs::create_dir_all(&model_dir).unwrap();
        let completion = completed_download(&model_dir, false);
        let info = AuxFilesCompleteInfo {
            download_id: completion.download_id,
            dest_dir: completion.dest_dir,
            filenames: completion.filenames,
            download_request: completion.download_request,
            total_bytes: Some(1024),
            huggingface_evidence: completion.huggingface_evidence,
        };
        let revision = DownloadRevision::from_commit(COMMIT).unwrap();

        importer
            .upsert_download_metadata_stub_at_revision(&info, &revision)
            .await
            .unwrap();

        let metadata = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(metadata.upstream_revision.as_deref(), Some(COMMIT));
        assert!(metadata
            .selected_artifact_id
            .as_deref()
            .is_some_and(|artifact_id| artifact_id.contains(COMMIT)));
    }

    #[tokio::test]
    async fn test_import_in_place_redetects_unknown_tts_model_to_audio() {
        let (_temp_dir, library) = setup().await;
        let importer = ModelImporter::new(library.clone());

        let model_dir = library.build_model_path("unknown", "kittenml", "kitten-tts-mini-0_8");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(
            model_dir.join("config.json"),
            r#"{"name":"Kitten TTS Mini","model_file":"kitten_tts_mini_v0_8.onnx"}"#,
        )
        .unwrap();
        std::fs::write(
            model_dir.join("kitten_tts_mini_v0_8.onnx"),
            b"not-a-real-model",
        )
        .unwrap();
        std::fs::write(model_dir.join("voices.npz"), b"voices").unwrap();

        let spec = InPlaceImportSpec {
            model_dir: model_dir.clone(),
            official_name: "kitten-tts-mini-0.8".to_string(),
            family: "kittenml".to_string(),
            model_type: Some("unknown".to_string()),
            repo_id: Some("KittenML/kitten-tts-mini-0.8".to_string()),
            download_request: None,
            known_sha256: None,
            compute_hashes: false,
            expected_files: Some(vec![
                "config.json".to_string(),
                "kitten_tts_mini_v0_8.onnx".to_string(),
                "voices.npz".to_string(),
            ]),
            pipeline_tag: None,
            huggingface_evidence: None,
            release_date: None,
            download_url: None,
            model_card_json: None,
            license_status: None,
            source_unavailable: None,
        };

        let result = importer.import_in_place(&spec).await.unwrap();
        assert!(result.success);

        let metadata = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(metadata.model_type.as_deref(), Some("audio"));
        assert_eq!(
            metadata.model_type_resolution_source.as_deref(),
            Some("model-type-name-tokens")
        );
    }

    #[tokio::test]
    async fn test_import_qwen_image_uses_true_cfg_scale_defaults() {
        let (temp_dir, library) = setup().await;
        let importer = ModelImporter::new(library.clone());

        let source_dir = temp_dir.path().join("source");
        std::fs::create_dir_all(&source_dir).unwrap();

        let header = b"{}";
        let header_size: u64 = header.len() as u64;
        let mut content = header_size.to_le_bytes().to_vec();
        content.extend_from_slice(header);
        content.extend_from_slice(&[0u8; 1000]);

        let source_file = create_test_file(&source_dir, "model.safetensors", &content);

        let spec = ModelImportSpec {
            path: source_file.display().to_string(),
            family: "Qwen".to_string(),
            official_name: "Qwen-Image-2512".to_string(),
            repo_id: Some("Qwen/Qwen-Image-2512".to_string()),
            model_type: Some("diffusion".to_string()),
            subtype: None,
            tags: None,
            security_acknowledged: Some(true),
        };

        let result = importer.import(&spec).await.unwrap();
        assert!(result.success);

        let model_id = result.model_id.unwrap();
        let metadata = library
            .load_metadata(&library.library_root().join(model_id))
            .unwrap()
            .unwrap();
        let settings = metadata.inference_settings.unwrap();
        let keys: Vec<&str> = settings.iter().map(|param| param.key.as_str()).collect();

        assert!(keys.contains(&"true_cfg_scale"));
        assert!(!keys.contains(&"guidance_scale"));
    }

    #[tokio::test]
    async fn test_import_external_diffusers_directory_creates_registry_artifact() {
        let (temp_dir, library) = setup().await;
        let importer = ModelImporter::new(library.clone());

        let source_dir = temp_dir.path().join("external");
        std::fs::create_dir_all(&source_dir).unwrap();
        let bundle_root = create_external_diffusers_bundle(&source_dir);

        let spec = ExternalDiffusersImportSpec {
            source_path: bundle_root.display().to_string(),
            family: "stable-diffusion".to_string(),
            official_name: "tiny-sd-turbo".to_string(),
            repo_id: Some("hf-internal-testing/tiny-sd-turbo".to_string()),
            tags: Some(vec!["diffusers".to_string()]),
        };

        let result = importer
            .import_external_diffusers_directory(&spec)
            .await
            .unwrap();

        assert!(result.success);
        let model_id = result.model_id.unwrap();
        let registry_dir = library.library_root().join(&model_id);
        assert!(registry_dir.exists());
        assert!(registry_dir.join("metadata.json").exists());
        assert!(!registry_dir.join("model_index.json").exists());
        assert!(bundle_root.join("model_index.json").exists());

        let metadata = library.load_metadata(&registry_dir).unwrap().unwrap();
        assert_eq!(
            metadata.storage_kind,
            Some(crate::models::StorageKind::ExternalReference)
        );
        assert_eq!(
            metadata.bundle_format,
            Some(crate::models::BundleFormat::DiffusersDirectory)
        );
        assert_eq!(
            metadata.validation_state,
            Some(crate::models::AssetValidationState::Valid)
        );
        assert_eq!(
            metadata.entry_path.as_deref(),
            Some(
                bundle_root
                    .canonicalize()
                    .unwrap()
                    .to_string_lossy()
                    .as_ref()
            )
        );
    }

    /// A Wan video package: its pipeline class names no output, its 3D
    /// transformer does.
    fn create_wan_bundle(dir: &Path, class_name: &str) -> PathBuf {
        let bundle_root = dir.join("wan-t2v");
        for component in [
            "transformer",
            "vae",
            "text_encoder",
            "tokenizer",
            "scheduler",
        ] {
            std::fs::create_dir_all(bundle_root.join(component)).unwrap();
        }
        write_min_safetensors(
            &bundle_root
                .join("transformer")
                .join("diffusion_pytorch_model.safetensors"),
        );
        write_min_safetensors(
            &bundle_root
                .join("vae")
                .join("diffusion_pytorch_model.safetensors"),
        );
        write_min_safetensors(&bundle_root.join("text_encoder").join("model.safetensors"));
        std::fs::write(bundle_root.join("tokenizer").join("tokenizer.json"), "{}").unwrap();
        std::fs::write(
            bundle_root.join("scheduler").join("scheduler_config.json"),
            "{}",
        )
        .unwrap();
        std::fs::write(
            bundle_root.join("model_index.json"),
            format!(
                r#"{{
  "_class_name": "{class_name}",
  "scheduler": ["diffusers", "UniPCMultistepScheduler"],
  "text_encoder": ["transformers", "UMT5EncoderModel"],
  "tokenizer": ["transformers", "T5TokenizerFast"],
  "transformer": ["diffusers", "WanTransformer3DModel"],
  "vae": ["diffusers", "AutoencoderKLWan"]
}}"#
            ),
        )
        .unwrap();
        bundle_root
    }

    /// What `ilintar/trellis2-gguf` declares on the Hub: an image-to-3D task.
    fn trellis_source() -> SourceDeclarations {
        SourceDeclarations {
            pipeline_tag: Some("image-to-3d".into()),
            evidence: Some(HuggingFaceEvidence {
                repo_id: Some("ilintar/trellis2-gguf".into()),
                pipeline_tag: Some("image-to-3d".into()),
                remote_kind: Some("image-to-3d".into()),
                ..Default::default()
            }),
            model_card_json: None,
            license: Some("mit".into()),
            release_date: None,
            download_url: Some("https://huggingface.co/ilintar/trellis2-gguf".into()),
            unavailable: None,
        }
    }

    fn write_trellis_ggufs(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        for name in ["trellis2-slat-flow-Q8_0.gguf", "trellis2-ss-flow-Q8_0.gguf"] {
            std::fs::write(
                dir.join(name),
                crate::model_library::test_gguf_with_string_keys(
                    &[
                        ("general.architecture", "trellis2"),
                        ("general.type", "model"),
                    ],
                    64,
                ),
            )
            .unwrap();
        }
    }

    /// The classification fields a record carries.
    fn classification(metadata: &ModelMetadata) -> serde_json::Value {
        serde_json::json!({
            "model_type": metadata.model_type,
            "pipeline_tag": metadata.pipeline_tag,
            "task_type_primary": metadata.task_type_primary,
            "input_modalities": metadata.input_modalities,
            "output_modalities": metadata.output_modalities,
            "evidence_pipeline_tag": metadata
                .huggingface_evidence
                .as_ref()
                .and_then(|evidence| evidence.pipeline_tag.clone()),
        })
    }

    #[tokio::test]
    async fn a_copy_that_names_its_repository_is_classified_as_its_download() {
        let (temp_dir, library) = setup().await;
        let importer = ModelImporter::new(library.clone());

        // As a download of the repository: placed by its declarations, then
        // finalized in place from its files with them.
        let downloaded = library.build_model_path("diffusion", "trellis2", "downloaded");
        write_trellis_ggufs(&downloaded);
        let source = trellis_source();
        let finalized = importer
            .import_in_place(&InPlaceImportSpec {
                model_dir: downloaded.clone(),
                official_name: "downloaded".into(),
                family: "trellis2".into(),
                model_type: Some("diffusion".into()),
                repo_id: Some("ilintar/trellis2-gguf".into()),
                download_request: None,
                known_sha256: None,
                compute_hashes: false,
                expected_files: None,
                pipeline_tag: source.pipeline_tag.clone(),
                huggingface_evidence: source.evidence.clone(),
                release_date: None,
                download_url: source.download_url.clone(),
                model_card_json: None,
                license_status: source.license.clone(),
                source_unavailable: None,
            })
            .await
            .unwrap();
        assert!(finalized.success, "{finalized:?}");
        let download_record = library.load_metadata(&downloaded).unwrap().unwrap();

        // The same files copied from a folder, and one copied alone.
        let folder = temp_dir.path().join("source/trellis2-gguf");
        write_trellis_ggufs(&folder);
        for (path, name) in [
            (folder.clone(), "copied-folder"),
            (folder.join("trellis2-slat-flow-Q8_0.gguf"), "copied-file"),
        ] {
            let result = importer
                .import_with_source(
                    &ModelImportSpec {
                        path: path.display().to_string(),
                        family: "trellis2".into(),
                        official_name: name.into(),
                        repo_id: Some("ilintar/trellis2-gguf".into()),
                        model_type: None,
                        subtype: None,
                        tags: None,
                        security_acknowledged: Some(true),
                    },
                    Some(trellis_source()),
                )
                .await
                .unwrap();
            assert!(result.success, "{result:?}");
            let model_id = result.model_id.unwrap();
            assert!(model_id.starts_with("diffusion/"), "{model_id}");
            let record = library
                .load_metadata(&library.library_root().join(&model_id))
                .unwrap()
                .unwrap();
            assert_eq!(
                classification(&record),
                classification(&download_record),
                "{name} agrees with the download on every classification field"
            );
            assert_eq!(record.task_type_primary.as_deref(), Some("image-to-3d"));
            assert_eq!(record.input_modalities, Some(vec!["image".to_string()]));
            assert_eq!(record.output_modalities, Some(vec!["3d".to_string()]));
            assert_eq!(record.license_status.as_deref(), Some("mit"));
            assert_eq!(record.pending_online_lookup, Some(false));
        }
    }

    #[tokio::test]
    async fn a_copied_diffusers_folder_keeps_what_its_repository_lookup_returned() {
        let (temp_dir, library) = setup().await;
        let importer = ModelImporter::new(library.clone());
        let bundle = create_wan_bundle(&temp_dir.path().join("wan"), "WanPipeline");
        let result = importer
            .import_with_source(
                &ModelImportSpec {
                    path: bundle.display().to_string(),
                    family: "wan".into(),
                    official_name: "wan-copy".into(),
                    repo_id: Some("acme/wan".into()),
                    model_type: None,
                    subtype: None,
                    tags: None,
                    security_acknowledged: Some(true),
                },
                Some(SourceDeclarations {
                    license: Some("apache-2.0".into()),
                    release_date: Some("2026-01-02".into()),
                    download_url: Some("https://huggingface.co/acme/wan".into()),
                    model_card_json: Some(r#"{"license": "apache-2.0"}"#.into()),
                    ..trellis_source()
                }),
            )
            .await
            .unwrap();
        assert!(result.success, "{result:?}");
        let model_id = result.model_id.unwrap();
        // Its category stays the pipeline's.
        assert!(model_id.starts_with("video/"), "{model_id}");
        let record = library
            .load_metadata(&library.library_root().join(&model_id))
            .unwrap()
            .unwrap();
        assert_eq!(record.license_status.as_deref(), Some("apache-2.0"));
        assert_eq!(record.release_date.as_deref(), Some("2026-01-02"));
        assert_eq!(
            record.download_url.as_deref(),
            Some("https://huggingface.co/acme/wan")
        );
        assert!(record.model_card.is_some());
        assert_eq!(record.pending_online_lookup, Some(false));
    }

    /// A copied folder is vetted before any of it is read for its
    /// declarations: a linked or special `config.json` is refused, and a FIFO
    /// never blocks the import.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_copied_folder_is_vetted_before_its_declarations_are_read() {
        let (temp_dir, library) = setup().await;
        let importer = ModelImporter::new(library.clone());
        for (name, make) in [("linked", "symlink"), ("fifo", "fifo")] {
            let folder = temp_dir.path().join("sources").join(name);
            write_trellis_ggufs(&folder);
            let config = folder.join("config.json");
            if make == "symlink" {
                let outside = temp_dir.path().join("outside.json");
                std::fs::write(&outside, br#"{"architectures": ["LlamaForCausalLM"]}"#).unwrap();
                std::os::unix::fs::symlink(&outside, &config).unwrap();
            } else {
                let status = std::process::Command::new("mkfifo")
                    .arg(&config)
                    .status()
                    .unwrap();
                assert!(status.success());
            }
            let result = tokio::time::timeout(
                std::time::Duration::from_secs(20),
                importer.import_with_source(
                    &ModelImportSpec {
                        path: folder.display().to_string(),
                        family: "trellis2".into(),
                        official_name: name.into(),
                        repo_id: Some("ilintar/trellis2-gguf".into()),
                        model_type: None,
                        subtype: None,
                        tags: None,
                        security_acknowledged: Some(true),
                    },
                    Some(trellis_source()),
                ),
            )
            .await
            .expect("the import never blocks on the folder's contents")
            .unwrap();
            assert!(!result.success, "{name}: {result:?}");
            assert!(result.error.is_some(), "{name}: refused with a reason");
        }
    }

    #[tokio::test]
    async fn external_video_pipeline_is_filed_and_recorded_as_video() {
        let (temp_dir, library) = setup().await;
        let importer = ModelImporter::new(library.clone());
        let source_dir = temp_dir.path().join("external");
        std::fs::create_dir_all(&source_dir).unwrap();
        for (class_name, task) in [
            ("WanPipeline", "text-to-video"),
            ("WanImageToVideoPipeline", "image-to-video"),
        ] {
            let bundle_root = create_wan_bundle(&source_dir.join(class_name), class_name);
            let spec = ExternalDiffusersImportSpec {
                source_path: bundle_root.display().to_string(),
                family: "wan".to_string(),
                official_name: class_name.to_string(),
                repo_id: None,
                tags: None,
            };
            let result = importer
                .import_external_diffusers_directory(&spec)
                .await
                .unwrap();
            assert!(result.success, "{result:?}");
            let model_id = result.model_id.unwrap();
            assert!(model_id.starts_with("video/wan/"), "{model_id}");
            let metadata = library
                .load_metadata(&library.library_root().join(&model_id))
                .unwrap()
                .unwrap();
            assert_eq!(metadata.model_type.as_deref(), Some("video"));
            assert_eq!(metadata.task_type_primary.as_deref(), Some(task));
            assert_eq!(metadata.output_modalities, Some(vec!["video".to_string()]));
            assert_eq!(
                metadata.model_type_resolution_source.as_deref(),
                Some(crate::model_library::diffusers_pipeline::DIFFUSERS_PIPELINE_SOURCE)
            );
            assert_eq!(
                library.index().get(&model_id).unwrap().unwrap().model_type,
                "video"
            );
        }
    }

    #[tokio::test]
    async fn a_same_category_tag_does_not_replace_the_pipeline_task() {
        let (_temp, library) = setup().await;
        let importer = ModelImporter::new(library.clone());
        let family_dir = library.library_root().join("video/wan");
        let model_dir = create_wan_bundle(&family_dir, "WanImageToVideoPipeline");
        let spec = InPlaceImportSpec {
            model_dir: model_dir.clone(),
            official_name: "wan-i2v".to_string(),
            family: "wan".to_string(),
            model_type: Some("video".to_string()),
            repo_id: None,
            download_request: None,
            known_sha256: None,
            compute_hashes: false,
            expected_files: None,
            // The repository tag names the category but not the image input.
            pipeline_tag: Some("text-to-video".to_string()),
            huggingface_evidence: None,
            release_date: None,
            download_url: None,
            model_card_json: None,
            license_status: None,
            source_unavailable: None,
        };
        assert!(importer.import_in_place(&spec).await.unwrap().success);
        // Reclassification re-projects the task from persisted evidence.
        library.reclassify_model("video/wan/wan-t2v").await.unwrap();
        let metadata = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(
            metadata.task_type_primary.as_deref(),
            Some("image-to-video")
        );
        assert!(metadata
            .input_modalities
            .unwrap_or_default()
            .contains(&"image".to_string()));
        assert_eq!(metadata.pipeline_tag.as_deref(), Some("text-to-video"));
    }

    #[tokio::test]
    async fn copied_video_pipeline_is_placed_where_its_record_says() {
        let (temp_dir, library) = setup().await;
        let importer = ModelImporter::new(library.clone());
        let source_dir = temp_dir.path().join("copied");
        std::fs::create_dir_all(&source_dir).unwrap();
        let bundle_root = create_wan_bundle(&source_dir, "WanPipeline");
        let result = importer
            .import(&ModelImportSpec {
                path: bundle_root.display().to_string(),
                family: "wan".to_string(),
                official_name: "wan-t2v".to_string(),
                repo_id: None,
                model_type: None,
                subtype: None,
                tags: None,
                security_acknowledged: Some(true),
            })
            .await
            .unwrap();
        assert!(result.success, "{result:?}");
        let model_id = result.model_id.unwrap();
        assert_eq!(model_id, "video/wan/wan-t2v");
        let metadata = library
            .load_metadata(&library.library_root().join(&model_id))
            .unwrap()
            .unwrap();
        assert_eq!(metadata.model_type.as_deref(), Some("video"));
        assert_eq!(metadata.task_type_primary.as_deref(), Some("text-to-video"));
    }

    #[tokio::test]
    async fn test_import_in_place_treats_diffusers_bundle_as_one_library_owned_model() {
        let (temp_dir, library) = setup().await;
        let importer = ModelImporter::new(library.clone());

        let model_dir = library.build_model_path("diffusion", "stable-diffusion", "tiny-sd-turbo");
        std::fs::create_dir_all(&model_dir).unwrap();
        let source_bundle = create_external_diffusers_bundle(temp_dir.path());
        for entry in walkdir::WalkDir::new(&source_bundle)
            .min_depth(1)
            .into_iter()
            .filter_map(|entry| entry.ok())
        {
            let relative = entry.path().strip_prefix(&source_bundle).unwrap();
            let dest_path = model_dir.join(relative);
            if entry.file_type().is_dir() {
                std::fs::create_dir_all(&dest_path).unwrap();
            } else {
                std::fs::copy(entry.path(), &dest_path).unwrap();
            }
        }

        let spec = InPlaceImportSpec {
            model_dir: model_dir.clone(),
            official_name: "tiny-sd-turbo".to_string(),
            family: "stable-diffusion".to_string(),
            model_type: Some("diffusion".to_string()),
            repo_id: Some("hf-internal-testing/tiny-sd-turbo".to_string()),
            download_request: None,
            known_sha256: None,
            compute_hashes: false,
            expected_files: Some(vec![
                "model_index.json".to_string(),
                "unet".to_string(),
                "vae".to_string(),
                "text_encoder".to_string(),
                "tokenizer".to_string(),
            ]),
            pipeline_tag: Some("text-to-image".to_string()),
            huggingface_evidence: None,
            release_date: None,
            download_url: None,
            model_card_json: None,
            license_status: None,
            source_unavailable: None,
        };

        let result = importer.import_in_place(&spec).await.unwrap();
        assert!(result.success);

        let metadata = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(
            metadata.storage_kind,
            Some(crate::models::StorageKind::LibraryOwned)
        );
        assert_eq!(
            metadata.bundle_format,
            Some(crate::models::BundleFormat::DiffusersDirectory)
        );
        assert_eq!(
            metadata.validation_state,
            Some(crate::models::AssetValidationState::Valid)
        );
        assert_eq!(
            metadata.entry_path.as_deref(),
            Some(model_dir.canonicalize().unwrap().to_string_lossy().as_ref())
        );
        assert_eq!(metadata.pipeline_tag.as_deref(), Some("text-to-image"));
    }

    #[tokio::test]
    async fn test_import_in_place_preserves_hf_pipeline_tag_as_task_type() {
        let (_temp_dir, library) = setup().await;
        let importer = ModelImporter::new(library.clone());

        let model_dir = library.build_model_path("vision", "idea-research", "grounding-dino-base");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("detector.onnx"), b"not-a-real-model").unwrap();

        let spec = InPlaceImportSpec {
            model_dir: model_dir.clone(),
            official_name: "grounding-dino-base".to_string(),
            family: "idea-research".to_string(),
            model_type: Some("vision".to_string()),
            repo_id: Some("IDEA-Research/grounding-dino-base".to_string()),
            download_request: None,
            known_sha256: None,
            compute_hashes: false,
            expected_files: Some(vec!["detector.onnx".to_string()]),
            pipeline_tag: Some("zero-shot-object-detection".to_string()),
            huggingface_evidence: None,
            release_date: None,
            download_url: None,
            model_card_json: None,
            license_status: None,
            source_unavailable: None,
        };

        let result = importer.import_in_place(&spec).await.unwrap();
        assert!(result.success);

        let metadata = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(
            metadata.task_type_primary.as_deref(),
            Some("zero-shot-object-detection")
        );
        assert_eq!(
            metadata.task_classification_source.as_deref(),
            Some("hf-pipeline-tag")
        );
        assert_eq!(
            metadata.output_modalities.as_deref(),
            Some(&["bbox".to_string()][..])
        );
    }

    #[tokio::test]
    async fn test_import_in_place_is_idempotent_when_metadata_exists() {
        let (_temp_dir, library) = setup().await;
        let importer = ModelImporter::new(library.clone());

        let model_dir = library.build_model_path("vision", "idea-research", "grounding-dino-base");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("detector.onnx"), b"not-a-real-model").unwrap();

        let metadata = ModelMetadata {
            model_id: library.get_model_id(&model_dir),
            model_type: Some("vision".to_string()),
            official_name: Some("existing-metadata".to_string()),
            match_source: Some("existing".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();

        let spec = InPlaceImportSpec {
            model_dir: model_dir.clone(),
            official_name: "grounding-dino-base".to_string(),
            family: "idea-research".to_string(),
            model_type: Some("vision".to_string()),
            repo_id: Some("IDEA-Research/grounding-dino-base".to_string()),
            download_request: None,
            known_sha256: None,
            compute_hashes: false,
            expected_files: Some(vec!["detector.onnx".to_string()]),
            pipeline_tag: Some("zero-shot-object-detection".to_string()),
            huggingface_evidence: None,
            release_date: None,
            download_url: None,
            model_card_json: None,
            license_status: None,
            source_unavailable: None,
        };

        let result = importer.import_in_place(&spec).await.unwrap();
        assert!(result.success);

        let persisted = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(
            persisted.official_name.as_deref(),
            Some("existing-metadata")
        );
        assert_eq!(persisted.match_source.as_deref(), Some("existing"));
        assert_eq!(persisted.pipeline_tag, None);
    }

    #[tokio::test]
    async fn pinned_import_in_place_refuses_mismatched_existing_metadata() {
        const COMMIT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

        let (_temp_dir, library) = setup().await;
        let importer = ModelImporter::new(library.clone());
        let model_dir = library.build_model_path("vision", "idea-research", "grounding-dino-base");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("detector.onnx"), b"not-a-real-model").unwrap();
        let model_id = library.get_model_id(&model_dir).unwrap();
        let metadata = ModelMetadata {
            model_id: Some(model_id.clone()),
            model_type: Some("vision".to_string()),
            official_name: Some("legacy-main-metadata".to_string()),
            upstream_revision: Some("main".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        let download_request = completed_download(&model_dir, false).download_request;
        let spec = InPlaceImportSpec {
            model_dir: model_dir.clone(),
            official_name: "grounding-dino-base".to_string(),
            family: "idea-research".to_string(),
            model_type: Some("vision".to_string()),
            repo_id: Some("IDEA-Research/grounding-dino-base".to_string()),
            download_request: Some(download_request),
            known_sha256: None,
            compute_hashes: false,
            expected_files: Some(vec!["detector.onnx".to_string()]),
            pipeline_tag: Some("zero-shot-object-detection".to_string()),
            huggingface_evidence: None,
            release_date: None,
            download_url: None,
            model_card_json: None,
            license_status: None,
            source_unavailable: None,
        };
        let revision = DownloadRevision::from_commit(COMMIT).unwrap();

        let error = importer
            .import_in_place_at_revision(&spec, &revision)
            .await
            .unwrap_err();

        assert!(error.to_string().contains("pinned download revision"));
        assert!(library.index().get(&model_id).unwrap().is_none());
        assert_eq!(
            library
                .load_metadata(&model_dir)
                .unwrap()
                .unwrap()
                .upstream_revision
                .as_deref(),
            Some("main")
        );
    }

    #[tokio::test]
    async fn test_import_in_place_indexes_existing_metadata_when_sqlite_row_missing() {
        let (_temp_dir, library) = setup().await;
        let importer = ModelImporter::new(library.clone());

        let model_dir = library.build_model_path("vision", "idea-research", "grounding-dino-base");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("detector.onnx"), b"not-a-real-model").unwrap();

        let metadata = ModelMetadata {
            model_id: library.get_model_id(&model_dir),
            model_type: Some("vision".to_string()),
            official_name: Some("existing-metadata".to_string()),
            match_source: Some("existing".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();

        let model_id = library.get_model_id(&model_dir).unwrap();
        assert!(library.index().get(&model_id).unwrap().is_none());
        let initial_cursor = library
            .index()
            .current_model_library_update_cursor()
            .unwrap();

        let spec = InPlaceImportSpec {
            model_dir: model_dir.clone(),
            official_name: "grounding-dino-base".to_string(),
            family: "idea-research".to_string(),
            model_type: Some("vision".to_string()),
            repo_id: Some("IDEA-Research/grounding-dino-base".to_string()),
            download_request: None,
            known_sha256: None,
            compute_hashes: false,
            expected_files: Some(vec!["detector.onnx".to_string()]),
            pipeline_tag: Some("zero-shot-object-detection".to_string()),
            huggingface_evidence: None,
            release_date: None,
            download_url: None,
            model_card_json: None,
            license_status: None,
            source_unavailable: None,
        };

        let result = importer.import_in_place(&spec).await.unwrap();
        assert!(result.success);
        assert_eq!(result.model_id.as_deref(), Some(model_id.as_str()));

        let indexed = library.index().get(&model_id).unwrap().unwrap();
        assert_eq!(indexed.id, model_id);
        assert_eq!(indexed.official_name, "existing-metadata");

        let feed = library
            .list_model_library_updates_since(Some(&initial_cursor), 10)
            .await
            .unwrap();
        assert_eq!(feed.events.len(), 1);
        assert_eq!(
            feed.events[0].change_kind,
            crate::models::ModelLibraryChangeKind::ModelAdded
        );
        assert_eq!(feed.events[0].model_id, indexed.id);
    }

    #[tokio::test]
    async fn test_finalize_downloaded_directory_replaces_stale_metadata() {
        let (_temp_dir, library) = setup().await;
        let importer = ModelImporter::new(library.clone());

        let model_dir = library.build_model_path("vision", "idea-research", "grounding-dino-base");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("detector.onnx"), b"not-a-real-model").unwrap();

        let stale_metadata = ModelMetadata {
            model_id: library.get_model_id(&model_dir),
            official_name: Some("stale-metadata".to_string()),
            match_source: Some("stale".to_string()),
            repo_id: Some("stale/repo".to_string()),
            ..Default::default()
        };
        library
            .save_metadata(&model_dir, &stale_metadata)
            .await
            .unwrap();

        let info = DownloadCompletionInfo {
            download_id: "dl-grounding-dino".to_string(),
            dest_dir: model_dir.clone(),
            filename: "detector.onnx".to_string(),
            filenames: vec!["detector.onnx".to_string()],
            download_request: crate::model_library::DownloadRequest {
                repo_id: "IDEA-Research/grounding-dino-base".to_string(),
                family: "idea-research".to_string(),
                official_name: "grounding-dino-base".to_string(),
                model_type: Some("vision".to_string()),
                quant: None,
                filename: None,
                filenames: None,
                pipeline_tag: Some("zero-shot-object-detection".to_string()),
                bundle_format: None,
                pipeline_class: None,
                release_date: None,
                download_url: Some(
                    "https://huggingface.co/IDEA-Research/grounding-dino-base".to_string(),
                ),
                model_card_json: None,
                license_status: Some("apache-2.0".to_string()),
            },
            known_sha256: None,
            huggingface_evidence: None,
        };

        let result = importer.finalize_downloaded_directory(&info).await.unwrap();
        assert!(result.success);

        let persisted = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(
            persisted.official_name.as_deref(),
            Some("grounding-dino-base")
        );
        assert_eq!(persisted.match_source.as_deref(), Some("download"));
        assert_eq!(
            persisted.repo_id.as_deref(),
            Some("IDEA-Research/grounding-dino-base")
        );
        assert_eq!(
            persisted.pipeline_tag.as_deref(),
            Some("zero-shot-object-detection")
        );
    }

    /// Recovery finalizes with a request rebuilt from the recorded files
    /// only; the source facts the folder recorded for that same repository
    /// and revision stay on the finalized record.
    #[tokio::test]
    async fn a_recovered_download_finalizes_with_its_recorded_source_facts() {
        let (_temp_dir, library) = setup().await;
        let importer = ModelImporter::new(library.clone());
        let model_dir = library.build_model_path("vision", "idea-research", "grounding-dino-base");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("detector.onnx"), b"not-a-real-model").unwrap();
        let card = std::collections::HashMap::from([(
            "license".to_string(),
            serde_json::json!("apache-2.0"),
        )]);
        let recorded = ModelMetadata {
            model_id: library.get_model_id(&model_dir),
            repo_id: Some("IDEA-Research/grounding-dino-base".to_string()),
            upstream_revision: Some("main".to_string()),
            pipeline_tag: Some("zero-shot-object-detection".to_string()),
            release_date: Some("2026-09-05".to_string()),
            download_url: Some(
                "https://huggingface.co/IDEA-Research/grounding-dino-base".to_string(),
            ),
            model_card: Some(card.clone()),
            license_status: Some("apache-2.0".to_string()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &recorded).await.unwrap();

        let info = DownloadCompletionInfo {
            download_id: "dl-grounding-dino".to_string(),
            dest_dir: model_dir.clone(),
            filename: "detector.onnx".to_string(),
            filenames: vec!["detector.onnx".to_string()],
            download_request: crate::model_library::DownloadRequest {
                repo_id: "IDEA-Research/grounding-dino-base".to_string(),
                family: "idea-research".to_string(),
                official_name: "grounding-dino-base".to_string(),
                model_type: Some("vision".to_string()),
                quant: None,
                filename: None,
                filenames: Some(vec!["detector.onnx".to_string()]),
                pipeline_tag: None,
                bundle_format: None,
                pipeline_class: None,
                release_date: None,
                download_url: None,
                model_card_json: None,
                license_status: None,
            },
            known_sha256: None,
            huggingface_evidence: None,
        };

        let result = importer.finalize_downloaded_directory(&info).await.unwrap();
        assert!(result.success);
        let persisted = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(persisted.model_card, Some(card));
        assert_eq!(persisted.release_date, recorded.release_date);
        assert_eq!(persisted.download_url, recorded.download_url);
        assert_eq!(persisted.pipeline_tag, recorded.pipeline_tag);
        assert_eq!(persisted.license_status.as_deref(), Some("apache-2.0"));
    }

    /// A recovered quant download finalizes under the artifact identity its
    /// folder recorded, although recovery rebuilt its request as a file list.
    #[tokio::test]
    async fn a_recovered_quant_download_finalizes_with_its_recorded_identity() {
        let (_temp_dir, library) = setup().await;
        let importer = ModelImporter::new(library.clone());
        let model_dir = library.build_model_path("llm", "acme", "example-gguf");
        std::fs::create_dir_all(&model_dir).unwrap();
        let weights = "example-Q4_K.gguf".to_string();
        std::fs::write(
            model_dir.join(&weights),
            crate::model_library::test_gguf_with_string_keys(
                &[("general.architecture", "llama"), ("general.type", "model")],
                64,
            ),
        )
        .unwrap();
        let files = vec![weights.clone()];
        let original = crate::model_library::DownloadRequest {
            repo_id: "Acme/Example-GGUF".to_string(),
            family: "acme".to_string(),
            official_name: "Example-GGUF".to_string(),
            model_type: Some("llm".to_string()),
            quant: Some("Q4_K".to_string()),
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
        let revision = DownloadRevision::legacy_main();
        let mut recorded = ModelMetadata {
            model_id: library.get_model_id(&model_dir),
            repo_id: Some(original.repo_id.clone()),
            expected_files: Some(files.clone()),
            match_source: Some("download_partial".to_string()),
            ..Default::default()
        };
        apply_download_artifact_metadata_at_revision(
            &mut recorded,
            &original,
            Some(&HuggingFaceEvidence {
                selected_filenames: Some(files.clone()),
                ..Default::default()
            }),
            &revision,
        );
        let recorded_id = recorded.selected_artifact_id.clone().unwrap();
        assert!(recorded_id.ends_with("__q4_k"), "{recorded_id}");
        library.save_metadata(&model_dir, &recorded).await.unwrap();

        let info = DownloadCompletionInfo {
            download_id: "dl-recovered-quant".to_string(),
            dest_dir: model_dir.clone(),
            filename: weights.clone(),
            filenames: files.clone(),
            download_request: crate::model_library::DownloadRequest {
                quant: None,
                filenames: Some(files.clone()),
                ..original
            },
            known_sha256: None,
            huggingface_evidence: None,
        };
        let result = importer.finalize_downloaded_directory(&info).await.unwrap();
        assert!(result.success);
        let persisted = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(
            persisted.selected_artifact_id.as_deref(),
            Some(recorded_id.as_str())
        );
        assert_eq!(persisted.selected_artifact_quant.as_deref(), Some("q4_k"));
        assert_eq!(persisted.selected_artifact_files, Some(files));
    }

    #[tokio::test]
    async fn test_import_copies_diffusers_bundle_into_library_owned_model_dir() {
        let (temp_dir, library) = setup().await;
        let mut importer = ModelImporter::new(library.clone());
        importer.import_hook = Some(Arc::new(|boundary, _| {
            eprintln!("copied Diffusers boundary: {boundary:?}");
            Ok(())
        }));

        let source_dir = temp_dir.path().join("external");
        std::fs::create_dir_all(&source_dir).unwrap();
        let bundle_root = create_external_diffusers_bundle(&source_dir);

        let spec = ModelImportSpec {
            path: bundle_root.display().to_string(),
            family: "cc-nms".to_string(),
            official_name: "tiny-sd-turbo".to_string(),
            repo_id: Some("cc-nms/tiny-sd-turbo".to_string()),
            model_type: Some("diffusion".to_string()),
            subtype: None,
            tags: Some(vec!["diffusers".to_string()]),
            security_acknowledged: Some(true),
        };

        let result = importer.import(&spec).await.unwrap();
        assert!(result.success);

        let model_dir = library.build_model_path("diffusion", "cc-nms", "tiny-sd-turbo");
        assert!(model_dir.exists());
        assert!(model_dir.join("model_index.json").exists());
        assert!(model_dir
            .join("unet")
            .join("diffusion_pytorch_model.safetensors")
            .exists());
        assert!(bundle_root.join("model_index.json").exists());

        let metadata = library.load_metadata(&model_dir).unwrap().unwrap();
        assert_eq!(
            metadata.storage_kind,
            Some(crate::models::StorageKind::LibraryOwned)
        );
        assert_eq!(
            metadata.entry_path.as_deref(),
            Some(model_dir.canonicalize().unwrap().to_string_lossy().as_ref())
        );
        assert_eq!(metadata.repo_id.as_deref(), Some("cc-nms/tiny-sd-turbo"));
        assert_eq!(metadata.family.as_deref(), Some("cc-nms"));
    }
}
