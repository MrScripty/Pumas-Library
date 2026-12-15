use super::*;

const GIB: u64 = 1 << 30;

fn memory(ram_free: u64, vram_free: u64) -> SlotMemoryFacts {
    SlotMemoryFacts {
        weights_bytes: Some(4 * GIB),
        // 128 KiB per token, about an 8B model's F16 cache.
        kv_bytes_per_token: Some(128 * 1024),
        kv_overstated: false,
        memory: FreeMemoryObservation {
            ram_free_bytes: Some(ram_free),
            ram_total_bytes: Some(64 * GIB),
            vram_free_bytes: Some(vram_free),
            vram_total_bytes: Some(24 * GIB),
        },
    }
}

fn request(context: Option<u32>, mode: RuntimeDeviceMode) -> SlotRequest {
    SlotRequest {
        requested: None,
        preset: None,
        context,
        device_mode: mode,
        inherited: None,
    }
}

#[test]
fn only_managed_runtimes_with_slots_are_planned() {
    use ProviderServingAdapterKind as A;
    use RuntimeManagementMode::{External, Managed};
    use RuntimeProviderMode as M;
    assert_eq!(
        SlotRuntime::of(A::LlamaCppRuntime, M::LlamaCppDedicated, Managed),
        Some(SlotRuntime::LlamaCppDedicated)
    );
    assert_eq!(
        SlotRuntime::of(A::LlamaCppRuntime, M::LlamaCppRouter, Managed),
        Some(SlotRuntime::LlamaCppRouter)
    );
    assert_eq!(
        SlotRuntime::of(A::OllamaProviderApi, M::OllamaServe, Managed),
        Some(SlotRuntime::Ollama)
    );
    assert_eq!(
        SlotRuntime::of(A::BasaltRuntime, M::BasaltServe, Managed),
        Some(SlotRuntime::Basalt)
    );
    // Pumas cannot set an external runtime's slots, and these serve one at a time.
    assert_eq!(
        SlotRuntime::of(A::OllamaProviderApi, M::OllamaServe, External),
        None
    );
    assert_eq!(
        SlotRuntime::of(A::TorchRuntime, M::TorchServe, Managed),
        None
    );
    assert_eq!(SlotRuntime::of(A::OnnxRuntime, M::OnnxServe, Managed), None);
}

#[test]
fn a_set_context_is_each_requests_own_and_the_cache_holds_it_per_slot() {
    let plan = plan_slots(
        SlotRuntime::LlamaCppDedicated,
        SlotRequest {
            requested: Some(3),
            ..request(Some(8192), RuntimeDeviceMode::Gpu)
        },
        &memory(40 * GIB, 20 * GIB),
    );
    assert_eq!(plan.slots, 3);
    assert_eq!(plan.source, ParallelRequestsSource::Request);
    assert_eq!(plan.context_sharing, ContextSharing::PerRequest);
    assert_eq!(plan.context_per_request, Some(8192));
    assert_eq!(plan.kv_cache_tokens, Some(3 * 8192));
    assert_eq!(plan.scope, ParallelRequestsScope::PerRun);
}

#[test]
fn without_a_context_llama_cpp_slots_share_the_engines_cache() {
    let plan = plan_slots(
        SlotRuntime::LlamaCppDedicated,
        request(None, RuntimeDeviceMode::Gpu),
        &memory(40 * GIB, 20 * GIB),
    );
    assert_eq!(plan.slots, AGENT_CLIENT_SLOTS);
    assert_eq!(plan.source, ParallelRequestsSource::PumasDefault);
    assert_eq!(plan.context_sharing, ContextSharing::Shared);
    assert_eq!(plan.kv_cache_tokens, None);
    assert!(plan.description.contains("fails all of them"));
}

#[test]
fn the_default_is_the_most_slots_whose_contexts_fit_beside_the_weights() {
    // 4 GiB of weights; 32768 tokens at 128 KiB is 4 GiB of cache per slot.
    // 13 GiB of GPU memory holds the weights and two slots, not three.
    let plan = plan_slots(
        SlotRuntime::LlamaCppDedicated,
        request(Some(32_768), RuntimeDeviceMode::Gpu),
        &memory(40 * GIB, 13 * GIB),
    );
    assert_eq!(plan.default_slots, 2);
    assert_eq!(plan.slots, 2);
    assert_eq!(plan.kv_cache_tokens, Some(2 * 32_768));
    assert!(plan.description.contains("Pumas chose 2"));

    // The same run on the CPU checks system memory instead.
    let cpu = plan_slots(
        SlotRuntime::LlamaCppDedicated,
        request(Some(32_768), RuntimeDeviceMode::Cpu),
        &memory(40 * GIB, 13 * GIB),
    );
    assert_eq!(cpu.default_slots, AGENT_CLIENT_SLOTS);

    // A model that does not fit the GPU with one request is already split
    // with system memory, so its slots are checked against both.
    let split = plan_slots(
        SlotRuntime::LlamaCppDedicated,
        request(Some(32_768), RuntimeDeviceMode::Gpu),
        &memory(40 * GIB, 6 * GIB),
    );
    assert_eq!(split.default_slots, AGENT_CLIENT_SLOTS);

    // When even one slot does not fit anywhere, one slot, and it says so.
    let none = plan_slots(
        SlotRuntime::LlamaCppDedicated,
        request(Some(32_768), RuntimeDeviceMode::Gpu),
        &memory(3 * GIB, 2 * GIB),
    );
    assert_eq!(none.default_slots, 1);
    assert!(
        none.description.contains("not even one"),
        "{}",
        none.description
    );
}

#[test]
fn without_memory_facts_the_default_is_not_guessed_down() {
    let mut facts = memory(40 * GIB, 13 * GIB);
    facts.kv_bytes_per_token = None;
    let plan = plan_slots(
        SlotRuntime::LlamaCppDedicated,
        request(Some(32_768), RuntimeDeviceMode::Gpu),
        &facts,
    );
    assert_eq!(plan.default_slots, AGENT_CLIENT_SLOTS);
    let mut unsampled = memory(40 * GIB, 13 * GIB);
    unsampled.memory.vram_free_bytes = None;
    let plan = plan_slots(
        SlotRuntime::LlamaCppDedicated,
        request(Some(32_768), RuntimeDeviceMode::Gpu),
        &unsampled,
    );
    assert_eq!(plan.default_slots, AGENT_CLIENT_SLOTS);
}

#[test]
fn preset_runtimes_take_the_preset_and_ignore_a_run_request() {
    for runtime in [
        SlotRuntime::LlamaCppRouter,
        SlotRuntime::Ollama,
        SlotRuntime::Basalt,
    ] {
        let plan = plan_slots(
            runtime,
            SlotRequest {
                requested: Some(7),
                preset: Some(2),
                context: Some(4096),
                device_mode: RuntimeDeviceMode::Auto,
                inherited: Some(6),
            },
            &memory(40 * GIB, 20 * GIB),
        );
        assert_eq!(plan.scope, ParallelRequestsScope::Preset);
        assert_eq!(
            (plan.slots, plan.source),
            (2, ParallelRequestsSource::Preset)
        );
        assert!(runtime.per_run_refusal().is_some());
    }
    assert!(SlotRuntime::LlamaCppDedicated.per_run_refusal().is_none());
}

#[test]
fn preset_defaults_follow_each_runtimes_evidence() {
    let facts = memory(40 * GIB, 20 * GIB);
    let auto = request(Some(4096), RuntimeDeviceMode::Auto);
    let router = plan_slots(SlotRuntime::LlamaCppRouter, auto, &facts);
    assert_eq!(router.slots, AGENT_CLIENT_SLOTS);
    assert_eq!(router.context_sharing, ContextSharing::Shared);
    assert_eq!(router.kv_cache_tokens, Some(4096));
    assert_eq!(router.context_per_request, None);

    let ollama = plan_slots(SlotRuntime::Ollama, auto, &facts);
    assert_eq!(ollama.slots, 1);
    assert_eq!(ollama.context_sharing, ContextSharing::PerRequest);
    // Ollama sizes its own context, so no token count is claimed.
    assert_eq!(ollama.context_per_request, None);
    assert!(ollama.description.contains("Ollama's own default of 1"));
    // Pumas' own OLLAMA_NUM_PARALLEL is what its Ollama launches with, so
    // the plan and the preset offer say so too.
    let inherited = plan_slots(
        SlotRuntime::Ollama,
        SlotRequest {
            inherited: Some(6),
            ..auto
        },
        &facts,
    );
    assert_eq!(
        (inherited.slots, inherited.source),
        (6, ParallelRequestsSource::PumasDefault)
    );
    assert!(inherited.description.contains("OLLAMA_NUM_PARALLEL of 6"));
    let offer = preset_parallel_requests(
        ProviderServingAdapterKind::OllamaProviderApi,
        RuntimeProviderMode::OllamaServe,
        Some(6),
    )
    .unwrap();
    assert_eq!(offer.default_slots, Some(6));
    // A preset count still wins.
    let preset = plan_slots(
        SlotRuntime::Ollama,
        SlotRequest {
            inherited: Some(6),
            preset: Some(2),
            ..auto
        },
        &facts,
    );
    assert_eq!(preset.slots, 2);

    let basalt = plan_slots(SlotRuntime::Basalt, auto, &facts);
    assert_eq!(basalt.slots, 1);
    assert_eq!(basalt.maximum, Some(BASALT_MAX_SLOTS));
    // Basalt's slots keep the whole context whether or not the run sets one.
    let unset = plan_slots(
        SlotRuntime::Basalt,
        SlotRequest {
            preset: Some(3),
            ..request(None, RuntimeDeviceMode::Auto)
        },
        &facts,
    );
    assert_eq!(unset.context_sharing, ContextSharing::PerRequest);
}

#[test]
fn preset_settings_are_refused_with_reasons() {
    assert!(preset_refusal(Some(SlotRuntime::Ollama), 0).is_some());
    assert!(preset_refusal(Some(SlotRuntime::Ollama), 16).is_none());
    let basalt = preset_refusal(Some(SlotRuntime::Basalt), BASALT_MAX_SLOTS + 1).unwrap();
    assert!(basalt.contains("at most 8"), "{basalt}");
    assert!(preset_refusal(Some(SlotRuntime::Basalt), BASALT_MAX_SLOTS).is_none());
    assert!(preset_refusal(None, 2).is_some());
    let llama = preset_refusal(Some(SlotRuntime::LlamaCppRouter), LLAMA_CPP_MAX_SLOTS + 1).unwrap();
    assert!(llama.contains("at most 256"), "{llama}");
    assert!(preset_refusal(Some(SlotRuntime::LlamaCppRouter), LLAMA_CPP_MAX_SLOTS).is_none());
    // A cache past llama.cpp's int context is refused before launch.
    let huge = slot_count_refusal(SlotRuntime::LlamaCppDedicated, 256, Some(16_777_216)).unwrap();
    assert!(huge.contains("largest context"), "{huge}");
    assert!(slot_count_refusal(SlotRuntime::LlamaCppDedicated, 4, Some(1_048_576)).is_none());
}

#[test]
fn launch_arguments_carry_the_slots_and_their_cache() {
    assert_eq!(
        llama_cpp_slot_args(4, Some(8192)),
        ["--parallel", "4", "--ctx-size", "32768", "--no-kv-unified"]
    );
    assert_eq!(
        llama_cpp_slot_args(4, None),
        ["--parallel", "4", "--kv-unified"]
    );
    assert_eq!(basalt_slot_args(1), ["--parallel", "1"]);
    assert_eq!(
        basalt_slot_args(3),
        ["--parallel", "3", "--slot-full-context"]
    );
}

#[test]
fn slots_that_outgrow_free_memory_are_refused_with_what_fits() {
    // 4 GiB of weights, 1 GiB of cache per 8192-token slot, 6 GiB free on
    // the GPU and none in system memory: two slots fit, four do not.
    let facts = memory(0, 6 * GIB);
    let reason = slot_memory_refusal(4, 8192, RuntimeDeviceMode::Gpu, &facts).unwrap();
    assert!(
        reason.contains("4 parallel requests of 8192 tokens"),
        "{reason}"
    );
    assert!(reason.contains("choose 2 or fewer"), "{reason}");
    assert!(slot_memory_refusal(2, 8192, RuntimeDeviceMode::Gpu, &facts).is_none());
    // One slot is never refused here, nor a run that does not fit with one.
    assert!(slot_memory_refusal(1, 8192, RuntimeDeviceMode::Gpu, &facts).is_none());
    assert!(slot_memory_refusal(4, 8192, RuntimeDeviceMode::Gpu, &memory(0, 4 * GIB)).is_none());
    // Unknown facts are not refused on a guess.
    let mut unknown = facts;
    unknown.kv_bytes_per_token = None;
    assert!(slot_memory_refusal(4, 8192, RuntimeDeviceMode::Gpu, &unknown).is_none());
    // Nor on an upper bound (a sliding-window model)...
    let mut overstated = facts;
    overstated.kv_overstated = true;
    assert!(slot_memory_refusal(4, 8192, RuntimeDeviceMode::Gpu, &overstated).is_none());
    // ...though the bound still lowers the default, which is safe.
    let plan = plan_slots(
        SlotRuntime::LlamaCppDedicated,
        request(Some(8192), RuntimeDeviceMode::Gpu),
        &overstated,
    );
    assert_eq!(plan.default_slots, 2);
    assert!(
        plan.description.contains("more may fit"),
        "{}",
        plan.description
    );
    // The bound never decides a model is split and raises the count: one
    // overstated context over the GPU keeps the GPU budget, though system
    // memory would hold four.
    let mut over_gpu = memory(40 * GIB, 6 * GIB);
    over_gpu.kv_overstated = true;
    let plan = plan_slots(
        SlotRuntime::LlamaCppDedicated,
        request(Some(32_768), RuntimeDeviceMode::Gpu),
        &over_gpu,
    );
    assert_eq!(plan.default_slots, 1);
    assert!(
        plan.description.contains("more may fit"),
        "{}",
        plan.description
    );
    assert!(!plan.description.contains("not even one"));
    // Weights alone over the GPU are split anyway, bound or not, so the
    // slots are checked against both memories.
    let mut heavy = memory(40 * GIB, 3 * GIB);
    heavy.kv_overstated = true;
    let plan = plan_slots(
        SlotRuntime::LlamaCppDedicated,
        request(Some(32_768), RuntimeDeviceMode::Gpu),
        &heavy,
    );
    assert_eq!(plan.default_slots, AGENT_CLIENT_SLOTS);
    // A CPU run is checked against system memory alone.
    let cpu =
        slot_memory_refusal(4, 8192, RuntimeDeviceMode::Cpu, &memory(6 * GIB, 40 * GIB)).unwrap();
    assert!(cpu.contains("system memory is free"), "{cpu}");
}

#[test]
fn budgets_follow_the_placement() {
    let observed = memory(10 * GIB, 6 * GIB).memory;
    assert_eq!(
        placement_budget(RuntimeDeviceMode::Cpu, observed),
        Some(10 * GIB)
    );
    assert_eq!(
        placement_budget(RuntimeDeviceMode::Gpu, observed),
        Some(6 * GIB)
    );
    assert_eq!(
        placement_budget(RuntimeDeviceMode::Hybrid, observed),
        Some(16 * GIB)
    );
    // An automatic placement keeps the default slots on a measured GPU.
    assert_eq!(
        placement_budget(RuntimeDeviceMode::Auto, observed),
        Some(6 * GIB)
    );
    let mut no_gpu = observed;
    no_gpu.vram_total_bytes = None;
    no_gpu.vram_free_bytes = None;
    assert_eq!(
        placement_budget(RuntimeDeviceMode::Auto, no_gpu),
        Some(10 * GIB)
    );
    assert_eq!(
        total_budget(RuntimeDeviceMode::Gpu, observed),
        Some(16 * GIB)
    );
    assert_eq!(
        total_budget(RuntimeDeviceMode::Cpu, observed),
        Some(10 * GIB)
    );
}
