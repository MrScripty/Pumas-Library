//! User-directed model serving API methods.

use crate::models::{
    ModelServeError, ModelServeValidationResponse, RuntimeLifecycleState, RuntimeProfileId,
    ServeModelRequest, ServedModelStatus, ServingStatusResponse, ServingStatusSnapshot,
    ServingStatusUpdateFeed, ServingStatusUpdateFeedResponse,
};
use crate::providers::ExecutableArtifactFormat;
use crate::serving::{
    plan_model_run_options, FreeMemoryObservation, ModelRunOptions, RunOptionFacts,
    ServingValidationContext, ServingValidationProfile,
};
use crate::{PumasApi, PumasError, Result};

/// What serving needs to know about a model's primary artifact.
struct ModelArtifactFacts {
    primary_path: Option<std::path::PathBuf>,
    format: Option<ExecutableArtifactFormat>,
    reranker_without_ranking_head: bool,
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
        let artifact = self.model_artifact_facts(model_id, model.as_ref());
        let primary_artifact_format = artifact.format;
        let reranker_without_ranking_head = artifact.reranker_without_ranking_head;

        let runtime_snapshot = self.get_runtime_profiles_snapshot().await?.snapshot;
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
                }
            });

        let adapter_of = if model.is_some() {
            self.adapter_bases_of(model_id).await?
        } else {
            Vec::new()
        };
        let context = ServingValidationContext {
            model_exists: model.is_some(),
            primary_artifact_format,
            reranker_without_ranking_head,
            adapter_of,
            profile,
            served_models: primary
                .serving_service
                .status()
                .await
                .snapshot
                .served_models,
        };

        Ok(primary.serving_service.validate_request(&request, &context))
    }

    /// The engines that can run `model_id`, with the serving refusal for the
    /// rest, and a weights-only memory estimate for each placement they offer
    /// against the free memory sampled now.
    pub async fn get_model_run_options(&self, model_id: &str) -> Result<ModelRunOptions> {
        self.try_primary()?;
        let primary = self.primary();
        let model_id = model_id.trim();
        let Some(model) = primary.model_library.get_model(model_id).await? else {
            return Err(PumasError::ModelNotFound {
                model_id: model_id.to_string(),
            });
        };
        let artifact = self.model_artifact_facts(model_id, Some(&model));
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
        let package_bytes = model
            .metadata
            .get("size_bytes")
            .and_then(serde_json::Value::as_u64)
            .filter(|bytes| *bytes > 0);
        let tracker = primary.resource_tracker.clone();
        // A failed sample leaves every fit Unknown rather than failing the read.
        let memory = match tokio::task::spawn_blocking(move || tracker.get_system_resources()).await
        {
            // The GPU monitor reports zeros both for "no GPU" and for a failed
            // measurement, so zero total GPU memory is unknown, not absent.
            Ok(Ok(sample)) => {
                let gpu_measured = sample.gpu_memory_total > 0;
                FreeMemoryObservation {
                    ram_free_bytes: (sample.ram_total > 0)
                        .then(|| sample.ram_total.saturating_sub(sample.ram_used)),
                    ram_total_bytes: (sample.ram_total > 0).then_some(sample.ram_total),
                    vram_free_bytes: gpu_measured.then(|| {
                        sample
                            .gpu_memory_total
                            .saturating_sub(sample.gpu_memory_used)
                    }),
                    vram_total_bytes: gpu_measured.then_some(sample.gpu_memory_total),
                }
            }
            _ => FreeMemoryObservation {
                ram_free_bytes: None,
                ram_total_bytes: None,
                vram_free_bytes: None,
                vram_total_bytes: None,
            },
        };
        let adapter_of = self.adapter_bases_of(model_id).await?;
        let facts = RunOptionFacts {
            model_id: model_id.to_string(),
            primary_artifact_format: artifact.format,
            reranker_without_ranking_head: artifact.reranker_without_ranking_head,
            adapter_of,
            package_bytes,
            trained_context_tokens,
            memory,
        };
        Ok(plan_model_run_options(
            &facts,
            primary.serving_service.provider_registry(),
        ))
    }

    /// The models whose component declarations use `model_id` as an
    /// adapter (ADR 0012). The declarations are the authority; the package
    /// itself need not say that it is an adapter.
    pub async fn adapter_bases_of(&self, model_id: &str) -> Result<Vec<String>> {
        let records = self.primary().model_library.list_models().await?;
        let declared: Vec<(String, crate::model_library::components::ModelComponents)> = records
            .iter()
            .filter_map(|record| {
                crate::model_library::components::declared_in(&record.metadata)
                    .map(|components| (record.id.clone(), components))
            })
            .collect();
        Ok(crate::model_library::components::adapter_packages(
            declared
                .iter()
                .map(|(id, components)| (id.as_str(), components)),
        )
        .remove(model_id)
        .unwrap_or_default())
    }

    fn model_artifact_facts(
        &self,
        model_id: &str,
        model: Option<&crate::index::ModelRecord>,
    ) -> ModelArtifactFacts {
        let primary = self.primary();
        let primary_path =
            model.and_then(|_| primary.model_library.get_primary_model_file(model_id));
        let format = primary_path
            .as_deref()
            .and_then(ExecutableArtifactFormat::from_path);
        // An unreadable header is left to the runtime, which reports its own reason.
        let reranker_without_ranking_head = model
            .is_some_and(|record| record.model_type.eq_ignore_ascii_case("reranker"))
            && format == Some(ExecutableArtifactFormat::Gguf)
            && primary_path
                .as_deref()
                .and_then(crate::model_library::gguf_package_has_ranking_head)
                == Some(false);
        ModelArtifactFacts {
            primary_path,
            format,
            reranker_without_ranking_head,
        }
    }

    pub fn begin_serving_load(
        &self,
        request: &ServeModelRequest,
    ) -> std::result::Result<crate::serving::ServingLoadOperation, ModelServeError> {
        let _ = self.primary();
        self.primary().serving_service.begin_load(request)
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
