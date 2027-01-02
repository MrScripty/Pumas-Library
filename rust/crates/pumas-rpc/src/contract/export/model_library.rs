//! Export refinements and producer fixtures for the model-library and link
//! declarations (SF-01): related models, package facts, the update feed,
//! model refs, the metadata refetch, documents, companion backfills, the
//! storage scan, migration reports and link maintenance.
//!
//! Refinements project the handlers' existing admission rules; they do not
//! add any. Fixtures are built by the production types, constructors and,
//! where no library is needed, the production handlers themselves.

use super::*;
use crate::handlers::links;
use pumas_library::model_library::{
    MigrationDryRunItem, MigrationDryRunReport, MigrationExecutionItem, MigrationExecutionReport,
    MigrationReportArtifact,
};
use pumas_library::models::{
    AssetValidationError, AssetValidationState, BackendHintFacts, BackendHintLabel, BaseResponse,
    CardMediaFile, CardMediaReport, CardMediaSkip, CleanBrokenLinksResponse, CompanionBackfillFile,
    CompanionBackfillModelReport, CompanionBackfillOutcome, CompanionBackfillReason,
    CompanionBackfillReport, CompanionMetadataChange, CompanionMetadataChangeKind,
    CompanionRevisionBinding, CustomCodeFacts, DeleteModelResponse, DiffusersComponentFacts,
    DiffusersComponentRole, DiffusersPackageEvidence, DownloadOption, FileGroup,
    GenerationDefaultFacts, GgufPackageEvidence, HuggingFaceModel, ImageGenerationFamilyEvidence,
    ImageGenerationFamilyEvidenceSource, ImageGenerationFamilyLabel, LinkExclusionsResponse,
    LinkLeftInPlace, ModelCardAsset, ModelCardAssetKind, ModelCardAssetMissing,
    ModelCardAssetMissingCode, ModelCardAssetUse, ModelCodeFile, ModelDocument,
    ModelDocumentFormat, ModelDocumentsResponse, ModelFactFamily, ModelHashes,
    ModelLibraryChangeKind, ModelLibraryRefreshScope, ModelLibraryUpdateEvent,
    ModelLibraryUpdateFeed, ModelMetadata, ModelPackageDiagnostic, ModelPackageFactsSummaryResult,
    ModelPackageFactsSummarySnapshot, ModelPackageFactsSummarySnapshotItem,
    ModelPackageFactsSummaryStatus, ModelPreparedFilesResponse, ModelRefMigrationDiagnostic,
    PackageArtifactKind, PackageClassReference, PackageFactStatus, PackageFactValueSource,
    PackageFileSizeFact, PackageInspectionManifest, PackageInspectionManifestEntry,
    PackageLogicalSizeFacts, PackageSizeRole, PreparedFileSet, PreparedFilesPlan,
    PreparedFilesRefusal, PreparedFilesRefusalCode, ProcessorComponentFacts,
    ProcessorComponentKind, PumasModelRef, RemovePreparedFilesResponse, ResolvedArtifactFacts,
    ResolvedModelPackageFacts, ResolvedModelPackageFactsSummary, RuntimeProviderId, StorageKind,
    TaskEvidence, TransformersPackageEvidence, PACKAGE_FACTS_CONTRACT_VERSION,
    PUMAS_MODEL_REF_CONTRACT_VERSION,
};
use std::path::Path;

/// A string holding at least one non-whitespace character, as the handlers'
/// trimmed non-empty checks require (Rust `char::is_whitespace`).
const NON_BLANK_PATTERN: &str =
    r"[^\t\n\v\f\r \u0085\u00A0\u1680\u2000-\u200A\u2028\u2029\u202F\u205F\u3000]";

/// Declarations whose definitions reference `DesktopJsonValue`.
pub(super) fn uses_desktop_json_value(name: &str) -> bool {
    matches!(
        name,
        "RefetchModelMetadataOutcome" | "ResolvedModelPackageFacts" | "CompanionBackfillReport"
    )
}

fn non_blank_identifier(field: &mut Value) {
    field["pattern"] = NON_BLANK_PATTERN.into();
    field["pumasUtf8Max"] = MAX_IDENTIFIER_BYTES.into();
}

/// Applied to every exported root and definition by name.
pub(super) fn refine(name: &str, schema: &mut Value) {
    if !schema.get("properties").is_some_and(Value::is_object) {
        return;
    }
    if name == "SetModelCategoryParams" {
        // `category` must be present: a missing field never clears a choice.
        schema["required"] = serde_json::json!(["model_id", "category"]);
    }
    if name == "BaseResponse" {
        schema["pumasMutation"] = true.into();
    }
    let properties = &mut schema["properties"];
    match name {
        "SetModelCategoryParams" => {
            properties["model_id"]["minLength"] = 1.into();
            properties["model_id"]["pattern"] = MODEL_LOOKUP_ID_PATTERN.into();
            properties["model_id"]["pumasUtf8Max"] = MAX_IDENTIFIER_BYTES.into();
            let mut categories: Vec<Value> = CHOOSABLE_MODEL_CATEGORIES
                .iter()
                .map(|category| category.as_str().into())
                .collect();
            categories.push(Value::Null);
            properties["category"] =
                serde_json::json!({"type":["string","null"],"enum":categories});
        }
        "GetLinkHealthParams" | "VersionTagParams" => {
            non_blank_identifier(&mut properties["version_tag"]);
        }
        "FilePathParams" => non_blank_identifier(&mut properties["file_path"]),
        "FilePathsParams" => {
            let paths = &mut properties["file_paths"];
            paths["minItems"] = 1.into();
            paths["maxItems"] = MAX_COLLECTION_ITEMS.into();
            non_blank_identifier(&mut paths["items"]);
        }
        "SetModelLinkExclusionParams" => {
            non_blank_identifier(&mut properties["model_id"]);
            non_blank_identifier(&mut properties["app_id"]);
        }
        "AppIdParams" => non_blank_identifier(&mut properties["app_id"]),
        "RegisterLibraryVolumeParams" => {
            non_blank_identifier(&mut properties["path"]);
            properties["label"]["pumasUtf8Max"] = MAX_IDENTIFIER_BYTES.into();
        }
        "CheckLibraryVolumeParams" => non_blank_identifier(&mut properties["path"]),
        "LibraryVolumeIdParams" | "ChooseLibraryVolumeRecordsParams" => {
            non_blank_identifier(&mut properties["volume_id"])
        }
        "ForgetLibraryVolumeParams" => {
            non_blank_identifier(&mut properties["volume_id"]);
            non_blank_identifier(&mut properties["confirmation"]);
        }
        "MoveModelToVolumeParams" => {
            non_blank_identifier(&mut properties["model_id"]);
            non_blank_identifier(&mut properties["volume_id"]);
        }
        "OpenFoundLibraryVolumeParams" | "DismissFoundLibraryVolumeParams" => {
            non_blank_identifier(&mut properties["found_id"]);
        }
        "CancelModelMoveParams" | "CheckUnfinishedChangeParams" => {
            non_blank_identifier(&mut properties["model_id"])
        }
        "PruneModelMigrationReportsParams" => {
            // The handler refuses a negative count after parsing an i64.
            properties["keep_latest"] =
                serde_json::json!({"type":"integer","minimum":0,"maximum":MAX_JS_SAFE_INTEGER});
        }
        "RefetchModelMetadataOutcome" => {
            properties["metadata"] = serde_json::json!({"type":"object","additionalProperties":{"$ref":"#/definitions/DesktopJsonValue"}});
        }
        "GenerationDefaultFacts" => {
            properties["defaults"] = serde_json::json!({"$ref":"#/definitions/DesktopJsonValue"});
        }
        "CompanionMetadataChange" => {
            for field in ["before", "after"] {
                properties[field] = serde_json::json!({"$ref":"#/definitions/DesktopJsonValue"});
            }
        }
        _ => {}
    }
    if matches!(
        name,
        "RelatedModelsOutcome"
            | "RefetchModelMetadataOutcome"
            | "SharedStorageScanOutcome"
            | "MigrationDryRunOutcome"
            | "MigrationExecutionOutcome"
            | "MigrationReportsOutcome"
            | "MigrationReportDeletedOutcome"
            | "MigrationReportsPrunedOutcome"
            | "RemoveOrphanedLinksOutcome"
            | "FileLinkCountOutcome"
            | "FilesWritableOutcome"
    ) {
        properties["success"]["const"] = true.into();
    }
}

/// Producer-built reply values (and request admission probes) for the
/// desktop conformance test.
pub(super) fn fixtures(
    root: &Path,
    runtime: &tokio::runtime::Runtime,
) -> anyhow::Result<Map<String, Value>> {
    let mut fixtures = Map::new();
    let mut put = |key: &str, value: Value| {
        fixtures.insert(key.into(), value);
    };

    put(
        "related_models",
        serde_json::to_value(RelatedModelsOutcome::new(vec![hugging_face_model()]))?,
    );
    put(
        "related_models_empty",
        serde_json::to_value(RelatedModelsOutcome::new(Vec::new()))?,
    );

    put(
        "resolved_model_package_facts",
        serde_json::to_value(resolved_package_facts())?,
    );
    put(
        "model_package_facts_summary",
        serde_json::to_value(ModelPackageFactsSummaryResult {
            model_id: "llm/example/model".into(),
            status: ModelPackageFactsSummaryStatus::Cached,
            summary: Some(package_facts_summary()),
        })?,
    );
    put(
        "model_package_facts_summary_missing",
        serde_json::to_value(ModelPackageFactsSummaryResult {
            model_id: "llm/example/missing".into(),
            status: ModelPackageFactsSummaryStatus::Missing,
            summary: None,
        })?,
    );
    put(
        "model_package_facts_summary_snapshot",
        serde_json::to_value(ModelPackageFactsSummarySnapshot {
            cursor: "model-library-updates:7".into(),
            items: vec![
                ModelPackageFactsSummarySnapshotItem {
                    model_id: "llm/example/model".into(),
                    status: ModelPackageFactsSummaryStatus::Fresh,
                    summary: Some(package_facts_summary()),
                },
                ModelPackageFactsSummarySnapshotItem {
                    model_id: "llm/example/stale".into(),
                    status: ModelPackageFactsSummaryStatus::StaleFingerprint,
                    summary: None,
                },
            ],
        })?,
    );

    put(
        "model_library_updates_feed",
        serde_json::to_value(pumas_library::models::ModelLibraryUpdateNotification::from(
            ModelLibraryUpdateFeed {
                cursor: "model-library-updates:8".into(),
                events: vec![ModelLibraryUpdateEvent {
                    cursor: "model-library-updates:8".into(),
                    model_id: "llm/example/model".into(),
                    change_kind: ModelLibraryChangeKind::PackageFactsModified,
                    fact_family: ModelFactFamily::PackageFacts,
                    refresh_scope: ModelLibraryRefreshScope::Detail,
                    selected_artifact_id: Some("example/model::Q4".into()),
                    producer_revision: Some("2026-12-01T00:00:00Z".into()),
                }],
                stale_cursor: false,
                snapshot_required: false,
            },
        ))?,
    );
    put(
        "model_library_updates_feed_stale",
        serde_json::to_value(pumas_library::models::ModelLibraryUpdateNotification::from(
            ModelLibraryUpdateFeed {
                cursor: "model-library-updates:9".into(),
                events: Vec::new(),
                stale_cursor: true,
                snapshot_required: true,
            },
        ))?,
    );

    put("pumas_model_ref", serde_json::to_value(pumas_model_ref())?);
    put(
        "pumas_model_ref_minimal",
        serde_json::to_value(PumasModelRef {
            model_id: "llm/example/model".into(),
            ..PumasModelRef::default()
        })?,
    );

    put(
        "refetch_model_metadata",
        serde_json::to_value(RefetchModelMetadataOutcome::new(
            "llm/example/model".into(),
            model_metadata(),
        ))?,
    );

    put(
        "model_documents",
        serde_json::to_value(ModelDocumentsResponse {
            model_id: "llm/example/model".into(),
            model_card: Some(ModelDocument {
                path: "README.md".into(),
                size_bytes: 12,
                sha256: Some("a".repeat(64)),
                source_url: Some(
                    "https://huggingface.co/example/model/resolve/abc/README.md".into(),
                ),
                content: "---\nlicense: mit\n---\n# Example λ\n".into(),
                format: ModelDocumentFormat::Markdown,
                body: Some("# Example λ\n".into()),
                front_matter: Some(serde_json::Map::from_iter([(
                    "license".into(),
                    serde_json::json!("mit"),
                )])),
                front_matter_error: None,
                assets: vec![
                    ModelCardAsset {
                        id: "0123456789abcdef0123456789abcdef".into(),
                        reference: "assets/logo.png".into(),
                        used_as: ModelCardAssetUse::Image,
                        kind: ModelCardAssetKind::Stored,
                        path: Some("assets/logo.png".into()),
                        url: Some(
                            "https://huggingface.co/example/model/resolve/abc/assets/logo.png"
                                .into(),
                        ),
                        size_bytes: Some(2048),
                        media_type: Some("image/png".into()),
                        missing: None,
                    },
                    ModelCardAsset {
                        id: "fedcba9876543210fedcba9876543210".into(),
                        reference: "https://example.com/demo.mp4".into(),
                        used_as: ModelCardAssetUse::Video,
                        kind: ModelCardAssetKind::Remote,
                        path: None,
                        url: Some("https://example.com/demo.mp4".into()),
                        size_bytes: None,
                        media_type: None,
                        missing: Some(ModelCardAssetMissing {
                            code: ModelCardAssetMissingCode::NotStored,
                            message: "This file is not saved with the model".into(),
                        }),
                    },
                ],
            }),
            licenses: vec![ModelDocument {
                path: "LICENSE".into(),
                size_bytes: 10,
                sha256: None,
                source_url: None,
                content: "Apache-2.0".into(),
                format: ModelDocumentFormat::Text,
                body: None,
                front_matter: None,
                front_matter_error: Some("not valid YAML".into()),
                assets: Vec::new(),
            }],
            code_files: vec![ModelCodeFile {
                path: "modeling_example.py".into(),
                size_bytes: 2048,
            }],
            requires_custom_code: true,
            custom_code_sources: vec!["modeling_example.py".into()],
            backfill_available: true,
            card_media_missing: true,
        })?,
    );
    put(
        "model_documents_empty",
        serde_json::to_value(ModelDocumentsResponse {
            model_id: "llm/example/model".into(),
            model_card: None,
            licenses: Vec::new(),
            code_files: Vec::new(),
            requires_custom_code: false,
            custom_code_sources: Vec::new(),
            backfill_available: false,
            card_media_missing: false,
        })?,
    );

    put(
        "model_prepared_files",
        serde_json::to_value(ModelPreparedFilesResponse {
            model_id: "llm/example/model".into(),
            sets: vec![
                PreparedFileSet {
                    set_id: "0123456789abcdef0123456789abcdef".into(),
                    provider: RuntimeProviderId::Strata,
                    runtime_name: "Strata".into(),
                    device: Some("1".into()),
                    size_bytes: 23_000_000_000,
                    finished: true,
                    plan: Some(PreparedFilesPlan {
                        build: Some("qwen4-q4".into()),
                        context_size: Some(16_384),
                    }),
                    in_use_reason: Some(
                        "the model is running from these files (profile strata-gpu); stop it first"
                            .into(),
                    ),
                },
                PreparedFileSet {
                    set_id: "fedcba9876543210fedcba9876543210".into(),
                    provider: RuntimeProviderId::Strata,
                    runtime_name: "Strata".into(),
                    device: None,
                    size_bytes: 1_024,
                    finished: false,
                    plan: None,
                    in_use_reason: None,
                },
            ],
            total_bytes: 23_000_001_024,
        })?,
    );
    put(
        "model_prepared_files_empty",
        serde_json::to_value(ModelPreparedFilesResponse {
            model_id: "llm/example/model".into(),
            sets: Vec::new(),
            total_bytes: 0,
        })?,
    );
    put(
        "prepared_files_removed",
        serde_json::to_value(RemovePreparedFilesResponse {
            model_id: "llm/example/model".into(),
            set_id: "0123456789abcdef0123456789abcdef".into(),
            removed: true,
            freed_bytes: 23_000_000_000,
            refusal: None,
        })?,
    );
    put(
        "prepared_files_refused",
        serde_json::to_value(RemovePreparedFilesResponse {
            model_id: "llm/example/model".into(),
            set_id: "0123456789abcdef0123456789abcdef".into(),
            removed: false,
            freed_bytes: 0,
            refusal: Some(PreparedFilesRefusal {
                code: PreparedFilesRefusalCode::InUse,
                message:
                    "the model is loading from these files (profile strata-gpu); stop it first"
                        .into(),
            }),
        })?,
    );

    let mut backfill = CompanionBackfillReport::from_models(
        false,
        vec![
            CompanionBackfillModelReport {
                model_id: "llm/example/model".into(),
                outcome: CompanionBackfillOutcome::Fetched,
                reason: None,
                message: Some("Fetched 2 files".into()),
                repo_id: Some("example/model".into()),
                revision: Some("0123456789abcdef0123456789abcdef01234567".into()),
                revision_binding: Some(CompanionRevisionBinding::MatchedWeightDigest),
                files: vec![CompanionBackfillFile {
                    path: "README.md".into(),
                    kind: "model_card".into(),
                    size_bytes: 12,
                }],
                moved_to: Some("example/renamed-model".into()),
                metadata_changes: vec![CompanionMetadataChange {
                    field: "license_status".into(),
                    kind: CompanionMetadataChangeKind::Change,
                    before: Some(serde_json::json!("unknown")),
                    after: Some(serde_json::json!({"spdx":"apache-2.0","list":[1,null]})),
                }],
                root_wait_ms: Some(15),
                card_media: Some(CardMediaReport {
                    files: vec![CardMediaFile {
                        reference: "https://example.com/logo.png".into(),
                        url: "https://example.com/logo.png".into(),
                        size_bytes: None,
                        media_type: "image/png".into(),
                    }],
                    total_bytes: 0,
                    unknown_size_files: 1,
                    stored_files: 2,
                    skipped: vec![CardMediaSkip {
                        reference: "http://localhost/x.png".into(),
                        url: Some("http://localhost/x.png".into()),
                        code: ModelCardAssetMissingCode::BlockedAddress,
                        message: "The address is not on the public internet".into(),
                    }],
                    message: Some("Saving stopped".into()),
                }),
            },
            CompanionBackfillModelReport {
                model_id: "llm/example/offline".into(),
                outcome: CompanionBackfillOutcome::Skipped,
                reason: Some(CompanionBackfillReason::HubUnavailable),
                message: Some("Hugging Face is unreachable".into()),
                repo_id: None,
                revision: None,
                revision_binding: None,
                files: Vec::new(),
                moved_to: None,
                metadata_changes: Vec::new(),
                root_wait_ms: None,
                card_media: None,
            },
        ],
    );
    backfill.stale_stages_removed = 1;
    backfill.stale_stage_errors = vec!["stage busy".into()];
    put("companion_backfill", serde_json::to_value(backfill)?);
    put(
        "companion_backfill_dry_run_empty",
        serde_json::to_value(CompanionBackfillReport::from_models(true, Vec::new()))?,
    );

    put(
        "scan_shared_storage",
        serde_json::to_value(SharedStorageScanOutcome::indexed(3))?,
    );

    put(
        "migration_dry_run",
        serde_json::to_value(MigrationDryRunOutcome::new(migration_dry_run_report()))?,
    );
    put(
        "migration_execution",
        serde_json::to_value(MigrationExecutionOutcome::new(migration_execution_report()))?,
    );
    put(
        "migration_reports",
        serde_json::to_value(MigrationReportsOutcome::new(vec![
            MigrationReportArtifact {
                generated_at: "2026-12-01T00:00:00Z".into(),
                report_kind: "dry_run".into(),
                json_report_path: "/library/migration-reports/dry-run.json".into(),
                markdown_report_path: "/library/migration-reports/dry-run.md".into(),
            },
        ]))?,
    );
    put(
        "migration_reports_empty",
        serde_json::to_value(MigrationReportsOutcome::new(Vec::new()))?,
    );
    put(
        "migration_report_deleted",
        serde_json::to_value(MigrationReportDeletedOutcome::new(true))?,
    );
    put(
        "migration_report_not_deleted",
        serde_json::to_value(MigrationReportDeletedOutcome::new(false))?,
    );
    put(
        "migration_reports_pruned",
        serde_json::to_value(MigrationReportsPrunedOutcome::new(2, 3))?,
    );

    put(
        "delete_model_with_cascade",
        serde_json::to_value(DeleteModelResponse {
            success: true,
            error: None,
        })?,
    );
    put(
        "clean_broken_links",
        serde_json::to_value(CleanBrokenLinksResponse {
            success: true,
            cleaned: 2,
            left: vec![LinkLeftInPlace {
                path: "/fixture/apps/models/closed.gguf".into(),
                reason: "Permission denied".into(),
            }],
        })?,
    );
    put(
        "remove_orphaned_links",
        serde_json::to_value(RemoveOrphanedLinksOutcome::new(2, Vec::new()))?,
    );
    put(
        "set_model_link_exclusion",
        serde_json::to_value(BaseResponse::success())?,
    );
    put(
        "set_model_link_exclusion_refused",
        serde_json::to_value(BaseResponse::error("Model not found"))?,
    );
    put(
        "link_exclusions",
        serde_json::to_value(LinkExclusionsResponse {
            success: true,
            error: None,
            excluded_model_ids: vec!["llm/example/model".into()],
        })?,
    );

    // The link-count and writability handlers need no library: run them.
    let linked = root.join("link-count").join("model.gguf");
    std::fs::create_dir_all(linked.parent().expect("fixture parent"))?;
    std::fs::write(&linked, b"weights")?;
    std::fs::hard_link(&linked, root.join("link-count").join("model-link.gguf"))?;
    let (link_count, writable) = runtime.block_on(async {
        let count = links::get_file_link_count(linked.display().to_string()).await?;
        let writable = links::check_files_writable(vec![
            linked.display().to_string(),
            root.join("link-count")
                .join("new-file.gguf")
                .display()
                .to_string(),
            "   ".into(),
        ])
        .await?;
        Ok::<_, PumasError>((count, writable))
    })?;
    put("file_link_count", serde_json::to_value(link_count)?);
    put("files_writable", serde_json::to_value(writable)?);

    put("model_library_request_probes", request_probes(&linked));
    Ok(fixtures)
}

/// Canonical desktop requests and near misses, with whether the backend
/// admits each. The desktop decoder must never accept one the backend
/// refuses.
fn request_probes(existing_file: &Path) -> Value {
    let file = existing_file.display().to_string();
    let typed = |method: &str, params: Value| {
        let accepted = parse_command(method, Some(&params)).is_ok();
        serde_json::json!({"method":method,"params":params,"accepted":accepted})
    };
    fn legacy<T: serde::de::DeserializeOwned>(method: &str, params: Value) -> Value {
        let accepted = crate::handlers::parse_params::<T>(method, &params).is_ok();
        serde_json::json!({"method":method,"params":params,"accepted":accepted})
    }
    let mut probes = vec![
        typed(
            "set_model_category",
            serde_json::json!({"model_id":"llm/example/model","category":"llm"}),
        ),
        typed(
            "set_model_category",
            serde_json::json!({"model_id":"llm/example/model","category":null}),
        ),
        typed(
            "set_model_category",
            serde_json::json!({"model_id":"llm/example/model"}),
        ),
        typed(
            "set_model_category",
            serde_json::json!({"model_id":"llm/example/model","category":"not-a-category"}),
        ),
        typed(
            "set_model_category",
            serde_json::json!({"model_id":"../escape","category":"llm"}),
        ),
        typed("get_link_health", serde_json::json!({})),
        typed("get_link_health", serde_json::json!({"version_tag":null})),
        typed(
            "get_link_health",
            serde_json::json!({"version_tag":"v1.0.0"}),
        ),
        typed("get_link_health", serde_json::json!({"version_tag":"  "})),
        typed(
            "remove_orphaned_links",
            serde_json::json!({"version_tag":"v1.0.0"}),
        ),
        typed(
            "remove_orphaned_links",
            serde_json::json!({"version_tag":""}),
        ),
        typed("get_file_link_count", serde_json::json!({"file_path":file})),
        typed("get_file_link_count", serde_json::json!({"file_path":" "})),
        typed(
            "check_files_writable",
            serde_json::json!({"file_paths":[file]}),
        ),
        typed("check_files_writable", serde_json::json!({"file_paths":[]})),
        typed(
            "check_files_writable",
            serde_json::json!({"file_paths":vec!["x"; MAX_COLLECTION_ITEMS + 1]}),
        ),
        typed(
            "set_model_link_exclusion",
            serde_json::json!({"model_id":"llm/example/model","app_id":"llama-cpp","excluded":true}),
        ),
        typed(
            "set_model_link_exclusion",
            serde_json::json!({"model_id":"llm/example/model","app_id":"llama-cpp"}),
        ),
        typed(
            "set_model_link_exclusion",
            serde_json::json!({"model_id":"llm/example/model","app_id":"","excluded":false}),
        ),
        typed(
            "get_link_exclusions",
            serde_json::json!({"app_id":"llama-cpp"}),
        ),
        typed(
            "get_link_exclusions",
            serde_json::json!({"app_id":"\u{3000}"}),
        ),
    ];
    probes.extend([
        legacy::<GetRelatedModelsParams>(
            "get_related_models",
            serde_json::json!({"model_id":"llm/example/model","limit":5}),
        ),
        legacy::<GetRelatedModelsParams>(
            "get_related_models",
            serde_json::json!({"model_id":"llm/example/model"}),
        ),
        legacy::<GetRelatedModelsParams>(
            "get_related_models",
            serde_json::json!({"model_id":"llm/example/model","limit":-1}),
        ),
        legacy::<GetRelatedModelsParams>("get_related_models", serde_json::json!({"limit":5})),
        legacy::<ModelPackageFactsSummarySnapshotParams>(
            "model_package_facts_summary_snapshot",
            serde_json::json!({"limit":5,"offset":0}),
        ),
        legacy::<ModelPackageFactsSummarySnapshotParams>(
            "model_package_facts_summary_snapshot",
            serde_json::json!({}),
        ),
        legacy::<ModelPackageFactsSummarySnapshotParams>(
            "model_package_facts_summary_snapshot",
            serde_json::json!({"limit":1.5}),
        ),
        legacy::<ModelLibraryUpdatesSinceParams>(
            "list_model_library_updates_since",
            serde_json::json!({"cursor":"model-library-updates:1","limit":5}),
        ),
        legacy::<ModelLibraryUpdatesSinceParams>(
            "list_model_library_updates_since",
            serde_json::json!({"cursor":null}),
        ),
        legacy::<ModelLibraryUpdatesSinceParams>(
            "list_model_library_updates_since",
            serde_json::json!({"cursor":7}),
        ),
        legacy::<ResolvePumasModelRefParams>(
            "resolve_pumas_model_ref",
            serde_json::json!({"input":"llm/example/model"}),
        ),
        legacy::<ResolvePumasModelRefParams>("resolve_pumas_model_ref", serde_json::json!({})),
        legacy::<BackfillModelCompanionFilesParams>(
            "backfill_model_companion_files",
            serde_json::json!({"model_id":"llm/example/model","dry_run":true}),
        ),
        legacy::<BackfillModelCompanionFilesParams>(
            "backfill_model_companion_files",
            serde_json::json!({"model_id":"llm/example/model","dry_run":"false"}),
        ),
        legacy::<BackfillLibraryCompanionFilesParams>(
            "backfill_library_companion_files",
            serde_json::json!({"dry_run":false}),
        ),
        legacy::<BackfillLibraryCompanionFilesParams>(
            "backfill_library_companion_files",
            serde_json::json!({}),
        ),
        legacy::<DeleteModelMigrationReportParams>(
            "delete_model_migration_report",
            serde_json::json!({"report_path":"/tmp/report.json"}),
        ),
        legacy::<DeleteModelMigrationReportParams>(
            "delete_model_migration_report",
            serde_json::json!({}),
        ),
        legacy::<PruneModelMigrationReportsParams>(
            "prune_model_migration_reports",
            serde_json::json!({"keep_latest":3}),
        ),
        legacy::<PruneModelMigrationReportsParams>(
            "prune_model_migration_reports",
            serde_json::json!({"keep_latest":"3"}),
        ),
    ]);
    probes.extend([
        typed(
            "register_library_volume",
            serde_json::json!({"path":"/media/second-drive","label":"Second drive"}),
        ),
        typed(
            "register_library_volume",
            serde_json::json!({"path":"/media/second-drive"}),
        ),
        typed("register_library_volume", serde_json::json!({"path":" "})),
        typed("register_library_volume", serde_json::json!({})),
        typed(
            "unregister_library_volume",
            serde_json::json!({"volume_id":"6a1f9a7e-1c1e-4c39-9d3f-1b1e2c3d4e5f"}),
        ),
        typed(
            "unregister_library_volume",
            serde_json::json!({"volume_id":""}),
        ),
        typed(
            "check_library_volume",
            serde_json::json!({"path":"/media/second-drive"}),
        ),
        typed("check_library_volume", serde_json::json!({"path":" "})),
        typed(
            "forget_library_volume",
            serde_json::json!({"volume_id":"6a1f9a7e-1c1e-4c39-9d3f-1b1e2c3d4e5f"}),
        ),
        typed(
            "forget_library_volume",
            serde_json::json!({"volume_id":"6a1f9a7e-1c1e-4c39-9d3f-1b1e2c3d4e5f","confirmation":"9f2b"}),
        ),
        typed("forget_library_volume", serde_json::json!({"volume_id":" "})),
        typed(
            "move_model_to_volume",
            serde_json::json!({"model_id":"llm/example/model","volume_id":"primary"}),
        ),
        typed(
            "move_model_to_volume",
            serde_json::json!({"model_id":"llm/example/model"}),
        ),
        typed(
            "move_model_to_volume",
            serde_json::json!({"model_id":"llm/example/model","volume_id":"\u{3000}"}),
        ),
        typed(
            "cancel_model_move",
            serde_json::json!({"model_id":"llm/example/model"}),
        ),
        typed("cancel_model_move", serde_json::json!({"model_id":" "})),
        typed(
            "check_unfinished_change",
            serde_json::json!({"model_id":"llm/example/model"}),
        ),
        typed(
            "check_unfinished_change",
            serde_json::json!({"model_id":" "}),
        ),
        typed(
            "choose_library_volume_records",
            serde_json::json!({"volume_id":"6a1f9a7e-1c1e-4c39-9d3f-1b1e2c3d4e5f","keep":"volume"}),
        ),
        typed(
            "choose_library_volume_records",
            serde_json::json!({"volume_id":"6a1f9a7e-1c1e-4c39-9d3f-1b1e2c3d4e5f"}),
        ),
        typed(
            "open_found_library_volume",
            serde_json::json!({"found_id":"5f1d7c2e9b8a4d3c"}),
        ),
        typed(
            "open_found_library_volume",
            serde_json::json!({"found_id":" "}),
        ),
        typed(
            "dismiss_found_library_volume",
            serde_json::json!({"found_id":"5f1d7c2e9b8a4d3c"}),
        ),
        typed(
            "dismiss_found_library_volume",
            serde_json::json!({"found_id":"5f1d7c2e9b8a4d3c","dismissed":false}),
        ),
        typed(
            "dismiss_found_library_volume",
            serde_json::json!({"dismissed":true}),
        ),
    ]);
    Value::Array(probes)
}

fn hugging_face_model() -> HuggingFaceModel {
    HuggingFaceModel {
        repo_id: "example/related-model".into(),
        name: "related-model".into(),
        developer: "example".into(),
        kind: "text-generation".into(),
        formats: vec!["gguf".into(), "safetensors".into()],
        quants: vec!["Q4_K_M".into()],
        download_options: vec![DownloadOption {
            quant: "Q4_K_M".into(),
            size_bytes: Some(4_000_000_000),
            file_group: Some(FileGroup {
                filenames: vec!["related-Q4_K_M.gguf".into()],
                shard_count: 1,
                label: "related-Q4_K_M.gguf".into(),
            }),
            companion_size_bytes: Some(2048),
            library_model_ids: None,
        }],
        url: "https://huggingface.co/example/related-model".into(),
        release_date: Some("2026-01-01T00:00:00Z".into()),
        model_card: Some(
            [(
                "pipeline_tag".to_string(),
                serde_json::json!("text-generation"),
            )]
            .into_iter()
            .collect(),
        ),
        license: Some("apache-2.0".into()),
        downloads: Some(42),
        total_size_bytes: Some(4_000_002_048),
        quant_sizes: Some(
            [("Q4_K_M".to_string(), 4_000_000_000)]
                .into_iter()
                .collect(),
        ),
        compatible_engines: vec!["llama-cpp".into()],
        runtime_providers: Vec::new(),
        serving_task: None,
        observed_at: Some("2026-12-01T00:00:00Z".into()),
        cached: false,
        seen_with: None,
    }
}

fn pumas_model_ref() -> PumasModelRef {
    PumasModelRef {
        model_ref_contract_version: PUMAS_MODEL_REF_CONTRACT_VERSION,
        model_id: "llm/example/model".into(),
        revision: Some("0123456789abcdef0123456789abcdef01234567".into()),
        selected_artifact_id: Some("example/model::Q4".into()),
        selected_artifact_path: Some("model-Q4_K_M.gguf".into()),
        migration_diagnostics: vec![ModelRefMigrationDiagnostic {
            code: "legacy_path".into(),
            message: "Resolved a library path to its model id".into(),
            input: Some("/library/llm/example/model/model-Q4_K_M.gguf".into()),
        }],
    }
}

fn task_evidence() -> TaskEvidence {
    TaskEvidence {
        pipeline_tag: Some("text-generation".into()),
        task_type_primary: Some("text-generation".into()),
        input_modalities: vec!["text".into()],
        output_modalities: vec!["text".into()],
    }
}

fn backend_hints() -> BackendHintFacts {
    BackendHintFacts {
        accepted: vec![BackendHintLabel::LlamaCpp, BackendHintLabel::Transformers],
        raw: vec!["llama.cpp".into(), "exotic".into()],
        unsupported: vec!["exotic".into()],
    }
}

fn family_evidence() -> ImageGenerationFamilyEvidence {
    ImageGenerationFamilyEvidence {
        family: ImageGenerationFamilyLabel::Flux,
        source: ImageGenerationFamilyEvidenceSource::PipelineClass,
        value_source: PackageFactValueSource::Config,
        source_path: Some("model_index.json".into()),
        message: Some("FluxPipeline".into()),
    }
}

fn diagnostic() -> ModelPackageDiagnostic {
    ModelPackageDiagnostic {
        code: "tokenizer_missing".into(),
        message: "No tokenizer file".into(),
        path: Some("tokenizer.json".into()),
    }
}

fn resolved_package_facts() -> ResolvedModelPackageFacts {
    ResolvedModelPackageFacts {
        package_facts_contract_version: PACKAGE_FACTS_CONTRACT_VERSION,
        model_ref: pumas_model_ref(),
        artifact: ResolvedArtifactFacts {
            artifact_kind: PackageArtifactKind::Gguf,
            entry_path: "model-Q4_K_M.gguf".into(),
            storage_kind: StorageKind::LibraryOwned,
            validation_state: AssetValidationState::Degraded,
            validation_errors: vec![AssetValidationError {
                code: "size_mismatch".into(),
                message: "Size differs from the recorded size".into(),
                path: Some("model-Q4_K_M.gguf".into()),
            }],
            companion_artifacts: vec!["mmproj.gguf".into()],
            sibling_files: vec!["README.md".into()],
            selected_files: vec!["model-Q4_K_M.gguf".into()],
            logical_size: Some(PackageLogicalSizeFacts {
                total_size_bytes: Some(4_000_000_000),
                value_source: PackageFactValueSource::FilesystemMetadata,
                files: vec![PackageFileSizeFact {
                    relative_path: "model-Q4_K_M.gguf".into(),
                    size_bytes: Some(4_000_000_000),
                    status: PackageFactStatus::Present,
                    value_source: PackageFactValueSource::FilesystemMetadata,
                    role: Some(PackageSizeRole::SelectedArtifact),
                }],
                diagnostics: vec![diagnostic()],
            }),
        },
        components: vec![ProcessorComponentFacts {
            kind: ProcessorComponentKind::Tokenizer,
            status: PackageFactStatus::Missing,
            relative_path: Some("tokenizer.json".into()),
            class_name: Some("PreTrainedTokenizerFast".into()),
            message: Some("Absent".into()),
        }],
        transformers: Some(TransformersPackageEvidence {
            config_status: PackageFactStatus::Present,
            config_model_type: Some("llama".into()),
            architectures: vec!["LlamaForCausalLM".into()],
            dtype: Some("bfloat16".into()),
            torch_dtype: Some("bfloat16".into()),
            auto_map: vec!["AutoModel".into()],
            processor_class: Some("LlamaProcessor".into()),
            generation_config_status: PackageFactStatus::Present,
            source_repo_id: Some("example/model".into()),
            source_revision: Some("main".into()),
            selected_files: vec!["config.json".into()],
        }),
        diffusers: Some(DiffusersPackageEvidence {
            status: PackageFactStatus::Present,
            pipeline_class: Some("FluxPipeline".into()),
            diffusers_version: Some("0.31.0".into()),
            name_or_path: Some("example/flux".into()),
            task: task_evidence(),
            family_evidence: vec![family_evidence()],
            components: vec![DiffusersComponentFacts {
                role: DiffusersComponentRole::Transformer,
                status: PackageFactStatus::Present,
                relative_path: Some("transformer".into()),
                source_library: Some("diffusers".into()),
                class_name: Some("FluxTransformer2DModel".into()),
                config_path: Some("transformer/config.json".into()),
                config_model_type: Some("flux".into()),
            }],
        }),
        gguf: Some(GgufPackageEvidence {
            status: PackageFactStatus::Present,
            architecture: Some("llama".into()),
            file_type: Some("MOSTLY_Q4_K_M".into()),
            quantization: Some("Q4_K_M".into()),
            tokenizer_model: Some("gpt2".into()),
            chat_template_present: Some(true),
            context_length: Some(8192),
            embedding_length: Some(4096),
            block_count: Some(32),
            attention_head_count: Some(32),
            task_type: Some("text-generation".into()),
            value_source: Some(PackageFactValueSource::Header),
            metadata_keys: vec!["general.architecture".into()],
            companion_artifacts: vec!["mmproj.gguf".into()],
        }),
        inspection_manifest: Some(PackageInspectionManifest {
            entries: vec![PackageInspectionManifestEntry {
                relative_path: "config.json".into(),
                size_bytes: Some(512),
                status: PackageFactStatus::Present,
                value_source: PackageFactValueSource::Config,
            }],
        }),
        task: task_evidence(),
        generation_defaults: GenerationDefaultFacts {
            status: PackageFactStatus::Present,
            source_path: Some("generation_config.json".into()),
            defaults: Some(serde_json::json!({"temperature":0.7,"stop":["</s>"],"top_k":null})),
            diagnostics: vec![diagnostic()],
        },
        custom_code: CustomCodeFacts {
            requires_custom_code: true,
            custom_code_sources: vec!["modeling_example.py".into()],
            auto_map_sources: vec!["config.json".into()],
            class_references: vec![PackageClassReference {
                kind: ProcessorComponentKind::Config,
                class_name: "ExampleConfig".into(),
                source_path: Some("configuration_example.py".into()),
            }],
            dependency_manifests: vec!["requirements.txt".into()],
        },
        backend_hints: backend_hints(),
        diagnostics: vec![diagnostic()],
    }
}

fn package_facts_summary() -> ResolvedModelPackageFactsSummary {
    ResolvedModelPackageFactsSummary {
        package_facts_contract_version: PACKAGE_FACTS_CONTRACT_VERSION,
        model_ref: pumas_model_ref(),
        artifact_kind: PackageArtifactKind::DiffusersBundle,
        entry_path: "model_index.json".into(),
        storage_kind: StorageKind::ExternalReference,
        validation_state: AssetValidationState::Valid,
        task: task_evidence(),
        backend_hints: backend_hints(),
        requires_custom_code: false,
        config_status: PackageFactStatus::Present,
        tokenizer_status: PackageFactStatus::Missing,
        processor_status: PackageFactStatus::Uninspected,
        generation_config_status: PackageFactStatus::Invalid,
        generation_defaults_status: PackageFactStatus::Unsupported,
        image_generation_family_evidence: vec![family_evidence()],
        diffusers_pipeline_class: Some("FluxPipeline".into()),
        gguf_architecture: Some("llama".into()),
        diagnostic_codes: vec!["tokenizer_missing".into()],
    }
}

fn model_metadata() -> ModelMetadata {
    ModelMetadata {
        schema_version: Some(2),
        model_id: Some("llm/example/model".into()),
        family: Some("example".into()),
        model_type: Some("llm".into()),
        official_name: Some("Example Model".into()),
        cleaned_name: Some("example-model".into()),
        tags: Some(vec!["gguf".into()]),
        base_model: Some(vec!["example/base".into()]),
        model_card: Some(
            [(
                "license".to_string(),
                serde_json::json!({"id":"apache-2.0","nested":[1.5,null,true]}),
            )]
            .into_iter()
            .collect(),
        ),
        hashes: Some(ModelHashes {
            sha256: Some("a".repeat(64)),
            blake3: None,
        }),
        notes: Some(" Exact λ notes ".into()),
        size_bytes: Some(4_000_000_000),
        match_confidence: Some(0.75),
        repo_id: Some("example/model".into()),
        selected_artifact_files: Some(vec!["model-Q4_K_M.gguf".into()]),
        storage_kind: Some(StorageKind::LibraryOwned),
        validation_state: Some(AssetValidationState::Valid),
        input_modalities: Some(vec!["text".into()]),
        requires_custom_code: Some(false),
        license_status: Some("permissive".into()),
        ..ModelMetadata::default()
    }
}

fn migration_dry_run_report() -> MigrationDryRunReport {
    MigrationDryRunReport {
        generated_at: "2026-12-01T00:00:00Z".into(),
        total_models: 2,
        move_candidates: 1,
        keep_candidates: 1,
        collision_count: 0,
        blocked_partial_count: 0,
        blocked_reference_count: 0,
        error_count: 0,
        models_with_findings: 1,
        machine_readable_report_path: Some("/library/migration-reports/dry-run.json".into()),
        human_readable_report_path: None,
        items: vec![MigrationDryRunItem {
            model_id: "llm/example/model".into(),
            target_model_id: Some("llm/example/renamed".into()),
            current_path: "/library/llm/example/model".into(),
            target_path: Some("/library/llm/example/renamed".into()),
            action: "move".into(),
            action_kind: Some("rename".into()),
            current_model_type: Some("llm".into()),
            resolved_model_type: Some("llm".into()),
            resolver_source: Some("config".into()),
            resolver_confidence: Some(0.9),
            resolver_review_reasons: vec!["ambiguous_family".into()],
            current_family: Some("example".into()),
            resolved_family: Some("example".into()),
            selected_artifact_id: Some("example/model::Q4".into()),
            selected_artifact_files: vec!["model-Q4_K_M.gguf".into()],
            selected_artifact_quant: Some("Q4_K_M".into()),
            upstream_revision: Some("main".into()),
            block_reason: None,
            metadata_needs_review: true,
            review_reasons: vec!["family".into()],
            license_status: Some("permissive".into()),
            declared_dependency_binding_count: 1,
            active_dependency_binding_count: 1,
            dependency_binding_history_count: 2,
            package_facts_cache_row_count: 1,
            package_facts_without_selected_artifact_count: 0,
            conversion_source_ref_count: 0,
            link_exclusion_count: 1,
            findings: vec!["rename".into()],
            error: None,
        }],
    }
}

fn migration_execution_report() -> MigrationExecutionReport {
    MigrationExecutionReport {
        generated_at: "2026-12-01T00:00:00Z".into(),
        completed_at: Some("2026-12-01T00:01:00Z".into()),
        resumed_from_checkpoint: false,
        checkpoint_path: "/library/migration-reports/checkpoint.json".into(),
        planned_move_count: 1,
        completed_move_count: 1,
        skipped_move_count: 0,
        error_count: 1,
        reindexed_model_count: 2,
        metadata_dir_count: 2,
        index_model_count: 2,
        index_metadata_model_count: 2,
        index_partial_download_count: 0,
        index_stale_model_count: 0,
        orphan_payload_dir_count: 1,
        orphan_payload_dirs: vec!["/library/llm/orphan".into()],
        referential_integrity_ok: false,
        referential_integrity_errors: vec!["dangling link".into()],
        machine_readable_report_path: Some("/library/migration-reports/run.json".into()),
        human_readable_report_path: Some("/library/migration-reports/run.md".into()),
        results: vec![
            MigrationExecutionItem {
                model_id: "llm/example/model".into(),
                target_model_id: "llm/example/renamed".into(),
                action: "moved".into(),
                error: None,
            },
            MigrationExecutionItem {
                model_id: "llm/example/other".into(),
                target_model_id: "llm/example/other-renamed".into(),
                action: "error".into(),
                error: Some("target exists".into()),
            },
        ],
    }
}
