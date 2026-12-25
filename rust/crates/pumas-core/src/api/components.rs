//! Record or clear a model's component declaration (ADR 0012).
//!
//! Setting a declaration validates it and finds every file it names, so a
//! record that cannot load is refused with its reason instead of failing at the
//! next launch. Only the model's `components` field changes.

use std::collections::HashMap;
use std::path::PathBuf;

use crate::index::ModelRecord;
use crate::model_library::components::{ModelComponents, RuntimeSlots, RUNTIME_SLOTS};
use crate::model_library::part_files::{part_file_facts, PartKind};
use crate::model_library::parts::{
    split_position, LibraryFile, ModelParts, PartFile, PartsQuestion, PartsScope, RecipeCatalog,
    SavedSlot,
};
use crate::model_library::ModelLibrary;
use crate::providers::{ProviderRegistry, ServingTask};
use crate::serving::engine_match::ModelServingTask;
use crate::{PumasApi, PumasError, Result};

/// Refuse a declaration naming, as a slot's package, something that is not a
/// library model (a category directory, a removed model).
pub(crate) async fn check_referenced_models(
    library: &ModelLibrary,
    components: &ModelComponents,
) -> Result<()> {
    for slot in &components.slots {
        let Some(model_id) = slot.model_id.as_deref() else {
            continue;
        };
        if library.get_model(model_id).await?.is_none() {
            return Err(PumasError::InvalidParams {
                message: format!("slot {}: {model_id} is not a library model", slot.slot),
            });
        }
    }
    Ok(())
}

/// A library package to read model files from.
struct Package {
    model_id: String,
    model_name: String,
    repositories: Vec<String>,
    folder: PathBuf,
    /// Why its files cannot be used now.
    unavailable: Option<String>,
}

impl Package {
    fn of(library: &ModelLibrary, record: &ModelRecord) -> Self {
        let mut repositories: Vec<String> = Vec::new();
        for value in [
            record.metadata.get("repo_id"),
            record.metadata.get("base_model"),
            record.metadata.pointer("/model_card/base_model"),
        ]
        .into_iter()
        .flatten()
        {
            match value {
                serde_json::Value::String(repo) => repositories.push(repo.clone()),
                serde_json::Value::Array(repos) => repositories.extend(
                    repos
                        .iter()
                        .filter_map(|repo| repo.as_str())
                        .map(Into::into),
                ),
                _ => {}
            }
        }
        let downloading = record
            .metadata
            .get("download_incomplete")
            .and_then(serde_json::Value::as_bool)
            == Some(true);
        Self {
            model_id: record.id.clone(),
            model_name: if record.official_name.is_empty() {
                record.cleaned_name.clone()
            } else {
                record.official_name.clone()
            },
            repositories,
            folder: library.library_root().join(&record.id),
            unavailable: downloading.then(|| "Its download is not complete.".to_string()),
        }
    }

    /// The package's model files with what each header says. Blocking.
    fn files(&self, root: &std::path::Path, payload_roots: &[PathBuf]) -> Vec<LibraryFile> {
        let mut files: Vec<LibraryFile> = walkdir::WalkDir::new(&self.folder)
            .follow_links(false)
            .sort_by_file_name()
            .into_iter()
            .flatten()
            .filter(|entry| !entry.file_type().is_dir())
            .filter_map(|entry| {
                let file = entry
                    .path()
                    .strip_prefix(&self.folder)
                    .ok()?
                    .components()
                    .map(|part| part.as_os_str().to_str())
                    .collect::<Option<Vec<_>>>()?
                    .join("/");
                is_part_file(&file).then_some(file)
            })
            .map(|file| self.file(file, root, payload_roots))
            .collect();
        files.sort_by(|left, right| left.file.cmp(&right.file));
        files
    }

    fn file(&self, file: String, root: &std::path::Path, payload_roots: &[PathBuf]) -> LibraryFile {
        let slot = crate::model_library::components::ComponentSlot {
            slot: "file".into(),
            model_id: Some(self.model_id.clone()),
            file,
        };
        // Found the way a launch finds it, so a file offered here loads.
        let resolved = slot.resolve(root, &self.model_id, payload_roots);
        let (path, bytes, problem) = match resolved {
            Ok(found) => (found.path, found.bytes, None),
            Err(reason) => (
                PathBuf::new(),
                0,
                Some(reason.replacen("slot file: ", "", 1)),
            ),
        };
        LibraryFile {
            model_id: self.model_id.clone(),
            model_name: self.model_name.clone(),
            repositories: self.repositories.clone(),
            shard: split_position(&slot.file),
            facts: if problem.is_none() {
                part_file_facts(&path)
            } else {
                Default::default()
            },
            file: slot.file,
            path,
            bytes,
            unavailable: self.unavailable.clone().or(problem),
        }
    }
}

/// Whether a package file could be a part: model weights, or a tokenizer.
fn is_part_file(file: &str) -> bool {
    let name = file.rsplit('/').next().unwrap_or(file).to_ascii_lowercase();
    name == "tokenizer.json"
        || RUNTIME_SLOTS.iter().any(|runtime| {
            runtime
                .extensions
                .iter()
                .any(|known| *known != "json" && name.ends_with(&format!(".{known}")))
        })
}

/// Whether `runtime` loads the model whose own files are `own` as parts: a
/// declaration for it is saved, or the model holds what the runtime loads as
/// the model itself. The file's header decides over a wrong category; a
/// model made for another output, such as 3D, is left to its own runtimes.
fn takes_parts(
    runtime: &RuntimeSlots,
    own: &[LibraryFile],
    task: &ModelServingTask,
    saved: Option<&ModelComponents>,
    registry: &ProviderRegistry,
) -> bool {
    if saved.is_some_and(|saved| saved.runtime == runtime.runtime) {
        return true;
    }
    let Some(behavior) = registry.get(runtime.provider) else {
        return false;
    };
    let loadable = |file: &&LibraryFile| runtime.loads_file(&file.file);
    let holds_model = own.iter().filter(loadable).any(|file| {
        file.facts
            .kind
            .is_some_and(|kind| runtime.loads_as_model(kind))
    });
    let served = task
        .tasks
        .iter()
        .any(|task| behavior.supports_serving_task(*task));
    if served {
        return holds_model
            || own.iter().filter(loadable).any(|file| {
                file.facts.kind.is_none() && !file.file.to_ascii_lowercase().ends_with(".json")
            });
    }
    holds_model && !task.tasks.contains(&ServingTask::MeshGeneration)
}

fn unshared_reason(own: &[LibraryFile]) -> String {
    let part = own
        .iter()
        .find_map(|file| file.facts.kind)
        .filter(|kind| !matches!(kind, PartKind::Tokenizer));
    match part {
        Some(kind)
            if !matches!(
                kind,
                PartKind::LanguageModel
                    | PartKind::Diffusion
                    | PartKind::Checkpoint
                    | PartKind::Speech
                    | PartKind::Lora
            ) =>
        {
            format!("This is a {}. Other models use it as a part.", kind.label())
        }
        _ => "No installed engine loads this model from several files.".to_string(),
    }
}

impl PumasApi {
    /// The runtimes that take parts for `model_id` and follow a recipe
    /// catalog, by their `runtime` value: whose catalogs
    /// [`Self::get_model_parts`] needs.
    pub async fn model_part_recipe_runtimes(&self, model_id: &str) -> Result<Vec<&'static str>> {
        let (record, saved) = self.parts_model(model_id).await?;
        let task = super::serving::model_serving_task(Some(&record));
        let own = self.package_files(vec![record]).await?;
        let registry = self.primary().serving_service.provider_registry();
        Ok(RUNTIME_SLOTS
            .iter()
            .filter(|runtime| {
                runtime.recipe != crate::model_library::components::RecipeRule::Absent
                    && takes_parts(runtime, &own, &task, saved.as_ref(), registry)
            })
            .map(|runtime| runtime.runtime)
            .collect())
    }

    /// The parts `model_id`'s runtimes need, what is connected, and which
    /// library files could fill each part, every answer with its reason.
    /// `catalogs` holds the installed runtimes' recipes, by `runtime`. Reads
    /// the library only.
    pub async fn get_model_parts(
        &self,
        model_id: &str,
        catalogs: &HashMap<String, RecipeCatalog>,
        scope: PartsScope<'_>,
    ) -> Result<ModelParts> {
        let (record, saved) = self.parts_model(model_id).await?;
        let task = super::serving::model_serving_task(Some(&record));
        let registry = self.primary().serving_service.provider_registry();
        // The model's own files say whether any runtime takes parts for it,
        // so the rest of the library is read only then.
        let own = self.package_files(vec![record]).await?;
        let takers: Vec<&RuntimeSlots> = RUNTIME_SLOTS
            .iter()
            .filter(|vocabulary| {
                scope
                    .runtime
                    .is_none_or(|runtime| runtime == vocabulary.runtime)
                    && takes_parts(vocabulary, &own, &task, saved.as_ref(), registry)
            })
            .collect();
        if takers.is_empty() {
            return Ok(ModelParts {
                model_id: model_id.to_string(),
                runtimes: Vec::new(),
                files: Vec::new(),
                reason: Some(unshared_reason(&own)),
            });
        }
        let connected: std::collections::HashSet<&str> = saved
            .iter()
            .flat_map(|saved| &saved.slots)
            .filter_map(|slot| slot.model_id.as_deref())
            .collect();
        let mut others = self.primary().model_library.list_models().await?;
        others.retain(|other| {
            other.id != model_id && (scope.candidates || connected.contains(other.id.as_str()))
        });
        let mut files = own;
        files.extend(self.package_files(others).await?);
        let unread = RecipeCatalog {
            unavailable: Some("its recipes were not read".into()),
            ..Default::default()
        };
        let mut runtimes = Vec::new();
        for vocabulary in takers {
            let replaces = saved
                .as_ref()
                .filter(|saved| saved.runtime != vocabulary.runtime)
                .map(|saved| {
                    crate::model_library::components::runtime_slots(&saved.runtime)
                        .map_or_else(|| saved.runtime.clone(), |other| other.label.to_string())
                });
            let saved = match &saved {
                Some(saved) if saved.runtime == vocabulary.runtime => {
                    Some((saved, self.saved_slots(model_id, saved).await?))
                }
                _ => None,
            };
            let catalog = (vocabulary.recipe
                != crate::model_library::components::RecipeRule::Absent)
                .then(|| catalogs.get(vocabulary.runtime).unwrap_or(&unread));
            runtimes.push(
                PartsQuestion {
                    model_id,
                    vocabulary,
                    catalog,
                    recipe: scope.recipe,
                    files: &files,
                    saved,
                    replaces,
                    candidates: scope.candidates,
                }
                .answer(),
            );
        }
        Ok(ModelParts {
            model_id: model_id.to_string(),
            files: if !scope.candidates {
                Vec::new()
            } else {
                files
                    .into_iter()
                    .map(|file| PartFile {
                        model_id: (file.model_id != model_id).then_some(file.model_id),
                        model_name: file.model_name,
                        file: file.file,
                        bytes: file.bytes,
                    })
                    .collect()
            },
            runtimes,
            reason: None,
        })
    }

    async fn parts_model(&self, model_id: &str) -> Result<(ModelRecord, Option<ModelComponents>)> {
        let saved = self.get_model_components(model_id).await?;
        let record = self
            .primary()
            .model_library
            .get_model(model_id)
            .await?
            .ok_or_else(|| PumasError::ModelNotFound {
                model_id: model_id.to_string(),
            })?;
        Ok((record, saved))
    }

    /// The model files of these library models, in their order.
    async fn package_files(&self, records: Vec<ModelRecord>) -> Result<Vec<LibraryFile>> {
        let library = self.primary().model_library.clone();
        tokio::task::spawn_blocking(move || {
            let root = library
                .library_root()
                .canonicalize()
                .map_err(|error| PumasError::io_with_path(error, library.library_root()))?;
            let payload_roots = library.online_volume_payload_roots();
            Ok(records
                .iter()
                .flat_map(|record| Package::of(&library, record).files(&root, &payload_roots))
                .collect())
        })
        .await
        .map_err(|error| {
            PumasError::Other(format!("reading the library's files failed: {error}"))
        })?
    }

    /// Each saved slot, with why its file cannot be used when it cannot.
    async fn saved_slots(&self, model_id: &str, saved: &ModelComponents) -> Result<Vec<SavedSlot>> {
        let library = self.primary().model_library.clone();
        let mut slots = Vec::with_capacity(saved.slots.len());
        for slot in &saved.slots {
            let owner = slot.model_id.as_deref();
            let gone = match owner {
                Some(owner) => library.get_model(owner).await?.is_none(),
                None => false,
            };
            let problem = if gone {
                Some(format!(
                    "{} is no longer in the library.",
                    owner.unwrap_or_default()
                ))
            } else {
                let (library, checked, own) = (library.clone(), slot.clone(), model_id.to_owned());
                tokio::task::spawn_blocking(move || {
                    let root = library
                        .library_root()
                        .canonicalize()
                        .map_err(|error| error.to_string())?;
                    checked
                        .resolve(&root, &own, &library.online_volume_payload_roots())
                        .map(|_| ())
                })
                .await
                .map_err(|error| PumasError::Other(format!("component check failed: {error}")))?
                .err()
                .map(|reason| {
                    // The part is named beside the reason.
                    let named = format!("slot {}: ", slot.slot);
                    format!("{}.", reason.strip_prefix(&named).unwrap_or(&reason))
                })
            };
            slots.push(SavedSlot {
                slot: slot.clone(),
                problem,
            });
        }
        Ok(slots)
    }

    /// Record which file fills each runtime component slot of `model_id`,
    /// replacing an earlier record.
    pub async fn set_model_components(
        &self,
        model_id: &str,
        components: ModelComponents,
    ) -> Result<ModelComponents> {
        self.try_primary()?;
        let library = &self.primary().model_library;
        if library.get_model(model_id).await?.is_none() {
            return Err(PumasError::ModelNotFound {
                model_id: model_id.to_string(),
            });
        }
        check_referenced_models(library, &components).await?;
        let root = library.library_root().to_path_buf();
        let own = model_id.to_owned();
        let checked = components.clone();
        let payload_roots = library.online_volume_payload_roots();
        tokio::task::spawn_blocking(move || checked.resolve(&root, &own, &payload_roots))
            .await
            .map_err(|error| PumasError::Other(format!("component check failed: {error}")))?
            .map_err(|message| PumasError::InvalidParams { message })?;
        let model_dir = library.library_root().join(model_id);
        let record = components.clone();
        library
            .update_metadata(&model_dir, move |metadata| {
                metadata.components = Some(Box::new(record));
            })
            .await?;
        library.index_model_dir(&model_dir).await?;
        Ok(components)
    }

    /// Remove `model_id`'s component declaration. Returns whether one existed.
    pub async fn clear_model_components(&self, model_id: &str) -> Result<bool> {
        self.try_primary()?;
        let library = &self.primary().model_library;
        if library.get_model(model_id).await?.is_none() {
            return Err(PumasError::ModelNotFound {
                model_id: model_id.to_string(),
            });
        }
        let model_dir = library.library_root().join(model_id);
        let existed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = existed.clone();
        library
            .update_metadata(&model_dir, move |metadata| {
                flag.store(
                    metadata.components.take().is_some(),
                    std::sync::atomic::Ordering::SeqCst,
                );
            })
            .await?;
        library.index_model_dir(&model_dir).await?;
        Ok(existed.load(std::sync::atomic::Ordering::SeqCst))
    }

    /// The component declaration recorded for `model_id`, if any.
    pub async fn get_model_components(&self, model_id: &str) -> Result<Option<ModelComponents>> {
        self.try_primary()?;
        let library = &self.primary().model_library;
        if library.get_model(model_id).await?.is_none() {
            return Err(PumasError::ModelNotFound {
                model_id: model_id.to_string(),
            });
        }
        let model_dir = library.library_root().join(model_id);
        Ok(library
            .load_metadata(&model_dir)?
            .and_then(|metadata| metadata.components.map(|components| *components)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::hf::tests::recovery_api_fixture;
    use crate::model_library::components::ComponentSlot;
    use crate::models::ModelMetadata;

    async fn seed(api: &PumasApi, model_id: &str, file: &str) {
        let library = &api.primary().model_library;
        let model_dir = library.library_root().join(model_id);
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join(file), b"weights").unwrap();
        let metadata = ModelMetadata {
            model_id: Some(model_id.into()),
            family: Some("acme".into()),
            model_type: Some("llm".into()),
            cleaned_name: Some(model_id.rsplit('/').next().unwrap().into()),
            official_name: Some("Model".into()),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library.index_model_dir(&model_dir).await.unwrap();
    }

    fn declaration(projector_model: &str, projector_file: &str) -> ModelComponents {
        ModelComponents {
            runtime: "strata".into(),
            recipe: None,
            slots: vec![
                ComponentSlot {
                    slot: "shard1".into(),
                    model_id: None,
                    file: "base.gguf".into(),
                },
                ComponentSlot {
                    slot: "mmproj".into(),
                    model_id: Some(projector_model.into()),
                    file: projector_file.into(),
                },
            ],
        }
    }

    #[tokio::test]
    async fn a_slot_names_a_library_model_not_any_directory() {
        let root = tempfile::tempdir().unwrap();
        let api = recovery_api_fixture(root.path(), None).await;
        seed(&api, "llm/acme/base", "base.gguf").await;
        seed(&api, "llm/acme/projector", "mmproj.gguf").await;
        // The category directory holds the file, but is not a model.
        let refusal = api
            .set_model_components(
                "llm/acme/base",
                declaration("llm", "acme/projector/mmproj.gguf"),
            )
            .await
            .unwrap_err();
        assert!(
            refusal
                .to_string()
                .contains("slot mmproj: llm is not a library model"),
            "{refusal}"
        );
        let recorded = api
            .set_model_components(
                "llm/acme/base",
                declaration("llm/acme/projector", "mmproj.gguf"),
            )
            .await
            .unwrap();
        assert_eq!(
            api.get_model_components("llm/acme/base").await.unwrap(),
            Some(recorded)
        );
        assert!(api.clear_model_components("llm/acme/base").await.unwrap());
        assert!(!api.clear_model_components("llm/acme/base").await.unwrap());
        assert_eq!(
            api.get_model_components("llm/acme/base").await.unwrap(),
            None
        );
    }

    /// The parts of a model whose text encoder and VAE are other library
    /// models: found, connected, and reported again when one is removed.
    #[tokio::test]
    async fn parts_are_offered_connected_and_checked_again() {
        use crate::model_library::part_files::tests::{gguf, safetensors};
        use crate::model_library::parts::{
            PartFit, PartsRecipe, PartsRecipeSlot, PartsScope, PartsState,
        };
        let temp = tempfile::tempdir().unwrap();
        let api = recovery_api_fixture(temp.path(), None).await;
        const MODEL: &str = "diffusion/acme/painter";
        const TEXT: &str = "llm/acme/reader";
        const VAE: &str = "diffusion/acme/decoder";
        seed(&api, MODEL, "painter.gguf").await;
        seed(&api, TEXT, "reader.gguf").await;
        seed(&api, VAE, "vae.safetensors").await;
        let root = api.primary().model_library.library_root().to_path_buf();
        std::fs::write(
            root.join(MODEL).join("painter.gguf"),
            gguf(
                &[
                    ("general.architecture", "painter"),
                    (
                        "general.base_model.0.repo_url",
                        "https://huggingface.co/acme/painter",
                    ),
                ],
                &[],
                &[
                    ("img_in.weight", &[64, 128]),
                    ("time_in.in_layer.weight", &[64, 256]),
                ],
            ),
        )
        .unwrap();
        std::fs::write(
            root.join(TEXT).join("reader.gguf"),
            gguf(
                &[
                    ("general.architecture", "reader"),
                    ("general.basename", "Reader"),
                    ("general.size_label", "4B"),
                ],
                &[("reader.context_length", 4096)],
                &[],
            ),
        )
        .unwrap();
        std::fs::write(
            root.join(VAE).join("vae.safetensors"),
            safetensors(&[("decoder.conv_in.weight", &[512, 32, 3, 3])]),
        )
        .unwrap();
        let slot = |id: &str, label: &str| PartsRecipeSlot {
            id: id.into(),
            label: Some(label.into()),
            required: true,
        };
        let catalogs = HashMap::from([(
            "sd-cpp".to_string(),
            RecipeCatalog {
                recipes: vec![PartsRecipe {
                    id: "painter".into(),
                    model_url: Some("https://huggingface.co/acme/painter".into()),
                    slots: vec![
                        slot("diffusion_model", "Diffusion model"),
                        slot("llm", "Reader 4B Text Encoder"),
                        slot("vae", "VAE"),
                    ],
                    ..Default::default()
                }],
                unavailable: None,
            },
        )]);
        assert_eq!(
            api.model_part_recipe_runtimes(MODEL).await.unwrap(),
            ["sd-cpp"]
        );

        let answer = api
            .get_model_parts(MODEL, &catalogs, PartsScope::default())
            .await
            .unwrap();
        let [runtime] = answer.runtimes.as_slice() else {
            panic!("one runtime: {:?}", answer.runtimes);
        };
        assert_eq!(runtime.state, PartsState::Incomplete);
        let vae = &runtime.parts[2];
        assert_eq!(vae.candidates[0].fit, PartFit::Likely);
        let slots = runtime
            .parts
            .iter()
            .map(|part| {
                let index = part.proposed.unwrap_or(part.candidates[0].file);
                let file = &answer.files[index as usize];
                ComponentSlot {
                    slot: part.slot.clone(),
                    model_id: file.model_id.clone(),
                    file: file.file.clone(),
                }
            })
            .collect();
        let chosen = ModelComponents {
            runtime: runtime.runtime.clone(),
            recipe: runtime.recipe.clone(),
            slots,
        };
        assert_eq!(chosen.slots[1].model_id.as_deref(), Some(TEXT));
        api.set_model_components(MODEL, chosen).await.unwrap();
        let ready = api
            .get_model_parts(MODEL, &catalogs, PartsScope::default())
            .await
            .unwrap();
        assert_eq!(ready.runtimes[0].state, PartsState::Ready);
        // Where the model stands is known without looking for other files.
        let standing = api
            .get_model_parts(
                MODEL,
                &catalogs,
                PartsScope {
                    candidates: false,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(standing.runtimes[0].state, PartsState::Ready);
        assert_eq!(standing.runtimes[0].reason, ready.runtimes[0].reason);
        assert!(standing.files.is_empty());
        for part in &standing.runtimes[0].parts {
            assert!(part.candidates.is_empty() && part.missing.is_none());
        }

        std::fs::remove_file(root.join(VAE).join("vae.safetensors")).unwrap();
        let broken = api
            .get_model_parts(MODEL, &catalogs, PartsScope::default())
            .await
            .unwrap();
        assert_eq!(broken.runtimes[0].state, PartsState::Invalid);
        assert!(
            broken.runtimes[0].reason.contains("vae.safetensors"),
            "{}",
            broken.runtimes[0].reason
        );

        // A VAE is a part of other models, not a model with parts.
        std::fs::write(
            root.join(VAE).join("vae.safetensors"),
            safetensors(&[("decoder.conv_in.weight", &[512, 32, 3, 3])]),
        )
        .unwrap();
        let part = api
            .get_model_parts(VAE, &catalogs, PartsScope::default())
            .await
            .unwrap();
        assert!(part.runtimes.is_empty());
        assert!(part.reason.unwrap().contains("use it as a part"));
    }
}
