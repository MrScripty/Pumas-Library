//! Library volumes, as `ModelLibrary` operations: registration, the volumes
//! report, journaled moves of a model's payload between volumes, and their
//! recovery. ADR 0013 records the design.
//!
//! A move copies without holding the library lock, so downloads and other
//! models are not blocked. Only the switch (one rename per file) runs under
//! the library's held mutation lock, after proving that the model is
//! unchanged since the copy began.
use super::*;
use crate::model_library::volumes::alone::AloneVolume;
use crate::model_library::volumes::filesystem::{
    admit_volume, admit_writes, files_too_large, hard_link_count, in_use_hint,
    library_drive_failure, read_only_file, replace_blocked, replaceable, symlink_privilege_missing,
    write_failure_code, FilesystemProbe,
};
use crate::model_library::volumes::finder::{self, OwnVolumes, VolumeFinder};
use crate::model_library::volumes::homes::{
    self, copy_problem, look, missing_bytes, ModelFiles, Settled,
};
use crate::model_library::volumes::journal::{
    copy_verified, file_identity, hash_file, new_journal, remove_dir_if_present,
    remove_file_if_present, replace_with_symlink, sync_dir, sync_tree, CopyControl, CopyError,
    Copying, FileIdentity, JournalKind, JournalPhase, JournalStore, ManifestFile, MoveJournal,
    PayloadManifest, PAYLOAD_RECORD,
};
use crate::model_library::volumes::look::LookRefusal;
use crate::model_library::volumes::placement::{
    home_dir, is_within, payloads_root, placed_payload, same_path, scan_model_payload,
    volume_library, PayloadEntry, PlacedCopy, PlacedTarget,
};
use crate::model_library::volumes::registry::{
    library_identity, lock_registry, space, AddedVolume, LibraryIdentity, RegisteredVolume,
    VolumeRegistry, VolumeResolution,
};
use crate::model_library::volumes::ForgottenVolume;
use crate::model_library::volumes::{
    bytes_text, CheckVolumeOutcome, DismissFoundVolumeOutcome, FoundVolumeContents, LibraryVolume,
    LibraryVolumeIssue, LibraryVolumeIssueCode, LibraryVolumeKind, LibraryVolumeState,
    LibraryVolumesReport, ModelMoveDirection, ModelMoveOutcome, ModelMovePhase, ModelMoveStatus,
    ModelPlacement, ModelPlacementState, MountSource, OpenFoundVolumeOutcome,
    RegisterVolumeOutcome, UnregisterVolumeOutcome, VolumeRefusal, VolumeRefusalCode,
    LIBRARY_VOLUMES_CONTRACT_VERSION, PRIMARY_VOLUME_ID, PRIMARY_VOLUME_LABEL, STAGING_DIR,
    VOLUME_STATE_DIR,
};
use std::cmp;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};
use volume_home_moves::{changed_meanwhile, AsRead};

/// How long a switch waits between attempts to take the library lock.
const SWITCH_RETRY: Duration = Duration::from_millis(250);

/// How long a journal whose recovery failed waits before a volumes report
/// tries it again (startup recovery always tries).
const RECOVERY_BACKOFF: Duration = Duration::from_secs(60);

#[cfg(test)]
type SwitchHook = Box<dyn FnOnce(&ModelLibrary) + Send>;
/// Told each step of work on homes, with the name of the step.
#[cfg(test)]
type StepHook = Arc<dyn Fn(&str) + Send + Sync>;

/// In-memory owner of running and finished moves.
pub(crate) struct VolumeService {
    /// The volume that is open without the library it belongs to, if this
    /// Pumas has one open. The library is the volume's own then, and nothing
    /// here has any other volume.
    alone: Option<AloneVolume>,
    /// Where the registrations and journals of this library are: its own
    /// folder, or one on this computer for a volume that is open alone.
    library_root: PathBuf,
    journals: JournalStore,
    allow_same_filesystem: AtomicBool,
    moves: StdMutex<HashMap<String, MoveEntry>>,
    /// Journals whose last recovery failed.
    recovery_failures: StdMutex<HashMap<String, RecoveryFailure>>,
    /// The library root's identity, kept once known.
    library_identity: StdMutex<Option<LibraryIdentity>>,
    /// How volume checks read filesystem facts and make links; tests stand
    /// in other filesystems.
    probe: StdMutex<FilesystemProbe>,
    /// Where volumes that were mounted somewhere else are looked for.
    mounts: StdMutex<MountSource>,
    /// The search for library drives this library does not use.
    finder: Arc<VolumeFinder>,
    /// Held while files or folders of homes on volumes are changed.
    homes_lock: StdMutex<()>,
    /// Cancelled when Pumas closes the library.
    closing: CopyControl,
    /// Told when the volumes need another look: a drive came or left, or a
    /// volume was registered.
    changed: Arc<tokio::sync::Notify>,
    /// Counts the looks at the volumes that are done.
    looked: tokio::sync::watch::Sender<u64>,
    /// Written to while the links of a model change to its renamed folder.
    loads: std::sync::RwLock<()>,
    /// Where the links into each volume were last seen to lead, in this
    /// process. An earlier one can have stopped after it changed some.
    followed: StdMutex<HashMap<String, PathBuf>>,
    /// How far the models of v0.9.0 on each volume are completed.
    completing: StdMutex<HashMap<String, crate::model_library::volumes::VolumeCompletion>>,
    /// Told when files wait to be hashed.
    unhashed: tokio::sync::Notify,
    /// What reading each connected volume found (ADR 0019 §4).
    readings: StdMutex<HashMap<String, volume_homes::VolumeReading>>,
    /// What cancelled downloads left on volumes in this session, by folder.
    left_files: StdMutex<HashMap<String, volume_downloads::LeftFiles>>,
    #[cfg(test)]
    crash_point: StdMutex<Option<(JournalPhase, usize)>>,
    /// The step at which work on homes stops, as if the process ended.
    #[cfg(test)]
    stop_at: StdMutex<Option<String>>,
    #[cfg(test)]
    at_step: StdMutex<Option<StepHook>>,
    /// Runs once under the switch's lock, before the switch is checked.
    #[cfg(test)]
    before_switch: StdMutex<Option<SwitchHook>>,
}

/// Why finishing a stopped move failed, and when reports ask for it again.
#[derive(Debug)]
struct RecoveryFailure {
    again_at: Instant,
    /// It read large files. Nothing repeats that before `again_at`, unless a
    /// person looks for drives.
    took_long: bool,
    reason: String,
}

#[derive(Clone)]
struct MoveEntry {
    status: Arc<StdMutex<ModelMoveStatus>>,
    control: Arc<CopyControl>,
    /// Windows, moving back: the files on the volume when the move began.
    read: Arc<HashMap<PathBuf, FileOnWindows>>,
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
        Self::with_alone(library_root, None)
    }

    /// For `volume`, open alone. `on_this_computer` is the folder for what
    /// belongs to this computer and not to the drive.
    pub(crate) fn for_alone(volume: AloneVolume, on_this_computer: &Path) -> Self {
        Self::with_alone(on_this_computer, Some(volume))
    }

    fn with_alone(library_root: &Path, alone: Option<AloneVolume>) -> Self {
        let changed = Arc::new(tokio::sync::Notify::new());
        Self {
            alone,
            library_root: library_root.to_path_buf(),
            journals: JournalStore::new(library_root),
            allow_same_filesystem: AtomicBool::new(false),
            moves: StdMutex::new(HashMap::new()),
            recovery_failures: StdMutex::new(HashMap::new()),
            library_identity: StdMutex::new(None),
            probe: StdMutex::new(FilesystemProbe::SYSTEM),
            mounts: StdMutex::new(MountSource::System),
            finder: Arc::new(VolumeFinder::new(
                library_root,
                VolumeRegistry::new(library_root, false).state_dir(),
                Arc::clone(&changed),
            )),
            changed,
            homes_lock: StdMutex::new(()),
            closing: CopyControl::default(),
            loads: std::sync::RwLock::new(()),
            followed: StdMutex::new(HashMap::new()),
            completing: StdMutex::new(HashMap::new()),
            looked: tokio::sync::watch::Sender::new(0),
            unhashed: tokio::sync::Notify::new(),
            readings: StdMutex::new(HashMap::new()),
            left_files: StdMutex::new(HashMap::new()),
            #[cfg(test)]
            crash_point: StdMutex::new(None),
            #[cfg(test)]
            stop_at: StdMutex::new(None),
            #[cfg(test)]
            at_step: StdMutex::new(None),
            #[cfg(test)]
            before_switch: StdMutex::new(None),
        }
    }

    pub(crate) fn alone(&self) -> Option<&AloneVolume> {
        self.alone.as_ref()
    }

    /// Why nothing about this library's other volumes can be done now.
    fn open_alone(&self) -> Option<VolumeRefusal> {
        self.alone.as_ref().map(AloneVolume::refusal)
    }

    fn registry(&self) -> VolumeRegistry {
        let identity = {
            let mut cached = lock(&self.library_identity);
            if cached.is_none() {
                *cached = library_identity(&self.library_root);
            }
            *cached
        };
        VolumeRegistry::with_identity(
            &self.library_root,
            self.allow_same_filesystem.load(Ordering::Acquire),
            identity,
        )
        .with_probe(self.probe())
        .with_mounts(lock(&self.mounts).clone())
    }

    fn probe(&self) -> FilesystemProbe {
        *lock(&self.probe)
    }

    fn running_on_volume(&self, volume_id: &str) -> bool {
        lock(&self.moves)
            .values()
            .any(|entry| entry.running() && lock(&entry.status).volume_id == volume_id)
    }

    fn any_running(&self) -> bool {
        lock(&self.moves).values().any(MoveEntry::running)
    }

    fn recently_failed(&self, move_id: &str) -> bool {
        lock(&self.recovery_failures)
            .get(move_id)
            .is_some_and(|failure| Instant::now() < failure.again_at)
    }

    /// Why the last attempt to finish this move failed.
    pub(super) fn recovery_failure(&self, move_id: &str) -> Option<String> {
        lock(&self.recovery_failures)
            .get(move_id)
            .map(|failure| failure.reason.clone())
    }

    fn running_move(&self, model_id: &str) -> Option<MoveEntry> {
        lock(&self.moves)
            .get(model_id)
            .filter(|entry| entry.running())
            .cloned()
    }

    /// Admit a move, or refuse when one already holds the model.
    fn begin(&self, plan: &MovePlan) -> std::result::Result<MoveEntry, VolumeRefusal> {
        let read = plan
            .files
            .iter()
            .filter(|file| file.link_target.is_some())
            .filter_map(|file| {
                let there = std::fs::canonicalize(plan.model_dir().join(&file.relative)).ok()?;
                Some((file.relative.clone(), file_on_windows(&there)?))
            })
            .collect();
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
            read: Arc::new(read),
        };
        moves.insert(plan.journal.model_id.clone(), entry.clone());
        Ok(entry)
    }

    #[cfg(test)]
    fn crashes_at(&self, phase: JournalPhase, files_done: usize) -> bool {
        *lock(&self.crash_point) == Some((phase, files_done))
            || self.stops_at(&format!("{phase:?} {files_done}"))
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
    /// Moving to a volume: the source's identity when planned.
    identity: Option<FileIdentity>,
    /// Moving back: the placed link target when planned.
    link_target: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub(crate) struct MovePlan {
    journal: MoveJournal,
    files: Vec<PlannedFile>,
    model_dir_identity: Option<(u64, u64)>,
    /// Moving to the primary volume: the manifest recorded when the payload
    /// was placed.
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
}

/// How a move ended.
enum MoveEnd {
    Completed,
    Failed(VolumeRefusalCode, String),
    Cancelled,
    /// Stopped with its journal kept; recovery finishes or undoes it.
    Interrupted(String),
}

/// The drive's serial number, the file's number there and when it was written
/// and created: a file put in its place has another one.
type FileOnWindows = ((u64, u64), Option<SystemTime>, Option<SystemTime>);

fn file_on_windows(path: &Path) -> Option<FileOnWindows> {
    #[cfg(windows)]
    {
        let number = crate::model_library::volumes::filesystem::windows_file_number(path).ok()?;
        let metadata = std::fs::symlink_metadata(path).ok()?;
        // A filesystem that keeps no such number answers zero.
        (number.1 != 0).then(|| (number, metadata.modified().ok(), metadata.created().ok()))
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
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

fn refusal<T>(
    code: VolumeRefusalCode,
    reason: impl Into<String>,
) -> Result<std::result::Result<T, VolumeRefusal>> {
    Ok(Err(VolumeRefusal::new(code, reason)))
}

/// A link of a model to a file on a volume.
struct VolumeLink {
    volume_id: String,
    model_id: String,
    path: PathBuf,
    target: PlacedTarget,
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

fn references_copy(model_dir: &Path, copy: &PlacedCopy) -> bool {
    placed_links(model_dir)
        .iter()
        .any(|(_, target)| copy.holds(target))
}

/// Whether any link anywhere in the library points into `copy`: two
/// model directories can share one payload (a model directory copied with
/// its links), so a payload is removed only when nothing links to it. When
/// part of the library cannot be read, the payload counts as used.
fn library_references_copy(library_root: &Path, copy: &PlacedCopy) -> bool {
    for entry in WalkDir::new(library_root)
        .min_depth(1)
        .into_iter()
        .filter_entry(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
    {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                tracing::warn!(%error, ?copy, "Part of the library could not be read; the placed copy is kept");
                return true;
            }
        };
        if entry.file_type().is_symlink()
            && placed_payload(entry.path()).is_some_and(|target| copy.holds(&target))
        {
            return true;
        }
    }
    false
}

/// Every payload ID a link in the library points into, in one walk; `None`
/// when part of the library cannot be read (then every payload counts as
/// used).
fn library_payload_references(library_root: &Path) -> Option<HashSet<String>> {
    let mut referenced = HashSet::new();
    for entry in WalkDir::new(library_root)
        .min_depth(1)
        .into_iter()
        .filter_entry(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
    {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                tracing::warn!(%error, "Part of the library could not be read; no placed copy is reported unused");
                return None;
            }
        };
        if entry.file_type().is_symlink() {
            if let Some(id) = placed_payload(entry.path())
                .as_ref()
                .and_then(PlacedTarget::payload_id)
            {
                referenced.insert(id.to_string());
            }
        }
    }
    Some(referenced)
}

/// Only a journal stopped while switching holds its model: the model is part
/// switched until recovery finishes it. Every other journal records cleanup
/// of bytes no model uses, and waits without blocking anything.
fn blocks_model(journal: &MoveJournal) -> bool {
    journal.kind != JournalKind::DeletePayload && journal.phase == JournalPhase::Switching
}

/// Files that Windows and macOS put into folders by themselves.
fn of_the_system(relative: &Path) -> bool {
    relative.file_name().is_some_and(|name| {
        let name = name.to_string_lossy();
        name.starts_with("._") || [".DS_Store", "Thumbs.db", "desktop.ini"].contains(&&*name)
    })
}

/// Whether `journal` waits only to remove the copy that a move back left.
pub(super) fn leftover(journal: &MoveJournal) -> bool {
    journal.kind == JournalKind::ToPrimary && journal.phase == JournalPhase::Cleaning
}

/// Whether recovering `journal` needs its volume online.
fn needs_volume(journal: &MoveJournal) -> bool {
    !(journal.kind == JournalKind::ToPrimary
        && matches!(
            journal.phase,
            JournalPhase::Copying | JournalPhase::Verified | JournalPhase::Switching
        ))
}

/// Total size of the regular files under `dir`.
fn tree_bytes(dir: &Path) -> u64 {
    WalkDir::new(dir)
        .into_iter()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_file())
        .filter_map(|entry| entry.metadata().ok())
        .map(|metadata| metadata.len())
        .sum()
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

    /// Stand in another filesystem (FAT, a network share, no symbolic links)
    /// for the volume checks.
    #[cfg(test)]
    pub(crate) fn set_filesystem_probe(&self, probe: FilesystemProbe) {
        *lock(&self.volumes.probe) = probe;
    }

    /// Stand in the mounted drives a volume is found on.
    #[cfg(test)]
    pub(crate) fn set_mounted_drives(&self, mounts: MountSource) {
        *lock(&self.volumes.mounts) = mounts;
    }

    #[cfg(test)]
    pub(crate) fn set_volume_crash_point(&self, point: Option<(JournalPhase, usize)>) {
        *lock(&self.volumes.crash_point) = point;
    }

    /// Stop work on volumes at `step`, as if the process ended there.
    #[cfg(test)]
    pub(crate) fn stop_volume_work_at(&self, step: Option<&str>) {
        *lock(&self.volumes.stop_at) = step.map(str::to_string);
    }

    /// Run `hook` at each step of work on volumes.
    #[cfg(test)]
    pub(crate) fn at_volume_steps(&self, hook: impl Fn(&str) + Send + Sync + 'static) {
        *lock(&self.volumes.at_step) = Some(Arc::new(hook));
    }

    #[cfg(test)]
    pub(crate) fn set_before_switch(&self, hook: SwitchHook) {
        *lock(&self.volumes.before_switch) = Some(hook);
    }

    /// Whether a library volume move holds `model_id` so that it must not be
    /// relocated (reclassified or migrated) now: a move is running, stopped
    /// while switching or has yet to remove the copy it left, a download that
    /// brings it is not finished, its placed files are unreadable (their volume
    /// is offline), which would leave no evidence to classify it by, or its
    /// volume takes no change now.
    pub(crate) fn volume_move_holds(&self, model_id: &str, model_dir: &Path) -> bool {
        if self.volumes.running_move(model_id).is_some() {
            return true;
        }
        let journals = self.volumes.journals.list().unwrap_or_default();
        if journals.iter().any(|journal| {
            // A leftover copy is known by the model's ID and folder.
            journal.model_id == model_id && (blocks_model(journal) || leftover(journal))
        }) {
            return true;
        }
        let links = placed_links(model_dir);
        let of_download = !links.is_empty()
            && self.pending_volume_downloads().map_or(true, |pending| {
                pending.iter().any(|pending| pending.model_id == model_id)
            });
        of_download
            || links
                .iter()
                .any(|(relative, _)| !model_dir.join(relative).exists())
            || self.require_changeable_sync(model_id).is_err()
    }

    /// Why this library has no downloads and no other volumes: one volume is
    /// open without the library it belongs to.
    pub fn open_alone_reason(&self) -> Option<String> {
        self.volumes.open_alone().map(|refusal| refusal.reason)
    }

    /// The volumes of this library, where each model's payload is, and moves.
    pub async fn list_library_volumes(&self) -> Result<LibraryVolumesReport> {
        let library = self.clone();
        self.store_lifetime
            .spawn_blocking(move || library.list_library_volumes_sync())
            .await
            .map_err(join_error("list library volumes"))?
    }

    /// Look for library drives this library does not use, until the task is
    /// dropped (ADR 0019 §7).
    pub(crate) fn find_volumes(
        &self,
        source: MountSource,
    ) -> impl std::future::Future<Output = ()> + Send + 'static {
        // Nothing can be added to a volume, and its drive is marked.
        let finder = (self.volumes.alone.is_none()).then(|| Arc::clone(&self.volumes.finder));
        async move {
            if let Some(finder) = finder {
                finder.run(source).await;
            }
        }
    }

    /// Let the marker of the library's own drive be finished, for a shutdown.
    pub(crate) async fn finish_drive_marker(&self) {
        self.volumes.finder.finish_marking().await;
    }

    /// Look at every connected drive again. The search runs in the
    /// background; follow it with [`Self::list_library_volumes`].
    pub async fn find_library_volumes(&self) -> Result<LibraryVolumesReport> {
        self.volumes.finder.search_again();
        // What was in the way of a volume may be solved.
        lock(&self.volumes.readings).retain(|_, reading| reading.refused.is_none());
        for failure in lock(&self.volumes.recovery_failures).values_mut() {
            failure.again_at = Instant::now();
        }
        self.volumes.changed.notify_one();
        self.list_library_volumes().await
    }

    /// What the found drive `found_id` holds. It is read again now, and
    /// nothing on it is changed.
    pub async fn open_found_library_volume(
        &self,
        found_id: &str,
    ) -> Result<OpenFoundVolumeOutcome> {
        let refused = |refusal: LookRefusal| OpenFoundVolumeOutcome::Refused {
            code: refusal.code,
            reason: refusal.reason,
        };
        let id = found_id.to_string();
        let offer = self
            .with_own_volumes("find the drive to open", move |finder, own| {
                finder.offer(&id, own)
            })
            .await?;
        let marked = match offer {
            Ok((offer, _)) if !offer.can_open => {
                return Ok(refused(LookRefusal::new(offer.code, offer.reason)));
            }
            Ok((_, marked)) => marked,
            Err(refusal) => return Ok(refused(refusal)),
        };
        let sighting = match self.volumes.finder.read_again(&marked).await {
            Ok(sighting) => sighting,
            Err(refusal) => return Ok(refused(refusal)),
        };
        let id = found_id.to_string();
        let opened = self
            .with_own_volumes("describe the opened drive", move |_, own| {
                finder::opened(&id, sighting, own)
            })
            .await?;
        Ok(match opened {
            Ok((volume, contents)) => OpenFoundVolumeOutcome::Opened {
                contents: Box::new(FoundVolumeContents {
                    volume,
                    models: contents.models,
                    left_out: contents.left_out,
                }),
            },
            Err(refusal) => refused(refusal),
        })
    }

    /// Dismiss the offer of a found drive, or offer it again. The choice is
    /// kept with the library.
    pub async fn dismiss_found_library_volume(
        &self,
        found_id: &str,
        dismissed: bool,
    ) -> Result<DismissFoundVolumeOutcome> {
        let library = self.clone();
        let id = found_id.to_string();
        self.with_own_volumes("dismiss the offer of a drive", move |finder, own| {
            Ok(match finder.offer(&id, own) {
                Ok((mut volume, marked)) => {
                    library.volumes.registry().set_dismissed(
                        volume.volume_id.as_deref(),
                        &marked,
                        dismissed,
                    )?;
                    volume.dismissed = dismissed;
                    DismissFoundVolumeOutcome::Recorded { volume }
                }
                Err(refusal) => DismissFoundVolumeOutcome::Refused {
                    code: refusal.code,
                    reason: refusal.reason,
                },
            })
        })
        .await?
    }

    /// Run `work` with what tells this library's drives from others.
    async fn with_own_volumes<T: Send + 'static>(
        &self,
        operation: &'static str,
        work: impl FnOnce(&VolumeFinder, &OwnVolumes<'_>) -> T + Send + 'static,
    ) -> Result<T> {
        let library = self.clone();
        self.store_lifetime
            .spawn_blocking(move || {
                let registry = library.volumes.registry();
                let registered = registry.load()?;
                let resolutions: Vec<VolumeResolution> = registered
                    .iter()
                    .map(|volume| registry.resolve(volume))
                    .collect();
                library.own_volumes(&registry, &registered, &resolutions, |own| {
                    work(&library.volumes.finder, own)
                })
            })
            .await
            .map_err(join_error(operation))?
    }

    fn own_volumes<T>(
        &self,
        registry: &VolumeRegistry,
        registered: &[RegisteredVolume],
        resolutions: &[VolumeResolution],
        work: impl FnOnce(&OwnVolumes<'_>) -> T,
    ) -> Result<T> {
        Ok(work(&OwnVolumes {
            library_root: &self.library_root,
            library_id: crate::model_library::library_id_at(&self.library_root)
                .map(|id| id.to_string()),
            registered,
            resolutions,
            dismissed: &registry.dismissed()?,
            owns: &|marker| registry.owns(marker),
        }))
    }

    pub async fn register_library_volume(
        &self,
        path: &Path,
        label: Option<String>,
        take_over: bool,
    ) -> Result<RegisterVolumeOutcome> {
        if let Some(refusal) = self.volumes.open_alone() {
            return Ok(refusal.into());
        }
        let library = self.clone();
        let path = path.to_path_buf();
        self.store_lifetime
            .spawn_blocking(move || {
                let registry = library.volumes.registry();
                Ok(match registry.add(&path, label.as_deref(), take_over)? {
                    Ok(AddedVolume { volume, continues }) => {
                        // Its records replace what is known of it here
                        // (ADR 0019 §4). One this library had all the time
                        // can be an older copy, which a person decides on.
                        if !continues {
                            library.index.forget_volume_changes(&volume.volume_id)?;
                        }
                        lock(&library.volumes.readings).remove(&volume.volume_id);
                        let resolution = registry.resolve(&volume);
                        if library.mutation_authority.get().is_some() {
                            library.read_volumes(false)?;
                        }
                        library.volumes.changed.notify_one();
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

    /// Whether the volume in `folder` can be opened by itself, which takes
    /// another start of Pumas. Nothing on the drive is changed, except that
    /// Windows keeps an empty `volume.lock` beside the marker.
    pub async fn check_library_volume(&self, folder: &Path) -> Result<CheckVolumeOutcome> {
        let scratch = self.volumes.registry().state_dir();
        let folder = folder.to_path_buf();
        self.store_lifetime
            .spawn_blocking(move || {
                std::fs::create_dir_all(&scratch)
                    .map_err(|error| PumasError::io_with_path(error, &scratch))?;
                Ok(match AloneVolume::open(&folder, &scratch) {
                    Ok(volume) => CheckVolumeOutcome::Ready {
                        volume_id: volume.volume_id().to_string(),
                        label: volume.label().to_string(),
                        root: crate::platform::platform_display_path(volume.root()),
                    },
                    Err(VolumeRefusal { code, reason }) => {
                        CheckVolumeOutcome::Refused { code, reason }
                    }
                })
            })
            .await
            .map_err(join_error("check library volume"))?
    }

    pub async fn unregister_library_volume(
        &self,
        volume_id: &str,
    ) -> Result<UnregisterVolumeOutcome> {
        if let Some(refusal) = self.volumes.open_alone() {
            return Ok(refusal.into());
        }
        let library = self.clone();
        let volume_id = volume_id.to_string();
        self.store_lifetime
            .spawn_blocking(move || library.unregister_library_volume_sync(&volume_id, false))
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
        if let Some(refusal) = self.volumes.open_alone() {
            return Ok(refusal.into());
        }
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
            .map_err(join_error("recover library volume moves"))??;
        Ok(())
    }

    /// The directories of connected volumes that hold model files: a runtime
    /// may follow placed links into them.
    pub fn online_volume_payload_roots(&self) -> Vec<PathBuf> {
        let registry = self.volumes.registry();
        registry
            .load()
            .unwrap_or_default()
            .iter()
            .filter_map(|volume| {
                registry
                    .resolve(volume)
                    .online_root()
                    .map(Path::to_path_buf)
            })
            .flat_map(|root| [payloads_root(&root), volume_library(&root)])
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

    /// Whether a recovery step could run now: a journal no running move
    /// owns, whose volume is online when it needs it, and that did not just
    /// fail. Reports take the library lock only then, so polling during a
    /// long copy never contends with downloads.
    fn has_actionable_journal(&self, journals: &[MoveJournal]) -> Result<bool> {
        self.volumes.registry().load()?;
        Ok(journals.iter().any(|journal| {
            if self.volumes.running_move(&journal.model_id).is_some()
                || self.volumes.recently_failed(&journal.move_id)
            {
                return false;
            }
            !needs_volume(journal) || self.volume_is_online(journal)
        }))
    }

    fn list_library_volumes_sync(&self) -> Result<LibraryVolumesReport> {
        // A volume that came back lets waiting recovery steps run now.
        if self.mutation_authority.get().is_some()
            && self.has_actionable_journal(&self.volumes.journals.list()?)?
        {
            if let Err(error) = self.recover_volume_moves_sync(false) {
                tracing::warn!(%error, "Library volume recovery did not finish");
            }
        }
        if self.mutation_authority.get().is_some() {
            // Work on homes that is under way reads them itself.
            if let Ok(_held) = self.volumes.homes_lock.try_lock() {
                self.read_volumes_held(false)?;
            }
        }
        let registry = self.volumes.registry();
        let registered = registry.load()?;
        let resolutions: Vec<VolumeResolution> = registered
            .iter()
            .map(|volume| registry.resolve(volume))
            .collect();
        for (volume, resolution) in registered.iter().zip(&resolutions) {
            if let Some(root) = resolution.online_root() {
                registry.refresh_marker(volume, root);
            }
        }
        let (journals, unreadable) = self.volumes.journals.list_checked()?;
        let moves = lock(&self.volumes.moves).clone();

        let refusals: HashMap<String, VolumeRefusal> = registered
            .iter()
            .filter_map(|volume| {
                let refusal = self.volumes.changeable_root(&volume.volume_id).err()?;
                Some((volume.volume_id.clone(), refusal))
            })
            .collect();
        let homes: HashSet<String> = self
            .index
            .homes()?
            .into_iter()
            .map(|home| home.model_id)
            .collect();
        let mut placements = Vec::new();
        let mut referenced = HashSet::new();
        let mut local_models = 0_u32;
        for record in self.index.list_all()? {
            let model_dir = self.library_root.join(&record.id);
            let links = placed_links(&model_dir);
            // Asked after the links were read: a model leaves its home after
            // the last of them, when its volume is forgotten.
            let home = match homes.contains(&record.id) {
                true => self.index.home_of(&record.id)?,
                false => None,
            };
            let home_refuses = home.and_then(|home| {
                let volume = registered
                    .iter()
                    .find(|volume| volume.volume_id == home.volume_id)?;
                Some((volume.label.as_str(), refusals.get(&home.volume_id)?))
            });
            if links.is_empty() {
                local_models += 1;
                placements.extend(self.placement_without_links(
                    record.id,
                    home_refuses,
                    &registered,
                    &resolutions,
                    &journals,
                    &moves,
                )?);
                continue;
            }
            referenced.extend(
                links
                    .iter()
                    .filter_map(|(_, target)| target.payload_id().map(str::to_string)),
            );
            let mut placement = self.describe_placement(
                &record.id,
                &links,
                &registered,
                &resolutions,
                &journals,
                &moves,
            );
            let refusal = match placement.state {
                ModelPlacementState::Moving => None,
                ModelPlacementState::Interrupted => Some(volume_homes::being_switched(&record.id)),
                ModelPlacementState::Online | ModelPlacementState::Offline => home_refuses
                    .map(|(_, refusal)| refusal)
                    .or_else(|| refusals.get(&placement.volume_id))
                    .cloned(),
            };
            if let Some(refusal) = refusal {
                // What is there of a model that v0.9.0 moved is its weights.
                // Its records are here, so it can be deleted while the volume
                // is away.
                let (link, target) = &links[0];
                let homed =
                    home_refuses.is_some() || matches!(target.copy(link), PlacedCopy::Home(_));
                if homed || refusal.code == VolumeRefusalCode::MoveInProgress {
                    placement.deletion_refused = Some(refusal.clone());
                    placement.changes_refused = Some(refusal);
                } else if refusal.code == VolumeRefusalCode::VolumeOffline {
                    placement.changes_refused = Some(refusal);
                }
            }
            placements.push(placement);
        }

        let primary_space = space(&self.library_root);
        let alone = self.volumes.alone();
        let mut volumes = vec![LibraryVolume {
            volume_id: PRIMARY_VOLUME_ID.to_string(),
            kind: LibraryVolumeKind::Primary,
            label: alone
                .map_or(PRIMARY_VOLUME_LABEL, AloneVolume::label)
                .to_string(),
            root: alone.map_or_else(
                || self.library_display_root.display().to_string(),
                |volume| crate::platform::platform_display_path(volume.root()),
            ),
            state: LibraryVolumeState::Online,
            offline_code: None,
            offline_reason: None,
            offline_category: None,
            total_bytes: primary_space.0,
            available_bytes: primary_space.1,
            model_count: local_models,
            payload_bytes: 0,
            changes_refused: None,
            completing: None,
        }];
        for (volume, resolution) in registered.iter().zip(&resolutions) {
            let on_volume = placements
                .iter()
                .filter(|placement| placement.volume_id == volume.volume_id);
            let (count, bytes) = on_volume.fold((0_u32, 0_u64), |(count, bytes), placement| {
                (count + 1, bytes + placement.payload_bytes)
            });
            let mut described = registry.describe(volume, resolution, count, bytes);
            if resolution.online_root().is_some() {
                described.changes_refused = refusals.get(&volume.volume_id).cloned();
            }
            described.completing = self.completion(&volume.volume_id);
            volumes.push(described);
        }

        let mut issues = Vec::new();
        for (volume, resolution) in registered.iter().zip(&resolutions) {
            if resolution.online_root().is_some() {
                let read = self.volumes.reading(&volume.volume_id).unwrap_or_default();
                for issue in read.issues {
                    // Solved since the volume was read, when the model was
                    // deleted or has another home.
                    let about_its_home = matches!(
                        issue.code,
                        LibraryVolumeIssueCode::ModelGone
                            | LibraryVolumeIssueCode::FilesDiffer
                            | LibraryVolumeIssueCode::ContentDiffers
                            | LibraryVolumeIssueCode::NotOnVolume
                    );
                    let home = match &issue.model_id {
                        Some(model_id) if about_its_home => self.index.home_of(model_id)?,
                        _ => None,
                    };
                    if !about_its_home
                        || home.is_some_and(|home| home.volume_id == volume.volume_id)
                    {
                        issues.push(issue);
                    }
                }
            }
        }
        for (path, reason) in unreadable {
            issues.push(LibraryVolumeIssue {
                code: LibraryVolumeIssueCode::UnreadableJournal,
                volume_id: None,
                model_id: None,
                path: Some(path.display().to_string()),
                bytes: None,
                reason: format!(
                    "a move journal cannot be read ({reason}); it is kept for a person to inspect, \
                     and Pumas does not act on it"
                ),
            });
        }
        let mut statuses: Vec<ModelMoveStatus> = moves.values().map(MoveEntry::snapshot).collect();
        for journal in &journals {
            if moves.get(&journal.model_id).is_some_and(MoveEntry::running) {
                continue;
            }
            if journal.kind == JournalKind::Complete {
                // The report says how far its volume is.
                continue;
            }
            if !blocks_model(journal) {
                let volume = registered
                    .iter()
                    .find(|volume| volume.volume_id == journal.volume_id);
                let model_id = &journal.model_id;
                let reason = if let Some(why) = self.volumes.recovery_failure(&journal.move_id) {
                    format!("leftover files of {model_id} are kept: {why}")
                } else if !needs_volume(journal) {
                    format!(
                        "an unfinished copy of {model_id} in the library is removed by the next \
                         recovery"
                    )
                } else if let Some(volume) = volume {
                    format!(
                        "leftover files of {model_id} on {} are removed when that volume is \
                         connected",
                        volume.label
                    )
                } else {
                    format!(
                        "leftover files of {model_id} are on volume {}, which is not registered; \
                         the journal is kept, and the files are removed if that volume is added \
                         again",
                        journal.volume_id
                    )
                };
                issues.push(LibraryVolumeIssue {
                    code: LibraryVolumeIssueCode::CleanupPending,
                    volume_id: Some(journal.volume_id.clone()),
                    model_id: Some(journal.model_id.clone()),
                    path: None,
                    bytes: None,
                    reason,
                });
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
        if !self.volumes.any_running() {
            issues.extend(self.unreferenced_on_volumes(
                &registered,
                &resolutions,
                &referenced,
                &journals,
            ));
        }
        let (found, found_search, main_drive_marker) =
            self.own_volumes(&registry, &registered, &resolutions, |own| {
                self.volumes.finder.report(own)
            })?;
        Ok(LibraryVolumesReport {
            contract_version: LIBRARY_VOLUMES_CONTRACT_VERSION,
            volumes,
            placements,
            moves: statuses,
            issues,
            found,
            found_search,
            main_drive_marker,
            opened_alone: alone.map(|volume| volume.volume_id().to_string()),
            unfinished_changes: self.unfinished_changes().unwrap_or_else(|error| {
                tracing::debug!(%error, "Unfinished changes could not be read");
                Vec::new()
            }),
        })
    }

    /// Why the files of `model_id` cannot be read now: it is being moved, its
    /// drive is away or open somewhere else, or some of its files are gone. Only
    /// the drives it uses are asked, so that another one that hangs does not keep
    /// it from being used.
    pub(crate) fn files_unavailable(&self, model_id: &str) -> Result<Option<String>> {
        if self.volumes.running_move(model_id).is_some() {
            return Ok(Some(format!("{model_id} is being moved to another drive")));
        }
        let registry = self.volumes.registry();
        let registered = registry.load()?;
        let ask = |volume_id: &str| -> (Vec<RegisteredVolume>, Vec<VolumeResolution>) {
            let volume = registered.iter().find(|it| it.volume_id == volume_id);
            let asked = volume.map(|volume| (volume.clone(), registry.resolve(volume)));
            asked.into_iter().unzip()
        };
        let journals = self.volumes.journals.list()?;
        if let Some(journal) = journals
            .iter()
            .find(|journal| journal.model_id == model_id && blocks_model(journal))
        {
            let (volume, resolution) = ask(&journal.volume_id);
            let reason = self.interruption_reason(journal, &volume, &resolution);
            return Ok(Some(reason));
        }
        let links = placed_links(&self.library_root.join(model_id));
        let Some((link, target)) = links.first() else {
            return Ok(None);
        };
        // Whether the others lead to a file is seen by following them.
        let volume_id = self.volume_of_copy(target, link, &registered);
        let (volume, resolution) = volume_id.map(|id| ask(&id)).unwrap_or_default();
        Ok(self
            .describe_placement(
                model_id,
                &links,
                &volume,
                &resolution,
                &journals,
                &HashMap::new(),
            )
            .reason)
    }

    /// What to say of a model whose files are all on the main drive, when a
    /// move of it is not over, or when it still is at home on a volume that
    /// takes no changes: `home_refuses` is the volume's label and why.
    fn placement_without_links(
        &self,
        model_id: String,
        home_refuses: Option<(&str, &VolumeRefusal)>,
        registered: &[RegisteredVolume],
        resolutions: &[VolumeResolution],
        journals: &[MoveJournal],
        moves: &HashMap<String, MoveEntry>,
    ) -> Result<Option<ModelPlacement>> {
        if moves.get(&model_id).is_some_and(MoveEntry::running) {
            // The move says so itself.
            return Ok(None);
        }
        let Some(refusal) = self.volumes.unfinished_move_in(&model_id, journals) else {
            // Forgetting the volume stopped between cutting the links of the
            // model and taking it from its home.
            return Ok(home_refuses.map(|(label, refusal)| ModelPlacement {
                reason: Some(if refusal.code == VolumeRefusalCode::VolumeOffline {
                    format!(
                        "its files are here, but it still belongs to {label}. Forgetting that \
                         drive may have stopped part way. Forget it again, or connect it"
                    )
                } else {
                    format!("its files are here, but it still belongs to {label}")
                }),
                model_id,
                volume_id: PRIMARY_VOLUME_ID.to_string(),
                state: ModelPlacementState::Online,
                placed_files: 0,
                payload_bytes: 0,
                changes_refused: Some(refusal.clone()),
                deletion_refused: Some(refusal.clone()),
            }));
        };
        // Stopped before the first link was made.
        let switching = journals
            .iter()
            .find(|journal| journal.model_id == model_id && blocks_model(journal));
        let deletion_refused = match switching {
            Some(_) => Some(refusal.clone()),
            // Its former copy is removed with it.
            None => home_refuses.map(|(_, refusal)| refusal.clone()),
        };
        Ok(Some(ModelPlacement {
            model_id,
            volume_id: PRIMARY_VOLUME_ID.to_string(),
            state: if switching.is_some() {
                ModelPlacementState::Interrupted
            } else {
                ModelPlacementState::Online
            },
            reason: switching
                .map(|journal| self.interruption_reason(journal, registered, resolutions)),
            placed_files: 0,
            payload_bytes: 0,
            changes_refused: Some(refusal),
            deletion_refused,
        }))
    }

    /// Payloads and staging directories on online volumes (and primary
    /// staging) that no model and no journal accounts for. They are reported,
    /// never removed automatically.
    fn unreferenced_on_volumes(
        &self,
        registered: &[RegisteredVolume],
        resolutions: &[VolumeResolution],
        referenced: &HashSet<String>,
        journals: &[MoveJournal],
    ) -> Vec<LibraryVolumeIssue> {
        let journaled = |name: &str| {
            journals
                .iter()
                .any(|journal| journal.payload_id == name || journal.move_id == name)
        };
        let entries = |dir: PathBuf| -> Vec<PathBuf> {
            std::fs::read_dir(dir)
                .map(|entries| {
                    entries
                        .filter_map(|entry| entry.ok())
                        .map(|entry| entry.path())
                        .filter(|path| path.is_dir())
                        .collect()
                })
                .unwrap_or_default()
        };
        let name = |path: &Path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        let downloading: HashSet<String> = match self.pending_volume_downloads() {
            Ok(pending) => pending
                .into_iter()
                .map(|download| download.folder)
                .collect(),
            Err(error) => {
                tracing::warn!(%error, "Could not read the downloads to volumes");
                return Vec::new();
            }
        };
        // Copies of these weights go on, or start again, by themselves.
        let taking_in: HashSet<String> = self
            .index
            .homes()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|home| home.payload_id)
            .collect();
        let mut issues = Vec::new();
        let left_files = {
            let mut left_files = lock(&self.volumes.left_files);
            left_files.retain(|folder, left| {
                let volumes = registered.iter().zip(resolutions);
                // One that is not connected may still have them.
                !volumes.into_iter().any(|(volume, resolution)| {
                    volume.volume_id == left.volume.volume_id
                        && resolution
                            .online_root()
                            .is_some_and(|root| !homes::exists(&payloads_root(root).join(folder)))
                })
            });
            left_files.clone()
        };
        // Walked once, and only when some payload is not in the index.
        let mut on_disk: Option<Option<HashSet<String>>> = None;
        let mut is_linked = |id: &str| {
            on_disk
                .get_or_insert_with(|| library_payload_references(&self.library_root))
                .as_ref()
                .is_none_or(|linked| linked.contains(id))
        };
        // Nobody can look at a drive that is not connected.
        for (volume, resolution) in registered.iter().zip(resolutions) {
            let left = left_files.iter().filter(|(_, left)| {
                resolution.online_root().is_none() && left.volume.volume_id == volume.volume_id
            });
            for (id, left) in left {
                if referenced.contains(id) || taking_in.contains(id) || is_linked(id) {
                    continue;
                }
                issues.push(LibraryVolumeIssue {
                    code: LibraryVolumeIssueCode::UnreferencedPayload,
                    volume_id: Some(volume.volume_id.clone()),
                    model_id: Some(left.volume.model_id.clone()),
                    path: None,
                    bytes: None,
                    reason: format!(
                        "{}. Where they are is said here when it is connected",
                        left.describe(&volume.label, false)
                    ),
                });
            }
        }
        for (volume, resolution) in registered.iter().zip(resolutions) {
            let Some(root) = resolution.online_root() else {
                continue;
            };
            for payload in entries(payloads_root(root)) {
                let id = name(&payload);
                // The index may not list every model directory: confirm with
                // the links on disk before calling the payload unreferenced.
                if referenced.contains(&id) || journaled(&id) || downloading.contains(&id) {
                    continue;
                }
                if is_linked(&id) {
                    continue;
                }
                if let Some(left) = left_files.get(&id) {
                    issues.push(LibraryVolumeIssue {
                        code: LibraryVolumeIssueCode::UnreferencedPayload,
                        volume_id: Some(volume.volume_id.clone()),
                        model_id: Some(left.volume.model_id.clone()),
                        bytes: Some(tree_bytes(&payload)),
                        reason: format!(
                            "{}. Nothing in this library uses them. Removing {} only costs \
                             downloading them again, unless someone changed something there",
                            left.describe(&volume.label, true),
                            payload.display()
                        ),
                        path: Some(payload.display().to_string()),
                    });
                    continue;
                }
                issues.push(LibraryVolumeIssue {
                    code: LibraryVolumeIssueCode::UnreferencedPayload,
                    volume_id: Some(volume.volume_id.clone()),
                    model_id: self
                        .volumes
                        .journals
                        .read_manifest(&id)
                        .ok()
                        .flatten()
                        .map(|manifest| manifest.model_id),
                    bytes: Some(tree_bytes(&payload)),
                    // The record is written when all files are there.
                    reason: if homes::exists(&payload.join(PAYLOAD_RECORD)) {
                        format!(
                            "model files on {} that no link in this library points to. Pumas \
                             keeps them. Before you remove {}, make sure that no other library or \
                             backup links to them, and that their model did not leave this \
                             library while the drive was away",
                            volume.label,
                            payload.display()
                        )
                    } else {
                        format!(
                            "files on {} that this library does not know. They may be a download \
                             that another library has not finished, or the rest of one that was \
                             cancelled. Then removing {} only costs \
                             downloading them again, and that library can go on with it until \
                             then. Pumas keeps them",
                            volume.label,
                            payload.display()
                        )
                    },
                    path: Some(payload.display().to_string()),
                });
            }
            for staging in entries(root.join(VOLUME_STATE_DIR).join(STAGING_DIR)) {
                let staging_name = name(&staging);
                let deleted = volume_homes::deleted_model(&staging);
                let added = staging_name
                    .strip_prefix(volume_homes::ADDED)
                    .is_some_and(|payload| taking_in.contains(payload));
                if added || journaled(&staging_name) {
                    continue;
                }
                issues.push(LibraryVolumeIssue {
                    code: LibraryVolumeIssueCode::UnreferencedStaging,
                    volume_id: Some(volume.volume_id.clone()),
                    model_id: deleted.clone(),
                    bytes: Some(tree_bytes(&staging)),
                    reason: if staging_name.starts_with(volume_homes::DELETED) {
                        format!(
                            "the files of {} on {}. Deleting it did not finish, with the drive \
                             open by itself; they can be removed",
                            deleted.as_deref().unwrap_or("a model"),
                            volume.label
                        )
                    } else {
                        format!(
                            "an unfinished copy on {} that no move owns; it can be removed",
                            volume.label
                        )
                    },
                    path: Some(staging.display().to_string()),
                });
            }
        }
        let primary_staging = self
            .library_root
            .join(crate::model_library::volumes::LIBRARY_STATE_DIR)
            .join(STAGING_DIR);
        for staging in entries(primary_staging) {
            if journaled(&name(&staging)) {
                continue;
            }
            issues.push(LibraryVolumeIssue {
                code: LibraryVolumeIssueCode::UnreferencedStaging,
                volume_id: Some(PRIMARY_VOLUME_ID.to_string()),
                model_id: None,
                bytes: Some(tree_bytes(&staging)),
                reason: "an unfinished copy in the library that no move owns; it can be removed"
                    .to_string(),
                path: Some(staging.display().to_string()),
            });
        }
        issues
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

    /// The volume holding the file that `link`, relative to its model folder,
    /// points to.
    fn volume_of_copy(
        &self,
        target: &PlacedTarget,
        link: &Path,
        registered: &[RegisteredVolume],
    ) -> Option<String> {
        match target.copy(link) {
            PlacedCopy::Payload(id) => {
                if let Ok(Some(manifest)) = self.volumes.journals.read_manifest(&id) {
                    return Some(manifest.volume_id);
                }
            }
            PlacedCopy::Home(id) => {
                if let Ok(Some(home)) = self.index.home_of(&id) {
                    return Some(home.volume_id);
                }
            }
        }
        registered
            .iter()
            .find(|volume| same_path(&volume.root, &target.volume_root))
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
        let (first_link, first) = &links[0];
        let volume_id = self
            .volume_of_copy(first, first_link, registered)
            .unwrap_or_else(|| "unregistered".to_string());
        let manifest = self
            .payload_id_of(&first.copy(first_link))
            .and_then(|id| self.volumes.journals.read_manifest(&id).ok().flatten());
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
        } else if journals
            .iter()
            .any(|journal| journal.model_id == model_id && blocks_model(journal))
        {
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
                    if let Some(problem) = (missing == 0)
                        .then(|| self.placed_files_problem(model_id))
                        .flatten()
                    {
                        (ModelPlacementState::Offline, Some(problem))
                    } else if missing == 0 {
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
            changes_refused: None,
            deletion_refused: None,
        }
    }

    /// The record of the files in `copy`, by its ID.
    fn payload_id_of(&self, copy: &PlacedCopy) -> Option<String> {
        match copy {
            PlacedCopy::Payload(id) => Some(id.clone()),
            PlacedCopy::Home(id) => self.index.home_of(id).ok().flatten()?.payload_id,
        }
    }

    /// The models that link into a volume or are at home there.
    fn models_on_volume(
        &self,
        volume_id: &str,
        registered: &[RegisteredVolume],
    ) -> Result<BTreeSet<String>> {
        let mut users = self.models_linked(|target, link| {
            self.volume_of_copy(target, link, registered).as_deref() == Some(volume_id)
        })?;
        users.extend(self.homed_on(volume_id)?);
        Ok(users)
    }

    fn homed_on(&self, volume_id: &str) -> Result<BTreeSet<String>> {
        let homes = self.index.homes()?.into_iter();
        Ok(homes
            .filter(|home| home.volume_id == volume_id)
            .map(|home| home.model_id)
            .collect())
    }

    /// The models with a link that `leads_there`.
    fn models_linked(
        &self,
        leads_there: impl Fn(&PlacedTarget, &Path) -> bool,
    ) -> Result<BTreeSet<String>> {
        let mut users = BTreeSet::new();
        for record in self.index.list_all()? {
            for (link, target) in placed_links(&self.library_root.join(&record.id)) {
                if leads_there(&target, &link) {
                    users.insert(record.id.clone());
                }
            }
        }
        Ok(users)
    }

    /// Remove a volume from the list. One that is `lost` must not be there, and
    /// nothing on it is touched.
    fn unregister_library_volume_sync(
        &self,
        volume_id: &str,
        lost: bool,
    ) -> Result<UnregisterVolumeOutcome> {
        // Cleanup that waits only for this volume runs first while it is
        // connected.
        let pending_here = self
            .volumes
            .journals
            .list()?
            .iter()
            .any(|journal| journal.volume_id == volume_id && !blocks_model(journal));
        if pending_here && self.mutation_authority.get().is_some() {
            if let Err(error) = self.recover_volume_moves_sync(false) {
                tracing::warn!(%error, "Library volume recovery did not finish");
            }
        }

        let guard = lock_registry();
        let registry = self.volumes.registry();
        let Some(volume) = registry.find(volume_id)? else {
            return Ok(VolumeRefusal::new(
                VolumeRefusalCode::VolumeNotFound,
                format!("no registered volume has the id {volume_id}"),
            )
            .into());
        };
        if self.volumes.running_on_volume(volume_id) {
            return Ok(VolumeRefusal::new(
                VolumeRefusalCode::VolumeInUse,
                format!(
                    "a model is being moved to or from {}; wait for it or cancel it first",
                    volume.label
                ),
            )
            .into());
        }
        if let Some(refusal) = self.downloads_to(&volume)? {
            return Ok(refusal.into());
        }
        let registered = registry.load()?;
        let mut users = match lost {
            true => self.models_linked(|target, link| {
                self.leads_to_lost(target, link, volume_id, &registered)
            })?,
            false => self.models_linked(|target, link| {
                self.volume_of_copy(target, link, &registered).as_deref() == Some(volume_id)
            })?,
        };
        if lost {
            if let Some(refusal) = self.forget_refusal(volume_id)? {
                return Ok(refusal.into());
            }
        }
        let resolution = registry.resolve(&volume);
        let mut homed = self.homed_on(volume_id)?;
        let online = resolution.online_root().is_some();
        let mut forgotten = Vec::new();
        let mut left_there = BTreeSet::new();
        for journal in self.volumes.journals.list()? {
            if journal.volume_id != volume_id {
                continue;
            }
            // The model itself is on the main drive again, or deleted, or on
            // its way: there is nothing a person could move or delete now.
            let stopped = blocks_model(&journal);
            let was_home =
                (stopped || leftover(&journal) || journal.kind == JournalKind::DeletePayload)
                    && homed.remove(&journal.model_id);
            if stopped {
                users.remove(&journal.model_id);
            }
            // Forgetting has settled the moves that waited for a lost volume,
            // so this one began since, and can hold the last copy of a file.
            let began_since = lost && journal.kind.direction().is_some() && !journal.model_deleted;
            if stopped || began_since || online || was_home {
                left_there.insert(journal.model_id);
            } else {
                forgotten.push(journal);
            }
        }
        users.append(&mut homed);
        if !users.is_empty() {
            let shown: Vec<_> = users.iter().take(5).cloned().collect();
            return Ok(VolumeRefusal::new(
                VolumeRefusalCode::VolumeInUse,
                format!(
                    "{} holds files of {} model(s) ({}); move them to {PRIMARY_VOLUME_LABEL}, or delete \
                     them, first",
                    volume.label,
                    users.len(),
                    shown.join(", ")
                ),
            )
            .into());
        }
        if !left_there.is_empty() {
            let shown: Vec<_> = left_there.iter().take(5).cloned().collect();
            return Ok(VolumeRefusal::new(
                VolumeRefusalCode::VolumeInUse,
                format!(
                    "{} still holds what an unfinished move left of {} model(s) ({}); the list of \
                     volumes says why, and what to do",
                    volume.label,
                    left_there.len(),
                    shown.join(", ")
                ),
            )
            .into());
        }
        // The volume is offline and only cleanup waited for it: that cleanup
        // is given up with the volume, and its leftover files stay on it.
        for journal in forgotten {
            if journal.kind == JournalKind::ToPrimary {
                let staging = self.volumes.journals.primary_staging(&journal.move_id);
                if journal.phase == JournalPhase::Verified && staging.is_dir() {
                    // A finished copy waits in the library, and the report
                    // says so.
                    continue;
                }
                remove_dir_if_present(&staging)?;
            }
            tracing::warn!(
                volume_id,
                model_id = journal.model_id,
                payload_id = journal.payload_id,
                "Forgetting cleanup on an unregistered, offline volume; its files stay there"
            );
            self.volumes.journals.remove(&journal.move_id)?;
        }
        if lost {
            registry.forget(&guard, volume_id)?;
        } else {
            if let Some(root) = resolution.online_root() {
                self.remove_empty_volume_library(root);
            }
            registry.unregister(&guard, volume_id)?;
        }
        // The volume has left the list. What is left here of it is removed
        // when it is added again.
        if let Err(error) = self.index.forget_volume_changes(volume_id) {
            tracing::warn!(volume_id, %error, "Could not forget what was read of a volume");
        }
        lock(&self.volumes.readings).remove(volume_id);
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
                .any(|journal| journal.model_id == model_id && blocks_model(journal))
        {
            return refusal(
                VolumeRefusalCode::MoveInProgress,
                format!(
                    "{model_id} is being moved, or a move of it stopped while switching files and \
                     waits for recovery"
                ),
            );
        }
        if let Some(journal) = self
            .volumes
            .journals
            .list()?
            .iter()
            .find(|journal| journal.model_id == model_id && leftover(journal))
            .filter(|_| volume_id != PRIMARY_VOLUME_ID)
        {
            return refusal(
                VolumeRefusalCode::MoveInProgress,
                match self.volumes.recovery_failure(&journal.move_id) {
                    Some(reason) => format!("the former copy of {model_id} is kept: {reason}"),
                    None if journal.home => format!(
                        "the former copy of {model_id} on another volume is not removed yet. \
                         Connect that volume first"
                    ),
                    None => format!(
                        "the former copy of {model_id} on another volume is not removed yet. \
                         Connect that volume first, or remove it from the library"
                    ),
                },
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
        // A file that cannot be read or have its links counted (an ACL that
        // denies reading attributes on Windows) is a refusal naming it.
        let scan = match scan_model_payload(&model_dir) {
            Ok(scan) => scan,
            Err(error) => {
                return refusal(
                    VolumeRefusalCode::NotMovable,
                    format!("{model_id}'s files cannot be read to plan the move: {error}"),
                );
            }
        };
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
            let all_here = scan.placed().all(|(link, target)| {
                self.volume_of_copy(target, link, &registered).as_deref() == Some(volume_id)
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
                        "{model_id} already has files on another volume; move it to \
                         {PRIMARY_VOLUME_LABEL} first"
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
        if let Some(refused) = self.home_is_taken(model_id, &volume.label, &volume_root)? {
            return Ok(Err(refused));
        }
        let mut files = Vec::new();
        for entry in &scan.entries {
            if let PayloadEntry::Regular { relative, size, .. } = entry {
                let metadata = std::fs::metadata(model_dir.join(relative))
                    .map_err(|error| PumasError::io_with_path(error, model_dir.join(relative)))?;
                files.push(PlannedFile {
                    relative: relative.clone(),
                    size: *size,
                    modified: metadata.modified().ok(),
                    identity: file_identity(&metadata),
                    link_target: None,
                });
            }
        }
        // Space first, so a full volume is refused with both numbers.
        let bytes_total: u64 = files.iter().map(|file| file.size).sum();
        let small_files = ModelFiles::read(model_dir)
            .map(|files| {
                files
                    .regular
                    .iter()
                    .filter(|(_, weight)| !**weight)
                    .filter_map(|(file, _)| std::fs::metadata(model_dir.join(file)).ok())
                    .map(|metadata| metadata.len())
                    .sum()
            })
            .unwrap_or(0_u64);
        if let Some(refused) =
            insufficient_space(&volume_root, bytes_total + small_files, &volume.label)
        {
            return Ok(Err(refused));
        }
        // Before anything is copied: the volume takes writes, and the model
        // directory can hold a link into it (Windows needs Developer Mode).
        let facts = match admit_volume(
            &self.volumes.probe(),
            &volume_root.join(VOLUME_STATE_DIR),
            model_dir,
            &volume.label,
        ) {
            Ok(facts) => facts,
            Err(refused) => {
                // A drive unmounted since it was resolved is offline, not
                // unwritable.
                if let VolumeResolution::Offline { reason, .. } = registry.resolve(&volume) {
                    return refusal(
                        VolumeRefusalCode::VolumeOffline,
                        format!("{} is offline: {reason}", volume.label),
                    );
                }
                return Ok(Err(refused));
            }
        };
        if let Some(refused) = files_too_large(
            &facts,
            files
                .iter()
                .map(|file| (file.relative.as_path(), file.size)),
            &volume.label,
        ) {
            return Ok(Err(refused));
        }
        // Windows: a read-only or held original would only fail at the
        // switch, after the whole copy.
        if let Some(refused) =
            originals_blocked(model_dir, files.iter().map(|file| file.relative.as_path()))
        {
            return Ok(Err(refused));
        }
        let payload_id = uuid::Uuid::new_v4().to_string();
        Ok(Ok(MovePlan {
            journal: MoveJournal {
                home: true,
                ..new_journal(
                    JournalKind::ToVolume,
                    model_id,
                    model_dir,
                    volume_id,
                    &volume_root,
                    &payload_id,
                    bytes_total,
                )
            },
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
        let Some((first_link, first)) = placed.first() else {
            return refusal(
                VolumeRefusalCode::AlreadyOnVolume,
                format!("{model_id} is already on {PRIMARY_VOLUME_LABEL}"),
            );
        };
        let copy = first.copy(first_link);
        if placed.iter().any(|(_, target)| !copy.holds(target)) {
            return refusal(
                VolumeRefusalCode::SplitPlacement,
                format!("{model_id} has files in more than one copy on other volumes"),
            );
        }
        let registered = registry.load()?;
        let Some(volume_id) = self.volume_of_copy(first, first_link, &registered) else {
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
        let home = copy == PlacedCopy::Home(model_id.to_string());
        if home {
            let users = self.users_of_home(model_id)?;
            if !users.is_empty() {
                return refusal(
                    VolumeRefusalCode::NotMovable,
                    format!(
                        "{} use(s) files of {model_id} on {}; move or delete it first",
                        users.join(", "),
                        volume.label
                    ),
                );
            }
            // Its records are read from there once more, and removed there.
            if let Err(error) = self.require_changeable_sync(model_id) {
                return refusal(
                    self.volume_refusal(model_id)?
                        .map_or(VolumeRefusalCode::RecordsUnreadable, |refused| refused.code),
                    error.to_string(),
                );
            }
        }
        let payload_id = self.payload_id_of(&copy).unwrap_or_default();
        let manifest = match self.volumes.journals.read_manifest(&payload_id) {
            Ok(manifest) => manifest,
            Err(error) => {
                return refusal(
                    VolumeRefusalCode::VerificationFailed,
                    format!(
                        "the record of the copy of {model_id} on its volume ({}) cannot be read: {error}; \
                         the files there are left as they are",
                        self.volumes.journals.manifest_path(&payload_id).display()
                    ),
                );
            }
        };
        let mut files = Vec::new();
        for (relative, target) in &placed {
            let source = target.at(&volume_root);
            let size = match std::fs::metadata(&source) {
                Ok(metadata) if metadata.is_file() => metadata.len(),
                _ => {
                    return refusal(
                        VolumeRefusalCode::NotMovable,
                        format!(
                            "{} is missing from {}; the copy there is damaged",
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
                identity: None,
                link_target: std::fs::read_link(model_dir.join(relative)).ok(),
            });
        }
        if home {
            // The one on the volume would go with its folder.
            let folder = home_dir(&volume_root, model_id);
            if let Some(relative) = crate::model_library::volumes::homes::two_versions(
                model_dir,
                &folder,
                &self.volumes.closing,
            )? {
                return refusal(
                    VolumeRefusalCode::FilesDiffer,
                    volume_home_moves::two_versions(&relative, model_id),
                );
            }
        }
        let folder = copy.dir(&volume_root);
        // The home of another model stays there.
        // A copy that another model uses stays too.
        if matches!(copy, PlacedCopy::Payload(_)) && self.users_of_copy(model_id, &copy)?.is_empty()
        {
            let moved = |file: &Path| placed.iter().any(|(_, target)| target.relative == file);
            if let Some(only) = self.only_in_copy(&payload_id, &folder, model_dir, moved)? {
                let another = std::fs::symlink_metadata(model_dir.join(&only)).is_ok();
                return refusal(
                    VolumeRefusalCode::FilesDiffer,
                    format!(
                        "{} in {} is {}, and moving {model_id} would lose it. Keep it under a new \
                         name in {}, or take it out of that folder, first",
                        only.display(),
                        folder.display(),
                        if another {
                            "another version than the one in the library"
                        } else {
                            "not in the library"
                        },
                        model_dir.display()
                    ),
                );
            }
        }
        // The copies are staged under the library's state directory on the
        // primary volume: it must take writes now, and hold each file.
        let bytes_total: u64 = files.iter().map(|file| file.size).sum();
        let small_files = if home {
            ModelFiles::read(&folder)
                .map(|files| missing_bytes(&folder, &files, model_dir))
                .unwrap_or(0)
        } else {
            0
        };
        if let Some(refused) =
            insufficient_space(&self.library_root, bytes_total + small_files, "the library")
        {
            return Ok(Err(refused));
        }
        let state_dir = registry.state_dir();
        let facts = match admit_writes(&self.volumes.probe(), &state_dir, PRIMARY_VOLUME_LABEL) {
            Ok(facts) => facts,
            Err(refused) => return Ok(Err(refused)),
        };
        if let Some(refused) = files_too_large(
            &facts,
            files
                .iter()
                .map(|file| (file.relative.as_path(), file.size)),
            PRIMARY_VOLUME_LABEL,
        ) {
            return Ok(Err(refused));
        }
        Ok(Ok(MovePlan {
            journal: MoveJournal {
                home,
                ..new_journal(
                    JournalKind::ToPrimary,
                    model_id,
                    model_dir,
                    &volume_id,
                    &volume_root,
                    &payload_id,
                    bytes_total,
                )
            },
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
            JournalKind::DeletePayload | JournalKind::Complete => {
                MoveEnd::Failed(VolumeRefusalCode::NotMovable, "not a move".to_string())
            }
        }
    }

    fn execute_move_out(&self, plan: &MovePlan, entry: &MoveEntry) -> MoveEnd {
        let journals = &self.volumes.journals;
        let mut journal = plan.journal.clone();
        if let Err(error) = journals.write(&journal) {
            let (code, reason) = self.copy_failure(&journal, &error);
            return MoveEnd::Failed(code, reason);
        }
        let staging = match self.prepare_volume_staging(plan) {
            Ok(staging) => staging,
            Err(end) => {
                self.discard_unswitched(&journal);
                return end;
            }
        };
        let mut verified = Vec::new();
        for (index, file) in plan.files.iter().enumerate() {
            if self.volumes.crashes_at(JournalPhase::Copying, index) {
                return MoveEnd::Interrupted("simulated crash".into());
            }
            let source = plan.model_dir().join(&file.relative);
            match copy_verified(
                &source,
                &staging.join(&file.relative),
                &staging,
                None,
                &entry.control,
            ) {
                Ok(mut copied) => {
                    copied.relative = file.relative.clone();
                    verified.push(copied);
                }
                Err(error) => return self.abandon_copy(&journal, error),
            }
        }
        entry.set_phase(ModelMovePhase::Verifying);
        journal.files = verified;
        journal.phase = JournalPhase::Verified;
        let recorded = write_payload_record(&staging, &PayloadManifest::new(&journal))
            .and_then(|()| sync_tree(&staging));
        if let Err(error) = recorded {
            return self.abandon_copy(&journal, CopyError::Io(error));
        }
        let recorded = journals
            .write_manifest(&PayloadManifest::new(&journal))
            .and_then(|()| journals.write(&journal));
        if let Err(error) = recorded {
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
        // Reading a volume may hold this for long, so before the last check.
        let _homes = lock(&self.volumes.homes_lock);
        self.run_before_switch();
        if let Err(reason) = validate_unchanged(plan) {
            self.discard_unswitched(&journal);
            return MoveEnd::Failed(VolumeRefusalCode::ChangedDuringMove, reason);
        }
        // The originals are replaced only while the volume is still the
        // registered one and holds every verified copy.
        if let Err((code, reason)) = self.verify_copies_for_switch(&journal, &staging) {
            self.discard_unswitched(&journal);
            return MoveEnd::Failed(code, reason);
        }
        // On Windows a file another program holds open cannot be renamed
        // over; finding that now leaves the model whole, not half switched.
        // Checked when the move was planned too; again now, since a program
        // may have opened a file during the copy.
        if let Some(refused) = originals_blocked(
            plan.model_dir(),
            journal.files.iter().map(|file| file.relative.as_path()),
        ) {
            self.discard_unswitched(&journal);
            return MoveEnd::Failed(refused.code, refused.reason);
        }
        entry.set_phase(ModelMovePhase::Switching);
        // Renaming their folder leaves the files as they are.
        let copies: Vec<_> = journal
            .files
            .iter()
            .map(|file| look(&staging.join(&file.relative)))
            .collect();
        if let Err(end) = self.give_home(&mut journal, &staging) {
            return end;
        }
        // That took a while. Nothing on the main drive is replaced yet.
        if let Err(reason) = validate_unchanged(plan) {
            return match self.take_home_back(&mut journal, &staging) {
                Ok(()) => {
                    self.discard_unswitched(&journal);
                    MoveEnd::Failed(VolumeRefusalCode::ChangedDuringMove, reason)
                }
                Err(undo) => MoveEnd::Interrupted(format!(
                    "{reason}, and the move could not be stepped back ({undo}); recovery \
                     finishes it"
                )),
            };
        }
        let payload = journal.copy_dir();
        for (index, file) in journal.files.clone().iter().enumerate() {
            if self.volumes.crashes_at(JournalPhase::Switching, index) {
                return MoveEnd::Interrupted("simulated crash".into());
            }
            if !planned_file(plan, &file.relative).is_some_and(|file| is_unchanged(plan, file)) {
                self.keep_newer_file(&journal, &file.relative);
                continue;
            }
            let copy = payload.join(&file.relative);
            if look(&copy).is_some_and(|now| copies[index].as_ref() != Some(&now)) {
                // A person put another version there.
                self.keep_newer_file(&journal, &file.relative);
                continue;
            }
            let replaced = crate::model_library::volumes::homes::require_copy(&copy, file.size)
                .and_then(|()| {
                    replace_with_symlink(
                        &plan.model_dir().join(&file.relative),
                        &copy,
                        &journal.move_id,
                    )
                });
            if let Err(error) = replaced {
                let source = match &error {
                    PumasError::Io {
                        source: Some(source),
                        ..
                    } => Some(source),
                    _ => None,
                };
                let original = plan.model_dir().join(&file.relative);
                let untouched = std::fs::symlink_metadata(&original)
                    .is_ok_and(|metadata| metadata.file_type().is_file());
                if index == 0 && untouched {
                    // Nothing is switched yet (a file mapped by a runtime
                    // passes the check above but cannot be renamed over on
                    // Windows): the move ends with the model whole. Whatever
                    // cannot be undone now, recovery finishes.
                    if let Err(undo) = self.take_home_back(&mut journal, &staging) {
                        return MoveEnd::Interrupted(format!(
                            "switching {} failed ({error}) and the move could not be \
                             stepped back ({undo}); recovery finishes it",
                            file.relative.display()
                        ));
                    }
                    self.discard_unswitched(&journal);
                    return match source {
                        Some(source) => unswitched_failure(&original, &file.relative, source),
                        None => MoveEnd::Failed(
                            VolumeRefusalCode::CopyFailed,
                            format!(
                                "{} could not be replaced ({error}); the model was not changed",
                                file.relative.display()
                            ),
                        ),
                    };
                }
                let hint = match source {
                    Some(source) if symlink_privilege_missing(source) => {
                        "; Windows no longer lets Pumas create symbolic links, turn on \
                         Developer Mode"
                            .to_string()
                    }
                    Some(source) => in_use_hint(source)
                        .map(|hint| format!("; {hint}"))
                        .unwrap_or_default(),
                    None => String::new(),
                };
                return MoveEnd::Interrupted(format!(
                    "switching {} failed ({error}){hint}; recovery finishes the move",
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
            let (code, reason) = self.copy_failure(&journal, &error);
            return MoveEnd::Failed(code, reason);
        }
        let staging = journals.primary_staging(&journal.move_id);
        if let Err(error) = std::fs::create_dir_all(&staging) {
            return self.abandon_copy(
                &journal,
                CopyError::Io(PumasError::io_with_path(error, &staging)),
            );
        }
        let payload = journal.copy_dir();
        for (index, file) in plan.files.iter().enumerate() {
            if self.volumes.crashes_at(JournalPhase::Copying, index) {
                return MoveEnd::Interrupted("simulated crash".into());
            }
            let source = file
                .link_target
                .as_deref()
                .and_then(crate::model_library::volumes::placement::parse_placed_target)
                .map(|target| target.at(&journal.volume_root))
                .unwrap_or_else(|| payload.join(&file.relative));
            let placed = source
                .strip_prefix(&payload)
                .unwrap_or(&file.relative)
                .to_path_buf();
            let expected = plan
                .manifest
                .as_ref()
                .and_then(|manifest| manifest.file(&placed).or(manifest.file(&file.relative)));
            journal.copying = homes::seen(&source).map(|before| Copying {
                relative: file.relative.clone(),
                there: placed.clone(),
                before,
            });
            if let Err(error) = journals.write(&journal) {
                return self.abandon_copy(&journal, CopyError::Io(error));
            }
            if let Err(stopped) = self.volumes.stop("move back: copying") {
                return MoveEnd::Interrupted(stopped.to_string());
            }
            match copy_verified(
                &source,
                &staging.join(&file.relative),
                &staging,
                expected,
                &entry.control,
            ) {
                Ok(mut copied) => {
                    copied.relative = file.relative.clone();
                    copied.copied_from = (placed != file.relative).then_some(placed);
                    // When the volume is lost now, this can be the only copy.
                    journal.files.push(copied);
                    journal.copying = None;
                    let recorded = staging
                        .join(&file.relative)
                        .parent()
                        .map_or(Ok(()), sync_dir)
                        .and_then(|()| journals.write(&journal));
                    if let Err(error) = recorded {
                        return self.abandon_copy(&journal, CopyError::Io(error));
                    }
                }
                Err(error) => return self.abandon_copy(&journal, error),
            }
        }
        if let Err(error) = sync_tree(&staging) {
            return self.abandon_copy(&journal, CopyError::Io(error));
        }
        entry.set_phase(ModelMovePhase::Verifying);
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
        // Reading a volume may hold this for long, so before the last check.
        let _homes = lock(&self.volumes.homes_lock);
        self.run_before_switch();
        if let Err(reason) = validate_unchanged(plan) {
            self.discard_unswitched(&journal);
            return MoveEnd::Failed(VolumeRefusalCode::ChangedDuringMove, reason);
        }
        if journal.home {
            // The records of the home are read once more, so nothing it holds
            // is left behind.
            if let Err(reason) = self.read_home_again(&journal) {
                self.discard_unswitched(&journal);
                return MoveEnd::Failed(VolumeRefusalCode::ChangedDuringMove, reason);
            }
        }
        // Every staged copy must still be there before a link is replaced.
        if let Some(missing) = journal.files.iter().find(|file| {
            !std::fs::symlink_metadata(staging.join(&file.relative))
                .is_ok_and(|metadata| metadata.is_file() && metadata.len() == file.size)
        }) {
            self.discard_unswitched(&journal);
            return MoveEnd::Failed(
                VolumeRefusalCode::VerificationFailed,
                format!(
                    "the verified copy of {} is no longer complete in the library's staging area; \
                     the model was not changed",
                    missing.relative.display()
                ),
            );
        }
        entry.set_phase(ModelMovePhase::Switching);
        journal.phase = JournalPhase::Switching;
        if let Err(error) = journals.write(&journal) {
            let (code, reason) = self.copy_failure(&journal, &error);
            self.discard_unswitched(&journal);
            return MoveEnd::Failed(code, reason);
        }
        let mut in_place = AsRead::default();
        for (index, file) in journal.files.iter().enumerate() {
            if self.volumes.crashes_at(JournalPhase::Switching, index) {
                return MoveEnd::Interrupted("simulated crash".into());
            }
            let path = plan.model_dir().join(&file.relative);
            if !planned_file(plan, &file.relative).is_some_and(|file| is_unchanged(plan, file)) {
                let reason = format!("{} changed while it was moved", file.relative.display());
                if index == 0 {
                    // Nothing is switched. Recovery must not look for staged
                    // files that are already discarded.
                    journal.phase = JournalPhase::Verified;
                    if let Err(error) = journals.write(&journal) {
                        return MoveEnd::Interrupted(format!(
                            "{reason}, and the move could not be stepped back ({error})"
                        ));
                    }
                    self.discard_unswitched(&journal);
                    return MoveEnd::Failed(VolumeRefusalCode::ChangedDuringMove, reason);
                }
                return MoveEnd::Interrupted(format!(
                    "{reason}; it is kept, and so is the copy on the other volume"
                ));
            }
            let renamed = std::fs::rename(staging.join(&file.relative), &path)
                .map_err(|error| PumasError::io_with_path(error, &path))
                .and_then(|()| {
                    in_place.written(path.clone());
                    path.parent().map_or(Ok(()), sync_dir)
                });
            if let Err(error) = renamed {
                return MoveEnd::Interrupted(format!(
                    "switching {} failed ({error}); recovery finishes the move",
                    file.relative.display()
                ));
            }
        }
        if let Err(error) = self.require_still_in_place(&journal, &in_place) {
            return MoveEnd::Interrupted(error.to_string());
        }
        entry.set_phase(ModelMovePhase::Cleaning);
        journal.phase = JournalPhase::Cleaning;
        if let Err(error) = journals.write(&journal) {
            return MoveEnd::Interrupted(format!(
                "the model's files are on {PRIMARY_VOLUME_LABEL} again, but the copy on the other \
                 volume could not be scheduled for removal: {error}"
            ));
        }
        if !journal.home {
            drop(guard);
        }
        self.after_switch(&journal.model_id);
        if self.volumes.crashes_at(JournalPhase::Cleaning, 0) {
            return MoveEnd::Interrupted("simulated crash".into());
        }
        match self.clean_moved_back(&journal) {
            Ok(()) => MoveEnd::Completed,
            Err(error) => MoveEnd::Interrupted(format!(
                "the model's files are on {PRIMARY_VOLUME_LABEL} again; removing the copy on the \
                 other volume failed ({error}) and is retried later"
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
                lock(&entry.status).reason = None;
                return Err(MoveEnd::Cancelled);
            }
            match authority.protect_metadata(&targets) {
                Ok(mut guard) => {
                    guard.mark_started();
                    lock(&entry.status).reason = None;
                    return Ok(guard);
                }
                Err(PumasError::DownloadRootBusy) => {
                    lock(&entry.status).reason = Some(
                        "the copy is verified; waiting for the library to be free (a download or \
                         import is using it) to switch the files"
                            .to_string(),
                    );
                    std::thread::sleep(SWITCH_RETRY);
                }
                Err(error) => {
                    return Err(MoveEnd::Failed(
                        VolumeRefusalCode::ChangedDuringMove,
                        format!("the model cannot be switched now: {error}"),
                    ))
                }
            }
        }
    }

    fn run_before_switch(&self) {
        #[cfg(test)]
        {
            let hook = lock(&self.volumes.before_switch).take();
            if let Some(hook) = hook {
                hook(self);
            }
        }
    }

    /// Whether the journal's volume is here, also at another place than when
    /// the move began.
    fn volume_is_online(&self, journal: &MoveJournal) -> bool {
        let registry = self.volumes.registry();
        registry
            .find(&journal.volume_id)
            .ok()
            .flatten()
            .is_some_and(|volume| registry.resolve(&volume).online_root().is_some())
    }

    /// The registered volume's root now, when it is online at the root the
    /// move planned with.
    fn volume_still_online(&self, journal: &MoveJournal) -> std::result::Result<PathBuf, String> {
        let registry = self.volumes.registry();
        let volume = registry
            .find(&journal.volume_id)
            .ok()
            .flatten()
            .ok_or_else(|| format!("the volume {} is no longer registered", journal.volume_id))?;
        match registry.resolve(&volume) {
            VolumeResolution::Online { root } if root == journal.volume_root => Ok(root),
            VolumeResolution::Online { root } => Err(format!(
                "{} moved to {} during the move; try again",
                volume.label,
                root.display()
            )),
            VolumeResolution::Offline { reason, .. } => {
                Err(format!("{} went offline: {reason}", volume.label))
            }
        }
    }

    /// `folder` is really not on the journal's volume, rather than out of
    /// sight because the drive was pulled out.
    pub(super) fn require_gone(&self, journal: &MoveJournal, folder: &Path) -> Result<()> {
        self.volume_still_online(journal)
            .map_err(PumasError::Other)?;
        match std::fs::symlink_metadata(folder) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Ok(_) => Err(PumasError::Other(format!(
                "{} is still there",
                folder.display()
            ))),
            Err(error) => Err(PumasError::io_with_path(error, folder)),
        }
    }

    /// Create this move's private staging directory on the volume, only
    /// after proving the volume is the registered one. Nothing above the
    /// volume's own state directory is ever created, so an unmounted mount
    /// point is never written to.
    fn prepare_volume_staging(&self, plan: &MovePlan) -> std::result::Result<PathBuf, MoveEnd> {
        let offline = |reason: String| MoveEnd::Failed(VolumeRefusalCode::VolumeOffline, reason);
        let root = self.volume_still_online(&plan.journal).map_err(offline)?;
        let state = root.join(VOLUME_STATE_DIR);
        let staging_root = state.join(STAGING_DIR);
        let staging = plan.journal.volume_staging();
        let created = create_dir_once(&staging_root)
            .and_then(|()| sync_dir(&state))
            .and_then(|()| {
                std::fs::create_dir(&staging)
                    .map_err(|error| PumasError::io_with_path(error, &staging))
            })
            .and_then(|()| sync_dir(&staging_root));
        match created {
            Ok(()) => Ok(staging),
            Err(error) => {
                let (code, reason) = self.copy_failure(&plan.journal, &error);
                Err(MoveEnd::Failed(code, reason))
            }
        }
    }

    /// Under the switch's lock: the volume is still the registered one at
    /// the planned root, and every verified copy is a complete regular file
    /// on it.
    fn verify_copies_for_switch(
        &self,
        journal: &MoveJournal,
        copies: &Path,
    ) -> std::result::Result<(), (VolumeRefusalCode, String)> {
        let root = self.volume_still_online(journal).map_err(|reason| {
            (
                VolumeRefusalCode::VolumeOffline,
                format!("{reason}; the model was not changed"),
            )
        })?;
        let volume_device = device_of(&root);
        for file in &journal.files {
            let copy = copies.join(&file.relative);
            let complete = std::fs::symlink_metadata(&copy).is_ok_and(|metadata| {
                metadata.is_file()
                    && metadata.len() == file.size
                    && (volume_device.is_none() || device_of_metadata(&metadata) == volume_device)
            });
            if !complete {
                return Err((
                    VolumeRefusalCode::VerificationFailed,
                    format!(
                        "the verified copy {} is no longer complete on the volume; the model was not changed",
                        copy.display()
                    ),
                ));
            }
        }
        Ok(())
    }

    fn after_switch(&self, model_id: &str) {
        if let Err(error) = self.index.delete_model_package_facts_cache(model_id) {
            tracing::warn!(model_id, %error, "Could not refresh package facts after a move");
        }
    }

    /// End a move before its switch: the source is untouched, so everything
    /// the move wrote is discarded.
    fn abandon_copy(&self, journal: &MoveJournal, error: CopyError) -> MoveEnd {
        let end = match error {
            CopyError::Cancelled => MoveEnd::Cancelled,
            CopyError::SourceChanged(reason) => {
                MoveEnd::Failed(VolumeRefusalCode::ChangedDuringMove, reason)
            }
            CopyError::Mismatch(reason) => {
                MoveEnd::Failed(VolumeRefusalCode::VerificationFailed, reason)
            }
            CopyError::Io(error) => {
                let (code, reason) = self.copy_failure(journal, &error);
                MoveEnd::Failed(code, reason)
            }
        };
        self.discard_unswitched(journal);
        end
    }

    /// Why a copy failed, in the terms of the refusals a move starts with:
    /// a volume that went away is `volume_offline`, and a filesystem that
    /// stopped taking writes, filled up or cannot hold a file says so. Only
    /// other errors stay `copy_failed`.
    fn copy_failure(
        &self,
        journal: &MoveJournal,
        error: &PumasError,
    ) -> (VolumeRefusalCode, String) {
        let unchanged = "the model was not changed";
        if let Err(reason) = self.volume_still_online(journal) {
            return (
                VolumeRefusalCode::VolumeOffline,
                format!("{reason}; the copy stopped ({error}) and {unchanged}"),
            );
        }
        let source = match error {
            PumasError::Io { source, .. } => source.as_ref(),
            _ => None,
        };
        // Windows does not rename a folder with an open file in it.
        if let Some(hint) = source.and_then(in_use_hint) {
            return (
                VolumeRefusalCode::FileInUse,
                format!("a file or folder of the model could not be changed ({error}); {hint}. The model was not changed"),
            );
        }
        let code = source.and_then(write_failure_code);
        // The drive the failing write was on: the move's records (journal,
        // manifest) and a move home are written to the primary volume.
        let on_primary = match error {
            PumasError::Io {
                path: Some(path), ..
            } => is_within(path, &self.library_root),
            _ => false,
        };
        let target = match journal.kind {
            _ if on_primary => PRIMARY_VOLUME_LABEL.to_string(),
            JournalKind::ToPrimary => PRIMARY_VOLUME_LABEL.to_string(),
            JournalKind::ToVolume | JournalKind::DeletePayload | JournalKind::Complete => self
                .volumes
                .registry()
                .find(&journal.volume_id)
                .ok()
                .flatten()
                .map_or_else(|| "the volume".to_string(), |volume| volume.label),
        };
        match code {
            Some(VolumeRefusalCode::NotWritable) => (
                VolumeRefusalCode::NotWritable,
                format!("{target} stopped accepting writes ({error}); {unchanged}"),
            ),
            Some(VolumeRefusalCode::InsufficientSpace) => (
                VolumeRefusalCode::InsufficientSpace,
                format!("{target} ran out of space ({error}); {unchanged}"),
            ),
            Some(VolumeRefusalCode::FileTooLargeForVolume) => (
                VolumeRefusalCode::FileTooLargeForVolume,
                format!("{target} cannot hold a file this large ({error}); {unchanged}"),
            ),
            _ => (VolumeRefusalCode::CopyFailed, error.to_string()),
        }
    }

    /// Remove what a move wrote before its switch, then its journal. When a
    /// step fails, or the volume is not the registered one now, the journal
    /// stays and recovery retries (it holds no model).
    fn discard_unswitched(&self, journal: &MoveJournal) {
        if let Err(error) = self.try_discard_unswitched(journal) {
            tracing::warn!(
                move_id = journal.move_id,
                %error,
                "Could not discard an unfinished move; recovery retries"
            );
        }
    }

    fn try_discard_unswitched(&self, journal: &MoveJournal) -> Result<()> {
        match journal.kind {
            JournalKind::ToVolume => {
                let registry = self.volumes.registry();
                let root = registry
                    .find(&journal.volume_id)
                    .ok()
                    .flatten()
                    .and_then(|volume| {
                        registry
                            .resolve(&volume)
                            .online_root()
                            .map(Path::to_path_buf)
                    });
                match root {
                    None => {
                        tracing::info!(
                            move_id = journal.move_id,
                            "An unfinished copy waits for its volume to be removed"
                        );
                        return Ok(());
                    }
                    Some(root) => {
                        let here = MoveJournal {
                            volume_root: root,
                            ..journal.clone()
                        };
                        if !journal.home
                            && library_references_copy(&self.library_root, &journal.copy())
                        {
                            // Never remove bytes a model links to.
                            Err(PumasError::Other(
                                "a model links to the copied payload".into(),
                            ))
                        } else {
                            // A folder in `library/` is a home: only its own
                            // staging is this move's to remove.
                            self.require_still_there(&here, &here.volume_staging())?;
                            remove_dir_if_present(&here.volume_staging())
                                .and_then(|()| {
                                    let folder = here.copy_dir();
                                    if journal.home || !folder.is_dir() {
                                        return Ok(());
                                    }
                                    if journal.model_deleted {
                                        self.require_unused_since(journal, &folder, true)?;
                                    } else {
                                        // The originals should all be there.
                                        self.require_not_needed(journal, &folder, false)?;
                                    }
                                    remove_dir_if_present(&folder)
                                })
                                .and_then(|()| self.forget_payload(&journal.payload_id))
                        }
                    }
                }
            }
            JournalKind::ToPrimary => {
                let staging = self.volumes.journals.primary_staging(&journal.move_id);
                self.require_still_there(journal, &staging)?;
                remove_dir_if_present(&staging)
            }
            JournalKind::DeletePayload | JournalKind::Complete => Ok(()),
        }?;
        self.volumes.journals.remove(&journal.move_id)
    }

    /// Fail when the finished copy in `staged` may be the only one of a file:
    /// the one it was made from is gone, or its volume is away.
    fn require_still_there(&self, journal: &MoveJournal, staged: &Path) -> Result<()> {
        let from_volume = journal.kind == JournalKind::ToPrimary;
        let files = match journal.phase {
            _ if journal.model_deleted || !staged.is_dir() => return Ok(()),
            JournalPhase::Verified => journal.files.clone(),
            // Those that were finished before the copy stopped.
            JournalPhase::Copying if from_volume => {
                let (mut finished, unsure) = self.copied_back(journal, staged)?;
                finished.extend(unsure);
                finished
            }
            // The model may be on another volume since, which is away.
            JournalPhase::Copying => ModelFiles::read(staged)
                .map_err(|error| PumasError::io_with_path(error, staged))?
                .regular
                .into_iter()
                .filter(|(_, weight)| *weight)
                .map(|(relative, _)| not_verified(relative, 0))
                .collect(),
            _ => return Ok(()),
        };
        // One of another size may be cut off, or another version. The copy is
        // the last one of the old version then, so a person decides.
        let is_file = |path: PathBuf, size: u64| {
            std::fs::metadata(path).is_ok_and(|now| now.is_file() && now.len() == size)
        };
        // The copy that was being made, of a file that is still the same.
        let is_being_copied = |file: &ManifestFile| {
            journal.copying.as_ref().is_some_and(|copying| {
                copying.relative == file.relative
                    && homes::is_still(&journal.copy_dir().join(&copying.there), &copying.before)
            })
        };
        // Any other copy that was not verified may be cut off anywhere. Only
        // what it holds tells whether it is another version.
        let is_source = |path: PathBuf, copy: &Path| {
            Ok::<_, PumasError>(
                path.is_file() && homes::is_beginning_of(copy, &path, &self.volumes.closing)?,
            )
        };
        let online = !from_volume || self.volume_still_online(journal).is_ok();
        for file in &files {
            let here = journal.model_dir.join(&file.relative);
            let there = online
                && match file.sha256.is_empty() {
                    // A person may have changed the original meanwhile.
                    true if !from_volume => here.is_file(),
                    true if is_being_copied(file) => true,
                    true => {
                        let copy = staged.join(&file.relative);
                        is_source(here, &copy)?
                            || is_source(journal.copy_dir().join(file.there()), &copy)?
                    }
                    false => {
                        is_file(here, file.size)
                            || (from_volume
                                && is_file(journal.copy_dir().join(file.there()), file.size))
                    }
                };
            if !there {
                return Err(PumasError::Other(format!(
                    "{} of {} is missing, changed or away where it was copied from, so the copy in {} \
                     may be the only one. {} what you still need and delete that folder",
                    file.relative.display(),
                    journal.model_id,
                    staged.display(),
                    if from_volume {
                        "Connect its volume, or copy"
                    } else {
                        "Copy"
                    },
                )));
            }
        }
        Ok(())
    }

    /// The copies in `staged` of a move back that stopped: the finished ones,
    /// and the ones that may be. One that was certainly cut off is neither.
    pub(super) fn copied_back(
        &self,
        journal: &MoveJournal,
        staged: &Path,
    ) -> Result<(Vec<ManifestFile>, Vec<ManifestFile>)> {
        let there = |file: &ManifestFile| {
            std::fs::symlink_metadata(staged.join(&file.relative))
                .is_ok_and(|now| now.is_file() && now.len() == file.size)
        };
        let finished: Vec<_> = journal.files.iter().filter(|f| there(f)).cloned().collect();
        let manifest = self.volumes.journals.read_manifest(&journal.payload_id)?;
        let mut unsure = Vec::new();
        for entry in WalkDir::new(staged).min_depth(1) {
            let entry = entry.map_err(|error| PumasError::Other(error.to_string()))?;
            let relative = entry.path().strip_prefix(staged).unwrap_or(entry.path());
            if !entry.file_type().is_file() || finished.iter().any(|f| f.relative == relative) {
                continue;
            }
            let size = entry
                .metadata()
                .map_err(|error| PumasError::Other(error.to_string()))?
                .len();
            let known = manifest
                .as_ref()
                .and_then(|manifest| manifest.file(relative));
            if size == 0 || known.is_some_and(|known| size < known.size) {
                continue;
            }
            unsure.push(not_verified(relative.to_path_buf(), size));
        }
        Ok((finished, unsure))
    }

    /// Fail unless every file of a move back is in the library, as the move
    /// left it: the copy at `folder` may be the only whole one of a file that
    /// is missing, shorter or written since. Pumas cannot tell an unfinished
    /// copy from another version, so a person decides then. The same holds for
    /// a file of the copy that was changed since, on another computer.
    pub(super) fn require_moved_back(&self, journal: &MoveJournal, folder: &Path) -> Result<()> {
        let copy = std::fs::canonicalize(folder)
            .map_err(|error| PumasError::io_with_path(error, folder))?;
        for file in &journal.files {
            let path = journal.model_dir.join(&file.relative);
            let as_moved = std::fs::symlink_metadata(&path)
                .is_ok_and(|now| now.is_file() && now.len() == file.size)
                && std::fs::canonicalize(&path).is_ok_and(|real| !real.starts_with(&copy))
                && self.is_the_file_of(journal, file, &path);
            let there = folder.join(file.there());
            // One with the same time as the journal is told apart below.
            let changed = std::fs::symlink_metadata(&there).is_ok_and(|now| {
                now.len() != file.size
                    || self
                        .volumes
                        .journals
                        .written(journal, &there)
                        .is_none_or(cmp::Ordering::is_gt)
            });
            if changed || !self.is_the_copied_file(journal, file, &there)? {
                return Err(PumasError::Other(format!(
                    "{} was changed since the model was moved back. Copy what you still need from \
                     {}, then delete that folder",
                    there.display(),
                    folder.display()
                )));
            }
            if !as_moved {
                return Err(PumasError::Other(format!(
                    "{} is missing, or was changed since the model was moved back. Copy what you \
                     still need from {}, then delete that folder",
                    path.display(),
                    folder.display()
                )));
            }
        }
        Ok(())
    }

    /// Whether the file at `path` on the main drive is the one `journal`
    /// knows. It is read when a person may have put another one there.
    fn is_the_file_of(&self, journal: &MoveJournal, file: &ManifestFile, path: &Path) -> bool {
        let journals = &self.volumes.journals;
        // Only Unix tells when a file, or its folder, was put there. Elsewhere,
        // a move that still runs put it there just now.
        let just_now = cfg!(not(unix))
            && self.volumes.running_move(&journal.model_id).is_some()
            && journals.changed(journal, path) == Some(cmp::Ordering::Less);
        just_now
            || journals.untouched_since(journal, path)
            || hash_file(path, &self.volumes.closing).is_ok_and(|hash| hash == file.sha256)
    }

    /// Whether `there`, on the volume, is the file that the move back copied.
    /// The drive may be another copy of the one the move read from, on which
    /// a person replaced the file, so one that cannot be told apart otherwise
    /// is read.
    fn is_the_copied_file(
        &self,
        journal: &MoveJournal,
        file: &ManifestFile,
        there: &Path,
    ) -> Result<bool> {
        let Ok(now) = std::fs::symlink_metadata(there) else {
            return Ok(true);
        };
        let known = match (&file.source, file_identity(&now)) {
            (Some(copied), Some(now)) => copied.same_on_volume(&now),
            // Windows records none, but a move that is still running knows it.
            (None, None) => self
                .volumes
                .running_move(&journal.model_id)
                .and_then(|entry| entry.read.get(&file.relative).cloned())
                .is_some_and(|read| file_on_windows(there) == Some(read)),
            _ => false,
        };
        if known {
            return Ok(true);
        }
        match hash_file(there, &self.volumes.closing) {
            Ok(hash) => Ok(hash == file.sha256),
            Err(error) => Err(crate::model_library::volumes::homes::copy_problem(error)),
        }
    }

    /// A file in the v0.9.0 copy `folder` that a move back would lose: it is
    /// not one of the files the move brings back, Pumas did not put it there,
    /// and the library has no equal one. For example a weight whose link is
    /// gone, or a file a person put there.
    fn only_in_copy(
        &self,
        payload_id: &str,
        folder: &Path,
        model_dir: &Path,
        moved: impl Fn(&Path) -> bool,
    ) -> Result<Option<PathBuf>> {
        let there =
            ModelFiles::read(folder).map_err(|error| PumasError::io_with_path(error, folder))?;
        if there.unfinished {
            return Ok(Some(PathBuf::from("an unfinished download")));
        }
        if let Some(other) = there.foreign.iter().chain(there.placed.keys()).next() {
            return Ok(Some(other.clone()));
        }
        let settled = Settled::read(&self.library_root, payload_id);
        let mut to_compare = Vec::new();
        for relative in there.regular.keys() {
            if moved(relative) || of_the_system(relative) {
                continue;
            }
            let (here, copy) = (model_dir.join(relative), folder.join(relative));
            let size = |path: &Path| {
                std::fs::symlink_metadata(path)
                    .ok()
                    .filter(|now| now.is_file())
                    .map(|now| now.len())
            };
            match size(&here) {
                Some(_) if settled.left_at_home(relative, folder) => {}
                Some(here_size) if Some(here_size) == size(&copy) => to_compare.push((here, copy)),
                _ => return Ok(Some(relative.clone())),
            }
        }
        for (here, copy) in to_compare {
            if !crate::model_library::volumes::homes::same_content(
                &here,
                &copy,
                &self.volumes.closing,
            )? {
                return Ok(copy.strip_prefix(folder).map(Path::to_path_buf).ok());
            }
        }
        Ok(None)
    }

    fn require_nothing_only_in_copy(
        &self,
        journal: &MoveJournal,
        folder: &Path,
        moved: impl Fn(&Path) -> bool,
    ) -> Result<()> {
        match self.only_in_copy(&journal.payload_id, folder, &journal.model_dir, moved)? {
            None => Ok(()),
            Some(only) => Err(PumasError::Other(format!(
                "the library does not have {} from there. Copy what you still need from {}, then \
                 delete that folder",
                only.display(),
                folder.display()
            ))),
        }
    }

    /// Fail unless the library has every file of the v0.9.0 copy `folder`, and
    /// nothing there changed while that was looked at. With `moved_back`, the
    /// files of the journal must be as the move left them; otherwise they are
    /// compared like the others.
    fn require_not_needed(
        &self,
        journal: &MoveJournal,
        folder: &Path,
        moved_back: bool,
    ) -> Result<()> {
        self.while_unchanged(journal, folder, |_| {
            if moved_back {
                self.require_moved_back(journal, folder)?;
            }
            self.require_nothing_only_in_copy(journal, folder, |file| {
                moved_back && journal.files.iter().any(|moved| moved.there() == file)
            })
        })
    }

    /// Look through the files of `folder`, which can take long, before it is
    /// removed. Fail when one there changed meanwhile.
    fn while_unchanged(
        &self,
        journal: &MoveJournal,
        folder: &Path,
        look_through: impl FnOnce(&ModelFiles) -> Result<()>,
    ) -> Result<()> {
        let list =
            || ModelFiles::read(folder).map_err(|error| PumasError::io_with_path(error, folder));
        let before = list()?;
        let as_read = AsRead::of(journal, folder, before.regular.keys());
        look_through(&before)?;
        self.volumes.stop("copy: files compared")?;
        let now = list()?;
        as_read.require_unchanged(folder, now.regular.keys())?;
        if !now.same_names(&before) {
            return Err(PumasError::Other(format!(
                "a file was added to {0} or taken from it while Pumas compared the files, so {0} \
                 is kept until they are compared again",
                folder.display()
            )));
        }
        Ok(())
    }

    /// Fail when a file was put into the folder of a deleted model since it
    /// was deleted, on another computer for example. With `later`, the folder
    /// was not removed right away, and files that Pumas does not know keep it
    /// too: one that was copied there may have kept its older time. A weight
    /// that no time and no number tells apart is read.
    fn require_unused_since(
        &self,
        journal: &MoveJournal,
        folder: &Path,
        later: bool,
    ) -> Result<()> {
        if !folder.is_dir() {
            return Ok(());
        }
        let manifest = self.volumes.journals.read_manifest(&journal.payload_id)?;
        let recorded: Vec<_> = manifest
            .iter()
            .flat_map(|manifest| &manifest.files)
            .chain(&journal.files)
            .collect();
        let settled = Settled::read(&self.library_root, &journal.payload_id);
        let known = |file: &Path| {
            let path = folder.join(file);
            let Some(now) = std::fs::symlink_metadata(&path)
                .ok()
                .filter(|now| now.is_file())
            else {
                return false;
            };
            let there_at_deletion = journal.kind == JournalKind::DeletePayload
                && journal.files.iter().any(|noted| {
                    noted.relative == file
                        && noted.size == now.len()
                        && noted
                            .source
                            .zip(file_identity(&now))
                            .is_some_and(|(noted, now)| noted.same_on_volume(&now))
                });
            there_at_deletion
                || settled.left_at_home(file, folder)
                || recorded
                    .iter()
                    .filter(|weight| weight.there() == file && weight.size == now.len())
                    .any(|weight| {
                        !weight.sha256.is_empty()
                            && hash_file(&path, &self.volumes.closing)
                                .is_ok_and(|hash| hash == weight.sha256)
                    })
        };
        self.while_unchanged(journal, folder, |there| {
            let added = there
                .regular
                .keys()
                .chain(&there.foreign)
                .chain(there.placed.keys())
                .filter(|file| !of_the_system(file))
                .find(|file| {
                    let journals = &self.volumes.journals;
                    match journals.changed(journal, &folder.join(file)) {
                        Some(cmp::Ordering::Less) => later && !known(file),
                        // Pumas may have written it itself in that moment.
                        Some(cmp::Ordering::Equal) => !known(file),
                        Some(cmp::Ordering::Greater) | None => true,
                    }
                })
                .map(|file| file.display().to_string())
                .or_else(|| {
                    (later && there.unfinished).then(|| "an unfinished download".to_string())
                });
            match added {
                Some(file) => Err(PumasError::Other(format!(
                    "{file} is in the folder of {}, which was deleted, and Pumas did not leave it \
                 there like that. Copy what you still need from {}, then delete that folder",
                    journal.model_id,
                    folder.display()
                ))),
                None => Ok(()),
            }
        })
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
                "the volume holding the copy is offline".into(),
            ));
        };
        let _drive = self.volumes.hold_drive(&root)?;
        if journal.model_deleted && self.kept_for_use_elsewhere(journal, &root)? {
            // Only the journal goes.
        } else if journal.home && !journal.model_deleted {
            self.leave_volume(journal, &root)?;
        } else if library_references_copy(&self.library_root, &journal.copy()) {
            // Another model directory still links to these bytes: keep them
            // and their record.
            tracing::warn!(
                payload_id = journal.payload_id,
                "A placed copy is kept because another model links to it"
            );
        } else if journal.home {
            self.require_unused_since(journal, &home_dir(&root, &journal.model_id), true)?;
            self.remove_home(journal, &root)?;
        } else {
            let folder = journal.copy().dir(&root);
            if journal.model_deleted {
                self.require_unused_since(journal, &folder, true)?;
            }
            // Without the folder, a person has finished this.
            if folder.is_dir() && !journal.model_deleted {
                self.require_not_needed(journal, &folder, true)?;
            }
            remove_dir_if_present(&folder)?;
            sync_dir(&payloads_root(&root))?;
            self.forget_payload(&journal.payload_id)?;
        }
        self.volumes.journals.remove(&journal.move_id)
    }

    fn forget_payload(&self, payload_id: &str) -> Result<()> {
        self.volumes.journals.remove_manifest(payload_id)?;
        Settled::remove(&self.library_root, payload_id)
    }

    /// Recovery under the library's root grant. With `wait` false, a busy
    /// library skips this pass (it runs again on the next report).
    fn recover_volume_moves_sync(&self, wait: bool) -> Result<bool> {
        let Some(authority) = self.mutation_authority.get() else {
            return Ok(true);
        };
        // Do not hold the library, which refuses other work, for nothing.
        if self.volumes.journals.list()?.is_empty() && !self.a_volume_has_moved()? {
            return Ok(true);
        }
        let _grant = loop {
            match authority.root().try_acquire_execution_grant() {
                Ok(grant) => break grant,
                Err(PumasError::DownloadRootBusy) if wait => std::thread::sleep(SWITCH_RETRY),
                Err(PumasError::DownloadRootBusy) => return Ok(false),
                Err(error) => return Err(error),
            }
        };
        let _homes = lock(&self.volumes.homes_lock);
        self.follow_moved_volumes();
        for journal in self.volumes.journals.list()? {
            let too_early = lock(&self.volumes.recovery_failures)
                .get(&journal.move_id)
                .is_some_and(|failure| failure.took_long && Instant::now() < failure.again_at);
            if too_early || self.volumes.running_move(&journal.model_id).is_some() {
                continue;
            }
            let started = Instant::now();
            let recovered = self.recover_journal(&journal);
            if let Err(error) = &recovered {
                // Reading takes a fifth of the time at most.
                let wait = started.elapsed().saturating_mul(5);
                lock(&self.volumes.recovery_failures).insert(
                    journal.move_id.clone(),
                    RecoveryFailure {
                        again_at: Instant::now() + RECOVERY_BACKOFF.max(wait),
                        took_long: wait > RECOVERY_BACKOFF && self.volume_is_online(&journal),
                        reason: error.to_string(),
                    },
                );
            } else {
                lock(&self.volumes.recovery_failures).remove(&journal.move_id);
                if volume_homes::on_its_way(&journal) {
                    // The volume was read without this model, if at all.
                    lock(&self.volumes.readings).remove(&journal.volume_id);
                }
            }
            match recovered {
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
        Ok(true)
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
        let mut _drive = None;
        if let Some(root) = &root {
            journal.volume_root = root.clone();
            _drive = self.volumes.hold_drive(root)?;
        }
        match (journal.kind, journal.phase) {
            (JournalKind::Complete, _) => {
                if root.is_none() {
                    return Ok(false);
                }
                self.recover_completing(&journal).map(|()| true)
            }
            (JournalKind::ToPrimary, JournalPhase::Copying | JournalPhase::Verified) => {
                self.try_discard_unswitched(&journal)?;
                Ok(true)
            }
            (JournalKind::ToVolume, JournalPhase::Copying | JournalPhase::Verified) => {
                if root.is_none() {
                    return Ok(false);
                }
                // Links into a home are of another move, after this one.
                if !journal.home && references_copy(&journal.model_dir, &journal.copy()) {
                    return self.roll_forward_out(&journal).map(|()| true);
                }
                self.try_discard_unswitched(&journal)?;
                Ok(true)
            }
            (JournalKind::ToVolume, _) => {
                if root.is_none() {
                    return Ok(false);
                }
                if journal.home && !self.finish_home(&mut journal)? {
                    self.try_discard_unswitched(&journal)?;
                    return Ok(true);
                }
                self.roll_forward_out(&journal).map(|()| true)
            }
            (JournalKind::ToPrimary, JournalPhase::Switching) => {
                self.roll_forward_back(&journal)?;
                journal.phase = JournalPhase::Cleaning;
                self.volumes.journals.write(&journal)?;
                self.after_switch(&journal.model_id);
                self.finish_cleaning(&journal, true)
            }
            (JournalKind::ToPrimary, JournalPhase::Cleaning) | (JournalKind::DeletePayload, _) => {
                self.finish_cleaning(&journal, true)
            }
        }
    }

    /// Remove a placed payload nothing links to any more. `Ok(false)`
    /// while its volume is offline (the journal then stays). `later` when a
    /// deletion did not get to it right away.
    fn finish_cleaning(&self, journal: &MoveJournal, later: bool) -> Result<bool> {
        let registry = self.volumes.registry();
        let Some(root) = registry.find(&journal.volume_id)?.and_then(|volume| {
            registry
                .resolve(&volume)
                .online_root()
                .map(Path::to_path_buf)
        }) else {
            return Ok(false);
        };
        let _drive = self.volumes.hold_drive(&root)?;
        if journal.kind == JournalKind::DeletePayload {
            if library_references_copy(&self.library_root, &journal.copy()) {
                tracing::warn!(
                    payload_id = journal.payload_id,
                    model_id = journal.model_id,
                    "A placed copy is kept because a model links to it"
                );
            } else if self.kept_for_use_elsewhere(journal, &root)? {
                // Only the journal goes.
            } else if journal.home {
                self.require_unused_since(journal, &home_dir(&root, &journal.model_id), later)?;
                self.remove_home(journal, &root)?;
            } else {
                let folder = journal.copy().dir(&root);
                self.require_unused_since(journal, &folder, later)?;
                remove_dir_if_present(&folder)?;
                sync_dir(&payloads_root(&root))?;
                self.forget_payload(&journal.payload_id)?;
            }
            self.volumes.journals.remove(&journal.move_id)?;
            return Ok(true);
        }
        self.clean_moved_back(journal).map(|()| true)
    }

    /// Whether the volume lists a model that was deleted here, whose folder is
    /// still there. Deleting it had removed its records first, so another
    /// library, or a person who opened the drive alone, has used the model
    /// since. It stays, and comes back to this library.
    fn kept_for_use_elsewhere(&self, journal: &MoveJournal, root: &Path) -> Result<bool> {
        let library = volume_library(root);
        if !journal.home
            || !home_dir(root, &journal.model_id).is_dir()
            || !crate::index::VolumeIndex::exists(&library)
            || !crate::index::VolumeIndex::open_to_read(&library)?
                .records(&journal.model_id)?
                .present()
        {
            return Ok(false);
        }
        tracing::warn!(
            model_id = journal.model_id,
            "A deleted model was not yet removed from its volume, and was used elsewhere since. \
             The model is kept there, and is in the library again"
        );
        lock(&self.volumes.readings).remove(&journal.volume_id);
        self.volumes.changed.notify_one();
        Ok(true)
    }

    /// A file of a model that got its home was written since it was copied. It
    /// stays, beside the copy, and the next reading of the volume says so.
    fn keep_newer_file(&self, journal: &MoveJournal, relative: &Path) {
        tracing::warn!(
            model_id = journal.model_id,
            file = %relative.display(),
            "A model file changed while its model was moved; both versions are kept"
        );
        lock(&self.volumes.readings).remove(&journal.volume_id);
        self.volumes.changed.notify_one();
    }

    /// Complete a switch to a volume: every file becomes a link to its
    /// verified copy. A source is replaced only while it still has the
    /// recorded size.
    fn roll_forward_out(&self, journal: &MoveJournal) -> Result<()> {
        let payload = journal.copy_dir();
        let manifest = self.volumes.journals.read_manifest(&journal.payload_id)?;
        let files = if journal.files.is_empty() {
            manifest.map(|manifest| manifest.files).unwrap_or_default()
        } else {
            journal.files.clone()
        };
        for file in &files {
            let copy = payload.join(&file.relative);
            let copy_then = look(&copy);
            let copy_size = std::fs::symlink_metadata(&copy)
                .ok()
                .filter(|metadata| metadata.is_file())
                .map(|metadata| metadata.len());
            if copy_size != Some(file.size) {
                return Err(PumasError::Other(format!(
                    "the copy {} on its volume is missing or incomplete; the original was kept",
                    copy.display()
                )));
            }
            let path = journal.model_dir.join(&file.relative);
            // The original may be the last one of its version. The drive may
            // have been on another computer, so no time and no change recorded
            // here says that its copy is still the one that was made.
            let original = std::fs::symlink_metadata(&path).is_ok_and(|now| now.is_file());
            if original
                && hash_file(&copy, &self.volumes.closing).map_err(copy_problem)? != file.sha256
            {
                if journal.home {
                    self.keep_newer_file(journal, &file.relative);
                    continue;
                }
                return Err(PumasError::Other(format!(
                    "{} was changed since it was copied; the original was kept",
                    copy.display()
                )));
            }
            match std::fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    if !placed_payload(&path).is_some_and(|target| same_path(&target.path(), &copy))
                    {
                        replace_with_symlink(&path, &copy, &journal.move_id)?;
                    }
                }
                Ok(metadata)
                    if metadata.is_file()
                        && metadata.len() == file.size
                        && file.source.map_or_else(
                            // Windows, or a move of an older version.
                            || self.is_the_file_of(journal, file, &path),
                            |source| file_identity(&metadata) == Some(source),
                        ) =>
                {
                    // Reading takes long.
                    if look(&copy) != copy_then {
                        return Err(changed_meanwhile(&copy, &payload));
                    }
                    replace_with_symlink(&path, &copy, &journal.move_id)?;
                }
                Ok(_) if journal.home => {
                    self.keep_newer_file(journal, &file.relative);
                    continue;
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

    /// Fail when a file that a move back put in place, or found there, is
    /// another one now. The journal that is written next is newer than all of
    /// them, so afterwards no time tells.
    fn require_still_in_place(&self, journal: &MoveJournal, in_place: &AsRead) -> Result<()> {
        self.volumes.stop("move back: files in place")?;
        in_place.require_unchanged(&journal.copy_dir(), std::iter::empty())
    }

    /// Complete a switch to the primary volume: every staged, verified copy
    /// replaces its link.
    fn roll_forward_back(&self, journal: &MoveJournal) -> Result<()> {
        let staging = self.volumes.journals.primary_staging(&journal.move_id);
        let mut seen = AsRead::default();
        for file in &journal.files {
            let staged = staging.join(&file.relative);
            let path = journal.model_dir.join(&file.relative);
            let staged_size = std::fs::metadata(&staged)
                .map(|metadata| metadata.len())
                .ok();
            if staged_size == Some(file.size) {
                let replaceable = match std::fs::symlink_metadata(&path) {
                    Ok(metadata) => metadata.is_symlink(),
                    Err(error) => error.kind() == std::io::ErrorKind::NotFound,
                };
                if !replaceable {
                    return Err(PumasError::Other(format!(
                        "{} was put there since the move began; it is kept, and so are the copies. \
                         Remove or rename it to finish the move",
                        path.display()
                    )));
                }
                std::fs::rename(&staged, &path)
                    .map_err(|error| PumasError::io_with_path(error, &path))?;
                seen.written(path.clone());
                if let Some(parent) = path.parent() {
                    sync_dir(parent)?;
                }
                continue;
            }
            // Before it is read, which can take long.
            seen.written(path.clone());
            let in_place = std::fs::symlink_metadata(&path)
                .is_ok_and(|metadata| metadata.is_file() && metadata.len() == file.size)
                // Reserved in its full size by a copy that did not finish?
                && self.is_the_file_of(journal, file, &path);
            if !in_place {
                return Err(PumasError::Other(format!(
                    "neither the staged copy nor the switched file of {} is complete; \
                     the copy on the other volume is kept",
                    path.display()
                )));
            }
        }
        self.require_still_in_place(journal, &seen)
    }

    /// Whether a volume is at another place than recorded, or links into it
    /// lead to another one. Links are read once in a process for each place.
    fn a_volume_has_moved(&self) -> Result<bool> {
        let registry = self.volumes.registry();
        let volumes = registry.load()?;
        let mut moved = false;
        let mut unread = Vec::new();
        for volume in &volumes {
            let Some(root) = registry
                .resolve(volume)
                .online_root()
                .map(Path::to_path_buf)
            else {
                continue;
            };
            moved |= registry.place_is_outdated(volume, &root);
            if !self.links_lead_to(volume, &root) {
                unread.push((volume, root));
            }
        }
        if moved || unread.is_empty() {
            return Ok(moved);
        }
        let links = self.links_into_volumes(&volumes)?;
        for (volume, root) in unread {
            let elsewhere = links.iter().any(|link| {
                link.volume_id == volume.volume_id && !same_path(&link.target.volume_root, &root)
            });
            if elsewhere {
                moved = true;
            } else {
                lock(&self.volumes.followed).insert(volume.volume_id.clone(), root);
            }
        }
        Ok(moved)
    }

    /// Whether the links into `volume` were seen to lead to `root`.
    fn links_lead_to(&self, volume: &RegisteredVolume, root: &Path) -> bool {
        lock(&self.volumes.followed)
            .get(&volume.volume_id)
            .is_some_and(|seen| same_path(seen, root))
    }

    /// A volume found at a new mount point, or whose filesystem got a name it
    /// can be found by: record that, and re-point the links into a new root,
    /// one atomic replacement each. Links are also looked at when the place is
    /// the recorded one: a drive can come back there after an attempt to follow
    /// it elsewhere stopped. A link that
    /// cannot be re-pointed is logged; the root is recorded only once every
    /// link follows it, so the next pass retries the rest.
    fn follow_moved_volumes(&self) {
        let registry = self.volumes.registry();
        let volumes = match registry.load() {
            Ok(volumes) => volumes,
            Err(error) => {
                tracing::warn!(%error, "Could not read the library volume registry");
                return;
            }
        };
        // Read once, before any link changes: two drives can have changed
        // places, so a path does not say whose link it is.
        let mut links: Option<Vec<VolumeLink>> = None;
        for volume in &volumes {
            let Some(root) = registry
                .resolve(volume)
                .online_root()
                .map(Path::to_path_buf)
            else {
                continue;
            };
            let outdated = registry.place_is_outdated(volume, &root);
            if !outdated && self.links_lead_to(volume, &root) {
                continue;
            }
            if root != volume.root {
                tracing::info!(
                    volume_id = volume.volume_id,
                    from = %volume.root.display(),
                    to = %root.display(),
                    "Library volume found at a new mount point"
                );
            }
            if !self.links_lead_to(volume, &root) {
                lock(&self.volumes.followed).remove(&volume.volume_id);
                if links.is_none() {
                    match self.links_into_volumes(&volumes) {
                        Ok(found) => links = Some(found),
                        Err(error) => {
                            tracing::warn!(%error, "Could not list models to re-point volume links");
                            return;
                        }
                    }
                }
                let links = links.iter().flatten();
                let failed = self.repoint_volume_links(
                    links.filter(|link| link.volume_id == volume.volume_id),
                    &root,
                );
                if failed > 0 {
                    tracing::warn!(
                        volume_id = volume.volume_id,
                        failed,
                        "Some links could not follow the volume; the next pass retries"
                    );
                    continue;
                }
            }
            if outdated {
                if let Err(error) = registry.record_place(&volume.volume_id, &root) {
                    tracing::warn!(volume_id = volume.volume_id, %error, "Could not record where a volume is");
                    lock(&self.volumes.followed).remove(&volume.volume_id);
                    continue;
                }
            }
            lock(&self.volumes.followed).insert(volume.volume_id.clone(), root);
        }
    }

    /// Every link of a model into a registered volume, with that volume.
    fn links_into_volumes(&self, registered: &[RegisteredVolume]) -> Result<Vec<VolumeLink>> {
        let mut links = Vec::new();
        for record in self.index.list_all()? {
            let model_dir = self.library_root.join(&record.id);
            for (relative, target) in placed_links(&model_dir) {
                if let Some(volume_id) = self.volume_of_copy(&target, &relative, registered) {
                    links.push(VolumeLink {
                        volume_id,
                        model_id: record.id.clone(),
                        path: model_dir.join(&relative),
                        target,
                    });
                }
            }
        }
        Ok(links)
    }

    /// Point `links`, all into one volume, to the same files under
    /// `new_root`. Returns how many links could not be re-pointed.
    fn repoint_volume_links<'a>(
        &self,
        links: impl Iterator<Item = &'a VolumeLink>,
        new_root: &Path,
    ) -> usize {
        let mut failed = 0;
        for link in links {
            if same_path(&link.target.volume_root, new_root) {
                continue;
            }
            let moved = link.target.at(new_root);
            if let Err(error) = replace_with_symlink(&link.path, &moved, "repoint") {
                tracing::warn!(model_id = link.model_id, %error, "Could not re-point a volume link");
                failed += 1;
            }
        }
        failed
    }

    /// Before a model directory is deleted: refuse while a move holds the
    /// model; otherwise journal the removal of its placed payloads. A
    /// payload on an offline volume is removed when the volume is connected
    /// again. What is on a volume that is being `forgotten` stays as it is, and
    /// the details of the model are saved.
    /// Runs under the deletion's held mutation.
    pub(crate) fn prepare_placed_payload_delete(
        &self,
        model_id: &str,
        model_dir: &Path,
        forgotten: Option<&ForgottenVolume>,
    ) -> Result<Vec<MoveJournal>> {
        if self.volumes.running_move(model_id).is_some() {
            return Err(PumasError::Validation {
                field: "library_volumes".into(),
                message: format!(
                    "{model_id} is being moved between volumes; cancel the move or wait for it to finish"
                ),
            });
        }
        if self
            .volumes
            .journals
            .list()?
            .iter()
            .any(|journal| journal.model_id == model_id && blocks_model(journal))
        {
            return Err(PumasError::Validation {
                field: "library_volumes".into(),
                message: format!(
                    "a move of {model_id} stopped while switching its files; Pumas finishes it at the \
                     next start, or when its volume is connected and the library is not busy"
                ),
            });
        }
        if let Some(forgotten) = forgotten {
            self.require_only_on_forgotten(model_id, &forgotten.volume_id)?;
            self.save_forgotten(model_id, &forgotten.saved)?;
        }
        let stays_there =
            |volume_id: &str| forgotten.is_some_and(|forgotten| forgotten.volume_id == volume_id);
        let home = self
            .index
            .home_of(model_id)?
            .filter(|home| !stays_there(&home.volume_id));
        if home.is_some() {
            // Its records there go first, which its volume must take.
            self.require_deletable(model_id)?;
            let users = self.users_of_home(model_id)?;
            if !users.is_empty() {
                return Err(PumasError::Validation {
                    field: "library_volumes".into(),
                    message: format!(
                        "{} use(s) files of {model_id} on its volume; delete or move it first",
                        users.join(", ")
                    ),
                });
            }
        }
        let links = placed_links(model_dir);
        if links.is_empty() && home.is_none() {
            return Ok(Vec::new());
        }
        let registry = self.volumes.registry();
        let registered = registry.load()?;
        let mut payloads: BTreeMap<PlacedCopy, (String, PathBuf)> = BTreeMap::new();
        if let Some(volume) = home.as_ref().and_then(|home| {
            registered
                .iter()
                .find(|volume| volume.volume_id == home.volume_id)
        }) {
            let root = registry
                .resolve(volume)
                .online_root()
                .map_or_else(|| volume.root.clone(), Path::to_path_buf);
            payloads.insert(
                PlacedCopy::Home(model_id.to_string()),
                (volume.volume_id.clone(), root),
            );
        }
        for (link, target) in &links {
            let copy = target.copy(link);
            // The home of another model stays that model's.
            if payloads.contains_key(&copy) || matches!(copy, PlacedCopy::Home(_)) {
                continue;
            }
            let Some(volume) = self
                .volume_of_copy(target, link, &registered)
                .and_then(|id| registered.iter().find(|volume| volume.volume_id == id))
            else {
                // Not a payload this library placed; deleting the model
                // removes only the link.
                continue;
            };
            if stays_there(&volume.volume_id) {
                continue;
            }
            let root = registry
                .resolve(volume)
                .online_root()
                .map_or_else(|| volume.root.clone(), Path::to_path_buf);
            payloads.insert(copy, (volume.volume_id.clone(), root));
        }
        let mut journals = Vec::new();
        for (copy, (volume_id, root)) in payloads {
            let mut journal = new_journal(
                JournalKind::DeletePayload,
                model_id,
                model_dir,
                &volume_id,
                &root,
                &self.payload_id_of(&copy).unwrap_or_default(),
                0,
            );
            journal.home = matches!(copy, PlacedCopy::Home(_));
            journal.phase = JournalPhase::Cleaning;
            // All of these go with the model, also when that is finished later.
            let folder = copy.dir(&root);
            let there = ModelFiles::read(&folder).unwrap_or_default();
            journal.files = there
                .regular
                .into_keys()
                .filter_map(|relative| {
                    let now = std::fs::symlink_metadata(folder.join(&relative)).ok()?;
                    Some(ManifestFile {
                        size: now.len(),
                        sha256: String::new(),
                        source: file_identity(&now),
                        copied_from: None,
                        relative,
                    })
                })
                .collect();
            self.volumes.journals.write(&journal)?;
            journals.push(journal);
        }
        Ok(journals)
    }

    /// After the model directory is gone: remove its placed payloads now,
    /// or when their volume is connected again.
    pub(crate) fn finish_placed_payload_delete(&self, model_id: &str, journals: &[MoveJournal]) {
        let _homes = lock(&self.volumes.homes_lock);
        // What a move left behind goes with its model.
        for mut journal in self.volumes.journals.list().unwrap_or_default() {
            if journal.model_id == model_id
                && journal.kind.direction().is_some()
                && !blocks_model(&journal)
            {
                journal.model_deleted = true;
                let deleted = self
                    .volumes
                    .journals
                    .write(&journal)
                    .and_then(|()| self.recover_journal(&journal));
                if let Err(error) = deleted {
                    tracing::warn!(model_id, %error, "Could not remove a leftover copy yet");
                }
            }
        }
        for journal in journals {
            match self.finish_cleaning(journal, false) {
                Ok(true) => {}
                Ok(false) => tracing::info!(
                    model_id = journal.model_id,
                    "The placed copy of a deleted model is removed when its volume is connected"
                ),
                Err(error) => tracing::warn!(
                    model_id = journal.model_id,
                    %error,
                    "Could not remove the placed copy of a deleted model; recovery retries"
                ),
            }
        }
    }
}

/// A copy that nothing was recorded of.
fn not_verified(relative: PathBuf, size: u64) -> ManifestFile {
    ManifestFile {
        relative,
        size,
        sha256: String::new(),
        source: None,
        copied_from: None,
    }
}

/// Create one directory level whose parent must already exist (it is never
/// created from above).
fn create_dir_once(dir: &Path) -> Result<()> {
    match std::fs::create_dir(dir) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && dir.is_dir() => Ok(()),
        Err(error) => Err(PumasError::io_with_path(error, dir)),
    }
}

/// Keep a copy of the payload's record inside it, so the payload describes
/// itself even without the primary volume.
fn write_payload_record(staging: &Path, manifest: &PayloadManifest) -> Result<()> {
    crate::metadata::atomic_write_json(&staging.join(PAYLOAD_RECORD), manifest, false)
}

#[cfg(unix)]
fn device_of(path: &Path) -> Option<u64> {
    std::fs::metadata(path)
        .ok()
        .and_then(|metadata| device_of_metadata(&metadata))
}

#[cfg(not(unix))]
fn device_of(_path: &Path) -> Option<u64> {
    None
}

#[cfg(unix)]
fn device_of_metadata(metadata: &std::fs::Metadata) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    Some(metadata.dev())
}

#[cfg(not(unix))]
fn device_of_metadata(_metadata: &std::fs::Metadata) -> Option<u64> {
    None
}

fn insufficient_space(root: &Path, needed: u64, label: &str) -> Option<VolumeRefusal> {
    let available = fs2::available_space(root).ok()?;
    (available < needed).then(|| {
        VolumeRefusal::new(
            VolumeRefusalCode::InsufficientSpace,
            format!(
                "{label} has {} free, and {} is needed",
                bytes_text(available),
                bytes_text(needed)
            ),
        )
    })
}

/// How a move ends when an original could not be replaced before anything
/// was switched (the original is still there): the library's drive full or
/// not writable is `insufficient_space` or `not_writable`, in use elsewhere
/// (Windows) is `file_in_use`, symbolic links no longer allowed is
/// `symlinks_unavailable`, anything else `copy_failed`. The model was not
/// changed in every case.
fn unswitched_failure(original: &Path, relative: &Path, error: &std::io::Error) -> MoveEnd {
    let file = relative.display();
    let folder = original.parent().unwrap_or(original);
    if let Some((code, reason)) = library_drive_failure(folder, error) {
        return MoveEnd::Failed(code, format!("{reason}. The model was not changed"));
    }
    if symlink_privilege_missing(error) {
        return MoveEnd::Failed(
            VolumeRefusalCode::SymlinksUnavailable,
            format!(
                "Windows no longer lets Pumas create symbolic links ({error}), so {file} \
                 could not be replaced. Turn on Developer Mode (Settings > System > For \
                 developers) and try again. The model was not changed"
            ),
        );
    }
    if let Some(hint) = in_use_hint(error) {
        return MoveEnd::Failed(
            VolumeRefusalCode::FileInUse,
            format!(
                "{file} cannot be replaced now ({error}); {hint} and try again. \
                 The model was not changed"
            ),
        );
    }
    MoveEnd::Failed(
        VolumeRefusalCode::CopyFailed,
        format!("{file} could not be replaced ({error}); the model was not changed"),
    )
}

/// The first original that cannot be replaced by a link now (Windows: the
/// read-only attribute, or held by another program), as a refusal.
fn originals_blocked<'a>(
    model_dir: &Path,
    relatives: impl IntoIterator<Item = &'a Path>,
) -> Option<VolumeRefusal> {
    for relative in relatives {
        let original = model_dir.join(relative);
        if read_only_file(&original) {
            return Some(VolumeRefusal::new(
                VolumeRefusalCode::NotMovable,
                format!(
                    "{} is marked read-only, so it cannot be replaced by a link; clear its \
                     read-only attribute and try again. The model was not changed",
                    relative.display()
                ),
            ));
        }
        if let Err(error) = replaceable(&original) {
            return Some(replace_blocked(relative, &error));
        }
    }
    None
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
        if std::fs::symlink_metadata(model_dir.join(&file.relative)).is_err() {
            return Err(format!(
                "{} disappeared while it was copied",
                file.relative.display()
            ));
        }
        if !is_unchanged(plan, file) {
            return Err(format!(
                "{} changed while it was copied",
                file.relative.display()
            ));
        }
    }
    Ok(())
}

fn planned_file<'a>(plan: &'a MovePlan, relative: &Path) -> Option<&'a PlannedFile> {
    plan.files.iter().find(|file| file.relative == relative)
}

/// Whether a file of the model is still the one the move was planned for.
fn is_unchanged(plan: &MovePlan, file: &PlannedFile) -> bool {
    let path = plan.model_dir().join(&file.relative);
    let Ok(metadata) = std::fs::symlink_metadata(&path) else {
        return false;
    };
    match &file.link_target {
        Some(target) => {
            metadata.file_type().is_symlink()
                && std::fs::read_link(&path).ok().as_ref() == Some(target)
        }
        None => {
            metadata.is_file()
                && metadata.len() == file.size
                && metadata.modified().ok() == file.modified
                && file
                    .identity
                    .is_none_or(|identity| file_identity(&metadata) == Some(identity))
                && hard_link_count(&path, &metadata).is_ok_and(|links| links == 1)
        }
    }
}

#[path = "volume_homes.rs"]
mod volume_homes;
pub(crate) use volume_homes::{change_refusal, is_volume_refusal};

#[path = "volume_home_moves.rs"]
mod volume_home_moves;

#[path = "volume_forget.rs"]
mod volume_forget;

#[path = "volume_migration.rs"]
mod volume_migration;

#[path = "left_claims.rs"]
mod left_claims;

#[path = "volume_downloads.rs"]
mod volume_downloads;
pub(crate) use volume_downloads::{
    DownloadedHome, ExpectedFile, FreshDownload, PendingVolumeDownload, VolumeDownloadStage,
};

#[cfg(test)]
#[path = "volume_test_fixture.rs"]
mod volume_test_fixture;

#[cfg(test)]
#[path = "volume_homes_tests.rs"]
mod volume_homes_tests;

#[cfg(test)]
#[path = "volume_migration_tests.rs"]
mod volume_migration_tests;

#[cfg(test)]
#[path = "volume_interruption_tests.rs"]
mod volume_interruption_tests;

#[cfg(test)]
#[path = "volume_moves_tests.rs"]
mod volume_moves_tests;

#[cfg(test)]
#[path = "volume_alone_tests.rs"]
mod volume_alone_tests;

#[cfg(test)]
#[path = "volume_platform_tests.rs"]
mod volume_platform_tests;

#[cfg(test)]
#[path = "volume_places_tests.rs"]
mod volume_places_tests;

#[cfg(test)]
#[path = "left_claims_tests.rs"]
mod left_claims_tests;

#[cfg(test)]
#[path = "volume_forget_tests.rs"]
mod volume_forget_tests;
