//! Companion files of library models: the stored model card, license and
//! code (a read projection for display), and the backfill that fetches the
//! ones a model is missing.
//!
//! The backfill never fetches weights and never writes identity fields
//! (`selected_artifact_id`, `selected_artifact_files`, `expected_files`,
//! `upstream_revision`) or the model directory name.

use super::card_media::ArrivingCompanions;
use crate::model_library::card_assets::{card_assets, open_card_asset, OpenedCardAsset};
use crate::model_library::companion_files::{
    custom_code_sources, document_format, model_files, names_custom_code, record_repository_rename,
    scan_companions, sha256_of_file, CompanionInventory, CompanionKind, CompanionRecord,
    CompanionSource,
};
use crate::model_library::model_card::{split_card, CardRepository};
use crate::model_library::{
    companion_plan_key, place_companions, CompanionBackfillTarget, CompanionFetchPlan,
    CompanionPlanOutcome, DownloadDestinationRoot, HuggingFaceClient, LocalWeight, MetadataRewrite,
    ModelLibrary, RootExecutionGrant, COMPANION_STAGE_PREFIX, HF_HUB_BASE, TEMP_IMPORT_PREFIX,
};
use crate::models::{
    CompanionBackfillFile, CompanionBackfillModelReport, CompanionBackfillOutcome,
    CompanionBackfillReason, CompanionBackfillReport, CompanionMetadataChange,
    CompanionMetadataChangeKind, MetadataArtifactRef, ModelCardAssetKind, ModelCardAssetRefusal,
    ModelCardAssetRefusalCode, ModelCardAssetUse, ModelCodeFile, ModelDocument,
    ModelDocumentFormat, ModelDocumentsResponse, ModelMetadata, StorageKind,
};
use crate::{PumasApi, PumasError, Result};
use futures::StreamExt;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

impl PumasApi {
    /// The model card, license documents and code stored with a library
    /// model, read from its directory. Code is listed for inspection only.
    pub async fn get_model_documents(&self, model_id: &str) -> Result<ModelDocumentsResponse> {
        let primary = self.try_primary()?;
        let library = primary.model_library.clone();
        let model_dir = existing_model_dir(&library, model_id).await?;
        let model_id = model_id.to_string();
        tokio::task::spawn_blocking(move || model_documents(&library, &model_id, &model_dir))
            .await
            .map_err(|error| PumasError::Other(format!("Model document read failed: {error}")))?
    }

    /// Open a file that a library model's card embeds, for reading. The
    /// asset is looked up in the stored card every time, so nothing else in
    /// the model's folder can be read this way.
    pub async fn open_model_card_asset(
        &self,
        model_id: &str,
        asset_id: &str,
    ) -> Result<std::result::Result<OpenedCardAsset, ModelCardAssetRefusal>> {
        let primary = self.try_primary()?;
        let library = primary.model_library.clone();
        let model_dir = match existing_model_dir(&library, model_id).await {
            Ok(model_dir) => model_dir,
            Err(PumasError::ModelNotFound { model_id }) => {
                return Ok(Err(ModelCardAssetRefusal {
                    code: ModelCardAssetRefusalCode::ModelNotFound,
                    message: format!("The library has no model {model_id}"),
                }))
            }
            Err(error) => return Err(error),
        };
        let asset_id = asset_id.to_string();
        tokio::task::spawn_blocking(move || {
            let metadata = library.load_metadata(&model_dir)?.unwrap_or_default();
            let inventory = scan_companions(&model_dir)?;
            let documents = inventory
                .model_card()
                .into_iter()
                .chain(inventory.of_kind(CompanionKind::License))
                .map(|document| document.path.as_str())
                .filter(|path| document_format(path) == ModelDocumentFormat::Markdown)
                .collect::<Vec<_>>();
            open_card_asset(
                &model_dir,
                &documents,
                CardRepository::of(&metadata, HF_HUB_BASE).as_ref(),
                &asset_id,
            )
        })
        .await
        .map_err(|error| PumasError::Other(format!("Model card asset read failed: {error}")))?
    }

    /// Fetch the model card, license, code and metadata files one library
    /// model is missing, at the model's recorded revision, and record them in
    /// its metadata. With `dry_run`, report the files that would be fetched
    /// and the metadata changes that recording them would make, without
    /// storing or writing anything; only the planned card, license and root
    /// `config.json`, whose content determines those changes, are read into
    /// memory.
    pub async fn backfill_model_companion_files(
        &self,
        model_id: &str,
        dry_run: bool,
    ) -> Result<CompanionBackfillReport> {
        let primary = self.try_primary()?;
        existing_model_dir(&primary.model_library, model_id).await?;
        let planned = plan_one(
            primary.model_library.clone(),
            primary.hf_client.clone(),
            model_id.to_string(),
        )
        .await;
        // A dry run changes nothing, so it never holds the library root.
        let _activity = (!dry_run).then(|| {
            crate::model_library::library_activity::begin_on(
                crate::model_library::library_activity::LibraryActivity::CompanionBackfill,
                &primary.model_library,
            )
        });
        let report = backfill_one(primary, planned, dry_run).await;
        Ok(CompanionBackfillReport::from_models(dry_run, vec![report]))
    }

    /// Backfill every library model. Planning (revision and tree reads) runs
    /// with bounded concurrency; fetching and placement stay one model at a
    /// time. Models that cannot be backfilled are reported as skipped with a
    /// reason; one failure does not stop the rest. A real run then removes
    /// the staged transfers that existed before it and that no current plan
    /// can resume or reuse.
    pub async fn backfill_library_companion_files(
        &self,
        dry_run: bool,
    ) -> Result<CompanionBackfillReport> {
        let primary = self.try_primary()?;
        // Only stages present before planning are candidates: a stage this
        // run, or a concurrent single-model backfill, creates is never stale.
        let stages_before = if dry_run {
            BTreeSet::new()
        } else {
            let root = primary.model_library.library_root().to_path_buf();
            tokio::task::spawn_blocking(move || stage_names(&root, COMPANION_STAGE_PREFIX))
                .await
                .map_err(|error| {
                    PumasError::Other(format!("Companion stage listing failed: {error}"))
                })??
        };
        let mut model_ids = primary
            .model_library
            .list_models()
            .await?
            .into_iter()
            .filter(|record| !record.files_missing())
            .map(|record| record.id)
            .collect::<Vec<_>>();
        model_ids.sort();
        let library = primary.model_library.clone();
        let client = primary.hf_client.clone();
        let plans = futures::stream::iter(model_ids)
            .map(|model_id| plan_one(library.clone(), client.clone(), model_id))
            .buffered(crate::config::NetworkConfig::HF_METADATA_REQUEST_CONCURRENCY)
            .collect::<Vec<_>>()
            .await;
        let claimed = plans
            .iter()
            .filter_map(|planned| {
                let (_, plan) = planned.fetch.as_ref()?;
                (!plan.files.is_empty()).then(|| companion_plan_key(&planned.report.model_id, plan))
            })
            .collect::<BTreeSet<_>>();
        // A dry run changes nothing, so it never holds the library root.
        let _activity = (!dry_run).then(|| {
            crate::model_library::library_activity::begin_on(
                crate::model_library::library_activity::LibraryActivity::CompanionBackfill,
                &primary.model_library,
            )
        });
        let mut reports = Vec::with_capacity(plans.len());
        for planned in plans {
            reports.push(backfill_one(primary, planned, dry_run).await);
        }
        let mut report = CompanionBackfillReport::from_models(dry_run, reports);
        if let (false, Some(client)) = (stages_before.is_empty(), &primary.hf_client) {
            remove_stale_stages(client, stages_before, &claimed, &mut report).await;
        }
        Ok(report)
    }
}

/// Names (without the import prefix) of the import stages in the library
/// root that start with `prefix`. Blocking.
pub(super) fn stage_names(library_root: &Path, prefix: &str) -> Result<BTreeSet<String>> {
    let prefix = format!("{TEMP_IMPORT_PREFIX}{prefix}");
    let entries = match std::fs::read_dir(library_root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => return Err(PumasError::io_with_path(error, library_root)),
    };
    let mut names = BTreeSet::new();
    for entry in entries {
        let name = entry
            .map_err(|error| PumasError::io_with_path(error, library_root))?
            .file_name();
        if let Some(name) = name.to_str().filter(|name| name.starts_with(&prefix)) {
            names.insert(name[TEMP_IMPORT_PREFIX.len()..].to_string());
        }
    }
    Ok(names)
}

/// Remove the stages in `candidates` that no current plan (`claimed`
/// operation keys) can resume or reuse, and report the count and failures.
async fn remove_stale_stages(
    client: &HuggingFaceClient,
    candidates: BTreeSet<String>,
    claimed: &BTreeSet<String>,
    report: &mut CompanionBackfillReport,
) {
    let kept = match client.claimed_companion_stages(claimed) {
        Ok(kept) => kept,
        Err(error) => {
            // Without the attempt records nothing can be shown to be stale.
            report
                .stale_stage_errors
                .push(format!("Companion stages were not checked: {error}"));
            return;
        }
    };
    for name in candidates.difference(&kept) {
        match client.remove_companion_stage(name).await {
            Ok(true) => report.stale_stages_removed += 1,
            Ok(false) => {}
            Err(error) => {
                tracing::warn!("Failed to remove stale companion stage {name}: {error}");
                report.stale_stage_errors.push(format!("{name}: {error}"));
            }
        }
    }
}

async fn existing_model_dir(library: &Arc<ModelLibrary>, model_id: &str) -> Result<PathBuf> {
    if library.get_model(model_id).await?.is_none() {
        return Err(PumasError::ModelNotFound {
            model_id: model_id.to_string(),
        });
    }
    Ok(library.library_root().join(model_id))
}

fn read_document(
    model_dir: &Path,
    path: &str,
    size_bytes: u64,
    recorded: Option<&MetadataArtifactRef>,
    repository: Option<&CardRepository>,
) -> Result<ModelDocument> {
    let bytes = std::fs::read(model_dir.join(path))?;
    let recorded = recorded.filter(|artifact| artifact.path.as_deref() == Some(path));
    let content = String::from_utf8_lossy(&bytes).into_owned();
    let format = document_format(path);
    let (body, front_matter, front_matter_error, assets) = match format {
        ModelDocumentFormat::Text => (None, None, None, Vec::new()),
        ModelDocumentFormat::Markdown => {
            let card = split_card(&content);
            let assets = card_assets(model_dir, path, card.body, repository)?;
            (
                Some(card.body.to_string()),
                card.front_matter,
                card.front_matter_error,
                assets,
            )
        }
    };
    Ok(ModelDocument {
        path: path.to_string(),
        size_bytes,
        sha256: recorded.and_then(|artifact| artifact.sha256.clone()),
        source_url: recorded.and_then(|artifact| artifact.source_url.clone()),
        content,
        format,
        body,
        front_matter,
        front_matter_error,
        assets,
    })
}

fn model_documents(
    library: &ModelLibrary,
    model_id: &str,
    model_dir: &Path,
) -> Result<ModelDocumentsResponse> {
    let metadata = library.load_metadata(model_dir)?.unwrap_or_default();
    let inventory = scan_companions(model_dir)?;
    let repository = CardRepository::of(&metadata, HF_HUB_BASE);
    let model_card = inventory
        .model_card()
        .map(|card| {
            read_document(
                model_dir,
                &card.path,
                card.size_bytes,
                metadata.model_card_artifact.as_ref(),
                repository.as_ref(),
            )
        })
        .transpose()?;
    let library_owned = metadata.storage_kind != Some(StorageKind::ExternalReference);
    let card_media_missing = library_owned
        && model_card
            .iter()
            .flat_map(|card| &card.assets)
            .any(|asset| {
                asset.used_as != ModelCardAssetUse::Link
                    && asset.kind != ModelCardAssetKind::Stored
                    && asset.url.is_some()
            });
    let primary_license = inventory.license().map(|license| license.path.clone());
    let mut licenses = inventory
        .of_kind(CompanionKind::License)
        .map(|license| {
            read_document(
                model_dir,
                &license.path,
                license.size_bytes,
                metadata.license_artifact.as_ref(),
                repository.as_ref(),
            )
        })
        .collect::<Result<Vec<_>>>()?;
    licenses.sort_by_key(|license| Some(&license.path) != primary_license.as_ref());
    Ok(ModelDocumentsResponse {
        model_id: model_id.to_string(),
        model_card,
        licenses,
        code_files: inventory
            .of_kind(CompanionKind::Code)
            .map(|file| ModelCodeFile {
                path: file.path.clone(),
                size_bytes: file.size_bytes,
            })
            .collect(),
        requires_custom_code: metadata.requires_custom_code == Some(true)
            || names_custom_code(&inventory),
        custom_code_sources: custom_code_sources(
            metadata.custom_code_sources.as_deref(),
            &inventory,
        ),
        backfill_available: metadata.repo_id.is_some() && library_owned,
        card_media_missing,
    })
}

fn report(model_id: &str, outcome: CompanionBackfillOutcome) -> CompanionBackfillModelReport {
    CompanionBackfillModelReport {
        model_id: model_id.to_string(),
        outcome,
        reason: None,
        message: None,
        repo_id: None,
        revision: None,
        revision_binding: None,
        files: Vec::new(),
        moved_to: None,
        metadata_changes: Vec::new(),
        root_wait_ms: None,
        card_media: None,
    }
}

/// The reason for a backfill error that is not a Hub refusal. A gated
/// repository serves its metadata to anyone and refuses only its files, so a
/// file request answered 401 or 403 (reported by acquisition as
/// `DownloadFailed` with message `HTTP {status}`) is an access refusal.
fn failure_reason(error: &PumasError) -> CompanionBackfillReason {
    match error {
        PumasError::DownloadFailed { message, .. }
            if ["HTTP 401", "HTTP 403"]
                .iter()
                .any(|status| message.starts_with(status)) =>
        {
            CompanionBackfillReason::Unauthorized
        }
        PumasError::Network { .. }
        | PumasError::Timeout(_)
        | PumasError::RateLimited { .. }
        | PumasError::CircuitBreakerOpen { .. }
        | PumasError::DownloadFailed { .. } => CompanionBackfillReason::HubUnavailable,
        PumasError::DownloadRootBusy => CompanionBackfillReason::ModelBusy,
        PumasError::Validation { field, .. } if field == "model_library.mutation" => {
            CompanionBackfillReason::ModelBusy
        }
        PumasError::Validation { field, .. } if field == "companion_files.integrity" => {
            CompanionBackfillReason::IntegrityMismatch
        }
        _ => CompanionBackfillReason::LocalFailure,
    }
}

fn failure_outcome(reason: CompanionBackfillReason) -> CompanionBackfillOutcome {
    if reason == CompanionBackfillReason::ModelBusy {
        CompanionBackfillOutcome::Skipped
    } else {
        CompanionBackfillOutcome::Failed
    }
}

/// The top-level `metadata.json` fields a rewrite fills, changes or
/// removes. A null value counts as absent.
fn metadata_changes(rewrite: Option<&MetadataRewrite>) -> Vec<CompanionMetadataChange> {
    let Some(rewrite) = rewrite else {
        return Vec::new();
    };
    let empty = serde_json::Map::new();
    let before = rewrite
        .before
        .as_ref()
        .and_then(serde_json::Value::as_object)
        .unwrap_or(&empty);
    let after = rewrite.after.as_object().unwrap_or(&empty);
    let value = |map: &serde_json::Map<String, serde_json::Value>, key: &str| {
        map.get(key).filter(|value| !value.is_null()).cloned()
    };
    before
        .keys()
        .chain(after.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter_map(|field| {
            let (before, after) = (value(before, field), value(after, field));
            let kind = match (&before, &after) {
                (None, Some(_)) => CompanionMetadataChangeKind::Fill,
                (Some(_), None) => CompanionMetadataChangeKind::Remove,
                (Some(old), Some(new)) if old != new => CompanionMetadataChangeKind::Change,
                _ => return None,
            };
            Some(CompanionMetadataChange {
                field: field.clone(),
                kind,
                before,
                after,
            })
        })
        .collect()
}

fn refused(
    mut report: CompanionBackfillModelReport,
    outcome: CompanionBackfillOutcome,
    reason: CompanionBackfillReason,
    message: impl Into<String>,
) -> CompanionBackfillModelReport {
    report.outcome = outcome;
    report.reason = Some(reason);
    report.message = Some(message.into());
    report
}

/// What the backfill reads from one model directory. Blocking.
struct LocalModelState {
    metadata: ModelMetadata,
    weights: Vec<LocalWeight>,
    present: BTreeSet<String>,
}

/// The stored weights that scope the backfill, with recorded digests. The
/// whole-model SHA-256 in `hashes` describes the primary (largest) weight.
/// `owns_digest(path, sha256)` says whether a stored file has that digest; it
/// settles which file a whole-model digest belongs to when a record may
/// predate the safe-format ranking of primary files.
fn local_weights(
    metadata: &ModelMetadata,
    files: &[(String, u64)],
    owns_digest: &dyn Fn(&str, &str) -> bool,
) -> Vec<LocalWeight> {
    let selected = metadata
        .selected_artifact_files
        .clone()
        .or_else(|| metadata.expected_files.clone())
        .map(|paths| paths.into_iter().collect::<BTreeSet<_>>());
    let mut weights = files
        .iter()
        .filter(|(path, _)| crate::model_library::sharding::is_weight_file(path))
        .filter(|(path, _)| {
            selected
                .as_ref()
                .is_none_or(|selected| selected.contains(path))
        })
        .map(|(path, size)| LocalWeight {
            path: path.clone(),
            size: *size,
            sha256: metadata
                .files
                .as_ref()
                .and_then(|entries| entries.iter().find(|entry| entry.name == *path))
                .and_then(|entry| entry.sha256.clone())
                .filter(|sha256| !sha256.is_empty()),
        })
        .collect::<Vec<_>>();
    let whole_model_sha256 = metadata
        .hashes
        .as_ref()
        .and_then(|hashes| hashes.sha256.clone())
        .filter(|sha256| !sha256.is_empty());
    if let Some(sha256) = whole_model_sha256 {
        // The record's digest belongs to its primary file. A record written
        // before safe formats outranked pickle hashed its largest file; when
        // the two differ, the stored files decide which one it is.
        let ranked = weights
            .iter()
            .enumerate()
            .max_by(|(_, left), (_, right)| {
                crate::model_library::primary_file_key(&left.path, left.size)
                    .cmp(&crate::model_library::primary_file_key(
                        &right.path,
                        right.size,
                    ))
                    .then(right.path.cmp(&left.path))
            })
            .map(|(index, _)| index);
        let largest = weights
            .iter()
            .enumerate()
            .max_by(|(_, left), (_, right)| {
                left.size.cmp(&right.size).then(right.path.cmp(&left.path))
            })
            .map(|(index, _)| index);
        let owner = match (ranked, largest) {
            (Some(ranked), Some(largest))
                if ranked != largest && !owns_digest(&weights[ranked].path, &sha256) =>
            {
                Some(largest)
            }
            (ranked, _) => ranked,
        };
        if let Some(owner) = owner {
            weights[owner].sha256.get_or_insert(sha256);
        }
    }
    weights.sort_by(|left, right| left.path.cmp(&right.path));
    weights
}

fn read_local_state(library: &ModelLibrary, model_dir: &Path) -> Result<Option<LocalModelState>> {
    let Some(metadata) = library.load_metadata(model_dir)? else {
        return Ok(None);
    };
    let files = model_files(model_dir)?;
    let weights = local_weights(&metadata, &files, &|path, sha256| {
        sha256_of_file(&model_dir.join(path))
            .is_ok_and(|actual| actual.eq_ignore_ascii_case(sha256))
    });
    Ok(Some(LocalModelState {
        metadata,
        weights,
        present: files.into_iter().map(|(path, _)| path).collect(),
    }))
}

fn selects_whole_repository(metadata: &ModelMetadata) -> bool {
    metadata
        .selected_artifact_id
        .as_deref()
        .is_some_and(|id| id.contains("__full_repo") || id.contains("__bundle_"))
}

/// A model's read-only planning result.
struct PlannedModel {
    report: CompanionBackfillModelReport,
    model_dir: PathBuf,
    fetch: Option<(Arc<HuggingFaceClient>, CompanionFetchPlan)>,
}

/// Read local state and plan against the Hub. Read-only; never errors: a
/// model that cannot be planned carries its skip or failure in the report.
async fn plan_one(
    library: Arc<ModelLibrary>,
    client: Option<Arc<HuggingFaceClient>>,
    model_id: String,
) -> PlannedModel {
    let model_dir = library.library_root().join(&model_id);
    let finished = |report| PlannedModel {
        report,
        model_dir: model_dir.clone(),
        fetch: None,
    };
    let base = report(&model_id, CompanionBackfillOutcome::Skipped);
    let state = {
        let library = library.clone();
        let model_dir = model_dir.clone();
        tokio::task::spawn_blocking(move || read_local_state(&library, &model_dir)).await
    };
    let state = match state {
        Ok(Ok(Some(state))) => state,
        Ok(Ok(None)) => {
            return finished(refused(
                base,
                CompanionBackfillOutcome::Failed,
                CompanionBackfillReason::MetadataUnavailable,
                "The model has no metadata.json",
            ))
        }
        Ok(Err(error)) => {
            return finished(refused(
                base,
                CompanionBackfillOutcome::Failed,
                CompanionBackfillReason::MetadataUnavailable,
                error.to_string(),
            ))
        }
        Err(error) => {
            return finished(refused(
                base,
                CompanionBackfillOutcome::Failed,
                CompanionBackfillReason::MetadataUnavailable,
                error.to_string(),
            ))
        }
    };
    let Some(repo_id) = state.metadata.repo_id.clone() else {
        return finished(refused(
            base,
            CompanionBackfillOutcome::Skipped,
            CompanionBackfillReason::NoRepoId,
            "The model records no Hugging Face repository (a local import)",
        ));
    };
    let mut base = base;
    base.repo_id = Some(repo_id.clone());
    if state.metadata.storage_kind == Some(StorageKind::ExternalReference) {
        return finished(refused(
            base,
            CompanionBackfillOutcome::Skipped,
            CompanionBackfillReason::NotLibraryOwned,
            "The model's files live outside the library",
        ));
    }
    let Some(client) = client else {
        return finished(refused(
            base,
            CompanionBackfillOutcome::Failed,
            CompanionBackfillReason::HubUnavailable,
            "The Hugging Face client is not configured",
        ));
    };
    let target = CompanionBackfillTarget {
        repo_id,
        recorded_revision: state.metadata.upstream_revision.clone(),
        whole_repository: selects_whole_repository(&state.metadata),
        weights: state.weights,
        model_dir: model_dir.clone(),
        present: state.present,
    };
    let plan = match client.plan_companion_backfill(&target).await {
        Ok(CompanionPlanOutcome::Ready(plan)) => plan,
        Ok(CompanionPlanOutcome::Skipped {
            reason,
            message,
            moved_to,
        }) => {
            base.moved_to = moved_to;
            return finished(refused(
                base,
                CompanionBackfillOutcome::Skipped,
                reason,
                message,
            ));
        }
        Err(error) => {
            let reason = failure_reason(&error);
            return finished(refused(
                base,
                failure_outcome(reason),
                reason,
                error.to_string(),
            ));
        }
    };
    base.moved_to = plan.moved_to.clone();
    base.revision = Some(plan.revision.as_str().to_string());
    base.revision_binding = Some(plan.binding);
    base.files = plan
        .files
        .iter()
        .map(|file| CompanionBackfillFile {
            path: file.path.clone(),
            kind: file.kind.as_str().to_string(),
            size_bytes: file.size,
        })
        .collect();
    base.outcome = if base.files.is_empty() {
        CompanionBackfillOutcome::UpToDate
    } else {
        CompanionBackfillOutcome::Planned
    };
    PlannedModel {
        report: base,
        model_dir: model_dir.clone(),
        fetch: Some((client, plan)),
    }
}

/// Backfill one planned model: its companion files, then the media its card
/// embeds, which does not depend on how the companion files went.
async fn backfill_one(
    primary: &super::state::PrimaryState,
    planned: PlannedModel,
    dry_run: bool,
) -> CompanionBackfillModelReport {
    let mut card = None;
    let mut report = execute(&primary.model_library, planned, dry_run, &mut card).await;
    if report.reason == Some(CompanionBackfillReason::NotLibraryOwned) {
        return report;
    }
    let arriving = dry_run.then(|| ArrivingCompanions {
        card,
        paths: report.files.iter().map(|file| file.path.clone()).collect(),
    });
    report.card_media = Some(
        primary
            .card_media
            .save(
                &primary.model_library,
                primary.hf_client.as_deref(),
                &report.model_id,
                arriving,
                dry_run,
            )
            .await,
    );
    report
}

/// Report a dry run, or fetch, place and record one planned model. A dry run
/// puts the text of a card it read from the Hub into `arriving_card`.
async fn execute(
    library: &Arc<ModelLibrary>,
    planned: PlannedModel,
    dry_run: bool,
    arriving_card: &mut Option<(String, String)>,
) -> CompanionBackfillModelReport {
    let PlannedModel {
        mut report,
        model_dir,
        fetch,
    } = planned;
    let Some((client, plan)) = fetch else {
        return report;
    };
    // The Hub redirected the recorded repository and the model's identity was
    // confirmed there: the record follows it, keeping the old ID as an alias.
    let rename = plan
        .moved_to
        .clone()
        .and_then(|moved_to| report.repo_id.clone().map(|from| (from, moved_to)));
    // Nothing to fetch: the model is up to date, and only a rename is recorded.
    if plan.files.is_empty() {
        if let Some(rename) = rename {
            match record_rename_only(library, &model_dir, rename, dry_run).await {
                Ok(changes) => report.metadata_changes = changes,
                Err(message) => report.message = Some(message),
            }
        }
        return report;
    }
    let source = CompanionSource {
        repo_id: plan.repo_id.clone(),
        revision: plan.revision.as_str().to_string(),
    };
    let result = if dry_run {
        preview_record(
            library,
            &client,
            &model_dir,
            &plan,
            source,
            rename,
            arriving_card,
        )
        .await
        .map(|recorded| (None, recorded))
    } else {
        let model_id = report.model_id.clone();
        let mut root_wait = None;
        let result = fetch_and_record(
            library,
            &client,
            &model_id,
            &model_dir,
            &plan,
            source,
            rename,
            &mut root_wait,
        )
        .await
        .map(|(placed, recorded)| (Some(placed), recorded));
        report.root_wait_ms =
            root_wait.map(|waited| u64::try_from(waited.as_millis()).unwrap_or(u64::MAX));
        result
    };
    match result {
        Ok((placed, recorded)) => {
            if let Some(placed) = placed {
                report.outcome = if placed.is_empty() {
                    CompanionBackfillOutcome::UpToDate
                } else {
                    CompanionBackfillOutcome::Fetched
                };
                report.files.retain(|file| placed.contains(&file.path));
            }
            match recorded {
                Ok(changes) => report.metadata_changes = changes,
                Err(message) => report.message = Some(message),
            }
            report
        }
        Err((reason, message)) => {
            report.files.clear();
            refused(report, failure_outcome(reason), reason, message)
        }
    }
}

/// Record only that the recorded repository moved, for a model whose
/// companions are already stored. A dry run reports the change it would make.
async fn record_rename_only(
    library: &Arc<ModelLibrary>,
    model_dir: &Path,
    (from, to): (String, String),
    dry_run: bool,
) -> std::result::Result<Vec<CompanionMetadataChange>, String> {
    let rename = move |metadata: &mut ModelMetadata| {
        record_repository_rename(metadata, &from, &to);
    };
    let rewrite = if dry_run {
        library.preview_metadata_update(model_dir, rename).await
    } else {
        let rewrite = library.update_metadata_reporting(model_dir, rename).await;
        if rewrite.is_ok() {
            library
                .index_model_dir(model_dir)
                .await
                .map_err(|error| unrecorded(dry_run, &error))?;
        }
        rewrite
    };
    rewrite
        .map(|rewrite| metadata_changes(rewrite.as_ref()))
        .map_err(|error| unrecorded(dry_run, &error))
}

/// Why a model's backfill stopped.
type Failure = (CompanionBackfillReason, String);

/// The metadata changes recorded, or why the stored files could not be
/// recorded. Recording is best effort: the files stay stored either way.
type Recorded = std::result::Result<Vec<CompanionMetadataChange>, String>;

fn failed(error: PumasError) -> Failure {
    (failure_reason(&error), error.to_string())
}

fn metadata_failed(error: PumasError) -> Failure {
    (
        CompanionBackfillReason::MetadataUnavailable,
        error.to_string(),
    )
}

fn join_failed(error: tokio::task::JoinError) -> Failure {
    (
        CompanionBackfillReason::LocalFailure,
        format!("Companion backfill task failed: {error}"),
    )
}

fn unrecorded(dry_run: bool, error: &PumasError) -> String {
    let verb = if dry_run { "would fail" } else { "failed" };
    format!("The companion files are stored, but recording them in the model's metadata {verb}: {error}")
}

/// The companion record for `model_dir` holding `inventory`, with card and
/// license digests from `sha256_of`. `None` when the model has no metadata.
/// The dry run and the real run both record through this. Blocking.
fn prepare_record(
    library: &ModelLibrary,
    model_dir: &Path,
    inventory: CompanionInventory,
    source: &CompanionSource,
    sha256_of: &dyn Fn(&str) -> Result<String>,
) -> Result<Option<CompanionRecord>> {
    let Some(metadata) = library.load_metadata(model_dir)? else {
        return Ok(None);
    };
    CompanionRecord::prepare_with(&metadata, inventory, Some(source), sha256_of).map(Some)
}

/// Dry run: compute the metadata the real run would record, over the stored
/// files plus the planned ones, without storing or writing anything. The
/// planned card, license and root `config.json` are read into memory and
/// verified, because their content determines the record; the commit is
/// immutable, so the real run stores the same bytes.
async fn preview_record(
    library: &Arc<ModelLibrary>,
    client: &HuggingFaceClient,
    model_dir: &Path,
    plan: &CompanionFetchPlan,
    source: CompanionSource,
    rename: Option<(String, String)>,
    arriving_card: &mut Option<(String, String)>,
) -> std::result::Result<Recorded, Failure> {
    let scan_dir = model_dir.to_path_buf();
    let present = match tokio::task::spawn_blocking(move || scan_companions(&scan_dir))
        .await
        .map_err(join_failed)?
    {
        Ok(present) => present,
        Err(error) => return Ok(Err(unrecorded(true, &error))),
    };
    let added = plan
        .files
        .iter()
        .map(|file| (file.path.clone(), file.size))
        .collect::<Vec<_>>();
    let layout = present.clone().with_added(added.clone(), None);
    let planned = plan
        .files
        .iter()
        .map(|file| file.path.as_str())
        .collect::<BTreeSet<_>>();
    let content_paths = [
        layout.model_card().map(|card| card.path.as_str()),
        layout.license().map(|license| license.path.as_str()),
        Some("config.json"),
    ]
    .into_iter()
    .flatten()
    .filter(|path| planned.contains(path))
    .map(str::to_string)
    .collect::<BTreeSet<_>>();
    let card = layout
        .model_card()
        .map(|card| card.path.clone())
        .filter(|path| content_paths.contains(path));
    let keep = card
        .iter()
        .cloned()
        .chain(["config.json".to_string()])
        .collect::<BTreeSet<_>>();
    let mut contents = client
        .read_planned_companions(plan, &content_paths, &keep)
        .await
        .map_err(failed)?;
    if let Some(path) = card {
        if let Some(bytes) = contents.get_mut(&path).and_then(|card| card.bytes.take()) {
            *arriving_card = Some((path, String::from_utf8_lossy(&bytes).into_owned()));
        }
    }
    // The config is parsed whole, as the real run's scan reads the stored one.
    let inventory = present.with_added(
        added,
        contents
            .get("config.json")
            .and_then(|content| content.bytes.as_deref()),
    );
    let record_library = library.clone();
    let record_dir = model_dir.to_path_buf();
    let record = tokio::task::spawn_blocking(move || {
        prepare_record(
            &record_library,
            &record_dir,
            inventory,
            &source,
            &|path| match contents.get(path) {
                Some(content) => Ok(content.sha256.clone()),
                None => sha256_of_file(&record_dir.join(path)),
            },
        )
    })
    .await
    .map_err(join_failed)?;
    match record {
        Ok(Some(record)) => {
            let rewrite = library
                .preview_metadata_update(model_dir, move |metadata| {
                    record.apply(metadata);
                    if let Some((from, to)) = &rename {
                        record_repository_rename(metadata, from, to);
                    }
                })
                .await
                .map_err(metadata_failed)?;
            Ok(Ok(metadata_changes(rewrite.as_ref())))
        }
        Ok(None) => Ok(Ok(Vec::new())),
        Err(error) => Ok(Err(unrecorded(true, &error))),
    }
}

/// How placement waits for the library root while another change (a
/// reconcile, an import, a download's publication) holds it. A busy root is a
/// transient failure of the transfer attempt it ends, so the wait follows the
/// backfill's configured transfer retry policy: the same attempt and elapsed
/// bounds and the same backoff, waking early when a holder in this process
/// releases the root.
#[derive(Debug, Clone)]
pub(super) struct RootWait {
    /// `0` means unbounded attempts (then `max_elapsed` bounds the wait).
    max_attempts: u32,
    /// Zero disables the elapsed bound (then `max_attempts` bounds it).
    max_elapsed: std::time::Duration,
    backoff: crate::network::RetryConfig,
}

impl RootWait {
    pub(super) fn from_config() -> Result<Self> {
        let (max_attempts, max_elapsed) = crate::config::NetworkConfig::hf_download_retry_bounds()?;
        Ok(Self {
            max_attempts,
            max_elapsed,
            backoff: crate::network::RetryConfig::new()
                .with_max_attempts(max_attempts.max(1))
                .with_base_delay(crate::config::NetworkConfig::HF_DOWNLOAD_RETRY_BASE_DELAY),
        })
    }
}

/// Take the library-root grant, waiting within `wait` while it is busy.
/// Returns how long it waited, `None` when the root was free at once.
pub(super) async fn acquire_root_grant(
    root: &DownloadDestinationRoot,
    wait: &RootWait,
) -> (Result<RootExecutionGrant>, Option<std::time::Duration>) {
    let started = std::time::Instant::now();
    // Subscribed before the first try, so a release in between is not missed.
    let mut released = root.release_signal();
    let mut attempts = 0_u32;
    loop {
        // A user action waiting for the library takes it first; the backfill
        // waits as it does for any other holder.
        let attempt = if crate::model_library::library_activity::should_yield_to_user(root) {
            Err(PumasError::DownloadRootBusy)
        } else {
            root.try_acquire_execution_grant()
        };
        match attempt {
            Err(PumasError::DownloadRootBusy) => {}
            other => return (other, (attempts > 0).then(|| started.elapsed())),
        }
        attempts += 1;
        let remaining = (!wait.max_elapsed.is_zero())
            .then(|| wait.max_elapsed.saturating_sub(started.elapsed()));
        if (wait.max_attempts != 0 && attempts >= wait.max_attempts)
            || remaining.is_some_and(|remaining| remaining.is_zero())
        {
            return (Err(PumasError::DownloadRootBusy), Some(started.elapsed()));
        }
        let delay = wait.backoff.calculate_delay(attempts - 1);
        let delay = remaining.map_or(delay, |remaining| delay.min(remaining));
        tokio::select! {
            _ = released.changed() => {}
            () = tokio::time::sleep(delay) => {}
        }
    }
}

/// Stage the planned files without holding the library-root grant, then take
/// the model's guard only to place them and record them in metadata. While
/// another change holds the library, placement waits within [`RootWait`]; a
/// model still busy after that leaves the verified stage for the next run.
/// `root_wait` receives how long placement waited for the library.
#[allow(clippy::too_many_arguments)]
async fn fetch_and_record(
    library: &Arc<ModelLibrary>,
    client: &HuggingFaceClient,
    model_id: &str,
    model_dir: &Path,
    plan: &CompanionFetchPlan,
    source: CompanionSource,
    rename: Option<(String, String)>,
    root_wait: &mut Option<std::time::Duration>,
) -> std::result::Result<(BTreeSet<String>, Recorded), Failure> {
    let staged = client
        .stage_companions(plan, model_id)
        .await
        .map_err(failed)?;

    let wait = RootWait::from_config().map_err(failed)?;
    let authority = library.mutation_authority().map_err(failed)?;
    let (grant, waited) = acquire_root_grant(authority.root(), &wait).await;
    *root_wait = waited;
    let grant = grant.map_err(|error| match error {
        PumasError::DownloadRootBusy => (
            CompanionBackfillReason::ModelBusy,
            format!(
                "The library was still in use by another change or a waiting resume after {:.1} s; the verified files stay staged and the next run places them",
                waited.unwrap_or_default().as_secs_f64()
            ),
        ),
        other => failed(other),
    })?;
    // Files in place without their record look up to date to the next run, so a
    // caller that leaves must not split the two.
    let tasks = authority.tasks();
    let library = library.clone();
    let model_id = model_id.to_string();
    let model_dir = model_dir.to_path_buf();
    let files = plan.files.clone();
    tasks
        .run_owned("record companion files", move |_| async move {
            let result: std::result::Result<_, Failure> = async move {
                let target = [(model_id, model_dir.clone())];
                let place_dir = model_dir.clone();
                let record_library = library.clone();
                let (placed, record, guard) = tokio::task::spawn_blocking(move || {
                    let mut guard =
                        authority.protect_metadata_under_grant(&target, Arc::new(grant))?;
                    guard.mark_started();
                    // The backfill indexes the model itself: its placement is not an
                    // external change for the watcher to reconcile.
                    record_library.notify_owned_model_write(&place_dir);
                    let placed = place_companions(&place_dir, staged.dir(), &files)?;
                    record_library.notify_owned_model_write(&place_dir);
                    // Hash the card and license now; the fields are applied below to a
                    // record read under the library write lock.
                    let record = scan_companions(&place_dir).and_then(|inventory| {
                        prepare_record(&record_library, &place_dir, inventory, &source, &|path| {
                            sha256_of_file(&place_dir.join(path))
                        })
                    });
                    // The files are placed; the stage is no longer needed.
                    if let Err(error) = staged.remove() {
                        tracing::warn!("Failed to remove a placed companion stage: {error}");
                    }
                    Ok::<_, PumasError>((placed, record, guard))
                })
                .await
                .map_err(join_failed)?
                .map_err(failed)?;
                let recorded = match record {
                    Ok(Some(record)) => {
                        // Re-read under the write lock and change only the companion
                        // fields, so a concurrent metadata write is never replaced by a
                        // stale copy.
                        let rewrite = library
                            .update_metadata_reporting(&model_dir, move |metadata| {
                                record.apply(metadata);
                                if let Some((from, to)) = &rename {
                                    record_repository_rename(metadata, from, to);
                                }
                            })
                            .await
                            .map_err(metadata_failed)?;
                        library.index_model_dir(&model_dir).await.map_err(failed)?;
                        Ok(metadata_changes(rewrite.as_ref()))
                    }
                    Ok(None) => Ok(Vec::new()),
                    Err(error) => {
                        tracing::warn!(
                            "Recording companion files for {model_dir:?} failed: {error}"
                        );
                        Err(unrecorded(false, &error))
                    }
                };
                guard.finish_success().map_err(failed)?;
                Ok((placed.into_iter().collect(), recorded))
            }
            .await;
            Ok(result)
        })
        .await
        .map_err(failed)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{ModelFileInfo, ModelHashes};

    #[test]
    fn a_digest_recorded_for_the_largest_pickle_stays_with_it() {
        // A record from before safe formats outranked pickle hashed its
        // largest file, the pickle.
        let metadata = ModelMetadata {
            hashes: Some(ModelHashes {
                sha256: Some("b".repeat(64)),
                ..Default::default()
            }),
            ..Default::default()
        };
        let files = [
            ("model.safetensors".to_string(), 60),
            ("pytorch_model.bin".to_string(), 64),
        ];
        let owner = |weights: Vec<LocalWeight>| {
            weights
                .into_iter()
                .find(|weight| weight.sha256.is_some())
                .map(|weight| weight.path)
        };
        let pickle_hash = "b".repeat(64);
        assert_eq!(
            owner(local_weights(&metadata, &files, &|path, sha256| {
                path == "pytorch_model.bin" && sha256 == pickle_hash
            })),
            Some("pytorch_model.bin".to_string())
        );
        // A current record hashed the safe primary.
        assert_eq!(
            owner(local_weights(&metadata, &files, &|path, _| path == "model.safetensors")),
            Some("model.safetensors".to_string())
        );
    }

    #[test]
    fn local_weights_follow_the_selection_and_attribute_the_whole_model_digest() {
        let metadata = ModelMetadata {
            selected_artifact_files: Some(vec![
                "config.json".into(),
                "model-00001-of-00002.safetensors".into(),
                "model-00002-of-00002.safetensors".into(),
            ]),
            hashes: Some(ModelHashes {
                sha256: Some("f".repeat(64)),
                ..Default::default()
            }),
            files: Some(vec![ModelFileInfo {
                name: "model-00002-of-00002.safetensors".into(),
                original_name: None,
                size: Some(5),
                sha256: Some("e".repeat(64)),
                blake3: None,
            }]),
            ..Default::default()
        };
        let files = [
            ("config.json".to_string(), 10),
            ("model-00001-of-00002.safetensors".to_string(), 50),
            ("model-00002-of-00002.safetensors".to_string(), 5),
            ("other.gguf".to_string(), 99),
        ];
        let weights = local_weights(&metadata, &files, &|_, _| true);
        assert_eq!(
            weights,
            [
                LocalWeight {
                    path: "model-00001-of-00002.safetensors".into(),
                    size: 50,
                    sha256: Some("f".repeat(64)),
                },
                LocalWeight {
                    path: "model-00002-of-00002.safetensors".into(),
                    size: 5,
                    sha256: Some("e".repeat(64)),
                },
            ]
        );
    }

    #[tokio::test]
    async fn placement_gives_the_root_to_a_user_action_waiting_for_it() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = DownloadDestinationRoot::open(temp.path()).unwrap();
        let wait = RootWait {
            max_attempts: 2,
            max_elapsed: std::time::Duration::ZERO,
            backoff: crate::network::RetryConfig::new()
                .with_max_attempts(2)
                .with_base_delay(std::time::Duration::from_millis(1)),
        };
        let waiting = crate::model_library::library_activity::user_action_waiting(&root);
        let (yielded, _) = acquire_root_grant(&root, &wait).await;
        assert!(
            matches!(yielded, Err(PumasError::DownloadRootBusy)),
            "a free root is left to the waiting user action"
        );
        drop(waiting);
        let (taken, waited) = acquire_root_grant(&root, &wait).await;
        assert!(taken.is_ok());
        assert_eq!(waited, None);
    }
}

#[cfg(test)]
#[path = "companion_files_tests.rs"]
mod backfill_tests;
