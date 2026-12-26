//! Artifact generation (ADR 0010): video through the Torch sidecar's generic
//! diffusers adapter, published into the generated-artifact store.
//!
//! The request is checked against what the loaded pipeline declares before
//! admission. The sidecar writes into a staging directory Pumas names; Pumas
//! publishes the file only after checking it. A disconnect or shutdown closes
//! the sidecar connection, which cancels generation at its next step; the
//! staging directory is then discarded and the outcome is unknown.
use super::{error, parts, reject, stream, types::*};
use crate::artifacts::{ArtifactRecord, ArtifactStore, PublishError};
use crate::handlers::artifacts::store;
use crate::handlers::engine_exit::EngineWatch;
use crate::handlers::openai_gateway::{self, TorchWork};
use crate::{http_transport::RequestDisconnect, server::AppState};
use axum::{
    body::{Body, Bytes},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use pumas_app_manager::torch_client::{
    TorchClient, TorchOperationError, VideoGenerationFacts, VideoGenerationRequest,
    VideoGenerationResult,
};
use pumas_library::models::{saved_f64, saved_u32, InferenceParamSchema, ServedModelStatus};
use std::{convert::Infallible, sync::Arc};

/// The prompt bound the generation adapters enforce, in characters.
const MAX_PROMPT_CHARACTERS: usize = 4000;

/// A checked video request ready for the sidecar, without its staging path.
struct Prepared {
    prompt: String,
    image: Option<serde_json::Value>,
    width: u32,
    height: u32,
    frames: u32,
    fps: u32,
    seed: Option<u32>,
    steps: Option<u32>,
    guidance: Option<f64>,
}

/// Check a resolved request against the loaded pipeline's declarations.
///
/// Options the request omits take the model's saved settings, then the
/// pipeline's declared defaults; a stated option always wins.
fn prepare(
    request: &OperationRequest,
    facts: &VideoGenerationFacts,
    saved: &[InferenceParamSchema],
) -> Result<(Prepared, Option<(ImageEncoding, String)>), Rejection> {
    let OperationOptions::VideoGeneration {
        width,
        height,
        frames,
        fps,
        seed,
        steps,
        guidance,
        ref sampling_method,
        ref scheduler,
    } = request.options
    else {
        return Err(Rejection::invalid("video_generation options are required"));
    };
    if sampling_method.is_some() || scheduler.is_some() {
        return Err(Rejection::invalid(
            "this video pipeline offers no sampling_method or scheduler choice; omit them",
        ));
    }
    let (prompt, image) = match &request.input {
        OperationInput::Text { text } => (text.clone(), None),
        OperationInput::Prompt { parts } => {
            let mut texts = Vec::new();
            let mut image = None;
            for part in parts {
                match part {
                    ContentPart::Text { text } => texts.push(text.as_str()),
                    ContentPart::Image {
                        encoding,
                        data_base64,
                        role: None,
                    } => image = Some((*encoding, data_base64.clone())),
                    _ => {
                        return Err(Rejection::new(
                            ErrorCode::UnsupportedModality,
                            "video_generation takes text and at most one image part",
                        ))
                    }
                }
            }
            (texts.join("\n"), image)
        }
        _ => {
            return Err(Rejection::invalid(
                "video_generation takes text or a prompt",
            ))
        }
    };
    if prompt.trim().is_empty() || prompt.chars().count() > MAX_PROMPT_CHARACTERS {
        return Err(Rejection::invalid(format!(
            "the prompt must be 1-{MAX_PROMPT_CHARACTERS} characters"
        )));
    }
    if image.is_some() && !facts.accepts_image {
        return Err(Rejection::new(
            ErrorCode::UnsupportedModality,
            "this video pipeline takes no conditioning image; send text only",
        ));
    }
    let step = facts.dimension_multiple.max(1);
    if width % step != 0 || height % step != 0 {
        return Err(Rejection::invalid(format!(
            "width and height must be multiples of {step} for this model; got {width}x{height}"
        )));
    }
    let frame_step = facts.frame_multiple.max(1);
    if (frames - 1) % frame_step != 0 {
        return Err(Rejection::invalid(format!(
            "frames must be 1 more than a multiple of {frame_step} for this model; got {frames}"
        )));
    }
    let fps = fps
        .or_else(|| saved_u32(saved, "fps"))
        .or(facts.default_fps)
        .ok_or_else(|| {
            Rejection::invalid("this model declares no frame rate; supply options.fps")
        })?;
    // A saved option the pipeline does not take is refused here, naming the
    // saved setting: the request never stated it.
    let declared = match (&image, &facts.image_sampling_options) {
        (Some(_), Some(options)) => Some(options),
        _ => facts.sampling_options.as_ref(),
    };
    let takes = |option: &str| declared.is_none_or(|options| options.iter().any(|o| o == option));
    let seed = seed.or_else(|| saved_u32(saved, "seed"));
    let steps = match steps {
        Some(steps) => Some(steps),
        None => saved_option(
            saved_u32(saved, "num_inference_steps"),
            takes("steps"),
            "num_inference_steps",
            "Inference Steps",
        )?,
    };
    let guidance = match guidance {
        Some(guidance) => Some(guidance),
        None => saved_option(
            saved_f64(saved, "guidance_scale"),
            takes("guidance"),
            "guidance_scale",
            "Guidance Scale",
        )?,
    };
    Ok((
        Prepared {
            prompt,
            image: None,
            width,
            height,
            frames,
            fps,
            seed,
            steps,
            guidance,
        },
        image,
    ))
}

/// A saved sampling value, refused with the saved setting's name when the
/// pipeline takes no such parameter.
fn saved_option<T>(
    value: Option<T>,
    taken: bool,
    parameter: &str,
    label: &str,
) -> Result<Option<T>, Rejection> {
    match value {
        Some(_) if !taken => Err(Rejection::invalid(format!(
            "this model's pipeline takes no {parameter}; clear the model's saved {label}"
        ))),
        value => Ok(value),
    }
}

/// The public outcome of a sidecar failure, and whether it was admitted.
fn failure(error: TorchOperationError) -> (StatusCode, Rejection, bool) {
    use TorchOperationError as E;
    match error {
        E::InvalidRequest(reason) => (StatusCode::BAD_REQUEST, Rejection::invalid(reason), false),
        E::Unavailable(reason) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Rejection::new(ErrorCode::CapabilityUnavailable, reason),
            false,
        ),
        E::RuntimeBusy => (
            StatusCode::SERVICE_UNAVAILABLE,
            Rejection::new(
                ErrorCode::CapabilityUnavailable,
                "the Torch runtime is busy with another operation on this device; retry",
            ),
            false,
        ),
        E::ModelUnavailable | E::UnsupportedModel => (
            StatusCode::SERVICE_UNAVAILABLE,
            Rejection::new(
                ErrorCode::CapabilityUnavailable,
                "the video model is not loaded in its Torch runtime",
            ),
            false,
        ),
        E::Unreached | E::Transport | E::Cancelled => (
            StatusCode::BAD_GATEWAY,
            ErrorCode::TransportLost.into(),
            true,
        ),
        E::InvalidBackendResult => (
            StatusCode::BAD_GATEWAY,
            ErrorCode::InvalidProviderResult.into(),
            true,
        ),
        E::ModelFailure(reason) => (
            StatusCode::BAD_GATEWAY,
            Rejection::new(ErrorCode::ProviderFailure, reason),
            true,
        ),
        failure @ (E::OutOfMemory | E::BackendFailure) => (
            StatusCode::BAD_GATEWAY,
            Rejection::new(
                ErrorCode::ProviderFailure,
                format!(
                    "the Torch runtime failed to generate the video ({}); inspect its runtime log",
                    failure.code()
                ),
            ),
            true,
        ),
    }
}

/// Check the sidecar's result against the request and publish its file.
async fn publish(
    store: &ArtifactStore,
    artifact_id: &str,
    request: &OperationRequest,
    prepared: &Prepared,
    result: VideoGenerationResult,
) -> Result<OperationResult, Rejection> {
    if (result.width, result.height, result.frames, result.fps)
        != (
            prepared.width,
            prepared.height,
            prepared.frames,
            prepared.fps,
        )
        || prepared.seed.is_some_and(|seed| seed != result.seed)
    {
        return Err(ErrorCode::InvalidProviderResult.into());
    }
    let facts = serde_json::json!({
        "capability": "video_generation",
        "model": request.model,
        "width": result.width,
        "height": result.height,
        "frames": result.frames,
        "fps": result.fps,
        "seed": result.seed,
        "duration_seconds": result.duration_seconds,
        "memory_policy": result.memory_policy,
    });
    let record: ArtifactRecord = store
        .publish(artifact_id, &result.file, &result.media_type, facts)
        .await
        .map_err(|error| match error {
            PublishError::Invalid(reason) => {
                tracing::warn!(reason, "Torch video output was refused");
                Rejection::from(ErrorCode::InvalidProviderResult)
            }
            PublishError::Io(reason) => Rejection::new(
                ErrorCode::ProviderFailure,
                format!("the generated video could not be stored: {reason}"),
            ),
        })?;
    Ok(OperationResult::Video {
        artifact: ArtifactRef {
            id: record.id,
            media_type: record.media_type,
            bytes: record.bytes,
            sha256: record.sha256,
        },
        width: result.width,
        height: result.height,
        frames: result.frames,
        fps: result.fps,
        seed: result.seed,
    })
}

pub(super) async fn dispatch_video(
    state: Arc<AppState>,
    caller: &crate::access::Caller,
    disconnect: Option<Extension<RequestDisconnect>>,
    request: OperationRequest,
    served: &ServedModelStatus,
) -> Response {
    let id = Some(request.request_id.clone());
    let unavailable = |message: &str| {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            id.clone(),
            Rejection::new(ErrorCode::CapabilityUnavailable, message),
            false,
        )
    };
    let Some(endpoint) = served.endpoint_url.as_ref() else {
        return unavailable("the served video model has no Torch endpoint");
    };
    // Recheck process identity, capability and the ready slot right before
    // admission; the same URL may belong to a replacement process. While the
    // sidecar is busy, the slot is this session's last answer.
    let (client, slot): (TorchClient, _) =
        match openai_gateway::live_torch_slot(&state, served, endpoint, TorchWork::Video).await {
            Ok(found) => found,
            Err(error) => {
                return unavailable(
                    error
                        .retry_reason()
                        .unwrap_or("the video model is not loaded in its Torch runtime"),
                )
            }
        };
    let Some(facts) = slot.generation else {
        return unavailable("the video model's slot declares no generation facts");
    };
    let saved = match state
        .api
        .get_applied_inference_settings(&served.model_id)
        .await
    {
        Ok(saved) => saved,
        // Video generation served requests before it took saved settings;
        // an unreadable record leaves the request unchanged.
        Err(error) => {
            tracing::warn!("Sending no saved settings for {}: {error}", served.model_id);
            Vec::new()
        }
    };
    let (mut prepared, image) = match prepare(&request, &facts, &saved) {
        Ok(prepared) => prepared,
        Err(rejection) => return reject(id, rejection),
    };
    if let Some((encoding, data)) = image {
        // Decode once with the shared image primitive, off the async runtime.
        let checked = {
            let data = data.clone();
            tokio::task::spawn_blocking(move || parts::checked_image(encoding, &data)).await
        };
        match checked {
            Ok(Ok(())) => {}
            Ok(Err(rejection)) => return reject(id, rejection),
            Err(_) => return reject(id, Rejection::invalid("image decoding failed")),
        }
        prepared.image = Some(serde_json::json!({"encoding": encoding, "data_base64": data}));
    }
    let store = store(&state).made_by(caller);
    let (artifact_id, staging) = match store.stage().await {
        Ok(staged) => staged,
        Err(error) => {
            return unavailable(&format!(
                "the generated-artifact store cannot stage output: {}",
                error.kind()
            ))
        }
    };
    let wire = VideoGenerationRequest {
        model_id: served.model_id.clone(),
        prompt: prepared.prompt.clone(),
        image: prepared.image.clone(),
        width: prepared.width,
        height: prepared.height,
        frames: prepared.frames,
        fps: Some(prepared.fps),
        seed: prepared.seed,
        steps: prepared.steps,
        guidance: prepared.guidance,
        output_dir: staging.to_string_lossy().into_owned(),
    };
    if request.stream {
        return streamed(
            state,
            request,
            served,
            client,
            store,
            artifact_id,
            prepared,
            wire,
        );
    }
    let watch = disconnect.as_ref().map(|Extension(signal)| signal.clone());
    let outcome = tokio::select! {
        biased;
        () = state.shutdown_request.clone().requested() => Err(TorchOperationError::Transport),
        () = async { match disconnect { Some(Extension(signal)) => signal.disconnected().await, None => std::future::pending().await } } => Err(TorchOperationError::Transport),
        result = client.generate_video(&wire, |_| {}) => result,
    };
    let result = match outcome {
        Ok(result) => publish(&store, &artifact_id, &request, &prepared, result).await,
        Err(failed) => {
            store.discard(&artifact_id).await;
            let (status, rejection, admitted) = failure(failed);
            return error(status, id, rejection, admitted);
        }
    };
    // A caller that left while the clip was being published never learns its
    // id, so the artifact is removed instead of kept unreferenced.
    if let (Ok(OperationResult::Video { artifact, .. }), Some(signal)) = (&result, watch) {
        use futures::FutureExt as _;
        if signal.disconnected().now_or_never().is_some() {
            let _ = store.delete(&artifact.id).await;
            return error(StatusCode::BAD_GATEWAY, id, ErrorCode::TransportLost, true);
        }
    }
    match result {
        Ok(result) => Json(OperationResponse {
            contract_version: CONTRACT_VERSION,
            request_id: request.request_id,
            result,
        })
        .into_response(),
        Err(rejection) => {
            store.discard(&artifact_id).await;
            error(StatusCode::BAD_GATEWAY, id, rejection, true)
        }
    }
}

/// Stream `started`, `progress` and a terminal `completed` or `failed`.
///
/// One task owns the generation. It ends when the sidecar finishes, when the
/// caller drops the response (its receiver closes, which drops the sidecar
/// connection and so cancels generation), or at server shutdown. It discards
/// the staging directory on every path but a published result.
#[allow(clippy::too_many_arguments)]
fn streamed(
    state: Arc<AppState>,
    request: OperationRequest,
    served: &ServedModelStatus,
    client: TorchClient,
    store: ArtifactStore,
    artifact_id: String,
    prepared: Prepared,
    wire: VideoGenerationRequest,
) -> Response {
    let (events, received) = tokio::sync::mpsc::unbounded_channel::<StreamEvent>();
    let started = StreamEvent::Started {
        contract_version: CONTRACT_VERSION,
        request_id: request.request_id.clone(),
        capability: request.capability,
        model: request.model.clone(),
        profile: served.profile_id.as_str().to_owned(),
    };
    let _ = events.send(started);
    let engine = EngineWatch::new(&state, served);
    tokio::spawn(async move {
        let request_id = request.request_id.clone();
        let progress = events.clone();
        let progress_id = request_id.clone();
        let closed = events.clone();
        let outcome = tokio::select! {
            biased;
            () = state.shutdown_request.clone().requested() => Err(TorchOperationError::Transport),
            () = closed.closed() => Err(TorchOperationError::Cancelled),
            result = client.generate_video(&wire, |update| {
                let _ = progress.send(StreamEvent::Progress {
                    request_id: progress_id.clone(),
                    phase: update.phase,
                    step: update.step,
                    total_steps: update.total_steps,
                });
            }) => result,
        };
        let terminal = match outcome {
            Ok(result) => match publish(&store, &artifact_id, &request, &prepared, result).await {
                Ok(result) => StreamEvent::Completed {
                    request_id,
                    finish_reason: None,
                    result: Some(result),
                },
                Err(rejection) => {
                    store.discard(&artifact_id).await;
                    StreamEvent::Failed {
                        request_id,
                        error: OperationError::new(rejection, true),
                    }
                }
            },
            Err(failed) => {
                store.discard(&artifact_id).await;
                let (_, rejection, admitted) = failure(failed);
                StreamEvent::Failed {
                    request_id,
                    error: OperationError::new(engine.explain(rejection).await, admitted),
                }
            }
        };
        // A caller that left while the clip was being published never learns
        // its id, so the artifact is removed instead of kept unreferenced.
        if let Err(unsent) = events.send(terminal) {
            if let StreamEvent::Completed {
                result: Some(OperationResult::Video { artifact, .. }),
                ..
            } = unsent.0
            {
                let _ = store.delete(&artifact.id).await;
            }
        }
    });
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

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(accepts_image: bool, default_fps: Option<u32>) -> VideoGenerationFacts {
        VideoGenerationFacts {
            dimension_multiple: 32,
            frame_multiple: 4,
            accepts_image,
            default_fps,
            default_frames: Some(121),
            default_width: Some(1280),
            default_height: Some(704),
            memory_policy: "model_cpu_offload".into(),
            sampling_options: None,
            image_sampling_options: None,
        }
    }

    fn request(input: OperationInput, frames: u32, fps: Option<u32>) -> OperationRequest {
        OperationRequest {
            contract_version: 1,
            request_id: "v".into(),
            model: "wan".into(),
            profile: None,
            capability: Capability::VideoGeneration,
            input,
            output: OutputFormat::VideoArtifact,
            options: OperationOptions::VideoGeneration {
                width: 832,
                height: 480,
                frames,
                fps,
                seed: Some(1),
                steps: Some(8),
                guidance: Some(3.5),
                sampling_method: None,
                scheduler: None,
            },
            stream: false,
        }
    }

    #[test]
    fn requests_follow_the_pipeline_declarations() {
        let text = OperationInput::Text {
            text: "a kingfisher".into(),
        };
        let (prepared, image) = prepare(
            &request(text.clone(), 49, None),
            &facts(false, Some(24)),
            &[],
        )
        .unwrap();
        assert_eq!(
            (prepared.frames, prepared.fps, image.is_none()),
            (49, 24, true)
        );
        // Sampling options pass through to the sidecar, which checks them
        // against the pipeline's call.
        assert_eq!((prepared.steps, prepared.guidance), (Some(8), Some(3.5)));
        // Frames must be 1 + k * 4; the model declares no rate here.
        let reason = |result: Result<_, Rejection>| result.map(|_| ()).unwrap_err().message;
        assert!(reason(prepare(
            &request(text.clone(), 48, Some(16)),
            &facts(false, None),
            &[]
        ))
        .contains("1 more than a multiple of 4"));
        assert!(
            reason(prepare(&request(text, 49, None), &facts(false, None), &[]))
                .contains("declares no frame rate")
        );
        let with_image = OperationInput::Prompt {
            parts: vec![
                ContentPart::Text { text: "fly".into() },
                ContentPart::Image {
                    encoding: ImageEncoding::Png,
                    data_base64: "AA==".into(),
                    role: None,
                },
            ],
        };
        let refused = prepare(
            &request(with_image.clone(), 49, Some(16)),
            &facts(false, None),
            &[],
        )
        .map(|_| ())
        .unwrap_err();
        assert_eq!(refused.code, ErrorCode::UnsupportedModality);
        let (_, image) =
            prepare(&request(with_image, 49, Some(16)), &facts(true, None), &[]).unwrap();
        assert!(image.is_some());
    }

    #[test]
    fn saved_settings_fill_omitted_options_and_stated_options_win() {
        let saved: Vec<InferenceParamSchema> = pumas_library::models::InferenceSurface::TorchVideo
            .settings()
            .into_iter()
            .map(|mut setting| {
                setting.default = match setting.key.as_str() {
                    "num_inference_steps" => serde_json::json!(30),
                    "guidance_scale" => serde_json::json!(5.0),
                    "seed" => serde_json::json!(9),
                    "fps" => serde_json::json!(12),
                    _ => serde_json::Value::Null,
                };
                setting
            })
            .collect();
        let text = OperationInput::Text {
            text: "a kingfisher".into(),
        };
        // The fixture request states seed 1, 8 steps and guidance 3.5.
        let (stated, _) = prepare(
            &request(text.clone(), 49, Some(16)),
            &facts(false, Some(24)),
            &saved,
        )
        .unwrap();
        assert_eq!(
            (stated.seed, stated.steps, stated.guidance, stated.fps),
            (Some(1), Some(8), Some(3.5), 16)
        );
        let mut omitted = request(text, 49, None);
        omitted.options = OperationOptions::VideoGeneration {
            width: 832,
            height: 480,
            frames: 49,
            fps: None,
            seed: None,
            steps: None,
            guidance: None,
            sampling_method: None,
            scheduler: None,
        };
        let (filled, _) = prepare(&omitted, &facts(false, Some(24)), &saved).unwrap();
        assert_eq!(
            (filled.seed, filled.steps, filled.guidance, filled.fps),
            (Some(9), Some(30), Some(5.0), 12)
        );
        // Saved blanks leave the pipeline's own defaults.
        let (blank, _) = prepare(&omitted, &facts(false, Some(24)), &[]).unwrap();
        assert_eq!(
            (blank.seed, blank.steps, blank.guidance, blank.fps),
            (None, None, None, 24)
        );
        // A saved guidance the pipeline does not take is refused, naming
        // the saved setting; a pipeline that takes it receives it.
        let steps_only = VideoGenerationFacts {
            sampling_options: Some(vec!["steps".into()]),
            ..facts(false, Some(24))
        };
        let Err(refused) = prepare(&omitted, &steps_only, &saved) else {
            panic!("a saved guidance the pipeline does not take is refused");
        };
        assert!(
            format!("{refused:?}").contains("saved Guidance Scale"),
            "{refused:?}"
        );
        let both = VideoGenerationFacts {
            sampling_options: Some(vec!["guidance".into(), "steps".into()]),
            ..facts(false, Some(24))
        };
        assert_eq!(
            prepare(&omitted, &both, &saved).unwrap().0.guidance,
            Some(5.0)
        );
    }

    #[test]
    fn failures_keep_their_admission_and_reason() {
        let (status, rejection, admitted) = failure(TorchOperationError::Unavailable(
            "ffmpeg is not on PATH".into(),
        ));
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(rejection.message.contains("ffmpeg") && !admitted);
        let (_, rejection, admitted) = failure(TorchOperationError::Transport);
        assert_eq!(rejection.code, ErrorCode::TransportLost);
        assert!(admitted);
    }
}
