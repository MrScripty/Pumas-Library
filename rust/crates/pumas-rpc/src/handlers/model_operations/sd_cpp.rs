//! Image and video generation (ADR 0011) through a managed
//! stable-diffusion.cpp runtime.
//!
//! What a served model accepts comes from its runtime: the recipe declared for
//! it (reference images and masks for editing, a start frame for
//! image-to-video, size and frame alignment, defaults) and the loaded model's
//! capabilities. Video carries sound when the model's declaration fills the
//! audio VAE slot.
//!
//! A generation is an `sd-server` job. Pumas submits it, streams its progress,
//! and cancels it through the job API when the caller leaves. Images return as
//! PNG; videos are checked and published into the generated-artifact store.
use super::{error, reject, stream, types::*};
use crate::artifacts::{retention::Limit, ArtifactStore, PublishError};
use crate::handlers::artifacts::store;
use crate::sd_cpp_runtime::{Mode, RuntimeError, ServedFacts};
use crate::{http_transport::RequestDisconnect, server::AppState};
use axum::{
    body::{Body, Bytes},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use pumas_library::models::{
    saved_f64, saved_u32, InferenceParamSchema, RuntimeLifecycleState, RuntimeProviderId,
    ServedModelStatus,
};
use std::{convert::Infallible, sync::Arc, time::Duration};

/// How often a running job is polled for progress.
const POLL: Duration = Duration::from_millis(500);
/// The prompt bound the generation adapters enforce, in characters.
const MAX_PROMPT_CHARACTERS: usize = 4000;
/// The bound on a job document when the store declares no size limit: the
/// encoded result is read into memory whole before it is decoded.
const DEFAULT_MAX_JOB_BYTES: usize = 2 * 1024 * 1024 * 1024;
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
/// The container Pumas asks for: `sd-server` writes WebM itself, with its
/// audio track when the model has one, so the host needs no FFmpeg.
const VIDEO_FORMAT: &str = "webm";
const VIDEO_FILE: &str = "video.webm";
const VIDEO_MEDIA_TYPE: &str = "video/webm";

/// Whether `provider`'s manifest names the stable-diffusion.cpp adapter
/// module (`adapter.custom.id` `sd-cpp`), whose jobs and recipe facts this
/// module speaks.
pub(crate) fn speaks(state: &AppState, provider: RuntimeProviderId) -> bool {
    state
        .provider_registry
        .get(provider)
        .is_some_and(|behavior| {
            behavior.serving_adapter_kind == pumas_library::ProviderServingAdapterKind::SdCppRuntime
        })
}

/// The facts of a served model whose process still runs at its endpoint.
pub(super) async fn facts(
    state: &AppState,
    served: &ServedModelStatus,
) -> Option<Arc<ServedFacts>> {
    if !speaks(state, served.provider) {
        return None;
    }
    let endpoint = served.endpoint_url.as_ref()?;
    let owned = state
        .api
        .observe_owned_runtime_profile(&served.profile_id)
        .ok()
        .flatten()?;
    if &owned.endpoint_url != endpoint || owned.state != RuntimeLifecycleState::Running {
        return None;
    }
    state
        .sd_cpp_runtimes
        .facts(&served.profile_id)
        .filter(|facts| facts.endpoint == endpoint.as_str())
}

/// The modalities a served model takes and produces, as its runtime declares.
pub(super) fn modalities(facts: &ServedFacts) -> (Vec<Modality>, Vec<Modality>) {
    let mut input = vec![Modality::Text];
    if accepts_image(facts, Capability::ImageGeneration)
        || accepts_image(facts, Capability::VideoGeneration)
    {
        input.push(Modality::Image);
    }
    let mut output = Vec::new();
    if facts.supports(Mode::Image) {
        output.push(Modality::Image);
    }
    if facts.supports(Mode::Video) {
        output.push(Modality::Video);
        if facts.audio {
            output.push(Modality::Audio);
        }
    }
    (input, output)
}

/// Whether the capability takes an image: for image generation, as a
/// reference or as the source of a masked edit; for video, a start frame.
pub(super) fn accepts_image(facts: &ServedFacts, capability: Capability) -> bool {
    match capability {
        Capability::ImageGeneration => takes_references(facts) || takes_masks(facts),
        Capability::VideoGeneration => {
            facts.supports(Mode::Video) && facts.feature(Mode::Video, "init_image")
        }
        _ => false,
    }
}

/// Whether an image to edit guides the generation as a reference.
fn takes_references(facts: &ServedFacts) -> bool {
    facts.supports(Mode::Image) && facts.feature(Mode::Image, "ref_images")
}

/// Whether a generation can start from a source image and change only what a
/// mask marks. The runtime needs both: it refuses a mask without a source.
fn takes_masks(facts: &ServedFacts) -> bool {
    facts.supports(Mode::Image)
        && facts.starts_from_image()
        && facts.feature(Mode::Image, "mask_image")
}

/// The roles an image part may have for the capability.
pub(super) fn image_roles(facts: &ServedFacts, capability: Capability) -> Vec<ImageRole> {
    if capability == Capability::ImageGeneration && takes_masks(facts) {
        vec![ImageRole::Mask]
    } else {
        Vec::new()
    }
}

fn mode_of(capability: Capability) -> Option<Mode> {
    match capability {
        Capability::ImageGeneration => Some(Mode::Image),
        Capability::VideoGeneration => Some(Mode::Video),
        _ => None,
    }
}

/// Whether the served model offers the capability.
pub(super) fn supports(facts: &ServedFacts, capability: Capability) -> bool {
    mode_of(capability).is_some_and(|mode| facts.supports(mode))
}

fn size_bound(facts: &ServedFacts, option: OptionName, mode: Mode) -> OptionBound {
    let step = facts.size_multiple();
    let limits = facts.capabilities.limits;
    let (minimum, maximum, key) = match option {
        OptionName::Width => (limits.min_width, limits.max_width, "width"),
        _ => (limits.min_height, limits.max_height, "height"),
    };
    OptionBound {
        option,
        minimum: f64::from(minimum.unwrap_or(step).max(step)),
        // The runtime's own limit; without one, Pumas adds no cap of its own.
        maximum: f64::from(maximum.unwrap_or(u32::MAX)),
        multiple_of: Some(f64::from(step)),
        offset: None,
        default: facts.default_u32(mode, key).map(f64::from),
    }
}

fn plain(option: OptionName, minimum: f64, maximum: f64) -> OptionBound {
    OptionBound {
        option,
        minimum,
        maximum,
        multiple_of: None,
        offset: None,
        default: None,
    }
}

/// The steps bound: a fixed sigma schedule's step count, otherwise the
/// model's default.
fn steps_bound(facts: &ServedFacts, mode: Mode) -> OptionBound {
    OptionBound {
        default: facts
            .fixed_schedule_steps(mode)
            .or_else(|| facts.default_u32(mode, "steps"))
            .map(f64::from),
        ..plain(OptionName::Steps, 1., f64::from(u32::MAX))
    }
}

fn guidance_bound(facts: &ServedFacts, mode: Mode) -> OptionBound {
    OptionBound {
        default: facts.default_f64(mode, "cfg_scale"),
        ..plain(OptionName::Guidance, 0., f64::from(u32::MAX))
    }
}

/// Bounds of image generation: sizes in the recipe's increment within the
/// runtime's limits, steps, guidance, a seed, the prompt bound, and the
/// strength of an edit that starts from its source image.
pub(super) fn image_bounds(facts: &ServedFacts) -> Vec<OptionBound> {
    let mut bounds = vec![
        size_bound(facts, OptionName::Width, Mode::Image),
        size_bound(facts, OptionName::Height, Mode::Image),
        steps_bound(facts, Mode::Image),
        guidance_bound(facts, Mode::Image),
        plain(OptionName::Seed, 0., f64::from(u32::MAX)),
        plain(
            OptionName::InputCharacters,
            1.,
            MAX_PROMPT_CHARACTERS as f64,
        ),
    ];
    if takes_masks(facts) {
        bounds.push(OptionBound {
            default: facts.default_f64(Mode::Image, "strength"),
            ..plain(OptionName::Strength, 0., 1.)
        });
    }
    if accepts_image(facts, Capability::ImageGeneration) {
        bounds.extend(super::parts::image_bounds(1, false));
    }
    bounds
}

/// Bounds of video generation: sizes as for images, frame counts the recipe
/// aligns (`offset + k * step`), the frame rate, steps and guidance.
pub(super) fn video_bounds(facts: &ServedFacts) -> Vec<OptionBound> {
    let (step, offset) = facts.frame_alignment();
    let mut bounds = vec![
        size_bound(facts, OptionName::Width, Mode::Video),
        size_bound(facts, OptionName::Height, Mode::Video),
        OptionBound {
            option: OptionName::Frames,
            // The smallest legal count: the offset, or one step without one.
            minimum: f64::from(if offset > 0 { offset } else { step.max(1) }),
            maximum: f64::from(u32::MAX),
            multiple_of: Some(f64::from(step)),
            offset: (offset > 0).then_some(f64::from(offset)),
            default: facts
                .default_u32(Mode::Video, "video_frames")
                .map(f64::from),
        },
        OptionBound {
            default: facts.default_u32(Mode::Video, "fps").map(f64::from),
            ..plain(OptionName::Fps, 1., f64::from(u32::MAX))
        },
        steps_bound(facts, Mode::Video),
        guidance_bound(facts, Mode::Video),
        plain(OptionName::Seed, 0., f64::from(u32::MAX)),
        plain(
            OptionName::InputCharacters,
            1.,
            MAX_PROMPT_CHARACTERS as f64,
        ),
    ];
    if accepts_image(facts, Capability::VideoGeneration) {
        bounds.extend(super::parts::image_bounds(1, false));
    }
    bounds
}

/// The sampling methods and schedulers the running build offers, with the
/// model's defaults. A fixed sigma schedule replaces the scheduler, so its
/// default is the recipe's own schedule (no named default).
pub(super) fn choices(facts: &ServedFacts, capability: Capability) -> Vec<OptionChoices> {
    let Some(mode) = mode_of(capability) else {
        return Vec::new();
    };
    let mut choices = Vec::new();
    if !facts.capabilities.samplers.is_empty() {
        choices.push(OptionChoices {
            option: ChoiceOptionName::SamplingMethod,
            values: facts.capabilities.samplers.clone(),
            default: facts
                .default_text(mode, "sampling_method")
                .or_else(|| facts.default_text(mode, "sample_method")),
        });
    }
    if !facts.capabilities.schedulers.is_empty() {
        choices.push(OptionChoices {
            option: ChoiceOptionName::Scheduler,
            values: facts.capabilities.schedulers.clone(),
            default: facts.default_text(mode, "scheduler"),
        });
    }
    choices
}

/// Check a named choice against what the running build offers.
fn choice(
    option: &str,
    value: Option<&String>,
    offered: &[String],
) -> Result<Option<String>, Rejection> {
    let Some(value) = value else {
        return Ok(None);
    };
    if offered.is_empty() {
        return Err(Rejection::invalid(format!(
            "this stable-diffusion.cpp build reports no {option} values; omit options.{option}"
        )));
    }
    if !offered.iter().any(|known| known == value) {
        return Err(Rejection::invalid(format!(
            "options.{option} {value:?} is not offered by this runtime; use one of {}",
            offered.join(", ")
        )));
    }
    Ok(Some(value.clone()))
}

/// An encoded image as the request carries it.
type Picture = (ImageEncoding, String);

/// What the runtime does with a request's image.
#[derive(Debug, Clone, Copy, PartialEq)]
struct ImageUse {
    /// The generation starts from it (`init_image`).
    source: bool,
    /// It guides the generation (`ref_images`).
    reference: bool,
}

/// A checked request ready for the runtime.
#[derive(Debug, Clone, PartialEq)]
struct Prepared {
    mode: Mode,
    prompt: String,
    image: Option<Picture>,
    image_use: ImageUse,
    /// White where the image may change.
    mask: Option<Picture>,
    strength: Option<f64>,
    width: u32,
    height: u32,
    frames: Option<u32>,
    fps: Option<u32>,
    seed: u32,
    steps: Option<u32>,
    guidance: Option<f64>,
    sampling_method: Option<String>,
    scheduler: Option<String>,
    /// The request, or for steps the model's saved Inference Steps when the
    /// request omits them, chose a scheduler or a step count other than the
    /// recipe's, which replaces the recipe's fixed sigma schedule.
    generated_schedule: bool,
}

fn random_seed() -> u32 {
    let id = pumas_library::runtime_profiles::new_generated_artifact_id();
    u32::from_str_radix(&id[..8], 16).unwrap_or_default()
}

/// Check a request against what the served model declares. An option the
/// request leaves out takes the model's saved inference setting (seed,
/// inference steps, guidance scale, frame rate), then the runtime's default.
fn prepare(
    request: &OperationRequest,
    facts: &ServedFacts,
    saved: &[InferenceParamSchema],
    seed_source: impl FnOnce() -> u32,
) -> Result<Prepared, Rejection> {
    let mode = mode_of(request.capability)
        .ok_or_else(|| Rejection::invalid("stable-diffusion.cpp generates images and videos"))?;
    if !facts.supports(mode) {
        return Err(Rejection::new(
            ErrorCode::CapabilityUnavailable,
            "the served model's runtime does not offer this generation mode",
        ));
    }
    let (prompt, image, mask) = match &request.input {
        OperationInput::Text { text } => (text.clone(), None, None),
        OperationInput::Prompt { parts } => {
            let mut texts = Vec::new();
            let mut image = None;
            let mut mask = None;
            for part in parts {
                match part {
                    ContentPart::Text { text } => texts.push(text.as_str()),
                    ContentPart::Image {
                        encoding,
                        data_base64,
                        role: None,
                    } if image.is_none() => image = Some((*encoding, data_base64.clone())),
                    ContentPart::Image {
                        encoding,
                        data_base64,
                        role: Some(ImageRole::Mask),
                    } if mask.is_none() => mask = Some((*encoding, data_base64.clone())),
                    _ => {
                        return Err(Rejection::new(
                            ErrorCode::UnsupportedModality,
                            "the prompt takes text parts, at most one image part and its mask",
                        ))
                    }
                }
            }
            (texts.join("\n"), image, mask)
        }
        _ => return Err(Rejection::invalid("generation takes text or a prompt")),
    };
    if prompt.trim().is_empty() || prompt.chars().count() > MAX_PROMPT_CHARACTERS {
        return Err(Rejection::invalid(format!(
            "the prompt must be 1-{MAX_PROMPT_CHARACTERS} characters"
        )));
    }
    if image.is_some() && !accepts_image(facts, request.capability) {
        return Err(Rejection::new(
            ErrorCode::UnsupportedModality,
            "this model's runtime declares no image input for this capability; send text only",
        ));
    }
    if mask.is_some() && image_roles(facts, request.capability).is_empty() {
        return Err(Rejection::new(
            ErrorCode::UnsupportedModality,
            "this model's runtime declares no masked editing for this capability; send the image \
             without a mask",
        ));
    }
    if mask.is_some() && image.is_none() {
        return Err(Rejection::invalid(
            "a mask needs the image it applies to, as an image part without a role",
        ));
    }
    let image_use = match mode {
        Mode::Video => ImageUse {
            source: true,
            reference: false,
        },
        // An unmasked edit stays a reference where the model takes one. With
        // a mask the picture is also what the unmasked area is kept from.
        Mode::Image => {
            let reference = takes_references(facts);
            ImageUse {
                source: mask.is_some() || !reference,
                reference,
            }
        }
    };
    let strength = match &request.options {
        OperationOptions::ImageGeneration { strength, .. } => *strength,
        _ => None,
    };
    if let Some(strength) = strength {
        if !strength.is_finite() || !(0. ..=1.).contains(&strength) {
            return Err(Rejection::invalid(format!(
                "options.strength must be a number from 0 to 1; got {strength}"
            )));
        }
        // The runtime ignores a strength it has no source image for.
        if !takes_masks(facts) {
            return Err(Rejection::invalid(
                "this model does not start from a source image; omit options.strength",
            ));
        }
        if image.is_none() {
            return Err(Rejection::invalid(
                "options.strength sets how far a source image may change; send an image or omit it",
            ));
        }
        if !image_use.source {
            return Err(Rejection::invalid(
                "this model takes an image without a mask as a reference, which has no strength; \
                 send a mask or omit options.strength",
            ));
        }
    }
    let (width, height, seed, frames, fps, steps, guidance, sampling_method, scheduler) =
        match &request.options {
            OperationOptions::ImageGeneration {
                width,
                height,
                seed,
                steps,
                guidance,
                sampling_method,
                scheduler,
                strength: _,
            } if mode == Mode::Image => (
                *width,
                *height,
                *seed,
                None,
                None,
                *steps,
                *guidance,
                sampling_method.as_ref(),
                scheduler.as_ref(),
            ),
            OperationOptions::VideoGeneration {
                width,
                height,
                frames,
                fps,
                seed,
                steps,
                guidance,
                sampling_method,
                scheduler,
            } if mode == Mode::Video => (
                *width,
                *height,
                *seed,
                Some(*frames),
                *fps,
                *steps,
                *guidance,
                sampling_method.as_ref(),
                scheduler.as_ref(),
            ),
            _ => {
                return Err(Rejection::invalid(
                    "the options do not match the capability",
                ))
            }
        };
    // An option the request leaves out takes the model's saved setting,
    // checked like a stated one.
    let seed = seed.or_else(|| saved_u32(saved, "seed"));
    let steps = steps.or_else(|| saved_u32(saved, "num_inference_steps"));
    let guidance = guidance.or_else(|| saved_f64(saved, "guidance_scale"));
    if steps == Some(0) {
        return Err(Rejection::invalid("options.steps must be at least 1"));
    }
    if guidance.is_some_and(|guidance| !guidance.is_finite() || guidance < 0.) {
        return Err(Rejection::invalid(
            "options.guidance must be a finite number of at least 0",
        ));
    }
    let sampling_method = choice(
        "sampling_method",
        sampling_method,
        &facts.capabilities.samplers,
    )?;
    let scheduler = choice("scheduler", scheduler, &facts.capabilities.schedulers)?;
    let generated_schedule = facts
        .fixed_schedule_steps(mode)
        .is_some_and(|fixed| scheduler.is_some() || steps.is_some_and(|steps| steps != fixed));
    let step = facts.size_multiple();
    if width == 0 || height == 0 || width % step != 0 || height % step != 0 {
        return Err(Rejection::invalid(format!(
            "width and height must be positive multiples of {step} for this model; got \
             {width}x{height}"
        )));
    }
    let limits = facts.capabilities.limits;
    let within = |value: u32, min: Option<u32>, max: Option<u32>| {
        min.is_none_or(|min| value >= min) && max.is_none_or(|max| value <= max)
    };
    if !within(width, limits.min_width, limits.max_width)
        || !within(height, limits.min_height, limits.max_height)
    {
        return Err(Rejection::new(
            ErrorCode::RequestLimit,
            format!("{width}x{height} is outside the runtime's size limits"),
        ));
    }
    if let Some(frames) = frames {
        let (frame_step, offset) = facts.frame_alignment();
        if frames < offset.max(1) || (frames - offset) % frame_step != 0 {
            return Err(Rejection::invalid(format!(
                "frames must be {offset} more than a multiple of {frame_step} for this model; \
                 got {frames}"
            )));
        }
    }
    let fps = match mode {
        Mode::Video => Some(
            fps.or_else(|| saved_u32(saved, "fps"))
                .or_else(|| facts.default_u32(Mode::Video, "fps"))
                .ok_or_else(|| {
                    Rejection::invalid("this model declares no frame rate; supply options.fps")
                })?,
        ),
        Mode::Image => None,
    };
    Ok(Prepared {
        mode,
        prompt,
        image,
        image_use,
        mask,
        strength,
        width,
        height,
        frames,
        fps,
        seed: seed.unwrap_or_else(seed_source),
        steps,
        guidance,
        sampling_method,
        scheduler,
        generated_schedule,
    })
}

fn data_url((encoding, data): &Picture) -> String {
    let media = match encoding {
        ImageEncoding::Png => "image/png",
        ImageEncoding::Jpeg => "image/jpeg",
    };
    format!("data:{media};base64,{data}")
}

/// The native job request for a checked request.
fn job_body(prepared: &Prepared) -> serde_json::Value {
    let image = prepared.image.as_ref().map(data_url);
    let source = image.clone().filter(|_| prepared.image_use.source);
    let reference = image.filter(|_| prepared.image_use.reference);
    let mut body = serde_json::json!({
        "prompt": prepared.prompt,
        "width": prepared.width,
        "height": prepared.height,
        "seed": prepared.seed,
        "preview": "none",
    });
    let mut sample = serde_json::Map::new();
    if let Some(steps) = prepared.steps {
        sample.insert("sample_steps".into(), steps.into());
    }
    if let Some(guidance) = prepared.guidance {
        sample.insert(
            "guidance".into(),
            serde_json::json!({ "txt_cfg": guidance }),
        );
    }
    if let Some(method) = &prepared.sampling_method {
        sample.insert("sample_method".into(), method.clone().into());
    }
    if let Some(scheduler) = &prepared.scheduler {
        sample.insert("scheduler".into(), scheduler.clone().into());
    }
    if prepared.generated_schedule {
        // An empty list replaces the recipe's fixed sigmas with the schedule
        // the chosen scheduler and step count generate.
        sample.insert("custom_sigmas".into(), serde_json::json!([]));
    }
    if !sample.is_empty() {
        body["sample_params"] = sample.into();
    }
    match prepared.mode {
        Mode::Image => {
            body["batch_count"] = 1.into();
            body["output_format"] = "png".into();
            body["ref_images"] = serde_json::json!(reference.into_iter().collect::<Vec<_>>());
            if let Some(mask) = &prepared.mask {
                body["mask_image"] = data_url(mask).into();
            }
            if let Some(strength) = prepared.strength {
                body["strength"] = strength.into();
            }
        }
        Mode::Video => {
            body["video_frames"] = prepared.frames.into();
            body["fps"] = prepared.fps.into();
            body["output_format"] = VIDEO_FORMAT.into();
        }
    }
    if let Some(source) = source {
        body["init_image"] = source.into();
    }
    body
}

/// Why a generation ended without a result.
enum Failure {
    CallerLeft,
    Shutdown,
    Report(Rejection, bool),
}

fn failure_status(rejection: &Rejection, admitted: bool) -> StatusCode {
    match (rejection.code, admitted) {
        (ErrorCode::InvalidRequest, false) => StatusCode::BAD_REQUEST,
        (ErrorCode::UnsupportedModality, false) => StatusCode::UNPROCESSABLE_ENTITY,
        (ErrorCode::CapabilityUnavailable, false) => StatusCode::SERVICE_UNAVAILABLE,
        (ErrorCode::RequestLimit, _) => StatusCode::PAYLOAD_TOO_LARGE,
        _ => StatusCode::BAD_GATEWAY,
    }
}

/// Decode and check the request's image, with its mask, off the async runtime.
async fn check_images(prepared: &Prepared) -> Result<(), Rejection> {
    let Some((encoding, data)) = prepared.image.clone() else {
        return Ok(());
    };
    let mask = prepared.mask.clone();
    let size = (prepared.width, prepared.height);
    tokio::task::spawn_blocking(move || match mask {
        Some((mask_encoding, mask)) => {
            super::parts::checked_edit((encoding, &data), (mask_encoding, &mask), size)
        }
        None => super::parts::checked_image(encoding, &data),
    })
    .await
    .unwrap_or_else(|_| Err(Rejection::invalid("image decoding failed")))
}

pub(super) async fn dispatch(
    state: Arc<AppState>,
    disconnect: Option<Extension<RequestDisconnect>>,
    request: OperationRequest,
    served: &ServedModelStatus,
) -> Response {
    let id = Some(request.request_id.clone());
    let Some(facts) = facts(&state, served).await else {
        return reject(
            id,
            Rejection::new(
                ErrorCode::CapabilityUnavailable,
                "the stable-diffusion.cpp runtime for this model is not running",
            ),
        );
    };
    let saved = match state
        .api
        .get_applied_inference_settings(&served.model_id)
        .await
    {
        Ok(saved) => saved,
        // An unreadable record leaves the request as stated.
        Err(error) => {
            tracing::warn!("Sending no saved settings for {}: {error}", served.model_id);
            Vec::new()
        }
    };
    let prepared = match prepare(&request, &facts, &saved, random_seed) {
        Ok(prepared) => prepared,
        Err(rejection) => return reject(id, rejection),
    };
    if let Err(rejection) = check_images(&prepared).await {
        return reject(id, rejection);
    }
    let store = store(&state);
    let max_bytes = match store.retention().await {
        Ok((policy, _)) => match policy.max_bytes {
            Limit::Active { value, .. } => Some(value),
            Limit::Unavailable(_) => None,
        },
        Err(_) => None,
    };
    let staged = if prepared.mode == Mode::Video {
        match store.stage().await {
            Ok(staged) => Some(staged),
            Err(error) => {
                return reject(
                    id,
                    Rejection::new(
                        ErrorCode::CapabilityUnavailable,
                        format!(
                            "the generated-artifact store cannot stage output: {}",
                            error.kind()
                        ),
                    ),
                )
            }
        }
    } else {
        None
    };
    let (events, received) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
    let _ = events.send(StreamEvent::Started {
        contract_version: CONTRACT_VERSION,
        request_id: request.request_id.clone(),
        capability: request.capability,
        model: request.model.clone(),
        profile: served.profile_id.as_str().to_owned(),
    });
    let generation = Generation {
        state: state.clone(),
        request: request.clone(),
        facts,
        prepared,
        store,
        staged,
        job_bound: JobBound::of(max_bytes),
        events,
    };
    // The task owns the job until its terminal state, including the cancel
    // when the caller leaves.
    tokio::spawn(generation.run());
    if request.stream {
        return sse(received);
    }
    finite(id, disconnect, received).await
}

fn sse(received: tokio::sync::mpsc::UnboundedReceiver<StreamEvent>) -> Response {
    let body = futures::stream::unfold((received, false), |(mut received, done)| async move {
        if done {
            return None;
        }
        let event = received.recv().await?;
        let terminal = matches!(
            event,
            StreamEvent::Completed { .. } | StreamEvent::Failed { .. }
        );
        Some((
            Ok::<Bytes, Infallible>(stream::encode(&event)),
            (received, terminal),
        ))
    });
    (
        [
            (header::CONTENT_TYPE, "text/event-stream"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        Body::from_stream(body),
    )
        .into_response()
}

async fn finite(
    id: Option<String>,
    disconnect: Option<Extension<RequestDisconnect>>,
    mut received: tokio::sync::mpsc::UnboundedReceiver<StreamEvent>,
) -> Response {
    let terminal = async {
        while let Some(event) = received.recv().await {
            match event {
                StreamEvent::Completed {
                    request_id,
                    result: Some(result),
                    ..
                } => {
                    return Json(OperationResponse {
                        contract_version: CONTRACT_VERSION,
                        request_id,
                        result,
                    })
                    .into_response()
                }
                StreamEvent::Failed { error: failed, .. } => {
                    let admitted = failed.outcome == Outcome::Unknown;
                    let rejection = Rejection::new(failed.code, failed.message);
                    return error(
                        failure_status(&rejection, admitted),
                        id.clone(),
                        rejection,
                        admitted,
                    );
                }
                _ => {}
            }
        }
        error(
            StatusCode::BAD_GATEWAY,
            id.clone(),
            ErrorCode::TransportLost,
            true,
        )
    };
    tokio::select! {
        biased;
        () = async { match disconnect { Some(Extension(signal)) => signal.disconnected().await, None => std::future::pending().await } } => {
            error(StatusCode::BAD_GATEWAY, id.clone(), ErrorCode::TransportLost, true)
        }
        response = terminal => response,
    }
}

struct Generation {
    state: Arc<AppState>,
    request: OperationRequest,
    facts: Arc<ServedFacts>,
    prepared: Prepared,
    store: ArtifactStore,
    staged: Option<(String, std::path::PathBuf)>,
    job_bound: JobBound,
    events: tokio::sync::mpsc::UnboundedSender<StreamEvent>,
}

/// The byte bound on a job document (its base64 result), and where it
/// comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct JobBound {
    bytes: usize,
    /// Derived from the generated-artifact store's size limit; otherwise
    /// [`DEFAULT_MAX_JOB_BYTES`].
    from_store: bool,
}

impl JobBound {
    /// The bound for a store whose size limit is `store_max_bytes`, if any.
    fn of(store_max_bytes: Option<u64>) -> Self {
        match store_max_bytes.and_then(|bytes| usize::try_from(bytes / 3 * 4 + (1 << 20)).ok()) {
            Some(bytes) => Self {
                bytes,
                from_store: true,
            },
            None => Self {
                bytes: DEFAULT_MAX_JOB_BYTES,
                from_store: false,
            },
        }
    }

    /// Why a result past the bound is refused, naming the bound that applied.
    fn refusal(self) -> Failure {
        let source = if self.from_store {
            format!(
                "the bound the generated-artifact store's size limit sets; raise {} to accept \
                 larger output, or request a smaller one",
                crate::artifacts::retention::MAX_BYTES_SETTING
            )
        } else {
            "the most Pumas reads into memory for one result when the generated-artifact \
             store sets no size limit; request a smaller one"
                .to_string()
        };
        Failure::Report(
            Rejection::new(
                ErrorCode::RequestLimit,
                format!(
                    "the generated result exceeds {} encoded bytes, {source}",
                    self.bytes
                ),
            ),
            true,
        )
    }
}

fn runtime_failure(error: RuntimeError, admitted: bool) -> Failure {
    match error {
        RuntimeError::Transport => Failure::Report(ErrorCode::TransportLost.into(), admitted),
        RuntimeError::Refused(429, reason) => Failure::Report(
            Rejection::new(
                ErrorCode::CapabilityUnavailable,
                format!("busy: the stable-diffusion.cpp job queue is full; retry later ({reason})"),
            ),
            false,
        ),
        RuntimeError::Refused(400, reason) => Failure::Report(
            Rejection::invalid(format!(
                "stable-diffusion.cpp refused the request: {reason}"
            )),
            false,
        ),
        RuntimeError::Refused(status, reason) => Failure::Report(
            Rejection::new(
                ErrorCode::ProviderFailure,
                format!("stable-diffusion.cpp answered {status}: {reason}"),
            ),
            admitted,
        ),
        RuntimeError::Malformed(reason) => Failure::Report(
            Rejection::new(
                ErrorCode::InvalidProviderResult,
                format!(
                    "stable-diffusion.cpp returned an invalid result: {}",
                    crate::public_text::public_reason_within(&reason, 512)
                ),
            ),
            admitted,
        ),
        RuntimeError::TooLarge(max_bytes) => Failure::Report(
            Rejection::new(
                ErrorCode::InvalidProviderResult,
                format!("stable-diffusion.cpp's answer exceeds {max_bytes} bytes"),
            ),
            admitted,
        ),
    }
}

impl Generation {
    async fn run(self) {
        let request_id = self.request.request_id.clone();
        let closed = self.events.clone();
        let shutdown = self.state.shutdown_request.clone();
        let mut job = None;
        let outcome = tokio::select! {
            biased;
            () = shutdown.requested() => Err(Failure::Shutdown),
            () = closed.closed() => Err(Failure::CallerLeft),
            result = self.generate(&mut job) => result,
        };
        if outcome.is_err() {
            // The job keeps computing otherwise, holding the GPU and the
            // runtime's queue with no one to take its result; the runtime
            // stops it at its next checkpoint and publishes nothing. A job
            // that already ended ignores the request.
            if let Some(job) = &job {
                let _ = self
                    .state
                    .sd_cpp_runtimes
                    .cancel(&self.facts.endpoint, &self.facts.key, job)
                    .await;
            }
        }
        let published = match outcome {
            Ok(result) => self.publish(result).await,
            Err(failure) => Err(failure),
        };
        match published {
            Ok(result) => {
                if let Err(unsent) = self.events.send(StreamEvent::Completed {
                    request_id,
                    finish_reason: None,
                    result: Some(result),
                }) {
                    // A caller that left while the video was being published
                    // never learns its id, so the artifact is removed.
                    if let StreamEvent::Completed {
                        result: Some(OperationResult::Video { artifact, .. }),
                        ..
                    } = unsent.0
                    {
                        let _ = self.store.delete(&artifact.id).await;
                    }
                }
            }
            Err(failure) => {
                if let Some((artifact_id, _)) = &self.staged {
                    self.store.discard(artifact_id).await;
                }
                let error = match failure {
                    Failure::CallerLeft => return,
                    Failure::Shutdown => OperationError::new(ErrorCode::TransportLost.into(), true),
                    Failure::Report(rejection, admitted) => {
                        OperationError::new(rejection, admitted)
                    }
                };
                let _ = self.events.send(StreamEvent::Failed { request_id, error });
            }
        }
    }

    /// Submit the job and poll it to its terminal state, reporting progress.
    async fn generate(&self, job_id: &mut Option<String>) -> Result<serde_json::Value, Failure> {
        let runtimes = &self.state.sd_cpp_runtimes;
        let facts = &self.facts;
        let id = runtimes
            .submit(
                &facts.endpoint,
                &facts.key,
                self.prepared.mode,
                &job_body(&self.prepared),
            )
            .await
            .map_err(|error| runtime_failure(error, false))?;
        *job_id = Some(id.clone());
        let mut last = None;
        let mut poll = tokio::time::interval(POLL);
        loop {
            poll.tick().await;
            let job = runtimes
                .job(&facts.endpoint, &facts.key, &id, self.job_bound.bytes)
                .await
                .map_err(|error| match error {
                    RuntimeError::TooLarge(_) => self.job_bound.refusal(),
                    error => runtime_failure(error, true),
                })?;
            if let Some(progress) = &job.progress {
                let event = (
                    progress.stage.clone(),
                    progress.completed.unwrap_or(0),
                    progress.total.unwrap_or(0),
                );
                if last.as_ref() != Some(&event) {
                    let _ = self.events.send(StreamEvent::Progress {
                        request_id: self.request.request_id.clone(),
                        phase: event.0.clone(),
                        step: event.1,
                        total_steps: event.2,
                    });
                    last = Some(event);
                }
            }
            match job.status.as_str() {
                "queued" | "generating" => continue,
                "completed" => {
                    return job.result.ok_or_else(|| {
                        Failure::Report(
                            Rejection::new(
                                ErrorCode::InvalidProviderResult,
                                "stable-diffusion.cpp completed the job without a result",
                            ),
                            true,
                        )
                    })
                }
                "cancelled" => {
                    return Err(Failure::Report(
                        Rejection::new(
                            ErrorCode::ProviderFailure,
                            "the stable-diffusion.cpp job was cancelled in the runtime",
                        ),
                        true,
                    ))
                }
                _ => {
                    let reason = job
                        .error
                        .map(|error| {
                            crate::public_text::public_reason_within(
                                &format!("{}: {}", error.code, error.message),
                                512,
                            )
                        })
                        .unwrap_or_else(|| format!("job status {}", job.status));
                    return Err(Failure::Report(
                        Rejection::new(
                            ErrorCode::ProviderFailure,
                            format!("stable-diffusion.cpp failed the generation: {reason}"),
                        ),
                        true,
                    ));
                }
            }
        }
    }

    async fn publish(&self, result: serde_json::Value) -> Result<OperationResult, Failure> {
        let invalid = |reason: &str| {
            tracing::warn!(reason, "stable-diffusion.cpp output was refused");
            Failure::Report(
                Rejection::new(
                    ErrorCode::InvalidProviderResult,
                    format!("stable-diffusion.cpp returned an invalid result: {reason}"),
                ),
                true,
            )
        };
        match self.prepared.mode {
            Mode::Image => {
                let encoded = result["images"][0]["b64_json"]
                    .as_str()
                    .ok_or_else(|| invalid("no image"))?
                    .to_owned();
                let png = tokio::task::spawn_blocking(move || STANDARD.decode(encoded))
                    .await
                    .map_err(|_| invalid("the image could not be decoded"))?
                    .map_err(|_| invalid("the image is not base64"))?;
                if !png.starts_with(PNG_SIGNATURE) {
                    return Err(invalid("the image is not a PNG"));
                }
                Ok(OperationResult::Image {
                    png_base64: STANDARD.encode(&png),
                    seed: self.prepared.seed,
                })
            }
            Mode::Video => {
                let (artifact_id, staging) = self
                    .staged
                    .clone()
                    .ok_or_else(|| invalid("no staging directory"))?;
                if result["mime_type"].as_str() != Some(VIDEO_MEDIA_TYPE) {
                    return Err(invalid("the video is not WebM"));
                }
                let frames = result["frame_count"]
                    .as_u64()
                    .and_then(|frames| u32::try_from(frames).ok())
                    .filter(|frames| *frames > 0)
                    .ok_or_else(|| invalid("no frame count"))?;
                let fps = result["fps"]
                    .as_u64()
                    .and_then(|fps| u32::try_from(fps).ok())
                    .filter(|fps| *fps > 0)
                    .ok_or_else(|| invalid("no frame rate"))?;
                let encoded = result["b64_json"]
                    .as_str()
                    .ok_or_else(|| invalid("no video"))?
                    .to_owned();
                let target = staging.join(VIDEO_FILE);
                let written = tokio::task::spawn_blocking(move || -> Result<u64, String> {
                    let bytes = STANDARD
                        .decode(encoded)
                        .map_err(|_| "the video is not base64".to_string())?;
                    std::fs::write(&target, &bytes).map_err(|error| error.to_string())?;
                    Ok(bytes.len() as u64)
                })
                .await
                .map_err(|_| invalid("the video could not be decoded"))?
                .map_err(|reason| invalid(&reason))?;
                let record = self
                    .store
                    .publish(
                        &artifact_id,
                        VIDEO_FILE,
                        VIDEO_MEDIA_TYPE,
                        serde_json::json!({
                            "capability": "video_generation",
                            "model": self.request.model,
                            "runtime": "stable-diffusion.cpp",
                            "recipe": self.facts.recipe.id,
                            "width": self.prepared.width,
                            "height": self.prepared.height,
                            "frames": frames,
                            "fps": fps,
                            "seed": self.prepared.seed,
                            "audio": self.facts.audio,
                            "bytes": written,
                        }),
                    )
                    .await
                    .map_err(|error| match error {
                        PublishError::Invalid(reason) => invalid(&reason),
                        PublishError::Io(reason) => Failure::Report(
                            Rejection::new(
                                ErrorCode::ProviderFailure,
                                format!("the generated video could not be stored: {reason}"),
                            ),
                            true,
                        ),
                    })?;
                Ok(OperationResult::Video {
                    artifact: ArtifactRef {
                        id: record.id,
                        media_type: record.media_type,
                        bytes: record.bytes,
                        sha256: record.sha256,
                    },
                    width: self.prepared.width,
                    height: self.prepared.height,
                    frames,
                    fps,
                    seed: self.prepared.seed,
                })
            }
        }
    }
}

#[cfg(test)]
#[path = "sd_cpp_tests.rs"]
mod tests;
