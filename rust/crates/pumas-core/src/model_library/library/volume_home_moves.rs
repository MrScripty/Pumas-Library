//! The switch of a move that gives a model its home on a volume, or takes it
//! back to the main drive (ADR 0019 §6).
//!
//! The one change that decides where a model is at home is the rename of its
//! folder into, or out of, the volume's `library/`. Before it the main drive
//! has everything; after it the volume has. Each step can be repeated, and
//! where the folder is tells recovery which way to go.
use super::volume_homes::{is_volume_refusal, DELETED};
use super::*;
use crate::index::{ModelHome, ModelRecords, VolumeIndex};
use crate::model_library::volumes::homes::{
    self, complete, copy_file, keep_records, look, make_parents, rename_folder, replaced_dir,
    same_content, settle, stamp, InPlaceOf, Look, Use,
};

impl ModelLibrary {
    /// With a drive open by itself, a model that is deleted leaves its folder
    /// in one step, before its records are removed. The files would otherwise
    /// bring the model back, without what only the records had, when the drive
    /// is pulled out in between. `None` when the main library is open.
    pub(in crate::model_library::library) fn set_deleted_model_aside(
        &self,
        model_id: &str,
    ) -> Result<Option<PathBuf>> {
        let Some(alone) = &self.volumes.alone else {
            return Ok(None);
        };
        alone.require_in_place()?;
        let staging = alone.root().join(VOLUME_STATE_DIR).join(STAGING_DIR);
        std::fs::create_dir_all(&staging)
            .map_err(|error| PumasError::io_with_path(error, &staging))?;
        let aside = staging.join(format!("{DELETED}{}", uuid::Uuid::new_v4()));
        let folder = self.library_root.join(model_id);
        self.notify_owned_model_write(&folder);
        if let Err(error) = rename_folder(&folder, &aside) {
            // It may have been renamed, and only syncing that failed.
            if aside.is_dir() {
                self.put_deleted_model_back(model_id, &aside)?;
            }
            return Err(error);
        }
        self.volumes.stop("delete alone: set aside")?;
        Ok(Some(aside))
    }

    /// The records of the model stay, so its folder comes back.
    pub(in crate::model_library::library) fn put_deleted_model_back(
        &self,
        model_id: &str,
        aside: &Path,
    ) -> Result<()> {
        let folder = self.library_root.join(model_id);
        self.notify_owned_model_write(&folder);
        match rename_folder(aside, &folder) {
            Err(error) if aside.is_dir() => Err(PumasError::Other(format!(
                "{model_id} was not deleted, and its files are in {}: {error}",
                aside.display()
            ))),
            _ => Ok(()),
        }
    }

    /// Remove what [`Self::set_deleted_model_aside`] put aside.
    pub(in crate::model_library::library) fn remove_deleted_model(
        &self,
        model_id: &str,
        aside: &Path,
    ) -> Result<()> {
        self.volumes.stop("delete alone: records removed")?;
        std::fs::remove_dir_all(aside).map_err(|error| PumasError::io_with_path(error, aside))?;
        if let Some(alone) = &self.volumes.alone {
            homes::remove_empty_parents(alone.root(), model_id);
        }
        Ok(())
    }

    /// Complete the verified copies in `staging` with the small files and
    /// records, and make the folder the model's home. The caller holds the
    /// library's switch and `homes_lock`.
    pub(super) fn give_home(
        &self,
        journal: &mut MoveJournal,
        staging: &Path,
    ) -> std::result::Result<(), MoveEnd> {
        let error = match self.make_home(journal, staging) {
            Ok(()) => return Ok(()),
            Err(error) => error,
        };
        if cfg!(test) && error.to_string().contains("stopped at: ") {
            return Err(MoveEnd::Interrupted(error.to_string()));
        }
        if journal.copy_dir().is_dir() {
            return Err(MoveEnd::Interrupted(format!(
                "the files are on the volume, but the library could not be switched to them \
                 ({error}); recovery finishes the move"
            )));
        }
        let (code, reason) = if is_volume_refusal(&error) {
            (
                self.volumes
                    .changeable_root(&journal.volume_id)
                    .err()
                    .map_or(VolumeRefusalCode::ModelExistsOnVolume, |refusal| {
                        refusal.code
                    }),
                format!("{error}; the model was not changed"),
            )
        } else {
            self.copy_failure(journal, &error)
        };
        if journal.phase == JournalPhase::Switching {
            if let Err(undo) = self.take_home_back(journal, staging) {
                return Err(MoveEnd::Interrupted(format!(
                    "{reason}. What was written on the volume is removed later ({undo})"
                )));
            }
        }
        self.discard_unswitched(journal);
        Err(MoveEnd::Failed(code, reason))
    }

    fn make_home(&self, journal: &mut MoveJournal, staging: &Path) -> Result<()> {
        let model_id = journal.model_id.clone();
        let root = journal.volume_root.clone();
        let volume = self
            .volumes
            .registry()
            .find(&journal.volume_id)?
            .ok_or_else(|| PumasError::Other("the volume is no longer registered".into()))?;
        let _drive = self.volumes.hold_drive(&root)?;
        let library = self.open_volume_library(&volume, &root)?;
        if let Some(refusal) = self.home_is_taken(&model_id, &volume.label, &root)? {
            return Err(PumasError::Validation {
                field: "library_volumes".into(),
                message: refusal.reason,
            });
        }
        let mut settled = Settled::default();
        complete(&journal.model_dir, staging, &mut settled, None)?;
        self.write_home_details(&model_id, &journal.model_dir, staging)?;
        settled.write(&self.library_root, &journal.payload_id)?;
        sync_tree(staging)?;
        self.volumes.stop("move out: small files copied")?;

        journal.phase = JournalPhase::Switching;
        self.volumes.journals.write(journal)?;
        self.volumes.stop("move out: switch recorded")?;
        journal.records = Some(self.index.copy_records_to(
            &model_id,
            &journal.volume_id,
            &library,
        )?);
        self.volumes.journals.write(journal)?;
        self.volumes.stop("move out: records copied")?;
        make_parents(&root, &model_id)?;
        rename_folder(staging, &journal.copy_dir())?;
        self.require_home_in_place(journal, &journal.copy_dir())?;
        self.volumes.stop("move out: folder renamed")?;
        self.enter_home_of(journal, &library)?;
        self.volumes.stop("move out: home entered")
    }

    /// The folder that was just renamed to `home` is there. On Windows two
    /// programs can rename the same folder at once and both be told that it
    /// worked, so only looking proves it.
    pub(super) fn require_home_in_place(&self, journal: &MoveJournal, home: &Path) -> Result<()> {
        if self.payload_record(home).as_deref() == Some(journal.payload_id.as_str()) {
            return Ok(());
        }
        Err(PumasError::Other(format!(
            "the folder of {} is not in {}, where Pumas just put it. Another program may have \
             moved it",
            journal.model_id,
            home.display()
        )))
    }

    /// The folder of the journal's model is its home now.
    pub(super) fn enter_home_of(&self, journal: &MoveJournal, library: &Path) -> Result<()> {
        self.index.enter_home(
            &ModelHome {
                model_id: journal.model_id.clone(),
                volume_id: journal.volume_id.clone(),
                payload_id: Some(journal.payload_id.clone()),
            },
            library,
            journal.records.as_deref(),
            |mine| {
                let aside = replaced_dir(&self.library_root, &journal.model_id);
                keep_records(&aside, mine)
            },
            |record, stored| self.write_details(record, stored),
        )?;
        if let Err(error) =
            self.carry_receipt(&journal.model_dir, &journal.model_id, &journal.volume_root)
        {
            tracing::warn!(model_id = journal.model_id, %error, "The receipt of an imported model on its volume was not written");
        }
        Ok(())
    }

    /// Undo [`Self::give_home`] while the main drive still has every file:
    /// the folder leaves the volume's library first, so the model is at home
    /// on the main drive again whatever happens next.
    pub(super) fn take_home_back(&self, journal: &mut MoveJournal, staging: &Path) -> Result<()> {
        // Nothing on the main drive was replaced yet. A file that a person
        // changed meanwhile is the one to keep.
        for file in &journal.files {
            let path = journal.model_dir.join(&file.relative);
            if !std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
                return Err(PumasError::Other(format!(
                    "{} is not in the library; the copy on the volume is kept",
                    path.display()
                )));
            }
        }
        let folder = journal.copy_dir();
        if folder.is_dir() {
            rename_folder(&folder, staging)?;
        }
        self.require_gone(journal, &folder)?;
        self.index.leave_home(&journal.model_id)?;
        let library = volume_library(&journal.volume_root);
        if VolumeIndex::exists(&library) {
            self.index
                .remove_home_records(&journal.model_id, &journal.volume_id, &library)?;
        }
        journal.phase = JournalPhase::Verified;
        self.volumes.journals.write(journal)
    }

    /// Recovery of a move to a volume that stopped while switching. `true`
    /// when the volume is the model's home, so that its links must follow;
    /// `false` when the move was undone.
    pub(super) fn finish_home(&self, journal: &mut MoveJournal) -> Result<bool> {
        let folder = journal.copy_dir();
        if !folder.is_dir() {
            let staging = journal.volume_staging();
            self.take_home_back(journal, &staging)?;
            return Ok(false);
        }
        if self.payload_record(&folder).as_deref() != Some(journal.payload_id.as_str()) {
            return Err(PumasError::Other(format!(
                "{} is not the folder this move made; both are kept",
                folder.display()
            )));
        }
        let entered = self
            .index
            .home_of(&journal.model_id)?
            .is_some_and(|home| home.volume_id == journal.volume_id);
        if !entered {
            self.enter_home_of(journal, &volume_library(&journal.volume_root))?;
        }
        Ok(true)
    }

    /// Before the weights of a model return to the main drive: its records
    /// here are the ones its home holds now.
    pub(super) fn read_home_again(&self, journal: &MoveJournal) -> std::result::Result<(), String> {
        self.read_changed_home(journal, ModelRecords::same)
            .and_then(|()| {
                self.volumes
                    .changeable_root(&journal.volume_id)
                    .map(|_| ())
                    .map_err(|refusal| PumasError::Other(refusal.reason))
            })
            .map_err(|error| format!("{error}; the model was not changed"))
    }

    /// Read the volume when it changed since, and fail unless the library's
    /// records of the model then are `enough` for the ones there.
    fn read_changed_home(
        &self,
        journal: &MoveJournal,
        enough: impl Fn(&ModelRecords, &ModelRecords) -> bool,
    ) -> Result<()> {
        let library = volume_library(&journal.volume_root);
        let last = VolumeIndex::open_to_read(&library)?.last_change()?;
        if last != self.index.last_seen_change(&journal.volume_id)? {
            let volume = self
                .volumes
                .registry()
                .find(&journal.volume_id)?
                .ok_or_else(|| PumasError::Other("the volume is no longer registered".into()))?;
            self.read_volume_held(&volume, &journal.volume_root);
        }
        let there = VolumeIndex::open_to_read(&library)?.records(&journal.model_id)?;
        if !there.present() || !enough(&self.index.records(&journal.model_id)?, &there) {
            return Err(PumasError::Other(
                "its records on the volume and in the library differ".into(),
            ));
        }
        Ok(())
    }

    /// The weights of the journal's model are on the main drive again. Bring
    /// over whatever else its home holds, then remove the home.
    pub(super) fn leave_volume(&self, journal: &MoveJournal, root: &Path) -> Result<()> {
        let main = &journal.model_dir;
        let folder = home_dir(root, &journal.model_id);
        // Without the folder, a person has finished this.
        if folder.is_dir() {
            self.volumes.stop("move back: files switched")?;
            // The drive may have been elsewhere since the switch.
            let here = MoveJournal {
                volume_root: root.to_path_buf(),
                ..journal.clone()
            };
            self.read_changed_home(&here, ModelRecords::holds)
                .map_err(|error| {
                    let only_there: String = ModelFiles::read(&folder)
                        .map(|files| files.regular)
                        .unwrap_or_default()
                        .into_keys()
                        .filter(|file| std::fs::symlink_metadata(main.join(file)).is_err())
                        .map(|file| format!(" {} is only there.", file.display()))
                        .collect();
                    PumasError::Other(format!(
                        "{error}.{only_there} Copy what you still need from {}, then delete that \
                         folder to keep the records of the library",
                        folder.display()
                    ))
                })?;
            let users = self.users_of_home(&journal.model_id)?;
            if !users.is_empty() {
                return Err(PumasError::Other(format!(
                    "{} use(s) files of {} on the volume, so the copy there is kept",
                    users.join(", "),
                    journal.model_id
                )));
            }
            let mut as_read = AsRead::of(journal, &folder, weights(&only_known_files(&folder)?));
            // This may read the weights, so it comes after what a person has
            // to settle first.
            self.require_moved_back(journal, &folder)?;
            // A person may have put a file there meanwhile.
            let there = only_known_files(&folder)?;
            as_read.add(main, &folder, weights(&there));
            self.volumes.stop("move back: home listed")?;
            for relative in weights(&there) {
                let here = main.join(relative);
                let regular =
                    std::fs::symlink_metadata(&here).is_ok_and(|metadata| metadata.is_file());
                if !regular {
                    let copied = copy_file(&folder, main, relative, InPlaceOf::Link)?;
                    if stamp(&here)? != copied {
                        return Err(changed_meanwhile(&here, &folder));
                    }
                    as_read.written(here);
                } else if !journal
                    .files
                    .iter()
                    .any(|file| &file.relative == relative && file.copied_from.is_none())
                    && !same_content(&here, &folder.join(relative), &self.volumes.closing)?
                {
                    return Err(PumasError::Other(two_versions(relative, &journal.model_id)));
                }
            }
            let mut settled = Settled::read(&self.library_root, &journal.payload_id);
            let aside = replaced_dir(&self.library_root, &journal.model_id);
            let settling = settle(
                main,
                &folder,
                &mut settled,
                Use::Main,
                false,
                &aside,
                &self.volumes.closing,
            )?;
            if let Some(relative) = settling.conflicting.first() {
                return Err(PumasError::Other(two_versions(relative, &journal.model_id)));
            }
            self.volumes.stop("move back: files settled")?;
            // Copying and comparing took time too.
            let there = only_known_files(&folder)?;
            let mine =
                ModelFiles::read(main).map_err(|error| PumasError::io_with_path(error, main))?;
            if let Some(missing) = there
                .regular
                .keys()
                .find(|relative| !mine.regular.contains_key(*relative))
            {
                return Err(PumasError::Other(format!(
                    "{} is not in the library yet, so the copy on the volume is kept",
                    missing.display()
                )));
            }
            as_read.require_unchanged(&folder, weights(&there))?;
            let written = there
                .regular
                .iter()
                .find(|(file, weight)| !**weight && !settled.left_at_home(file, &folder));
            if let Some((file, _)) = written {
                return Err(changed_meanwhile(&folder.join(file), &folder));
            }
        }
        self.volumes.stop("move back: files complete")?;
        self.remove_home(journal, root)
    }
}

pub(super) fn two_versions(relative: &Path, model_id: &str) -> String {
    format!(
        "{} of {model_id} in the library is another version than the one on its volume. Remove or \
         rename the one you do not want, so that no version is lost",
        relative.display()
    )
}

/// Files of a move back on both sides, as they were before they were read.
/// Reading weights takes long, and a person may put another version in place of
/// one that was read already.
#[derive(Default)]
pub(super) struct AsRead(BTreeMap<PathBuf, Option<Look>>);

impl AsRead {
    /// Those of `journal`, and the ones `there`, in the copy in `folder`.
    pub(super) fn of<'a>(
        journal: &MoveJournal,
        folder: &Path,
        there: impl Iterator<Item = &'a PathBuf>,
    ) -> Self {
        let mut read = Self(BTreeMap::new());
        for file in &journal.files {
            read.look_at(journal.model_dir.join(&file.relative));
            read.look_at(folder.join(file.there()));
        }
        read.add(&journal.model_dir, folder, there);
        read
    }

    /// Add those that were not there before.
    fn add<'a>(&mut self, main: &Path, folder: &Path, there: impl Iterator<Item = &'a PathBuf>) {
        for relative in there {
            self.look_at(main.join(relative));
            self.look_at(folder.join(relative));
        }
    }

    fn look_at(&mut self, path: PathBuf) {
        if !self.0.contains_key(&path) {
            self.written(path);
        }
    }

    /// Pumas has just written the file at `path`, or put it there.
    pub(super) fn written(&mut self, path: PathBuf) {
        let now = look(&path);
        self.0.insert(path, now);
    }

    /// Fail when a file is another one than before, or one of `there`, which
    /// the copy in `folder` has now, was not looked at.
    pub(super) fn require_unchanged<'a>(
        &self,
        folder: &Path,
        mut there: impl Iterator<Item = &'a PathBuf>,
    ) -> Result<()> {
        let changed = self
            .0
            .iter()
            .find(|(path, before)| look(path) != **before)
            .map(|(path, _)| path.clone())
            .or_else(|| {
                there
                    .find(|relative| !self.0.contains_key(&folder.join(relative)))
                    .map(|relative| folder.join(relative))
            });
        match changed {
            Some(path) => Err(changed_meanwhile(&path, folder)),
            None => Ok(()),
        }
    }
}

pub(super) fn changed_meanwhile(path: &Path, folder: &Path) -> PumasError {
    PumasError::Other(format!(
        "{} was changed while Pumas compared the files, so {} is kept until they are compared \
         again",
        path.display(),
        folder.display()
    ))
}

fn weights(files: &ModelFiles) -> impl Iterator<Item = &PathBuf> {
    files
        .regular
        .iter()
        .filter_map(|(file, weight)| weight.then_some(file))
}

/// The files of the home in `folder`. Fail when Pumas cannot copy one.
fn only_known_files(folder: &Path) -> Result<ModelFiles> {
    let files =
        ModelFiles::read(folder).map_err(|error| PumasError::io_with_path(error, folder))?;
    let unknown = files
        .foreign
        .iter()
        .chain(files.placed.keys())
        .next()
        .map(|file| file.display().to_string())
        .or_else(|| {
            files
                .unfinished
                .then(|| "an unfinished download".to_string())
        });
    match unknown {
        Some(unknown) => Err(PumasError::Other(format!(
            "{} holds {unknown}, which Pumas cannot copy, so the folder is kept",
            folder.display()
        ))),
        None => Ok(files),
    }
}
