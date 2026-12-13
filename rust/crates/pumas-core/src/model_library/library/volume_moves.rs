//! Library volumes, as `ModelLibrary` operations: registration, the volumes
//! report, journaled moves of a model's payload between volumes, and their
//! recovery. ADR 0013 records the design.
//!
//! A move copies without holding the library lock, so downloads and other
//! models are not blocked. Only the switch (one rename per file) runs under
//! the library's held mutation lock, after proving that the model is
//! unchanged since the copy began.
use super::*;
use crate::model_library::volumes::journal::{
    copy_verified, new_journal, remove_dir_if_present, remove_file_if_present,
    replace_with_symlink, sync_dir, sync_tree, CopyControl, CopyError, JournalKind, JournalPhase,
    JournalStore, MoveJournal, PayloadManifest,
};
use crate::model_library::volumes::placement::{
    payload_dir, payloads_root, placed_payload, scan_model_payload, PayloadEntry, PlacedTarget,
};
use crate::model_library::volumes::registry::{
    space, RegisteredVolume, VolumeRegistry, VolumeResolution,
};
use crate::model_library::volumes::{
    LibraryVolume, LibraryVolumeKind, LibraryVolumeState, LibraryVolumesReport, ModelMoveDirection,
    ModelMoveOutcome, ModelMovePhase, ModelMoveStatus, ModelPlacement, ModelPlacementState,
    RegisterVolumeOutcome, UnregisterVolumeOutcome, VolumeRefusal, VolumeRefusalCode,
    LIBRARY_VOLUMES_CONTRACT_VERSION, PRIMARY_VOLUME_ID, STAGING_DIR, VOLUME_STATE_DIR,
};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

/// How long a switch waits between attempts to take the library lock.
const SWITCH_RETRY: Duration = Duration::from_millis(250);

/// In-memory owner of running and finished moves.
pub(crate) struct VolumeService {
    library_root: PathBuf,
    journals: JournalStore,
    allow_same_filesystem: AtomicBool,
    moves: StdMutex<HashMap<String, MoveEntry>>,
    #[cfg(test)]
    crash_point: StdMutex<Option<(JournalPhase, usize)>>,
}

#[derive(Clone)]
struct MoveEntry {
    status: Arc<StdMutex<ModelMoveStatus>>,
    control: Arc<CopyControl>,
}

impl MoveEntry {
    fn snapshot(&self) -> ModelMoveStatus {
        let mut status = lock(&self.status).clone();
        status.bytes_done = self
            .control
            .bytes_done
            .load(Ordering::Acquire)
            .min(status.bytes_total);
        if status.phase == ModelMovePhase::Completed {
            status.bytes_done = status.bytes_total;
        }
        status
    }

    fn set_phase(&self, phase: ModelMovePhase) {
        lock(&self.status).phase = phase;
    }

    fn running(&self) -> bool {
        let phase = lock(&self.status).phase;
        !phase.is_terminal() && phase != ModelMovePhase::Interrupted
    }
}

fn lock<T>(mutex: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

impl VolumeService {
    pub(crate) fn new(library_root: &Path) -> Self {
        Self {
            library_root: library_root.to_path_buf(),
            journals: JournalStore::new(library_root),
            allow_same_filesystem: AtomicBool::new(false),
            moves: StdMutex::new(HashMap::new()),
            #[cfg(test)]
            crash_point: StdMutex::new(None),
        }
    }

    fn registry(&self) -> VolumeRegistry {
        VolumeRegistry::new(
            &self.library_root,
            self.allow_same_filesystem.load(Ordering::Acquire),
        )
    }

    fn running_move(&self, model_id: &str) -> Option<MoveEntry> {
        lock(&self.moves)
            .get(model_id)
            .filter(|entry| entry.running())
            .cloned()
    }

    /// Admit a move, or refuse when one already holds the model.
    fn begin(&self, plan: &MovePlan) -> std::result::Result<MoveEntry, VolumeRefusal> {
        let mut moves = lock(&self.moves);
        if moves
            .get(&plan.journal.model_id)
            .is_some_and(MoveEntry::running)
        {
            return Err(VolumeRefusal::new(
                VolumeRefusalCode::MoveInProgress,
                format!("{} is already being moved", plan.journal.model_id),
            ));
        }
        let entry = MoveEntry {
            status: Arc::new(StdMutex::new(ModelMoveStatus {
                move_id: plan.journal.move_id.clone(),
                model_id: plan.journal.model_id.clone(),
                volume_id: plan.journal.volume_id.clone(),
                direction: plan.direction(),
                phase: ModelMovePhase::Copying,
                bytes_total: plan.journal.bytes_total,
                bytes_done: 0,
                reason_code: None,
                reason: None,
                started_at: plan.journal.started_at.clone(),
                finished_at: None,
            })),
            control: Arc::new(CopyControl::default()),
        };
        moves.insert(plan.journal.model_id.clone(), entry.clone());
        Ok(entry)
    }

    #[cfg(test)]
    fn crashes_at(&self, phase: JournalPhase, files_done: usize) -> bool {
        *lock(&self.crash_point) == Some((phase, files_done))
    }

    #[cfg(not(test))]
    fn crashes_at(&self, _phase: JournalPhase, _files_done: usize) -> bool {
        false
    }
}

/// One file of a planned move.
#[derive(Debug, Clone)]
struct PlannedFile {
    relative: PathBuf,
    size: u64,
    /// Moving to a volume: the source's modification time when planned.
    modified: Option<SystemTime>,
    /// Moving back: the placed link target when planned.
    link_target: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub(crate) struct MovePlan {
    journal: MoveJournal,
    files: Vec<PlannedFile>,
    model_dir_identity: Option<(u64, u64)>,
    /// Moving back: the manifest recorded when the payload was archived.
    manifest: Option<PayloadManifest>,
}

impl MovePlan {
    fn direction(&self) -> ModelMoveDirection {
        self.journal
            .kind
            .direction()
            .unwrap_or(ModelMoveDirection::ToVolume)
    }

    fn model_dir(&self) -> &Path {
        &self.journal.model_dir
    }

    fn payload_dir(&self) -> PathBuf {
        payload_dir(&self.journal.volume_root, &self.journal.payload_id)
    }

    fn volume_staging(&self) -> PathBuf {
        self.journal
            .volume_root
            .join(VOLUME_STATE_DIR)
            .join(STAGING_DIR)
            .join(&self.journal.move_id)
    }
}

/// How a move ended.
enum MoveEnd {
    Completed,
    Failed(VolumeRefusalCode, String),
    Cancelled,
    /// Stopped with its journal kept; recovery finishes or undoes it.
    Interrupted(String),
}

fn directory_identity(path: &Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::symlink_metadata(path)
            .ok()
            .filter(|metadata| metadata.is_dir())
            .map(|metadata| (metadata.dev(), metadata.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

fn bytes_text(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn refusal<T>(
    code: VolumeRefusalCode,
    reason: impl Into<String>,
) -> Result<std::result::Result<T, VolumeRefusal>> {
    Ok(Err(VolumeRefusal::new(code, reason)))
}

/// Placed links of a model directory, with their paths relative to it.
fn placed_links(model_dir: &Path) -> Vec<(PathBuf, PlacedTarget)> {
    if !model_dir.is_dir() {
        return Vec::new();
    }
    WalkDir::new(model_dir)
        .min_depth(1)
        .into_iter()
        .filter_entry(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_symlink())
        .filter_map(|entry| {
            let target = placed_payload(entry.path())?;
            let relative = entry.path().strip_prefix(model_dir).ok()?.to_path_buf();
            Some((relative, target))
        })
        .collect()
}

fn references_payload(model_dir: &Path, payload_id: &str) -> bool {
    placed_links(model_dir)
        .iter()
        .any(|(_, target)| target.payload_id == payload_id)
}

fn join_error(operation: &str) -> impl FnOnce(tokio::task::JoinError) -> PumasError + '_ {
    move |error| PumasError::Other(format!("Failed to join {operation} task: {error}"))
}

impl ModelLibrary {
    /// Let tests register a second directory on the library's own
    /// filesystem. Production refuses that with `same_volume_as_primary`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn allow_same_filesystem_volumes_for_tests(&self) {
        self.volumes
            .allow_same_filesystem
            .store(true, Ordering::Release);
    }

    #[cfg(all(test, unix))]
    pub(crate) fn set_volume_crash_point(&self, point: Option<(JournalPhase, usize)>) {
        *lock(&self.volumes.crash_point) = point;
    }

    /// The volumes of this library, where each model's payload is, and moves.
    pub async fn list_library_volumes(&self) -> Result<LibraryVolumesReport> {
        let library = self.clone();
        self.store_lifetime
            .spawn_blocking(move || library.list_library_volumes_sync())
            .await
            .map_err(join_error("list library volumes"))?
    }

    pub async fn register_library_volume(
        &self,
        path: &Path,
        label: Option<String>,
    ) -> Result<RegisterVolumeOutcome> {
        let library = self.clone();
        let path = path.to_path_buf();
        self.store_lifetime
            .spawn_blocking(move || {
                let registry = library.volumes.registry();
                Ok(match registry.register(&path, label.as_deref())? {
                    Ok(volume) => {
                        let resolution = registry.resolve(&volume);
                        RegisterVolumeOutcome::Registered {
                            volume: registry.describe(&volume, &resolution, 0, 0),
                        }
                    }
                    Err(refusal) => refusal.into(),
                })
            })
            .await
            .map_err(join_error("register library volume"))?
    }

    pub async fn unregister_library_volume(
        &self,
        volume_id: &str,
    ) -> Result<UnregisterVolumeOutcome> {
        let library = self.clone();
        let volume_id = volume_id.to_string();
        self.store_lifetime
            .spawn_blocking(move || library.unregister_library_volume_sync(&volume_id))
            .await
            .map_err(join_error("unregister library volume"))?
    }

    /// Start moving a model's payload to `volume_id` (or back, with
    /// `"primary"`). The move runs in the background; follow it with
    /// [`Self::list_library_volumes`].
    pub async fn move_model_to_volume(
        &self,
        model_id: &str,
        volume_id: &str,
    ) -> Result<ModelMoveOutcome> {
        let authority = self.mutation_authority()?;
        let library = self.clone();
        let (model, volume) = (model_id.to_string(), volume_id.to_string());
        let planned = self
            .store_lifetime
            .spawn_blocking(move || library.plan_move(&model, &volume))
            .await
            .map_err(join_error("plan model move"))??;
        let plan = match planned {
            Ok(plan) => plan,
            Err(refusal) => return Ok(refusal.into()),
        };
        let entry = match self.volumes.begin(&plan) {
            Ok(entry) => entry,
            Err(refusal) => return Ok(refusal.into()),
        };
        let status = entry.snapshot();
        let library = self.clone();
        authority.tasks().spawn(async move {
            library.run_move(plan, entry).await;
        });
        Ok(ModelMoveOutcome::Accepted { status })
    }

    /// Ask a running move to stop. A move that is already switching
    /// finishes, because stopping half way would leave it split.
    pub async fn cancel_model_move(&self, model_id: &str) -> Result<ModelMoveOutcome> {
        let entry = lock(&self.volumes.moves).get(model_id).cloned();
        let Some(entry) = entry else {
            return Ok(VolumeRefusal::new(
                VolumeRefusalCode::MoveNotFound,
                format!("{model_id} is not being moved"),
            )
            .into());
        };
        if !entry.running() {
            return Ok(VolumeRefusal::new(
                VolumeRefusalCode::MoveFinished,
                format!("the move of {model_id} has already finished"),
            )
            .into());
        }
        entry.control.cancel.store(true, Ordering::Release);
        Ok(ModelMoveOutcome::Accepted {
            status: entry.snapshot(),
        })
    }

    /// Finish or undo moves a previous run left part way, and follow volumes
    /// mounted somewhere new. Steps that need an offline volume wait for it;
    /// a busy library skips this pass, and the next volumes report retries.
    pub async fn recover_volume_moves(&self) -> Result<()> {
        let library = self.clone();
        self.store_lifetime
            .spawn_blocking(move || library.recover_volume_moves_sync(false))
            .await
            .map_err(join_error("recover library volume moves"))?
    }

    /// Online payload roots of registered volumes: the directories a runtime
    /// may follow placed payload links into.
    pub fn online_volume_payload_roots(&self) -> Vec<PathBuf> {
        let registry = self.volumes.registry();
        registry
            .load()
            .unwrap_or_default()
            .iter()
            .filter_map(|volume| registry.resolve(volume).online_root().map(payloads_root))
            .collect()
    }

    /// The root a runtime should contain `path` in: the library root, or the
    /// payload root of the online volume a placed payload resolves into.
    pub fn model_root_containing(&self, path: &Path) -> PathBuf {
        let Ok(canonical) = path.canonicalize() else {
            return self.library_root.clone();
        };
        if canonical.starts_with(&self.library_root) {
            return self.library_root.clone();
        }
        self.online_volume_payload_roots()
            .into_iter()
            .filter_map(|root| root.canonicalize().ok())
            .find(|root| canonical.starts_with(root))
            .unwrap_or_else(|| self.library_root.clone())
    }

    fn list_library_volumes_sync(&self) -> Result<LibraryVolumesReport> {
        // A volume that came back lets waiting recovery steps run now.
        if self.mutation_authority.get().is_some() && !self.volumes.journals.list()?.is_empty() {
            if let Err(error) = self.recover_volume_moves_sync(false) {
                tracing::warn!(%error, "Library volume recovery did not finish");
            }
        }
        let registry = self.volumes.registry();
        let registered = registry.load()?;
        let resolutions: Vec<VolumeResolution> = registered
            .iter()
            .map(|volume| registry.resolve(volume))
            .collect();
        let journals = self.volumes.journals.list()?;
        let moves = lock(&self.volumes.moves).clone();

        let mut placements = Vec::new();
        let mut local_models = 0_u32;
        for record in self.index.list_all()? {
            let model_dir = self.library_root.join(&record.id);
            let links = placed_links(&model_dir);
            if links.is_empty() {
                local_models += 1;
                continue;
            }
            placements.push(self.describe_placement(
                &record.id,
                &links,
                &registered,
                &resolutions,
                &journals,
                &moves,
            ));
        }

        let primary_space = space(&self.library_root);
        let mut volumes = vec![LibraryVolume {
            volume_id: PRIMARY_VOLUME_ID.to_string(),
            kind: LibraryVolumeKind::Primary,
            label: "Library".to_string(),
            root: self.library_display_root.display().to_string(),
            state: LibraryVolumeState::Online,
            offline_code: None,
            offline_reason: None,
            total_bytes: primary_space.0,
            available_bytes: primary_space.1,
            model_count: local_models,
            payload_bytes: 0,
        }];
        for (volume, resolution) in registered.iter().zip(&resolutions) {
            let on_volume = placements
                .iter()
                .filter(|placement| placement.volume_id == volume.volume_id);
            let (count, bytes) = on_volume.fold((0_u32, 0_u64), |(count, bytes), placement| {
                (count + 1, bytes + placement.payload_bytes)
            });
            volumes.push(registry.describe(volume, resolution, count, bytes));
        }

        let mut statuses: Vec<ModelMoveStatus> = moves.values().map(MoveEntry::snapshot).collect();
        for journal in &journals {
            if moves.get(&journal.model_id).is_some_and(MoveEntry::running) {
                continue;
            }
            let Some(direction) = journal.kind.direction() else {
                continue;
            };
            statuses.retain(|status| status.model_id != journal.model_id);
            statuses.push(ModelMoveStatus {
                move_id: journal.move_id.clone(),
                model_id: journal.model_id.clone(),
                volume_id: journal.volume_id.clone(),
                direction,
                phase: ModelMovePhase::Interrupted,
                bytes_total: journal.bytes_total,
                bytes_done: 0,
                reason_code: None,
                reason: Some(self.interruption_reason(journal, &registered, &resolutions)),
                started_at: journal.started_at.clone(),
                finished_at: None,
            });
        }
        statuses.sort_by(|left, right| left.started_at.cmp(&right.started_at));
        Ok(LibraryVolumesReport {
            contract_version: LIBRARY_VOLUMES_CONTRACT_VERSION,
            volumes,
            placements,
            moves: statuses,
        })
    }

    fn interruption_reason(
        &self,
        journal: &MoveJournal,
        registered: &[RegisteredVolume],
        resolutions: &[VolumeResolution],
    ) -> String {
        let offline = registered
            .iter()
            .zip(resolutions)
            .find(|(volume, _)| volume.volume_id == journal.volume_id)
            .and_then(|(_, resolution)| match resolution {
                VolumeResolution::Offline { reason, .. } => Some(reason.clone()),
                VolumeResolution::Online { .. } => None,
            });
        match offline {
            Some(reason) => format!(
                "the move stopped part way and will finish when its volume is back: {reason}"
            ),
            None => "the move stopped part way; Pumas finishes or undoes it at the next start \
                     or when the library is not busy"
                .to_string(),
        }
    }

    fn volume_of_payload(
        &self,
        target: &PlacedTarget,
        registered: &[RegisteredVolume],
    ) -> Option<String> {
        if let Ok(Some(manifest)) = self.volumes.journals.read_manifest(&target.payload_id) {
            return Some(manifest.volume_id);
        }
        registered
            .iter()
            .find(|volume| volume.root == target.volume_root)
            .map(|volume| volume.volume_id.clone())
    }

    fn describe_placement(
        &self,
        model_id: &str,
        links: &[(PathBuf, PlacedTarget)],
        registered: &[RegisteredVolume],
        resolutions: &[VolumeResolution],
        journals: &[MoveJournal],
        moves: &HashMap<String, MoveEntry>,
    ) -> ModelPlacement {
        let (_, first) = &links[0];
        let volume_id = self
            .volume_of_payload(first, registered)
            .unwrap_or_else(|| "unregistered".to_string());
        let manifest = self
            .volumes
            .journals
            .read_manifest(&first.payload_id)
            .ok()
            .flatten();
        let payload_bytes = links
            .iter()
            .map(|(relative, target)| {
                manifest
                    .as_ref()
                    .and_then(|manifest| {
                        manifest.file(&target.relative).or(manifest.file(relative))
                    })
                    .map(|file| file.size)
                    .or_else(|| std::fs::metadata(target.path()).ok().map(|m| m.len()))
                    .unwrap_or(0)
            })
            .sum();
        let resolution = registered
            .iter()
            .zip(resolutions)
            .find(|(volume, _)| volume.volume_id == volume_id)
            .map(|(_, resolution)| resolution);
        let (state, reason) = if moves.get(model_id).is_some_and(MoveEntry::running) {
            (ModelPlacementState::Moving, None)
        } else if journals.iter().any(|journal| journal.model_id == model_id) {
            (
                ModelPlacementState::Interrupted,
                Some("a move of this model stopped part way and waits for recovery".to_string()),
            )
        } else {
            match resolution {
                None => (
                    ModelPlacementState::Offline,
                    Some(format!(
                        "its files are on {}, which is not a registered volume",
                        first.volume_root.display()
                    )),
                ),
                Some(VolumeResolution::Offline { reason, .. }) => {
                    (ModelPlacementState::Offline, Some(reason.clone()))
                }
                Some(VolumeResolution::Online { .. }) => {
                    let missing = links
                        .iter()
                        .filter(|(relative, _)| {
                            !self.library_root.join(model_id).join(relative).exists()
                        })
                        .count();
                    if missing == 0 {
                        (ModelPlacementState::Online, None)
                    } else {
                        (
                            ModelPlacementState::Offline,
                            Some(format!(
                                "{missing} of its files are missing from the volume"
                            )),
                        )
                    }
                }
            }
        };
        ModelPlacement {
            model_id: model_id.to_string(),
            volume_id,
            state,
            reason,
            placed_files: u32::try_from(links.len()).unwrap_or(u32::MAX),
            payload_bytes,
        }
    }

    fn unregister_library_volume_sync(&self, volume_id: &str) -> Result<UnregisterVolumeOutcome> {
        let registry = self.volumes.registry();
        let Some(volume) = registry.find(volume_id)? else {
            return Ok(VolumeRefusal::new(
                VolumeRefusalCode::VolumeNotFound,
                format!("no registered volume has the id {volume_id}"),
            )
            .into());
        };
        let registered = registry.load()?;
        let mut users = BTreeSet::new();
        for record in self.index.list_all()? {
            for (_, target) in placed_links(&self.library_root.join(&record.id)) {
                if self.volume_of_payload(&target, &registered).as_deref() == Some(volume_id) {
                    users.insert(record.id.clone());
                }
            }
        }
        for journal in self.volumes.journals.list()? {
            if journal.volume_id == volume_id {
                users.insert(journal.model_id);
            }
        }
        if !users.is_empty() {
            let shown: Vec<_> = users.iter().take(5).cloned().collect();
            return Ok(VolumeRefusal::new(
                VolumeRefusalCode::VolumeInUse,
                format!(
                    "{} has payload of {} model(s) ({}); move them back first",
                    volume.label,
                    users.len(),
                    shown.join(", ")
                ),
            )
            .into());
        }
        registry.unregister(volume_id)?;
        Ok(UnregisterVolumeOutcome::Unregistered {
            volume_id: volume_id.to_string(),
        })
    }

    fn plan_move(
        &self,
        model_id: &str,
        volume_id: &str,
    ) -> Result<std::result::Result<MovePlan, VolumeRefusal>> {
        let Some(record) = self.index.get(model_id)? else {
            return refusal(
                VolumeRefusalCode::ModelNotFound,
                format!("{model_id} is not in the library"),
            );
        };
        if self.volumes.running_move(model_id).is_some()
            || self
                .volumes
                .journals
                .list()?
                .iter()
                .any(|journal| journal.model_id == model_id)
        {
            return refusal(
                VolumeRefusalCode::MoveInProgress,
                format!("{model_id} is being moved, or a stopped move of it waits for recovery"),
            );
        }
        let external = serde_json::to_value(StorageKind::ExternalReference)
            .map_err(|error| PumasError::Other(error.to_string()))?;
        if record.metadata.get("storage_kind") == Some(&external) {
            return refusal(
                VolumeRefusalCode::NotMovable,
                format!("{model_id} is an external reference; its files are not in the library"),
            );
        }
        if publication_observation::claims_publication(&record.metadata)
            && !crate::models::copied_import_ready_value(&record.metadata)
        {
            return refusal(
                VolumeRefusalCode::NotMovable,
                format!("the import of {model_id} has not finished"),
            );
        }
        let model_dir = self.library_root.join(model_id);
        let Some(model_dir_identity) = directory_identity(&model_dir).or_else(|| {
            // Platforms without inode identity still need a real directory.
            std::fs::symlink_metadata(&model_dir)
                .ok()
                .filter(|metadata| metadata.is_dir())
                .map(|_| (0, 0))
        }) else {
            return refusal(
                VolumeRefusalCode::NotMovable,
                format!("{} is not a directory in the library", model_dir.display()),
            );
        };
        if model_dir.join(".pumas_download").exists() {
            return refusal(
                VolumeRefusalCode::NotMovable,
                format!("{model_id} is still downloading or its download is unfinished"),
            );
        }
        let scan = scan_model_payload(&model_dir)
            .map_err(|error| PumasError::io_with_path(error, &model_dir))?;
        if scan.partial {
            return refusal(
                VolumeRefusalCode::NotMovable,
                format!("{model_id} has unfinished download parts"),
            );
        }
        if scan.entries.is_empty() {
            return refusal(
                VolumeRefusalCode::NotMovable,
                format!("{model_id} has no weight files to move"),
            );
        }
        if scan
            .entries
            .iter()
            .any(|entry| entry.relative().to_str().is_none())
        {
            return refusal(
                VolumeRefusalCode::NotMovable,
                format!("{model_id} has file names that are not valid Unicode"),
            );
        }
        let registry = self.volumes.registry();
        if volume_id == PRIMARY_VOLUME_ID {
            self.plan_move_back(model_id, &model_dir, model_dir_identity, &scan, &registry)
        } else {
            self.plan_move_out(
                model_id,
                volume_id,
                &model_dir,
                model_dir_identity,
                &scan,
                &registry,
            )
        }
    }

    fn plan_move_out(
        &self,
        model_id: &str,
        volume_id: &str,
        model_dir: &Path,
        model_dir_identity: (u64, u64),
        scan: &crate::model_library::volumes::placement::PayloadScan,
        registry: &VolumeRegistry,
    ) -> Result<std::result::Result<MovePlan, VolumeRefusal>> {
        let Some(volume) = registry.find(volume_id)? else {
            return refusal(
                VolumeRefusalCode::VolumeNotFound,
                format!("no registered volume has the id {volume_id}"),
            );
        };
        if scan.placed().next().is_some() {
            let registered = registry.load()?;
            let all_here = scan.placed().all(|(_, target)| {
                self.volume_of_payload(target, &registered).as_deref() == Some(volume_id)
            });
            return if all_here && scan.regular_count() == 0 {
                refusal(
                    VolumeRefusalCode::AlreadyOnVolume,
                    format!("{model_id} is already on {}", volume.label),
                )
            } else {
                refusal(
                    VolumeRefusalCode::SplitPlacement,
                    format!(
                        "{model_id} already has files on another volume; move it back to the library first"
                    ),
                )
            };
        }
        let linked: Vec<String> = scan
            .entries
            .iter()
            .filter_map(|entry| match entry {
                PayloadEntry::Regular {
                    relative, links, ..
                } if *links > 1 => Some(relative.display().to_string()),
                _ => None,
            })
            .collect();
        if !linked.is_empty() {
            return refusal(
                VolumeRefusalCode::HardLinks,
                format!(
                    "{} of {model_id} also has other hard links (for example in an app), which would keep \
                     the bytes on this drive; remove those links first",
                    linked.join(", ")
                ),
            );
        }
        let volume_root = match registry.resolve(&volume) {
            VolumeResolution::Online { root } => root,
            VolumeResolution::Offline { reason, .. } => {
                return refusal(
                    VolumeRefusalCode::VolumeOffline,
                    format!("{} is offline: {reason}", volume.label),
                );
            }
        };
        let mut files = Vec::new();
        for entry in &scan.entries {
            if let PayloadEntry::Regular { relative, size, .. } = entry {
                let metadata = std::fs::metadata(model_dir.join(relative))
                    .map_err(|error| PumasError::io_with_path(error, model_dir.join(relative)))?;
                files.push(PlannedFile {
                    relative: relative.clone(),
                    size: *size,
                    modified: metadata.modified().ok(),
                    link_target: None,
                });
            }
        }
        let bytes_total: u64 = files.iter().map(|file| file.size).sum();
        if let Some(refused) = insufficient_space(&volume_root, bytes_total, &volume.label) {
            return Ok(Err(refused));
        }
        let payload_id = uuid::Uuid::new_v4().to_string();
        Ok(Ok(MovePlan {
            journal: new_journal(
                JournalKind::ToVolume,
                model_id,
                model_dir,
                volume_id,
                &volume_root,
                &payload_id,
                bytes_total,
            ),
            files,
            model_dir_identity: Some(model_dir_identity),
            manifest: None,
        }))
    }

    fn plan_move_back(
        &self,
        model_id: &str,
        model_dir: &Path,
        model_dir_identity: (u64, u64),
        scan: &crate::model_library::volumes::placement::PayloadScan,
        registry: &VolumeRegistry,
    ) -> Result<std::result::Result<MovePlan, VolumeRefusal>> {
        let placed: Vec<(&Path, &PlacedTarget)> = scan.placed().collect();
        let Some((_, first)) = placed.first() else {
            return refusal(
                VolumeRefusalCode::AlreadyOnVolume,
                format!("{model_id} is already in the library"),
            );
        };
        if placed
            .iter()
            .any(|(_, target)| target.payload_id != first.payload_id)
        {
            return refusal(
                VolumeRefusalCode::SplitPlacement,
                format!("{model_id} has files in more than one archived payload"),
            );
        }
        let registered = registry.load()?;
        let Some(volume_id) = self.volume_of_payload(first, &registered) else {
            return refusal(
                VolumeRefusalCode::VolumeNotFound,
                format!(
                    "the files of {model_id} are on {}, which is not a registered volume",
                    first.volume_root.display()
                ),
            );
        };
        let Some(volume) = registered
            .iter()
            .find(|volume| volume.volume_id == volume_id)
        else {
            return refusal(
                VolumeRefusalCode::VolumeNotFound,
                format!("the volume {volume_id} holding {model_id} is no longer registered"),
            );
        };
        let volume_root = match registry.resolve(volume) {
            VolumeResolution::Online { root } => root,
            VolumeResolution::Offline { reason, .. } => {
                return refusal(
                    VolumeRefusalCode::VolumeOffline,
                    format!("{} is offline: {reason}", volume.label),
                );
            }
        };
        let manifest = self.volumes.journals.read_manifest(&first.payload_id)?;
        let mut files = Vec::new();
        for (relative, target) in &placed {
            let source = payload_dir(&volume_root, &target.payload_id).join(&target.relative);
            let size = match std::fs::metadata(&source) {
                Ok(metadata) if metadata.is_file() => metadata.len(),
                _ => {
                    return refusal(
                        VolumeRefusalCode::NotMovable,
                        format!(
                            "{} is missing from {}; the archived copy is damaged",
                            target.relative.display(),
                            volume.label
                        ),
                    );
                }
            };
            files.push(PlannedFile {
                relative: relative.to_path_buf(),
                size,
                modified: None,
                link_target: std::fs::read_link(model_dir.join(relative)).ok(),
            });
        }
        let bytes_total: u64 = files.iter().map(|file| file.size).sum();
        if let Some(refused) = insufficient_space(&self.library_root, bytes_total, "the library") {
            return Ok(Err(refused));
        }
        Ok(Ok(MovePlan {
            journal: new_journal(
                JournalKind::ToPrimary,
                model_id,
                model_dir,
                &volume_id,
                &volume_root,
                &first.payload_id,
                bytes_total,
            ),
            files,
            model_dir_identity: Some(model_dir_identity),
            manifest,
        }))
    }

    async fn run_move(&self, plan: MovePlan, entry: MoveEntry) {
        // Dropping this (when the owner aborts the task at shutdown) stops
        // the copy at its next block; a switch already under way finishes.
        struct CancelOnDrop(Arc<CopyControl>);
        impl Drop for CancelOnDrop {
            fn drop(&mut self) {
                self.0.cancel.store(true, Ordering::Release);
            }
        }
        let _cancel = CancelOnDrop(entry.control.clone());
        let library = self.clone();
        let worker_entry = entry.clone();
        let model_id = plan.journal.model_id.clone();
        let end = self
            .store_lifetime
            .spawn_blocking(move || library.execute_move(&plan, &worker_entry))
            .await
            .unwrap_or_else(|error| {
                MoveEnd::Interrupted(format!("the move task stopped unexpectedly: {error}"))
            });
        let mut status = lock(&entry.status);
        status.finished_at = Some(chrono::Utc::now().to_rfc3339());
        match end {
            MoveEnd::Completed => status.phase = ModelMovePhase::Completed,
            MoveEnd::Cancelled => {
                status.phase = ModelMovePhase::Cancelled;
                status.reason_code = Some(VolumeRefusalCode::Cancelled);
                status.reason = Some("the move was cancelled; the model was not changed".into());
            }
            MoveEnd::Failed(code, reason) => {
                status.phase = ModelMovePhase::Failed;
                status.reason_code = Some(code);
                status.reason = Some(reason);
            }
            MoveEnd::Interrupted(reason) => {
                status.phase = ModelMovePhase::Interrupted;
                status.reason = Some(reason);
            }
        }
        tracing::info!(model_id, phase = ?status.phase, reason = ?status.reason, "Library volume move ended");
    }

    fn execute_move(&self, plan: &MovePlan, entry: &MoveEntry) -> MoveEnd {
        match plan.journal.kind {
            JournalKind::ToVolume => self.execute_move_out(plan, entry),
            JournalKind::ToPrimary => self.execute_move_back(plan, entry),
            JournalKind::DeletePayload => {
                MoveEnd::Failed(VolumeRefusalCode::NotMovable, "not a move".to_string())
            }
        }
    }

    fn execute_move_out(&self, plan: &MovePlan, entry: &MoveEntry) -> MoveEnd {
        let journals = &self.volumes.journals;
        let mut journal = plan.journal.clone();
        if let Err(error) = journals.write(&journal) {
            return MoveEnd::Failed(VolumeRefusalCode::CopyFailed, error.to_string());
        }
        let staging = plan.volume_staging();
        let mut verified = Vec::new();
        for (index, file) in plan.files.iter().enumerate() {
            if self.volumes.crashes_at(JournalPhase::Copying, index) {
                return MoveEnd::Interrupted("simulated crash".into());
            }
            let source = plan.model_dir().join(&file.relative);
            match copy_verified(&source, &staging.join(&file.relative), None, &entry.control) {
                Ok(mut copied) => {
                    copied.relative = file.relative.clone();
                    verified.push(copied);
                }
                Err(error) => return self.abandon_copy(&journal, error),
            }
        }
        if let Err(error) = sync_tree(&staging) {
            return self.abandon_copy(&journal, CopyError::Io(error));
        }
        entry.set_phase(ModelMovePhase::Verifying);
        journal.files = verified;
        journal.phase = JournalPhase::Verified;
        let published = journals
            .write_manifest(&PayloadManifest::new(&journal))
            .and_then(|()| journals.write(&journal))
            .and_then(|()| publish_staging(&staging, &plan.payload_dir()));
        if let Err(error) = published {
            return self.abandon_copy(&journal, CopyError::Io(error));
        }
        if self.volumes.crashes_at(JournalPhase::Verified, 0) {
            return MoveEnd::Interrupted("simulated crash".into());
        }

        let guard = match self.acquire_switch(plan, entry) {
            Ok(guard) => guard,
            Err(end) => {
                self.discard_unswitched(&journal);
                return end;
            }
        };
        if let Err(reason) = validate_unchanged(plan) {
            self.discard_unswitched(&journal);
            return MoveEnd::Failed(VolumeRefusalCode::ChangedDuringMove, reason);
        }
        entry.set_phase(ModelMovePhase::Switching);
        journal.phase = JournalPhase::Switching;
        if let Err(error) = journals.write(&journal) {
            self.discard_unswitched(&journal);
            return MoveEnd::Failed(VolumeRefusalCode::CopyFailed, error.to_string());
        }
        let payload = plan.payload_dir();
        for (index, file) in journal.files.iter().enumerate() {
            if self.volumes.crashes_at(JournalPhase::Switching, index) {
                return MoveEnd::Interrupted("simulated crash".into());
            }
            if let Err(error) = replace_with_symlink(
                &plan.model_dir().join(&file.relative),
                &payload.join(&file.relative),
                &journal.move_id,
            ) {
                return MoveEnd::Interrupted(format!(
                    "switching {} failed ({error}); recovery finishes the move",
                    file.relative.display()
                ));
            }
        }
        if let Err(error) = journals.remove(&journal.move_id) {
            tracing::warn!(%error, "Could not remove a finished move journal");
        }
        drop(guard);
        self.after_switch(&journal.model_id);
        MoveEnd::Completed
    }

    fn execute_move_back(&self, plan: &MovePlan, entry: &MoveEntry) -> MoveEnd {
        let journals = &self.volumes.journals;
        let mut journal = plan.journal.clone();
        if let Err(error) = journals.write(&journal) {
            return MoveEnd::Failed(VolumeRefusalCode::CopyFailed, error.to_string());
        }
        let staging = journals.primary_staging(&journal.move_id);
        let payload = plan.payload_dir();
        let mut verified = Vec::new();
        for (index, file) in plan.files.iter().enumerate() {
            if self.volumes.crashes_at(JournalPhase::Copying, index) {
                return MoveEnd::Interrupted("simulated crash".into());
            }
            let archived = file
                .link_target
                .as_deref()
                .and_then(crate::model_library::volumes::placement::parse_placed_target)
                .map(|target| target.relative)
                .unwrap_or_else(|| file.relative.clone());
            let expected = plan
                .manifest
                .as_ref()
                .and_then(|manifest| manifest.file(&archived).or(manifest.file(&file.relative)));
            match copy_verified(
                &payload.join(&archived),
                &staging.join(&file.relative),
                expected,
                &entry.control,
            ) {
                Ok(mut copied) => {
                    copied.relative = file.relative.clone();
                    verified.push(copied);
                }
                Err(error) => return self.abandon_copy(&journal, error),
            }
        }
        if let Err(error) = sync_tree(&staging) {
            return self.abandon_copy(&journal, CopyError::Io(error));
        }
        entry.set_phase(ModelMovePhase::Verifying);
        journal.files = verified;
        journal.phase = JournalPhase::Verified;
        if let Err(error) = journals.write(&journal) {
            return self.abandon_copy(&journal, CopyError::Io(error));
        }
        if self.volumes.crashes_at(JournalPhase::Verified, 0) {
            return MoveEnd::Interrupted("simulated crash".into());
        }

        let guard = match self.acquire_switch(plan, entry) {
            Ok(guard) => guard,
            Err(end) => {
                self.discard_unswitched(&journal);
                return end;
            }
        };
        if let Err(reason) = validate_unchanged(plan) {
            self.discard_unswitched(&journal);
            return MoveEnd::Failed(VolumeRefusalCode::ChangedDuringMove, reason);
        }
        entry.set_phase(ModelMovePhase::Switching);
        journal.phase = JournalPhase::Switching;
        if let Err(error) = journals.write(&journal) {
            self.discard_unswitched(&journal);
            return MoveEnd::Failed(VolumeRefusalCode::CopyFailed, error.to_string());
        }
        for (index, file) in journal.files.iter().enumerate() {
            if self.volumes.crashes_at(JournalPhase::Switching, index) {
                return MoveEnd::Interrupted("simulated crash".into());
            }
            let path = plan.model_dir().join(&file.relative);
            let renamed = std::fs::rename(staging.join(&file.relative), &path)
                .map_err(|error| PumasError::io_with_path(error, &path))
                .and_then(|()| path.parent().map_or(Ok(()), sync_dir));
            if let Err(error) = renamed {
                return MoveEnd::Interrupted(format!(
                    "switching {} failed ({error}); recovery finishes the move",
                    file.relative.display()
                ));
            }
        }
        entry.set_phase(ModelMovePhase::Cleaning);
        journal.phase = JournalPhase::Cleaning;
        if let Err(error) = journals.write(&journal) {
            return MoveEnd::Interrupted(format!(
                "the model is back in the library, but its archived copy could not be scheduled for removal: {error}"
            ));
        }
        drop(guard);
        self.after_switch(&journal.model_id);
        if self.volumes.crashes_at(JournalPhase::Cleaning, 0) {
            return MoveEnd::Interrupted("simulated crash".into());
        }
        match self.clean_moved_back(&journal) {
            Ok(()) => MoveEnd::Completed,
            Err(error) => MoveEnd::Interrupted(format!(
                "the model is back in the library; removing its archived copy failed ({error}) and is retried later"
            )),
        }
    }

    /// Wait for the library lock (other work holds it only briefly), then
    /// hold it for the switch. Cancellation is honoured while waiting.
    fn acquire_switch(
        &self,
        plan: &MovePlan,
        entry: &MoveEntry,
    ) -> std::result::Result<crate::model_library::mutation_authority::LibraryMutationGuard, MoveEnd>
    {
        let authority = self
            .mutation_authority()
            .map_err(|error| MoveEnd::Failed(VolumeRefusalCode::CopyFailed, error.to_string()))?;
        let targets = [(
            plan.journal.model_id.clone(),
            plan.model_dir().to_path_buf(),
        )];
        loop {
            if entry.control.cancelled() {
                return Err(MoveEnd::Cancelled);
            }
            match authority.protect_metadata(&targets) {
                Ok(mut guard) => {
                    guard.mark_started();
                    return Ok(guard);
                }
                Err(PumasError::DownloadRootBusy) => std::thread::sleep(SWITCH_RETRY),
                Err(error) => {
                    return Err(MoveEnd::Failed(
                        VolumeRefusalCode::ChangedDuringMove,
                        format!("the model cannot be switched now: {error}"),
                    ))
                }
            }
        }
    }

    fn after_switch(&self, model_id: &str) {
        if let Err(error) = self.index.delete_model_package_facts_cache(model_id) {
            tracing::warn!(model_id, %error, "Could not refresh package facts after a move");
        }
    }

    /// End a move before its switch: the source is untouched, so everything
    /// the move wrote is discarded.
    fn abandon_copy(&self, journal: &MoveJournal, error: CopyError) -> MoveEnd {
        self.discard_unswitched(journal);
        match error {
            CopyError::Cancelled => MoveEnd::Cancelled,
            CopyError::SourceChanged(reason) => {
                MoveEnd::Failed(VolumeRefusalCode::ChangedDuringMove, reason)
            }
            CopyError::Mismatch(reason) => {
                MoveEnd::Failed(VolumeRefusalCode::VerificationFailed, reason)
            }
            CopyError::Io(error) => {
                MoveEnd::Failed(VolumeRefusalCode::CopyFailed, error.to_string())
            }
        }
    }

    /// Remove what a move wrote before its switch, then its journal. When a
    /// step fails the journal stays and recovery retries.
    fn discard_unswitched(&self, journal: &MoveJournal) {
        let result = match journal.kind {
            JournalKind::ToVolume => {
                let staging = journal
                    .volume_root
                    .join(VOLUME_STATE_DIR)
                    .join(STAGING_DIR)
                    .join(&journal.move_id);
                let payload = payload_dir(&journal.volume_root, &journal.payload_id);
                if references_payload(&journal.model_dir, &journal.payload_id) {
                    // Never remove bytes a model links to.
                    Err(PumasError::Other(
                        "the model already links to the copied payload".into(),
                    ))
                } else {
                    remove_dir_if_present(&staging)
                        .and_then(|()| remove_dir_if_present(&payload))
                        .and_then(|()| self.volumes.journals.remove_manifest(&journal.payload_id))
                }
            }
            JournalKind::ToPrimary => {
                remove_dir_if_present(&self.volumes.journals.primary_staging(&journal.move_id))
            }
            JournalKind::DeletePayload => Ok(()),
        };
        match result.and_then(|()| self.volumes.journals.remove(&journal.move_id)) {
            Ok(()) => {}
            Err(error) => tracing::warn!(
                move_id = journal.move_id,
                %error,
                "Could not discard an unfinished move; recovery retries"
            ),
        }
    }

    fn clean_moved_back(&self, journal: &MoveJournal) -> Result<()> {
        let registry = self.volumes.registry();
        let root = registry.find(&journal.volume_id)?.and_then(|volume| {
            registry
                .resolve(&volume)
                .online_root()
                .map(Path::to_path_buf)
        });
        remove_dir_if_present(&self.volumes.journals.primary_staging(&journal.move_id))?;
        let Some(root) = root else {
            return Err(PumasError::Other(
                "the volume holding the archived copy is offline".into(),
            ));
        };
        if !references_payload(&journal.model_dir, &journal.payload_id) {
            remove_dir_if_present(&payload_dir(&root, &journal.payload_id))?;
            sync_dir(&payloads_root(&root))?;
        }
        self.volumes.journals.remove_manifest(&journal.payload_id)?;
        self.volumes.journals.remove(&journal.move_id)
    }

    /// Recovery under the library's root grant. With `wait` false, a busy
    /// library skips this pass (it runs again on the next report).
    fn recover_volume_moves_sync(&self, wait: bool) -> Result<()> {
        let Some(authority) = self.mutation_authority.get() else {
            return Ok(());
        };
        let _grant = loop {
            match authority.root().try_acquire_execution_grant() {
                Ok(grant) => break grant,
                Err(PumasError::DownloadRootBusy) if wait => std::thread::sleep(SWITCH_RETRY),
                Err(PumasError::DownloadRootBusy) => return Ok(()),
                Err(error) => return Err(error),
            }
        };
        self.follow_moved_volumes()?;
        for journal in self.volumes.journals.list()? {
            if self.volumes.running_move(&journal.model_id).is_some() {
                continue;
            }
            match self.recover_journal(&journal) {
                Ok(true) => tracing::info!(
                    move_id = journal.move_id,
                    model_id = journal.model_id,
                    phase = ?journal.phase,
                    "Recovered an unfinished library volume move"
                ),
                Ok(false) => tracing::info!(
                    move_id = journal.move_id,
                    model_id = journal.model_id,
                    "An unfinished library volume move waits for its volume"
                ),
                Err(error) => tracing::warn!(
                    move_id = journal.move_id,
                    model_id = journal.model_id,
                    %error,
                    "Could not recover an unfinished library volume move"
                ),
            }
        }
        Ok(())
    }

    /// Finish or undo one journaled step. `Ok(false)` when it needs a volume
    /// that is offline; the journal then stays.
    fn recover_journal(&self, journal: &MoveJournal) -> Result<bool> {
        let registry = self.volumes.registry();
        let root = registry.find(&journal.volume_id)?.and_then(|volume| {
            registry
                .resolve(&volume)
                .online_root()
                .map(Path::to_path_buf)
        });
        // The volume may be mounted somewhere new since the journal was written.
        let mut journal = journal.clone();
        if let Some(root) = &root {
            journal.volume_root = root.clone();
        }
        match (journal.kind, journal.phase) {
            (JournalKind::ToPrimary, JournalPhase::Copying | JournalPhase::Verified) => {
                self.discard_unswitched(&journal);
                Ok(true)
            }
            (JournalKind::ToVolume, JournalPhase::Copying | JournalPhase::Verified) => {
                if root.is_none() {
                    return Ok(false);
                }
                if references_payload(&journal.model_dir, &journal.payload_id) {
                    return self.roll_forward_out(&journal).map(|()| true);
                }
                self.discard_unswitched(&journal);
                Ok(true)
            }
            (JournalKind::ToVolume, _) => {
                if root.is_none() {
                    return Ok(false);
                }
                self.roll_forward_out(&journal).map(|()| true)
            }
            (JournalKind::ToPrimary, JournalPhase::Switching) => {
                self.roll_forward_back(&journal)?;
                journal.phase = JournalPhase::Cleaning;
                self.volumes.journals.write(&journal)?;
                self.after_switch(&journal.model_id);
                self.finish_cleaning(&journal, root.is_some())
            }
            (JournalKind::ToPrimary, JournalPhase::Cleaning) | (JournalKind::DeletePayload, _) => {
                self.finish_cleaning(&journal, root.is_some())
            }
        }
    }

    fn finish_cleaning(&self, journal: &MoveJournal, online: bool) -> Result<bool> {
        if !online {
            return Ok(false);
        }
        if journal.kind == JournalKind::DeletePayload {
            let model_dir = self.library_root.join(&journal.model_id);
            if !references_payload(&model_dir, &journal.payload_id)
                && !references_payload(&journal.model_dir, &journal.payload_id)
            {
                remove_dir_if_present(&payload_dir(&journal.volume_root, &journal.payload_id))?;
                self.volumes.journals.remove_manifest(&journal.payload_id)?;
            }
            self.volumes.journals.remove(&journal.move_id)?;
            return Ok(true);
        }
        self.clean_moved_back(journal).map(|()| true)
    }

    /// Complete a switch to a volume: every file becomes a link to its
    /// verified copy. A source is replaced only while it still has the
    /// recorded size.
    fn roll_forward_out(&self, journal: &MoveJournal) -> Result<()> {
        let payload = payload_dir(&journal.volume_root, &journal.payload_id);
        let manifest = self.volumes.journals.read_manifest(&journal.payload_id)?;
        let files = if journal.files.is_empty() {
            manifest.map(|manifest| manifest.files).unwrap_or_default()
        } else {
            journal.files.clone()
        };
        for file in &files {
            let copy = payload.join(&file.relative);
            let copy_size = std::fs::metadata(&copy).map(|metadata| metadata.len()).ok();
            if copy_size != Some(file.size) {
                return Err(PumasError::Other(format!(
                    "the archived copy {} is missing or incomplete; the original was kept",
                    copy.display()
                )));
            }
            let path = journal.model_dir.join(&file.relative);
            match std::fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    if placed_payload(&path).map(|target| target.payload_id)
                        != Some(journal.payload_id.clone())
                    {
                        replace_with_symlink(&path, &copy, &journal.move_id)?;
                    }
                }
                Ok(metadata) if metadata.is_file() && metadata.len() == file.size => {
                    replace_with_symlink(&path, &copy, &journal.move_id)?;
                }
                Ok(_) => {
                    return Err(PumasError::Other(format!(
                        "{} changed since the move began; the move is left for a person to inspect",
                        path.display()
                    )))
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    if journal.model_dir.is_dir() {
                        replace_with_symlink(&path, &copy, &journal.move_id)?;
                    }
                }
                Err(error) => return Err(PumasError::io_with_path(error, &path)),
            }
            remove_file_if_present(&crate::model_library::volumes::journal::switch_temp_path(
                &path,
                &journal.move_id,
            ))?;
        }
        self.volumes.journals.remove(&journal.move_id)?;
        self.after_switch(&journal.model_id);
        Ok(())
    }

    /// Complete a switch back to the library: every staged, verified copy
    /// replaces its link.
    fn roll_forward_back(&self, journal: &MoveJournal) -> Result<()> {
        let staging = self.volumes.journals.primary_staging(&journal.move_id);
        for file in &journal.files {
            let staged = staging.join(&file.relative);
            let path = journal.model_dir.join(&file.relative);
            let staged_size = std::fs::metadata(&staged)
                .map(|metadata| metadata.len())
                .ok();
            if staged_size == Some(file.size) {
                std::fs::rename(&staged, &path)
                    .map_err(|error| PumasError::io_with_path(error, &path))?;
                if let Some(parent) = path.parent() {
                    sync_dir(parent)?;
                }
                continue;
            }
            let in_place = std::fs::symlink_metadata(&path)
                .is_ok_and(|metadata| metadata.is_file() && metadata.len() == file.size);
            if !in_place {
                return Err(PumasError::Other(format!(
                    "neither the staged copy nor the switched file of {} is complete; \
                     the archived copy is kept",
                    path.display()
                )));
            }
        }
        Ok(())
    }

    /// A volume found at a new mount point: record the new root and
    /// re-point the links into it, one atomic replacement each.
    fn follow_moved_volumes(&self) -> Result<()> {
        let registry = self.volumes.registry();
        for volume in registry.load()? {
            let Some(root) = registry
                .resolve(&volume)
                .online_root()
                .map(Path::to_path_buf)
            else {
                continue;
            };
            if root == volume.root {
                continue;
            }
            tracing::info!(
                volume_id = volume.volume_id,
                from = %volume.root.display(),
                to = %root.display(),
                "Library volume found at a new mount point"
            );
            self.repoint_volume_links(&volume.root, &root)?;
            registry.update_root(&volume.volume_id, &root)?;
        }
        Ok(())
    }

    /// Re-point every placed link under `old_root` to the same payload
    /// under `new_root`.
    fn repoint_volume_links(&self, old_root: &Path, new_root: &Path) -> Result<()> {
        for record in self.index.list_all()? {
            let model_dir = self.library_root.join(&record.id);
            for (relative, target) in placed_links(&model_dir) {
                if target.volume_root != old_root {
                    continue;
                }
                let moved = payload_dir(new_root, &target.payload_id).join(&target.relative);
                replace_with_symlink(&model_dir.join(relative), &moved, "repoint")?;
            }
        }
        Ok(())
    }

    /// Before a model directory is deleted: refuse while a move holds the
    /// model or its archived payload is offline; otherwise journal the
    /// payload's removal. Runs under the deletion's held mutation.
    pub(crate) fn prepare_archived_payload_delete(
        &self,
        model_id: &str,
        model_dir: &Path,
    ) -> Result<Vec<MoveJournal>> {
        if self.volumes.running_move(model_id).is_some()
            || self.volumes.journals.list()?.iter().any(|journal| {
                journal.model_id == model_id && journal.kind != JournalKind::DeletePayload
            })
        {
            return Err(PumasError::Validation {
                field: "library_volumes".into(),
                message: format!(
                    "{model_id} is being moved between volumes; cancel the move or wait for it first"
                ),
            });
        }
        let links = placed_links(model_dir);
        if links.is_empty() {
            return Ok(Vec::new());
        }
        let registry = self.volumes.registry();
        let registered = registry.load()?;
        let mut payloads: BTreeMap<String, (String, PathBuf)> = BTreeMap::new();
        for (_, target) in &links {
            if payloads.contains_key(&target.payload_id) {
                continue;
            }
            let Some(volume) = self
                .volume_of_payload(target, &registered)
                .and_then(|id| registered.iter().find(|volume| volume.volume_id == id))
            else {
                // Not a payload this library archived; deleting the model
                // removes only the link.
                continue;
            };
            let root = match registry.resolve(volume) {
                VolumeResolution::Online { root } => root,
                VolumeResolution::Offline { reason, .. } => {
                    return Err(PumasError::Validation {
                        field: "library_volumes".into(),
                        message: format!(
                            "the files of {model_id} are on {}, which is offline ({reason}); \
                             connect it before deleting the model so its archived copy is removed too",
                            volume.label
                        ),
                    });
                }
            };
            payloads.insert(target.payload_id.clone(), (volume.volume_id.clone(), root));
        }
        let mut journals = Vec::new();
        for (payload_id, (volume_id, root)) in payloads {
            let mut journal = new_journal(
                JournalKind::DeletePayload,
                model_id,
                model_dir,
                &volume_id,
                &root,
                &payload_id,
                0,
            );
            journal.phase = JournalPhase::Cleaning;
            self.volumes.journals.write(&journal)?;
            journals.push(journal);
        }
        Ok(journals)
    }

    /// After the model directory is gone: remove its archived payloads.
    pub(crate) fn finish_archived_payload_delete(&self, journals: &[MoveJournal]) {
        for journal in journals {
            if let Err(error) = self.finish_cleaning(journal, true) {
                tracing::warn!(
                    model_id = journal.model_id,
                    %error,
                    "Could not remove the archived copy of a deleted model; recovery retries"
                );
            }
        }
    }
}

/// Make a staged copy visible as a published payload in one rename.
fn publish_staging(staging: &Path, payload: &Path) -> Result<()> {
    let parent = payload
        .parent()
        .ok_or_else(|| PumasError::Other("payload directory has no parent".into()))?;
    std::fs::create_dir_all(parent).map_err(|error| PumasError::io_with_path(error, parent))?;
    std::fs::rename(staging, payload).map_err(|error| PumasError::io_with_path(error, payload))?;
    sync_dir(parent)?;
    if let Some(staging_parent) = staging.parent() {
        sync_dir(staging_parent)?;
    }
    Ok(())
}

fn insufficient_space(root: &Path, needed: u64, label: &str) -> Option<VolumeRefusal> {
    let available = fs2::available_space(root).ok()?;
    (available < needed).then(|| {
        VolumeRefusal::new(
            VolumeRefusalCode::InsufficientSpace,
            format!(
                "{label} has {} free; the move needs {}",
                bytes_text(available),
                bytes_text(needed)
            ),
        )
    })
}

/// Prove the model is as it was planned: the same directory, and each file
/// to switch unchanged.
fn validate_unchanged(plan: &MovePlan) -> std::result::Result<(), String> {
    let model_dir = plan.model_dir();
    if let Some(identity) = plan
        .model_dir_identity
        .filter(|identity| *identity != (0, 0))
    {
        if directory_identity(model_dir) != Some(identity) {
            return Err(format!(
                "{} was deleted, renamed or replaced while it was copied",
                plan.journal.model_id
            ));
        }
    } else if !model_dir.is_dir() {
        return Err(format!("{} is gone", plan.journal.model_id));
    }
    for file in &plan.files {
        let path = model_dir.join(&file.relative);
        let metadata = std::fs::symlink_metadata(&path).map_err(|_| {
            format!(
                "{} disappeared while it was copied",
                file.relative.display()
            )
        })?;
        let unchanged = match &file.link_target {
            Some(target) => {
                metadata.file_type().is_symlink()
                    && std::fs::read_link(&path).ok().as_ref() == Some(target)
            }
            None => {
                metadata.is_file()
                    && metadata.len() == file.size
                    && metadata.modified().ok() == file.modified
                    && link_count(&metadata) == 1
            }
        };
        if !unchanged {
            return Err(format!(
                "{} changed while it was copied",
                file.relative.display()
            ));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn link_count(metadata: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    metadata.nlink()
}

#[cfg(not(unix))]
fn link_count(_metadata: &std::fs::Metadata) -> u64 {
    1
}

#[cfg(test)]
#[path = "volume_moves_tests.rs"]
mod volume_moves_tests;
