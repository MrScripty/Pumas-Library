//! Downloads that go straight to a library volume (ADR 0019 §10).
//!
//! The one download pipeline writes the files into a folder of their own on
//! the volume, `.pumas-volume/payloads/<id>/`, and keeps what it needs to go
//! on with on the main drive. When every file is verified, the main drive gets
//! the small files, links to the weights and the records by the ordinary
//! import, and [`ModelLibrary::complete_model`] makes the folder the model's
//! home. The download is finished only after that, so whatever stops it
//! before, trying again goes on from there.
use super::volume_homes::change_refusal;
use super::volume_migration::NotNow;
use super::*;
use crate::index::VolumeIndex;
use crate::model_library::companion_files::git_blob_oid;
use crate::model_library::download_recovery::RootExecutionGrant;
use crate::model_library::download_store::DownloadVolume;
use crate::model_library::volumes::filesystem::admit_writes;
use crate::model_library::volumes::homes::{self, look, Look, DATABASE_BYTES};
use crate::model_library::volumes::journal::{hash_file, ManifestFile};
use crate::model_library::volumes::LIBRARY_STATE_DIR;
use crate::model_library::DownloadDestinationRoot;

/// How long another Pumas may take to look at the marker, say.
const DRIVE_PATIENCE: Duration = Duration::from_secs(1);

/// A new download on a volume.
pub(crate) struct VolumeDownloadPlan {
    pub(crate) volume: DownloadVolume,
    /// The name of its folder in `root`.
    pub(crate) folder: String,
    pub(crate) root: DownloadDestinationRoot,
}

/// What a download on a volume came to, seen when it goes on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum VolumeDownloadStage {
    /// Its files are not all there, or not verified.
    Transferring,
    /// The model is at home on the volume.
    Finished,
    /// Its folder disappeared when it was given its home, so everything is
    /// fetched again. What a person is told.
    Lost(String),
}

/// The files a download has just verified in its folder. Only of those is it
/// known that they can be fetched again.
#[derive(Debug, Clone)]
pub(crate) struct FreshDownload {
    pub(super) files: BTreeMap<PathBuf, (ManifestFile, Look)>,
}

/// How a finished download was given its home.
pub(crate) enum DownloadedHome {
    AtHome,
    /// The model works from the download's folder. Why it stays there.
    Placed(String),
    /// The folder is on the volume under neither name, and the model is not
    /// in the library any more. What a person is told.
    Lost(String),
}

/// One unfinished download to a volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingVolumeDownload {
    pub(crate) download_id: String,
    pub(crate) model_id: String,
    pub(crate) volume_id: String,
    /// The name of its folder on the volume.
    pub(crate) folder: String,
    pub(crate) total_bytes: Option<u64>,
}

/// What a cancelled download left on its volume in this session. Later the
/// volumes report still names the folder, but not whose it was.
#[derive(Debug, Clone)]
pub(super) struct LeftFiles {
    pub(super) volume: DownloadVolume,
    why: String,
}

impl LeftFiles {
    /// `seen` when its folder is known to be there still.
    pub(super) fn describe(&self, label: &str, seen: bool) -> String {
        format!(
            "files of the cancelled download of {} {} on {label}: {}",
            self.volume.model_id,
            if seen { "stay" } else { "may still be" },
            self.why
        )
    }
}

/// A file that a download brings, with what proves that it is the one.
#[derive(Debug, Clone)]
pub(crate) struct ExpectedFile {
    pub(crate) relative: PathBuf,
    pub(crate) sha256: Option<String>,
    pub(crate) git_oid: Option<String>,
}

impl ExpectedFile {
    /// Whether `path` is this file, so that it can be fetched again. Reads it
    /// whole. `false` when nothing proves it, or it was written meanwhile.
    fn is_at(&self, path: &Path, control: &CopyControl) -> Result<bool> {
        let Some(before) = look(path) else {
            return Ok(false);
        };
        let same = match (&self.sha256, &self.git_oid) {
            (Some(expected), _) => match hash_file(path, control) {
                Ok(hash) => hash.eq_ignore_ascii_case(expected),
                Err(CopyError::Cancelled) => return Err(PumasError::DownloadLifecycleClosed),
                Err(_) => false,
            },
            (None, Some(expected)) => std::fs::File::open(path)
                .map_err(PumasError::from)
                .and_then(git_blob_oid)
                .is_ok_and(|oid| oid.eq_ignore_ascii_case(expected)),
            (None, None) => false,
        };
        Ok(same && look(path).as_ref() == Some(&before))
    }
}

impl FreshDownload {
    /// The `verified` files in `folder`. The one that was written since `before`
    /// was read, or is not as it was verified, is an error. Those that are `not_compared` with a published
    /// hash whenever a download goes on are read again here.
    pub(crate) fn new(
        folder: &Path,
        before: &BTreeMap<PathBuf, Look>,
        verified: Vec<(PathBuf, u64, String)>,
        not_compared: &BTreeSet<PathBuf>,
    ) -> std::result::Result<Self, PathBuf> {
        let mut files = BTreeMap::new();
        for (relative, size, sha256) in verified {
            if not_compared.contains(&relative) {
                let same = hash_file(&folder.join(&relative), &CopyControl::default())
                    .is_ok_and(|hash| hash == sha256);
                if !same {
                    return Err(relative);
                }
            }
            let now =
                look(&folder.join(&relative)).filter(|now| before.get(&relative) == Some(now));
            let Some(now) = now else {
                return Err(relative);
            };
            let file = ManifestFile {
                relative: relative.clone(),
                size,
                sha256,
                source: None,
                copied_from: None,
            };
            files.insert(relative, (file, now));
        }
        Ok(Self { files })
    }

    /// Whether `folder` and the model's folder `main` hold nothing but what
    /// the download brought, unchanged, and what Pumas writes itself.
    pub(super) fn is_all_of(&self, main: &Path, folder: &Path) -> std::io::Result<bool> {
        let (here, there) = (ModelFiles::read(main)?, ModelFiles::read(folder)?);
        if here.unfinished || there.unfinished {
            return Ok(false);
        }
        if !there.foreign.is_empty() || !there.placed.is_empty() || !here.foreign.is_empty() {
            return Ok(false);
        }
        let unchanged = there.regular.len() == self.files.len()
            && self
                .files
                .iter()
                .all(|(relative, (_, then))| look(&folder.join(relative)).as_ref() == Some(then));
        if !unchanged {
            return Ok(false);
        }
        for relative in here.regular.keys() {
            let Some((file, _)) = self.files.get(relative) else {
                return Ok(false);
            };
            let same = hash_file(&main.join(relative), &CopyControl::default())
                .is_ok_and(|hash| hash == file.sha256);
            if !same {
                return Ok(false);
            }
        }
        Ok(here.placed.iter().all(|(relative, target)| {
            self.files.contains_key(relative)
                && &target.relative == relative
                && is_within(&target.path(), folder)
        }))
    }
}

impl ModelLibrary {
    /// The folder of `volume_id` that downloads are written to, opened. Fails
    /// with the reason while the volume is away.
    pub(crate) fn open_volume_downloads(&self, volume_id: &str) -> Result<DownloadDestinationRoot> {
        let root = match self.volumes.changeable_root(volume_id) {
            Ok(root) => root,
            // The library reads a drive that comes back when it is free. The
            // folder of a download is not part of what it reads.
            Err(refused)
                if matches!(
                    refused.code,
                    // The lock below tells whether that still is so.
                    VolumeRefusalCode::RecordsNotRead
                        | VolumeRefusalCode::VolumeOffline
                        | VolumeRefusalCode::VolumeInUse
                ) =>
            {
                self.volume_root_now(volume_id)?
            }
            Err(refused) => return Err(refused.into_error()),
        };
        let drive = self
            .volumes
            .hold_drive_for_download(&root, DRIVE_PATIENCE)?;
        let payloads = payloads_root(&root);
        create_dir_once(&payloads)?;
        DownloadDestinationRoot::open_on_volume(&payloads, drive)
    }

    /// Changes after every look at the volumes, so after a drive came or left.
    pub(crate) fn volumes_looked_at(&self) -> tokio::sync::watch::Receiver<u64> {
        self.volumes.looked.subscribe()
    }

    /// Why a volume cannot be reached now. `None` when it is online.
    pub(crate) fn volume_is_away(&self, volume_id: &str) -> Option<String> {
        self.volume_root_now(volume_id)
            .err()
            .map(|error| error.to_string())
    }

    /// Whether the records of a connected volume were read since it came, so
    /// that a model can get there. What a person is told when they were not,
    /// and then `ask` has them read. Fails with the reason when the volume
    /// takes no changes.
    pub(crate) fn volume_is_not_read(&self, volume_id: &str, ask: bool) -> Result<Option<String>> {
        match self.volumes.changeable_root(volume_id) {
            Ok(_) => Ok(None),
            Err(refused)
                if matches!(
                    refused.code,
                    // It was when the records were read last.
                    VolumeRefusalCode::RecordsNotRead | VolumeRefusalCode::VolumeInUse
                ) =>
            {
                if ask {
                    self.volumes.changed.notify_one();
                }
                Ok(Some(refused.reason))
            }
            Err(refused) => Err(refused.into_error()),
        }
    }

    #[cfg(test)]
    pub(crate) fn forget_reading_for_tests(&self, volume_id: &str) {
        lock(&self.volumes.readings).remove(volume_id);
    }

    /// Why no download to a volume can go on now: another Pumas has it open
    /// by itself.
    pub(crate) fn volume_is_open_elsewhere(&self, volume_id: &str) -> Option<String> {
        let root = self.volume_root_now(volume_id).ok()?;
        match self
            .volumes
            .hold_drive_for_download(&root, Duration::from_millis(200))
        {
            Err(PumasError::VolumeRefused { reason, .. }) => Some(reason),
            _ => None,
        }
    }

    /// Whether a volume can be written to now.
    pub(crate) fn volume_takes_writes(&self, volume_id: &str) -> bool {
        self.volume_root_now(volume_id).is_ok_and(|root| {
            let _drive = match self.volumes.hold_drive_for_download(&root, DRIVE_PATIENCE) {
                // Only a drive that takes writes is opened by itself.
                Err(PumasError::VolumeRefused { .. }) => return true,
                held => held,
            };
            admit_writes(
                &self.volumes.probe(),
                &root.join(VOLUME_STATE_DIR),
                "the volume",
            )
            .is_ok()
        })
    }

    fn volume_root_now(&self, volume_id: &str) -> Result<PathBuf> {
        let registry = self.volumes.registry();
        let volume = registry.find(volume_id)?.ok_or_else(|| {
            refused(
                VolumeRefusalCode::VolumeNotFound,
                format!("no registered volume has the id {volume_id}"),
            )
        })?;
        match registry.resolve(&volume) {
            VolumeResolution::Online { root } => Ok(root),
            VolumeResolution::Offline { reason, .. } => Err(refused(
                VolumeRefusalCode::VolumeOffline,
                format!("{} is not connected: {reason}", volume.label),
            )),
        }
    }

    /// Check, before anything is downloaded, that `model_id` with `files` can
    /// come to `volume_id`. The caller holds the library's execution grant.
    pub(crate) fn plan_volume_download(
        &self,
        volume_id: &str,
        model_id: &str,
        files: &[(PathBuf, Option<u64>)],
    ) -> Result<std::result::Result<VolumeDownloadPlan, VolumeRefusal>> {
        let registry = self.volumes.registry();
        let Some(volume) = registry.find(volume_id)? else {
            return refusal(
                VolumeRefusalCode::VolumeNotFound,
                format!("no registered volume has the id {volume_id}"),
            );
        };
        let root = match self.volumes.changeable_root(volume_id) {
            Ok(root) => root,
            Err(refused) => return Ok(Err(refused)),
        };
        // From before the first write.
        let _drive = self
            .volumes
            .hold_drive_for_download(&root, DRIVE_PATIENCE)?;
        // A slow drive takes its time here, where work on the other ones goes
        // on. No other start to this volume is under way, so the space is for
        // this one.
        let needed = files
            .iter()
            .filter_map(|(_, size)| *size)
            .fold(DATABASE_BYTES, u64::saturating_add)
            .saturating_add(self.bytes_still_coming_to(volume_id, &root)?);
        let no_space = insufficient_space(&root, needed, &volume.label);
        // The same proofs as before a move: the volume takes writes, and the
        // library can hold a link into it.
        let state = self.library_root.join(LIBRARY_STATE_DIR);
        std::fs::create_dir_all(&state).map_err(|error| PumasError::io_with_path(error, &state))?;
        let admitted = admit_volume(
            &self.volumes.probe(),
            &root.join(VOLUME_STATE_DIR),
            &state,
            &volume.label,
        );
        let _homes = lock(&self.volumes.homes_lock);
        // It may have been read since, or opened elsewhere.
        match self.volumes.changeable_root(volume_id) {
            Ok(now) if now == root => {}
            Ok(_) => {
                return refusal(
                    VolumeRefusalCode::VolumeOffline,
                    format!(
                        "{} has just come back at another place. Try again",
                        volume.label
                    ),
                )
            }
            Err(refused) => return Ok(Err(refused)),
        }
        if let Some(refused) = self.already_somewhere(model_id)? {
            return Ok(Err(refused));
        }
        if let Some(refused) = self.home_is_taken(model_id, &volume.label, &root)? {
            return Ok(Err(refused));
        }
        if let Some(refused) = no_space {
            return Ok(Err(refused));
        }
        let facts = match admitted {
            Ok(facts) => facts,
            Err(refused) => return Ok(Err(refused)),
        };
        let sizes = files
            .iter()
            .filter_map(|(path, size)| Some((path.as_path(), (*size)?)));
        if let Some(refused) = files_too_large(&facts, sizes, &volume.label) {
            return Ok(Err(refused));
        }
        let downloads = self.open_volume_downloads(volume_id)?;
        self.open_volume_library(&volume, &root)?;
        Ok(Ok(VolumeDownloadPlan {
            volume: DownloadVolume {
                volume_id: volume_id.to_string(),
                model_id: model_id.to_string(),
            },
            folder: uuid::Uuid::new_v4().to_string(),
            root: downloads,
        }))
    }

    /// What the unfinished downloads to a volume still write there.
    pub(crate) fn bytes_still_coming_to(&self, volume_id: &str, root: &Path) -> Result<u64> {
        let pending = self.pending_volume_downloads()?.into_iter();
        Ok(pending
            .filter(|pending| pending.volume_id == volume_id)
            .filter_map(|pending| {
                let folder = PlacedCopy::Payload(pending.folder).dir(root);
                let there = WalkDir::new(folder)
                    .into_iter()
                    .filter_map(std::result::Result::ok)
                    .filter(|entry| entry.file_name() != ".pumas_download")
                    // Asked of the file itself: Windows' folder listing lags
                    // behind for one that is being written.
                    .filter_map(|entry| std::fs::symlink_metadata(entry.path()).ok())
                    .filter(|metadata| metadata.is_file())
                    .map(|metadata| metadata.len())
                    .sum();
                Some(pending.total_bytes?.saturating_sub(there))
            })
            .fold(0, u64::saturating_add))
    }

    /// Why no download may bring `model_id`: the library has it, or is
    /// getting it, whichever drive that is on.
    fn already_somewhere(&self, model_id: &str) -> Result<Option<VolumeRefusal>> {
        let refuse = |code, reason: String| Ok(Some(VolumeRefusal::new(code, reason)));
        let registered = self.volumes.registry().load()?;
        let named = |volume_id: &str| {
            registered
                .iter()
                .find(|volume| volume.volume_id == volume_id)
                .map_or_else(
                    || "another volume".to_string(),
                    |volume| volume.label.clone(),
                )
        };
        if let Some(home) = self.index.home_of(model_id)? {
            return refuse(
                VolumeRefusalCode::ModelExistsOnVolume,
                format!("{model_id} is already on {}", named(&home.volume_id)),
            );
        }
        if let Some(pending) = self
            .pending_volume_downloads()?
            .into_iter()
            .find(|pending| pending.model_id == model_id)
        {
            return refuse(
                VolumeRefusalCode::ModelExistsOnVolume,
                format!(
                    "{model_id} is already being downloaded to {}. Resume or cancel that download",
                    named(&pending.volume_id)
                ),
            );
        }
        if self.volumes.running_move(model_id).is_some()
            || self
                .volumes
                .journals
                .list()?
                .iter()
                .any(|journal| journal.model_id == model_id)
        {
            return refuse(
                VolumeRefusalCode::MoveInProgress,
                format!("a move of {model_id} is not finished"),
            );
        }
        if let Some(authority) = self.mutation_authority.get() {
            if authority.downloads_to_main_drive(model_id)? {
                return refuse(
                    VolumeRefusalCode::ModelExistsOnVolume,
                    format!(
                        "{model_id} is already being downloaded to {PRIMARY_VOLUME_LABEL}. Resume \
                         or cancel that download"
                    ),
                );
            }
        }
        let main = self.library_root.join(model_id);
        if let Some((link, target)) = placed_links(&main).first() {
            let volume = self.volume_of_copy(target, link, &registered);
            return refuse(
                VolumeRefusalCode::ModelExistsOnVolume,
                format!(
                    "{model_id} is already on {}",
                    volume.map_or_else(|| "another volume".to_string(), |id| named(&id))
                ),
            );
        }
        if homes::exists(&main) || self.index.get(model_id)?.is_some() {
            return refuse(
                VolumeRefusalCode::ModelExistsOnVolume,
                format!(
                    "{model_id} is already on {PRIMARY_VOLUME_LABEL}, or a download of it there is \
                     not finished. Move it to another volume, or delete it first"
                ),
            );
        }
        Ok(None)
    }

    /// Refuse a download of `model_id` to the main drive while one to a
    /// volume is not finished.
    pub(crate) fn require_no_volume_download(&self, model_id: &str) -> Result<()> {
        let pending = self
            .pending_volume_downloads()?
            .into_iter()
            .any(|pending| pending.model_id == model_id);
        if pending {
            return Err(PumasError::VolumeRefused {
                code: VolumeRefusalCode::ModelExistsOnVolume,
                reason: format!(
                    "{model_id} is already being downloaded to another volume. Resume or cancel \
                     that download"
                ),
            });
        }
        Ok(())
    }

    /// The downloads to volumes that are not finished.
    pub(crate) fn pending_volume_downloads(&self) -> Result<Vec<PendingVolumeDownload>> {
        match self.mutation_authority.get() {
            Some(authority) => authority.pending_volume_downloads(),
            // Without it nothing is downloaded into this library.
            None => Ok(Vec::new()),
        }
    }

    /// Why a volume must stay registered for its unfinished downloads.
    pub(super) fn downloads_to(&self, volume: &RegisteredVolume) -> Result<Option<VolumeRefusal>> {
        let models: Vec<String> = self
            .pending_volume_downloads()?
            .into_iter()
            .filter(|pending| pending.volume_id == volume.volume_id)
            .map(|pending| pending.model_id)
            .collect();
        Ok((!models.is_empty()).then(|| {
            VolumeRefusal::new(
                VolumeRefusalCode::VolumeInUse,
                format!(
                    "{} download(s) to {} are not finished ({}). Cancel them first",
                    models.len(),
                    volume.label,
                    models.join(", ")
                ),
            )
        }))
    }

    /// Hold the library, under the grant of the download, and its volumes for
    /// `work`.
    fn with_held_model<T>(
        &self,
        model_id: &str,
        grant: &Arc<RootExecutionGrant>,
        work: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let targets = [(model_id.to_string(), self.library_root.join(model_id))];
        let mut library = self
            .mutation_authority()?
            .protect_metadata_under_grant(&targets, Arc::clone(grant))?;
        library.mark_started();
        let _homes = lock(&self.volumes.homes_lock);
        work()
    }

    /// Whether a download was complete, and its model was on its way into the
    /// library.
    pub(crate) fn volume_download_has_begun_to_finish(
        &self,
        volume: &DownloadVolume,
        folder: &str,
    ) -> Result<bool> {
        Ok(homes::exists(&self.volumes.journals.manifest_path(folder))
            || self.index.get(&volume.model_id)?.is_some()
            || homes::exists(&self.library_root.join(&volume.model_id))
            || self
                .volumes
                .journals
                .list()?
                .iter()
                .any(|journal| journal.payload_id == folder))
    }

    /// How far a download on a volume is, after settling what a stopped
    /// attempt to finish it left.
    pub(crate) fn volume_download_stage(
        &self,
        volume: &DownloadVolume,
        folder: &str,
        grant: &Arc<RootExecutionGrant>,
    ) -> Result<VolumeDownloadStage> {
        let (model_id, volume_id) = (&volume.model_id, &volume.volume_id);
        self.with_held_model(model_id, grant, || {
            let root = self.volume_root_now(volume_id)?;
            // The one the download holds may be of a connection that ended.
            let _drive = self
                .volumes
                .hold_drive_for_download(&root, DRIVE_PATIENCE)?;
            let copy = PlacedCopy::Payload(folder.to_string());
            let mut journal = self.download_journal(volume, folder, &root);
            for left in self.volumes.journals.list()? {
                if left.payload_id != folder {
                    continue;
                }
                if left.kind != JournalKind::Complete {
                    return Err(refused(
                        VolumeRefusalCode::MoveInProgress,
                        format!("a move of {model_id} is not finished"),
                    ));
                }
                journal = MoveJournal {
                    volume_root: root.clone(),
                    ..left
                };
                if self.rename_lost_folder(&journal)? {
                    return self
                        .forget_lost_download(&journal)
                        .map(VolumeDownloadStage::Lost);
                }
                self.recover_completing(&journal)?;
            }
            if self.is_home_of(volume, folder)? {
                if self.rename_lost_folder(&journal)? {
                    return self
                        .forget_lost_download(&journal)
                        .map(VolumeDownloadStage::Lost);
                }
                let weights = self.volumes.journals.read_manifest(folder)?;
                let weights = weights.iter().flat_map(|manifest| &manifest.files);
                self.look_at_home(volume, &root, weights)?;
                return Ok(VolumeDownloadStage::Finished);
            }
            let links = placed_links(&self.library_root.join(model_id));
            if !copy.dir(&root).is_dir() && links.iter().any(|(_, target)| copy.holds(target)) {
                // Nothing of Pumas can have lost it. Refuses, with the reason.
                self.rename_lost_folder(&journal)?;
            }
            Ok(VolumeDownloadStage::Transferring)
        })
    }

    /// Whether the folder of a download is the home of its model.
    fn is_home_of(&self, volume: &DownloadVolume, folder: &str) -> Result<bool> {
        Ok(self.index.home_of(&volume.model_id)?.is_some_and(|home| {
            home.volume_id == volume.volume_id && home.payload_id.as_deref() == Some(folder)
        }))
    }

    /// Look at a home again after everything is written: on some filesystems
    /// a renamed folder is only then there for good.
    fn look_at_home<'a>(
        &self,
        volume: &DownloadVolume,
        root: &Path,
        files: impl IntoIterator<Item = &'a ManifestFile>,
    ) -> Result<()> {
        let home = home_dir(root, &volume.model_id);
        sync_tree(&home)?;
        for file in files {
            homes::require_copy(&home.join(&file.relative), file.size).map_err(|error| {
                refused(
                    VolumeRefusalCode::FilesDiffer,
                    format!(
                        "{} is at home on its volume, but a file is not whole: {error}. If \
                         you changed that file, copy it to another place first. Then cancel this \
                         download, delete the model and download it again",
                        volume.model_id
                    ),
                )
            })?;
        }
        Ok(())
    }

    /// Whether the folder of a downloaded model disappeared when Pumas gave
    /// it its final name. Refuses when it is gone for another reason: an
    /// older copy of the drive has the model still to come, and what a person
    /// moved away is not lost.
    fn rename_lost_folder(&self, journal: &MoveJournal) -> Result<bool> {
        if !self.folder_is_gone(journal)? {
            return Ok(false);
        }
        let (model_id, volume_id) = (&journal.model_id, &journal.volume_id);
        let volume = self.volumes.registry().find(volume_id)?;
        let label = volume.map_or_else(|| volume_id.clone(), |volume| volume.label);
        let root = self
            .volumes
            .changeable_root(volume_id)
            .map_err(VolumeRefusal::into_error)?;
        // A filesystem can answer "not there" for a drive that was pulled.
        admit_writes(&self.volumes.probe(), &root.join(VOLUME_STATE_DIR), &label)
            .map_err(VolumeRefusal::into_error)?;
        if !self.folder_is_gone(journal)? {
            return Ok(false);
        }
        // Pumas renames the folder only after the records are on the volume.
        let library = volume_library(&root);
        let renamed = !homes::exists(&self.library_root.join(model_id))
            || (VolumeIndex::exists(&library)
                && VolumeIndex::open_to_read(&library)?
                    .records(model_id)?
                    .present());
        let (_, unreadable) = self.volumes.journals.list_checked()?;
        if renamed && unreadable.is_empty() {
            return Ok(true);
        }
        Err(refused(
            VolumeRefusalCode::FilesDiffer,
            format!(
                "the folder of {model_id} is not on {label} any more, and Pumas did not rename it. \
                 If this is a copy of the drive, connect the other one. If the files are gone, \
                 cancel this download, delete the model if it is listed, and download it again"
            ),
        ))
    }

    fn download_journal(&self, volume: &DownloadVolume, folder: &str, root: &Path) -> MoveJournal {
        new_journal(
            JournalKind::Complete,
            &volume.model_id,
            &self.library_root.join(&volume.model_id),
            &volume.volume_id,
            root,
            folder,
            0,
        )
    }

    /// Whether the model's folder is on the connected volume under neither of
    /// its names.
    fn folder_is_gone(&self, journal: &MoveJournal) -> Result<bool> {
        let payload = PlacedCopy::Payload(journal.payload_id.clone()).dir(&journal.volume_root);
        let home = home_dir(&journal.volume_root, &journal.model_id);
        if homes::exists(&payload) || homes::exists(&home) {
            return Ok(false);
        }
        self.require_gone(journal, &payload)?;
        self.require_gone(journal, &home)?;
        Ok(true)
    }

    /// Give the main drive the small files of a verified download and links
    /// to its weights. The folder appears whole or not at all.
    pub(crate) fn place_volume_download(
        &self,
        volume: &DownloadVolume,
        folder: &str,
        fresh: &FreshDownload,
        grant: &Arc<RootExecutionGrant>,
    ) -> Result<()> {
        let model_id = &volume.model_id;
        self.with_held_model(model_id, grant, || {
            let root = self.volume_root_now(&volume.volume_id)?;
            // The one the download holds may be of a connection that ended.
            let _drive = self
                .volumes
                .hold_drive_for_download(&root, DRIVE_PATIENCE)?;
            let copy = PlacedCopy::Payload(folder.to_string());
            let payload = copy.dir(&root);
            let main = self.library_root.join(model_id);
            if homes::exists(&main) {
                // Of an attempt that stopped here. Anything else came from
                // somebody, and stays.
                if let Some(other) = self.not_of_download(model_id, &copy, Some(&payload))? {
                    return Err(refused(
                        VolumeRefusalCode::FilesDiffer,
                        format!(
                            "{} is not a file of the download. Move it away, then resume the \
                             download",
                            other.display()
                        ),
                    ));
                }
                return self.lead_links_to(&main, &payload);
            }
            if let Some(home) = self.index.home_of(model_id)? {
                return Err(change_refusal(format!(
                    "{model_id} came to the volume {} meanwhile",
                    home.volume_id
                )));
            }
            let weights = scan_model_payload(&payload)
                .map_err(|error| PumasError::io_with_path(error, &payload))?;
            let files = weights
                .entries
                .iter()
                .map(|entry| {
                    fresh
                        .files
                        .get(entry.relative())
                        .map(|(file, _)| file.clone())
                        .ok_or_else(|| {
                            change_refusal(format!(
                                "{} holds {}, which the download did not bring",
                                payload.display(),
                                entry.relative().display()
                            ))
                        })
                })
                .collect::<Result<Vec<_>>>()?;
            if files.is_empty() {
                return Err(change_refusal(format!(
                    "{model_id} has no weight files, so it belongs on {PRIMARY_VOLUME_LABEL}"
                )));
            }
            let journal = MoveJournal {
                files,
                ..self.download_journal(volume, folder, &root)
            };
            let manifest = PayloadManifest::new(&journal);
            write_payload_record(&payload, &manifest)?;
            sync_tree(&payload)?;
            self.volumes.journals.write_manifest(&manifest)?;
            self.volumes.stop("download: recorded")?;
            self.add_folder(model_id, &payload)?;
            self.volumes.stop("download: placed")
        })
    }

    /// The first file in the main drive's folder of a model that was not put
    /// there for the download with the folder `copy`. What a model that is in
    /// the library has beside its links belongs to it. Of one that is not,
    /// each file is as in `payload`.
    fn not_of_download(
        &self,
        model_id: &str,
        copy: &PlacedCopy,
        payload: Option<&Path>,
    ) -> Result<Option<PathBuf>> {
        let main = self.library_root.join(model_id);
        let files =
            ModelFiles::read(&main).map_err(|error| PumasError::io_with_path(error, &main))?;
        if let Some(other) = files.foreign.first() {
            return Ok(Some(main.join(other)));
        }
        let elsewhere = files
            .placed
            .iter()
            .find(|(relative, target)| !copy.holds(target) || &target.relative != *relative);
        if let Some((other, _)) = elsewhere {
            return Ok(Some(main.join(other)));
        }
        let listed = self.index.get(model_id)?.is_some();
        for (relative, weight) in &files.regular {
            let same = match payload {
                _ if listed => !weight,
                Some(payload) => {
                    let there = payload.join(relative);
                    homes::exists(&there)
                        && homes::same_content(&main.join(relative), &there, &self.volumes.closing)?
                }
                None => false,
            };
            if !same {
                return Ok(Some(main.join(relative)));
            }
        }
        Ok(None)
    }

    /// Point the links of a model that is not in the library yet at the place
    /// where the drive is now.
    fn lead_links_to(&self, main: &Path, payload: &Path) -> Result<()> {
        for (link, target) in placed_links(main) {
            let there = payload.join(&target.relative);
            if !same_path(&target.path(), &there) {
                self.notify_owned_model_write(main);
                replace_with_symlink(&main.join(&link), &there, "download")?;
            }
        }
        Ok(())
    }

    /// Whether the model of a download is in the library already. Then it
    /// stays there when the download is cancelled.
    pub(crate) fn lists_volume_download(&self, volume: &DownloadVolume) -> Result<bool> {
        Ok(self.index.get(&volume.model_id)?.is_some()
            || self.index.home_of(&volume.model_id)?.is_some())
    }

    /// Take what a cancelled download left out of the library, before its
    /// files go. `false` when a model of the library has them, which then
    /// keeps them. `payload` is the download's folder on the volume, when that
    /// can be reached.
    pub(crate) fn withdraw_volume_download(
        &self,
        volume: &DownloadVolume,
        folder: &str,
        payload: Option<&Path>,
        grant: &Arc<RootExecutionGrant>,
    ) -> Result<bool> {
        let model_id = &volume.model_id;
        self.with_held_model(model_id, grant, || {
            if self.lists_volume_download(volume)? || self.uses_download(model_id, folder) {
                return Ok(false);
            }
            let main = self.library_root.join(model_id);
            let copy = PlacedCopy::Payload(folder.to_string());
            if homes::exists(&main) {
                let other = match self.not_of_download(model_id, &copy, payload) {
                    // One on the volume cannot be read, say.
                    Err(_) if !self.volumes.closing.cancelled() => Some(main.clone()),
                    other => other?,
                };
                if let Some(other) = other {
                    // A small file, or one that somebody put there.
                    let saved = self.save_details(model_id, &volume.volume_id)?;
                    tracing::warn!(
                        model_id,
                        file = %other.display(),
                        saved = %saved.display(),
                        "The folder of a cancelled download has a file that may not be its own"
                    );
                }
                if let Err(error) = self.remove_links_of(model_id, &copy) {
                    tracing::warn!(model_id, %error, "A cancelled download left its folder");
                    return Ok(false);
                }
            }
            self.forget_payload(folder)?;
            Ok(true)
        })
    }

    /// Remove the files of a cancelled download from its folder on a volume.
    /// Only those that are proven to be the ones that can be fetched again go,
    /// so each is read first. The library is not held meanwhile. Returns why
    /// files stay, when some do.
    pub(crate) fn remove_download_files(
        &self,
        volume: &DownloadVolume,
        folder: &str,
        expected: &[ExpectedFile],
    ) -> Result<Option<String>> {
        if self.lists_volume_download(volume)?
            || homes::exists(&self.library_root.join(&volume.model_id))
            || self.uses_download(&volume.model_id, folder)
        {
            return Ok(Some("a model of the library may use them".into()));
        }
        // The one the download holds may be of a connection that ended.
        let root = self.volume_root_now(&volume.volume_id)?;
        let _drive = self
            .volumes
            .hold_drive_for_download(&root, DRIVE_PATIENCE)?;
        // Where the drive is now.
        let payload = &payloads_root(&root).join(folder);
        let mut stays = None;
        for file in expected {
            let below = file.relative.parent().unwrap_or(Path::new(""));
            let path = payload.join(&file.relative);
            // A linked folder leads to a place that is not the download's.
            let linked = || homes::require_real_folders(payload, below).is_err();
            if linked() || !file.is_at(&path, &self.volumes.closing)? || linked() {
                if homes::exists(&path) {
                    let name = file.relative.display();
                    if file.sha256.is_some() || file.git_oid.is_some() {
                        stays = Some(format!(
                            "{name} cannot be read, or is not as it was downloaded"
                        ));
                    } else if stays.is_none() {
                        stays = Some(format!(
                            "Pumas has no checksum of {name} to tell whether someone changed it"
                        ));
                    }
                }
                continue;
            }
            if let Err(error) = std::fs::remove_file(&path) {
                // The drive was pulled out, say.
                tracing::warn!(path = %path.display(), %error, "A cancelled download left a file");
                stays = Some(format!(
                    "{} could not be removed: {error}",
                    file.relative.display()
                ));
            }
        }
        // It tells that the files are all there.
        if self.payload_record(payload).as_deref() == Some(folder) {
            if let Err(error) = std::fs::remove_file(payload.join(PAYLOAD_RECORD)) {
                tracing::warn!(folder, %error, "A cancelled download left its record");
            }
        }
        Ok(stays)
    }

    /// Remember that a cancelled download may have left files on its volume,
    /// for the volumes report. What a person is told, or `None` when the volume
    /// is there and its folder is gone.
    pub(crate) fn note_files_left(
        &self,
        volume: &DownloadVolume,
        folder: &str,
        why: Option<String>,
    ) -> Option<String> {
        let root = self.volume_root_now(&volume.volume_id).ok();
        let gone = |root: &PathBuf| !homes::exists(&payloads_root(root).join(folder));
        if root.as_ref().is_some_and(gone) {
            return None;
        }
        let left = LeftFiles {
            volume: volume.clone(),
            why: why.unwrap_or_else(|| "there is something else in its folder".into()),
        };
        let registered = self.volumes.registry().find(&volume.volume_id);
        let label = registered.ok().flatten().map(|volume| volume.label);
        let told = left.describe(label.as_deref().unwrap_or("another volume"), root.is_some());
        tracing::warn!("{told}");
        lock(&self.volumes.left_files).insert(folder.to_string(), left);
        Some(told)
    }

    /// Whether another model has the files of a download by now: a person
    /// renamed the model, or Pumas found out another type for it. Also when a
    /// part of the library cannot be read, which may have one.
    fn uses_download(&self, model_id: &str, folder: &str) -> bool {
        let copy = PlacedCopy::Payload(folder.to_string());
        let users = self.users_of_copy(model_id, &copy).and_then(|mut users| {
            let homes = self.index.homes()?.into_iter();
            users.extend(
                homes
                    .filter(|home| home.payload_id.as_deref() == Some(folder))
                    .map(|home| home.model_id),
            );
            Ok(users)
        });
        match users {
            Ok(users) if users.is_empty() => false,
            Ok(users) => {
                tracing::warn!(
                    model_id,
                    users = users.join(", "),
                    "The files of a cancelled download belong to another model and stay"
                );
                true
            }
            Err(error) => {
                tracing::warn!(
                    model_id,
                    %error,
                    "The files of a cancelled download stay: another model may use them"
                );
                true
            }
        }
    }

    /// Remove the main drive's folder of a model whose files are, or were, in
    /// `copy` or its home. Refuses when it has a file that Pumas did not put
    /// there and that is not saved with the details.
    fn remove_links_of(&self, model_id: &str, copy: &PlacedCopy) -> Result<()> {
        let main = self.library_root.join(model_id);
        let files =
            ModelFiles::read(&main).map_err(|error| PumasError::io_with_path(error, &main))?;
        let home = PlacedCopy::Home(model_id.to_string());
        let own = files.foreign.is_empty()
            && files.regular.values().all(|weight| !weight)
            && files
                .placed
                .values()
                .all(|target| copy.holds(target) || home.holds(target));
        if !own {
            return Err(refused(
                VolumeRefusalCode::FilesDiffer,
                format!(
                    "{} has model files that Pumas did not put there. Move them away, then try \
                     again",
                    main.display()
                ),
            ));
        }
        self.notify_owned_model_write(&main);
        remove_dir_if_present(&main)
    }

    /// Save the records and small files of a model that goes. Returns where.
    fn save_details(&self, model_id: &str, volume_id: &str) -> Result<PathBuf> {
        let saved_at = chrono::Utc::now().format("%Y%m%dT%H%M%S%3fZ");
        let saved = self
            .forgotten_dir()
            .join(volume_id)
            .join(saved_at.to_string());
        self.save_forgotten(model_id, &saved)?;
        Ok(saved)
    }

    /// Make the folder of an imported download the model's home.
    pub(crate) fn home_volume_download(
        &self,
        volume: &DownloadVolume,
        folder: &str,
        fresh: &FreshDownload,
        grant: &Arc<RootExecutionGrant>,
    ) -> Result<DownloadedHome> {
        let registered = self
            .volumes
            .registry()
            .find(&volume.volume_id)?
            .ok_or_else(|| change_refusal("the volume is no longer registered"))?;
        let root = self.volume_root_now(&volume.volume_id)?;
        let journal = self.download_journal(volume, folder, &root);
        let attempt = self.complete_model(
            &registered,
            &root,
            &volume.model_id,
            folder,
            Some((fresh, grant)),
            &self.volumes.closing,
        );
        self.volumes.stop("download: at home")?;
        self.with_held_model(&volume.model_id, grant, || {
            // As in every step.
            let _drive = self
                .volumes
                .hold_drive_for_download(&root, DRIVE_PATIENCE)?;
            if self.rename_lost_folder(&journal)? {
                return self
                    .forget_lost_download(&journal)
                    .map(DownloadedHome::Lost);
            }
            if self.is_home_of(volume, folder)? {
                let files = fresh.files.values().map(|(file, _)| file);
                self.look_at_home(volume, &root, files)?;
                return Ok(DownloadedHome::AtHome);
            }
            match attempt {
                Err(NotNow::Stopped(reason)) => {
                    tracing::info!(
                        model_id = volume.model_id,
                        reason,
                        "A download stopped before its model had its home"
                    );
                    Err(PumasError::DownloadPaused)
                }
                Err(NotNow::HeldBack(refusal)) => Ok(DownloadedHome::Placed(refusal.reason)),
                Ok(()) => Err(PumasError::Other(format!(
                    "{} has no home on {} although it was just made",
                    volume.model_id, registered.label
                ))),
            }
        })
    }

    /// Take a downloaded model out of the library whose folder disappeared
    /// from the volume. Its details are saved. Returns what a person is told.
    /// Each step can be repeated.
    fn forget_lost_download(&self, journal: &MoveJournal) -> Result<String> {
        let model_id = &journal.model_id;
        let main = self.library_root.join(model_id);
        let copy = PlacedCopy::Payload(journal.payload_id.clone());
        let mut kept = String::new();
        if homes::exists(&main) || self.index.get(model_id)?.is_some() {
            let saved = self.save_details(model_id, &journal.volume_id)?;
            kept = format!(
                " What was recorded about it, and its small files, are below {}.",
                saved.parent().unwrap_or(&saved).display()
            );
        }
        if homes::exists(&main) {
            self.remove_links_of(model_id, &copy)?;
        }
        self.index.leave_home(model_id)?;
        self.index.delete_with_records(model_id)?;
        if VolumeIndex::exists(&volume_library(&journal.volume_root)) {
            self.index.remove_home_records(
                model_id,
                &journal.volume_id,
                &volume_library(&journal.volume_root),
            )?;
        }
        self.forget_payload(&journal.payload_id)?;
        for left in self.volumes.journals.list()? {
            if left.payload_id == journal.payload_id {
                self.volumes.journals.remove(&left.move_id)?;
            }
        }
        // What was found when the drive came back: that its folder is missing.
        if let Some(reading) = lock(&self.volumes.readings).get_mut(&journal.volume_id) {
            let of_model = |issue: &LibraryVolumeIssue| issue.model_id.as_ref() == Some(model_id);
            reading.issues.retain(|issue| !of_model(issue));
        }
        self.after_switch(model_id);
        tracing::error!(
            model_id,
            volume_id = journal.volume_id,
            "The folder of a downloaded model disappeared from its volume"
        );
        Ok(format!(
            "The files of {model_id} were downloaded, but their folder disappeared from the drive \
             when Pumas gave it its final name. The model is not in the library.{kept} Resume the \
             download to fetch it again, and check the drive if this happens twice"
        ))
    }
}

/// A refusal of a step of a download, with its code.
fn refused(code: VolumeRefusalCode, reason: impl Into<String>) -> PumasError {
    VolumeRefusal::new(code, reason).into_error()
}
