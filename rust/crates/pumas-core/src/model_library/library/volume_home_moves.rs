//! The switch of a move that gives a model its home on a volume, or takes it
//! back to the main drive (ADR 0019 §6).
//!
//! The one change that decides where a model is at home is the rename of its
//! folder into, or out of, the volume's `library/`. Before it the main drive
//! has everything; after it the volume has. Each step can be repeated, and
//! where the folder is tells recovery which way to go.
use super::volume_homes::is_volume_refusal;
use super::*;
use crate::index::{ModelHome, ModelRecords, VolumeIndex};
use crate::model_library::volumes::homes::{
    complete, copy_file, make_parents, rename_folder, replaced_dir, same_content, settle,
    InPlaceOf, Use,
};

impl ModelLibrary {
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
        let library = self.open_volume_library(&volume, &root)?;
        if let Some(refusal) = self.home_is_taken(&model_id, &volume.label, &root)? {
            return Err(PumasError::Validation {
                field: "library_volumes".into(),
                message: refusal.reason,
            });
        }
        let mut settled = Settled::default();
        complete(&journal.model_dir, staging, &mut settled)?;
        self.write_home_details(&model_id, &journal.model_dir, staging)?;
        settled.write(&self.library_root, &journal.payload_id)?;
        sync_tree(staging)?;
        self.volumes.stop("move out: small files copied")?;

        journal.phase = JournalPhase::Switching;
        self.volumes.journals.write(journal)?;
        self.volumes.stop("move out: switch recorded")?;
        self.index
            .copy_records_to(&model_id, &journal.volume_id, &library)?;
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
            self.require_moved_back(journal, &folder)?;
            // The drive may have been elsewhere since the switch.
            let here = MoveJournal {
                volume_root: root.to_path_buf(),
                ..journal.clone()
            };
            self.read_changed_home(&here, ModelRecords::holds)
                .map_err(|error| {
                    PumasError::Other(format!(
                        "{error}. Delete {} to keep the ones of the library",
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
            let there = ModelFiles::read(&folder)
                .map_err(|error| PumasError::io_with_path(error, &folder))?;
            let unknown = there
                .foreign
                .iter()
                .chain(there.placed.keys())
                .next()
                .map(|file| file.display().to_string())
                .or_else(|| {
                    there
                        .unfinished
                        .then(|| "an unfinished download".to_string())
                });
            if let Some(unknown) = unknown {
                return Err(PumasError::Other(format!(
                    "{} holds {unknown}, which Pumas cannot copy, so the folder is kept",
                    folder.display()
                )));
            }
            for relative in there
                .regular
                .iter()
                .filter_map(|(file, weight)| weight.then_some(file))
            {
                let here = main.join(relative);
                let regular =
                    std::fs::symlink_metadata(&here).is_ok_and(|metadata| metadata.is_file());
                if !regular {
                    copy_file(&folder, main, relative, InPlaceOf::Link)?;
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
