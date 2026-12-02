//! OpenAI-compatible speech routes, `POST /v1/audio/transcriptions` and
//! `POST /v1/audio/speech`.
//!
//! Each route is a projection of the typed model operations: the request is
//! translated into one `audio_transcription` or `speech_generation`
//! operation, run through the same resolution, admission and adapters as
//! `POST /v1/model-operations`, and its typed result or error is projected
//! back into the OpenAI shape. Nothing here talks to a runtime.
//!
//! Audio crosses these routes as WAV (16-bit or float PCM): the transcription
//! route reads the uploaded file into the audio primitive and the speech
//! route answers the primitive as a WAV file. Other containers and response
//! formats are refused with the supported ones named.
use super::model_operations::{audio, handle_model_operations};
use crate::{http_transport::RequestDisconnect, server::AppState};
use axum::{
    body::{to_bytes, Bytes},
    extract::{
        rejection::{BytesRejection, JsonRejection},
        State,
    },
    http::{header, HeaderMap, StatusCode},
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
/// Bounds on a form field's headers and on the number of fields.
const MAX_PART_HEADER_BYTES: usize = 4 * 1024;
const MAX_FORM_FIELDS: usize = 16;
/// Transcription languages the `language` option names.
const LANGUAGES: &[&str] = &[
    "en", "de", "fr", "it", "es", "pt", "el", "nl", "pl", "vi", "zh", "ar", "ja", "ko",
];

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
/// projection of its typed error (same status, code and reason).
async fn run_operation(
    state: Arc<AppState>,
    disconnect: Option<Extension<RequestDisconnect>>,
    operation: Value,
) -> Result<Value, Response> {
    let body = Bytes::from(serde_json::to_vec(&operation).expect("operation is serializable"));
    let response = handle_model_operations(State(state), disconnect, Ok(body)).await;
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
        return Ok(result.clone());
    }
    let error = &value["error"];
    let code = error["code"].as_str().unwrap_or("provider_failure");
    let message = error["message"].as_str().unwrap_or("the operation failed");
    let mut response = openai_error(status, code, message);
    if let Some(outcome) = error["outcome"].as_str() {
        // Whether the provider may have run the operation (`unknown`) or
        // certainly did not (`not_admitted`).
        let body = json!({"error": {"message": message, "type": "pumas_error", "code": code, "outcome": outcome}});
        response = (status, Json(body)).into_response();
    }
    Err(response)
}

/// One `multipart/form-data` field.
#[derive(Debug, PartialEq)]
struct FormField {
    name: String,
    filename: Option<String>,
    value: Vec<u8>,
}

fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    haystack
        .get(from..)?
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|at| at + from)
}

/// The `boundary` parameter of a `multipart/form-data` content type.
fn form_boundary(content_type: &str) -> Option<String> {
    let mut parts = content_type.split(';');
    if !parts
        .next()?
        .trim()
        .eq_ignore_ascii_case("multipart/form-data")
    {
        return None;
    }
    parts.find_map(|parameter| {
        let (key, value) = parameter.split_once('=')?;
        if !key.trim().eq_ignore_ascii_case("boundary") {
            return None;
        }
        let value = value.trim();
        let value = value
            .strip_prefix('"')
            .and_then(|value| value.strip_suffix('"'))
            .unwrap_or(value);
        // RFC 2046: 1-70 characters.
        (!value.is_empty() && value.len() <= 70 && !value.contains(['"', '\r', '\n']))
            .then(|| value.to_owned())
    })
}

/// A `name="..."` parameter of a Content-Disposition header.
fn disposition_parameter(disposition: &str, name: &str) -> Option<String> {
    disposition.split(';').skip(1).find_map(|parameter| {
        let (key, value) = parameter.split_once('=')?;
        if !key.trim().eq_ignore_ascii_case(name) {
            return None;
        }
        let value = value.trim();
        Some(
            value
                .strip_prefix('"')
                .and_then(|value| value.strip_suffix('"'))
                .unwrap_or(value)
                .to_owned(),
        )
    })
}

/// Read a `multipart/form-data` body: plain fields and files, each once.
/// Nested multipart, transfer encodings and unnamed parts are refused.
fn parse_form(content_type: &str, body: &[u8]) -> Result<Vec<FormField>, String> {
    let boundary = form_boundary(content_type)
        .ok_or("the request must be multipart/form-data with a boundary")?;
    let delimiter = format!("--{boundary}");
    let mut at = find(body, delimiter.as_bytes(), 0).ok_or("the form has no fields")?;
    let mut fields: Vec<FormField> = Vec::new();
    loop {
        at += delimiter.len();
        if body.get(at..at + 2) == Some(b"--") {
            break;
        }
        if body.get(at..at + 2) != Some(b"\r\n") {
            return Err("a form delimiter is not followed by a line break".into());
        }
        at += 2;
        let headers_end = find(body, b"\r\n\r\n", at)
            .filter(|end| end - at <= MAX_PART_HEADER_BYTES)
            .ok_or("a form field's headers are missing or too long")?;
        let headers = std::str::from_utf8(&body[at..headers_end])
            .map_err(|_| "a form field's headers are not UTF-8")?;
        let mut name = None;
        let mut filename = None;
        for line in headers.split("\r\n") {
            let (key, value) = line
                .split_once(':')
                .ok_or("a form field header is malformed")?;
            let key = key.trim();
            if key.eq_ignore_ascii_case("content-disposition") {
                if !value.trim().to_ascii_lowercase().starts_with("form-data") {
                    return Err("a form field is not form-data".into());
                }
                name = disposition_parameter(value, "name");
                filename = disposition_parameter(value, "filename");
            } else if key.eq_ignore_ascii_case("content-transfer-encoding") {
                return Err("form fields with a transfer encoding are not supported".into());
            } else if key.eq_ignore_ascii_case("content-type")
                && value.trim().to_ascii_lowercase().starts_with("multipart/")
            {
                return Err("nested multipart fields are not supported".into());
            }
        }
        let name = name
            .filter(|name| !name.is_empty())
            .ok_or("a form field has no name")?;
        let start = headers_end + 4;
        let end = find(body, format!("\r\n{delimiter}").as_bytes(), start)
            .ok_or("the form is not terminated by its boundary")?;
        if fields.iter().any(|field| field.name == name) {
            return Err(format!("the form field \"{name}\" appears more than once"));
        }
        if fields.len() == MAX_FORM_FIELDS {
            return Err(format!("the form has more than {MAX_FORM_FIELDS} fields"));
        }
        fields.push(FormField {
            name,
            filename,
            value: body[start..end].to_vec(),
        });
        at = end + 2;
    }
    Ok(fields)
}

fn text_field(field: &FormField) -> Result<&str, String> {
    std::str::from_utf8(&field.value)
        .map(str::trim)
        .map_err(|_| format!("the form field \"{}\" is not UTF-8 text", field.name))
}

/// `POST /v1/audio/transcriptions`: `file` (WAV), `model`, optional
/// `language` and `response_format` (`json` or `text`).
pub async fn handle_audio_transcriptions(
    State(state): State<Arc<AppState>>,
    disconnect: Option<Extension<RequestDisconnect>>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let body = match body {
        Ok(body) => body,
        Err(rejection) => return body_rejection(rejection.status(), rejection.body_text()),
    };
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let fields = match parse_form(content_type, &body) {
        Ok(fields) => fields,
        Err(reason) => return invalid(reason),
    };
    let mut file = None;
    let mut model = None;
    let mut language = None;
    let mut as_text = false;
    for field in &fields {
        match field.name.as_str() {
            "file" => file = Some(field),
            "model" => model = Some(text_field(field)),
            "language" => match text_field(field) {
                Ok(code) if LANGUAGES.contains(&code) => language = Some(code.to_owned()),
                Ok(code) => {
                    return invalid(format!(
                        "language \"{code}\" is not supported; use one of: {}",
                        LANGUAGES.join(", ")
                    ))
                }
                Err(reason) => return invalid(reason),
            },
            "response_format" => match text_field(field) {
                Ok("json") => as_text = false,
                Ok("text") => as_text = true,
                Ok(other) => {
                    return invalid(format!(
                        "response_format \"{other}\" is not supported; use json or text"
                    ))
                }
                Err(reason) => return invalid(reason),
            },
            other => {
                return invalid(format!(
                    "the form field \"{other}\" is not supported; send file, model, and optionally language and response_format"
                ))
            }
        }
    }
    let model = match model {
        Some(Ok(model)) if !model.is_empty() => model.to_owned(),
        Some(Err(reason)) => return invalid(reason),
        _ => return invalid("the form must include a model field naming a served model"),
    };
    let Some(file) = file else {
        return invalid("the form must include the recording as a file field");
    };
    let pcm = match audio::read_wav(&file.value) {
        Ok(pcm) => pcm,
        Err(reason) => {
            return openai_error(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported_media",
                format!("{reason}; send a WAV file of 16-bit or 32-bit float PCM"),
            )
        }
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
        "input": {
            "kind": "audio",
            "encoding": pcm.encoding,
            "sample_rate_hz": pcm.sample_rate_hz,
            "channels": pcm.channels,
            "sample_count": pcm.frames(),
            "data_base64": STANDARD.encode(&pcm.data),
        },
        "output": "text",
        "options": options,
    });
    match run_operation(state, disconnect, operation).await {
        Ok(result) => {
            let text = result["text"].as_str().unwrap_or_default().to_owned();
            if as_text {
                ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response()
            } else {
                Json(json!({"text": text})).into_response()
            }
        }
        Err(response) => response,
    }
}

/// `POST /v1/audio/speech`: JSON with `model`, `input` and optional `voice`
/// (one the model's descriptor lists), `response_format` (`wav`) and
/// `speed` (`1`). Answers a WAV file of 16-bit PCM at the model's rate.
pub async fn handle_audio_speech(
    State(state): State<Arc<AppState>>,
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
    match request.get("response_format").map(|format| format.as_str()) {
        None | Some(Some("wav")) => {}
        Some(Some(other)) => {
            return invalid(format!(
                "response_format \"{other}\" is not supported; use wav"
            ))
        }
        Some(None) => return invalid("response_format must be a string"),
    }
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
    let result = match run_operation(state, disconnect, operation).await {
        Ok(result) => result,
        Err(response) => return response,
    };
    let pcm = (|| {
        Some(audio::Pcm {
            encoding: serde_json::from_value(result.get("encoding")?.clone()).ok()?,
            sample_rate_hz: u32::try_from(result["sample_rate_hz"].as_u64()?).ok()?,
            channels: u16::try_from(result["channels"].as_u64()?).ok()?,
            data: STANDARD.decode(result["data_base64"].as_str()?).ok()?,
        })
    })();
    match pcm {
        Some(pcm) => (
            [(header::CONTENT_TYPE, "audio/wav")],
            audio::write_wav(&pcm),
        )
            .into_response(),
        None => openai_error(
            StatusCode::BAD_GATEWAY,
            "invalid_provider_result",
            "the speech result is not readable audio",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(boundary: &str, parts: &[(&str, Option<&str>, &[u8])]) -> Vec<u8> {
        let mut body = b"preamble\r\n".to_vec();
        for (name, filename, value) in parts {
            body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
            match filename {
                Some(filename) => body.extend_from_slice(format!("Content-Disposition: form-data; name=\"{name}\"; filename=\"{filename}\"\r\nContent-Type: audio/wav\r\n\r\n").as_bytes()),
                None => body.extend_from_slice(format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes()),
            }
            body.extend_from_slice(value);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        body
    }

    #[test]
    fn form_fields_and_files_are_read_exactly() {
        let wav = b"RIFF\r\n--not-the-boundary\r\n\x00\xff";
        let body = form(
            "xyz",
            &[("model", None, b"lfm"), ("file", Some("a.wav"), wav)],
        );
        let fields = parse_form("multipart/form-data; boundary=xyz", &body).unwrap();
        assert_eq!(
            fields,
            vec![
                FormField {
                    name: "model".into(),
                    filename: None,
                    value: b"lfm".to_vec()
                },
                FormField {
                    name: "file".into(),
                    filename: Some("a.wav".into()),
                    value: wav.to_vec()
                },
            ]
        );
        // A quoted boundary parameter is accepted.
        assert_eq!(
            parse_form(
                "multipart/form-data; charset=utf-8; boundary=\"xyz\"",
                &body
            )
            .unwrap()
            .len(),
            2
        );
    }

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

    #[test]
    fn malformed_forms_are_refused_with_reasons() {
        let good = form("b", &[("model", None, b"m")]);
        let duplicate = form("b", &[("model", None, b"m"), ("model", None, b"n")]);
        let unterminated = good[..good.len() - 7].to_vec();
        for (content_type, body, reason) in [
            ("application/json", good.clone(), "multipart/form-data"),
            ("multipart/form-data", good.clone(), "multipart/form-data"),
            ("multipart/form-data; boundary=b", duplicate, "more than once"),
            ("multipart/form-data; boundary=b", unterminated, "not terminated"),
            (
                "multipart/form-data; boundary=b",
                b"--b\r\nContent-Disposition: form-data\r\n\r\nx\r\n--b--".to_vec(),
                "no name",
            ),
            (
                "multipart/form-data; boundary=b",
                b"--b\r\nContent-Disposition: form-data; name=\"f\"\r\nContent-Transfer-Encoding: base64\r\n\r\nx\r\n--b--".to_vec(),
                "transfer encoding",
            ),
        ] {
            let error = parse_form(content_type, &body).unwrap_err();
            assert!(error.contains(reason), "{error} lacks {reason}");
        }
    }
}
