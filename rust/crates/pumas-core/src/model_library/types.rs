//! Model library types and data structures.
//!
//! These types match the Python TypedDict definitions and TypeScript interfaces
//! for API compatibility.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

// Re-export model types from models module
pub use crate::models::{
    BundleFormat, DetectedFileType, DownloadOption, DownloadStatus, ExternalDiffusersImportSpec,
    FileGroup, FtsSearchModel, HuggingFaceEvidence, HuggingFaceModel, ImportPathCandidate,
    ImportPathCandidateKind, ImportPathClassification, ImportPathClassificationKind, ImportStage,
    MatchMethod, ModelData, ModelDownloadProgress, ModelFileInfo, ModelHashes, ModelImportResult,
    ModelImportSpec, ModelMetadata, ModelOverrides, SecurityTier,
};

/// What a person uses a model for. This is library metadata: it groups models
/// for display and never decides where a model is stored or what it is called.
/// Inputs and outputs beyond the primary use are recorded as modalities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum ModelType {
    /// Large Language Model (text generation)
    Llm,
    /// Vision-language model (image/video + text understanding or generation)
    Vlm,
    /// Reranker model (text ranking / relevance scoring)
    Reranker,
    /// Decision/evaluation model: answers choice, score or yes/no questions
    /// with probabilities (for example llama.cpp decision models, classifiers)
    Decision,
    /// Diffusion model (image generation)
    Diffusion,
    /// Video generation model (text/image/video in, video out)
    Video,
    /// Embedding model (text/image embeddings for similarity, retrieval, etc.)
    Embedding,
    /// Audio model
    Audio,
    /// Vision model
    Vision,
    /// Unknown type
    Unknown,
}

impl ModelType {
    /// Every category, in library display order. The single list other
    /// checks (metadata validation, RPC admission) derive from.
    pub const ALL: [ModelType; 10] = [
        ModelType::Llm,
        ModelType::Vlm,
        ModelType::Decision,
        ModelType::Embedding,
        ModelType::Reranker,
        ModelType::Diffusion,
        ModelType::Video,
        ModelType::Audio,
        ModelType::Vision,
        ModelType::Unknown,
    ];

    /// The category with exactly this canonical name. Unlike `FromStr`, it
    /// never maps HF task tags.
    pub fn from_canonical(value: &str) -> Option<ModelType> {
        Self::ALL
            .into_iter()
            .find(|category| category.as_str() == value)
    }

    /// Return the canonical lowercase string for this model type.
    pub fn as_str(&self) -> &'static str {
        match self {
            ModelType::Llm => "llm",
            ModelType::Vlm => "vlm",
            ModelType::Reranker => "reranker",
            ModelType::Decision => "decision",
            ModelType::Diffusion => "diffusion",
            ModelType::Video => "video",
            ModelType::Embedding => "embedding",
            ModelType::Audio => "audio",
            ModelType::Vision => "vision",
            ModelType::Unknown => "unknown",
        }
    }

    /// Map a HuggingFace pipeline_tag to our ModelType enum.
    ///
    /// This is the canonical mapping from HuggingFace's task taxonomy
    /// to our internal model type categorization.
    pub fn from_pipeline_tag(pipeline_tag: &str) -> Self {
        match pipeline_tag.to_lowercase().as_str() {
            // Text generation (LLMs)
            "text-generation"
            | "text2text-generation"
            | "question-answering"
            | "token-classification"
            | "fill-mask"
            | "translation"
            | "summarization"
            | "conversational" => ModelType::Llm,

            // Reranker / ranking
            "text-ranking" => ModelType::Reranker,

            // Decision / evaluation: label, score or yes/no answers
            "text-classification" | "zero-shot-classification" => ModelType::Decision,

            // Diffusion / image generation
            "text-to-image"
            | "image-to-image"
            | "unconditional-image-generation"
            | "image-inpainting"
            | "text-to-3d"
            | "image-to-3d" => ModelType::Diffusion,

            // Video generation: the output is video, whatever else goes in or out
            "text-to-video" | "image-to-video" | "video-to-video" | "image-text-to-video" => {
                ModelType::Video
            }

            // Audio
            "text-to-audio"
            | "text-to-speech"
            | "automatic-speech-recognition"
            | "audio-classification"
            | "audio-to-audio"
            | "voice-activity-detection" => ModelType::Audio,

            // Vision
            "image-classification"
            | "image-segmentation"
            | "object-detection"
            | "mask-generation"
            | "zero-shot-image-classification"
            | "depth-estimation"
            | "image-feature-extraction"
            | "zero-shot-object-detection"
            | "video-classification" => ModelType::Vision,

            // Vision-language / multimodal
            "image-to-text"
            | "image-text-to-text"
            | "visual-question-answering"
            | "document-question-answering"
            | "video-text-to-text" => ModelType::Vlm,

            // Embedding
            "feature-extraction" | "sentence-similarity" => ModelType::Embedding,

            _ => ModelType::Unknown,
        }
    }
}

impl std::str::FromStr for ModelType {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "llm" => Ok(ModelType::Llm),
            "vlm" => Ok(ModelType::Vlm),
            "reranker" => Ok(ModelType::Reranker),
            "decision" => Ok(ModelType::Decision),
            "diffusion" => Ok(ModelType::Diffusion),
            "video" => Ok(ModelType::Video),
            "embedding" => Ok(ModelType::Embedding),
            "audio" => Ok(ModelType::Audio),
            "vision" => Ok(ModelType::Vision),
            "unknown" => Ok(ModelType::Unknown),
            // Fall through to pipeline_tag mapping for HF task strings
            other => Ok(ModelType::from_pipeline_tag(other)),
        }
    }
}

/// Model subtype for finer categorization.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelSubtype {
    /// Full model checkpoint
    Checkpoints,
    /// LoRA adapter
    Loras,
    /// VAE encoder/decoder
    Vae,
    /// ControlNet
    Controlnet,
    /// Text embeddings
    Embeddings,
    /// Upscaler model
    Upscale,
    /// CLIP text encoder
    Clip,
    /// T5 encoder
    T5,
    /// Other/unknown subtype
    Other(String),
}

impl ModelSubtype {
    /// Return the canonical lowercase string for this subtype.
    pub fn as_str(&self) -> &str {
        match self {
            ModelSubtype::Checkpoints => "checkpoints",
            ModelSubtype::Loras => "loras",
            ModelSubtype::Vae => "vae",
            ModelSubtype::Controlnet => "controlnet",
            ModelSubtype::Embeddings => "embeddings",
            ModelSubtype::Upscale => "upscale",
            ModelSubtype::Clip => "clip",
            ModelSubtype::T5 => "t5",
            ModelSubtype::Other(s) => s,
        }
    }
}

impl std::str::FromStr for ModelSubtype {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "checkpoints" | "checkpoint" => Ok(ModelSubtype::Checkpoints),
            "loras" | "lora" => Ok(ModelSubtype::Loras),
            "vae" => Ok(ModelSubtype::Vae),
            "controlnet" => Ok(ModelSubtype::Controlnet),
            "embeddings" | "embedding" => Ok(ModelSubtype::Embeddings),
            "upscale" | "upscaler" | "upscalers" => Ok(ModelSubtype::Upscale),
            "clip" => Ok(ModelSubtype::Clip),
            "t5" => Ok(ModelSubtype::T5),
            other => Ok(ModelSubtype::Other(other.to_string())),
        }
    }
}

/// Model family (architecture).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ModelFamily(pub String);

impl ModelFamily {
    // Common LLM families
    pub const LLAMA: &'static str = "llama";
    pub const MISTRAL: &'static str = "mistral";
    pub const GEMMA: &'static str = "gemma";
    pub const PHI: &'static str = "phi";
    pub const QWEN: &'static str = "qwen";
    pub const FALCON: &'static str = "falcon";
    pub const DEEPSEEK: &'static str = "deepseek";
    pub const COMMAND: &'static str = "command";

    // Common diffusion families
    pub const STABLE_DIFFUSION: &'static str = "stable-diffusion";
    pub const SDXL: &'static str = "sdxl";
    pub const FLUX: &'static str = "flux";
    pub const KOLORS: &'static str = "kolors";
    pub const PIXART: &'static str = "pixart";

    // Common audio families
    pub const WHISPER: &'static str = "whisper";
    pub const ENCODEC: &'static str = "encodec";
    pub const BARK: &'static str = "bark";
    pub const MUSICGEN: &'static str = "musicgen";
    pub const WAV2VEC: &'static str = "wav2vec";

    // Common vision families
    pub const CLIP: &'static str = "clip";
    pub const SIGLIP: &'static str = "siglip";
    pub const VIT: &'static str = "vit";
    pub const DINOV2: &'static str = "dinov2";
    pub const SWIN: &'static str = "swin";

    /// Create a new model family, normalizing the name to lowercase.
    pub fn new(name: impl Into<String>) -> Self {
        ModelFamily(name.into().to_lowercase())
    }

    /// Return the lowercase family name.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for ModelFamily {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// HuggingFace metadata lookup result.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct HfMetadataResult {
    /// HuggingFace repository ID (e.g., "TheBloke/Llama-2-7B-GGUF")
    pub repo_id: String,
    /// Official model name
    #[serde(default)]
    pub official_name: Option<String>,
    /// Model family/architecture
    #[serde(default)]
    pub family: Option<String>,
    /// Model type (llm, diffusion)
    #[serde(default)]
    pub model_type: Option<String>,
    /// Model subtype
    #[serde(default)]
    pub subtype: Option<String>,
    /// Variant (e.g., "7B", "13B")
    #[serde(default)]
    pub variant: Option<String>,
    /// Precision (fp16, fp32, bf16)
    #[serde(default)]
    pub precision: Option<String>,
    /// Tags from HuggingFace
    #[serde(default)]
    pub tags: Vec<String>,
    /// Base model if fine-tuned
    #[serde(default)]
    pub base_model: Option<String>,
    /// Direct download URL
    #[serde(default)]
    pub download_url: Option<String>,
    /// Release or last-modified date from HuggingFace
    #[serde(default)]
    pub release_date: Option<String>,
    /// Serialized HuggingFace cardData JSON payload
    #[serde(default)]
    pub model_card_json: Option<String>,
    /// Resolved license identifier or fallback status
    #[serde(default)]
    pub license_status: Option<String>,
    /// Model description
    #[serde(default)]
    pub description: Option<String>,
    /// Match confidence (0.0-1.0)
    #[serde(default)]
    pub match_confidence: f64,
    /// How the match was determined
    #[serde(default)]
    pub match_method: String,
    /// Whether user confirmation is needed
    #[serde(default)]
    pub requires_confirmation: bool,
    /// Whether hash doesn't match expected
    #[serde(default)]
    pub hash_mismatch: bool,
    /// Filename that matched
    #[serde(default)]
    pub matched_filename: Option<String>,
    /// Needs full hash verification
    #[serde(default)]
    pub pending_full_verification: bool,
    /// Fast hash (first+last 8MB)
    #[serde(default)]
    pub fast_hash: Option<String>,
    /// Expected SHA256 from HuggingFace LFS
    #[serde(default)]
    pub expected_sha256: Option<String>,
}

/// File type detected from content/magic bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileFormat {
    /// Safetensors format (safe)
    Safetensors,
    /// GGUF format (LLMs, safe)
    Gguf,
    /// GGML format (legacy, safe)
    Ggml,
    /// ONNX format (safe)
    Onnx,
    /// Basalt model-pack format
    Basalt,
    /// PyTorch pickle format (potentially unsafe)
    Pickle,
    /// Unknown format
    Unknown,
}

impl FileFormat {
    /// Get the security tier for this format.
    pub fn security_tier(&self) -> SecurityTier {
        match self {
            FileFormat::Safetensors
            | FileFormat::Gguf
            | FileFormat::Ggml
            | FileFormat::Onnx
            | FileFormat::Basalt => SecurityTier::Safe,
            FileFormat::Pickle => SecurityTier::Pickle,
            FileFormat::Unknown => SecurityTier::Unknown,
        }
    }

    /// Return the canonical lowercase string for this file format.
    pub fn as_str(&self) -> &'static str {
        match self {
            FileFormat::Safetensors => "safetensors",
            FileFormat::Gguf => "gguf",
            FileFormat::Ggml => "ggml",
            FileFormat::Onnx => "onnx",
            FileFormat::Basalt => "basalt",
            FileFormat::Pickle => "pickle",
            FileFormat::Unknown => "unknown",
        }
    }
}

impl From<FileFormat> for DetectedFileType {
    fn from(format: FileFormat) -> Self {
        match format {
            FileFormat::Safetensors => DetectedFileType::Safetensors,
            FileFormat::Gguf => DetectedFileType::Gguf,
            FileFormat::Ggml => DetectedFileType::Ggml,
            FileFormat::Onnx => DetectedFileType::Onnx,
            FileFormat::Basalt => DetectedFileType::Basalt,
            FileFormat::Pickle => DetectedFileType::Pickle,
            FileFormat::Unknown => DetectedFileType::Unknown,
        }
    }
}

/// Mapping configuration for linking models to applications.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct MappingConfig {
    /// Plugin/application identifier (for example, "ollama")
    pub app: String,
    /// Version pattern (e.g., "0.6.0" or "*")
    pub version: String,
    /// Config variant (default, custom)
    #[serde(default)]
    pub variant: Option<String>,
    /// Mapping rules
    pub mappings: Vec<MappingRule>,
}

/// Single mapping rule in a configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct MappingRule {
    /// Target directory in app's models folder
    pub target_dir: String,
    /// Filter by model type
    #[serde(default)]
    pub model_types: Option<Vec<String>>,
    /// Filter by subtype
    #[serde(default)]
    pub subtypes: Option<Vec<String>>,
    /// Filter by family
    #[serde(default)]
    pub families: Option<Vec<String>>,
    /// Filter by tags (OR logic)
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    /// Exclude by tags
    #[serde(default)]
    pub exclude_tags: Option<Vec<String>>,
}

/// Action type for mapping operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum MappingActionType {
    /// Create new link
    Create,
    /// Skip because link exists
    SkipExists,
    /// Skip because of conflict
    SkipConflict,
    /// Remove broken link
    RemoveBroken,
}

/// Single mapping action to be performed or previewed.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct MappingAction {
    /// Action type
    pub action: MappingActionType,
    /// Model ID
    pub model_id: String,
    /// Human-readable model name
    #[serde(default)]
    pub model_name: String,
    /// Source path in library
    pub source: PathBuf,
    /// Target path in app directory
    pub target: PathBuf,
    /// Reason/description
    #[serde(default)]
    pub reason: Option<String>,
}

/// Preview of mapping operations before execution.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub struct MappingPreview {
    /// Actions to create links
    pub creates: Vec<MappingAction>,
    /// Actions skipped (already exist)
    pub skips: Vec<MappingAction>,
    /// Conflicts requiring resolution
    pub conflicts: Vec<MappingAction>,
    /// Broken links to remove
    pub broken: Vec<MappingAction>,
}

impl MappingPreview {
    /// Create an empty mapping preview.
    pub fn new() -> Self {
        Self::default()
    }

    /// Return the number of actionable operations (creates + broken link removals).
    pub fn total_actions(&self) -> usize {
        self.creates.len() + self.broken.len()
    }

    /// Return whether any conflicts exist that require resolution before applying.
    pub fn has_conflicts(&self) -> bool {
        !self.conflicts.is_empty()
    }
}

/// Conflict resolution strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum ConflictResolution {
    /// Skip conflicting model
    Skip,
    /// Overwrite existing file
    Overwrite,
    /// Rename new file
    Rename,
}

/// Sandbox environment detection result.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct SandboxInfo {
    /// Type of sandbox (flatpak, snap, docker, none)
    pub sandbox_type: String,
    /// Whether running in a sandbox
    pub is_sandboxed: bool,
    /// Required permissions/setup
    #[serde(default)]
    pub required_permissions: Vec<String>,
}

impl Default for SandboxInfo {
    fn default() -> Self {
        Self {
            sandbox_type: "none".to_string(),
            is_sandboxed: false,
            required_permissions: vec![],
        }
    }
}

/// Download request parameters.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct DownloadRequest {
    /// HuggingFace repository ID
    pub repo_id: String,
    /// Model family
    pub family: String,
    /// Official name
    pub official_name: String,
    /// Model type (llm, diffusion)
    #[serde(default)]
    pub model_type: Option<String>,
    /// Quantization to download
    #[serde(default)]
    pub quant: Option<String>,
    /// Specific file to download (if not whole repo)
    #[serde(default)]
    pub filename: Option<String>,
    /// Explicit list of files to download (from grouped file selection).
    /// Takes priority over `filename` and `quant` when present.
    #[serde(default)]
    pub filenames: Option<Vec<String>>,
    /// Raw HuggingFace pipeline_tag (e.g. "automatic-speech-recognition").
    /// Preserved for authoritative model type classification.
    #[serde(default)]
    pub pipeline_tag: Option<String>,
    /// Optional bundle layout hint resolved during HF preflight.
    #[serde(default)]
    pub bundle_format: Option<BundleFormat>,
    /// Optional pipeline class derived from remote bundle metadata.
    #[serde(default)]
    pub pipeline_class: Option<String>,
    /// Release or last-modified date from the original HF search result.
    #[serde(default)]
    pub release_date: Option<String>,
    /// URL to the remote model page.
    #[serde(default)]
    pub download_url: Option<String>,
    /// Serialized HuggingFace cardData JSON payload.
    #[serde(default)]
    pub model_card_json: Option<String>,
    /// Resolved license identifier or fallback status.
    #[serde(default)]
    pub license_status: Option<String>,
}

/// Batch import progress tracking.
///
/// Note: Not FFI-compatible due to `usize` fields. Use wrapper types in pumas-uniffi.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct BatchImportProgress {
    /// Total number of items
    pub total: usize,
    /// Completed items
    pub completed: usize,
    /// Currently processing item
    #[serde(default)]
    pub current: Option<String>,
    /// Current stage
    pub stage: ImportStage,
    /// List of results so far
    pub results: Vec<ModelImportResult>,
    /// Overall progress (0.0-1.0)
    pub progress: f32,
}

impl BatchImportProgress {
    /// Create a new batch import progress tracker for the given total item count.
    pub fn new(total: usize) -> Self {
        Self {
            total,
            completed: 0,
            current: None,
            stage: ImportStage::Copying,
            results: Vec::with_capacity(total),
            progress: 0.0,
        }
    }

    /// Update progress with the number of completed items, current item name, and stage.
    pub fn update(&mut self, completed: usize, current: Option<String>, stage: ImportStage) {
        self.completed = completed;
        self.current = current;
        self.stage = stage;
        self.progress = if self.total > 0 {
            completed as f32 / self.total as f32
        } else {
            1.0
        };
    }
}

/// Link type for model mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum LinkType {
    /// Symbolic link (default, works across filesystems)
    #[default]
    Symlink,
    /// Hard link (same filesystem only, saves space)
    Hardlink,
    /// Copy file (fallback, uses disk space)
    Copy,
}

/// Link registry entry for tracking created links.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct LinkEntry {
    /// Model ID this link points to
    pub model_id: String,
    /// Source path in library
    pub source: PathBuf,
    /// Target path where link was created
    pub target: PathBuf,
    /// Type of link
    pub link_type: LinkType,
    /// When the link was created
    pub created_at: String,
    /// Application ID
    pub app_id: String,
    /// Application version
    #[serde(default)]
    pub app_version: Option<String>,
}

/// HuggingFace search parameters.
///
/// Note: Not FFI-compatible due to `usize` fields. Use wrapper types in pumas-uniffi.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub struct HfSearchParams {
    /// Search query
    pub query: String,
    /// Model kind (text-generation, text-to-image, etc.)
    #[serde(default)]
    pub kind: Option<String>,
    /// Maximum results
    #[serde(default)]
    pub limit: Option<usize>,
    /// Maximum number of search results to hydrate with repo-tree metadata
    /// via network calls when cache data is unavailable.
    #[serde(default)]
    pub hydrate_limit: Option<usize>,
    /// Offset for pagination
    #[serde(default)]
    pub offset: Option<usize>,
    /// Filter by format (gguf, safetensors)
    #[serde(default)]
    pub format: Option<String>,
    /// Ask Hugging Face again instead of reusing a cached result for this
    /// search: an explicit user refresh. Cached results never expire by age.
    #[serde(default)]
    pub refresh: bool,
}

/// Whether a search also answers with models Pumas already knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum HfLocalMatches {
    /// Only when Hugging Face does not answer.
    #[default]
    None,
    /// After the search's own results, without repeating any.
    Include,
    /// Nothing else: no request is sent.
    Only,
}

/// How a person's search is answered.
#[derive(Debug, Clone, Default)]
pub struct HfSearchOptions {
    pub local: HfLocalMatches,
    /// Names one search box. While its searches keep coming, only the last
    /// one is sent to Hugging Face; the others are answered as superseded.
    /// A search that asks for local answers only ends the wait of an earlier
    /// one the same way.
    pub session: Option<String>,
}

/// Where a search's answer comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum HfAnswerSource {
    /// Hugging Face, asked just now.
    #[serde(rename = "huggingface")]
    HuggingFace,
    /// Hugging Face's earlier answer to the same search.
    CachedSearch,
    /// The models Pumas has seen, searched locally.
    Catalog,
}

/// Why a search was answered without Hugging Face.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum HfSearchNoticeCode {
    /// It could not be reached.
    Offline,
    /// It is limiting requests.
    RateLimited,
    /// It answered with an error, or not readably.
    Unavailable,
}

/// What to tell the user about a search Hugging Face did not answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct HfSearchNotice {
    pub code: HfSearchNoticeCode,
    pub message: String,
    /// When Hugging Face said to ask again, if it did.
    pub retry_after_secs: Option<u64>,
}

/// The answer to a person's search.
#[derive(Debug, Clone)]
pub struct HfSearchAnswer {
    /// Each says whether it is cached and when it was last seen.
    pub models: Vec<HuggingFaceModel>,
    pub answered_from: HfAnswerSource,
    /// When Hugging Face gave this answer; `None` for the local catalog,
    /// whose models were seen at different times.
    pub observed_at: Option<String>,
    pub notice: Option<HfSearchNotice>,
    /// A later search of the same session took this one's place before it
    /// was sent.
    pub superseded: bool,
}

/// LFS file information from HuggingFace.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct LfsFileInfo {
    /// Filename
    pub filename: String,
    /// File size in bytes
    pub size: u64,
    /// SHA256 OID (content hash)
    pub sha256: String,
}

/// Hub-published facts for one regular (non-LFS) repository file.
///
/// `git_oid` is the Git blob object id the Hub reports for the file: the
/// SHA-1 of `"blob {size}\0"` followed by the file bytes. It is the Hub's
/// published content hash for files stored outside LFS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct RegularFileInfo {
    /// Repository-relative filename
    pub filename: String,
    /// File size in bytes
    pub size: u64,
    /// Git blob object id (40 lowercase hex characters)
    pub git_oid: String,
}

/// Current cache format version for [`RepoFileTree`].
/// Bump when the tree fetch logic changes (e.g. switching to recursive listing)
/// so that stale entries are treated as cache misses.
///
/// Regular-file details were added without a bump: an older entry stays
/// valid for downloads and recovery, which need only names and LFS hashes.
/// Consumers that need those details refetch when they are missing.
pub const REPO_FILE_TREE_VERSION: u32 = 2;

/// The size bound over the Hugging Face cache and what each kind of record
/// holds (#376). Bytes are what the records take in the store's database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HfCacheBound {
    /// The bound over all records together, in bytes.
    pub max_bytes: u64,
    /// The bound a new install starts with.
    pub default_max_bytes: u64,
    /// What all records hold together.
    pub used_bytes: u64,
    /// Searches and the local catalog.
    pub search_cache_bytes: u64,
    /// Repository file trees.
    pub repo_tree_bytes: u64,
    /// Model-detail records, anonymous and token-seen.
    pub model_detail_bytes: u64,
    /// Records this call evicted to fit the bound.
    pub evicted_records: usize,
    /// Whether the bound can be changed (it is kept with the search cache).
    pub max_bytes_settable: bool,
    /// Why the bound cannot be changed, when it cannot.
    pub max_bytes_unsettable_reason: Option<String>,
    /// Set when a new bound was saved but the records over it could not be
    /// removed yet; the next write tries again.
    pub eviction_error: Option<String>,
}

/// Repository file tree from HuggingFace.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct RepoFileTree {
    /// Repository ID
    pub repo_id: String,
    /// LFS files with hashes
    pub lfs_files: Vec<LfsFileInfo>,
    /// Non-LFS files
    pub regular_files: Vec<String>,
    /// Size and Git blob id for each non-LFS file the Hub described. `None`
    /// for a tree cached before these were recorded; callers that need them
    /// refetch the tree.
    #[serde(default)]
    pub regular_file_details: Option<Vec<RegularFileInfo>>,
    /// When this was cached
    pub cached_at: String,
    /// Last modified timestamp from HuggingFace (for cache invalidation)
    #[serde(default)]
    pub last_modified: Option<String>,
    /// Cache format version — old/missing entries are treated as stale.
    #[serde(default)]
    pub cache_version: u32,
}

/// How a cached Hugging Face record was seen: by an anonymous request, or by
/// a request that carried the user's Hugging Face token.
///
/// A token-seen record can describe a gated or private repository. It is kept
/// after sign-out and is tagged so a consumer can say how it was learned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum HfSeenWith {
    /// The request carried no Hugging Face credential.
    Anonymous,
    /// The request carried the user's Hugging Face token.
    Token,
}

impl HfSeenWith {
    /// Classify a request by whether it carried an `Authorization` value.
    pub(crate) fn from_auth<T>(auth: Option<&T>) -> Self {
        if auth.is_some() {
            Self::Token
        } else {
            Self::Anonymous
        }
    }

    /// The stored and wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Anonymous => "anonymous",
            Self::Token => "token",
        }
    }

    /// Parse the stored spelling. Unknown values are not a tag.
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "anonymous" => Some(Self::Anonymous),
            "token" => Some(Self::Token),
            _ => None,
        }
    }
}

impl RepoFileTree {
    /// The Hub's size and Git blob id for one regular file, when recorded.
    pub(crate) fn regular_file_detail(&self, filename: &str) -> Option<&RegularFileInfo> {
        self.regular_file_details
            .as_deref()?
            .iter()
            .find(|detail| detail.filename == filename)
    }
}

/// Optional filter for listing models that still need metadata review.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ModelReviewFilter {
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub review_status: Option<String>,
}

/// Lightweight review queue row for one model.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ModelReviewItem {
    pub model_id: String,
    #[serde(default)]
    pub model_type: Option<String>,
    #[serde(default)]
    pub family: Option<String>,
    #[serde(default)]
    pub official_name: Option<String>,
    pub metadata_needs_review: bool,
    #[serde(default)]
    pub review_status: Option<String>,
    #[serde(default)]
    pub review_reasons: Vec<String>,
}

/// Result of submitting a metadata review/edit patch.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct SubmitModelReviewResult {
    pub model_id: String,
    pub overlay_id: String,
    pub review_status: String,
    pub metadata_needs_review: bool,
    pub review_reasons: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_model_type_parsing() {
        assert_eq!("llm".parse::<ModelType>().unwrap(), ModelType::Llm);
        assert_eq!(
            "reranker".parse::<ModelType>().unwrap(),
            ModelType::Reranker
        );
        assert_eq!(
            "diffusion".parse::<ModelType>().unwrap(),
            ModelType::Diffusion
        );
        assert_eq!(
            "embedding".parse::<ModelType>().unwrap(),
            ModelType::Embedding
        );
        assert_eq!("unknown".parse::<ModelType>().unwrap(), ModelType::Unknown);
    }

    #[test]
    fn test_pipeline_tag_mapping() {
        assert_eq!(
            ModelType::from_pipeline_tag("text-generation"),
            ModelType::Llm
        );
        assert_eq!(
            ModelType::from_pipeline_tag("text2text-generation"),
            ModelType::Llm
        );
        assert_eq!(ModelType::from_pipeline_tag("fill-mask"), ModelType::Llm);
        assert_eq!(
            ModelType::from_pipeline_tag("text-ranking"),
            ModelType::Reranker
        );
        assert_eq!(
            ModelType::from_pipeline_tag("text-to-image"),
            ModelType::Diffusion
        );
        assert_eq!(
            ModelType::from_pipeline_tag("image-to-image"),
            ModelType::Diffusion
        );
        assert_eq!(
            ModelType::from_pipeline_tag("text-to-audio"),
            ModelType::Audio
        );
        assert_eq!(
            ModelType::from_pipeline_tag("text-to-speech"),
            ModelType::Audio
        );
        assert_eq!(
            ModelType::from_pipeline_tag("automatic-speech-recognition"),
            ModelType::Audio
        );
        assert_eq!(
            ModelType::from_pipeline_tag("audio-classification"),
            ModelType::Audio
        );
        assert_eq!(
            ModelType::from_pipeline_tag("image-classification"),
            ModelType::Vision
        );
        assert_eq!(
            ModelType::from_pipeline_tag("object-detection"),
            ModelType::Vision
        );
        assert_eq!(
            ModelType::from_pipeline_tag("image-to-text"),
            ModelType::Vlm
        );
        assert_eq!(
            ModelType::from_pipeline_tag("image-text-to-text"),
            ModelType::Vlm
        );
        assert_eq!(
            ModelType::from_pipeline_tag("video-classification"),
            ModelType::Vision
        );
        assert_eq!(
            ModelType::from_pipeline_tag("video-text-to-text"),
            ModelType::Vlm
        );
        assert_eq!(
            ModelType::from_pipeline_tag("mask-generation"),
            ModelType::Vision
        );
        assert_eq!(
            ModelType::from_pipeline_tag("feature-extraction"),
            ModelType::Embedding
        );
        assert_eq!(
            ModelType::from_pipeline_tag("sentence-similarity"),
            ModelType::Embedding
        );
        assert_eq!(
            ModelType::from_pipeline_tag("completely-unknown"),
            ModelType::Unknown
        );
    }

    #[test]
    fn test_from_str_recognizes_pipeline_tags() {
        // from_str should handle both canonical names and pipeline_tags
        assert_eq!(
            "text-to-audio".parse::<ModelType>().unwrap(),
            ModelType::Audio
        );
        assert_eq!(
            "text-to-image".parse::<ModelType>().unwrap(),
            ModelType::Diffusion
        );
        assert_eq!(
            "text-generation".parse::<ModelType>().unwrap(),
            ModelType::Llm
        );
        assert_eq!(
            "text-ranking".parse::<ModelType>().unwrap(),
            ModelType::Reranker
        );
        assert_eq!(
            "feature-extraction".parse::<ModelType>().unwrap(),
            ModelType::Embedding
        );
        assert_eq!(
            "image-classification".parse::<ModelType>().unwrap(),
            ModelType::Vision
        );
        assert_eq!("vlm".parse::<ModelType>().unwrap(), ModelType::Vlm);
    }

    #[test]
    fn test_model_type_as_str() {
        assert_eq!(ModelType::Llm.as_str(), "llm");
        assert_eq!(ModelType::Vlm.as_str(), "vlm");
        assert_eq!(ModelType::Reranker.as_str(), "reranker");
        assert_eq!(ModelType::Diffusion.as_str(), "diffusion");
        assert_eq!(ModelType::Embedding.as_str(), "embedding");
        assert_eq!(ModelType::Audio.as_str(), "audio");
        assert_eq!(ModelType::Vision.as_str(), "vision");
        assert_eq!(ModelType::Unknown.as_str(), "unknown");
    }

    #[test]
    fn test_model_subtype_parsing() {
        assert_eq!(
            "checkpoints".parse::<ModelSubtype>().unwrap(),
            ModelSubtype::Checkpoints
        );
        assert_eq!("lora".parse::<ModelSubtype>().unwrap(), ModelSubtype::Loras);
    }

    #[test]
    fn test_file_format_security() {
        assert_eq!(FileFormat::Safetensors.security_tier(), SecurityTier::Safe);
        assert_eq!(FileFormat::Gguf.security_tier(), SecurityTier::Safe);
        assert_eq!(FileFormat::Pickle.security_tier(), SecurityTier::Pickle);
        assert_eq!(FileFormat::Unknown.security_tier(), SecurityTier::Unknown);
    }

    #[test]
    fn test_mapping_preview() {
        let mut preview = MappingPreview::new();
        assert_eq!(preview.total_actions(), 0);
        assert!(!preview.has_conflicts());

        preview.conflicts.push(MappingAction {
            action: MappingActionType::SkipConflict,
            model_id: "test".to_string(),
            model_name: "Test Model".to_string(),
            source: PathBuf::from("/src"),
            target: PathBuf::from("/dst"),
            reason: None,
        });
        assert!(preview.has_conflicts());
    }
}
