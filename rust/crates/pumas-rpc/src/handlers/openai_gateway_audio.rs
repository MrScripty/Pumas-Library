//! OpenAI-compatible speech routes, `POST /v1/audio/transcriptions` and
//! `POST /v1/audio/speech`.
//!
//! Each route is a projection of the typed model operations: the request is
//! translated into one `audio_transcription` or `speech_generation`
//! operation, run through the same resolution, admission and adapters as
//! `POST /v1/model-operations`, and its typed result or error is projected
//! back into the OpenAI shape. Nothing here talks to a runtime.
//!
//! An uploaded recording goes to the typed operation as an audio file, which
//! Pumas decodes with the host's FFmpeg (WAV needs none). A speech result is
//! answered as WAV or raw PCM without FFmpeg, or encoded into MP3, Opus,
//! FLAC or AAC with it.
use super::model_operations::{audio, ffmpeg, handle_model_operations};
use crate::access::Caller;
use crate::{http_transport::RequestDisconnect, server::AppState};
use axum::{
    body::{to_bytes, Bytes},
    extract::{
        multipart::{Multipart, MultipartRejection},
        rejection::JsonRejection,
        State,
    },
    http::{header, HeaderName, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Map, Value};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};

/// Bound on the typed operation response this projection reads back.
const MAX_OPERATION_RESPONSE_BYTES: usize = 48 * 1024 * 1024;
/// Transcription languages the `language` option names.
const LANGUAGES: &[&str] = &[
    "en", "de", "fr", "it", "es", "pt", "el", "nl", "pl", "vi", "zh", "ar", "ja", "ko",
];
/// The sample rate and channel count of a raw `pcm` speech answer, which
/// carries no header of its own.
const SAMPLE_RATE_HEADER: &str = "x-pumas-sample-rate";
const CHANNELS_HEADER: &str = "x-pumas-channels";

fn openai_error(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    (
        status,
        Json(json!({"error": {"message": message.into(), "type": "pumas_error", "code": code}})),
    )
        .into_response()
}

/// A body the server could not read (over its size limit, for example),
/// in the route's OpenAI error shape.
fn body_rejection(status: StatusCode, reason: String) -> Response {
    let code = if status == StatusCode::PAYLOAD_TOO_LARGE {
        "request_limit"
    } else {
        "invalid_request"
    };
    openai_error(status, code, reason)
}

fn invalid(message: impl Into<String>) -> Response {
    openai_error(StatusCode::BAD_REQUEST, "invalid_request", message)
}

/// A correlation ID for the typed operation behind one OpenAI request.
fn request_id(route: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!("openai-{route}:{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

/// Run one typed operation and return its typed `result`, or the OpenAI
/// projection of its typed error (same status, code, outcome and reason).
async fn run_operation(
    state: Arc<AppState>,
    caller: Caller,
    disconnect: Option<Extension<RequestDisconnect>>,
    operation: Value,
) -> Result<Value, Response> {
    let body = Bytes::from(serde_json::to_vec(&operation).expect("operation is serializable"));
    let record = caller.clone();
    let response = handle_model_operations(State(state), caller, disconnect, Ok(body)).await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), MAX_OPERATION_RESPONSE_BYTES)
        .await
        .map_err(|_| {
            openai_error(
                StatusCode::BAD_GATEWAY,
                "response_limit",
                "the operation result exceeds the response bound",
            )
        })?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| {
        openai_error(
            StatusCode::BAD_GATEWAY,
            "invalid_provider_result",
            "the operation returned an unreadable result",
        )
    })?;
    if let Some(result) = value.get("result") {
        record.record(|record| record.report_answer(&value));
        return Ok(result.clone());
    }
    let error = &value["error"];
    let code = error["code"].as_str().unwrap_or("provider_failure");
    let message = error["message"].as_str().unwrap_or("the operation failed");
    // `outcome` says whether the provider may have run the operation
    // (`unknown`) or certainly did not (`not_admitted`).
    let body = json!({"error": {"message": message, "type": "pumas_error", "code": code,
        "outcome": error["outcome"]}});
    Err((status, Json(body)).into_response())
}

fn utf8(name: &str, value: &[u8]) -> Result<String, String> {
    std::str::from_utf8(value)
        .map(|text| text.trim().to_owned())
        .map_err(|_| format!("the form field \"{name}\" is not UTF-8 text"))
}

/// `POST /v1/audio/transcriptions`: `file` (any format the host's FFmpeg
/// decodes; WAV needs none), `model`, optional `language` and
/// `response_format` (`json` or `text`).
pub async fn handle_audio_transcriptions(
    State(state): State<Arc<AppState>>,
    caller: Caller,
    disconnect: Option<Extension<RequestDisconnect>>,
    form: Result<Multipart, MultipartRejection>,
) -> Response {
    let mut form = match form {
        Ok(form) => form,
        Err(rejection) => return body_rejection(rejection.status(), rejection.body_text()),
    };
    let mut file = None;
    let mut model = None;
    let mut language = None;
    let mut as_text = None;
    loop {
        let field = match form.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(error) => return body_rejection(error.status(), error.body_text()),
        };
        let name = field.name().unwrap_or_default().to_owned();
        if !matches!(
            name.as_str(),
            "file" | "model" | "language" | "response_format"
        ) {
            return invalid(format!(
                "the form field \"{name}\" is not supported; send file, model, and optionally language and response_format"
            ));
        }
        let value = match field.bytes().await {
            Ok(value) => value,
            Err(error) => return body_rejection(error.status(), error.body_text()),
        };
        let seen = match name.as_str() {
            "file" => file.replace(value).is_some(),
            "model" => match utf8(&name, &value) {
                Ok(text) => model.replace(text).is_some(),
                Err(reason) => return invalid(reason),
            },
            "language" => match utf8(&name, &value) {
                Ok(code) if LANGUAGES.contains(&code.as_str()) => language.replace(code).is_some(),
                Ok(code) => {
                    return invalid(format!(
                        "language \"{code}\" is not supported; use one of: {}",
                        LANGUAGES.join(", ")
                    ))
                }
                Err(reason) => return invalid(reason),
            },
            _ => match utf8(&name, &value).as_deref() {
                Ok("json") => as_text.replace(false).is_some(),
                Ok("text") => as_text.replace(true).is_some(),
                Ok(other) => {
                    return invalid(format!(
                        "response_format \"{other}\" is not supported; use json or text"
                    ))
                }
                Err(_) => return invalid("response_format must be UTF-8 text"),
            },
        };
        if seen {
            return invalid(format!("the form field \"{name}\" appears more than once"));
        }
    }
    let Some(model) = model.filter(|model| !model.is_empty()) else {
        return invalid("the form must include a model field naming a served model");
    };
    let Some(file) = file.filter(|file| !file.is_empty()) else {
        return invalid("the form must include the recording as a file field");
    };
    let mut options = json!({"kind": "audio"});
    if let Some(language) = language {
        options["language"] = json!(language);
    }
    let operation = json!({
        "contract_version": 1,
        "request_id": request_id("transcription"),
        "model": model,
        "capability": "audio_transcription",
        // The typed operation decodes the file (any FFmpeg format).
        "input": {"kind": "audio", "encoding": "file", "data_base64": STANDARD.encode(&file)},
        "output": "text",
        "options": options,
    });
    match run_operation(state, caller, disconnect, operation).await {
        Ok(result) => {
            let text = result["text"].as_str().unwrap_or_default().to_owned();
            if as_text == Some(true) {
                ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response()
            } else {
                Json(json!({"text": text})).into_response()
            }
        }
        Err(response) => response,
    }
}

/// How a speech answer is packaged.
enum SpeechFormat {
    Wav,
    /// Raw 16-bit little-endian PCM; its rate and channels are headers.
    Pcm,
    Encoded(ffmpeg::SpeechContainer),
}

/// `POST /v1/audio/speech`: a JSON object with `model`, `input` and optional
/// `voice` (one the model's descriptor lists), `response_format` (`wav`, the
/// default, or `pcm` without FFmpeg; `mp3`, `opus`, `flac` or `aac` with it)
/// and `speed` (`1`). The audio is at the model's own sample rate.
pub async fn handle_audio_speech(
    State(state): State<Arc<AppState>>,
    caller: Caller,
    disconnect: Option<Extension<RequestDisconnect>>,
    body: Result<Json<Map<String, Value>>, JsonRejection>,
) -> Response {
    // The JSON extractor reads a JSON object body; any other body (too large,
    // not JSON, not an object) is answered in this route's error shape.
    let request = match body {
        Ok(Json(object)) => Value::Object(object),
        Err(rejection) => return body_rejection(rejection.status(), rejection.body_text()),
    };
    for key in request.as_object().expect("an object body").keys() {
        if !matches!(
            key.as_str(),
            "model" | "input" | "voice" | "response_format" | "speed"
        ) {
            return invalid(format!(
                "the field \"{key}\" is not supported; send model, input, and optionally voice, response_format and speed"
            ));
        }
    }
    let Some(model) = request["model"].as_str().filter(|model| !model.is_empty()) else {
        return invalid("model must name a served model");
    };
    let Some(input) = request["input"].as_str() else {
        return invalid("input must be the text to speak");
    };
    let format = match request.get("response_format").map(Value::as_str) {
        None | Some(Some("wav")) => SpeechFormat::Wav,
        Some(Some("pcm")) => SpeechFormat::Pcm,
        Some(Some(other)) => match ffmpeg::SpeechContainer::parse(other) {
            Some(container) => SpeechFormat::Encoded(container),
            None => {
                return invalid(format!(
                    "response_format \"{other}\" is not supported; use wav, pcm, mp3, opus, flac or aac"
                ))
            }
        },
        Some(None) => return invalid("response_format must be a string"),
    };
    match request.get("speed") {
        None => {}
        Some(speed) if speed.as_f64() == Some(1.0) => {}
        Some(_) => return invalid("speed is not supported; omit it or send 1"),
    }
    let mut options = json!({"kind": "speech"});
    match request.get("voice") {
        None | Some(Value::Null) => {}
        Some(Value::String(voice)) => options["voice"] = json!(voice),
        Some(_) => return invalid("voice must be a string"),
    }
    let operation = json!({
        "contract_version": 1,
        "request_id": request_id("speech"),
        "model": model,
        "capability": "speech_generation",
        "input": {"kind": "text", "text": input},
        "output": "pcm_s16le",
        "options": options,
    });
    let result = match run_operation(state, caller, disconnect, operation).await {
        Ok(result) => result,
        Err(response) => return response,
    };
    let pcm = (|| {
        Some(audio::Pcm {
            encoding: audio::SampleFormat::of(
                serde_json::from_value(result.get("encoding")?.clone()).ok()?,
            )?,
            sample_rate_hz: u32::try_from(result["sample_rate_hz"].as_u64()?).ok()?,
            channels: u16::try_from(result["channels"].as_u64()?).ok()?,
            data: STANDARD.decode(result["data_base64"].as_str()?).ok()?,
        })
    })();
    let Some(pcm) = pcm else {
        return openai_error(
            StatusCode::BAD_GATEWAY,
            "invalid_provider_result",
            "the speech result is not readable audio",
        );
    };
    match format {
        SpeechFormat::Wav => (
            [(header::CONTENT_TYPE, "audio/wav")],
            audio::write_wav(&pcm),
        )
            .into_response(),
        SpeechFormat::Pcm => {
            let mut response = ([(header::CONTENT_TYPE, "audio/pcm")], pcm.data).into_response();
            let headers = response.headers_mut();
            headers.insert(
                HeaderName::from_static(SAMPLE_RATE_HEADER),
                HeaderValue::from(pcm.sample_rate_hz),
            );
            headers.insert(
                HeaderName::from_static(CHANNELS_HEADER),
                HeaderValue::from(pcm.channels),
            );
            response
        }
        SpeechFormat::Encoded(container) => match ffmpeg::encode(&pcm, container).await {
            Ok(file) => ([(header::CONTENT_TYPE, container.content_type())], file).into_response(),
            Err(ffmpeg::ConversionError::Unavailable(reason)) => openai_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "capability_unavailable",
                reason,
            ),
            // The speech was generated; only its packaging failed.
            Err(ffmpeg::ConversionError::Invalid(reason)) => {
                openai_error(StatusCode::BAD_GATEWAY, "provider_failure", reason)
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::rejection::BytesRejection;

    #[tokio::test]
    async fn an_oversized_body_keeps_the_openai_error_shape() {
        use tower::ServiceExt;
        // The server's body limit rejects before the route; the route still
        // answers in its own error shape.
        let app = axum::Router::new()
            .route(
                "/",
                axum::routing::post(|body: Result<Bytes, BytesRejection>| async move {
                    match body {
                        Ok(_) => StatusCode::OK.into_response(),
                        Err(rejection) => body_rejection(rejection.status(), rejection.body_text()),
                    }
                }),
            )
            .layer(axum::extract::DefaultBodyLimit::max(4));
        let response = app
            .oneshot(
                axum::http::Request::post("/")
                    .body(axum::body::Body::from("too large"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(body["error"]["code"], "request_limit");
        assert_eq!(body["error"]["type"], "pumas_error");
    }
}
