//! What a GGUF package's tensors weigh, layer by layer, for deciding where
//! llama.cpp places them.
//!
//! Sizes come from the tensor table itself: a tensor's bytes run from its data
//! offset to the next tensor's (or to the end of the file), so no table of
//! quantization block sizes is needed and the alignment padding is counted
//! as llama.cpp allocates it. Expert tensors are named as llama.cpp's
//! `--cpu-moe` / `--n-cpu-moe` select them.

use super::{
    gguf_split_shards, read_value, skip_value, BoundedGgufReader, GgufValue, GGUF_MAGIC,
    MAX_ARRAY_ELEMENTS, MAX_METADATA_KV_COUNT, MAX_TENSOR_COUNT, MAX_TENSOR_DIMS,
};
use crate::error::{PumasError, Result};
use regex::Regex;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek};
use std::path::Path;
use std::sync::OnceLock;

/// The GGUF format's data alignment when `general.alignment` is absent.
const GGUF_DEFAULT_ALIGNMENT: u64 = 32;

/// llama.cpp's expert-weight pattern (`LLM_FFN_EXPS_REGEX` in
/// `common/common.h`), the tensors `--cpu-moe` and `--n-cpu-moe` keep in
/// system memory. Shared experts (`ffn_*_shexp`) do not match.
fn expert_tensor_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(r"\.ffn_(up|down|gate|gate_up)_(ch|)exps").expect("expert tensor pattern")
    })
}

fn block_index_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(r"^blk\.(\d+)\.").expect("block index pattern"))
}

/// Bytes of one repeating block (`blk.N.*`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct LayerBytes {
    /// Routed expert weights, which llama.cpp can keep in system memory.
    pub experts: u64,
    /// Everything else in the block: attention, norms, router, shared experts.
    pub other: u64,
}

/// The tensor weights and attention shape of a GGUF package.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct GgufTensorPlacement {
    pub architecture: Option<String>,
    pub block_count: u32,
    /// `<arch>.expert_count`; zero for a dense model.
    pub expert_count: u32,
    pub expert_used_count: u32,
    pub embedding_length: u64,
    pub feed_forward_length: u64,
    pub expert_feed_forward_length: u64,
    pub context_length: Option<u64>,
    /// Rows of the token embedding, the width of the logits.
    pub vocab_size: u64,
    /// Per block, in block order.
    pub layers: Vec<LayerBytes>,
    /// The output head and other tensors outside the blocks that llama.cpp
    /// offloads with them. The input token embedding stays in system memory
    /// unless it doubles as the output head.
    pub outside_bytes: u64,
    /// K and V cache elements one token of context adds, summed over the
    /// blocks that keep an attention cache.
    pub kv_elements_per_token: u64,
    /// Tokens the sliding-window blocks keep (`<arch>.attention.sliding_window`,
    /// Gemma 3, gpt-oss and others). `kv_elements_per_token` counts those
    /// blocks at the full context, so it overstates such a model's cache.
    pub sliding_window: Option<u64>,
}

impl GgufTensorPlacement {
    pub(crate) fn is_mixture_of_experts(&self) -> bool {
        self.expert_count > 0 && self.layers.iter().any(|layer| layer.experts > 0)
    }
}

/// The tensor placement facts of the GGUF package whose first file is
/// `primary`, reading every shard of a split package.
pub(crate) fn gguf_tensor_placement(primary: &Path) -> Result<GgufTensorPlacement> {
    let shards = gguf_split_shards(primary).unwrap_or_else(|| vec![primary.to_path_buf()]);
    let mut facts = GgufTensorPlacement::default();
    let mut shape = AttentionShape::default();
    let mut tensors: Vec<(String, u64)> = Vec::new();
    for (index, shard) in shards.iter().enumerate() {
        let mut file = File::open(shard).map_err(|err| PumasError::io_with_path(err, shard))?;
        let length = file
            .metadata()
            .map_err(|err| PumasError::io_with_path(err, shard))?
            .len();
        let shard_tensors = read_shard(
            &mut file,
            length,
            (index == 0).then_some((&mut facts, &mut shape)),
        )?;
        tensors.extend(shard_tensors);
    }
    // A file holds at most MAX_TENSOR_COUNT tensors, so no valid block index
    // reaches it. A declared block count bounds the indices; without one, the
    // blocks are those the tensor names number.
    if u64::from(facts.block_count) > MAX_TENSOR_COUNT {
        return Err(PumasError::Other(format!(
            "GGUF declares {} blocks, more than a GGUF file can hold tensors for",
            facts.block_count
        )));
    }
    let block_limit = if facts.block_count > 0 {
        facts.block_count as usize
    } else {
        usize::try_from(MAX_TENSOR_COUNT).unwrap_or(usize::MAX)
    };
    let mut layers = vec![LayerBytes::default(); facts.block_count as usize];
    let mut token_embedding = 0;
    let mut has_output_head = false;
    for (name, bytes) in &tensors {
        if let Some(captures) = block_index_pattern().captures(name) {
            let block = captures[1]
                .parse::<usize>()
                .ok()
                .filter(|block| *block < block_limit)
                .ok_or_else(|| {
                    PumasError::Other(format!(
                        "GGUF tensor {name} names a block outside the model's {} blocks",
                        facts.block_count
                    ))
                })?;
            if block >= layers.len() {
                layers.resize(block + 1, LayerBytes::default());
            }
            let layer = &mut layers[block];
            if expert_tensor_pattern().is_match(name) {
                layer.experts = layer.experts.saturating_add(*bytes);
            } else {
                layer.other = layer.other.saturating_add(*bytes);
            }
        } else if name == "token_embd.weight" {
            token_embedding = *bytes;
        } else {
            has_output_head |= name == "output.weight";
            facts.outside_bytes = facts.outside_bytes.saturating_add(*bytes);
        }
    }
    if !has_output_head {
        // A tied head: llama.cpp offloads a copy of the token embedding.
        facts.outside_bytes = facts.outside_bytes.saturating_add(token_embedding);
    }
    facts.layers = layers;
    facts.kv_elements_per_token = shape.kv_elements_per_token(&facts);
    Ok(facts)
}

/// The attention keys that size the KV cache.
#[derive(Debug, Default)]
struct AttentionShape {
    head_count: Option<u64>,
    head_count_kv: Option<Vec<u64>>,
    key_length: Option<u64>,
    value_length: Option<u64>,
    kv_lora_rank: Option<u64>,
    rope_dimension_count: Option<u64>,
    full_attention_interval: Option<u64>,
}

impl AttentionShape {
    fn kv_elements_per_token(&self, facts: &GgufTensorPlacement) -> u64 {
        let blocks = facts.block_count as usize;
        let Some(head_count) = self.head_count.filter(|count| *count > 0) else {
            return 0;
        };
        let head_dim = facts.embedding_length / head_count;
        // Multi-head latent attention caches one compressed vector per token
        // and block (DeepSeek-V2 style).
        let per_head = match self.kv_lora_rank {
            Some(rank) => {
                let per_block = rank.saturating_add(self.rope_dimension_count.unwrap_or(0));
                return (0..blocks)
                    .filter(|block| self.keeps_cache(*block))
                    .fold(0u64, |sum, _| sum.saturating_add(per_block));
            }
            None => self
                .key_length
                .unwrap_or(head_dim)
                .saturating_add(self.value_length.unwrap_or(head_dim)),
        };
        (0..blocks)
            .filter(|block| self.keeps_cache(*block))
            .map(|block| {
                let heads = match &self.head_count_kv {
                    Some(per_block) if per_block.len() == 1 => per_block[0],
                    Some(per_block) => per_block.get(block).copied().unwrap_or(0),
                    None => head_count,
                };
                heads.saturating_mul(per_head)
            })
            .fold(0u64, u64::saturating_add)
    }

    /// Whether block `index` has an attention cache: in a hybrid model that
    /// declares `full_attention_interval`, only every interval-th block does.
    fn keeps_cache(&self, index: usize) -> bool {
        match self
            .full_attention_interval
            .filter(|interval| *interval > 0)
        {
            Some(interval) => (index as u64).saturating_add(1).is_multiple_of(interval),
            None => true,
        }
    }
}

fn read_shard<R: Read + Seek>(
    reader: &mut R,
    file_length: u64,
    mut first: Option<(&mut GgufTensorPlacement, &mut AttentionShape)>,
) -> Result<Vec<(String, u64)>> {
    let mut cursor = BoundedGgufReader::new(reader);
    let header = cursor.read_array::<24>()?;
    if &header[..4] != GGUF_MAGIC {
        return Err(PumasError::Other("not a GGUF file".into()));
    }
    let tensor_count = u64::from_le_bytes(header[8..16].try_into().unwrap());
    let metadata_kv_count = u64::from_le_bytes(header[16..24].try_into().unwrap());
    if metadata_kv_count > MAX_METADATA_KV_COUNT || tensor_count > MAX_TENSOR_COUNT {
        return Err(PumasError::Other(
            "GGUF key or tensor count exceeds bounded limit".into(),
        ));
    }
    let mut alignment = GGUF_DEFAULT_ALIGNMENT;
    for _ in 0..metadata_kv_count {
        let key = cursor.read_string()?;
        let value_type = cursor.read_u32()?;
        if value_type == 9 && key.ends_with(".attention.head_count_kv") {
            let values = read_unsigned_array(&mut cursor)?;
            if let Some((_, shape)) = first.as_mut() {
                shape.head_count_kv = values;
            }
            continue;
        }
        let value = read_value(&mut cursor, value_type)?;
        if key == "general.alignment" {
            // The GGUF format declares the alignment as a power-of-two u32.
            alignment = unsigned(&value)
                .filter(|value| value.is_power_of_two() && *value <= u64::from(u32::MAX))
                .ok_or_else(|| {
                    PumasError::Other(format!(
                        "GGUF general.alignment {value:?} is not a power-of-two u32"
                    ))
                })?;
            continue;
        }
        let Some((facts, shape)) = first.as_mut() else {
            continue;
        };
        if key == "general.architecture" {
            if let GgufValue::String(architecture) = value {
                facts.architecture = Some(architecture);
            }
            continue;
        }
        let Some(number) = unsigned(&value) else {
            continue;
        };
        // Model keys are `<arch>.<key>`; read them only for this architecture.
        let Some(suffix) = facts
            .architecture
            .as_deref()
            .and_then(|architecture| key.strip_prefix(architecture))
            .and_then(|rest| rest.strip_prefix('.'))
        else {
            continue;
        };
        match suffix {
            "block_count" => facts.block_count = u32::try_from(number).unwrap_or(u32::MAX),
            "expert_count" => facts.expert_count = u32::try_from(number).unwrap_or(u32::MAX),
            "expert_used_count" => {
                facts.expert_used_count = u32::try_from(number).unwrap_or(u32::MAX)
            }
            "embedding_length" => facts.embedding_length = number,
            "feed_forward_length" => facts.feed_forward_length = number,
            "expert_feed_forward_length" => facts.expert_feed_forward_length = number,
            "context_length" => facts.context_length = Some(number).filter(|tokens| *tokens > 0),
            "attention.head_count" => shape.head_count = Some(number),
            "attention.head_count_kv" => shape.head_count_kv = Some(vec![number]),
            "attention.key_length" => shape.key_length = Some(number),
            "attention.value_length" => shape.value_length = Some(number),
            "attention.kv_lora_rank" => shape.kv_lora_rank = Some(number),
            "rope.dimension_count" => shape.rope_dimension_count = Some(number),
            "full_attention_interval" => shape.full_attention_interval = Some(number),
            "attention.sliding_window" => {
                facts.sliding_window = Some(number).filter(|tokens| *tokens > 0)
            }
            _ => {}
        }
    }
    // Tensor infos: name, dimension count, dimensions, element type and data
    // offset relative to the aligned start of the data section.
    let mut infos: Vec<(String, u64)> = Vec::new();
    for _ in 0..tensor_count {
        let name = cursor.read_string()?;
        let dims = cursor.read_u32()?;
        if dims > MAX_TENSOR_DIMS {
            return Err(PumasError::Other(format!(
                "GGUF tensor {name} has {dims} dimensions"
            )));
        }
        let mut shape = Vec::with_capacity(dims as usize);
        for _ in 0..dims {
            shape.push(cursor.read_u64()?);
        }
        let _element_type = cursor.read_u32()?;
        let offset = cursor.read_u64()?;
        if name == "token_embd.weight" {
            if let Some((facts, _)) = first.as_mut() {
                // ggml lists the fastest-varying dimension first: [n_embd, n_vocab].
                facts.vocab_size = shape.get(1).copied().unwrap_or(0);
            }
        }
        infos.push((name, offset));
    }
    let data_start = cursor
        .position()
        .checked_next_multiple_of(alignment)
        .ok_or_else(|| PumasError::Other("GGUF tensor data offset overflows".into()))?;
    let data_length = file_length.checked_sub(data_start).ok_or_else(|| {
        PumasError::Other("GGUF tensor data starts past the end of the file".into())
    })?;
    let mut by_offset: Vec<usize> = (0..infos.len()).collect();
    by_offset.sort_by_key(|index| infos[*index].1);
    let mut sizes: BTreeMap<usize, u64> = BTreeMap::new();
    for (position, index) in by_offset.iter().enumerate() {
        let start = infos[*index].1;
        let end = by_offset
            .get(position + 1)
            .map_or(data_length, |next| infos[*next].1);
        let size = end
            .checked_sub(start)
            .filter(|_| end <= data_length)
            .ok_or_else(|| {
                PumasError::Other(format!(
                    "GGUF tensor {} lies outside the file's data section",
                    infos[*index].0
                ))
            })?;
        sizes.insert(*index, size);
    }
    Ok(infos
        .into_iter()
        .enumerate()
        .map(|(index, (name, _))| (name, sizes[&index]))
        .collect())
}

fn unsigned(value: &GgufValue) -> Option<u64> {
    match value {
        GgufValue::Unsigned(value) => Some(*value),
        GgufValue::Signed(value) => u64::try_from(*value).ok(),
        _ => None,
    }
}

/// An array of integers (`head_count_kv` per block); `None` when the array
/// holds another type, which is skipped.
fn read_unsigned_array<R: Read + Seek>(
    cursor: &mut BoundedGgufReader<'_, R>,
) -> Result<Option<Vec<u64>>> {
    let element_type = cursor.read_u32()?;
    let length = cursor.read_u64()?;
    if length > MAX_ARRAY_ELEMENTS {
        return Err(PumasError::Other(format!(
            "GGUF metadata array length {length} exceeds bounded limit {MAX_ARRAY_ELEMENTS}"
        )));
    }
    if !matches!(element_type, 0..=5 | 10 | 11) {
        for _ in 0..length {
            skip_value(cursor, element_type, 1)?;
        }
        return Ok(None);
    }
    let mut values = Vec::new();
    for _ in 0..length {
        values.push(unsigned(&read_value(cursor, element_type)?).unwrap_or(0));
    }
    Ok(Some(values))
}

#[cfg(test)]
#[path = "gguf_placement_tests.rs"]
pub(crate) mod tests;
