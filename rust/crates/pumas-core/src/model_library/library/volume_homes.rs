//! Models at home on another volume, as `ModelLibrary` operations (ADR 0019
//! §2 to §5): reading what a volume holds when it is connected, keeping both
//! sides the same, and refusing changes while the home cannot take them.
//!
//! A volume is read before anything about its models may change. What was
//! found then is kept in memory for this session only; the volume decides
//! again the next time it is connected.
use super::*;
use crate::index::{
    found_index, portable_metadata, volume_index_problem, HomeVolumes, ModelHome, VolumeIndex,
};
use crate::model_library::download_recovery::remove_empty_root;
use crate::model_library::volumes::drive_lock::{DriveLock, DriveLockError};
use crate::model_library::volumes::filesystem::FilesystemFacts;
use crate::model_library::volumes::homes::{
    self, copy_file, folders, home_of_links, settle, write_json, InPlaceOf, ModelFiles, Settled,
    Settling, Use, DATABASE_BYTES, METADATA,
};
use crate::model_library::volumes::look::{plain_path, read_small_file, MAX_RECORD_BYTES};
use crate::model_library::volumes::placement::{home_dir, volume_library};
use crate::model_library::volumes::{
    VolumeRecordsChoice, VolumeRecordsOutcome, INDEX_FILENAME, LIBRARY_STATE_DIR,
};

/// The copy of the library's database from before it could name homes on
/// other volumes, under [`LIBRARY_STATE_DIR`]. Older releases can open it.
pub(crate) const INDEX_BACKUP: &str = "models-before-0.10.0.db";

/// How long reading a volume waits for another Pumas that opens or marks it.
const LOCK_PATIENCE: Duration = Duration::from_secs(5);

/// When models that could not be completed are tried again, besides whenever
/// a drive comes or leaves.
const TRY_AGAIN: Duration = Duration::from_secs(10 * 60);

/// When a volume that another Pumas has open is asked again.
const IN_USE_AGAIN: Duration = Duration::from_secs(30);

/// What reading a connected volume found.
#[derive(Debug, Clone, Default)]
pub(super) struct VolumeReading {
    /// Why nothing on the volume may be changed. Its models can be used.
    pub refused: Option<VolumeRefusal>,
    pub issues: Vec<LibraryVolumeIssue>,
    /// The volume's database as it was then.
    database: Option<DatabaseStamp>,
    /// When to read it again, though it stays connected.
    pub(super) again_at: Option<Instant>,
}

/// Size, time and identity of a volume's database: another one means that
/// something wrote to it, which can be another computer while this one slept.
type DatabaseStamp = (u64, std::time::SystemTime, Option<FileIdentity>);

fn database_stamp(library: &Path) -> Option<DatabaseStamp> {
    let metadata = std::fs::metadata(library.join(INDEX_FILENAME)).ok()?;
    Some((
        metadata.len(),
        metadata.modified().ok()?,
        file_identity(&metadata),
    ))
}

/// Where a weight that was added to a model is copied to first.
fn added_staging(root: &Path, payload_id: &str) -> PathBuf {
    root.join(VOLUME_STATE_DIR)
        .join(STAGING_DIR)
        .join(format!("{ADDED}{payload_id}"))
}

/// Starts the names of those folders.
pub(super) const ADDED: &str = "added-";

/// Starts the names of the folders in which a model waits to be removed that
/// is deleted while its drive is open by itself.
pub(super) const DELETED: &str = "deleted-";

/// The model whose files are in `folder`, one of those, as its details say.
pub(super) fn deleted_model(folder: &Path) -> Option<String> {
    let name = folder.file_name()?.to_str()?;
    name.strip_prefix(DELETED)?;
    let details = read_small_file(&folder.join(METADATA), MAX_RECORD_BYTES).ok()??;
    let details: serde_json::Value = serde_json::from_slice(&details).ok()?;
    let model_id = details["model_id"].as_str()?;
    plain_path(model_id).ok()?;
    Some(model_id.to_string())
}

/// Whether `journal` is about a model that gets or leaves its home now. Before
/// it switches, a move only has a copy in its own staging folder.
pub(super) fn on_its_way(journal: &MoveJournal) -> bool {
    journal.kind == JournalKind::Complete
        || (journal.home
            && !matches!(
                journal.phase,
                JournalPhase::Copying | JournalPhase::Verified
            ))
}

type Checked<T> = std::result::Result<T, VolumeRefusal>;

fn refused<T>(code: VolumeRefusalCode, reason: impl Into<String>) -> Checked<T> {
    Err(VolumeRefusal::new(code, reason))
}

fn unreadable(label: &str, why: impl std::fmt::Display) -> VolumeRefusal {
    VolumeRefusal::new(
        VolumeRefusalCode::RecordsUnreadable,
        format!(
            "the records on {label} cannot be read ({why}). Its models can be used, but nothing \
             about them can be changed"
        ),
    )
}

pub(super) fn being_switched(model_id: &str) -> VolumeRefusal {
    VolumeRefusal::new(
        VolumeRefusalCode::MoveInProgress,
        format!(
            "the files of {model_id} are being switched to another place. Try again when that is \
             done"
        ),
    )
}

pub(crate) fn change_refusal(reason: impl Into<String>) -> PumasError {
    PumasError::Validation {
        field: "library_volumes".into(),
        message: reason.into(),
    }
}

/// Whether an error is a volume's refusal of a change.
pub(crate) fn is_volume_refusal(error: &PumasError) -> bool {
    matches!(error, PumasError::Validation { field, .. } if field == "library_volumes")
}

impl VolumeService {
    /// The root of `volume_id` when its records can be changed now.
    pub(super) fn changeable_root(&self, volume_id: &str) -> Checked<PathBuf> {
        let registry = self.registry();
        let volume = registry
            .find(volume_id)
            .map_err(|error| {
                VolumeRefusal::new(VolumeRefusalCode::VolumeNotFound, error.to_string())
            })?
            .ok_or_else(|| {
                VolumeRefusal::new(
                    VolumeRefusalCode::VolumeNotFound,
                    format!("the volume {volume_id} is not registered"),
                )
            })?;
        let root = match registry.resolve(&volume) {
            VolumeResolution::Online { root } => root,
            VolumeResolution::Offline { reason, .. } => {
                lock(&self.readings).remove(volume_id);
                return refused(
                    VolumeRefusalCode::VolumeOffline,
                    format!("{} is not available: {reason}", volume.label),
                );
            }
        };
        match lock(&self.readings).get(volume_id) {
            None => {
                return refused(
                    VolumeRefusalCode::RecordsNotRead,
                    format!("the records on {} have not been read yet", volume.label),
                )
            }
            Some(VolumeReading {
                refused: Some(refusal),
                ..
            }) => return Err(refusal.clone()),
            Some(_) => {}
        }
        if let Some(refusal) = open_elsewhere(&root, &volume.label) {
            return Err(refusal);
        }
        if self.facts(&root).read_only {
            return refused(
                VolumeRefusalCode::NotWritable,
                format!(
                    "{} is mounted read-only. Its models can be used, but nothing about them can \
                     be changed",
                    volume.label
                ),
            );
        }
        Ok(root)
    }

    pub(super) fn facts(&self, path: &Path) -> FilesystemFacts {
        (self.probe().facts)(path)
    }

    pub(super) fn reading(&self, volume_id: &str) -> Option<VolumeReading> {
        lock(&self.readings).get(volume_id).cloned()
    }

    /// Named in tests to stop, or kill, the work at that step.
    pub(super) fn stops_at(&self, step: &str) -> bool {
        #[cfg(test)]
        {
            if std::env::var("PUMAS_TEST_KILL_AT").is_ok_and(|at| at == step) {
                crate::platform::process::kill_this_process();
            }
            if lock(&self.stop_at).as_deref() == Some(step) {
                return true;
            }
            let hook = lock(&self.at_step).clone();
            if let Some(hook) = hook {
                hook(step);
            }
        }
        #[cfg(not(test))]
        let _ = step;
        false
    }

    /// Hold new loads of models back until this is dropped.
    pub(super) fn hold_loads(&self) -> std::sync::RwLockWriteGuard<'_, ()> {
        self.loads
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The lock that keeps the volume at `root` from being opened alone.
    fn share_drive(
        &self,
        root: &Path,
        patience: Duration,
    ) -> std::result::Result<Option<DriveLock>, DriveLockError> {
        match DriveLock::shared(&root.join(VOLUME_STATE_DIR), patience) {
            // Nobody opens a write-protected drive alone, and Windows cannot
            // make the file of the lock there.
            Err(DriveLockError::Io(_)) if self.facts(root).read_only => Ok(None),
            held => held.map(Some),
        }
    }

    /// The same while files on the drive are moved or removed.
    pub(super) fn hold_drive(&self, root: &Path) -> Result<Option<DriveLock>> {
        // One that is open stays open for long, and recovery comes back to it.
        self.share_drive(root, Duration::from_secs(1))
            .map_err(|error| {
                PumasError::Other(match error {
                    DriveLockError::Held => format!(
                        "another Pumas has the drive in {} open by itself. Pumas goes on when \
                         that one is closed",
                        root.display()
                    ),
                    error => format!("the drive in {} cannot be locked: {error}", root.display()),
                })
            })
    }

    /// The same for as long as a download writes to the drive.
    pub(super) fn hold_drive_for_download(
        &self,
        root: &Path,
        patience: Duration,
    ) -> Result<Option<DriveLock>> {
        self.share_drive(root, patience)
            .map_err(|error| match error {
                DriveLockError::Held => VolumeRefusal::new(
                    VolumeRefusalCode::VolumeInUse,
                    format!(
                        "another Pumas has the drive in {} open by itself. Downloads to it go on \
                         when that one is closed",
                        root.display()
                    ),
                )
                .into_error(),
                error => PumasError::Other(format!(
                    "the drive in {} cannot be locked: {error}",
                    root.display()
                )),
            })
    }

    /// Wait while the links of a model change to its renamed folder.
    pub(super) fn wait_for_links(&self) {
        drop(self.loads.read());
    }

    pub(super) fn stop(&self, step: &str) -> Result<()> {
        if self.stops_at(step) {
            return Err(PumasError::Other(format!("stopped at: {step}")));
        }
        Ok(())
    }
}

/// Why the volume at `root` cannot be written: another Pumas on this computer
/// has it open by itself.
fn open_elsewhere(root: &Path, label: &str) -> Option<VolumeRefusal> {
    // Long enough for one that only looks at the marker.
    const PATIENCE: Duration = Duration::from_millis(200);
    let held = DriveLock::shared(&root.join(VOLUME_STATE_DIR), PATIENCE);
    matches!(held, Err(DriveLockError::Held)).then(|| {
        VolumeRefusal::new(
            VolumeRefusalCode::VolumeInUse,
            format!(
                "another Pumas has {label} open by itself. Its models can be used here, and \
                 changed when that Pumas is closed"
            ),
        )
    })
}

impl HomeVolumes for VolumeService {
    fn require_in_place(&self) -> Result<()> {
        self.alone().map_or(Ok(()), AloneVolume::require_in_place)
    }

    fn writable_library(&self, volume_id: &str) -> Result<PathBuf> {
        self.changeable_root(volume_id)
            .map(|root| volume_library(&root))
            .map_err(|refusal| change_refusal(refusal.reason))
    }

    fn may_change(&self, model_id: &str) -> Result<()> {
        // The home may have been changed elsewhere since, which reading the
        // volume leaves for the end of the move. This would replace that.
        match self.unfinished_move(model_id)? {
            Some(refusal) => Err(change_refusal(refusal.reason)),
            None => Ok(()),
        }
    }

    fn reached(&self, step: &str) -> Result<()> {
        self.stop(step)
    }
}

impl VolumeService {
    /// Why a model cannot be changed that gets or leaves its home now, or
    /// whose home waits for its removal.
    pub(super) fn unfinished_move(&self, model_id: &str) -> Result<Option<VolumeRefusal>> {
        Ok(self.unfinished_move_in(model_id, &self.journals.list()?))
    }

    pub(super) fn unfinished_move_in(
        &self,
        model_id: &str,
        journals: &[MoveJournal],
    ) -> Option<VolumeRefusal> {
        let own = || {
            journals
                .iter()
                .filter(|journal| journal.model_id == model_id)
        };
        if own().any(blocks_model) {
            return Some(being_switched(model_id));
        }
        let journal = own().find(|journal| journal.home && leftover(journal))?;
        Some(VolumeRefusal::new(
            VolumeRefusalCode::MoveInProgress,
            match self.recovery_failure(&journal.move_id) {
                Some(reason) => format!("the former copy of {model_id} is kept: {reason}"),
                None => format!(
                    "the former copy of {model_id} on its volume is not removed yet. Try again \
                     when that is done"
                ),
            },
        ))
    }
}

/// The record in a model folder on a volume. The drive may come from anyone,
/// so its paths must stay inside the folder.
fn read_payload_record(folder: &Path) -> Result<Option<PayloadManifest>> {
    let path = folder.join(PAYLOAD_RECORD);
    let unusable = |why: String| PumasError::Other(format!("{}: {why}", path.display()));
    let bytes = read_small_file(&path, MAX_RECORD_BYTES).map_err(|error| unusable(error.reason))?;
    let Some(bytes) = bytes else {
        return Ok(None);
    };
    let manifest: PayloadManifest =
        serde_json::from_slice(&bytes).map_err(|error| unusable(error.to_string()))?;
    if !crate::model_library::volumes::placement::valid_payload_id(&manifest.payload_id) {
        return Err(unusable("it has no valid ID".into()));
    }
    let inside = |path: &Path| {
        path.components()
            .all(|step| matches!(step, std::path::Component::Normal(_)))
    };
    if let Some(file) = manifest.files.iter().find(|file| !inside(&file.relative)) {
        return Err(unusable(format!(
            "it names {}, which is not inside the folder",
            file.relative.display()
        )));
    }
    Ok(Some(manifest))
}

impl ModelLibrary {
    /// Why nothing about `model_id` can be changed now, when its volume is
    /// away, read-only, or holds records that must be settled first.
    pub(crate) fn volume_refusal(&self, model_id: &str) -> Result<Option<VolumeRefusal>> {
        match self.deletion_refusal(model_id)? {
            Some(refusal) => Ok(Some(refusal)),
            None => self.volumes.unfinished_move(model_id),
        }
    }

    /// Why `model_id` cannot even be deleted now.
    fn deletion_refusal(&self, model_id: &str) -> Result<Option<VolumeRefusal>> {
        if self
            .volumes
            .journals
            .list()?
            .iter()
            .any(|journal| journal.model_id == model_id && blocks_model(journal))
        {
            return Ok(Some(being_switched(model_id)));
        }
        if let Some(home) = self.index.home_of(model_id)? {
            return Ok(self.volumes.changeable_root(&home.volume_id).err());
        }
        // Moved by v0.9.0: only its weights are on the volume.
        let links = placed_links(&self.library_root.join(model_id));
        let Some((relative, target)) = links.first() else {
            return Ok(None);
        };
        let registry = self.volumes.registry();
        let registered = registry.load()?;
        let Some(volume) = self
            .volume_of_copy(target, relative, &registered)
            .and_then(|id| registered.iter().find(|volume| volume.volume_id == id))
        else {
            return Ok(None);
        };
        Ok(match registry.resolve(volume) {
            VolumeResolution::Online { .. } => None,
            VolumeResolution::Offline { reason, .. } => Some(VolumeRefusal::new(
                VolumeRefusalCode::VolumeOffline,
                format!("{} is not available: {reason}", volume.label),
            )),
        })
    }

    /// Refuse a change of `model_id` that its volume cannot take now. A
    /// volume that was just connected is read first.
    pub(crate) async fn require_changeable(&self, model_id: &str) -> Result<()> {
        let library = self.clone();
        let model_id = model_id.to_string();
        self.store_lifetime
            .spawn_blocking(move || library.require_changeable_sync(&model_id))
            .await
            .map_err(join_error("check a model's volume"))?
    }

    pub(crate) fn require_changeable_sync(&self, model_id: &str) -> Result<()> {
        self.require_none(model_id, Self::volume_refusal)
    }

    pub(super) fn require_deletable(&self, model_id: &str) -> Result<()> {
        self.require_none(model_id, Self::deletion_refusal)
    }

    fn require_none(
        &self,
        model_id: &str,
        refused: impl Fn(&Self, &str) -> Result<Option<VolumeRefusal>>,
    ) -> Result<()> {
        if let Some(home) = self.index.home_of(model_id)? {
            self.forget_outdated_reading(&home.volume_id)?;
        }
        let mut refusal = refused(self, model_id)?;
        if refusal
            .as_ref()
            .is_some_and(|refusal| refusal.code == VolumeRefusalCode::RecordsNotRead)
        {
            self.read_volumes(false)?;
            refusal = refused(self, model_id)?;
        }
        match refusal {
            None => Ok(()),
            Some(refusal) => Err(change_refusal(format!(
                "{model_id} cannot be changed now: {}",
                refusal.reason
            ))),
        }
    }

    /// [`Self::require_changeable`] for the model whose folder is
    /// `model_dir`.
    pub(crate) async fn require_changeable_dir(&self, model_dir: &Path) -> Result<()> {
        match self.get_model_id(model_dir) {
            Some(model_id) => self.require_changeable(&model_id).await,
            None => Ok(()),
        }
    }

    /// Whether the volume of the model in `model_dir` takes no change now.
    pub(crate) async fn its_volume_refuses(&self, model_dir: &Path) -> Result<bool> {
        let Some(model_id) = self.get_model_id(model_dir) else {
            return Ok(false);
        };
        let library = self.clone();
        self.store_lifetime
            .spawn_blocking(move || Ok(library.volume_refusal(&model_id)?.is_some()))
            .await
            .map_err(join_error("check a model's volume"))?
    }

    /// Set whether apps get a link to `model_id`. Refused, with the reason,
    /// while its volume cannot take a change.
    pub(crate) fn set_link_exclusion_sync(
        &self,
        model_id: &str,
        app_id: &str,
        excluded: bool,
    ) -> Result<()> {
        self.require_changeable_sync(model_id)?;
        self.index.set_link_exclusion(model_id, app_id, excluded)
    }

    pub(crate) async fn set_link_exclusion(
        &self,
        model_id: &str,
        app_id: &str,
        excluded: bool,
    ) -> Result<()> {
        let library = self.clone();
        let (model_id, app_id) = (model_id.to_string(), app_id.to_string());
        self.store_lifetime
            .spawn_blocking(move || library.set_link_exclusion_sync(&model_id, &app_id, excluded))
            .await
            .map_err(join_error("set a link exclusion"))?
    }

    /// Whether the model in `model_dir` must be left as it is until its
    /// volume can take a change. Work nobody asked for passes over it.
    pub(crate) async fn waits_for_its_volume(&self, model_dir: &Path) -> Result<bool> {
        let Some(model_id) = self.get_model_id(model_dir) else {
            return Ok(false);
        };
        let library = self.clone();
        self.store_lifetime
            .spawn_blocking(move || {
                let model_dir = library.library_root.join(&model_id);
                Ok(library.volume_refusal(&model_id)?.is_some()
                    // Nothing can be told from files that are not there now.
                    || placed_links(&model_dir)
                        .iter()
                        .any(|(link, _)| !model_dir.join(link).exists()))
            })
            .await
            .map_err(join_error("check a model's volume"))?
    }

    /// Why the files of `model_id` must not be used: one on its volume has
    /// another size than recorded.
    pub(crate) fn placed_files_problem(&self, model_id: &str) -> Option<String> {
        self.volumes.wait_for_links();
        let home = self.index.home_of(model_id).ok().flatten()?;
        let main = self.library_root.join(model_id);
        self.different_size(&main, home.payload_id.as_deref()?)
            .map(|(file, reason)| format!("{} {reason}", file.display()))
    }

    fn different_size(&self, folder: &Path, payload_id: &str) -> Option<(PathBuf, String)> {
        let manifest = self.volumes.journals.read_manifest(payload_id).ok()??;
        manifest.files.iter().find_map(|file| {
            let size = std::fs::metadata(folder.join(&file.relative)).ok()?.len();
            (size != file.size).then(|| {
                (
                    file.relative.clone(),
                    format!(
                        "has {size} bytes on its volume, and {} were recorded. The model is not \
                         used, and nothing was changed",
                        file.size
                    ),
                )
            })
        })
    }

    /// [`Self::look_after_volumes_unless_busy`], then what a volume held up: the details
    /// of an edit that stopped after its records were stored.
    pub(super) async fn look_after_volumes_now(&self, control: &Arc<CopyControl>) -> Result<bool> {
        // While the library is busy no thread waits here: one would keep the
        // library open after Pumas closed it.
        let waiting = loop {
            let library = self.clone();
            let control = Arc::clone(control);
            let looked = self
                .store_lifetime
                .spawn_blocking(move || library.look_after_volumes_unless_busy(&control))
                .await
                .map_err(join_error("look after the library volumes"))??;
            match looked {
                Some(waiting) => break waiting,
                None => tokio::time::sleep(SWITCH_RETRY).await,
            }
        };
        self.replay_pending_review_projections(true).await?;
        Ok(waiting)
    }

    /// Keep the models at home on other volumes the same on both sides, until
    /// the task is dropped: at the start, and whenever a drive came or left.
    pub(crate) async fn keep_volumes(self) {
        // Dropping this stops the work at its next step or block.
        struct CancelOnDrop(Arc<CopyControl>, Arc<VolumeService>);
        impl Drop for CancelOnDrop {
            fn drop(&mut self) {
                self.0.cancel.store(true, Ordering::Release);
                self.1.closing.cancel.store(true, Ordering::Release);
            }
        }
        let control = Arc::new(CopyControl {
            gentle: true,
            ..CopyControl::default()
        });
        let _cancel = CancelOnDrop(Arc::clone(&control), Arc::clone(&self.volumes));
        let look_after = async {
            loop {
                let looked = self.look_after_volumes_now(&control).await;
                let waiting = looked.unwrap_or_else(|error| {
                    // It is in the report, and tried again.
                    tracing::warn!(%error, "The library volumes could not be looked after");
                    true
                });
                self.volumes.looked.send_modify(|passes| *passes += 1);
                let changed = self.volumes.changed.notified();
                if waiting {
                    let _ = tokio::time::timeout(TRY_AGAIN, changed).await;
                } else {
                    changed.await;
                }
            }
        };
        let hash = async {
            let mut unread = HashSet::new();
            loop {
                let library = self.clone();
                let cancel = Arc::clone(&control);
                let mut passed_over = std::mem::take(&mut unread);
                let hashed = self
                    .store_lifetime
                    .spawn_blocking(move || {
                        let more = library.hash_next_file(&cancel, &mut passed_over);
                        Ok::<_, PumasError>((more?, passed_over))
                    })
                    .await
                    .map_err(join_error("hash the files on a library volume"))
                    .and_then(|hashed| hashed);
                match hashed {
                    Ok((true, passed_over)) => unread = passed_over,
                    Ok((false, _)) => self.volumes.unhashed.notified().await,
                    Err(error) => {
                        tracing::warn!(%error, "The hash of a model file could not be noted");
                        self.volumes.unhashed.notified().await;
                    }
                }
            }
        };
        tokio::join!(look_after, hash);
    }

    /// [`Self::look_after_volumes_unless_busy`], after waiting for the library.
    #[cfg(test)]
    pub(crate) fn look_after_volumes(&self, control: &CopyControl) -> Result<bool> {
        loop {
            if let Some(waiting) = self.look_after_volumes_unless_busy(control)? {
                return Ok(waiting);
            }
            std::thread::sleep(SWITCH_RETRY);
        }
    }

    /// One pass of [`Self::keep_volumes`]. `true` when something must wait
    /// and is worth another try later, `None` when a download or an import
    /// uses the library.
    pub(super) fn look_after_volumes_unless_busy(
        &self,
        control: &CopyControl,
    ) -> Result<Option<bool>> {
        if !self.recover_volume_moves_sync(false)? {
            return Ok(None);
        }
        // What could not be finished is tried again later.
        let unfinished = self
            .volumes
            .journals
            .list()?
            .iter()
            .any(|journal| self.volumes.recently_failed(&journal.move_id));
        self.read_volumes(false)?;
        let completing = self.complete_volumes(control)?;
        let added = self.take_in_added_weights(control)?;
        let read_again = lock(&self.volumes.readings)
            .values()
            .any(|reading| reading.again_at.is_some());
        Ok(Some(completing || added || unfinished || read_again))
    }

    /// Read every connected volume whose records were not read since it was
    /// connected, or, with `again`, every connected one.
    pub(crate) fn read_volumes(&self, again: bool) -> Result<()> {
        let _held = lock(&self.volumes.homes_lock);
        self.read_volumes_held(again)
    }

    pub(super) fn read_volumes_held(&self, again: bool) -> Result<()> {
        let registry = self.volumes.registry();
        for volume in registry.load()? {
            let VolumeResolution::Online { root } = registry.resolve(&volume) else {
                lock(&self.volumes.readings).remove(&volume.volume_id);
                continue;
            };
            self.forget_outdated_reading(&volume.volume_id)?;
            let known = self.volumes.reading(&volume.volume_id);
            let is_due = |at: Instant| Instant::now() >= at;
            if !again && known.is_some_and(|reading| !reading.again_at.is_some_and(is_due)) {
                continue;
            }
            self.read_volume_held(&volume, &root);
        }
        Ok(())
    }

    /// The last change of a volume that this library has seen, and the last
    /// one there. A change this library makes meanwhile is in both.
    fn last_changes(
        &self,
        volume_id: &str,
        there: &VolumeIndex,
    ) -> Result<(Option<String>, Option<String>)> {
        loop {
            let seen = self.index.last_seen_change(volume_id)?;
            let last = there.last_change()?;
            if last == seen || self.index.last_seen_change(volume_id)? == seen {
                return Ok((seen, last));
            }
        }
    }

    /// Drop what was read of a volume whose database another library changed,
    /// or replaced, since. This library's own changes keep it.
    fn forget_outdated_reading(&self, volume_id: &str) -> Result<()> {
        let registry = self.volumes.registry();
        let (Some(volume), Some(reading)) =
            (registry.find(volume_id)?, self.volumes.reading(volume_id))
        else {
            return Ok(());
        };
        let VolumeResolution::Online { root } = registry.resolve(&volume) else {
            return Ok(());
        };
        let library = volume_library(&root);
        let stamp = database_stamp(&library);
        if stamp == reading.database {
            return Ok(());
        }
        let agrees = VolumeIndex::open_to_read(&library)
            .and_then(|index| self.last_changes(volume_id, &index))
            .is_ok_and(|(seen, last)| last.is_some() && last == seen);
        let mut readings = lock(&self.volumes.readings);
        if agrees {
            if let Some(reading) = readings.get_mut(volume_id) {
                reading.database = stamp;
            }
        } else {
            readings.remove(volume_id);
        }
        Ok(())
    }

    /// Read one connected volume. The caller holds `homes_lock`.
    pub(super) fn read_volume_held(&self, volume: &RegisteredVolume, root: &Path) {
        // Edits are refused until this is done.
        lock(&self.volumes.readings).remove(&volume.volume_id);
        let mut reading = VolumeReading::default();
        if let Err(refusal) = self.take_volume(volume, root, &mut reading) {
            tracing::warn!(
                volume_id = volume.volume_id,
                reason = refusal.reason,
                "The records on a library volume are not used"
            );
            // A person settles which records stay. Anything else may pass.
            if refusal.code != VolumeRefusalCode::RecordsDiverged {
                let wait = match refusal.code {
                    VolumeRefusalCode::VolumeInUse => IN_USE_AGAIN,
                    _ => TRY_AGAIN,
                };
                reading.again_at = Some(Instant::now() + wait);
                self.volumes.changed.notify_one();
            }
            reading.refused = Some(refusal);
        }
        reading.database = database_stamp(&volume_library(root));
        lock(&self.volumes.readings).insert(volume.volume_id.clone(), reading);
    }

    fn take_volume(
        &self,
        volume: &RegisteredVolume,
        root: &Path,
        reading: &mut VolumeReading,
    ) -> Checked<()> {
        let issues = &mut reading.issues;
        let id = &volume.volume_id;
        let label = &volume.label;
        let broken = |error: PumasError| unreadable(label, error);
        let library = volume_library(root);
        // Until the volume is read, nobody opens it alone.
        let _lock = match self.volumes.share_drive(root, LOCK_PATIENCE) {
            Err(DriveLockError::Held) => {
                return refused(
                    VolumeRefusalCode::VolumeInUse,
                    format!("another Pumas has {label} open by itself"),
                )
            }
            Err(error) => return Err(unreadable(label, error)),
            Ok(held) => held,
        };
        let homes: Vec<ModelHome> = self
            .index
            .homes()
            .map_err(broken)?
            .into_iter()
            .filter(|home| &home.volume_id == id)
            .collect();
        let real_folder = std::fs::symlink_metadata(&library);
        match real_folder {
            Ok(metadata) if metadata.is_dir() => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && homes.is_empty() => {
                return Ok(());
            }
            Ok(_) => return Err(unreadable(label, "its library is not a folder")),
            Err(error) => return Err(unreadable(label, error)),
        }
        let on_disk = folders(&library).map_err(|error| unreadable(label, error))?;
        if !VolumeIndex::exists(&library) {
            if homes.is_empty() && on_disk.is_empty() {
                return Ok(());
            }
            return Err(unreadable(
                label,
                format!("{INDEX_FILENAME} is not in its library"),
            ));
        }
        VolumeIndex::undo_unfinished_change(&library).map_err(broken)?;
        if self.index.last_seen_change(id).map_err(broken)?.is_none() {
            found_index::require_own_schema(&library.join(INDEX_FILENAME))
                .map_err(|error| unreadable(label, error.reason))?;
        }
        let there = VolumeIndex::open_to_read(&library).map_err(broken)?;
        let (seen, last) = self.last_changes(id, &there).map_err(broken)?;
        if last.is_none() {
            return Err(unreadable(
                label,
                "it does not say what its last change was",
            ));
        }
        let listed: BTreeSet<String> = there.model_ids().map_err(broken)?.into_iter().collect();
        if let Some(seen) = &seen {
            if !there.knows_change(seen).map_err(broken)? {
                issues.push(LibraryVolumeIssue {
                    code: LibraryVolumeIssueCode::RecordsDiverged,
                    volume_id: Some(id.clone()),
                    model_id: None,
                    path: Some(library.display().to_string()),
                    bytes: None,
                    reason: format!(
                        "{label} holds other details of its models than this library knows, as \
                         after restoring an older copy of the drive. Choose which to keep"
                    ),
                });
                return refused(
                    VolumeRefusalCode::RecordsDiverged,
                    format!(
                        "{label} holds other details of its models than this library knows, as \
                         after restoring an older copy of the drive. Nothing on it is changed \
                         until you choose which to keep"
                    ),
                );
            }
        }
        drop(there);

        let journals = self.volumes.journals.list().map_err(broken)?;
        // What someone else changed about a model in the middle of a move is
        // told from a copy of this library's records only by the change it
        // came with. It stays unread until the move is over.
        let half_moved = journals.iter().find(|journal| {
            &journal.volume_id == id
                && blocks_model(journal)
                && home_dir(root, &journal.model_id).is_dir()
        });
        if let Some(journal) = half_moved.filter(|_| seen.is_some() && seen != last) {
            return refused(
                VolumeRefusalCode::MoveInProgress,
                format!(
                    "{label} was changed elsewhere while a move of {} was not finished. Pumas \
                     finishes the move first",
                    journal.model_id
                ),
            );
        }
        let mut found = Vec::new();
        let mut still_there = HashSet::new();
        for model_id in listed
            .iter()
            .chain(on_disk.iter().filter(|id| !listed.contains(*id)))
        {
            if journals
                .iter()
                .any(|journal| on_its_way(journal) && &journal.model_id == model_id)
            {
                continue;
            }
            if let Err(why) = plain_path(model_id) {
                issues.push(self.model_issue(
                    LibraryVolumeIssueCode::UnlistedModel,
                    id,
                    model_id,
                    None,
                    format!("a model on {label} has a name that is not a plain path: {why}"),
                ));
                continue;
            }
            match self.belongs_here(volume, root, model_id, listed.contains(model_id)) {
                Ok(Belongs::Home) => found.push(ModelHome {
                    model_id: model_id.clone(),
                    volume_id: id.clone(),
                    payload_id: self.payload_of_home(volume, root, model_id),
                }),
                Ok(Belongs::No(None)) => {}
                Ok(Belongs::No(Some(issue))) => issues.push(issue),
                Err(error) => {
                    reading.again_at = Some(Instant::now() + TRY_AGAIN);
                    // Its files can be there under the ID it had before.
                    if home_of_links(&self.library_root.join(model_id), root)
                        .is_some_and(|old| home_dir(root, &old).is_dir())
                    {
                        still_there.insert(model_id.clone());
                    }
                    issues.push(self.model_issue(
                        LibraryVolumeIssueCode::UnlistedModel,
                        id,
                        model_id,
                        None,
                        format!("{model_id} on {label} could not be used: {error}"),
                    ));
                }
            }
        }
        if !found.is_empty() || seen.is_some() || !homes.is_empty() {
            self.prepare_index_for_homes().map_err(|error| {
                VolumeRefusal::new(
                    VolumeRefusalCode::NotWritable,
                    format!("the library's own database could not be prepared: {error}"),
                )
            })?;
        }
        if self.index.has_homes_schema().map_err(broken)? {
            self.index
                .take_home_records(id, &library, &found, |record, stored| {
                    self.write_details(record, stored).map_err(|error| {
                        PumasError::Other(format!(
                            "the details of {} could not be written: {error}",
                            record.id
                        ))
                    })
                })
                .map_err(broken)?;
        }
        for home in &found {
            match self.settle_home(home, root, Use::Written, true, Some(&mut *issues)) {
                Ok(settling) => {
                    let main = self.library_root.join(&home.model_id);
                    if settling.to_compare
                        || settling
                            .added
                            .iter()
                            .any(|file| homes::may_still_be_written(&main.join(file)))
                    {
                        reading.again_at = Some(Instant::now() + TRY_AGAIN);
                    }
                }
                Err(error) => {
                    reading.again_at = Some(Instant::now() + TRY_AGAIN);
                    issues.push(self.model_issue(
                        LibraryVolumeIssueCode::NotOnVolume,
                        id,
                        &home.model_id,
                        None,
                        format!(
                            "the files of {} in the library and on {label} could not be made the \
                             same: {error}",
                            home.model_id
                        ),
                    ));
                }
            }
        }
        // Models this library knew there and that are not there any more.
        for home in homes {
            if !found.iter().any(|other| other.model_id == home.model_id)
                && !still_there.contains(&home.model_id)
                && !home_dir(root, &home.model_id).is_dir()
                && !journals
                    .iter()
                    .any(|journal| on_its_way(journal) && journal.model_id == home.model_id)
            {
                let reason = format!(
                    "{} is no longer on {label}. Its details are kept here until you delete the \
                     model",
                    home.model_id
                );
                issues.push(self.model_issue(
                    LibraryVolumeIssueCode::ModelGone,
                    id,
                    &home.model_id,
                    None,
                    reason,
                ));
            }
        }
        Ok(())
    }

    fn model_issue(
        &self,
        code: LibraryVolumeIssueCode,
        volume_id: &str,
        model_id: &str,
        path: Option<&Path>,
        reason: String,
    ) -> LibraryVolumeIssue {
        LibraryVolumeIssue {
            code,
            volume_id: Some(volume_id.to_string()),
            model_id: Some(model_id.to_string()),
            path: path.map(|path| path.display().to_string()),
            bytes: None,
            reason,
        }
    }

    /// Whether the folder of `model_id` on the volume is the home of this
    /// library's model of that name. A model that is new here is added.
    fn belongs_here(
        &self,
        volume: &RegisteredVolume,
        root: &Path,
        model_id: &str,
        listed: bool,
    ) -> Result<Belongs> {
        let folder = home_dir(root, model_id);
        if let Err(error) = homes::require_real_folders(&volume_library(root), Path::new(model_id))
        {
            return Ok(Belongs::No(Some(self.model_issue(
                LibraryVolumeIssueCode::UnlistedModel,
                &volume.volume_id,
                model_id,
                Some(&folder),
                format!("{model_id} on {} is not used: {error}", volume.label),
            ))));
        }
        let there = std::fs::symlink_metadata(&folder).is_ok_and(|metadata| metadata.is_dir());
        let main = self.library_root.join(model_id);
        let home = self.index.home_of(model_id)?;
        let homed_here = home
            .as_ref()
            .is_some_and(|home| home.volume_id == volume.volume_id);
        let under_old_id = || {
            home_of_links(&main, root)
                .is_some_and(|old| old != model_id && home_dir(root, &old).is_dir())
        };
        if !there && homed_here && listed && under_old_id() {
            // Another ID was given to the model and its folder has yet to
            // follow.
            self.follow_renamed_home(model_id, root)?;
            if folder.is_dir() {
                return Ok(Belongs::Home);
            }
        }
        if !there {
            return Ok(Belongs::No(None));
        }
        let known = self.index.get(model_id)?.is_some();
        let linked = homed_here || home_of_links(&main, root).as_deref() == Some(model_id);
        if !listed {
            if known && linked {
                // Deleting or moving it was interrupted, and the model is
                // still in use here.
                self.prepare_index_for_homes()?;
                self.index
                    .copy_records_to(model_id, &volume.volume_id, &volume_library(root))?;
                return Ok(Belongs::Home);
            }
            return Ok(Belongs::No(Some(LibraryVolumeIssue {
                bytes: Some(tree_bytes(&folder)),
                ..self.model_issue(
                    LibraryVolumeIssueCode::UnlistedModel,
                    &volume.volume_id,
                    model_id,
                    Some(&folder),
                    format!(
                        "{} holds a folder of {model_id} that its database does not list. Pumas \
                         keeps it and does not use it",
                        volume.label
                    ),
                )
            })));
        }
        if linked && (known || home.is_some()) {
            return Ok(Belongs::Home);
        }
        if known || home.is_some() {
            return Ok(Belongs::No(Some(LibraryVolumeIssue {
                bytes: Some(tree_bytes(&folder)),
                ..self.model_issue(
                    LibraryVolumeIssueCode::ModelOnTwoVolumes,
                    &volume.volume_id,
                    model_id,
                    Some(&folder),
                    self.second_copy_reason(volume, model_id, root, home.as_ref()),
                )
            })));
        }
        if !linked {
            if std::fs::symlink_metadata(&main).is_ok() {
                return Ok(Belongs::No(Some(self.model_issue(
                    LibraryVolumeIssueCode::ModelOnTwoVolumes,
                    &volume.volume_id,
                    model_id,
                    Some(&folder),
                    format!(
                        "{model_id} on {} is not used: the library already has a folder of that \
                         name, which is not a model it lists",
                        volume.label
                    ),
                ))));
            }
            self.add_folder(model_id, &folder)?;
        }
        Ok(Belongs::Home)
    }

    /// Compare the second copy of a model with the one in use, by the hashes
    /// both sides recorded.
    fn second_copy_reason(
        &self,
        volume: &RegisteredVolume,
        model_id: &str,
        root: &Path,
        home: Option<&ModelHome>,
    ) -> String {
        let label = &volume.label;
        let used = match home {
            Some(home) => self
                .volumes
                .registry()
                .find(&home.volume_id)
                .ok()
                .flatten()
                .map_or_else(|| home.volume_id.clone(), |volume| volume.label),
            None => PRIMARY_VOLUME_LABEL.to_string(),
        };
        let theirs = VolumeIndex::open_to_read(&volume_library(root))
            .and_then(|index| index.records(model_id))
            .ok()
            .and_then(|records| records.row().map(|row| row.hashes.clone()));
        let ours = self
            .index
            .get(model_id)
            .ok()
            .flatten()
            .map(|record| record.hashes);
        let same = theirs
            .zip(ours)
            .and_then(|(theirs, ours)| crate::index::same_files(&theirs, &ours))
            == Some(true);
        if same {
            format!(
                "{model_id} is on {used} and on {label} with the same files. The one on {used} \
                 is used; the one on {label} only takes space"
            )
        } else {
            format!(
                "{model_id} is on {used} and on {label} with other files, or without hashes to \
                 compare them. The one on {used} is used, and the one on {label} is left alone"
            )
        }
    }

    /// The ID of the record in the home of `model_id`. A home without one gets
    /// a new record: what is known of its files, and whether a folder is the
    /// one this library means, depend on it.
    fn payload_of_home(
        &self,
        volume: &RegisteredVolume,
        root: &Path,
        model_id: &str,
    ) -> Option<String> {
        let folder = home_dir(root, model_id);
        if let Some(payload_id) = self.payload_record(&folder) {
            return Some(payload_id);
        }
        let known = self
            .index
            .home_of(model_id)
            .ok()
            .flatten()
            .filter(|home| home.volume_id == volume.volume_id)
            .and_then(|home| home.payload_id);
        if self.volumes.facts(root).read_only {
            return known;
        }
        let payload_id = uuid::Uuid::new_v4().to_string();
        let main = self.library_root.join(model_id);
        let mut manifest = PayloadManifest::new(&new_journal(
            JournalKind::ToVolume,
            model_id,
            &main,
            &volume.volume_id,
            root,
            &payload_id,
            0,
        ));
        let journals = &self.volumes.journals;
        let mut settled = Settled::default();
        if let Some(known) = &known {
            settled = Settled::read(&self.library_root, known);
            if let Ok(Some(before)) = journals.read_manifest(known) {
                manifest.files = before.files;
            }
        }
        let made = settled
            .write(&self.library_root, &payload_id)
            .and_then(|()| journals.write_manifest(&manifest))
            .and_then(|()| write_json(&folder, PAYLOAD_RECORD, &serde_json::to_value(&manifest)?));
        match made {
            Ok(()) => Some(payload_id),
            Err(error) => {
                tracing::warn!(model_id, %error, "The folder of a model on its volume has no record and did not get one");
                known
            }
        }
    }

    /// The ID of the record in a model folder on a volume.
    pub(super) fn payload_record(&self, folder: &Path) -> Option<String> {
        read_payload_record(folder)
            .ok()
            .flatten()
            .map(|manifest| manifest.payload_id)
    }

    /// Make the main drive's folder of a model that is new on a volume. It
    /// appears whole, under its name, or not at all.
    pub(super) fn add_folder(&self, model_id: &str, home: &Path) -> Result<()> {
        let staging = self
            .volumes
            .journals
            .primary_staging(&uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&staging)
            .map_err(|error| PumasError::io_with_path(error, &staging))?;
        let main = self.library_root.join(model_id);
        let made = ModelFiles::read(home)
            .map_err(|error| PumasError::io_with_path(error, home))
            .and_then(|files| {
                // All of them, before the first is copied for nothing.
                let small = files
                    .regular
                    .iter()
                    .filter(|(_, weight)| !**weight)
                    .filter_map(|(file, _)| std::fs::symlink_metadata(home.join(file)).ok())
                    .fold(0, |sum: u64, file| sum.saturating_add(file.len()));
                homes::require_space(small, home, &self.library_root)?;
                for (relative, weight) in &files.regular {
                    if *weight {
                        let link = staging.join(relative);
                        if let Some(parent) = link.parent() {
                            std::fs::create_dir_all(parent)
                                .map_err(|error| PumasError::io_with_path(error, parent))?;
                        }
                        replace_with_symlink(&link, &home.join(relative), "home")?;
                    } else {
                        copy_file(home, &staging, relative, InPlaceOf::Nothing)?;
                    }
                }
                sync_tree(&staging)?;
                if let Some(parent) = main.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|error| PumasError::io_with_path(error, parent))?;
                }
                self.notify_owned_model_write(&main);
                homes::rename_folder(&staging, &main)
            });
        if made.is_err() {
            let _ = std::fs::remove_dir_all(&staging);
        }
        made
    }

    /// Write `metadata.json` of a model in the main drive's folder from the
    /// row its home gave, which decides.
    pub(super) fn write_details(&self, record: &ModelRecord, stored: Option<String>) -> Result<()> {
        let folder = self.library_root.join(&record.id);
        if !folder.is_dir() {
            return Ok(());
        }
        let metadata = projection::record_to_metadata(record, stored.as_deref())?;
        self.notify_owned_model_write(&folder);
        write_json(&folder, METADATA, &serde_json::to_value(metadata)?)
    }

    /// Make the main drive's folder and the home of `home` hold the same.
    /// Weights that only the main drive has are told and left there. The
    /// caller holds `homes_lock`.
    pub(super) fn settle_home(
        &self,
        home: &ModelHome,
        root: &Path,
        keep: Use,
        compare_weights: bool,
        mut issues: Option<&mut Vec<LibraryVolumeIssue>>,
    ) -> Result<Settling> {
        let model_id = &home.model_id;
        homes::require_real_folders(&volume_library(root), Path::new(model_id))?;
        {
            // This points links to `root`. When they were seen to lead to
            // another place, that is not true any more.
            let mut followed = lock(&self.volumes.followed);
            if followed
                .get(&home.volume_id)
                .is_some_and(|seen| !same_path(seen, root))
            {
                followed.remove(&home.volume_id);
            }
        }
        self.follow_renamed_home(model_id, root)?;
        let folder = home_dir(root, model_id);
        let main = self.library_root.join(model_id);
        if !main.is_dir() {
            self.add_folder(model_id, &folder)?;
            if let Some(record) = self.index.get(model_id)? {
                self.write_details(&record, self.index.get_effective_metadata_json(&record.id)?)?;
            }
        }
        let read_only = self.volumes.facts(root).read_only;
        let payload = home.payload_id.as_deref();
        if let Some(payload) = payload {
            self.keep_manifest(payload, home, &folder)?;
        }
        if read_only {
            // Nothing there can be written, and what is here stays as it is.
            let nothing = Settling::default();
            self.report_differences(home, &folder, &nothing, issues);
            return Ok(nothing);
        }
        self.notify_owned_model_write(&main);
        let mut settled = payload
            .map(|payload| Settled::read(&self.library_root, payload))
            .unwrap_or_default();
        let before = settled.clone();
        let aside = homes::replaced_dir(&self.library_root, model_id);
        let result = settle(
            &main,
            &folder,
            &mut settled,
            keep,
            compare_weights,
            &aside,
            &self.volumes.closing,
        )?;
        self.volumes.stop("edit: files compared")?;
        let unrecorded = match payload {
            Some(payload) => self.unrecorded_weights(payload, &result.equal)?,
            None => Vec::new(),
        };
        if result.home_written || !unrecorded.is_empty() {
            // An older copy of the drive, put back later, is told by this.
            self.index
                .note_volume_change(&home.volume_id, &volume_library(root))?;
        }
        if let Some(payload) = payload.filter(|_| !unrecorded.is_empty()) {
            self.record_new_weights(payload, &folder, &unrecorded)?;
        }
        for weight in &result.equal {
            let relative = &weight.file.relative;
            homes::link_unchanged(
                &main.join(relative),
                &folder.join(relative),
                weight.before.as_ref(),
                weight.at_home.as_ref(),
            )?;
        }
        if let Some(payload) = payload.filter(|_| settled != before) {
            settled.write(&self.library_root, payload)?;
        }
        self.volumes.stop("edit: files settled")?;
        self.write_home_details(model_id, &main, &folder)?;
        self.volumes.stop("edit: details written")?;
        if let Err(error) = self.carry_receipt(&main, model_id, root) {
            tracing::warn!(model_id, %error, "The receipt of an imported model on its volume was not written");
        }
        self.report_differences(home, &folder, &result, issues.take());
        Ok(result)
    }

    /// The home's `metadata.json` says what the main drive's does, with the
    /// paths of its own folder relative to its library.
    pub(super) fn write_home_details(
        &self,
        model_id: &str,
        main: &Path,
        folder: &Path,
    ) -> Result<()> {
        let Some(mut details) = crate::metadata::atomic_read_json::<Value>(&main.join(METADATA))?
        else {
            return Ok(());
        };
        portable_metadata(model_id, &mut details);
        write_json(folder, METADATA, &details)
    }

    /// Give each side of an imported model the receipt of its own folder.
    pub(super) fn carry_receipt(&self, main: &Path, model_id: &str, root: &Path) -> Result<()> {
        use crate::model_library::importer::publication::{
            carry_confirmed_receipt, receipt_path_claimed,
        };
        let folder = home_dir(root, model_id);
        if !receipt_path_claimed(main) && !receipt_path_claimed(&folder) {
            return Ok(());
        }
        let here = crate::model_library::DownloadDestinationRoot::open_import_read_only(
            &self.library_root,
        )?
        .resolve(main)?;
        let there = crate::model_library::DownloadDestinationRoot::open(&volume_library(root))?
            .resolve(&folder)?;
        if receipt_path_claimed(main) {
            carry_confirmed_receipt(&here, &there)
        } else {
            carry_confirmed_receipt(&there, &here)
        }
    }

    /// Keep the record of the home's files on the main drive too, where it is
    /// readable while the volume is away.
    fn keep_manifest(&self, payload_id: &str, home: &ModelHome, folder: &Path) -> Result<()> {
        if self
            .volumes
            .journals
            .read_manifest(payload_id)
            .ok()
            .flatten()
            .is_some_and(|manifest| manifest.volume_id == home.volume_id)
        {
            return Ok(());
        }
        match read_payload_record(folder)? {
            Some(mut manifest) => {
                manifest.volume_id.clone_from(&home.volume_id);
                manifest.model_id.clone_from(&home.model_id);
                self.volumes.journals.write_manifest(&manifest)
            }
            None => Ok(()),
        }
    }

    /// Copy the weights that were added to the main drive's folder of a model
    /// to its home, and put a link in the place of each. Other work on homes
    /// goes on meanwhile: only the switch holds `homes_lock`. `true` when one
    /// must wait.
    pub(super) fn take_in_added_weights(&self, control: &CopyControl) -> Result<bool> {
        let mut waits = false;
        for home in self.index.homes()? {
            let Some(payload) = home.payload_id.as_deref() else {
                continue;
            };
            if let Ok(root) = self.volumes.changeable_root(&home.volume_id) {
                // What an attempt left that was stopped.
                let _ = remove_dir_if_present(&added_staging(&root, payload));
            }
            let Ok(files) = ModelFiles::read(&self.library_root.join(&home.model_id)) else {
                continue;
            };
            if files.unfinished {
                continue;
            }
            for (relative, _) in files.regular.iter().filter(|(_, weight)| **weight) {
                if control.cancelled() {
                    return Ok(waits);
                }
                match self.take_in_weight(&home, payload, relative, control) {
                    Ok(done) => waits |= !done,
                    Err(error) => {
                        waits = true;
                        tracing::warn!(model_id = home.model_id, file = %relative.display(), %error, "A model file was not copied to its volume");
                        let reason = format!(
                            "{} of {} is only in the library: it could not be copied to the \
                             volume of the model ({error}). Pumas tries again",
                            relative.display(),
                            home.model_id
                        );
                        self.report_added(&home, relative, Some(reason));
                    }
                }
            }
        }
        Ok(waits)
    }

    /// Say in the report why an added weight is not on its volume, or no
    /// longer.
    fn report_added(&self, home: &ModelHome, relative: &Path, reason: Option<String>) {
        let file = self.library_root.join(&home.model_id).join(relative);
        let issue = reason.map(|reason| {
            self.model_issue(
                LibraryVolumeIssueCode::NotOnVolume,
                &home.volume_id,
                &home.model_id,
                Some(&file),
                reason,
            )
        });
        if let Some(reading) = lock(&self.volumes.readings).get_mut(&home.volume_id) {
            let path = file.display().to_string();
            reading.issues.retain(|known| {
                known.code != LibraryVolumeIssueCode::NotOnVolume
                    || known.path.as_deref() != Some(path.as_str())
            });
            reading.issues.extend(issue);
        }
    }

    /// `false` when it must wait.
    fn take_in_weight(
        &self,
        home: &ModelHome,
        payload: &str,
        relative: &Path,
        control: &CopyControl,
    ) -> Result<bool> {
        let model_id = &home.model_id;
        let source = self.library_root.join(model_id).join(relative);
        // The home, when this weight can go there now. A reading compares one
        // that is there already.
        let place = || -> Result<Option<(PathBuf, PathBuf)>> {
            self.forget_outdated_reading(&home.volume_id)?;
            let Ok(root) = self.volumes.changeable_root(&home.volume_id) else {
                return Ok(None);
            };
            let folder = home_dir(&root, model_id);
            let busy = self.volumes.running_move(model_id).is_some()
                || self
                    .volumes
                    .journals
                    .list()?
                    .iter()
                    .any(|journal| &journal.model_id == model_id && on_its_way(journal));
            homes::require_real_folders(
                &volume_library(&root),
                &Path::new(model_id).join(relative.parent().unwrap_or(Path::new(""))),
            )?;
            let free = !busy
                && self.index.home_of(model_id)?.as_ref() == Some(home)
                && folder.is_dir()
                && !homes::exists(&folder.join(relative));
            Ok(free.then_some((root, folder)))
        };
        let (root, before) = {
            let _held = lock(&self.volumes.homes_lock);
            let Some((root, _)) = place()? else {
                return Ok(true);
            };
            if homes::may_still_be_written(&source) {
                return Ok(false);
            }
            (root, homes::seen(&source))
        };
        let size = std::fs::metadata(&source)
            .map_err(|error| PumasError::io_with_path(error, &source))?
            .len();
        if fs2::available_space(&root).is_ok_and(|free| free < size + DATABASE_BYTES) {
            return Err(PumasError::Other("the volume has no room for it".into()));
        }
        let staging = added_staging(&root, payload);
        let parent = staging.parent().unwrap_or(&root);
        create_dir_once(parent)?;
        remove_dir_if_present(&staging)?;
        create_dir_once(&staging)?;
        let copy = staging.join("weight");
        let copied = copy_verified(&source, &copy, &staging, None, control)
            .map_err(homes::copy_problem)
            .and_then(|mut copied| {
                self.volumes.stop("add: weight copied")?;
                let _held = lock(&self.volumes.homes_lock);
                let Some((_, folder)) = place()?.filter(|(now, _)| now == &root) else {
                    return Ok(false);
                };
                if before.is_none() || homes::seen(&source) != before {
                    return Ok(false);
                }
                let made = homes::stamp(&copy)?;
                homes::take_name(&copy, &folder, relative)?;
                let at_home = homes::look(&folder.join(relative)).filter(|now| now.0 == made);
                self.volumes.stop("add: weight at home")?;
                copied.relative = relative.to_path_buf();
                self.index
                    .note_volume_change(&home.volume_id, &volume_library(&root))?;
                self.record_new_weights(payload, &folder, &[copied])?;
                self.volumes.stop("add: weight recorded")?;
                // Saving the records can take long enough for another version.
                let linked = homes::link_unchanged(
                    &source,
                    &folder.join(relative),
                    before.as_ref(),
                    at_home.as_ref(),
                )?;
                self.volumes.stop("add: link made")?;
                Ok(linked)
            });
        let _ = std::fs::remove_dir_all(&staging);
        let at_home = homes::exists(&home_dir(&root, model_id).join(relative));
        if at_home && !matches!(copied, Ok(true)) {
            // Both sides have it now, and reading the volume compares them.
            let wait = if copied.is_ok() {
                Duration::ZERO
            } else {
                TRY_AGAIN
            };
            if let Some(reading) = lock(&self.volumes.readings).get_mut(&home.volume_id) {
                reading.again_at = Some(Instant::now() + wait);
            }
        }
        if matches!(copied, Ok(true)) {
            self.report_added(home, relative, None);
        }
        copied
    }

    /// The ones that are not in the record of the home's files: the work that
    /// brought them there was stopped, or a person did.
    fn unrecorded_weights(
        &self,
        payload_id: &str,
        equal: &[homes::EqualWeight],
    ) -> Result<Vec<crate::model_library::volumes::journal::ManifestFile>> {
        if equal.is_empty() {
            return Ok(Vec::new());
        }
        let manifest = self.volumes.journals.read_manifest(payload_id)?;
        Ok(equal
            .iter()
            .map(|weight| &weight.file)
            .filter(|file| {
                manifest
                    .as_ref()
                    .and_then(|manifest| manifest.file(&file.relative))
                    .is_none_or(|known| known.sha256 != file.sha256)
            })
            .cloned()
            .collect())
    }

    pub(super) fn record_new_weights(
        &self,
        payload_id: &str,
        folder: &Path,
        files: &[crate::model_library::volumes::journal::ManifestFile],
    ) -> Result<()> {
        let Some(mut manifest) = self.volumes.journals.read_manifest(payload_id)? else {
            return Ok(());
        };
        for file in files {
            manifest
                .files
                .retain(|known| known.relative != file.relative);
            manifest.files.push(file.clone());
        }
        write_json(folder, PAYLOAD_RECORD, &serde_json::to_value(&manifest)?)?;
        self.volumes.journals.write_manifest(&manifest)
    }

    fn report_differences(
        &self,
        home: &ModelHome,
        folder: &Path,
        settling: &Settling,
        issues: Option<&mut Vec<LibraryVolumeIssue>>,
    ) {
        let Some(issues) = issues else {
            return;
        };
        let model_id = &home.model_id;
        let volume_id = &home.volume_id;
        if let Some(payload) = home.payload_id.as_deref() {
            if let Some((file, reason)) = self.different_size(folder, payload) {
                issues.push(self.model_issue(
                    LibraryVolumeIssueCode::FilesDiffer,
                    volume_id,
                    model_id,
                    Some(&folder.join(&file)),
                    format!("{} of {model_id} {reason}", file.display()),
                ));
            }
        }
        let other_content = home
            .payload_id
            .as_deref()
            .map(|payload| Settled::read(&self.library_root, payload).other_content)
            .unwrap_or_default();
        for file in &other_content {
            issues.push(self.model_issue(
                LibraryVolumeIssueCode::ContentDiffers,
                volume_id,
                model_id,
                Some(&folder.join(file)),
                format!(
                    "the content of {} of {model_id} is not the one recorded when it was moved \
                     to its volume. Nothing was changed; download the model again if it does \
                     not work",
                    file.display()
                ),
            ));
        }
        for file in &settling.conflicting {
            issues.push(self.model_issue(
                LibraryVolumeIssueCode::FilesDiffer,
                volume_id,
                model_id,
                Some(&folder.join(file)),
                format!(
                    "{} of {model_id} in the library differs from the one on its volume. Both \
                     are kept",
                    file.display()
                ),
            ));
        }
        let main = self.library_root.join(model_id);
        let still_written = |file: &&PathBuf| homes::may_still_be_written(&main.join(file));
        for file in settling.added.iter().filter(still_written) {
            issues.push(self.model_issue(
                LibraryVolumeIssueCode::NotOnVolume,
                volume_id,
                model_id,
                Some(&self.library_root.join(model_id).join(file)),
                format!(
                    "{} of {model_id} was written minutes ago, and a program may still be at it. \
                     Pumas copies it to the volume of the model later",
                    file.display()
                ),
            ));
        }
        for (file, reason) in &settling.blocked {
            issues.push(self.model_issue(
                LibraryVolumeIssueCode::NotOnVolume,
                volume_id,
                model_id,
                Some(&main.join(file)),
                format!("{model_id} takes its space twice, also in the library: {reason}"),
            ));
        }
        let aside = homes::replaced_dir(&self.library_root, model_id);
        let kept = WalkDir::new(&aside)
            .into_iter()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_type().is_file())
            .count();
        if kept > 0 {
            issues.push(self.model_issue(
                LibraryVolumeIssueCode::FilesDiffer,
                volume_id,
                model_id,
                Some(&aside),
                format!(
                    "{kept} file(s) of {model_id} had other versions in the library and on its \
                     volume. One is used, and the other was kept in {}. Delete that folder when \
                     you do not need it",
                    aside.display()
                ),
            ));
        }
        let elsewhere = self.files_elsewhere(model_id);
        if !elsewhere.is_empty() {
            let shown: Vec<String> = elsewhere
                .iter()
                .take(5)
                .map(|file| file.display().to_string())
                .collect();
            issues.push(self.model_issue(
                LibraryVolumeIssueCode::NotOnVolume,
                volume_id,
                model_id,
                None,
                format!(
                    "{} file(s) of {model_id} are links to files elsewhere ({}), so its volume \
                     used alone lacks them",
                    elsewhere.len(),
                    shown.join(", ")
                ),
            ));
        }
    }

    /// Files of a model that are links Pumas did not make, or links into the
    /// folder of another model.
    pub(super) fn files_elsewhere(&self, model_id: &str) -> Vec<PathBuf> {
        let Ok(files) = ModelFiles::read(&self.library_root.join(model_id)) else {
            return Vec::new();
        };
        let mut elsewhere = files.foreign;
        elsewhere.extend(files.placed.into_iter().filter_map(|(relative, target)| {
            matches!(target.copy(&relative), PlacedCopy::Home(id) if id != model_id)
                .then_some(relative)
        }));
        elsewhere
    }

    /// The home's folder keeps the name of the model. After the model got
    /// another ID, rename the folder and point the links there. The state on
    /// both drives says what is left to do, so this can be stopped anywhere.
    fn follow_renamed_home(&self, model_id: &str, root: &Path) -> Result<()> {
        let folder = home_dir(root, model_id);
        if !folder.is_dir() {
            let main = self.library_root.join(model_id);
            let Some(old_id) = home_of_links(&main, root).filter(|old| old != model_id) else {
                return Err(PumasError::Other(format!(
                    "the folder of {model_id} is not on its volume"
                )));
            };
            let library = volume_library(root);
            let old = home_dir(root, &old_id);
            let taken = self.index.home_of(&old_id)?.is_some()
                || VolumeIndex::open_to_read(&library)?
                    .records(&old_id)?
                    .present();
            if taken || !old.is_dir() {
                return Err(PumasError::Other(format!(
                    "the folder of {model_id} is not on its volume"
                )));
            }
            homes::make_parents(root, model_id)?;
            homes::rename_folder(&old, &folder)?;
            homes::remove_empty_parents(root, &old_id);
        }
        Ok(())
    }

    /// A model of the main drive was written: its home follows, when the
    /// volume can be written. Otherwise that waits for the next reading.
    pub(crate) async fn keep_home_up_to_date(&self, model_dir: &Path) -> Result<()> {
        let Some(model_id) = self.get_model_id(model_dir) else {
            return Ok(());
        };
        if self.index.home_of(&model_id)?.is_none() {
            return Ok(());
        }
        let library = self.clone();
        self.store_lifetime
            .spawn_blocking(move || {
                let _held = lock(&library.volumes.homes_lock);
                let Some(home) = library.index.home_of(&model_id)? else {
                    return Ok(());
                };
                // Another drive, or an older copy of it, may be there now.
                library.forget_outdated_reading(&home.volume_id)?;
                let Ok(root) = library.volumes.changeable_root(&home.volume_id) else {
                    return Ok(());
                };
                let settling = library.settle_home(&home, &root, Use::Written, false, None)?;
                if settling.to_compare {
                    if let Some(reading) = lock(&library.volumes.readings).get_mut(&home.volume_id)
                    {
                        reading.again_at = Some(Instant::now());
                    }
                }
                if settling.to_compare || !settling.added.is_empty() {
                    library.volumes.changed.notify_one();
                }
                Ok(())
            })
            .await
            .map_err(join_error("copy a model's files to its volume"))?
    }

    /// Before the first model gets a home on another volume: keep a copy of
    /// the database as older releases can open it, then raise the database,
    /// so that they refuse it instead of changing it.
    pub(super) fn prepare_index_for_homes(&self) -> Result<()> {
        if self.index.has_homes_schema()? {
            return Ok(());
        }
        let state = self.library_root.join(LIBRARY_STATE_DIR);
        std::fs::create_dir_all(&state).map_err(|error| PumasError::io_with_path(error, &state))?;
        let temporary = state.join(format!(".{INDEX_BACKUP}.tmp"));
        for suffix in ["", "-journal", "-wal", "-shm"] {
            let mut name = temporary.clone().into_os_string();
            name.push(suffix);
            remove_file_if_present(Path::new(&name))?;
        }
        let kept = self
            .index
            .back_up_to(&temporary)
            .and_then(|()| {
                volume_index_problem(&temporary)?.map_or(Ok(()), |problem| {
                    Err(PumasError::Other(format!(
                        "the copy of the library's database is damaged ({problem})"
                    )))
                })
            })
            .and_then(|()| {
                // Windows syncs only through a handle that can write.
                std::fs::OpenOptions::new()
                    .write(true)
                    .open(&temporary)
                    .and_then(|file| file.sync_all())
                    .map_err(|error| PumasError::io_with_path(error, &temporary))?;
                // One that is there may be the only copy of what a damaged
                // database held.
                let mut name = INDEX_BACKUP.to_string();
                for count in 2_u64.. {
                    let kept = state.join(&name);
                    if std::fs::symlink_metadata(&kept).is_err() {
                        homes::rename_folder(&temporary, &kept)?;
                        // A rename that worked does not prove that it is
                        // still there (Windows).
                        return kept.is_file().then_some(()).ok_or_else(|| {
                            PumasError::Other(format!(
                                "the copy of the library's database is not at {}",
                                kept.display()
                            ))
                        });
                    }
                    if homes::same_content(&temporary, &kept, &CopyControl::default())? {
                        return remove_file_if_present(&temporary);
                    }
                    name = format!("{INDEX_BACKUP}.{count}");
                }
                Ok(())
            })
            .and_then(|()| sync_dir(&state));
        if let Err(error) = kept {
            let _ = std::fs::remove_file(&temporary);
            return Err(error);
        }
        self.volumes.stop("database backed up")?;
        self.index.raise_to_homes_schema()?;
        self.volumes.stop("database raised")
    }

    /// Make the `library/` folder and database of a volume that can be
    /// written, and return the folder. The caller holds `homes_lock`.
    pub(super) fn open_volume_library(
        &self,
        volume: &RegisteredVolume,
        root: &Path,
    ) -> Result<PathBuf> {
        self.prepare_index_for_homes()?;
        let library = volume_library(root);
        if !VolumeIndex::exists(&library) {
            create_dir_once(&library)?;
            sync_dir(&root.join(VOLUME_STATE_DIR))?;
            VolumeIndex::create(&library, || self.volumes.stop("volume database written"))?;
            sync_dir(&library)?;
            self.volumes.stop("volume database made")?;
        }
        if self.index.last_seen_change(&volume.volume_id)?.is_none() {
            self.read_volume_held(volume, root);
        }
        match self.volumes.changeable_root(&volume.volume_id) {
            Ok(_) => Ok(library),
            Err(refusal) => Err(change_refusal(refusal.reason)),
        }
    }

    /// Why `model_id` cannot get its home on the volume at `root`.
    pub(super) fn home_is_taken(
        &self,
        model_id: &str,
        label: &str,
        root: &Path,
    ) -> Result<Option<VolumeRefusal>> {
        let refuse = |reason: String| {
            Ok(Some(VolumeRefusal::new(
                VolumeRefusalCode::ModelExistsOnVolume,
                reason,
            )))
        };
        let library = volume_library(root);
        let folder = home_dir(root, model_id);
        if std::fs::symlink_metadata(&folder).is_ok() {
            return refuse(format!("{label} already has a folder {}", folder.display()));
        }
        // A model folder inside another would move and be deleted with it.
        for above in folder.ancestors().skip(1) {
            if above == library || !above.starts_with(&library) {
                break;
            }
            if above.join(PAYLOAD_RECORD).exists() || above.join(METADATA).exists() {
                return refuse(format!(
                    "{} on {label} is the folder of another model",
                    above.display()
                ));
            }
        }
        let inside = format!("{model_id}/");
        for record in self.index.list_all()? {
            if record.id.starts_with(&inside) || model_id.starts_with(&format!("{}/", record.id)) {
                return refuse(format!(
                    "the folders of {model_id} and {} are inside each other",
                    record.id
                ));
            }
        }
        if VolumeIndex::exists(&library)
            && VolumeIndex::open_to_read(&library)?
                .records(model_id)?
                .present()
            && self.index.get(model_id)?.is_none()
        {
            return refuse(format!("{label} already lists {model_id}"));
        }
        Ok(None)
    }

    /// Other models with links into the home of `model_id`.
    pub(super) fn users_of_home(&self, model_id: &str) -> Result<Vec<String>> {
        self.users_of_copy(model_id, &PlacedCopy::Home(model_id.to_string()))
    }

    /// The model folders besides the one of `model_id` with links into `copy`,
    /// also those the library does not list, as a folder a person copied.
    pub(super) fn users_of_copy(&self, model_id: &str, copy: &PlacedCopy) -> Result<Vec<String>> {
        let own = self.library_root.join(model_id);
        let mut listed: Vec<String> = Vec::new();
        let mut users = BTreeSet::new();
        let entries = WalkDir::new(&self.library_root)
            .min_depth(1)
            .into_iter()
            .filter_entry(|entry| {
                !entry.file_name().to_string_lossy().starts_with('.') && entry.path() != own
            });
        for entry in entries {
            let entry = entry.map_err(|error| {
                PumasError::Other(format!("part of the library could not be read: {error}"))
            })?;
            if !entry.file_type().is_symlink()
                || !placed_payload(entry.path()).is_some_and(|target| copy.holds(&target))
            {
                continue;
            }
            if listed.is_empty() {
                listed = self
                    .index
                    .list_all()?
                    .into_iter()
                    .map(|record| record.id)
                    .collect();
            }
            let folder = entry.path().parent().unwrap_or(&self.library_root);
            let user = folder
                .ancestors()
                .filter_map(|folder| self.get_model_id(folder))
                .find(|id| listed.contains(id))
                .or_else(|| self.get_model_id(folder))
                .unwrap_or_else(|| folder.display().to_string());
            users.insert(user);
        }
        Ok(users.into_iter().collect())
    }

    /// Take the folder of `model_id` out of the volume's library and delete
    /// it: the model is on the main drive again, or deleted. Until the rename
    /// nothing is removed, and after it nothing refers to the folder.
    pub(super) fn remove_home(&self, journal: &MoveJournal, root: &Path) -> Result<()> {
        let model_id = &journal.model_id;
        let library = volume_library(root);
        let folder = home_dir(root, model_id);
        let staging = MoveJournal {
            volume_root: root.to_path_buf(),
            ..journal.clone()
        }
        .volume_staging();
        homes::require_real_folders(&library, Path::new(model_id))?;
        if folder.is_dir() {
            if self.payload_record(&folder).as_deref() != Some(journal.payload_id.as_str()) {
                return Err(PumasError::Other(format!(
                    "{} is not the folder this library knew there, so it is kept. Move it \
                     elsewhere or delete it to finish",
                    folder.display()
                )));
            }
            if let Some(parent) = staging.parent() {
                create_dir_once(parent)?;
            }
            homes::rename_folder(&folder, &staging)?;
            homes::remove_empty_parents(root, model_id);
        }
        self.volumes.stop("home renamed out")?;
        // A drive that was pulled out looks like one without the folder.
        let here = MoveJournal {
            volume_root: root.to_path_buf(),
            ..journal.clone()
        };
        self.require_gone(&here, &folder)?;
        // Before the records: their database cannot be written on a full
        // drive, and this gives it room.
        remove_dir_if_present(&staging)?;
        self.require_gone(&here, &staging)?;
        self.volumes.stop("home removed")?;
        if VolumeIndex::exists(&library) {
            self.index
                .remove_home_records(model_id, &journal.volume_id, &library)?;
        }
        self.require_gone(&here, &folder)?;
        self.index.leave_home(model_id)?;
        self.volumes.stop("home left")?;
        self.volumes.journals.remove_manifest(&journal.payload_id)?;
        Settled::remove(&self.library_root, &journal.payload_id)
    }

    /// Settle which records stay on a volume that went another way than this
    /// library knows.
    pub async fn choose_library_volume_records(
        &self,
        volume_id: &str,
        keep: VolumeRecordsChoice,
    ) -> Result<VolumeRecordsOutcome> {
        let library = self.clone();
        let volume_id = volume_id.to_string();
        self.store_lifetime
            .spawn_blocking(move || library.choose_records_sync(&volume_id, keep))
            .await
            .map_err(join_error("choose the records of a volume"))?
    }

    fn choose_records_sync(
        &self,
        volume_id: &str,
        keep: VolumeRecordsChoice,
    ) -> Result<VolumeRecordsOutcome> {
        let _held = lock(&self.volumes.homes_lock);
        let registry = self.volumes.registry();
        let Some(volume) = registry.find(volume_id)? else {
            return Ok(VolumeRefusal::new(
                VolumeRefusalCode::VolumeNotFound,
                format!("no registered volume has the id {volume_id}"),
            )
            .into());
        };
        let root = match registry.resolve(&volume) {
            VolumeResolution::Online { root } => root,
            VolumeResolution::Offline { reason, .. } => {
                return Ok(VolumeRefusal::new(
                    VolumeRefusalCode::VolumeOffline,
                    format!("{} is not available: {reason}", volume.label),
                )
                .into())
            }
        };
        // The state now, not the one of the last reading.
        self.read_volume_held(&volume, &root);
        let diverged = self
            .volumes
            .reading(volume_id)
            .and_then(|reading| reading.refused)
            .is_some_and(|refusal| refusal.code == VolumeRefusalCode::RecordsDiverged);
        if !diverged {
            return Ok(VolumeRefusal::new(
                VolumeRefusalCode::RecordsNotDiverged,
                format!(
                    "there is nothing to choose: the records on {} continue from the ones this \
                     library knows",
                    volume.label
                ),
            )
            .into());
        }
        let _drive = self.volumes.hold_drive(&root)?;
        let library = volume_library(&root);
        if keep == VolumeRecordsChoice::Library {
            if self.volumes.facts(&root).read_only {
                return Ok(VolumeRefusal::new(
                    VolumeRefusalCode::NotWritable,
                    format!("{} is mounted read-only", volume.label),
                )
                .into());
            }
            let homes: Vec<ModelHome> = self
                .index
                .homes()?
                .into_iter()
                .filter(|home| home.volume_id == volume_id)
                .filter(|home| home_dir(&root, &home.model_id).is_dir())
                .collect();
            // The files first: until the records are given, the question is
            // asked again after a stop.
            for home in &homes {
                let home = ModelHome {
                    payload_id: self.payload_of_home(&volume, &root, &home.model_id),
                    ..home.clone()
                };
                self.settle_home(&home, &root, Use::Main, false, None)?;
            }
            self.index.give_home_records(volume_id, &library, &homes)?;
        } else {
            self.index.forget_volume_changes(volume_id)?;
        }
        self.read_volume_held(&volume, &root);
        Ok(
            match self
                .volumes
                .reading(volume_id)
                .and_then(|reading| reading.refused)
            {
                None => VolumeRecordsOutcome::Chosen {
                    volume_id: volume_id.to_string(),
                },
                Some(refusal) => refusal.into(),
            },
        )
    }

    /// Remove the library folder of a volume that holds no model any more.
    pub(super) fn remove_empty_volume_library(&self, root: &Path) {
        // Another Pumas that has it open may be adding a model.
        let Ok(_drive) = self.volumes.hold_drive(root) else {
            return;
        };
        let library = volume_library(root);
        let empty = folders(&library).is_ok_and(|folders| folders.is_empty())
            && VolumeIndex::open_to_read(&library)
                .and_then(|index| index.model_ids())
                .is_ok_and(|ids| ids.is_empty());
        if !empty {
            return;
        }
        let _ = std::fs::remove_file(library.join(INDEX_FILENAME));
        // The folders of a type or family that a stopped attempt left. Only
        // empty ones can be removed so.
        for folder in WalkDir::new(&library)
            .min_depth(1)
            .contents_first(true)
            .into_iter()
            .filter_map(std::result::Result::ok)
            .filter(|entry| entry.file_type().is_dir())
        {
            let _ = std::fs::remove_dir(folder.path());
        }
        remove_empty_root(&library);
    }
}

/// What a model folder on a volume is to this library.
enum Belongs {
    /// The home of its model of that name.
    Home,
    No(Option<LibraryVolumeIssue>),
}
