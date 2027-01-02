//! Models the index names whose files a scan did not find.
//!
//! Re-deriving the index never removes such a model: its row stays, marked as
//! missing, with everything a person recorded about it (see
//! `index/model_index/model_records.rs`). The mark goes when the files return.
use super::*;
use crate::index::same_files;

/// A model file at the top of `model_dir` or one folder below it.
pub(crate) fn has_importable_model_files(model_dir: &Path) -> bool {
    has_file(model_dir, |path, name| {
        name != METADATA_FILENAME
            && name != OVERRIDES_FILENAME
            && path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| {
                    crate::model_library::MODEL_FILE_EXTENSIONS
                        .contains(&extension.to_lowercase().as_str())
                })
    })
}

/// What an unfinished download leaves in `model_dir`.
pub(crate) fn has_download_leftovers(model_dir: &Path) -> bool {
    has_file(model_dir, |_, name| {
        name.ends_with(".part") || name == ".pumas_download"
    })
}

fn has_file(model_dir: &Path, wanted: impl Fn(&Path, &str) -> bool) -> bool {
    WalkDir::new(model_dir)
        .min_depth(1)
        .max_depth(2)
        .into_iter()
        .filter_map(|entry| entry.ok())
        .any(|entry| {
            entry.file_type().is_file()
                && wanted(entry.path(), &entry.file_name().to_string_lossy())
        })
}

/// Whether `model_dir` holds a model file or an unfinished download, or cannot
/// be read completely. A link counts even when its target is away.
fn may_hold_files(model_dir: &Path) -> bool {
    WalkDir::new(model_dir)
        .min_depth(1)
        .max_depth(2)
        .into_iter()
        .any(|entry| {
            entry.map_or(true, |entry| {
                entry.file_type().is_symlink()
                    && entry
                        .path()
                        .extension()
                        .and_then(|extension| extension.to_str())
                        .is_some_and(|extension| {
                            crate::model_library::MODEL_FILE_EXTENSIONS
                                .contains(&extension.to_lowercase().as_str())
                        })
            })
        })
        || has_importable_model_files(model_dir)
        || has_download_leftovers(model_dir)
}

impl ModelLibrary {
    /// Settle a model the index names and a scan did not find: `record` stays
    /// and is marked as missing, unless its folder still holds model files.
    /// Returns whether anything was written.
    pub(super) async fn settle_unfound_model(&self, record: &ModelRecord) -> Result<bool> {
        if self.index.home_of(&record.id)?.is_some() {
            // Only its volume can tell, and reading it does (ADR 0019 §4).
            return Ok(false);
        }
        if publication_observation::claims_publication(&record.metadata) {
            return self.refresh_retained_publication_record_async(record).await;
        }
        let library = self.clone();
        let record = record.clone();
        self.store_lifetime
            .spawn_blocking(move || {
                let model_dir = library.library_root.join(&record.id);
                match model_dir.try_exists() {
                    Ok(false) => library.mark_files_missing(&record, "its folder is not there"),
                    Ok(true) if !may_hold_files(&model_dir) => {
                        library.mark_files_missing(&record, "its folder has no model files")
                    }
                    // The files are there, or nobody can tell now.
                    Ok(true) | Err(_) => Ok(false),
                }
            })
            .await
            .map_err(|error| {
                PumasError::Other(format!("Failed to join the missing-model task: {error}"))
            })?
    }

    /// [`Self::settle_unfound_model`] for a model known only by its ID.
    pub(crate) async fn settle_unfound_model_id(&self, model_id: &str) -> Result<bool> {
        match self.index.get(model_id)? {
            Some(record) => self.settle_unfound_model(&record).await,
            None => Ok(false),
        }
    }

    /// Settle a model whose folder holds files that make no usable model.
    pub(crate) fn settle_unusable_model(&self, model_id: &str, why: &str) -> Result<bool> {
        match self.index.get(model_id)? {
            Some(record) if !publication_observation::claims_publication(&record.metadata) => {
                self.mark_files_missing(&record, why)
            }
            _ => Ok(false),
        }
    }

    pub(super) fn mark_files_missing(&self, record: &ModelRecord, why: &str) -> Result<bool> {
        if self.index.home_of(&record.id)?.is_some() {
            return Ok(false);
        }
        let changed = self.index.settle_model_without_files(
            record,
            &format!(
                "The files of {} are missing: {why}. Its details are kept until the files \
                 return or the model is deleted.",
                record.id
            ),
        )?;
        if changed {
            tracing::info!(model_id = %record.id, why, "The files of an indexed model are missing");
        }
        Ok(changed)
    }

    /// [`Self::carry_records_of_moved_folder`], then write the new ID to the
    /// folder's `metadata.json`, by which the next move is recognised.
    pub(super) async fn follow_moved_folder(
        &self,
        model_id: &str,
        model_dir: &Path,
        metadata: &mut ModelMetadata,
    ) -> Result<bool> {
        if !self.carry_records_of_moved_folder(model_id, model_dir, metadata)? {
            return Ok(false);
        }
        metadata.model_id = Some(model_id.to_string());
        if let Err(error) = self.save_metadata(model_dir, metadata).await {
            tracing::warn!(model_id, %error, "A moved model's metadata still names its old ID");
        }
        Ok(true)
    }

    /// Move the records of a model whose folder was moved by hand.
    ///
    /// The folder's own `metadata.json` still names the model it was, that
    /// model has no folder any more, and the ID at the new place is free.
    /// A copied import keeps its own identity rules and is never carried here.
    pub(super) fn carry_records_of_moved_folder(
        &self,
        model_id: &str,
        model_dir: &Path,
        metadata: &ModelMetadata,
    ) -> Result<bool> {
        let Some(old_id) = metadata.model_id.as_deref().filter(|id| *id != model_id) else {
            return Ok(false);
        };
        let Some(old) = self.index.get(old_id)? else {
            return Ok(false);
        };
        if metadata.import_publication.is_some()
            || publication_observation::claims_publication(&old.metadata)
            || !matches!(self.library_root.join(old_id).try_exists(), Ok(false))
        {
            return Ok(false);
        }
        // Before the row of the new ID goes.
        if let Some(refusal) = self.volume_refusal(old_id)? {
            return Err(change_refusal(refusal.reason));
        }
        if let Some(replaced) = self.index.get(model_id)? {
            let files = metadata_to_record(model_id, model_dir, metadata).hashes;
            if same_files(&replaced.hashes, &files) == Some(false) {
                self.mark_files_missing(&replaced, "the folder of another model took its place")?;
            }
        }
        if !self.identity_is_free(model_id)? {
            return Ok(false);
        }
        self.index.delete(model_id)?;
        self.index.replace_model_id_preserving_references(
            old_id,
            &metadata_to_record(model_id, model_dir, metadata),
        )?;
        tracing::info!(
            old_id,
            model_id,
            "A model folder was moved; its records moved with it"
        );
        Ok(true)
    }

    /// The model whose folder a person put in the place of `model_id`, when
    /// Pumas keeps records for `model_id`. Joining them would show the edits
    /// of one on the files of the other, so neither is touched: the folder can
    /// move back, or the missing model can be deleted.
    pub(crate) fn another_models_folder(
        &self,
        model_id: &str,
        model_dir: &Path,
        metadata: &ModelMetadata,
    ) -> Result<Option<String>> {
        let Some(other) = metadata.model_id.as_deref().filter(|id| *id != model_id) else {
            return Ok(None);
        };
        let Some(record) = self.index.get(model_id)? else {
            return Ok(None);
        };
        // A copied folder can name the model it was copied from. Its files
        // tell; without hashes only a missing model can have been replaced.
        let files = metadata_to_record(model_id, model_dir, metadata).hashes;
        let replaced = match same_files(&record.hashes, &files) {
            Some(same) => !same,
            None => record.files_missing(),
        };
        let stands_in = replaced
            && self.index.get(other)?.is_some()
            && matches!(self.library_root.join(other).try_exists(), Ok(false))
            && self.keeps_records(&record)?;
        Ok(stands_in.then(|| other.to_string()))
    }

    /// Refuse to change `model_id` while its folder is another model's.
    pub(crate) fn refuse_another_models_folder(
        &self,
        model_id: &str,
        model_dir: &Path,
    ) -> Result<()> {
        let Some(metadata) = self.load_metadata(model_dir)? else {
            return Ok(());
        };
        match self.another_models_folder(model_id, model_dir, &metadata)? {
            Some(other) => Err(Self::another_models_folder_error(model_id, &other)),
            None => Ok(()),
        }
    }

    pub(super) fn another_models_folder_error(model_id: &str, other: &str) -> PumasError {
        PumasError::Validation {
            field: ANOTHER_MODELS_FOLDER.into(),
            message: format!(
                "The folder of the missing model {model_id} holds {other}, and Pumas keeps \
                 records for {model_id}. Neither was changed; move the folder back, or delete \
                 the missing model {model_id} to give {other} its place"
            ),
        }
    }

    /// Refuse to delete the missing model `model_id` while its folder stands
    /// in another model's place: its row is what tells them apart.
    pub(super) fn refuse_delete_of_displaced_model(&self, model_id: &str) -> Result<()> {
        for model_dir in self.model_dirs() {
            let (Some(place), Ok(Some(metadata))) = (
                self.get_model_id(&model_dir),
                self.load_metadata(&model_dir),
            ) else {
                continue;
            };
            if metadata.model_id.as_deref() == Some(model_id)
                && self
                    .another_models_folder(&place, &model_dir, &metadata)?
                    .is_some()
            {
                return Err(Self::another_models_folder_error(&place, model_id));
            }
        }
        Ok(())
    }

    /// Whether another model may take the identity `model_id`: nothing is
    /// indexed there, or only a missing model nobody recorded anything about.
    pub(super) fn identity_is_free(&self, model_id: &str) -> Result<bool> {
        Ok(match self.index.get(model_id)? {
            None => true,
            Some(record) => record.files_missing() && !self.keeps_records(&record)?,
        })
    }

    /// A person recorded something about the model, or it is a copied import.
    pub(super) fn keeps_records(&self, record: &ModelRecord) -> Result<bool> {
        Ok(
            publication_observation::claims_publication(&record.metadata)
                || self.index.holds_person_records(&record.id)?,
        )
    }
}
