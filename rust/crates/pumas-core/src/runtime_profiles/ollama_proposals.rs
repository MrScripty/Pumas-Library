//! Moving a model that was served through the retired local Ollama to
//! llama.cpp, when the person accepts it (see [`crate::local_ollama`]).

use super::launch_specs::derive_managed_profile_launch_specs;
use super::{validate_profile_provider_behavior, RuntimeProfileService};
use crate::local_ollama::first_supported_profile;
use crate::models::{
    ModelRuntimeRoute, RuntimeDeviceMode, RuntimeManagementMode, RuntimeProfileConfig,
    RuntimeProfileId, RuntimeProfileMutationResponse, RuntimeProfilesConfigFile, RuntimeProviderId,
    RuntimeProviderMode,
};
use crate::providers::ProviderBehavior;
use crate::serving::parallel_requests::{preset_refusal, SlotRuntime};
use crate::{PumasError, Result};

/// The llama.cpp preset proposed for a model, and whether it is new.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ProposedProfile {
    pub profile: RuntimeProfileConfig,
    pub creates: bool,
}

/// The llama.cpp preset for a model served on the Ollama profile `from`: the
/// one the model already has a llama.cpp route to, else an existing router
/// preset with the same device and slots, else a new one that copies them.
///
/// A device mode llama.cpp does not offer (Ollama's `hybrid`) becomes `auto`,
/// where llama.cpp places what fits on the GPU and the rest in system memory.
pub(crate) fn propose_llama_cpp_profile(
    profiles: &[RuntimeProfileConfig],
    routes: &[ModelRuntimeRoute],
    llama_cpp: &ProviderBehavior,
    model_id: &str,
    from: Option<&RuntimeProfileConfig>,
) -> ProposedProfile {
    let existing = |profile: &RuntimeProfileConfig| ProposedProfile {
        profile: profile.clone(),
        creates: false,
    };
    let routed = routes
        .iter()
        .find(|route| route.provider == RuntimeProviderId::LlamaCpp && route.model_id == model_id)
        .and_then(|route| route.profile_id.as_ref())
        .and_then(|id| profiles.iter().find(|profile| &profile.profile_id == id));
    if let Some(profile) = routed {
        return existing(profile);
    }

    let mut device = from.map(|from| from.device.clone()).unwrap_or_default();
    if !llama_cpp.device_modes.contains(&device.mode) {
        device.mode = RuntimeDeviceMode::Auto;
    }
    let mut scheduler = from.map(|from| from.scheduler.clone()).unwrap_or_default();
    scheduler.parallel_requests = scheduler
        .parallel_requests
        .filter(|slots| preset_refusal(Some(SlotRuntime::LlamaCppRouter), *slots).is_none());

    let matching = profiles.iter().find(|profile| {
        profile.provider == RuntimeProviderId::LlamaCpp
            && profile.provider_mode == RuntimeProviderMode::LlamaCppRouter
            && profile.management_mode == RuntimeManagementMode::Managed
            && profile.enabled
            && profile.device == device
            && profile.scheduler.parallel_requests == scheduler.parallel_requests
    });
    if let Some(profile) = matching {
        return existing(profile);
    }

    let source = from.map_or("ollama", |from| from.profile_id.as_str());
    let base = format!("llama-cpp-from-{source}");
    let taken = |id: &str| {
        profiles
            .iter()
            .any(|profile| profile.profile_id.as_str() == id)
    };
    let id = std::iter::once(base.clone())
        .chain((2..).map(|n| format!("{base}-{n}")))
        .find(|id| !taken(id))
        .and_then(|id| RuntimeProfileId::parse(id).ok())
        // A name too long to extend still gets an id of its own.
        .unwrap_or_else(|| {
            RuntimeProfileId::parse(format!("llama-cpp-{}", uuid::Uuid::new_v4().simple()))
                .expect("a UUID is a valid profile id")
        });
    let name = from.map_or_else(
        || "llama.cpp".to_string(),
        |from| format!("llama.cpp ({})", from.name.trim()),
    );
    ProposedProfile {
        profile: RuntimeProfileConfig {
            device,
            scheduler,
            ..RuntimeProfileConfig::managed(
                id,
                RuntimeProviderId::LlamaCpp,
                RuntimeProviderMode::LlamaCppRouter,
                name,
            )
        },
        creates: true,
    }
}

/// The Ollama profile a route served its model on: the one it names, else
/// the only one there is.
pub(crate) fn ollama_profile_of<'a>(
    profiles: &'a [RuntimeProfileConfig],
    route: &ModelRuntimeRoute,
) -> Option<&'a RuntimeProfileConfig> {
    let mut ollama = profiles
        .iter()
        .filter(|profile| profile.provider == RuntimeProviderId::Ollama);
    match &route.profile_id {
        Some(id) => ollama.find(|profile| &profile.profile_id == id),
        None => ollama.next().filter(|_| ollama.next().is_none()),
    }
}

impl RuntimeProfileService {
    /// Moves one model from its Ollama route to the proposed llama.cpp
    /// preset, in one write: the preset is added when it is new, the model's
    /// llama.cpp route is set with `model_alias`, and the Ollama route goes.
    /// A llama.cpp route the model already has keeps its preset, and its name
    /// when it has one.
    pub(crate) async fn accept_ollama_proposal(
        &self,
        model_id: String,
        model_alias: String,
    ) -> Result<RuntimeProfileMutationResponse> {
        let launcher_root = self.launcher_root.clone();
        let registry = self.provider_registry.clone();
        self.mutate_config(move |config: &mut RuntimeProfilesConfigFile| {
            let is_old = |route: &ModelRuntimeRoute| {
                route.provider == RuntimeProviderId::Ollama && route.model_id == model_id
            };
            let Some(old) = config.routes.iter().find(|route| is_old(route)).cloned() else {
                return Err(PumasError::InvalidParams {
                    message: format!("{model_id} was not served through local Ollama"),
                });
            };
            let Some(llama_cpp) = registry.get(RuntimeProviderId::LlamaCpp) else {
                return Err(PumasError::InvalidParams {
                    message: "llama.cpp is not available in this Pumas".to_string(),
                });
            };
            let proposed = propose_llama_cpp_profile(
                &config.profiles,
                &config.routes,
                llama_cpp,
                &model_id,
                ollama_profile_of(&config.profiles, &old),
            );
            let profile_id = proposed.profile.profile_id.clone();
            if proposed.creates {
                validate_profile_provider_behavior(&proposed.profile, &registry)?;
                config.profiles.push(proposed.profile);
                derive_managed_profile_launch_specs(&launcher_root, config, &registry)?;
            }
            config.routes.retain(|route| !is_old(route));
            match config.routes.iter_mut().find(|route| {
                route.provider == RuntimeProviderId::LlamaCpp && route.model_id == model_id
            }) {
                Some(route) => {
                    route.profile_id.get_or_insert(profile_id.clone());
                    route.model_alias.get_or_insert(model_alias);
                }
                None => config.routes.push(ModelRuntimeRoute {
                    provider: RuntimeProviderId::LlamaCpp,
                    model_id,
                    profile_id: Some(profile_id.clone()),
                    auto_load: old.auto_load,
                    model_alias: Some(model_alias),
                }),
            }
            if config.default_profile_id.is_none() {
                config.default_profile_id = first_supported_profile(&config.profiles);
            }
            Ok(RuntimeProfileMutationResponse::success(Some(profile_id)))
        })
        .await
    }
}
