//! Model type detection from file contents.
//!
//! Analyzes file headers and content to determine:
//! - File format (GGUF, Safetensors, Pickle, ONNX)
//! - Model type (LLM, diffusion, embedding)
//! - Model family (llama, mistral, qwen3, stable-diffusion, etc.)

use crate::error::{PumasError, Result};
use crate::model_library::types::{FileFormat, ModelFamily, ModelType};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Key GGUF metadata fields for model identification.
#[derive(Debug, Default)]
struct GgufMetadata {
    /// Model architecture (e.g., "qwen3", "llama")
    architecture: Option<String>,
    /// Model name (e.g., "Qwen3 Embedding 0.6b")
    name: Option<String>,
    /// Model basename (e.g., "qwen3-embedding")
    basename: Option<String>,
    /// Model type field from GGUF (usually "model")
    model_type: Option<String>,
    /// `<arch>.decision.type` is present: llama.cpp serves the model as a
    /// decision model (`/v1/systemone`), not as a chat model.
    decision: bool,
}

/// Magic bytes for file format detection.
mod magic {
    /// GGUF format magic bytes
    pub const GGUF: &[u8; 4] = b"GGUF";
    /// GGML format magic bytes (legacy)
    pub const GGML: &[u8; 4] = b"lmgg";
    pub const GGJT: &[u8; 4] = b"ggjt";
    /// ZIP header (used by PyTorch .pt files)
    pub const ZIP: &[u8; 4] = &[0x50, 0x4B, 0x03, 0x04];
    /// Pickle protocol markers
    pub const PICKLE_V2: u8 = 0x80;
    pub const PICKLE_PROTO_MIN: u8 = 2;
    pub const PICKLE_PROTO_MAX: u8 = 5;
}

/// Result of model type identification.
#[derive(Debug, Clone)]
pub struct ModelTypeInfo {
    /// Detected file format
    pub format: FileFormat,
    /// Detected model type (LLM, diffusion, etc.)
    pub model_type: ModelType,
    /// Detected model family/architecture
    pub family: Option<ModelFamily>,
    /// Additional metadata extracted
    pub extra: HashMap<String, String>,
}

impl ModelTypeInfo {
    /// Whether the file was long enough to hold its format's header: the magic
    /// and, for GGUF, its fixed 24 bytes. It says nothing of what follows. A
    /// local import takes a shorter file and validation reports it; an acquired
    /// one is refused.
    pub(crate) fn header_was_read(&self) -> bool {
        match self.format {
            FileFormat::Unknown => false,
            FileFormat::Gguf => self.extra.contains_key("gguf_version"),
            _ => true,
        }
    }
}

impl Default for ModelTypeInfo {
    fn default() -> Self {
        Self {
            format: FileFormat::Unknown,
            model_type: ModelType::Unknown,
            family: None,
            extra: HashMap::new(),
        }
    }
}

/// Identify model type from file contents.
///
/// Reads file headers to determine:
/// 1. File format (GGUF, Safetensors, Pickle, etc.)
/// 2. Model type (LLM, diffusion)
/// 3. Model family (llama, mistral, stable-diffusion, etc.)
///
/// # Arguments
///
/// * `path` - Path to the model file
///
/// # Returns
///
/// ModelTypeInfo with detected format, type, and family.
pub fn identify_model_type(path: impl AsRef<Path>) -> Result<ModelTypeInfo> {
    let path = path.as_ref();
    let mut file = std::fs::File::open(path).map_err(|e| PumasError::io_with_path(e, path))?;
    identify_model_reader(&mut file, path)
}

/// Identify through a held descriptor. The path supplies format hints, never
/// the input bytes; the files beside it are inspected for directory context.
pub(crate) fn identify_model_reader<R: Read + Seek>(
    file: &mut R,
    path: &Path,
) -> Result<ModelTypeInfo> {
    // Read first bytes for magic detection
    let mut header = [0u8; 64];
    let bytes_read = file
        .read(&mut header)
        .map_err(|e| PumasError::io_with_path(e, path))?;

    // Check file extension as hint
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_lowercase())
        .unwrap_or_default();

    if extension == "basalt" || header[..bytes_read].starts_with(super::basalt_pack::MAGIC) {
        return super::basalt_pack::identify(file, path);
    }

    if bytes_read < 4 {
        return Ok(ModelTypeInfo::default());
    }

    // Detect format from magic bytes
    let format = detect_format(&header[..bytes_read], &extension);

    // Get detailed info based on format
    file.seek(SeekFrom::Start(0))
        .map_err(|e| PumasError::io_with_path(e, path))?;

    match format {
        FileFormat::Gguf => identify_gguf(file, path),
        FileFormat::Safetensors => identify_safetensors(file, path),
        _ => Ok(ModelTypeInfo {
            format,
            model_type: ModelType::Unknown,
            family: None,
            extra: HashMap::new(),
        }),
    }
}

/// Detect file format from magic bytes.
fn detect_format(header: &[u8], extension: &str) -> FileFormat {
    if header.len() < 4 {
        return FileFormat::Unknown;
    }

    // GGUF format
    if &header[..4] == magic::GGUF {
        return FileFormat::Gguf;
    }

    // GGML legacy formats
    if &header[..4] == magic::GGML || &header[..4] == magic::GGJT {
        return FileFormat::Ggml;
    }

    // ZIP header (PyTorch .pt files)
    if &header[..4] == magic::ZIP {
        return FileFormat::Pickle;
    }

    // Pickle protocol marker
    if header[0] == magic::PICKLE_V2
        && header.len() > 1
        && header[1] >= magic::PICKLE_PROTO_MIN
        && header[1] <= magic::PICKLE_PROTO_MAX
    {
        return FileFormat::Pickle;
    }

    // Safetensors: 8-byte little-endian header size followed by JSON starting with '{'
    if header.len() >= 16 {
        // First 8 bytes are header size (little-endian u64)
        let header_size = u64::from_le_bytes(header[..8].try_into().unwrap_or([0; 8]));
        // Check for reasonable header size and JSON opening brace
        if header_size > 0 && header_size < 100_000_000 && header[8] == b'{' {
            return FileFormat::Safetensors;
        }
    }

    // ONNX: protobuf format (less reliable detection)
    // Check for protobuf wire type markers typical in ONNX
    if extension == "onnx" {
        return FileFormat::Onnx;
    }

    // Fall back to extension-based detection
    match extension {
        "gguf" => FileFormat::Gguf,
        "ggml" | "bin" => FileFormat::Ggml,
        "safetensors" => FileFormat::Safetensors,
        "pt" | "pth" | "ckpt" => FileFormat::Pickle,
        "onnx" => FileFormat::Onnx,
        _ => FileFormat::Unknown,
    }
}

/// Identify GGUF model details.
fn identify_gguf<R: Read + Seek>(file: &mut R, path: &Path) -> Result<ModelTypeInfo> {
    // GGUF header format:
    // 0-3: magic "GGUF"
    // 4-7: version (u32, little-endian)
    // 8-15: tensor_count (u64, little-endian)
    // 16-23: metadata_kv_count (u64, little-endian)
    // Then: metadata key-value pairs

    let mut header = [0u8; 24];
    match file.read_exact(&mut header) {
        Ok(()) => {}
        // Too short for a GGUF header: malformed content, not a failed read.
        // Validation reports the unusable file; import must not fail on it.
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
            return Ok(ModelTypeInfo {
                format: FileFormat::Gguf,
                model_type: ModelType::Unknown,
                family: None,
                extra: HashMap::new(),
            });
        }
        Err(error) => return Err(PumasError::io_with_path(error, path)),
    }

    let version = u32::from_le_bytes(header[4..8].try_into().unwrap());
    let metadata_count = u64::from_le_bytes(header[16..24].try_into().unwrap());

    let mut info = ModelTypeInfo {
        format: FileFormat::Gguf,
        model_type: ModelType::Unknown, // Refined by detect_model_type_from_gguf_metadata
        family: None,
        extra: HashMap::new(),
    };

    info.extra
        .insert("gguf_version".to_string(), version.to_string());

    // Parse metadata to find architecture, name, basename, etc.
    if let Ok(metadata) = extract_gguf_key_metadata(file, metadata_count as usize) {
        // Set family from architecture (preserves version, e.g., "qwen3" not "qwen")
        if let Some(ref arch) = metadata.architecture {
            info.family = Some(ModelFamily::new(arch));
            info.extra.insert("architecture".to_string(), arch.clone());
        }

        // Store additional metadata
        if let Some(ref name) = metadata.name {
            info.extra.insert("name".to_string(), name.clone());
        }
        if let Some(ref basename) = metadata.basename {
            info.extra.insert("basename".to_string(), basename.clone());
        }

        // Detect embedding models from metadata
        info.model_type = detect_model_type_from_gguf_metadata(&metadata);
    }

    Ok(info)
}

/// Detect model type from GGUF metadata fields.
///
/// Checks architecture, name, and basename to classify the model.
/// Priority: architecture match > name/basename keywords > default to LLM.
fn detect_model_type_from_gguf_metadata(metadata: &GgufMetadata) -> ModelType {
    if metadata.decision {
        return ModelType::Decision;
    }
    // 1. Check architecture for known non-LLM types
    if let Some(ref arch) = metadata.architecture {
        let arch_lower = arch.to_lowercase();

        // Audio architectures
        if matches!(
            arch_lower.as_str(),
            "whisper"
                | "encodec"
                | "wav2vec"
                | "wav2vec2"
                | "hubert"
                | "wavlm"
                | "bark"
                | "musicgen"
                | "seamless_m4t"
        ) {
            return ModelType::Audio;
        }

        // Vision architectures
        if matches!(
            arch_lower.as_str(),
            "clip" | "vit" | "siglip" | "dinov2" | "swin" | "convnext" | "deit" | "beit"
        ) {
            return ModelType::Vision;
        }

        if matches!(
            arch_lower.as_str(),
            "mobilevlm" | "llava" | "paligemma" | "idefics" | "florence"
        ) {
            return ModelType::Vlm;
        }

        // Diffusion architectures
        if matches!(
            arch_lower.as_str(),
            "stable-diffusion"
                | "stable_diffusion"
                | "sdxl"
                | "sd3"
                | "flux"
                | "pixart"
                | "kandinsky"
        ) {
            return ModelType::Diffusion;
        }
    }

    // 2. Check explicit GGUF model type field.
    if let Some(ref model_type) = metadata.model_type {
        let model_type = model_type.to_lowercase();
        if model_type.contains("rerank") || model_type.contains("ranker") {
            return ModelType::Reranker;
        }
    }

    // 3. Check name and basename for type keywords
    let check_text = |s: &str| -> Option<ModelType> {
        let lower = s.to_lowercase();
        // Reranker
        if lower.contains("reranker") || lower.contains("re-ranker") || lower.contains("ranker") {
            return Some(ModelType::Reranker);
        }
        // Embedding
        if lower.contains("embedding") || lower.contains("embed-") {
            return Some(ModelType::Embedding);
        }
        // Audio
        if lower.contains("whisper")
            || lower.contains("tts")
            || lower.contains("speech")
            || lower.contains("audio")
            || lower.contains("bark")
            || lower.contains("musicgen")
            || lower.contains("encodec")
        {
            return Some(ModelType::Audio);
        }
        // Vision-language / multimodal
        if lower.contains("vlm")
            || lower.contains("-vl")
            || lower.contains("_vl")
            || lower.contains("llava")
            || lower.contains("florence")
            || lower.contains("paligemma")
            || lower.contains("idefics")
        {
            return Some(ModelType::Vlm);
        }
        // Vision
        if lower.contains("vision")
            || lower.contains("-vit-")
            || lower.contains("clip")
            || lower.contains("siglip")
        {
            return Some(ModelType::Vision);
        }
        // Diffusion
        if lower.contains("diffusion")
            || lower.contains("flux")
            || lower.contains("sdxl")
            || lower.contains("stable-diffusion")
            || lower.contains("unet")
        {
            return Some(ModelType::Diffusion);
        }
        None
    };

    if let Some(ref basename) = metadata.basename {
        if let Some(model_type) = check_text(basename) {
            return model_type;
        }
    }

    if let Some(ref name) = metadata.name {
        if let Some(model_type) = check_text(name) {
            return model_type;
        }
    }

    // 4. Default to LLM for GGUF files (most common use case)
    ModelType::Llm
}

/// Extract key metadata fields from GGUF for model identification.
///
/// Extracts: general.architecture, general.name, general.basename
fn extract_gguf_key_metadata<R: Read>(file: &mut R, metadata_count: usize) -> Result<GgufMetadata> {
    // GGUF string format: length (u64) + bytes
    // GGUF metadata KV: key_string + value_type (u32) + value

    let mut metadata = GgufMetadata::default();
    let target_keys = [
        "general.architecture",
        "general.name",
        "general.basename",
        "general.type",
    ];

    // Every model key is read: the loop ends at the first tokenizer key, at
    // the declared count, or where the bytes end.
    for _ in 0..metadata_count {
        // Read key
        let key = match read_gguf_string(file) {
            Ok(k) => k,
            Err(_) => break,
        };

        // Model keys precede the (large) tokenizer arrays.
        if key.starts_with("tokenizer.") {
            break;
        }
        if key.ends_with(".decision.type") {
            metadata.decision = true;
        }

        // Read value type
        let mut type_buf = [0u8; 4];
        if file.read_exact(&mut type_buf).is_err() {
            break;
        }
        let value_type = u32::from_le_bytes(type_buf);

        // Check if this is a key we want (string type = 8)
        if target_keys.contains(&key.as_str()) && value_type == 8 {
            if let Ok(value) = read_gguf_string(file) {
                match key.as_str() {
                    "general.architecture" => metadata.architecture = Some(value),
                    "general.name" => metadata.name = Some(value),
                    "general.basename" => metadata.basename = Some(value),
                    "general.type" => metadata.model_type = Some(value),
                    _ => {}
                }
            }
        } else {
            // Skip this value based on type
            if skip_gguf_value(file, value_type).is_err() {
                break;
            }
        }
    }

    Ok(metadata)
}

/// Read a GGUF string (length-prefixed).
fn read_gguf_string<R: Read>(file: &mut R) -> Result<String> {
    let mut len_buf = [0u8; 8];
    file.read_exact(&mut len_buf)?;
    let len = u64::from_le_bytes(len_buf) as usize;

    if len > 1024 * 1024 {
        return Err(PumasError::Other("GGUF string too long".into()));
    }

    let mut buf = vec![0u8; len];
    file.read_exact(&mut buf)?;

    String::from_utf8(buf).map_err(|_| PumasError::Other("Invalid UTF-8 in GGUF string".into()))
}

/// Skip a GGUF value based on its type.
fn skip_gguf_value<R: Read>(file: &mut R, value_type: u32) -> Result<()> {
    skip_gguf_value_impl(file, value_type, 0)
}

/// Skip a GGUF value with depth tracking to prevent stack overflow on nested arrays.
fn skip_gguf_value_impl<R: Read>(file: &mut R, value_type: u32, depth: usize) -> Result<()> {
    // Prevent stack overflow on deeply nested or malformed files
    if depth > 10 {
        return Err(PumasError::Other("GGUF array nesting too deep".into()));
    }

    let skip_bytes = match value_type {
        0 => 1, // uint8
        1 => 1, // int8
        2 => 2, // uint16
        3 => 2, // int16
        4 => 4, // uint32
        5 => 4, // int32
        6 => 4, // float32
        7 => 1, // bool
        8 => {
            // string
            let mut len_buf = [0u8; 8];
            file.read_exact(&mut len_buf)?;
            u64::from_le_bytes(len_buf) as usize
        }
        9 => {
            // array - properly skip all elements
            let mut type_buf = [0u8; 4];
            file.read_exact(&mut type_buf)?;
            let array_type = u32::from_le_bytes(type_buf);

            let mut len_buf = [0u8; 8];
            file.read_exact(&mut len_buf)?;
            let array_len = u64::from_le_bytes(len_buf) as usize;

            // Skip each element in the array
            for _ in 0..array_len {
                skip_gguf_value_impl(file, array_type, depth + 1)?;
            }
            return Ok(());
        }
        10 => 8, // uint64
        11 => 8, // int64
        12 => 8, // float64
        _ => return Err(PumasError::Other("Unknown GGUF type".into())),
    };

    let mut skip_buf = vec![0u8; skip_bytes];
    file.read_exact(&mut skip_buf)?;

    Ok(())
}

/// Identify safetensors model details.
fn identify_safetensors<R: Read + Seek>(file: &mut R, path: &Path) -> Result<ModelTypeInfo> {
    // Safetensors format:
    // 0-7: header size (u64, little-endian)
    // 8+: JSON header with tensor metadata

    let mut size_buf = [0u8; 8];
    file.read_exact(&mut size_buf)
        .map_err(|e| PumasError::io_with_path(e, path))?;
    let header_size = u64::from_le_bytes(size_buf) as usize;

    if header_size > 100_000_000 {
        return Err(PumasError::Other("Safetensors header too large".into()));
    }

    // Read JSON header
    let mut header_buf = vec![0u8; header_size];
    file.read_exact(&mut header_buf)
        .map_err(|e| PumasError::io_with_path(e, path))?;

    let header_str = String::from_utf8_lossy(&header_buf);

    // Parse to get tensor names
    let header: serde_json::Value = serde_json::from_str(&header_str)?;

    // Analyze tensor names to determine model type
    let (mut model_type, family) = analyze_tensor_names(&header);

    // Check directory context for embedding indicators
    // This catches embedding models that don't have distinctive tensor patterns
    if model_type != ModelType::Embedding && is_embedding_from_context(path) {
        model_type = ModelType::Embedding;
    }

    // Check directory context for audio indicators.
    // Audio models often reuse transformer or diffusion architectures, so we check
    // for all types except Audio (already correct) and Embedding (has its own context).
    if model_type != ModelType::Audio
        && model_type != ModelType::Embedding
        && is_audio_from_context(path)
    {
        model_type = ModelType::Audio;
    }

    // Promote LLM-like tensor layouts with explicit multimodal config into VLM.
    if model_type == ModelType::Llm && is_vlm_from_context(path) {
        model_type = ModelType::Vlm;
    } else if (model_type == ModelType::Unknown || model_type == ModelType::Diffusion)
        && is_vision_from_context(path)
    {
        model_type = ModelType::Vision;
    }

    Ok(ModelTypeInfo {
        format: FileFormat::Safetensors,
        model_type,
        family,
        extra: HashMap::new(),
    })
}

/// Check directory context for embedding model indicators.
///
/// This supplements tensor analysis by checking:
/// 1. Presence of sentence_transformers config file
/// 2. Model path/name containing "embedding"
fn is_embedding_from_context(path: &Path) -> bool {
    // Check parent directory for sentence_transformers config
    if let Some(parent) = path.parent() {
        let sentence_transformers_config = parent.join("config_sentence_transformers.json");
        if sentence_transformers_config.exists() {
            return true;
        }
    }

    // Check if path contains "embedding" indicator
    let path_str = path.to_string_lossy().to_lowercase();
    if path_str.contains("embedding") || path_str.contains("embed-") {
        return true;
    }

    false
}

/// Check directory context for audio model indicators.
///
/// This supplements tensor analysis by checking the parent directory's
/// `config.json` for audio-specific metadata fields.
fn is_audio_from_context(path: &Path) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };

    let config_path = parent.join("config.json");
    let config_str = match std::fs::read_to_string(&config_path) {
        Ok(s) => s,
        Err(_) => return false,
    };

    let config: serde_json::Value = match serde_json::from_str(&config_str) {
        Ok(v) => v,
        Err(_) => return false,
    };

    // Check for audio-specific config fields
    if config.get("sample_rate").is_some()
        || config.get("audio_channels").is_some()
        || config.get("num_audio_channels").is_some()
        || config.get("audio_encoder").is_some()
        || config.get("mel_channels").is_some()
    {
        return true;
    }

    // Check model_type field for audio-related values
    if let Some(model_type) = config.get("model_type").and_then(|v| v.as_str()) {
        let lower = model_type.to_lowercase();
        if lower.contains("audio")
            || lower.contains("speech")
            || lower.contains("whisper")
            || lower.contains("musicgen")
            || lower.contains("encodec")
            || lower.contains("bark")
        {
            return true;
        }
    }

    // Check preprocessor_config.json for audio feature extractors
    let preproc_path = parent.join("preprocessor_config.json");
    if let Ok(preproc_str) = std::fs::read_to_string(&preproc_path) {
        if let Ok(preproc) = serde_json::from_str::<serde_json::Value>(&preproc_str) {
            if let Some(fe_type) = preproc
                .get("feature_extractor_type")
                .and_then(|v| v.as_str())
            {
                let lower = fe_type.to_lowercase();
                if lower.contains("whisper") || lower.contains("wav2vec") || lower.contains("audio")
                {
                    return true;
                }
            }
        }
    }

    false
}

/// Check directory context for vision model indicators.
///
/// This supplements tensor analysis by checking the parent directory's
/// `config.json` for vision-specific metadata fields.
fn is_vlm_from_context(path: &Path) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };

    let config_path = parent.join("config.json");
    let config_str = match std::fs::read_to_string(&config_path) {
        Ok(s) => s,
        Err(_) => return false,
    };

    let config: serde_json::Value = match serde_json::from_str(&config_str) {
        Ok(v) => v,
        Err(_) => return false,
    };

    let has_multimodal_tokens = config.get("image_token_id").is_some()
        || config.get("video_token_id").is_some()
        || config.get("vision_start_token_id").is_some()
        || config.get("vision_end_token_id").is_some();
    let has_dual_config =
        config.get("vision_config").is_some() && config.get("text_config").is_some();

    let architecture_looks_vlm = config
        .get("architectures")
        .and_then(|value| value.as_array())
        .into_iter()
        .flatten()
        .filter_map(|value| value.as_str())
        .any(|value| {
            let lower = value.to_lowercase();
            lower.contains("florence")
                || lower.contains("paligemma")
                || lower.contains("idefics")
                || lower.contains("blip")
                || lower.contains("llava")
                || lower.contains("vlm")
                || lower.contains("_vl")
                || lower.contains("visionencoderdecoder")
        });

    has_multimodal_tokens || has_dual_config || architecture_looks_vlm
}

/// Check directory context for vision model indicators.
///
/// This supplements tensor analysis by checking the parent directory's
/// `config.json` for vision-specific metadata fields.
fn is_vision_from_context(path: &Path) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };

    let config_path = parent.join("config.json");
    let config_str = match std::fs::read_to_string(&config_path) {
        Ok(s) => s,
        Err(_) => return false,
    };

    let config: serde_json::Value = match serde_json::from_str(&config_str) {
        Ok(v) => v,
        Err(_) => return false,
    };

    // Check for vision-specific config fields
    if config.get("image_size").is_some()
        || config.get("patch_size").is_some()
        || config.get("vision_config").is_some()
    {
        return true;
    }

    // Check model_type field for vision-related values
    if let Some(model_type) = config.get("model_type").and_then(|v| v.as_str()) {
        let lower = model_type.to_lowercase();
        if lower.contains("vit")
            || lower.contains("clip")
            || lower.contains("siglip")
            || lower.contains("swin")
            || lower.contains("dinov2")
            || lower.contains("convnext")
            || lower.contains("segformer")
        {
            return true;
        }
    }

    false
}

/// Analyze tensor names to determine model type and family.
fn analyze_tensor_names(header: &serde_json::Value) -> (ModelType, Option<ModelFamily>) {
    let Some(obj) = header.as_object() else {
        return (ModelType::Unknown, None);
    };

    // Collect all tensor keys
    let tensor_names: Vec<&str> = obj.keys().map(|s| s.as_str()).collect();

    // Count indicators for each type
    let mut llm_indicators = 0;
    let mut diffusion_indicators = 0;
    let mut embedding_indicators = 0;
    let mut audio_indicators = 0;
    let mut vision_indicators = 0;
    let mut has_lm_head = false;

    // LLM patterns (transformer architecture, but also used by embedding models)
    let llm_patterns = [
        "self_attn",
        "embed_tokens",
        "model.layers.",
        "transformer.h.",
        "attention.wq",
        "attention.wk",
        "attention.wv",
        "feed_forward",
        "mlp.gate",
        "mlp.up",
        "mlp.down",
        "rotary_emb",
    ];

    // Diffusion patterns
    let diffusion_patterns = [
        "down_blocks",
        "up_blocks",
        "mid_block",
        "time_embedding",
        "conv_in",
        "conv_out",
        "unet",
        "vae",
        "text_encoder",
        "controlnet",
        "diffusion_model",
        // Autoencoder (VAE) layouts: the original `encoder.down.N` /
        // `decoder.up.N` naming and the latent quantization convolutions.
        "encoder.down.",
        "decoder.up.",
        "encoder.mid.",
        "decoder.mid.",
        "quant_conv",
    ];

    // Embedding-specific patterns (pooling, sentence transformers, etc.)
    let embedding_patterns = ["pooler", "sentence_", "dense_layer", "projection"];

    // Audio patterns (speech, music, audio processing). A speech encoder's
    // convolution stem is counted separately (`is_speech_encoder_conv_stem`).
    let audio_patterns = [
        "mel_",
        "audio_encoder",
        "spectrogram",
        "feature_projection",
        "masked_spec_embed",
        "codec",
    ];

    // Vision patterns (image classification, segmentation, detection)
    let vision_patterns = [
        "vision_model",
        "visual.",
        "patch_embed",
        "cls_token",
        "visual_projection",
        "image_encoder",
    ];

    for name in &tensor_names {
        let lower = name.to_lowercase();

        // Check for lm_head specifically (indicates text generation, not embedding)
        if lower.contains("lm_head") {
            has_lm_head = true;
            llm_indicators += 1;
        }

        for pattern in llm_patterns {
            if lower.contains(pattern) {
                llm_indicators += 1;
            }
        }

        for pattern in diffusion_patterns {
            if lower.contains(pattern) {
                diffusion_indicators += 1;
            }
        }

        for pattern in embedding_patterns {
            if lower.contains(pattern) {
                embedding_indicators += 1;
            }
        }

        for pattern in audio_patterns {
            if lower.contains(pattern) {
                audio_indicators += 1;
            }
        }
        if is_speech_encoder_conv_stem(&lower) {
            audio_indicators += 1;
        }

        for pattern in vision_patterns {
            if lower.contains(pattern) {
                vision_indicators += 1;
            }
        }
    }

    // Determine type based on indicators.
    // Priority: audio > vlm > vision > diffusion > embedding > llm > unknown.
    // Audio, VLM, and vision take higher priority because these models often
    // reuse transformer layers that would otherwise trigger LLM detection.
    let model_type = if audio_indicators > 3 {
        ModelType::Audio
    } else if vision_indicators > 3 && has_lm_head {
        ModelType::Vlm
    } else if vision_indicators > 3 {
        ModelType::Vision
    } else if diffusion_indicators > llm_indicators && diffusion_indicators > 5 {
        ModelType::Diffusion
    } else if llm_indicators > 5 {
        // Transformer-based model - is it LLM or embedding?
        if !has_lm_head && embedding_indicators > 0 {
            // Has transformer layers but no lm_head and has embedding patterns
            ModelType::Embedding
        } else if has_lm_head {
            ModelType::Llm
        } else {
            // Has transformer layers but no clear indicator - default to LLM
            // since embedding models typically have explicit pooling layers
            ModelType::Llm
        }
    } else {
        ModelType::Unknown
    };

    // Try to detect family
    let family = detect_family_from_tensors(&tensor_names, model_type);

    (model_type, family)
}

/// Whether a (lowercased) tensor name belongs to a speech encoder's
/// convolution stem over audio features: `encoder.conv1`, `encoder.conv2`,
/// ..., or `encoder.conv.conv_layers.N`. An autoencoder's
/// `encoder.conv_in`/`conv_out`/`conv_norm_out` (`encoder.conv_...`) is not
/// one.
fn is_speech_encoder_conv_stem(name: &str) -> bool {
    const STEM: &str = "encoder.conv";
    name.match_indices(STEM)
        .any(|(at, _)| !name[at + STEM.len()..].starts_with('_'))
}

/// Detect model family from tensor names.
fn detect_family_from_tensors(tensor_names: &[&str], model_type: ModelType) -> Option<ModelFamily> {
    let names_str = tensor_names.join(" ").to_lowercase();

    match model_type {
        ModelType::Llm | ModelType::Embedding | ModelType::Vlm => {
            // Check for specific LLM/embedding architectures
            // These patterns work for both LLMs and embedding models based on the same architecture
            if names_str.contains("mistral") {
                Some(ModelFamily::new(ModelFamily::MISTRAL))
            } else if names_str.contains("gemma") {
                Some(ModelFamily::new(ModelFamily::GEMMA))
            } else if names_str.contains("phi") {
                Some(ModelFamily::new(ModelFamily::PHI))
            } else if names_str.contains("qwen") {
                Some(ModelFamily::new(ModelFamily::QWEN))
            } else if names_str.contains("falcon") {
                Some(ModelFamily::new(ModelFamily::FALCON))
            } else if names_str.contains("bert") {
                Some(ModelFamily::new("bert"))
            } else if names_str.contains("llama") || names_str.contains("rotary") {
                Some(ModelFamily::new(ModelFamily::LLAMA))
            } else {
                None
            }
        }
        ModelType::Diffusion => {
            if names_str.contains("sdxl") || names_str.contains("sd_xl") {
                Some(ModelFamily::new(ModelFamily::SDXL))
            } else if names_str.contains("flux") {
                Some(ModelFamily::new(ModelFamily::FLUX))
            } else if names_str.contains("kolors") {
                Some(ModelFamily::new(ModelFamily::KOLORS))
            } else if names_str.contains("pixart") {
                Some(ModelFamily::new(ModelFamily::PIXART))
            } else if names_str.contains("stable_diffusion") || names_str.contains("unet") {
                Some(ModelFamily::new(ModelFamily::STABLE_DIFFUSION))
            } else {
                None
            }
        }
        ModelType::Audio => {
            if names_str.contains("whisper") {
                Some(ModelFamily::new(ModelFamily::WHISPER))
            } else if names_str.contains("encodec") || names_str.contains("codec") {
                Some(ModelFamily::new(ModelFamily::ENCODEC))
            } else if names_str.contains("musicgen") {
                Some(ModelFamily::new(ModelFamily::MUSICGEN))
            } else if names_str.contains("bark") {
                Some(ModelFamily::new(ModelFamily::BARK))
            } else if names_str.contains("wav2vec") {
                Some(ModelFamily::new(ModelFamily::WAV2VEC))
            } else {
                None
            }
        }
        ModelType::Vision => {
            if names_str.contains("clip") {
                Some(ModelFamily::new(ModelFamily::CLIP))
            } else if names_str.contains("siglip") {
                Some(ModelFamily::new(ModelFamily::SIGLIP))
            } else if names_str.contains("vit") || names_str.contains("patch_embed") {
                Some(ModelFamily::new(ModelFamily::VIT))
            } else if names_str.contains("dinov2") {
                Some(ModelFamily::new(ModelFamily::DINOV2))
            } else if names_str.contains("swin") {
                Some(ModelFamily::new(ModelFamily::SWIN))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Extract full GGUF metadata as a map.
///
/// This is more expensive than just getting architecture but
/// provides all available metadata.
pub fn extract_gguf_metadata(path: impl AsRef<Path>) -> Result<HashMap<String, String>> {
    let path = path.as_ref();
    let mut file = std::fs::File::open(path).map_err(|e| PumasError::io_with_path(e, path))?;

    let mut header = [0u8; 24];
    file.read_exact(&mut header)
        .map_err(|e| PumasError::io_with_path(e, path))?;

    if &header[..4] != magic::GGUF {
        return Err(PumasError::InvalidFileType {
            expected: "GGUF".to_string(),
            actual: "unknown".to_string(),
        });
    }

    let metadata_count = u64::from_le_bytes(header[16..24].try_into().unwrap()) as usize;

    let mut metadata = HashMap::new();

    // Limit iterations to prevent infinite loops
    for _ in 0..std::cmp::min(metadata_count, 1000) {
        let key = match read_gguf_string(&mut file) {
            Ok(k) => k,
            Err(_) => break,
        };

        let mut type_buf = [0u8; 4];
        if file.read_exact(&mut type_buf).is_err() {
            break;
        }
        let value_type = u32::from_le_bytes(type_buf);

        // Only extract string values for now
        if value_type == 8 {
            if let Ok(value) = read_gguf_string(&mut file) {
                metadata.insert(key, value);
            }
        } else if skip_gguf_value(&mut file, value_type).is_err() {
            break;
        }
    }

    Ok(metadata)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tensors(names: &[&str]) -> serde_json::Value {
        serde_json::Value::Object(
            names
                .iter()
                .map(|name| {
                    (
                        name.to_string(),
                        serde_json::json!({"dtype": "F32", "shape": [1], "data_offsets": [0, 4]}),
                    )
                })
                .collect(),
        )
    }

    #[test]
    fn an_autoencoder_is_image_generation_not_audio() {
        // A FLUX.2-style VAE: `encoder.conv_in`/`conv_out` once matched the
        // speech-encoder stem pattern and made it audio.
        let mut names = vec![
            "encoder.conv_in.weight",
            "encoder.conv_in.bias",
            "encoder.conv_out.weight",
            "encoder.conv_out.bias",
            "encoder.norm_out.weight",
            "decoder.conv_in.weight",
            "decoder.conv_in.bias",
            "decoder.conv_out.weight",
            "decoder.conv_out.bias",
        ];
        for block in [
            "encoder.down.0.block.0.conv1.weight",
            "encoder.down.0.block.0.conv2.weight",
            "encoder.down.1.block.0.conv1.weight",
            "encoder.mid.attn_1.q.weight",
            "encoder.mid.block_1.conv1.weight",
            "decoder.mid.attn_1.q.weight",
            "decoder.up.0.block.0.conv1.weight",
            "decoder.up.1.block.0.conv1.weight",
            "decoder.up.2.block.0.conv1.weight",
        ] {
            names.push(block);
        }
        assert_eq!(
            analyze_tensor_names(&tensors(&names)).0,
            ModelType::Diffusion
        );
        // A diffusers-layout VAE as well.
        let diffusers = [
            "encoder.conv_in.weight",
            "encoder.conv_in.bias",
            "encoder.conv_out.weight",
            "encoder.conv_out.bias",
            "encoder.down_blocks.0.resnets.0.conv1.weight",
            "encoder.mid_block.attentions.0.to_q.weight",
            "decoder.up_blocks.0.resnets.0.conv1.weight",
            "decoder.mid_block.resnets.0.conv1.weight",
            "quant_conv.weight",
            "post_quant_conv.weight",
        ];
        assert_eq!(
            analyze_tensor_names(&tensors(&diffusers)).0,
            ModelType::Diffusion
        );
    }

    #[test]
    fn a_speech_encoder_stays_audio() {
        let whisper = [
            "model.encoder.conv1.weight",
            "model.encoder.conv1.bias",
            "model.encoder.conv2.weight",
            "model.encoder.conv2.bias",
            "model.encoder.embed_positions.weight",
            "model.decoder.embed_tokens.weight",
        ];
        assert_eq!(analyze_tensor_names(&tensors(&whisper)).0, ModelType::Audio);

        // A stem of stacked 1-D convolutions (Speech2Text layout).
        let conv_layers = [
            "model.encoder.conv.conv_layers.0.weight",
            "model.encoder.conv.conv_layers.0.bias",
            "model.encoder.conv.conv_layers.1.weight",
            "model.encoder.conv.conv_layers.1.bias",
            "model.encoder.embed_positions.weights",
            "model.decoder.embed_tokens.weight",
        ];
        assert_eq!(
            analyze_tensor_names(&tensors(&conv_layers)).0,
            ModelType::Audio
        );

        // A three-convolution stem whose first convolution has no bias
        // (Moonshine layout), ahead of a decoder whose attention and MLP
        // tensors would otherwise read as an LLM.
        let mut three_convs = vec![
            "model.encoder.conv1.weight",
            "model.encoder.conv2.weight",
            "model.encoder.conv2.bias",
            "model.encoder.conv3.weight",
            "model.encoder.conv3.bias",
            "model.encoder.groupnorm.weight",
            "model.decoder.embed_tokens.weight",
            "proj_out.weight",
        ];
        for layer in [
            "model.decoder.layers.0.self_attn.q_proj.weight",
            "model.decoder.layers.0.self_attn.k_proj.weight",
            "model.decoder.layers.0.encoder_attn.q_proj.weight",
            "model.decoder.layers.0.mlp.fc1.weight",
            "model.decoder.layers.1.self_attn.q_proj.weight",
            "model.decoder.layers.1.mlp.fc1.weight",
        ] {
            three_convs.push(layer);
        }
        assert_eq!(
            analyze_tensor_names(&tensors(&three_convs)).0,
            ModelType::Audio
        );
    }

    #[test]
    fn a_speech_conv_stem_is_told_from_an_autoencoder_stem() {
        for stem in [
            "model.encoder.conv1.weight",
            "encoder.conv2.bias",
            "model.encoder.conv.conv_layers.0.weight",
        ] {
            assert!(is_speech_encoder_conv_stem(stem), "{stem}");
        }
        for not_stem in [
            "encoder.conv_in.weight",
            "encoder.conv_out.bias",
            "encoder.conv_norm_out.weight",
            "encoder.down.0.block.0.conv1.weight",
        ] {
            assert!(!is_speech_encoder_conv_stem(not_stem), "{not_stem}");
        }
    }

    #[test]
    fn truncated_gguf_is_identified_as_unknown_not_an_io_failure() {
        // A .gguf too short for its header (here, no GGUF magic at all) is
        // malformed content; identification must not fail the import.
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("weights.gguf");
        std::fs::write(&path, b"retained artifact").unwrap();
        let info = identify_model_type(&path).unwrap();
        assert_eq!(info.format, FileFormat::Gguf);
        assert_eq!(info.model_type, ModelType::Unknown);
        std::fs::write(&path, b"GGUF\x03\x00\x00\x00").unwrap();
        assert_eq!(
            identify_model_type(&path).unwrap().model_type,
            ModelType::Unknown
        );
    }

    #[test]
    fn test_detect_format_safetensors() {
        // Valid safetensors header: 8 byte size + JSON
        let header: Vec<u8> = {
            let json = b"{}";
            let size = json.len() as u64;
            let mut h = size.to_le_bytes().to_vec();
            h.extend_from_slice(json);
            h
        };
        assert_eq!(
            detect_format(&header, "safetensors"),
            FileFormat::Safetensors
        );
    }

    #[test]
    fn test_detect_format_gguf() {
        let mut header = vec![0u8; 64];
        header[..4].copy_from_slice(magic::GGUF);
        assert_eq!(detect_format(&header, "gguf"), FileFormat::Gguf);
    }

    #[test]
    fn test_detect_format_zip() {
        let mut header = vec![0u8; 64];
        header[..4].copy_from_slice(magic::ZIP);
        assert_eq!(detect_format(&header, "pt"), FileFormat::Pickle);
    }

    #[test]
    fn test_detect_format_extension_fallback() {
        let header = vec![0u8; 64];
        assert_eq!(detect_format(&header, "onnx"), FileFormat::Onnx);
        assert_eq!(detect_format(&header, "gguf"), FileFormat::Gguf);
    }

    #[test]
    fn test_model_type_info_default() {
        let info = ModelTypeInfo::default();
        assert_eq!(info.format, FileFormat::Unknown);
        assert_eq!(info.model_type, ModelType::Unknown);
        assert!(info.family.is_none());
    }

    #[test]
    fn test_detect_gguf_reranker_from_name() {
        let metadata = GgufMetadata {
            architecture: Some("qwen3".to_string()),
            name: Some("Qwen3-Reranker-4B".to_string()),
            basename: Some("qwen3-reranker-4b".to_string()),
            model_type: Some("model".to_string()),
            decision: false,
        };
        assert_eq!(
            detect_model_type_from_gguf_metadata(&metadata),
            ModelType::Reranker
        );
    }

    /// A GGUF header carrying string keys, as llama.cpp writes them.
    fn gguf_with_string_keys(keys: &[(&str, &str)]) -> Vec<u8> {
        crate::model_library::test_gguf_with_string_keys(keys, 0)
    }

    #[test]
    fn gguf_decision_head_identifies_a_decision_model() {
        // Kev and Laya declare `<arch>.decision.type` after their general keys.
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("Kev-4B-Q8_0.gguf");
        std::fs::write(
            &path,
            gguf_with_string_keys(&[
                ("general.architecture", "qwen35"),
                ("general.type", "model"),
                ("general.name", "Kev 4B"),
                ("general.basename", "kev"),
                ("qwen35.decision.type", "kev"),
            ]),
        )
        .unwrap();
        assert_eq!(
            identify_model_type(&path).unwrap().model_type,
            ModelType::Decision
        );

        std::fs::write(
            &path,
            gguf_with_string_keys(&[
                ("general.architecture", "qwen35"),
                ("general.name", "Qwen3.5 4B"),
            ]),
        )
        .unwrap();
        assert_eq!(
            identify_model_type(&path).unwrap().model_type,
            ModelType::Llm
        );
    }
}
