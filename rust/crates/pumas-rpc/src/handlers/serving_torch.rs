//! Torch serving through canonical profile ownership and library-resolved assets.

use super::serving::{
    current_serving_snapshot, decorate_serving_snapshot, non_critical_failure_response,
    serving_error,
};
use crate::server::AppState;
use pumas_app_manager::torch_client::{
    ComputeDevice, ImageModelComponents, SlotState, TorchClient, TorchCompatibilityError,
    TORCH_AUDIO_TRANSCRIPTION_CAPABILITY, TORCH_IMAGE_GENERATION_CAPABILITY,
    TORCH_SPEECH_GENERATION_CAPABILITY, TORCH_SPEECH_SYNTHESIS_MODEL_TYPE,
    TORCH_VIDEO_GENERATION_CAPABILITY,
};
use pumas_library::models::{
    AssetValidationState, ModelServeErrorCode, RuntimeDeviceMode, RuntimeProfileId,
    RuntimeProviderId, ServeModelRequest, ServeModelResponse, ServedModelLoadState,
    ServedModelStatus, UnserveModelRequest, UnserveModelResponse,
};
use pumas_library::runtime_profiles::OwnedRuntimeProfileObservation;
use serde_json::Value;
use std::path::{Path, PathBuf};

const NUNCHAKU_REPOSITORIES: &[&str] = &[
    "nunchaku-ai/nunchaku-z-image-turbo",
    "nunchaku-tech/nunchaku-z-image-turbo",
];
const Z_IMAGE_COMPONENTS_REPO: &str = "Tongyi-MAI/Z-Image-Turbo";
const FLUX_REPOSITORY: &str = "black-forest-labs/FLUX.2-klein-9b-kv-fp8";
const FLUX_CHECKPOINT: &str = "flux-2-klein-9b-kv-fp8.safetensors";
const NUNCHAKU_CHECKPOINT: &str = "svdq-fp4_r128-z-image-turbo.safetensors";
const GIB: u64 = 1024 * 1024 * 1024;

struct ResolvedComponents {
    path: String,
    selected_fp8: bool,
}

pub(super) async fn serve_torch_model(
    state: &AppState,
    request: ServeModelRequest,
    operation: &pumas_library::serving::ServingLoadOperation,
) -> pumas_library::Result<Value> {
    let fail = |code, message| serving_error(code, message, &request);
    let record = state
        .api
        .model_library()
        .get_model(&request.model_id)
        .await?;
    if let Some(record) = record
        .as_ref()
        .filter(|record| record.model_type == "audio")
    {
        let metadata = record.metadata.clone();
        return serve_torch_audio_model(state, request, operation, &metadata).await;
    }
    if record
        .as_ref()
        .is_some_and(|record| record.model_type == "video")
    {
        return serve_torch_video_model(state, request, operation).await;
    }
    if let Some(kind) = record
        .as_ref()
        .and_then(|record| TextEncoderKind::for_model_type(&record.model_type))
    {
        let declarations = record
            .as_ref()
            .and_then(|record| record.metadata.get("sentence_transformers"))
            .filter(|declared| !declared.is_null())
            .cloned();
        return serve_torch_text_model(state, request, operation, kind, declarations).await;
    }
    let repository = record
        .as_ref()
        .and_then(|record| record.metadata.get("repo_id").and_then(Value::as_str));
    let is_flux = repository == Some(FLUX_REPOSITORY);
    if !is_flux && !repository.is_some_and(|repository| NUNCHAKU_REPOSITORIES.contains(&repository))
    {
        return non_critical_failure_response(
            state,
            fail(
                ModelServeErrorCode::InvalidFormat,
                "Select a supported Nunchaku Z-Image or Klein 9B KV FP8 library package",
            ),
        )
        .await;
    }
    let assets = async {
        let model = state
            .api
            .resolve_model_execution_descriptor(&request.model_id)
            .await?;
        let components = resolve_components(
            state,
            if is_flux {
                "Qwen/Qwen3-8B"
            } else {
                Z_IMAGE_COMPONENTS_REPO
            },
        )
        .await?;
        let vae = if is_flux {
            Some(resolve_components(state, "Comfy-Org/flux2-dev").await?.path)
        } else {
            None
        };
        if model.validation_state != AssetValidationState::Valid {
            return Err(pumas_library::PumasError::InvalidParams {
                message: "Image checkpoint is not validated".into(),
            });
        }
        let entry = PathBuf::from(model.entry_path);
        let root = if tokio::fs::metadata(&entry).await?.is_dir() {
            entry
        } else {
            entry
                .parent()
                .ok_or_else(|| pumas_library::PumasError::InvalidParams {
                    message: "Image checkpoint has no directory".into(),
                })?
                .to_path_buf()
        };
        let checkpoint = root.join(if is_flux {
            FLUX_CHECKPOINT
        } else {
            NUNCHAKU_CHECKPOINT
        });
        if !tokio::fs::metadata(&checkpoint).await?.is_file() {
            return Err(pumas_library::PumasError::InvalidParams {
                message: "Qualified image checkpoint is missing".into(),
            });
        }
        Ok::<_, pumas_library::PumasError>((checkpoint, components, vae))
    }
    .await;
    let (checkpoint, components, vae) = match assets {
        Ok(assets) => assets,
        Err(error) => {
            tracing::warn!(%error, "Torch pipeline asset resolution failed");
            return non_critical_failure_response(state, fail(ModelServeErrorCode::ModelNotExecutable, if is_flux { "Acquire Qwen/Qwen3-8B and the standalone Comfy-Org/flux2-dev FLUX.2 VAE in Pumas first" } else { "Acquire the complete Tongyi-MAI/Z-Image-Turbo pipeline and Nunchaku FP4 rank-128 checkpoint in Pumas first" })).await;
        }
    };
    // The model's own files come first; then the device, before any
    // memory check, so no memory figure is quoted for a device the
    // adapter cannot use.
    let mode = match load_device_mode(state, &request).await {
        Ok(mode) => mode,
        Err((code, reason)) => {
            return non_critical_failure_response(state, fail(code, &reason)).await;
        }
    };
    let resources = state.api.get_system_resources().await?;
    let cuda_gpu_seen = resources.success && resources.resources.gpu.memory_total > 0;
    let device = match image_load_device(profile_device(mode), cuda_gpu_seen, is_flux) {
        Ok(device) => device,
        Err(reason) => {
            return non_critical_failure_response(
                state,
                fail(ModelServeErrorCode::UnsupportedPlacement, &reason),
            )
            .await;
        }
    };
    if is_flux {
        let fp8_encoder = is_validated_fp8_qwen3_encoder(&components).await;
        if !flux_ram_sufficient(
            resources.success,
            resources.resources.ram.total,
            resources.resources.ram.usage,
            fp8_encoder,
        ) {
            let message = if fp8_encoder {
                "Klein's FP8 CPU-offload policy requires 38 GiB available system RAM in Pumas telemetry"
            } else {
                "Klein's CPU-offload policy requires 42 GiB available system RAM in Pumas telemetry"
            };
            return non_critical_failure_response(
                state,
                fail(ModelServeErrorCode::InsufficientMemory, message),
            )
            .await;
        }
    }
    let gpu = resources.resources.gpu;
    if !resources.success || gpu.memory_total.saturating_sub(gpu.memory) < 4 * 1024 * 1024 * 1024 {
        return non_critical_failure_response(state, fail(ModelServeErrorCode::InsufficientMemory, "Pumas telemetry reports less than 4 GiB free GPU memory for the offloaded image pipeline")).await;
    }
    let (owned, client) = match start_torch_runtime(state, &request).await? {
        Ok(started) => started,
        Err(refusal) => return Ok(refusal),
    };
    // The handshake (protocol plus capability) must pass before any model
    // load or publication through this runtime.
    if let Err(error) = client.verify_image_runtime().await {
        tracing::warn!(%error, "Selected Torch runtime cannot serve image models");
        return non_critical_failure_response(
            state,
            fail(
                ModelServeErrorCode::ProviderLoadFailed,
                "Selected Torch runtime cannot serve image models",
            ),
        )
        .await;
    }
    if let Some(reason) = slot_refusal(
        &client,
        &request.model_id,
        "This image model already occupies a Torch slot; unload it before loading again",
    )
    .await?
    {
        return non_critical_failure_response(
            state,
            fail(ModelServeErrorCode::ProviderLoadFailed, &reason),
        )
        .await;
    }
    let slot = match client
        .load_image_model(
            &checkpoint.to_string_lossy(),
            &request.model_id,
            &device,
            if is_flux {
                "flux2-klein-9b-kv-fp8"
            } else {
                "nunchaku-z-image-turbo"
            },
            &ImageModelComponents {
                pipeline_path: &components.path,
                vae_path: vae.as_deref(),
            },
        )
        .await
    {
        Ok(slot) if slot.state == SlotState::Ready => slot,
        result => {
            tracing::warn!(?result, "Torch image load did not become ready");
            return non_critical_failure_response(
                state,
                fail(
                    ModelServeErrorCode::ProviderLoadFailed,
                    if is_flux {
                        "FLUX.2 image adapter could not load in this Torch runtime; inspect its runtime log. Other Torch uses remain available"
                    } else {
                        "Nunchaku image adapter could not load in this Torch runtime; inspect its runtime log. Other Torch uses remain available"
                    },
                ),
            )
            .await;
        }
    };
    publish_torch_slot(
        state,
        &request,
        operation,
        &owned,
        &client,
        &slot,
        TORCH_IMAGE_GENERATION_CAPABILITY,
    )
    .await
}

/// The CUDA device an image adapter loads on, or why it cannot load. Both
/// adapters Torch serves compute on a CUDA GPU (they offload weights to
/// system memory, not the computation), so only a CUDA device is admitted.
/// An `Auto` preset leaves the device to the runtime, which takes the first
/// CUDA GPU when one is visible; `cuda_gpu_seen` is Pumas' GPU telemetry.
fn image_load_device(
    device: ComputeDevice,
    cuda_gpu_seen: bool,
    is_flux: bool,
) -> Result<ComputeDevice, String> {
    let needs = if is_flux {
        "The FLUX.2 Klein 9B KV FP8 recipe computes on a CUDA GPU and only offloads its weights to system memory"
    } else {
        "Nunchaku Z-Image runs FP4 kernels that exist only for CUDA GPUs"
    };
    match device {
        ComputeDevice::Cuda(index) => Ok(ComputeDevice::Cuda(index)),
        ComputeDevice::Auto if cuda_gpu_seen => Ok(ComputeDevice::Cuda(0)),
        ComputeDevice::Auto => Err(format!(
            "{needs}; this preset leaves the device to the runtime and Pumas sees no CUDA GPU on this host"
        )),
        ComputeDevice::Cpu => Err(format!(
            "{needs}; this preset runs on the CPU, so choose a GPU preset"
        )),
        ComputeDevice::Mps => Err(format!(
            "{needs}; this Mac's GPU is Metal, which these kernels do not support"
        )),
    }
}

/// The speech task a library audio model's record declares, as the Torch
/// sidecar names it. A record that states no speech task leaves the choice to
/// the runtime, which takes the one task the package's architecture
/// implements (`speech`) and refuses with its reason otherwise.
fn torch_speech_task(metadata: &Value) -> &'static str {
    use pumas_app_manager::torch_client::{
        TORCH_SPEECH_RECOGNITION_MODEL_TYPE, TORCH_SPEECH_SYNTHESIS_MODEL_TYPE,
    };
    let declared = ["pipeline_tag", "task_type_primary"]
        .into_iter()
        .filter_map(|key| metadata.get(key).and_then(Value::as_str))
        .find(|task| !matches!(*task, "" | "unknown"));
    match declared {
        Some("automatic-speech-recognition") => TORCH_SPEECH_RECOGNITION_MODEL_TYPE,
        Some("text-to-speech" | "text-to-audio") => TORCH_SPEECH_SYNTHESIS_MODEL_TYPE,
        _ => TORCH_SPEECH_ANY_MODEL_TYPE,
    }
}

/// The sidecar load type that asks it to choose the speech task.
const TORCH_SPEECH_ANY_MODEL_TYPE: &str = "speech";

/// The device a managed Torch profile loads a model on. The profile owns
/// device visibility, so CUDA device zero is its first visible device. On
/// Apple silicon the GPU is Metal (MPS); there is no CUDA.
fn profile_device(mode: RuntimeDeviceMode) -> ComputeDevice {
    match mode {
        RuntimeDeviceMode::Cpu => ComputeDevice::Cpu,
        RuntimeDeviceMode::Auto => ComputeDevice::Auto,
        RuntimeDeviceMode::Gpu | RuntimeDeviceMode::Hybrid | RuntimeDeviceMode::SpecificDevice => {
            if cfg!(target_os = "macos") {
                ComputeDevice::Mps
            } else {
                ComputeDevice::Cuda(0)
            }
        }
    }
}

/// The device mode a Torch load runs with. Torch places models by profile,
/// so a request either repeats the profile's mode or asks for `Auto`, which
/// takes the profile's. A profile that cannot be read refuses the load with
/// the reason, rather than guessing a mode.
async fn load_device_mode(
    state: &AppState,
    request: &ServeModelRequest,
) -> Result<RuntimeDeviceMode, (ModelServeErrorCode, String)> {
    if request.config.device_mode != RuntimeDeviceMode::Auto {
        return Ok(request.config.device_mode);
    }
    let response = state
        .api
        .get_runtime_profiles_snapshot()
        .await
        .map_err(|error| {
            (
                ModelServeErrorCode::Unknown,
                format!("The runtime profile's device could not be read: {error}"),
            )
        })?;
    response
        .snapshot
        .profiles
        .iter()
        .find(|profile| profile.profile_id == request.config.profile_id)
        .map(|profile| profile.device.mode)
        .ok_or_else(|| {
            (
                ModelServeErrorCode::ProfileNotFound,
                format!(
                    "Runtime profile {} is not configured",
                    request.config.profile_id.as_str()
                ),
            )
        })
}

/// Serve a library audio model through the managed Torch runtime, to
/// transcribe or to speak as its record declares. The sidecar checks that
/// the package's architecture implements that task with the installed
/// Transformers; Pumas holds no per-model code (ADR 0007).
async fn serve_torch_audio_model(
    state: &AppState,
    request: ServeModelRequest,
    operation: &pumas_library::serving::ServingLoadOperation,
    metadata: &Value,
) -> pumas_library::Result<Value> {
    let fail = |code, message: &str| serving_error(code, message, &request);
    let task = torch_speech_task(metadata);
    let package = match package_dir(state, &request.model_id).await {
        Ok(package) => package,
        Err(reason) => {
            return non_critical_failure_response(
                state,
                fail(ModelServeErrorCode::ModelNotExecutable, &reason),
            )
            .await;
        }
    };
    let (owned, client) = match start_torch_runtime(state, &request).await? {
        Ok(started) => started,
        Err(refusal) => return Ok(refusal),
    };
    let capability = if task == TORCH_SPEECH_SYNTHESIS_MODEL_TYPE {
        TORCH_SPEECH_GENERATION_CAPABILITY
    } else {
        TORCH_AUDIO_TRANSCRIPTION_CAPABILITY
    };
    if let Err(error) = client.verify_runtime(capability).await {
        tracing::warn!(%error, "Selected Torch runtime cannot serve speech");
        return non_critical_failure_response(
            state,
            fail(
                ModelServeErrorCode::ProviderLoadFailed,
                "Selected Torch runtime cannot serve speech models; reinstall or repair it so it includes the speech routes",
            ),
        )
        .await;
    }
    if let Some(reason) = slot_refusal(
        &client,
        &request.model_id,
        "This audio model already occupies a Torch slot; unload it before loading again",
    )
    .await?
    {
        return non_critical_failure_response(
            state,
            fail(ModelServeErrorCode::ProviderLoadFailed, &reason),
        )
        .await;
    }
    let slot = match client
        .load_model(
            &package.to_string_lossy(),
            &request.model_id,
            &profile_device(request.config.device_mode),
            Some(task),
        )
        .await
    {
        Ok(slot) if slot.state == SlotState::Ready => slot,
        Ok(slot) => {
            tracing::warn!(?slot, "Torch audio load did not become ready");
            return non_critical_failure_response(
                state,
                fail(
                    ModelServeErrorCode::ProviderLoadFailed,
                    "The speech model did not become ready in this Torch runtime; inspect its runtime log",
                ),
            )
            .await;
        }
        Err(error) => {
            // The sidecar's reason names what is missing: an architecture the
            // installed Transformers does not implement for the task, or a
            // package (such as librosa) the runtime does not include.
            let reason = format!("The speech model could not load in this Torch runtime: {error}");
            return non_critical_failure_response(
                state,
                fail(ModelServeErrorCode::ProviderLoadFailed, &reason),
            )
            .await;
        }
    };
    let capability = match slot.model_type.as_deref() {
        Some(TORCH_SPEECH_SYNTHESIS_MODEL_TYPE) => TORCH_SPEECH_GENERATION_CAPABILITY,
        _ => TORCH_AUDIO_TRANSCRIPTION_CAPABILITY,
    };
    publish_torch_slot(
        state, &request, operation, &owned, &client, &slot, capability,
    )
    .await
}

/// Serve a diffusers video pipeline package through the generic video adapter
/// (ADR 0010). The sidecar reads the package's `model_index.json` and refuses
/// classes the installed diffusers or transformers does not implement.
async fn serve_torch_video_model(
    state: &AppState,
    request: ServeModelRequest,
    operation: &pumas_library::serving::ServingLoadOperation,
) -> pumas_library::Result<Value> {
    let fail = |code, message: &str| serving_error(code, message, &request);
    let package = match package_dir(state, &request.model_id).await {
        Ok(package)
            if tokio::fs::metadata(package.join("model_index.json"))
                .await
                .is_ok() =>
        {
            package
        }
        Ok(_) => {
            return non_critical_failure_response(
                state,
                fail(
                    ModelServeErrorCode::InvalidFormat,
                    "Torch serves video models from diffusers pipeline packages; this model has no model_index.json",
                ),
            )
            .await;
        }
        Err(reason) => {
            return non_critical_failure_response(
                state,
                fail(ModelServeErrorCode::ModelNotExecutable, &reason),
            )
            .await;
        }
    };
    let (owned, client) = match start_torch_runtime(state, &request).await? {
        Ok(started) => started,
        Err(refusal) => return Ok(refusal),
    };
    if let Err(error) = client
        .verify_runtime(TORCH_VIDEO_GENERATION_CAPABILITY)
        .await
    {
        tracing::warn!(%error, "Selected Torch runtime cannot generate video");
        return non_critical_failure_response(
            state,
            fail(
                ModelServeErrorCode::ProviderLoadFailed,
                "Selected Torch runtime cannot generate video; reinstall or repair it so it includes the video route",
            ),
        )
        .await;
    }
    if let Some(reason) = slot_refusal(
        &client,
        &request.model_id,
        "This video model already occupies a Torch slot; unload it before loading again",
    )
    .await?
    {
        return non_critical_failure_response(
            state,
            fail(ModelServeErrorCode::ProviderLoadFailed, &reason),
        )
        .await;
    }
    // On the CPU the sidecar keeps the pipeline in system memory and runs it
    // there; on a GPU it uses model CPU offload.
    let device = match load_device_mode(state, &request).await {
        Ok(mode) => profile_device(mode),
        Err((code, reason)) => {
            return non_critical_failure_response(state, fail(code, &reason)).await;
        }
    };
    let slot = match client
        .load_video_model(&package.to_string_lossy(), &request.model_id, &device)
        .await
    {
        Ok(slot) if slot.state == SlotState::Ready && slot.generation.is_some() => slot,
        Ok(slot) => {
            tracing::warn!(?slot, "Torch video load did not become ready");
            return non_critical_failure_response(
                state,
                fail(
                    ModelServeErrorCode::ProviderLoadFailed,
                    "The video pipeline did not become ready in this Torch runtime; inspect its runtime log",
                ),
            )
            .await;
        }
        Err(error) => {
            // The sidecar's reason names the refused declaration or missing class.
            let reason =
                format!("The video pipeline could not load in this Torch runtime: {error}");
            return non_critical_failure_response(
                state,
                fail(ModelServeErrorCode::ProviderLoadFailed, &reason),
            )
            .await;
        }
    };
    publish_torch_slot(
        state,
        &request,
        operation,
        &owned,
        &client,
        &slot,
        TORCH_VIDEO_GENERATION_CAPABILITY,
    )
    .await
}

/// A text encoder the Torch sidecar serves: its slot type and capability.
#[derive(Clone, Copy)]
struct TextEncoderKind {
    slot_type: &'static str,
    capability: &'static str,
    operation: &'static str,
}

impl TextEncoderKind {
    fn for_model_type(model_type: &str) -> Option<Self> {
        match model_type {
            "embedding" => Some(Self {
                slot_type: pumas_app_manager::torch_client::TORCH_TEXT_EMBEDDING_MODEL_TYPE,
                capability: pumas_app_manager::torch_client::TORCH_TEXT_EMBEDDING_CAPABILITY,
                operation: "embeddings",
            }),
            "reranker" => Some(Self {
                slot_type: pumas_app_manager::torch_client::TORCH_TEXT_RERANK_MODEL_TYPE,
                capability: pumas_app_manager::torch_client::TORCH_RERANK_CAPABILITY,
                operation: "rerank scores",
            }),
            _ => None,
        }
    }
}

/// Why `model_id` cannot load now because of its Torch slots, if it cannot.
///
/// A slot left in the error state by a failed load holds nothing: it is
/// released here so loading again reaches the model and reports its own
/// reason, instead of `occupied`. A loading or ready slot still occupies the
/// model; a failed slot the sidecar will not release refuses with its reason.
async fn slot_refusal(
    client: &TorchClient,
    model_id: &str,
    occupied: &str,
) -> pumas_library::Result<Option<String>> {
    let mut refusal = None;
    for slot in client.list_slots().await? {
        if slot.model_name != model_id {
            continue;
        }
        if slot.state != SlotState::Error {
            refusal = Some(occupied.to_string());
        } else if let Err(error) = client.unload_slot_if_present(&slot.slot_id).await {
            return Ok(Some(format!(
                "This model's failed Torch slot could not be released: {error}"
            )));
        }
    }
    Ok(refusal)
}

/// The package directory holding a library model's Transformers files.
async fn package_dir(state: &AppState, model_id: &str) -> Result<PathBuf, String> {
    let descriptor = state
        .api
        .resolve_model_execution_descriptor(model_id)
        .await
        .map_err(|error| format!("The model's files could not be resolved: {error}"))?;
    let entry = PathBuf::from(descriptor.entry_path);
    match tokio::fs::metadata(&entry).await {
        Ok(metadata) if metadata.is_dir() => Ok(entry),
        Ok(_) => entry
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| "The model has no package directory".to_string()),
        Err(_) => Err("The model's files are missing from the library".into()),
    }
}

/// Serve a text embedder or reranker through the managed Torch runtime. What
/// it computes comes from the model's recorded sentence-transformers
/// declarations (ADR 0007), passed to the sidecar with the load.
/// The recorded declarations with every module detailed (its role, and for
/// Dense and LayerNorm their layer), so the sidecar applies the pipeline the
/// backend classified instead of classifying module types itself.
fn detailed_declarations(recorded: Value) -> Result<Value, String> {
    let unreadable = || {
        "The model's recorded sentence-transformers declarations are unreadable; resolve them again"
            .to_string()
    };
    let declared: pumas_library::model_library::declarations::SentenceTransformersDeclarations =
        serde_json::from_value(recorded).map_err(|_| unreadable())?;
    serde_json::to_value(declared.with_module_details()).map_err(|_| unreadable())
}

async fn serve_torch_text_model(
    state: &AppState,
    request: ServeModelRequest,
    operation: &pumas_library::serving::ServingLoadOperation,
    kind: TextEncoderKind,
    declarations: Option<Value>,
) -> pumas_library::Result<Value> {
    let fail = |code, message: &str| serving_error(code, message, &request);
    let declarations = match declarations.map(detailed_declarations).transpose() {
        Ok(declarations) => declarations,
        Err(reason) => {
            return non_critical_failure_response(
                state,
                fail(ModelServeErrorCode::InvalidFormat, &reason),
            )
            .await;
        }
    };
    let package = match package_dir(state, &request.model_id).await {
        Ok(package) => package,
        Err(reason) => {
            return non_critical_failure_response(
                state,
                fail(ModelServeErrorCode::ModelNotExecutable, &reason),
            )
            .await;
        }
    };
    let (owned, client) = match start_torch_runtime(state, &request).await? {
        Ok(started) => started,
        Err(refusal) => return Ok(refusal),
    };
    let incompatible = match client.handshake().await {
        Ok(handshake) => handshake
            .check_compatible(kind.capability)
            .err()
            .map(|error| text_runtime_refusal(kind.operation, &error)),
        Err(error) => Some(format!(
            "Selected Torch runtime cannot serve {}: its handshake failed: {error}",
            kind.operation
        )),
    };
    if let Some(reason) = incompatible {
        tracing::warn!(%reason, "Selected Torch runtime cannot serve {}", kind.operation);
        return non_critical_failure_response(
            state,
            fail(ModelServeErrorCode::ProviderLoadFailed, &reason),
        )
        .await;
    }
    if let Some(reason) = slot_refusal(
        &client,
        &request.model_id,
        "This model already occupies a Torch slot; unload it before loading again",
    )
    .await?
    {
        return non_critical_failure_response(
            state,
            fail(ModelServeErrorCode::ProviderLoadFailed, &reason),
        )
        .await;
    }
    let slot = match client
        .load_text_encoder(
            &package.to_string_lossy(),
            &request.model_id,
            &profile_device(request.config.device_mode),
            kind.slot_type,
            declarations.as_ref(),
        )
        .await
    {
        Ok(slot) if slot.state == SlotState::Ready => slot,
        Ok(slot) => {
            tracing::warn!(?slot, "Torch text encoder load did not become ready");
            return non_critical_failure_response(
                state,
                fail(
                    ModelServeErrorCode::ProviderLoadFailed,
                    "The model did not become ready in this Torch runtime; inspect its runtime log",
                ),
            )
            .await;
        }
        Err(error) => {
            // The sidecar's reason names what is missing (an architecture the
            // installed Transformers does not know, unusable declarations).
            let reason = format!("The model could not load in this Torch runtime: {error}");
            return non_critical_failure_response(
                state,
                fail(ModelServeErrorCode::ProviderLoadFailed, &reason),
            )
            .await;
        }
    };
    publish_torch_slot(
        state,
        &request,
        operation,
        &owned,
        &client,
        &slot,
        kind.capability,
    )
    .await
}

/// Why the selected Torch runtime cannot serve a text embedder or reranker.
///
/// The sidecar advertises the text capabilities when Transformers and Jinja
/// import. Every install Pumas makes resolves the text packages with the
/// other modalities, so an install without them predates that or failed to
/// import them; the remedy is another install, not a different adapter.
fn text_runtime_refusal(operation: &str, error: &TorchCompatibilityError) -> String {
    match error {
        TorchCompatibilityError::MissingCapability { .. } => format!(
            "Selected Torch runtime cannot serve {operation}: Transformers and Jinja do not \
             import in this install. Every Torch install Pumas makes now includes them; remove \
             this Torch version and install it again, or select another installed Torch version \
             for the profile"
        ),
        other => format!("Selected Torch runtime cannot serve {operation}: {other}"),
    }
}

/// Start (or reuse) the profile's managed Torch runtime and wait until it
/// answers. A refusal is returned as the already-built serving response.
async fn start_torch_runtime(
    state: &AppState,
    request: &ServeModelRequest,
) -> pumas_library::Result<Result<(OwnedRuntimeProfileObservation, TorchClient), Value>> {
    let fail = |code, message| serving_error(code, message, request);
    let Some(manager) = super::get_version_manager(state, "torch").await else {
        return non_critical_failure_response(
            state,
            fail(
                ModelServeErrorCode::MissingRuntime,
                "Torch runtime manager is unavailable",
            ),
        )
        .await
        .map(Err);
    };
    let torch_lifecycle_lease = manager.torch_lifecycle_lease().await?;
    // A running sidecar keeps the version it started from; only a sidecar
    // that must start resolves the profile's version.
    let existing = state
        .api
        .observe_owned_runtime_profile(&request.config.profile_id)?;
    let owned = match existing
        .filter(|owned| owned.state == pumas_library::models::RuntimeLifecycleState::Running)
    {
        Some(owned) => owned,
        None => {
            let (tag, version_dir) = match super::resolve_profile_runtime_version(
                state,
                &manager,
                &request.config.profile_id,
                None,
            )
            .await?
            {
                Ok(resolved) => resolved,
                Err(refusal) => {
                    let message = match refusal {
                        super::ProfileRuntimeVersionRefusal::NoActiveVersion => {
                            "Install and explicitly select a Torch runtime first".to_string()
                        }
                        super::ProfileRuntimeVersionRefusal::NotInstalled(reason) => reason,
                    };
                    return non_critical_failure_response(
                        state,
                        serving_error(ModelServeErrorCode::MissingRuntime, message, request),
                    )
                    .await
                    .map(Err);
                }
            };
            if let Err(error) = manager.verify_torch_identity(&tag).await {
                tracing::warn!(%error, %tag, "Selected Torch runtime identity check failed");
                return non_critical_failure_response(
                    state,
                    fail(
                        ModelServeErrorCode::MissingRuntime,
                        super::versions::TORCH_IDENTITY_REPAIR,
                    ),
                )
                .await
                .map(Err);
            }
            let receipt = state
                .api
                .launch_runtime_profile_for_model_with_receipt(
                    request.config.profile_id.clone(),
                    &tag,
                    &version_dir,
                    None,
                    None,
                )
                .await;
            match receipt {
                Ok(receipt) if receipt.response.success && receipt.observation.is_some() => {
                    receipt.observation.unwrap()
                }
                result => {
                    tracing::warn!(?result, "Managed Torch profile launch failed");
                    return non_critical_failure_response(
                        state,
                        fail(
                            ModelServeErrorCode::ProviderLoadFailed,
                            "Managed Torch profile failed to start; inspect its runtime log",
                        ),
                    )
                    .await
                    .map(Err);
                }
            }
        }
    };
    drop(torch_lifecycle_lease);
    let client = TorchClient::for_owned_sidecar(owned.endpoint_url.as_str());
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        if state
            .api
            .observe_owned_runtime_profile(&request.config.profile_id)?
            .as_ref()
            != Some(&owned)
        {
            return non_critical_failure_response(
                state,
                fail(
                    ModelServeErrorCode::EndpointUnavailable,
                    "Torch process ownership changed while waiting for startup",
                ),
            )
            .await
            .map(Err);
        }
        if state
            .api
            .owned_runtime_profile_has_listener(&request.config.profile_id, &owned)?
            && client.health_check().await.unwrap_or(false)
        {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            return non_critical_failure_response(
                state,
                fail(
                    ModelServeErrorCode::EndpointUnavailable,
                    "Managed Torch runtime did not become healthy within 60 seconds",
                ),
            )
            .await
            .map(Err);
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    Ok(Ok((owned, client)))
}

/// Re-verify the runtime and its owning process, then publish the loaded slot.
async fn publish_torch_slot(
    state: &AppState,
    request: &ServeModelRequest,
    operation: &pumas_library::serving::ServingLoadOperation,
    owned: &OwnedRuntimeProfileObservation,
    client: &TorchClient,
    slot: &pumas_app_manager::ModelSlot,
    capability: &'static str,
) -> pumas_library::Result<Value> {
    let fail = |code, message| serving_error(code, message, request);
    // Re-verify live compatibility and process identity before publication:
    // the sidecar may have been replaced while the model loaded, and a stale
    // admission must not publish. Replacement, incompatibility, load failure,
    // busy rejection, and unsupported operation each keep their owning
    // outcome: the model-type gate above owns unsupported-operation, the load
    // result above owns load/busy failure, and these checks own replacement
    // and post-load incompatibility.
    if state
        .api
        .observe_owned_runtime_profile(&request.config.profile_id)?
        .as_ref()
        != Some(owned)
    {
        if let Err(cleanup) = client.unload_model(&slot.slot_id).await {
            tracing::warn!(%cleanup, "Failed to compensate Torch slot after replacement");
        }
        return non_critical_failure_response(
            state,
            fail(
                ModelServeErrorCode::EndpointUnavailable,
                "Torch process ownership changed while loading; retry the request",
            ),
        )
        .await;
    }
    if let Err(error) = client.verify_runtime(capability).await {
        tracing::warn!(%error, "Torch runtime became incompatible while loading");
        if let Err(cleanup) = client.unload_model(&slot.slot_id).await {
            tracing::warn!(%cleanup, "Failed to compensate Torch slot after incompatibility");
        }
        return non_critical_failure_response(
            state,
            fail(
                ModelServeErrorCode::ProviderLoadFailed,
                "Selected Torch runtime lost compatibility while the model loaded",
            ),
        )
        .await;
    }
    let status = ServedModelStatus {
        model_id: request.model_id.clone(),
        model_alias: request.config.model_alias.clone(),
        provider: RuntimeProviderId::Torch,
        profile_id: request.config.profile_id.clone(),
        load_state: ServedModelLoadState::Loaded,
        device_mode: request.config.device_mode,
        device_id: request.config.device_id.clone(),
        gpu_layers: None,
        tensor_split: None,
        context_size: None,
        keep_loaded: request.config.keep_loaded,
        endpoint_url: Some(owned.endpoint_url.clone()),
        memory_bytes: slot.gpu_memory_bytes.or(slot.ram_memory_bytes),
        loaded_at: None,
        last_error: None,
    };
    let mut snapshot = match state
        .api
        .record_served_model_for_operation_and_owned_profile(operation, status.clone(), owned)
    {
        Ok(snapshot) => snapshot,
        Err(error) => {
            if let Err(cleanup) = client.unload_model(&slot.slot_id).await {
                tracing::warn!(%cleanup, "Failed to compensate Torch slot publication");
            }
            return Err(error);
        }
    };
    decorate_serving_snapshot(state, &mut snapshot);
    Ok(serde_json::to_value(ServeModelResponse {
        success: true,
        error: None,
        loaded: true,
        loaded_models_unchanged: false,
        status: Some(status),
        load_error: None,
        snapshot: Some(snapshot),
    })?)
}

fn flux_ram_sufficient(telemetry_success: bool, total: u64, usage: f32, fp8_encoder: bool) -> bool {
    if !telemetry_success || total == 0 || !usage.is_finite() || !(0.0..=100.0).contains(&usage) {
        return false;
    }
    let required_gib = if fp8_encoder { 38 } else { 42 };
    let available = total as f64 * (1.0 - f64::from(usage) / 100.0);
    available >= (required_gib * GIB) as f64
}

fn is_fp8_qwen3_config(config: &Value) -> bool {
    config.get("model_type").and_then(Value::as_str) == Some("qwen3")
        && config.get("hidden_size").and_then(Value::as_u64) == Some(4096)
        && config
            .pointer("/quantization_config/quant_method")
            .and_then(Value::as_str)
            == Some("fp8")
        && config
            .pointer("/quantization_config/weight_block_size")
            .and_then(Value::as_array)
            .is_some_and(|block| {
                block.len() == 2 && block.iter().all(|size| size.as_u64() == Some(128))
            })
}

async fn is_validated_fp8_qwen3_encoder(components: &ResolvedComponents) -> bool {
    if !components.selected_fp8 {
        return false;
    }
    let package = Path::new(&components.path);
    // The component resolver already validated and canonicalized this package.
    // Canonicalize the config as well so a symlink cannot escape the package.
    let Ok(config_path) = tokio::fs::canonicalize(package.join("config.json")).await else {
        return false;
    };
    if !config_path.starts_with(package) {
        return false;
    }
    let Ok(contents) = tokio::fs::read(config_path).await else {
        return false;
    };
    serde_json::from_slice::<Value>(&contents).is_ok_and(|config| is_fp8_qwen3_config(&config))
}

fn selected_artifact_is_fp8(metadata: &Value) -> bool {
    metadata
        .get("selected_artifact_quant")
        .and_then(Value::as_str)
        == Some("FP8")
}

/// Resolve a single validated package through the existing library authority.
async fn resolve_components(
    state: &AppState,
    repository: &str,
) -> pumas_library::Result<ResolvedComponents> {
    let mut candidates: Vec<_> = state
        .api
        .model_library()
        .list_models()
        .await?
        .into_iter()
        .filter(|model| model.metadata.get("repo_id").and_then(Value::as_str) == Some(repository))
        .collect();
    // Retain the BF16 source while preferring the library's converted encoder.
    // Ambiguous variants still require an explicit library correction below.
    if repository == "Qwen/Qwen3-8B"
        && candidates
            .iter()
            .any(|model| selected_artifact_is_fp8(&model.metadata))
    {
        candidates.retain(|model| selected_artifact_is_fp8(&model.metadata));
    }
    let [model] = candidates.as_slice() else {
        return Err(pumas_library::PumasError::InvalidParams {
            message: format!(
                "Exactly one library-managed {repository} component package is required"
            ),
        });
    };
    let descriptor = state
        .api
        .resolve_model_execution_descriptor(&model.id)
        .await?;
    if descriptor.validation_state != AssetValidationState::Valid {
        return Err(pumas_library::PumasError::InvalidParams {
            message: format!("Components for {repository} are not validated"),
        });
    }
    // A generic execution descriptor can select a transformer shard. Diffusion
    // adapters need the indexed package directory containing all components.
    let library = state.api.model_library();
    let library_root = tokio::fs::canonicalize(library.library_root()).await?;
    let package = tokio::fs::canonicalize(library.library_root().join(&model.path)).await?;
    let entry = tokio::fs::canonicalize(&descriptor.entry_path).await?;
    if !package.starts_with(&library_root) || !entry.starts_with(&package) {
        return Err(pumas_library::PumasError::InvalidParams {
            message: "Image component package is outside its validated library root".into(),
        });
    }
    if repository == "Comfy-Org/flux2-dev" {
        // A standalone component download can still have a directory descriptor.
        let vae = if tokio::fs::metadata(&entry).await?.is_file() {
            entry
        } else {
            tokio::fs::canonicalize(package.join("split_files/vae/flux2-vae.safetensors")).await?
        };
        if !vae.starts_with(&package) || !tokio::fs::metadata(&vae).await?.is_file() {
            return Err(pumas_library::PumasError::InvalidParams {
                message: "FLUX.2 VAE is outside its validated component package".into(),
            });
        }
        return Ok(ResolvedComponents {
            path: vae.to_string_lossy().into_owned(),
            selected_fp8: false,
        });
    }
    Ok(ResolvedComponents {
        path: package.to_string_lossy().into_owned(),
        selected_fp8: repository == "Qwen/Qwen3-8B" && selected_artifact_is_fp8(&model.metadata),
    })
}

pub(super) async fn unserve_torch_model(
    state: &AppState,
    request: UnserveModelRequest,
    profile_id: RuntimeProfileId,
    model_alias: String,
) -> pumas_library::Result<Value> {
    let endpoint = state
        .api
        .resolve_model_runtime_profile_endpoint_for_operation(
            RuntimeProviderId::Torch,
            &request.model_id,
            Some(profile_id.clone()),
        )
        .await?;
    // A configured endpoint is not proof that this backend's sidecar is the
    // one listening there; only a proven owned sidecar receives the token.
    let client = super::torch::torch_client_for_destination(state, Some(endpoint.as_str())).await?;
    let slots = client.list_slots().await?;
    for slot in slots
        .iter()
        .filter(|slot| slot.model_name == request.model_id)
    {
        if let Err(error) = client.unload_model(&slot.slot_id).await {
            tracing::warn!(%error, "Torch unload failed");
            return Ok(serde_json::to_value(UnserveModelResponse {
                success: true,
                error: Some("Image runtime is busy or unavailable".into()),
                unloaded: false,
                snapshot: Some(current_serving_snapshot(state).await?),
            })?);
        }
    }
    let mut snapshot = state
        .api
        .record_unserved_model(
            &request.model_id,
            Some(RuntimeProviderId::Torch),
            Some(&profile_id),
            Some(&model_alias),
        )
        .await?;
    decorate_serving_snapshot(state, &mut snapshot);
    Ok(serde_json::to_value(UnserveModelResponse {
        success: true,
        error: None,
        unloaded: true,
        snapshot: Some(snapshot),
    })?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_runtime_without_the_text_stack_is_refused_with_an_existing_remedy() {
        let missing = TorchCompatibilityError::MissingCapability {
            capability: pumas_app_manager::torch_client::TORCH_RERANK_CAPABILITY,
        };
        let reason = text_runtime_refusal("rerank scores", &missing);
        assert!(reason.contains("Transformers and Jinja do not import"));
        assert!(reason.contains("install it again"));
        // Torch installs have no adapter choice any more; the reason must not
        // send the user looking for one.
        assert!(!reason.to_lowercase().contains("adapter"));

        // Other incompatibilities keep their own reason.
        let mismatch = TorchCompatibilityError::ProtocolMismatch {
            actual: 2,
            expected: 3,
        };
        let reason = text_runtime_refusal("embeddings", &mismatch);
        assert!(reason.contains("protocol 2 is incompatible"));
        assert!(!reason.contains("Transformers"));
    }

    const FAILED_SLOT: &str = r#"{"slots":[{"slot_id":"failed","model_name":"audio/whisper-tiny","model_path":"/fixture","device":"cpu","state":"error"}]}"#;
    const UNLOADED: (u16, &str) = (200, r#"{"status":"ok"}"#);

    /// Serve `/api/slots` with `slots`, answer `/api/unload` with `unload`'s
    /// status and body, and record each request.
    async fn spawn_slot_stub(
        slots: &'static str,
        unload: (u16, &'static str),
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = requests.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut buffer = Vec::new();
                let mut chunk = [0u8; 4096];
                // Read the head, then any JSON body the head announces.
                let head_end = loop {
                    let n = socket.read(&mut chunk).await.unwrap();
                    if n == 0 {
                        break None;
                    }
                    buffer.extend_from_slice(&chunk[..n]);
                    if let Some(end) = buffer.windows(4).position(|b| b == b"\r\n\r\n") {
                        break Some(end + 4);
                    }
                };
                let Some(head_end) = head_end else { continue };
                let head = String::from_utf8_lossy(&buffer[..head_end]).to_lowercase();
                let length = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .and_then(|value| value.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                while buffer.len() < head_end + length {
                    let n = socket.read(&mut chunk).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    buffer.extend_from_slice(&chunk[..n]);
                }
                let request = String::from_utf8_lossy(&buffer).into_owned();
                let line = request.lines().next().unwrap_or_default().to_string();
                recorded.lock().unwrap().push(request);
                let (status, body) = if line.starts_with("GET /api/slots") {
                    (200, slots)
                } else {
                    unload
                };
                let response = format!(
                    "HTTP/1.1 {status} Stub\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });
        (endpoint, requests)
    }

    #[tokio::test]
    async fn a_failed_load_releases_its_slot_so_loading_again_reports_its_own_reason() {
        let (endpoint, requests) = spawn_slot_stub(FAILED_SLOT, UNLOADED).await;
        let client = TorchClient::new(Some(&endpoint));

        assert_eq!(
            slot_refusal(&client, "audio/whisper-tiny", "occupied")
                .await
                .unwrap(),
            None
        );

        let requests = requests.lock().unwrap();
        let unload = requests
            .iter()
            .find(|request| request.starts_with("POST /api/unload"))
            .expect("the failed slot is unloaded");
        assert!(unload.contains(r#""slot_id":"failed""#));
    }

    #[tokio::test]
    async fn a_failed_slot_the_sidecar_keeps_refuses_with_its_reason() {
        let (endpoint, _) = spawn_slot_stub(
            FAILED_SLOT,
            (
                409,
                r#"{"detail":{"code":"runtime_busy","message":"Cannot unload a model while its device is busy"}}"#,
            ),
        )
        .await;
        let client = TorchClient::new(Some(&endpoint));

        let reason = slot_refusal(&client, "audio/whisper-tiny", "occupied")
            .await
            .unwrap()
            .expect("the load is refused");
        assert!(
            reason.starts_with("This model's failed Torch slot could not be released"),
            "{reason}"
        );
        assert!(reason.contains("device is busy"), "{reason}");
    }

    #[tokio::test]
    async fn a_failed_slot_another_load_released_first_is_not_a_refusal() {
        // Two loads of one model saw the same failed slot; the other released
        // it, so this one's unload finds no such slot. Nothing is held.
        let (endpoint, _) = spawn_slot_stub(
            FAILED_SLOT,
            (
                404,
                r#"{"detail":{"code":"slot_not_found","message":"Slot not found: failed"}}"#,
            ),
        )
        .await;
        let client = TorchClient::new(Some(&endpoint));

        assert_eq!(
            slot_refusal(&client, "audio/whisper-tiny", "occupied")
                .await
                .unwrap(),
            None
        );
    }

    #[test]
    fn image_adapters_load_only_on_a_cuda_device() {
        for is_flux in [false, true] {
            assert_eq!(
                image_load_device(ComputeDevice::Cuda(1), false, is_flux),
                Ok(ComputeDevice::Cuda(1))
            );
            // An Auto preset takes the first CUDA GPU when telemetry sees one.
            assert_eq!(
                image_load_device(ComputeDevice::Auto, true, is_flux),
                Ok(ComputeDevice::Cuda(0))
            );
            for (device, cuda_gpu_seen, names) in [
                (ComputeDevice::Cpu, true, "this preset runs on the CPU"),
                (
                    ComputeDevice::Auto,
                    false,
                    "Pumas sees no CUDA GPU on this host",
                ),
                (ComputeDevice::Mps, true, "this Mac's GPU is Metal"),
            ] {
                let reason = image_load_device(device.clone(), cuda_gpu_seen, is_flux)
                    .expect_err("only a CUDA device is admitted");
                assert!(reason.contains("CUDA GPU"), "{reason}");
                assert!(reason.contains(names), "{device:?}: {reason}");
                assert!(!reason.contains("GiB"), "{reason}");
            }
        }
    }

    #[tokio::test]
    async fn a_loading_or_ready_slot_still_occupies_the_model() {
        for state in ["loading", "ready"] {
            let slots: &'static str = Box::leak(
                format!(
                    r#"{{"slots":[{{"slot_id":"live","model_name":"audio/whisper-tiny","model_path":"/fixture","device":"cpu","state":"{state}"}},{{"slot_id":"other","model_name":"other","model_path":"/fixture","device":"cpu","state":"error"}}]}}"#
                )
                .into_boxed_str(),
            );
            let (endpoint, requests) = spawn_slot_stub(slots, UNLOADED).await;
            let client = TorchClient::new(Some(&endpoint));

            assert_eq!(
                slot_refusal(&client, "audio/whisper-tiny", "occupied")
                    .await
                    .unwrap()
                    .as_deref(),
                Some("occupied")
            );
            // Another model's failed slot is not this load's to release.
            assert!(requests
                .lock()
                .unwrap()
                .iter()
                .all(|request| !request.starts_with("POST /api/unload")));
        }
    }

    #[test]
    fn a_gpu_profile_loads_on_the_platform_gpu() {
        let expected = if cfg!(target_os = "macos") {
            ComputeDevice::Mps
        } else {
            ComputeDevice::Cuda(0)
        };
        assert_eq!(profile_device(RuntimeDeviceMode::Gpu), expected);
        assert_eq!(profile_device(RuntimeDeviceMode::Cpu), ComputeDevice::Cpu);
        assert_eq!(profile_device(RuntimeDeviceMode::Auto), ComputeDevice::Auto);
    }

    #[test]
    fn the_sidecar_receives_each_module_with_its_role() {
        let recorded = json!({
            "source": {"kind": "package"},
            "model_kind": "SentenceTransformer",
            "modules": [
                "sentence_transformers.models.Transformer",
                "sentence_transformers.models.Pooling",
                "sentence_transformers.models.Dense",
                "sentence_transformers.models.Normalize"
            ],
            "pooling": "mean",
            "normalize": true
        });
        let sent = detailed_declarations(recorded).unwrap();
        let roles: Vec<&str> = sent["module_details"]
            .as_array()
            .unwrap()
            .iter()
            .map(|module| module["role"].as_str().unwrap())
            .collect();
        assert_eq!(roles, ["transformer", "pooling", "dense", "normalize"]);
        // A record written before module details carries no Dense layer, which
        // the sidecar refuses with the reason instead of skipping the stage.
        assert!(sent["module_details"][2].get("dense").is_none());
        assert!(detailed_declarations(json!({"modules": 3}))
            .unwrap_err()
            .contains("resolve them again"));
    }

    #[tokio::test]
    async fn fp8_requires_matching_config_in_resolved_package() {
        let package = tempfile::tempdir().unwrap();
        let config_path = package.path().join("config.json");
        let components = ResolvedComponents {
            // The resolver hands over a canonical package path.
            path: package
                .path()
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            selected_fp8: true,
        };
        let fp8 = json!({
            "model_type": "qwen3",
            "hidden_size": 4096,
            "quantization_config": {
                "quant_method": "fp8",
                "weight_block_size": [128, 128]
            }
        });
        tokio::fs::write(&config_path, fp8.to_string())
            .await
            .unwrap();
        assert!(is_validated_fp8_qwen3_encoder(&components).await);

        for changed in [
            json!({"model_type": "qwen2"}),
            json!({"hidden_size": 8192}),
            json!({"quantization_config": null}),
            json!({"quantization_config": {"quant_method": "bitsandbytes", "weight_block_size": [128, 128]}}),
            json!({"quantization_config": {"quant_method": "fp8", "weight_block_size": [64, 128]}}),
            json!({"quantization_config": {"quant_method": "fp8"}}),
        ] {
            let mut config = fp8.clone();
            for (key, value) in changed.as_object().unwrap() {
                config[key] = value.clone();
            }
            tokio::fs::write(&config_path, config.to_string())
                .await
                .unwrap();
            assert!(!is_validated_fp8_qwen3_encoder(&components).await);
        }
        tokio::fs::write(&config_path, "invalid json")
            .await
            .unwrap();
        assert!(!is_validated_fp8_qwen3_encoder(&components).await);
        tokio::fs::remove_file(&config_path).await.unwrap();
        assert!(!is_validated_fp8_qwen3_encoder(&components).await);
    }

    #[tokio::test]
    async fn fp8_looking_config_with_bf16_or_unknown_catalog_selection_keeps_42_gib() {
        let package = tempfile::tempdir().unwrap();
        let config = json!({
            "model_type": "qwen3", "hidden_size": 4096,
            "quantization_config": {"quant_method": "fp8", "weight_block_size": [128, 128]}
        });
        tokio::fs::write(package.path().join("config.json"), config.to_string())
            .await
            .unwrap();
        for metadata in [
            json!({"selected_artifact_quant": "BF16"}),
            json!({"selected_artifact_quant": "UNKNOWN"}),
            json!({}),
        ] {
            let components = ResolvedComponents {
                // The resolver hands over a canonical package path.
                path: package
                    .path()
                    .canonicalize()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
                selected_fp8: selected_artifact_is_fp8(&metadata),
            };
            let fp8_encoder = is_validated_fp8_qwen3_encoder(&components).await;
            assert!(!fp8_encoder);
            assert!(!flux_ram_sufficient(true, 100 * GIB, 62.0, fp8_encoder));
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fp8_config_symlink_cannot_escape_package() {
        let package = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let components = ResolvedComponents {
            // The resolver hands over a canonical package path.
            path: package
                .path()
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            selected_fp8: true,
        };
        let config = json!({
            "model_type": "qwen3", "hidden_size": 4096,
            "quantization_config": {"quant_method": "fp8", "weight_block_size": [128, 128]}
        });
        std::fs::write(outside.path().join("config.json"), config.to_string()).unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("config.json"),
            package.path().join("config.json"),
        )
        .unwrap();
        assert!(!is_validated_fp8_qwen3_encoder(&components).await);
    }

    #[test]
    fn flux_ram_threshold_depends_on_verified_fp8_encoder() {
        let total = 100 * GIB;
        assert!(flux_ram_sufficient(true, total, 62.0, true));
        assert!(!flux_ram_sufficient(true, total, 62.01, true));
        assert!(!flux_ram_sufficient(true, total, 62.0, false));
        assert!(flux_ram_sufficient(true, total, 58.0, false));
        assert!(!flux_ram_sufficient(true, total, 58.01, false));
    }

    #[test]
    fn flux_ram_rejects_failed_or_invalid_telemetry() {
        let total = 100 * GIB;
        assert!(!flux_ram_sufficient(false, total, 0.0, true));
        assert!(!flux_ram_sufficient(true, 0, 0.0, true));
        assert!(!flux_ram_sufficient(true, total, f32::NAN, true));
        assert!(!flux_ram_sufficient(true, total, -1.0, true));
        assert!(!flux_ram_sufficient(true, total, 101.0, true));
    }
}
