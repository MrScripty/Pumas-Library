//! Record or clear a model's component declaration (ADR 0011).
//!
//! Setting a declaration validates it and finds every file it names, so a
//! record that cannot load is refused with its reason instead of failing at the
//! next launch. Only the model's `components` field changes.

use crate::model_library::components::ModelComponents;
use crate::{PumasApi, PumasError, Result};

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
        let root = library.library_root().to_path_buf();
        let own = model_id.to_owned();
        let checked = components.clone();
        tokio::task::spawn_blocking(move || checked.resolve(&root, &own))
            .await
            .map_err(|error| PumasError::Other(format!("component check failed: {error}")))?
            .map_err(|message| PumasError::InvalidParams { message })?;
        let model_dir = library.library_root().join(model_id);
        let record = components.clone();
        library
            .update_metadata(&model_dir, move |metadata| {
                metadata.components = Some(record);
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
            .and_then(|metadata| metadata.components))
    }
}
