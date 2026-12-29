//! What the gateway's request scheduler asks before it loads a model
//! (ADR 0021): whether its files can be read, what the load would use and
//! need, and the memory that is free at this moment.

use crate::models::{RuntimeProfileId, ServeModelRequest};
use crate::providers::ServingTask;
use crate::serving::{
    choose_profile, load_needs, FreeMemoryObservation, LoadNeeds, ProfileChoice, RunOptionsDraft,
};
use crate::{PumasApi, PumasError, Result};

impl PumasApi {
    /// Why the files of a library model cannot be read now, when they cannot:
    /// its drive is away or open somewhere else, it is being moved, or some of
    /// its files are missing.
    pub async fn model_files_unavailable(&self, model_id: &str) -> Result<Option<String>> {
        self.try_primary()?;
        let library = self.primary().model_library.clone();
        let model_id = model_id.to_owned();
        tokio::task::spawn_blocking(move || library.files_unavailable(&model_id))
            .await
            .map_err(|error| PumasError::Other(format!("checking a model's files: {error}")))?
    }

    /// What a library model does; empty when that is not known.
    pub async fn model_serving_tasks(&self, model_id: &str) -> Result<Vec<ServingTask>> {
        self.try_primary()?;
        let model = self.primary().model_library.get_model(model_id).await?;
        Ok(super::serving::model_serving_task(model.as_ref()).tasks)
    }

    /// The settings a model that never ran would be started with, on `profile`
    /// when one is named. `full` says which profiles have no room for another
    /// model.
    pub async fn computed_serving_config(
        &self,
        model_id: &str,
        profile: Option<&RuntimeProfileId>,
        full: impl Fn(&RuntimeProfileId) -> bool,
    ) -> Result<ProfileChoice> {
        let options = self.get_model_run_options(model_id).await?;
        let profiles = self.get_runtime_profiles_snapshot().await?.snapshot;
        let registry = self.primary().serving_service.provider_registry();
        Ok(choose_profile(&options, &profiles, registry, profile, full))
    }

    /// The memory starting `request` is expected to add.
    pub async fn estimate_load(&self, request: &ServeModelRequest) -> Result<LoadNeeds> {
        let config = &request.config;
        let draft = RunOptionsDraft {
            profile_id: Some(config.profile_id.clone()),
            device_mode: Some(config.device_mode),
            context_size: config.context_size,
            parallel_requests: config.parallel_requests,
        };
        let options = self
            .get_model_run_options_for_draft(&request.model_id, draft)
            .await?;
        Ok(load_needs(&options, config))
    }

    /// The memory that is free at this moment, never an earlier sample. With
    /// several GPUs it is what they have together.
    pub async fn sample_free_memory(&self) -> Result<FreeMemoryObservation> {
        self.try_primary()?;
        let tracker = self.primary().resource_tracker.clone();
        tokio::task::spawn_blocking(move || {
            let (used, total) = tracker.system_memory_now();
            // A reading that fails is not known, which is not "none free".
            let gpus = tracker.gpu_devices().unwrap_or_default();
            let sum = |bytes: fn(&crate::system::GpuDeviceMemory) -> u64| {
                (!gpus.is_empty()).then(|| gpus.iter().map(bytes).sum())
            };
            FreeMemoryObservation {
                ram_free_bytes: (total > 0).then(|| total.saturating_sub(used)),
                ram_total_bytes: (total > 0).then_some(total),
                vram_free_bytes: sum(|gpu| gpu.memory_total.saturating_sub(gpu.memory_used)),
                vram_total_bytes: sum(|gpu| gpu.memory_total),
            }
        })
        .await
        .map_err(|error| PumasError::Other(format!("reading the free memory: {error}")))
    }
}
