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
//! memory free at that moment on every GPU llama.cpp will see, less the
//! device margin llama.cpp's `--fit` keeps. When even every expert in system
//! memory leaves too little room, the launch is refused with the bytes needed
//! and the devices measured. The context llama.cpp finally uses may be
//! larger: with no context requested, Pumas reserves the minimum context
//! llama.cpp's `--fit` may set, and `--fit` then grows the context into
//! whatever memory the placement leaves.
//!
//! The device margin, that minimum context and the physical batch are not
//! assumed: they are the profile's values, or else the defaults the installed
//! llama.cpp build reports in its own `--help`, and the launch passes them to
//! llama.cpp explicitly (`--fit-target`, `--fit-ctx`, `--ubatch-size`), so
//! Pumas and llama.cpp size the placement with the same values.

use crate::model_library::GgufTensorPlacement;

/// Bytes per KV cache element at llama.cpp's default cache type (F16).
const KV_CACHE_ELEMENT_BYTES: u64 = 2;
/// Bytes per element of llama.cpp's compute activations (F32).
const ACTIVATION_ELEMENT_BYTES: u64 = 4;

/// The values llama.cpp's `--fit` and compute buffers use, passed to it
/// explicitly so Pumas and llama.cpp agree on them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FitSettings {
    /// Free memory `--fit` leaves on each device (`--fit-target`, MiB).
    pub target_mib: u64,
    /// The smallest context `--fit` may set (`--fit-ctx`).
    pub min_context: u64,
    /// The physical batch llama.cpp reserves compute buffers for
    /// (`--ubatch-size`).
    pub ubatch: u64,
}

impl FitSettings {
    /// The llama.cpp arguments that set these values.
    pub(crate) fn args(&self) -> [String; 6] {
        [
            "--fit-target".to_string(),
            self.target_mib.to_string(),
            "--fit-ctx".to_string(),
            self.min_context.to_string(),
            "--ubatch-size".to_string(),
            self.ubatch.to_string(),
        ]
    }

    fn target_bytes(&self) -> u64 {
        self.target_mib.saturating_mul(1024 * 1024)
    }
}

/// The free memory of one GPU llama.cpp will see, with how to name it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MeasuredDevice {
    /// `GPU 0 (NVIDIA GeForce RTX 5090)`.
    pub label: String,
    pub free_bytes: u64,
    /// The device's total memory: what a runtime sizing itself by a share
    /// of its device (vLLM, SGLang) takes that share of.
    pub total_bytes: u64,
}

/// What a launch asks for and what the GPUs it will use have free.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlacementRequest {
    /// The context the launch requests, when it requests one.
    pub context_tokens: Option<u64>,
    /// Every GPU llama.cpp will see; it spreads the layers across them.
    pub devices: Vec<MeasuredDevice>,
    pub fit: FitSettings,
}

impl PlacementRequest {
    fn free_bytes(&self) -> u64 {
        self.devices
            .iter()
            .fold(0u64, |sum, device| sum.saturating_add(device.free_bytes))
    }

    /// The memory the placement may fill: each device's free memory less
    /// the `--fit` margin llama.cpp keeps on it.
    fn budget_bytes(&self) -> u64 {
        self.devices.iter().fold(0u64, |sum, device| {
            sum.saturating_add(device.free_bytes.saturating_sub(self.fit.target_bytes()))
        })
    }

    fn describe_devices(&self) -> String {
        const MIB: u64 = 1024 * 1024;
        self.devices
            .iter()
            .map(|device| format!("{} has {} MiB free", device.label, device.free_bytes / MIB))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// The `--fit` defaults and expert-offload support an installed llama.cpp
/// build reports in its own `--help`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LlamaCppFitDefaults {
    pub target_mib: u64,
    pub min_context: u64,
    pub ubatch: u64,
    /// The other spellings the build accepts for the options a placement
    /// sets (`-ub` for `--ubatch-size`), each with its long form.
    pub aliases: Vec<(String, String)>,
}

/// The options a placement reads or sets, by their long form.
const PLACEMENT_FLAGS: [&str; 5] = [
    "--fit-target",
    "--fit-ctx",
    "--ubatch-size",
    "--n-gpu-layers",
    "--n-cpu-moe",
];

/// `args` with every alias in `aliases` written in its long form, so a value
/// the caller set under a short spelling is seen, kept and never doubled.
pub(crate) fn long_form_flags(args: &[String], aliases: &[(String, String)]) -> Vec<String> {
    args.iter()
        .map(|arg| {
            aliases
                .iter()
                .find(|(alias, _)| alias == arg)
                .map_or_else(|| arg.clone(), |(_, long)| long.clone())
        })
        .collect()
}

/// Read the defaults of `--fit-target`, `--fit-ctx` and `--ubatch-size` from
/// llama.cpp's `--help` output, and check that it accepts `--n-cpu-moe`. The
/// refusal names what the build lacks; such a build keeps llama.cpp's own
/// placement.
pub(crate) fn fit_defaults_from_help(help: &str) -> Result<LlamaCppFitDefaults, String> {
    // An option entry starts at the line's first column; its description
    // continues on indented lines.
    let mut entries: Vec<String> = Vec::new();
    for line in help.lines() {
        if line.starts_with('-') {
            entries.push(line.to_owned());
        } else if line.starts_with(char::is_whitespace) {
            if let Some(entry) = entries.last_mut() {
                entry.push(' ');
                entry.push_str(line.trim());
            }
        }
    }
    // The spellings an entry starts with: `-ub, --ubatch-size N`.
    let spellings = |entry: &str| -> Vec<String> {
        entry
            .split(|character: char| character.is_whitespace() || character == ',')
            .take_while(|token| token.is_empty() || token.starts_with('-'))
            .filter(|token| !token.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let entry = |flag: &str| {
        entries
            .iter()
            .find(|entry| spellings(entry).iter().any(|token| token == flag))
    };
    let default = |flag: &str| -> Result<u64, String> {
        let entry = entry(flag).ok_or_else(|| format!("this llama.cpp build has no {flag}"))?;
        let (_, after) = entry
            .rsplit_once("default: ")
            .ok_or_else(|| format!("this llama.cpp build reports no default for {flag}"))?;
        let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
        digits
            .parse()
            .map_err(|_| format!("this llama.cpp build reports no numeric default for {flag}"))
    };
    if entry("--n-cpu-moe").is_none() {
        return Err("this llama.cpp build has no --n-cpu-moe".into());
    }
    let aliases = PLACEMENT_FLAGS
        .iter()
        .filter_map(|flag| entry(flag).map(|entry| (*flag, spellings(entry))))
        .flat_map(|(flag, spellings)| {
            spellings
                .into_iter()
                .filter(move |spelling| spelling != flag)
                .map(move |spelling| (spelling, flag.to_owned()))
        })
        .collect();
    Ok(LlamaCppFitDefaults {
        target_mib: default("--fit-target")?,
        min_context: default("--fit-ctx")?,
        ubatch: default("--ubatch-size")?,
        aliases,
    })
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
                .map_or(request.fit.min_context, |trained| {
                    trained.min(request.fit.min_context)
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
    let ubatch = request.fit.ubatch;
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
    let budget = request.budget_bytes();
    let resident = facts
        .layers
        .iter()
        .fold(facts.outside_bytes, |sum, layer| {
            sum.saturating_add(layer.other)
        })
        .saturating_add(cache_and_compute_bytes(facts, request));
    let experts: Vec<u64> = facts.layers.iter().map(|layer| layer.experts).collect();
    let total_experts = experts
        .iter()
        .fold(0u64, |sum, bytes| sum.saturating_add(*bytes));
    let block_count = u32::try_from(experts.len()).unwrap_or(u32::MAX);
    let mut on_gpu = total_experts;
    for layers in 0..=experts.len() {
        if layers > 0 {
            on_gpu = on_gpu.saturating_sub(experts[layers - 1]);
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
                    cpu_expert_bytes: total_experts.saturating_sub(on_gpu),
                }
            });
        }
    }
    Err(format!(
        "this mixture-of-experts model needs {} MiB of GPU memory even with every routed \
         expert in system memory (attention, shared and dense weights {} MiB, KV cache for \
         {} tokens and compute buffers {} MiB), and {} ({} MiB in all, {} MiB after the {} \
         MiB --fit-target margin per device); free GPU memory, request a smaller context, or \
         serve it on the CPU, in hybrid mode or with fewer GPU layers",
        resident / MIB,
        resident.saturating_sub(cache_and_compute_bytes(facts, request)) / MIB,
        reserved_context(facts, request),
        cache_and_compute_bytes(facts, request) / MIB,
        request.describe_devices(),
        request.free_bytes() / MIB,
        budget / MIB,
        request.fit.target_mib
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
            sliding_window: None,
        }
    }

    /// llama.cpp v1.1.1's own defaults, as its `--help` reports them.
    const FIT: FitSettings = FitSettings {
        target_mib: 1024,
        min_context: 4096,
        ubatch: 512,
    };

    fn request(free: u64) -> PlacementRequest {
        PlacementRequest {
            context_tokens: None,
            devices: vec![MeasuredDevice {
                label: "GPU 0 (Test GPU)".into(),
                free_bytes: free,
                total_bytes: free,
            }],
            fit: FIT,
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
        let free = FIT.target_mib * MIB + fixed + 10 * GIB + 10 * MIB;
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
        assert_eq!(reserved_context(&facts, &request(0)), FIT.min_context);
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
        assert!(
            refusal.contains("GPU 0 (Test GPU) has 4096 MiB free"),
            "{refusal}"
        );
        assert!(refusal.contains("3072 MiB after"), "{refusal}");
    }

    #[test]
    fn every_gpu_llama_cpp_sees_counts_less_its_margin() {
        // Two devices of 6 GiB free each hold what one device of 11 GiB
        // free holds less one extra margin.
        let facts = model(8);
        let mut two = request(6 * GIB);
        two.devices.push(MeasuredDevice {
            label: "GPU 1 (Test GPU)".into(),
            free_bytes: 6 * GIB,
            total_bytes: 6 * GIB,
        });
        let one = request(11 * GIB);
        assert_eq!(two.budget_bytes(), one.budget_bytes());
        assert_eq!(
            plan_expert_placement(&facts, &two).unwrap(),
            plan_expert_placement(&facts, &one).unwrap()
        );
        let refusal = plan_expert_placement(&model(48), &two).unwrap_err();
        assert!(
            refusal
                .contains("GPU 0 (Test GPU) has 6144 MiB free, GPU 1 (Test GPU) has 6144 MiB free"),
            "{refusal}"
        );
    }

    #[test]
    fn the_fit_defaults_come_from_the_build_help() {
        const HELP_ALIASES: [(&str, &str); 4] = [
            ("-fitt", "--fit-target"),
            ("-fitc", "--fit-ctx"),
            ("-ub", "--ubatch-size"),
            ("-ncmoe", "--n-cpu-moe"),
        ];
        let help = "\
-ub,   --ubatch-size N                  physical maximum batch size (default: 512)
                                        (env: LLAMA_ARG_UBATCH)
-ncmoe, --n-cpu-moe N                   keep the Mixture of Experts (MoE) weights of the first N layers in the
                                        CPU
-fitt, --fit-target MiB0,MiB1,MiB2,...
                                        target margin per device for --fit, comma-separated list of values,
                                        single value is broadcast across all devices, default: 1024
                                        (env: LLAMA_ARG_FIT_TARGET)
-fitc, --fit-ctx N                      minimum ctx size that can be set by --fit option, default: 4096
--spec-draft-n-cpu-moe, --n-cpu-moe-draft N
                                        keep the MoE weights of the first N layers in the CPU, default: 7
";
        assert_eq!(
            fit_defaults_from_help(help).unwrap(),
            LlamaCppFitDefaults {
                target_mib: 1024,
                min_context: 4096,
                ubatch: 512,
                aliases: HELP_ALIASES
                    .iter()
                    .map(|(alias, long)| (alias.to_string(), long.to_string()))
                    .collect(),
            }
        );
        // A short spelling is read as its long form; other arguments stay.
        let args = ["-ub", "128", "-fitt", "512", "-c", "4096"].map(String::from);
        assert_eq!(
            long_form_flags(&args, &fit_defaults_from_help(help).unwrap().aliases),
            ["--ubatch-size", "128", "--fit-target", "512", "-c", "4096"]
        );
        // An older build without --fit keeps llama.cpp's own placement.
        let old = "-ub,   --ubatch-size N   physical maximum batch size (default: 512)\n\
                   -ncmoe, --n-cpu-moe N   keep the MoE weights of the first N layers\n";
        let refusal = fit_defaults_from_help(old).unwrap_err();
        assert!(refusal.contains("no --fit-target"), "{refusal}");
        let refusal = fit_defaults_from_help("-ub, --ubatch-size N  (default: 512)\n").unwrap_err();
        assert!(refusal.contains("no --n-cpu-moe"), "{refusal}");
        assert_eq!(
            FIT.args(),
            [
                "--fit-target",
                "1024",
                "--fit-ctx",
                "4096",
                "--ubatch-size",
                "512"
            ]
        );
    }

    #[test]
    fn every_layer_is_requested_as_a_count() {
        assert_eq!(all_layers_arg(&model(48)), "49");
    }
}
