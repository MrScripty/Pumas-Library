//! Speech operations on the runtimes that serve them: transcription
//! (`audio_transcription`) and speech output (`speech_generation`).
//!
//! - llama.cpp: a session whose model takes audio transcribes through its
//!   own `/v1/audio/transcriptions` route (llama.cpp owns the prompt), and a
//!   session that lists voices speaks through `/tts`, which answers WAV.
//! - Torch: the sidecar's private speech routes, for a slot loaded to
//!   transcribe or to speak (ADR 0007: the model's declarations decide).
//!
//! Admission follows the generation lane: one generation permit, the exact
//! session's stop signal, the caller's disconnect and server shutdown. The
//! session is checked again right before the request is sent. Nothing is
//! replayed; once sent, a failure's outcome is unknown.
use super::super::gateway_stream::{self, GenerationTransport};
use super::super::openai_gateway::{self, AccessTo, OpenAiServedModelLookup, TorchWork};
use super::types::*;
use super::{audio, error, parts};
use crate::{http_transport::RequestDisconnect, server::AppState};
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Extension, Json,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use pumas_library::models::{RuntimeProviderId, ServedModelStatus};
use serde_json::Value;
use std::sync::Arc;

/// Run a resolved speech operation. `voices` are the voices the selected
/// capability descriptor lists.
pub(super) async fn dispatch(
    state: Arc<AppState>,
    access: AccessTo<'_>,
    disconnect: Option<Extension<RequestDisconnect>>,
    request: &OperationRequest,
    served: &ServedModelStatus,
    body: Value,
    voices: &[String],
) -> Response {
    let id = Some(request.request_id.clone());
    let unavailable = |message: String| {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            id.clone(),
            Rejection::new(ErrorCode::CapabilityUnavailable, message),
            false,
        )
    };
    let invalid = |message: String| {
        error(
            StatusCode::BAD_REQUEST,
            id.clone(),
            Rejection::invalid(message),
            false,
        )
    };
    if let OperationOptions::Speech { voice: Some(voice) } = &request.options {
        if !voices.contains(voice) {
            return invalid(if voices.is_empty() {
                "this model offers no named voices; omit options.voice".into()
            } else {
                format!(
                    "options.voice \"{voice}\" is not offered; the model's voices are: {}",
                    voices.join(", ")
                )
            });
        }
    }
    match (request.capability, served.provider) {
        (Capability::AudioTranscription, RuntimeProviderId::Torch) => {
            torch_transcription(state, disconnect, request, served, body).await
        }
        (Capability::SpeechGeneration, RuntimeProviderId::Torch) => {
            torch_speech(state, disconnect, request, served, body).await
        }
        (Capability::AudioTranscription, RuntimeProviderId::LlamaCpp) => {
            if matches!(
                request.options,
                OperationOptions::Audio {
                    max_output_tokens: Some(_),
                    ..
                }
            ) {
                return invalid(
                    "llama.cpp transcription takes no options.max_output_tokens; omit it".into(),
                );
            }
            llama_cpp(
                state,
                access,
                disconnect,
                request,
                served,
                LlamaSpeech::Transcribe,
            )
            .await
        }
        (Capability::SpeechGeneration, RuntimeProviderId::LlamaCpp) => {
            llama_cpp(
                state,
                access,
                disconnect,
                request,
                served,
                LlamaSpeech::Speak(body),
            )
            .await
        }
        (capability, provider) => unavailable(format!(
            "{} has no adapter for provider {provider:?}",
            serde_json::to_value(capability)
                .ok()
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_default()
        )),
    }
}

/// The admitted outcome of a provider call, before projection.
enum Failure {
    /// Refused before any provider effect.
    NotAdmitted(StatusCode, Rejection),
    /// The provider may have run the operation.
    Admitted(Rejection),
}

impl Failure {
    fn response(self, id: Option<String>) -> Response {
        match self {
            Self::NotAdmitted(status, rejection) => error(status, id, rejection, false),
            Self::Admitted(rejection) => error(StatusCode::BAD_GATEWAY, id, rejection, true),
        }
    }
}

fn success(request: &OperationRequest, result: OperationResult) -> Response {
    let response = OperationResponse {
        contract_version: CONTRACT_VERSION,
        request_id: request.request_id.clone(),
        result,
    };
    let bytes = serde_json::to_vec(&response).expect("closed result is serializable");
    if bytes.len() > MAX_BYTES {
        return error(
            StatusCode::BAD_GATEWAY,
            Some(request.request_id.clone()),
            Rejection::new(
                ErrorCode::ResponseLimit,
                format!(
                    "the result is {} bytes; the response bound is {MAX_BYTES} bytes",
                    bytes.len()
                ),
            ),
            true,
        );
    }
    (
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        bytes,
    )
        .into_response()
}

enum LlamaSpeech {
    Transcribe,
    /// The validated `{"input", "voice"}` body.
    Speak(Value),
}

/// One form field: name, value, and for a file its filename and type.
type FormPart<'a> = (&'a str, &'a [u8], Option<(&'a str, &'a str)>);

/// A multipart/form-data body for llama.cpp's transcription route. The
/// boundary is chosen so it occurs in no field.
fn multipart(fields: &[FormPart<'_>]) -> (String, Vec<u8>) {
    let mut attempt = 0u32;
    let boundary = loop {
        let boundary = format!("pumas-audio-boundary-{attempt:08x}");
        if !fields.iter().any(|(_, value, _)| {
            value
                .windows(boundary.len())
                .any(|window| window == boundary.as_bytes())
        }) {
            break boundary;
        }
        attempt += 1;
    };
    let mut body = Vec::new();
    for (name, value, file) in fields {
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        match file {
            Some((filename, content_type)) => body.extend_from_slice(
                format!(
                    "Content-Disposition: form-data; name=\"{name}\"; filename=\"{filename}\"\r\nContent-Type: {content_type}\r\n\r\n"
                )
                .as_bytes(),
            ),
            None => body.extend_from_slice(
                format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
            ),
        }
        body.extend_from_slice(value);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

/// The typed audio clip of a transcription request.
fn input_clip(request: &OperationRequest) -> Option<AudioClip> {
    match &request.input {
        OperationInput::Audio {
            encoding,
            sample_rate_hz,
            channels,
            sample_count,
            data_base64,
        } => Some(AudioClip {
            encoding: *encoding,
            sample_rate_hz: *sample_rate_hz,
            channels: *channels,
            sample_count: *sample_count,
            data_base64: data_base64.clone(),
        }),
        _ => None,
    }
}

fn output_encoding(request: &OperationRequest) -> audio::SampleFormat {
    match request.output {
        OutputFormat::PcmF32le => audio::SampleFormat::F32le,
        _ => audio::SampleFormat::S16le,
    }
}

async fn llama_cpp(
    state: Arc<AppState>,
    access: AccessTo<'_>,
    disconnect: Option<Extension<RequestDisconnect>>,
    request: &OperationRequest,
    served: &ServedModelStatus,
    work: LlamaSpeech,
) -> Response {
    let id = Some(request.request_id.clone());
    match llama_cpp_result(&state, access, disconnect, request, served, work).await {
        Ok(result) => success(request, result),
        Err(failure) => failure.response(id),
    }
}

async fn llama_cpp_result(
    state: &AppState,
    access: AccessTo<'_>,
    disconnect: Option<Extension<RequestDisconnect>>,
    request: &OperationRequest,
    served: &ServedModelStatus,
    work: LlamaSpeech,
) -> Result<OperationResult, Failure> {
    let unavailable = |message: &str| {
        Failure::NotAdmitted(
            StatusCode::SERVICE_UNAVAILABLE,
            Rejection::new(ErrorCode::CapabilityUnavailable, message),
        )
    };
    let Some(endpoint) = served.endpoint_url.as_ref() else {
        return Err(unavailable("the served model has no llama.cpp endpoint"));
    };
    let base = endpoint.as_str().trim_end_matches('/').to_owned();
    let model = openai_gateway::provider_request_model_id(served, &state.provider_registry);
    // Build the provider request before admission; bad input never takes a permit.
    let (path, content_type, payload) = match &work {
        LlamaSpeech::Transcribe => {
            let clip = input_clip(request).ok_or_else(|| {
                Failure::NotAdmitted(
                    StatusCode::BAD_REQUEST,
                    Rejection::invalid("audio_transcription takes input kind \"audio\""),
                )
            })?;
            let wav = parts::wav_file(&clip).map_err(|rejection| {
                Failure::NotAdmitted(super::status_for(rejection.code), rejection)
            })?;
            let language = match &request.options {
                OperationOptions::Audio {
                    language: Some(language),
                    ..
                } => serde_json::to_value(language)
                    .ok()
                    .and_then(|value| value.as_str().map(str::to_owned)),
                _ => None,
            };
            let mut fields: Vec<FormPart<'_>> = vec![
                ("model", model.as_bytes(), None),
                ("response_format", b"json", None),
                ("file", &wav, Some(("audio.wav", "audio/wav"))),
            ];
            if let Some(language) = language.as_deref() {
                fields.push(("language", language.as_bytes(), None));
            }
            let (content_type, body) = multipart(&fields);
            ("/v1/audio/transcriptions", content_type, body)
        }
        LlamaSpeech::Speak(body) => {
            let mut body = body.clone();
            body["model"] = Value::String(model.clone());
            if body["voice"].is_null() {
                body.as_object_mut().map(|object| object.remove("voice"));
            }
            (
                "/tts",
                "application/json".to_owned(),
                serde_json::to_vec(&body).expect("speech body is serializable"),
            )
        }
    };
    let permit =
        gateway_stream::try_admit(gateway_stream::Runs::Here, state.request_scheduler.is_on())
            .map_err(|()| {
                unavailable(
                    "generation capacity is occupied; retry when a running generation completes",
                )
            })?;
    let session_stop = openai_gateway::generation_session_stop(state, served)
        .await
        .map_err(|()| {
            unavailable("the serving session for this model is stopping or no longer current")
        })?;
    let mut transport = GenerationTransport {
        disconnect: disconnect.map(|Extension(signal)| signal),
        shutdown: state.shutdown_request.clone(),
        session_stop,
        engine: None,
        _permit: permit,
    };
    let lost = || Failure::Admitted(ErrorCode::TransportLost.into());
    // The session is checked again after the readiness probe, which can
    // await a slow response.
    let ready = async {
        let live = match work {
            LlamaSpeech::Transcribe => {
                super::vision::media_ready(state, served, &[Modality::Audio]).await
            }
            LlamaSpeech::Speak(_) => super::vision::speech_ready(state, served).await,
        };
        live && matches!(
            openai_gateway::find_selected_served_model(state, access, &request.model, request.profile.as_deref()).await,
            Ok(OpenAiServedModelLookup::Found(fresh))
                if openai_gateway::same_selection(&fresh, served) && fresh.loaded_at == served.loaded_at
        )
    };
    let ready = tokio::select! {
        biased;
        () = transport.cancelled() => return Err(Failure::NotAdmitted(StatusCode::BAD_GATEWAY, ErrorCode::TransportLost.into())),
        ready = ready => ready,
    };
    if !ready {
        return Err(unavailable(match work {
            LlamaSpeech::Transcribe => "audio input for the selected model is not ready: it needs an enabled llama.cpp profile with the model's projector loaded",
            LlamaSpeech::Speak(_) => "speech output for the selected model is not ready: it needs an enabled llama.cpp profile whose loaded session lists voices",
        }));
    }
    let url = format!("{base}{path}");
    let send = openai_gateway::generation_http_client()
        .for_url(&url)
        .post(&url)
        .header(reqwest::header::CONTENT_TYPE, content_type)
        .body(payload)
        .send();
    let response = tokio::select! {
        biased;
        () = transport.cancelled() => return Err(lost()),
        response = send => response.map_err(|_| lost())?,
    };
    let status = response.status();
    let mut bytes = Vec::new();
    let mut stream = response.bytes_stream();
    loop {
        let chunk = tokio::select! {
            biased;
            () = transport.cancelled() => return Err(lost()),
            chunk = futures::StreamExt::next(&mut stream) => chunk,
        };
        match chunk {
            None => break,
            Some(Ok(chunk)) if bytes.len() + chunk.len() <= MAX_BYTES => {
                bytes.extend_from_slice(&chunk)
            }
            Some(Ok(_)) => return Err(Failure::Admitted(ErrorCode::ResponseLimit.into())),
            Some(Err(_)) => return Err(lost()),
        }
    }
    if !status.is_success() {
        let reason = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|value| {
                value
                    .pointer("/error/message")
                    .or_else(|| value.get("error"))
                    .and_then(Value::as_str)
                    .map(|reason| reason.trim().chars().take(512).collect::<String>())
            })
            .filter(|reason| !reason.is_empty());
        return Err(Failure::Admitted(Rejection::new(
            ErrorCode::ProviderFailure,
            match reason {
                Some(reason) => format!("provider returned HTTP {}: {reason}", status.as_u16()),
                None => format!("provider returned HTTP {}", status.as_u16()),
            },
        )));
    }
    let invalid_result = |reason: String| {
        Failure::Admitted(Rejection::new(
            ErrorCode::InvalidProviderResult,
            format!("the provider's result is not valid: {reason}"),
        ))
    };
    match work {
        LlamaSpeech::Transcribe => {
            let answer = serde_json::from_slice::<Value>(&bytes).ok();
            if let Some(answer) = &answer {
                access.caller.record(|record| record.report_answer(answer));
            }
            let text = answer
                .and_then(|value| value.get("text")?.as_str().map(str::to_owned))
                .ok_or_else(|| invalid_result("the transcription has no text".into()))?;
            // llama.cpp reports a completed transcript without saying
            // whether its token limit cut it short.
            Ok(OperationResult::Text {
                text: text.trim().to_owned(),
                finish_reason: FinishReason::Stop,
            })
        }
        LlamaSpeech::Speak(_) => {
            let pcm = audio::read_wav(&bytes).map_err(invalid_result)?;
            audio::result(pcm, output_encoding(request)).map_err(invalid_result)
        }
    }
}

async fn torch_client(
    state: &AppState,
    served: &ServedModelStatus,
    work: TorchWork,
) -> Result<pumas_app_manager::TorchClient, Failure> {
    let unavailable = |message: String| {
        Failure::NotAdmitted(
            StatusCode::SERVICE_UNAVAILABLE,
            Rejection::new(ErrorCode::CapabilityUnavailable, message),
        )
    };
    let Some(endpoint) = served.endpoint_url.as_ref() else {
        return Err(unavailable(
            "the served speech model has no Torch endpoint".into(),
        ));
    };
    // Recheck process identity, capability and the ready slot right before
    // admission; the same URL may belong to a replacement process.
    match openai_gateway::check_live_torch_runtime(state, served, endpoint, work).await {
        Ok(client) => Ok(client),
        Err(error) => Err(unavailable(match (error.retry_reason(), error) {
            (Some(reason), _) => reason.into(),
            (None, openai_gateway::TorchLiveCheckError::Handshake(failure)) => format!(
                "the Torch runtime cannot serve speech: {failure}; reinstall or repair the runtime"
            ),
            (None, _) => {
                "the speech model is not loaded for this operation in its Torch runtime".into()
            }
        })),
    }
}

/// Race a Torch call with shutdown and the caller's disconnect.
async fn torch_call<T>(
    state: &AppState,
    disconnect: Option<Extension<RequestDisconnect>>,
    call: impl std::future::Future<
        Output = Result<T, pumas_app_manager::torch_client::TorchOperationError>,
    >,
) -> Result<T, Failure> {
    use pumas_app_manager::torch_client::TorchOperationError;
    let unavailable = |message: &str| {
        Failure::NotAdmitted(
            StatusCode::SERVICE_UNAVAILABLE,
            Rejection::new(ErrorCode::CapabilityUnavailable, message),
        )
    };
    let result = tokio::select! {
        biased;
        () = state.shutdown_request.clone().requested() => return Err(Failure::Admitted(ErrorCode::TransportLost.into())),
        () = async { match disconnect { Some(Extension(signal)) => signal.disconnected().await, None => std::future::pending().await } } => {
            return Err(Failure::Admitted(ErrorCode::TransportLost.into()));
        }
        result = call => result,
    };
    result.map_err(|failure| match failure {
        TorchOperationError::InvalidRequest(reason) => {
            Failure::NotAdmitted(StatusCode::BAD_REQUEST, Rejection::invalid(reason))
        }
        TorchOperationError::ModelUnavailable => {
            unavailable("the speech model is not loaded in its Torch runtime")
        }
        TorchOperationError::UnsupportedModel => {
            unavailable("the served Torch model does not perform this speech operation")
        }
        TorchOperationError::Unavailable(reason) => unavailable(&reason),
        TorchOperationError::RuntimeBusy => {
            unavailable("the Torch runtime is busy with another operation on this device; retry")
        }
        TorchOperationError::Unreached
        | TorchOperationError::Transport
        | TorchOperationError::Cancelled => Failure::Admitted(ErrorCode::TransportLost.into()),
        TorchOperationError::InvalidBackendResult => {
            Failure::Admitted(ErrorCode::InvalidProviderResult.into())
        }
        TorchOperationError::ModelFailure(reason) => {
            Failure::Admitted(Rejection::new(ErrorCode::ProviderFailure, reason))
        }
        failure @ (TorchOperationError::OutOfMemory | TorchOperationError::BackendFailure) => {
            Failure::Admitted(Rejection::new(
                ErrorCode::ProviderFailure,
                format!(
                    "the Torch runtime failed ({}); inspect its runtime log",
                    failure.code()
                ),
            ))
        }
    })
}

async fn torch_transcription(
    state: Arc<AppState>,
    disconnect: Option<Extension<RequestDisconnect>>,
    request: &OperationRequest,
    served: &ServedModelStatus,
    body: Value,
) -> Response {
    let id = Some(request.request_id.clone());
    let run = async {
        let client = torch_client(&state, served, TorchWork::Transcription).await?;
        let language = body["language"].as_str().unwrap_or("en").to_owned();
        torch_call(
            &state,
            disconnect,
            client.transcribe_audio(&served.model_id, &body["audio"], &language),
        )
        .await
    };
    match run.await {
        Ok(result) => Json(OperationResponse {
            contract_version: CONTRACT_VERSION,
            request_id: request.request_id.clone(),
            result: OperationResult::Text {
                text: result.text,
                finish_reason: if result.length_limited {
                    FinishReason::Length
                } else {
                    FinishReason::Stop
                },
            },
        })
        .into_response(),
        Err(failure) => failure.response(id),
    }
}

async fn torch_speech(
    state: Arc<AppState>,
    disconnect: Option<Extension<RequestDisconnect>>,
    request: &OperationRequest,
    served: &ServedModelStatus,
    body: Value,
) -> Response {
    let id = Some(request.request_id.clone());
    let run = async {
        let client = torch_client(&state, served, TorchWork::Speech).await?;
        let text = body["input"].as_str().unwrap_or_default().to_owned();
        // A voice is one of the speakers the package declares; the sidecar
        // receives the speaker id it maps to.
        let speaker_id = match body["voice"].as_str() {
            Some(voice) => Some(
                torch_voices(&state, &served.model_id)
                    .await
                    .into_iter()
                    .find(|declared| declared.label == voice)
                    .and_then(|declared| declared.value.parse::<u32>().ok())
                    .ok_or_else(|| {
                        Failure::NotAdmitted(
                            StatusCode::BAD_REQUEST,
                            Rejection::invalid(format!(
                                "options.voice \"{voice}\" is not a speaker this model declares"
                            )),
                        )
                    })?,
            ),
            None => None,
        };
        let speech = torch_call(
            &state,
            disconnect,
            client.synthesize_speech(&served.model_id, &text, speaker_id),
        )
        .await?;
        let invalid = || Failure::Admitted(ErrorCode::InvalidProviderResult.into());
        let data = STANDARD
            .decode(&speech.data_base64)
            .map_err(|_| invalid())?;
        let pcm = audio::Pcm {
            encoding: audio::SampleFormat::F32le,
            sample_rate_hz: speech.sample_rate_hz,
            channels: speech.channels,
            data,
        };
        if pcm.frames() != speech.sample_count
            || !pcm.data.len().is_multiple_of(4 * usize::from(pcm.channels))
        {
            return Err(invalid());
        }
        audio::result(pcm, output_encoding(request)).map_err(|reason| {
            Failure::Admitted(Rejection::new(
                ErrorCode::InvalidProviderResult,
                format!("the provider's result is not valid: {reason}"),
            ))
        })
    };
    match run.await {
        Ok(result) => success(request, result),
        Err(failure) => failure.response(id),
    }
}

/// The speakers a Torch speech model's package declares in a speaker-id map
/// (`id2speaker`, `speaker_id`, ...). Those are the voices the Torch adapter
/// can select: it passes the speaker id to a model whose forward pass takes
/// one. Voice files and aliases name runtime-specific embeddings the
/// Transformers pipeline cannot load, so they are not offered here.
pub(super) async fn torch_voices(
    state: &AppState,
    model_id: &str,
) -> Vec<pumas_library::model_library::voices::VoiceOption> {
    use pumas_library::model_library::voices::declared_speakers;
    let Ok(descriptor) = state.api.resolve_model_execution_descriptor(model_id).await else {
        return Vec::new();
    };
    let entry = std::path::PathBuf::from(descriptor.entry_path);
    tokio::task::spawn_blocking(move || {
        let package = if entry.is_dir() {
            entry
        } else {
            entry.parent()?.to_path_buf()
        };
        declared_speakers(&package).map(|declared| declared.voices)
    })
    .await
    .ok()
    .flatten()
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multipart_fields_are_framed_and_the_boundary_avoids_their_bytes() {
        let tricky = b"--pumas-audio-boundary-00000000 appears here";
        let (content_type, body) = multipart(&[
            ("model", b"lfm", None),
            ("file", tricky, Some(("audio.wav", "audio/wav"))),
        ]);
        let boundary = content_type
            .strip_prefix("multipart/form-data; boundary=")
            .unwrap();
        assert_eq!(boundary, "pumas-audio-boundary-00000001");
        let text = String::from_utf8_lossy(&body);
        assert!(text.starts_with(&format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nlfm\r\n"
        )));
        assert!(text
            .contains("name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\n"));
        assert!(text.ends_with(&format!("\r\n--{boundary}--\r\n")));
    }
}
