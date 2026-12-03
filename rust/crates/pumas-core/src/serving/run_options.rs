//! What a client may offer before running one library model.
//!
//! For every registered provider this answers whether it can execute the
//! model's primary artifact (with the same refusal serving validation would
//! return), and for each device mode the provider offers, how much GPU and
//! system memory the model's weights would add and whether that fits in the
//! free memory last observed. The estimate covers the weights only: context
//! (KV cache) and runtime overhead are not modelled, and the basis says so.

use serde::Serialize;

use super::provider_artifact_refusal;
use crate::models::{ModelServeError, RuntimeDeviceMode, RuntimeProviderId};
use crate::providers::{ExecutableArtifactFormat, ProviderRegistry};

/// Facts about the model and the machine that the plan is computed from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOptionFacts {
    pub model_id: String,
    pub primary_artifact_format: Option<ExecutableArtifactFormat>,
    pub reranker_without_ranking_head: bool,
    /// The models that use this package as an adapter; an adapter is offered
    /// by no provider.
    pub adapter_of: Vec<String>,
    /// Bytes of the model package, when the library recorded them.
    pub package_bytes: Option<u64>,
    /// Trained context from the model's own header, when it declares one.
    pub trained_context_tokens: Option<u64>,
    pub memory: FreeMemoryObservation,
}

/// Free and total memory from one resource sample. `None` when the sample did
/// not report that memory (no GPU telemetry, or sampling failed).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct FreeMemoryObservation {
    pub ram_free_bytes: Option<u64>,
    pub ram_total_bytes: Option<u64>,
    pub vram_free_bytes: Option<u64>,
    pub vram_total_bytes: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum MemoryEstimateBasis {
    /// The model package's size on disk; context and runtime overhead excluded.
    PackageSizeWithoutContext,
    /// The library has no size for this model, so nothing is estimated.
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ModelMemoryEstimate {
    pub bytes: Option<u64>,
    pub basis: MemoryEstimateBasis,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PlacementFit {
    Fits,
    /// The GPU share exceeds the free GPU memory.
    ExceedsGpuMemory,
    /// The system share exceeds the free system memory.
    ExceedsSystemMemory,
    /// The placement needs a GPU and the sample reported none.
    NoGpu,
    /// The estimate or the memory sample is unavailable.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct PlacementEstimate {
    pub device_mode: RuntimeDeviceMode,
    pub vram_bytes: Option<u64>,
    pub ram_bytes: Option<u64>,
    pub fit: PlacementFit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ProviderRunOption {
    pub provider: RuntimeProviderId,
    pub runnable: bool,
    /// Why the provider cannot run this model; absent when `runnable`.
    pub refusal: Option<ModelServeError>,
    /// One estimate per device mode the provider offers, in registry order.
    pub placements: Vec<PlacementEstimate>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ModelRunOptions {
    pub model_id: String,
    pub estimate: ModelMemoryEstimate,
    pub trained_context_tokens: Option<u64>,
    pub memory: FreeMemoryObservation,
    /// One entry per registered provider, in registry order.
    pub providers: Vec<ProviderRunOption>,
}

pub fn plan_model_run_options(
    facts: &RunOptionFacts,
    registry: &ProviderRegistry,
) -> ModelRunOptions {
    let estimate = ModelMemoryEstimate {
        bytes: facts.package_bytes,
        basis: if facts.package_bytes.is_some() {
            MemoryEstimateBasis::PackageSizeWithoutContext
        } else {
            MemoryEstimateBasis::Unavailable
        },
    };
    let providers = registry
        .providers()
        .into_iter()
        .map(|behavior| {
            let refusal = super::adapter_refusal(&facts.model_id, &facts.adapter_of)
                .map(|error| error.for_provider(behavior.provider))
                .or_else(|| {
                    provider_artifact_refusal(
                        facts.primary_artifact_format,
                        facts.reranker_without_ranking_head,
                        behavior,
                    )
                    .map(|refusal| {
                        ModelServeError::non_critical(refusal.code, refusal.message)
                            .for_model(&facts.model_id)
                            .for_provider(behavior.provider)
                    })
                });
            ProviderRunOption {
                provider: behavior.provider,
                runnable: refusal.is_none(),
                refusal,
                placements: behavior
                    .device_modes
                    .iter()
                    .map(|mode| estimate_placement(*mode, facts.package_bytes, facts.memory))
                    .collect(),
            }
        })
        .collect();
    ModelRunOptions {
        model_id: facts.model_id.clone(),
        estimate,
        trained_context_tokens: facts.trained_context_tokens,
        memory: facts.memory,
        providers,
    }
}

fn estimate_placement(
    device_mode: RuntimeDeviceMode,
    weights: Option<u64>,
    memory: FreeMemoryObservation,
) -> PlacementEstimate {
    let Some(weights) = weights else {
        return PlacementEstimate {
            device_mode,
            vram_bytes: None,
            ram_bytes: None,
            fit: PlacementFit::Unknown,
        };
    };
    let has_gpu = memory.vram_total_bytes.is_some_and(|total| total > 0);
    let (vram, ram) = match device_mode {
        // The runtime picks the device (an ONNX CPU build stays on the CPU),
        // so where the weights go is not known here.
        RuntimeDeviceMode::Auto => {
            return PlacementEstimate {
                device_mode,
                vram_bytes: None,
                ram_bytes: None,
                fit: PlacementFit::Unknown,
            };
        }
        RuntimeDeviceMode::Cpu => (0, weights),
        RuntimeDeviceMode::Gpu | RuntimeDeviceMode::SpecificDevice => (weights, 0),
        // The runtime offloads what fits and keeps the rest in system memory.
        RuntimeDeviceMode::Hybrid => {
            let on_gpu = if has_gpu {
                memory.vram_free_bytes.map_or(0, |free| free.min(weights))
            } else {
                0
            };
            (on_gpu, weights - on_gpu)
        }
    };
    let needs_gpu = matches!(
        device_mode,
        RuntimeDeviceMode::Gpu | RuntimeDeviceMode::SpecificDevice
    );
    let fit = if needs_gpu && memory.vram_total_bytes == Some(0) {
        PlacementFit::NoGpu
    } else {
        match (memory.vram_free_bytes, memory.ram_free_bytes) {
            (_, None) if ram > 0 => PlacementFit::Unknown,
            (None, _) if vram > 0 => PlacementFit::Unknown,
            (Some(free), _) if vram > free => PlacementFit::ExceedsGpuMemory,
            (_, Some(free)) if ram > free => PlacementFit::ExceedsSystemMemory,
            _ => PlacementFit::Fits,
        }
    };
    PlacementEstimate {
        device_mode,
        vram_bytes: Some(vram),
        ram_bytes: Some(ram),
        fit,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ModelServeErrorCode;

    const GIB: u64 = 1 << 30;

    fn facts(format: Option<ExecutableArtifactFormat>, bytes: Option<u64>) -> RunOptionFacts {
        RunOptionFacts {
            model_id: "llm/qwen".into(),
            primary_artifact_format: format,
            reranker_without_ranking_head: false,
            adapter_of: Vec::new(),
            package_bytes: bytes,
            trained_context_tokens: Some(32_768),
            memory: FreeMemoryObservation {
                ram_free_bytes: Some(40 * GIB),
                ram_total_bytes: Some(64 * GIB),
                vram_free_bytes: Some(20 * GIB),
                vram_total_bytes: Some(24 * GIB),
            },
        }
    }

    fn provider(options: &ModelRunOptions, id: RuntimeProviderId) -> &ProviderRunOption {
        options.providers.iter().find(|p| p.provider == id).unwrap()
    }

    fn placement(option: &ProviderRunOption, mode: RuntimeDeviceMode) -> &PlacementEstimate {
        option
            .placements
            .iter()
            .find(|p| p.device_mode == mode)
            .unwrap()
    }

    #[test]
    fn gguf_runs_on_gguf_providers_and_others_refuse_with_the_serving_reason() {
        let registry = ProviderRegistry::builtin();
        let options = plan_model_run_options(
            &facts(Some(ExecutableArtifactFormat::Gguf), Some(5 * GIB)),
            &registry,
        );
        assert_eq!(options.providers.len(), registry.providers().len());
        assert!(provider(&options, RuntimeProviderId::LlamaCpp).runnable);
        assert!(provider(&options, RuntimeProviderId::Ollama).runnable);
        let onnx = provider(&options, RuntimeProviderId::OnnxRuntime);
        assert!(!onnx.runnable);
        let refusal = onnx.refusal.as_ref().unwrap();
        assert_eq!(refusal.code, ModelServeErrorCode::InvalidFormat);
        assert_eq!(refusal.model_id.as_deref(), Some("llm/qwen"));
        assert_eq!(options.trained_context_tokens, Some(32_768));
    }

    #[test]
    fn a_model_without_an_executable_artifact_is_refused_everywhere() {
        let options = plan_model_run_options(&facts(None, Some(GIB)), &ProviderRegistry::builtin());
        assert!(options.providers.iter().all(|p| {
            !p.runnable
                && p.refusal.as_ref().map(|r| r.code)
                    == Some(ModelServeErrorCode::ModelNotExecutable)
        }));
    }

    #[test]
    fn an_adapter_package_is_offered_by_no_provider() {
        let mut facts = facts(Some(ExecutableArtifactFormat::Safetensors), Some(GIB));
        facts.adapter_of = vec!["llm/qwen/looped-base".into()];
        let options = plan_model_run_options(&facts, &ProviderRegistry::builtin());
        assert!(options.providers.iter().all(|p| {
            !p.runnable
                && p.refusal.as_ref().is_some_and(|r| {
                    r.code == ModelServeErrorCode::ModelNotExecutable
                        && r.message.contains("llm/qwen/looped-base")
                })
        }));
    }

    #[test]
    fn a_headless_reranker_is_refused_only_by_reranking_runtimes() {
        let mut facts = facts(Some(ExecutableArtifactFormat::Gguf), Some(GIB));
        facts.reranker_without_ranking_head = true;
        let options = plan_model_run_options(&facts, &ProviderRegistry::builtin());
        assert!(!provider(&options, RuntimeProviderId::LlamaCpp).runnable);
        assert!(provider(&options, RuntimeProviderId::Ollama).runnable);
    }

    #[test]
    fn placements_follow_the_provider_device_modes_and_split_by_free_memory() {
        let options = plan_model_run_options(
            &facts(Some(ExecutableArtifactFormat::Gguf), Some(30 * GIB)),
            &ProviderRegistry::builtin(),
        );
        let ollama = provider(&options, RuntimeProviderId::Ollama);
        let modes: Vec<_> = ollama.placements.iter().map(|p| p.device_mode).collect();
        assert_eq!(
            modes,
            ProviderRegistry::builtin()
                .get(RuntimeProviderId::Ollama)
                .unwrap()
                .device_modes
        );
        let gpu = placement(ollama, RuntimeDeviceMode::Gpu);
        assert_eq!((gpu.vram_bytes, gpu.ram_bytes), (Some(30 * GIB), Some(0)));
        assert_eq!(gpu.fit, PlacementFit::ExceedsGpuMemory);
        let hybrid = placement(ollama, RuntimeDeviceMode::Hybrid);
        assert_eq!(
            (hybrid.vram_bytes, hybrid.ram_bytes),
            (Some(20 * GIB), Some(10 * GIB))
        );
        assert_eq!(hybrid.fit, PlacementFit::Fits);
        let cpu = placement(ollama, RuntimeDeviceMode::Cpu);
        assert_eq!((cpu.vram_bytes, cpu.ram_bytes), (Some(0), Some(30 * GIB)));
        assert_eq!(cpu.fit, PlacementFit::Fits);
        // The runtime chooses the device for Auto, so nothing is guessed.
        let auto = placement(ollama, RuntimeDeviceMode::Auto);
        assert_eq!((auto.vram_bytes, auto.ram_bytes), (None, None));
        assert_eq!(auto.fit, PlacementFit::Unknown);
    }

    #[test]
    fn system_memory_overflow_and_missing_gpu_are_named() {
        let mut facts = facts(Some(ExecutableArtifactFormat::Gguf), Some(50 * GIB));
        facts.memory.vram_free_bytes = Some(0);
        facts.memory.vram_total_bytes = Some(0);
        let options = plan_model_run_options(&facts, &ProviderRegistry::builtin());
        let ollama = provider(&options, RuntimeProviderId::Ollama);
        assert_eq!(
            placement(ollama, RuntimeDeviceMode::Gpu).fit,
            PlacementFit::NoGpu
        );
        assert_eq!(
            placement(ollama, RuntimeDeviceMode::Cpu).fit,
            PlacementFit::ExceedsSystemMemory
        );
        let hybrid = placement(ollama, RuntimeDeviceMode::Hybrid);
        assert_eq!(hybrid.vram_bytes, Some(0));
        assert_eq!(hybrid.fit, PlacementFit::ExceedsSystemMemory);
    }

    #[test]
    fn unknown_size_or_sample_gives_unknown_fit_not_a_guess() {
        let options = plan_model_run_options(
            &facts(Some(ExecutableArtifactFormat::Gguf), None),
            &ProviderRegistry::builtin(),
        );
        assert_eq!(options.estimate.basis, MemoryEstimateBasis::Unavailable);
        assert!(options
            .providers
            .iter()
            .flat_map(|p| &p.placements)
            .all(|p| p.fit == PlacementFit::Unknown && p.vram_bytes.is_none()));

        let mut unsampled = facts(Some(ExecutableArtifactFormat::Gguf), Some(GIB));
        unsampled.memory.ram_free_bytes = None;
        let options = plan_model_run_options(&unsampled, &ProviderRegistry::builtin());
        let cpu = placement(
            provider(&options, RuntimeProviderId::Ollama),
            RuntimeDeviceMode::Cpu,
        );
        assert_eq!(cpu.fit, PlacementFit::Unknown);
    }
}
