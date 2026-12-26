//! Acquired imports: verified acquisition descriptors are copied into a
//! private stage, classified and recorded by the download pipeline, and
//! published through the receipt-bound copied-import publisher.
use super::*;

struct AcquiredCopyInput {
    files: Vec<VerifiedCopyInput>,
    primary: usize,
    vision: Option<AcquiredGgufVisionSpec>,
    consumer_receipt: crate::acquisition::AcquisitionConsumerReceipt,
}

impl ModelImporter {
    pub(in crate::model_library::importer) async fn import_acquired_owned(
        &self,
        acquired: &crate::acquisition::AcquiredArtifactUse,
        consumer_receipt: &crate::acquisition::AcquisitionConsumerReceipt,
        spec: &ModelImportSpec,
    ) -> Result<ModelImportResult> {
        self.import_acquired_owned_with_vision(acquired, consumer_receipt, spec, None)
            .await
    }

    pub(in crate::model_library::importer) async fn import_acquired_owned_with_vision(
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
                super::super::acquired::recovery_required(
                    "Selected primary model input is unavailable",
                )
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
            self.library.notify_model_imported(model_id);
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
            super::super::acquired_vision::check_roles(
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
            let classified = super::super::staged_download::classify_staged_package(
                self.library.index(),
                &stage_dir,
                &name,
                &DownloadHints::new(spec.model_type.clone(), None),
                Some(&stage_dir.join(&primary_name)),
                None,
            )?;
            // A primary whose own format header cannot be read is refused with
            // the reason, as the download finalization would fail on it.
            let unreadable = |reason: String| PumasError::Validation {
                field: "import.primary".into(),
                message: format!("The selected primary {primary_name} could not be read as a model file: {reason}"),
            };
            let type_info = identify_model_type(stage_dir.join(&primary_name))
                .map_err(|error| unreadable(error.to_string()))?;
            if !type_info.header_was_read() {
                return Err(unreadable("it is too short to hold a header".into()));
            }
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
            if self.library.index().holds_model(&model_id)? {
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
                license_status: declarations.license, source_unavailable: None,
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
            // A repository the caller names is a claim, not fetched Hub
            // metadata: the one automatic online lookup still confirms it.
            metadata.pending_online_lookup = Some(true);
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
}
