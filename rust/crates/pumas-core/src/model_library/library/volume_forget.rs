//! Forgetting a volume whose drive is not coming back (ADR 0019 §3).
//!
//! It starts with a warning that lists what goes, and goes on only with the
//! confirmation of that very list. Then, in this order:
//!
//! 1. Unfinished moves that wait for the volume are settled with what is on
//!    the main drive. A copy from the volume can be the last one: finished
//!    ones take their places, and what is in doubt is kept beside the model.
//! 2. The records and small files of the models that are only on the volume
//!    are saved under `.pumas-volumes/forgotten/`. Then each is deleted here,
//!    after what was written since was saved too.
//! 3. Models that have files elsewhere stay with those, without their links
//!    into the volume. They get these back when the volume does not leave.
//! 4. The registration is removed.
//!
//! The volume stays registered until the last step, so an interrupted
//! forgetting is repeated, or undone by connecting the drive: its homes decide
//! again, and models that were already removed are added again. Only between
//! the last two steps, which follow each other at once, its copy of a model
//! that stays would be a second one. A model that v0.9.0 placed there and that
//! was never completed has no records on the volume. When Pumas is killed and
//! the drive then comes back, the files of such a model are reported, and its
//! details are where they were saved. Nothing on the volume is written, and
//! every step stops when it is connected.

use super::volume_homes::{being_switched, change_refusal};
use super::*;
use crate::index::ModelHome;
use crate::model_library::volumes::homes::{self, exists, replaced_dir, take_name};
use crate::model_library::volumes::{
    ForgetVolumeOutcome, ForgottenVolume, KeptModel, VolumeOfflineCategory, VolumeOfflineCode,
    FORGOTTEN_DIR, LIBRARY_STATE_DIR,
};
use crate::platform::platform_display_path;
use sha2::{Digest, Sha256};
use std::future::Future;

/// How long forgetting waits for other work on the library.
const WAIT_FOR_LIBRARY: Duration = Duration::from_secs(30);

/// What forgetting a volume does.
struct Forgetting {
    volume: RegisteredVolume,
    removed: Vec<String>,
    kept: Vec<KeptModel>,
    /// Where the removed models are saved.
    saved: PathBuf,
}

/// What the models that stay had of the volume.
#[derive(Default)]
struct LetGo {
    /// Links and where they led.
    links: Vec<(PathBuf, PathBuf)>,
    homes: Vec<ModelHome>,
}

/// The volume, the models that go with it and the ones that stay.
type Plan = (RegisteredVolume, Vec<String>, Vec<KeptModel>);
type Prepared = std::result::Result<Forgetting, ForgetVolumeOutcome>;

impl ModelLibrary {
    /// Forget a volume whose drive is not coming back.
    pub async fn forget_library_volume(
        &self,
        volume_id: &str,
        confirmation: Option<String>,
    ) -> Result<ForgetVolumeOutcome> {
        self.forget_library_volume_with(volume_id, confirmation, |model_id, forgotten| {
            let library = self.clone();
            async move {
                library
                    .delete_model_forgetting(&model_id, true, None, Some(forgotten))
                    .await
            }
        })
        .await
    }

    /// As [`Self::forget_library_volume`]; `delete` deletes one model here
    /// and nothing of it on the volume.
    pub(crate) async fn forget_library_volume_with<Delete, Deleted>(
        &self,
        volume_id: &str,
        confirmation: Option<String>,
        delete: Delete,
    ) -> Result<ForgetVolumeOutcome>
    where
        Delete: Fn(String, ForgottenVolume) -> Deleted,
        Deleted: Future<Output = Result<()>>,
    {
        let library = self.clone();
        let id = volume_id.to_string();
        let prepared = self
            .store_lifetime
            .spawn_blocking(move || library.prepare_forgetting(&id, confirmation.as_deref()))
            .await
            .map_err(join_error("prepare forgetting a library volume"))??;
        let forgetting = match prepared {
            Ok(forgetting) => forgetting,
            Err(answer) => return Ok(answer),
        };
        let mut failed = BTreeMap::new();
        // For all models together, so that the answer does not come too late.
        let mut waited = Duration::ZERO;
        for model_id in &forgetting.removed {
            let deleted = loop {
                let forgotten = ForgottenVolume {
                    volume_id: volume_id.to_string(),
                    saved: forgetting.saved.clone(),
                };
                match delete(model_id.clone(), forgotten).await {
                    Err(PumasError::DownloadRootBusy) if self.may_wait(waited) => {
                        tokio::time::sleep(SWITCH_RETRY).await;
                        waited += SWITCH_RETRY;
                    }
                    deleted => break deleted,
                }
            };
            if let Err(error) = deleted {
                tracing::warn!(model_id, %error, "A model of a forgotten volume was not removed");
                failed.insert(model_id.clone(), error.to_string());
            }
            self.volumes.stop("forget: model removed")?;
        }
        let library = self.clone();
        self.store_lifetime
            .spawn_blocking(move || library.finish_forgetting(forgetting, &failed))
            .await
            .map_err(join_error("forget a library volume"))?
    }

    fn may_wait(&self, waited: Duration) -> bool {
        waited < WAIT_FOR_LIBRARY && !self.volumes.closing.cancelled()
    }

    /// Do `work` while nothing else writes the library, waiting for it.
    fn when_free<T>(&self, work: impl FnOnce() -> Result<T>) -> Result<T> {
        let authority = self.mutation_authority()?;
        let asked_at = Instant::now();
        let _grant = loop {
            match authority.root().try_acquire_execution_grant() {
                Err(PumasError::DownloadRootBusy) if self.may_wait(asked_at.elapsed()) => {
                    std::thread::sleep(SWITCH_RETRY);
                }
                grant => break grant?,
            }
        };
        if self.volumes.closing.cancelled() {
            return Err(change_refusal("Pumas is closing"));
        }
        let _homes = lock(&self.volumes.homes_lock);
        work()
    }

    /// Why a volume cannot be forgotten now. `None` when it is away.
    pub(super) fn forget_refusal(&self, volume_id: &str) -> Result<Option<VolumeRefusal>> {
        let registry = self.volumes.registry();
        let Some(volume) = registry.find(volume_id)? else {
            return Ok(Some(VolumeRefusal::new(
                VolumeRefusalCode::VolumeNotFound,
                format!("no registered volume has the id {volume_id}"),
            )));
        };
        let label = &volume.label;
        let connected =
            |why: String| Some(VolumeRefusal::new(VolumeRefusalCode::VolumeConnected, why));
        // Every place its filesystem is at: it can be connected at another one
        // and be unusable there.
        for (root, resolution) in registry.resolve_everywhere(&volume) {
            match resolution {
                VolumeResolution::Online { .. } => {
                    return Ok(connected(format!(
                        "{label} is connected. Only a drive that is gone for good is forgotten. \
                         Move its models to {PRIMARY_VOLUME_LABEL}, or delete them, and then \
                         remove the volume"
                    )))
                }
                VolumeResolution::Offline { code, reason }
                    if code.category() == VolumeOfflineCategory::Unusable =>
                {
                    return Ok(connected(format!(
                        "{label} seems to be connected, but cannot be used: {reason}. To forget it \
                         anyway, disconnect its drive first"
                    )))
                }
                // Only the marker is lost, and the models are still there.
                VolumeResolution::Offline {
                    code: VolumeOfflineCode::MarkerMissing,
                    ..
                } if exists(&root.join(VOLUME_STATE_DIR)) => {
                    return Ok(connected(format!(
                        "{} still holds files of {label}, although its marker is missing. Add that \
                         folder again to use them",
                        platform_display_path(&root)
                    )))
                }
                // Its files on another drive, such as a restored backup.
                VolumeResolution::Offline {
                    code: VolumeOfflineCode::DifferentFilesystem,
                    ..
                } if VolumeRegistry::is_marked(&root, volume_id) => {
                    return Ok(connected(format!(
                        "{} holds a copy of {label} on another drive. Add that folder again to use \
                         it",
                        platform_display_path(&root)
                    )))
                }
                VolumeResolution::Offline { .. } => {}
            }
        }
        Ok(None)
    }

    /// Everything up to deleting the models, or the answer when it ends here.
    fn prepare_forgetting(&self, volume_id: &str, confirmation: Option<&str>) -> Result<Prepared> {
        // The question needs no lock: it is asked again when the answer to it
        // has changed.
        if let Err(answer) = self.confirmed_plan(volume_id, confirmation)? {
            return Ok(Err(answer));
        }
        self.when_free(|| self.settle_for_forgetting(volume_id, confirmation))
    }

    /// Settle what waits for the volume. The caller holds the library.
    fn settle_for_forgetting(
        &self,
        volume_id: &str,
        confirmation: Option<&str>,
    ) -> Result<Prepared> {
        let (_, agreed, mut kept) = match self.confirmed_plan(volume_id, confirmation)? {
            Ok(plan) => plan,
            Err(answer) => return Ok(Err(answer)),
        };
        let mut notes = BTreeMap::new();
        for journal in self.volumes.journals.list()? {
            if journal.volume_id == volume_id {
                if let Some(refusal) = self.forget_refusal(volume_id)? {
                    return Ok(Err(refusal.into()));
                }
                let aside = self.settle_without_volume(&journal)?;
                if !aside.is_empty() {
                    notes.insert(journal.model_id.clone(), aside.join("; "));
                }
                self.volumes.stop("forget: move settled")?;
            }
        }
        // Settling them can leave a model with other files than it had. One
        // that was to stay is never removed without asking again.
        let (volume, removed, kept_now) = match self.plan_forgetting(volume_id)? {
            Ok(plan) => plan,
            Err(refusal) => return Ok(Err(refusal.into())),
        };
        if removed.iter().any(|model_id| !agreed.contains(model_id)) {
            return self.confirmed_plan(volume_id, None).map(|answer| {
                Err(answer.expect_err("nothing is confirmed without a confirmation"))
            });
        }
        kept.extend(
            kept_now
                .into_iter()
                .filter(|model| agreed.contains(&model.model_id)),
        );
        for model in &mut kept {
            if let Some(note) = notes.remove(&model.model_id) {
                model.reason = format!("{}. {note}", model.reason);
            }
        }
        let saved_at = chrono::Utc::now().format("%Y%m%dT%H%M%S%3fZ").to_string();
        // One folder for each volume holds what all attempts saved.
        let saved = self.forgotten_dir().join(volume_id).join(saved_at);
        for model_id in &removed {
            if let Err(error) = self.save_forgotten(model_id, &saved) {
                // Nothing was removed yet, and trying again saves all anew.
                let _ = remove_dir_if_present(&saved);
                let _ = std::fs::remove_dir(saved_for(&saved));
                return Err(error);
            }
            self.volumes.stop("forget: model saved")?;
        }
        Ok(Ok(Forgetting {
            saved,
            volume,
            removed,
            kept,
        }))
    }

    /// Let go of the volume after its models were deleted, except the `failed`
    /// ones. The caller holds nothing.
    fn finish_forgetting(
        &self,
        forgetting: Forgetting,
        failed: &BTreeMap<String, String>,
    ) -> Result<ForgetVolumeOutcome> {
        // Those that did go are not told otherwise.
        let gone = forgetting.removed.len() - failed.len();
        let refused = |VolumeRefusal { code, reason }| {
            let reason = match gone {
                0 => reason,
                _ => format!(
                    "{reason}. {gone} model(s) already left the library; their details are saved in {}",
                    platform_display_path(saved_for(&forgetting.saved))
                ),
            };
            ForgetVolumeOutcome::Refused { code, reason }
        };
        let volume = &forgetting.volume;
        if !failed.is_empty() {
            let failed: Vec<_> = failed
                .iter()
                .map(|(model_id, error)| format!("{model_id}: {error}"))
                .collect();
            return Ok(refused(VolumeRefusal::new(
                VolumeRefusalCode::VolumeInUse,
                format!(
                    "{} of {} model(s) of {} could not be removed, so it stays in the list ({}). \
                     Try again when the reason is gone",
                    failed.len(),
                    forgetting.removed.len(),
                    volume.label,
                    failed.join("; ")
                ),
            )));
        }
        let let_go = self.when_free(|| {
            let kept_now = match self.plan_forgetting(&volume.volume_id)? {
                Ok((_, removed, kept)) if removed.is_empty() => kept,
                Ok(_) => {
                    return refusal(
                        VolumeRefusalCode::VolumeInUse,
                        format!(
                        "the models of {} changed meanwhile, so it stays in the list. Try again",
                        volume.label
                    ),
                    )
                }
                Err(refused) => return Ok(Err(refused)),
            };
            let mut undo = LetGo::default();
            let mut done = self.let_go(&volume.volume_id, &kept_now, &mut undo);
            if !matches!(done, Ok(Ok(()))) {
                if matches!(self.volumes.registry().find(&volume.volume_id), Ok(None)) {
                    tracing::warn!(
                        ?done,
                        "A volume left the list, but not all that follows worked"
                    );
                    done = Ok(Ok(()));
                } else {
                    self.undo_letting_go(&undo);
                }
            }
            for model in &kept_now {
                self.after_switch(&model.model_id);
            }
            done
        });
        match let_go {
            Ok(Ok(())) => {}
            Ok(Err(refusal)) => return Ok(refused(refusal)),
            Err(error) if gone == 0 => return Err(error),
            Err(error) => {
                return Ok(refused(VolumeRefusal::new(
                    VolumeRefusalCode::VolumeInUse,
                    format!("{} stays in the list for now: {error}", volume.label),
                )))
            }
        }
        self.volumes.changed.notify_one();
        Ok(ForgetVolumeOutcome::Forgotten {
            volume_id: volume.volume_id.clone(),
            // An earlier attempt may have saved all of them.
            saved_to: exists(saved_for(&forgetting.saved))
                .then(|| platform_display_path(saved_for(&forgetting.saved))),
            removed: forgetting.removed,
            kept: forgetting.kept,
        })
    }

    /// The plan, when `confirmation` was given for it. Otherwise the question.
    fn confirmed_plan(
        &self,
        volume_id: &str,
        confirmation: Option<&str>,
    ) -> Result<std::result::Result<Plan, ForgetVolumeOutcome>> {
        let (volume, removed, kept) = match self.plan_forgetting(volume_id)? {
            Ok(plan) => plan,
            Err(refusal) => return Ok(Err(refusal.into())),
        };
        let asked = confirmation_of(volume_id, &removed, &kept);
        if confirmation == Some(&asked) {
            return Ok(Ok((volume, removed, kept)));
        }
        Ok(Err(ForgetVolumeOutcome::NeedsConfirmation {
            volume_id: volume_id.to_string(),
            confirmation: asked,
            warning: warning(&volume, &removed, &kept, &self.forgotten_dir()),
            removed,
            kept,
        }))
    }

    /// Where the details of forgotten models are saved.
    pub(super) fn forgotten_dir(&self) -> PathBuf {
        self.library_root
            .join(LIBRARY_STATE_DIR)
            .join(FORGOTTEN_DIR)
    }

    /// Fail when a model has files elsewhere than on the volume that is being
    /// forgotten, or the volume is connected: then it is not deleted.
    pub(super) fn require_only_on_forgotten(&self, model_id: &str, volume_id: &str) -> Result<()> {
        if let Some(refusal) = self.forget_refusal(volume_id)? {
            return Err(change_refusal(refusal.reason));
        }
        let registered = self.volumes.registry().load()?;
        let journals = self.volumes.journals.list()?;
        match self.kept_elsewhere(model_id, volume_id, &registered, &journals)? {
            Some(reason) => Err(change_refusal(format!("{model_id} is kept: {reason}"))),
            None => Ok(()),
        }
    }

    /// Which models go with the volume and which stay.
    fn plan_forgetting(&self, volume_id: &str) -> Result<std::result::Result<Plan, VolumeRefusal>> {
        if let Some(refusal) = self.forget_refusal(volume_id)? {
            return Ok(Err(refusal));
        }
        let registry = self.volumes.registry();
        let registered = registry.load()?;
        let Some(volume) = registered
            .iter()
            .find(|volume| volume.volume_id == volume_id)
        else {
            return refusal(
                VolumeRefusalCode::VolumeNotFound,
                format!("no registered volume has the id {volume_id}"),
            );
        };
        if self.volumes.running_on_volume(volume_id) {
            return refusal(
                VolumeRefusalCode::VolumeInUse,
                format!(
                    "a model is being moved to or from {}; wait for it or cancel it first",
                    volume.label
                ),
            );
        }
        if let Some(refusal) = self.downloads_to(volume)? {
            return Ok(Err(refusal));
        }
        let journals = self.volumes.journals.list()?;
        let mut models = self.models_on_volume(volume_id, &registered)?;
        models.extend(
            journals
                .iter()
                .filter(|journal| journal.volume_id == volume_id && !journal.model_deleted)
                .map(|journal| journal.model_id.clone()),
        );
        let (mut removed, mut kept) = (Vec::new(), Vec::new());
        for model_id in models {
            if journals.iter().any(|journal| {
                journal.model_id == model_id
                    && journal.volume_id != volume_id
                    && blocks_model(journal)
            }) {
                return Ok(Err(being_switched(&model_id)));
            }
            if self.index.get(&model_id)?.is_none() {
                continue;
            }
            match self.kept_elsewhere(&model_id, volume_id, &registered, &journals)? {
                Some(reason) => kept.push(KeptModel { model_id, reason }),
                None => removed.push(model_id),
            }
        }
        Ok(Ok((volume.clone(), removed, kept)))
    }

    /// What a model has besides its files on the volume, when it has any
    /// weight or link there. Small files alone are saved, not kept in use.
    fn kept_elsewhere(
        &self,
        model_id: &str,
        volume_id: &str,
        registered: &[RegisteredVolume],
        journals: &[MoveJournal],
    ) -> Result<Option<String>> {
        let main = self.library_root.join(model_id);
        for journal in journals {
            if journal.model_id == model_id
                && journal.volume_id != volume_id
                && journal.kind.direction().is_some()
                && !journal.model_deleted
            {
                // Deleting the model would remove it there.
                if let Some(place) = self.where_a_move_left_files(journal, registered) {
                    return Ok(Some(format!(
                        "an unfinished move left a copy of its files {place}"
                    )));
                }
            }
            if journal.model_id != model_id
                || journal.volume_id != volume_id
                || journal.kind != JournalKind::ToPrimary
                || journal.model_deleted
            {
                continue;
            }
            if journal.phase != JournalPhase::Copying {
                return Ok(Some(format!(
                    "its files were already copied to {PRIMARY_VOLUME_LABEL}, to {}",
                    platform_display_path(&main)
                )));
            }
            let staging = self.volumes.journals.primary_staging(&journal.move_id);
            if !staging.is_dir() {
                continue;
            }
            let (finished, unsure) = self.copied_back(journal, &staging)?;
            if finished.len() + unsure.len() > 0 {
                return Ok(Some(format!(
                    "{} of its files were already copied to {PRIMARY_VOLUME_LABEL}. Pumas keeps \
                     them in {}. Files that are only on the volume go with it",
                    finished.len() + unsure.len(),
                    platform_display_path(&main)
                )));
            }
        }
        if let Some(home) = self.index.home_of(model_id)? {
            if home.volume_id != volume_id {
                return Ok(Some("it is on another volume".into()));
            }
        }
        // Such as a copy of a move back that may be cut off. The model stays,
        // so that a person who looks for its files is led to them.
        let aside = replaced_dir(&self.library_root, model_id);
        if exists(&aside) {
            let files = ModelFiles::read(&aside)
                .map_err(|error| PumasError::io_with_path(error, &aside))?;
            if files.regular.values().any(|weight| *weight) {
                return Ok(Some(format!(
                    "copies of its files that are not in use are kept in {}",
                    platform_display_path(&aside)
                )));
            }
        }
        if !exists(&main) {
            return Ok(None);
        }
        let files =
            ModelFiles::read(&main).map_err(|error| PumasError::io_with_path(error, &main))?;
        if files.unfinished {
            return Ok(Some("a download into it is not finished".into()));
        }
        let weights = files.regular.values().filter(|weight| **weight).count();
        if weights > 0 {
            return Ok(Some(format!(
                "{weights} of its model files are on {PRIMARY_VOLUME_LABEL}"
            )));
        }
        let elsewhere = files
            .placed
            .iter()
            .any(|(relative, target)| !self.leads_to_lost(target, relative, volume_id, registered));
        if elsewhere || !files.foreign.is_empty() {
            return Ok(Some("it links to files in other places".into()));
        }
        Ok(None)
    }

    /// Where an unfinished move has, or may have, model files: on their way
    /// back from its volume, or there.
    fn where_a_move_left_files(
        &self,
        journal: &MoveJournal,
        registered: &[RegisteredVolume],
    ) -> Option<String> {
        let has_weights = |folder: &Path| {
            exists(folder)
                && ModelFiles::read(folder)
                    .map_or(true, |files| files.regular.values().any(|weight| *weight))
        };
        let back = self.volumes.journals.primary_staging(&journal.move_id);
        if has_weights(&back) {
            return Some(format!("in {}", platform_display_path(&back)));
        }
        let volume = registered
            .iter()
            .find(|volume| volume.volume_id == journal.volume_id)?;
        let on_volume = Some(format!("on {}", volume.label));
        let resolution = self.volumes.registry().resolve(volume);
        let Some(root) = resolution.online_root() else {
            return on_volume;
        };
        let here = MoveJournal {
            volume_root: root.to_path_buf(),
            ..journal.clone()
        };
        [here.volume_staging(), here.copy_dir()]
            .iter()
            .any(|folder| has_weights(folder))
            .then_some(on_volume)
            .flatten()
    }

    /// Settle a move or a cleanup that waits for a volume that is gone, with
    /// what is on the main drive. Returns where copies are that did not get
    /// their places in the model.
    fn settle_without_volume(&self, journal: &MoveJournal) -> Result<Vec<String>> {
        let mut aside = Vec::new();
        let staging = self.volumes.journals.primary_staging(&journal.move_id);
        if journal.kind == JournalKind::ToPrimary && staging.is_dir() {
            if journal.phase != JournalPhase::Cleaning && !journal.model_deleted {
                aside = self.use_finished_copies(journal, &staging)?;
            }
            // Finished copies have all left it. What stays was cut off, or
            // belongs to a model that a person deleted.
            remove_dir_if_present(&staging)?;
        }
        tracing::warn!(
            model_id = journal.model_id,
            volume_id = journal.volume_id,
            kind = ?journal.kind,
            phase = ?journal.phase,
            "Settling unfinished work of a forgotten volume; its files there stay as they are"
        );
        self.volumes.journals.remove(&journal.move_id)?;
        self.after_switch(&journal.model_id);
        Ok(aside)
    }

    /// Put the finished copies of a move back in place of the links to the
    /// volume. One whose place is taken, or that may be cut off, is kept
    /// beside the model, and told.
    fn use_finished_copies(&self, journal: &MoveJournal, staging: &Path) -> Result<Vec<String>> {
        let aside = replaced_dir(&self.library_root, &journal.model_id);
        let mut told = Vec::new();
        let (mut finished, unsure) = self.copied_back(journal, staging)?;
        let manifest = self.volumes.journals.read_manifest(&journal.payload_id)?;
        // Where the links to the files it copied lead. The volume may have been
        // connected at another place since the move.
        let mut roots = vec![journal.volume_root.clone()];
        if let Some(volume) = self.volumes.registry().find(&journal.volume_id)? {
            roots.push(volume.root);
        }
        let is_original = |target: &PlacedTarget, file: &ManifestFile| {
            roots
                .iter()
                .any(|root| same_path(&target.path(), &journal.copy().dir(root).join(file.there())))
        };
        let mut in_doubt = Vec::new();
        for file in unsure {
            let known = manifest
                .as_ref()
                .and_then(|manifest| manifest.file(&file.relative));
            let whole = match known {
                Some(known) => {
                    match hash_file(&staging.join(&file.relative), &self.volumes.closing) {
                        Ok(hash) => hash == known.sha256,
                        // It says nothing about the file.
                        Err(_) if self.volumes.closing.cancelled() => {
                            return Err(change_refusal("Pumas is closing"))
                        }
                        Err(_) => false,
                    }
                }
                None => false,
            };
            if whole {
                finished.push(file);
            } else {
                in_doubt.push(file);
            }
        }
        let in_doubt = in_doubt.iter().map(|file| (file, false));
        for (file, whole) in finished.iter().map(|file| (file, true)).chain(in_doubt) {
            let copy = staging.join(&file.relative);
            let place = journal.model_dir.join(&file.relative);
            let free = std::fs::symlink_metadata(&place).map_or_else(
                |error| error.kind() == std::io::ErrorKind::NotFound,
                // A person may have linked another file there since.
                |_| placed_payload(&place).is_some_and(|target| is_original(&target, file)),
            );
            if whole && free && journal.model_dir.is_dir() {
                homes::require_real_folders(
                    &journal.model_dir,
                    file.relative.parent().unwrap_or(Path::new("")),
                )?;
                if let Some(parent) = place.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|error| PumasError::io_with_path(error, parent))?;
                }
                std::fs::rename(&copy, &place)
                    .map_err(|error| PumasError::io_with_path(error, &place))?;
                if let Some(parent) = place.parent() {
                    sync_dir(parent)?;
                }
                continue;
            }
            if place.is_file() && homes::same_content(&copy, &place, &self.volumes.closing)? {
                continue;
            }
            std::fs::create_dir_all(&aside)
                .map_err(|error| PumasError::io_with_path(error, &aside))?;
            let mut name = file.relative.clone().into_os_string();
            for count in 2_u64.. {
                if !exists(&aside.join(&name)) {
                    break;
                }
                name = file.relative.clone().into_os_string();
                name.push(format!(".{count}"));
            }
            take_name(&copy, &aside, Path::new(&name))?;
            let kept_at = aside.join(&name);
            tracing::warn!(
                model_id = journal.model_id,
                file = %kept_at.display(),
                whole,
                "A copied file did not get its place in the model; it is kept"
            );
            told.push(format!(
                "The copy of {} {}, so it is kept as {}",
                file.relative.display(),
                if whole {
                    "came back to a place that another file has"
                } else {
                    "may not be complete"
                },
                platform_display_path(&kept_at)
            ));
        }
        Ok(told)
    }

    /// Cut the models that stay loose from the volume and remove it from the
    /// list. The caller holds the library, and undoes what `undo` names unless
    /// all of it succeeded.
    fn let_go(
        &self,
        volume_id: &str,
        kept: &[KeptModel],
        undo: &mut LetGo,
    ) -> Result<std::result::Result<(), VolumeRefusal>> {
        // While its home is named here, a model gets its links again when the
        // volume is read.
        for model in kept {
            if let Some(refusal) = self.forget_refusal(volume_id)? {
                return Ok(Err(refusal));
            }
            self.cut_links(&model.model_id, volume_id, undo)?;
            self.volumes.stop("forget: model kept")?;
        }
        if let Some(refusal) = self.forget_refusal(volume_id)? {
            return Ok(Err(refusal));
        }
        for model in kept {
            if let Some(home) = self.index.home_of(&model.model_id)? {
                if home.volume_id == volume_id {
                    self.index.leave_home(&model.model_id)?;
                    undo.homes.push(home);
                }
            }
        }
        self.volumes.stop("forget: homes left")?;
        // It refuses when a model came to use the volume meanwhile, or when it
        // is connected.
        Ok(
            match self.unregister_library_volume_sync(volume_id, true)? {
                UnregisterVolumeOutcome::Refused { code, reason } => {
                    Err(VolumeRefusal::new(code, reason))
                }
                UnregisterVolumeOutcome::Unregistered { .. } => Ok(()),
            },
        )
    }

    /// Remove the links of a model into the volume.
    fn cut_links(&self, model_id: &str, volume_id: &str, undo: &mut LetGo) -> Result<()> {
        let registered = self.volumes.registry().load()?;
        let main = self.library_root.join(model_id);
        for (relative, target) in placed_links(&main) {
            if !self.leads_to_lost(&target, &relative, volume_id, &registered) {
                continue;
            }
            let link = main.join(&relative);
            let to = std::fs::read_link(&link)
                .map_err(|error| PumasError::io_with_path(error, &link))?;
            undo.links.push((link.clone(), to));
            remove_file_if_present(&link)?;
            if let Some(parent) = link.parent() {
                sync_dir(parent)?;
            }
        }
        Ok(())
    }

    /// Put back what [`Self::let_go`] took away: the volume stays in the list.
    fn undo_letting_go(&self, undo: &LetGo) {
        for home in &undo.homes {
            if let Err(error) = self.index.return_home(home) {
                tracing::error!(model_id = home.model_id, %error, "Could not enter a home again");
            }
        }
        for (link, to) in &undo.links {
            if exists(link) {
                continue;
            }
            if let Err(error) = replace_with_symlink(link, to, "forget") {
                tracing::error!(link = %link.display(), %error, "Could not put a link back");
            }
        }
    }

    /// Whether the link at `link`, relative to its model, leads to the volume
    /// that is gone. One that works, or that names the place of another volume,
    /// was put there by a person.
    pub(super) fn leads_to_lost(
        &self,
        target: &PlacedTarget,
        link: &Path,
        volume_id: &str,
        registered: &[RegisteredVolume],
    ) -> bool {
        let at_its_place = |lost: bool| {
            registered.iter().any(|volume| {
                (volume.volume_id == volume_id) == lost
                    && same_path(&volume.root, &target.volume_root)
            })
        };
        !target.path().exists()
            && (at_its_place(true) || !at_its_place(false))
            && self.volume_of_copy(target, link, registered).as_deref() == Some(volume_id)
    }

    /// Save the records and small files of a model that goes, laid out as on
    /// a volume, so that nothing a person recorded is lost for good. Again
    /// when the model is held for its deletion, with what was written since.
    pub(super) fn save_forgotten(&self, model_id: &str, saved: &Path) -> Result<()> {
        let library = volume_library(saved);
        std::fs::create_dir_all(&library)
            .map_err(|error| PumasError::io_with_path(error, &library))?;
        self.index.save_records_to(model_id, &library)?;
        let main = self.library_root.join(model_id);
        let folder = home_dir(saved, model_id);
        std::fs::create_dir_all(&folder)
            .map_err(|error| PumasError::io_with_path(error, &folder))?;
        let entries = exists(&main).then(|| WalkDir::new(&main).min_depth(1));
        for entry in entries.into_iter().flatten() {
            let entry = entry.map_err(|error| PumasError::Other(error.to_string()))?;
            if !entry.file_type().is_file() {
                continue;
            }
            let relative = entry
                .path()
                .strip_prefix(&main)
                .map_err(|error| PumasError::Other(error.to_string()))?;
            let target = folder.join(relative);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|error| PumasError::io_with_path(error, parent))?;
            }
            let in_place_of = match std::fs::symlink_metadata(&target) {
                Ok(_) if homes::same_content(entry.path(), &target, &self.volumes.closing)? => {
                    continue;
                }
                // It was written since it was saved, a moment ago.
                Ok(saved) => homes::InPlaceOf::File(homes::Stamp::of(&saved)),
                Err(_) => homes::InPlaceOf::Nothing,
            };
            homes::copy_file(&main, &folder, relative, in_place_of)?;
        }
        sync_tree(&folder)?;
        // The folders above are new too.
        let mut above = folder.parent();
        while let Some(folder) = above {
            sync_dir(folder)?;
            if folder == self.library_root {
                break;
            }
            above = folder.parent();
        }
        Ok(())
    }
}

/// The folder of all that was saved of a volume, of which `saved` is the
/// newest.
fn saved_for(saved: &Path) -> &Path {
    saved.parent().unwrap_or(saved)
}

/// Names what a person agreed to.
fn confirmation_of(volume_id: &str, removed: &[String], kept: &[KeptModel]) -> String {
    let mut hash = Sha256::new();
    let kept = kept.iter().map(|model| &model.model_id);
    for part in [volume_id, "removed"]
        .into_iter()
        .chain(removed.iter().map(String::as_str))
        .chain(["kept"])
        .chain(kept.map(String::as_str))
    {
        hash.update(part.as_bytes());
        hash.update([0]);
    }
    hex::encode(hash.finalize())
}

fn warning(
    volume: &RegisteredVolume,
    removed: &[String],
    kept: &[KeptModel],
    saved: &Path,
) -> String {
    let label = &volume.label;
    let mut text = format!(
        "Forget {label} only when its drive will not come back. To use it again some day, leave it \
         in the list."
    );
    if !removed.is_empty() {
        text.push_str(&format!(
            " Models that are only there leave the library, with your notes and changes. A copy of \
             those details is saved in {}; Pumas does not use it.",
            platform_display_path(saved)
        ));
    }
    if !kept.is_empty() {
        text.push_str(" Models with files elsewhere stay.");
    }
    text.push_str(
        " Nothing on the drive is changed. If it is connected again, Pumas offers it as a drive it \
         found.",
    );
    text
}
