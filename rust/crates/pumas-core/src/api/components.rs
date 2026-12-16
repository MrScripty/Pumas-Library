//! Record or clear a model's component declaration (ADR 0012).
//!
//! Setting a declaration validates it and finds every file it names, so a
//! record that cannot load is refused with its reason instead of failing at the
//! next launch. Only the model's `components` field changes.

use crate::model_library::components::ModelComponents;
use crate::model_library::ModelLibrary;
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

impl PumasApi {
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
}
