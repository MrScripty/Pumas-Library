//! Where llama.cpp keeps a mixture-of-experts model's routed expert weights.
//!
//! A mixture-of-experts GGUF (`<arch>.expert_count` > 0 in its own header)
//! that does not fit in free GPU memory runs much faster with every layer on
//! the GPU and only the routed expert weights of some layers in system
//! memory (`--n-cpu-moe N`) than with whole layers in system memory
//! (`--n-gpu-layers`): attention, the router, shared experts and the KV cache
//! stay on the GPU, and only the experts a token selects run on the CPU.
//!
//! N is chosen at launch: the smallest number of leading layers whose expert
//! weights must leave the GPU so that the rest of the weights (sized from the
//! GGUF's tensor table), the KV cache and the compute buffers fit in the GPU
//! memory free at that moment, less llama.cpp's own device margin. When even
//! every expert in system memory leaves too little room, the launch is
//! refused with the bytes needed and free. The context llama.cpp finally
//! uses may be larger: with no context requested, Pumas reserves llama.cpp's
//! minimum fitted context and llama.cpp's `--fit` then grows the context into
//! whatever memory the placement leaves.

use crate::model_library::GgufTensorPlacement;

/// llama.cpp's physical batch (`n_ubatch` in `common/common.h`), for which it
/// reserves compute buffers at startup.
pub(crate) const LLAMA_CPP_DEFAULT_UBATCH_TOKENS: u64 = 512;
/// The smallest context llama.cpp's `--fit` reduces an unrequested context
/// to (`fit_params_min_ctx` in `common/common.h`).
pub(crate) const LLAMA_CPP_FIT_MIN_CONTEXT_TOKENS: u64 = 4096;
/// The free memory llama.cpp's `--fit` leaves on each device
/// (`fit_params_target` in `common/common.h`), for allocations its estimate
/// does not see.
pub(crate) const LLAMA_CPP_FIT_TARGET_BYTES: u64 = 1024 * 1024 * 1024;
/// Bytes per KV cache element at llama.cpp's default cache type (F16).
const KV_CACHE_ELEMENT_BYTES: u64 = 2;
/// Bytes per element of llama.cpp's compute activations (F32).
const ACTIVATION_ELEMENT_BYTES: u64 = 4;

/// What a launch asks for and what the GPU has free.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PlacementRequest {
    /// The context the launch requests, when it requests one.
    pub context_tokens: Option<u64>,
    /// The physical batch the launch sets, when it sets one.
    pub ubatch_tokens: Option<u64>,
    pub vram_free_bytes: u64,
}

/// Where the weights of a mixture-of-experts model go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ExpertPlacement {
    /// Every weight fits on the GPU with the cache and compute buffers.
    AllOnGpu { gpu_bytes: u64, budget_bytes: u64 },
    /// The routed experts of the first `layers` blocks stay in system memory;
    /// everything else is on the GPU.
    CpuExperts {
        layers: u32,
        block_count: u32,
        gpu_bytes: u64,
        budget_bytes: u64,
        cpu_expert_bytes: u64,
    },
}

impl ExpertPlacement {
    /// One line for the launch log.
    pub(crate) fn describe(&self) -> String {
        const MIB: u64 = 1024 * 1024;
        match self {
            Self::AllOnGpu {
                gpu_bytes,
                budget_bytes,
            } => format!(
                "all weights on the GPU: {} MiB needed, {} MiB available",
                gpu_bytes / MIB,
                budget_bytes / MIB
            ),
            Self::CpuExperts {
                layers,
                block_count,
                gpu_bytes,
                budget_bytes,
                cpu_expert_bytes,
            } => format!(
                "every layer on the GPU with the routed experts of {layers} of {block_count} \
                 layers in system memory (--n-cpu-moe {layers}): {} MiB on the GPU of {} MiB \
                 available, {} MiB of experts in system memory",
                gpu_bytes / MIB,
                budget_bytes / MIB,
                cpu_expert_bytes / MIB
            ),
        }
    }
}

/// The context tokens the placement reserves a KV cache for.
fn reserved_context(facts: &GgufTensorPlacement, request: &PlacementRequest) -> u64 {
    request
        .context_tokens
        .filter(|tokens| *tokens > 0)
        .unwrap_or_else(|| {
            facts
                .context_length
                .map_or(LLAMA_CPP_FIT_MIN_CONTEXT_TOKENS, |trained| {
                    trained.min(LLAMA_CPP_FIT_MIN_CONTEXT_TOKENS)
                })
        })
}

/// GPU bytes besides the offloaded weights: the KV cache for the reserved
/// context, and compute buffers for one physical batch (the logits, the widest
/// feed-forward activations, gate, up and their product, and the residual
/// stream's working copies).
fn cache_and_compute_bytes(facts: &GgufTensorPlacement, request: &PlacementRequest) -> u64 {
    let kv = facts
        .kv_elements_per_token
        .saturating_mul(reserved_context(facts, request))
        .saturating_mul(KV_CACHE_ELEMENT_BYTES);
    let ubatch = request
        .ubatch_tokens
        .filter(|tokens| *tokens > 0)
        .unwrap_or(LLAMA_CPP_DEFAULT_UBATCH_TOKENS);
    let feed_forward = facts
        .feed_forward_length
        .max(u64::from(facts.expert_used_count).saturating_mul(facts.expert_feed_forward_length));
    let activations = facts
        .vocab_size
        .saturating_add(feed_forward.saturating_mul(3))
        .saturating_add(facts.embedding_length.saturating_mul(4));
    kv.saturating_add(
        ubatch
            .saturating_mul(activations)
            .saturating_mul(ACTIVATION_ELEMENT_BYTES),
    )
}

/// Where the weights of the mixture-of-experts model `facts` go for
/// `request`; the refusal names the bytes needed and available.
pub(crate) fn plan_expert_placement(
    facts: &GgufTensorPlacement,
    request: &PlacementRequest,
) -> Result<ExpertPlacement, String> {
    const MIB: u64 = 1024 * 1024;
    let budget = request
        .vram_free_bytes
        .saturating_sub(LLAMA_CPP_FIT_TARGET_BYTES);
    let resident = facts
        .layers
        .iter()
        .fold(facts.outside_bytes, |sum, layer| {
            sum.saturating_add(layer.other)
        })
        .saturating_add(cache_and_compute_bytes(facts, request));
    let experts: Vec<u64> = facts.layers.iter().map(|layer| layer.experts).collect();
    let total_experts: u64 = experts.iter().sum();
    let block_count = u32::try_from(experts.len()).unwrap_or(u32::MAX);
    let mut on_gpu = total_experts;
    for layers in 0..=experts.len() {
        if layers > 0 {
            on_gpu -= experts[layers - 1];
        }
        let gpu_bytes = resident.saturating_add(on_gpu);
        if gpu_bytes <= budget {
            return Ok(if layers == 0 {
                ExpertPlacement::AllOnGpu {
                    gpu_bytes,
                    budget_bytes: budget,
                }
            } else {
                ExpertPlacement::CpuExperts {
                    layers: u32::try_from(layers).unwrap_or(u32::MAX),
                    block_count,
                    gpu_bytes,
                    budget_bytes: budget,
                    cpu_expert_bytes: total_experts - on_gpu,
                }
            });
        }
    }
    Err(format!(
        "this mixture-of-experts model needs {} MiB of GPU memory even with every routed \
         expert in system memory (attention, shared and dense weights {} MiB, KV cache for \
         {} tokens and compute buffers {} MiB), and the GPU has {} MiB free ({} MiB after \
         llama.cpp's {} MiB device margin); free GPU memory, request a smaller context, or \
         serve it on the CPU or with fewer GPU layers",
        resident / MIB,
        resident.saturating_sub(cache_and_compute_bytes(facts, request)) / MIB,
        reserved_context(facts, request),
        cache_and_compute_bytes(facts, request) / MIB,
        request.vram_free_bytes / MIB,
        budget / MIB,
        LLAMA_CPP_FIT_TARGET_BYTES / MIB
    ))
}

/// `--n-gpu-layers` for every layer, as a count llama.cpp builds of every age
/// accept: the blocks plus the output layer.
pub(crate) fn all_layers_arg(facts: &GgufTensorPlacement) -> String {
    (u64::from(facts.block_count) + 1).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model_library::LayerBytes;

    const GIB: u64 = 1024 * 1024 * 1024;
    const MIB: u64 = 1024 * 1024;

    /// A model of `blocks` blocks with 200 MiB of attention and 1 GiB of
    /// experts each, a 300 MiB head, and a small cache and vocabulary.
    fn model(blocks: usize) -> GgufTensorPlacement {
        GgufTensorPlacement {
            architecture: Some("qwen3moe".into()),
            block_count: blocks as u32,
            expert_count: 128,
            expert_used_count: 8,
            embedding_length: 2048,
            feed_forward_length: 0,
            expert_feed_forward_length: 768,
            context_length: Some(262_144),
            vocab_size: 151_936,
            layers: vec![
                LayerBytes {
                    experts: GIB,
                    other: 200 * MIB,
                };
                blocks
            ],
            outside_bytes: 300 * MIB,
            kv_elements_per_token: 4 * 2 * 256,
        }
    }

    fn request(free: u64) -> PlacementRequest {
        PlacementRequest {
            context_tokens: None,
            ubatch_tokens: None,
            vram_free_bytes: free,
        }
    }

    #[test]
    fn a_model_that_fits_stays_on_the_gpu() {
        let placement = plan_expert_placement(&model(4), &request(24 * GIB)).unwrap();
        assert!(
            matches!(placement, ExpertPlacement::AllOnGpu { .. }),
            "{placement:?}"
        );
    }

    #[test]
    fn the_fewest_layers_whose_experts_leave_the_gpu_are_chosen() {
        let facts = model(24);
        let fixed =
            facts.outside_bytes + 24 * 200 * MIB + cache_and_compute_bytes(&facts, &request(0));
        // Room for 10 blocks of experts beside everything else.
        let free = LLAMA_CPP_FIT_TARGET_BYTES + fixed + 10 * GIB + 10 * MIB;
        let placement = plan_expert_placement(&facts, &request(free)).unwrap();
        let ExpertPlacement::CpuExperts {
            layers,
            gpu_bytes,
            budget_bytes,
            cpu_expert_bytes,
            ..
        } = placement
        else {
            panic!("{placement:?}");
        };
        assert_eq!(layers, 14);
        assert!(gpu_bytes <= budget_bytes);
        assert_eq!(cpu_expert_bytes, 14 * GIB);
        // One block fewer would not fit.
        assert!(gpu_bytes + GIB > budget_bytes);
    }

    #[test]
    fn the_reserved_context_follows_the_request_or_llama_cpp_fit_minimum() {
        let facts = model(4);
        assert_eq!(
            reserved_context(&facts, &request(0)),
            LLAMA_CPP_FIT_MIN_CONTEXT_TOKENS
        );
        let mut asked = request(0);
        asked.context_tokens = Some(65_536);
        assert_eq!(reserved_context(&facts, &asked), 65_536);
        let mut short = facts.clone();
        short.context_length = Some(2048);
        assert_eq!(reserved_context(&short, &request(0)), 2048);
        // A larger requested context leaves less room for experts.
        let facts = model(8);
        let free = 11_776 * MIB;
        let default = plan_expert_placement(&facts, &request(free)).unwrap();
        let mut long = request(free);
        long.context_tokens = Some(262_144);
        let long = plan_expert_placement(&facts, &long).unwrap();
        let layers = |placement: &ExpertPlacement| match placement {
            ExpertPlacement::CpuExperts { layers, .. } => *layers,
            ExpertPlacement::AllOnGpu { .. } => 0,
        };
        assert!(layers(&long) > layers(&default), "{default:?} {long:?}");
    }

    #[test]
    fn a_model_whose_resident_weights_cannot_fit_is_refused_with_the_numbers() {
        let refusal = plan_expert_placement(&model(24), &request(4 * GIB)).unwrap_err();
        assert!(
            refusal.contains("even with every routed expert"),
            "{refusal}"
        );
        assert!(refusal.contains("4096 MiB free"), "{refusal}");
        assert!(refusal.contains("3072 MiB after"), "{refusal}");
    }

    #[test]
    fn every_layer_is_requested_as_a_count() {
        assert_eq!(all_layers_arg(&model(48)), "49");
    }
}
