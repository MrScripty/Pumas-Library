use super::*;

/// One metadata value of a synthetic GGUF.
pub(crate) enum Meta {
    Str(&'static str),
    U32(u32),
    U32Array(Vec<u32>),
}

/// A synthetic GGUF (version 3, default alignment) with `metadata` and one
/// tensor per `(name, dims, bytes)`, laid out back to back with 32-byte
/// alignment. Tensor data is zero filled.
pub(crate) fn synthetic_gguf(
    metadata: &[(&str, Meta)],
    tensors: &[(&str, &[u64], u64)],
) -> Vec<u8> {
    let string = |bytes: &mut Vec<u8>, text: &str| {
        bytes.extend_from_slice(&(text.len() as u64).to_le_bytes());
        bytes.extend_from_slice(text.as_bytes());
    };
    let mut bytes = b"GGUF".to_vec();
    bytes.extend_from_slice(&3_u32.to_le_bytes());
    bytes.extend_from_slice(&(tensors.len() as u64).to_le_bytes());
    bytes.extend_from_slice(&(metadata.len() as u64).to_le_bytes());
    for (key, value) in metadata {
        string(&mut bytes, key);
        match value {
            Meta::Str(text) => {
                bytes.extend_from_slice(&8_u32.to_le_bytes());
                string(&mut bytes, text);
            }
            Meta::U32(number) => {
                bytes.extend_from_slice(&4_u32.to_le_bytes());
                bytes.extend_from_slice(&number.to_le_bytes());
            }
            Meta::U32Array(numbers) => {
                bytes.extend_from_slice(&9_u32.to_le_bytes());
                bytes.extend_from_slice(&4_u32.to_le_bytes());
                bytes.extend_from_slice(&(numbers.len() as u64).to_le_bytes());
                for number in numbers {
                    bytes.extend_from_slice(&number.to_le_bytes());
                }
            }
        }
    }
    let align = |value: u64| value.div_ceil(32) * 32;
    let mut offset: u64 = 0;
    for (name, dims, size) in tensors {
        string(&mut bytes, name);
        bytes.extend_from_slice(&(dims.len() as u32).to_le_bytes());
        for dim in *dims {
            bytes.extend_from_slice(&dim.to_le_bytes());
        }
        bytes.extend_from_slice(&0_u32.to_le_bytes());
        bytes.extend_from_slice(&offset.to_le_bytes());
        offset = align(offset + size);
    }
    let data_start = align(bytes.len() as u64);
    bytes.resize((data_start + offset) as usize, 0);
    bytes
}

/// A small MoE model: `blocks` blocks of attention (`attention` bytes) and
/// routed experts (`experts` bytes), an output head and a token embedding.
pub(crate) fn moe_gguf(blocks: u32, attention: u64, experts: u64) -> Vec<u8> {
    let mut names = Vec::new();
    for block in 0..blocks {
        names.push((format!("blk.{block}.attn_q.weight"), attention));
        names.push((format!("blk.{block}.ffn_gate_exps.weight"), experts / 2));
        names.push((format!("blk.{block}.ffn_down_exps.weight"), experts / 2));
        names.push((format!("blk.{block}.ffn_gate_shexp.weight"), 64));
    }
    let names: Vec<(String, u64)> = names;
    let mut tensors: Vec<(&str, &[u64], u64)> = vec![
        ("token_embd.weight", &[64, 1000], 4096),
        ("output.weight", &[64, 1000], 4096),
    ];
    tensors.extend(
        names
            .iter()
            .map(|(name, size)| (name.as_str(), &[1_u64][..], *size)),
    );
    synthetic_gguf(
        &[
            ("general.architecture", Meta::Str("qwen3moe")),
            ("qwen3moe.block_count", Meta::U32(blocks)),
            ("qwen3moe.expert_count", Meta::U32(8)),
            ("qwen3moe.expert_used_count", Meta::U32(2)),
            ("qwen3moe.embedding_length", Meta::U32(64)),
            ("qwen3moe.expert_feed_forward_length", Meta::U32(32)),
            ("qwen3moe.context_length", Meta::U32(32768)),
            ("qwen3moe.attention.head_count", Meta::U32(8)),
            ("qwen3moe.attention.head_count_kv", Meta::U32(2)),
        ],
        &tensors,
    )
}

fn placement_of(bytes: &[u8]) -> GgufTensorPlacement {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("model.gguf");
    std::fs::write(&path, bytes).unwrap();
    gguf_tensor_placement(&path).unwrap()
}

#[test]
fn expert_and_other_bytes_are_read_per_block_from_the_tensor_table() {
    let facts = placement_of(&moe_gguf(4, 1000, 6400));
    assert_eq!(facts.architecture.as_deref(), Some("qwen3moe"));
    assert!(facts.is_mixture_of_experts());
    assert_eq!(facts.block_count, 4);
    assert_eq!(facts.layers.len(), 4);
    for layer in &facts.layers {
        // Sizes include the 32-byte alignment padding llama.cpp allocates.
        assert_eq!(layer.experts, 6400);
        assert_eq!(layer.other, 1024 + 64);
    }
    // The output head is offloaded; the input embedding is not.
    assert_eq!(facts.outside_bytes, 4096);
    assert_eq!(facts.vocab_size, 1000);
    assert_eq!(facts.context_length, Some(32768));
    // 4 blocks x 2 KV heads x (8 + 8) head dims.
    assert_eq!(facts.kv_elements_per_token, 4 * 2 * 16);
}

#[test]
fn a_dense_model_is_not_a_mixture_of_experts() {
    let facts = placement_of(&synthetic_gguf(
        &[
            ("general.architecture", Meta::Str("llama")),
            ("llama.block_count", Meta::U32(1)),
            ("llama.embedding_length", Meta::U32(64)),
            ("llama.attention.head_count", Meta::U32(8)),
        ],
        &[
            ("token_embd.weight", &[64, 100], 640),
            ("blk.0.ffn_up.weight", &[64, 64], 4096),
        ],
    ));
    assert!(!facts.is_mixture_of_experts());
    assert_eq!(facts.layers[0].other, 4096);
    // A tied head: the embedding is offloaded as the output head.
    assert_eq!(facts.outside_bytes, 640);
}

#[test]
fn per_block_kv_heads_and_hybrid_attention_size_only_the_cached_blocks() {
    let per_block = placement_of(&synthetic_gguf(
        &[
            ("general.architecture", Meta::Str("hybrid")),
            ("hybrid.block_count", Meta::U32(4)),
            ("hybrid.embedding_length", Meta::U32(64)),
            ("hybrid.attention.head_count", Meta::U32(8)),
            (
                "hybrid.attention.head_count_kv",
                Meta::U32Array(vec![0, 2, 0, 4]),
            ),
        ],
        &[("blk.0.attn_q.weight", &[1], 32)],
    ));
    assert_eq!(per_block.kv_elements_per_token, (2 + 4) * 16);

    let interval = placement_of(&synthetic_gguf(
        &[
            ("general.architecture", Meta::Str("hybrid")),
            ("hybrid.block_count", Meta::U32(8)),
            ("hybrid.embedding_length", Meta::U32(64)),
            ("hybrid.attention.head_count", Meta::U32(8)),
            ("hybrid.attention.head_count_kv", Meta::U32(2)),
            ("hybrid.full_attention_interval", Meta::U32(4)),
        ],
        &[("blk.0.attn_q.weight", &[1], 32)],
    ));
    assert_eq!(interval.kv_elements_per_token, 2 * 2 * 16);
    assert_eq!(interval.sliding_window, None);

    // A sliding-window model says so, for callers that must not trust the
    // full-context count.
    let sliding = placement_of(&synthetic_gguf(
        &[
            ("general.architecture", Meta::Str("gemma3")),
            ("gemma3.block_count", Meta::U32(2)),
            ("gemma3.embedding_length", Meta::U32(64)),
            ("gemma3.attention.head_count", Meta::U32(8)),
            ("gemma3.attention.sliding_window", Meta::U32(1024)),
        ],
        &[("blk.0.attn_q.weight", &[1], 32)],
    ));
    assert_eq!(sliding.sliding_window, Some(1024));
}

#[test]
fn a_tensor_past_the_end_of_the_file_is_refused() {
    let mut bytes = moe_gguf(2, 100, 200);
    bytes.truncate(bytes.len() - 100);
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("model.gguf");
    std::fs::write(&path, bytes).unwrap();
    let error = gguf_tensor_placement(&path).unwrap_err().to_string();
    assert!(error.contains("outside the file's data section"), "{error}");
}

fn placement_error(bytes: &[u8]) -> String {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("model.gguf");
    std::fs::write(&path, bytes).unwrap();
    gguf_tensor_placement(&path).unwrap_err().to_string()
}

#[test]
fn a_hostile_header_is_refused_or_bounded_without_overflow() {
    let header = |extra: Vec<(&'static str, Meta)>| {
        let mut metadata = vec![
            ("general.architecture", Meta::Str("qwen3moe")),
            ("qwen3moe.expert_count", Meta::U32(8)),
        ];
        metadata.extend(extra);
        metadata
    };
    // A block index past the declared blocks, or past any file's tensors.
    let error = placement_error(&synthetic_gguf(
        &header(vec![("qwen3moe.block_count", Meta::U32(2))]),
        &[("blk.4294967296.ffn_up_exps.weight", &[1], 32)],
    ));
    assert!(error.contains("names a block outside"), "{error}");
    let error = placement_error(&synthetic_gguf(
        &header(vec![]),
        &[("blk.99999999999999999999999.attn_q.weight", &[1], 32)],
    ));
    assert!(error.contains("names a block outside"), "{error}");
    // A block count no file can hold.
    let error = placement_error(&synthetic_gguf(
        &header(vec![("qwen3moe.block_count", Meta::U32(u32::MAX))]),
        &[("blk.0.attn_q.weight", &[1], 32)],
    ));
    assert!(error.contains("more than a GGUF file can hold"), "{error}");
    // An alignment that is not a power of two.
    let error = placement_error(&synthetic_gguf(
        &header(vec![("general.alignment", Meta::U32(3))]),
        &[("blk.0.attn_q.weight", &[1], 32)],
    ));
    assert!(error.contains("not a power-of-two"), "{error}");
    // Attention sizes that overflow saturate instead of wrapping small.
    let facts = placement_of(&synthetic_gguf(
        &header(vec![
            ("qwen3moe.block_count", Meta::U32(4)),
            ("qwen3moe.embedding_length", Meta::U32(u32::MAX)),
            ("qwen3moe.attention.head_count", Meta::U32(1)),
            ("qwen3moe.attention.head_count_kv", Meta::U32(u32::MAX)),
            ("qwen3moe.attention.key_length", Meta::U32(u32::MAX)),
            ("qwen3moe.attention.value_length", Meta::U32(u32::MAX)),
        ]),
        &[("blk.0.ffn_up_exps.weight", &[1], 32)],
    ));
    assert_eq!(facts.kv_elements_per_token, u64::MAX);
}
