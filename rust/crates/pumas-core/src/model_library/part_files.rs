//! What a model file is, read from its own header: the kind of component it
//! can fill (a text encoder, a VAE, a diffusion model) and the facts a
//! runtime's slot is compared with (declared name and size, embedding width,
//! latent channels).
//!
//! Everything here comes from the file: a GGUF's keys and tensor shapes, or a
//! safetensors header's tensor names and shapes. Nothing depends on which
//! model it is, and a layout that is not recognized is reported as such.

use std::collections::{BTreeSet, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::SystemTime;

use super::source_identification::repo_id_from_reference;
use super::{gguf_layout, GgufLayout};

/// The kind of component a file holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PartKind {
    /// An image or video model's own weights.
    Diffusion,
    /// One file with a diffusion model, its text encoder and its VAE.
    Checkpoint,
    /// A language model, which diffusion models use as their text encoder.
    LanguageModel,
    T5Encoder,
    ClipText,
    ClipVision,
    /// The image part of a vision-language model.
    VisionProjector,
    /// Layers between a text encoder and a diffusion model.
    Connector,
    Vae,
    AudioVae,
    /// A small approximate VAE for previews (TAE).
    TinyVae,
    ControlNet,
    /// An adapter for another model's weights, which is not a component.
    Lora,
    Tokenizer,
    /// Speech recognition weights.
    Speech,
}

impl PartKind {
    /// The kind as people read it, after "a file holding".
    pub fn label(self) -> &'static str {
        match self {
            Self::Diffusion => "image or video model",
            Self::Checkpoint => "all-in-one checkpoint",
            Self::LanguageModel => "language model",
            Self::T5Encoder => "T5 text encoder",
            Self::ClipText => "CLIP text encoder",
            Self::ClipVision => "CLIP image encoder",
            Self::VisionProjector => "vision projector",
            Self::Connector => "text connector",
            Self::Vae => "VAE",
            Self::AudioVae => "audio VAE",
            Self::TinyVae => "preview VAE (TAE)",
            Self::ControlNet => "ControlNet",
            Self::Lora => "LoRA adapter",
            Self::Tokenizer => "tokenizer",
            Self::Speech => "speech model",
        }
    }
}

/// What one model file says about itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PartFileFacts {
    /// `None` when the file was read but its layout is not recognized.
    pub kind: Option<PartKind>,
    /// Why the header could not be read, when it could not.
    pub unreadable: Option<String>,
    /// The architecture a GGUF declares.
    pub architecture: Option<String>,
    /// The names a GGUF declares, each with its declared size (`qwen3vl 4B`).
    pub names: Vec<String>,
    /// The declared size (`4B`).
    pub size_label: Option<String>,
    /// A text model's embedding width, a projector's output width or a VAE's
    /// latent channels.
    pub width: Option<u64>,
    /// The widths of the inputs a diffusion model's outer layers take.
    pub inputs: BTreeSet<u64>,
    /// The Hugging Face repositories the file names as its source or base.
    pub repositories: Vec<String>,
    /// A GGUF that records what a language-model engine needs to load it: a
    /// context length or a token embedding.
    pub language_header: bool,
}

type FileIdentity = (u64, Option<SystemTime>);

/// Facts per file, read again only when the file's size or modification time
/// changes.
static READ: LazyLock<Mutex<HashMap<PathBuf, (FileIdentity, PartFileFacts)>>> =
    LazyLock::new(Default::default);

/// Read what the file at `path` is. Blocking; the first read of a file walks
/// its header, later ones answer from memory.
pub(crate) fn part_file_facts(path: &Path) -> PartFileFacts {
    let unreadable = |reason: String| PartFileFacts {
        unreadable: Some(reason),
        ..Default::default()
    };
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) => return unreadable(error.to_string()),
    };
    let identity = (metadata.len(), metadata.modified().ok());
    let known = |cache: &HashMap<PathBuf, (FileIdentity, PartFileFacts)>| {
        cache
            .get(path)
            .filter(|(known, _)| *known == identity)
            .map(|(_, facts)| facts.clone())
    };
    if let Some(facts) = known(&READ.lock().unwrap_or_else(PoisonError::into_inner)) {
        return facts;
    }
    let extension = path
        .extension()
        .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let read = match extension.as_str() {
        "gguf" => gguf_layout(path)
            .map(|layout| gguf_facts(&layout))
            .map_err(|error| error.to_string()),
        "safetensors" | "sft" => safetensors_tensors(path).map(|tensors| tensor_facts(&tensors)),
        "json" => Ok(PartFileFacts {
            kind: Some(PartKind::Tokenizer),
            ..Default::default()
        }),
        // Pickled checkpoints name their tensors only to code that runs them.
        _ => Err("this file format does not say what it holds".to_string()),
    };
    let facts = match read {
        Ok(facts) => facts,
        // Not remembered: what went wrong may pass without the file changing.
        Err(reason) => return unreadable(reason),
    };
    READ.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(path.to_path_buf(), (identity, facts.clone()));
    facts
}

/// Highest `general.base_model.{i}` read.
const GGUF_BASE_MODELS: usize = 8;

fn gguf_facts(layout: &GgufLayout) -> PartFileFacts {
    let text = |key: &str| {
        layout
            .texts
            .get(key)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let architecture = layout.architecture().map(str::to_owned);
    let size_label = text("general.size_label");
    let mut names: Vec<String> = ["general.basename", "general.architecture"]
        .iter()
        .filter_map(|key| text(key))
        .map(|name| match &size_label {
            Some(size) => format!("{name} {size}"),
            None => name,
        })
        .collect();
    names.extend(text("general.name"));
    let mut repositories = Vec::new();
    for index in 0..GGUF_BASE_MODELS {
        names.extend(text(&format!("general.base_model.{index}.name")));
        repositories.extend(
            text(&format!("general.base_model.{index}.repo_url"))
                .and_then(|url| repo_id_from_reference(&url)),
        );
    }
    for key in ["general.repo_url", "general.source.repo_url"] {
        repositories.extend(text(key).and_then(|url| repo_id_from_reference(&url)));
    }
    let has_tensor = |name: &str| layout.tensors.iter().any(|(tensor, _)| tensor == name);
    let language_header =
        layout.model_number("context_length").is_some() || has_tensor("token_embd.weight");
    let named = PartFileFacts {
        architecture: architecture.clone(),
        names,
        size_label,
        repositories,
        language_header,
        ..Default::default()
    };
    if architecture.as_deref() == Some("clip") || text("general.type").as_deref() == Some("mmproj")
    {
        return PartFileFacts {
            kind: Some(PartKind::VisionProjector),
            width: layout
                .numbers
                .get("clip.vision.projection_dim")
                .or_else(|| layout.numbers.get("clip.audio.projection_dim"))
                .copied(),
            ..named
        };
    }
    if text("general.type").as_deref() == Some("adapter") {
        return PartFileFacts {
            kind: Some(PartKind::Lora),
            ..named
        };
    }
    if language_header {
        let t5 = layout
            .tensors
            .iter()
            .any(|(name, _)| name.starts_with("enc.blk."));
        return PartFileFacts {
            kind: Some(if t5 {
                PartKind::T5Encoder
            } else {
                PartKind::LanguageModel
            }),
            width: layout.model_number("embedding_length"),
            ..named
        };
    }
    // Diffusion runtimes keep the original tensor names in their GGUF files.
    let tensors = tensor_facts(&layout.tensors);
    PartFileFacts {
        kind: tensors.kind,
        width: tensors.width,
        inputs: if tensors.inputs.is_empty() {
            outer_inputs(&layout.tensors)
        } else {
            tensors.inputs
        },
        ..named
    }
}

/// The largest safetensors header read, as the format itself limits it.
const MAX_SAFETENSORS_HEADER_BYTES: u64 = 100_000_000;

/// Tensor names and shapes of the safetensors file at `path`, from its header.
fn safetensors_tensors(path: &Path) -> Result<Vec<(String, Vec<u64>)>, String> {
    let mut file = std::fs::File::open(path).map_err(|error| error.to_string())?;
    let mut length = [0_u8; 8];
    file.read_exact(&mut length)
        .map_err(|error| error.to_string())?;
    let length = u64::from_le_bytes(length);
    if length > MAX_SAFETENSORS_HEADER_BYTES {
        return Err("not a safetensors file".into());
    }
    serde_json::from_reader(std::io::BufReader::new(file.take(length)))
        .map(|TensorTable(tensors)| tensors)
        .map_err(|error| {
            if error.is_io() {
                error.to_string()
            } else {
                "not a safetensors file".to_string()
            }
        })
}

/// A safetensors header's tensors, read one by one. Only names and shapes are
/// kept, so what a header costs is bounded by the size it may have.
struct TensorTable(Vec<(String, Vec<u64>)>);

impl<'de> serde::Deserialize<'de> for TensorTable {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::{Error, IgnoredAny, MapAccess, SeqAccess, Visitor};

        /// Dimensions of the widest tensor read.
        const MAX_DIMENSIONS: usize = 16;

        struct Shape(Vec<u64>);
        impl<'de> serde::Deserialize<'de> for Shape {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct Dimensions;
                impl<'de> Visitor<'de> for Dimensions {
                    type Value = Shape;
                    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                        f.write_str("a tensor shape")
                    }
                    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Shape, A::Error> {
                        let mut shape = Vec::new();
                        while let Some(size) = seq.next_element()? {
                            if shape.len() == MAX_DIMENSIONS {
                                return Err(A::Error::custom("too many dimensions"));
                            }
                            shape.push(size);
                        }
                        Ok(Shape(shape))
                    }
                }
                deserializer.deserialize_seq(Dimensions)
            }
        }
        #[derive(serde::Deserialize)]
        struct Tensor {
            shape: Shape,
        }

        struct Table;
        impl<'de> Visitor<'de> for Table {
            type Value = TensorTable;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a safetensors header")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<TensorTable, A::Error> {
                let mut tensors = Vec::new();
                while let Some(name) = map.next_key::<String>()? {
                    if name == "__metadata__" {
                        map.next_value::<IgnoredAny>()?;
                    } else {
                        tensors.push((name, map.next_value::<Tensor>()?.shape.0));
                    }
                }
                Ok(TensorTable(tensors))
            }
        }
        deserializer.deserialize_map(Table)
    }
}

/// Name fragments only a denoising model's tensors have: its time embedding,
/// or the blocks that mix image and text.
const DENOISER_SIGNS: &[&str] = &[
    "time_in.",
    "time_embed",
    "time_text_embed",
    "time_embedding",
    "timestep_embed",
    "t_embedder",
    "x_embedder",
    "double_blocks.",
    "joint_blocks.",
    "input_blocks.",
];

fn tensor_facts(tensors: &[(String, Vec<u64>)]) -> PartFileFacts {
    let any = |matches: &dyn Fn(&str) -> bool| tensors.iter().any(|(name, _)| matches(name));
    let contains = |part: &str| any(&|name| name.contains(part));
    let shape_of = |suffix: &str| {
        tensors
            .iter()
            .find(|(name, _)| name.ends_with(suffix))
            .map(|(_, shape)| shape.as_slice())
    };
    let of = |kind, width| PartFileFacts {
        kind: Some(kind),
        width,
        ..Default::default()
    };
    if any(&|name| name.contains("lora_A") || name.contains("lora_B") || name.contains("lora_down"))
    {
        return of(PartKind::Lora, None);
    }
    let latent = [
        "decoder.conv_in.weight",
        "decoder.conv_in.conv.weight",
        "decoder.conv1.weight",
    ]
    .iter()
    .find_map(|suffix| shape_of(suffix))
    // An image or video VAE decodes 2D or 3D latents.
    .filter(|shape| matches!(shape.len(), 4 | 5));
    let denoiser = DENOISER_SIGNS.iter().any(|sign| contains(sign));
    if latent.is_some() && denoiser {
        return PartFileFacts {
            inputs: outer_inputs(tensors),
            ..of(PartKind::Checkpoint, None)
        };
    }
    if any(&|name| name.contains("control_model.") || name.contains("controlnet_")) {
        return of(PartKind::ControlNet, None);
    }
    if any(&|name| name.contains("encoder.conv1") || name.contains("audio_tower"))
        && latent.is_none()
    {
        return of(PartKind::Speech, None);
    }
    if let Some(shape) = latent {
        let audio = any(&|name| name.starts_with("audio_vae.") || name.contains("vocoder."));
        let kind = if audio {
            PartKind::AudioVae
        } else {
            PartKind::Vae
        };
        return of(kind, shape.get(1).copied());
    }
    if contains("encoder.block.0.layer.0.SelfAttention") {
        let width = shape_of("shared.weight").and_then(|shape| shape.last().copied());
        return of(PartKind::T5Encoder, width);
    }
    if contains("text_model.encoder.layers.0.") {
        let width =
            shape_of("embeddings.token_embedding.weight").and_then(|shape| shape.last().copied());
        return of(PartKind::ClipText, width);
    }
    if let Some(shape) = shape_of("embed_tokens.weight") {
        return of(PartKind::LanguageModel, shape.last().copied());
    }
    if any(&|name| name.starts_with("vision_model.encoder.layers.0.")) {
        return of(PartKind::ClipVision, None);
    }
    if denoiser {
        return PartFileFacts {
            inputs: outer_inputs(tensors),
            ..of(PartKind::Diffusion, None)
        };
    }
    if any(&|name| name.contains("text_connector.") || name.contains("video_connector.")) {
        return of(PartKind::Connector, None);
    }
    if any(&|name| name.starts_with("visual.blocks.") || name.starts_with("vision_tower.")) {
        return of(PartKind::VisionProjector, None);
    }
    // TAE decoders are one unnamed sequence of layers.
    if any(&|name| {
        ["decoder.layers.", "decoder."].iter().any(|prefix| {
            name.strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
        })
    }) {
        return of(PartKind::TinyVae, None);
    }
    PartFileFacts::default()
}

/// The input widths of the weights outside the numbered blocks: what the
/// model's image, text and time inputs take.
fn outer_inputs(tensors: &[(String, Vec<u64>)]) -> BTreeSet<u64> {
    tensors
        .iter()
        .filter(|(name, shape)| {
            name.ends_with(".weight")
                && shape.len() >= 2
                && !name
                    .split('.')
                    .any(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        })
        .map(|(_, shape)| shape[1])
        .collect()
}

#[cfg(test)]
#[path = "part_files_tests.rs"]
pub(crate) mod tests;
