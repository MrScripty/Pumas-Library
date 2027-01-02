//! HTTP client for interacting with the Pumas Torch inference server.
//!
//! Provides model slot management (list, load, unload), device discovery,
//! and server configuration via the Torch server's REST API. The Torch server
//! is a Python-based inference engine managed as a subprocess by Pumas.
//!
//! ## API Surface
//!
//! - `/health`      — Server health check
//! - `/api/slots`   — List loaded model slots
//! - `/api/load`    — Load a model into a slot on a specific device
//! - `/api/unload`  — Unload a model slot
//! - `/api/status`  — Server status with resource usage
//! - `/api/devices` — Available compute devices
//! - `/api/configure` — Update server configuration
//!
//! ## API token
//!
//! Every Torch sidecar this backend launches shares one per-process API token
//! ([`pumas_library::runtime_profiles::torch_api_token`]) and refuses requests
//! without it. Only [`TorchClient::for_owned_sidecar`] sends that token, in the
//! `x-pumas-torch-token` header; the caller must have proved the endpoint is a
//! sidecar this backend owns. [`TorchClient::new`] targets any other Torch
//! server (external, remote, or caller-named) and never sends the token, so a
//! server the caller chose cannot learn the secret protecting owned sidecars.
//!
//! Clients never follow redirects, so a request cannot be forwarded to another
//! origin, and loopback servers are reached without any proxy.

use futures::StreamExt;
use pumas_library::config::AppId;
use pumas_library::runtime_profiles::{torch_api_token, TORCH_API_TOKEN_HEADER};
use pumas_library::{PumasError, Result};
use serde::{Deserialize, Serialize};
use std::net::IpAddr;
use std::time::Duration;
use tracing::{debug, info};

/// Default Torch server API base URL — delegates to [`AppId::Torch`].
fn default_base_url() -> &'static str {
    AppId::Torch.default_base_url()
}

/// Timeout for short API calls (list, status, devices).
pub const API_TIMEOUT: Duration = Duration::from_secs(10);

/// Timeout for model loading (can take minutes for large models).
const LOAD_TIMEOUT: Duration = Duration::from_secs(600);

/// Connection-establishment budget for image generation requests.
///
/// Generation itself is duration-unbounded (see
/// `docs/contracts/generation-lifetime.md`): once connected, an admitted
/// request may remain silent until its terminal result. Only establishing the
/// transport connection is bounded here.
pub const GENERATION_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Single owner of the Torch sidecar protocol version spoken by this build.
/// The installer recipe check and the runtime handshake both use this value.
pub const SUPPORTED_TORCH_PROTOCOL: u32 = 3;

/// Capability advertised by image-capable Torch sidecars.
pub const TORCH_IMAGE_GENERATION_CAPABILITY: &str = "image_generation";

/// Capability advertised by Torch sidecars whose image requests take
/// `steps` and `guidance`. Older sidecars refuse those fields.
pub const TORCH_IMAGE_SAMPLING_CAPABILITY: &str = "image_sampling";

/// Capability advertised by Torch sidecars that serve audio transcription.
pub const TORCH_AUDIO_TRANSCRIPTION_CAPABILITY: &str = "audio_transcription";

/// Capability advertised by Torch sidecars that synthesize speech.
pub const TORCH_SPEECH_GENERATION_CAPABILITY: &str = "speech_generation";

/// Sidecar model type of a slot loaded to transcribe speech.
pub const TORCH_SPEECH_RECOGNITION_MODEL_TYPE: &str = "speech-recognition";

/// Sidecar model type of a slot loaded to synthesize speech.
pub const TORCH_SPEECH_SYNTHESIS_MODEL_TYPE: &str = "speech-synthesis";

/// Capability advertised by Torch sidecars that can load text embedders.
pub const TORCH_TEXT_EMBEDDING_CAPABILITY: &str = "text_embedding";

/// Capability advertised by Torch sidecars that can load text rerankers.
pub const TORCH_RERANK_CAPABILITY: &str = "rerank";

/// Sidecar model type of a text embedder slot.
pub const TORCH_TEXT_EMBEDDING_MODEL_TYPE: &str = "text-embedding";

/// Sidecar model type of a text reranker slot.
pub const TORCH_TEXT_RERANK_MODEL_TYPE: &str = "text-rerank";

/// Capability advertised by Torch sidecars that serve diffusers video pipelines.
pub const TORCH_VIDEO_GENERATION_CAPABILITY: &str = "video_generation";

/// Sidecar model type of a diffusers video pipeline slot (ADR 0010).
pub const TORCH_VIDEO_MODEL_TYPE: &str = "diffusers-video";

/// Upper bound for one NDJSON event line from the video endpoint.
const MAX_VIDEO_EVENT_BYTES: usize = 64 * 1024;

/// Upper bound for a sidecar embeddings or rerank response body, the model
/// operations response bound.
const MAX_TEXT_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

/// Upper bound for a sidecar transcription response body.
const MAX_TRANSCRIPTION_RESPONSE_BYTES: usize = 256 * 1024;

/// Upper bound for a sidecar speech response body, the model operations
/// response bound.
const MAX_SPEECH_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

/// The largest PNG a picture of this size can need: PNG falls back to storing
/// pixels as they are, so four bytes a pixel, the container's framing and room
/// for metadata cover every picture. The sidecar derives the same bound
/// (`max_png_bytes` in `torch-server/image_api.py`).
fn max_png_bytes(width: u32, height: u32) -> u64 {
    let pixels = (u64::from(width) * u64::from(height)).saturating_mul(4);
    pixels.saturating_add(pixels / 64).saturating_add(64 * 1024)
}

/// The largest sidecar answer to an image request of this size: the PNG as
/// base64, and room for the other fields.
fn max_image_response_bytes(width: u32, height: u32) -> u64 {
    max_png_bytes(width, height)
        .div_ceil(3)
        .saturating_mul(4)
        .saturating_add(64 * 1024)
}

/// Helper to create a network error.
fn net_err(msg: String) -> PumasError {
    PumasError::Network {
        message: msg,
        cause: None,
    }
}

/// Whether a sidecar base URL names a loopback host (`localhost`, 127/8, `::1`).
fn is_loopback_base_url(base_url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(base_url) else {
        return false;
    };
    match url.host_str() {
        Some(host) if host.eq_ignore_ascii_case("localhost") => true,
        Some(host) => host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback()),
        None => false,
    }
}

/// Whether a client presents this backend's Torch API token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenScope {
    /// The destination is a sidecar this backend launched and owns.
    OwnedSidecar,
    /// Any other server; the token must never reach it.
    Unowned,
}

/// Shared transport policy for every Torch client.
fn sidecar_client_builder(base_url: &str, scope: TokenScope) -> reqwest::ClientBuilder {
    let mut builder = reqwest::Client::builder()
        .user_agent("pumas-library")
        // A redirect would forward the request (and any token) to another origin.
        .redirect(reqwest::redirect::Policy::none());
    if scope == TokenScope::OwnedSidecar {
        let mut token = reqwest::header::HeaderValue::from_str(torch_api_token())
            .expect("hex Torch API token is a valid header value");
        token.set_sensitive(true);
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::HeaderName::from_static(TORCH_API_TOKEN_HEADER),
            token,
        );
        builder = builder.default_headers(headers);
    }
    if is_loopback_base_url(base_url) {
        // A system proxy must never see loopback sidecar traffic or its token.
        builder.no_proxy()
    } else {
        builder
    }
}

/// The code of a typed sidecar refusal.
fn sidecar_code(body: &str) -> Option<String> {
    let answer = serde_json::from_str::<serde_json::Value>(body).ok()?;
    Some(answer.pointer("/detail/code")?.as_str()?.to_owned())
}

/// Reason text for a failed sidecar response.
///
/// Typed sidecar refusals carry `detail: {code, message}`; their message and
/// code are surfaced. Any other body is passed through unchanged.
fn sidecar_reason(body: &str) -> String {
    let detail = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|value| value.get("detail").cloned());
    match detail {
        Some(serde_json::Value::Object(detail)) => {
            match (
                detail.get("message").and_then(serde_json::Value::as_str),
                detail.get("code").and_then(serde_json::Value::as_str),
            ) {
                (Some(message), Some(code)) => format!("{message} ({code})"),
                (Some(message), None) => message.to_string(),
                _ => body.to_string(),
            }
        }
        Some(serde_json::Value::String(message)) => message,
        _ => body.to_string(),
    }
}

/// The sidecar's answer when it did not unload a slot.
struct UnloadRefusal {
    status: reqwest::StatusCode,
    body: String,
}

impl UnloadRefusal {
    fn error(self) -> PumasError {
        PumasError::TorchInference {
            message: format!(
                "Unload returned {}: {}",
                self.status,
                sidecar_reason(&self.body)
            ),
        }
    }
}

// =============================================================================
// Types
// =============================================================================

/// Compute device identifier for model placement.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputeDevice {
    /// CPU inference.
    Cpu,
    /// NVIDIA CUDA GPU (by index).
    Cuda(u32),
    /// Apple Metal Performance Shaders.
    Mps,
    /// Let the server choose the best available device.
    Auto,
}

impl ComputeDevice {
    /// Serialize to the string format used by the Python server.
    pub fn to_server_string(&self) -> String {
        match self {
            ComputeDevice::Cpu => "cpu".to_string(),
            ComputeDevice::Cuda(idx) => format!("cuda:{}", idx),
            ComputeDevice::Mps => "mps".to_string(),
            ComputeDevice::Auto => "auto".to_string(),
        }
    }

    /// Parse from the string format used by the Python server.
    pub fn from_server_string(s: &str) -> Self {
        match s {
            "cpu" => ComputeDevice::Cpu,
            "mps" => ComputeDevice::Mps,
            "auto" => ComputeDevice::Auto,
            s if s.starts_with("cuda:") => {
                let idx = s[5..].parse::<u32>().unwrap_or(0);
                ComputeDevice::Cuda(idx)
            }
            _ => ComputeDevice::Auto,
        }
    }
}

/// State of a model slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotState {
    /// Slot registered but model not loaded.
    Unloaded,
    /// Model is currently being loaded.
    Loading,
    /// Model is loaded and ready for inference.
    Ready,
    /// Model is being unloaded.
    Unloading,
    /// Error occurred during load/unload.
    Error,
}

/// A model slot in the Torch inference server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelSlot {
    /// Unique slot identifier.
    pub slot_id: String,
    /// Display name for the model.
    pub model_name: String,
    /// Path to the model files on disk.
    pub model_path: String,
    /// Assigned compute device.
    pub device: String,
    /// Current slot state.
    pub state: SlotState,
    /// GPU memory usage in bytes (if on a GPU device).
    #[serde(default)]
    pub gpu_memory_bytes: Option<u64>,
    /// RAM usage in bytes (if on CPU).
    #[serde(default)]
    pub ram_memory_bytes: Option<u64>,
    /// Model type (e.g., "text-generation", "dllm", "sherry").
    #[serde(default)]
    pub model_type: Option<String>,
    /// Generation facts a video pipeline slot declares (ADR 0010).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<VideoGenerationFacts>,
    /// What an image slot's requests may carry besides text; `None` from a
    /// sidecar that does not report it, whose image requests are text only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_generation: Option<ImageGenerationFacts>,
}

/// What the loaded image pipelines take, derived by the sidecar from their
/// own calls and from the counterparts diffusers maps the package to.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ImageGenerationFacts {
    /// The package generates from a prompt alone. An edit package does not.
    pub accepts_text: bool,
    /// A request with a source image and no mask; `None` when nothing runs it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<ImageEditFacts>,
    /// A request with a source image and its mask.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mask: Option<ImageEditFacts>,
}

/// What one kind of edit takes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct ImageEditFacts {
    /// The request may set how far the source changes.
    pub accepts_strength: bool,
    /// The strength the pipeline uses when a request sets none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_strength: Option<f64>,
}

/// What a loaded video pipeline declares about the clips it can generate,
/// derived by the sidecar from the package's own components.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoGenerationFacts {
    /// Width and height must be multiples of this.
    pub dimension_multiple: u32,
    /// `frames - 1` must be a multiple of this.
    pub frame_multiple: u32,
    /// The pipeline takes a conditioning image.
    pub accepts_image: bool,
    #[serde(default)]
    pub default_fps: Option<u32>,
    #[serde(default)]
    pub default_frames: Option<u32>,
    #[serde(default)]
    pub default_width: Option<u32>,
    #[serde(default)]
    pub default_height: Option<u32>,
    pub memory_policy: String,
    /// Request options (`steps`, `guidance`) the pipeline takes; `None` from
    /// a sidecar that does not report them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sampling_options: Option<Vec<String>>,
    /// The same for the pipeline an image request runs, when one is loaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_sampling_options: Option<Vec<String>>,
}

/// One video generation request to the private endpoint.
#[derive(Debug, Clone, Serialize)]
pub struct VideoGenerationRequest {
    pub model_id: String,
    pub prompt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<serde_json::Value>,
    pub width: u32,
    pub height: u32,
    pub frames: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fps: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<u32>,
    /// Denoising steps; omitted, the pipeline's own default applies.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steps: Option<u32>,
    /// Guidance scale, finite and non-negative; omitted, the pipeline's own
    /// default applies.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guidance: Option<f64>,
    /// A staging directory inside the sidecar's output root.
    pub output_dir: String,
}

/// Progress of an admitted video generation.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct VideoProgress {
    pub phase: String,
    pub step: u32,
    pub total_steps: u32,
}

/// The sidecar's terminal result: the file it wrote and the clip's facts.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct VideoGenerationResult {
    pub file: String,
    pub media_type: String,
    pub width: u32,
    pub height: u32,
    pub frames: u32,
    pub fps: u32,
    pub seed: u32,
    #[serde(default)]
    pub duration_seconds: Option<f64>,
    #[serde(default)]
    pub memory_policy: Option<String>,
}

/// The sidecar load type of a Diffusers image package.
pub const TORCH_IMAGE_MODEL_TYPE: &str = "diffusers-image";

/// Information about an available compute device.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceInfo {
    /// Device identifier (e.g., "cpu", "cuda:0", "mps").
    pub device_id: String,
    /// Human-readable name (e.g., "NVIDIA RTX 4090").
    pub name: String,
    /// Total memory in bytes.
    pub memory_total: u64,
    /// Available memory in bytes.
    pub memory_available: u64,
    /// Whether the device is currently usable.
    pub is_available: bool,
}

/// Server configuration for the Torch inference process.
///
/// Local-only loopback binding is the default. Non-loopback binding is supported only when
/// `lan_access` is explicitly enabled here, and the Python sidecar separately requires both
/// `PUMAS_TORCH_ALLOW_LAN=1` and `PUMAS_TORCH_API_TOKEN` before accepting LAN traffic.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TorchServerConfig {
    /// Port of the sidecar HTTP server (its private, OpenAI-shaped routes
    /// and the Pumas control routes).
    pub api_port: u16,
    /// Host to bind to ("127.0.0.1" for local only, "0.0.0.0" for LAN).
    pub host: String,
    /// Maximum models to keep loaded simultaneously.
    pub max_loaded_models: usize,
    /// Whether LAN access is enabled (user opt-in).
    pub lan_access: bool,
}

impl Default for TorchServerConfig {
    fn default() -> Self {
        Self {
            api_port: 8400,
            host: "127.0.0.1".to_string(),
            max_loaded_models: 4,
            lan_access: false,
        }
    }
}

impl TorchServerConfig {
    /// Validate host/LAN policy before sending it to the Torch server.
    pub fn validate(&self) -> Result<()> {
        let host: IpAddr = self.host.parse().map_err(|_| PumasError::InvalidParams {
            message: format!(
                "Torch server host must be an IP address, got '{}'",
                self.host
            ),
        })?;

        if !self.lan_access && !host.is_loopback() {
            return Err(PumasError::InvalidParams {
                message: format!(
                    "Torch LAN access must be enabled for non-loopback host '{}'",
                    self.host
                ),
            });
        }

        Ok(())
    }
}

/// Server status including all loaded slots and device information.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TorchServerStatus {
    /// Whether the server is running and healthy.
    pub running: bool,
    /// All model slots.
    pub slots: Vec<ModelSlot>,
    /// Available compute devices.
    pub devices: Vec<DeviceInfo>,
    /// Current server configuration.
    #[serde(default)]
    pub config: Option<TorchServerConfig>,
}

// =============================================================================
// Response types (internal, for deserializing server responses)
// =============================================================================

#[derive(Debug, Deserialize)]
struct SlotsResponse {
    slots: Vec<ModelSlot>,
}

#[derive(Debug, Deserialize)]
struct DevicesResponse {
    devices: Vec<DeviceInfo>,
}

#[derive(Debug, Deserialize)]
struct LoadResponse {
    slot: ModelSlot,
}

#[derive(Debug, Deserialize)]
struct HealthResponse {
    status: String,
}

/// Sidecar handshake: liveness, protocol version and capability advertisement.
///
/// `status` and `protocol` are required: a body that omits them or reports
/// them with the wrong JSON type is malformed, not merely incompatible.
/// `capabilities` is additive and defaults to empty, so a legacy body without
/// it parses as incompatible (missing capability) rather than malformed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TorchHandshake {
    /// Liveness marker reported by the sidecar (`ok` when healthy).
    pub status: String,
    /// Sidecar protocol version; must equal [`SUPPORTED_TORCH_PROTOCOL`].
    pub protocol: u32,
    /// Capability names advertised by the sidecar.
    #[serde(default)]
    pub capabilities: Vec<String>,
}

/// One owned incompatibility reason for a Torch sidecar handshake.
///
/// Each variant maps to a distinct boundary outcome so callers can tell
/// malformed handshakes, protocol mismatches, missing capabilities, and
/// unreachable sidecars apart instead of sharing one generic error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TorchCompatibilityError {
    /// The sidecar process is not alive (`status` is not `"ok"`).
    NotLive { status: String },
    /// The sidecar speaks a different protocol than this build requires.
    ProtocolMismatch { actual: u32, expected: u32 },
    /// The sidecar protocol matches but it does not advertise image work.
    MissingCapability { capability: &'static str },
}

impl TorchCompatibilityError {
    /// Stable code identifying the incompatibility reason.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotLive { .. } => "torch_not_live",
            Self::ProtocolMismatch { .. } => "torch_protocol_mismatch",
            Self::MissingCapability { .. } => "torch_missing_capability",
        }
    }
}

impl std::fmt::Display for TorchCompatibilityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotLive { status } => {
                write!(f, "Torch sidecar is not live (status {status:?})")
            }
            Self::ProtocolMismatch { actual, expected } => write!(
                f,
                "Torch sidecar protocol {actual} is incompatible; this build requires protocol {expected}"
            ),
            Self::MissingCapability { capability } => write!(
                f,
                "Torch sidecar does not advertise the '{capability}' capability"
            ),
        }
    }
}

impl std::error::Error for TorchCompatibilityError {}

/// Typed failure for fetching and checking a Torch sidecar handshake.
///
/// Unreachable, malformed, and incompatible sidecars fail with distinct
/// reasons so serving, listing, and admission boundaries can map each one to
/// its owning outcome instead of sharing a generic error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TorchHandshakeFailure {
    /// The sidecar could not be reached or did not answer successfully.
    Unavailable(String),
    /// The sidecar answered, but not with the handshake shape.
    Malformed(String),
    /// The handshake parsed but is not live, current-protocol, or capable.
    Incompatible(TorchCompatibilityError),
}

impl TorchHandshakeFailure {
    /// Stable code identifying the failure reason.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unavailable(_) => "torch_unavailable",
            Self::Malformed(_) => "torch_malformed_handshake",
            Self::Incompatible(error) => error.code(),
        }
    }
}

impl std::fmt::Display for TorchHandshakeFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(message) | Self::Malformed(message) => f.write_str(message),
            Self::Incompatible(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for TorchHandshakeFailure {}

impl TorchHandshake {
    /// Liveness check, independent of protocol and capability state.
    pub fn is_live(&self) -> bool {
        self.status == "ok"
    }

    /// Exact protocol agreement with this build, independent of liveness
    /// and capability state.
    pub fn protocol_matches(&self) -> bool {
        self.protocol == SUPPORTED_TORCH_PROTOCOL
    }

    /// Image-capability advertisement, independent of liveness, protocol,
    /// and ready-slot state. A ready slot is checked separately through
    /// [`TorchClient::list_slots`]; this advertisement alone never admits
    /// a model for image work.
    pub fn has_image_capability(&self) -> bool {
        self.has_capability(TORCH_IMAGE_GENERATION_CAPABILITY)
    }

    /// Whether the sidecar advertises `capability`.
    pub fn has_capability(&self, capability: &str) -> bool {
        self.capabilities.iter().any(|name| name == capability)
    }

    /// Require liveness, the supported protocol, and the image-generation
    /// capability, reporting the first failure with its owning reason.
    pub fn check_image_compatible(&self) -> std::result::Result<(), TorchCompatibilityError> {
        self.check_compatible(TORCH_IMAGE_GENERATION_CAPABILITY)
    }

    /// Require liveness, the supported protocol, and `capability`, reporting
    /// the first failure with its owning reason.
    pub fn check_compatible(
        &self,
        capability: &'static str,
    ) -> std::result::Result<(), TorchCompatibilityError> {
        if !self.is_live() {
            return Err(TorchCompatibilityError::NotLive {
                status: self.status.clone(),
            });
        }
        if !self.protocol_matches() {
            return Err(TorchCompatibilityError::ProtocolMismatch {
                actual: self.protocol,
                expected: SUPPORTED_TORCH_PROTOCOL,
            });
        }
        if !self.has_capability(capability) {
            return Err(TorchCompatibilityError::MissingCapability { capability });
        }
        Ok(())
    }

    /// Returns true when the sidecar speaks the supported protocol and
    /// advertises image generation.
    pub fn is_image_compatible(&self) -> bool {
        self.check_image_compatible().is_ok()
    }
}

/// Typed image-generation result from the Torch sidecar (private boundary).
/// The gateway projects this into the public response shape.
#[derive(Debug, Clone, PartialEq)]
pub struct TorchImageResult {
    /// Base64-encoded PNG bytes.
    pub png_base64: String,
    /// Seed used for the generation.
    pub seed: u32,
    /// Denoising steps reported by the adapter.
    pub steps: u32,
    /// Guidance scale reported by the adapter.
    pub guidance: f64,
    /// Memory policy reported by the adapter.
    pub memory_policy: String,
    /// Generation duration in seconds reported by the sidecar.
    pub duration_seconds: f64,
}

/// Decoded image-generation failures from the Torch sidecar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TorchImageError {
    /// Sidecar is busy with another image operation.
    RuntimeBusy,
    /// No slot holds the requested image model.
    ModelUnavailable,
    /// The slot model does not support image generation.
    UnsupportedModel,
    /// The requested dimensions exceed the adapter's supported maximum,
    /// refused at admission before any generation. Carries that maximum in
    /// output pixels when the provider reports it.
    DimensionsExceedLimit { max_pixels: Option<u64> },
    /// The sidecar ran out of GPU memory.
    OutOfMemory,
    /// Generation was cancelled (client disconnect or explicit stop).
    Cancelled,
    /// The sidecar reported an unclassified failure.
    BackendFailure,
    /// The sidecar response was not the typed image result.
    InvalidBackendResult,
    /// The model made a picture of another size than the request asked for.
    WrongSize { width: u32, height: u32 },
    /// The answer holds more bytes than a picture of the requested size can
    /// take.
    TooManyBytes { max_bytes: u64 },
    /// No connection to the sidecar was made: it did not get the request.
    Unreached,
    /// The sidecar's answer was lost: it may have done the operation.
    Transport,
    /// The loaded pipeline takes no such option (`guidance`, `strength`),
    /// refused before any generation.
    UnsupportedOption { option: Option<String> },
    /// The loaded pipelines do not serve such a request: `text` alone, an
    /// `image`, or an image with its `mask`.
    UnsupportedInput { input: Option<String> },
    /// The sidecar could not read the source image or its mask.
    UnusableImage,
    /// The mask marks nothing at the size the pipeline works in.
    MaskTooSmall,
    /// The strength leaves none of `steps` inference steps to run.
    StrengthTooLow { steps: Option<u64> },
}

/// One image generation request to the private endpoint.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TorchImageRequest {
    pub model_id: String,
    pub prompt: String,
    pub width: u32,
    pub height: u32,
    pub seed: Option<u32>,
    #[serde(flatten)]
    pub sampling: TorchImageSampling,
    /// The picture to change; absent, the image is made from the prompt.
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub edit: Option<TorchImageEdit>,
}

/// A source image to edit, where it may change, and how far.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TorchImageEdit {
    pub image: TorchEncodedImage,
    /// The size of `image`: white changes, black is kept.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mask: Option<TorchEncodedImage>,
    /// 0 to 1; absent, the pipeline's own default applies.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strength: Option<f64>,
}

/// An image as the sidecar decodes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TorchEncodedImage {
    /// `png` or `jpeg`.
    pub encoding: &'static str,
    pub data_base64: String,
}

/// Sampling an image request states, or the model's saved settings choose for
/// it. A `None` leaves the pipeline's own default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct TorchImageSampling {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steps: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guidance: Option<f64>,
}

impl TorchImageSampling {
    /// True when neither option is chosen: the request carries neither.
    pub fn is_empty(&self) -> bool {
        self.steps.is_none() && self.guidance.is_none()
    }
}

impl TorchImageError {
    fn not_answered(error: reqwest::Error) -> Self {
        if error.is_connect() {
            Self::Unreached
        } else {
            Self::Transport
        }
    }

    /// Stable provider error code for this failure.
    pub fn code(&self) -> &'static str {
        match self {
            Self::RuntimeBusy => "runtime_busy",
            Self::ModelUnavailable => "model_unavailable",
            Self::UnsupportedModel => "unsupported_model",
            Self::DimensionsExceedLimit { .. } => "dimensions_exceed_limit",
            Self::OutOfMemory => "out_of_memory",
            Self::Cancelled => "cancelled",
            Self::BackendFailure => "backend_failure",
            Self::InvalidBackendResult | Self::WrongSize { .. } | Self::TooManyBytes { .. } => {
                "invalid_backend_result"
            }
            Self::Unreached | Self::Transport => "transport",
            Self::UnsupportedOption { .. } => "unsupported_option",
            Self::UnsupportedInput { .. } => "unsupported_input",
            Self::UnusableImage => "unusable_image",
            Self::MaskTooSmall => "mask_too_small",
            Self::StrengthTooLow { .. } => "strength_too_low",
        }
    }
}

impl std::fmt::Display for TorchImageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for TorchImageError {}

/// Transcript returned by the sidecar's private audio operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TorchTranscription {
    pub text: String,
    /// Generation reached the adapter's token bound instead of ending.
    pub length_limited: bool,
}

/// Decoded failures of a Torch sidecar operation (transcription, embeddings,
/// rerank).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TorchOperationError {
    /// The sidecar is busy with another operation on the model's device.
    RuntimeBusy,
    /// No ready slot holds the requested model.
    ModelUnavailable,
    /// The slot's model does not perform the requested operation.
    UnsupportedModel,
    /// The sidecar refused the request, with its reason.
    InvalidRequest(String),
    /// The sidecar ran out of GPU memory.
    OutOfMemory,
    /// The operation stopped (client disconnect or cancellation).
    Cancelled,
    /// The model failed on input it was given, with the sidecar's reason.
    ModelFailure(String),
    /// The sidecar reported an unclassified failure.
    BackendFailure,
    /// The sidecar response was not the operation's typed result.
    InvalidBackendResult,
    /// No connection to the sidecar was made: it did not get the request.
    Unreached,
    /// The sidecar's answer was lost: it may have done the operation.
    Transport,
    /// The sidecar lacks something the operation needs (a host encoder, its
    /// output root), with its reason.
    Unavailable(String),
}

impl TorchOperationError {
    fn not_answered(error: reqwest::Error) -> Self {
        if error.is_connect() {
            Self::Unreached
        } else {
            Self::Transport
        }
    }

    /// Stable provider error code for this failure.
    pub fn code(&self) -> &'static str {
        match self {
            Self::RuntimeBusy => "runtime_busy",
            Self::ModelUnavailable => "model_unavailable",
            Self::UnsupportedModel => "unsupported_model",
            Self::InvalidRequest(_) => "invalid_request",
            Self::OutOfMemory => "out_of_memory",
            Self::Cancelled => "cancelled",
            Self::ModelFailure(_) => "model_failure",
            Self::BackendFailure => "backend_failure",
            Self::InvalidBackendResult => "invalid_backend_result",
            Self::Unreached | Self::Transport => "transport",
            Self::Unavailable(_) => "unavailable",
        }
    }
}

impl std::fmt::Display for TorchOperationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidRequest(reason) => write!(f, "invalid_request: {reason}"),
            Self::Unavailable(reason) => write!(f, "unavailable: {reason}"),
            Self::ModelFailure(reason) => write!(f, "model_failure: {reason}"),
            other => f.write_str(other.code()),
        }
    }
}

impl std::error::Error for TorchOperationError {}

fn decode_operation_error(status: reqwest::StatusCode, body: &[u8]) -> TorchOperationError {
    let detail = serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|value| value.get("detail").cloned());
    // The sidecar's request models refuse caller input (an empty list, a
    // blank query, too many items) with FastAPI's 422 list of field errors.
    // Its own bounds stay the authority; the reasons cross, never the input.
    if status == reqwest::StatusCode::UNPROCESSABLE_ENTITY {
        if let Some(reason) = detail.as_ref().and_then(validation_reason) {
            return TorchOperationError::InvalidRequest(reason);
        }
    }
    let field = |name: &str| {
        detail
            .as_ref()
            .and_then(|detail| detail.get(name))
            .and_then(serde_json::Value::as_str)
    };
    match field("code") {
        Some("runtime_busy") => TorchOperationError::RuntimeBusy,
        Some("model_unavailable") => TorchOperationError::ModelUnavailable,
        Some("unsupported_model") => TorchOperationError::UnsupportedModel,
        // The sidecar's refusal reasons name request fields, never paths.
        Some("invalid_request") => TorchOperationError::InvalidRequest(
            field("message")
                .unwrap_or("audio request refused")
                .chars()
                .take(512)
                .collect(),
        ),
        Some("out_of_memory") => TorchOperationError::OutOfMemory,
        Some("cancelled") => TorchOperationError::Cancelled,
        Some("encoder_unavailable" | "output_unavailable" | "package_unavailable") => {
            TorchOperationError::Unavailable(
                field("message")
                    .unwrap_or("the Torch runtime cannot write this output")
                    .chars()
                    .take(512)
                    .collect(),
            )
        }
        Some("model_failure") => match field("message") {
            Some(reason) => TorchOperationError::ModelFailure(reason.chars().take(512).collect()),
            None => TorchOperationError::BackendFailure,
        },
        _ => TorchOperationError::BackendFailure,
    }
}

/// One NDJSON event from the video endpoint.
#[derive(Debug, PartialEq)]
enum VideoEvent {
    Progress(VideoProgress),
    Result(VideoGenerationResult),
    Error(TorchOperationError),
}

fn decode_video_event(line: &[u8]) -> Option<VideoEvent> {
    let value: serde_json::Value = serde_json::from_slice(line).ok()?;
    match value.get("event")?.as_str()? {
        "progress" => serde_json::from_value(value).ok().map(VideoEvent::Progress),
        "result" => serde_json::from_value(value).ok().map(VideoEvent::Result),
        "error" => Some(VideoEvent::Error(decode_operation_error(
            reqwest::StatusCode::INTERNAL_SERVER_ERROR,
            &serde_json::to_vec(&serde_json::json!({"detail": value})).ok()?,
        ))),
        _ => None,
    }
}

/// `field: message` for each FastAPI validation error, without the input.
fn validation_reason(detail: &serde_json::Value) -> Option<String> {
    let reasons: Vec<String> = detail
        .as_array()?
        .iter()
        .filter_map(|error| {
            let message = error.get("msg")?.as_str()?;
            let message = message.strip_prefix("Value error, ").unwrap_or(message);
            let field = error
                .get("loc")
                .and_then(serde_json::Value::as_array)
                .map(|loc| {
                    loc.iter()
                        .skip_while(|part| part.as_str() == Some("body"))
                        .map(|part| match part {
                            serde_json::Value::String(name) => name.clone(),
                            other => other.to_string(),
                        })
                        .collect::<Vec<_>>()
                        .join(".")
                })
                .unwrap_or_default();
            Some(if field.is_empty() {
                message.to_string()
            } else {
                format!("{field}: {message}")
            })
        })
        .collect();
    (!reasons.is_empty()).then(|| reasons.join("; ").chars().take(512).collect())
}

#[derive(Debug, Deserialize)]
struct TranscriptionBody {
    text: String,
    finish_reason: String,
}

fn decode_transcription(
    body: &[u8],
) -> std::result::Result<TorchTranscription, TorchOperationError> {
    let parsed = serde_json::from_slice::<TranscriptionBody>(body)
        .map_err(|_| TorchOperationError::InvalidBackendResult)?;
    let length_limited = match parsed.finish_reason.as_str() {
        "stop" => false,
        "length" => true,
        _ => return Err(TorchOperationError::InvalidBackendResult),
    };
    Ok(TorchTranscription {
        text: parsed.text,
        length_limited,
    })
}

/// Speech returned by the sidecar's private synthesis operation: float PCM at
/// the model's own sample rate, in the typed audio primitive's shape.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TorchSpeech {
    /// Always `pcm_f32le`.
    pub encoding: String,
    pub sample_rate_hz: u32,
    pub channels: u16,
    /// Frames per channel.
    pub sample_count: u64,
    pub data_base64: String,
}

fn decode_speech(body: &[u8]) -> std::result::Result<TorchSpeech, TorchOperationError> {
    let parsed = serde_json::from_slice::<TorchSpeech>(body)
        .map_err(|_| TorchOperationError::InvalidBackendResult)?;
    let declared = parsed
        .sample_count
        .checked_mul(u64::from(parsed.channels) * 4)
        .ok_or(TorchOperationError::InvalidBackendResult)?;
    // The byte count must match the declared frames; the caller decodes and
    // checks the samples themselves.
    if parsed.encoding != "pcm_f32le"
        || !matches!(parsed.channels, 1 | 2)
        || parsed.sample_count == 0
        || (parsed.data_base64.len() as u64) != declared.div_ceil(3) * 4
    {
        return Err(TorchOperationError::InvalidBackendResult);
    }
    Ok(parsed)
}

/// Private sidecar success body for image generation.
#[derive(Debug, Deserialize)]
struct ImageSuccessBody {
    #[serde(default)]
    png_base64: Option<String>,
    #[serde(default)]
    seed: Option<u32>,
    #[serde(default)]
    steps: Option<u32>,
    #[serde(default)]
    guidance: Option<f64>,
    #[serde(default)]
    memory_policy: Option<String>,
    #[serde(default)]
    duration_seconds: Option<f64>,
}

/// Decode a sidecar error body (`detail.code`) into the typed failure.
/// Only known runtime codes are admitted; anything else is a backend failure
/// so backend paths and tracebacks are never forwarded.
///
/// There is no generation-deadline outcome: admitted generation has no total,
/// read, idle, or elapsed deadline. A legacy `deadline_exceeded` code is
/// therefore decoded as an unclassified backend failure, never as proof that
/// work stopped on time.
fn decode_image_error(body: &[u8]) -> TorchImageError {
    let detail = serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|value| value.get("detail").cloned());
    let code = detail
        .as_ref()
        .and_then(|detail| detail.get("code"))
        .and_then(serde_json::Value::as_str);
    // Only known names cross, never the provider's text.
    let named = |field: &str, known: &[&str]| {
        detail
            .as_ref()
            .and_then(|detail| detail.get(field))
            .and_then(serde_json::Value::as_str)
            .filter(|name| known.contains(name))
            .map(str::to_string)
    };
    match code {
        Some("runtime_busy") => TorchImageError::RuntimeBusy,
        Some("model_unavailable") => TorchImageError::ModelUnavailable,
        Some("unsupported_model") => TorchImageError::UnsupportedModel,
        // Only the typed limit crosses; the provider's message text does not.
        Some("dimensions_exceed_limit") => TorchImageError::DimensionsExceedLimit {
            max_pixels: detail
                .as_ref()
                .and_then(|detail| detail.get("max_pixels"))
                .and_then(serde_json::Value::as_u64)
                .filter(|max_pixels| *max_pixels > 0),
        },
        Some("out_of_memory") => TorchImageError::OutOfMemory,
        Some("cancelled") => TorchImageError::Cancelled,
        Some("invalid_backend_result") | Some("invalid_backend_response") => {
            let number = |field: &str| detail.as_ref()?.get(field)?.as_u64();
            let side = |field: &str| u32::try_from(number(field)?).ok();
            match (
                side("made_width"),
                side("made_height"),
                number("max_png_bytes"),
            ) {
                (Some(width), Some(height), _) => TorchImageError::WrongSize { width, height },
                (_, _, Some(max_bytes)) => TorchImageError::TooManyBytes { max_bytes },
                _ => TorchImageError::InvalidBackendResult,
            }
        }
        Some("unsupported_option") => TorchImageError::UnsupportedOption {
            option: named("option", &["steps", "guidance", "strength"]),
        },
        Some("unsupported_input") => TorchImageError::UnsupportedInput {
            input: named("input", &["text", "image", "mask"]),
        },
        Some("unusable_image") => TorchImageError::UnusableImage,
        Some("mask_too_small") => TorchImageError::MaskTooSmall,
        Some("strength_too_low") => TorchImageError::StrengthTooLow {
            steps: detail
                .as_ref()
                .and_then(|detail| detail.get("steps"))
                .and_then(serde_json::Value::as_u64),
        },
        _ => TorchImageError::BackendFailure,
    }
}

/// Decode one base64 character into its 6-bit value. Rejects whitespace and
/// non-alphabet characters so sidecar payloads are checked strictly.
fn base64_value(byte: u8) -> Option<u32> {
    match byte {
        b'A'..=b'Z' => Some((byte - b'A') as u32),
        b'a'..=b'z' => Some((byte - b'a' + 26) as u32),
        b'0'..=b'9' => Some((byte - b'0' + 52) as u32),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Strictly decode standard base64 without whitespace. Returns `None` for any
/// malformed input, including incorrect padding or trailing bits.
fn decode_base64_strict(input: &str) -> Option<Vec<u8>> {
    let bytes = input.as_bytes();
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut output = Vec::with_capacity(bytes.len() / 4 * 3);
    let total = bytes.len() / 4;
    for (index, chunk) in bytes.as_chunks::<4>().0.iter().enumerate() {
        let pad = chunk.iter().rev().take_while(|&&b| b == b'=').count();
        if pad > 2 {
            return None;
        }
        // Padding is only valid on the final quantum.
        if pad > 0 && index + 1 != total {
            return None;
        }
        let mut sextets = [0u32; 4];
        for (position, &byte) in chunk.iter().enumerate() {
            if byte == b'=' {
                // Padding may only fill the trailing pad slots.
                if position < 4 - pad {
                    return None;
                }
                sextets[position] = 0;
            } else {
                sextets[position] = base64_value(byte)?;
            }
        }
        let triple = (sextets[0] << 18) | (sextets[1] << 12) | (sextets[2] << 6) | sextets[3];
        output.push((triple >> 16) as u8);
        if pad < 2 {
            output.push((triple >> 8) as u8);
        }
        if pad == 0 {
            output.push(triple as u8);
        }
        // Non-zero trailing bits indicate a non-canonical encoding.
        if pad == 1 && (triple & 0xFF) != 0 {
            return None;
        }
        if pad == 2 && (triple & 0xFFFF) != 0 {
            return None;
        }
    }
    Some(output)
}

/// Read the `IHDR` dimensions of a PNG without image decoding. Returns
/// `(width, height)` or `None` when the bytes are not a PNG with a leading
/// `IHDR` chunk.
fn png_dimensions(png: &[u8]) -> Option<(u32, u32)> {
    const SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    // Signature (8) plus length (4), type (4), and IHDR data (13) = 29 bytes.
    if png.len() < 29 || &png[..8] != SIGNATURE {
        return None;
    }
    let length = u32::from_be_bytes([png[8], png[9], png[10], png[11]]);
    if length != 13 || &png[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
    let height = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
    if width == 0 || height == 0 {
        return None;
    }
    Some((width, height))
}

/// Validate a decoded sidecar success body against the private result
/// contract: every canonical required value must be present and well-formed,
/// the PNG must decode to the requested dimensions within the PNG bound, and
/// the whole-payload bound applies to the entire received body.
///
/// Unknown additive fields (for example `peak_vram_bytes`) are ignored here
/// and never projected publicly; invalid required data fails closed.
fn decode_image_result(
    body: &[u8],
    expected_width: u32,
    expected_height: u32,
) -> std::result::Result<TorchImageResult, TorchImageError> {
    let parsed = serde_json::from_slice::<ImageSuccessBody>(body).ok();
    let Some(ImageSuccessBody {
        png_base64: Some(png_base64),
        seed: Some(seed),
        steps: Some(steps),
        guidance: Some(guidance),
        memory_policy: Some(memory_policy),
        duration_seconds: Some(duration_seconds),
    }) = parsed
    else {
        return Err(TorchImageError::InvalidBackendResult);
    };
    if png_base64.is_empty()
        || memory_policy.trim().is_empty()
        || !guidance.is_finite()
        || !duration_seconds.is_finite()
        || duration_seconds < 0.0
    {
        return Err(TorchImageError::InvalidBackendResult);
    }
    let png = decode_base64_strict(&png_base64).ok_or(TorchImageError::InvalidBackendResult)?;
    let max_bytes = max_png_bytes(expected_width, expected_height);
    if png.len() as u64 > max_bytes {
        return Err(TorchImageError::TooManyBytes { max_bytes });
    }
    match png_dimensions(&png) {
        Some((width, height)) if width == expected_width && height == expected_height => {}
        Some((width, height)) => return Err(TorchImageError::WrongSize { width, height }),
        None => return Err(TorchImageError::InvalidBackendResult),
    }
    Ok(TorchImageResult {
        png_base64,
        seed,
        steps,
        guidance,
        memory_policy,
        duration_seconds,
    })
}

// =============================================================================
// Client
// =============================================================================

/// HTTP client for a running Torch inference server.
pub struct TorchClient {
    base_url: String,
    client: reqwest::Client,
    /// Client with extended timeout for model loading operations.
    load_client: reqwest::Client,
    /// Connection-bounded but duration-unbounded client for image generation
    /// and transcription: only connection establishment is bounded; an
    /// admitted request may stay connected and silent until its terminal result.
    image_client: reqwest::Client,
}

impl TorchClient {
    /// Create a client for a Torch server this backend does not own.
    ///
    /// The client never sends this backend's Torch API token, so it is safe
    /// for any caller-chosen, external or remote destination. A sidecar this
    /// backend launched refuses its requests; use [`Self::for_owned_sidecar`]
    /// once ownership of the endpoint is proven.
    ///
    /// If `base_url` is `None`, defaults to `http://127.0.0.1:8400`.
    pub fn new(base_url: Option<&str>) -> Self {
        Self::build(base_url.unwrap_or(default_base_url()), TokenScope::Unowned)
    }

    /// Create a client for a Torch sidecar this backend launched and owns.
    ///
    /// Every request except `/health` carries this backend's Torch API token.
    /// Pass only an endpoint taken from a current owned-process observation;
    /// any other destination would learn the secret that protects every
    /// sidecar this backend launches.
    pub fn for_owned_sidecar(endpoint_url: &str) -> Self {
        Self::build(endpoint_url, TokenScope::OwnedSidecar)
    }

    fn build(base_url: &str, scope: TokenScope) -> Self {
        let base_url = base_url.trim_end_matches('/').to_string();

        let client = sidecar_client_builder(&base_url, scope)
            .timeout(API_TIMEOUT)
            .build()
            .expect("failed to build reqwest client");

        let load_client = sidecar_client_builder(&base_url, scope)
            .timeout(LOAD_TIMEOUT)
            .build()
            .expect("failed to build reqwest load client");

        let image_client = sidecar_client_builder(&base_url, scope)
            .connect_timeout(GENERATION_CONNECT_TIMEOUT)
            .retry(reqwest::retry::never())
            .build()
            .expect("failed to build reqwest image client");

        Self {
            base_url,
            client,
            load_client,
            image_client,
        }
    }

    /// Check if the server is responding.
    pub async fn health_check(&self) -> Result<bool> {
        let url = format!("{}/health", self.base_url);
        debug!("Torch health check: {}", url);

        match self.client.get(&url).send().await {
            Ok(response) => {
                if response.status().is_success() {
                    let health: HealthResponse = response.json().await.map_err(|e| {
                        net_err(format!("Failed to parse Torch health response: {}", e))
                    })?;
                    Ok(health.status == "ok")
                } else {
                    Ok(false)
                }
            }
            Err(_) => Ok(false),
        }
    }

    /// Fetch the sidecar handshake (`status`, `protocol`, `capabilities`).
    ///
    /// A missing or mistyped body is malformed and fails here, before any
    /// protocol or capability classification.
    pub async fn handshake(&self) -> Result<TorchHandshake> {
        self.fetch_handshake()
            .await
            .map_err(|failure| match failure {
                TorchHandshakeFailure::Unavailable(message)
                | TorchHandshakeFailure::Malformed(message) => net_err(message),
                TorchHandshakeFailure::Incompatible(error) => PumasError::TorchInference {
                    message: error.to_string(),
                },
            })
    }

    /// Fetch the handshake with its owning failure reason: unreachable,
    /// malformed, or incompatible. Ready-slot state stays separate.
    async fn fetch_handshake(&self) -> std::result::Result<TorchHandshake, TorchHandshakeFailure> {
        let url = format!("{}/health", self.base_url);
        match self.client.get(&url).send().await {
            Ok(response) => Self::read_handshake(response).await,
            Err(e) => Err(TorchHandshakeFailure::Unavailable(format!(
                "Failed to connect to Torch server at {url}: {e}"
            ))),
        }
    }

    /// [`Self::check_runtime`], telling a sidecar that gave no answer from one
    /// that answered: `None` when the request timed out or failed in transport
    /// other than a refused connection, or a successful response's body broke
    /// off before it was complete (a busy sidecar may do this), otherwise the
    /// check's outcome.
    pub async fn answer_runtime_check(
        &self,
        capability: &'static str,
    ) -> Option<std::result::Result<TorchHandshake, TorchHandshakeFailure>> {
        let url = format!("{}/health", self.base_url);
        let response = match self.client.get(&url).send().await {
            Ok(response) => response,
            // Nothing listens there: an answer, not a busy sidecar.
            Err(e) if e.is_connect() && !e.is_timeout() => {
                return Some(Err(TorchHandshakeFailure::Unavailable(format!(
                    "Failed to connect to Torch server at {url}: {e}"
                ))))
            }
            Err(_) => return None,
        };
        let handshake = if response.status().is_success() {
            let body = Self::complete_body(response).await?;
            serde_json::from_slice::<TorchHandshake>(&body).map_err(|e| {
                TorchHandshakeFailure::Malformed(format!(
                    "Failed to parse Torch handshake response: {e}"
                ))
            })
        } else {
            // The refusal itself is the answer.
            Self::read_handshake(response).await
        };
        Some(handshake.and_then(|handshake| {
            handshake
                .check_compatible(capability)
                .map(|()| handshake)
                .map_err(TorchHandshakeFailure::Incompatible)
        }))
    }

    /// [`Self::list_slots`], with `None` when the request timed out or failed
    /// in transport other than a refused connection, or a successful
    /// response's body broke off before it was complete, rather than being
    /// answered.
    pub async fn answer_slots(&self) -> Option<Result<Vec<ModelSlot>>> {
        let url = format!("{}/api/slots", self.base_url);
        let response = match self.client.get(&url).send().await {
            Ok(response) => response,
            // Nothing listens there: an answer, not a busy sidecar.
            Err(e) if e.is_connect() && !e.is_timeout() => {
                return Some(Err(net_err(format!(
                    "Failed to connect to Torch server at {url}: {e}"
                ))))
            }
            Err(_) => return None,
        };
        if !response.status().is_success() {
            // The refusal itself is the answer.
            return Some(Self::read_slots(&url, response).await);
        }
        let body = Self::complete_body(response).await?;
        Some(
            serde_json::from_slice::<SlotsResponse>(&body)
                .map(|slots| slots.slots)
                .map_err(|e| {
                    net_err(format!(
                        "Failed to parse Torch slots response from {url}: {e}"
                    ))
                }),
        )
    }

    /// A response's complete body, or `None` when it broke off in transport
    /// or timed out: no complete answer arrived.
    async fn complete_body(response: reqwest::Response) -> Option<Vec<u8>> {
        response.bytes().await.ok().map(|body| body.to_vec())
    }

    async fn read_handshake(
        response: reqwest::Response,
    ) -> std::result::Result<TorchHandshake, TorchHandshakeFailure> {
        debug!("Torch handshake: {}", response.url());
        if !response.status().is_success() {
            let status = response.status();
            let body: String = response.text().await.unwrap_or_default();
            return Err(TorchHandshakeFailure::Unavailable(format!(
                "Torch handshake API returned {status}: {body}"
            )));
        }

        response.json().await.map_err(|e| {
            TorchHandshakeFailure::Malformed(format!(
                "Failed to parse Torch handshake response: {e}"
            ))
        })
    }

    /// Fetch the handshake and require the supported protocol plus the
    /// image-generation capability, keeping each failure reason distinct.
    pub async fn check_image_runtime(
        &self,
    ) -> std::result::Result<TorchHandshake, TorchHandshakeFailure> {
        self.check_runtime(TORCH_IMAGE_GENERATION_CAPABILITY).await
    }

    /// Fetch the handshake and require the supported protocol plus
    /// `capability`, keeping each failure reason distinct.
    pub async fn check_runtime(
        &self,
        capability: &'static str,
    ) -> std::result::Result<TorchHandshake, TorchHandshakeFailure> {
        let handshake = self.fetch_handshake().await?;
        handshake
            .check_compatible(capability)
            .map(|()| handshake)
            .map_err(TorchHandshakeFailure::Incompatible)
    }

    /// Require the supported protocol plus the image-generation capability.
    ///
    /// Each incompatibility keeps its owning reason: a malformed handshake
    /// body fails inside [`TorchClient::handshake`], while liveness, protocol
    /// mismatch, and missing capability fail here with distinct messages.
    /// An unreachable sidecar fails as a network error. Ready-slot state is
    /// checked separately through [`TorchClient::list_slots`]: compatibility
    /// alone never admits a model, and a ready slot never proves
    /// compatibility.
    pub async fn verify_image_runtime(&self) -> Result<TorchHandshake> {
        self.verify_runtime(TORCH_IMAGE_GENERATION_CAPABILITY).await
    }

    /// Require the supported protocol plus `capability`; see
    /// [`Self::verify_image_runtime`].
    pub async fn verify_runtime(&self, capability: &'static str) -> Result<TorchHandshake> {
        let handshake = self.handshake().await?;
        handshake
            .check_compatible(capability)
            .map(|()| handshake)
            .map_err(|error| PumasError::TorchInference {
                message: error.to_string(),
            })
    }

    /// Generate one image through the sidecar's private image boundary.
    ///
    /// Posts `request` as private JSON (`model_id`, not the public `model`
    /// contract; an omitted option is absent) and returns the typed result. The transport is
    /// connection-bounded but duration-unbounded: an admitted request may
    /// remain connected and silent until its terminal result, and elapsed
    /// time alone never fails it. Awaiting inline keeps disconnect
    /// propagation: dropping the future closes the sidecar request, which
    /// requests cancellation without proving that sidecar work stopped. A
    /// lost transport before a terminal result is an unknown outcome and is
    /// never replayed here.
    pub async fn generate_image(
        &self,
        request: &TorchImageRequest,
    ) -> std::result::Result<TorchImageResult, TorchImageError> {
        let url = format!("{}/api/images/generate", self.base_url);
        debug!(
            "Torch image generation for model '{}' at {}",
            request.model_id, url
        );

        let response = self
            .image_client
            .post(&url)
            .json(request)
            .send()
            .await
            .map_err(TorchImageError::not_answered)?;

        let status = response.status();
        // Bound the body while streaming by what the requested size can need,
        // instead of buffering an unbounded sidecar response.
        let max_bytes = max_image_response_bytes(request.width, request.height);
        let mut bytes = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| TorchImageError::Transport)?;
            if bytes.len().saturating_add(chunk.len()) as u64 > max_bytes {
                return Err(TorchImageError::TooManyBytes {
                    max_bytes: max_png_bytes(request.width, request.height),
                });
            }
            bytes.extend_from_slice(&chunk);
        }
        if !status.is_success() {
            return Err(decode_image_error(&bytes));
        }
        decode_image_result(&bytes, request.width, request.height)
    }

    /// Transcribe one recording through the sidecar's private audio operation.
    ///
    /// `audio` is the typed PCM part (`encoding`, `sample_rate_hz`,
    /// `channels`, `sample_count`, `data_base64`). Like image generation the
    /// transport is connection-bounded but duration-unbounded, and dropping
    /// the future asks the sidecar to stop.
    pub async fn transcribe_audio(
        &self,
        model_id: &str,
        audio: &serde_json::Value,
        language: &str,
    ) -> std::result::Result<TorchTranscription, TorchOperationError> {
        let url = format!("{}/api/audio/transcriptions", self.base_url);
        debug!("Torch transcription for model '{}' at {}", model_id, url);
        let body = serde_json::json!({
            "model_id": model_id,
            "audio": audio,
            "language": language,
        });
        let response = self
            .image_client
            .post(&url)
            .json(&body)
            .send()
            .await
            .map_err(TorchOperationError::not_answered)?;
        let status = response.status();
        let mut bytes = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| TorchOperationError::Transport)?;
            if bytes.len().saturating_add(chunk.len()) > MAX_TRANSCRIPTION_RESPONSE_BYTES {
                return Err(TorchOperationError::InvalidBackendResult);
            }
            bytes.extend_from_slice(&chunk);
        }
        if !status.is_success() {
            return Err(decode_operation_error(status, &bytes));
        }
        decode_transcription(&bytes)
    }

    /// Synthesize speech for `text` through the sidecar's private speech
    /// operation. Like transcription the transport is connection-bounded but
    /// duration-unbounded, and dropping the future asks the sidecar to stop.
    pub async fn synthesize_speech(
        &self,
        model_id: &str,
        text: &str,
        speaker_id: Option<u32>,
    ) -> std::result::Result<TorchSpeech, TorchOperationError> {
        let url = format!("{}/api/audio/speech", self.base_url);
        debug!("Torch speech synthesis for model '{}' at {}", model_id, url);
        let mut body = serde_json::json!({"model_id": model_id, "text": text});
        if let Some(speaker_id) = speaker_id {
            body["speaker_id"] = speaker_id.into();
        }
        let response = self
            .image_client
            .post(&url)
            .json(&body)
            .send()
            .await
            .map_err(TorchOperationError::not_answered)?;
        let status = response.status();
        let mut bytes = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| TorchOperationError::Transport)?;
            if bytes.len().saturating_add(chunk.len()) > MAX_SPEECH_RESPONSE_BYTES {
                return Err(TorchOperationError::InvalidBackendResult);
            }
            bytes.extend_from_slice(&chunk);
        }
        if !status.is_success() {
            return Err(decode_operation_error(status, &bytes));
        }
        decode_speech(&bytes)
    }

    /// Load a diffusers video pipeline package (the directory holding its
    /// `model_index.json`) into a slot.
    pub async fn load_video_model(
        &self,
        package_dir: &str,
        model_name: &str,
        device: &ComputeDevice,
    ) -> Result<ModelSlot> {
        self.load_request(
            package_dir,
            model_name,
            device,
            Some(TORCH_VIDEO_MODEL_TYPE),
            None,
            None,
        )
        .await
    }

    /// Generate one clip. Progress events reach `on_progress` as they arrive;
    /// the result names the file the sidecar wrote into the request's
    /// `output_dir`. A stream that ends without a terminal event is a
    /// transport loss: the outcome is unknown.
    pub async fn generate_video(
        &self,
        request: &VideoGenerationRequest,
        mut on_progress: impl FnMut(VideoProgress),
    ) -> std::result::Result<VideoGenerationResult, TorchOperationError> {
        let url = format!("{}/api/videos/generate", self.base_url);
        debug!(
            "Torch video generation for model '{}' at {}",
            request.model_id, url
        );
        let response = self
            .image_client
            .post(&url)
            .json(request)
            .send()
            .await
            .map_err(TorchOperationError::not_answered)?;
        let status = response.status();
        let mut stream = response.bytes_stream();
        let mut pending = Vec::new();
        if !status.is_success() {
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|_| TorchOperationError::Transport)?;
                if pending.len().saturating_add(chunk.len()) > MAX_VIDEO_EVENT_BYTES {
                    return Err(TorchOperationError::InvalidBackendResult);
                }
                pending.extend_from_slice(&chunk);
            }
            return Err(decode_operation_error(status, &pending));
        }
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| TorchOperationError::Transport)?;
            pending.extend_from_slice(&chunk);
            while let Some(end) = pending.iter().position(|byte| *byte == b'\n') {
                if end > MAX_VIDEO_EVENT_BYTES {
                    return Err(TorchOperationError::InvalidBackendResult);
                }
                let line: Vec<u8> = pending.drain(..=end).collect();
                let line = &line[..line.len() - 1];
                if line.iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                match decode_video_event(line) {
                    Some(VideoEvent::Progress(progress)) => on_progress(progress),
                    Some(VideoEvent::Result(result)) => return Ok(result),
                    Some(VideoEvent::Error(error)) => return Err(error),
                    None => return Err(TorchOperationError::InvalidBackendResult),
                }
            }
            if pending.len() > MAX_VIDEO_EVENT_BYTES {
                return Err(TorchOperationError::InvalidBackendResult);
            }
        }
        Err(TorchOperationError::Transport)
    }

    /// Embed texts with a loaded text embedder. The result is the sidecar's
    /// OpenAI-shaped body (`data[{index, embedding}]`, `usage`), for the
    /// caller's typed projection to check.
    pub async fn embed_text(
        &self,
        model_id: &str,
        input: &[String],
        dimensions: Option<u32>,
    ) -> std::result::Result<serde_json::Value, TorchOperationError> {
        let mut body = serde_json::json!({"model_id": model_id, "input": input});
        if let Some(dimensions) = dimensions {
            body["dimensions"] = dimensions.into();
        }
        self.text_operation("embeddings", &body).await
    }

    /// Score documents against a query with a loaded text reranker. The
    /// result is the sidecar's llama.cpp-shaped body (`results[{index,
    /// relevance_score}]` in document order, `usage`).
    pub async fn rerank_text(
        &self,
        model_id: &str,
        query: &str,
        documents: &[String],
    ) -> std::result::Result<serde_json::Value, TorchOperationError> {
        let body =
            serde_json::json!({"model_id": model_id, "query": query, "documents": documents});
        self.text_operation("rerank", &body).await
    }

    async fn text_operation(
        &self,
        operation: &str,
        body: &serde_json::Value,
    ) -> std::result::Result<serde_json::Value, TorchOperationError> {
        let url = format!("{}/api/text/{operation}", self.base_url);
        let response = self
            .image_client
            .post(&url)
            .json(body)
            .send()
            .await
            .map_err(TorchOperationError::not_answered)?;
        let status = response.status();
        let mut bytes = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| TorchOperationError::Transport)?;
            if bytes.len().saturating_add(chunk.len()) > MAX_TEXT_RESPONSE_BYTES {
                return Err(TorchOperationError::InvalidBackendResult);
            }
            bytes.extend_from_slice(&chunk);
        }
        if !status.is_success() {
            return Err(decode_operation_error(status, &bytes));
        }
        serde_json::from_slice(&bytes).map_err(|_| TorchOperationError::InvalidBackendResult)
    }

    /// Load a text embedder or reranker with the model's recorded
    /// sentence-transformers declarations, which decide what it computes.
    pub async fn load_text_encoder(
        &self,
        model_path: &str,
        model_name: &str,
        device: &ComputeDevice,
        model_type: &str,
        declarations: Option<&serde_json::Value>,
    ) -> Result<ModelSlot> {
        self.load_request(
            model_path,
            model_name,
            device,
            Some(model_type),
            None,
            declarations,
        )
        .await
    }

    /// List all model slots (loaded and unloaded).
    pub async fn list_slots(&self) -> Result<Vec<ModelSlot>> {
        let url = format!("{}/api/slots", self.base_url);
        debug!("Listing Torch model slots from {}", url);

        let response = self.client.get(&url).send().await.map_err(|e| {
            net_err(format!(
                "Failed to connect to Torch server at {}: {}",
                url, e
            ))
        })?;
        Self::read_slots(&url, response).await
    }

    async fn read_slots(url: &str, response: reqwest::Response) -> Result<Vec<ModelSlot>> {
        if !response.status().is_success() {
            let status = response.status();
            let body: String = response.text().await.unwrap_or_default();
            return Err(net_err(format!(
                "Torch API returned {}: {}",
                status,
                sidecar_reason(&body)
            )));
        }

        let slots_response: SlotsResponse = response.json().await.map_err(|e| {
            net_err(format!(
                "Failed to parse Torch slots response from {url}: {e}"
            ))
        })?;

        info!(
            "Torch server has {} model slots",
            slots_response.slots.len()
        );
        Ok(slots_response.slots)
    }

    /// Load a model into a slot on a specific compute device.
    pub async fn load_model(
        &self,
        model_path: &str,
        model_name: &str,
        device: &ComputeDevice,
        model_type: Option<&str>,
    ) -> Result<ModelSlot> {
        self.load_with_pipeline(model_path, model_name, device, model_type, None)
            .await
    }

    /// Load a Diffusers image package: a whole pipeline package, or a
    /// package of single-file transformers over `base_pipeline`, the
    /// library-resolved base pipeline package its record declares.
    pub async fn load_image_model(
        &self,
        model_path: &str,
        model_name: &str,
        device: &ComputeDevice,
        base_pipeline: Option<&str>,
    ) -> Result<ModelSlot> {
        self.load_with_pipeline(
            model_path,
            model_name,
            device,
            Some(TORCH_IMAGE_MODEL_TYPE),
            base_pipeline,
        )
        .await
    }

    async fn load_with_pipeline(
        &self,
        model_path: &str,
        model_name: &str,
        device: &ComputeDevice,
        model_type: Option<&str>,
        pipeline_path: Option<&str>,
    ) -> Result<ModelSlot> {
        self.load_request(
            model_path,
            model_name,
            device,
            model_type,
            pipeline_path,
            None,
        )
        .await
    }

    async fn load_request(
        &self,
        model_path: &str,
        model_name: &str,
        device: &ComputeDevice,
        model_type: Option<&str>,
        pipeline_path: Option<&str>,
        declarations: Option<&serde_json::Value>,
    ) -> Result<ModelSlot> {
        let url = format!("{}/api/load", self.base_url);
        info!(
            "Loading model '{}' on {} from {}",
            model_name,
            device.to_server_string(),
            model_path
        );

        let mut body = serde_json::json!({
            "model_path": model_path,
            "model_name": model_name,
            "device": device.to_server_string(),
        });

        if let Some(mt) = model_type {
            body["model_type"] = serde_json::Value::String(mt.to_string());
        }
        if let Some(path) = pipeline_path {
            body["pipeline_path"] = serde_json::Value::String(path.to_string());
        }
        if let Some(declarations) = declarations {
            body["declarations"] = declarations.clone();
        }

        let response = self
            .load_client
            .post(&url)
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                net_err(format!(
                    "Failed to send load request to Torch server: {}",
                    e
                ))
            })?;

        if !response.status().is_success() {
            let status = response.status();
            let body: String = response.text().await.unwrap_or_default();
            return Err(PumasError::TorchInference {
                message: format!("Load returned {}: {}", status, sidecar_reason(&body)),
            });
        }

        let load_response: LoadResponse = response
            .json()
            .await
            .map_err(|e| net_err(format!("Failed to parse Torch load response: {}", e)))?;

        info!(
            "Model '{}' loaded into slot '{}' on {}",
            model_name, load_response.slot.slot_id, load_response.slot.device
        );
        Ok(load_response.slot)
    }

    /// Unload a model from a slot.
    pub async fn unload_model(&self, slot_id: &str) -> Result<()> {
        self.unload(slot_id).await?.map_err(UnloadRefusal::error)
    }

    /// Unload a model from a slot, unless its device is at work. Returns `false`
    /// then: the sidecar still computes, also for a client that has left until
    /// that work has stopped.
    pub async fn unload_model_unless_busy(&self, slot_id: &str) -> Result<bool> {
        self.unload_model_when_idle(slot_id, Duration::ZERO).await
    }

    /// Unload a model from a slot once its device is idle, which the sidecar
    /// waits for this long. It takes nothing new for the slot meanwhile, and the
    /// unload goes before later work for other slots of the device.
    pub async fn unload_model_when_idle(&self, slot_id: &str, wait: Duration) -> Result<bool> {
        match self.unload_waiting(slot_id, wait).await? {
            Ok(()) => Ok(true),
            Err(refusal) if sidecar_code(&refusal.body).as_deref() == Some("runtime_busy") => {
                Ok(false)
            }
            Err(refusal) => Err(refusal.error()),
        }
    }

    /// Unload a slot that may already be gone. Returns `false` when the
    /// sidecar answers that no such slot exists (another caller released
    /// it first), which leaves nothing held.
    pub async fn unload_slot_if_present(&self, slot_id: &str) -> Result<bool> {
        match self.unload(slot_id).await? {
            Ok(()) => Ok(true),
            Err(refusal) if refusal.status == reqwest::StatusCode::NOT_FOUND => {
                info!("Slot '{}' was already released", slot_id);
                Ok(false)
            }
            Err(refusal) => Err(refusal.error()),
        }
    }

    async fn unload(&self, slot_id: &str) -> Result<std::result::Result<(), UnloadRefusal>> {
        self.unload_waiting(slot_id, Duration::ZERO).await
    }

    async fn unload_waiting(
        &self,
        slot_id: &str,
        wait: Duration,
    ) -> Result<std::result::Result<(), UnloadRefusal>> {
        let url = format!("{}/api/unload", self.base_url);
        info!("Unloading Torch model slot '{}'", slot_id);

        let mut body = serde_json::json!({ "slot_id": slot_id });
        if !wait.is_zero() {
            body["wait_seconds"] = wait.as_secs_f64().into();
        }

        let response = self
            .client
            .post(&url)
            .timeout(API_TIMEOUT + wait)
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                net_err(format!(
                    "Failed to send unload request to Torch server: {}",
                    e
                ))
            })?;

        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Ok(Err(UnloadRefusal { status, body }));
        }

        info!("Slot '{}' unloaded", slot_id);
        Ok(Ok(()))
    }

    /// Get full server status including all slots and device info.
    pub async fn get_status(&self) -> Result<TorchServerStatus> {
        let url = format!("{}/api/status", self.base_url);
        debug!("Getting Torch server status from {}", url);

        let response = self.client.get(&url).send().await.map_err(|e| {
            net_err(format!(
                "Failed to connect to Torch server at {}: {}",
                url, e
            ))
        })?;

        if !response.status().is_success() {
            let status = response.status();
            let body: String = response.text().await.unwrap_or_default();
            return Err(net_err(format!(
                "Torch status API returned {}: {}",
                status,
                sidecar_reason(&body)
            )));
        }

        let status: TorchServerStatus = response
            .json()
            .await
            .map_err(|e| net_err(format!("Failed to parse Torch status response: {}", e)))?;

        Ok(status)
    }

    /// List available compute devices.
    pub async fn list_devices(&self) -> Result<Vec<DeviceInfo>> {
        let url = format!("{}/api/devices", self.base_url);
        debug!("Listing Torch compute devices from {}", url);

        let response = self.client.get(&url).send().await.map_err(|e| {
            net_err(format!(
                "Failed to connect to Torch server at {}: {}",
                url, e
            ))
        })?;

        if !response.status().is_success() {
            let status = response.status();
            let body: String = response.text().await.unwrap_or_default();
            return Err(net_err(format!(
                "Torch devices API returned {}: {}",
                status,
                sidecar_reason(&body)
            )));
        }

        let devices_response: DevicesResponse = response
            .json()
            .await
            .map_err(|e| net_err(format!("Failed to parse Torch devices response: {}", e)))?;

        Ok(devices_response.devices)
    }

    /// Update server configuration.
    ///
    /// Note: changes to `host` or `api_port` require a server restart to take effect.
    ///
    /// Non-loopback binding is intentionally gated twice: this client rejects it unless
    /// `lan_access` is enabled, and the Python sidecar still requires explicit LAN env opt-in
    /// plus an API token before serving non-loopback traffic.
    pub async fn configure(&self, config: &TorchServerConfig) -> Result<()> {
        config.validate()?;

        let url = format!("{}/api/configure", self.base_url);
        info!("Configuring Torch server: {:?}", config);

        let response = self
            .client
            .post(&url)
            .json(config)
            .send()
            .await
            .map_err(|e| {
                net_err(format!(
                    "Failed to send configure request to Torch server: {}",
                    e
                ))
            })?;

        if !response.status().is_success() {
            let status = response.status();
            let body: String = response.text().await.unwrap_or_default();
            return Err(net_err(format!(
                "Torch configure API returned {}: {}",
                status,
                sidecar_reason(&body)
            )));
        }

        info!("Torch server configuration updated");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn image_generation_does_not_follow_provider_redirects() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let redirect = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let target = format!(
            "http://{}/api/images/generate",
            redirect.local_addr().unwrap()
        );
        let backend = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            loop {
                let mut bytes = [0; 1024];
                let count = socket.read(&mut bytes).await.unwrap();
                assert_ne!(count, 0);
                request.extend_from_slice(&bytes[..count]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            assert!(request.starts_with(b"POST /api/images/generate "));
            socket.write_all(format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: {target}\r\nContent-Length: 0\r\n\r\n").as_bytes()).await.unwrap();
        });
        let result = TorchClient::for_owned_sidecar(&endpoint)
            .generate_image(&image_request())
            .await;
        assert!(result.is_err());
        backend.await.unwrap();
        assert!(futures::poll!(Box::pin(redirect.accept())).is_pending());
    }

    fn image_request() -> TorchImageRequest {
        TorchImageRequest {
            model_id: "fixture".into(),
            prompt: "synthetic".into(),
            width: 1,
            height: 1,
            seed: None,
            sampling: TorchImageSampling::default(),
            edit: None,
        }
    }

    #[test]
    fn a_text_request_carries_what_it_did_before_edits() {
        let mut request = image_request();
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            serde_json::json!({
                "model_id": "fixture", "prompt": "synthetic", "width": 1, "height": 1, "seed": null
            })
        );
        request.sampling = TorchImageSampling {
            steps: Some(8),
            guidance: Some(0.0),
        };
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            serde_json::json!({
                "model_id": "fixture", "prompt": "synthetic", "width": 1, "height": 1,
                "seed": null, "steps": 8, "guidance": 0.0
            })
        );
    }

    #[test]
    fn an_edit_adds_its_image_mask_and_strength_and_omits_what_it_does_not_set() {
        let part = |data: &str| TorchEncodedImage {
            encoding: "png",
            data_base64: data.into(),
        };
        let mut request = image_request();
        request.edit = Some(TorchImageEdit {
            image: part("aW1n"),
            mask: None,
            strength: None,
        });
        let body = serde_json::to_value(&request).unwrap();
        assert_eq!(
            body["image"],
            serde_json::json!({"encoding": "png", "data_base64": "aW1n"})
        );
        assert!(body.get("mask").is_none() && body.get("strength").is_none());
        request.edit = Some(TorchImageEdit {
            image: part("aW1n"),
            mask: Some(part("bWFz")),
            strength: Some(0.5),
        });
        let body = serde_json::to_value(&request).unwrap();
        assert_eq!(body["mask"]["data_base64"], "bWFz");
        assert_eq!(body["strength"], 0.5);
    }

    #[test]
    fn an_image_slot_reports_its_inputs_and_an_older_one_reports_none() {
        let mut slot = serde_json::json!({
            "slot_id": "s", "model_name": "m", "model_path": "/m", "device": "cuda:0",
            "state": "ready", "model_type": "diffusers-image"
        });
        let older: ModelSlot = serde_json::from_value(slot.clone()).unwrap();
        assert_eq!(older.image_generation, None);
        slot["image_generation"] = serde_json::json!({
            "accepts_text": true, "mask": {"accepts_strength": true, "default_strength": 1.0}
        });
        let slot: ModelSlot = serde_json::from_value(slot).unwrap();
        assert_eq!(
            slot.image_generation,
            Some(ImageGenerationFacts {
                accepts_text: true,
                image: None,
                mask: Some(ImageEditFacts {
                    accepts_strength: true,
                    default_strength: Some(1.0),
                }),
            })
        );
    }

    /// Accept one request, return its raw head, and answer with `response`.
    async fn serve_once(
        listener: tokio::net::TcpListener,
        response: &'static str,
    ) -> tokio::task::JoinHandle<String> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let mut bytes = [0; 1024];
                let count = socket.read(&mut bytes).await.unwrap();
                assert_ne!(count, 0);
                request.extend_from_slice(&bytes[..count]);
            }
            socket.write_all(response.as_bytes()).await.unwrap();
            String::from_utf8_lossy(&request).to_ascii_lowercase()
        })
    }

    const EMPTY_SLOTS: &str = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 12\r\n\r\n{\"slots\":[]}";

    fn video_request() -> VideoGenerationRequest {
        VideoGenerationRequest {
            model_id: "video/wan".into(),
            prompt: "a kingfisher".into(),
            image: None,
            width: 832,
            height: 480,
            frames: 49,
            fps: Some(16),
            seed: Some(7),
            steps: None,
            guidance: None,
            output_dir: "/staging/x".into(),
        }
    }

    #[test]
    fn video_request_sends_sampling_options_only_when_requested() {
        let omitted = serde_json::to_value(video_request()).unwrap();
        assert!(omitted.get("steps").is_none() && omitted.get("guidance").is_none());
        let requested = VideoGenerationRequest {
            steps: Some(8),
            guidance: Some(3.5),
            ..video_request()
        };
        let value = serde_json::to_value(requested).unwrap();
        assert_eq!(value["steps"], 8);
        assert_eq!(value["guidance"], 3.5);
    }

    fn http_response(status: &str, content_type: &str, body: &str) -> &'static str {
        Box::leak(
            format!(
                "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .into_boxed_str(),
        )
    }

    #[tokio::test]
    async fn video_generation_reports_progress_then_its_result() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let body = concat!(
            "{\"event\":\"progress\",\"phase\":\"denoising\",\"step\":1,\"total_steps\":2}\n",
            "{\"event\":\"progress\",\"phase\":\"denoising\",\"step\":2,\"total_steps\":2}\n",
            "{\"event\":\"result\",\"file\":\"video.mp4\",\"media_type\":\"video/mp4\",",
            "\"width\":832,\"height\":480,\"frames\":49,\"fps\":16,\"seed\":7}\n"
        );
        let backend = serve_once(
            listener,
            http_response("200 OK", "application/x-ndjson", body),
        )
        .await;
        let mut steps = Vec::new();
        let result = TorchClient::new(Some(&endpoint))
            .generate_video(&video_request(), |progress| steps.push(progress.step))
            .await
            .unwrap();
        assert_eq!(steps, [1, 2]);
        assert_eq!(
            (result.file.as_str(), result.frames, result.fps),
            ("video.mp4", 49, 16)
        );
        let request = backend.await.unwrap();
        assert!(request.starts_with("post /api/videos/generate "));
        assert!(request.contains("\"output_dir\":\"/staging/x\""));
    }

    #[tokio::test]
    async fn a_refused_connection_is_told_apart_from_a_lost_answer() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let client = TorchClient::new(Some(&endpoint));
        let ask = || client.rerank_text("model", "query", &[]);
        let (answer, ()) = tokio::join!(ask(), async {
            drop(listener.accept().await.unwrap());
        });
        assert_eq!(answer, Err(TorchOperationError::Transport));
        drop(listener);
        assert_eq!(ask().await, Err(TorchOperationError::Unreached));
    }

    #[tokio::test]
    async fn video_generation_without_a_terminal_event_is_an_unknown_outcome() {
        for (body, expected) in [
            (
                "{\"event\":\"progress\",\"phase\":\"denoising\",\"step\":1,\"total_steps\":2}\n",
                TorchOperationError::Transport,
            ),
            (
                "{\"event\":\"error\",\"code\":\"out_of_memory\",\"message\":\"OOM\"}\n",
                TorchOperationError::OutOfMemory,
            ),
            (
                "{\"event\":\"surprise\"}\n",
                TorchOperationError::InvalidBackendResult,
            ),
            // One complete line over the event bound is refused, not decoded.
            (
                &*Box::leak(format!("{}\n", " ".repeat(70_000)).into_boxed_str()),
                TorchOperationError::InvalidBackendResult,
            ),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let backend = serve_once(
                listener,
                http_response("200 OK", "application/x-ndjson", body),
            )
            .await;
            let error = TorchClient::new(Some(&endpoint))
                .generate_video(&video_request(), |_| {})
                .await
                .unwrap_err();
            assert_eq!(error, expected, "{body}");
            backend.await.unwrap();
        }
    }

    #[tokio::test]
    async fn video_generation_refusals_before_streaming_keep_their_reason() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let body =
            "{\"detail\":{\"code\":\"encoder_unavailable\",\"message\":\"ffmpeg is not on PATH\"}}";
        let backend = serve_once(
            listener,
            http_response("503 Service Unavailable", "application/json", body),
        )
        .await;
        let error = TorchClient::new(Some(&endpoint))
            .generate_video(&video_request(), |_| {})
            .await
            .unwrap_err();
        assert_eq!(
            error,
            TorchOperationError::Unavailable("ffmpeg is not on PATH".into())
        );
        backend.await.unwrap();
    }

    /// Headers promise a longer body than arrives before the connection
    /// closes: the body breaks off in transport.
    const CUT_OFF_SLOTS: &str = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{\"slots\":";

    #[tokio::test]
    async fn a_status_body_cut_off_in_transport_is_no_answer() {
        for path in ["/health", "/api/slots"] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let backend = serve_once(listener, CUT_OFF_SLOTS).await;
            let client = TorchClient::for_owned_sidecar(&endpoint);
            if path == "/health" {
                assert!(client
                    .answer_runtime_check(TORCH_IMAGE_GENERATION_CAPABILITY)
                    .await
                    .is_none());
            } else {
                assert!(client.answer_slots().await.is_none());
            }
            assert!(backend.await.unwrap().contains(path));
        }
    }

    #[tokio::test]
    async fn a_complete_status_body_that_cannot_be_read_is_an_answer() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let backend = serve_once(
            listener,
            http_response("200 OK", "application/json", "{\"slots\":"),
        )
        .await;
        let answer = TorchClient::for_owned_sidecar(&endpoint)
            .answer_slots()
            .await
            .expect("a complete body is an answer");
        assert!(answer.unwrap_err().to_string().contains("parse"));
        backend.await.unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let backend = serve_once(listener, EMPTY_SLOTS).await;
        let slots = TorchClient::for_owned_sidecar(&endpoint)
            .answer_slots()
            .await
            .expect("a complete body is an answer")
            .unwrap();
        assert!(slots.is_empty());
        backend.await.unwrap();
    }

    #[tokio::test]
    async fn owned_sidecar_requests_carry_the_launch_token() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let backend = serve_once(listener, EMPTY_SLOTS).await;
        let slots = TorchClient::for_owned_sidecar(&endpoint)
            .list_slots()
            .await
            .unwrap();
        assert!(slots.is_empty());
        let request = backend.await.unwrap();
        assert!(request.starts_with("get /api/slots "));
        assert!(request.contains(&format!("{TORCH_API_TOKEN_HEADER}: {}", torch_api_token())));
    }

    #[tokio::test]
    async fn unowned_server_requests_never_carry_the_launch_token() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let backend = serve_once(listener, EMPTY_SLOTS).await;
        let slots = TorchClient::new(Some(&endpoint))
            .list_slots()
            .await
            .unwrap();
        assert!(slots.is_empty());
        let request = backend.await.unwrap();
        assert!(request.starts_with("get /api/slots "));
        assert!(!request.contains(TORCH_API_TOKEN_HEADER));
        assert!(!request.contains(torch_api_token()));
    }

    #[tokio::test]
    async fn control_requests_do_not_follow_redirects_and_report_typed_reasons() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let backend = serve_once(
            listener,
            "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://192.0.2.1/api/slots\r\nContent-Length: 0\r\n\r\n",
        )
        .await;
        let result = TorchClient::for_owned_sidecar(&endpoint).list_slots().await;
        backend.await.unwrap();
        assert!(result.unwrap_err().to_string().contains("307"));

        let body = r#"{"detail":{"code":"unauthorized","message":"Missing or invalid x-pumas-torch-token header"}}"#;
        assert_eq!(
            sidecar_reason(body),
            "Missing or invalid x-pumas-torch-token header (unauthorized)"
        );
        assert_eq!(sidecar_reason(r#"{"detail":"legacy"}"#), "legacy");
        assert_eq!(sidecar_reason("plain"), "plain");
    }

    #[test]
    fn only_loopback_sidecars_bypass_proxies() {
        for url in [
            "http://127.0.0.1:8400",
            "http://localhost:8400",
            "http://LOCALHOST",
            "http://[::1]:8400",
            "http://127.1.2.3",
        ] {
            assert!(is_loopback_base_url(url), "{url}");
        }
        for url in ["http://192.168.1.4:8400", "http://example.com", "not a url"] {
            assert!(!is_loopback_base_url(url), "{url}");
        }
    }

    #[test]
    fn test_compute_device_roundtrip() {
        let devices = vec![
            (ComputeDevice::Cpu, "cpu"),
            (ComputeDevice::Cuda(0), "cuda:0"),
            (ComputeDevice::Cuda(1), "cuda:1"),
            (ComputeDevice::Mps, "mps"),
            (ComputeDevice::Auto, "auto"),
        ];

        for (device, expected_str) in devices {
            assert_eq!(device.to_server_string(), expected_str);
            assert_eq!(ComputeDevice::from_server_string(expected_str), device);
        }
    }

    #[test]
    fn test_compute_device_unknown_string() {
        let device = ComputeDevice::from_server_string("unknown");
        assert_eq!(device, ComputeDevice::Auto);
    }

    #[test]
    fn test_default_server_config() {
        let config = TorchServerConfig::default();
        assert_eq!(config.api_port, 8400);
        assert_eq!(config.host, "127.0.0.1");
        assert_eq!(config.max_loaded_models, 4);
        assert!(!config.lan_access);
    }

    #[test]
    fn test_torch_server_config_allows_loopback_without_lan_access() {
        let config = TorchServerConfig {
            host: "127.0.0.1".to_string(),
            lan_access: false,
            ..TorchServerConfig::default()
        };

        assert!(config.validate().is_ok());
    }

    #[test]
    fn test_torch_server_config_rejects_non_loopback_without_lan_access() {
        let config = TorchServerConfig {
            host: "0.0.0.0".to_string(),
            lan_access: false,
            ..TorchServerConfig::default()
        };

        let error = config.validate().unwrap_err();
        assert!(
            error.to_string().contains("LAN access must be enabled"),
            "{error}"
        );
    }

    #[test]
    fn test_torch_server_config_allows_non_loopback_with_lan_access() {
        let config = TorchServerConfig {
            host: "0.0.0.0".to_string(),
            lan_access: true,
            ..TorchServerConfig::default()
        };

        assert!(config.validate().is_ok());
    }

    #[test]
    fn test_slot_state_serialization() {
        let state = SlotState::Ready;
        let json = serde_json::to_string(&state).unwrap();
        assert_eq!(json, r#""ready""#);

        let deserialized: SlotState = serde_json::from_str(r#""loading""#).unwrap();
        assert_eq!(deserialized, SlotState::Loading);
    }

    #[test]
    fn test_model_slot_deserialization() {
        let json = r#"{
            "slot_id": "slot-1",
            "model_name": "Llama 3 8B",
            "model_path": "/models/llama3-8b",
            "device": "cuda:0",
            "state": "ready",
            "gpu_memory_bytes": 8589934592,
            "model_type": "text-generation"
        }"#;

        let slot: ModelSlot = serde_json::from_str(json).unwrap();
        assert_eq!(slot.slot_id, "slot-1");
        assert_eq!(slot.model_name, "Llama 3 8B");
        assert_eq!(slot.device, "cuda:0");
        assert_eq!(slot.state, SlotState::Ready);
        assert_eq!(slot.gpu_memory_bytes, Some(8589934592));
        assert_eq!(slot.model_type.as_deref(), Some("text-generation"));
    }

    #[test]
    fn supported_protocol_is_three() {
        assert_eq!(SUPPORTED_TORCH_PROTOCOL, 3);
    }

    #[test]
    fn generation_transport_is_connect_bounded_without_total_timeout() {
        // Only connection establishment is bounded; there is no total, read,
        // idle, or elapsed generation deadline anywhere on this path.
        assert_eq!(GENERATION_CONNECT_TIMEOUT, Duration::from_secs(10));
    }

    #[test]
    fn handshake_compat_requires_status_protocol_and_capability() {
        let compatible = TorchHandshake {
            status: "ok".to_string(),
            protocol: SUPPORTED_TORCH_PROTOCOL,
            capabilities: vec![TORCH_IMAGE_GENERATION_CAPABILITY.to_string()],
        };
        assert!(compatible.is_image_compatible());
        assert!(compatible.check_image_compatible().is_ok());

        for handshake in [
            TorchHandshake {
                status: "starting".to_string(),
                protocol: SUPPORTED_TORCH_PROTOCOL,
                capabilities: vec![TORCH_IMAGE_GENERATION_CAPABILITY.to_string()],
            },
            TorchHandshake {
                status: "ok".to_string(),
                protocol: 1,
                capabilities: vec![TORCH_IMAGE_GENERATION_CAPABILITY.to_string()],
            },
            TorchHandshake {
                status: "ok".to_string(),
                protocol: SUPPORTED_TORCH_PROTOCOL,
                capabilities: vec![],
            },
        ] {
            assert!(!handshake.is_image_compatible(), "{handshake:?}");
        }
    }

    #[test]
    fn handshake_compat_distinguishes_each_incompatibility() {
        // A protocol-2 sidecar speaks the old lifetime: exact protocol 3 is
        // required, so mixed versions cannot be admitted.
        let protocol_two = TorchHandshake {
            status: "ok".to_string(),
            protocol: 2,
            capabilities: vec![TORCH_IMAGE_GENERATION_CAPABILITY.to_string()],
        };
        assert_eq!(
            protocol_two.check_image_compatible(),
            Err(TorchCompatibilityError::ProtocolMismatch {
                actual: 2,
                expected: SUPPORTED_TORCH_PROTOCOL,
            })
        );

        let not_live = TorchHandshake {
            status: "starting".to_string(),
            protocol: SUPPORTED_TORCH_PROTOCOL,
            capabilities: vec![TORCH_IMAGE_GENERATION_CAPABILITY.to_string()],
        };
        assert_eq!(
            not_live.check_image_compatible(),
            Err(TorchCompatibilityError::NotLive {
                status: "starting".to_string(),
            })
        );

        let missing_capability = TorchHandshake {
            status: "ok".to_string(),
            protocol: SUPPORTED_TORCH_PROTOCOL,
            capabilities: vec!["other".to_string()],
        };
        assert_eq!(
            missing_capability.check_image_compatible(),
            Err(TorchCompatibilityError::MissingCapability {
                capability: TORCH_IMAGE_GENERATION_CAPABILITY,
            })
        );

        // Liveness, protocol, and capability checks stay independent of the
        // ready-slot check: no handshake result admits a model by itself.
        assert!(!protocol_two.protocol_matches());
        assert!(missing_capability.protocol_matches());
        assert!(missing_capability.is_live());
        assert!(!missing_capability.has_image_capability());
    }

    #[test]
    fn handshake_parses_legacy_health_without_capabilities_as_incompatible() {
        let handshake: TorchHandshake =
            serde_json::from_str(r#"{"status":"ok","protocol":3}"#).unwrap();
        assert!(!handshake.is_image_compatible());
        assert_eq!(
            handshake.check_image_compatible(),
            Err(TorchCompatibilityError::MissingCapability {
                capability: TORCH_IMAGE_GENERATION_CAPABILITY,
            })
        );
    }

    #[test]
    fn handshake_rejects_malformed_bodies_before_compat_classification() {
        // Missing `status` or `protocol`, or a mistyped protocol, is
        // malformed: it fails parsing rather than classifying as a protocol
        // mismatch or a missing capability.
        for body in [
            r#"{"protocol":3,"capabilities":["image_generation"]}"#,
            r#"{"status":"ok","capabilities":["image_generation"]}"#,
            r#"{"status":"ok","protocol":"3","capabilities":["image_generation"]}"#,
            r#"{"status":"ok","protocol":null}"#,
            r#"not json"#,
        ] {
            assert!(
                serde_json::from_str::<TorchHandshake>(body).is_err(),
                "{body}"
            );
        }
    }

    #[test]
    fn image_error_decoding_admits_only_known_codes() {
        for (body, expected) in [
            (
                r#"{"detail":{"code":"runtime_busy"}}"#,
                TorchImageError::RuntimeBusy,
            ),
            (
                r#"{"detail":{"code":"model_unavailable"}}"#,
                TorchImageError::ModelUnavailable,
            ),
            (
                r#"{"detail":{"code":"unsupported_model"}}"#,
                TorchImageError::UnsupportedModel,
            ),
            (
                r#"{"detail":{"code":"out_of_memory"}}"#,
                TorchImageError::OutOfMemory,
            ),
            (
                r#"{"detail":{"code":"cancelled"}}"#,
                TorchImageError::Cancelled,
            ),
            (
                r#"{"detail":{"code":"backend_failure"}}"#,
                TorchImageError::BackendFailure,
            ),
            (
                r#"{"detail":{"code":"invalid_backend_result"}}"#,
                TorchImageError::InvalidBackendResult,
            ),
            (
                r#"{"detail":{"code":"invalid_backend_response"}}"#,
                TorchImageError::InvalidBackendResult,
            ),
            (
                r#"{"detail":{"code":"invalid_backend_response","message":"/srv/x","made_width":640,"made_height":480}}"#,
                TorchImageError::WrongSize {
                    width: 640,
                    height: 480,
                },
            ),
            (
                r#"{"detail":{"code":"invalid_backend_response","png_bytes":99,"max_png_bytes":80}}"#,
                TorchImageError::TooManyBytes { max_bytes: 80 },
            ),
            (
                r#"{"detail":{"code":"invalid_backend_response","made_width":"wide","made_height":-1}}"#,
                TorchImageError::InvalidBackendResult,
            ),
            (
                r#"{"detail":{"code":"dimensions_exceed_limit","message":"/srv/x","max_pixels":4194304}}"#,
                TorchImageError::DimensionsExceedLimit {
                    max_pixels: Some(4_194_304),
                },
            ),
            (
                r#"{"detail":{"code":"dimensions_exceed_limit","max_pixels":"big"}}"#,
                TorchImageError::DimensionsExceedLimit { max_pixels: None },
            ),
            (
                r#"{"detail":{"code":"unsupported_option","message":"/srv/x","option":"guidance"}}"#,
                TorchImageError::UnsupportedOption {
                    option: Some("guidance".into()),
                },
            ),
            (
                r#"{"detail":{"code":"unsupported_option","option":"/srv/x"}}"#,
                TorchImageError::UnsupportedOption { option: None },
            ),
            (
                r#"{"detail":{"code":"unsupported_input","message":"/srv/x","input":"mask"}}"#,
                TorchImageError::UnsupportedInput {
                    input: Some("mask".into()),
                },
            ),
            (
                r#"{"detail":{"code":"unusable_image","message":"/srv/x"}}"#,
                TorchImageError::UnusableImage,
            ),
            (
                r#"{"detail":{"code":"mask_too_small","message":"/srv/x"}}"#,
                TorchImageError::MaskTooSmall,
            ),
            (
                r#"{"detail":{"code":"strength_too_low","message":"/srv/x","steps":8}}"#,
                TorchImageError::StrengthTooLow { steps: Some(8) },
            ),
        ] {
            assert_eq!(decode_image_error(body.as_bytes()), expected, "{body}");
        }
        // Unknown codes, tracebacks and non-JSON bodies never forward backend detail.
        // A legacy deadline code is unclassified: there is no deadline outcome.
        for body in [
            r#"{"detail":{"code":"totally_new","trace":"/srv/x.py"}}"#,
            r#"{"detail":{"code":"deadline_exceeded"}}"#,
            r#"{"detail":"plain string"}"#,
            r#"not json"#,
            r#""#,
        ] {
            assert_eq!(
                decode_image_error(body.as_bytes()),
                TorchImageError::BackendFailure,
                "{body}"
            );
        }
    }

    #[test]
    fn image_success_body_requires_every_typed_field() {
        let valid = serde_json::json!({
            "png_base64": "aGVsbG8=",
            "seed": 7,
            "steps": 8,
            "guidance": 0.0,
            "memory_policy": "sequential_cpu_offload",
            "duration_seconds": 1.5
        });
        let parsed: ImageSuccessBody = serde_json::from_value(valid).unwrap();
        assert_eq!(parsed.png_base64.as_deref(), Some("aGVsbG8="));

        let missing = serde_json::json!({
            "png_base64": "aGVsbG8=",
            "seed": 7
        });
        let parsed: ImageSuccessBody = serde_json::from_value(missing).unwrap();
        assert!(parsed.steps.is_none());
    }

    /// Minimal PNG with the given `IHDR` dimensions (signature plus `IHDR`
    /// header only; sufficient for the contract dimension check).
    fn fixture_png_bytes(width: u32, height: u32) -> Vec<u8> {
        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&width.to_be_bytes());
        png.extend_from_slice(&height.to_be_bytes());
        png.extend_from_slice(&[8, 2, 0, 0, 0]);
        png
    }

    fn fixture_base64(data: &[u8]) -> String {
        const ALPHABET: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut output = String::new();
        for chunk in data.chunks(3) {
            let mut triple = 0u32;
            for &byte in chunk {
                triple = (triple << 8) | byte as u32;
            }
            triple <<= 8 * (3 - chunk.len());
            let quads = [18, 12, 6, 0].map(|shift| ALPHABET[((triple >> shift) & 63) as usize]);
            let pad = 3 - chunk.len();
            for (index, &quad) in quads.iter().enumerate() {
                output.push(if index >= 4 - pad { '=' } else { quad as char });
            }
        }
        output
    }

    fn fixture_result_body(png_base64: &str) -> Vec<u8> {
        serde_json::json!({
            "png_base64": png_base64,
            "seed": 7,
            "steps": 8,
            "guidance": 0.0,
            "memory_policy": "sequential_cpu_offload",
            "duration_seconds": 1.5
        })
        .to_string()
        .into_bytes()
    }

    #[test]
    fn strict_base64_vectors_round_trip() {
        for (raw, encoded) in [
            (vec![0x68, 0x65, 0x6c, 0x6c, 0x6f], "aGVsbG8="),
            (vec![0x00], "AA=="),
            (vec![0xff, 0xff, 0xfe], "///+"),
            (vec![0x01, 0x02, 0x03], "AQID"),
            (vec![0x01, 0x02], "AQI="),
        ] {
            assert_eq!(fixture_base64(&raw), encoded, "{raw:?}");
            assert_eq!(decode_base64_strict(encoded), Some(raw), "{encoded}");
        }
        for bad in [
            "aGVsbG8",
            "aGVsbG8==",
            "a GVsbG8=",
            "aGVsbG8!",
            "====",
            "",
            "AB=C",
            "=ABC",
        ] {
            assert_eq!(decode_base64_strict(bad), None, "{bad}");
        }
    }

    #[test]
    fn image_result_accepts_canonical_fields_and_additive_private_data() {
        let png = fixture_base64(&fixture_png_bytes(512, 512));
        // Additive private fields (for example `peak_vram_bytes`) must not
        // fail decoding and must not appear in the typed result.
        let body = serde_json::json!({
            "png_base64": png,
            "seed": 7,
            "steps": 8,
            "guidance": 0.0,
            "memory_policy": "sequential_cpu_offload",
            "duration_seconds": 1.5,
            "peak_vram_bytes": 123456,
            "future_private_field": {"nested": true}
        })
        .to_string()
        .into_bytes();
        let result = decode_image_result(&body, 512, 512).unwrap();
        assert_eq!(result.seed, 7);
        assert_eq!(result.steps, 8);
        assert_eq!(result.png_base64, png);
        let projected = serde_json::to_value(&result.png_base64).unwrap();
        assert_eq!(projected, serde_json::Value::String(png));
    }

    #[test]
    fn image_result_rejects_invalid_required_data_and_dimension_mismatch() {
        let good_png = fixture_base64(&fixture_png_bytes(1280, 720));
        let good = fixture_result_body(&good_png);
        assert!(decode_image_result(&good, 1280, 720).is_ok());

        // Dimension mismatch, non-PNG bytes, and malformed base64 fail closed.
        assert_eq!(
            decode_image_result(&good, 512, 512),
            Err(TorchImageError::WrongSize {
                width: 1280,
                height: 720
            })
        );
        let not_png = fixture_result_body(&fixture_base64(b"hello"));
        assert_eq!(
            decode_image_result(&not_png, 1280, 720),
            Err(TorchImageError::InvalidBackendResult)
        );
        let bad_b64 = fixture_result_body("!!!not-base64!!!");
        assert_eq!(
            decode_image_result(&bad_b64, 1280, 720),
            Err(TorchImageError::InvalidBackendResult)
        );
        // Missing required values, blank policy, and non-finite scalars fail.
        let missing_steps = serde_json::json!({
            "png_base64": good_png, "seed": 7,
            "guidance": 0.0, "memory_policy": "x", "duration_seconds": 1.5
        })
        .to_string()
        .into_bytes();
        assert_eq!(
            decode_image_result(&missing_steps, 1280, 720),
            Err(TorchImageError::InvalidBackendResult)
        );
        let blank_policy = serde_json::json!({
            "png_base64": good_png, "seed": 7, "steps": 8,
            "guidance": 0.0, "memory_policy": "  ", "duration_seconds": 1.5
        })
        .to_string()
        .into_bytes();
        assert_eq!(
            decode_image_result(&blank_policy, 1280, 720),
            Err(TorchImageError::InvalidBackendResult)
        );
        // More bytes than a picture of the size can need fail even with valid
        // dimensions (the whole-payload bound is enforced separately on the
        // transport while streaming).
        let max_bytes = max_png_bytes(64, 64);
        let mut oversized = fixture_png_bytes(64, 64);
        oversized.extend(vec![0u8; max_bytes as usize]);
        let oversized_body = fixture_result_body(&fixture_base64(&oversized));
        assert_eq!(
            decode_image_result(&oversized_body, 64, 64),
            Err(TorchImageError::TooManyBytes { max_bytes })
        );
    }

    /// The bound follows the size asked for: a picture that does not compress
    /// is taken whole, whatever its size.
    #[tokio::test]
    async fn a_large_picture_that_does_not_compress_is_taken_whole() {
        // Uncompressed 2048x2048 RGB, as PNG stores what it cannot compress.
        let mut png = fixture_png_bytes(2048, 2048);
        png.extend(vec![0x5a; 2048 * 2048 * 3]);
        let png = fixture_base64(&png);
        let answer = |body: Vec<u8>| async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                assert_ne!(socket.read(&mut [0; 4096]).await.unwrap(), 0);
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
                // The client hangs up on an answer it refuses.
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(&body).await;
            });
            let request = TorchImageRequest {
                model_id: "fixture".into(),
                prompt: "kingfisher".into(),
                width: 2048,
                height: 2048,
                seed: None,
                sampling: TorchImageSampling::default(),
                edit: None,
            };
            TorchClient::new(Some(&url)).generate_image(&request).await
        };
        let result = answer(fixture_result_body(&png)).await.unwrap();
        assert_eq!(result.png_base64.len(), png.len());
        let max_bytes = max_png_bytes(2048, 2048);
        assert_eq!(
            answer(vec![
                b' ';
                max_image_response_bytes(2048, 2048) as usize + 1
            ])
            .await,
            Err(TorchImageError::TooManyBytes { max_bytes })
        );
    }

    #[test]
    fn image_bounds_do_not_overflow_for_any_size() {
        assert_eq!(max_png_bytes(1, 1), 4 + 64 * 1024);
        assert_eq!(max_png_bytes(u32::MAX, u32::MAX), u64::MAX);
        assert_eq!(max_image_response_bytes(u32::MAX, u32::MAX), u64::MAX);
    }

    #[test]
    fn test_device_info_deserialization() {
        let json = r#"{
            "device_id": "cuda:0",
            "name": "NVIDIA RTX 4090",
            "memory_total": 25769803776,
            "memory_available": 20000000000,
            "is_available": true
        }"#;

        let device: DeviceInfo = serde_json::from_str(json).unwrap();
        assert_eq!(device.device_id, "cuda:0");
        assert_eq!(device.name, "NVIDIA RTX 4090");
        assert!(device.is_available);
    }

    #[tokio::test]
    async fn transcription_posts_to_the_private_route_and_decodes_results() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let backend = serve_once(
            listener,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 43\r\n\r\n{\"text\":\"ask not\",\"finish_reason\":\"length\"}",
        )
        .await;
        let audio = serde_json::json!({"encoding": "pcm_s16le"});
        let result = TorchClient::for_owned_sidecar(&endpoint)
            .transcribe_audio("asr", &audio, "en")
            .await
            .unwrap();
        assert_eq!(
            result,
            TorchTranscription {
                text: "ask not".into(),
                length_limited: true
            }
        );
        assert!(backend
            .await
            .unwrap()
            .starts_with("post /api/audio/transcriptions "));
    }

    #[test]
    fn a_speech_model_that_does_not_process_a_recording_answers_with_the_reason() {
        let reason = "SomeModel could not process the recording";
        for (code, expected) in [
            (
                "package_unavailable",
                TorchOperationError::Unavailable(reason.into()),
            ),
            (
                "model_failure",
                TorchOperationError::ModelFailure(reason.into()),
            ),
        ] {
            let body = serde_json::json!({"detail": {"code": code, "message": reason}});
            assert_eq!(
                decode_operation_error(
                    reqwest::StatusCode::BAD_GATEWAY,
                    body.to_string().as_bytes(),
                ),
                expected
            );
        }
    }

    #[test]
    fn sidecar_request_validation_is_a_caller_error_with_its_reasons() {
        // FastAPI's 422 body for an empty document list and a blank query.
        let body = serde_json::json!({"detail": [
            {"type": "too_short", "loc": ["body", "documents"],
             "msg": "List should have at least 1 item after validation, not 0",
             "input": [], "ctx": {"field_type": "List", "min_length": 1}},
            {"type": "value_error", "loc": ["body", "query"],
             "msg": "Value error, query must be nonblank", "input": "  secret  "}
        ]});
        let error = decode_operation_error(
            reqwest::StatusCode::UNPROCESSABLE_ENTITY,
            body.to_string().as_bytes(),
        );
        let TorchOperationError::InvalidRequest(reason) = error else {
            panic!("expected a caller error, got {error:?}");
        };
        assert_eq!(
            reason,
            "documents: List should have at least 1 item after validation, not 0; \
             query: query must be nonblank"
        );
        assert!(!reason.contains("secret"));
        // The same body on another status is not trusted as caller input.
        assert_eq!(
            decode_operation_error(
                reqwest::StatusCode::INTERNAL_SERVER_ERROR,
                body.to_string().as_bytes()
            ),
            TorchOperationError::BackendFailure
        );
        // A 422 without field errors stays a backend failure.
        assert_eq!(
            decode_operation_error(reqwest::StatusCode::UNPROCESSABLE_ENTITY, b"{}"),
            TorchOperationError::BackendFailure
        );
    }

    #[test]
    fn speech_results_must_be_float_pcm_of_their_declared_length() {
        // Two mono float frames are 8 bytes: 12 base64 characters.
        let good = br#"{"encoding":"pcm_f32le","sample_rate_hz":24000,"channels":1,"sample_count":2,"data_base64":"AAAAAAAAgD8="}"#;
        let speech = decode_speech(good).unwrap();
        assert_eq!(
            (speech.sample_rate_hz, speech.channels, speech.sample_count),
            (24000, 1, 2)
        );
        for bad in [
            // Wrong encoding, frame count, channel count, or an extra field.
            r#"{"encoding":"pcm_s16le","sample_rate_hz":24000,"channels":1,"sample_count":2,"data_base64":"AAAAAAAAgD8="}"#,
            r#"{"encoding":"pcm_f32le","sample_rate_hz":24000,"channels":1,"sample_count":3,"data_base64":"AAAAAAAAgD8="}"#,
            r#"{"encoding":"pcm_f32le","sample_rate_hz":24000,"channels":3,"sample_count":2,"data_base64":"AAAAAAAAgD8="}"#,
            r#"{"encoding":"pcm_f32le","sample_rate_hz":24000,"channels":1,"sample_count":0,"data_base64":""}"#,
            r#"{"encoding":"pcm_f32le","sample_rate_hz":24000,"channels":1,"sample_count":2,"data_base64":"AAAAAAAAgD8=","path":"/x"}"#,
        ] {
            assert_eq!(
                decode_speech(bad.as_bytes()),
                Err(TorchOperationError::InvalidBackendResult),
                "{bad}"
            );
        }
    }

    #[test]
    fn transcription_refusals_keep_their_reasons() {
        let refusal = |code: &str, message: &str| {
            decode_operation_error(
                reqwest::StatusCode::BAD_REQUEST,
                serde_json::json!({"detail": {"code": code, "message": message}})
                    .to_string()
                    .as_bytes(),
            )
        };
        assert_eq!(
            refusal("invalid_request", "language must be one of: en"),
            TorchOperationError::InvalidRequest("language must be one of: en".into())
        );
        assert_eq!(
            refusal("runtime_busy", ""),
            TorchOperationError::RuntimeBusy
        );
        assert_eq!(
            refusal("model_unavailable", ""),
            TorchOperationError::ModelUnavailable
        );
        assert_eq!(
            refusal("Traceback", "/secret/path"),
            TorchOperationError::BackendFailure
        );
        assert_eq!(
            decode_transcription(br#"{"text":"x","finish_reason":"other"}"#),
            Err(TorchOperationError::InvalidBackendResult)
        );
        let handshake = TorchHandshake {
            status: "ok".into(),
            protocol: SUPPORTED_TORCH_PROTOCOL,
            capabilities: vec![TORCH_IMAGE_GENERATION_CAPABILITY.into()],
        };
        assert_eq!(
            handshake.check_compatible(TORCH_AUDIO_TRANSCRIPTION_CAPABILITY),
            Err(TorchCompatibilityError::MissingCapability {
                capability: TORCH_AUDIO_TRANSCRIPTION_CAPABILITY
            })
        );
        assert!(handshake.check_image_compatible().is_ok());
    }
}
