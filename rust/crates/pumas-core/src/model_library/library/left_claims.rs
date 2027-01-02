//! The claims that a change left which did not finish.
//!
//! A change claims the models it changes and lets go of them at its end. A
//! claim does not say which change took it, so one that is left stops every
//! later move and deletion of its model. A move to another type or family
//! claims two places, the old ID and the new one, whose last part is the same.
//! When the model is whole in one of them and nothing of it is in the other,
//! that move is over, however it ended, and both claims go. Every other claim
//! stays.
use super::*;
use crate::index::VolumeIndex;
use crate::model_library::download_recovery::RootExecutionGrant;
use crate::model_library::mutation_authority::left_claim_reason;
use crate::model_library::volumes::drive_lock::DriveLock;
use crate::model_library::volumes::homes::{exists, ModelFiles};
use crate::model_library::volumes::look::recorded_file;
use crate::model_library::volumes::{UnfinishedChange, UnfinishedChangeOutcome};
use uuid::Uuid;

/// What is at one of the places that a move claimed.
enum Place {
    /// The whole model, with its record and its entry.
    Whole,
    /// No file of a model. Said to a person when its entry is left.
    Nothing { entry_left: bool },
    /// Anything else, or nobody can tell now.
    Unclear(String),
}

impl Place {
    fn describe(&self) -> &str {
        match self {
            Self::Whole => "the whole model is there",
            Self::Nothing { .. } => "nothing of a model is there",
            Self::Unclear(why) => why,
        }
    }
}

type Claims = Vec<(String, Uuid)>;
/// What a check found: the claims went, or why they stay.
type Found = std::result::Result<String, String>;

/// The volumes of the library, all connected and read, and kept from being
/// opened by themselves.
struct HeldVolumes(Vec<(RegisteredVolume, PathBuf, Option<DriveLock>)>);

fn last_part(model_id: &str) -> &str {
    model_id.rsplit('/').next().unwrap_or(model_id)
}

impl ModelLibrary {
    /// The models that a change which did not finish still claims, each with
    /// the reason why Pumas changes nothing there. None while the library is in
    /// use, since the claims can belong to a change that runs.
    pub(crate) fn unfinished_changes(&self) -> Result<Vec<UnfinishedChange>> {
        // Nearly always. So this is asked without holding the library.
        if self.index.list_intent_model_deletion_claims()?.is_empty() {
            return Ok(Vec::new());
        }
        match self
            .mutation_authority()?
            .root()
            .try_acquire_execution_grant()
        {
            Ok(_grant) => self.claimed_models(),
            Err(PumasError::DownloadRootBusy) => Ok(Vec::new()),
            Err(error) => Err(error),
        }
    }

    fn claimed_models(&self) -> Result<Vec<UnfinishedChange>> {
        let claims = self.index.list_intent_model_deletion_claims()?;
        Ok(claims
            .into_iter()
            .map(|claim| UnfinishedChange {
                reason: left_claim_reason(&claim.model_id),
                model_id: claim.model_id,
            })
            .collect())
    }

    /// Release the claims of moves that are over by what is on the disks, and
    /// return the ones that stay. Nothing is done while the library is in use.
    pub(crate) fn settle_unfinished_changes(&self) -> Result<Vec<UnfinishedChange>> {
        let mut looked_at = HashSet::new();
        for change in self.unfinished_changes()? {
            if !looked_at.insert(last_part(&change.model_id).to_string()) {
                continue;
            }
            if let Err(error) = self.check_unfinished_change_sync(&change.model_id) {
                tracing::debug!(model_id = %change.model_id, %error, "An unfinished change was not looked at");
            }
        }
        self.unfinished_changes()
    }

    /// Look at both places of an unfinished move of `model_id`, say what is
    /// there, and release it when the model is whole in one of them and
    /// nothing is left in the other.
    pub(crate) async fn check_unfinished_change(
        &self,
        model_id: &str,
    ) -> Result<UnfinishedChangeOutcome> {
        let library = self.clone();
        let model_id = model_id.to_string();
        self.store_lifetime
            .spawn_blocking(move || library.check_unfinished_change_sync(&model_id))
            .await
            .map_err(join_error("check an unfinished change"))?
    }

    fn check_unfinished_change_sync(&self, model_id: &str) -> Result<UnfinishedChangeOutcome> {
        let claimed = |claims: &Claims| claims.iter().any(|(id, _)| id == model_id);
        if !claimed(&self.claims_like(model_id)?) {
            return Ok(UnfinishedChangeOutcome::NoneLeft);
        }
        // A drive that has just come back is read first.
        self.read_volumes(false)?;
        // No change runs while this is held, so the claims are left ones.
        let grant = Arc::new(
            self.mutation_authority()?
                .root()
                .try_acquire_execution_grant()?,
        );
        let _homes = lock(&self.volumes.homes_lock);
        let claims = self.claims_like(model_id)?;
        if !claimed(&claims) {
            return Ok(UnfinishedChangeOutcome::NoneLeft);
        }
        match self.move_is_over(model_id, &claims, &grant)? {
            Ok(found) => {
                // At once: one that stays alone could never be told again.
                self.index.release_intent_model_deletions(&claims)?;
                let model_ids: Vec<String> = claims.into_iter().map(|(id, _)| id).collect();
                tracing::info!(?model_ids, found, "Released an unfinished change");
                Ok(UnfinishedChangeOutcome::Released { model_ids, found })
            }
            Err(reason) => {
                tracing::info!(model_id, reason, "An unfinished change stays");
                Ok(UnfinishedChangeOutcome::Kept { reason })
            }
        }
    }

    /// The claims of `model_id` and of every ID that a move between types and
    /// families could have given it.
    fn claims_like(&self, model_id: &str) -> Result<Claims> {
        Ok(self
            .index
            .list_intent_model_deletion_claims()?
            .into_iter()
            .filter(|claim| last_part(&claim.model_id) == last_part(model_id))
            .map(|claim| (claim.model_id, claim.claim_token))
            .collect())
    }

    fn move_is_over(
        &self,
        model_id: &str,
        claims: &Claims,
        grant: &Arc<RootExecutionGrant>,
    ) -> Result<Found> {
        let [(one, _), (two, _)] = claims.as_slice() else {
            return Ok(Err(if claims.len() == 1 {
                format!(
                    "only {model_id} has an unfinished change, and no other place of a move. It \
                     can be a deletion that stopped part way"
                )
            } else {
                let ids: Vec<&str> = claims.iter().map(|(id, _)| id.as_str()).collect();
                format!(
                    "more than two places have an unfinished change ({}), so Pumas cannot tell \
                     which belong together",
                    ids.join(", ")
                )
            }));
        };
        let volumes = match self.hold_every_volume()? {
            Ok(volumes) => volumes,
            Err(reason) => return Ok(Err(reason)),
        };
        let place = |model_id: &str| {
            self.look_at_place(model_id, &volumes, grant)
                // What cannot be read is not known to be whole or gone.
                .unwrap_or_else(|error| Place::Unclear(format!("it cannot be checked: {error}")))
        };
        let places = [(one, place(one)), (two, place(two))];
        let (whole, gone, entry_left) = match &places {
            [(whole, Place::Whole), (gone, Place::Nothing { entry_left })]
            | [(gone, Place::Nothing { entry_left }), (whole, Place::Whole)] => {
                (whole, gone, *entry_left)
            }
            [(one, at_one), (two, at_two)] => {
                return Ok(Err(format!(
                    "{one}: {}. {two}: {}",
                    at_one.describe(),
                    at_two.describe()
                )))
            }
        };
        Ok(Ok(if entry_left {
            format!(
                "{whole} is whole. Of {gone} only its entry is left, without model files. You can \
                 delete that entry"
            )
        } else {
            format!("{whole} is whole, and nothing is left at {gone}")
        }))
    }

    /// Hold every volume of the library. The reason when one of them cannot be
    /// looked at, or may be changed by someone else: the model can be there.
    fn hold_every_volume(&self) -> Result<std::result::Result<HeldVolumes, String>> {
        let cannot_look = |why: String| {
            format!("Pumas cannot look whether something of the model is on every drive: {why}")
        };
        let mut held = Vec::new();
        for volume in self.volumes.registry().load()? {
            let root = match self.volumes.changeable_root(&volume.volume_id) {
                Ok(root) => root,
                Err(refusal) => return Ok(Err(cannot_look(refusal.reason))),
            };
            let drive = match self.volumes.hold_drive(&root) {
                Ok(drive) => drive,
                Err(error) => return Ok(Err(cannot_look(error.to_string()))),
            };
            held.push((volume, root, drive));
        }
        Ok(Ok(HeldVolumes(held)))
    }

    fn look_at_place(
        &self,
        model_id: &str,
        volumes: &HeldVolumes,
        grant: &Arc<RootExecutionGrant>,
    ) -> Result<Place> {
        let unclear = |why: String| Ok(Place::Unclear(why));
        let folder = self.library_root.join(model_id);
        let journals = self.volumes.journals.list()?;
        if journals.iter().any(|journal| journal.model_id == model_id) {
            return unclear("a move of it to or from another drive is not finished".into());
        }
        let downloads = self.pending_volume_downloads()?;
        let target = [(model_id.to_string(), folder.clone())];
        match self
            .mutation_authority()?
            .protect_metadata_under_grant(&target, Arc::clone(grant))
        {
            Ok(_) if downloads.iter().all(|it| it.model_id != model_id) => {}
            Ok(_) | Err(PumasError::DownloadRootBusy) => {
                return unclear("a download of it is not finished".into())
            }
            Err(error) => return Err(error),
        }
        match self.why_not_empty(model_id, &folder, volumes)? {
            None => Ok(Place::Nothing {
                entry_left: self.index.get(model_id)?.is_some(),
            }),
            Some(why_not_empty) if !self.holds_model_files(&folder) => unclear(why_not_empty),
            Some(_) => match self.why_not_whole(model_id, &folder)? {
                None => Ok(Place::Whole),
                Some(why) => unclear(why),
            },
        }
    }

    /// Whether there is a folder with files of a model, or one that cannot be
    /// read.
    fn holds_model_files(&self, folder: &Path) -> bool {
        exists(folder)
            && ModelFiles::read(folder).map_or(true, |files| {
                !files.placed.is_empty() || files.regular.values().any(|weight| *weight)
            })
    }

    /// Why it cannot be said that nothing of `model_id` is on any drive. Its
    /// entry may be there, when it says that the files are gone.
    fn why_not_empty(
        &self,
        model_id: &str,
        folder: &Path,
        volumes: &HeldVolumes,
    ) -> Result<Option<String>> {
        for (volume, root, _) in &volumes.0 {
            let library = volume_library(root);
            let listed = VolumeIndex::exists(&library)
                && VolumeIndex::open_to_read(&library)?
                    .records(model_id)?
                    .present();
            if listed || exists(&home_dir(root, model_id)) {
                return Ok(Some(format!("something of it is on {}", volume.label)));
            }
        }
        let home = self.index.home_of(model_id)?;
        let home = home.and_then(|home| {
            volumes
                .0
                .iter()
                .find(|(volume, ..)| volume.volume_id == home.volume_id)
        });
        if exists(folder) {
            // What the library had of a model that left its volume while that
            // was open by itself: links that lead nowhere, and small files.
            let left_over = match home {
                Some((_, root, _)) => {
                    let files = ModelFiles::read(folder)
                        .map_err(|error| PumasError::io_with_path(error, folder))?;
                    let copy = PlacedCopy::Home(model_id.to_string());
                    let only_links = files.foreign.is_empty()
                        && !files.unfinished
                        && !files.placed.is_empty()
                        && files.regular.values().all(|weight| !weight);
                    only_links
                        && files.placed.values().all(|target| {
                            copy.holds(target)
                                && same_path(&target.volume_root, root)
                                && !exists(&target.path())
                        })
                }
                None => false,
            };
            if !left_over {
                let without = if self.holds_model_files(folder) {
                    ""
                } else {
                    ", without a model file"
                };
                return Ok(Some(format!("{} is there{without}", folder.display())));
            }
        }
        let Some(record) = self.index.get(model_id)? else {
            return Ok(None);
        };
        // A move takes them along. Deleting the entry would lose them.
        if self.keeps_records(&record)? {
            return Ok(Some(
                "its files are gone, but its entry still has what a person recorded about the \
                 model, such as edits. That would be lost with the entry"
                    .into(),
            ));
        }
        let gone = home.is_some() || record.files_missing();
        Ok((!gone).then(|| {
            "its folder is gone, but its entry does not say so yet. Scan the library, then check \
             again"
                .into()
        }))
    }

    /// Why the model in `folder` is not known to be whole, under its own ID.
    fn why_not_whole(&self, model_id: &str, folder: &Path) -> Result<Option<String>> {
        let because = |why: &str| Ok(Some(why.to_string()));
        if !std::fs::symlink_metadata(folder).is_ok_and(|metadata| metadata.is_dir()) {
            return because("it is not a folder");
        }
        let Some(metadata) = self.load_metadata(folder)? else {
            return because("its folder has no record");
        };
        if metadata.model_id.as_deref() != Some(model_id) {
            return Ok(Some(format!(
                "its record names {}",
                metadata.model_id.as_deref().unwrap_or("no model")
            )));
        }
        match self.index.get(model_id)? {
            None => {
                return because("the library does not list it. Scan the library, then check again")
            }
            Some(record) if record.files_missing() => return because("its files are missing"),
            Some(_) => {}
        }
        if let Some(other) = self.another_models_folder(model_id, folder, &metadata)? {
            return Ok(Some(format!("its folder is the one of {other}")));
        }
        self.require_finalized_import_edit(folder, Some(&metadata))?;
        if let Some(refusal) = self.volume_refusal(model_id)? {
            return Ok(Some(refusal.reason));
        }
        if let Some(problem) = self.placed_files_problem(model_id) {
            return Ok(Some(problem));
        }
        if let Some(file) = self.files_elsewhere(model_id).first() {
            return Ok(Some(format!(
                "{} leads to a place that is not the model's",
                file.display()
            )));
        }
        let files =
            ModelFiles::read(folder).map_err(|error| PumasError::io_with_path(error, folder))?;
        if files.unfinished {
            return because("it has files of an unfinished download");
        }
        let recorded = metadata.files.unwrap_or_default();
        let expected = metadata.expected_files.unwrap_or_default();
        let listed: BTreeMap<String, Option<u64>> = expected
            .into_iter()
            .map(|name| (name, None))
            .chain(recorded.into_iter().map(|file| (file.name, file.size)))
            .filter(|(name, _)| {
                // Pumas's own records come and go.
                !last_part(name).starts_with(".pumas")
            })
            .collect();
        if listed.is_empty() {
            return because(
                "its record has no list of its files, so Pumas cannot tell whether all are there",
            );
        }
        let mut has_weights = false;
        for (name, size) in listed {
            let Some(path) = recorded_file(folder, &name) else {
                return Ok(Some(format!(
                    "its record names {name}, which is no file of it"
                )));
            };
            let now = match std::fs::metadata(&path) {
                Ok(now) if now.is_file() => now.len(),
                _ => return Ok(Some(format!("{name} is missing"))),
            };
            let relative = path.strip_prefix(folder).unwrap_or(&path);
            let weight = files.regular.get(relative).copied().unwrap_or(false)
                || files.placed.contains_key(relative);
            has_weights |= weight;
            // A person may edit a small file.
            match size {
                Some(size) if weight && size != now => {
                    return Ok(Some(format!(
                        "{name} has {now} bytes, and {size} were recorded"
                    )));
                }
                None if weight => {
                    return Ok(Some(format!(
                        "the size of {name} was not recorded, so Pumas cannot tell whether it is \
                         whole"
                    )));
                }
                _ => {}
            }
        }
        if has_weights {
            Ok(None)
        } else {
            because("its record names no model file")
        }
    }
}
