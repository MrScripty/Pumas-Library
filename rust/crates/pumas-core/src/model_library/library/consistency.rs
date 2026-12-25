//! Library consistency: where each model is stored agrees with what its
//! record says, and the library holds no leftovers of moves.
//!
//! The check is read-only. It plans every model's reclassification with the
//! storage bucket following the category ([`ReclassifyPlacement::FollowCategory`])
//! and reports each model whose placement or record that plan would change,
//! plus empty directories and index rows without a model (or models without
//! a row). The repair carries out exactly those plans through the
//! reclassification path, which moves a model atomically, moves its index
//! identity with every row that names it, tells the owners of other records
//! that name it, and removes the directories the move empties. Empty
//! directories are then removed. A dry run reports the plan and changes
//! nothing.

use super::*;
use serde::{Deserialize, Serialize};

/// Contract version of [`LibraryConsistencyReport`].
pub const LIBRARY_CONSISTENCY_CONTRACT_VERSION: u32 = 1;

/// Category sources weaker than file facts: fallbacks (format signature,
/// names, folder) and a lone task tag. A repair never acts on them: neither
/// restating a record nor moving a model. Such a model needs a person to
/// confirm its category (`set_model_category`), which is strong evidence.
const WEAK_CATEGORY_SOURCES: &[&str] = &[
    "unresolved",
    "model-type-file-signature",
    "model-type-name-tokens",
    "model-type-storage-bucket",
    "model-type-directory-layout",
    "model-type-resolver-medium-hints",
];

/// Whether a category resting on `source` is weak evidence: a fallback or a
/// lone task tag, never enough on its own to restate a recorded category.
pub(crate) fn is_weak_category_source(source: Option<&str>) -> bool {
    source.is_none_or(|source| WEAK_CATEGORY_SOURCES.contains(&source))
}

/// What the consistency check found, and what a repair did or would do.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LibraryConsistencyReport {
    pub contract_version: u32,
    /// `true` when nothing was changed: a check, or a dry-run repair.
    pub dry_run: bool,
    /// Model directories examined.
    pub models_checked: usize,
    /// Models whose storage location disagrees with their record, or whose
    /// record disagrees with what their files now say.
    pub misfiled_models: Vec<MisfiledModel>,
    /// Library-relative directories whose whole tree holds no file. Storage
    /// bucket directories (`llm/`, `video/`, ...) are layout and not listed.
    pub empty_directories: Vec<String>,
    /// Index rows whose model directory does not exist and that do not say so
    /// yet. A refresh marks them as missing; marked rows are not listed.
    pub stale_index_rows: Vec<String>,
    /// Model directories with metadata but no index row.
    pub unindexed_models: Vec<String>,
    /// Completed downloads that name no library model.
    pub downloads_without_model: Vec<DownloadWithoutModel>,
    /// Each repair action, planned (dry run), applied or refused with its reason.
    pub repairs: Vec<ConsistencyRepair>,
}

/// One model whose placement and record disagree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MisfiledModel {
    pub model_id: String,
    /// The first ID segment: the category directory it is stored under.
    pub storage_bucket: String,
    /// The category its record states now.
    pub recorded_category: String,
    /// The category its files (or a person's choice) give it.
    pub category: String,
    /// The evidence for `category` (`model_type_resolution_source`).
    pub category_source: Option<String>,
    /// Where the repair places it; absent when only its record changes.
    pub target_model_id: Option<String>,
    /// Why this model is listed.
    pub reason: String,
    /// Why the repair cannot place it, when it cannot. Text for people;
    /// callers key off `blocked_code` and `needs_confirmation`.
    pub blocked_reason: Option<String>,
    /// What blocks the repair, as a code; absent when nothing does.
    #[serde(default)]
    pub blocked_code: Option<ConsistencyBlockCode>,
    /// `true` when only a person's choice of category
    /// (`set_model_category`) can settle this model.
    #[serde(default)]
    pub needs_confirmation: bool,
}

/// Why a repair cannot act on a model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsistencyBlockCode {
    /// Only weak evidence gives the category; a person must choose it.
    NeedsConfirmation,
    /// Application links point into the model's directory.
    ApplicationLinks,
    /// A model already exists at the target ID.
    TargetExists,
    /// An index row already holds the target ID without its directory.
    StaleTargetRow,
    /// The model cannot be reclassified now (an unfinished import, an
    /// unreadable record).
    NotPlannable,
    /// The model changed between the check and the repair.
    ChangedSinceCheck,
    /// The repair itself failed; the reason says how.
    RepairFailed,
}

impl ConsistencyBlockCode {
    /// Whether a person's choice of category settles it.
    pub fn needs_confirmation(self) -> bool {
        self == Self::NeedsConfirmation
    }
}

/// A completed download whose record names no library model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DownloadWithoutModel {
    pub download_id: String,
    pub repo_id: Option<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsistencyRepairAction {
    /// Move a model to the identity its category and family give it.
    Relocate,
    /// Rewrite a model's record in place to what its files say.
    UpdateRecord,
    /// Remove a directory whose tree holds no file.
    RemoveEmptyDirectory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsistencyRepairOutcome {
    Planned,
    Applied,
    Refused,
}

/// One repair action and its outcome.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConsistencyRepair {
    pub action: ConsistencyRepairAction,
    /// The model ID or library-relative directory acted on.
    pub subject: String,
    /// The model ID after a relocation.
    pub target: Option<String>,
    pub outcome: ConsistencyRepairOutcome,
    /// Why it was refused. Text for people; callers key off `reason_code`
    /// and `needs_confirmation`.
    pub reason: Option<String>,
    /// Why it was refused, as a code.
    #[serde(default)]
    pub reason_code: Option<ConsistencyBlockCode>,
    /// `true` when it was refused until a person chooses the category.
    #[serde(default)]
    pub needs_confirmation: bool,
}

impl ConsistencyRepair {
    fn refuse(&mut self, code: ConsistencyBlockCode, reason: String) {
        self.outcome = ConsistencyRepairOutcome::Refused;
        self.reason = Some(reason);
        self.reason_code = Some(code);
        self.needs_confirmation = code.needs_confirmation();
    }
}

/// A refusal of [`ModelLibrary::apply_checked_finding`]: its code and reason.
#[derive(Debug)]
pub(super) struct CheckedFindingRefusal {
    pub code: ConsistencyBlockCode,
    pub error: PumasError,
}

impl ModelLibrary {
    /// Report models whose placement and record disagree, empty
    /// directories, and index rows without models. Changes nothing.
    pub async fn check_consistency(&self) -> Result<LibraryConsistencyReport> {
        let mut report = LibraryConsistencyReport {
            contract_version: LIBRARY_CONSISTENCY_CONTRACT_VERSION,
            dry_run: true,
            ..Default::default()
        };
        let model_dirs = collect_model_dirs_async(self.clone()).await?;
        let mut on_disk = HashSet::new();
        for model_dir in &model_dirs {
            let Some(model_id) = self.get_model_id(model_dir) else {
                continue;
            };
            report.models_checked += 1;
            if model_dir.join(METADATA_FILENAME).is_file() && self.index.get(&model_id)?.is_none() {
                report.unindexed_models.push(model_id.clone());
            }
            if let Some((finding, _)) = self.placement_finding(&model_id).await {
                report.misfiled_models.push(finding);
            }
            on_disk.insert(model_id);
        }
        for model_id in self.index.get_all_ids()? {
            if !on_disk.contains(&model_id)
                && !self.library_root.join(&model_id).exists()
                && !self
                    .index
                    .get(&model_id)?
                    .is_some_and(|record| record.files_missing())
            {
                report.stale_index_rows.push(model_id);
            }
        }
        report.empty_directories = self.scan_empty_directories().await?;
        report.unindexed_models.sort();
        report.stale_index_rows.sort();
        report
            .misfiled_models
            .sort_by(|left, right| left.model_id.cmp(&right.model_id));
        Ok(report)
    }

    /// Repair what [`Self::check_consistency`] finds: place each misfiled
    /// model through the reclassification path, then remove empty
    /// directories. With `dry_run`, report the plan and change nothing.
    /// Index rows without models are reported only; a model-index refresh
    /// reconciles them.
    pub async fn repair_consistency(&self, dry_run: bool) -> Result<LibraryConsistencyReport> {
        // A dry run changes nothing, so it never holds the library root.
        let _activity = (!dry_run).then(|| {
            crate::model_library::library_activity::begin_on(
                crate::model_library::library_activity::LibraryActivity::ConsistencyRepair,
                self,
            )
        });
        let mut report = self.check_consistency().await?;
        report.dry_run = dry_run;
        for finding in report.misfiled_models.clone() {
            let action = if finding.target_model_id.is_some() {
                ConsistencyRepairAction::Relocate
            } else {
                ConsistencyRepairAction::UpdateRecord
            };
            let mut repair = ConsistencyRepair {
                action,
                subject: finding.model_id.clone(),
                target: finding.target_model_id.clone(),
                outcome: ConsistencyRepairOutcome::Planned,
                reason: None,
                reason_code: None,
                needs_confirmation: false,
            };
            if let Some(blocked) = finding.blocked_reason.clone() {
                repair.refuse(
                    finding
                        .blocked_code
                        .unwrap_or(ConsistencyBlockCode::NotPlannable),
                    blocked,
                );
            } else if !dry_run {
                match self.apply_checked_finding(&finding).await {
                    Ok(placed) => {
                        repair.outcome = ConsistencyRepairOutcome::Applied;
                        if action == ConsistencyRepairAction::Relocate {
                            repair.target = placed.or(repair.target);
                        }
                    }
                    Err(refusal) => repair.refuse(refusal.code, refusal.error.to_string()),
                }
            }
            report.repairs.push(repair);
        }
        // Relocations remove what they empty; anything left is found again.
        let empty_directories = if dry_run {
            report.empty_directories.clone()
        } else {
            self.scan_empty_directories().await?
        };
        for directory in empty_directories {
            let mut repair = ConsistencyRepair {
                action: ConsistencyRepairAction::RemoveEmptyDirectory,
                subject: directory.clone(),
                target: None,
                outcome: ConsistencyRepairOutcome::Planned,
                reason: None,
                reason_code: None,
                needs_confirmation: false,
            };
            if !dry_run {
                match self.remove_empty_library_directory(&directory).await {
                    Ok(()) => repair.outcome = ConsistencyRepairOutcome::Applied,
                    Err(error) => {
                        repair.refuse(ConsistencyBlockCode::RepairFailed, error.to_string())
                    }
                }
            }
            report.repairs.push(repair);
        }
        Ok(report)
    }

    /// Apply exactly the plan a checked finding describes. The model is
    /// planned again and the plan judged again; if the finding is no longer
    /// the same (the record or files changed since the check), nothing is
    /// applied. The applied plan carries the record it was made from, which
    /// the relocation compares again under its claims.
    pub(super) async fn apply_checked_finding(
        &self,
        checked: &MisfiledModel,
    ) -> std::result::Result<Option<String>, CheckedFindingRefusal> {
        let changed = || CheckedFindingRefusal {
            code: ConsistencyBlockCode::ChangedSinceCheck,
            error: PumasError::Validation {
                field: "model_library.mutation".into(),
                message: format!(
                    "{} changed since the consistency check; check again before repairing it",
                    checked.model_id
                ),
            },
        };
        let Some((finding, Some(plan))) = self.placement_finding(&checked.model_id).await else {
            return Err(changed());
        };
        if &finding != checked {
            return Err(changed());
        }
        if let Some(blocked) = finding.blocked_reason {
            return Err(CheckedFindingRefusal {
                code: finding
                    .blocked_code
                    .unwrap_or(ConsistencyBlockCode::NotPlannable),
                error: PumasError::Validation {
                    field: "model_library.mutation".into(),
                    message: blocked,
                },
            });
        }
        Box::pin(self.apply_reclassification(plan))
            .await
            .map_err(|error| CheckedFindingRefusal {
                code: ConsistencyBlockCode::RepairFailed,
                error,
            })
    }

    /// The finding for one model, when its placement or record would change,
    /// with the plan that would settle it (absent when it cannot be planned).
    async fn placement_finding(
        &self,
        model_id: &str,
    ) -> Option<(MisfiledModel, Option<ReclassificationPlan>)> {
        let storage_bucket = model_id.split('/').next().unwrap_or_default().to_string();
        let plan = match Box::pin(
            self.plan_reclassification(model_id, ReclassifyPlacement::FollowCategory),
        )
        .await
        {
            Ok(Some(plan)) => plan,
            Ok(None) => return None,
            Err(error) => {
                // It cannot be reclassified now (an unfinished import, an
                // unreadable record). Report a recorded disagreement anyway.
                let recorded = self
                    .index
                    .get(model_id)
                    .ok()
                    .flatten()
                    .map(|record| record.model_type)?;
                if normalize_name(&recorded) == normalize_name(&storage_bucket) {
                    return None;
                }
                let finding = MisfiledModel {
                    model_id: model_id.to_string(),
                    reason: format!(
                        "stored under {storage_bucket}/ but its record states {recorded}"
                    ),
                    storage_bucket,
                    category: recorded.clone(),
                    recorded_category: recorded,
                    category_source: None,
                    target_model_id: None,
                    blocked_reason: Some(error.to_string()),
                    blocked_code: Some(ConsistencyBlockCode::NotPlannable),
                    needs_confirmation: false,
                };
                return Some((finding, None));
            }
        };
        let category = normalize_name(&plan.new_type);
        let recorded = normalize_name(&plan.current_type);
        let target = match &plan.action {
            ReclassificationAction::Relocate { new_model_id, .. } => Some(new_model_id.clone()),
            ReclassificationAction::WriteMetadata { .. } => None,
        };
        let misplaced = normalize_name(&storage_bucket) != category;
        let restated = recorded != category;
        if !misplaced && !restated && target.is_none() {
            // Only review fields would change; placement and record agree.
            return None;
        }
        let source = plan.metadata.model_type_resolution_source.clone();
        let evidence = source
            .as_deref()
            .map(|source| format!(" ({source})"))
            .unwrap_or_default();
        let reason = match (misplaced, restated) {
            (true, true) => format!(
                "stored under {storage_bucket}/ and recorded as {recorded}, but its files say \
                 {category}{evidence}"
            ),
            (true, false) => {
                format!("recorded as {category}{evidence} but stored under {storage_bucket}/")
            }
            (false, true) => {
                format!("recorded as {recorded}, but its files say {category}{evidence}")
            }
            (false, false) => format!(
                "its family directory does not match its recorded family {}",
                plan.new_family
            ),
        };
        let weak_evidence = is_weak_category_source(source.as_deref());
        let target_row_is_stale = target
            .as_deref()
            .is_some_and(|target| !self.identity_is_free(target).unwrap_or(false));
        // Application links (`ModelMapper`) point at files inside the model's
        // directory. A move would leave them dangling, so it waits until a
        // person removes or re-maps them.
        let linked = if target.is_some() {
            self.link_registry
                .read()
                .await
                .get_links_for_model(model_id)
                .await
                .len()
        } else {
            0
        };
        let blocked = match &plan.action {
            ReclassificationAction::Relocate { .. } if linked > 0 => Some((
                ConsistencyBlockCode::ApplicationLinks,
                format!(
                    "{linked} application link(s) point into this model; remove them \
                     (get_links_for_model, delete or re-map) before it moves, or they would \
                     dangle"
                ),
            )),
            ReclassificationAction::Relocate { new_dir, .. } if new_dir.exists() => Some((
                ConsistencyBlockCode::TargetExists,
                format!(
                    "{} already exists; the two models need a person to decide which to keep",
                    target.as_deref().unwrap_or_default()
                ),
            )),
            ReclassificationAction::Relocate { .. } if target_row_is_stale => Some((
                ConsistencyBlockCode::StaleTargetRow,
                format!(
                    "an index row already holds {} without its files; refresh the model index, \
                     or delete that missing model, first",
                    target.as_deref().unwrap_or_default()
                ),
            )),
            // Weak evidence never overrules a recorded category on its own.
            _ if restated && weak_evidence => Some((
                ConsistencyBlockCode::NeedsConfirmation,
                format!(
                    "needs confirmation: only weak evidence{evidence} says {category}; the \
                     record keeps {recorded} until a person chooses the category \
                     (set_model_category)"
                ),
            )),
            // Nor does it move a model to another category: that ID change
            // waits for a person. Weak evidence speaks only to the category,
            // so a move that changes only the family directory (bucket,
            // record and category agree) goes ahead.
            _ if weak_evidence && misplaced && target.is_some() => Some((
                ConsistencyBlockCode::NeedsConfirmation,
                format!(
                    "needs confirmation: only weak evidence{evidence} says {category}; the \
                     model stays at {model_id} until a person chooses the category \
                     (set_model_category)"
                ),
            )),
            _ => None,
        };
        let blocked_code = blocked.as_ref().map(|(code, _)| *code);
        let blocked_reason = blocked.map(|(_, reason)| reason);
        let finding = MisfiledModel {
            model_id: model_id.to_string(),
            storage_bucket,
            recorded_category: recorded,
            category,
            category_source: source,
            target_model_id: target,
            reason,
            blocked_reason,
            needs_confirmation: blocked_code.is_some_and(ConsistencyBlockCode::needs_confirmation),
            blocked_code,
        };
        Some((finding, Some(plan)))
    }

    async fn scan_empty_directories(&self) -> Result<Vec<String>> {
        let root = self.library_root.clone();
        tokio::task::spawn_blocking(move || empty_directories(&root))
            .await
            .map_err(|error| {
                PumasError::Other(format!("Failed to join empty-directory scan: {error}"))
            })
    }

    /// Remove one empty library directory tree (and parents it empties)
    /// through held directory authority, while no download holds the root.
    async fn remove_empty_library_directory(&self, relative: &str) -> Result<()> {
        let authority = self.mutation_authority()?;
        let path = self.library_root.join(relative);
        let tasks = authority.tasks();
        tasks
            .run_owned(
                "remove empty library directory",
                move |context| async move {
                    owned_mutation_outcome(
                        context
                            .run_blocking("remove empty library directory", move || {
                                let _grant = authority.root().try_acquire_execution_grant()?;
                                let directory = authority.root().resolve(&path)?;
                                directory.remove_empty_directory_tree()?;
                                directory.remove_empty_parents()?;
                                Ok::<_, PumasError>(())
                            })
                            .await
                            .and_then(|result| result),
                    )
                },
            )
            .await?
    }
}

/// Library-relative directories whose whole tree holds no file, topmost
/// first. Hidden entries are Pumas-private (download markers, staging) and
/// count as content; hidden top-level directories are not scanned. Storage
/// bucket directories are layout: they are never listed, their empty
/// children are. Blocking.
fn empty_directories(root: &Path) -> Vec<String> {
    /// `Some(empty children)` when `dir`'s tree holds no file. Otherwise
    /// `None`, after recording `dir`'s empty children as topmost findings.
    fn visit(dir: &Path, root: &Path, found: &mut Vec<String>) -> Option<Vec<PathBuf>> {
        if dir.join(METADATA_FILENAME).is_file() {
            // A model directory: what is inside it is the model's package,
            // never a leftover of the library.
            return None;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return None;
        };
        let mut empty = true;
        let mut empty_children = Vec::new();
        for entry in entries {
            let Ok(entry) = entry else {
                empty = false;
                continue;
            };
            let path = entry.path();
            let hidden = entry.file_name().to_string_lossy().starts_with('.');
            let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
            if hidden || !is_dir {
                empty = false;
            } else if visit(&path, root, found).is_some() {
                empty_children.push(path);
            } else {
                empty = false;
            }
        }
        if empty {
            return Some(empty_children);
        }
        found.extend(
            empty_children
                .iter()
                .filter_map(|path| relative(path, root)),
        );
        None
    }
    fn relative(path: &Path, root: &Path) -> Option<String> {
        let relative = path.strip_prefix(root).ok()?;
        Some(
            relative
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/"),
        )
    }
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return found;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let path = entry.path();
        let Some(empty_children) = visit(&path, root, &mut found) else {
            continue;
        };
        if ModelType::from_canonical(&name).is_some() {
            found.extend(
                empty_children
                    .iter()
                    .filter_map(|path| relative(path, root)),
            );
        } else {
            found.extend(relative(&path, root));
        }
    }
    found.sort();
    found
}

#[cfg(test)]
mod tests {
    use super::empty_directories;
    use tempfile::TempDir;

    #[test]
    fn empty_directory_scan_lists_topmost_empty_trees_only() {
        let root = TempDir::new().unwrap();
        let path = |relative: &str| root.path().join(relative);
        for directory in [
            "video/ltx/model/text_encoder",
            "diffusion/trellis",
            "vlm/qwen35/empty-model/nested",
            "audio",
            "stray/empty",
            ".downloads/abc",
            "llm/partial",
        ] {
            std::fs::create_dir_all(path(directory)).unwrap();
        }
        std::fs::write(path("video/ltx/model/model_index.json"), b"{}").unwrap();
        // A model package's own empty directory is the model's, not a leftover.
        std::fs::write(path("video/ltx/model/metadata.json"), b"{}").unwrap();
        std::fs::write(path("vlm/qwen35/keep.txt"), b"x").unwrap();
        // A download marker is content: a partial download is not empty.
        std::fs::write(path("llm/partial/.pumas_download"), b"{}").unwrap();

        assert_eq!(
            empty_directories(root.path()),
            vec![
                "diffusion/trellis".to_string(),
                "stray".to_string(),
                "vlm/qwen35/empty-model".to_string(),
            ]
        );
    }
}
