//! How many requests a runtime serves at once for one model (its slots), what
//! the slots cost in context memory, and what Pumas launches the runtime with.
//!
//! Agent clients send several requests at once (OpenCode: the chat, a title,
//! a summary, sub-agents). Without a slot count, a runtime picks its own, and
//! neither the count nor its memory cost is visible. Here the backend decides
//! it per runtime from what the installed runtimes do (read 2026-12-14):
//!
//! * llama.cpp (b10883, b12977): `--parallel N` slots, default `-1` (auto),
//!   which chose 4 slots sharing one KV cache (`--kv-unified`). `--ctx-size`
//!   sizes the KV cache of all slots together: the process memory was the same
//!   for 1, 4 split and 4 unified slots at 32768 tokens. With one shared cache,
//!   a request may grow to the whole context, but when the requests in flight
//!   together outgrow it, llama.cpp fails every one of them ("Context size has
//!   been exceeded", HTTP 500). With split caches (`--no-kv-unified`) each slot
//!   holds `ctx-size / N`. Requests beyond the slots wait in llama.cpp's queue.
//! * Ollama 0.23.1: `OLLAMA_NUM_PARALLEL`, default 1, set when `ollama serve`
//!   starts and shared by every model it loads; each parallel request reserves
//!   its own context (memory = context x N per model). `OLLAMA_MAX_QUEUE`
//!   (512) queues the rest.
//! * Basalt 0.5.6 and 0.5.7: `--parallel N`, 1 to 8, default 1, the rest wait
//!   their turn. `--max-context` is divided among the slots unless
//!   `--slot-full-context` gives each slot all of it, at N times the KV cache,
//!   taken from the expert cache.
//!
//! So a context length the run sets is each request's own: llama.cpp gets
//! `--ctx-size context x N` in split caches, Basalt `--slot-full-context`.
//! No request can then fail another by outgrowing a shared cache, and the
//! slots' memory is counted in the fit. A run that sets no context leaves the
//! size to the engine, and llama.cpp's slots share that one cache.

use serde::Serialize;

use crate::models::{
    RuntimeDeviceMode, RuntimeManagementMode, RuntimeProfileConfig, RuntimeProviderMode,
};
use crate::providers::ProviderServingAdapterKind;

use super::run_options::FreeMemoryObservation;

/// Slots Pumas gives a runtime whose slots cost no extra memory, and the most
/// it gives one whose slots each reserve a context. Four is the slot count
/// llama.cpp's own automatic choice settled on in the installed builds, and
/// it covers an agent client's usual burst: the conversation, its title, a
/// summary and one sub-agent at once. Requests beyond the slots queue in the
/// runtime rather than fail.
pub const AGENT_CLIENT_SLOTS: u32 = 4;

/// Basalt's own `--parallel` range in the installed releases (`PARALLEL_MAX`
/// in `serve/config.py` of 0.5.6 and 0.5.7); Basalt refuses more at startup.
pub const BASALT_MAX_SLOTS: u32 = 8;

/// llama.cpp's most sequences per context (`LLAMA_MAX_SEQ`): b10883 refused
/// `--parallel 257` with "n_seq_max must be <= 256".
pub const LLAMA_CPP_MAX_SLOTS: u32 = 256;

/// The largest `--ctx-size` llama.cpp reads: it parses the value as a C `int`.
const LLAMA_CPP_MAX_CONTEXT: u64 = i32::MAX as u64;

/// Bytes per KV cache element at llama.cpp's default cache type (F16).
pub const KV_CACHE_ELEMENT_BYTES: u64 = 2;

/// Who decides the slot count of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ParallelRequestsScope {
    /// Each run request may set it: the runtime starts one process per model.
    PerRun,
    /// The preset sets it for every model its runtime process serves.
    Preset,
}

/// Where the slot count of a plan comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ParallelRequestsSource {
    /// The run request set it.
    Request,
    /// The preset sets it.
    Preset,
    /// Neither does; Pumas chose it (see the plan's description).
    PumasDefault,
}

/// How the slots of a run divide the context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ContextSharing {
    /// Every request has the whole context to itself; the KV cache holds the
    /// context once per slot.
    PerRequest,
    /// The requests in flight share one KV cache of the context.
    Shared,
}

/// The slots one run would get, what each request may hold, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ParallelRequestsPlan {
    pub scope: ParallelRequestsScope,
    /// Requests served at once.
    pub slots: u32,
    pub source: ParallelRequestsSource,
    /// What a run that sets no count gets on this preset.
    pub default_slots: u32,
    /// The runtime's own largest slot count, when it has one.
    pub maximum: Option<u32>,
    pub context_sharing: ContextSharing,
    /// Tokens each request has to itself; absent when the requests share a
    /// cache or the engine sizes the context.
    pub context_per_request: Option<u64>,
    /// Tokens of KV cache the slots reserve together; absent when the engine
    /// sizes the context.
    pub kv_cache_tokens: Option<u64>,
    /// What the slots mean for this runtime and how the default was chosen.
    pub description: String,
}

/// A runtime whose slot count Pumas sets at launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SlotRuntime {
    /// llama.cpp with one process per model: the run sets the slots.
    LlamaCppDedicated,
    /// The llama.cpp router: the preset sets the slots of every model.
    LlamaCppRouter,
    /// Managed Ollama: the preset sets `OLLAMA_NUM_PARALLEL`.
    Ollama,
    /// Managed Basalt: the preset sets `--parallel`.
    Basalt,
}

impl SlotRuntime {
    /// The runtime of a profile whose slots Pumas sets, or `None` when Pumas
    /// does not launch it (an external endpoint) or the runtime has no slots
    /// to set.
    pub(crate) fn of(
        adapter: ProviderServingAdapterKind,
        mode: RuntimeProviderMode,
        management: RuntimeManagementMode,
    ) -> Option<Self> {
        if management != RuntimeManagementMode::Managed {
            return None;
        }
        match (adapter, mode) {
            (
                ProviderServingAdapterKind::LlamaCppRuntime,
                RuntimeProviderMode::LlamaCppDedicated,
            ) => Some(Self::LlamaCppDedicated),
            (ProviderServingAdapterKind::LlamaCppRuntime, _) => Some(Self::LlamaCppRouter),
            (ProviderServingAdapterKind::OllamaProviderApi, _) => Some(Self::Ollama),
            (ProviderServingAdapterKind::BasaltRuntime, _) => Some(Self::Basalt),
            _ => None,
        }
    }

    /// The runtime a managed profile launches, from its provider registry entry.
    pub(crate) fn of_profile(
        profile: &RuntimeProfileConfig,
        adapter: ProviderServingAdapterKind,
    ) -> Option<Self> {
        Self::of(adapter, profile.provider_mode, profile.management_mode)
    }

    pub(crate) fn scope(self) -> ParallelRequestsScope {
        match self {
            Self::LlamaCppDedicated => ParallelRequestsScope::PerRun,
            Self::LlamaCppRouter | Self::Ollama | Self::Basalt => ParallelRequestsScope::Preset,
        }
    }

    pub(crate) fn maximum(self) -> Option<u32> {
        match self {
            Self::Basalt => Some(BASALT_MAX_SLOTS),
            Self::LlamaCppDedicated | Self::LlamaCppRouter => Some(LLAMA_CPP_MAX_SLOTS),
            Self::Ollama => None,
        }
    }

    /// Why a run request may not set the slots on this runtime.
    pub(crate) fn per_run_refusal(self) -> Option<&'static str> {
        match self {
            Self::LlamaCppDedicated => None,
            Self::LlamaCppRouter => Some(
                "the llama.cpp router serves every model of the preset from one process; set parallel requests on the preset",
            ),
            Self::Ollama => Some(
                "Ollama takes parallel requests (OLLAMA_NUM_PARALLEL) once, when the preset's Ollama starts; set them on the preset",
            ),
            Self::Basalt => Some(
                "Basalt takes parallel requests from the preset (--parallel); set them on the preset",
            ),
        }
    }
}

/// What a managed preset of one provider mode may set about its runtime's
/// slots, for a preset editor to offer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct PresetParallelRequests {
    pub provider_mode: RuntimeProviderMode,
    pub scope: ParallelRequestsScope,
    /// What a preset that sets none launches with; absent when Pumas
    /// chooses per run from the run's memory.
    pub default_slots: Option<u32>,
    pub maximum: Option<u32>,
    /// What the setting means for this runtime and how the default was chosen.
    pub description: String,
}

/// The parallel-requests setting a managed preset of `mode` takes, or `None`
/// when Pumas does not set that runtime's slots. `inherited_ollama` is
/// Pumas' own `OLLAMA_NUM_PARALLEL` ([`inherited_ollama_slots`]), which an
/// Ollama preset that sets none launches with.
pub fn preset_parallel_requests(
    adapter: ProviderServingAdapterKind,
    mode: RuntimeProviderMode,
    inherited_ollama: Option<u32>,
) -> Option<PresetParallelRequests> {
    let runtime = SlotRuntime::of(adapter, mode, RuntimeManagementMode::Managed)?;
    let (default_slots, description) = match runtime {
        SlotRuntime::LlamaCppDedicated => (
            None,
            format!(
                "Requests this preset's llama.cpp serves at once for its model when a run does not \
                 choose. Unset, Pumas chooses up to {AGENT_CLIENT_SLOTS}, as many as fit beside \
                 the model with the run's context, each request having that whole context."
            ),
        ),
        SlotRuntime::LlamaCppRouter => (
            Some(AGENT_CLIENT_SLOTS),
            format!(
                "Requests the router serves at once for each model. They share the model's context: \
                 more cost no memory, but requests that together outgrow it fail. Unset, \
                 {AGENT_CLIENT_SLOTS}, llama.cpp's own automatic choice, enough for an agent \
                 client's usual burst. Applies when this preset's router next starts."
            ),
        ),
        SlotRuntime::Ollama => (
            Some(inherited_ollama.unwrap_or(1)),
            "Requests Ollama serves at once for each model it loads (OLLAMA_NUM_PARALLEL). Each \
             reserves its own context, so a model's context memory grows with them. Unset, the \
             OLLAMA_NUM_PARALLEL Pumas was started with, else 1, Ollama's own default. Applies \
             when this preset's Ollama next starts."
                .to_string(),
        ),
        SlotRuntime::Basalt => (
            Some(1),
            format!(
                "Requests Basalt serves at once (--parallel, at most {BASALT_MAX_SLOTS}). Each \
                 keeps the whole context; their KV cache comes out of Basalt's expert cache. \
                 Unset, 1, Basalt's own default. Applies when this preset's Basalt next starts."
            ),
        ),
    };
    Some(PresetParallelRequests {
        provider_mode: mode,
        scope: runtime.scope(),
        default_slots,
        maximum: runtime.maximum(),
        description,
    })
}

/// Why a request that sets parallel requests is refused for a profile whose
/// runtime Pumas does not launch or whose slots are not set per run.
pub(crate) fn per_run_refusal(runtime: Option<SlotRuntime>) -> Option<&'static str> {
    match runtime {
        Some(runtime) => runtime.per_run_refusal(),
        None => Some(
            "this runtime's parallel requests are not set by Pumas: it is external or serves one request at a time",
        ),
    }
}

/// Why a preset's parallel-requests setting is refused, if it is.
pub(crate) fn preset_refusal(runtime: Option<SlotRuntime>, slots: u32) -> Option<String> {
    if slots == 0 {
        return Some("parallel requests must be at least 1".to_string());
    }
    let Some(runtime) = runtime else {
        return Some(
            "this preset's runtime does not take a parallel-requests setting from Pumas"
                .to_string(),
        );
    };
    slot_count_refusal(runtime, slots, None)
}

/// Why `slots` slots, each with `context` tokens where the run sets them,
/// cannot be launched on `runtime`: outside its slot range, or a llama.cpp
/// cache larger than the context it can read.
pub(crate) fn slot_count_refusal(
    runtime: SlotRuntime,
    slots: u32,
    context: Option<u32>,
) -> Option<String> {
    if slots == 0 {
        return Some("parallel requests must be at least 1".to_string());
    }
    match (runtime, runtime.maximum()) {
        (SlotRuntime::Basalt, Some(maximum)) if slots > maximum => {
            return Some(format!(
                "Basalt serves at most {maximum} requests at once (its --parallel range); choose {maximum} or fewer"
            ));
        }
        (_, Some(maximum)) if slots > maximum => {
            return Some(format!(
                "llama.cpp serves at most {maximum} requests at once (LLAMA_MAX_SEQ); choose {maximum} or fewer"
            ));
        }
        _ => {}
    }
    let total = context.map(|context| u64::from(context).saturating_mul(u64::from(slots)));
    match (runtime, total) {
        (SlotRuntime::LlamaCppDedicated, Some(total)) if total > LLAMA_CPP_MAX_CONTEXT => {
            Some(format!(
                "{slots} parallel requests of {} tokens each need a {total}-token cache, more than \
                 llama.cpp's largest context ({LLAMA_CPP_MAX_CONTEXT}); choose fewer requests or a \
                 shorter context",
                context.unwrap_or_default()
            ))
        }
        _ => None,
    }
}

/// The memory facts the default slot count and the fit are checked against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotMemoryFacts {
    /// Weight bytes of the model package.
    pub weights_bytes: Option<u64>,
    /// KV cache bytes one token of context adds.
    pub kv_bytes_per_token: Option<u64>,
    /// The KV figure counts every block at the full context though the model
    /// keeps only a sliding window in some: an upper bound. It may lower the
    /// default count, which is safe, but refuses nothing.
    pub kv_overstated: bool,
    pub memory: FreeMemoryObservation,
}

/// What a plan is computed for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotRequest {
    /// Slots the run request sets.
    pub requested: Option<u32>,
    /// Slots the preset sets.
    pub preset: Option<u32>,
    /// Context the run sets, per request.
    pub context: Option<u32>,
    pub device_mode: RuntimeDeviceMode,
    /// A count the runtime takes from Pumas' own environment when the preset
    /// sets none: Ollama's `OLLAMA_NUM_PARALLEL` (see
    /// [`inherited_ollama_slots`]).
    pub inherited: Option<u32>,
}

/// How a plan's default count came about, for its description.
#[derive(Debug, Clone, Copy)]
struct DefaultBasis {
    slots: u32,
    /// Even one request's context fits beside the model.
    fits: bool,
    /// The memory check used an upper-bound KV figure.
    kv_overstated: bool,
    /// The count came from Pumas' own environment.
    inherited: Option<u32>,
}

/// The slots, context and memory one run would get on `runtime`.
pub(crate) fn plan_slots(
    runtime: SlotRuntime,
    request: SlotRequest,
    memory: &SlotMemoryFacts,
) -> ParallelRequestsPlan {
    let context = request.context.map(u64::from);
    let per_request = match runtime {
        // The router's slots share the context of each model's preset entry.
        SlotRuntime::LlamaCppRouter => false,
        SlotRuntime::LlamaCppDedicated => context.is_some(),
        // Basalt gets `--slot-full-context` whenever it has more than one.
        SlotRuntime::Basalt | SlotRuntime::Ollama => true,
    };
    let (default_slots, default_fits) = match runtime {
        SlotRuntime::LlamaCppDedicated => match request.preset {
            Some(preset) => (preset, true),
            None => memory_aware_default(context, request.device_mode, memory),
        },
        SlotRuntime::LlamaCppRouter => (request.preset.unwrap_or(AGENT_CLIENT_SLOTS), true),
        SlotRuntime::Ollama => (request.preset.or(request.inherited).unwrap_or(1), true),
        SlotRuntime::Basalt => (request.preset.unwrap_or(1), true),
    };
    let (slots, source) = match (runtime.scope(), request.requested, request.preset) {
        (ParallelRequestsScope::PerRun, Some(requested), _) => {
            (requested, ParallelRequestsSource::Request)
        }
        (_, _, Some(preset)) => (preset, ParallelRequestsSource::Preset),
        _ => (default_slots, ParallelRequestsSource::PumasDefault),
    };
    let context_sharing = if per_request {
        ContextSharing::PerRequest
    } else {
        ContextSharing::Shared
    };
    // Ollama sizes each model's context itself, so its tokens are not known.
    let known_context = match runtime {
        SlotRuntime::Ollama => None,
        _ => context,
    };
    let kv_cache_tokens = known_context.map(|context| {
        if per_request {
            context.saturating_mul(u64::from(slots))
        } else {
            context
        }
    });
    ParallelRequestsPlan {
        scope: runtime.scope(),
        slots,
        source,
        default_slots,
        maximum: runtime.maximum(),
        context_sharing,
        // A shared cache promises no request a size of its own.
        context_per_request: known_context.filter(|_| per_request),
        kv_cache_tokens,
        description: describe(
            runtime,
            request,
            slots,
            DefaultBasis {
                slots: default_slots,
                fits: default_fits,
                kv_overstated: memory.kv_overstated,
                inherited: request.inherited.filter(|_| runtime == SlotRuntime::Ollama),
            },
            source,
        ),
    }
}

/// The most slots, up to [`AGENT_CLIENT_SLOTS`], whose per-request contexts
/// fit beside the weights in the placement's free memory (see
/// [`placement_budget`]), and whether even one does. A model that does not
/// fit there with one request is already split between GPU and system memory
/// (llama.cpp's own fit, or Pumas' expert placement), so its slots are
/// checked against both ([`total_budget`]). Like the run-options estimate, it
/// leaves out llama.cpp's compute buffers, which do not grow with the slots.
/// Without a context, llama.cpp's slots share one cache and cost no more
/// memory, so all of them; without the facts to check the fit, the same.
fn memory_aware_default(
    context: Option<u64>,
    device_mode: RuntimeDeviceMode,
    memory: &SlotMemoryFacts,
) -> (u32, bool) {
    let (Some(context), Some(weights), Some(per_token)) =
        (context, memory.weights_bytes, memory.kv_bytes_per_token)
    else {
        return (AGENT_CLIENT_SLOTS, true);
    };
    let Some(placement) = placement_budget(device_mode, memory.memory) else {
        return (AGENT_CLIENT_SLOTS, true);
    };
    let needs = |slots: u32| weights.saturating_add(kv_bytes(per_token, context, slots));
    // An upper-bound figure may only lower the count: whether the model is
    // split is then decided by its weights alone.
    let split = if memory.kv_overstated {
        weights > placement
    } else {
        needs(1) > placement
    };
    let budget = if split {
        total_budget(device_mode, memory.memory).unwrap_or(placement)
    } else {
        placement
    };
    match (1..=AGENT_CLIENT_SLOTS)
        .rev()
        .find(|slots| needs(*slots) <= budget)
    {
        Some(slots) => (slots, true),
        None => (1, false),
    }
}

/// KV cache bytes of `slots` requests of `context` tokens each.
pub fn kv_bytes(per_token: u64, context: u64, slots: u32) -> u64 {
    per_token
        .saturating_mul(context)
        .saturating_mul(u64::from(slots))
}

/// Free memory the default slots may fill: system memory for the CPU, GPU
/// memory for the GPU, and GPU memory for an automatic placement on a machine
/// with a measured GPU, so more slots never push a model that fit on the GPU
/// into system memory. Only a hybrid placement, which asks for both, counts
/// both. `None` when the sample lacks a reading the placement needs.
pub fn placement_budget(mode: RuntimeDeviceMode, memory: FreeMemoryObservation) -> Option<u64> {
    let gpu_measured = memory.vram_total_bytes.is_some_and(|total| total > 0);
    match mode {
        RuntimeDeviceMode::Cpu => memory.ram_free_bytes,
        RuntimeDeviceMode::Gpu | RuntimeDeviceMode::SpecificDevice => memory.vram_free_bytes,
        RuntimeDeviceMode::Auto if gpu_measured => memory.vram_free_bytes,
        RuntimeDeviceMode::Auto => memory.ram_free_bytes,
        RuntimeDeviceMode::Hybrid => memory
            .ram_free_bytes
            .map(|ram| ram.saturating_add(memory.vram_free_bytes.unwrap_or(0))),
    }
}

/// Free memory a run could use at all: system memory for a CPU placement,
/// GPU and system memory together otherwise, since llama.cpp can keep what
/// does not fit on the GPU in system memory. A run that needs more cannot
/// start; one that needs less may still be slow or placed by the runtime.
pub fn total_budget(mode: RuntimeDeviceMode, memory: FreeMemoryObservation) -> Option<u64> {
    match mode {
        RuntimeDeviceMode::Cpu => memory.ram_free_bytes,
        _ => memory
            .ram_free_bytes
            .map(|ram| ram.saturating_add(memory.vram_free_bytes.unwrap_or(0))),
    }
}

/// Why `slots` requests of `context` tokens each cannot start, when the slots
/// are what outgrow the free memory: the weights and one request's context
/// fit, all of them do not. A run that does not fit even with one slot is
/// left to the placement estimate and the runtime, as before; a run whose
/// facts are not known is not refused on a guess.
pub fn slot_memory_refusal(
    slots: u32,
    context: u32,
    device_mode: RuntimeDeviceMode,
    memory: &SlotMemoryFacts,
) -> Option<String> {
    let (Some(weights), Some(per_token)) = (memory.weights_bytes, memory.kv_bytes_per_token) else {
        return None;
    };
    if memory.kv_overstated {
        return None;
    }
    let budget = total_budget(device_mode, memory.memory)?;
    let context_tokens = u64::from(context);
    let needs = |slots: u32| weights.saturating_add(kv_bytes(per_token, context_tokens, slots));
    if slots <= 1 || needs(1) > budget || needs(slots) <= budget {
        return None;
    }
    let fitting = (1..slots).rev().find(|n| needs(*n) <= budget).unwrap_or(1);
    let free = match device_mode {
        RuntimeDeviceMode::Cpu => "system memory",
        _ => "GPU and system memory together",
    };
    Some(format!(
        "{slots} parallel requests of {context} tokens each need {} of KV cache beside the {} \
         model, but only {} of {free} is free now; choose {fitting} or fewer, or a shorter context",
        gib(kv_bytes(per_token, context_tokens, slots)),
        gib(weights),
        gib(budget),
    ))
}

fn gib(bytes: u64) -> String {
    format!("{:.1} GiB", bytes as f64 / f64::from(1u32 << 30))
}

fn describe(
    runtime: SlotRuntime,
    request: SlotRequest,
    slots: u32,
    basis: DefaultBasis,
    source: ParallelRequestsSource,
) -> String {
    let default_slots = basis.slots;
    let queue = "Requests beyond them wait their turn.";
    let restart = if runtime == SlotRuntime::LlamaCppRouter {
        " Set when this preset's router starts."
    } else {
        ""
    };
    let what = match runtime {
        SlotRuntime::LlamaCppDedicated if request.context.is_some() => format!(
            "llama.cpp serves {slots} at once. Each has the whole context to itself, so the \
             KV cache holds the context {slots} times and no request can push another out. {queue}"
        ),
        SlotRuntime::LlamaCppDedicated | SlotRuntime::LlamaCppRouter => format!(
            "llama.cpp serves {slots} at once from one shared KV cache of the context, so more \
             slots cost no more memory. A request may use the whole context, but if the requests \
             in flight together outgrow it, llama.cpp fails all of them; set a context length to \
             give each its own.{restart} {queue}"
        ),
        SlotRuntime::Ollama => format!(
            "Ollama serves {slots} at once for each model this preset loads. Each reserves its own \
             context, so a model's context memory grows {slots} times. Set when this preset's \
             Ollama starts. {queue}"
        ),
        SlotRuntime::Basalt => format!(
            "Basalt serves {slots} at once. Each has the whole context; their KV cache comes out \
             of Basalt's expert cache, which can slow it. Set when this preset's Basalt starts. \
             {queue}"
        ),
    };
    let why = match (runtime, source) {
        (_, ParallelRequestsSource::Request) => String::new(),
        (_, ParallelRequestsSource::Preset) => " Set by this preset.".to_string(),
        (SlotRuntime::LlamaCppDedicated, _)
            if default_slots < AGENT_CLIENT_SLOTS && basis.kv_overstated =>
        {
            format!(
                " Pumas chose {default_slots}: counting every layer at the whole context, no more \
                 contexts of this length fit beside the model in the free memory sampled now. \
                 This model keeps only a sliding window in some layers and needs less, so more \
                 may fit; set a count to try."
            )
        }
        (SlotRuntime::LlamaCppDedicated, _) if !basis.fits => " Pumas chose 1: not even one \
             request's context of this length fits beside the model in the free memory sampled \
             now, so llama.cpp may be slow or fail to start; a shorter context needs less."
            .to_string(),
        (SlotRuntime::LlamaCppDedicated, _) if default_slots < AGENT_CLIENT_SLOTS => format!(
            " Pumas chose {default_slots}: that many contexts of this length fit beside the model \
             in the free memory sampled now; {AGENT_CLIENT_SLOTS} would not."
        ),
        (SlotRuntime::LlamaCppDedicated | SlotRuntime::LlamaCppRouter, _) => format!(
            " Pumas chose {AGENT_CLIENT_SLOTS}, enough for an agent client's usual burst (the \
             conversation, its title, a summary and a sub-agent), as llama.cpp's own automatic \
             choice does."
        ),
        (SlotRuntime::Ollama, _) if basis.inherited.is_some() => format!(
            " Pumas passes on the OLLAMA_NUM_PARALLEL of {default_slots} it was started with."
        ),
        (SlotRuntime::Ollama, _) => " Pumas keeps Ollama's own default of 1: the preset starts \
             before any model is chosen, so the memory of more contexts cannot be checked."
            .to_string(),
        (SlotRuntime::Basalt, _) => " Pumas keeps Basalt's own default of 1: more slots shrink \
             the expert cache, whose size Basalt plans itself."
            .to_string(),
    };
    format!("{what}{why}")
}

/// llama.cpp arguments for `slots` slots. With a context per request, the
/// split caches hold `context x slots` tokens so each slot has `context`;
/// without one, the slots share the cache llama.cpp sizes.
pub(crate) fn llama_cpp_slot_args(slots: u32, context: Option<u32>) -> Vec<String> {
    let mut args = vec!["--parallel".to_string(), slots.to_string()];
    match context {
        Some(context) => args.extend([
            "--ctx-size".to_string(),
            u64::from(context)
                .saturating_mul(u64::from(slots))
                .to_string(),
            "--no-kv-unified".to_string(),
        ]),
        None => args.push("--kv-unified".to_string()),
    }
    args
}

/// Basalt arguments for `slots` slots: each slot keeps the whole context.
pub(crate) fn basalt_slot_args(slots: u32) -> Vec<String> {
    let mut args = vec!["--parallel".to_string(), slots.to_string()];
    if slots > 1 {
        args.push("--slot-full-context".to_string());
    }
    args
}

/// The environment variable managed Ollama reads its slot count from.
pub(crate) const OLLAMA_NUM_PARALLEL_ENV: &str = "OLLAMA_NUM_PARALLEL";

/// A positive `OLLAMA_NUM_PARALLEL` in Pumas' own environment, which a
/// managed Ollama whose preset sets none is given, as it would have read it.
pub fn inherited_ollama_slots() -> Option<u32> {
    std::env::var(OLLAMA_NUM_PARALLEL_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<u32>().ok())
        .filter(|slots| *slots > 0)
}

#[cfg(test)]
#[path = "parallel_requests_tests.rs"]
mod tests;
