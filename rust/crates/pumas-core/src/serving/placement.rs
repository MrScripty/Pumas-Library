use crate::models::{
    ModelServeError, ModelServeErrorCode, RuntimeDeviceMode, RuntimeProviderMode, ServeModelRequest,
};
use crate::providers::{ProviderBehavior, ProviderServingPlacementPolicy, ServingRequestControl};

use super::parallel_requests::{self, SlotRuntime};

use super::{
    served_model_reserves_gateway_alias, ServingValidationContext, ServingValidationProfile,
};

pub(super) fn validate_provider_placement(
    model_id: &str,
    request: &ServeModelRequest,
    profile: &ServingValidationProfile,
    context: &ServingValidationContext,
    behavior: &ProviderBehavior,
) -> Vec<ModelServeError> {
    let mut errors = validate_parallel_requests(model_id, request, profile, behavior);
    errors.extend(validate_placement_fields(
        model_id, request, profile, context, behavior,
    ));
    errors
}

/// A run may set its slots only where the runtime takes them per run; the
/// refusal names where they are set instead.
fn validate_parallel_requests(
    model_id: &str,
    request: &ServeModelRequest,
    profile: &ServingValidationProfile,
    behavior: &ProviderBehavior,
) -> Vec<ModelServeError> {
    let Some(slots) = request.config.parallel_requests else {
        return Vec::new();
    };
    let runtime = SlotRuntime::of(
        behavior.serving_adapter_kind,
        profile.provider_mode,
        profile.management_mode,
    );
    let per_run = behavior
        .serving_placement_policy
        .request_controls(profile.provider_mode)
        .contains(&ServingRequestControl::ParallelRequests);
    // A mode that takes the count per run, on a runtime Pumas launches; an
    // external one of the same mode falls through to the refusal below.
    if let Some(runtime) = runtime.filter(|_| per_run) {
        return parallel_requests::slot_count_refusal(runtime, slots, request.config.context_size)
            .map(|reason| vec![unsupported_placement(model_id, request, reason)])
            .unwrap_or_default();
    }
    let reason = parallel_requests::per_run_refusal(runtime)
        .unwrap_or("selected provider does not take parallel requests per run");
    vec![unsupported_placement(model_id, request, reason)]
}

fn validate_placement_fields(
    model_id: &str,
    request: &ServeModelRequest,
    profile: &ServingValidationProfile,
    context: &ServingValidationContext,
    behavior: &ProviderBehavior,
) -> Vec<ModelServeError> {
    match behavior.serving_placement_policy {
        ProviderServingPlacementPolicy::ProfileOnly => {
            validate_profile_only_placement(model_id, request, profile, false)
        }
        ProviderServingPlacementPolicy::BasaltDedicated => {
            let mut errors = validate_profile_only_placement(model_id, request, profile, true);
            if request
                .config
                .context_size
                .is_some_and(|size| !(1024..=1_048_576).contains(&size))
            {
                errors.push(unsupported_placement(
                    model_id,
                    request,
                    "Basalt context size must be between 1024 and 1048576 tokens",
                ));
            }
            errors
        }
        ProviderServingPlacementPolicy::LlamaCppRuntime => {
            validate_llama_cpp_placement(model_id, request, profile, context)
        }
        // The engine refuses a context it cannot hold, with its reason.
        ProviderServingPlacementPolicy::ContextOnly => {
            validate_profile_only_placement(model_id, request, profile, true)
        }
    }
}

fn validate_llama_cpp_placement(
    model_id: &str,
    request: &ServeModelRequest,
    profile: &ServingValidationProfile,
    context: &ServingValidationContext,
) -> Vec<ModelServeError> {
    if profile.provider_mode == RuntimeProviderMode::LlamaCppDedicated {
        return Vec::new();
    }

    let mut errors = Vec::new();

    if request.config.device_mode != RuntimeDeviceMode::Auto
        && request.config.device_mode != profile.device_mode
    {
        errors.push(unsupported_placement(
            model_id,
            request,
            "llama.cpp router serving uses the selected runtime profile device mode; choose a matching profile or use Auto",
        ));
    }

    if let Some(requested_device_id) = request.config.device_id.as_deref() {
        if profile.device_id.as_deref() != Some(requested_device_id) {
            errors.push(unsupported_placement(
                model_id,
                request,
                "llama.cpp router serving uses the selected runtime profile device ID; choose a matching profile",
            ));
        }
    }

    if let Some(requested_gpu_layers) = request.config.gpu_layers {
        if profile.gpu_layers != Some(requested_gpu_layers) {
            errors.push(unsupported_placement(
                model_id,
                request,
                "llama.cpp router GPU layers must match the selected runtime profile because router per-load overrides are not applied",
            ));
        }
    }

    if let Some(requested_layers) = request.config.cpu_moe_layers {
        if profile.cpu_moe_layers != Some(requested_layers) {
            errors.push(unsupported_placement(
                model_id,
                request,
                "llama.cpp router expert offload must match the selected runtime profile because router per-load overrides are not applied",
            ));
        }
    }

    if let Some(requested_tensor_split) = &request.config.tensor_split {
        if profile.tensor_split.as_ref() != Some(requested_tensor_split) {
            errors.push(unsupported_placement(
                model_id,
                request,
                "llama.cpp router tensor split must match the selected runtime profile because router per-load overrides are not applied",
            ));
        }
    }

    // The router keeps each model's context in that model's own preset entry,
    // and llama.cpp's preset reload unloads only a running model whose entry
    // changed. Other models on the profile keep their own contexts, so only
    // this model being served at another context blocks the change.
    if let Some(requested_context_size) = request.config.context_size {
        if let Some(current) = context.served_models.iter().find(|status| {
            status.model_id.trim() == model_id
                && status.provider == request.config.provider
                && status.profile_id == request.config.profile_id
                && served_model_reserves_gateway_alias(status)
                && status.context_size != Some(requested_context_size)
        }) {
            errors.push(unsupported_placement(
                model_id,
                request,
                format!(
                    "llama.cpp router already serves this model with {} on the selected profile; unload it before serving it with context {requested_context_size}, because applying a new context reloads the model",
                    current
                        .context_size
                        .map_or("its default context".to_string(), |size| format!(
                            "context {size}"
                        ))
                ),
            ));
        }
    }

    errors
}

fn validate_profile_only_placement(
    model_id: &str,
    request: &ServeModelRequest,
    profile: &ServingValidationProfile,
    supports_context_override: bool,
) -> Vec<ModelServeError> {
    let mut errors = Vec::new();

    if request.config.device_mode != RuntimeDeviceMode::Auto
        && request.config.device_mode != profile.device_mode
    {
        errors.push(unsupported_placement(
            model_id,
            request,
            "selected provider does not support per-model device mode changes through this serving path; choose a runtime profile with matching device placement or use Auto",
        ));
    }

    if let Some(requested_device_id) = request.config.device_id.as_deref() {
        if profile.device_id.as_deref() != Some(requested_device_id) {
            errors.push(unsupported_placement(
                model_id,
                request,
                "selected provider does not support per-model device IDs through this serving path; choose a runtime profile for that device",
            ));
        }
    }

    if request.config.gpu_layers.is_some() {
        errors.push(unsupported_placement(
            model_id,
            request,
            "selected provider does not support per-model GPU layer settings through this serving path",
        ));
    }

    if request.config.tensor_split.is_some() {
        errors.push(unsupported_placement(
            model_id,
            request,
            "selected provider does not support per-model tensor split settings through this serving path",
        ));
    }

    if request.config.cpu_moe_layers.is_some() {
        errors.push(unsupported_placement(
            model_id,
            request,
            "selected provider does not support per-model expert offload through this serving path",
        ));
    }

    if !supports_context_override && request.config.context_size.is_some() {
        errors.push(unsupported_placement(
            model_id,
            request,
            "selected provider does not support per-model context size through this serving path",
        ));
    }

    errors
}

fn unsupported_placement(
    model_id: &str,
    request: &ServeModelRequest,
    message: impl Into<String>,
) -> ModelServeError {
    ModelServeError::non_critical(ModelServeErrorCode::UnsupportedPlacement, message)
        .for_model(model_id)
        .for_profile(request.config.profile_id.clone())
        .for_provider(request.config.provider)
}
