//! Model-library wire types the desktop decodes (SF-01): related models,
//! package-facts snapshots, the update feed, model refs, the metadata refetch,
//! companion-file backfills, the storage scan and migration reports.
//!
//! The handlers deserialize these requests and serialize these replies, so
//! the exported declaration is the producer's own type. Requests keep the
//! camelCase aliases the handlers always accepted and, like the handlers they
//! replaced, ignore fields they do not know; the exported projection names
//! the canonical snake_case spelling the desktop sends and is closed.

use pumas_library::model_library::{
    MigrationDryRunReport, MigrationExecutionReport, MigrationReportArtifact,
};
use pumas_library::models::{HuggingFaceModel, ModelMetadata};
use serde::{Deserialize, Serialize};

/// Related models fetched when the caller names no limit.
pub(crate) const DEFAULT_RELATED_MODELS_LIMIT: usize = 25;
/// Package-facts summaries returned per snapshot page when unnamed.
pub(crate) const DEFAULT_PACKAGE_FACTS_SNAPSHOT_LIMIT: usize = 500;
/// Update-feed events returned per call when unnamed.
pub(crate) const DEFAULT_MODEL_LIBRARY_UPDATES_LIMIT: usize = 100;

/// `get_related_models` request.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct GetRelatedModelsParams {
    #[serde(alias = "modelId")]
    pub(crate) model_id: String,
    #[serde(default)]
    pub(crate) limit: Option<usize>,
}

/// `get_related_models` reply. Hugging Face search failures leave `models`
/// empty; the reply never reports one as an error.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RelatedModelsOutcome {
    success: bool,
    models: Vec<HuggingFaceModel>,
}

impl RelatedModelsOutcome {
    pub(crate) fn new(models: Vec<HuggingFaceModel>) -> Self {
        Self {
            success: true,
            models,
        }
    }
}

/// `model_package_facts_summary_snapshot` request.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ModelPackageFactsSummarySnapshotParams {
    #[serde(default)]
    pub(crate) limit: Option<usize>,
    #[serde(default)]
    pub(crate) offset: Option<usize>,
}

/// `list_model_library_updates_since` request. No cursor starts the feed from
/// its oldest retained event.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ModelLibraryUpdatesSinceParams {
    #[serde(default)]
    pub(crate) cursor: Option<String>,
    #[serde(default)]
    pub(crate) limit: Option<usize>,
}

/// `resolve_pumas_model_ref` request: a canonical model id or a local path
/// inside the library.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ResolvePumasModelRefParams {
    pub(crate) input: String,
}

/// `refetch_model_metadata_from_hf` reply: the metadata now stored.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RefetchModelMetadataOutcome {
    success: bool,
    model_id: String,
    /// The stored metadata record. The desktop treats it as a JSON object;
    /// `get_library_model_metadata` owns its typed projection.
    #[cfg_attr(
        feature = "export-contract",
        schemars(with = "serde_json::Map<String, serde_json::Value>")
    )]
    metadata: ModelMetadata,
}

impl RefetchModelMetadataOutcome {
    pub(crate) fn new(model_id: String, metadata: ModelMetadata) -> Self {
        Self {
            success: true,
            model_id,
            metadata,
        }
    }
}

/// `backfill_model_companion_files` request. `dry_run` defaults to true:
/// fetching and writing must be asked for.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct BackfillModelCompanionFilesParams {
    #[serde(alias = "modelId")]
    pub(crate) model_id: String,
    #[serde(default, alias = "dryRun")]
    pub(crate) dry_run: Option<bool>,
}

/// `remove_model_prepared_files` request: one set of a model's prepared
/// files, as `get_model_prepared_files` lists it (its runtime and id).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RemoveModelPreparedFilesParams {
    pub(crate) model_id: String,
    pub(crate) provider: pumas_library::models::RuntimeProviderId,
    pub(crate) set_id: String,
}

/// `backfill_library_companion_files` request; `dry_run` defaults to true.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct BackfillLibraryCompanionFilesParams {
    #[serde(default, alias = "dryRun")]
    pub(crate) dry_run: Option<bool>,
}

/// `scan_shared_storage` reply: the model index rebuilt from the metadata
/// files on disk.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct SharedStorageScanOutcome {
    success: bool,
    result: SharedStorageScanCounts,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct SharedStorageScanCounts {
    models_found: usize,
    scanned: usize,
    indexed: usize,
}

impl SharedStorageScanOutcome {
    /// Every model whose metadata was read is indexed.
    pub(crate) fn indexed(count: usize) -> Self {
        Self {
            success: true,
            result: SharedStorageScanCounts {
                models_found: count,
                scanned: count,
                indexed: count,
            },
        }
    }
}

/// `generate_model_migration_dry_run_report` reply.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct MigrationDryRunOutcome {
    success: bool,
    report: MigrationDryRunReport,
}

impl MigrationDryRunOutcome {
    pub(crate) fn new(report: MigrationDryRunReport) -> Self {
        Self {
            success: true,
            report,
        }
    }
}

/// `execute_model_migration` reply.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct MigrationExecutionOutcome {
    success: bool,
    report: MigrationExecutionReport,
}

impl MigrationExecutionOutcome {
    pub(crate) fn new(report: MigrationExecutionReport) -> Self {
        Self {
            success: true,
            report,
        }
    }
}

/// `list_model_migration_reports` reply, in the report index's order.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct MigrationReportsOutcome {
    success: bool,
    reports: Vec<MigrationReportArtifact>,
}

impl MigrationReportsOutcome {
    pub(crate) fn new(reports: Vec<MigrationReportArtifact>) -> Self {
        Self {
            success: true,
            reports,
        }
    }
}

/// `delete_model_migration_report` request.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct DeleteModelMigrationReportParams {
    #[serde(alias = "reportPath")]
    pub(crate) report_path: String,
}

/// `delete_model_migration_report` reply: whether an indexed report was
/// removed.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct MigrationReportDeletedOutcome {
    success: bool,
    removed: bool,
}

impl MigrationReportDeletedOutcome {
    pub(crate) const fn new(removed: bool) -> Self {
        Self {
            success: true,
            removed,
        }
    }
}

/// `prune_model_migration_reports` request. A negative `keep_latest` is
/// refused by the handler with its own reason; the export declares the
/// minimum.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct PruneModelMigrationReportsParams {
    #[serde(alias = "keepLatest")]
    pub(crate) keep_latest: i64,
}

/// `prune_model_migration_reports` reply.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct MigrationReportsPrunedOutcome {
    success: bool,
    removed: usize,
    kept: usize,
}

impl MigrationReportsPrunedOutcome {
    pub(crate) const fn new(removed: usize, kept: usize) -> Self {
        Self {
            success: true,
            removed,
            kept,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, to_value};

    // The typed replies replaced `json!` literals; their wire is unchanged.
    #[test]
    fn typed_replies_keep_the_previous_wire() {
        assert_eq!(
            to_value(SharedStorageScanOutcome::indexed(3)).unwrap(),
            json!({"success":true,"result":{"modelsFound":3,"scanned":3,"indexed":3}})
        );
        assert_eq!(
            to_value(RelatedModelsOutcome::new(Vec::new())).unwrap(),
            json!({"success":true,"models":[]})
        );
        let metadata = ModelMetadata {
            model_id: Some("llm/example/model".into()),
            ..ModelMetadata::default()
        };
        assert_eq!(
            to_value(RefetchModelMetadataOutcome::new(
                "llm/example/model".into(),
                metadata.clone()
            ))
            .unwrap(),
            json!({"success":true,"model_id":"llm/example/model","metadata":to_value(&metadata).unwrap()})
        );
        assert_eq!(
            to_value(MigrationDryRunOutcome::new(MigrationDryRunReport::default())).unwrap(),
            json!({"success":true,"report":to_value(MigrationDryRunReport::default()).unwrap()})
        );
        assert_eq!(
            to_value(MigrationExecutionOutcome::new(
                MigrationExecutionReport::default()
            ))
            .unwrap(),
            json!({"success":true,"report":to_value(MigrationExecutionReport::default()).unwrap()})
        );
        assert_eq!(
            to_value(MigrationReportsOutcome::new(vec![
                MigrationReportArtifact::default()
            ]))
            .unwrap(),
            json!({"success":true,"reports":[to_value(MigrationReportArtifact::default()).unwrap()]})
        );
        assert_eq!(
            to_value(MigrationReportDeletedOutcome::new(true)).unwrap(),
            json!({"success":true,"removed":true})
        );
        assert_eq!(
            to_value(MigrationReportsPrunedOutcome::new(2, 3)).unwrap(),
            json!({"success":true,"removed":2,"kept":3})
        );
    }

    // The handlers these requests replaced read camelCase aliases and
    // ignored unknown fields; both still hold.
    #[test]
    fn requests_keep_the_previous_aliases_and_ignore_unknown_fields() {
        let related: GetRelatedModelsParams =
            serde_json::from_value(json!({"modelId":"llm/a","limit":3,"unknown":true})).unwrap();
        assert_eq!(
            (related.model_id.as_str(), related.limit),
            ("llm/a", Some(3))
        );
        let backfill: BackfillModelCompanionFilesParams =
            serde_json::from_value(json!({"modelId":"llm/a","dryRun":false})).unwrap();
        assert_eq!(backfill.dry_run, Some(false));
        let library: BackfillLibraryCompanionFilesParams =
            serde_json::from_value(json!({})).unwrap();
        assert_eq!(library.dry_run, None);
        let delete: DeleteModelMigrationReportParams =
            serde_json::from_value(json!({"reportPath":"/reports/a.json"})).unwrap();
        assert_eq!(delete.report_path, "/reports/a.json");
        let prune: PruneModelMigrationReportsParams =
            serde_json::from_value(json!({"keepLatest":-1})).unwrap();
        assert_eq!(prune.keep_latest, -1);
        let updates: ModelLibraryUpdatesSinceParams =
            serde_json::from_value(json!({"cursor":null,"limit":100})).unwrap();
        assert_eq!((updates.cursor, updates.limit), (None, Some(100)));
        assert!(serde_json::from_value::<GetRelatedModelsParams>(json!({"limit":3})).is_err());
        assert!(serde_json::from_value::<GetRelatedModelsParams>(
            json!({"model_id":"a","limit":-1})
        )
        .is_err());
    }
}
