//! Build-time projection of the selected desktop wire declarations.
//!
//! Serde DTOs own representation. Their constructors own domain authorization;
//! this export preserves the receiving process's representation constraints.
//! It does not issue recovery authority or make cached tickets current.

use super::*;

mod model_library;
use pumas_library::models::{
    CompanionBackfillReport, ModelDocumentsResponse, ModelPackageFactsSummaryResult,
    ModelPackageFactsSummarySnapshot, ModelPreparedFilesResponse, PumasModelRef,
    RemovePreparedFilesResponse, ResolvedModelPackageFacts,
};

// Matches the non-transforming relative identity policy in core and RPC admission.
const MODEL_LOOKUP_ID_PATTERN: &str = r"^(?![A-Za-z]:)(?!.*(?:^|/)\.{1,2}(?:/|$))[^\\/\u0000-\u0020\u007F-\u00A0\u1680\u2000-\u200A\u2028\u2029\u202F\u205F\u3000]+(?:/[^\\/\u0000-\u0020\u007F-\u00A0\u1680\u2000-\u200A\u2028\u2029\u202F\u205F\u3000]+)*$";

use crate::handlers::ImportModelParams;
use crate::startup_failure::StartupFailureFrame;
use pumas_library::model_library::ModelImportSpec;
use pumas_library::models::{FileTypeValidationResponse, ModelImportResult};
use pumas_library::models::{
    LibraryStatusResponse, ModelLibraryUpdateNotification, NetworkStatusResponse,
    RouterProfileSyncStatus, RuntimeProfileUpdateFeed, RuntimeProfilesSnapshotResponse,
    ServingStatusResponse, ServingStatusUpdateFeed, StatusTelemetrySnapshot,
    StatusTelemetryUpdateNotification,
};
use pumas_library::usage::{BudgetInput, UsageReportQuery};
use schemars::{generate::SchemaSettings, JsonSchema};

// System status, runtime profiles, serving, model operations, generated
// artifacts, Ollama, plugins and runtime versions.
mod runtime_family;
use super::generated_artifacts::{
    DeleteGeneratedArtifactParams, DeleteGeneratedArtifactReply, GeneratedArtifactsReply,
};
use super::model_operations::{
    ModelCapabilitiesReply, ModelOperationReply, RunModelOperationParams,
};
use pumas_library::models::{
    DiskSpaceResponse, LaunchResponse, ModelServeValidationResponse, ReleaseSize,
    RuntimeProfileMutationResponse, ServeModelResponse, UnserveModelResponse,
};

/// `get_model_capabilities` request: the `GET /v1/capabilities` query.
type GetModelCapabilitiesParams = super::model_operations::CapabilityQuery;

/// `import_batch` request. The handler reads `imports` as
/// `Vec<ModelImportSpec>` (`handlers/models/imports.rs`); this names that
/// shape for the desktop decoder and has no other use.
#[derive(JsonSchema)]
#[allow(dead_code)]
struct ImportBatchParams {
    imports: Vec<ModelImportSpec>,
}

/// Request of a method that takes no parameters. The desktop sends `{}`; a
/// field is refused before it reaches the backend.
#[derive(JsonSchema)]
#[schemars(deny_unknown_fields)]
#[allow(dead_code)]
struct EmptyParams {}

/// Conformance values are made by the production constructors and real ticket
/// issuer. Temporary filesystem identity is deliberately not normalized.
pub(crate) fn desktop_contract_fixtures() -> anyhow::Result<Value> {
    let root = tempfile::TempDir::new()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let (link_health_healthy, link_health_degraded) = runtime.block_on(async {
        use pumas_library::model_library::{LinkEntry, LinkRegistry, LinkType};
        let registry = LinkRegistry::new(root.path().join("link-health.json"));
        let target = root.path().join("linked-model");
        std::fs::write(&target, b"model")?;
        let entry = LinkEntry {
            model_id: "llm/example/model".into(),
            source: target.clone(),
            target,
            link_type: LinkType::Copy,
            created_at: "2026-09-06T00:00:00Z".into(),
            app_id: "embedded-consumer".into(),
            app_version: None,
        };
        registry.register(entry.clone()).await?;
        let healthy = LinkHealthOutcome::try_from(registry.health().await?)?;
        registry
            .register(LinkEntry {
                target: root.path().join("missing-link"),
                ..entry
            })
            .await?;
        let degraded = LinkHealthOutcome::try_from(registry.health().await?)?;
        Ok::<_, PumasError>((healthy, degraded))
    })?;
    let mut records = Vec::new();
    for (name, partial, duplicate) in [
        ("complete", false, false),
        ("partial", true, false),
        ("duplicate", false, true),
        ("duplicate-peer", false, true),
    ] {
        let id = format!("llm/example/{name}");
        let directory = root.path().join(&id);
        std::fs::create_dir_all(&directory)?;
        let mut metadata = serde_json::json!({
            "dependency_bindings": [], "primary_format": "gguf",
            "related_available": name == "complete",
            "size_bytes": 10, "download_incomplete": partial,
            "download_has_part_files": partial,
            "download_missing_expected_files": if partial {1} else {0},
            "download_progress": if partial {Some(0.5)} else {None},
            "downloaded_size_bytes": if partial {5} else {10},
        });
        if partial {
            std::fs::write(directory.join("weights.gguf.part"), b"12345")?;
            metadata["repo_id"] = "example/model".into();
            metadata["selected_artifact_id"] = "example/model::Q4".into();
            metadata["selected_artifact_files"] = serde_json::json!(["weights.gguf"]);
        }
        if duplicate {
            let peer = if name == "duplicate" {
                "duplicate-peer"
            } else {
                "duplicate"
            };
            metadata["integrity_issue_duplicate_repo_id"] = true.into();
            metadata["integrity_issue_duplicate_repo_id_count"] = 2.into();
            metadata["integrity_issue_duplicate_repo_id_others"] =
                serde_json::json!([format!("llm/example/{peer}")]);
        }
        records.push(ModelRecord {
            id,
            path: directory.display().to_string(),
            official_name: name.into(),
            cleaned_name: name.into(),
            model_type: "llm".into(),
            tags: Vec::new(),
            hashes: Default::default(),
            metadata,
            updated_at: "2026-09-05T00:00:00Z".into(),
        });
    }
    let mut catalog_text_probes = Vec::new();
    for input in [
        "   ",
        "\u{0085}",
        "\u{feff}",
        "\u{0085}Name\u{0085}",
        "\u{feff}Name\u{feff}",
        "Name",
        " Name ",
    ] {
        let mut record = records[0].clone();
        record.official_name = input.into();
        record.cleaned_name = input.into();
        let projected = ModelsOutcome::from_records(vec![record], root.path())?;
        catalog_text_probes.push(serde_json::json!({"input":input,"emitted":projected.models["llm/example/complete"].display_name}));
    }
    let models = ModelsOutcome::from_records(records.clone(), root.path())?;
    let search = CatalogSearchOutcome::from_search(
        pumas_library::index::SearchResult {
            total_count: records.len(),
            models: records,
            query_time_ms: 0.5,
            query: String::new(),
        },
        root.path(),
    )?;
    let CatalogArtifactState::Partial {
        recovery: Some(recovery),
        ..
    } = &models.models["llm/example/partial"].artifact
    else {
        anyhow::bail!("The actual producer did not issue the fixture recovery ticket");
    };
    let recovery_request = serde_json::json!({"modelId":"llm/example/partial", "recoveryToken":recovery.recovery_token});
    if !matches!(
        parse_command("resume_partial_download", Some(&recovery_request)),
        Ok(RpcCommand::ResumePartialDownload { .. })
    ) {
        anyhow::bail!("The actual producer rejected its fixture recovery request");
    }
    let recovery_outcome = PartialDownloadOutcome::try_from(PartialDownloadAction {
        action: "attach".into(),
        download_id: Some("fixture-download".into()),
        status: Some(DownloadStatus::Queued),
        reason_code: None,
        message: None,
    })?;
    let recovery_busy_outcome = PartialDownloadOutcome::try_from(PartialDownloadAction {
        action: "none".into(),
        download_id: None,
        status: None,
        reason_code: Some("download_root_busy".into()),
        message: Some("Download library root is busy".into()),
    })?;
    let recovery_request_probes = [
        "llm/example/model".to_string(),
        String::new(),
        "../escape".to_string(),
        "folder/CON.gguf".to_string(),
        "folder\\file".to_string(),
        format!("folder/{}", "é".repeat(127)),
        format!("folder/{}", "é".repeat(128)),
    ]
    .into_iter()
    .map(|model_id| {
        let request =
            serde_json::json!({"modelId":model_id,"recoveryToken":recovery.recovery_token});
        let accepted = matches!(
            parse_command("resume_partial_download", Some(&request)),
            Ok(RpcCommand::ResumePartialDownload { .. })
        );
        serde_json::json!({"request":request,"accepted":accepted})
    })
    .collect::<Vec<_>>();
    let progress = ModelDownloadProgress {
        download_id: "fixture-download".into(),
        library_model_id: Some("llm/example/partial".into()),
        repo_id: Some("example/model".into()),
        selected_artifact_id: Some("example/model::Q4".into()),
        model_name: Some("partial".into()),
        model_type: Some("llm".into()),
        status: DownloadStatus::Paused,
        progress: Some(0.5),
        downloaded_bytes: Some(5),
        total_bytes: Some(10),
        speed: None,
        eta_seconds: None,
        retry_attempt: None,
        retry_limit: None,
        retrying: None,
        next_retry_delay_seconds: None,
        error: None,
        notices: Vec::new(),
        volume_id: Some("11111111-1111-4111-8111-111111111111".into()),
        waiting_for_volume: Some("Second drive is not connected".into()),
    };
    let download_push =
        project_download_notification(&pumas_library::models::ModelDownloadUpdateNotification {
            cursor: "download:1".into(),
            snapshot: pumas_library::models::ModelDownloadSnapshot {
                cursor: "download:1".into(),
                revision: 1,
                downloads: vec![progress.clone()],
            },
            stale_cursor: false,
            snapshot_required: true,
        })?;
    let mut conversions = Vec::new();
    for direction in [
        ConversionDirection::GgufToSafetensors,
        ConversionDirection::SafetensorsToGguf,
        ConversionDirection::SafetensorsToQuantizedGguf,
        ConversionDirection::GgufToQuantizedGguf,
        ConversionDirection::SafetensorsToNvfp4,
        ConversionDirection::SafetensorsToSherryQat,
    ] {
        for status in [
            ConversionStatus::SettingUp,
            ConversionStatus::Validating,
            ConversionStatus::Converting,
            ConversionStatus::Writing,
            ConversionStatus::Importing,
            ConversionStatus::Completed,
            ConversionStatus::Cancelled,
            ConversionStatus::Error,
            ConversionStatus::BuildingToolchain,
            ConversionStatus::GeneratingF16Gguf,
            ConversionStatus::ComputingImatrix,
            ConversionStatus::Quantizing,
            ConversionStatus::Calibrating,
            ConversionStatus::Training,
        ] {
            conversions.push(ConversionProgress {
                conversion_id: format!("fixture-conversion-{}", conversions.len()),
                source_model_id: "llm/example/complete".into(),
                direction,
                status,
                progress: Some(0.5),
                current_tensor: None,
                tensors_completed: Some(1),
                tensors_total: Some(2),
                bytes_written: Some(5),
                estimated_output_size: Some(10),
                target_quant: None,
                error: (status == ConversionStatus::Error)
                    .then(|| "private conversion diagnostic".into()),
                output_model_id: None,
                pipeline_step: None,
                pipeline_steps_total: None,
                pipeline_step_label: None,
            });
        }
    }
    let conversion_progress = conversions
        .iter()
        .cloned()
        .map(|progress| ConversionProgressResponse::new(Some(progress)))
        .collect::<Result<Vec<_>, _>>()?;
    let conversion_list = ConversionListOutcome::new(conversions)?;
    let conversion_missing = ConversionProgressResponse::new(None)?;
    let setup_snapshots = [
        ConversionSetupStatus::InProgress,
        ConversionSetupStatus::Completed,
        ConversionSetupStatus::Failed,
        ConversionSetupStatus::Cancelled,
    ]
    .into_iter()
    .map(|status| ConversionSetupSnapshot {
        operation_id: "2e038924-e0e3-4266-95ef-f7a02997b7b6".into(),
        status,
        error: (status == ConversionSetupStatus::Failed)
            .then(|| "private setup diagnostic /secret/path".into()),
    })
    .collect::<Vec<_>>();
    let setup_started = setup_snapshots
        .iter()
        .cloned()
        .map(ConversionSetupStartedOutcome::new)
        .collect::<Result<Vec<_>, _>>()?;
    let setup_status = setup_snapshots
        .into_iter()
        .map(|snapshot| ConversionSetupStatusOutcome::new(Some(snapshot)))
        .collect::<Result<Vec<_>, _>>()?;
    use pumas_library::conversion::{
        LlamaCppBackend, Nvfp4Backend, QuantizationBackend, SherryBackend,
    };
    let backends: Vec<Box<dyn QuantizationBackend>> = vec![
        Box::new(LlamaCppBackend::new(root.path())),
        Box::new(Nvfp4Backend::new(root.path())),
        Box::new(SherryBackend::new(root.path())),
    ];
    let quant_options = backends[0].supported_quant_types();
    let conversion_quant_types = SupportedQuantTypesOutcome::new(quant_options.clone())?;
    let mut nullable_quant = quant_options[0].clone();
    nullable_quant.backend = None;
    let conversion_quant_types_nullable_backend =
        SupportedQuantTypesOutcome::new(vec![nullable_quant])?;
    let conversion_backend_status = BackendStatusOutcome::new(
        backends
            .iter()
            .map(|backend| BackendStatus {
                backend: backend.backend_id(),
                name: backend.name().into(),
                ready: backend.is_ready(),
            })
            .collect(),
    );
    let backend_setup_request_probes: Vec<Value> = backend_setup_requests()
        .into_iter()
        .map(|(method, params, _)| {
            let accepted = parse_command(method, Some(&params)).is_ok();
            serde_json::json!({"method":method,"params":params,"accepted":accepted})
        })
        .collect();
    let hf_details = HfDownloadDetailsOutcome::found(
        "example/model",
        pumas_library::models::HfDownloadDetails {
            repo_id: "example/model".into(),
            total_size_bytes: Some(MAX_JS_SAFE_INTEGER),
            download_options: vec![
                pumas_library::models::DownloadOption {
                    quant: "Q4_K_M".into(),
                    size_bytes: Some(42),
                    file_group: None,
                    companion_size_bytes: None,
                    library_model_ids: None,
                },
                pumas_library::models::DownloadOption {
                    quant: "Original precision".into(),
                    size_bytes: None,
                    file_group: Some(pumas_library::models::FileGroup {
                        filenames: vec![
                            "nested/model-00001.safetensors".into(),
                            "nested/model-00002.safetensors".into(),
                        ],
                        shard_count: 2,
                        label: "nested/model.safetensors".into(),
                    }),
                    companion_size_bytes: None,
                    library_model_ids: None,
                },
            ],
        },
    )?;
    let hf_empty = HfDownloadDetailsOutcome::found(
        "example/empty",
        pumas_library::models::HfDownloadDetails {
            repo_id: "example/empty".into(),
            download_options: vec![],
            total_size_bytes: None,
        },
    )?;
    let hf_download_details_request_probes: Vec<Value> = hf_download_details_requests()
        .into_iter()
        .map(|(params, _)| {
            let parsed = parse_command("get_hf_download_details", Some(&params));
            let normalized = match &parsed {
                Ok(RpcCommand::GetHfDownloadDetails { repo_id, quants }) => serde_json::json!({"repo_id":repo_id,"quants":quants}),
                _ => Value::Null,
            };
            serde_json::json!({"method":"get_hf_download_details","params":params,"accepted":parsed.is_ok(),"normalized":normalized})
        }).collect();
    let metadata = library_model_metadata_fixture();
    let notes_outcome = |success, notes: Option<&str>, error: Option<&str>| {
        UpdateModelNotesOutcome::new(
            "llm/Exact Model",
            pumas_library::models::UpdateModelNotesResponse {
                success,
                model_id: "llm/Exact Model".into(),
                notes: notes.map(str::to_owned),
                error: error.map(str::to_owned),
            },
        )
    };
    let update_model_notes_request_probes:Vec<Value> = update_model_notes_requests().into_iter().map(|(params,_)| {
        let parsed = parse_command("update_model_notes",Some(&params));
        let normalized = match &parsed {
            Ok(RpcCommand::UpdateModelNotes { model_id,notes }) => serde_json::json!({"model_id":model_id,"notes":notes}),
            _ => Value::Null,
        };
        serde_json::json!({"method":"update_model_notes","params":params,"accepted":parsed.is_ok(),"normalized":normalized})
    }).collect();
    let update_inference_settings_request_probes:Vec<Value> = update_inference_settings_requests().into_iter().map(|(params,_)| {
        let parsed = parse_command("update_inference_settings",Some(&params));
        let normalized = match &parsed {
            Ok(RpcCommand::UpdateInferenceSettings { model_id,settings }) => serde_json::json!({"model_id":model_id,"settings":settings}),
            _ => Value::Null,
        };
        serde_json::json!({"method":"update_inference_settings","params":params,"accepted":parsed.is_ok(),"normalized":normalized})
    }).collect();
    let mut metadata_gguf = library_model_metadata_fixture();
    metadata_gguf.embedded_metadata = Some(pumas_library::EmbeddedMetadataResponse {
        file_type: "gguf".into(),
        metadata: serde_json::json!({
            "general.name":"Exact GGUF",
            "custom":{"nested":[null,{"value":"λ"}]},
            "general.base_model.0.repo_url":{"not":"a URL"},
            "general.basename":"Exact base",
        }),
    });
    let metadata_empty = pumas_library::LibraryModelMetadataResponse {
        success: true,
        model_id: "llm/Exact Model".into(),
        stored_metadata: None,
        effective_metadata: None,
        embedded_metadata: None,
        primary_file: None,
        component_manifest: None,
    };
    let model_lookup_outcomes = [
        pumas_library::models::ModelLookupResolution::Found,
        pumas_library::models::ModelLookupResolution::Missing,
        pumas_library::models::ModelLookupResolution::Reclassified {
            replacement_model_id: "unknown/fixture/lookup".into(),
        },
    ]
    .into_iter()
    .map(|resolution| {
        serde_json::to_value(ModelLookupOutcome::from(
            pumas_library::models::ModelLookupReport {
                contract_version: 1,
                requested_model_id: "llm/fixture/lookup".into(),
                resolution,
            },
        ))
    })
    .collect::<Result<Vec<_>, _>>()?;
    let mut fixtures = serde_json::json!({
        "model_lookup_outcomes": model_lookup_outcomes,
        "library_model_metadata":LibraryModelMetadataOutcome::new("llm/Exact Model",metadata)?,
        "update_inference_settings_request_probes":update_inference_settings_request_probes,
        "update_model_notes_request_probes":update_model_notes_request_probes,
        "library_model_metadata_gguf":LibraryModelMetadataOutcome::new("llm/Exact Model",metadata_gguf)?,
        "library_model_metadata_empty":LibraryModelMetadataOutcome::new("llm/Exact Model",metadata_empty)?,
        "hf_download_details_request_probes":hf_download_details_request_probes,
        "inference_settings":InferenceSettingsOutcome::new("llm/Exact Model".into(), inference_settings_view(inference_settings_fixture(), false))?,
        "inference_settings_empty":InferenceSettingsOutcome::new("llm/empty".into(), inference_settings_view(vec![], false))?,
        "inference_settings_applied":InferenceSettingsOutcome::new("llm/Applied Model".into(), inference_settings_view(applied_inference_settings_fixture(), true))?,
        "hf_download_details_success":hf_details,
        "hf_download_details_empty":hf_empty,
        "hf_download_details_failure":HfDownloadDetailsOutcome::failed(&PumasError::Other("private upstream detail".into())),
        "models":models, "search":search, "recovery_request":recovery_request,
        "link_health_healthy":link_health_healthy, "link_health_degraded":link_health_degraded,
        "conversion_progress":conversion_progress, "conversion_missing":conversion_missing,
        "conversion_list":conversion_list,
        "conversion_started":ConversionStartedOutcome::new("fixture-conversion".into())?,
        "conversion_cancelled":[ConversionCancelledOutcome::new(false),ConversionCancelledOutcome::new(true)],
        "conversion_environment":[ConversionEnvironmentOutcome::new(false),ConversionEnvironmentOutcome::new(true)],
        "conversion_setup_success":SuccessOutcome::new(),
        "conversion_setup_started":setup_started,
        "conversion_setup_status":setup_status,
        "conversion_setup_idle":ConversionSetupStatusOutcome::new(None)?,
        "backend_setup_request_probes":backend_setup_request_probes,
        "conversion_quant_types":conversion_quant_types,
        "conversion_quant_types_nullable_backend":conversion_quant_types_nullable_backend,
        "conversion_backend_status":conversion_backend_status,
        "recovery_outcome":recovery_outcome,
        "recovery_busy_outcome":recovery_busy_outcome,
        "recovery_request_probes":recovery_request_probes,
        "catalog_text_probes":catalog_text_probes,
        "download_status":DownloadStatusOutcome::new(Some(progress.clone()))?,
        "download_push":download_push,
        "download_list":DownloadListOutcome::new(vec![progress])?,
        "download_started":DownloadStartedOutcome::started("fixture-download".into(),Some("example/model::Q4".into())),
        "download_mutation":DownloadMutationOutcome::completed(true),
    });
    fixtures["update_inference_settings"] =
        serde_json::to_value(UpdateInferenceSettingsOutcome::new("llm/Exact Model"))?;
    for (key, status) in [
        (
            "github_cache_status_populated",
            pumas_library::models::CacheStatus {
                has_cache: true,
                is_valid: true,
                is_fetching: false,
                age_seconds: Some(MAX_JS_SAFE_INTEGER),
                last_fetched: Some(" 2026-09-08T00:00:00Z λ ".into()),
                releases_count: Some(u32::MAX),
                refresh_error: None,
            },
        ),
        (
            "github_cache_status_empty",
            pumas_library::models::CacheStatus {
                has_cache: false,
                is_valid: false,
                is_fetching: false,
                age_seconds: None,
                last_fetched: None,
                releases_count: None,
                refresh_error: None,
            },
        ),
        (
            "github_cache_status_fetching",
            pumas_library::models::CacheStatus {
                has_cache: true,
                is_valid: false,
                is_fetching: true,
                age_seconds: Some(42),
                last_fetched: Some("2026-09-08T00:00:00Z".into()),
                releases_count: Some(3),
                refresh_error: None,
            },
        ),
        (
            "github_cache_status_refresh_failed",
            pumas_library::models::CacheStatus {
                has_cache: true,
                is_valid: false,
                is_fetching: false,
                age_seconds: Some(7200),
                last_fetched: Some("2026-09-08T00:00:00Z".into()),
                releases_count: Some(3),
                refresh_error: Some(" GitHub stopped sending the list λ ".into()),
            },
        ),
    ] {
        fixtures[key] = serde_json::to_value(GithubCacheStatusOutcome::snapshot(status)?)?;
    }
    fixtures["version_status"] =
        serde_json::to_value(VersionStatusOutcome::new(version_status_fixture())?)?;
    fixtures["torch_runtime_preview_ready"] =
        serde_json::to_value(TorchRuntimePreviewOutcome::Ready {
            preview: torch_runtime_preview_fixture(),
        })?;
    for (key, reason) in [
        (
            "torch_runtime_preview_unsupported",
            TorchRuntimePreviewRejectionReason::Unsupported,
        ),
        (
            "torch_runtime_preview_validation_failed",
            TorchRuntimePreviewRejectionReason::ValidationFailed,
        ),
        (
            "torch_runtime_preview_network_inconclusive",
            TorchRuntimePreviewRejectionReason::NetworkInconclusive,
        ),
        (
            "torch_runtime_preview_inconclusive",
            TorchRuntimePreviewRejectionReason::Inconclusive,
        ),
    ] {
        fixtures[key] = serde_json::to_value(TorchRuntimePreviewOutcome::Rejected {
            reason,
            message: Cow::Borrowed(reason.message()),
            host_driver: None,
        })?;
    }
    fixtures["torch_runtime_preview_host_driver"] =
        serde_json::to_value(torch_runtime_preview_host_driver_fixture())?;
    for (key, value) in update_stream_fixtures()?.as_object().into_iter().flatten() {
        fixtures[key] = value.clone();
    }
    for (key, value) in pull_snapshot_fixtures()?.as_object().into_iter().flatten() {
        fixtures[key] = value.clone();
    }
    for (key, value) in runtime_family::fixtures()?
        .as_object()
        .into_iter()
        .flatten()
    {
        fixtures[key] = value.clone();
    }
    for (key, value) in super::torch_runtime_fixtures()?
        .as_object()
        .into_iter()
        .flatten()
    {
        fixtures[key] = value.clone();
    }
    for (key, value) in super::runtime_install_fixtures()?
        .as_object()
        .into_iter()
        .flatten()
    {
        fixtures[key] = value.clone();
    }
    for (key, value) in super::runtime_provider_fixtures()?
        .as_object()
        .into_iter()
        .flatten()
    {
        fixtures[key] = value.clone();
    }
    for (key, value) in super::model_import_fixtures()?
        .as_object()
        .into_iter()
        .flatten()
    {
        fixtures[key] = value.clone();
    }
    for key in ["version_status_empty", "version_status_no_manager"] {
        fixtures[key] =
            serde_json::to_value(VersionStatusOutcome::new(RuntimeVersionStatus::default())?)?;
    }
    fixtures["version_info_installed"] =
        serde_json::to_value(VersionInfoOutcome::new(" vλ.1 ".into(), true))?;
    fixtures["cancel_installation_true"] =
        serde_json::to_value(CancelInstallationOutcome::new(true))?;
    fixtures["cancel_installation_false"] =
        serde_json::to_value(CancelInstallationOutcome::new(false))?;
    fixtures["remove_version_true"] = serde_json::to_value(RemoveVersionOutcome::new(true))?;
    fixtures["remove_version_false"] = serde_json::to_value(RemoveVersionOutcome::new(false))?;
    fixtures["switch_version_true"] = serde_json::to_value(SwitchVersionOutcome::new(true))?;
    fixtures["switch_version_false"] = serde_json::to_value(SwitchVersionOutcome::new(false))?;
    fixtures["set_default_version_true"] =
        serde_json::to_value(SetDefaultVersionOutcome::new(true))?;
    fixtures["set_default_version_false"] =
        serde_json::to_value(SetDefaultVersionOutcome::new(false))?;
    fixtures["set_default_version_request_probes"] = set_default_version_requests().into_iter().map(|(params, _)| {
        let parsed = parse_params::<SetDefaultVersionParams>(Some(&params));
        let normalized = match &parsed {
            Ok(value) => serde_json::json!({"app_id":value.app_id,"tag":value.tag}),
            Err(_) => Value::Null,
        };
        serde_json::json!({"method":"set_default_version","params":params,"accepted":parsed.is_ok(),"normalized":normalized})
    }).collect();
    for (key, status) in [
        (
            "check_version_dependencies_null",
            pumas_library::models::DependencyStatus::default(),
        ),
        (
            "check_version_dependencies_populated",
            pumas_library::models::DependencyStatus {
                installed: vec!["torch==2.0".into()],
                missing: vec!["numpy>=1".into()],
                requirements_file: Some("fixture/requirements.txt".into()),
            },
        ),
    ] {
        fixtures[key] = serde_json::to_value(CheckVersionDependenciesOutcome::new(status))?;
    }
    fixtures["check_version_dependencies_request_probes"] = install_version_requests().into_iter().map(|(params, _)| {
        let parsed = parse_params::<CheckVersionDependenciesParams>(Some(&params));
        let normalized = match &parsed {
            Ok(value) => serde_json::json!({"app_id":value.app_id,"tag":value.tag}),
            Err(_) => Value::Null,
        };
        serde_json::json!({"method":"check_version_dependencies","params":params,"accepted":parsed.is_ok(),"normalized":normalized})
    }).collect();
    fixtures["get_release_dependencies_request_probes"] = install_version_requests().into_iter().map(|(params, _)| {
        let parsed = parse_params::<GetReleaseDependenciesParams>(Some(&params));
        let normalized = match &parsed {
            Ok(value) => serde_json::json!({"app_id":value.app_id,"tag":value.tag}),
            Err(_) => Value::Null,
        };
        serde_json::json!({"method":"get_release_dependencies","params":params,"accepted":parsed.is_ok(),"normalized":normalized})
    }).collect();
    fixtures["install_version_dependencies_request_probes"] = install_version_requests().into_iter().map(|(params, _)| {
        let parsed = parse_params::<InstallVersionDependenciesParams>(Some(&params));
        let normalized = match &parsed {
            Ok(value) => serde_json::json!({"app_id":value.app_id,"tag":value.tag}),
            Err(_) => Value::Null,
        };
        serde_json::json!({"method":"install_version_dependencies","params":params,"accepted":parsed.is_ok(),"normalized":normalized})
    }).collect();
    fixtures["switch_version_request_probes"] = install_version_requests().into_iter().map(|(params, _)| {
        let parsed = parse_params::<SwitchVersionParams>(Some(&params));
        let normalized = match &parsed {
            Ok(value) => serde_json::json!({"app_id":value.app_id,"tag":value.tag}),
            Err(_) => Value::Null,
        };
        serde_json::json!({"method":"switch_version","params":params,"accepted":parsed.is_ok(),"normalized":normalized})
    }).collect();
    for (key, value) in runtime_launch_responses() {
        fixtures[key] = serde_json::to_value(RuntimeLaunchOutcome::from(value))?;
    }
    fixtures["runtime_launch_request_probes"] = runtime_launch_requests()
        .into_iter()
        .map(|(params, _)| {
            let accepted = parse_params::<RuntimeLaunchParams>(params.as_ref()).is_ok();
            serde_json::json!({"params":params,"accepted":accepted,"omitted":params.is_none()})
        })
        .collect();
    fixtures["runtime_running_true"] = serde_json::to_value(RuntimeRunningOutcome::new(true))?;
    fixtures["runtime_running_false"] = serde_json::to_value(RuntimeRunningOutcome::new(false))?;
    fixtures["runtime_stop_true"] = serde_json::to_value(RuntimeStopOutcome::new(true))?;
    fixtures["runtime_stop_false"] = serde_json::to_value(RuntimeStopOutcome::new(false))?;
    fixtures["runtime_stop_skipped"] = serde_json::to_value(RuntimeStopOutcome::from_report(
        pumas_library::process::RuntimeStopReport {
            stopped: vec![],
            skipped: vec![pumas_library::process::RuntimeStopSkip {
                pid: Some(4242),
                pid_file: "/fixture/torch-2.pid".into(),
                reason: "skipped: not owned by Pumas".into(),
            }],
        },
    ))?;
    fixtures["install_version_dependencies_true"] =
        serde_json::to_value(InstallVersionDependenciesOutcome::new(true))?;
    fixtures["install_version_dependencies_false"] =
        serde_json::to_value(InstallVersionDependenciesOutcome::new(false))?;
    fixtures["get_release_dependencies_empty"] =
        serde_json::to_value(GetReleaseDependenciesOutcome::new(vec![]))?;
    fixtures["get_release_dependencies_populated"] =
        serde_json::to_value(GetReleaseDependenciesOutcome::new(vec![
            " torch λ ".into(),
            "numpy".into(),
            "numpy".into(),
            "".into(),
        ]))?;
    fixtures["install_version_started"] =
        serde_json::to_value(InstallVersionOutcome::started("fixture-version"))?;
    fixtures["install_version_failed"] =
        serde_json::to_value(InstallVersionOutcome::failed(&PumasError::Config {
            message: "private diagnostic".into(),
        }))?;
    fixtures["install_version_no_manager"] = serde_json::to_value(
        InstallVersionOutcome::missing_manager("unregistered-runtime"),
    )?;
    fixtures["install_version_request_probes"] = install_version_requests().into_iter().map(|(params, _)| {
        let parsed = parse_params::<InstallVersionParams>(Some(&params));
        let normalized = match &parsed {
            Ok(value) => serde_json::json!({"app_id":value.app_id,"tag":value.tag}),
            Err(_) => Value::Null,
        };
        serde_json::json!({"method":"install_version","params":params,"accepted":parsed.is_ok(),"normalized":normalized})
    }).collect();
    fixtures["validate_installations_populated"] =
        serde_json::to_value(validate_installations_fixture())?;
    fixtures["installation_progress_populated"] = serde_json::to_value(
        InstallationProgressOutcome::new(Some(installation_progress_fixture()))?,
    )?;
    for key in [
        "installation_progress_null",
        "installation_progress_no_manager",
    ] {
        fixtures[key] = serde_json::to_value(InstallationProgressOutcome::new(None)?)?;
    }
    for (key, success) in [
        ("installation_progress_success", true),
        ("installation_progress_failure", false),
    ] {
        let mut progress = installation_progress_fixture();
        progress.completed_at = Some("done".into());
        progress.success = Some(success);
        progress.error = (!success).then(|| "failed".into());
        fixtures[key] = serde_json::to_value(InstallationProgressOutcome::new(Some(progress))?)?;
    }
    for key in [
        "validate_installations_empty",
        "validate_installations_no_manager",
    ] {
        fixtures[key] =
            serde_json::to_value(ValidateInstallationsOutcome::new(vec![], vec![], 0)?)?;
    }
    fixtures["version_info_uninstalled"] =
        serde_json::to_value(VersionInfoOutcome::new("v2".into(), false))?;
    fixtures["installed_versions"] = serde_json::to_value(InstalledVersionsOutcome::new(vec![
        " vλ.1 ".into(),
        "v2".into(),
        "v2".into(),
        String::new(),
    ]))?;
    fixtures["selected_version"] =
        serde_json::to_value(SelectedVersionOutcome::new(Some(" vλ.1 ".into())))?;
    fixtures["selected_version_empty"] = serde_json::to_value(SelectedVersionOutcome::new(None))?;
    fixtures["installed_versions_empty"] =
        serde_json::to_value(InstalledVersionsOutcome::new(vec![]))?;
    fixtures["github_cache_status_no_manager"] =
        serde_json::to_value(GithubCacheStatusOutcome::no_manager())?;
    fixtures["available_versions"] = serde_json::to_value(AvailableVersionsOutcome::available(
        available_versions_fixture(),
    )?)?;
    fixtures["available_versions_empty"] =
        serde_json::to_value(AvailableVersionsOutcome::available(vec![])?)?;
    fixtures["available_versions_cached"] =
        serde_json::to_value(AvailableVersionsOutcome::listing(
            available_versions_fixture(),
            Some(pumas_library::network::ReleaseRefreshFailure {
                reason: " GitHub stopped sending the list λ ".into(),
                cached_at: Some("2026-09-08T00:00:00Z".into()),
                rate_limited: false,
                retry_after_secs: None,
            }),
            false,
        )?)?;
    fixtures["available_versions_cached_rate_limited"] =
        serde_json::to_value(AvailableVersionsOutcome::listing(
            available_versions_fixture(),
            Some(pumas_library::network::ReleaseRefreshFailure {
                reason: "Rate limited by GitHub, retry after 60 seconds".into(),
                cached_at: Some("2026-09-08T00:00:00Z".into()),
                rate_limited: true,
                retry_after_secs: Some(60),
            }),
            false,
        )?)?;
    fixtures["available_versions_refreshing"] = serde_json::to_value(
        AvailableVersionsOutcome::listing(available_versions_fixture(), None, true)?,
    )?;
    fixtures["available_versions_rate_limited"] = serde_json::to_value(
        AvailableVersionsOutcome::rate_limited(Some(MAX_JS_SAFE_INTEGER))?,
    )?;
    fixtures["available_versions_rate_limited_unknown"] =
        serde_json::to_value(AvailableVersionsOutcome::rate_limited(None)?)?;
    fixtures["update_model_notes_text"] = serde_json::to_value(notes_outcome(
        true,
        Some("  # Exact λ\n\n**notes**  "),
        None,
    )?)?;
    fixtures["update_model_notes_clear"] = serde_json::to_value(notes_outcome(true, None, None)?)?;
    fixtures["set_model_category_decision"] = serde_json::to_value(ModelCategoryOutcome::new(
        "llm/qwen35/ggml-org--kev-4b-gguf",
        pumas_library::model_library::ModelType::Decision,
    ))?;
    fixtures["update_model_notes_missing"] = serde_json::to_value(notes_outcome(
        false,
        None,
        Some("Model not found: private model details"),
    )?)?;
    for (key, observation_state, catalog_state, pending_model_ids, last_error) in [
        (
            "router_sync_current",
            pumas_library::models::RouterObservationState::Current,
            pumas_library::models::RouterCatalogState::Current,
            vec![],
            None,
        ),
        (
            "router_sync_pending",
            pumas_library::models::RouterObservationState::Connecting,
            pumas_library::models::RouterCatalogState::Pending,
            vec!["synthetic/pending-model".to_string()],
            None,
        ),
        (
            "router_sync_unavailable",
            pumas_library::models::RouterObservationState::Unavailable,
            pumas_library::models::RouterCatalogState::Uncertain,
            vec![],
            Some("Synthetic observer unavailable".to_string()),
        ),
    ] {
        fixtures[key] = serde_json::to_value(RouterProfileSyncStatus {
            profile_id: pumas_library::models::RuntimeProfileId::parse("synthetic-router")
                .map_err(anyhow::Error::msg)?,
            generation: 7,
            observation_state,
            catalog_state,
            pending_model_ids,
            last_error,
        })?;
    }
    fixtures["s3_retry_ready"] = serde_json::to_value(S3TransferRetryState::Ready {
        operation_id: "c3f7d104-1234-4321-abcd-aaaaaaaaaaaa".into(),
        authentication_required: false,
    })?;
    fixtures["s3_retry_cold"] = serde_json::to_value(S3TransferRetryState::Unavailable {
        reason: S3TransferRetryReason::NoLiveCustody,
    })?;
    fixtures["router_profile_sync_statuses"] = serde_json::json!([
        fixtures["router_sync_current"],
        fixtures["router_sync_pending"],
        fixtures["router_sync_unavailable"],
    ]);
    for (key, value) in model_library::fixtures(root.path(), &runtime)? {
        fixtures[key] = value;
    }
    for (key, value) in super::library_volumes_fixtures()? {
        fixtures[key] = value;
    }
    Ok(fixtures)
}

pub(crate) fn desktop_contract_schema() -> Result<Value, serde_json::Error> {
    let mut schemas = Map::new();
    macro_rules! export {
        ($($ty:ty),+ $(,)?) => { $(
            schemas.insert(stringify!($ty).to_string(), schema::<$ty>()?);
        )+ };
    }
    export!(
        StartupFailureFrame,
        S3PersistedImportsWire,
        S3DiscardParams,
        S3LeftoversOutcome,
        S3DiscardOutcomeWire,
        S3TransferRetryParams,
        S3TransferRetryState,
        S3DiscoveryParams,
        S3AuthenticatedDiscoveryParams,
        S3DiscoveryOutcome,
        S3ImportParams,
        S3ReadMode,
        S3BundleImportParams,
        S3PinnedFileParams,
        S3ConditionalFileParams,
        S3SelectedFileParams,
        S3AuthenticatedBundleImportParams,
        S3BundleImportObservation,
        S3AuthenticatedImportParams,
        S3CredentialParams,
        S3ImportStatusParams,
        S3ImportCancelParams,
        S3ImportOutcome,
        S3ImportCancelOutcome,
        RouterProfileSyncStatus,
        ModelLibraryUpdateNotification,
        RuntimeProfileUpdateFeed,
        ServingStatusUpdateFeed,
        StatusTelemetryUpdateNotification,
        ModelDownloadUpdateOutcome,
        ModelsOutcome,
        FinishRetainedImportOutcome,
        ModelLookupParams,
        ModelLookupOutcome,
        CatalogSearchOutcome,
        HfDownloadDetailsOutcome,
        InferenceSettingsOutcome,
        UpdateInferenceSettingsOutcome,
        AvailableVersionsOutcome,
        GithubCacheStatusOutcome,
        InstalledVersionsOutcome,
        SelectedVersionOutcome,
        VersionStatusOutcome,
        VersionInfoOutcome,
        ValidateInstallationsOutcome,
        InstallationProgressOutcome,
        UpdateModelNotesOutcome,
        ModelCategoryOutcome,
        LibraryModelMetadataOutcome,
        GetHfDownloadDetailsParams,
        UpdateInferenceSettingsParams,
        UpdateModelNotesParams,
        SearchCatalogParams,
        DownloadListOutcome,
        DownloadStatusOutcome,
        DownloadStartedOutcome,
        DownloadMutationOutcome,
        DownloadLocationReport,
        DownloadResolutionRequest,
        PartialDownloadOutcome,
        ModelIndexRefreshOutcome,
        RecoverDownloadParams,
        DownloadIdParams,
        PublicError,
        LinkHealthOutcome,
        ConversionProgressResponse,
        ConversionListOutcome,
        ConversionStartedOutcome,
        ConversionCancelledOutcome,
        ConversionEnvironmentOutcome,
        ConversionSetupStartedOutcome,
        ConversionSetupStatusOutcome,
        StartConversionSetupParams,
        StartBackendSetupParams,
        GetBackendSetupParams,
        SupportedQuantTypesOutcome,
        BackendStatusOutcome,
        SuccessOutcome,
        CancelInstallationOutcome,
        RemoveVersionOutcome,
        VersionRepairOutcome,
        VersionRepairPlan,
        VersionRepairPackage,
        RepairVersionOutcome,
        RepairVersionStarted,
        RepairVersionFailed,
        SwitchVersionOutcome,
        SetDefaultVersionOutcome,
        SetDefaultVersionParams,
        InstallVersionParams,
        GetTorchReleaseOptionsParams,
        TorchReleaseOptionsOutcome,
        TorchReleaseOptionsStatus,
        TorchReleaseCombination,
        TorchGpuVendor,
        TorchReleaseDriverStatus,
        TorchDriverAvailability,
        TorchReleaseRecommendation,
        PreviewTorchRuntimeParams,
        TorchRuntimePreviewOutcome,
        TorchRuntimePreview,
        TorchRuntimePreviewArtifact,
        TorchRuntimePreviewQualification,
        TorchRuntimeEvidence,
        TorchRuntimePreviewRejectionReason,
        TorchRuntimeHostDriver,
        TorchRuntimeHostDriverState,
        TorchRuntimeAutomaticBuilds,
        GetTorchRuntimeProbeParams,
        TrialTorchRuntimeParams,
        TrialTorchRuntimeOutcome,
        TorchTrialStartupStatus,
        TorchTrialHealthStatus,
        TorchTrialCleanup,
        TorchRuntimeOptionsOutcome,
        RuntimeProvidersOutcome,
        RuntimeInstallsOutcome,
        RuntimeInstallFailure,
        DismissRuntimeInstallFailureParams,
        DismissRuntimeInstallFailureOutcome,
        ModelRunOptionsOutcome,
        ModelRunOptionsParams,
        ModelPartsOutcome,
        ModelPartsParams,
        SetModelComponentsParams,
        ModelComponentsOutcome,
        ClearedModelComponentsOutcome,
        TorchPythonChoice,
        TorchVerifiedRuntime,
        TorchVerifiedPackage,
        TorchAdapterRequirement,
        TorchInstalledRuntime,
        TorchRuntimeProbeOutcome,
        TorchProbeStatus,
        TorchProbeCoreStatus,
        TorchProbeAdapterStatus,
        TorchCapabilityProbe,
        FindTorchAlternativesParams,
        TorchAlternativesOutcome,
        TorchAlternativesStatus,
        TorchAlternativeMatch,
        StopRuntimeProfileGenerationParams,
        StopRuntimeProfileGenerationOutcome,
        InstallVersionOutcome,
        RuntimeLaunchParams,
        RuntimeLaunchOutcome,
        RuntimeStopOutcome,
        RuntimeRunningOutcome,
        SwitchVersionParams,
        InstallVersionDependenciesParams,
        InstallVersionDependenciesOutcome,
        GetReleaseDependenciesParams,
        GetReleaseDependenciesOutcome,
        CheckVersionDependenciesParams,
        CheckVersionDependenciesOutcome,
        // Mutating requests the desktop decodes before dispatch (ELE-03).
        EmptyParams,
        SetHfTokenParams,
        SetGitHubTokenParams,
        ModelIdParams,
        ImportModelParams,
        ImportBatchParams,
        // Pull snapshots whose push notifications are already decoded (FE-02).
        StatusTelemetrySnapshot,
        NetworkStatusResponse,
        LibraryStatusResponse,
        RuntimeProfilesSnapshotResponse,
        ServingStatusResponse,
        HfModelSearchOutcome,
        // Model import, Hugging Face auth and search, download start and
        // conversion (SF-01 family B1).
        ExternalDiffusersImportParams,
        ClassifyModelImportPathsParams,
        PlanModelImportParams,
        StartSourceImportParams,
        ReidentifyImportedModelsParams,
        ModelFileParams,
        BundleDirectoryParams,
        DetectShardedSetsParams,
        SearchHfModelsParams,
        SetHfCacheSettingsParams,
        HfCacheSettingsOutcome,
        SetCardMediaSettingsParams,
        CardMediaSettingsOutcome,
        DownloadModelFromHfParams,
        StartModelConversionParams,
        ConversionIdParams,
        ImportBatchOutcome,
        ModelImportResult,
        ImportPathClassificationsOutcome,
        ModelImportPlansOutcome,
        SourceImportStartedOutcome,
        ReidentificationOutcome,
        SourceLookupStatusOutcome,
        HfMetadataLookupOutcome,
        ShardedSetsOutcome,
        FileTypeValidationResponse,
        EmbeddedMetadataOutcome,
        HfAuthOutcome,
        GitHubTokenOutcome,
        // Model library and links (SF-01 family B2).
        GetRelatedModelsParams,
        RelatedModelsOutcome,
        SetModelCategoryParams,
        // Library volumes (ADR 0013).
        RegisterLibraryVolumeParams,
        LibraryVolumeIdParams,
        CheckLibraryVolumeParams,
        CheckLibraryVolumeOutcome,
        MoveModelToVolumeParams,
        CancelModelMoveParams,
        ForgetLibraryVolumeParams,
        ForgetLibraryVolumeOutcome,
        ChooseLibraryVolumeRecordsParams,
        ChooseLibraryVolumeRecordsOutcome,
        OpenFoundLibraryVolumeParams,
        DismissFoundLibraryVolumeParams,
        OpenFoundLibraryVolumeOutcome,
        DismissFoundLibraryVolumeOutcome,
        LibraryVolumesOutcome,
        RegisterLibraryVolumeOutcome,
        UnregisterLibraryVolumeOutcome,
        ModelMoveRequestOutcome,
        ResolvedModelPackageFacts,
        ModelPackageFactsSummaryResult,
        ModelPackageFactsSummarySnapshotParams,
        ModelPackageFactsSummarySnapshot,
        ModelLibraryUpdatesSinceParams,
        ResolvePumasModelRefParams,
        PumasModelRef,
        RefetchModelMetadataOutcome,
        ModelDocumentsResponse,
        ModelPreparedFilesResponse,
        RemoveModelPreparedFilesParams,
        RemovePreparedFilesResponse,
        BackfillModelCompanionFilesParams,
        BackfillLibraryCompanionFilesParams,
        CompanionBackfillReport,
        SharedStorageScanOutcome,
        MigrationDryRunOutcome,
        MigrationExecutionOutcome,
        MigrationReportsOutcome,
        DeleteModelMigrationReportParams,
        MigrationReportDeletedOutcome,
        PruneModelMigrationReportsParams,
        MigrationReportsPrunedOutcome,
        DeleteModelResponse,
        CleanBrokenLinksResponse,
        GetLinkHealthParams,
        VersionTagParams,
        RemoveOrphanedLinksOutcome,
        FilePathParams,
        FileLinkCountOutcome,
        FilePathsParams,
        FilesWritableOutcome,
        SetModelLinkExclusionParams,
        BaseResponse,
        AppIdParams,
        LinkExclusionsResponse,
        // System status, runtime profiles, serving, model operations,
        // generated artifacts, Ollama, plugins and runtime versions (SF-01).
        DiskSpaceResponse,
        LauncherVersionOutcome,
        CheckLauncherUpdatesParams,
        UpdateCheckResult,
        PluginsOutcome,
        UsageReportQuery,
        UsageReportOutcome,
        SetUsageSettingsParams,
        UsageSettingsOutcome,
        ClearUsageOutcome,
        BudgetInput,
        RemoveBudgetParams,
        BudgetsOutcome,
        AccessPolicyOutcome,
        SetAccessGrantParams,
        RemoveAccessGrantParams,
        AccessGrantOutcome,
        CheckAccessParams,
        CheckAccessOutcome,
        SetAccessSettingsParams,
        AccessSettingsOutcome,
        CreateEndpointKeyParams,
        EndpointKeyParams,
        EndpointKeyOutcome,
        // Network access to the model endpoint (ADR 0020).
        NetworkEndpointOutcome,
        SetNetworkEndpointParams,
        UseNetworkCertificateParams,
        // The request scheduler (ADR 0021).
        RequestSchedulerOutcome,
        SetRequestSchedulerParams,
        SetKeyMayBeInteractiveParams,
        SetKeyMayLoadParams,
        CancelWaitingRequestParams,
        ForgetModelRunParams,
        SetModelPinnedParams,
        EndModelLeaseParams,
        ConnectorsOutcome,
        ConnectorStatusParams,
        ConnectorStatusOutcome,
        ConnectorIdParams,
        InstallConnectorParams,
        ConnectorCloudModelsOutcome,
        ConnectorVersionsParams,
        ReadConnectorEnrollmentCodeParams,
        ConnectorEnrollmentCodeOutcome,
        ConnectorVersionsOutcome,
        ConnectorCommandOutcome,
        StartConnectorEnrollmentParams,
        AcceptConnectorNoticeParams,
        SetConnectorSharingParams,
        SetConnectorPolicyParams,
        ConnectorStatus,
        // Cloud providers (ADR 0018).
        RemoteProvidersOutcome,
        SetRemoteProviderParams,
        RemoteProviderIdParams,
        RemoteProviderOutcome,
        RemoteCatalogOutcome,
        OpenPathParams,
        OperationStatusOutcome,
        RuntimeAppParams,
        UpsertRuntimeProfileParams,
        DeleteRuntimeProfileParams,
        SetModelRuntimeRouteParams,
        ClearModelRuntimeRouteParams,
        RuntimeProfileMutationResponse,
        LaunchRuntimeProfileParams,
        LaunchResponse,
        StopRuntimeProfileParams,
        RuntimeProfileStopOutcome,
        ValidateModelServingConfigParams,
        ModelServeValidationResponse,
        ServeModelParams,
        ServeModelResponse,
        UnserveModelParams,
        UnserveModelResponse,
        RunModelOperationParams,
        ModelOperationReply,
        GetModelCapabilitiesParams,
        ModelCapabilitiesReply,
        GeneratedArtifactsReply,
        DeleteGeneratedArtifactParams,
        DeleteGeneratedArtifactReply,
        LocalOllamaRemovalOutcome,
        AcceptLocalOllamaProposalParams,
        RemoveLocalOllamaVersionsParams,
        LocalOllamaVersionsRemovedOutcome,
        GetAvailableVersionsParams,
        RuntimeVersionParams,
        CalculateReleaseSizeParams,
        ReleaseSize,
    );
    runtime_family::separate_request_definitions(&mut schemas);
    Ok(serde_json::json!({
        "format": "pumas-desktop-contract-1",
        "dialect": "http://json-schema.org/draft-07/schema#",
        "schemas": schemas,
    }))
}

/// Pull-snapshot payloads (FE-02) built from the producer types, with every
/// optional field populated so the decoders see the full wire.
fn pull_snapshot_fixtures() -> anyhow::Result<Value> {
    use pumas_library::models::{
        DownloadOption, FileGroup, HuggingFaceModel, ModelRuntimeRoute, ModelServeError,
        ModelServeErrorCode, RuntimeDeviceMode, RuntimeEndpointUrl, RuntimeLifecycleState,
        RuntimeProfileId, RuntimeProfileStatus, RuntimeProfilesSnapshot, RuntimeProviderId,
        ServedModelLoadState, ServedModelStatus, ServingEndpointMode, ServingEndpointStatus,
        ServingStatusSnapshot,
    };
    let endpoint =
        RuntimeEndpointUrl::parse("http://127.0.0.1:18080").map_err(anyhow::Error::msg)?;
    let profile = runtime_family::profile_fixture("llama-cpp-default")?;
    let mut llama = runtime_family::profile_fixture("llama-tuned")?;
    llama.device.device_id = Some("cuda:0".into());
    llama.device.gpu_layers = Some(-1);
    llama.device.tensor_split = Some(vec![0.5, 0.5]);
    llama.scheduler.max_concurrent_models = Some(2);
    llama.scheduler.keep_alive_seconds = Some(300);
    let runtime_profiles = RuntimeProfilesSnapshotResponse {
        success: true,
        error: None,
        snapshot: RuntimeProfilesSnapshot {
            default_profile_id: Some(profile.profile_id.clone()),
            routes: vec![ModelRuntimeRoute {
                provider: RuntimeProviderId::LlamaCpp,
                model_id: "llm/example/model".into(),
                profile_id: Some(profile.profile_id.clone()),
                auto_load: true,
                model_alias: Some("example".into()),
            }],
            statuses: vec![RuntimeProfileStatus {
                profile_id: profile.profile_id.clone(),
                state: RuntimeLifecycleState::Running,
                endpoint_url: Some(endpoint.clone()),
                pid: Some(4242),
                log_path: Some("/fixture/logs/llama-cpp.log".into()),
                last_error: Some("fixture error".into()),
                runtime_version: None,
            }],
            profiles: vec![profile.clone(), llama],
            ..RuntimeProfilesSnapshot::empty()
        },
    };
    let error = ModelServeError::non_critical(ModelServeErrorCode::InsufficientMemory, "fixture")
        .for_model("llm/example/model")
        .for_profile(profile.profile_id.clone())
        .for_provider(RuntimeProviderId::LlamaCpp);
    let serving = ServingStatusResponse {
        success: true,
        error: None,
        snapshot: ServingStatusSnapshot {
            endpoint: ServingEndpointStatus {
                endpoint_mode: ServingEndpointMode::PumasGateway,
                endpoint_url: Some(endpoint.clone()),
                model_count: 1,
                message: Some("fixture".into()),
            },
            served_models: vec![ServedModelStatus {
                model_id: "llm/example/model".into(),
                model_alias: Some("example".into()),
                provider: RuntimeProviderId::LlamaCpp,
                profile_id: profile.profile_id,
                load_state: ServedModelLoadState::Loaded,
                device_mode: RuntimeDeviceMode::Gpu,
                device_id: Some("cuda:0".into()),
                gpu_layers: Some(32),
                tensor_split: Some(vec![1.0]),
                context_size: Some(8192),
                keep_loaded: true,
                endpoint_url: Some(endpoint),
                memory_bytes: Some(1 << 30),
                loaded_at: Some("2026-11-05T00:00:00Z".into()),
                last_error: Some(error.clone()),
                tool_calls: None,
                reasoning: None,
            }],
            last_errors: vec![error],
            ..ServingStatusSnapshot::empty()
        },
        request_capacity: vec![pumas_library::models::ServedRequestCapacity {
            model_id: "llm/example/model".into(),
            profile_id: RuntimeProfileId::parse("llama-cpp-default").expect("fixture profile id"),
            model_alias: Some("example".into()),
            slots: Some(4),
            busy: Some(1),
            context_per_request: Some(8192),
            source: pumas_library::models::RequestCapacitySource::Runtime,
        }],
    };
    // A text GGUF: the chat engines run it, the 3D engine refuses its task.
    let search_engines = pumas_library::serving::engine_match::search_result_engines(
        "text-generation",
        &["gguf".to_string()],
        &pumas_library::providers::ProviderRegistry::from_behaviors([
            pumas_library::providers::ProviderBehavior::llama_cpp(),
            pumas_library::providers::ProviderBehavior::trellis_cpp(),
        ]),
    );
    let model = HuggingFaceModel {
        repo_id: "example/model".into(),
        name: "model".into(),
        developer: "example".into(),
        kind: "text-generation".into(),
        formats: vec!["gguf".into()],
        quants: vec!["Q4_K_M".into()],
        download_options: vec![DownloadOption {
            quant: "Q4_K_M".into(),
            size_bytes: Some(4_000_000_000),
            file_group: Some(FileGroup {
                filenames: vec!["model-Q4_K_M.gguf".into()],
                shard_count: 1,
                label: "model-Q4_K_M.gguf".into(),
            }),
            companion_size_bytes: None,
            library_model_ids: Some(vec!["llm/example/model-q4_k_m".into()]),
        }],
        url: "https://huggingface.co/example/model".into(),
        release_date: Some("2026-01-01T00:00:00Z".into()),
        model_card: Some(
            [(
                "pumas_discovery".to_string(),
                serde_json::json!({"source": "fixture", "nested": [1, {"a": null}]}),
            )]
            .into_iter()
            .collect(),
        ),
        license: Some("apache-2.0".into()),
        downloads: Some(3),
        total_size_bytes: Some(4_000_000_000),
        quant_sizes: Some(
            [("Q4_K_M".to_string(), 4_000_000_000)]
                .into_iter()
                .collect(),
        ),
        compatible_engines: vec!["llama-cpp".into()],
        runtime_providers: search_engines.1,
        serving_task: Some(search_engines.0),
        observed_at: Some("2026-11-05T00:00:00Z".into()),
        cached: true,
        seen_with: Some(pumas_library::model_library::HfSeenWith::Token),
    };
    Ok(serde_json::json!({
        "runtime_profiles_snapshot": serde_json::to_value(runtime_profiles)?,
        "serving_status": serde_json::to_value(serving)?,
        "hf_model_search": serde_json::to_value(HfModelSearchOutcome::answered(
            pumas_library::model_library::HfSearchAnswer {
                models: vec![model],
                answered_from: pumas_library::model_library::HfAnswerSource::CachedSearch,
                observed_at: Some("2026-11-05T00:00:00Z".into()),
                notice: Some(pumas_library::model_library::HfSearchNotice {
                    code: pumas_library::model_library::HfSearchNoticeCode::RateLimited,
                    message: "Hugging Face is limiting requests for now.".into(),
                    retry_after_secs: Some(60),
                }),
                superseded: false,
            },
            true,
        ))?,
        "hf_model_search_failed": serde_json::to_value(HfModelSearchOutcome::failed(
            &PumasError::Config { message: "private diagnostic".into() },
        ))?,
    }))
}

/// Update-stream payloads built from the producer types and serialized by
/// their production serde, without opening a library.
fn update_stream_fixtures() -> anyhow::Result<Value> {
    use pumas_library::models::{
        AppResourceUsage, AppResources, CpuResources, DiskResources, GpuResources,
        LibraryStatusResponse, ModelFactFamily, ModelLibraryChangeKind, ModelLibraryRefreshScope,
        ModelLibraryUpdateEvent, NetworkStatusResponse, RamResources, RuntimeProfileEvent,
        RuntimeProfileEventKind, RuntimeProfileId, RuntimeProviderId, ServingStatusEvent,
        ServingStatusEventKind, StatusResponse, StatusTelemetrySnapshot, SystemResources,
    };
    let profile_id = RuntimeProfileId::parse("llama-default").map_err(anyhow::Error::msg)?;
    let model_library = ModelLibraryUpdateNotification {
        cursor: "model-library-updates:2".into(),
        events: vec![ModelLibraryUpdateEvent {
            cursor: "model-library-updates:2".into(),
            model_id: "llm/example/model".into(),
            change_kind: ModelLibraryChangeKind::MetadataModified,
            fact_family: ModelFactFamily::Metadata,
            refresh_scope: ModelLibraryRefreshScope::SummaryAndDetail,
            selected_artifact_id: Some("example/model::Q4".into()),
            producer_revision: None,
        }],
        stale_cursor: false,
        snapshot_required: false,
    };
    let model_library_resync = ModelLibraryUpdateNotification {
        cursor: "model-library-updates:9".into(),
        events: Vec::new(),
        stale_cursor: true,
        snapshot_required: true,
    };
    let runtime_profile = RuntimeProfileUpdateFeed {
        cursor: "runtime-profiles:3".into(),
        events: vec![RuntimeProfileEvent {
            cursor: "runtime-profiles:3".into(),
            event_kind: RuntimeProfileEventKind::StatusChanged,
            profile_id: Some(profile_id.clone()),
            provider: Some(RuntimeProviderId::LlamaCpp),
            model_id: None,
            producer_revision: None,
        }],
        stale_cursor: false,
        snapshot_required: false,
    };
    let serving_status = ServingStatusUpdateFeed {
        cursor: "serving:4".into(),
        events: vec![ServingStatusEvent {
            cursor: "serving:4".into(),
            event_kind: ServingStatusEventKind::LoadFailed,
            model_id: Some("llm/example/model".into()),
            profile_id: Some(profile_id),
            provider: Some(RuntimeProviderId::LlamaCpp),
        }],
        stale_cursor: false,
        snapshot_required: false,
    };
    let telemetry = StatusTelemetryUpdateNotification {
        cursor: "status-telemetry:5".into(),
        snapshot: StatusTelemetrySnapshot {
            cursor: "status-telemetry:5".into(),
            revision: 5,
            sampled_at: "2026-10-01T12:00:00+00:00".into(),
            source_state: "ready".into(),
            status: StatusResponse {
                success: true,
                error: None,
                version: "0.8.0".into(),
                message: "Ready".into(),
                ollama_running: false,
                torch_running: true,
                last_launch_error: None,
                last_launch_log: None,
                app_resources: Some(AppResources {
                    ollama: Some(AppResourceUsage {
                        gpu_memory: Some(1024),
                        ram_memory: Some(2048),
                    }),
                }),
                notices: vec![
                    "Downloads are unavailable: saved download state is unreadable".into(),
                ],
            },
            resources: SystemResources {
                cpu: CpuResources {
                    usage: 12.5,
                    temp: Some(55.0),
                },
                gpu: GpuResources {
                    usage: 40.0,
                    memory: 4096,
                    memory_total: 16384,
                    temp: None,
                },
                ram: RamResources {
                    usage: 33.0,
                    total: 65536,
                },
                disk: DiskResources {
                    usage: 70.0,
                    total: 1_000_000,
                    free: 300_000,
                },
            },
            network: NetworkStatusResponse {
                success: true,
                error: None,
                total_requests: 3,
                successful_requests: 2,
                failed_requests: 1,
                circuit_breaker_rejections: 0,
                retries: 1,
                success_rate: 66.7,
                circuit_states: [("huggingface.co".to_string(), "closed".to_string())].into(),
                is_offline: false,
            },
            library: LibraryStatusResponse {
                success: true,
                error: None,
                indexing: false,
                deep_scan_in_progress: false,
                model_count: 12,
                pending_lookups: Some(0),
                deep_scan_progress: None,
            },
            model_library_loaded: true,
        },
        stale_cursor: false,
        snapshot_required: false,
    };
    Ok(serde_json::json!({
        "model_library_update": model_library,
        "model_library_update_resync": model_library_resync,
        "runtime_profile_update": runtime_profile,
        "serving_status_update": serving_status,
        "status_telemetry_update": telemetry,
    }))
}

fn schema<T: JsonSchema>() -> Result<Value, serde_json::Error> {
    let settings = SchemaSettings::draft07();
    let settings = if T::schema_name().ends_with("Params") {
        settings.for_deserialize()
    } else {
        settings.for_serialize()
    };
    let mut schema = serde_json::to_value(settings.into_generator().into_root_schema_for::<T>())?;
    if matches!(
        T::schema_name().as_ref(),
        "InferenceSettingsOutcome"
            | "LibraryModelMetadataOutcome"
            | "LibraryModelMetadataResponse"
            | "UpdateInferenceSettingsParams"
            | "EmbeddedMetadataOutcome"
    ) || model_library::uses_desktop_json_value(&T::schema_name())
        || runtime_family::uses_desktop_json_value(&T::schema_name())
    {
        schema["definitions"]["DesktopJsonValue"] = serde_json::json!({
            "anyOf":[
                {"type":"null"}, {"type":"boolean"}, {"type":"string"},
                {"type":"number","minimum":-(MAX_JS_SAFE_INTEGER as i64),"maximum":MAX_JS_SAFE_INTEGER},
                {"type":"array","items":{"$ref":"#/definitions/DesktopJsonValue"}},
                {"type":"object","additionalProperties":{"$ref":"#/definitions/DesktopJsonValue"}},
            ]
        });
    }
    refine_named(&T::schema_name(), &mut schema);
    if let Some(definitions) = schema.get_mut("definitions").and_then(Value::as_object_mut) {
        for (name, definition) in definitions {
            refine_named(name, definition);
        }
    }
    // Desktop DTOs ship with their consumers and are closed. The startup frame
    // is read from a backend that may come from another build, so its readers
    // must ignore fields they do not know.
    if T::schema_name() == "StartupFailureFrame" {
        schema["additionalProperties"] = true.into();
    }
    constrain_representation(&mut schema);
    Ok(schema)
}

fn sdk_size_pattern() -> String {
    let max = "9223372036854775807";
    let mut alternatives = vec!["0".to_owned(), "[1-9][0-9]{0,17}".to_owned()];
    for (i, digit) in max.bytes().enumerate() {
        let minimum = if i == 0 { b'1' } else { b'0' };
        if digit > minimum {
            let mut term = format!("{}[{}-{}]", &max[..i], minimum as char, (digit - 1) as char);
            let remaining = max.len() - i - 1;
            if remaining > 0 {
                term.push_str(&format!("[0-9]{{{remaining}}}"));
            }
            alternatives.push(term);
        }
    }
    alternatives.push(max.into());
    format!(r"^(?:{})(?![\s\S])", alternatives.join("|"))
}

// These named wire refinements project existing constructor invariants, not
// authorization. The generator owns their executable TypeScript projection.
fn refine_named(name: &str, schema: &mut Value) {
    model_library::refine(name, schema);
    runtime_family::refine(name, schema);
    if name == "S3ImportParams" {
        let definitions = schema.get("definitions").cloned();
        let mut versioned = schema.clone();
        let object = versioned.as_object_mut().expect("S3 request schema");
        for key in ["$schema", "title", "definitions"] {
            object.remove(key);
        }
        object["properties"]["filename"]["pumasPortablePath"] = true.into();
        object["properties"]["filename"]["pumasUtf8Max"] = 1024.into();
        object["properties"]["read_mode"] =
            serde_json::json!({"type":"string","const":"version_id"});
        object["properties"]["version_id"]
            .as_object_mut()
            .unwrap()
            .remove("default");
        object["required"]
            .as_array_mut()
            .unwrap()
            .push("version_id".into());
        let mut conditional = versioned.clone();
        conditional["properties"]
            .as_object_mut()
            .unwrap()
            .remove("version_id");
        conditional["properties"]["read_mode"] =
            serde_json::json!({"type":"string","const":"conditional"});
        let required = conditional["required"].as_array_mut().unwrap();
        required.retain(|field| field != "version_id");
        required.push("read_mode".into());
        *schema = serde_json::json!({"oneOf":[versioned,conditional]});
        if let Some(definitions) = definitions {
            schema["definitions"] = definitions;
        }
        return;
    }
    if name == "S3BundleImportParams" {
        let definitions = schema.get("definitions").cloned();
        let mut versioned = schema.clone();
        let object = versioned.as_object_mut().expect("S3 bundle schema");
        for key in ["$schema", "title", "definitions"] {
            object.remove(key);
        }
        let existing = serde_json::to_value(schemars::schema_for!(S3ImportParams))
            .expect("schema serialization");
        for field in [
            "operation_id",
            "endpoint",
            "region",
            "bucket",
            "family",
            "official_name",
        ] {
            object["properties"][field] = existing["properties"][field].clone();
        }
        object["properties"]["primary_logical_path"] = existing["properties"]["filename"].clone();
        object["properties"]["primary_logical_path"]["pumasPortablePath"] = true.into();
        object["properties"]["primary_logical_path"]["pumasUtf8Max"] = 1024.into();
        object["properties"]["read_mode"] =
            serde_json::json!({"type":"string","const":"version_id"});
        object["properties"]["files"]["items"] =
            serde_json::json!({"$ref":"#/definitions/S3PinnedFileParams"});
        let mut conditional = versioned.clone();
        conditional["properties"]["read_mode"] =
            serde_json::json!({"type":"string","const":"conditional"});
        conditional["properties"]["files"]["items"] =
            serde_json::json!({"$ref":"#/definitions/S3ConditionalFileParams"});
        conditional["required"]
            .as_array_mut()
            .unwrap()
            .push("read_mode".into());
        *schema = serde_json::json!({"oneOf":[versioned,conditional]});
        if let Some(definitions) = definitions {
            schema["definitions"] = definitions;
        }
        return;
    }
    if name == "RouterProfileSyncStatus" {
        let definitions = schema.get("definitions").cloned();
        let mut available = schema.clone();
        let object = available
            .as_object_mut()
            .expect("router sync object schema");
        object.remove("$schema");
        object.remove("title");
        object.remove("definitions");
        available["properties"]["catalog_state"] =
            serde_json::json!({"type":"string","enum":["current","pending"]});
        let mut uncertain = available.clone();
        uncertain["properties"]["catalog_state"] =
            serde_json::json!({"type":"string","enum":["uncertain"]});
        uncertain["properties"]["observation_state"] =
            serde_json::json!({"type":"string","enum":["unavailable"]});
        *schema = serde_json::json!({"oneOf":[available, uncertain]});
        if let Some(definitions) = definitions {
            schema["definitions"] = definitions;
        }
        return;
    }

    if matches!(
        name,
        "SetDefaultVersionParams"
            | "InstallVersionParams"
            | "CheckVersionDependenciesParams"
            | "GetReleaseDependenciesParams"
            | "InstallVersionDependenciesParams"
            | "SwitchVersionParams"
    ) {
        let mut canonical = schema.clone();
        let object = canonical.as_object_mut().expect("request object schema");
        object.remove("$schema");
        object.remove("title");
        let mut alias = canonical.clone();
        let property = alias["properties"]
            .as_object_mut()
            .unwrap()
            .remove("app_id")
            .unwrap();
        alias["properties"]["appId"] = property;
        for required in alias["required"].as_array_mut().unwrap() {
            if required == "app_id" {
                *required = "appId".into();
            }
        }
        if name == "InstallVersionParams" {
            let mut variants = Vec::with_capacity(4);
            for app_variant in [canonical, alias] {
                let mut preview_alias = app_variant.clone();
                let property = preview_alias["properties"]
                    .as_object_mut()
                    .expect("request properties")
                    .remove("preview_id")
                    .expect("optional preview ID property");
                preview_alias["properties"]["previewId"] = property;
                variants.push(app_variant);
                variants.push(preview_alias);
            }
            *schema = serde_json::json!({"anyOf":variants});
        } else {
            *schema = serde_json::json!({"anyOf":[canonical, alias]});
        }
        return;
    }
    if matches!(
        name,
        "TrialTorchRuntimeParams" | "StopRuntimeProfileGenerationParams"
    ) {
        let (canonical_key, alias_key) = ("profile_id", "profileId");
        let mut canonical = schema.clone();
        let object = canonical.as_object_mut().expect("request object schema");
        object.remove("$schema");
        object.remove("title");
        let mut alias = canonical.clone();
        let property = alias["properties"]
            .as_object_mut()
            .unwrap()
            .remove(canonical_key)
            .unwrap();
        alias["properties"][alias_key] = property;
        for required in alias["required"].as_array_mut().unwrap() {
            if required == canonical_key {
                *required = alias_key.into();
            }
        }
        *schema = serde_json::json!({"anyOf":[canonical, alias]});
        return;
    }
    if matches!(
        name,
        "UpdateInferenceSettingsParams" | "UpdateModelNotesParams"
    ) {
        let (canonical_field, field_aliases): (&str, &[&str]) = if name == "UpdateModelNotesParams"
        {
            ("notes", &["notes", "model_notes"])
        } else {
            (
                "settings",
                &["settings", "inference_settings", "inferenceSettings"],
            )
        };
        let mut canonical = schema.clone();
        let object = canonical.as_object_mut().expect("request object schema");
        let definitions = object.remove("definitions");
        object.remove("$schema");
        object.remove("title");
        let mut variants = Vec::new();
        for model_key in ["model_id", "modelId"] {
            for field_key in field_aliases {
                let mut branch = canonical.clone();
                for (from, to) in [("model_id", model_key), (canonical_field, *field_key)] {
                    let properties = branch["properties"]
                        .as_object_mut()
                        .expect("request properties");
                    let property = properties.remove(from).expect("canonical request field");
                    properties.insert(to.into(), property);
                    for required in branch["required"]
                        .as_array_mut()
                        .expect("required request fields")
                    {
                        if required == from {
                            *required = to.into();
                        }
                    }
                }
                variants.push(branch);
            }
        }
        *schema = serde_json::json!({"anyOf":variants});
        if let Some(definitions) = definitions {
            schema["definitions"] = definitions;
        }
        return;
    }
    if name == "GetHfDownloadDetailsParams" {
        // Serde accepts either spelling but rejects duplicate aliases. Both
        // closed branches project that existing parser policy without a keyword.
        let mut canonical = schema.clone();
        if let Some(object) = canonical.as_object_mut() {
            object.remove("$schema");
            object.remove("title");
        }
        let mut alias = canonical.clone();
        if let Some(properties) = alias.get_mut("properties").and_then(Value::as_object_mut) {
            if let Some(repo) = properties.remove("repo_id") {
                properties.insert("repoId".into(), repo);
            }
        }
        if let Some(required) = alias.get_mut("required").and_then(Value::as_array_mut) {
            for field in required {
                if field == "repo_id" {
                    *field = "repoId".into();
                }
            }
        }
        *schema = serde_json::json!({"anyOf":[canonical,alias]});
        return;
    }
    let Some(object) = schema.as_object_mut() else {
        return;
    };
    if name == "GithubCacheStatusSnapshot" {
        object.insert(
            "required".into(),
            serde_json::json!([
                "has_cache",
                "is_valid",
                "is_fetching",
                "age_seconds",
                "last_fetched",
                "releases_count",
                "refresh_error"
            ]),
        );
    }
    if name == "GithubCacheStatusNoManager" {
        for field in ["has_cache", "is_valid", "is_fetching"] {
            object["properties"][field]["const"] = false.into();
        }
    }
    if name == "VersionReleaseInfo" {
        object.insert(
            "required".into(),
            serde_json::json!([
                "tagName",
                "name",
                "publishedAt",
                "prerelease",
                "body",
                "htmlUrl",
                "assets",
                "totalSize",
                "archiveSize",
                "dependenciesSize",
                "installing",
                "unavailableReason",
                "installAvailability",
                "offer",
                "latestStable",
                "newerThanInstalled"
            ]),
        );
    }
    if name == "RuntimeVersionStatus" {
        object.insert(
            "required".into(),
            serde_json::json!([
                "installedCount",
                "activeVersion",
                "defaultVersion",
                "versions"
            ]),
        );
    }
    if name == "AvailableVersionsRateLimited" {
        object.insert(
            "required".into(),
            serde_json::json!(["success", "error", "rate_limited", "retry_after_secs"]),
        );
        object["properties"]["rate_limited"]["const"] = true.into();
    }
    if name == "InferenceSettingInput" {
        object.insert(
            "required".into(),
            serde_json::json!(["key", "label", "param_type", "default"]),
        );
        object["properties"]["default"] =
            serde_json::json!({"$ref":"#/definitions/DesktopJsonValue"});
    }
    if name == "InferenceConstraintsInput" {
        object["properties"]["allowed_values"] = serde_json::json!({"anyOf":[
            {"type":"null"},{"type":"array","items":{"$ref":"#/definitions/DesktopJsonValue"}},
        ]});
    }
    if name == "InferenceParamSchema" {
        object.insert(
            "required".into(),
            serde_json::json!([
                "key",
                "label",
                "param_type",
                "default",
                "description",
                "constraints"
            ]),
        );
        if let Some(properties) = object.get_mut("properties").and_then(Value::as_object_mut) {
            properties.insert(
                "default".into(),
                serde_json::json!({"$ref":"#/definitions/DesktopJsonValue"}),
            );
        }
    }
    if name == "ParamConstraints" {
        object.insert(
            "required".into(),
            serde_json::json!(["min", "max", "allowed_values"]),
        );
        if let Some(properties) = object.get_mut("properties").and_then(Value::as_object_mut) {
            properties.insert("allowed_values".into(), serde_json::json!({"anyOf":[
                {"type":"null"}, {"type":"array","items":{"$ref":"#/definitions/DesktopJsonValue"}},
            ]}));
        }
    }
    if name == "HfDownloadDetails" {
        object.insert(
            "required".into(),
            serde_json::json!(["repoId", "downloadOptions", "totalSizeBytes"]),
        );
    }
    if matches!(
        name,
        "LibraryModelMetadataOutcome" | "LibraryModelMetadataResponse"
    ) {
        object.insert(
            "required".into(),
            serde_json::json!(["success", "model_id"]),
        );
        if let Some(properties) = object.get_mut("properties").and_then(Value::as_object_mut) {
            for field in ["stored_metadata", "effective_metadata"] {
                properties.insert(field.into(),serde_json::json!({"type":"object","additionalProperties":{"$ref":"#/definitions/DesktopJsonValue"}}));
            }
            properties.insert(
                "embedded_metadata".into(),
                serde_json::json!({"$ref":"#/definitions/EmbeddedMetadataResponse"}),
            );
            properties.insert("primary_file".into(), serde_json::json!({"type":"string"}));
            properties.insert("component_manifest".into(),serde_json::json!({"type":"array","items":{"$ref":"#/definitions/BundleComponentManifestEntry"}}));
        }
    }
    if name == "EmbeddedMetadataRead" {
        // Metadata as stored in the file: any JSON value.
        object["properties"]["metadata"] =
            serde_json::json!({"$ref":"#/definitions/DesktopJsonValue"});
    }
    if name == "EmbeddedMetadataResponse" {
        object.insert(
            "required".into(),
            serde_json::json!(["file_type", "metadata"]),
        );
        if let Some(properties) = object.get_mut("properties").and_then(Value::as_object_mut) {
            properties.insert("metadata".into(),serde_json::json!({"type":"object","additionalProperties":{"$ref":"#/definitions/DesktopJsonValue"}}));
        }
    }
    if name == "BundleComponentManifestEntry" {
        object.insert(
            "required".into(),
            serde_json::json!([
                "name",
                "relative_path",
                "source_library",
                "class_name",
                "state"
            ]),
        );
    }
    if name == "DownloadOption" {
        object.insert("required".into(), serde_json::json!(["quant", "sizeBytes"]));
        // Serde omits None; the producer never emits a null fileGroup.
        if let Some(properties) = object.get_mut("properties").and_then(Value::as_object_mut) {
            properties.insert(
                "fileGroup".into(),
                serde_json::json!({"$ref":"#/definitions/FileGroup"}),
            );
        }
    }
    if name == "ModelCategoryOutcome" {
        // The recorded category: a choosable one, or `unknown` when clearing a
        // choice re-detects nothing.
        let mut categories: Vec<&str> = crate::contract::CHOOSABLE_MODEL_CATEGORIES
            .iter()
            .map(|category| category.as_str())
            .collect();
        categories.push("unknown");
        object["properties"]["category"]["enum"] = serde_json::json!(categories);
        object["properties"]["model_id"]["minLength"] = 1.into();
    }
    if name == "UpdateModelNotesSuccess" {
        object.insert(
            "required".into(),
            serde_json::json!(["success", "model_id"]),
        );
        object["properties"]["notes"] = serde_json::json!({"type":"string"});
    }
    match name {
        "LinkHealthOutcome" | "LinkHealthResponse" => {
            object.insert("pumasLinkHealth".into(), true.into());
        }
        "CatalogModel" => {
            object.insert("pumasCatalogRow".into(), true.into());
        }
        "PartialDownloadOutcome" => {
            object.insert("pumasPartialOutcome".into(), true.into());
        }
        "CatalogSearchOutcome" => {
            object.insert("pumasCatalogSearch".into(), true.into());
        }
        "DownloadMutationOutcome" => {
            object.insert("pumasMutation".into(), true.into());
        }
        "DownloadStartedSuccess" => {
            object.insert("pumasStarted".into(), true.into());
        }
        "ConversionSetupSnapshotOutcome" => {
            object.insert("pumasConversionSetup".into(), true.into());
        }
        "TorchRuntimeOptionsOutcome" => {
            object.insert("pumasTorchDefaultAdapter".into(), true.into());
        }
        _ => {}
    }
    if let Some(properties) = object.get_mut("properties").and_then(Value::as_object_mut) {
        match name {
            "ConversionProgressResponse"
            | "ConversionListOutcome"
            | "ConversionStartedOutcome"
            | "ConversionCancelledOutcome"
            | "ConversionEnvironmentOutcome"
            | "ConversionSetupStartedOutcome"
            | "ConversionSetupStatusOutcome"
            | "SupportedQuantTypesOutcome"
            | "BackendStatusOutcome"
            | "SuccessOutcome" => {
                properties["success"]["const"] = true.into();
                if name == "ConversionStartedOutcome" {
                    properties["conversion_id"]["pumasUtf8Max"] = MAX_IDENTIFIER_BYTES.into();
                    properties["conversion_id"]["pattern"] = r"[^\t\n\v\f\r \u0085\u00A0\u1680\u2000-\u200A\u2028\u2029\u202F\u205F\u3000]".into();
                }
            }
            "QuantOption" => {
                properties["bitsPerWeight"]["minimum"] = 0.into();
            }
            "TorchAlternativesOutcome" => {
                properties["incomplete"]["const"] = true.into();
                properties["dependenciesNotChecked"]["const"] = true.into();
            }
            "ConversionSetupSnapshotOutcome" => {
                properties["operationId"]["pattern"] =
                    r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$".into();
                properties["operationId"]["minLength"] = 36.into();
                properties["operationId"]["maxLength"] = 36.into();
                // A failed setup carries its public reason (see public_text).
                properties["error"]["maxLength"] =
                    crate::public_text::MAX_PUBLIC_REASON_CHARS.into();
            }
            "StartConversionSetupParams" | "StartBackendSetupParams" => {
                properties["expected_previous_operation_id"]["pattern"] =
                    r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$".into();
                properties["expected_previous_operation_id"]["minLength"] = 36.into();
                properties["expected_previous_operation_id"]["maxLength"] = 36.into();
            }
            "ConversionProgressOutcome" => {
                properties["progress"]["minimum"] = 0.into();
                properties["progress"]["maximum"] = 1.into();
                // A failed conversion carries its public reason (see public_text).
                properties["error"]["maxLength"] =
                    crate::public_text::MAX_PUBLIC_REASON_CHARS.into();
            }
            "LinkHealthOutcome" | "LinkHealthResponse" => {
                properties["success"]["const"] = true.into();
                properties["error"]["type"] = "null".into();
                properties["status"]["enum"] = serde_json::json!(["healthy", "degraded"]);
                for field in ["total_links", "healthy_links"] {
                    properties[field]["minimum"] = 0.into();
                    properties[field]["maximum"] = MAX_JS_SAFE_INTEGER.into();
                }
            }
            "ModelsOutcome" => {
                properties["models"]["pumasCatalogMap"] = true.into();
            }
            "ModelLookupOutcome" => {
                properties["contract_version"]["const"] = 1.into();
                properties["requested_model_id"]["pattern"] = MODEL_LOOKUP_ID_PATTERN.into();
                properties["requested_model_id"]["pumasUtf8Max"] = MAX_IDENTIFIER_BYTES.into();
            }
            "ModelLookupParams" => {
                properties["model_id"]["minLength"] = 1.into();
                properties["model_id"]["pumasUtf8Max"] = MAX_IDENTIFIER_BYTES.into();
                properties["model_id"]["pattern"] = MODEL_LOOKUP_ID_PATTERN.into();
            }

            "S3DiscoveryParams" => {
                properties["read_mode"] = serde_json::json!({"type":"string","const":"version_id"});
            }
            "S3PinnedFileParams" => {
                let existing = serde_json::to_value(schemars::schema_for!(S3ImportParams))
                    .expect("schema serialization");
                for field in ["key", "version_id", "sha256"] {
                    properties[field] = existing["properties"][field].clone();
                }
                properties["version_id"]
                    .as_object_mut()
                    .unwrap()
                    .remove("default");
                properties["logical_path"]["minLength"] = 1.into();
                properties["logical_path"]["pumasUtf8Max"] = 1024.into();
                properties["logical_path"]["pumasPortablePath"] = true.into();
            }
            "S3ConditionalFileParams" => {
                let existing = serde_json::to_value(schemars::schema_for!(S3ImportParams))
                    .expect("schema serialization");
                for field in ["key", "sha256"] {
                    properties[field] = existing["properties"][field].clone();
                }
                properties["logical_path"]["minLength"] = 1.into();
                properties["logical_path"]["pumasUtf8Max"] = 1024.into();
                properties["logical_path"]["pumasPortablePath"] = true.into();
                properties["expected_etag"]["pattern"] =
                    r#"^"[^\u0000-\u0020"\u007F]*"(?![\s\S])"#.into();
                properties["expected_etag"]["minLength"] = 2.into();
                properties["expected_etag"]["pumasUtf8Max"] = 16384.into();
                properties["expected_size"]["pattern"] = sdk_size_pattern().into();
            }
            "CatalogSearchOutcome" => {
                properties["query"]["pumasUtf8Max"] = MAX_IDENTIFIER_BYTES.into();
                properties["query_time_ms"]["minimum"] = 0.into();
            }
            "SearchCatalogParams" => {
                properties["query"]["pumasUtf8Max"] = MAX_IDENTIFIER_BYTES.into();
                properties["limit"]["minimum"] = 1.into();
                properties["limit"]["maximum"] = MAX_COLLECTION_ITEMS.into();
            }
            "CatalogModel" => {
                for field in [
                    "id",
                    "modelDir",
                    "displayName",
                    "modelType",
                    "format",
                    "quantization",
                    "displayDate",
                ] {
                    properties[field]["pumasUtf8Max"] = MAX_IDENTIFIER_BYTES.into();
                    properties[field]["minLength"] = 1.into();
                    properties[field]["pumasCanonicalText"] = true.into();
                }
                properties["dependencyCount"]["maximum"] = MAX_COLLECTION_ITEMS.into();
            }
            "CatalogRecoveryIdentity" => {
                properties["recoveryToken"]["pattern"] = "^v1:[0-9a-f]{64}$".into();
                // Mirrors the selected recovery wire representation checked by
                // download_recovery::{optional_text, validate_repo_id,
                // optional_file_set}; these checks do not issue authority.
                for field in ["repoId", "selectedArtifactId", "selectedArtifactQuant"] {
                    properties[field]["pumasCanonicalText"] = true.into();
                    properties[field]["pumasUtf8Max"] = MAX_IDENTIFIER_BYTES.into();
                }
                properties["repoId"]["maxLength"] = 96.into();
                properties["repoId"]["pattern"] = r"^(?!.*(?:--|\.\.))(?!.*\.[gG][iI][tT]$)[A-Za-z0-9_](?:[A-Za-z0-9_.-]*[A-Za-z0-9_])?/[A-Za-z0-9_](?:[A-Za-z0-9_.-]*[A-Za-z0-9_])?$".into();
                properties["selectedArtifactFiles"]["maxItems"] = MAX_COLLECTION_ITEMS.into();
                properties["selectedArtifactFiles"]["minItems"] = 1.into();
                properties["selectedArtifactFiles"]["uniqueItems"] = true.into();
                properties["selectedArtifactFiles"]["items"]["pumasPortablePath"] = true.into();
                properties["selectedArtifactFiles"]["items"]["pumasUtf8Max"] =
                    MAX_IDENTIFIER_BYTES.into();
            }
            "CatalogRecoveryUnavailable" => {
                // The message is one of the library's fixed reason texts.
                properties["message"]["minLength"] = 1.into();
                properties["message"]["pumasUtf8Max"] = 1024.into();
                properties["message"]["pumasCanonicalText"] = true.into();
                properties["actions"]["uniqueItems"] = true.into();
                // Every reason offers a way forward.
                properties["actions"]["minItems"] = 1.into();
            }
            "RecoverDownloadParams" => {
                properties["recoveryToken"]["pattern"] = "^v1:[0-9a-f]{64}$".into();
                properties["modelId"]["pumasUtf8Max"] = MAX_IDENTIFIER_BYTES.into();
                properties["modelId"]["pumasPortablePath"] = true.into();
            }
            "DownloadIdParams" => {
                properties["download_id"]["pumasUtf8Max"] = MAX_IDENTIFIER_BYTES.into();
                properties["download_id"]["minLength"] = 1.into();
            }
            "DismissRuntimeInstallFailureParams" => {
                // As the backend parser bounds them.
                for field in ["app_id", "started_at"] {
                    properties[field]["pumasUtf8Max"] = MAX_IDENTIFIER_BYTES.into();
                    properties[field]["minLength"] = 1.into();
                }
            }
            "DownloadProgressOutcome" | "DownloadStatusFoundOutcome" => {
                properties["libraryModelId"]["pumasPortablePath"] = true.into();
                properties["libraryModelId"]["pumasUtf8Max"] = MAX_IDENTIFIER_BYTES.into();
                for field in ["progress", "speed", "etaSeconds", "nextRetryDelaySeconds"] {
                    properties[field]["minimum"] = 0.into();
                }
                properties["progress"]["maximum"] = 1.into();
            }
            _ => {}
        }
        let success = match name {
            "GetReleaseDependenciesOutcome"
            | "CheckVersionDependenciesOutcome"
            | "InstallVersionStarted"
            | "ModelsOutcome"
            | "FinishRetainedImportOutcome"
            | "CatalogSearchOutcome"
            | "DownloadListOutcome"
            | "DownloadStartedSuccess"
            | "DownloadStatusFoundOutcome"
            | "HfDownloadDetailsSuccess"
            | "InferenceSettingsOutcome"
            | "UpdateInferenceSettingsOutcome"
            | "AvailableVersionsSuccess"
            | "InstalledVersionsOutcome"
            | "SelectedVersionOutcome"
            | "VersionStatusOutcome"
            | "VersionInfoOutcome"
            | "UpdateModelNotesSuccess"
            | "ModelCategoryOutcome"
            | "LibraryModelMetadataOutcome"
            | "LibraryModelMetadataResponse"
            | "ModelIndexRefreshOutcome"
            | "RuntimeProvidersOutcome"
            | "RuntimeInstallsOutcome"
            | "DismissRuntimeInstallFailureOutcome"
            | "ModelRunOptionsOutcome"
            | "ModelPartsOutcome"
            | "ModelComponentsOutcome"
            | "ClearedModelComponentsOutcome"
            | "VersionRepairOutcome"
            | "RepairVersionStarted" => Some(true),
            "InstallVersionFailed"
            | "RepairVersionFailed"
            | "DownloadStartedFailure"
            | "DownloadStatusMissingOutcome"
            | "HfDownloadDetailsFailure"
            | "UpdateModelNotesFailure"
            | "AvailableVersionsRateLimited" => Some(false),
            _ => None,
        };
        if let Some(success) = success {
            properties["success"]["const"] = success.into();
        }
    }
    if name == "ModelLookupResolutionWire" {
        if let Some(variants) = object.get_mut("oneOf").and_then(Value::as_array_mut) {
            for variant in variants {
                if let Some(field) = variant
                    .get_mut("properties")
                    .and_then(|p| p.get_mut("replacement_model_id"))
                {
                    field["pattern"] = MODEL_LOOKUP_ID_PATTERN.into();
                    field["pumasUtf8Max"] = MAX_IDENTIFIER_BYTES.into();
                }
            }
        }
    }
    if name == "CatalogArtifactState" {
        if let Some(variants) = object.get_mut("oneOf").and_then(Value::as_array_mut) {
            for variant in variants {
                if let Some(properties) =
                    variant.get_mut("properties").and_then(Value::as_object_mut)
                {
                    if let Some(reasons) = properties.get_mut("reasons") {
                        reasons["minItems"] = 1.into();
                        reasons["maxItems"] = 2.into();
                        reasons["uniqueItems"] = true.into();
                    }
                    if let Some(progress) = properties.get_mut("downloadProgressFraction") {
                        progress["minimum"] = 0.into();
                        progress["exclusiveMaximum"] = 1.into();
                    }
                }
            }
        }
    }
}

fn constrain_representation(value: &mut Value) {
    match value {
        Value::Object(object) => {
            // Preserve Rust storage domains as standard numeric constraints
            // before removing those recognized annotation-only formats.
            let format = object
                .get("format")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let bounds = match format.as_deref() {
                Some("uint") => Some((
                    0.0,
                    (usize::MAX as u128).min(MAX_JS_SAFE_INTEGER as u128) as f64,
                )),
                Some("uint16") => Some((0.0, f64::from(u16::MAX))),
                Some("uint32") => Some((0.0, f64::from(u32::MAX))),
                Some("uint64") => Some((0.0, MAX_JS_SAFE_INTEGER as f64)),
                Some("int64") => Some((-(MAX_JS_SAFE_INTEGER as f64), MAX_JS_SAFE_INTEGER as f64)),
                Some("int32") => Some((f64::from(i32::MIN), f64::from(i32::MAX))),
                Some("float") => Some((-f64::from(f32::MAX), f64::from(f32::MAX))),
                Some("double") => Some((-f64::MAX, f64::MAX)),
                _ => None,
            };
            if let Some((minimum, maximum)) = bounds {
                tighten_bounds(object, minimum, maximum);
                object.remove("format");
            }
            // All selected wire integers must survive JavaScript exactly.
            if object.get("type") == Some(&Value::String("integer".into()))
                || object
                    .get("type")
                    .and_then(Value::as_array)
                    .is_some_and(|types| types.iter().any(|ty| ty == "integer"))
            {
                tighten_bounds(
                    object,
                    -(MAX_JS_SAFE_INTEGER as f64),
                    MAX_JS_SAFE_INTEGER as f64,
                );
            }
            // DTOs are closed. Maps explicitly declare additionalProperties.
            if object.contains_key("properties") && !object.contains_key("additionalProperties") {
                object.insert("additionalProperties".into(), false.into());
            }
            for child in object.values_mut() {
                constrain_representation(child);
            }
        }
        Value::Array(values) => {
            for child in values {
                constrain_representation(child);
            }
        }
        _ => {}
    }
}

fn tighten_bounds(object: &mut Map<String, Value>, minimum: f64, maximum: f64) {
    let minimum = object
        .get("minimum")
        .and_then(Value::as_f64)
        .map_or(minimum, |bound| bound.max(minimum));
    let maximum = object
        .get("maximum")
        .and_then(Value::as_f64)
        .map_or(maximum, |bound| bound.min(maximum));
    object.insert("minimum".into(), minimum.into());
    object.insert("maximum".into(), maximum.into());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_version_schema_covers_app_and_optional_preview_aliases() {
        let exported = schema::<InstallVersionParams>().expect("install request schema");
        let variants = exported["anyOf"].as_array().expect("alias variants");
        assert_eq!(variants.len(), 4);
        for (variant, (app_key, preview_key)) in variants.iter().zip([
            ("app_id", "preview_id"),
            ("app_id", "previewId"),
            ("appId", "preview_id"),
            ("appId", "previewId"),
        ]) {
            let properties = variant["properties"]
                .as_object()
                .expect("request properties");
            assert_eq!(properties.len(), 3);
            assert!(properties.contains_key(app_key));
            assert!(properties.contains_key("tag"));
            assert!(properties.contains_key(preview_key));
            assert_eq!(variant["additionalProperties"], false);
            assert_eq!(variant["required"], serde_json::json!([app_key, "tag"]));
        }
    }
}
