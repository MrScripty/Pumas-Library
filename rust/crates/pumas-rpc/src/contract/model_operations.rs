//! Closed public types. Provider envelopes never cross this boundary.
use pumas_library::access::ExecutionLocation;
use pumas_library::remote_providers::pricing::ModelPricing;
use pumas_library::remote_providers::ProviderState;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const CONTRACT_VERSION: u32 = 1;
pub const MAX_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_EVENT_BYTES: usize = 256 * 1024;

#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-contract", schemars(rename = "OperationCapability"))]
pub enum Capability {
    ChatGeneration,
    TextGeneration,
    TextEmbedding,
    ImageGeneration,
    ImageToText,
    AudioTranscription,
    AudioClassification,
    /// One embedding per image or per mixed text/image item, in the same
    /// vector space as the model's text embeddings.
    MultimodalEmbedding,
    /// Typed questions about a state answered with probabilities by a native
    /// decision model (llama.cpp `/v1/systemone`, e.g. Kev, OpenJev).
    Decision,
    /// Relevance of each document to a query, scored by a reranker
    /// (llama.cpp `/v1/rerank`).
    Rerank,
    /// A video clip generated from a prompt, returned as an artifact.
    VideoGeneration,
    /// A 3D mesh (glTF binary) generated from an image, returned as an artifact.
    MeshGeneration,
    /// Spoken audio for a text, from a model that declares speech output
    /// (llama.cpp `/tts`, or a Torch text-to-waveform model).
    SpeechGeneration,
}
impl Capability {
    pub const ALL: [Self; 13] = [
        Self::ChatGeneration,
        Self::TextGeneration,
        Self::TextEmbedding,
        Self::ImageGeneration,
        Self::ImageToText,
        Self::AudioTranscription,
        Self::AudioClassification,
        Self::MultimodalEmbedding,
        Self::Decision,
        Self::Rerank,
        Self::VideoGeneration,
        Self::MeshGeneration,
        Self::SpeechGeneration,
    ];
    pub fn path(self) -> Option<&'static str> {
        Some(match self {
            Self::ChatGeneration | Self::ImageToText => "/v1/chat/completions",
            Self::TextGeneration => "/v1/completions",
            Self::TextEmbedding | Self::MultimodalEmbedding => "/v1/embeddings",
            Self::Decision => "/v1/systemone",
            Self::Rerank => "/v1/rerank",
            Self::ImageGeneration => "/v1/images/generations",
            Self::AudioTranscription
            | Self::AudioClassification
            | Self::VideoGeneration
            | Self::MeshGeneration
            | Self::SpeechGeneration => return None,
        })
    }
    pub fn text_generation(self) -> bool {
        matches!(self, Self::ChatGeneration | Self::TextGeneration)
    }
    /// Generation that produces an artifact and may stream progress.
    pub fn artifact_generation(self) -> bool {
        matches!(self, Self::VideoGeneration | Self::MeshGeneration)
    }
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationRequest {
    pub contract_version: u32,
    pub request_id: String,
    pub model: String,
    #[serde(default)]
    pub profile: Option<String>,
    pub capability: Capability,
    pub input: OperationInput,
    pub output: OutputFormat,
    pub options: OperationOptions,
    #[serde(default)]
    pub stream: bool,
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum OperationInput {
    Text {
        text: String,
    },
    Messages {
        messages: Vec<Message>,
    },
    TextBatch {
        texts: Vec<String>,
    },
    Image {
        encoding: ImageEncoding,
        data_base64: String,
    },
    ImageMessages {
        messages: Vec<ImageMessage>,
    },
    Audio {
        encoding: AudioEncoding,
        #[serde(default)]
        sample_rate_hz: u32,
        #[serde(default)]
        channels: u16,
        #[serde(default)]
        sample_count: u64,
        data_base64: String,
    },
    /// Items to embed; each item's text and image parts produce one vector.
    ContentBatch {
        items: Vec<ContentItem>,
    },
    /// A state and typed questions for a decision model.
    Decision {
        /// Content to evaluate: a string, or JSON given to the model as text.
        state: serde_json::Value,
        /// Question id to question. Each question is answered independently.
        questions: BTreeMap<String, DecisionQuestion>,
        /// Optional images, for decision models with a loaded projector.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<DecisionImage>,
        /// Optional audio clips, for decision models that declare audio input.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        audio: Vec<AudioClip>,
    },
    /// A query and the documents a reranker scores against it.
    Rerank {
        query: String,
        documents: Vec<String>,
    },
    /// One prompt made of text and media parts, for generation.
    Prompt {
        parts: Vec<ContentPart>,
    },
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionType {
    /// Pick one option; `criteria` maps option to description (or null).
    Choice,
    /// Rate on a scale; `criteria` lists level descriptions, lowest first.
    Score,
    /// Probability that the answer is true; optional `criteria` describes
    /// `true` and `false`.
    Noul,
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionQuestion {
    #[serde(rename = "type")]
    pub kind: DecisionType,
    pub instructions: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criteria: Option<serde_json::Value>,
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionImage {
    pub encoding: ImageEncoding,
    pub data_base64: String,
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContentItem {
    pub parts: Vec<ContentPart>,
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageEncoding {
    Png,
    Jpeg,
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageMessage {
    pub role: Role,
    pub content: Vec<ContentPart>,
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ContentPart {
    Text {
        text: String,
    },
    Image {
        encoding: ImageEncoding,
        data_base64: String,
        /// What the image is for. Without a role it is content (a picture to
        /// describe, embed, edit or start from).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<ImageRole>,
    },
    /// The audio primitive: raw PCM with its declared format.
    Audio {
        encoding: AudioEncoding,
        #[serde(default)]
        sample_rate_hz: u32,
        #[serde(default)]
        channels: u16,
        #[serde(default)]
        sample_count: u64,
        data_base64: String,
    },
    /// The video primitive: an encoded clip in its declared container. Pumas
    /// checks the container signature; the serving runtime decodes and samples.
    Video {
        encoding: VideoEncoding,
        data_base64: String,
    },
}
/// What an image part is for, when it is not the content itself. The roles a
/// served model takes are in its descriptor's `image_roles`.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageRole {
    /// Marks where the prompt's other image may change: white changes, black
    /// is kept. It has the pixel size of that image.
    Mask,
}
impl ContentPart {
    pub fn modality(&self) -> Modality {
        match self {
            Self::Text { .. } => Modality::Text,
            Self::Image { .. } => Modality::Image,
            Self::Audio { .. } => Modality::Audio,
            Self::Video { .. } => Modality::Video,
        }
    }
}
/// The container of an encoded video clip.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoEncoding {
    /// ISO base media file format (MP4, MOV).
    Mp4,
    /// WebM (Matroska).
    Webm,
}

/// A modality primitive: one kind of data, the same whether it is a model's
/// input or its output. `json` and `vector` are output-only result kinds.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Modality {
    Text,
    Image,
    Audio,
    Video,
    /// Structured data checked against the capability's schema
    /// (decision answers, relevance scores).
    Json,
    /// Embedding vectors.
    Vector,
    /// A 3D asset as a glTF 2.0 binary (`model/gltf-binary`).
    Mesh,
}
/// What a served model accepts and produces, as its runtime declares it.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ModalitySet {
    pub input: Vec<Modality>,
    pub output: Vec<Modality>,
    /// Modalities the model declares that cannot be used now, with the reason.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unavailable: Vec<UnavailableModality>,
}
/// A declared modality that cannot be used now.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnavailableModality {
    pub modality: Modality,
    pub reason: String,
}
/// An audio clip for inputs that list clips instead of message parts.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioClip {
    pub encoding: AudioEncoding,
    #[serde(default)]
    pub sample_rate_hz: u32,
    #[serde(default)]
    pub channels: u16,
    #[serde(default)]
    pub sample_count: u64,
    pub data_base64: String,
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioEncoding {
    PcmS16le,
    PcmF32le,
    /// Input only: `data_base64` holds an audio file: WAV, MP3, AAC, AC-3,
    /// FLAC, WavPack, Ogg, M4A or MP4, WebM or Matroska, AIFF, AU, CAF, W64, AMR
    /// or WMA. All but WAV need the host's FFmpeg; `sample_rate_hz`, `channels`
    /// and `sample_count` are omitted. Pumas decodes it to `pcm_s16le`, so no
    /// runtime receives a file.
    File,
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", schemars(rename = "TextMessage"))]
pub struct Message {
    pub role: Role,
    pub content: String,
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-contract", schemars(rename = "MessageRole"))]
pub enum Role {
    System,
    User,
    Assistant,
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputFormat {
    Text,
    EmbeddingsFloat32,
    PngBase64,
    Labels,
    Decisions,
    RelevanceScores,
    /// A generated video, returned as an artifact reference.
    VideoArtifact,
    /// A generated glTF binary mesh, returned as an artifact reference.
    MeshArtifact,
    /// The audio primitive with 16-bit signed little-endian samples.
    PcmS16le,
    /// The audio primitive with 32-bit float little-endian samples.
    PcmF32le,
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum OperationOptions {
    TextGeneration {
        #[serde(default)]
        max_tokens: Option<u32>,
        #[serde(default)]
        temperature: Option<f64>,
        #[serde(default)]
        top_p: Option<f64>,
        /// Additional generation controls for providers that expose them.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sampling: Option<TextSamplingOptions>,
    },
    Embeddings {
        #[serde(default)]
        dimensions: Option<usize>,
    },
    ImageGeneration {
        width: u32,
        height: u32,
        #[serde(default)]
        seed: Option<u32>,
        /// Denoising steps; the model's own default when omitted.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        steps: Option<u32>,
        /// Classifier-free guidance scale, finite and non-negative; the
        /// model's own default when omitted.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        guidance: Option<f64>,
        /// One of the descriptor's `option_choices` for `sampling_method`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sampling_method: Option<String>,
        /// One of the descriptor's `option_choices` for `scheduler`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scheduler: Option<String>,
        /// How far the source image may change, from 0 (barely) to 1 (fully
        /// redrawn); the model's own default when omitted.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        strength: Option<f64>,
    },
    Audio {
        #[serde(default)]
        language: Option<AudioLanguage>,
        #[serde(default)]
        max_output_tokens: Option<u32>,
    },
    Decision {},
    Rerank {
        /// Return only the `top_n` most relevant documents; all by default.
        #[serde(default)]
        top_n: Option<usize>,
    },
    VideoGeneration {
        width: u32,
        height: u32,
        /// Frames to generate, including the first.
        frames: u32,
        /// Playback rate of the clip; the model's own rate by default.
        #[serde(default)]
        fps: Option<u32>,
        #[serde(default)]
        seed: Option<u32>,
        /// Denoising steps; the pipeline's own default when omitted.
        #[serde(default)]
        steps: Option<u32>,
        /// Classifier-free guidance scale, finite and non-negative; the
        /// pipeline's own default when omitted.
        #[serde(default)]
        guidance: Option<f64>,
        /// One of the descriptor's `option_choices` for `sampling_method`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sampling_method: Option<String>,
        /// One of the descriptor's `option_choices` for `scheduler`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scheduler: Option<String>,
    },
    /// Every field is optional. Accepted values are the serving runtime's
    /// declarations, reported in the descriptor's `option_bounds`.
    MeshGeneration {
        /// Omitted, Pumas picks a random seed and reports it in the result.
        #[serde(default)]
        seed: Option<u32>,
        /// Geometry resolution (trellis.cpp: 512, 1024 or 1536); the
        /// runtime's own default when omitted.
        #[serde(default)]
        resolution: Option<u32>,
        /// How the subject is cut from the image's background.
        #[serde(default)]
        background_removal: Option<MeshBackgroundRemoval>,
        /// How the textured surface is unwrapped into its texture atlas.
        #[serde(default)]
        uv_unwrap: Option<MeshUvUnwrap>,
        /// Encoding of the textures inside the GLB.
        #[serde(default)]
        texture_format: Option<MeshTextureFormat>,
    },
    /// Speech generation. `voice` is one of the voices the capability
    /// descriptor lists; the runtime's default voice when omitted.
    Speech {
        #[serde(default)]
        voice: Option<String>,
    },
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextSamplingOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ThinkingLevel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_k: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_p: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repetition_penalty: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence_penalty: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frequency_penalty: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<i64>,
}

#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingLevel {
    None,
    Minimal,
    Low,
    Medium,
    High,
    Max,
}

/// Background removal before image-to-3D generation.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MeshBackgroundRemoval {
    /// Keep an image's own alpha; otherwise remove the background with the
    /// model's matting network.
    Auto,
    /// Always use the model's matting network (BiRefNet).
    Matting,
    /// Key out a plain light background by threshold.
    Threshold,
}
/// UV unwrapping of a generated mesh.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MeshUvUnwrap {
    /// Charted atlas (xatlas): tight packing, slower.
    Atlas,
    /// Six-way box projection: faster, looser packing.
    Box,
}
/// Texture image encoding inside a generated GLB.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MeshTextureFormat {
    /// WebP textures through the `EXT_texture_webp` glTF extension.
    Webp,
    /// PNG textures, readable by every glTF 2.0 viewer.
    Png,
}
/// Transcription languages, as the `language` option names them. A model
/// whose processor or generator takes a language receives it; others
/// transcribe as they were trained.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioLanguage {
    En,
    De,
    Fr,
    It,
    Es,
    Pt,
    El,
    Nl,
    Pl,
    Vi,
    Zh,
    Ar,
    Ja,
    Ko,
}

#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    Stop,
    Length,
    ContentFilter,
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OperationResult {
    Text {
        text: String,
        finish_reason: FinishReason,
    },
    Embeddings {
        vectors: Vec<Vec<f32>>,
    },
    Image {
        png_base64: String,
        /// Absent for a cloud model: its provider states none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seed: Option<u32>,
        /// What became of the area the request's mask keeps. Present when
        /// the request had a mask.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kept_area: Option<KeptArea>,
    },
    Decisions {
        answers: BTreeMap<String, DecisionAnswer>,
        /// Prompt tokens evaluated across all questions, when reported.
        #[serde(skip_serializing_if = "Option::is_none")]
        input_tokens: Option<u64>,
    },
    /// Documents ordered from most to least relevant.
    RelevanceScores {
        results: Vec<RelevanceScore>,
        /// Prompt tokens evaluated across all query-document pairs, when reported.
        #[serde(skip_serializing_if = "Option::is_none")]
        input_tokens: Option<u64>,
    },
    /// A generated clip, stored as an artifact.
    Video {
        artifact: ArtifactRef,
        width: u32,
        height: u32,
        frames: u32,
        fps: u32,
        seed: u32,
    },
    /// A generated glTF 2.0 binary mesh, stored as an artifact. `vertices`
    /// and `faces` are counted from the GLB's own accessors.
    Mesh {
        artifact: ArtifactRef,
        vertices: u64,
        faces: u64,
        seed: u32,
    },
    /// The audio primitive: raw little-endian PCM in the requested encoding,
    /// at the model's own sample rate.
    Audio {
        encoding: AudioEncoding,
        sample_rate_hz: u32,
        channels: u16,
        /// Frames per channel.
        sample_count: u64,
        data_base64: String,
    },
}
/// How the area a mask keeps compares with the source image.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct KeptArea {
    pub state: KeptAreaState,
    /// Why the pixels are not the source's own. Absent when they are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum KeptAreaState {
    /// Every kept pixel equals the source's.
    Exact,
    /// The source's own pixels, scaled to the output's size.
    Scaled,
    /// The runtime's pixels, which are close to the source's.
    NotKept,
}
/// A generated file in the Pumas artifact store, fetched with
/// `GET /v1/artifacts/{id}`.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ArtifactRef {
    pub id: String,
    pub media_type: String,
    pub bytes: u64,
    /// Lowercase hexadecimal SHA-256 of the bytes.
    pub sha256: String,
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct RelevanceScore {
    /// Position of the document in `input.documents`.
    pub index: usize,
    /// The reranker's score; higher is more relevant. Its scale is the
    /// model's own and is comparable only within one model.
    pub relevance_score: f64,
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DecisionAnswer {
    Choice {
        choice: String,
        probabilities: BTreeMap<String, f64>,
        confidence: f64,
    },
    Score {
        /// Probability-weighted level index; may fall between levels.
        score: f64,
        legend: BTreeMap<String, String>,
        probabilities: BTreeMap<String, f64>,
        confidence: f64,
    },
    Noul {
        /// Probability that the answer is true.
        noul: f64,
    },
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-contract", schemars(rename = "OperationErrorCode"))]
pub enum ErrorCode {
    InvalidRequest,
    UnsupportedContract,
    ModelNotFound,
    AmbiguousModel,
    AmbiguousOperation,
    UnsupportedModality,
    CapabilityUnavailable,
    ProviderFailure,
    InvalidProviderResult,
    RequestLimit,
    ResponseLimit,
    TransportLost,
    /// The caller may not use the model, or not for this operation. Waiting
    /// does not help; the owner of this Pumas decides it.
    AccessDenied,
    /// The request's endpoint key is missing where one is required, unknown
    /// or revoked.
    Unauthenticated,
    /// The request does not fit a budget or its own spend cap, or its cost
    /// cannot be bounded. The message says what is left and when it resets.
    BudgetExceeded,
    /// The cloud provider asked Pumas to wait. `Retry-After` says how long
    /// when the provider did.
    RateLimited,
    /// Request scheduling is on, and no more requests may wait for a model.
    /// `Retry-After` says when to ask again.
    QueueFull,
    /// The request waited as long as it may. A model that was being loaded
    /// goes on loading; `Retry-After` says when to ask again.
    WaitExpired,
    /// The model is not loaded, and there is no room to load it.
    ModelDoesNotFit,
    /// The model was loaded for the request, and its runtime failed to.
    LoadFailed,
    /// Whether the model was loaded is not known. Pumas does not try again
    /// until the owner started it by hand or stopped its runtime profile.
    LoadOutcomeUnknown,
    /// The request ended while it waited.
    Cancelled,
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-contract", schemars(rename = "OperationOutcome"))]
pub enum Outcome {
    NotAdmitted,
    Unknown,
}
impl ErrorCode {
    /// Generic reason used when the rejecting site has no more specific fact.
    pub fn default_message(self) -> &'static str {
        match self {
            Self::InvalidRequest => "the request is not valid for this operation",
            Self::UnsupportedContract => "the requested contract_version is not supported",
            Self::ModelNotFound => "no served model matches the requested model and profile",
            Self::AmbiguousModel => {
                "the model alias is served by more than one profile; supply profile"
            }
            Self::AmbiguousOperation => {
                "more than one capability accepts this input and output; supply capability"
            }
            Self::UnsupportedModality => {
                "the selected model has no capability for this input and output"
            }
            Self::CapabilityUnavailable => "the capability is not currently available",
            Self::ProviderFailure => "the inference provider reported a failure",
            Self::InvalidProviderResult => "the inference provider returned an invalid result",
            Self::RequestLimit => "the request exceeds the accepted size",
            Self::ResponseLimit => "the provider response exceeds the accepted size",
            Self::TransportLost => "the connection to the caller or provider was lost, or the owner of this Pumas stopped the model",
            Self::AccessDenied => "the caller may not use this model",
            Self::Unauthenticated => "the endpoint key is missing or not valid",
            Self::BudgetExceeded => "the request does not fit a spending limit",
            Self::RateLimited => "the cloud provider asked Pumas to wait",
            Self::QueueFull => "too many requests wait for a model",
            Self::WaitExpired => "the request waited as long as it may",
            Self::ModelDoesNotFit => "there is no room to load the model",
            Self::LoadFailed => "the model could not be loaded",
            Self::LoadOutcomeUnknown => "whether the model was loaded is not known",
            Self::Cancelled => "the request ended while it waited",
        }
    }
}
/// A rejected or failed operation and the reason reported to the caller.
///
/// Messages describe the caller's request or the provider's reported failure;
/// they never carry credentials or provider envelopes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejection {
    pub code: ErrorCode,
    pub message: String,
}
impl Rejection {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: bounded_message(message.into()),
        }
    }
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidRequest, message)
    }
}
impl From<ErrorCode> for Rejection {
    fn from(code: ErrorCode) -> Self {
        Self {
            code,
            message: code.default_message().to_owned(),
        }
    }
}
/// Upper bound on a reported reason, in bytes.
pub const MAX_MESSAGE_BYTES: usize = 1024;
fn bounded_message(mut message: String) -> String {
    if message.len() > MAX_MESSAGE_BYTES {
        let mut end = MAX_MESSAGE_BYTES;
        while !message.is_char_boundary(end) {
            end -= 1;
        }
        message.truncate(end);
    }
    message
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
pub struct OperationError {
    pub code: ErrorCode,
    pub outcome: Outcome,
    /// Human-readable reason. Consumers display or log it; they branch on `code`.
    pub message: String,
}
impl OperationError {
    pub fn new(rejection: Rejection, admitted: bool) -> Self {
        Self {
            code: rejection.code,
            outcome: if admitted {
                Outcome::Unknown
            } else {
                Outcome::NotAdmitted
            },
            message: rejection.message,
        }
    }
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize)]
pub struct OperationResponse {
    pub contract_version: u32,
    pub request_id: String,
    pub result: OperationResult,
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize)]
pub struct ErrorResponse {
    pub contract_version: u32,
    pub request_id: Option<String>,
    pub error: OperationError,
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StreamEvent {
    Started {
        contract_version: u32,
        request_id: String,
        capability: Capability,
        model: String,
        profile: String,
    },
    Delta {
        request_id: String,
        text: String,
    },
    Completed {
        request_id: String,
        /// Present for text generation.
        #[serde(skip_serializing_if = "Option::is_none")]
        finish_reason: Option<FinishReason>,
        /// Present for artifact generation.
        #[serde(skip_serializing_if = "Option::is_none")]
        result: Option<OperationResult>,
    },
    /// Progress of an admitted artifact generation.
    Progress {
        request_id: String,
        phase: String,
        step: u32,
        total_steps: u32,
    },
    Failed {
        request_id: String,
        error: OperationError,
    },
}
impl StreamEvent {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Started { .. } => "started",
            Self::Delta { .. } => "delta",
            Self::Completed { .. } => "completed",
            Self::Progress { .. } => "progress",
            Self::Failed { .. } => "failed",
        }
    }
}
/// `GET /v1/capabilities` query, and the `get_model_capabilities` request.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[cfg_attr(
    feature = "export-contract",
    schemars(rename = "GetModelCapabilitiesParams")
)]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityQuery {
    pub model: String,
    #[serde(default)]
    pub profile: Option<String>,
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize)]
pub struct CapabilitiesResponse {
    pub supported_contract_versions: Vec<u32>,
    pub model: String,
    pub profile: String,
    pub max_request_bytes: usize,
    pub max_response_bytes: usize,
    pub max_stream_event_bytes: usize,
    /// Context window configured for this serving, when the runtime reports it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<u32>,
    /// The license the library records for the served model.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub license: Option<ModelLicense>,
    /// Modalities the served model accepts and produces, from its runtime.
    pub modalities: ModalitySet,
    pub capabilities: Vec<CapabilityDescriptor>,
    /// Whether the serving's server turns the model's tool-call markup into
    /// OpenAI `tool_calls`, with the parser it runs or why it runs none.
    /// Present for runtimes where Pumas chooses the parser (vLLM, SGLang).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<pumas_library::models::ServedOutputParsing>,
    /// Whether the serving's server returns the model's thinking apart from
    /// its answer, with the parser it runs or why it runs none. Present for
    /// runtimes where Pumas chooses the parser (vLLM, SGLang).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<pumas_library::models::ServedOutputParsing>,
    /// Whether the model's work runs on this machine or elsewhere: at a
    /// cloud provider, or at an external profile's server on another machine.
    pub execution_location: ExecutionLocation,
    /// The provider's state and facts. Present for a cloud provider's model.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote: Option<RemoteModelStatus>,
    /// What the provider charges, with its source and age.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pricing: Option<ModelPricing>,
    /// Why a cloud provider's model has no `pricing`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pricing_reason: Option<String>,
    /// The owner's data-handling choices for the provider, by control id.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub data_controls: BTreeMap<String, String>,
}
/// The license terms the library records for a model's files. Pumas downloads
/// weights for a caller and does not redistribute them; the terms are the
/// publisher's, and a caller decides whether its use complies.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ModelLicense {
    /// The license the publisher declares, as recorded (for example `mit`,
    /// or `other` when the terms are in the model card).
    pub declared: String,
    /// The stored license file, relative to the model's directory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub license_file: Option<String>,
    /// The stored model card, relative to the model's directory; it states
    /// the terms when `declared` is `other`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_card_file: Option<String>,
}
/// The state of a cloud provider's model, as last observed.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
pub struct RemoteModelStatus {
    pub provider_name: String,
    /// The provider's own id for the model.
    pub provider_model_id: String,
    /// The provider's state, or `rate_limited` when it asked to wait with this
    /// model alone. Consumers ignore states they do not know.
    pub state: ProviderState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state_reason: Option<String>,
    /// When the provider says to ask again. RFC 3339.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_at: Option<String>,
    /// `active`, `deprecated`, `retired`, or the provider's own word.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lifecycle: Option<String>,
    /// For display and grouping only; it identifies nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_family: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weights_repo: Option<String>,
    /// Whether the provider says what the model does. When it does not, the
    /// capabilities listed are those of the provider's endpoints, and the
    /// provider refuses what the model cannot do.
    pub capabilities_stated: bool,
    /// When the provider's model list was read (RFC 3339), and its URL.
    pub observed_at: String,
    pub source: String,
}
/// `GET /v1/served-models`: every served (model, profile) pair exactly once.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize)]
pub struct ServedModelsResponse {
    pub supported_contract_versions: Vec<u32>,
    pub max_request_bytes: usize,
    pub max_response_bytes: usize,
    pub max_stream_event_bytes: usize,
    pub models: Vec<ServedModelEntry>,
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize)]
pub struct ServedModelEntry {
    /// The served alias callers put in `model`.
    pub model: String,
    /// The exact profile callers put in `profile`.
    pub profile: String,
    /// The library model identifier behind the alias.
    pub model_id: String,
    /// Serving provider, for example `llama_cpp`, `onnx_runtime`, `torch`.
    pub provider: String,
    /// Serving load state, for example `loaded` or `loading`.
    pub load_state: String,
    /// Context window configured for this serving, when the runtime reports it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<u32>,
    /// True when the alias is also served by another profile; callers must send `profile`.
    pub profile_required: bool,
    /// The license the library records for the served model.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub license: Option<ModelLicense>,
    /// Modalities the served model accepts and produces, from its runtime.
    pub modalities: ModalitySet,
    pub capabilities: Vec<CapabilityDescriptor>,
    /// Whether the serving's server turns the model's tool-call markup into
    /// OpenAI `tool_calls`, with the parser it runs or why it runs none.
    /// Present for runtimes where Pumas chooses the parser (vLLM, SGLang).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<pumas_library::models::ServedOutputParsing>,
    /// Whether the serving's server returns the model's thinking apart from
    /// its answer, with the parser it runs or why it runs none. Present for
    /// runtimes where Pumas chooses the parser (vLLM, SGLang).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<pumas_library::models::ServedOutputParsing>,
    /// Whether the model's work runs on this machine or elsewhere: at a
    /// cloud provider, or at an external profile's server on another machine.
    pub execution_location: ExecutionLocation,
    /// The provider's state and facts. Present for a cloud provider's model.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote: Option<RemoteModelStatus>,
    /// What the provider charges, with its source and age.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pricing: Option<ModelPricing>,
    /// Why a cloud provider's model has no `pricing`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pricing_reason: Option<String>,
    /// The owner's data-handling choices for the provider, by control id.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub data_controls: BTreeMap<String, String>,
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize)]
pub struct CapabilityDescriptor {
    pub capability: Capability,
    pub semantic_task: SemanticTask,
    pub input_formats: Vec<InputFormat>,
    pub output_formats: Vec<OutputFormat>,
    /// Content modalities this capability accepts for this served model.
    pub input_modalities: Vec<Modality>,
    /// Modalities this capability produces.
    pub output_modalities: Vec<Modality>,
    pub streaming: bool,
    pub availability: Availability,
    pub option_bounds: Vec<OptionBound>,
    /// Named voices the runtime offers for `speech_generation`, when it
    /// reports any; `options.voice` must be one of them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub voices: Vec<String>,
    /// Options that take one of a set of named values, with the values the
    /// serving adapter accepts and its default when it declares one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub option_choices: Vec<OptionChoices>,
    /// Roles an image part may have for this served model, as its runtime
    /// declares them. Absent when image parts take no role.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub image_roles: Vec<ImageRole>,
}
/// A named-value option and the values a serving adapter accepts for it.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OptionChoices {
    pub option: ChoiceOptionName,
    /// Accepted values, as `options.<option>` takes them.
    pub values: Vec<String>,
    /// The value used when the option is omitted, when the adapter declares one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChoiceOptionName {
    /// `mesh_generation`: how the subject is cut from the image's background.
    BackgroundRemoval,
    /// `mesh_generation`: how the textured surface is unwrapped.
    UvUnwrap,
    /// `mesh_generation`: the texture encoding inside the GLB.
    TextureFormat,
    /// Image and video generation: the sampler that steps the denoiser, as
    /// the serving runtime names it (stable-diffusion.cpp: `euler`, `lcm`).
    SamplingMethod,
    /// Image and video generation: the denoiser sigma schedule, as the
    /// serving runtime names it.
    Scheduler,
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SemanticTask {
    ChatGeneration,
    TextGeneration,
    TextEmbedding,
    TextToImage,
    SpeechToText,
    AudioClassification,
    ImageToText,
    MultimodalEmbedding,
    Decision,
    Rerank,
    TextToVideo,
    #[serde(rename = "image_to_3d")]
    ImageTo3d,
    TextToSpeech,
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InputFormat {
    MessagesText,
    PngBase64,
    JpegBase64,
    MessagesImage,
    Text,
    TextBatch,
    PcmS16le,
    PcmF32le,
    ContentBatch,
    Decision,
    Rerank,
    /// Messages whose parts include audio or video.
    MessagesMultimodal,
    /// An audio file (`encoding: "file"`) Pumas decodes with the host's
    /// FFmpeg; WAV needs none.
    AudioFile,
    /// One prompt of text and media parts.
    Prompt,
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[cfg_attr(
    feature = "export-contract",
    schemars(rename = "CapabilityAvailability")
)]
pub enum Availability {
    Available,
    Unavailable {
        reason: AvailabilityReason,
        /// The reason in words, for people; callers branch on `reason`.
        detail: &'static str,
    },
}
impl Availability {
    /// Unavailable for `reason`, with its explanation.
    pub fn unavailable(reason: AvailabilityReason) -> Self {
        Self::Unavailable {
            reason,
            detail: reason.explanation(),
        }
    }
    pub fn available(&self) -> bool {
        matches!(self, Self::Available)
    }
    pub fn reason_text(&self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::Unavailable { reason, .. } => reason.description(),
        }
    }
}
impl AvailabilityReason {
    /// The code and its explanation, as logs and refusals report them.
    pub fn description(&self) -> &'static str {
        match self {
            Self::UnsupportedAdapter => {
                "unsupported_adapter: the serving provider has no adapter for this capability"
            }
            Self::UnknownModelTask => {
                "unknown_model_task: the model's library record does not state its task"
            }
            Self::ModelTaskMismatch => {
                "model_task_mismatch: the model's recorded task does not support this capability"
            }
            Self::RuntimeUnavailable => {
                "runtime_unavailable: the serving runtime is not ready for this model"
            }
            Self::MissingCredential => "missing_credential: the provider has no API key it accepts",
            Self::RateLimited => "rate_limited: the provider asked to wait",
            Self::Retired => "retired: the provider no longer serves this model",
        }
    }
    /// The explanation alone (the `detail` of an unavailable descriptor).
    pub fn explanation(&self) -> &'static str {
        let description = self.description();
        description
            .split_once(": ")
            .map_or(description, |(_, explanation)| explanation)
    }
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AvailabilityReason {
    UnsupportedAdapter,
    UnknownModelTask,
    ModelTaskMismatch,
    RuntimeUnavailable,
    /// The model's cloud provider has no API key, or rejected it.
    MissingCredential,
    /// The model's cloud provider asked to wait; see `remote.retry_at`.
    RateLimited,
    /// The model's cloud provider has retired it.
    Retired,
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize)]
pub struct OptionBound {
    pub option: OptionName,
    pub minimum: f64,
    pub maximum: f64,
    /// Accepted values are multiples of this, when the adapter declares one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub multiple_of: Option<f64>,
    /// With `multiple_of`: accepted values are `offset + k * multiple_of`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<f64>,
    /// The value the runtime uses when the option is omitted, when it
    /// declares one (a loaded video pipeline's own size, frames and rate).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<f64>,
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-contract", schemars(rename = "OperationOptionName"))]
pub enum OptionName {
    MaxTokens,
    Temperature,
    TopP,
    Dimensions,
    InputCount,
    InputCharacters,
    Width,
    Height,
    Seed,
    MaxOutputTokens,
    ImageBytes,
    ImagePixels,
    ImageCount,
    /// Decoded bytes of all images in one request.
    TotalImageBytes,
    /// Messages in one `image_messages` input.
    MessageCount,
    /// Content parts across one request.
    ContentParts,
    /// Tokens per input, including special tokens, from the served model's
    /// own positional limit.
    InputTokens,
    /// Documents returned by a `rerank` operation.
    TopN,
    /// Audio clips in one request.
    AudioCount,
    /// Decoded PCM bytes of all audio in one request.
    TotalAudioBytes,
    /// Seconds per audio clip.
    AudioSeconds,
    /// Sample rate of an audio clip, in Hz.
    SampleRate,
    /// Encoded bytes of all video clips in one request.
    TotalVideoBytes,
    /// Frames of a generated clip.
    Frames,
    /// Playback frames per second of a generated clip.
    Fps,
    /// Denoising steps of a generated clip.
    Steps,
    /// Guidance scale of a generated clip.
    Guidance,
    /// Geometry resolution of a generated mesh.
    Resolution,
    /// How far an edited image's source may change.
    Strength,
}

/// The single public request grammar for `/v1/model-operations`: a served
/// model, its input and the output it wants. `capability` and
/// `semantic_task` are optional selectors that narrow resolution; they never
/// grant runtime or model authority (`handlers/model_operations/modality.rs`).
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModalityRequest {
    pub contract_version: u32,
    pub request_id: String,
    pub model: String,
    #[serde(default)]
    pub profile: Option<String>,
    /// Optional explicit capability. When present, resolution only considers it.
    #[serde(default)]
    pub capability: Option<Capability>,
    pub input: Input,
    pub output: Output,
    #[serde(default)]
    pub semantic_task: Option<SemanticTask>,
    #[serde(default)]
    pub options: Option<OperationOptions>,
    #[serde(default)]
    pub stream: bool,
}

#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", schemars(rename = "ModalityInput"))]
pub enum Input {
    Text {
        text: String,
    },
    TextBatch {
        texts: Vec<String>,
    },
    Messages {
        messages: Vec<ModalityMessage>,
    },
    /// Messages whose content is a list of text and image parts.
    ImageMessages {
        messages: Vec<ImageMessage>,
    },
    Image {
        encoding: ImageEncoding,
        data_base64: String,
    },
    Audio {
        encoding: AudioEncoding,
        #[serde(default)]
        sample_rate_hz: u32,
        #[serde(default)]
        channels: u16,
        #[serde(default)]
        sample_count: u64,
        data_base64: String,
    },
    /// Items to embed together; each item produces one vector.
    ContentBatch {
        items: Vec<ContentItem>,
    },
    /// A state and typed questions for a native decision model.
    Decision {
        state: serde_json::Value,
        questions: std::collections::BTreeMap<String, DecisionQuestion>,
        #[serde(default)]
        images: Vec<DecisionImage>,
        #[serde(default)]
        audio: Vec<AudioClip>,
    },
    /// A query and the documents a reranker scores against it.
    Rerank {
        query: String,
        documents: Vec<String>,
    },
    /// One prompt of text and media parts, for generation.
    Prompt {
        parts: Vec<ContentPart>,
    },
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModalityMessage {
    pub role: Role,
    pub content: Content,
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
#[cfg_attr(feature = "export-contract", schemars(rename = "ModalityContent"))]
pub enum Content {
    Text(String),
    Parts(Vec<Part>),
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", schemars(rename = "ModalityPart"))]
pub enum Part {
    Text {
        text: String,
    },
    Image {
        encoding: ImageEncoding,
        data_base64: String,
        #[serde(default)]
        role: Option<ImageRole>,
    },
    Audio {
        encoding: AudioEncoding,
        #[serde(default)]
        sample_rate_hz: u32,
        #[serde(default)]
        channels: u16,
        #[serde(default)]
        sample_count: u64,
        data_base64: String,
    },
    Video {
        encoding: VideoEncoding,
        data_base64: String,
    },
}
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-contract", schemars(rename = "ModalityOutput"))]
pub enum Output {
    Text,
    EmbeddingsFloat32,
    PngBase64,
    Labels,
    PcmS16le,
    PcmF32le,
    Decisions,
    RelevanceScores,
    VideoArtifact,
    MeshArtifact,
}

/// `run_model_operation` (JSON-RPC, for the desktop): the
/// `POST /v1/model-operations` body. A JSON-RPC reply is one JSON value, so
/// `stream` must be false here.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunModelOperationParams {
    pub request: ModalityRequest,
}

/// The `run_model_operation` reply: the route's own success or error
/// envelope, as `POST /v1/model-operations` serializes it.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum ModelOperationReply {
    Completed(OperationResponse),
    Failed(ErrorResponse),
}

/// The `get_model_capabilities` reply: the `GET /v1/capabilities` body, or
/// the error envelope with its reason.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum ModelCapabilitiesReply {
    Described(Box<CapabilitiesResponse>),
    Failed(ErrorResponse),
}

#[cfg(test)]
mod availability_tests {
    use super::*;

    #[test]
    fn an_unavailable_descriptor_carries_its_reason_in_words() {
        for reason in [
            AvailabilityReason::UnsupportedAdapter,
            AvailabilityReason::UnknownModelTask,
            AvailabilityReason::ModelTaskMismatch,
            AvailabilityReason::RuntimeUnavailable,
            AvailabilityReason::MissingCredential,
            AvailabilityReason::RateLimited,
            AvailabilityReason::Retired,
        ] {
            let value = serde_json::to_value(Availability::unavailable(reason)).unwrap();
            let code = serde_json::to_value(reason).unwrap();
            assert_eq!(value["state"], "unavailable");
            assert_eq!(value["reason"], code);
            let detail = value["detail"].as_str().unwrap();
            assert!(!detail.is_empty() && !detail.contains(code.as_str().unwrap()));
            assert_eq!(
                reason.description(),
                format!("{}: {detail}", code.as_str().unwrap())
            );
        }
        assert_eq!(
            serde_json::to_value(Availability::Available).unwrap(),
            serde_json::json!({"state": "available"})
        );
    }
}

#[cfg(test)]
mod image_to_text_grammar_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn vision_named_dto_is_closed_and_preserves_image_parts() {
        let input = json!({"kind":"image_messages","messages":[{"role":"user","content":[{"kind":"text","text":"caption"},{"kind":"image","encoding":"jpeg","data_base64":"AA=="}]}]});
        let parsed: OperationInput = serde_json::from_value(input.clone()).unwrap();
        assert_eq!(serde_json::to_value(parsed).unwrap(), input);
        for bad in [
            json!({"kind":"image","encoding":"webp","data_base64":"AA=="}),
            json!({"kind":"image","encoding":"png","data_base64":"AA==","url":"file:///private"}),
            json!({"kind":"image_messages","messages":[{"role":"user","content":[{"kind":"audio","data_base64":"AA=="}]}]}),
            json!({"kind":"image_messages","messages":[{"role":"user","content":[{"kind":"text","text":"caption","provider_options":{}}]}]}),
        ] {
            assert!(serde_json::from_value::<OperationInput>(bad).is_err());
        }
    }

    #[test]
    fn vision_is_finite_and_legacy_messages_still_require_string_content() {
        assert_eq!(Capability::ImageToText.path(), Some("/v1/chat/completions"));
        assert!(!Capability::ImageToText.text_generation());
        assert_eq!(
            serde_json::to_value(Capability::ImageToText).unwrap(),
            "image_to_text"
        );
        assert!(serde_json::from_value::<OperationInput>(json!({"kind":"messages","messages":[{"role":"user","content":[{"kind":"image","encoding":"png","data_base64":"AA=="}]}]})).is_err());
        let raw = br#"{"kind":"image","encoding":"png","encoding":"jpeg","data_base64":"AA=="}"#;
        assert!(serde_json::from_slice::<OperationInput>(raw).is_err());
    }
}
