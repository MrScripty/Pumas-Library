//! Torch serving through canonical profile ownership and library-resolved assets.

use super::serving::{
    current_serving_snapshot, decorate_serving_snapshot, non_critical_failure_response,
    serving_error,
};
use crate::server::AppState;
use pumas_app_manager::torch_client::{
    ComputeDevice, SlotState, TorchClient, TorchCompatibilityError,
    TORCH_AUDIO_TRANSCRIPTION_CAPABILITY, TORCH_IMAGE_GENERATION_CAPABILITY,
    TORCH_SPEECH_GENERATION_CAPABILITY, TORCH_SPEECH_SYNTHESIS_MODEL_TYPE,
    TORCH_VIDEO_GENERATION_CAPABILITY,
};
use pumas_app_manager::TorchIdentityFailure;
use pumas_library::models::{
    AssetValidationState, ModelServeErrorCode, RuntimeDeviceMode, RuntimeProfileId,
    RuntimeProviderId, ServeModelRequest, ServeModelResponse, ServedModelLoadState,
    ServedModelStatus, UnserveModelRequest, UnserveModelResponse,
};
use pumas_library::runtime_profiles::OwnedRuntimeProfileObservation;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long the sidecar waits for its device in one go.
const UNLOAD_WAIT: Duration = Duration::from_secs(20);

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
    let Some(record) = record else {
        return non_critical_failure_response(
            state,
            fail(
                ModelServeErrorCode::ModelNotFound,
                "The model is not in the library",
            ),
        )
        .await;
    };
    if !declares_image_generation(&record) {
        let reason = format!(
            "Torch serves this {} model through no path: it serves Diffusers image and video \
             packages, speech models, and text embedders and rerankers",
            record.model_type
        );
        return non_critical_failure_response(
            state,
            fail(ModelServeErrorCode::InvalidFormat, &reason),
        )
        .await;
    }
    serve_torch_image_model(state, request, operation, &record).await
}

/// Whether a record declares image generation: its library type, or a
/// text-to-image or image-to-image task.
fn declares_image_generation(record: &pumas_library::index::ModelRecord) -> bool {
    matches!(record.model_type.as_str(), "diffusion" | "image")
        || ["pipeline_tag", "task_type_primary"].iter().any(|key| {
            matches!(
                record.metadata.get(*key).and_then(Value::as_str),
                Some("text-to-image" | "image-to-image")
            )
        })
}

/// Serve a library Diffusers image package through the managed Torch
/// runtime. Pumas holds no per-model code (ADR 0007): the sidecar loads what
/// the package declares (its pipeline and component classes, and their
/// quantization) and refuses with the missing declaration or requirement.
/// A package of single-file transformers loads over the base pipeline its
/// record declares (`base_model`), resolved from the library. Placement
/// follows the preset; no flat memory floor is applied.
async fn serve_torch_image_model(
    state: &AppState,
    request: ServeModelRequest,
    operation: &pumas_library::serving::ServingLoadOperation,
    record: &pumas_library::index::ModelRecord,
) -> pumas_library::Result<Value> {
    let fail = |code, message: &str| serving_error(code, message, &request);
    let package = match library_package(state, record).await {
        Ok(package) => package,
        Err(reason) => {
            return non_critical_failure_response(
                state,
                fail(ModelServeErrorCode::ModelNotExecutable, &reason),
            )
            .await;
        }
    };
    let base = if tokio::fs::metadata(package.join("model_index.json"))
        .await
        .is_ok()
    {
        None
    } else {
        match base_pipeline(state, &record.metadata).await {
            Ok(base) => Some(base),
            Err(reason) => {
                return non_critical_failure_response(
                    state,
                    fail(ModelServeErrorCode::ModelNotExecutable, &reason),
                )
                .await;
            }
        }
    };
    let device = match load_device_mode(state, &request).await {
        Ok(mode) => profile_device(mode),
        Err((code, reason)) => {
            return non_critical_failure_response(state, fail(code, &reason)).await;
        }
    };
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
            &package.to_string_lossy(),
            &request.model_id,
            &device,
            base.as_ref().map(|base| base.to_string_lossy()).as_deref(),
        )
        .await
    {
        Ok(slot) if slot.state == SlotState::Ready => slot,
        Ok(slot) => {
            tracing::warn!(?slot, "Torch image load did not become ready");
            return non_critical_failure_response(
                state,
                fail(
                    ModelServeErrorCode::ProviderLoadFailed,
                    "The image pipeline did not become ready in this Torch runtime; inspect its runtime log",
                ),
            )
            .await;
        }
        Err(error) => {
            // The sidecar's reason names the refused declaration or the
            // requirement the device does not meet.
            let reason =
                format!("The image pipeline could not load in this Torch runtime: {error}");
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
        TORCH_IMAGE_GENERATION_CAPABILITY,
    )
    .await
}

/// A library model's package directory, validated and inside the library.
/// A Diffusers package keeps components in subdirectories, so the package is
/// the record's own directory, not the parent of its execution entry.
async fn library_package(
    state: &AppState,
    record: &pumas_library::index::ModelRecord,
) -> Result<PathBuf, String> {
    let descriptor = state
        .api
        .resolve_model_execution_descriptor(&record.id)
        .await
        .map_err(|error| format!("The model's files could not be resolved: {error}"))?;
    if descriptor.validation_state != AssetValidationState::Valid {
        return Err("The model's files are not validated; repair it in Pumas first".into());
    }
    let library = state.api.model_library();
    let missing = |_| "The model's files are missing from the library".to_string();
    let root = tokio::fs::canonicalize(library.library_root())
        .await
        .map_err(missing)?;
    let package = tokio::fs::canonicalize(library.library_root().join(&record.path))
        .await
        .map_err(missing)?;
    if !package.starts_with(&root)
        || !tokio::fs::metadata(&package)
            .await
            .map_err(missing)?
            .is_dir()
    {
        return Err("The model's package is outside its library".into());
    }
    Ok(package)
}

/// The one base model a record declares: its recorded `base_model`, else its
/// model card's (a string or a one-entry list).
fn declared_base_model(metadata: &Value) -> Option<String> {
    let single = |value: &Value| match value {
        Value::String(base) => Some(base.clone()),
        Value::Array(bases) => match bases.as_slice() {
            [Value::String(base)] => Some(base.clone()),
            _ => None,
        },
        _ => None,
    };
    metadata
        .get("base_model")
        .filter(|value| !value.is_null())
        .and_then(single)
        .or_else(|| {
            metadata
                .get("model_card")
                .and_then(|card| card.get("base_model"))
                .and_then(single)
        })
}

/// The library package of the base pipeline a single-file transformer
/// package declares, or why there is none to load it over.
async fn base_pipeline(state: &AppState, metadata: &Value) -> Result<PathBuf, String> {
    let Some(base) = declared_base_model(metadata) else {
        return Err(
            "This package has no model_index.json and declares no single base model \
                    (base_model) to load its transformer over"
                .into(),
        );
    };
    let records = state
        .api
        .model_library()
        .list_models()
        .await
        .map_err(|error| format!("The library could not be read: {error}"))?;
    let mut pipelines = Vec::new();
    for candidate in records.iter().filter(|model| {
        model.metadata.get("repo_id").and_then(Value::as_str) == Some(base.as_str())
    }) {
        if let Ok(package) = library_package(state, candidate).await {
            if tokio::fs::metadata(package.join("model_index.json"))
                .await
                .is_ok()
            {
                pipelines.push(package);
            }
        }
    }
    choose_base(&base, pipelines)
}

/// The one pipeline package of `base` in the library, or why there is none.
fn choose_base(base: &str, pipelines: Vec<PathBuf>) -> Result<PathBuf, String> {
    match pipelines.as_slice() {
        [package] => Ok(package.clone()),
        [] => Err(format!(
            "This package's transformer loads over its base model {base}; acquire that \
             Diffusers pipeline in Pumas first"
        )),
        _ => Err(format!(
            "The library holds several {base} pipeline packages; keep one to load this \
             package's transformer over"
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
                tracing::warn!(?error, %tag, "Selected Torch runtime identity check failed");
                let code = match &error {
                    TorchIdentityFailure::Damaged { .. } => ModelServeErrorCode::MissingRuntime,
                    TorchIdentityFailure::TookTooLong { .. } => {
                        ModelServeErrorCode::ProviderLoadFailed
                    }
                };
                return non_critical_failure_response(state, fail(code, &error.to_string()))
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
        tool_calls: None,
        reasoning: None,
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

/// `waits`: the sidecar may take a while to finish what its device computes, for
/// whichever model. Otherwise it refuses at once.
pub(super) async fn unserve_torch_model(
    state: &AppState,
    waits: bool,
    request: UnserveModelRequest,
    profile_id: RuntimeProfileId,
    model_alias: String,
) -> pumas_library::Result<super::serving::Unserved> {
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
        let wait = if waits { UNLOAD_WAIT } else { Duration::ZERO };
        let unloaded = client.unload_model_when_idle(&slot.slot_id, wait).await;
        if !matches!(unloaded, Ok(true)) {
            if let Err(error) = &unloaded {
                tracing::warn!(%error, "Torch unload failed");
            }
            return Ok(super::serving::Unserved {
                told: serde_json::to_value(UnserveModelResponse {
                    success: true,
                    error: Some("the Torch runtime is busy or did not unload the model".into()),
                    unloaded: false,
                    force_also_stops: Vec::new(),
                    snapshot: Some(current_serving_snapshot(state).await?),
                })?,
                busy: unloaded.is_ok(),
            });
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
        force_also_stops: Vec::new(),
        snapshot: Some(snapshot),
    })?
    .into())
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

    /// The owner's unload lets the sidecar wait for its device; the scheduler's,
    /// which has others to look after, does not.
    #[tokio::test]
    async fn an_unload_says_how_long_the_device_may_take() {
        for (wait, sent) in [(UNLOAD_WAIT, true), (Duration::ZERO, false)] {
            let (endpoint, requests) = spawn_slot_stub(FAILED_SLOT, UNLOADED).await;
            let client = TorchClient::new(Some(&endpoint));
            let unloaded = client.unload_model_when_idle("failed", wait).await;
            assert!(matches!(unloaded, Ok(true)), "{unloaded:?}");
            let requests = requests.lock().unwrap();
            assert_eq!(requests[0].contains(r#""wait_seconds":20"#), sent);
        }
    }

    /// The scheduler tries an unload again when the device is only at work.
    #[tokio::test]
    async fn an_unload_tells_a_busy_device_from_a_failure() {
        for (status, code, busy) in [
            (409, "runtime_busy", true),
            (409, "slot_loading", false),
            (500, "internal_error", false),
        ] {
            let refusal = format!(r#"{{"detail":{{"code":"{code}","message":"no"}}}}"#);
            let (endpoint, _) = spawn_slot_stub(FAILED_SLOT, (status, refusal.leak())).await;
            let client = TorchClient::new(Some(&endpoint));
            let unloaded = client.unload_model_unless_busy("failed").await;
            assert_eq!(matches!(unloaded, Ok(false)), busy, "{code}: {unloaded:?}");
            assert_eq!(unloaded.is_err(), !busy, "{code}");
        }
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
    fn a_single_file_transformer_package_declares_one_base_model() {
        // Recorded on the record, as a string or a one-entry list.
        assert_eq!(
            declared_base_model(&json!({"base_model": ["Tongyi-MAI/Z-Image-Turbo"]})).as_deref(),
            Some("Tongyi-MAI/Z-Image-Turbo")
        );
        // Otherwise read from the model card.
        assert_eq!(
            declared_base_model(&json!({
                "base_model": null,
                "model_card": {"base_model": "Tongyi-MAI/Z-Image-Turbo"}
            }))
            .as_deref(),
            Some("Tongyi-MAI/Z-Image-Turbo")
        );
        // Several bases, or none, name no single pipeline to load over.
        assert_eq!(
            declared_base_model(&json!({"base_model": ["a/b", "c/d"]})),
            None
        );
        assert_eq!(declared_base_model(&json!({})), None);
    }

    fn record(model_type: &str, metadata: Value) -> pumas_library::index::ModelRecord {
        pumas_library::index::ModelRecord {
            id: format!("{model_type}/acme/model"),
            path: format!("{model_type}/acme/model"),
            cleaned_name: "model".into(),
            official_name: "model".into(),
            model_type: model_type.into(),
            tags: Vec::new(),
            hashes: Default::default(),
            metadata,
            updated_at: String::new(),
        }
    }

    #[test]
    fn only_records_that_declare_image_generation_take_the_image_path() {
        assert!(declares_image_generation(&record("diffusion", json!({}))));
        assert!(declares_image_generation(&record(
            "unknown",
            json!({"pipeline_tag": "text-to-image"})
        )));
        // An LLM fine-tune with a base model is not an image package.
        assert!(!declares_image_generation(&record(
            "llm",
            json!({"base_model": "Qwen/Qwen3-8B", "pipeline_tag": "text-generation"})
        )));
        assert!(!declares_image_generation(&record("unknown", json!({}))));
    }

    /// A library with `packages`: (model id, repo id, whether the package has
    /// a `model_index.json`), indexed as the library indexes them.
    async fn library_with(packages: &[(&str, &str, bool)]) -> (tempfile::TempDir, AppState) {
        let temp = tempfile::TempDir::new().unwrap();
        let state = crate::handlers::test_support::build_test_app_state(temp.path()).await;
        let root = state.api.model_library().library_root().to_path_buf();
        for (model_id, repo_id, pipeline) in packages {
            let dir = root.join(model_id);
            std::fs::create_dir_all(dir.join("vae")).unwrap();
            std::fs::write(
                dir.join("vae/diffusion_pytorch_model.safetensors"),
                model_id.as_bytes(),
            )
            .unwrap();
            if *pipeline {
                std::fs::write(
                    dir.join("model_index.json"),
                    r#"{"_class_name":"ZImagePipeline","vae":["diffusers","AutoencoderKL"]}"#,
                )
                .unwrap();
            }
            std::fs::write(
                dir.join("metadata.json"),
                serde_json::to_string_pretty(&json!({
                    "model_id": model_id,
                    "family": "acme",
                    "model_type": "diffusion",
                    "official_name": model_id,
                    "cleaned_name": model_id.rsplit('/').next().unwrap(),
                    "repo_id": repo_id,
                    "storage_kind": "library_owned",
                    "bundle_format": "diffusers_directory",
                    "validation_state": "valid"
                }))
                .unwrap(),
            )
            .unwrap();
        }
        state.api.model_library().rebuild_index().await.unwrap();
        (temp, state)
    }

    #[tokio::test]
    async fn the_base_pipeline_is_the_one_library_pipeline_of_the_declared_repository() {
        let (_temp, state) = library_with(&[
            ("diffusion/acme/base", "acme/base", true),
            ("diffusion/acme/no-index", "acme/no-index", false),
        ])
        .await;
        let base = base_pipeline(&state, &json!({"base_model": "acme/base"}))
            .await
            .unwrap();
        assert!(base.ends_with("diffusion/acme/base"), "{base:?}");

        // No record of the repository.
        let reason = base_pipeline(&state, &json!({"base_model": "acme/missing"}))
            .await
            .unwrap_err();
        assert!(
            reason.contains("acquire that Diffusers pipeline"),
            "{reason}"
        );
        // A record of the repository that is not a pipeline package is no base.
        let reason = base_pipeline(&state, &json!({"base_model": "acme/no-index"}))
            .await
            .unwrap_err();
        assert!(
            reason.contains("acquire that Diffusers pipeline"),
            "{reason}"
        );
        // Several pipeline packages of the repository are ambiguous.
        let reason = choose_base(
            "acme/dup",
            vec![PathBuf::from("/library/a"), PathBuf::from("/library/b")],
        )
        .unwrap_err();
        assert!(
            reason.contains("several acme/dup pipeline packages"),
            "{reason}"
        );
        // A record that declares no base.
        let reason = base_pipeline(&state, &json!({})).await.unwrap_err();
        assert!(reason.contains("declares no single base model"), "{reason}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_package_outside_the_library_is_refused() {
        let (temp, state) = library_with(&[("diffusion/acme/base", "acme/base", true)]).await;
        let library = state.api.model_library().library_root().to_path_buf();
        // The record's directory now links to a directory elsewhere.
        let outside = temp.path().join("outside");
        std::fs::rename(library.join("diffusion/acme/base"), &outside).unwrap();
        std::os::unix::fs::symlink(&outside, library.join("diffusion/acme/base")).unwrap();
        let mut escaped = record("diffusion", json!({}));
        escaped.id = "diffusion/acme/base".into();
        escaped.path = "diffusion/acme/base".into();
        let reason = library_package(&state, &escaped).await.unwrap_err();
        assert!(
            reason.contains("outside its library") || reason.contains("escapes the library root"),
            "{reason}"
        );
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
}
