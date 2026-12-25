//! Discovery of the runtime providers this server registers.
//!
//! The desktop renders version management, runtime profile choices and the
//! provider-to-runtime mapping from this projection instead of copying the
//! provider registry. Adding a provider or a field is additive.

use pumas_library::models::{RuntimeDeviceMode, RuntimeProviderId, RuntimeProviderMode};
use pumas_library::plugins::{PluginId, PluginModeId, PluginRegistry};
use pumas_library::providers::preset_options::PresetOption;
use pumas_library::runtime_profiles::DeviceModeSupport;
use pumas_library::serving::parallel_requests::{preset_parallel_requests, PresetParallelRequests};
use pumas_library::serving::ModelRunOptions;
use pumas_library::{
    ExecutableArtifactFormat, ProviderBehavior, ProviderRegistry, ServingRequestControl,
    ServingTask,
};
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RuntimeProvidersOutcome {
    success: bool,
    /// Registered providers in the registry's declared order.
    providers: Vec<RuntimeProviderDescriptor>,
}

/// One registered runtime provider, as the desktop may present it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RuntimeProviderDescriptor {
    provider: RuntimeProviderId,
    /// The plugin's name for display, such as `llama.cpp` (ADR 0014).
    display_name: String,
    /// One sentence about the plugin.
    description: String,
    /// A branded image the desktop ships for this plugin, such as
    /// `torch-icon.svg`. Absent: the desktop draws a monogram.
    #[serde(skip_serializing_if = "Option::is_none")]
    engine_image: Option<String>,
    /// The engine image drawn on a dark background, when the plugin's mark
    /// needs one. Absent: the desktop shows `engine_image` on both themes.
    #[serde(skip_serializing_if = "Option::is_none")]
    engine_image_dark: Option<String>,
    /// What the desktop shows for each provider mode, in `provider_modes`
    /// order.
    provider_mode_labels: Vec<ProviderModeLabel>,
    /// Version-manager app id whose installed versions a managed profile of
    /// this provider launches.
    app_id: String,
    /// Whether this server holds a version manager for `app_id`. False when
    /// the build has none or it failed to initialize.
    version_managed: bool,
    provider_modes: Vec<RuntimeProviderMode>,
    /// Device modes a profile of this provider may request: the declared
    /// modes its installed builds support, or every declared mode when the
    /// runtime records nothing.
    device_modes: Vec<RuntimeDeviceMode>,
    /// The device mode a new preset of this provider starts on, the one its
    /// default preset was made with. Absent when the installed builds support
    /// none of its device modes; `default_device_mode_reason` says why.
    default_device_mode: Option<RuntimeDeviceMode>,
    /// Why `default_device_mode` is what it is, for the desktop to show.
    default_device_mode_reason: String,
    supports_managed_profiles: bool,
    supports_external_profiles: bool,
    /// Primary artifact formats this provider executes.
    artifact_formats: Vec<ExecutableArtifactFormat>,
    /// Tasks this provider serves.
    serving_tasks: Vec<ServingTask>,
    /// Provider modes whose managed profiles start themselves on the first
    /// serve request.
    launch_on_serve_modes: Vec<RuntimeProviderMode>,
    /// For each provider mode, the serve-request fields that may differ from
    /// the selected profile. Every other placement field must be left unset.
    request_controls: Vec<ProviderModeRequestControls>,
    /// For each provider mode whose managed presets set their runtime's
    /// parallel requests, what the setting means and its default. A mode
    /// absent here takes no such setting.
    preset_parallel_requests: Vec<PresetParallelRequests>,
    /// Launch options a managed preset of this provider may set, as its
    /// plugin manifest declares them (`placement.presetOptions`). Absent when
    /// the provider declares none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    preset_options: Vec<PresetOption>,
}

/// The display label of one provider mode, such as `Router`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ProviderModeLabel {
    provider_mode: RuntimeProviderMode,
    label: String,
}

/// The serve-request fields one provider mode accepts per load.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ProviderModeRequestControls {
    provider_mode: RuntimeProviderMode,
    controls: Vec<ServingRequestControl>,
}

impl RuntimeProviderDescriptor {
    /// `inherited_ollama` is Pumas' own `OLLAMA_NUM_PARALLEL`, the default of
    /// an Ollama preset that sets none.
    pub(crate) fn from_behavior(
        behavior: &ProviderBehavior,
        plugins: &PluginRegistry,
        version_managed: bool,
        inherited_ollama: Option<u32>,
    ) -> Self {
        // Every served provider comes from a manifest; the fallbacks only
        // cover a registry built without one (tests of other fields).
        let plugin = plugins.by_provider(&PluginId::from(behavior.provider));
        let backend = plugin.and_then(|plugin| plugin.as_inference_backend());
        let provider_name = PluginId::from(behavior.provider).to_string();
        let support = DeviceModeSupport::narrow(&behavior.device_modes, None);
        Self {
            provider: behavior.provider,
            display_name: plugin
                .map(|plugin| plugin.display_name().to_string())
                .unwrap_or_else(|| provider_name.clone()),
            description: plugin
                .map(|plugin| plugin.description().to_string())
                .unwrap_or_default(),
            engine_image: plugin.and_then(|plugin| plugin.presentation().engine_image),
            engine_image_dark: plugin.and_then(|plugin| plugin.presentation().engine_image_dark),
            provider_mode_labels: behavior
                .provider_modes
                .iter()
                .map(|mode| {
                    let id = PluginModeId::from(*mode);
                    ProviderModeLabel {
                        provider_mode: *mode,
                        label: backend
                            .and_then(|backend| backend.mode(&id))
                            .map(|declared| declared.label.clone())
                            .unwrap_or_else(|| id.to_string()),
                    }
                })
                .collect(),
            app_id: behavior.managed_runtime_app_id.clone(),
            version_managed,
            provider_modes: behavior.provider_modes.clone(),
            device_modes: support.modes,
            default_device_mode: support.default_mode,
            default_device_mode_reason: support.reason,
            supports_managed_profiles: behavior.supports_managed_profiles,
            supports_external_profiles: behavior.supports_external_profiles,
            artifact_formats: behavior.local_artifact_formats.clone(),
            serving_tasks: behavior.serving_tasks.clone(),
            launch_on_serve_modes: behavior
                .provider_modes
                .iter()
                .copied()
                .filter(|mode| behavior.supports_launch_on_serve(*mode))
                .collect(),
            request_controls: behavior
                .provider_modes
                .iter()
                .map(|mode| ProviderModeRequestControls {
                    provider_mode: *mode,
                    controls: behavior.serving_placement_policy.request_controls(*mode),
                })
                .collect(),
            preset_parallel_requests: behavior
                .provider_modes
                .iter()
                .filter_map(|mode| {
                    preset_parallel_requests(behavior.serving_adapter_kind, *mode, inherited_ollama)
                })
                .collect(),
            preset_options: behavior.preset_options.clone(),
        }
    }
}

/// What a client may offer before running one library model: every
/// registered provider with its verdict and placements' memory fit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ModelRunOptionsOutcome {
    success: bool,
    options: ModelRunOptions,
}

impl ModelRunOptionsOutcome {
    pub(crate) fn new(options: ModelRunOptions) -> Self {
        Self {
            success: true,
            options,
        }
    }
}

impl RuntimeProvidersOutcome {
    /// Narrows the device modes of the providers whose runtime app is
    /// `app_id` to `installed`, the modes its installed builds record they
    /// run (see [`DeviceModeSupport::narrow`]), and sets their default.
    pub(crate) fn apply_installed_device_modes(
        &mut self,
        app_id: &str,
        installed: Option<&[RuntimeDeviceMode]>,
    ) {
        for descriptor in &mut self.providers {
            if descriptor.app_id == app_id {
                let support = DeviceModeSupport::narrow(&descriptor.device_modes, installed);
                descriptor.device_modes = support.modes;
                descriptor.default_device_mode = support.default_mode;
                descriptor.default_device_mode_reason = support.reason;
            }
        }
    }

    /// Projects `registry`, asking `is_version_managed` about each provider's
    /// runtime app id. `inherited_ollama` is Pumas' own `OLLAMA_NUM_PARALLEL`
    /// (fixtures and tests pass `None`).
    pub(crate) fn from_registry(
        registry: &ProviderRegistry,
        plugins: &PluginRegistry,
        is_version_managed: impl Fn(&str) -> bool,
        inherited_ollama: Option<u32>,
    ) -> Self {
        Self {
            success: true,
            providers: registry
                .providers()
                .into_iter()
                .map(|behavior| {
                    let managed = is_version_managed(&behavior.managed_runtime_app_id);
                    RuntimeProviderDescriptor::from_behavior(
                        behavior,
                        plugins,
                        managed,
                        inherited_ollama,
                    )
                })
                .collect(),
        }
    }
}

/// Producer-made samples for the desktop conformance tests.
#[cfg(feature = "export-contract")]
pub(crate) fn runtime_provider_fixtures() -> serde_json::Result<serde_json::Value> {
    let plugins = crate::plugins::registry();
    let registry = pumas_library::plugins::ProviderProjection::from_registry(&plugins).providers;
    Ok(serde_json::json!({
        "runtime_providers": RuntimeProvidersOutcome::from_registry(
            &registry,
            &plugins,
            |app_id| app_id != "torch",
            None,
        ),
        "runtime_providers_empty": RuntimeProvidersOutcome::from_registry(
            &ProviderRegistry::from_behaviors([]),
            &PluginRegistry::empty(),
            |_| true,
            None,
        ),
        "model_run_options": ModelRunOptionsOutcome::new(run_options_fixture(&registry, true)),
        "model_run_options_unsampled": ModelRunOptionsOutcome::new(
            run_options_fixture(&registry, false),
        ),
    }))
}

#[cfg(feature = "export-contract")]
fn run_options_fixture(registry: &ProviderRegistry, sampled: bool) -> ModelRunOptions {
    use pumas_library::models::{RuntimeManagementMode, RuntimeProfileId};
    use pumas_library::serving::{
        plan_model_run_options, FreeMemoryObservation, RunOptionFacts, RunOptionProfile,
        RunOptionsDraft,
    };
    const GIB: u64 = 1 << 30;
    let some = |bytes: u64| sampled.then_some(bytes);
    plan_model_run_options(
        &RunOptionFacts {
            model_id: "llm/qwen/qwen3-8b".into(),
            primary_artifact_format: Some(ExecutableArtifactFormat::Gguf),
            reranker_without_ranking_head: false,
            model_task: pumas_library::serving::ModelServingTask::resolve(
                "llm",
                [Some("text-generation")],
            ),
            package_bytes: Some(5 * GIB),
            trained_context_tokens: sampled.then_some(32_768),
            kv_bytes_per_token: some(128 * 1024),
            kv_overstated: false,
            memory: FreeMemoryObservation {
                ram_free_bytes: some(40 * GIB),
                ram_total_bytes: some(64 * GIB),
                vram_free_bytes: some(20 * GIB),
                vram_total_bytes: some(24 * GIB),
            },
            // A dedicated llama.cpp run with a context, so the fixture carries
            // a slot plan and context bytes.
            draft: RunOptionsDraft {
                profile_id: RuntimeProfileId::parse("llama-dedicated").ok(),
                device_mode: Some(RuntimeDeviceMode::Gpu),
                context_size: Some(8192),
                parallel_requests: None,
            },
            draft_profile: Some(RunOptionProfile {
                provider: RuntimeProviderId::LlamaCpp,
                provider_mode: RuntimeProviderMode::LlamaCppDedicated,
                management_mode: RuntimeManagementMode::Managed,
                device_mode: RuntimeDeviceMode::Gpu,
                parallel_requests: None,
            }),
        },
        registry,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projects_every_builtin_provider_with_its_runtime_app_and_modes() {
        let registry = ProviderRegistry::builtin();
        let outcome = RuntimeProvidersOutcome::from_registry(
            &registry,
            &PluginRegistry::empty(),
            |app_id| app_id == "onnx-runtime",
            None,
        );
        let value = serde_json::to_value(&outcome).unwrap();

        assert_eq!(value["success"], true);
        let providers = value["providers"].as_array().unwrap();
        let ids: Vec<_> = providers
            .iter()
            .map(|provider| provider["provider"].as_str().unwrap())
            .collect();
        let mut expected = vec![
            "ollama",
            "llama_cpp",
            "onnx_runtime",
            "torch",
            "trellis_cpp",
            "sd_cpp",
            "strata",
        ];
        if pumas_library::basalt_distribution::available() {
            expected.push("basalt");
        }
        assert_eq!(ids, expected);

        let onnx = &providers[2];
        assert_eq!(
            onnx,
            &serde_json::json!({
                "provider": "onnx_runtime",
                // No manifest in this registry: the raw ids stand in.
                "display_name": "onnx_runtime",
                "description": "",
                "provider_mode_labels": [
                    {"provider_mode": "onnx_serve", "label": "onnx_serve"}
                ],
                "app_id": "onnx-runtime",
                "version_managed": true,
                "provider_modes": ["onnx_serve"],
                "device_modes": ["auto", "cpu", "gpu"],
                "default_device_mode": "auto",
                "default_device_mode_reason": "The installed runtime records no device support, so the default follows the runtime's declared device order.",
                "supports_managed_profiles": true,
                "supports_external_profiles": false,
                "artifact_formats": ["onnx"],
                "serving_tasks": ["embedding", "reranking"],
                "launch_on_serve_modes": [],
                "request_controls": [{"provider_mode": "onnx_serve", "controls": []}],
                "preset_parallel_requests": [],
            })
        );
        let llama = &providers[1];
        assert_eq!(
            llama["launch_on_serve_modes"],
            serde_json::json!(["llama_cpp_router", "llama_cpp_dedicated"])
        );
        assert_eq!(
            llama["request_controls"],
            serde_json::json!([
                {"provider_mode": "llama_cpp_router", "controls": ["context_size"]},
                {"provider_mode": "llama_cpp_dedicated",
                 "controls": ["device_mode", "device_id", "gpu_layers", "tensor_split", "context_size", "cpu_moe_layers", "parallel_requests"]},
            ])
        );
        // Presets of both llama.cpp modes take parallel requests: the
        // router's for every model, the dedicated one's as a run default.
        let presets = llama["preset_parallel_requests"].as_array().unwrap();
        assert_eq!(presets[0]["provider_mode"], "llama_cpp_router");
        assert_eq!(presets[0]["scope"], "preset");
        assert_eq!(presets[0]["default_slots"], 4);
        assert_eq!(presets[1]["scope"], "per_run");
        assert_eq!(presets[1]["default_slots"], serde_json::Value::Null);
        assert_eq!(
            providers[0]["preset_parallel_requests"][0]["default_slots"],
            1
        );
        assert_eq!(providers[1]["app_id"], "llama-cpp");
        assert_eq!(providers[1]["version_managed"], false);
        assert_eq!(
            providers[3]["device_modes"],
            serde_json::json!(["gpu", "hybrid", "cpu"])
        );
    }

    #[test]
    fn a_cpu_only_torch_install_narrows_torch_to_the_cpu() {
        let registry = ProviderRegistry::builtin();
        let mut outcome = RuntimeProvidersOutcome::from_registry(
            &registry,
            &PluginRegistry::empty(),
            |_| true,
            None,
        );
        outcome.apply_installed_device_modes("torch", Some(&[RuntimeDeviceMode::Cpu]));
        let value = serde_json::to_value(&outcome).unwrap();
        let providers = value["providers"].as_array().unwrap();
        let modes = |id: &str| {
            providers
                .iter()
                .find(|provider| provider["provider"] == id)
                .unwrap()["device_modes"]
                .clone()
        };
        assert_eq!(modes("torch"), serde_json::json!(["cpu"]));
        let torch = providers
            .iter()
            .find(|provider| provider["provider"] == "torch")
            .unwrap();
        assert_eq!(torch["default_device_mode"], "cpu");
        // A build that runs none of Torch's modes has no default, with why.
        outcome.apply_installed_device_modes("torch", Some(&[]));
        let value = serde_json::to_value(&outcome).unwrap();
        let torch = value["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|provider| provider["provider"] == "torch")
            .unwrap()
            .clone();
        assert!(torch["default_device_mode"].is_null());
        assert!(torch["default_device_mode_reason"]
            .as_str()
            .unwrap()
            .contains("no default preset"));
        // Other providers keep their own modes.
        assert_eq!(
            modes("onnx_runtime"),
            serde_json::json!(["auto", "cpu", "gpu"])
        );
    }
}
