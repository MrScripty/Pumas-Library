//! stable-diffusion.cpp serving adapter (ADR 0011): one managed `sd-server`
//! process per multi-component image or video model.
//!
//! Serving refuses a model without a component declaration, checks that the
//! host can run the installed build (platform, NVIDIA driver for a CUDA
//! build), and launches the profile's process with the declared component
//! files. The model is published as served only when the process is owned and
//! listening, has printed its ready line, answers its status with the launch
//! key, and its own recipe for the model is satisfied by the declaration: every
//! required slot filled, one slot of each alternative group, and no slot the
//! recipe does not have. The recipe and the loaded model's capabilities are
//! kept as the served model's facts.
use super::serving::{
    current_serving_snapshot, decorate_serving_snapshot, effective_gateway_alias_from_config,
    non_critical_failure_response, serving_error,
};
use crate::sd_cpp_runtime::{self, Capabilities, ServedFacts};
use crate::server::AppState;
use pumas_library::model_library::parts::RecipeCatalog;
use pumas_library::models::{
    ModelServeErrorCode, RuntimeLifecycleState, RuntimeProfileId, RuntimeProviderId,
    RuntimeProviderMode, ServeModelRequest, ServeModelResponse, ServedModelLoadState,
    ServedModelStatus, UnserveModelRequest, UnserveModelResponse,
};
use pumas_library::runtime_profiles::OwnedRuntimeProfileObservation;
use pumas_library::sd_cpp_distribution as sd;
use serde_json::Value;
use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

/// What `sd-server` logs once it accepts connections.
const READY_LINE: &str = "listening on: http://";
/// How long a launched server may take to listen. Components load on the
/// first generation, so listening is quick; the budget covers process start
/// and backend initialization.
const READINESS_BUDGET: Duration = Duration::from_secs(90);

/// [`serve_sd_cpp_model`]'s future, boxed in this function's own frame so
/// that the serve dispatch, which every serve uses, holds only the box.
pub(super) fn boxed_serve_sd_cpp_model<'a>(
    state: &'a AppState,
    request: ServeModelRequest,
    operation: &'a pumas_library::serving::ServingLoadOperation,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = pumas_library::Result<Value>> + Send + 'a>>
{
    Box::pin(serve_sd_cpp_model(state, request, operation))
}

/// The recipes of the stable-diffusion.cpp version a model is served with,
/// for telling which parts it needs: the one `profile` launches, else the
/// active one.
pub(super) async fn recipe_catalog(state: &AppState, profile: Option<&str>) -> RecipeCatalog {
    let read = async {
        if let Some(reason) = sd::host_unavailable_reason() {
            return Err(reason);
        }
        let not_installed = "no version is installed and active. Install stable-diffusion.cpp \
                             in its settings, then come back here.";
        let manager = super::get_version_manager(state, "sd-cpp")
            .await
            .ok_or("this build does not manage its versions")?;
        let lease = manager.lifecycle_lease().await;
        let profiles = state
            .api
            .get_runtime_profiles_snapshot()
            .await
            .map_err(|error| error.to_string())?
            .snapshot
            .profiles;
        let profile = profiles.iter().find(|known| {
            known.provider == RuntimeProviderId::SdCpp && Some(known.profile_id.as_str()) == profile
        });
        let (tag, version_dir) = match profile {
            Some(profile) => match super::resolve_profile_runtime_version(
                state,
                &manager,
                &profile.profile_id,
                None,
            )
            .await
            .map_err(|error| error.to_string())?
            {
                Ok(version) => version,
                Err(super::ProfileRuntimeVersionRefusal::NoActiveVersion) => {
                    return Err(not_installed.into())
                }
                Err(super::ProfileRuntimeVersionRefusal::NotInstalled(reason)) => {
                    return Err(reason)
                }
            },
            None => {
                let tag = manager
                    .get_active_version()
                    .await
                    .map_err(|error| error.to_string())?
                    .ok_or(not_installed)?;
                let version_dir = manager
                    .version_path(&tag)
                    .map_err(|error| error.to_string())?;
                (tag, version_dir)
            }
        };
        state
            .sd_cpp_runtimes
            .installed_recipes(&version_dir, lease)
            .await
            .map_err(|reason| format!("version {tag}: {reason}"))
    };
    match read.await {
        Ok(recipes) => RecipeCatalog {
            recipes: recipes.iter().map(Into::into).collect(),
            unavailable: None,
        },
        Err(reason) => RecipeCatalog {
            recipes: Vec::new(),
            unavailable: Some(crate::public_text::public_reason_within(&reason, 512)),
        },
    }
}

async fn serve_sd_cpp_model(
    state: &AppState,
    request: ServeModelRequest,
    operation: &pumas_library::serving::ServingLoadOperation,
) -> pumas_library::Result<Value> {
    let refuse = |code, message: String| serving_error(code, message, &request);
    if let Some(reason) = sd::host_unavailable_reason() {
        let error = refuse(ModelServeErrorCode::UnsupportedProvider, reason);
        return non_critical_failure_response(state, error).await;
    }
    let profile = state
        .api
        .get_runtime_profiles_snapshot()
        .await?
        .snapshot
        .profiles
        .into_iter()
        .find(|profile| profile.profile_id == request.config.profile_id);
    if profile.map(|profile| profile.provider_mode) != Some(RuntimeProviderMode::SdServe) {
        let error = refuse(
            ModelServeErrorCode::ProfileNotFound,
            "the selected profile is not a stable-diffusion.cpp (sd_serve) profile".into(),
        );
        return non_critical_failure_response(state, error).await;
    }
    let declared = match state.api.get_model_components(&request.model_id).await {
        Ok(Some(declared)) => declared,
        Ok(None) => {
            let error = refuse(
                ModelServeErrorCode::ModelNotExecutable,
                format!(
                    "stable-diffusion.cpp loads {} from several files, and none are connected \
                     yet (it declares no components). Connect them under Parts in the \
                     model's details, or with set_model_components.",
                    request.model_id
                ),
            );
            return non_critical_failure_response(state, error).await;
        }
        Err(error) => {
            let error = refuse(ModelServeErrorCode::ModelNotFound, error.to_string());
            return non_critical_failure_response(state, error).await;
        }
    };
    let endpoint = match state
        .api
        .resolve_model_runtime_profile_endpoint(
            RuntimeProviderId::SdCpp,
            &request.model_id,
            Some(request.config.profile_id.clone()),
        )
        .await
    {
        Ok(endpoint) => endpoint,
        Err(error) => {
            let error = refuse(
                ModelServeErrorCode::EndpointUnavailable,
                format!(
                    "the stable-diffusion.cpp profile has no serving endpoint: {}",
                    crate::public_text::public_reason_within(&error.to_string(), 512)
                ),
            );
            return non_critical_failure_response(state, error).await;
        }
    };
    let Some(version_manager) = super::get_version_manager(state, "sd-cpp").await else {
        let error = refuse(
            ModelServeErrorCode::MissingRuntime,
            "stable-diffusion.cpp runtime versions are not available in this build".into(),
        );
        return non_critical_failure_response(state, error).await;
    };
    // Held until the launched process records its PID, so the version cannot
    // be removed in between.
    let lease = version_manager.lifecycle_lease().await;
    let (tag, version_dir) = match super::resolve_profile_runtime_version(
        state,
        &version_manager,
        &request.config.profile_id,
        None,
    )
    .await?
    {
        Ok(version) => version,
        Err(super::ProfileRuntimeVersionRefusal::NoActiveVersion) => {
            let error = refuse(
                ModelServeErrorCode::MissingRuntime,
                "No stable-diffusion.cpp runtime version is active; install one and select it, \
                 or set the profile's runtime version"
                    .into(),
            );
            return non_critical_failure_response(state, error).await;
        }
        Err(super::ProfileRuntimeVersionRefusal::NotInstalled(reason)) => {
            let error = refuse(ModelServeErrorCode::MissingRuntime, reason);
            return non_critical_failure_response(state, error).await;
        }
    };
    if let Some(reason) = host_driver_refusal(&version_dir).await {
        let error = refuse(ModelServeErrorCode::DeviceUnavailable, reason);
        return non_critical_failure_response(state, error).await;
    }
    let launched = state
        .api
        .launch_runtime_profile_for_model_with_receipt(
            request.config.profile_id.clone(),
            &tag,
            &version_dir,
            Some(&request.model_id),
            None,
        )
        .await;
    drop(lease);
    let owned = match launched {
        Ok(receipt) if receipt.response.success => receipt.observation,
        Ok(receipt) => {
            let message = receipt.response.error.unwrap_or_else(|| {
                "stable-diffusion.cpp did not start for the selected model".into()
            });
            let error = refuse(ModelServeErrorCode::ProviderLoadFailed, message);
            return non_critical_failure_response(state, error).await;
        }
        Err(error) => {
            let error = refuse(
                ModelServeErrorCode::ProviderLoadFailed,
                format!(
                    "stable-diffusion.cpp could not be launched for the selected model: {}",
                    crate::public_text::public_reason_within(&error.to_string(), 512)
                ),
            );
            return non_critical_failure_response(state, error).await;
        }
    };
    // The profile now runs a new process: facts of the one it replaced no
    // longer apply. A refused launch (such as a profile still serving
    // another model) leaves that model's facts in place.
    state.sd_cpp_runtimes.forget(&request.config.profile_id);
    // Cleanup after a failed start stops the process launched here, by its
    // generation, and says when it could not.
    let generation = owned.as_ref().map(|owned| owned.generation);
    let stop = || async {
        let profile = request.config.profile_id.clone();
        let stopped = match generation {
            Some(generation) => {
                state
                    .api
                    .stop_runtime_profile_if_generation(profile, generation)
                    .await
            }
            None => state.api.stop_runtime_profile(profile).await,
        };
        if let Err(error) = stopped {
            tracing::warn!(%error, "could not stop stable-diffusion.cpp after a failed start");
        }
    };
    let ready = await_readiness(state, &request.config.profile_id, owned.as_ref(), &endpoint).await;
    let (owned, key) = match ready {
        Ok(ready) => ready,
        Err(message) => {
            // A process that never became ready is not left running.
            stop().await;
            let error = refuse(ModelServeErrorCode::ProviderLoadFailed, message);
            return non_critical_failure_response(state, error).await;
        }
    };
    let facts = match served_facts(&state.sd_cpp_runtimes, endpoint.as_str(), &key, &declared).await
    {
        Ok(facts) => facts,
        Err(message) => {
            stop().await;
            let error = refuse(ModelServeErrorCode::ModelNotExecutable, message);
            return non_critical_failure_response(state, error).await;
        }
    };
    let status = ServedModelStatus {
        model_id: request.model_id.clone(),
        model_alias: Some(effective_gateway_alias_from_config(&request)),
        provider: RuntimeProviderId::SdCpp,
        profile_id: request.config.profile_id.clone(),
        load_state: ServedModelLoadState::Loaded,
        device_mode: request.config.device_mode,
        device_id: request.config.device_id.clone(),
        gpu_layers: None,
        tensor_split: None,
        context_size: None,
        keep_loaded: request.config.keep_loaded,
        endpoint_url: Some(endpoint),
        memory_bytes: None,
        loaded_at: None,
        last_error: None,
        tool_calls: None,
        reasoning: None,
    };
    state
        .sd_cpp_runtimes
        .record(&request.config.profile_id, facts);
    let mut snapshot = match state
        .api
        .record_served_model_for_operation_and_owned_profile(operation, status.clone(), owned)
    {
        Ok(snapshot) => snapshot,
        Err(error) => {
            state.sd_cpp_runtimes.forget(&request.config.profile_id);
            // Only the process launched here is stopped; one a later serve
            // started on the profile keeps running.
            if let Err(stop) = state
                .api
                .stop_runtime_profile_if_generation(
                    request.config.profile_id.clone(),
                    owned.generation,
                )
                .await
            {
                tracing::warn!(%stop, "could not stop stable-diffusion.cpp after a failed publication");
            }
            let error = refuse(
                ModelServeErrorCode::ProviderLoadFailed,
                format!(
                    "stable-diffusion.cpp exited or changed before serving publication: {}",
                    crate::public_text::public_reason_within(&error.to_string(), 512)
                ),
            );
            return non_critical_failure_response(state, error).await;
        }
    };
    decorate_serving_snapshot(state, &mut snapshot);
    Ok(serde_json::to_value(ServeModelResponse {
        success: true,
        error: None,
        loaded: true,
        loaded_models_unchanged: false,
        status: Some(status),
        load_error: None,
        snapshot: Some(snapshot),
    })?)
}

/// Read the runtime's recipe for the model and its generation capabilities,
/// and check the declaration against the recipe.
async fn served_facts(
    runtimes: &sd_cpp_runtime::SdCppRuntimes,
    endpoint: &str,
    key: &str,
    declared: &pumas_library::model_library::components::ModelComponents,
) -> Result<ServedFacts, String> {
    use pumas_library::sd_cpp_distribution::COMPONENTS_RUNTIME as SD_CPP_RUNTIME;
    if declared.runtime != SD_CPP_RUNTIME {
        return Err(format!(
            "the model's components are declared for runtime {:?}, not stable-diffusion.cpp \
             ({SD_CPP_RUNTIME})",
            declared.runtime
        ));
    }
    let wanted = declared
        .recipe
        .as_deref()
        .ok_or("the model's stable-diffusion.cpp declaration names no recipe")?;
    let recipes = runtimes
        .recipes(endpoint, key)
        .await
        .map_err(|error| format!("the recipe catalog could not be read: {error}"))?;
    let recipe = recipes
        .into_iter()
        .find(|recipe| recipe.id == wanted)
        .ok_or_else(|| {
            format!(
                "the installed stable-diffusion.cpp has no recipe {:?}; declare one of its \
                 recipes for this model",
                wanted
            )
        })?;
    let filled: HashSet<&str> = declared
        .slots
        .iter()
        .map(|slot| slot.slot.as_str())
        .collect();
    let unknown = sd_cpp_runtime::unknown_slots(&recipe, &filled);
    if !unknown.is_empty() {
        return Err(format!(
            "recipe {} has no slot {}; the declaration fills slots the recipe does not load",
            recipe.id,
            unknown.join(", ")
        ));
    }
    let missing = sd_cpp_runtime::missing_slots(&recipe, &filled);
    if !missing.is_empty() {
        return Err(format!(
            "recipe {} needs {} that the declaration does not fill",
            recipe.id,
            missing.join("; ")
        ));
    }
    let capabilities: Capabilities = runtimes
        .get(endpoint, key, "/sdcpp/v1/capabilities")
        .await
        .map_err(|error| format!("the runtime's capabilities could not be read: {error}"))?;
    if capabilities.supported_modes.is_empty() {
        return Err("stable-diffusion.cpp reports no generation mode for the model".into());
    }
    Ok(ServedFacts {
        endpoint: endpoint.to_owned(),
        key: key.to_owned(),
        recipe,
        capabilities,
        audio: filled.contains("audio_vae"),
    })
}

/// Why the host's NVIDIA driver cannot run the installed build, if it cannot.
async fn host_driver_refusal(version_dir: &Path) -> Option<String> {
    let version_dir = version_dir.to_path_buf();
    tokio::task::spawn_blocking(move || {
        use pumas_library::platform::nvidia_driver;
        use pumas_library::trellis_cpp_distribution as native;
        let required = pumas_library::sd_cpp_distribution::installed_cuda_major(&version_dir)?;
        let driver = match nvidia_driver::probe() {
            nvidia_driver::NvidiaDriverStatus::Missing => None,
            nvidia_driver::NvidiaDriverStatus::Supports(version) => Some(version),
            nvidia_driver::NvidiaDriverStatus::Unreported => return None,
        };
        native::driver_refusal(
            "stable-diffusion.cpp",
            Some(required),
            driver,
            nvidia_driver::NVIDIA_DRIVER_DOWNLOAD_URL,
        )
    })
    .await
    .ok()
    .flatten()
}

/// Wait until the process is owned, listening, has logged its ready line and
/// answers its status with the launch key. Returns the key.
async fn await_readiness<'a>(
    state: &AppState,
    profile_id: &RuntimeProfileId,
    owned: Option<&'a OwnedRuntimeProfileObservation>,
    endpoint: &pumas_library::models::RuntimeEndpointUrl,
) -> Result<(&'a OwnedRuntimeProfileObservation, String), String> {
    let owned = owned.ok_or("stable-diffusion.cpp launch has no owned process")?;
    if owned.state != RuntimeLifecycleState::Running || owned.pid.is_none() {
        return Err("the stable-diffusion.cpp process is not running".into());
    }
    if &owned.endpoint_url != endpoint {
        return Err("the stable-diffusion.cpp endpoint changed during launch".into());
    }
    // The launch writes its key beside the process log, in the profile's own
    // runtime directory.
    let log = super::serving_trellis::log_path(state, profile_id).await;
    let runtime_dir = log
        .as_deref()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or("the profile's runtime directory is unknown")?;
    let key = tokio::task::spawn_blocking(move || sd::read_api_key(&runtime_dir))
        .await
        .map_err(|_| "the launch key could not be read".to_string())?
        .map_err(|error| format!("the launch key could not be read: {error}"))?;
    let deadline = tokio::time::Instant::now() + READINESS_BUDGET;
    loop {
        let current = state
            .api
            .observe_owned_runtime_profile(profile_id)
            .map_err(|_| {
                "stable-diffusion.cpp process ownership could not be observed".to_string()
            })?;
        if current.as_ref() != Some(owned) {
            let tail = match &log {
                Some(log) => super::serving_trellis::log_tail(log).await,
                None => String::new(),
            };
            return Err(format!(
                "stable-diffusion.cpp exited during startup{}",
                if tail.is_empty() {
                    String::new()
                } else {
                    format!("; its log ends: {tail}")
                }
            ));
        }
        let listening = state
            .api
            .owned_runtime_profile_has_listener(profile_id, owned)
            .unwrap_or(false);
        let announced = match &log {
            Some(log) => tokio::fs::read(log)
                .await
                .map(|bytes| {
                    bytes
                        .windows(READY_LINE.len())
                        .any(|window| window == READY_LINE.as_bytes())
                })
                .unwrap_or(false),
            None => true,
        };
        if listening && announced {
            let status: Result<Value, _> = state
                .sd_cpp_runtimes
                .get(endpoint.as_str(), &key, "/sdcpp/v1/models/status")
                .await;
            if status.is_ok() {
                return Ok((owned, key));
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("stable-diffusion.cpp did not start listening in time".into());
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

pub(super) async fn unserve_sd_cpp_model(
    state: &AppState,
    _request: UnserveModelRequest,
    profile_id: RuntimeProfileId,
    _model_alias: String,
) -> pumas_library::Result<Value> {
    // The serving lookup found this model on the profile under its lifecycle
    // lock; stop the process it runs on, by its generation.
    let stopped = match state.api.observe_owned_runtime_profile(&profile_id) {
        Ok(Some(owned)) => {
            state
                .api
                .stop_runtime_profile_if_generation(profile_id.clone(), owned.generation)
                .await
        }
        // No owned process: the profile's own stop settles what is left.
        Ok(None) => state.api.stop_runtime_profile(profile_id.clone()).await,
        Err(error) => Err(error),
    };
    // A process that stopped, or was already gone, takes its facts with it;
    // one that could not be stopped keeps serving with them.
    if stopped.is_ok() {
        state.sd_cpp_runtimes.forget(&profile_id);
    }
    Ok(serde_json::to_value(UnserveModelResponse {
        success: true,
        error: stopped.as_ref().err().map(|error| {
            format!(
                "stable-diffusion.cpp runtime profile could not be stopped: {}",
                crate::public_text::public_reason_within(&error.to_string(), 512)
            )
        }),
        unloaded: stopped.unwrap_or(false),
        force_also_stops: Vec::new(),
        snapshot: Some(current_serving_snapshot(state).await?),
    })?)
}

#[cfg(test)]
#[path = "serving_sd_cpp_tests.rs"]
mod tests;
