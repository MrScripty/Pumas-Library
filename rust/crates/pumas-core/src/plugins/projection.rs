//! `ProviderBehavior` as a projection of an inference backend's manifest
//! (ADR 0014 section 1: "`ProviderBehavior` becomes a validated in-memory
//! projection of it").
//!
//! Every field comes from manifest data except four provider-named enums the
//! serving and launch code still matches on until phases 3 to 5 replace them
//! (section 6). Those are chosen here from the manifest's adapter module id
//! and mode ids, the phase 1 bridge to today's Tier 3 code: the serving
//! adapter kind, the managed launch target of each mode, the placement policy
//! of a plugin with a `placement` part, and which protocol unload a Tier 2
//! worker speaks. A manifest whose ids name none of them, or whose declared
//! controls disagree with that code, is not projected and says why.

use super::manifest::{AdapterPart, AdapterTier, InferenceBackendManifest, UnloadKind};
use super::registry::PluginRegistry;
use crate::models::{RuntimeProviderId, RuntimeProviderMode};
use crate::providers::{
    ProviderBehavior, ProviderBinaryLaunchTarget, ProviderLaunchKind,
    ProviderManagedLaunchStrategy, ProviderManagedLaunchTarget, ProviderRegistry,
    ProviderServingAdapterKind, ProviderServingPlacementPolicy, ProviderUnloadBehavior,
};

impl ProviderBehavior {
    /// Projects one inference backend manifest.
    pub fn from_manifest(manifest: &InferenceBackendManifest) -> Result<Self, String> {
        let plugin = &manifest.id;
        let provider_id = manifest.provider_id();
        let provider = RuntimeProviderId::try_from(&provider_id).map_err(|reason| {
            format!("plugin {plugin} cannot be served by this Pumas: {reason}")
        })?;
        let serving_adapter_kind = legacy_adapter_kind(manifest)?;
        let mut provider_modes = Vec::new();
        let mut managed_launch_strategies = Vec::new();
        for mode in &manifest.worker.modes {
            let provider_mode = RuntimeProviderMode::try_from(&mode.id).map_err(|reason| {
                format!("plugin {plugin} cannot be served by this Pumas: {reason}")
            })?;
            provider_modes.push(provider_mode);
            if manifest.access.managed {
                managed_launch_strategies.push(ProviderManagedLaunchStrategy {
                    provider_mode,
                    target: ProviderManagedLaunchTarget::BinaryProcess(launch_target(
                        provider_mode,
                    )?),
                });
            }
        }
        for (mode, provider_mode) in manifest.worker.modes.iter().zip(&provider_modes) {
            let tier1_mode =
                launch_target(*provider_mode)? == ProviderBinaryLaunchTarget::OpenAiServer;
            if tier1_mode != (serving_adapter_kind == ProviderServingAdapterKind::OpenAiCompatible)
            {
                return Err(format!(
                    "plugin {plugin} mode {} and its adapter tier disagree: only an \
                     openai_compatible adapter runs a Tier 1 server mode",
                    mode.id
                ));
            }
        }
        let serving_placement_policy = placement_policy(manifest)?;
        for (mode, provider_mode) in manifest.worker.modes.iter().zip(&provider_modes) {
            let declared = manifest.request_controls(&mode.id);
            let enforced = serving_placement_policy.request_controls(*provider_mode);
            if declared != enforced {
                return Err(format!(
                    "plugin {plugin} declares request controls {declared:?} for mode {}, but \
                     its placement code enforces {enforced:?}",
                    mode.id
                ));
            }
        }
        let mut launch_kinds = Vec::new();
        if manifest.access.managed {
            launch_kinds.push(ProviderLaunchKind::BinaryProcess);
        }
        if manifest.access.external.supported {
            launch_kinds.push(ProviderLaunchKind::ExternalOnly);
        }
        let messages = manifest.messages();
        let openai_server = match serving_adapter_kind {
            ProviderServingAdapterKind::OpenAiCompatible => manifest.openai_server_spec(),
            _ => None,
        };
        // The manifest's own options, then one per kind of parser a Tier 1
        // server declares, so a preset can choose the parser or none.
        let mut preset_options = manifest
            .placement
            .preset_options
            .iter()
            .map(|option| {
                option.resolve().map_err(|reason| {
                    format!("plugin {plugin} cannot be served by this Pumas: {reason}")
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(spec) = &openai_server {
            preset_options.extend(spec.launch.parser_preset_options(&manifest.display_name));
        }
        Ok(Self {
            provider,
            display_name: manifest.display_name.clone(),
            provider_modes,
            device_modes: manifest.placement.device_modes.clone(),
            local_artifact_formats: manifest.models.formats.clone(),
            serving_tasks: manifest.adapter.tasks.clone(),
            openai_endpoints: manifest.gateway_endpoints(),
            launch_kinds,
            managed_launch_strategies,
            managed_runtime_app_id: manifest.id.clone(),
            managed_runtime_uninitialized_message: messages.uninitialized,
            managed_runtime_no_active_version_message: messages.no_active_version,
            managed_runtime_path_segment: manifest.storage().runtime_dir_segment,
            managed_runtime_base_port: manifest.worker.base_port.unwrap_or(0),
            provider_model_id_policy: manifest.adapter.model_id_policy,
            gateway_alias_policy: manifest.adapter.gateway_alias_policy,
            serving_adapter_kind,
            serving_placement_policy,
            unload_behavior: unload_behavior(manifest, serving_adapter_kind)?,
            supports_managed_profiles: manifest.access.managed,
            supports_external_profiles: manifest.access.external.supported,
            supports_model_catalog: manifest.access.model_catalog,
            supports_dedicated_model_processes: manifest
                .worker
                .modes
                .iter()
                .any(|mode| mode.process_per_model),
            supports_launch_on_serve: manifest
                .worker
                .modes
                .iter()
                .any(|mode| mode.launch_on_serve),
            supports_default_profile_fallback: manifest.access.default_profile_fallback,
            keeps_prepared_files: keeps_prepared_files(manifest, serving_adapter_kind)?,
            preset_options,
            openai_server,
        })
    }
}

/// What projecting a registry's inference backends produced.
#[derive(Debug, Clone)]
pub struct ProviderProjection {
    pub providers: ProviderRegistry,
    /// Plugins left out, with why: `(plugin id, reason)`.
    pub unavailable: Vec<(String, String)>,
}

impl ProviderProjection {
    /// Projects every inference backend in `registry`, in registry order.
    pub fn from_registry(registry: &PluginRegistry) -> Self {
        let mut behaviors = Vec::new();
        let mut unavailable = Vec::new();
        for plugin in registry.plugins() {
            let Some(manifest) = plugin.as_inference_backend() else {
                continue;
            };
            match ProviderBehavior::from_manifest(manifest) {
                Ok(behavior) => behaviors.push(behavior),
                Err(reason) => {
                    tracing::warn!(plugin = %manifest.id, %reason, "Plugin disabled");
                    unavailable.push((manifest.id.clone(), reason));
                }
            }
        }
        Self {
            providers: ProviderRegistry::from_behaviors(behaviors).with_remote_provider_ids(
                registry
                    .remote_providers()
                    .map(|provider| provider.id.clone()),
            ),
            unavailable,
        }
    }
}

/// The Tier 3 or Tier 2 serving code a plugin's adapter module id names.
fn legacy_adapter_kind(
    manifest: &InferenceBackendManifest,
) -> Result<ProviderServingAdapterKind, String> {
    let plugin = &manifest.id;
    let Some(custom) = &manifest.adapter.custom else {
        return match manifest.adapter.tier {
            // Tier 1: the generic adapter runs the server its launch declares.
            AdapterTier::OpenAiCompatible if manifest.openai_server_spec().is_some() => {
                Ok(ProviderServingAdapterKind::OpenAiCompatible)
            }
            AdapterTier::OpenAiCompatible => Err(format!(
                "plugin {plugin} uses the generic OpenAI-compatible adapter without a \
                 worker.launch and release.builds it can run"
            )),
            _ => Err(format!("plugin {plugin} names no adapter module")),
        };
    };
    Ok(match custom.id.as_str() {
        "llama-cpp" => ProviderServingAdapterKind::LlamaCppRuntime,
        "onnx-runtime" => ProviderServingAdapterKind::OnnxRuntime,
        "torch" => ProviderServingAdapterKind::TorchRuntime,
        "basalt" => ProviderServingAdapterKind::BasaltRuntime,
        "trellis-cpp" => ProviderServingAdapterKind::TrellisCppRuntime,
        "sd-cpp" => ProviderServingAdapterKind::SdCppRuntime,
        "strata" => ProviderServingAdapterKind::StrataRuntime,
        other => {
            return Err(format!(
                "plugin {plugin} names adapter module {other:?}, which this Pumas does not have"
            ))
        }
    })
}

/// The launch code a managed mode runs. Every mode with an enum value has
/// one, except the retired local Ollama's; a mode without an enum value was
/// refused before this.
fn launch_target(mode: RuntimeProviderMode) -> Result<ProviderBinaryLaunchTarget, String> {
    Ok(match mode {
        RuntimeProviderMode::TorchServe => ProviderBinaryLaunchTarget::TorchServe,
        RuntimeProviderMode::OllamaServe => {
            return Err(crate::local_ollama::REMOVED_REASON.to_string())
        }
        RuntimeProviderMode::LlamaCppRouter => ProviderBinaryLaunchTarget::LlamaCppRouter,
        RuntimeProviderMode::LlamaCppDedicated => ProviderBinaryLaunchTarget::LlamaCppDedicated,
        RuntimeProviderMode::OnnxServe => ProviderBinaryLaunchTarget::OnnxHost,
        RuntimeProviderMode::BasaltServe => ProviderBinaryLaunchTarget::BasaltServe,
        RuntimeProviderMode::TrellisServe => ProviderBinaryLaunchTarget::TrellisServe,
        RuntimeProviderMode::SdServe => ProviderBinaryLaunchTarget::SdServe,
        RuntimeProviderMode::StrataServe => ProviderBinaryLaunchTarget::StrataServe,
        // Every Tier 1 server shares one launch, from its manifest's spec.
        RuntimeProviderMode::VllmServe | RuntimeProviderMode::SglangServe => {
            ProviderBinaryLaunchTarget::OpenAiServer
        }
    })
}

fn placement_policy(
    manifest: &InferenceBackendManifest,
) -> Result<ProviderServingPlacementPolicy, String> {
    let plugin = &manifest.id;
    if manifest.has_adapter_part(AdapterPart::Placement) {
        let custom = manifest
            .adapter
            .custom
            .as_ref()
            .map(|custom| custom.id.as_str());
        return match custom {
            Some("llama-cpp") => Ok(ProviderServingPlacementPolicy::LlamaCppRuntime),
            Some("basalt") => Ok(ProviderServingPlacementPolicy::BasaltDedicated),
            _ => Err(format!(
                "plugin {plugin} declares a placement part that this Pumas does not have"
            )),
        };
    }
    let controls: Vec<_> = manifest.placement.controls.keys().copied().collect();
    let every_mode = manifest
        .placement
        .controls
        .values()
        .all(|control| control.modes.is_none());
    match controls.as_slice() {
        [] => Ok(ProviderServingPlacementPolicy::ProfileOnly),
        [crate::providers::ServingRequestControl::ContextSize] if every_mode => {
            Ok(ProviderServingPlacementPolicy::ContextOnly)
        }
        _ => Err(format!(
            "plugin {plugin} declares request controls {controls:?}, which need a placement part"
        )),
    }
}

/// Whether the plugin's adapter module keeps prepared copies of models
/// (its `prepared_files` part). Only a module with code that lists and
/// removes them may declare it.
fn keeps_prepared_files(
    manifest: &InferenceBackendManifest,
    adapter: ProviderServingAdapterKind,
) -> Result<bool, String> {
    if !manifest.has_adapter_part(AdapterPart::PreparedFiles) {
        return Ok(false);
    }
    match adapter {
        ProviderServingAdapterKind::StrataRuntime => Ok(true),
        _ => Err(format!(
            "plugin {} declares a prepared_files part that its adapter module does not have",
            manifest.id
        )),
    }
}

fn unload_behavior(
    manifest: &InferenceBackendManifest,
    adapter: ProviderServingAdapterKind,
) -> Result<ProviderUnloadBehavior, String> {
    Ok(match manifest.worker.unload {
        UnloadKind::StopProcess => ProviderUnloadBehavior::DedicatedProcess,
        UnloadKind::RouterUnload => ProviderUnloadBehavior::RouterPreset,
        UnloadKind::HttpRequest => {
            return Err(format!(
                "plugin {} declares an HTTP unload request, which no adapter of this Pumas sends",
                manifest.id
            ))
        }
        UnloadKind::ProtocolUnload => match adapter {
            ProviderServingAdapterKind::TorchRuntime => ProviderUnloadBehavior::TorchSlot,
            ProviderServingAdapterKind::OnnxRuntime => ProviderUnloadBehavior::SessionManager,
            _ => {
                return Err(format!(
                    "plugin {} declares a protocol unload, which its adapter does not speak",
                    manifest.id
                ))
            }
        },
    })
}
