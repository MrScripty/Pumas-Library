//! What a client may offer before running one library model.
//!
//! For every registered provider this answers whether it can run the model:
//! whether it loads the model's primary artifact and serves the model's task
//! (with the same refusal serving validation would return; see
//! `engine_match`), and for each device mode the provider offers, how much GPU and
//! system memory the model would add and whether that fits in the free memory
//! last observed. The estimate covers the weights, plus the KV cache of the
//! run being set up when its context is known (a set context length, with the
//! slots that reserve it; see `parallel_requests`). Runtime overhead is not
//! modelled, and a context the engine sizes itself is not counted.

use serde::Serialize;

use super::engine_match::{
    provider_model_refusal, ModelArtifacts, ModelServingTask, PrimaryFileFacts,
};
use super::parallel_requests::{
    kv_bytes, plan_slots, ParallelRequestsPlan, SlotMemoryFacts, SlotRequest, SlotRuntime,
};
use crate::models::{
    ModelServeError, RuntimeDeviceMode, RuntimeManagementMode, RuntimeProfileId, RuntimeProviderId,
    RuntimeProviderMode,
};
use crate::providers::{ExecutableArtifactFormat, ProviderBehavior, ProviderRegistry};

/// Facts about the model and the machine that the plan is computed from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOptionFacts {
    pub model_id: String,
    pub primary_artifact_format: Option<ExecutableArtifactFormat>,
    /// What the model's primary file shows beyond its format.
    pub primary_file: PrimaryFileFacts,
    /// The model's task, which a provider must serve to be runnable.
    pub model_task: ModelServingTask,
    /// Bytes of the model package, when the library recorded them.
    pub package_bytes: Option<u64>,
    /// Trained context from the model's own header, when it declares one.
    pub trained_context_tokens: Option<u64>,
    /// KV cache bytes one token of context adds (GGUF header, F16 cache).
    pub kv_bytes_per_token: Option<u64>,
    /// `kv_bytes_per_token` is an upper bound (a sliding-window model), so
    /// it is not reported as the context's memory.
    pub kv_overstated: bool,
    pub memory: FreeMemoryObservation,
    /// The run being set up, when the client names one.
    pub draft: RunOptionsDraft,
    /// The preset the draft names, when it exists.
    pub draft_profile: Option<RunOptionProfile>,
}

/// The run a client is setting up, so the plan answers for its choices.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunOptionsDraft {
    pub profile_id: Option<RuntimeProfileId>,
    pub device_mode: Option<RuntimeDeviceMode>,
    pub context_size: Option<u32>,
    pub parallel_requests: Option<u32>,
}

/// The facts of the draft's preset that its slots depend on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOptionProfile {
    pub provider: RuntimeProviderId,
    pub provider_mode: RuntimeProviderMode,
    pub management_mode: RuntimeManagementMode,
    pub device_mode: RuntimeDeviceMode,
    /// The preset's own parallel-requests setting.
    pub parallel_requests: Option<u32>,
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
    /// The KV cache bytes counted in `vram_bytes` and `ram_bytes`, when the
    /// draft's context is known; absent means context memory comes on top.
    pub context_bytes: Option<u64>,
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
    /// The slots the draft's run would get on this provider: present for the
    /// provider of the draft's preset when Pumas sets that runtime's slots.
    pub parallel_requests: Option<ParallelRequestsPlan>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ModelRunOptions {
    pub model_id: String,
    pub estimate: ModelMemoryEstimate,
    pub trained_context_tokens: Option<u64>,
    pub memory: FreeMemoryObservation,
    /// The model's task the providers were matched on; when its state is
    /// `unknown`, `runnable` reflects the artifact format only. Optional on
    /// the wire so a client also reads replies from backends that predate it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serving_task: Option<ModelServingTask>,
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
    let slot_memory = SlotMemoryFacts {
        weights_bytes: facts.package_bytes,
        kv_bytes_per_token: facts.kv_bytes_per_token,
        kv_overstated: facts.kv_overstated,
        memory: facts.memory,
    };
    let providers = registry
        .providers()
        .into_iter()
        .map(|behavior| {
            let refusal = provider_model_refusal(
                ModelArtifacts::Primary(facts.primary_artifact_format),
                &facts.model_task,
                &facts.primary_file,
                behavior,
            )
            .map(|refusal| {
                ModelServeError::non_critical(refusal.code, refusal.message)
                    .for_model(&facts.model_id)
                    .for_provider(behavior.provider)
            });
            let slots = draft_slots(facts, behavior);
            // The default slot count depends on the placement's memory, so
            // each placement is planned with its own device mode.
            let plan_for = |mode: RuntimeDeviceMode| {
                slots.map(|(runtime, request)| {
                    plan_slots(
                        runtime,
                        SlotRequest {
                            device_mode: mode,
                            ..request
                        },
                        &slot_memory,
                    )
                })
            };
            ProviderRunOption {
                provider: behavior.provider,
                runnable: refusal.is_none(),
                refusal,
                placements: behavior
                    .device_modes
                    .iter()
                    .map(|mode| {
                        let context_bytes = plan_for(*mode)
                            .and_then(|plan| plan.kv_cache_tokens)
                            .zip(facts.kv_bytes_per_token.filter(|_| !facts.kv_overstated))
                            .map(|(tokens, per_token)| kv_bytes(per_token, tokens, 1));
                        estimate_placement(*mode, facts.package_bytes, context_bytes, facts.memory)
                    })
                    .collect(),
                parallel_requests: slots.and_then(|(_, request)| plan_for(request.device_mode)),
            }
        })
        .collect();
    ModelRunOptions {
        model_id: facts.model_id.clone(),
        estimate,
        trained_context_tokens: facts.trained_context_tokens,
        memory: facts.memory,
        serving_task: Some(facts.model_task.clone()),
        providers,
    }
}

/// The slot runtime and request of the draft, for the provider of its preset.
fn draft_slots(
    facts: &RunOptionFacts,
    behavior: &ProviderBehavior,
) -> Option<(SlotRuntime, SlotRequest)> {
    let profile = facts
        .draft_profile
        .as_ref()
        .filter(|profile| profile.provider == behavior.provider)?;
    let runtime = SlotRuntime::of(
        behavior.serving_adapter_kind,
        profile.provider_mode,
        profile.management_mode,
    )?;
    Some((
        runtime,
        SlotRequest {
            requested: facts.draft.parallel_requests,
            preset: profile.parallel_requests,
            context: facts.draft.context_size,
            device_mode: facts.draft.device_mode.unwrap_or(profile.device_mode),
        },
    ))
}

fn estimate_placement(
    device_mode: RuntimeDeviceMode,
    weights: Option<u64>,
    context_bytes: Option<u64>,
    memory: FreeMemoryObservation,
) -> PlacementEstimate {
    let Some(weights) = weights else {
        return PlacementEstimate {
            device_mode,
            vram_bytes: None,
            ram_bytes: None,
            context_bytes: None,
            fit: PlacementFit::Unknown,
        };
    };
    // The KV cache sits with the weights it serves.
    let needed = weights.saturating_add(context_bytes.unwrap_or(0));
    let has_gpu = memory.vram_total_bytes.is_some_and(|total| total > 0);
    let (vram, ram) = match device_mode {
        // The runtime picks the device (an ONNX CPU build stays on the CPU),
        // so where the weights go is not known here.
        RuntimeDeviceMode::Auto => {
            return PlacementEstimate {
                device_mode,
                vram_bytes: None,
                ram_bytes: None,
                context_bytes: None,
                fit: PlacementFit::Unknown,
            };
        }
        RuntimeDeviceMode::Cpu => (0, needed),
        RuntimeDeviceMode::Gpu | RuntimeDeviceMode::SpecificDevice => (needed, 0),
        // The runtime offloads what fits and keeps the rest in system memory.
        RuntimeDeviceMode::Hybrid => {
            let on_gpu = if has_gpu {
                memory.vram_free_bytes.map_or(0, |free| free.min(needed))
            } else {
                0
            };
            (on_gpu, needed - on_gpu)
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
        context_bytes,
        fit,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ModelServeErrorCode;
    use crate::serving::ModelTaskState;

    const GIB: u64 = 1 << 30;

    fn facts(format: Option<ExecutableArtifactFormat>, bytes: Option<u64>) -> RunOptionFacts {
        RunOptionFacts {
            model_id: "llm/qwen".into(),
            primary_artifact_format: format,
            primary_file: Default::default(),
            model_task: ModelServingTask::resolve("llm", [Some("text-generation")]),
            package_bytes: bytes,
            trained_context_tokens: Some(32_768),
            kv_bytes_per_token: None,
            kv_overstated: false,
            memory: FreeMemoryObservation {
                ram_free_bytes: Some(40 * GIB),
                ram_total_bytes: Some(64 * GIB),
                vram_free_bytes: Some(20 * GIB),
                vram_total_bytes: Some(24 * GIB),
            },
            draft: RunOptionsDraft::default(),
            draft_profile: None,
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
        assert!(provider(&options, RuntimeProviderId::Strata).runnable);
        let onnx = provider(&options, RuntimeProviderId::OnnxRuntime);
        assert!(!onnx.runnable);
        let refusal = onnx.refusal.as_ref().unwrap();
        assert_eq!(refusal.code, ModelServeErrorCode::InvalidFormat);
        assert_eq!(refusal.model_id.as_deref(), Some("llm/qwen"));
        assert_eq!(options.trained_context_tokens, Some(32_768));
    }

    fn runnable(options: &ModelRunOptions) -> Vec<RuntimeProviderId> {
        options
            .providers
            .iter()
            .filter(|p| p.runnable)
            .map(|p| p.provider)
            .collect()
    }

    #[test]
    fn a_text_gguf_is_offered_only_by_engines_that_serve_its_task() {
        // #286: trellis.cpp, sd.cpp and Strata all load GGUF; only the
        // chat engines serve a text-generation model.
        let options = plan_model_run_options(
            &facts(Some(ExecutableArtifactFormat::Gguf), Some(5 * GIB)),
            &ProviderRegistry::builtin(),
        );
        assert_eq!(
            runnable(&options),
            [RuntimeProviderId::LlamaCpp, RuntimeProviderId::Strata]
        );
        for refused in [RuntimeProviderId::TrellisCpp, RuntimeProviderId::SdCpp] {
            let refusal = provider(&options, refused).refusal.as_ref().unwrap();
            assert_eq!(refusal.code, ModelServeErrorCode::UnsupportedTask);
        }
        assert_eq!(
            options.serving_task.as_ref().map(|task| task.state),
            Some(ModelTaskState::Known)
        );
    }

    #[test]
    fn a_3d_gguf_is_offered_only_by_the_3d_engine() {
        let mut facts = facts(Some(ExecutableArtifactFormat::Gguf), Some(5 * GIB));
        facts.model_task = ModelServingTask::resolve("diffusion", [Some("image-to-3d")]);
        let options = plan_model_run_options(&facts, &ProviderRegistry::builtin());
        assert_eq!(runnable(&options), [RuntimeProviderId::TrellisCpp]);
    }

    #[test]
    fn a_model_of_unknown_task_is_matched_on_format_and_says_so() {
        let mut facts = facts(Some(ExecutableArtifactFormat::Gguf), Some(5 * GIB));
        facts.model_task = ModelServingTask::resolve("unknown", [None]);
        let options = plan_model_run_options(&facts, &ProviderRegistry::builtin());
        let task = options
            .serving_task
            .clone()
            .expect("run options carry the task");
        assert_eq!(task.state, ModelTaskState::Unknown);
        assert!(task.reason.contains("artifact format only"));
        assert!(provider(&options, RuntimeProviderId::TrellisCpp).runnable);
        assert!(!provider(&options, RuntimeProviderId::OnnxRuntime).runnable);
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
    fn a_headless_reranker_is_refused_only_by_reranking_runtimes() {
        let mut facts = facts(Some(ExecutableArtifactFormat::Gguf), Some(GIB));
        facts.primary_file.reranker_without_ranking_head = true;
        let options = plan_model_run_options(&facts, &ProviderRegistry::builtin());
        assert!(!provider(&options, RuntimeProviderId::LlamaCpp).runnable);
        let strata = provider(&options, RuntimeProviderId::Strata);
        assert_eq!(strata.refusal.as_ref().map(|refusal| refusal.code), None);
    }

    /// llama.cpp offering every placement that splits by free memory.
    fn hybrid_registry() -> ProviderRegistry {
        let mut behavior = ProviderBehavior::llama_cpp();
        behavior.device_modes = vec![
            RuntimeDeviceMode::Auto,
            RuntimeDeviceMode::Cpu,
            RuntimeDeviceMode::Gpu,
            RuntimeDeviceMode::Hybrid,
        ];
        ProviderRegistry::from_behaviors([behavior])
    }

    #[test]
    fn placements_follow_the_provider_device_modes_and_split_by_free_memory() {
        let options = plan_model_run_options(
            &facts(Some(ExecutableArtifactFormat::Gguf), Some(30 * GIB)),
            &hybrid_registry(),
        );
        let llama_cpp = provider(&options, RuntimeProviderId::LlamaCpp);
        let modes: Vec<_> = llama_cpp.placements.iter().map(|p| p.device_mode).collect();
        assert_eq!(
            modes,
            hybrid_registry()
                .get(RuntimeProviderId::LlamaCpp)
                .unwrap()
                .device_modes
        );
        let gpu = placement(llama_cpp, RuntimeDeviceMode::Gpu);
        assert_eq!((gpu.vram_bytes, gpu.ram_bytes), (Some(30 * GIB), Some(0)));
        assert_eq!(gpu.fit, PlacementFit::ExceedsGpuMemory);
        let hybrid = placement(llama_cpp, RuntimeDeviceMode::Hybrid);
        assert_eq!(
            (hybrid.vram_bytes, hybrid.ram_bytes),
            (Some(20 * GIB), Some(10 * GIB))
        );
        assert_eq!(hybrid.fit, PlacementFit::Fits);
        let cpu = placement(llama_cpp, RuntimeDeviceMode::Cpu);
        assert_eq!((cpu.vram_bytes, cpu.ram_bytes), (Some(0), Some(30 * GIB)));
        assert_eq!(cpu.fit, PlacementFit::Fits);
        // The runtime chooses the device for Auto, so nothing is guessed.
        let auto = placement(llama_cpp, RuntimeDeviceMode::Auto);
        assert_eq!((auto.vram_bytes, auto.ram_bytes), (None, None));
        assert_eq!(auto.fit, PlacementFit::Unknown);
    }

    #[test]
    fn system_memory_overflow_and_missing_gpu_are_named() {
        let mut facts = facts(Some(ExecutableArtifactFormat::Gguf), Some(50 * GIB));
        facts.memory.vram_free_bytes = Some(0);
        facts.memory.vram_total_bytes = Some(0);
        let options = plan_model_run_options(&facts, &hybrid_registry());
        let llama_cpp = provider(&options, RuntimeProviderId::LlamaCpp);
        assert_eq!(
            placement(llama_cpp, RuntimeDeviceMode::Gpu).fit,
            PlacementFit::NoGpu
        );
        assert_eq!(
            placement(llama_cpp, RuntimeDeviceMode::Cpu).fit,
            PlacementFit::ExceedsSystemMemory
        );
        let hybrid = placement(llama_cpp, RuntimeDeviceMode::Hybrid);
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
            provider(&options, RuntimeProviderId::LlamaCpp),
            RuntimeDeviceMode::Cpu,
        );
        assert_eq!(cpu.fit, PlacementFit::Unknown);
    }

    fn dedicated_draft(context: Option<u32>, slots: Option<u32>) -> RunOptionFacts {
        let mut facts = facts(Some(ExecutableArtifactFormat::Gguf), Some(4 * GIB));
        // 128 KiB per token: 8192 tokens are 1 GiB of cache per slot.
        facts.kv_bytes_per_token = Some(128 * 1024);
        facts.draft = RunOptionsDraft {
            profile_id: Some(RuntimeProfileId::parse("llama-gpu").unwrap()),
            device_mode: Some(RuntimeDeviceMode::Gpu),
            context_size: context,
            parallel_requests: slots,
        };
        facts.draft_profile = Some(RunOptionProfile {
            provider: RuntimeProviderId::LlamaCpp,
            provider_mode: RuntimeProviderMode::LlamaCppDedicated,
            management_mode: RuntimeManagementMode::Managed,
            device_mode: RuntimeDeviceMode::Gpu,
            parallel_requests: None,
        });
        facts
    }

    #[test]
    fn the_fit_counts_every_slots_context_of_the_draft() {
        let options = plan_model_run_options(
            &dedicated_draft(Some(8192), Some(3)),
            &ProviderRegistry::builtin(),
        );
        let llama = provider(&options, RuntimeProviderId::LlamaCpp);
        let plan = llama.parallel_requests.as_ref().unwrap();
        assert_eq!((plan.slots, plan.context_per_request), (3, Some(8192)));
        let gpu = placement(llama, RuntimeDeviceMode::Gpu);
        assert_eq!(gpu.context_bytes, Some(3 * GIB));
        assert_eq!(gpu.vram_bytes, Some(7 * GIB));
        assert_eq!(gpu.fit, PlacementFit::Fits);
        // An upper-bound figure (a sliding-window model) is not reported as
        // the context's memory.
        let mut sliding = dedicated_draft(Some(8192), Some(3));
        sliding.kv_overstated = true;
        let options_sliding = plan_model_run_options(&sliding, &ProviderRegistry::builtin());
        let llama_sliding = provider(&options_sliding, RuntimeProviderId::LlamaCpp);
        assert_eq!(
            placement(llama_sliding, RuntimeDeviceMode::Gpu).context_bytes,
            None
        );
        // Only the draft's provider gets a plan.
        assert!(provider(&options, RuntimeProviderId::Strata)
            .parallel_requests
            .is_none());

        // Twenty slots of 8192 tokens outgrow the 20 GiB of free GPU memory.
        let options = plan_model_run_options(
            &dedicated_draft(Some(8192), Some(20)),
            &ProviderRegistry::builtin(),
        );
        let llama = provider(&options, RuntimeProviderId::LlamaCpp);
        assert_eq!(
            placement(llama, RuntimeDeviceMode::Gpu).fit,
            PlacementFit::ExceedsGpuMemory
        );
    }

    #[test]
    fn an_engine_sized_context_is_shared_and_not_counted() {
        let options =
            plan_model_run_options(&dedicated_draft(None, None), &ProviderRegistry::builtin());
        let llama = provider(&options, RuntimeProviderId::LlamaCpp);
        let plan = llama.parallel_requests.as_ref().unwrap();
        assert_eq!(
            plan.slots,
            crate::serving::parallel_requests::AGENT_CLIENT_SLOTS
        );
        assert_eq!(plan.context_per_request, None);
        assert_eq!(placement(llama, RuntimeDeviceMode::Gpu).context_bytes, None);
    }
}
