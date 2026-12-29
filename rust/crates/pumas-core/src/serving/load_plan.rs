//! What a load that nobody is setting up by hand would use and need: the
//! settings for a model that never ran, and the memory a load adds.

use super::run_options::ModelRunOptions;
use crate::models::{
    ModelServingConfig, RuntimeDeviceMode, RuntimeManagementMode, RuntimeProfileConfig,
    RuntimeProfileId, RuntimeProfilesSnapshot,
};
use crate::providers::ProviderRegistry;

/// Memory a load is expected to add; `None` when it is not known.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LoadNeeds {
    pub gpu_bytes: Option<u64>,
    pub system_bytes: Option<u64>,
    /// What does not fit in GPU memory can go into system memory, or the
    /// runtime chooses between them.
    pub spills: bool,
}

/// The needs of a run on `config`'s device, from the estimate the Run panel
/// shows for it.
pub(crate) fn load_needs(options: &ModelRunOptions, config: &ModelServingConfig) -> LoadNeeds {
    let placements = options
        .providers
        .iter()
        .find(|option| option.provider == config.provider)
        .map(|option| option.placements.as_slice())
        .unwrap_or_default();
    let estimate = |mode| {
        let placement = placements.iter().find(|one| one.device_mode == mode)?;
        Some((placement.vram_bytes?, placement.ram_bytes?))
    };
    match config.device_mode {
        // Where the weights go is the runtime's choice, or both; how much
        // there is of them is known either way.
        RuntimeDeviceMode::Auto | RuntimeDeviceMode::Hybrid => {
            let total = [
                RuntimeDeviceMode::Hybrid,
                RuntimeDeviceMode::Gpu,
                RuntimeDeviceMode::Cpu,
            ]
            .into_iter()
            .find_map(estimate)
            .map(|(gpu, system)| gpu.saturating_add(system))
            .or(options.estimate.bytes);
            LoadNeeds {
                gpu_bytes: total,
                system_bytes: None,
                spills: true,
            }
        }
        mode => match estimate(mode) {
            Some((gpu, system)) => LoadNeeds {
                gpu_bytes: (gpu > 0).then_some(gpu),
                system_bytes: (system > 0).then_some(system),
                spills: false,
            },
            None => LoadNeeds::default(),
        },
    }
}

/// The runtime profile a model without a recorded run is loaded on.
#[derive(Debug, Clone, PartialEq)]
pub enum ProfileChoice {
    Config(Box<ModelServingConfig>),
    /// No profile can run it, and why.
    None(String),
}

/// The profile routed to the model, else the default one, else the first one
/// whose runtime can run it; with the device that profile is set to. One that
/// is `full` comes after those with room, unless the model is routed to it.
/// When one is `named`, it is that one or none.
pub(crate) fn choose_profile(
    options: &ModelRunOptions,
    profiles: &RuntimeProfilesSnapshot,
    registry: &ProviderRegistry,
    named: Option<&RuntimeProfileId>,
    full: impl Fn(&RuntimeProfileId) -> bool,
) -> ProfileChoice {
    let runs = |profile: &&RuntimeProfileConfig| {
        profile.enabled
            && named.is_none_or(|named| profile.profile_id == *named)
            && options
                .providers
                .iter()
                .any(|option| option.provider == profile.provider && option.runnable)
            && (profile.management_mode == RuntimeManagementMode::External
                || registry.get(profile.provider).is_some_and(|behavior| {
                    behavior.supports_launch_on_serve(profile.provider_mode)
                }))
    };
    let able = |id: &RuntimeProfileId| {
        let mut all = profiles.profiles.iter();
        all.find(|profile| profile.profile_id == *id && runs(profile))
    };
    let mut routed = profiles
        .routes
        .iter()
        .filter(|route| route.model_id == options.model_id)
        .filter_map(|route| route.profile_id.as_ref());
    let chosen = routed.find_map(able).or_else(|| {
        let default = profiles.default_profile_id.iter().find_map(able);
        let others = || {
            default
                .into_iter()
                .chain(profiles.profiles.iter().filter(runs))
        };
        others()
            .find(|profile| !full(&profile.profile_id))
            .or_else(|| others().next())
    });
    match chosen {
        Some(profile) => ProfileChoice::Config(Box::new(ModelServingConfig {
            provider: profile.provider,
            profile_id: profile.profile_id.clone(),
            device_mode: profile.device.mode,
            device_id: profile.device.device_id.clone(),
            gpu_layers: profile.device.gpu_layers,
            tensor_split: profile.device.tensor_split.clone(),
            cpu_moe_layers: profile.device.cpu_moe_layers,
            context_size: None,
            parallel_requests: None,
            // As the Run panel starts one.
            keep_loaded: true,
            model_alias: None,
        })),
        None => ProfileChoice::None(
            options
                .providers
                .iter()
                .filter(|option| {
                    let set_up = |profile: &RuntimeProfileConfig| {
                        profile.enabled
                            && profile.provider == option.provider
                            && named.is_none_or(|named| profile.profile_id == *named)
                    };
                    profiles.profiles.iter().any(set_up)
                })
                .find_map(|option| Some(option.refusal.as_ref()?.message.clone()))
                .unwrap_or_else(|| match named {
                    Some(named) => {
                        format!("the runtime profile {} cannot run it", named.as_str())
                    }
                    None => "no installed runtime can run it".to_owned(),
                }),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{ModelRuntimeRoute, RuntimeProviderId, RuntimeProviderMode};
    use crate::providers::ExecutableArtifactFormat;
    use crate::serving::{
        plan_model_run_options, FreeMemoryObservation, ModelServingTask, RunOptionFacts,
    };

    const GIB: u64 = 1 << 30;

    fn options(bytes: Option<u64>) -> ModelRunOptions {
        plan_model_run_options(
            &RunOptionFacts {
                model_id: "llm/qwen".into(),
                primary_artifact_format: Some(ExecutableArtifactFormat::Gguf),
                primary_file: Default::default(),
                model_task: ModelServingTask::resolve("llm", [Some("text-generation")]),
                package_bytes: bytes,
                trained_context_tokens: None,
                kv_bytes_per_token: None,
                kv_overstated: false,
                memory: FreeMemoryObservation {
                    ram_free_bytes: Some(40 * GIB),
                    ram_total_bytes: Some(64 * GIB),
                    vram_free_bytes: Some(6 * GIB),
                    vram_total_bytes: Some(24 * GIB),
                },
                draft: Default::default(),
                draft_profile: None,
            },
            &ProviderRegistry::builtin(),
        )
    }

    fn profile(
        id: &str,
        provider: RuntimeProviderId,
        mode: RuntimeProviderMode,
    ) -> RuntimeProfileConfig {
        RuntimeProfileConfig::managed(RuntimeProfileId::parse(id).unwrap(), provider, mode, id)
    }

    fn llama(id: &str) -> RuntimeProfileConfig {
        profile(
            id,
            RuntimeProviderId::LlamaCpp,
            RuntimeProviderMode::LlamaCppDedicated,
        )
    }

    fn chosen(profiles: &RuntimeProfilesSnapshot) -> ModelServingConfig {
        chosen_when(profiles, &[])
    }

    fn chosen_when(profiles: &RuntimeProfilesSnapshot, full: &[&str]) -> ModelServingConfig {
        match choice(profiles, None, full) {
            ProfileChoice::Config(config) => *config,
            ProfileChoice::None(reason) => panic!("{reason}"),
        }
    }

    fn choice(
        profiles: &RuntimeProfilesSnapshot,
        named: Option<&str>,
        full: &[&str],
    ) -> ProfileChoice {
        let named = named.map(|id| RuntimeProfileId::parse(id).unwrap());
        choose_profile(
            &options(None),
            profiles,
            &ProviderRegistry::builtin(),
            named.as_ref(),
            |id| full.contains(&id.as_str()),
        )
    }

    #[test]
    fn the_routed_profile_comes_before_the_default_and_the_first() {
        let mut profiles = RuntimeProfilesSnapshot::empty();
        assert!(matches!(
            choice(&profiles, None, &[]),
            ProfileChoice::None(_)
        ));
        profiles.profiles = vec![
            profile(
                "onnx",
                RuntimeProviderId::OnnxRuntime,
                RuntimeProviderMode::OnnxServe,
            ),
            llama("first"),
            llama("default"),
            llama("routed"),
        ];
        assert_eq!(chosen(&profiles).profile_id.as_str(), "first");
        // The default cannot run it.
        profiles.default_profile_id = RuntimeProfileId::parse("onnx").ok();
        assert_eq!(chosen(&profiles).profile_id.as_str(), "first");
        profiles.default_profile_id = RuntimeProfileId::parse("default").ok();
        assert_eq!(chosen(&profiles).profile_id.as_str(), "default");
        profiles.routes = vec![ModelRuntimeRoute {
            provider: RuntimeProviderId::LlamaCpp,
            model_id: "llm/qwen".into(),
            profile_id: RuntimeProfileId::parse("routed").ok(),
            auto_load: false,
            model_alias: None,
        }];
        assert_eq!(chosen(&profiles).profile_id.as_str(), "routed");
        let named = |id| choice(&profiles, Some(id), &[]);
        assert!(
            matches!(named("first"), ProfileChoice::Config(config) if config.profile_id.as_str() == "first")
        );
        assert!(matches!(named("gone"), ProfileChoice::None(reason) if reason.contains("gone")));
        profiles.profiles[3].enabled = false;
        assert_eq!(chosen(&profiles).profile_id.as_str(), "default");
    }

    #[test]
    fn a_full_profile_comes_last_unless_the_model_is_routed_to_it() {
        let mut profiles = RuntimeProfilesSnapshot::empty();
        profiles.profiles = vec![llama("first"), llama("default"), llama("last")];
        profiles.default_profile_id = RuntimeProfileId::parse("default").ok();
        let chosen = |profiles: &_, full: &[&str]| {
            let config = chosen_when(profiles, full);
            config.profile_id.as_str().to_owned()
        };
        assert_eq!(chosen(&profiles, &["default"]), "first");
        assert_eq!(chosen(&profiles, &["default", "first"]), "last");
        assert_eq!(chosen(&profiles, &["default", "first", "last"]), "default");
        profiles.routes = vec![ModelRuntimeRoute {
            provider: RuntimeProviderId::LlamaCpp,
            model_id: "llm/qwen".into(),
            profile_id: RuntimeProfileId::parse("last").ok(),
            auto_load: false,
            model_alias: None,
        }];
        assert_eq!(chosen(&profiles, &["last"]), "last");
    }

    #[test]
    fn a_model_no_profile_can_run_is_refused_with_the_runtimes_reason() {
        let mut profiles = RuntimeProfilesSnapshot::empty();
        profiles.profiles = vec![profile(
            "onnx",
            RuntimeProviderId::OnnxRuntime,
            RuntimeProviderMode::OnnxServe,
        )];
        let ProfileChoice::None(reason) = choice(&profiles, None, &[]) else {
            panic!("ONNX Runtime does not run a GGUF");
        };
        assert!(reason.contains("artifact format"), "{reason}");
    }

    #[test]
    fn needs_follow_the_device_and_count_all_of_a_model_that_can_spill() {
        let mut profiles = RuntimeProfilesSnapshot::empty();
        profiles.profiles = vec![llama("p")];
        let mut config = chosen(&profiles);
        let mut needs = |mode, bytes| {
            config.device_mode = mode;
            load_needs(&options(bytes), &config)
        };
        for mode in [RuntimeDeviceMode::Auto, RuntimeDeviceMode::Hybrid] {
            assert_eq!(
                needs(mode, Some(10 * GIB)),
                LoadNeeds {
                    gpu_bytes: Some(10 * GIB),
                    system_bytes: None,
                    spills: true
                }
            );
        }
        let gpu = needs(RuntimeDeviceMode::Gpu, Some(10 * GIB));
        assert_eq!((gpu.gpu_bytes, gpu.system_bytes), (Some(10 * GIB), None));
        let cpu = needs(RuntimeDeviceMode::Cpu, Some(10 * GIB));
        assert_eq!((cpu.gpu_bytes, cpu.system_bytes), (None, Some(10 * GIB)));
        assert_eq!(needs(RuntimeDeviceMode::Gpu, None), LoadNeeds::default());
    }
}
