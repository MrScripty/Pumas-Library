//! Completing the volumes of v0.9.0 (ADR 0019 §9).
//!
//! v0.9.0 kept only the weights of a model on its volume, in
//! `payloads/<payload id>/`. Here the small files and the records join them,
//! and one rename of that folder to `library/<model id>/` makes it the
//! model's home. No weight is copied, rewritten or deleted, and until the
//! rename the main drive still has everything it had.
//!
//! One model is done at a time, under the library's lock. Where its folder is
//! tells recovery what is left: under `payloads/` the model is started again,
//! under `library/` the links of the main drive are finished.
use super::volume_downloads::FreshDownload;
use super::volume_homes::is_volume_refusal;
use super::*;
use crate::index::{ModelHome, VolumeIndex};
use crate::model_library::download_recovery::RootExecutionGrant;
use crate::model_library::volumes::filesystem::keeps_renamed_folders;
use crate::model_library::volumes::homes::DATABASE_BYTES;
use crate::model_library::volumes::homes::{
    complete, make_parents, rename_folder, replaced_dir, Use,
};
use crate::model_library::volumes::journal::hash_file;
use crate::model_library::volumes::{HeldBackModel, VolumeCompletion};

pub(super) type Attempt<T> = std::result::Result<T, NotNow>;

/// Why a model was not completed.
pub(super) enum NotNow {
    /// It works as before, and is tried again later.
    HeldBack(VolumeRefusal),
    /// Pumas is closing, or stopped part way: recovery goes on.
    Stopped(String),
}

impl From<VolumeRefusal> for NotNow {
    fn from(refusal: VolumeRefusal) -> Self {
        Self::HeldBack(refusal)
    }
}

fn held_back<T>(code: VolumeRefusalCode, reason: impl Into<String>) -> Attempt<T> {
    Err(NotNow::HeldBack(VolumeRefusal::new(code, reason)))
}

/// Wait, but not longer than until Pumas closes.
fn pause(time: Duration, control: &CopyControl) {
    let until = Instant::now() + time;
    while Instant::now() < until && !control.cancelled() {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The longest pause between two models.
const MAX_PAUSE: Duration = Duration::from_secs(2);

impl ModelLibrary {
    /// Complete every model that v0.9.0 placed on a connected volume. Doing
    /// it again does nothing. `true` when some model must wait.
    pub(crate) fn complete_volumes(&self, control: &CopyControl) -> Result<bool> {
        let registry = self.volumes.registry();
        let mut waiting = false;
        for volume in registry.load()? {
            let VolumeResolution::Online { root } = registry.resolve(&volume) else {
                lock(&self.volumes.completing).remove(&volume.volume_id);
                continue;
            };
            if control.cancelled() {
                return Ok(waiting);
            }
            waiting |= self.complete_volume(&volume, &root, control)?;
        }
        Ok(waiting)
    }

    fn complete_volume(
        &self,
        volume: &RegisteredVolume,
        root: &Path,
        control: &CopyControl,
    ) -> Result<bool> {
        let models = self.models_of_v0_9(volume)?;
        let mut progress = VolumeCompletion {
            completed: self
                .completion(&volume.volume_id)
                .map_or(0, |progress| progress.completed),
            remaining: models.len() as u32,
            current: None,
            held_back: Vec::new(),
        };
        if models.is_empty() && progress.completed == 0 {
            lock(&self.volumes.completing).remove(&volume.volume_id);
            return Ok(false);
        }
        for (model_id, payload_id) in models {
            progress.current = Some(model_id.clone());
            self.report_completion(volume, &progress);
            let started = Instant::now();
            match self.complete_model(volume, root, &model_id, &payload_id, None, control) {
                Ok(()) => {
                    if control.gentle {
                        // The library was held for this model. Let whoever
                        // needs it now go first.
                        pause(started.elapsed().clamp(SWITCH_RETRY, MAX_PAUSE), control);
                    }
                    progress.completed += 1;
                    progress.remaining -= 1;
                    tracing::info!(
                        model_id,
                        volume_id = volume.volume_id,
                        "A model on a library volume has its records and small files there now"
                    );
                }
                Err(NotNow::HeldBack(refusal)) => {
                    let known = self.completion(&volume.volume_id).is_some_and(|before| {
                        before
                            .held_back
                            .iter()
                            .any(|held| held.model_id == model_id && held.reason == refusal.reason)
                    });
                    if !known {
                        tracing::warn!(
                            model_id,
                            volume_id = volume.volume_id,
                            reason = refusal.reason,
                            "A model on a library volume is not completed now"
                        );
                    }
                    progress.held_back.push(HeldBackModel {
                        model_id,
                        code: refusal.code,
                        reason: refusal.reason,
                    });
                }
                Err(NotNow::Stopped(reason)) => {
                    progress.current = None;
                    self.report_completion(volume, &progress);
                    tracing::info!(model_id, reason, "Completing a model stopped");
                    return Ok(true);
                }
            }
        }
        progress.current = None;
        self.report_completion(volume, &progress);
        self.volumes.unhashed.notify_one();
        Ok(!progress.held_back.is_empty())
    }

    pub(super) fn completion(&self, volume_id: &str) -> Option<VolumeCompletion> {
        lock(&self.volumes.completing).get(volume_id).cloned()
    }

    fn report_completion(&self, volume: &RegisteredVolume, progress: &VolumeCompletion) {
        lock(&self.volumes.completing).insert(volume.volume_id.clone(), progress.clone());
    }

    /// The models with files in `payloads/` of this volume, with the payload
    /// each uses first.
    fn models_of_v0_9(&self, volume: &RegisteredVolume) -> Result<Vec<(String, String)>> {
        let registered = self.volumes.registry().load()?;
        let mut models = Vec::new();
        for record in self.index.list_all()? {
            let payload = placed_links(&self.library_root.join(&record.id))
                .into_iter()
                .find_map(|(link, target)| {
                    let id = target.payload_id()?.to_string();
                    (self.volume_of_copy(&target, &link, &registered).as_deref()
                        == Some(volume.volume_id.as_str()))
                    .then_some(id)
                });
            if let Some(payload) = payload {
                models.push((record.id, payload));
            }
        }
        Ok(models)
    }

    /// `fresh` is a model that a download has just brought, with the
    /// download's grant of the library. It can be fetched again, so it gets its
    /// home on every filesystem, unless something else is among its files.
    pub(super) fn complete_model(
        &self,
        volume: &RegisteredVolume,
        root: &Path,
        model_id: &str,
        payload_id: &str,
        fresh: Option<(&FreshDownload, &Arc<RootExecutionGrant>)>,
        control: &CopyControl,
    ) -> Attempt<()> {
        let unsafe_rename = match self.volume_can_be_completed(volume, root) {
            Err(NotNow::HeldBack(refusal))
                if fresh.is_some() && refusal.code == VolumeRefusalCode::UnsafeRename =>
            {
                Some(refusal)
            }
            other => {
                other?;
                None
            }
        };
        let only = fresh
            .filter(|_| unsafe_rename.is_some())
            .map(|(fresh, _)| fresh);
        let model_dir = self.library_root.join(model_id);
        let authority = self
            .mutation_authority()
            .map_err(|error| NotNow::Stopped(error.to_string()))?;
        let targets = [(model_id.to_string(), model_dir.clone())];
        let _library = loop {
            if control.cancelled() {
                return Err(NotNow::Stopped("Pumas is closing".into()));
            }
            let held = match fresh {
                Some((_, grant)) => {
                    authority.protect_metadata_under_grant(&targets, Arc::clone(grant))
                }
                None => authority.protect_metadata(&targets),
            };
            match held {
                Ok(mut guard) => {
                    guard.mark_started();
                    break guard;
                }
                Err(PumasError::DownloadRootBusy) => pause(SWITCH_RETRY, control),
                Err(error) => {
                    return held_back(
                        VolumeRefusalCode::MoveInProgress,
                        format!("the library is using {model_id}: {error}"),
                    )
                }
            }
        };
        let _homes = lock(&self.volumes.homes_lock);
        let manifest = self.check_model_of_v0_9(volume, root, model_id, &model_dir, payload_id)?;
        if let (Some(refusal), Some((fresh, _))) = (unsafe_rename, fresh) {
            // The folder may be the only copy of whatever else is in it.
            let folder = PlacedCopy::Payload(payload_id.to_string()).dir(root);
            if !fresh.is_all_of(&model_dir, &folder).unwrap_or(false) {
                return Err(refusal.into());
            }
        }
        let mut journal = MoveJournal {
            files: manifest.files,
            ..new_journal(
                JournalKind::Complete,
                model_id,
                &model_dir,
                &volume.volume_id,
                root,
                payload_id,
                0,
            )
        };
        let folder = PlacedCopy::Payload(payload_id.to_string()).dir(root);
        let Err(error) = self.complete_checked(volume, &mut journal, only) else {
            self.after_switch(model_id);
            return Ok(());
        };
        if cfg!(test) && error.to_string().contains("stopped at: ") {
            return Err(NotNow::Stopped(error.to_string()));
        }
        let refusal = match &error {
            PumasError::VolumeRefused { code, reason } => VolumeRefusal::new(*code, reason.clone()),
            _ => self.why_not_completed(&journal, &error),
        };
        if folder.is_dir() {
            // Nothing changed for the model: start again another time. If the
            // folder is out of sight, recovery sees where it is.
            if let Err(undo) = self.forget_attempt(&journal) {
                tracing::warn!(model_id, %undo, "An attempt to complete a model is cleaned up later");
            }
        }
        Err(NotNow::HeldBack(refusal))
    }

    /// What holds for every model of a volume: it takes changes, and pulling
    /// it out during a rename does not lose a folder.
    fn volume_can_be_completed(&self, volume: &RegisteredVolume, root: &Path) -> Attempt<()> {
        self.volumes.changeable_root(&volume.volume_id)?;
        let facts = self.volumes.facts(root);
        if !keeps_renamed_folders(&facts) {
            return held_back(
                VolumeRefusalCode::UnsafeRename,
                format!(
                    "{} is formatted with {}, which can lose a folder that is renamed while the \
                     drive is pulled out, so Pumas does not change it by itself. Moving the \
                     model to {PRIMARY_VOLUME_LABEL} and back copies it safely",
                    volume.label,
                    facts
                        .name
                        .as_deref()
                        .unwrap_or("a filesystem Pumas does not recognise"),
                ),
            );
        }
        Ok(())
    }

    /// Prove that the model can be completed, without changing anything.
    fn check_model_of_v0_9(
        &self,
        volume: &RegisteredVolume,
        root: &Path,
        model_id: &str,
        model_dir: &Path,
        payload_id: &str,
    ) -> Attempt<PayloadManifest> {
        let label = &volume.label;
        let failed = |error: PumasError| {
            NotNow::HeldBack(VolumeRefusal::new(
                VolumeRefusalCode::CopyFailed,
                error.to_string(),
            ))
        };
        let journaled = self
            .volumes
            .journals
            .list()
            .map_err(failed)?
            .iter()
            .any(|journal| journal.model_id == model_id || journal.payload_id == payload_id);
        if journaled || self.volumes.running_move(model_id).is_some() {
            return held_back(
                VolumeRefusalCode::MoveInProgress,
                format!("a move of {model_id} is not finished"),
            );
        }
        if self.index.home_of(model_id).map_err(failed)?.is_some() {
            return held_back(
                VolumeRefusalCode::ModelExistsOnVolume,
                format!("{model_id} is at home on a volume, but some of its links lead elsewhere"),
            );
        }
        let copy = PlacedCopy::Payload(payload_id.to_string());
        if placed_links(model_dir)
            .iter()
            .any(|(_, target)| !copy.holds(target))
        {
            return held_back(
                VolumeRefusalCode::SplitPlacement,
                format!("the files of {model_id} are in more than one folder on {label}"),
            );
        }
        let users = self.users_of_copy(model_id, &copy).map_err(failed)?;
        if !users.is_empty() {
            return held_back(
                VolumeRefusalCode::ModelExistsOnVolume,
                format!(
                    "{model_id} and {} use the same files on {label}. Move one of them to \
                     {PRIMARY_VOLUME_LABEL} to give it its own",
                    users.join(", ")
                ),
            );
        }
        let folder = copy.dir(root);
        let differs = |reason: String| held_back(VolumeRefusalCode::FilesDiffer, reason);
        if !std::fs::symlink_metadata(&folder).is_ok_and(|metadata| metadata.is_dir()) {
            return differs(format!("the folder of {model_id} is not on {label}"));
        }
        let manifest = match self.volumes.journals.read_manifest(payload_id) {
            Ok(Some(manifest)) if manifest.volume_id == volume.volume_id => manifest,
            Ok(_) => {
                return differs(format!(
                    "the record of the files of {model_id} on {label} is missing"
                ))
            }
            Err(error) => {
                return differs(format!(
                    "the record of the files of {model_id} on {label} cannot be read: {error}"
                ))
            }
        };
        if self.payload_record(&folder).as_deref() != Some(payload_id) {
            return differs(format!(
                "the folder of {model_id} on {label} does not have its record"
            ));
        }
        for file in &manifest.files {
            match std::fs::symlink_metadata(folder.join(&file.relative)) {
                Ok(metadata) if metadata.is_file() && metadata.len() == file.size => {}
                Ok(metadata) if metadata.is_file() => {
                    return differs(format!(
                        "{} of {model_id} has {} bytes on {label}, and {} were recorded",
                        file.relative.display(),
                        metadata.len(),
                        file.size
                    ))
                }
                _ => {
                    return differs(format!(
                        "{} of {model_id} is missing on {label}",
                        file.relative.display()
                    ))
                }
            }
        }
        if let Some(refusal) = self.home_is_taken(model_id, label, root).map_err(failed)? {
            return Err(refusal.into());
        }
        let read = |dir: &Path| {
            ModelFiles::read(dir).map_err(|error| failed(PumasError::io_with_path(error, dir)))
        };
        let (here, there) = (read(model_dir)?, read(&folder)?);
        if here.unfinished || there.unfinished {
            return held_back(
                VolumeRefusalCode::MoveInProgress,
                format!("a download into {model_id} is not finished"),
            );
        }
        // A file someone put beside the weights under the name of one of the
        // model's stays what it is.
        let settled = Settled::read(&self.library_root, payload_id);
        for (relative, weight) in &here.regular {
            if !weight
                && there.regular.contains_key(relative)
                && !settled.left_at_home(relative, &folder)
                && !crate::model_library::volumes::homes::same_content(
                    &model_dir.join(relative),
                    &folder.join(relative),
                    &CopyControl::default(),
                )
                .map_err(failed)?
            {
                return differs(format!(
                    "{} of {model_id} on {label} is another file than the one in the library",
                    relative.display()
                ));
            }
        }
        let needed = here
            .regular
            .iter()
            .filter(|(relative, weight)| !**weight && !there.regular.contains_key(*relative))
            .filter_map(|(relative, _)| std::fs::metadata(model_dir.join(relative)).ok())
            .map(|metadata| metadata.len())
            .sum::<u64>();
        if let Some(refusal) = insufficient_space(root, needed + DATABASE_BYTES, label) {
            return Err(refusal.into());
        }
        Ok(manifest)
    }

    /// The five steps of ADR 0019 §9. Each can be repeated.
    /// The folder is renamed only while it has nothing but the files of
    /// `only`, when that is given.
    fn complete_checked(
        &self,
        volume: &RegisteredVolume,
        journal: &mut MoveJournal,
        only: Option<&FreshDownload>,
    ) -> Result<()> {
        let model_id = journal.model_id.clone();
        let root = journal.volume_root.clone();
        let folder = PlacedCopy::Payload(journal.payload_id.clone()).dir(&root);
        let _drive = self.volumes.hold_drive(&root)?;
        let library = self.open_volume_library(volume, &root)?;
        self.volumes.journals.write(journal)?;
        self.volumes.stop("migrate: started")?;

        let mut settled = Settled::read(&self.library_root, &journal.payload_id);
        // A person may have edited one since it was checked.
        let aside = replaced_dir(&self.library_root, &model_id);
        complete(&journal.model_dir, &folder, &mut settled, Some(&aside))?;
        self.write_home_details(&model_id, &journal.model_dir, &folder)?;
        settled.hash_later(journal.files.iter().map(|file| file.relative.clone()));
        settled.write(&self.library_root, &journal.payload_id)?;
        sync_tree(&folder)?;
        self.volumes.stop("migrate: small files copied")?;

        // From here on, edits of the model are refused.
        journal.phase = JournalPhase::Switching;
        self.volumes.journals.write(journal)?;
        journal.records = Some(self.index.copy_records_to(
            &model_id,
            &journal.volume_id,
            &library,
        )?);
        self.volumes.journals.write(journal)?;
        self.volumes.stop("migrate: records copied")?;

        make_parents(&root, &model_id)?;
        {
            // New loads wait until the links are right again.
            let _loads = self.volumes.hold_loads();
            let home = home_dir(&root, &model_id);
            if let Some(fresh) = only {
                if !fresh
                    .is_all_of(&journal.model_dir, &folder)
                    .unwrap_or(false)
                {
                    return Err(PumasError::VolumeRefused {
                        code: VolumeRefusalCode::UnsafeRename,
                        reason: format!(
                            "a file of {model_id} was written or added while it was given its \
                             home, and {} can lose a folder that is renamed",
                            volume.label
                        ),
                    });
                }
            }
            rename_folder(&folder, &home)?;
            self.require_home_in_place(journal, &home)?;
            self.volumes.stop("migrate: folder renamed")?;
            self.finish_links(journal)?;
        }
        self.finish_completing(journal)
    }

    /// Point the main drive's links at the home. The home's folder is in
    /// place.
    fn finish_links(&self, journal: &MoveJournal) -> Result<()> {
        let old = PlacedCopy::Payload(journal.payload_id.clone());
        let home = home_dir(&journal.volume_root, &journal.model_id);
        for (link, target) in placed_links(&journal.model_dir) {
            if old.holds(&target) {
                replace_with_symlink(
                    &journal.model_dir.join(&link),
                    &home.join(&target.relative),
                    &journal.move_id,
                )?;
                self.volumes.stop("migrate: a link replaced")?;
            }
        }
        Ok(())
    }

    fn finish_completing(&self, journal: &MoveJournal) -> Result<()> {
        self.enter_home_of(journal, &volume_library(&journal.volume_root))?;
        self.volumes.stop("migrate: home entered")?;
        self.volumes.journals.remove(&journal.move_id)?;
        let home = self.index.home_of(&journal.model_id)?;
        if let Some(home) = home {
            // What someone put beside the weights is part of the model now.
            // Every reading of the volume does this too.
            if let Err(error) =
                self.settle_home(&home, &journal.volume_root, Use::Written, false, None)
            {
                tracing::warn!(model_id = journal.model_id, %error, "The files of a model were not compared with its volume");
            }
        }
        Ok(())
    }

    /// Nothing about the model changed. Remove what an attempt left in the
    /// volume's database, then its journal. The small files stay beside the
    /// weights for the next attempt.
    fn forget_attempt(&self, journal: &MoveJournal) -> Result<()> {
        let library = volume_library(&journal.volume_root);
        if VolumeIndex::exists(&library) && self.index.has_homes_schema()? {
            self.index
                .remove_home_records(&journal.model_id, &journal.volume_id, &library)?;
        }
        self.require_gone(journal, &home_dir(&journal.volume_root, &journal.model_id))?;
        self.volumes.journals.remove(&journal.move_id)
    }

    /// Go on with a model whose completion stopped. Its volume is connected.
    pub(super) fn recover_completing(&self, journal: &MoveJournal) -> Result<()> {
        let home = home_dir(&journal.volume_root, &journal.model_id);
        if self.payload_record(&home).as_deref() == Some(journal.payload_id.as_str()) {
            {
                let _loads = self.volumes.hold_loads();
                self.finish_links(journal)?;
            }
            self.finish_completing(journal)?;
            self.after_switch(&journal.model_id);
            return Ok(());
        }
        let folder = PlacedCopy::Payload(journal.payload_id.clone()).dir(&journal.volume_root);
        if !folder.is_dir() {
            return Err(PumasError::Other(format!(
                "the files of {} are neither in {} nor in {}",
                journal.model_id,
                folder.display(),
                home.display()
            )));
        }
        self.forget_attempt(journal)
    }

    fn why_not_completed(&self, journal: &MoveJournal, error: &PumasError) -> VolumeRefusal {
        let model_id = &journal.model_id;
        if home_dir(&journal.volume_root, model_id).is_dir() {
            return VolumeRefusal::new(
                VolumeRefusalCode::MoveInProgress,
                format!(
                    "the folder of {model_id} has its new name, but the library could not be \
                     switched to it ({error}). Pumas goes on with it by itself"
                ),
            );
        }
        if let Err(reason) = self.volume_still_online(journal) {
            return VolumeRefusal::new(VolumeRefusalCode::VolumeOffline, reason);
        }
        if is_volume_refusal(error) {
            if let Err(refusal) = self.volumes.changeable_root(&journal.volume_id) {
                return refusal;
            }
        }
        let (code, reason) = self.copy_failure(journal, error);
        VolumeRefusal::new(code, reason)
    }

    /// Hash one file that was renamed with its folder and not read then, and
    /// compare it with its record. `false` when none is left. A difference is
    /// only reported. A file that cannot be read goes into `unread`, and is
    /// passed over while it is there.
    pub(crate) fn hash_next_file(
        &self,
        control: &CopyControl,
        unread: &mut HashSet<PathBuf>,
    ) -> Result<bool> {
        for home in self.index.homes()? {
            let Some(payload_id) = home.payload_id.as_deref() else {
                continue;
            };
            let Some(root) = self.online_root(&home.volume_id)? else {
                continue;
            };
            let folder = home_dir(&root, &home.model_id);
            let settled = Settled::read(&self.library_root, payload_id);
            for relative in settled.to_hash() {
                let path = folder.join(relative);
                if unread.contains(&path) {
                    continue;
                }
                let hashed = match hash_file(&path, control) {
                    Ok(hashed) => hashed,
                    Err(CopyError::Cancelled) => return Ok(false),
                    // The drive went away, or cannot read the file.
                    Err(error) => {
                        let error = crate::model_library::volumes::homes::copy_problem(error);
                        tracing::warn!(model_id = home.model_id, %error, "A model file on a library volume could not be read");
                        unread.insert(path);
                        continue;
                    }
                };
                self.note_hash(&home, payload_id, relative, &hashed)?;
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn note_hash(
        &self,
        home: &ModelHome,
        payload_id: &str,
        relative: &Path,
        hashed: &str,
    ) -> Result<()> {
        let recorded = self
            .volumes
            .journals
            .read_manifest(payload_id)?
            .and_then(|manifest| manifest.file(relative).cloned());
        let differs = recorded.is_some_and(|file| file.sha256 != hashed);
        if differs {
            tracing::warn!(
                model_id = home.model_id,
                file = %relative.display(),
                "A model file on a library volume does not match the hash recorded for it"
            );
        }
        let _homes = lock(&self.volumes.homes_lock);
        let mut settled = Settled::read(&self.library_root, payload_id);
        settled.hashed(relative, differs);
        settled.write(&self.library_root, payload_id)?;
        if differs {
            // Read again, so that it is in the report.
            lock(&self.volumes.readings).remove(&home.volume_id);
            self.volumes.changed.notify_one();
        }
        Ok(())
    }

    fn online_root(&self, volume_id: &str) -> Result<Option<PathBuf>> {
        let registry = self.volumes.registry();
        Ok(registry.find(volume_id)?.and_then(|volume| {
            registry
                .resolve(&volume)
                .online_root()
                .map(Path::to_path_buf)
        }))
    }
}
