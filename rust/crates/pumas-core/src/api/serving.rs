//! User-directed model serving API methods.

use super::serving_slots;
use crate::models::{
    ModelServeError, ModelServeErrorCode, ModelServeValidationResponse, RuntimeLifecycleState,
    RuntimeProfileId, ServeModelRequest, ServedModelStatus, ServingStatusResponse,
    ServingStatusSnapshot, ServingStatusUpdateFeed, ServingStatusUpdateFeedResponse,
};
use crate::providers::ExecutableArtifactFormat;
use crate::serving::engine_match::gguf_not_a_language_model;
use crate::serving::parallel_requests::{slot_count_refusal, slot_memory_refusal, SlotRuntime};
use crate::serving::{
    plan_model_run_options, ModelRunOptions, ModelServingTask, PrimaryFileFacts, RunOptionFacts,
    RunOptionProfile, RunOptionsDraft, ServingValidationContext, ServingValidationProfile,
};
use crate::{PumasApi, PumasError, Result};

/// What serving needs to know about a model's primary artifact.
struct ModelArtifactFacts {
    primary_path: Option<std::path::PathBuf>,
    format: Option<ExecutableArtifactFormat>,
    primary_file: PrimaryFileFacts,
    task: ModelServingTask,
}

/// A library model's task: its category, narrowed by the task its metadata
/// records (the library's classification first, then the Hugging Face tag).
pub(super) fn model_serving_task(model: Option<&crate::index::ModelRecord>) -> ModelServingTask {
    let Some(record) = model else {
        return ModelServingTask::resolve("unknown", [None]);
    };
    let tag = |key: &str| record.metadata.get(key).and_then(serde_json::Value::as_str);
    ModelServingTask::resolve(
        &record.model_type,
        [tag("task_type_primary"), tag("pipeline_tag")],
    )
}

impl PumasApi {
    pub async fn get_serving_status(&self) -> Result<ServingStatusResponse> {
        self.try_primary()?;
        Ok(self.primary().serving_service.status().await)
    }

    pub async fn list_serving_status_updates_since(
        &self,
        cursor: Option<&str>,
    ) -> Result<ServingStatusUpdateFeedResponse> {
        self.try_primary()?;
        Ok(self
            .primary()
            .serving_service
            .list_updates_since(cursor)
            .await)
    }

    pub fn subscribe_serving_status_updates(
        &self,
    ) -> tokio::sync::broadcast::Receiver<ServingStatusUpdateFeed> {
        let _ = self.primary();
        self.primary().serving_service.subscribe_updates()
    }

    pub async fn validate_model_serving_config(
        &self,
        request: ServeModelRequest,
    ) -> Result<ModelServeValidationResponse> {
        self.try_primary()?;
        let primary = self.primary();
        let model_id = request.model_id.trim();
        let model = if model_id.is_empty() {
            None
        } else {
            primary.model_library.get_model(model_id).await?
        };
        let artifact = self.model_artifact_facts(model_id, model.as_ref()).await?;
        let primary_artifact_format = artifact.format;

        let runtime_snapshot = self.get_runtime_profiles_snapshot().await?.snapshot;
        let preset_slots = runtime_snapshot
            .profiles
            .iter()
            .find(|profile| profile.profile_id == request.config.profile_id)
            .and_then(|profile| profile.scheduler.parallel_requests);
        let profile = runtime_snapshot
            .profiles
            .iter()
            .find(|profile| profile.profile_id == request.config.profile_id)
            .map(|profile| {
                let state = runtime_snapshot
                    .statuses
                    .iter()
                    .find(|status| status.profile_id == profile.profile_id)
                    .map(|status| status.state)
                    .unwrap_or(RuntimeLifecycleState::Unknown);
                ServingValidationProfile {
                    provider: profile.provider,
                    provider_mode: profile.provider_mode,
                    management_mode: profile.management_mode,
                    state,
                    device_mode: profile.device.mode,
                    device_id: profile.device.device_id.clone(),
                    gpu_layers: profile.device.gpu_layers,
                    tensor_split: profile.device.tensor_split.clone(),
                    cpu_moe_layers: profile.device.cpu_moe_layers,
                }
            });

        let context = ServingValidationContext {
            model_exists: model.is_some(),
            primary_artifact_format,
            primary_file: artifact.primary_file,
            model_task: artifact.task,
            profile,
            served_models: primary
                .serving_service
                .status()
                .await
                .snapshot
                .served_models,
        };

        let mut response = primary.serving_service.validate_request(&request, &context);
        if response.valid {
            if let Some(error) = self
                .slot_memory_error(
                    &request,
                    context.profile.as_ref(),
                    preset_slots,
                    artifact.primary_path,
                )
                .await
            {
                response.errors.push(error);
                response.valid = false;
            }
        }
        Ok(response)
    }

    /// Refuses a dedicated llama.cpp run whose parallel requests, the run's
    /// own or else its preset's, each with the run's context, outgrow the free
    /// memory sampled now (see [`slot_memory_refusal`]). Slots Pumas chooses
    /// itself already fit by construction.
    async fn slot_memory_error(
        &self,
        request: &ServeModelRequest,
        profile: Option<&ServingValidationProfile>,
        preset_slots: Option<u32>,
        model_path: Option<std::path::PathBuf>,
    ) -> Option<ModelServeError> {
        let profile = profile?;
        let (Some(slots), Some(context)) = (
            request.config.parallel_requests.or(preset_slots),
            request.config.context_size,
        ) else {
            return None;
        };
        let primary = self.primary();
        let behavior = primary
            .serving_service
            .provider_registry()
            .get(profile.provider)?;
        if SlotRuntime::of(
            behavior.serving_adapter_kind,
            profile.provider_mode,
            profile.management_mode,
        ) != Some(SlotRuntime::LlamaCppDedicated)
        {
            return None;
        }
        if let Some(reason) =
            slot_count_refusal(SlotRuntime::LlamaCppDedicated, slots, Some(context))
        {
            return Some(
                ModelServeError::non_critical(ModelServeErrorCode::UnsupportedPlacement, reason)
                    .for_model(&request.model_id)
                    .for_profile(request.config.profile_id.clone())
                    .for_provider(request.config.provider),
            );
        }
        let memory =
            serving_slots::slot_memory_facts(primary, &request.model_id, model_path.as_deref())
                .await;
        let reason = slot_memory_refusal(slots, context, request.config.device_mode, &memory)?;
        Some(
            ModelServeError::non_critical(ModelServeErrorCode::InsufficientMemory, reason)
                .for_model(&request.model_id)
                .for_profile(request.config.profile_id.clone())
                .for_provider(request.config.provider),
        )
    }

    /// The engines that can run `model_id`, with the serving refusal for the
    /// rest, and a memory estimate for each placement they offer against the
    /// free memory sampled now (weights only; see
    /// [`Self::get_model_run_options_for_draft`] for a run's context).
    pub async fn get_model_run_options(&self, model_id: &str) -> Result<ModelRunOptions> {
        self.get_model_run_options_for_draft(model_id, RunOptionsDraft::default())
            .await
    }

    /// Run options for the run a client is setting up: with the draft's
    /// preset, context and parallel requests, the draft's provider also
    /// reports the slots the run would get and each placement counts their
    /// KV cache. A draft naming an unknown preset plans like no draft; a
    /// draft context or request count of 0 is refused, as a run would be.
    pub async fn get_model_run_options_for_draft(
        &self,
        model_id: &str,
        draft: RunOptionsDraft,
    ) -> Result<ModelRunOptions> {
        for (field, value) in [
            ("context_size", draft.context_size),
            ("parallel_requests", draft.parallel_requests),
        ] {
            if value == Some(0) {
                return Err(PumasError::InvalidParams {
                    message: format!("draft {field} must be at least 1"),
                });
            }
        }
        self.try_primary()?;
        let primary = self.primary();
        let model_id = model_id.trim();
        let Some(model) = primary.model_library.get_model(model_id).await? else {
            return Err(PumasError::ModelNotFound {
                model_id: model_id.to_string(),
            });
        };
        let artifact = self.model_artifact_facts(model_id, Some(&model)).await?;
        let trained_context_tokens = match (artifact.format, artifact.primary_path.clone()) {
            (Some(ExecutableArtifactFormat::Gguf), Some(path)) => {
                tokio::task::spawn_blocking(move || {
                    crate::model_library::gguf_serving_facts(&path)
                        .and_then(|facts| facts.context_length)
                })
                .await
                .ok()
                .flatten()
            }
            _ => None,
        };
        let draft_profile = match &draft.profile_id {
            Some(profile_id) => self
                .get_runtime_profiles_snapshot()
                .await?
                .snapshot
                .profiles
                .into_iter()
                .find(|profile| &profile.profile_id == profile_id)
                .map(|profile| RunOptionProfile {
                    provider: profile.provider,
                    provider_mode: profile.provider_mode,
                    management_mode: profile.management_mode,
                    device_mode: profile.device.mode,
                    parallel_requests: profile.scheduler.parallel_requests,
                }),
            None => None,
        };
        // The KV cache size is read only when a draft's context counts it.
        let kv = if draft_profile.is_some() && draft.context_size.is_some() {
            serving_slots::kv_bytes_per_token(artifact.primary_path.as_deref()).await
        } else {
            None
        };
        let facts = RunOptionFacts {
            model_id: model_id.to_string(),
            primary_artifact_format: artifact.format,
            primary_file: artifact.primary_file,
            model_task: artifact.task,
            package_bytes: serving_slots::package_bytes(primary, model_id).await,
            trained_context_tokens,
            kv_bytes_per_token: kv.map(|(bytes, _)| bytes),
            kv_overstated: kv.is_some_and(|(_, overstated)| overstated),
            memory: serving_slots::sample_free_memory(primary).await,
            draft,
            draft_profile,
        };
        Ok(plan_model_run_options(
            &facts,
            primary.serving_service.provider_registry(),
        ))
    }

    async fn model_artifact_facts(
        &self,
        model_id: &str,
        model: Option<&crate::index::ModelRecord>,
    ) -> Result<ModelArtifactFacts> {
        let primary = self.primary();
        let primary_path =
            model.and_then(|_| primary.model_library.get_primary_model_file(model_id));
        let format = primary_path
            .as_deref()
            .and_then(ExecutableArtifactFormat::from_path);
        let task = model_serving_task(model);
        let primary_file = match (&primary_path, format) {
            (Some(path), Some(ExecutableArtifactFormat::Gguf)) => {
                let path = path.clone();
                let task = task.clone();
                let registry = primary.serving_service.provider_registry().clone();
                let reranker =
                    model.is_some_and(|record| record.model_type.eq_ignore_ascii_case("reranker"));
                // An unreadable header is left to the runtime, which reports
                // its own reason.
                tokio::task::spawn_blocking(move || PrimaryFileFacts {
                    reranker_without_ranking_head: reranker
                        && crate::model_library::gguf_package_has_ranking_head(&path)
                            == Some(false),
                    not_a_language_model: gguf_not_a_language_model(&path, &task, &registry),
                })
                .await
                .map_err(|error| {
                    PumasError::Other(format!("reading the model's header failed: {error}"))
                })?
            }
            _ => PrimaryFileFacts::default(),
        };
        Ok(ModelArtifactFacts {
            primary_path,
            format,
            primary_file,
            task,
        })
    }

    pub fn begin_serving_load(
        &self,
        request: &ServeModelRequest,
    ) -> std::result::Result<crate::serving::ServingLoadOperation, ModelServeError> {
        let _ = self.primary();
        self.primary().serving_service.begin_load(request)
    }

    /// The runtime is about to be told to unload the model: until the end of what
    /// this returns, the model takes no requests.
    pub fn begin_serving_unload(
        &self,
        model_id: &str,
        profile_id: &RuntimeProfileId,
    ) -> crate::serving::ServingUnload {
        let serving = &self.primary().serving_service;
        serving.begin_unload(model_id, profile_id)
    }

    /// Whether that goes on for the model.
    pub fn is_serving_unload(&self, model_id: &str, profile_id: &RuntimeProfileId) -> bool {
        let serving = &self.primary().serving_service;
        serving.is_unloading(model_id, profile_id)
    }

    /// Stop a load that is under way, and wait until it is over. `false` when
    /// there is none that can be stopped.
    pub async fn stop_serving_load(
        &self,
        model_id: &str,
        profile_id: Option<&RuntimeProfileId>,
    ) -> Result<bool> {
        self.try_primary()?;
        let serving = &self.primary().serving_service;
        Ok(serving.stop_load(model_id, profile_id).await)
    }

    pub fn record_served_model_for_operation(
        &self,
        operation: &crate::serving::ServingLoadOperation,
        status: ServedModelStatus,
    ) -> Result<ServingStatusSnapshot> {
        self.try_primary()?;
        self.primary()
            .serving_service
            .record_loaded_model_for_operation(operation, status, None)
    }

    pub fn record_served_model_for_operation_and_owned_profile(
        &self,
        operation: &crate::serving::ServingLoadOperation,
        status: ServedModelStatus,
        expected: &crate::runtime_profiles::OwnedRuntimeProfileObservation,
    ) -> Result<ServingStatusSnapshot> {
        self.try_primary()?;
        let primary = self.primary();
        primary.serving_service.record_loaded_model_for_operation(
            operation,
            status,
            Some((&primary.runtime_profile_service.process_owner, expected)),
        )
    }

    pub async fn record_served_model(
        &self,
        status: ServedModelStatus,
    ) -> Result<ServingStatusSnapshot> {
        self.try_primary()?;
        Ok(self
            .primary()
            .serving_service
            .record_loaded_model(status)
            .await)
    }

    /// Publish a llama.cpp router profile's observation status as its owned
    /// observer would, without a router process: gateway fixtures only.
    #[cfg(feature = "test-support")]
    pub fn record_router_profile_sync_for_test(
        &self,
        sync: crate::models::RouterProfileSyncStatus,
    ) -> Result<()> {
        self.try_primary()?;
        self.primary()
            .serving_service
            .record_router_sync_for_test(sync);
        Ok(())
    }

    /// Publish a loaded model only while the exact admitted process remains current.
    pub async fn record_served_model_for_owned_profile(
        &self,
        status: ServedModelStatus,
        expected: &crate::runtime_profiles::OwnedRuntimeProfileObservation,
    ) -> Result<ServingStatusSnapshot> {
        self.try_primary()?;
        let primary = self.primary();
        primary
            .serving_service
            .record_loaded_model_for_owned_profile(
                status,
                &primary.runtime_profile_service.process_owner,
                expected,
            )
            .await
    }

    pub async fn record_serving_load_error(
        &self,
        error: ModelServeError,
    ) -> Result<ServingStatusSnapshot> {
        self.try_primary()?;
        Ok(self
            .primary()
            .serving_service
            .record_load_error(error)
            .await)
    }

    pub async fn record_unserved_model(
        &self,
        model_id: &str,
        provider: Option<crate::models::RuntimeProviderId>,
        profile_id: Option<&RuntimeProfileId>,
        model_alias: Option<&str>,
    ) -> Result<ServingStatusSnapshot> {
        self.try_primary()?;
        Ok(self
            .primary()
            .serving_service
            .record_unloaded_model(model_id, provider, profile_id, model_alias)
            .await)
    }

    /// Publish an unload only while the exact admitted process remains current.
    pub async fn record_unserved_model_for_owned_profile(
        &self,
        model_id: &str,
        provider: crate::models::RuntimeProviderId,
        profile_id: &RuntimeProfileId,
        model_alias: &str,
        expected: &crate::runtime_profiles::OwnedRuntimeProfileObservation,
    ) -> Result<ServingStatusSnapshot> {
        self.try_primary()?;
        let primary = self.primary();
        primary
            .serving_service
            .record_unloaded_model_for_owned_profile(
                (model_id, provider, profile_id, model_alias),
                &primary.runtime_profile_service.process_owner,
                expected,
            )
            .await
    }

    pub async fn find_served_model(
        &self,
        model_id: &str,
        provider: Option<crate::models::RuntimeProviderId>,
        profile_id: Option<&RuntimeProfileId>,
    ) -> Result<Option<ServedModelStatus>> {
        self.try_primary()?;
        Ok(self
            .primary()
            .serving_service
            .find_served_model(model_id, provider, profile_id)
            .await)
    }
}
