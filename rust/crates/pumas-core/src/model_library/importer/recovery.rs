use super::{
    InPlaceImportSpec, IncompleteShardRecovery, InterruptedDownload, ModelImporter,
    OrphanScanResult, ShardRecoveryDiscovery, TEMP_IMPORT_PREFIX,
};
use crate::error::PumasError;
use crate::model_library::{CustodyRefusal, MutationTargets};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

mod shard_discovery;

impl ModelImporter {
    /// Scan the library tree for orphan model directories and adopt them.
    ///
    /// An orphan is a directory that contains model files but no `metadata.json`.
    /// Metadata is inferred from the directory path structure
    /// (`{library_root}/{model_type}/{family}/{name}/`).
    pub async fn adopt_orphans(&self, compute_hashes: bool) -> OrphanScanResult {
        let importer = self.clone();
        let orphan_dirs = tokio::task::spawn_blocking(move || importer.orphan_candidates())
            .await
            .unwrap_or_default();
        self.adopt_orphan_candidates(orphan_dirs, compute_hashes)
            .await
    }

    /// [`Self::adopt_orphans`], leaving an orphan download custody holds for
    /// later instead of reporting it as an error: its target is added to
    /// `custody_held`, to be adopted once that custody ends.
    pub(crate) async fn adopt_orphans_noting(
        &self,
        compute_hashes: bool,
        custody_held: &mut Vec<MutationTargets>,
    ) -> OrphanScanResult {
        let importer = self.clone();
        let orphan_dirs = tokio::task::spawn_blocking(move || importer.orphan_candidates())
            .await
            .unwrap_or_default();
        self.adopt_orphan_candidates_noting(orphan_dirs, compute_hashes, Some(custody_held))
            .await
    }

    pub(crate) fn orphan_candidates(&self) -> Vec<PathBuf> {
        self.find_orphan_dirs(self.library.library_root(), false)
    }

    pub(crate) async fn adopt_orphan_candidates(
        &self,
        orphan_dirs: Vec<PathBuf>,
        compute_hashes: bool,
    ) -> OrphanScanResult {
        self.adopt_orphan_candidates_noting(orphan_dirs, compute_hashes, None)
            .await
    }

    async fn adopt_orphan_candidates_noting(
        &self,
        orphan_dirs: Vec<PathBuf>,
        compute_hashes: bool,
        mut custody_held: Option<&mut Vec<MutationTargets>>,
    ) -> OrphanScanResult {
        let mut result = OrphanScanResult {
            orphans_found: orphan_dirs.len(),
            ..OrphanScanResult::default()
        };

        if orphan_dirs.is_empty() {
            tracing::debug!("No orphan model directories found");
            return result;
        }

        tracing::info!("Found {} orphan model directories", orphan_dirs.len());

        for orphan_dir in orphan_dirs {
            let inferred = match self.infer_spec_from_path(&orphan_dir) {
                Some(spec) => spec,
                None => {
                    result.errors.push((
                        orphan_dir.clone(),
                        "Could not infer metadata from directory path".to_string(),
                    ));
                    continue;
                }
            };

            let spec = InPlaceImportSpec {
                model_dir: orphan_dir.clone(),
                official_name: inferred.official_name,
                family: inferred.family,
                model_type: inferred.model_type,
                repo_id: None,
                download_request: None,
                known_sha256: None,
                compute_hashes,
                expected_files: None,
                pipeline_tag: None,
                huggingface_evidence: None,
                release_date: None,
                download_url: None,
                model_card_json: None,
                license_status: None,
                source_unavailable: None,
            };

            let refusal = CustodyRefusal::default();
            match self.import_in_place_noting(&spec, &refusal).await {
                Ok(import_result) => {
                    if import_result.success {
                        result.adopted += 1;
                        tracing::info!(
                            "Adopted orphan model: {:?} -> {:?}",
                            orphan_dir,
                            import_result.model_id
                        );
                    } else {
                        result.errors.push((
                            orphan_dir,
                            import_result
                                .error
                                .unwrap_or_else(|| "Unknown error".to_string()),
                        ));
                    }
                }
                Err(PumasError::DownloadRootBusy)
                    if custody_held.is_some() && refusal.held_targets().is_some() =>
                {
                    tracing::debug!(
                        "Orphan {:?} left for adoption once download custody of it ends",
                        orphan_dir
                    );
                    if let Some(held) = custody_held.as_mut() {
                        held.extend(refusal.held_targets());
                    }
                }
                Err(err) => {
                    result.errors.push((orphan_dir, err.to_string()));
                }
            }
        }

        tracing::info!(
            "Orphan scan complete: {} found, {} adopted, {} errors",
            result.orphans_found,
            result.adopted,
            result.errors.len()
        );

        result
    }

    /// Cheap clean-state probe used to avoid spawning startup orphan adoption
    /// work when the library tree has no orphan candidates.
    pub fn has_orphan_candidates(&self) -> bool {
        !self
            .find_orphan_dirs(self.library.library_root(), true)
            .is_empty()
    }

    /// Async wrapper for orphan candidate probing used on startup paths.
    pub async fn has_orphan_candidates_async(&self) -> bool {
        let importer = self.clone();
        tokio::task::spawn_blocking(move || importer.has_orphan_candidates())
            .await
            .unwrap_or(false)
    }

    /// Inspect canonical model roots for shard and index evidence, without writes
    /// or network actions. Failures and ambiguous layouts remain in the report.
    pub fn discover_shard_recovery(&self) -> ShardRecoveryDiscovery {
        #[cfg(feature = "test-support")]
        self.library
            .observe_blocking_read_for_test("discover shard recovery");
        shard_discovery::discover(self.library.library_root())
    }

    /// Blocking filesystem discovery on the runtime's blocking pool. A failed
    /// worker returns an explicit diagnostic rather than an apparently empty scan.
    pub async fn discover_shard_recovery_async(&self) -> ShardRecoveryDiscovery {
        let importer = self.clone();
        match tokio::task::spawn_blocking(move || importer.discover_shard_recovery()).await {
            Ok(report) => report,
            Err(error) => shard_discovery::worker_failed(self.library.library_root(), error),
        }
    }

    /// Lossy compatibility projection of `discover_shard_recovery`.
    ///
    /// This cannot establish completeness, repository identity, or authorization.
    /// An empty Vec is not proof of a complete scan. Incomplete/ambiguous discovery
    /// emits warnings; use the typed report to retain its diagnostics.
    #[deprecated(note = "use discover_shard_recovery; path guesses never authorize downloads")]
    pub fn recover_incomplete_shards(&self) -> Vec<IncompleteShardRecovery> {
        shard_discovery::legacy_projection(self.discover_shard_recovery())
    }

    /// Async compatibility projection with the same limitations as the sync helper.
    #[deprecated(
        note = "use discover_shard_recovery_async; path guesses never authorize downloads"
    )]
    pub async fn recover_incomplete_shards_async(&self) -> Vec<IncompleteShardRecovery> {
        shard_discovery::legacy_projection(self.discover_shard_recovery_async().await)
    }

    /// Find directories with interrupted downloads (`.part` files) that have
    /// no download persistence entry and no metadata.
    ///
    /// These are downloads that were interrupted and lost their tracking state
    /// (e.g. due to a crash). The user must supply the correct repo_id to
    /// recover them via `recover_download()`.
    pub fn find_interrupted_downloads(
        &self,
        known_dest_dirs: &HashSet<PathBuf>,
    ) -> Vec<InterruptedDownload> {
        #[cfg(feature = "test-support")]
        self.library
            .observe_blocking_read_for_test("discover interrupted downloads");
        let library_root = self.library.library_root();
        let mut results = Vec::new();

        for entry in WalkDir::new(library_root)
            .min_depth(1)
            .max_depth(3)
            .into_iter()
            // Hidden directories are Pumas's own state (library volume
            // staging among them), never downloads.
            .filter_entry(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
            .filter_map(|entry| entry.ok())
        {
            if !entry.file_type().is_dir() {
                continue;
            }

            let dir = entry.path();
            let dir_name = dir.file_name().and_then(|name| name.to_str()).unwrap_or("");

            if dir_name.starts_with(TEMP_IMPORT_PREFIX) || dir_name.starts_with('.') {
                continue;
            }

            if dir.join("metadata.json").exists() {
                continue;
            }

            if known_dest_dirs.contains(dir) {
                continue;
            }

            let entries: Vec<_> = match std::fs::read_dir(dir) {
                Ok(reader) => reader.filter_map(|entry| entry.ok()).collect(),
                Err(_) => continue,
            };

            let mut part_files = Vec::new();
            let mut completed_files = Vec::new();
            for entry in &entries {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.ends_with(".part") {
                    part_files.push(name);
                } else if name != "metadata.json"
                    && name != "overrides.json"
                    && name != ".pumas_download"
                    && entry.file_type().ok().is_some_and(|ty| ty.is_file())
                {
                    completed_files.push(name);
                }
            }

            if part_files.is_empty() {
                continue;
            }

            let marker: Option<serde_json::Value> =
                std::fs::read_to_string(dir.join(".pumas_download"))
                    .ok()
                    .and_then(|contents| serde_json::from_str(&contents).ok());

            if let Some(inferred) = self.infer_spec_from_path(dir) {
                let (repo_id, family, inferred_name, model_type) = if let Some(ref marker) = marker
                {
                    (
                        marker
                            .get("repo_id")
                            .and_then(|value| value.as_str())
                            .map(String::from),
                        marker
                            .get("family")
                            .and_then(|value| value.as_str())
                            .map(String::from)
                            .unwrap_or(inferred.family),
                        marker
                            .get("official_name")
                            .and_then(|value| value.as_str())
                            .map(String::from)
                            .unwrap_or(inferred.official_name),
                        marker
                            .get("model_type")
                            .and_then(|value| value.as_str())
                            .map(String::from)
                            .or(inferred.model_type),
                    )
                } else {
                    (
                        None,
                        inferred.family,
                        inferred.official_name,
                        inferred.model_type,
                    )
                };

                results.push(InterruptedDownload {
                    model_dir: dir.to_path_buf(),
                    repo_id,
                    model_type,
                    family,
                    inferred_name,
                    part_files,
                    completed_files,
                });
            }
        }

        results
    }

    /// Async wrapper for interrupted-download discovery used on startup paths.
    pub async fn find_interrupted_downloads_async(
        &self,
        known_dest_dirs: HashSet<PathBuf>,
    ) -> Vec<InterruptedDownload> {
        let importer = self.clone();
        tokio::task::spawn_blocking(move || importer.find_interrupted_downloads(&known_dest_dirs))
            .await
            .unwrap_or_default()
    }

    /// Find directories with model files but no metadata.json.
    fn find_orphan_dirs(&self, library_root: &Path, stop_after_first: bool) -> Vec<PathBuf> {
        let mut orphans = Vec::new();

        for entry in WalkDir::new(library_root)
            .min_depth(1)
            .max_depth(3)
            .into_iter()
            // Hidden directories (temporary imports, library volume staging)
            // are Pumas's own state, never orphaned models.
            .filter_entry(|entry| {
                !entry.file_type().is_dir() || !entry.file_name().to_string_lossy().starts_with('.')
            })
            .filter_map(|entry| entry.ok())
        {
            if !entry.file_type().is_dir() {
                continue;
            }

            let dir = entry.path();
            let dir_name = dir.file_name().and_then(|name| name.to_str()).unwrap_or("");

            if dir_name.starts_with(TEMP_IMPORT_PREFIX) || dir_name.starts_with('.') {
                continue;
            }

            if dir.join("metadata.json").exists() || super::publication::receipt_path_claimed(dir) {
                continue;
            }

            let entries: Vec<_> = match std::fs::read_dir(dir) {
                Ok(reader) => reader.filter_map(|entry| entry.ok()).collect(),
                Err(_) => continue,
            };

            if entries
                .iter()
                .any(|entry| entry.file_name().to_string_lossy().ends_with(".part"))
            {
                continue;
            }

            let has_model_files = entries.iter().any(|entry| {
                if !entry.file_type().ok().is_some_and(|ty| ty.is_file()) {
                    return false;
                }
                entry
                    .path()
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .map(|ext| {
                        crate::model_library::MODEL_FILE_EXTENSIONS
                            .contains(&ext.to_lowercase().as_str())
                    })
                    .unwrap_or(false)
            });

            if has_model_files {
                orphans.push(dir.to_path_buf());
                if stop_after_first {
                    break;
                }
            }
        }

        orphans
    }

    /// Infer model metadata from a directory path.
    ///
    /// Expects `{library_root}/{model_type}/{family}/{name}/`.
    /// Falls back gracefully with fewer path components.
    fn infer_spec_from_path(&self, model_dir: &Path) -> Option<InferredSpec> {
        let relative = model_dir.strip_prefix(self.library.library_root()).ok()?;
        let components: Vec<&str> = relative
            .components()
            .filter_map(|component| component.as_os_str().to_str())
            .collect();

        match components.len() {
            3 => Some(InferredSpec {
                model_type: Some(components[0].to_string()),
                family: components[1].to_string(),
                official_name: components[2].replace('_', " "),
            }),
            2 => Some(InferredSpec {
                model_type: None,
                family: components[0].to_string(),
                official_name: components[1].replace('_', " "),
            }),
            1 => Some(InferredSpec {
                model_type: None,
                family: "unknown".to_string(),
                official_name: components[0].replace('_', " "),
            }),
            _ => None,
        }
    }
}

struct InferredSpec {
    model_type: Option<String>,
    family: String,
    official_name: String,
}

#[cfg(test)]
mod custody_tests {
    use super::super::tests::{completed_download, custody_fixture, orphan_spec, real_admission};
    use super::*;
    use crate::PumasError;
    #[tokio::test]
    async fn custody_guard_rechecks_a_real_stale_orphan_scan_after_admission() {
        let (_temp, library, downloads, tasks, root) = custody_fixture().await;
        let model = library.build_model_path("vision", "publisher", "model");
        std::fs::create_dir_all(&model).unwrap();
        std::fs::write(model.join("detector.onnx"), b"data").unwrap();
        let importer = ModelImporter::new(library.clone());
        let (scanned_tx, scanned) = tokio::sync::oneshot::channel();
        let (admitted_tx, admitted) = tokio::sync::oneshot::channel();
        let candidate_importer = importer.clone();
        let scan = tokio::spawn(async move {
            let candidates = candidate_importer
                .find_orphan_dirs(candidate_importer.library.library_root(), false);
            scanned_tx.send(candidates.clone()).unwrap();
            admitted.await.unwrap();
            candidate_importer
                .import_in_place(&orphan_spec(&candidates[0]))
                .await
        });
        assert_eq!(scanned.await.unwrap(), vec![model.clone()]);
        // The competing queue admission commits before the stale scan reaches
        // the actual common importer boundary, while no download can yet write.
        real_admission(
            &downloads,
            &root,
            &completed_download(&model, false),
            "racing-download",
        );
        admitted_tx.send(()).unwrap();
        assert!(matches!(
            scan.await.unwrap(),
            Err(PumasError::DownloadRootBusy)
        ));
        assert!(!model.join("metadata.json").exists());
        assert!(library
            .index()
            .get("vision/publisher/model")
            .unwrap()
            .is_none());
        assert_eq!(
            downloads
                .load_lifecycle_inventory_strict()
                .unwrap()
                .queue_admissions
                .len(),
            1
        );
        tasks.shutdown_owned().await.unwrap();
    }
}
