//! Finite copied-import settlement. One owned blocking producer retains the
//! root grant and every workspace capability until publication or cleanup.
//! Cooperating writers use the grant; arbitrary same-authority hostile mutation
//! is outside that exclusion contract. Observed replacement always refuses use.

use super::publication::{ImportPublication, RECEIPT_FILENAME};
use super::*;
use crate::metadata::AtomicPublication;
use crate::model_library::download_recovery::{
    nofollow_options, open_directory_chain, ImportFileIdentity, IMPORT_METADATA_BACKUP,
    IMPORT_MUTABLE_DOCUMENTS,
};
use crate::model_library::hashing::copy_and_hash;
use crate::model_library::mutation_authority::LibraryMutationAuthority;
use crate::model_library::DownloadRecoveryDestination;
use cap_std::fs::{Dir, OpenOptions};
use std::collections::{BTreeMap, HashSet};
use std::io;

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ImportBoundary {
    StageCreated,
    FileCopied,
    BeforeHash,
    BeforeMetadata,
    BeforePublish,
    Published,
    DescendantsReleased,
    BeforeConfirm,
    BeforeReady,
}

#[cfg(test)]
pub(super) type ImportHook =
    Arc<dyn Fn(ImportBoundary, &DownloadRecoveryDestination) -> Result<()> + Send + Sync>;

pub(super) struct VerifiedCopyInput {
    pub file: std::fs::File,
    pub receipt: crate::acquisition::VerifiedFile,
}

struct AcquiredCopyInput {
    files: Vec<VerifiedCopyInput>,
    primary: usize,
    vision: Option<AcquiredGgufVisionSpec>,
    consumer_receipt: crate::acquisition::AcquisitionConsumerReceipt,
}

impl ModelImporter {
    /// Pure reserved-destination preflight for an exact acquired file set.
    /// Uses the same layout and filename normalization as acquired publication.
    /// Callers must also validate portable paths and the complete manifest;
    /// this grants no file verification or publication authority.
    pub fn validate_acquired_payload_paths(paths: &[&str]) -> Result<()> {
        for path in paths {
            normalized_acquired_payload_path(path, paths.len() > 1)?;
        }
        Ok(())
    }

    pub(super) async fn import_acquired_owned(
        &self,
        acquired: &crate::acquisition::AcquiredArtifactUse,
        consumer_receipt: &crate::acquisition::AcquisitionConsumerReceipt,
        spec: &ModelImportSpec,
    ) -> Result<ModelImportResult> {
        self.import_acquired_owned_with_vision(acquired, consumer_receipt, spec, None)
            .await
    }

    pub(super) async fn import_acquired_owned_with_vision(
        &self,
        acquired: &crate::acquisition::AcquiredArtifactUse,
        consumer_receipt: &crate::acquisition::AcquisitionConsumerReceipt,
        spec: &ModelImportSpec,
        vision: Option<AcquiredGgufVisionSpec>,
    ) -> Result<ModelImportResult> {
        let authority = self.library.mutation_authority()?;
        let consumer_receipt = consumer_receipt.clone();
        let primary = acquired
            .record()
            .files
            .iter()
            .position(|file| file.path == spec.path)
            .ok_or_else(|| {
                super::acquired::recovery_required("Selected primary model input is unavailable")
            })?;
        let mut files = Vec::with_capacity(acquired.record().files.len());
        for (index, receipt) in acquired.record().files.iter().enumerate() {
            files.push(VerifiedCopyInput {
                file: acquired.open_file(index).await?,
                receipt: receipt.clone(),
            });
        }
        let importer = self.clone();
        let spec = spec.clone();
        let result = acquired
            .run_blocking("copy and settle acquired model", move || {
                importer.import_acquired_staged(
                    &spec,
                    &authority,
                    AcquiredCopyInput {
                        files,
                        primary,
                        vision,
                        consumer_receipt,
                    },
                )
            })
            .await?;
        if let (true, Some(model_id)) = (result.success, result.model_id.as_deref()) {
            self.redetect_unresolved_download(model_id).await;
        }
        Ok(result)
    }

    /// A download whose resolver found nothing is redetected once it is in
    /// the library, so the file signature supplies its model type, exactly as
    /// the in-place download finalization does. The publication is already
    /// complete; a failure here leaves the resolver's record and is logged.
    async fn redetect_unresolved_download(&self, model_id: &str) {
        let unresolved = matches!(
            self.library.get_effective_metadata(model_id),
            Ok(Some(metadata)) if metadata.model_type.as_deref() == Some("unknown")
                && metadata.model_type_resolution_source.as_deref() == Some("unresolved")
        );
        if unresolved {
            if let Err(error) = self.library.redetect_model_type(model_id).await {
                tracing::warn!("Could not redetect the model type of {model_id}: {error}");
            }
        }
    }

    pub(super) async fn import_owned(
        &self,
        spec: &ModelImportSpec,
        progress: Option<mpsc::Sender<ImportProgress>>,
    ) -> Result<ModelImportResult> {
        // No per-call runtime: this is deliberately unavailable on standalone
        // ModelLibrary instances, before any workspace or other effect exists.
        let authority = self.library.mutation_authority().map_err(|_| PumasError::Config {
            message: "Copied imports require a lifecycle-owned ModelLibrary. Use the ModelLibrary supplied by PumasApi (or PumasLibraryInstance); standalone read-only use remains available.".into(),
        })?;
        let importer = self.clone();
        let spec = spec.clone();
        authority
            .tasks()
            .run_owned("copied model import", move |context| async move {
                let result = context
                    .run_blocking("prepare and settle copied import", move || {
                        importer.import_staged(&spec, &authority, progress.as_ref())
                    })
                    .await?;
                // Ordinary input/collision refusals are results, not owner failures.
                // All unexpected effects, retained workspaces and published-but-
                // incomplete outcomes remain visible to shutdown even if unclaimed.
                match result {
                    Err(error @ PumasError::DownloadRootBusy)
                    | Err(error @ PumasError::FileNotFound(_))
                    | Err(error @ PumasError::Validation { .. }) => Ok(Err(error)),
                    result => result.map(Ok),
                }
            })
            .await?
    }

    fn import_staged(
        &self,
        spec: &ModelImportSpec,
        authority: &LibraryMutationAuthority,
        progress: Option<&mpsc::Sender<ImportProgress>>,
    ) -> Result<ModelImportResult> {
        report(
            progress,
            ImportStage::Copying,
            0.0,
            "Inspecting import source",
        );
        let source_path = PathBuf::from(&spec.path);
        let source_metadata = std::fs::metadata(&source_path).map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                PumasError::FileNotFound(source_path.clone())
            } else {
                PumasError::io_with_path(error, &source_path)
            }
        })?;
        let type_info = self.detect_type(&source_path)?;
        let security_tier = type_info.format.security_tier();
        if security_tier == SecurityTier::Pickle && !spec.security_acknowledged.unwrap_or(false) {
            return Ok(refused(
                spec,
                "Pickle files require security acknowledgment",
                security_tier,
            ));
        }
        let validation = source_metadata
            .is_dir()
            .then(|| validate_diffusers_directory_for_import(&source_path))
            .filter(|value| value.validation_state == crate::models::AssetValidationState::Valid);
        let diffusers = validation.is_some();
        let model_type = if diffusers {
            "diffusion".to_string()
        } else if let Some(hint) = spec.model_type.as_deref() {
            self.library
                .index()
                .resolve_model_type_hint(hint)?
                .unwrap_or_else(|| type_info.model_type.as_str().to_string())
        } else {
            type_info.model_type.as_str().to_string()
        };
        let family = if diffusers {
            spec.family.clone()
        } else {
            type_info
                .family
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_else(|| spec.family.clone())
        };
        let target_path = self.library.build_model_path(
            &model_type,
            &family,
            &normalize_name(&spec.official_name),
        );
        // Preflight the whole filename mapping before a stage is created.
        let plan = match CopyPlan::open(&source_path, diffusers) {
            Err(PumasError::Validation { message, .. }) => {
                return Ok(refused(spec, &message, security_tier))
            }
            other => other?,
        };
        let grant = Arc::new(authority.root().try_acquire_execution_grant()?);
        let target = authority.root().resolve(&target_path)?;
        let model_id = target.library_model_id();
        if self.library.index().get(&model_id)?.is_some() {
            return Ok(refused(spec, "Model identity already exists in the index; reconcile the existing asset before importing", security_tier));
        }
        let guard = authority
            .protect_metadata_under_grant(&[(model_id.clone(), target_path.clone())], grant)?;
        target.assert_no_intent_deletion_claim()?;
        if target.model_directory_exists()? {
            let mut result = refused(spec, "Model already exists at this location", security_tier);
            result.model_path = Some(target_path.display().to_string());
            return Ok(result);
        }
        let stage = authority.root().create_import_stage()?;
        let prepared = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            #[cfg(test)]
            self.import_boundary(ImportBoundary::StageCreated, &stage)?;
            let (directory_permissions, files, copied_evidence) =
                copy_into_stage(&plan, &stage, self, progress)?;
            report(progress, ImportStage::Hashing, 0.5, "Computing hashes");
            #[cfg(test)]
            self.import_boundary(ImportBoundary::BeforeHash, &stage)?;
            let mut bundle_index_bytes = None;
            let mut metadata = if diffusers {
                let (staged_validation, index_bytes) =
                    crate::model_library::external_assets::validate_staged_diffusers_directory(
                        &stage,
                        &target_path,
                    )?;
                if staged_validation.validation_state != crate::models::AssetValidationState::Valid
                {
                    return Err(PumasError::Validation {
                        field: "import.bundle".into(),
                        message: join_validation_errors(&staged_validation.validation_errors),
                    });
                }
                bundle_index_bytes = Some(index_bytes);
                let expected_files = files
                    .iter()
                    .map(|file| file.name.clone())
                    .collect::<Vec<_>>();
                let metadata_spec = DiffusersBundleMetadataSpec {
                    family: &family,
                    official_name: &spec.official_name,
                    repo_id: spec.repo_id.as_deref(),
                    tags: spec.tags.as_deref(),
                    source_path: &target_path,
                    storage_kind: crate::models::StorageKind::LibraryOwned,
                    match_source: if spec.repo_id.is_some() {
                        "download"
                    } else {
                        "orphan_recovery"
                    },
                    classification_source: "diffusers-directory-import",
                    expected_files: Some(&expected_files),
                    pipeline_tag: Some("text-to-image"),
                };
                let mut metadata =
                    build_diffusers_bundle_metadata(&metadata_spec, &staged_validation, &model_id);
                metadata.entry_path = Some(target_path.display().to_string());
                metadata.size_bytes = Some(files.iter().filter_map(|file| file.size).sum());
                metadata
            } else {
                let primary = files
                    .iter()
                    .filter(|file| is_model_file(&file.name))
                    .max_by_key(|file| file.size);
                let hashes = primary.map(|file| DualHash {
                    sha256: file.sha256.clone().expect("copy-time SHA256"),
                    blake3: file.blake3.clone().expect("copy-time BLAKE3"),
                });
                self.create_metadata(spec, &type_info, &files, hashes)?
            };
            record_copied_custom_code(&stage, &files, &mut metadata);
            // save_metadata would derive the ID from the stage pathname. Keep
            // the intended final ID and publish through held directory authority.
            metadata.model_id = Some(model_id.clone());
            let (projection, publication) = self.prepare_stage_publication(
                &stage,
                &model_id,
                copied_evidence,
                &mut metadata,
                None,
                &files,
                progress,
            )?;
            Ok(PreparedStage {
                metadata,
                projection,
                files,
                bundle_index_bytes,
                publication,
                directory_permissions,
            })
        }))
        .unwrap_or_else(|payload| Err(preparation_panicked(payload)));
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(error) => return settle_unpublished(&stage, error, spec, security_tier),
        };
        self.publish_prepared(StagedPublication {
            spec,
            progress,
            stage,
            target,
            target_path,
            model_id,
            guard,
            security_tier,
            report_security_tier: validation.is_none(),
            prepared,
        })
    }

    /// Publish a verified acquired file set through the download pipeline.
    /// The files are copied into a library-private stage and classified there
    /// exactly as a download is: the package's own declarations and the
    /// caller's model-type hint (`spec.model_type`) feed the same resolver,
    /// and the record carries the same facts. No allowlist of model types,
    /// layouts or member formats applies. Publication is the receipt-bound
    /// copied-import publication, so an uncertain outcome stays provable.
    fn import_acquired_staged(
        &self,
        spec: &ModelImportSpec,
        authority: &LibraryMutationAuthority,
        mut input: AcquiredCopyInput,
    ) -> Result<ModelImportResult> {
        let primary_name = normalized_acquired_payload_path(
            &input.files[input.primary].receipt.path,
            input.files.len() > 1,
        )?;
        let unknown = SecurityTier::Unknown;
        if !is_model_file(&primary_name) {
            // The same rule that picks a download's primary file.
            return Ok(refused(
                spec,
                "The selected primary is not a model weight file (gguf, safetensors, pt, pth, ckpt, bin or onnx)",
                unknown,
            ));
        }
        let vision = input.vision.clone();
        if let Some(vision) = &vision {
            super::acquired_vision::check_roles(
                &mut input.files,
                input.primary,
                &vision.vision_projector,
            )?;
        }
        let acquisition = input.consumer_receipt.clone();
        let plan = match CopyPlan::verified_set(input.files) {
            Err(PumasError::Validation { message, .. }) => {
                return Ok(refused(spec, &message, unknown))
            }
            other => other?,
        };
        let stage = authority.root().create_import_stage()?;
        let observed_tier = std::cell::Cell::new(unknown);
        let prepared = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            #[cfg(test)]
            self.import_boundary(ImportBoundary::StageCreated, &stage)?;
            let (directory_permissions, files, copied_evidence) =
                copy_into_stage(&plan, &stage, self, None)?;
            #[cfg(test)]
            self.import_boundary(ImportBoundary::BeforeHash, &stage)?;
            let stage_dir = stage.display_path().to_path_buf();
            let name = normalize_name(&spec.official_name);
            let classified = super::staged_download::classify_staged_package(
                self.library.index(),
                &stage_dir,
                &name,
                &DownloadHints::new(spec.model_type.clone(), None),
            )?;
            // A primary whose own format header cannot be read is refused with
            // the reason, as the download finalization would fail on it.
            let type_info = identify_model_type(stage_dir.join(&primary_name)).map_err(|error| {
                PumasError::Validation {
                    field: "import.primary".into(),
                    message: format!("The selected primary {primary_name} could not be read as a model file: {error}"),
                }
            })?;
            let security_tier = type_info.format.security_tier();
            observed_tier.set(security_tier);
            if security_tier == SecurityTier::Pickle
                && !spec.security_acknowledged.unwrap_or(false)
            {
                return Err(invalid_filename(
                    "Pickle files require security acknowledgment",
                ));
            }
            sharding::validate_explicit_shard_sets(files.iter().map(|file| file.name.as_str()))
                .map_err(|message| PumasError::Validation {
                    field: "import.shards".into(),
                    message,
                })?;
            let family = spec.family.clone();
            let target_path = self
                .library
                .build_model_path(&classified.model_type, &family, &name);
            // The same exclusion and collision refusals as any copied import.
            let grant = Arc::new(authority.root().try_acquire_execution_grant()?);
            let target = authority.root().resolve(&target_path)?;
            let model_id = target.library_model_id();
            if self.library.index().get(&model_id)?.is_some() {
                return Err(invalid_filename("Model identity already exists in the index; reconcile the existing asset before importing"));
            }
            let guard = authority
                .protect_metadata_under_grant(&[(model_id.clone(), target_path.clone())], grant)?;
            target.assert_no_intent_deletion_claim()?;
            if target.model_directory_exists()? {
                return Err(invalid_filename("Model already exists at this location"));
            }
            let expected_files = files
                .iter()
                .map(|file| file.name.clone())
                .collect::<Vec<_>>();
            let primary = files
                .iter()
                .find(|file| file.name == primary_name)
                .ok_or_else(|| invalid_filename("Selected primary was not copied"))?;
            let declarations = classified.declarations;
            let finalize = InPlaceImportSpec {
                model_dir: target_path.clone(),
                official_name: spec.official_name.clone(),
                family: family.clone(),
                model_type: Some(classified.model_type.clone()),
                repo_id: spec.repo_id.clone(),
                download_request: None,
                known_sha256: primary.sha256.clone(),
                compute_hashes: false,
                expected_files: Some(expected_files.clone()),
                pipeline_tag: declarations.pipeline_tag,
                huggingface_evidence: declarations.evidence,
                release_date: None,
                download_url: None,
                model_card_json: declarations.model_card_json,
                license_status: declarations.license,
            };
            let mode = InPlaceImportMode::FinalizeDownload;
            let revision = DownloadRevision::legacy_main();
            let mut bundle_index_bytes = None;
            let metadata = if classified.diffusers {
                let (staged_validation, index_bytes) =
                    crate::model_library::external_assets::validate_staged_diffusers_directory(
                        &stage,
                        &target_path,
                    )?;
                if staged_validation.validation_state != crate::models::AssetValidationState::Valid
                {
                    return Err(PumasError::Validation {
                        field: "import.bundle".into(),
                        message: join_validation_errors(&staged_validation.validation_errors),
                    });
                }
                bundle_index_bytes = Some(index_bytes);
                let metadata_spec = DiffusersBundleMetadataSpec {
                    family: &family,
                    official_name: &spec.official_name,
                    repo_id: spec.repo_id.as_deref(),
                    tags: spec.tags.as_deref(),
                    source_path: &target_path,
                    storage_kind: crate::models::StorageKind::LibraryOwned,
                    match_source: in_place_match_source(&finalize, mode),
                    classification_source: "diffusers-directory-import",
                    expected_files: Some(&expected_files),
                    pipeline_tag: finalize.pipeline_tag.as_deref(),
                };
                let mut metadata =
                    build_diffusers_bundle_metadata(&metadata_spec, &staged_validation, &model_id);
                apply_bundle_download_finalization(&mut metadata, &finalize, &revision);
                metadata.entry_path = Some(target_path.display().to_string());
                metadata.size_bytes = Some(files.iter().filter_map(|file| file.size).sum());
                metadata
            } else {
                let resolved = &classified.resolution;
                let subtype = (resolved.model_type == ModelType::Llm
                    && detect_dllm_from_config_json(&stage_dir))
                .then(|| "dllm".to_string());
                let import_spec = ModelImportSpec {
                    path: target_path.display().to_string(),
                    family: family.clone(),
                    official_name: spec.official_name.clone(),
                    repo_id: spec.repo_id.clone(),
                    model_type: Some(resolved.model_type.as_str().to_string()),
                    subtype,
                    tags: spec.tags.clone(),
                    security_acknowledged: Some(true),
                };
                let hashes = DualHash {
                    sha256: primary.sha256.clone().expect("copy-time SHA256"),
                    blake3: primary.blake3.clone().expect("copy-time BLAKE3"),
                };
                let mut metadata =
                    self.create_metadata(&import_spec, &type_info, &files, Some(hashes))?;
                apply_in_place_facts(
                    self.library.index(),
                    &mut metadata,
                    &finalize,
                    mode,
                    &revision,
                    resolved,
                )?;
                if type_info.format == crate::model_library::FileFormat::Gguf {
                    metadata.entry_path = Some(target_path.join(&primary_name).display().to_string());
                    metadata.selected_artifact_files = Some(expected_files.clone());
                    metadata.storage_kind = Some(crate::models::StorageKind::LibraryOwned);
                } else if files.len() > 1 {
                    metadata.entry_path = Some(target_path.display().to_string());
                    metadata.storage_kind = Some(crate::models::StorageKind::LibraryOwned);
                }
                metadata
            };
            let mut metadata = record_stored_companions_blocking(&stage_dir, metadata, None);
            if vision.is_some() {
                // This is caller-declared semantic intent, not Hugging Face
                // pipeline evidence; leave pipeline_tag absent.
                metadata.task_type_primary = Some("image-to-text".into());
                metadata.input_modalities = Some(vec!["image".into(), "text".into()]);
                metadata.output_modalities = Some(vec!["text".into()]);
                metadata.task_classification_source =
                    Some("explicit-acquired-vision-selection".into());
                metadata.task_classification_confidence = Some(0.0);
                metadata.metadata_needs_review = Some(true);
                metadata.review_status = Some("pending".into());
                push_review_reason(&mut metadata, "native-vision-qualification-required");
            }
            // save_metadata would derive the ID from the stage pathname. Keep
            // the intended final ID and publish through held directory authority.
            metadata.model_id = Some(model_id.clone());
            let (projection, publication) = self.prepare_stage_publication(
                &stage,
                &model_id,
                copied_evidence,
                &mut metadata,
                Some(acquisition),
                &files,
                None,
            )?;
            Ok((
                target,
                target_path,
                model_id,
                guard,
                PreparedStage {
                    metadata,
                    projection,
                    files,
                    bundle_index_bytes,
                    publication,
                    directory_permissions,
                },
            ))
        }))
        .unwrap_or_else(|payload| Err(preparation_panicked(payload)));
        let security_tier = observed_tier.get();
        let (target, target_path, model_id, guard, prepared) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => return settle_unpublished(&stage, error, spec, security_tier),
        };
        self.publish_prepared(StagedPublication {
            spec,
            progress: None,
            stage,
            target,
            target_path,
            model_id,
            guard,
            security_tier,
            report_security_tier: true,
            prepared,
        })
    }

    /// Bind the copied payload into a pending publication receipt and write
    /// the stage's metadata. Nothing is visible in the library yet.
    #[allow(clippy::too_many_arguments)]
    fn prepare_stage_publication(
        &self,
        stage: &DownloadRecoveryDestination,
        model_id: &str,
        copied_evidence: BTreeMap<String, ImportFileIdentity>,
        metadata: &mut ModelMetadata,
        acquisition: Option<crate::acquisition::AcquisitionConsumerReceipt>,
        files: &[ModelFileInfo],
        progress: Option<&mpsc::Sender<ImportProgress>>,
    ) -> Result<(
        Option<crate::model_library::library::CustomRuntimeProjection>,
        ImportPublication,
    )> {
        validate_metadata_v2_with_index(metadata, self.library.index())?;
        report(
            progress,
            ImportStage::WritingMetadata,
            0.8,
            "Writing metadata",
        );
        let publication =
            ImportPublication::prepare(stage, model_id, copied_evidence, metadata, acquisition)?;
        #[cfg(test)]
        self.import_boundary(ImportBoundary::BeforeMetadata, stage)?;
        let projection = self
            .library
            .prepare_import_metadata(model_id, stage, metadata)?;
        publication.persist_pending(stage)?;
        self.library.write_import_metadata(stage, metadata)?;
        stage.sync_import_payload(
            &files
                .iter()
                .map(|file| file.name.clone())
                .collect::<Vec<_>>(),
        )?;
        #[cfg(test)]
        self.import_boundary(ImportBoundary::BeforePublish, stage)?;
        Ok((projection, publication))
    }

    /// Prove, publish and confirm a prepared stage. Shared by copied and
    /// acquired imports.
    fn publish_prepared(&self, publish: StagedPublication<'_>) -> Result<ModelImportResult> {
        let StagedPublication {
            spec,
            progress,
            stage,
            target,
            target_path,
            model_id,
            guard,
            security_tier,
            report_security_tier,
            prepared,
        } = publish;
        let PreparedStage {
            mut metadata,
            projection,
            files,
            bundle_index_bytes,
            publication,
            directory_permissions,
        } = prepared;
        report(progress, ImportStage::Syncing, 0.9, "Publishing model");
        // All external callbacks (including the write notifier and test hooks)
        // have returned. Nothing may notify again between this complete proof
        // and rename. The root grant retains cooperating-writer exclusion.
        let publication_proof = (|| -> Result<()> {
            stage.validate_import_stage_bindings()?;
            for file in &files {
                if stage.file_len(&file.name)? != file.size {
                    return Err(PumasError::Validation {
                        field: "import.payload".into(),
                        message: format!(
                            "Copied file {} changed or disappeared before publication",
                            file.name
                        ),
                    });
                }
            }
            if let Some(expected_index) = &bundle_index_bytes {
                let (final_validation, final_index) =
                    crate::model_library::external_assets::validate_staged_diffusers_directory(
                        &stage,
                        &target_path,
                    )?;
                if final_validation.validation_state != crate::models::AssetValidationState::Valid {
                    return Err(PumasError::Validation {
                        field: "import.bundle".into(),
                        message: join_validation_errors(&final_validation.validation_errors),
                    });
                }
                if final_index != *expected_index {
                    return Err(PumasError::Validation {
                        field: "import.bundle".into(),
                        message: "Staged model_index.json changed after metadata preparation"
                            .into(),
                    });
                }
            }
            stage.validate_import_stage_bindings()?;
            publication.verify_bindings(&stage)?;
            if self.library.index().get(&model_id)?.is_some() {
                return Err(invalid_filename(
                    "Model identity appeared in the index before publication",
                ));
            }
            Ok(())
        })();
        if let Err(error) = publication_proof {
            return settle_unpublished(&stage, error, spec, security_tier);
        }
        if let Err(error) = stage.release_import_descendants() {
            return settle_unpublished(&stage, error, spec, security_tier);
        }
        #[cfg(test)]
        if let Err(error) = self.import_boundary(ImportBoundary::DescendantsReleased, &stage) {
            return settle_released(&publication, &stage, error, spec, security_tier);
        }
        // Publication indexes the model itself below. Like other owned moves,
        // its destination must not reach the watcher as an external change,
        // or reconciliation reclassifies the model concurrently with the
        // importer's own finalization and its callers' first observations.
        self.library.notify_owned_move_destination(&target_path);
        let publication_outcome = match stage.publish_model_directory_noreplace(&target) {
            Err(error) => return settle_released(&publication, &stage, error, spec, security_tier),
            Ok(outcome) => outcome,
        };
        // Any successful rename is publication, even when its durability or
        // final binding is uncertain. Nothing below can roll back the payload.
        let finalized = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<()> {
            publication.rebind(&target)?;
            let pending_index = self.library
                .index_import_metadata(&model_id, &target, &metadata)?;
            match publication_outcome {
                AtomicPublication::Durable => {}
                AtomicPublication::PublishedDurabilityUnknown { error }
                | AtomicPublication::VisibilityUnknown { error, .. } => return Err(error),
            }
            #[cfg(test)]
            self.import_boundary(ImportBoundary::Published, &target)?;
            #[cfg(test)]
            self.import_boundary(ImportBoundary::BeforeConfirm, &target)?;
            report(
                progress,
                ImportStage::Indexing,
                0.95,
                "Finalizing confirmed model",
            );
            self.library.prepare_import_index_projection(
                &model_id,
                &mut metadata,
                projection.as_ref(),
            )?;
            #[cfg(test)]
            self.import_boundary(ImportBoundary::BeforeReady, &target)?;
            // Notify before the last payload/receipt proof. No external callback
            // occurs between this proof and the held Ready metadata write.
            self.library
                .prepare_import_metadata_write(&target, &mut metadata)?;
            if let Some(expected_index) = &bundle_index_bytes {
                let (validation, index) = crate::model_library::external_assets::validate_staged_diffusers_directory(&target, &target_path)?;
                if validation.validation_state != crate::models::AssetValidationState::Valid || index != *expected_index {
                    return Err(invalid_filename("Copied bundle changed after metadata preparation"));
                }
            }
            // The private verified owner performs the sole destination hash
            // pass, then consumes its proof without another external callback.
            publication.verify_for_finalization(
                target.clone(), self.library.as_ref().clone(), pending_index, metadata,
            )?.finalize(directory_permissions)?;
            Ok(())
        })).unwrap_or_else(|payload| {
            let message = payload.downcast_ref::<&str>().map(|text| (*text).to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "non-string panic payload".into());
            Err(PumasError::ImportFailed { message: format!("Copied import finalization panicked: {message}; payload publication must not be rolled back") })
        });
        finalized.map_err(|error| published_failure(&model_id, &target_path, error))?;
        guard
            .finish_success()
            .map_err(|error| published_failure(&model_id, &target_path, error))?;
        report(progress, ImportStage::Complete, 1.0, "Import complete");
        Ok(ModelImportResult {
            path: spec.path.clone(),
            success: true,
            model_id: Some(model_id.clone()),
            model_path: Some(model_id),
            error: None,
            security_tier: report_security_tier.then_some(security_tier),
        })
    }

    #[cfg(test)]
    fn import_boundary(
        &self,
        boundary: ImportBoundary,
        stage: &DownloadRecoveryDestination,
    ) -> Result<()> {
        match &self.import_hook {
            Some(hook) => hook(boundary, stage),
            None => Ok(()),
        }
    }
}

fn report(
    progress: Option<&mpsc::Sender<ImportProgress>>,
    stage: ImportStage,
    value: f32,
    message: &str,
) {
    if let Some(progress) = progress {
        // Progress is observation only: a full unread channel cannot retain
        // filesystem custody or prevent shutdown settlement.
        let _ = progress.try_send(ImportProgress {
            stage,
            progress: value,
            message: message.into(),
        });
    }
}

/// A stage whose payload, pending receipt and metadata are written.
struct PreparedStage {
    metadata: ModelMetadata,
    projection: Option<crate::model_library::library::CustomRuntimeProjection>,
    files: Vec<ModelFileInfo>,
    bundle_index_bytes: Option<Vec<u8>>,
    publication: ImportPublication,
    directory_permissions: crate::model_library::download_recovery::ImportDirectoryPermissions,
}

/// Publication authority and destination for one prepared stage.
struct StagedPublication<'a> {
    spec: &'a ModelImportSpec,
    progress: Option<&'a mpsc::Sender<ImportProgress>>,
    stage: DownloadRecoveryDestination,
    target: DownloadRecoveryDestination,
    target_path: PathBuf,
    model_id: String,
    guard: crate::model_library::mutation_authority::LibraryMutationGuard,
    security_tier: SecurityTier,
    report_security_tier: bool,
    prepared: PreparedStage,
}

/// Reserve the importer's own document names, then copy the payload into the
/// stage. Returns the stage permissions to restore, the copied files and their
/// held identities.
fn copy_into_stage(
    plan: &CopyPlan,
    stage: &DownloadRecoveryDestination,
    importer: &ModelImporter,
    progress: Option<&mpsc::Sender<ImportProgress>>,
) -> Result<(
    crate::model_library::download_recovery::ImportDirectoryPermissions,
    Vec<ModelFileInfo>,
    BTreeMap<String, ImportFileIdentity>,
)> {
    let directory_permissions = stage.observe_import_directory_permissions()?;
    report(progress, ImportStage::Copying, 0.1, "Copying files");
    // Reserve the metadata basename with the destination filesystem's own
    // equivalence rules before payload copying can claim an alias.
    drop(stage.create_import_file("metadata.json")?);
    drop(stage.create_import_file(RECEIPT_FILENAME)?);
    let backup_reservation = stage.create_import_file(IMPORT_METADATA_BACKUP)?;
    let overrides_reservation = stage.create_import_file("overrides.json")?;
    plan.validate_reserved_names(stage)?;
    let (files, copied_evidence) = plan.copy_to(stage, importer)?;
    stage.finish_import_document_reservation(IMPORT_METADATA_BACKUP, backup_reservation)?;
    stage.finish_import_document_reservation("overrides.json", overrides_reservation)?;
    Ok((directory_permissions, files, copied_evidence))
}

fn preparation_panicked(payload: Box<dyn std::any::Any + Send>) -> PumasError {
    let message = payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "non-string panic payload".into());
    PumasError::ImportFailed {
        message: format!("Copied import preparation panicked: {message}"),
    }
}

fn refused(
    spec: &ModelImportSpec,
    message: &str,
    security_tier: SecurityTier,
) -> ModelImportResult {
    ModelImportResult {
        path: spec.path.clone(),
        success: false,
        model_id: None,
        model_path: None,
        error: Some(message.into()),
        security_tier: Some(security_tier),
    }
}

fn published_failure(model_id: &str, target: &Path, error: PumasError) -> PumasError {
    PumasError::ImportFailed { message: format!(
        "Model {model_id} was published at {} but confirmation/indexing failed: {error}; output and publication receipt retained, do not repeat the import. If its metadata.json became Ready, finish_retained_import re-verifies and finishes it; otherwise keep the evidence for manual diagnosis", target.display()
    ) }
}

fn settle_released(
    publication: &ImportPublication,
    stage: &DownloadRecoveryDestination,
    original: PumasError,
    spec: &ModelImportSpec,
    security_tier: SecurityTier,
) -> Result<ModelImportResult> {
    if let Err(rebind) = publication.rebind(stage) {
        return Err(PumasError::ImportFailed { message: format!(
            "{original}; workspace {} retained; exact identity rebind failed: {rebind}; cleanup not authorized and no automatic retry", stage.display_path().display()
        ) });
    }
    let original = match original {
        PumasError::Io {
            source: Some(ref error),
            ..
        } if error.kind() == io::ErrorKind::AlreadyExists => {
            invalid_filename("Model already exists at this location")
        }
        other => other,
    };
    settle_unpublished(stage, original, spec, security_tier)
}

fn settle_unpublished(
    stage: &DownloadRecoveryDestination,
    original: PumasError,
    spec: &ModelImportSpec,
    security_tier: SecurityTier,
) -> Result<ModelImportResult> {
    if let Err(cleanup) = stage.remove_import_stage_all() {
        return Err(PumasError::ImportFailed { message: format!(
            "{original}; import workspace originally at {} retained or custody unknown; cleanup failed: {cleanup}; no automatic cleanup retry", stage.display_path().display()
        ) });
    }
    match original {
        PumasError::Validation { message, .. } => Ok(refused(spec, &message, security_tier)),
        error => Err(error),
    }
}

/// Record the code that the copied files and their root `config.json`
/// `auto_map` name, as an in-place import does, so a copied model's
/// `requires_custom_code` is right from the start. Best effort: a config that
/// cannot be read leaves the flag as created.
fn record_copied_custom_code(
    stage: &DownloadRecoveryDestination,
    files: &[ModelFileInfo],
    metadata: &mut ModelMetadata,
) {
    use crate::model_library::companion_files::{CompanionInventory, CompanionRecord};
    use std::io::Read as _;
    let config = files
        .iter()
        .find(|file| file.name == "config.json")
        .and_then(|file| {
            let mut bytes = Vec::new();
            let read = stage.open_import_file("config.json").and_then(|config| {
                config
                    .take(file.size.unwrap_or(u64::MAX))
                    .read_to_end(&mut bytes)
            });
            match read {
                Ok(_) => Some(bytes),
                Err(error) => {
                    tracing::warn!("Could not read the copied config.json: {error}");
                    None
                }
            }
        });
    let inventory = CompanionInventory::default().with_added(
        files
            .iter()
            .map(|file| (file.name.clone(), file.size.unwrap_or_default())),
        config.as_deref(),
    );
    CompanionRecord::custom_code(inventory).apply(metadata);
}

fn is_model_file(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|ext| {
            ["gguf", "safetensors", "pt", "pth", "ckpt", "bin", "onnx"]
                .contains(&ext.to_ascii_lowercase().as_str())
        })
}

struct CopyPlan {
    source: CopySource,
    files: Vec<(PathBuf, String, String)>,
    directories: Vec<String>,
}

enum CopySource {
    Directory(Dir),
    Verified(BTreeMap<String, VerifiedCopyInput>),
}

pub(super) fn normalized_acquired_payload_path(
    original: &str,
    preserve_layout: bool,
) -> Result<String> {
    let normalized = if preserve_layout {
        original.to_owned()
    } else {
        normalize_filename(original)
    };
    let first = normalized.split('/').next().unwrap_or_default();
    if IMPORT_MUTABLE_DOCUMENTS
        .iter()
        .any(|name| normalize_filename(first) == normalize_filename(name))
    {
        return Err(invalid_filename(
            "Acquired payload uses a reserved import filename",
        ));
    }
    Ok(normalized)
}

impl CopyPlan {
    fn verified_set(inputs: Vec<VerifiedCopyInput>) -> Result<Self> {
        let preserve_layout = inputs.len() > 1;
        let mut source = BTreeMap::new();
        let mut files = Vec::with_capacity(inputs.len());
        let mut directories = std::collections::BTreeSet::new();
        for input in inputs {
            let original = input.receipt.path.clone();
            let normalized = normalized_acquired_payload_path(&original, preserve_layout)?;
            let relative = PathBuf::from(&original);
            if preserve_layout {
                for parent in relative
                    .ancestors()
                    .skip(1)
                    .filter(|path| !path.as_os_str().is_empty())
                {
                    directories.insert(
                        parent
                            .to_string_lossy()
                            .replace(std::path::MAIN_SEPARATOR, "/"),
                    );
                }
            }
            if source.insert(original.clone(), input).is_some() {
                return Err(invalid_filename("Acquired payload repeats a logical path"));
            }
            files.push((relative, original, normalized));
        }
        files.sort_by(|left, right| left.2.cmp(&right.2));
        Ok(Self {
            source: CopySource::Verified(source),
            files,
            directories: directories.into_iter().collect(),
        })
    }

    fn open(path: &Path, preserve_layout: bool) -> Result<Self> {
        let metadata = std::fs::symlink_metadata(path)?;
        let mut directories = Vec::new();
        let (source, paths) = if metadata.is_file() {
            let parent = path
                .parent()
                .filter(|path| !path.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            let name = path
                .file_name()
                .ok_or_else(|| invalid_filename("Import source has no filename"))?;
            (
                crate::platform::capability_fs::open_directory(parent)?,
                vec![PathBuf::from(name)],
            )
        } else if metadata.is_dir() {
            let root = crate::platform::capability_fs::open_directory(path)?;
            let mut files = Vec::new();
            enumerate_source(&root, Path::new(""), &mut files, &mut directories)?;
            (root, files)
        } else {
            return Err(invalid_filename(
                "Import source must be a regular file or directory without a symlink",
            ));
        };
        let mut files = Vec::with_capacity(paths.len());
        let mut names = HashSet::new();
        for path in paths {
            let original = path
                .to_str()
                .ok_or_else(|| invalid_filename("Import filename must be valid UTF-8"))?
                .replace(std::path::MAIN_SEPARATOR, "/");
            let normalized = if preserve_layout {
                original.clone()
            } else {
                normalize_filename(&original)
            };
            if !names.insert(normalized.clone()) {
                return Err(invalid_filename(
                    "Distinct source files have the same normalized import filename",
                ));
            }
            // Metadata is authored by this importer; user payload must not
            // overwrite or be overwritten by its projection.
            if IMPORT_MUTABLE_DOCUMENTS.iter().any(|name| {
                original == *name || normalized == *name || normalized == normalize_filename(name)
            }) {
                return Err(invalid_filename(
                    "Import source contains a reserved import metadata/receipt filename",
                ));
            }
            files.push((path, original, normalized));
        }
        files.sort_by(|left, right| left.2.cmp(&right.2));
        let mut directories = if preserve_layout {
            directories
                .into_iter()
                .map(|path| {
                    path.to_str()
                        .map(|value| value.replace(std::path::MAIN_SEPARATOR, "/"))
                        .ok_or_else(|| {
                            invalid_filename("Import directory name must be valid UTF-8")
                        })
                })
                .collect::<Result<Vec<_>>>()?
        } else {
            Vec::new()
        };
        directories.sort();
        Ok(Self {
            source: CopySource::Directory(source),
            files,
            directories,
        })
    }

    fn validate_reserved_names(&self, stage: &DownloadRecoveryDestination) -> Result<()> {
        for (_, original, normalized) in &self.files {
            if stage.import_reserved_name_claimed(original)?
                || stage.import_reserved_name_claimed(normalized)?
            {
                return Err(invalid_filename(
                    "Import source contains a filesystem-equivalent reserved metadata name",
                ));
            }
        }
        Ok(())
    }

    fn copy_to(
        &self,
        stage: &DownloadRecoveryDestination,
        importer: &ModelImporter,
    ) -> Result<(Vec<ModelFileInfo>, BTreeMap<String, ImportFileIdentity>)> {
        #[cfg(not(test))]
        let _ = importer;
        for directory in &self.directories {
            stage.create_import_directory(directory).map_err(|error| {
                if error.kind() == io::ErrorKind::AlreadyExists {
                    invalid_filename(
                        "Distinct source directories have filesystem-equivalent import names",
                    )
                } else {
                    error.into()
                }
            })?;
        }
        let mut files = Vec::with_capacity(self.files.len());
        let mut evidence = BTreeMap::new();
        for (relative, original, normalized) in &self.files {
            let mut input = match &self.source {
                CopySource::Verified(inputs) => inputs
                    .get(original)
                    .ok_or_else(|| invalid_filename("Acquired copy has no exact input descriptor"))?
                    .file
                    .try_clone()?,
                CopySource::Directory(source) => {
                    let parent = open_directory_chain(
                        source,
                        relative.parent().unwrap_or(Path::new("")),
                        false,
                    )?;
                    let mut options = OpenOptions::new();
                    options.read(true);
                    nofollow_options(&mut options);
                    parent
                        .open_with(
                            relative
                                .file_name()
                                .ok_or_else(|| invalid_filename("Import source has no filename"))?,
                            &options,
                        )?
                        .into_std()
                }
            };
            let metadata = input.metadata()?;
            if !metadata.is_file() || metadata.file_type().is_symlink() {
                return Err(invalid_filename(
                    "Import source entry is not a regular file",
                ));
            }
            let mut output = stage.create_import_file(normalized).map_err(|error| {
                if error.kind() == io::ErrorKind::AlreadyExists {
                    invalid_filename(
                        "Distinct source files have filesystem-equivalent import filenames",
                    )
                } else {
                    error.into()
                }
            })?;
            let (size, hashes) = copy_and_hash(&mut input, &mut output)?;
            let sha256 = if let CopySource::Verified(inputs) = &self.source {
                let receipt = &inputs
                    .get(original)
                    .ok_or_else(|| invalid_filename("Acquired copy has no verified input receipt"))?
                    .receipt;
                if receipt.bytes != size {
                    return Err(invalid_filename("Acquired copy length changed"));
                }
                receipt.sha256.clone()
            } else {
                hashes.sha256
            };
            // Restore permissions from the held source descriptor, never a
            // pathname that could now identify a different object.
            output.set_permissions(metadata.permissions())?;
            output.sync_all()?;
            evidence.insert(
                normalized.clone(),
                ImportFileIdentity::copied(&output, size, sha256.clone())?,
            );
            files.push(ModelFileInfo {
                name: normalized.clone(),
                original_name: Some(original.clone()),
                size: Some(size),
                sha256: Some(sha256),
                blake3: Some(hashes.blake3),
            });
            #[cfg(test)]
            importer.import_boundary(ImportBoundary::FileCopied, stage)?;
        }
        Ok((files, evidence))
    }
}

fn enumerate_source(
    root: &Dir,
    relative: &Path,
    files: &mut Vec<PathBuf>,
    directories: &mut Vec<PathBuf>,
) -> Result<()> {
    let directory = open_directory_chain(root, relative, false)?;
    for entry in directory.entries()? {
        let entry = entry?;
        let name = entry.file_name();
        let metadata = directory.symlink_metadata(&name)?;
        let path = relative.join(name);
        if metadata.is_dir() && !metadata.is_symlink() {
            directories.push(path.clone());
            enumerate_source(root, &path, files, directories)?;
        } else if metadata.is_file() && !metadata.is_symlink() {
            files.push(path);
        } else {
            return Err(invalid_filename(
                "Import source contains a symlink or non-regular entry",
            ));
        }
    }
    Ok(())
}

fn invalid_filename(message: &str) -> PumasError {
    PumasError::Validation {
        field: "import.filename".into(),
        message: message.into(),
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod namespace_preflight_tests {
    use super::*;

    #[test]
    fn acquired_preflight_uses_all_importer_reserved_roots_and_aliases() {
        for reserved in IMPORT_MUTABLE_DOCUMENTS {
            for path in [
                reserved.to_owned(),
                reserved.to_uppercase(),
                format!("{reserved}/data.json"),
            ] {
                assert!(
                    ModelImporter::validate_acquired_payload_paths(&["weights.gguf", &path])
                        .is_err()
                );
            }
        }
        assert!(ModelImporter::validate_acquired_payload_paths(&[
            "weights.gguf",
            "_metadata_.json"
        ])
        .is_err());
        assert!(ModelImporter::validate_acquired_payload_paths(&[
            "weights.gguf",
            "config/metadata.json"
        ])
        .is_ok());
        assert!(ModelImporter::validate_acquired_payload_paths(&["weights.gguf"]).is_ok());
    }
}
