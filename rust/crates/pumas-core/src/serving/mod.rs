//! Backend-owned user-directed serving service.
//!
//! Canonical loaded state and invocation-owned load admissions share one short
//! critical section. Public snapshots project pending and terminal load outcomes;
//! gateway discovery retains loaded state only. Existing async library signatures
//! are preserved for consumers; new non-suspending receipt methods are synchronous.
//! Poisoned state fails closed and is never replaced with an empty snapshot.

pub mod engine_match;
mod gateway_alias;
mod observation;
mod operation;
use observation::refresh_endpoint;
mod load_plan;
pub mod parallel_requests;
mod placement;
pub mod request_capacity;
mod run_options;
pub(crate) use load_plan::{choose_profile, load_needs};
pub use load_plan::{LoadNeeds, ProfileChoice};
pub use observation::UnknownRouterLoads;
use operation::ServingState;
pub use operation::{ServingLoadOperation, ServingUnload};
pub use parallel_requests::{
    ContextSharing, ParallelRequestsPlan, ParallelRequestsScope, ParallelRequestsSource,
};
pub use run_options::{
    plan_model_run_options, FreeMemoryObservation, MemoryEstimateBasis, ModelMemoryEstimate,
    ModelRunOptions, PlacementEstimate, PlacementFit, ProviderRunOption, RunOptionFacts,
    RunOptionProfile, RunOptionsDraft,
};
use std::sync::{Arc, Mutex};

use tokio::sync::broadcast;

pub use engine_match::{
    task_tag_serving_tasks, ModelServingTask, ModelTaskState, PrimaryFileFacts,
    RuntimeProviderMatch,
};
use engine_match::{ModelArtifacts, ProviderRefusal};
pub use gateway_alias::{
    derive_model_alias, effective_gateway_model_alias, MAX_GATEWAY_ALIAS_BYTES,
};
use gateway_alias::{validate_gateway_alias_contract, validate_gateway_alias_is_unique};
use placement::validate_provider_placement;

use crate::models::{
    ModelServeError, ModelServeErrorCode, ModelServeValidationResponse, RuntimeDeviceMode,
    RuntimeLifecycleState, RuntimeManagementMode, RuntimeProfileId, RuntimeProviderId,
    RuntimeProviderMode, ServeModelRequest, ServedModelStatus, ServingStatusEvent,
    ServingStatusEventKind, ServingStatusResponse, ServingStatusSnapshot, ServingStatusUpdateFeed,
    ServingStatusUpdateFeedResponse,
};
use crate::providers::{ExecutableArtifactFormat, ProviderRegistry};

const SERVING_STATUS_UPDATE_CHANNEL_CAPACITY: usize = 64;
#[derive(Debug, Clone, PartialEq)]
pub struct ServingValidationProfile {
    pub provider: RuntimeProviderId,
    pub provider_mode: RuntimeProviderMode,
    pub management_mode: RuntimeManagementMode,
    pub state: RuntimeLifecycleState,
    pub device_mode: RuntimeDeviceMode,
    pub device_id: Option<String>,
    pub gpu_layers: Option<i32>,
    pub tensor_split: Option<Vec<f32>>,
    pub cpu_moe_layers: Option<u32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ServingValidationContext {
    pub model_exists: bool,
    pub primary_artifact_format: Option<ExecutableArtifactFormat>,
    /// What the model's primary file shows beyond its format.
    pub primary_file: PrimaryFileFacts,
    /// The model's task, which the provider must serve.
    pub model_task: ModelServingTask,
    pub profile: Option<ServingValidationProfile>,
    pub served_models: Vec<ServedModelStatus>,
}

#[derive(Debug)]
pub struct ServingService {
    state: Arc<Mutex<ServingState>>,
    updates: broadcast::Sender<ServingStatusUpdateFeed>,
    provider_registry: ProviderRegistry,
}

impl ServingService {
    pub fn with_provider_registry(provider_registry: ProviderRegistry) -> Self {
        Self {
            state: Arc::new(Mutex::new(ServingState::new())),
            updates: broadcast::channel(SERVING_STATUS_UPDATE_CHANNEL_CAPACITY).0,
            provider_registry,
        }
    }

    pub async fn status(&self) -> ServingStatusResponse {
        ServingStatusResponse {
            success: true,
            error: None,
            snapshot: self.state.lock().expect("serving state poisoned").project(),
            request_capacity: Vec::new(),
        }
    }

    pub async fn list_updates_since(
        &self,
        cursor: Option<&str>,
    ) -> ServingStatusUpdateFeedResponse {
        let current_cursor = self
            .state
            .lock()
            .expect("serving state poisoned")
            .snapshot
            .cursor
            .clone();
        ServingStatusUpdateFeedResponse {
            success: true,
            error: None,
            feed: build_update_feed(cursor, &current_cursor),
        }
    }

    pub fn subscribe_updates(&self) -> broadcast::Receiver<ServingStatusUpdateFeed> {
        self.updates.subscribe()
    }

    pub async fn record_loaded_model(&self, status: ServedModelStatus) -> ServingStatusSnapshot {
        let (snapshot, event) = {
            let mut state = self.state.lock().expect("serving state poisoned");
            let snapshot = &mut state.snapshot;
            let event = Self::record_loaded_model_locked(snapshot, status);
            (state.project(), event)
        };
        self.publish_event(event);
        snapshot
    }

    pub(crate) async fn record_loaded_model_for_owned_profile(
        &self,
        status: ServedModelStatus,
        owner: &crate::runtime_profiles::RuntimeProfileProcessOwner,
        expected: &crate::runtime_profiles::OwnedRuntimeProfileObservation,
    ) -> crate::Result<ServingStatusSnapshot> {
        let profile_id = status.profile_id.clone();
        let (snapshot, event) = owner.with_running_session(&profile_id, expected, || {
            let mut state = self.state.lock().expect("serving state poisoned");
            let event = Self::record_loaded_model_locked(&mut state.snapshot, status);
            (state.project(), event)
        })?;
        self.publish_event(event);
        Ok(snapshot)
    }

    fn record_loaded_model_locked(
        snapshot: &mut ServingStatusSnapshot,
        status: ServedModelStatus,
    ) -> ServingStatusEvent {
        snapshot
            .served_models
            .retain(|model| !same_served_model(model, &status));
        snapshot.served_models.push(status.clone());
        refresh_endpoint(snapshot);
        bump_snapshot_cursor(snapshot);
        serving_status_event(
            snapshot.cursor.clone(),
            ServingStatusEventKind::ModelLoaded,
            Some(status.model_id.clone()),
            Some(status.profile_id.clone()),
            Some(status.provider),
        )
    }

    pub async fn record_load_error(&self, error: ModelServeError) -> ServingStatusSnapshot {
        let (snapshot, event) = {
            let mut state = self.state.lock().expect("serving state poisoned");
            state.snapshot.last_errors.push(error.clone());
            bump_snapshot_cursor(&mut state.snapshot);
            let event = serving_status_event(
                state.snapshot.cursor.clone(),
                ServingStatusEventKind::LoadFailed,
                error.model_id,
                error.profile_id,
                error.provider,
            );
            (state.project(), event)
        };
        self.publish_event(event);
        snapshot
    }

    pub async fn record_unloaded_model(
        &self,
        model_id: &str,
        provider: Option<RuntimeProviderId>,
        profile_id: Option<&RuntimeProfileId>,
        model_alias: Option<&str>,
    ) -> ServingStatusSnapshot {
        let (snapshot, event) = {
            let mut state = self.state.lock().expect("serving state poisoned");
            let snapshot = &mut state.snapshot;
            let event = Self::record_unloaded_model_locked(
                snapshot,
                model_id,
                provider,
                profile_id,
                model_alias,
            );
            state.forget_failed_unloads_of_gone();
            (state.project(), event)
        };
        self.publish_event(event);
        snapshot
    }

    pub(crate) async fn record_unloaded_model_for_owned_profile(
        &self,
        selection: (&str, RuntimeProviderId, &RuntimeProfileId, &str),
        owner: &crate::runtime_profiles::RuntimeProfileProcessOwner,
        expected: &crate::runtime_profiles::OwnedRuntimeProfileObservation,
    ) -> crate::Result<ServingStatusSnapshot> {
        let (model_id, provider, profile_id, model_alias) = selection;
        let (snapshot, event) = owner.with_running_session(profile_id, expected, || {
            let mut state = self.state.lock().expect("serving state poisoned");
            let event = Self::record_unloaded_model_locked(
                &mut state.snapshot,
                model_id,
                Some(provider),
                Some(profile_id),
                Some(model_alias),
            );
            state.forget_failed_unloads_of_gone();
            (state.project(), event)
        })?;
        self.publish_event(event);
        Ok(snapshot)
    }

    fn record_unloaded_model_locked(
        snapshot: &mut ServingStatusSnapshot,
        model_id: &str,
        provider: Option<RuntimeProviderId>,
        profile_id: Option<&RuntimeProfileId>,
        model_alias: Option<&str>,
    ) -> ServingStatusEvent {
        snapshot.served_models.retain(|status| {
            if status.model_id != model_id {
                return true;
            }
            if let Some(provider) = provider {
                if status.provider != provider {
                    return true;
                }
            }
            if let Some(profile_id) = profile_id {
                if &status.profile_id != profile_id {
                    return true;
                }
            }
            if let Some(model_alias) = model_alias {
                if status.model_alias.as_deref() != Some(model_alias) {
                    return true;
                }
            }
            false
        });
        refresh_endpoint(snapshot);
        bump_snapshot_cursor(snapshot);
        serving_status_event(
            snapshot.cursor.clone(),
            ServingStatusEventKind::ModelUnloaded,
            Some(model_id.to_string()),
            profile_id.cloned(),
            provider,
        )
    }

    pub async fn record_profile_unavailable(
        &self,
        profile_id: &RuntimeProfileId,
    ) -> Option<ServingStatusSnapshot> {
        let (result, feed) = {
            let mut state = self.state.lock().expect("serving state poisoned");
            let feed = Self::record_profile_unavailable_locked(&mut state, profile_id)?;
            (state.project(), feed)
        };
        self.publish_feed(feed);
        Some(result)
    }

    pub(crate) async fn record_profile_unavailable_for_owned_generation(
        &self,
        profile_id: &RuntimeProfileId,
        generation: u64,
        owner: &crate::runtime_profiles::RuntimeProfileProcessOwner,
    ) -> crate::Result<Option<ServingStatusSnapshot>> {
        let update = owner
            .with_current_generation(profile_id, generation, || {
                let mut state = self.state.lock().expect("serving state poisoned");
                Self::record_profile_unavailable_locked(&mut state, profile_id)
                    .map(|feed| (state.project(), feed))
            })?
            .flatten();
        Ok(update.map(|(snapshot, feed)| {
            self.publish_feed(feed);
            snapshot
        }))
    }

    fn record_profile_unavailable_locked(
        state: &mut ServingState,
        profile_id: &RuntimeProfileId,
    ) -> Option<ServingStatusUpdateFeed> {
        let invalidated = state.invalidate_profile(profile_id);
        let snapshot = &mut state.snapshot;
        let removed_sync = snapshot
            .router_profiles
            .iter()
            .any(|sync| &sync.profile_id == profile_id);
        snapshot
            .router_profiles
            .retain(|sync| &sync.profile_id != profile_id);
        let mut removed_models = Vec::new();
        snapshot.served_models.retain(|status| {
            if &status.profile_id == profile_id {
                removed_models.push(status.clone());
                return false;
            }
            true
        });

        if removed_models.is_empty() && !invalidated && !removed_sync {
            return None;
        }

        state.forget_failed_unloads_of_gone();
        let snapshot = &mut state.snapshot;
        refresh_endpoint(snapshot);
        bump_snapshot_cursor(snapshot);
        let cursor = snapshot.cursor.clone();
        let events = removed_models
            .into_iter()
            .map(|status| {
                serving_status_event(
                    cursor.clone(),
                    ServingStatusEventKind::ModelUnloaded,
                    Some(status.model_id),
                    Some(status.profile_id),
                    Some(status.provider),
                )
            })
            .collect();
        Some(ServingStatusUpdateFeed {
            cursor,
            events,
            stale_cursor: false,
            snapshot_required: invalidated || removed_sync,
        })
    }

    pub async fn find_served_model(
        &self,
        model_id: &str,
        provider: Option<RuntimeProviderId>,
        profile_id: Option<&RuntimeProfileId>,
    ) -> Option<ServedModelStatus> {
        let state = self.state.lock().expect("serving state poisoned");
        state
            .snapshot
            .served_models
            .iter()
            .find(|status| {
                status.model_id == model_id
                    && status.load_state == crate::models::ServedModelLoadState::Loaded
                    && observation::profile_is_current(&state.snapshot, &status.profile_id)
                    && provider.is_none_or(|provider| status.provider == provider)
                    && profile_id.is_none_or(|profile_id| &status.profile_id == profile_id)
            })
            .cloned()
    }

    pub fn validate_request(
        &self,
        request: &ServeModelRequest,
        context: &ServingValidationContext,
    ) -> ModelServeValidationResponse {
        validate_model_serving_request(request, context, &self.provider_registry)
    }

    /// The provider registry this service validates against.
    pub fn provider_registry(&self) -> &ProviderRegistry {
        &self.provider_registry
    }

    fn publish_event(&self, event: ServingStatusEvent) {
        self.publish_feed(ServingStatusUpdateFeed {
            cursor: event.cursor.clone(),
            events: vec![event],
            stale_cursor: false,
            snapshot_required: false,
        });
    }

    fn publish_feed(&self, feed: ServingStatusUpdateFeed) {
        let _ = self.updates.send(ServingStatusUpdateFeed {
            cursor: feed.cursor,
            events: feed.events,
            stale_cursor: feed.stale_cursor,
            snapshot_required: feed.snapshot_required,
        });
    }
}

fn same_served_model(left: &ServedModelStatus, right: &ServedModelStatus) -> bool {
    left.model_id == right.model_id
        && left.provider == right.provider
        && left.profile_id == right.profile_id
        && left.model_alias == right.model_alias
}

fn bump_snapshot_cursor(snapshot: &mut ServingStatusSnapshot) {
    let next = snapshot
        .cursor
        .strip_prefix("serving:")
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0)
        + 1;
    snapshot.cursor = format!("serving:{next}");
}

fn build_update_feed(cursor: Option<&str>, current_cursor: &str) -> ServingStatusUpdateFeed {
    let Some(requested_cursor) = cursor else {
        return ServingStatusUpdateFeed::snapshot_required(current_cursor.to_string());
    };
    let Some(requested) = parse_serving_cursor(requested_cursor) else {
        return ServingStatusUpdateFeed::snapshot_required(current_cursor.to_string());
    };
    let Some(current) = parse_serving_cursor(current_cursor) else {
        return ServingStatusUpdateFeed::snapshot_required(current_cursor.to_string());
    };
    if requested == current {
        return ServingStatusUpdateFeed::empty(Some(current_cursor));
    }
    ServingStatusUpdateFeed::snapshot_required(current_cursor.to_string())
}

fn parse_serving_cursor(cursor: &str) -> Option<u64> {
    cursor
        .strip_prefix("serving:")
        .and_then(|value| value.parse::<u64>().ok())
}

fn serving_status_event(
    cursor: String,
    event_kind: ServingStatusEventKind,
    model_id: Option<String>,
    profile_id: Option<RuntimeProfileId>,
    provider: Option<RuntimeProviderId>,
) -> ServingStatusEvent {
    ServingStatusEvent {
        cursor,
        event_kind,
        model_id,
        profile_id,
        provider,
    }
}

pub fn validate_model_serving_request(
    request: &ServeModelRequest,
    context: &ServingValidationContext,
    provider_registry: &ProviderRegistry,
) -> ModelServeValidationResponse {
    let mut errors = Vec::new();
    let model_id = request.model_id.trim();
    if request.config.provider == RuntimeProviderId::Ollama {
        // One reason; what else the request gets wrong no longer matters.
        return ModelServeValidationResponse::from_errors(vec![ModelServeError::non_critical(
            ModelServeErrorCode::UnsupportedProvider,
            crate::local_ollama::REMOVED_REASON,
        )
        .for_model(model_id)
        .for_profile(request.config.profile_id.clone())
        .for_provider(request.config.provider)]);
    }
    let effective_alias = effective_gateway_model_alias(request);

    if model_id.is_empty() {
        errors.push(ModelServeError::non_critical(
            ModelServeErrorCode::InvalidRequest,
            "model_id is required",
        ));
    } else if !context.model_exists {
        errors.push(
            ModelServeError::non_critical(
                ModelServeErrorCode::ModelNotFound,
                "model was not found in the Pumas library",
            )
            .for_model(model_id),
        );
    }

    errors.extend(request.config.validate_numeric_bounds(model_id));
    errors.extend(validate_gateway_alias_contract(
        model_id,
        &request.config.profile_id,
        request.config.provider,
        request.config.model_alias.as_deref(),
        provider_registry,
    ));
    errors.extend(validate_gateway_alias_is_unique(
        model_id,
        effective_alias.as_str(),
        request,
        context,
    ));

    match &context.profile {
        Some(profile) => {
            if profile.provider != request.config.provider {
                errors.push(
                    ModelServeError::non_critical(
                        ModelServeErrorCode::UnsupportedProvider,
                        "selected profile provider does not match the serving request",
                    )
                    .for_model(model_id)
                    .for_profile(request.config.profile_id.clone())
                    .for_provider(request.config.provider),
                );
            }

            if !profile_accepts_serving_operation(profile, provider_registry) {
                errors.push(
                    ModelServeError::non_critical(
                        ModelServeErrorCode::ProfileStopped,
                        "selected runtime profile is not running",
                    )
                    .for_model(model_id)
                    .for_profile(request.config.profile_id.clone())
                    .for_provider(request.config.provider),
                );
            }

            if let Some(behavior) = provider_registry.get(request.config.provider) {
                errors.extend(validate_provider_placement(
                    model_id, request, profile, context, behavior,
                ));
            }
        }
        None => {
            errors.push(
                ModelServeError::non_critical(
                    ModelServeErrorCode::ProfileNotFound,
                    "selected runtime profile was not found",
                )
                .for_model(model_id)
                .for_profile(request.config.profile_id.clone())
                .for_provider(request.config.provider),
            );
        }
    }

    if context.model_exists {
        errors.extend(validate_provider_artifact_compatibility(
            model_id,
            request,
            context,
            provider_registry,
        ));
    }

    ModelServeValidationResponse::from_errors(errors)
}

pub(super) fn served_model_reserves_gateway_alias(status: &ServedModelStatus) -> bool {
    matches!(
        status.load_state,
        crate::models::ServedModelLoadState::Requested
            | crate::models::ServedModelLoadState::Loading
            | crate::models::ServedModelLoadState::Loaded
            | crate::models::ServedModelLoadState::Unloading
    )
}

fn validate_provider_artifact_compatibility(
    model_id: &str,
    request: &ServeModelRequest,
    context: &ServingValidationContext,
    provider_registry: &ProviderRegistry,
) -> Vec<ModelServeError> {
    // A missing artifact is reported before the registry lookup.
    let refusal = if context.primary_artifact_format.is_none() {
        Some(engine_match::MISSING_ARTIFACT)
    } else if let Some(behavior) = provider_registry.get(request.config.provider) {
        engine_match::provider_model_refusal(
            ModelArtifacts::Primary(context.primary_artifact_format),
            &context.model_task,
            &context.primary_file,
            behavior,
        )
    } else {
        Some(ProviderRefusal {
            code: ModelServeErrorCode::UnsupportedProvider,
            message: "selected provider is not registered".into(),
        })
    };
    refusal
        .map(|refusal| {
            ModelServeError::non_critical(refusal.code, refusal.message)
                .for_model(model_id)
                .for_profile(request.config.profile_id.clone())
                .for_provider(request.config.provider)
        })
        .into_iter()
        .collect()
}

fn profile_accepts_serving_operation(
    profile: &ServingValidationProfile,
    provider_registry: &ProviderRegistry,
) -> bool {
    if matches!(
        profile.state,
        RuntimeLifecycleState::Running | RuntimeLifecycleState::External
    ) {
        return true;
    }

    let Some(behavior) = provider_registry.get(profile.provider) else {
        return false;
    };

    behavior.supports_launch_on_serve(profile.provider_mode)
        && profile.management_mode == RuntimeManagementMode::Managed
        && matches!(
            profile.state,
            RuntimeLifecycleState::Stopped
                | RuntimeLifecycleState::Failed
                | RuntimeLifecycleState::Unknown
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ServingEndpointMode;
    use crate::models::{
        ModelServeErrorSeverity, ModelServingConfig, RuntimeDeviceMode, RuntimeProfileId,
        ServedModelLoadState,
    };
    use crate::providers::{ProviderBehavior, ServingTask};

    #[test]
    fn canonical_mutations_count_only_current_loaded_rows() {
        use crate::models::{RouterCatalogState, RouterObservationState, RouterProfileSyncStatus};
        let mut snapshot = ServingStatusSnapshot::empty();
        let unavailable = loaded_status("synthetic/unavailable", "router-offline", None);
        snapshot.router_profiles.push(RouterProfileSyncStatus {
            profile_id: unavailable.profile_id.clone(),
            generation: 1,
            observation_state: RouterObservationState::Current,
            catalog_state: RouterCatalogState::Uncertain,
            pending_model_ids: Vec::new(),
            last_error: None,
        });
        snapshot.served_models.push(unavailable);
        let mut loading = loaded_status("synthetic/loading", "router-loading", None);
        loading.load_state = ServedModelLoadState::Loading;
        snapshot.served_models.push(loading);
        let mut available = loaded_status("synthetic/available", "torch", None);
        available.provider = RuntimeProviderId::Torch;
        ServingService::record_loaded_model_locked(&mut snapshot, available);
        assert_eq!(snapshot.endpoint.model_count, 1);
        ServingService::record_unloaded_model_locked(
            &mut snapshot,
            "synthetic/available",
            None,
            None,
            None,
        );
        assert_eq!(snapshot.endpoint.model_count, 0);
        assert_eq!(snapshot.served_models.len(), 2);
    }

    fn request() -> ServeModelRequest {
        ServeModelRequest {
            model_id: "models/example".to_string(),
            config: ModelServingConfig {
                provider: RuntimeProviderId::LlamaCpp,
                profile_id: RuntimeProfileId::parse("llama-cpp-default").unwrap(),
                device_mode: RuntimeDeviceMode::Auto,
                device_id: None,
                gpu_layers: None,
                tensor_split: None,
                cpu_moe_layers: None,
                context_size: None,
                parallel_requests: None,
                keep_loaded: false,
                model_alias: None,
            },
        }
    }

    fn valid_context() -> ServingValidationContext {
        ServingValidationContext {
            model_exists: true,
            primary_artifact_format: Some(ExecutableArtifactFormat::Gguf),
            primary_file: Default::default(),
            model_task: ModelServingTask::resolve("llm", [Some("text-generation")]),
            profile: Some(ServingValidationProfile {
                provider: RuntimeProviderId::LlamaCpp,
                provider_mode: RuntimeProviderMode::LlamaCppRouter,
                management_mode: RuntimeManagementMode::Managed,
                state: RuntimeLifecycleState::Running,
                device_mode: RuntimeDeviceMode::Auto,
                device_id: None,
                gpu_layers: None,
                tensor_split: None,
                cpu_moe_layers: None,
            }),
            served_models: Vec::new(),
        }
    }

    /// The request controls each provider advertises are exactly the fields
    /// placement validation accepts per load.
    #[test]
    fn advertised_request_controls_match_placement_validation() {
        use crate::providers::ServingRequestControl as Control;
        const ALL: [Control; 7] = [
            Control::DeviceMode,
            Control::DeviceId,
            Control::GpuLayers,
            Control::TensorSplit,
            Control::ContextSize,
            Control::CpuMoeLayers,
            Control::ParallelRequests,
        ];
        let registry = ProviderRegistry::builtin();
        for behavior in registry.providers() {
            for mode in &behavior.provider_modes {
                let advertised = behavior.serving_placement_policy.request_controls(*mode);
                for control in ALL {
                    let mut request = request();
                    request.config.provider = behavior.provider;
                    let mut context = valid_context();
                    let profile = context.profile.as_mut().unwrap();
                    profile.provider = behavior.provider;
                    profile.provider_mode = *mode;
                    profile.device_mode = RuntimeDeviceMode::Gpu;
                    match control {
                        Control::DeviceMode => request.config.device_mode = RuntimeDeviceMode::Cpu,
                        Control::DeviceId => request.config.device_id = Some("cuda:1".into()),
                        Control::GpuLayers => request.config.gpu_layers = Some(12),
                        Control::TensorSplit => request.config.tensor_split = Some(vec![1.0, 1.0]),
                        Control::ContextSize => request.config.context_size = Some(8192),
                        Control::CpuMoeLayers => request.config.cpu_moe_layers = Some(20),
                        Control::ParallelRequests => request.config.parallel_requests = Some(2),
                    }
                    let refused = validate_provider_placement(
                        "models/example",
                        &request,
                        context.profile.as_ref().unwrap(),
                        &context,
                        behavior,
                    )
                    .iter()
                    .any(|error| error.code == ModelServeErrorCode::UnsupportedPlacement);
                    assert_eq!(
                        refused,
                        !advertised.contains(&control),
                        "{:?} {:?} {:?}",
                        behavior.provider,
                        mode,
                        control
                    );
                }
            }
        }
    }

    /// A dedicated llama.cpp run is refused, with a reason, the slot counts
    /// and caches llama.cpp cannot start with.
    #[test]
    fn dedicated_parallel_requests_beyond_llama_cpp_are_refused() {
        let registry = ProviderRegistry::builtin();
        let behavior = registry.get(RuntimeProviderId::LlamaCpp).unwrap();
        let mut request = request();
        request.config.provider = RuntimeProviderId::LlamaCpp;
        let mut context = valid_context();
        let profile = context.profile.as_mut().unwrap();
        profile.provider = RuntimeProviderId::LlamaCpp;
        profile.provider_mode = RuntimeProviderMode::LlamaCppDedicated;
        let refusal = |request: &ServeModelRequest, context: &ServingValidationContext| {
            validate_provider_placement(
                "models/example",
                request,
                context.profile.as_ref().unwrap(),
                context,
                behavior,
            )
            .into_iter()
            .find(|error| error.code == ModelServeErrorCode::UnsupportedPlacement)
            .map(|error| error.message)
        };
        request.config.parallel_requests = Some(256);
        assert_eq!(refusal(&request, &context), None);
        request.config.parallel_requests = Some(257);
        assert!(refusal(&request, &context).unwrap().contains("at most 256"));
        request.config.parallel_requests = Some(256);
        request.config.context_size = Some(16_777_216);
        assert!(refusal(&request, &context)
            .unwrap()
            .contains("largest context"));
        // Pumas sets no slots on a llama.cpp it does not launch.
        request.config.context_size = None;
        request.config.parallel_requests = Some(2);
        context.profile.as_mut().unwrap().management_mode = RuntimeManagementMode::External;
        assert!(refusal(&request, &context)
            .unwrap()
            .contains("not set by Pumas"));
    }

    fn onnx_request() -> ServeModelRequest {
        let mut request = request();
        request.config.provider = RuntimeProviderId::OnnxRuntime;
        request.config.profile_id = RuntimeProfileId::parse("onnx-default").unwrap();
        request
    }

    fn onnx_context() -> ServingValidationContext {
        ServingValidationContext {
            model_exists: true,
            primary_artifact_format: Some(ExecutableArtifactFormat::Onnx),
            primary_file: Default::default(),
            model_task: ModelServingTask::resolve("embedding", [Some("feature-extraction")]),
            profile: Some(ServingValidationProfile {
                provider: RuntimeProviderId::OnnxRuntime,
                provider_mode: RuntimeProviderMode::OnnxServe,
                management_mode: RuntimeManagementMode::Managed,
                state: RuntimeLifecycleState::Running,
                device_mode: RuntimeDeviceMode::Auto,
                device_id: None,
                gpu_layers: None,
                tensor_split: None,
                cpu_moe_layers: None,
            }),
            served_models: Vec::new(),
        }
    }

    fn validate(
        request: &ServeModelRequest,
        context: &ServingValidationContext,
    ) -> ModelServeValidationResponse {
        validate_model_serving_request(request, context, &ProviderRegistry::builtin())
    }

    fn service() -> ServingService {
        ServingService::with_provider_registry(ProviderRegistry::builtin())
    }

    fn loaded_status(
        model_id: &str,
        profile_id: &str,
        model_alias: Option<&str>,
    ) -> ServedModelStatus {
        ServedModelStatus {
            model_id: model_id.to_string(),
            model_alias: model_alias.map(str::to_string),
            provider: RuntimeProviderId::LlamaCpp,
            profile_id: RuntimeProfileId::parse(profile_id).unwrap(),
            load_state: ServedModelLoadState::Loaded,
            device_mode: RuntimeDeviceMode::Auto,
            device_id: None,
            gpu_layers: None,
            tensor_split: None,
            context_size: None,
            keep_loaded: true,
            endpoint_url: None,
            memory_bytes: None,
            loaded_at: None,
            last_error: None,
            tool_calls: None,
            reasoning: None,
        }
    }

    #[tokio::test]
    async fn owned_unload_without_current_receipt_preserves_published_model() {
        let service = service();
        let status = loaded_status("models/example", "router", Some("example"));
        let profile_id = status.profile_id.clone();
        let before = service.record_loaded_model(status).await;
        let mut updates = service.subscribe_updates();
        let owner = crate::runtime_profiles::RuntimeProfileProcessOwner::default();
        let receipt = crate::runtime_profiles::OwnedRuntimeProfileObservation {
            generation: 1,
            pid: Some(42),
            state: RuntimeLifecycleState::Running,
            endpoint_url: crate::models::RuntimeEndpointUrl::parse("http://127.0.0.1:1").unwrap(),
            model_path: None,
            context_size: None,
        };
        assert!(service
            .record_unloaded_model_for_owned_profile(
                (
                    "models/example",
                    RuntimeProviderId::LlamaCpp,
                    &profile_id,
                    "example"
                ),
                &owner,
                &receipt,
            )
            .await
            .is_err());
        let after = service.status().await.snapshot;
        assert_eq!(after.cursor, before.cursor);
        assert_eq!(after.served_models, before.served_models);
        assert!(updates.try_recv().is_err());
    }

    #[tokio::test]
    async fn serving_service_starts_with_not_configured_snapshot() {
        let service = service();

        let status = service.status().await;

        assert!(status.success);
        assert_eq!(status.snapshot.schema_version, 1);
        assert!(status.snapshot.served_models.is_empty());
    }

    #[tokio::test]
    async fn serving_service_records_loaded_and_unloaded_models() {
        let service = service();
        let mut updates = service.subscribe_updates();
        let status = ServedModelStatus {
            model_id: "models/example".to_string(),
            model_alias: Some("example".to_string()),
            provider: RuntimeProviderId::LlamaCpp,
            profile_id: RuntimeProfileId::parse("llama-cpp-default").unwrap(),
            load_state: crate::models::ServedModelLoadState::Loaded,
            device_mode: RuntimeDeviceMode::Auto,
            device_id: None,
            gpu_layers: None,
            tensor_split: None,
            context_size: None,
            keep_loaded: true,
            endpoint_url: None,
            memory_bytes: None,
            loaded_at: None,
            last_error: None,
            tool_calls: None,
            reasoning: None,
        };

        let loaded = service.record_loaded_model(status.clone()).await;

        assert_eq!(loaded.served_models.len(), 1);
        let loaded_feed = updates.recv().await.unwrap();
        assert_eq!(loaded_feed.cursor, loaded.cursor);
        assert_eq!(
            loaded_feed.events[0].event_kind,
            ServingStatusEventKind::ModelLoaded
        );
        assert_eq!(
            loaded.endpoint.endpoint_mode,
            ServingEndpointMode::PumasGateway
        );
        assert!(service
            .list_updates_since(Some(loaded.cursor.as_str()))
            .await
            .feed
            .events
            .is_empty());
        assert_eq!(
            service
                .find_served_model(
                    "models/example",
                    Some(status.provider),
                    Some(&status.profile_id),
                )
                .await
                .as_ref()
                .and_then(|status| status.model_alias.as_deref()),
            Some("example")
        );

        let unloaded = service
            .record_unloaded_model(
                "models/example",
                Some(status.provider),
                Some(&status.profile_id),
                Some("example"),
            )
            .await;

        assert!(unloaded.served_models.is_empty());
        let unloaded_feed = updates.recv().await.unwrap();
        assert_eq!(unloaded_feed.cursor, unloaded.cursor);
        assert_eq!(
            unloaded_feed.events[0].event_kind,
            ServingStatusEventKind::ModelUnloaded
        );
        assert_eq!(
            unloaded.endpoint.endpoint_mode,
            ServingEndpointMode::NotConfigured
        );
        assert!(
            service
                .list_updates_since(Some(loaded.cursor.as_str()))
                .await
                .feed
                .snapshot_required
        );
    }

    #[tokio::test]
    async fn serving_service_unloads_only_matching_provider_instance() {
        let service = service();
        let mut llama = loaded_status("models/shared", "shared-profile", Some("shared"));
        llama.provider = RuntimeProviderId::LlamaCpp;
        let mut torch = loaded_status("models/shared", "shared-profile", Some("shared"));
        torch.provider = RuntimeProviderId::Torch;
        let profile_id = llama.profile_id.clone();

        service.record_loaded_model(llama).await;
        let loaded = service.record_loaded_model(torch).await;
        assert_eq!(loaded.served_models.len(), 2);

        let unloaded = service
            .record_unloaded_model(
                "models/shared",
                Some(RuntimeProviderId::Torch),
                Some(&profile_id),
                Some("shared"),
            )
            .await;

        assert_eq!(unloaded.served_models.len(), 1);
        assert_eq!(
            unloaded.served_models[0].provider,
            RuntimeProviderId::LlamaCpp
        );
        assert!(service
            .find_served_model(
                "models/shared",
                Some(RuntimeProviderId::Torch),
                Some(&profile_id),
            )
            .await
            .is_none());
        assert!(service
            .find_served_model(
                "models/shared",
                Some(RuntimeProviderId::LlamaCpp),
                Some(&profile_id),
            )
            .await
            .is_some());
    }

    #[tokio::test]
    async fn serving_service_removes_profile_models_when_profile_becomes_unavailable() {
        let service = service();
        let mut updates = service.subscribe_updates();
        let profile_id = RuntimeProfileId::parse("llama-gpu").unwrap();

        service
            .record_loaded_model(loaded_status("models/keep", "llama-cpu", Some("keep-cpu")))
            .await;
        service
            .record_loaded_model(loaded_status(
                "models/remove-a",
                "llama-gpu",
                Some("remove-gpu-a"),
            ))
            .await;
        service
            .record_loaded_model(loaded_status(
                "models/remove-b",
                "llama-gpu",
                Some("remove-gpu-b"),
            ))
            .await;
        for _ in 0..3 {
            updates.recv().await.unwrap();
        }

        let snapshot = service
            .record_profile_unavailable(&profile_id)
            .await
            .expect("profile-owned served models should be removed");

        assert_eq!(snapshot.served_models.len(), 1);
        assert_eq!(snapshot.served_models[0].model_id, "models/keep");
        assert_eq!(snapshot.endpoint.model_count, 1);
        assert_eq!(
            snapshot.endpoint.endpoint_mode,
            ServingEndpointMode::PumasGateway
        );

        let feed = updates.recv().await.unwrap();
        assert_eq!(feed.cursor, snapshot.cursor);
        assert_eq!(feed.events.len(), 2);
        assert!(feed.events.iter().all(|event| event.event_kind
            == ServingStatusEventKind::ModelUnloaded
            && event.profile_id.as_ref() == Some(&profile_id)
            && event.provider == Some(RuntimeProviderId::LlamaCpp)));
        assert!(feed
            .events
            .iter()
            .any(|event| event.model_id.as_deref() == Some("models/remove-a")));
        assert!(feed
            .events
            .iter()
            .any(|event| event.model_id.as_deref() == Some("models/remove-b")));
        assert!(service
            .record_profile_unavailable(&profile_id)
            .await
            .is_none());
        assert!(updates.try_recv().is_err());
    }

    #[test]
    fn validation_accepts_existing_gguf_on_running_profile() {
        let response = validate(&request(), &valid_context());

        assert!(response.success);
        assert!(response.valid);
        assert!(response.errors.is_empty());
    }

    #[test]
    fn validation_accepts_onnx_artifact_on_running_onnx_profile() {
        let response = validate(&onnx_request(), &onnx_context());

        assert!(response.success);
        assert!(response.valid);
        assert!(response.errors.is_empty());
    }

    #[test]
    fn validation_rejects_onnx_profile_for_unsupported_artifact_and_placement() {
        let mut request = onnx_request();
        request.config.gpu_layers = Some(8);
        let mut context = onnx_context();
        context.primary_artifact_format = Some(ExecutableArtifactFormat::Gguf);

        let response = validate(&request, &context);

        assert!(response.success);
        assert!(!response.valid);
        assert!(response
            .errors
            .iter()
            .any(|error| error.code == ModelServeErrorCode::InvalidFormat));
        assert!(response.errors.iter().any(|error| {
            error.code == ModelServeErrorCode::UnsupportedPlacement
                && error
                    .message
                    .contains("selected provider does not support per-model GPU layer")
        }));
    }

    #[test]
    fn a_local_ollama_serve_is_refused_with_the_reason_alone() {
        let mut request = request();
        request.config.provider = RuntimeProviderId::Ollama;
        let mut context = valid_context();
        context.model_exists = false;

        let response = validate(&request, &context);

        assert!(!response.valid);
        assert_eq!(response.errors.len(), 1);
        assert_eq!(
            response.errors[0].message,
            crate::local_ollama::REMOVED_REASON
        );
    }

    #[test]
    fn serving_service_validation_uses_composed_provider_registry() {
        let service = ServingService::with_provider_registry(ProviderRegistry::from_behaviors([
            ProviderBehavior::onnx_runtime(),
        ]));
        let response = service.validate_request(&request(), &valid_context());

        assert!(response.success);
        assert!(!response.valid);
        assert_eq!(
            response.errors[0].code,
            ModelServeErrorCode::UnsupportedProvider
        );
    }

    #[test]
    fn validation_uses_composed_provider_artifact_compatibility() {
        let mut behavior = ProviderBehavior::llama_cpp();
        behavior.local_artifact_formats.clear();
        let service =
            ServingService::with_provider_registry(ProviderRegistry::from_behaviors([behavior]));

        let response = service.validate_request(&request(), &valid_context());

        assert!(response.success);
        assert!(!response.valid);
        assert!(response.errors.iter().any(|error| {
            error.code == ModelServeErrorCode::InvalidFormat
                && error
                    .message
                    .contains("selected provider does not support this model artifact format")
        }));
    }

    #[test]
    fn validation_refuses_a_provider_that_does_not_serve_the_models_task() {
        // trellis.cpp loads GGUF but serves only 3D generation (#286).
        let service = ServingService::with_provider_registry(ProviderRegistry::from_behaviors([
            ProviderBehavior::llama_cpp(),
            ProviderBehavior::trellis_cpp(),
        ]));
        let mut request = request();
        request.config.provider = RuntimeProviderId::TrellisCpp;
        let mut context = valid_context();
        if let Some(profile) = context.profile.as_mut() {
            profile.provider = RuntimeProviderId::TrellisCpp;
            profile.provider_mode = RuntimeProviderMode::TrellisServe;
        }

        let response = service.validate_request(&request, &context);

        assert!(!response.valid);
        let error = response
            .errors
            .iter()
            .find(|error| error.code == ModelServeErrorCode::UnsupportedTask)
            .expect("task refusal");
        assert_eq!(
            error.message,
            "trellis.cpp serves 3D generation, not llm models (text-generation); change the \
             model's category if it is wrong"
        );
    }

    #[test]
    fn reranking_runtimes_refuse_a_reranker_gguf_without_a_ranking_head() {
        let mut context = valid_context();
        context.primary_file.reranker_without_ranking_head = true;
        // A provider with no reranking runtime is not judged by this fact.
        let mut plain = ProviderBehavior::llama_cpp();
        plain
            .serving_tasks
            .retain(|task| *task != ServingTask::Reranking);
        let plain =
            ServingService::with_provider_registry(ProviderRegistry::from_behaviors([plain]));
        assert!(plain.validate_request(&request(), &context).valid);

        let service = ServingService::with_provider_registry(ProviderRegistry::from_behaviors([
            ProviderBehavior::llama_cpp(),
        ]));
        let response = service.validate_request(&request(), &context);
        assert!(!response.valid);
        assert!(response.errors.iter().any(|error| {
            error.code == ModelServeErrorCode::InvalidFormat
                && error
                    .message
                    .contains("no ranking head (cls.output.weight)")
        }));
        context.primary_file.reranker_without_ranking_head = false;
        assert!(service.validate_request(&request(), &context).valid);
    }

    #[test]
    fn validation_returns_non_critical_domain_errors() {
        let mut context = valid_context();
        context.model_exists = false;
        context.primary_artifact_format = None;
        context.profile = Some(ServingValidationProfile {
            provider: RuntimeProviderId::Torch,
            provider_mode: RuntimeProviderMode::TorchServe,
            management_mode: RuntimeManagementMode::External,
            state: RuntimeLifecycleState::Stopped,
            device_mode: RuntimeDeviceMode::Auto,
            device_id: None,
            gpu_layers: None,
            tensor_split: None,
            cpu_moe_layers: None,
        });

        let response = validate(&request(), &context);

        assert!(response.success);
        assert!(!response.valid);
        assert!(response
            .errors
            .iter()
            .all(|error| error.severity == ModelServeErrorSeverity::NonCritical));
        assert!(response
            .errors
            .iter()
            .any(|error| error.code == ModelServeErrorCode::ModelNotFound));
        assert!(response
            .errors
            .iter()
            .any(|error| error.code == ModelServeErrorCode::UnsupportedProvider));
        assert!(response
            .errors
            .iter()
            .any(|error| error.code == ModelServeErrorCode::ProfileStopped));
    }

    #[test]
    fn validation_rejects_per_model_placement_fields_the_router_does_not_take() {
        let mut request = request();
        request.config.device_mode = RuntimeDeviceMode::Gpu;
        request.config.device_id = Some("cuda:0".to_string());
        request.config.gpu_layers = Some(32);
        request.config.tensor_split = Some(vec![1.0, 2.0]);
        request.config.context_size = Some(4096);

        let response = validate(&request, &valid_context());

        assert!(!response.valid);
        assert!(response
            .errors
            .iter()
            .all(|error| error.severity == ModelServeErrorSeverity::NonCritical));
        assert!(response
            .errors
            .iter()
            .any(|error| error.code == ModelServeErrorCode::UnsupportedPlacement));
    }

    #[test]
    fn validation_accepts_a_device_request_that_matches_its_profile() {
        let mut request = request();
        request.config.device_mode = RuntimeDeviceMode::Cpu;
        let mut context = valid_context();
        context.profile = Some(ServingValidationProfile {
            provider: RuntimeProviderId::LlamaCpp,
            provider_mode: RuntimeProviderMode::LlamaCppRouter,
            management_mode: RuntimeManagementMode::Managed,
            state: RuntimeLifecycleState::Running,
            device_mode: RuntimeDeviceMode::Cpu,
            device_id: None,
            gpu_layers: None,
            tensor_split: None,
            cpu_moe_layers: None,
        });

        let response = validate(&request, &context);

        assert!(response.valid);
    }

    #[test]
    fn validation_accepts_stopped_managed_llama_cpp_dedicated_profile() {
        let mut request = request();
        request.config.provider = RuntimeProviderId::LlamaCpp;
        request.config.profile_id = RuntimeProfileId::parse("llama-dedicated").unwrap();
        request.config.device_mode = RuntimeDeviceMode::Hybrid;
        request.config.gpu_layers = Some(24);
        request.config.tensor_split = Some(vec![1.0, 1.0]);

        let mut context = valid_context();
        context.profile = Some(ServingValidationProfile {
            provider: RuntimeProviderId::LlamaCpp,
            provider_mode: RuntimeProviderMode::LlamaCppDedicated,
            management_mode: RuntimeManagementMode::Managed,
            state: RuntimeLifecycleState::Stopped,
            device_mode: RuntimeDeviceMode::Hybrid,
            device_id: None,
            gpu_layers: Some(24),
            tensor_split: Some(vec![1.0, 1.0]),
            cpu_moe_layers: None,
        });

        let response = validate(&request, &context);

        assert!(response.valid);
    }

    #[test]
    fn validation_accepts_stopped_managed_llama_cpp_router_profile() {
        let mut request = request();
        request.config.provider = RuntimeProviderId::LlamaCpp;
        request.config.profile_id = RuntimeProfileId::parse("llama-router").unwrap();
        request.config.device_mode = RuntimeDeviceMode::Cpu;

        let mut context = valid_context();
        context.profile = Some(ServingValidationProfile {
            provider: RuntimeProviderId::LlamaCpp,
            provider_mode: RuntimeProviderMode::LlamaCppRouter,
            management_mode: RuntimeManagementMode::Managed,
            state: RuntimeLifecycleState::Stopped,
            device_mode: RuntimeDeviceMode::Cpu,
            device_id: None,
            gpu_layers: None,
            tensor_split: None,
            cpu_moe_layers: None,
        });

        let response = validate(&request, &context);

        assert!(response.valid);
    }

    #[test]
    fn validation_rejects_llama_cpp_router_per_load_placement_overrides() {
        let mut request = request();
        request.config.provider = RuntimeProviderId::LlamaCpp;
        request.config.profile_id = RuntimeProfileId::parse("llama-dedicated").unwrap();
        request.config.device_mode = RuntimeDeviceMode::Gpu;
        request.config.device_id = Some("cuda:1".to_string());
        request.config.gpu_layers = Some(36);
        request.config.tensor_split = Some(vec![3.0, 1.0]);

        let mut context = valid_context();
        context.profile = Some(ServingValidationProfile {
            provider: RuntimeProviderId::LlamaCpp,
            provider_mode: RuntimeProviderMode::LlamaCppRouter,
            management_mode: RuntimeManagementMode::Managed,
            state: RuntimeLifecycleState::Running,
            device_mode: RuntimeDeviceMode::Hybrid,
            device_id: Some("cuda:0".to_string()),
            gpu_layers: Some(24),
            tensor_split: Some(vec![1.0, 1.0]),
            cpu_moe_layers: None,
        });

        let response = validate(&request, &context);

        assert!(!response.valid);
        assert!(response
            .errors
            .iter()
            .all(|error| error.severity == ModelServeErrorSeverity::NonCritical));
        assert_eq!(
            response
                .errors
                .iter()
                .filter(|error| error.code == ModelServeErrorCode::UnsupportedPlacement)
                .count(),
            4
        );
    }

    #[test]
    fn validation_accepts_llama_cpp_router_context_size_before_load() {
        let mut request = request();
        request.config.provider = RuntimeProviderId::LlamaCpp;
        request.config.profile_id = RuntimeProfileId::parse("llama-router").unwrap();
        request.config.device_mode = RuntimeDeviceMode::Cpu;
        request.config.context_size = Some(8192);

        let mut context = valid_context();
        context.profile = Some(ServingValidationProfile {
            provider: RuntimeProviderId::LlamaCpp,
            provider_mode: RuntimeProviderMode::LlamaCppRouter,
            management_mode: RuntimeManagementMode::Managed,
            state: RuntimeLifecycleState::Running,
            device_mode: RuntimeDeviceMode::Cpu,
            device_id: None,
            gpu_layers: None,
            tensor_split: None,
            cpu_moe_layers: None,
        });

        let response = validate(&request, &context);

        assert!(response.valid);
    }

    fn router_context_request_and_context(
        loaded_model: &str,
        loaded_context: Option<u32>,
    ) -> (ServeModelRequest, ServingValidationContext) {
        let mut request = request();
        request.config.provider = RuntimeProviderId::LlamaCpp;
        request.config.profile_id = RuntimeProfileId::parse("llama-router").unwrap();
        request.config.device_mode = RuntimeDeviceMode::Cpu;
        request.config.context_size = Some(8192);

        let mut context = valid_context();
        context.profile = Some(ServingValidationProfile {
            provider: RuntimeProviderId::LlamaCpp,
            provider_mode: RuntimeProviderMode::LlamaCppRouter,
            management_mode: RuntimeManagementMode::Managed,
            state: RuntimeLifecycleState::Running,
            device_mode: RuntimeDeviceMode::Cpu,
            device_id: None,
            gpu_layers: None,
            tensor_split: None,
            cpu_moe_layers: None,
        });
        let mut loaded = loaded_status(loaded_model, "llama-router", Some("loaded"));
        loaded.context_size = loaded_context;
        context.served_models = vec![loaded];
        (request, context)
    }

    /// Each router model keeps its own preset context, so another loaded
    /// model's context, or its default one, does not block this model's.
    #[test]
    fn validation_accepts_llama_cpp_router_context_beside_other_loaded_models() {
        for (loaded_model, loaded_context) in [
            ("models/loaded", Some(4096)),
            ("models/loaded", None),
            ("models/example", Some(8192)),
        ] {
            let (request, context) =
                router_context_request_and_context(loaded_model, loaded_context);

            let response = validate(&request, &context);

            assert!(
                response.valid,
                "{loaded_model} at {loaded_context:?}: {:?}",
                response.errors
            );
        }
    }

    #[test]
    fn validation_rejects_llama_cpp_router_context_change_of_the_loaded_model() {
        for (loaded_context, named) in [(Some(4096), "context 4096"), (None, "its default context")]
        {
            let (request, context) =
                router_context_request_and_context("models/example", loaded_context);

            let response = validate(&request, &context);

            assert!(!response.valid);
            assert!(
                response.errors.iter().any(|error| {
                    error.code == ModelServeErrorCode::UnsupportedPlacement
                        && error
                            .message
                            .contains(&format!("already serves this model with {named}"))
                        && error
                            .message
                            .contains("unload it before serving it with context 8192")
                }),
                "{:?}",
                response.errors
            );
        }
    }

    #[test]
    fn validation_rejects_duplicate_effective_gateway_alias() {
        let mut request = request();
        request.config.provider = RuntimeProviderId::LlamaCpp;
        request.config.profile_id = RuntimeProfileId::parse("llama-gpu").unwrap();
        request.config.model_alias = Some("shared_alias".to_string());

        let mut context = valid_context();
        context.profile = Some(ServingValidationProfile {
            provider: RuntimeProviderId::LlamaCpp,
            provider_mode: RuntimeProviderMode::LlamaCppDedicated,
            management_mode: RuntimeManagementMode::Managed,
            state: RuntimeLifecycleState::Stopped,
            device_mode: RuntimeDeviceMode::Auto,
            device_id: None,
            gpu_layers: None,
            tensor_split: None,
            cpu_moe_layers: None,
        });
        context.served_models = vec![loaded_status(
            "models/other",
            "llama-cpu",
            Some("shared.alias"),
        )];

        let response = validate(&request, &context);

        assert!(!response.valid);
        assert!(response
            .errors
            .iter()
            .any(|error| error.code == ModelServeErrorCode::DuplicateModelAlias));
    }

    #[test]
    fn validation_rejects_invalid_gateway_alias_characters() {
        let mut request = request();
        request.config.provider = RuntimeProviderId::LlamaCpp;
        request.config.profile_id = RuntimeProfileId::parse("llama-gpu").unwrap();
        request.config.model_alias = Some("Bad Alias".to_string());

        let response = validate(&request, &valid_context());

        assert!(!response.valid);
        assert!(response
            .errors
            .iter()
            .any(|error| error.code == ModelServeErrorCode::InvalidRequest
                && error.message.contains("model_alias")));
    }

    #[test]
    fn an_alias_cannot_look_like_a_cloud_providers_model() {
        let registry = ProviderRegistry::builtin()
            .with_remote_provider_ids(["example-cloud".to_string(), "other".to_string()]);
        let service = ServingService::with_provider_registry(registry);
        let messages = |alias: &str| {
            let mut request = request();
            request.config.model_alias = Some(alias.to_string());
            let response = service.validate_request(&request, &valid_context());
            assert_eq!(response.valid, response.errors.is_empty());
            response
                .errors
                .into_iter()
                .map(|error| error.message)
                .collect::<Vec<_>>()
        };
        for alias in ["example-cloud:gemma4:31b", "Example-Cloud:x", "other:"] {
            let messages = messages(alias);
            assert_eq!(messages.len(), 1, "{messages:?}");
            assert!(messages[0].contains("cloud provider"), "{messages:?}");
        }
        assert!(messages("example-cloud-9b").is_empty());
        // Another name with ':' is refused for its character alone.
        assert!(!messages("qwen3:8b")[0].contains("cloud provider"));
    }

    #[test]
    fn validation_accepts_a_long_library_id_alias_up_to_the_operations_bound() {
        // A real downloaded EmbeddingGemma 2 ID (147 bytes), which llama.cpp
        // serving uses as its default alias.
        let library_id = "embedding/gemma-embedding2/unsloth--embeddinggemma-2-gguf__files_555e3f992f30__555e3f992f30__revision_031f0d4b35536f69ab3509d4893c923264fcf253";
        for (alias, accepted) in [
            (library_id.to_string(), true),
            ("a".repeat(MAX_GATEWAY_ALIAS_BYTES), true),
            ("a".repeat(MAX_GATEWAY_ALIAS_BYTES + 1), false),
        ] {
            let mut request = request();
            request.config.provider = RuntimeProviderId::LlamaCpp;
            request.config.profile_id = RuntimeProfileId::parse("llama-gpu").unwrap();
            request.config.model_alias = Some(alias);
            let response = validate(&request, &valid_context());
            let alias_error = response
                .errors
                .iter()
                .any(|error| error.message.contains("bytes or fewer"));
            assert_eq!(alias_error, !accepted);
        }
    }

    #[test]
    fn validation_allows_revalidating_same_served_instance_alias() {
        let mut request = request();
        request.config.provider = RuntimeProviderId::LlamaCpp;
        request.config.profile_id = RuntimeProfileId::parse("llama-cpu").unwrap();
        request.config.model_alias = Some("example-cpu".to_string());

        let mut context = valid_context();
        context.profile = Some(ServingValidationProfile {
            provider: RuntimeProviderId::LlamaCpp,
            provider_mode: RuntimeProviderMode::LlamaCppDedicated,
            management_mode: RuntimeManagementMode::Managed,
            state: RuntimeLifecycleState::Stopped,
            device_mode: RuntimeDeviceMode::Auto,
            device_id: None,
            gpu_layers: None,
            tensor_split: None,
            cpu_moe_layers: None,
        });
        context.served_models = vec![loaded_status(
            "models/example",
            "llama-cpu",
            Some("example-cpu"),
        )];

        let response = validate(&request, &context);

        assert!(response.valid);
    }
}
