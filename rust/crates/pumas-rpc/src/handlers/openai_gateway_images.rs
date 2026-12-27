//! Public image-generation contract authority and Torch provider projection.
//!
//! This module owns the public `/v1/images/generations` contract: [`parse`]
//! decodes and validates untrusted gateway JSON into a
//! [`PublicImageGenerationRequest`], and the [`success`]/[`provider_error`]
//! projections render the typed Torch adapter result back into the public
//! response shape. No other module may admit image fields.

use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use pumas_app_manager::{TorchImageError, TorchImageResult, TorchImageSampling};
use pumas_library::models::InferenceParamSchema;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::borrow::Cow;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImageRequest {
    model: String,
    prompt: String,
    #[serde(default = "one")]
    n: u8,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
    /// OpenAI's `<width>x<height>`, or `auto` for none stated.
    #[serde(default)]
    size: Option<String>,
    #[serde(default = "default_format")]
    response_format: String,
    #[serde(default)]
    seed: Option<u32>,
}
fn one() -> u8 {
    1
}
fn default_format() -> String {
    "b64_json".into()
}

/// Validated public image-generation request: the single contract authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicImageGenerationRequest {
    pub model: String,
    pub prompt: String,
    pub width: u32,
    pub height: u32,
    pub seed: Option<u32>,
    pub n: u8,
    pub response_format: String,
}

type Fits = fn(Option<&Value>) -> bool;

/// Every field of a request, what it may hold, and the reason when it holds
/// something else. A reason names the field and never repeats the value.
const FIELDS: &[(&str, Fits, &str)] = &[
    ("model", is_text, "model is required and must be text"),
    ("prompt", is_text, "prompt is required and must be text"),
    (
        "n",
        |value| value.is_none_or(|value| value.as_u64().is_some_and(|n| n <= u8::MAX.into())),
        "n must be a whole number, and only 1 is supported",
    ),
    (
        "width",
        is_u32_or_absent,
        "width must be a whole number from 1 to 4294967295",
    ),
    (
        "height",
        is_u32_or_absent,
        "height must be a whole number from 1 to 4294967295",
    ),
    (
        "size",
        |value| value.is_none_or(|value| value.is_null() || value.is_string()),
        "size must be text: auto or <width>x<height>, such as 1024x1024",
    ),
    (
        "response_format",
        |value| value.is_none_or(Value::is_string),
        "response_format must be text, and only b64_json is supported",
    ),
    (
        "seed",
        is_u32_or_absent,
        "seed must be a whole number from 0 to 4294967295",
    ),
];

fn is_text(value: Option<&Value>) -> bool {
    value.is_some_and(Value::is_string)
}

fn is_u32_or_absent(value: Option<&Value>) -> bool {
    value.is_none_or(|value| {
        value.is_null()
            || value
                .as_u64()
                .is_some_and(|number| number <= u32::MAX.into())
    })
}

/// Decode and validate untrusted gateway JSON into the public request.
pub(super) fn parse(body: &Value) -> Result<PublicImageGenerationRequest, Cow<'static, str>> {
    let fields = body
        .as_object()
        .ok_or("the image request must be a JSON object")?;
    for (name, fits, reason) in FIELDS {
        if !fits(fields.get(*name)) {
            return Err((*reason).into());
        }
    }
    let known = |name: &str| FIELDS.iter().any(|(field, ..)| *field == name);
    if let Some(name) = fields.keys().find(|name| !known(name)) {
        return Err(format!(
            "the field {} is not supported; an image request has model, prompt, n, width, \
             height, size, response_format and seed",
            crate::request_rules::shown(name)
        )
        .into());
    }
    let request: ImageRequest =
        serde_json::from_value(body.clone()).map_err(|_| "the image request is not valid")?;
    if request.model.trim().is_empty() || request.model.chars().count() > 256 {
        return Err("model must contain 1 to 256 characters".into());
    }
    if request.prompt.trim().is_empty() || request.prompt.chars().count() > 4000 {
        return Err("prompt must contain 1 to 4000 characters".into());
    }
    if request.n != 1 || request.response_format != "b64_json" {
        return Err("Only one base64 PNG per request is supported".into());
    }
    let (width, height) = dimensions(&request)?;
    Ok(PublicImageGenerationRequest {
        model: request.model,
        prompt: request.prompt,
        width,
        height,
        seed: request.seed,
        n: request.n,
        response_format: request.response_format,
    })
}

/// Why [`parse`] would refuse `body`, for a listener that hides what the route
/// answers. The reason is about the caller's own fields only.
pub(crate) fn check(body: &Map<String, Value>) -> Result<(), Cow<'static, str>> {
    parse(&Value::Object(body.clone())).map(|_| ())
}

/// The picture's width and height, from their own fields or OpenAI's `size`.
fn dimensions(request: &ImageRequest) -> Result<(u32, u32), Cow<'static, str>> {
    let size = match request.size.as_deref() {
        None | Some("auto") => None,
        Some(size) => Some(
            size.split_once('x')
                .and_then(|(width, height)| Some((side(width)?, side(height)?)))
                .ok_or("size must be auto or <width>x<height>, such as 1024x1024")?,
        ),
    };
    if let Some((width, height)) = size {
        if request.width.is_some_and(|stated| stated != width)
            || request.height.is_some_and(|stated| stated != height)
        {
            return Err(format!(
                "size {width}x{height} contradicts width or height; send only one of them"
            )
            .into());
        }
    }
    let (width, height) = size
        .or_else(|| request.width.zip(request.height))
        .ok_or("width and height are required, or size as <width>x<height>")?;
    if width == 0 || height == 0 {
        return Err("width and height must be positive integers".into());
    }
    Ok((width, height))
}

/// One side of a `size`: digits only, as `u32` would also take a sign.
fn side(value: &str) -> Option<u32> {
    value
        .bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| value.parse().ok())
        .flatten()
}

/// The seed, steps and guidance to generate with: what the request states,
/// then the model's saved settings. The public request states only a seed; a
/// typed operation may state all three. Saved blanks leave the pipeline's own
/// defaults.
pub(super) fn sampling(
    request_seed: Option<u32>,
    stated: TorchImageSampling,
    saved: &[InferenceParamSchema],
) -> (Option<u32>, TorchImageSampling) {
    use pumas_library::models::{saved_f64, saved_u32};
    let seed = request_seed.or_else(|| saved_u32(saved, "seed"));
    let sampling = TorchImageSampling {
        steps: stated
            .steps
            .or_else(|| saved_u32(saved, "num_inference_steps")),
        guidance: stated
            .guidance
            .or_else(|| saved_f64(saved, "guidance_scale")),
    };
    (seed, sampling)
}

/// The running Torch runtime predates steps and guidance.
pub(super) fn sampling_not_taken_by_runtime() -> Response {
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        "runtime_outdated",
        "The running Torch runtime does not take inference steps or a guidance scale; restart it to use the ones this request states or this model has saved",
    )
}

pub(super) fn error(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({"error": {"type": "pumas_error", "code": code, "message": message}})),
    )
        .into_response()
}

/// Project the typed Torch result into the public response shape.
pub(super) fn success(result: &TorchImageResult) -> Response {
    let created = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0);
    (
        StatusCode::OK,
        Json(json!({
            "created": created,
            "data": [{"b64_json": result.png_base64}],
            "metadata": {
                "seed": result.seed,
                "steps": result.steps,
                "guidance": result.guidance,
                "memory_policy": result.memory_policy,
                "duration_seconds": result.duration_seconds
            }
        })),
    )
        .into_response()
}

/// Map decoded Torch provider errors to the existing public messages.
///
/// There is no generation-deadline outcome: admitted generation has no total,
/// read, idle, or elapsed deadline, so no `deadline_exceeded` code is
/// produced here. A connection-establishment failure surfaces as
/// `backend_failure`, which reports that the runtime failed without claiming
/// that admitted generation was cancelled or completed.
pub(super) fn provider_error(failure: &TorchImageError) -> Response {
    match failure {
        TorchImageError::RuntimeBusy => error(
            StatusCode::CONFLICT,
            "runtime_busy",
            "Image runtime is busy",
        ),
        TorchImageError::ModelUnavailable => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "model_unavailable",
            "Load the image model in Pumas first",
        ),
        TorchImageError::UnsupportedModel => error(
            StatusCode::BAD_REQUEST,
            "unsupported_model",
            "Selected model does not support image generation",
        ),
        TorchImageError::DimensionsExceedLimit { max_pixels } => error(
            StatusCode::BAD_REQUEST,
            "dimensions_exceed_limit",
            &match max_pixels {
                Some(max_pixels) => format!(
                    "Requested dimensions exceed this model's maximum of {max_pixels} pixels"
                ),
                None => "Requested dimensions exceed this model's maximum".to_string(),
            },
        ),
        TorchImageError::OutOfMemory => error(
            StatusCode::INSUFFICIENT_STORAGE,
            "out_of_memory",
            "Insufficient GPU memory",
        ),
        TorchImageError::Cancelled => {
            error(cancelled_status(), "cancelled", "Image generation stopped")
        }
        TorchImageError::BackendFailure
        | TorchImageError::Unreached
        | TorchImageError::Transport => error(
            StatusCode::BAD_GATEWAY,
            "backend_failure",
            "Image runtime failed; inspect its Pumas log",
        ),
        TorchImageError::InvalidBackendResult => error(
            StatusCode::BAD_GATEWAY,
            "invalid_backend_response",
            "Image runtime returned an invalid image response",
        ),
        TorchImageError::WrongSize { width, height } => error(
            StatusCode::BAD_GATEWAY,
            "invalid_backend_response",
            &format!(
                "The model made a {width}x{height} picture instead of the size the request asked for"
            ),
        ),
        TorchImageError::TooManyBytes { max_bytes } => error(
            StatusCode::BAD_GATEWAY,
            "invalid_backend_response",
            &format!(
                "The finished picture is larger than the {max_bytes} bytes a picture of the requested size can take"
            ),
        ),
        TorchImageError::UnsupportedOption { option } => error(
            StatusCode::BAD_REQUEST,
            "unsupported_option",
            &match option.as_deref() {
                Some("strength") => "This model takes the image as a reference, which has no strength".to_string(),
                Some("guidance") => "This model's pipeline takes no guidance scale; omit guidance, and clear the model's saved Guidance Scale if it has one".to_string(),
                Some(option) => format!("This model's pipeline does not take {option}"),
                None => "This model's pipeline does not take a saved sampling option".to_string(),
            },
        ),
        TorchImageError::UnsupportedInput { input } => error(
            StatusCode::BAD_REQUEST,
            "unsupported_input",
            &match input.as_deref() {
                Some("text") => "This model edits an image; send one with the prompt".to_string(),
                Some(input) => format!("This model's pipelines do not take this request's {input}"),
                None => "This model's pipelines do not take this request's input".to_string(),
            },
        ),
        TorchImageError::UnusableImage => error(
            StatusCode::BAD_REQUEST,
            "unusable_image",
            "The Torch runtime could not read the image or its mask; send an ordinary PNG or JPEG",
        ),
        TorchImageError::MaskTooSmall => error(
            StatusCode::BAD_REQUEST,
            "mask_too_small",
            "The mask's white is too thin for this model to see at this output size; paint a larger area",
        ),
        TorchImageError::StrengthTooLow { steps } => error(
            StatusCode::BAD_REQUEST,
            "strength_too_low",
            &match steps {
                Some(steps) => format!(
                    "This strength leaves none of the model's {steps} inference steps to run; raise the strength or the steps (the request's, or the model's saved Inference Steps)"
                ),
                None => "This strength leaves no inference step to run; raise it".to_string(),
            },
        ),
    }
}

fn cancelled_status() -> StatusCode {
    StatusCode::from_u16(499).unwrap_or(StatusCode::BAD_GATEWAY)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    #[test]
    fn rejects_unknown_fields_batching_and_invalid_dimensions_before_backend_admission() {
        for extra in [
            json!({"n": 2}),
            json!({"seed": -1}),
            json!({"seed": true}),
            json!({"size": "1024x1024"}),
            json!({"size": "512x1024"}),
            json!({"size": 512}),
            json!({"size": ""}),
            json!({"width": 0}),
            json!({"height": -1}),
            json!({"width": "512"}),
            json!({"width": true}),
            json!({"prompt":"  "}),
            json!({"steps":30}),
        ] {
            let mut body =
                json!({"model":"image", "prompt":"a watercolor bird", "width":512, "height":512});
            body.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            assert!(parse(&body).is_err(), "{body}");
        }
        for missing in [json!({"height": 720}), json!({"width": 1280})] {
            let mut body = json!({"model":"image", "prompt":"a watercolor bird"});
            body.as_object_mut()
                .unwrap()
                .extend(missing.as_object().unwrap().clone());
            assert!(parse(&body).is_err(), "{body}");
        }
        let request = parse(
            &json!({"model":"image", "prompt":"a watercolor bird", "width":1280, "height":720, "seed":0}),
        )
        .unwrap();
        assert_eq!(request.model, "image");
        assert_eq!(request.prompt, "a watercolor bird");
        assert_eq!(request.width, 1280);
        assert_eq!(request.height, 720);
        assert_eq!(request.seed, Some(0));
        assert_eq!(request.n, 1);
        assert_eq!(request.response_format, "b64_json");
    }

    #[test]
    fn a_field_of_the_wrong_kind_is_named_without_its_value() {
        let whole = json!({"model": "image", "prompt": "a", "width": 64, "height": 64, "n": 1,
            "size": "64x64", "response_format": "b64_json", "seed": 7});
        parse(&whole).unwrap();
        let home = std::env::var("HOME").unwrap_or_else(|_| "/home/someone".into());
        let reason = |name: &str, value: Value| {
            let mut body = whole.clone();
            body[name] = value;
            parse(&body).unwrap_err()
        };
        for name in ["width", "height", "seed", "n"] {
            let told = reason(name, json!("wide"));
            assert!(told.starts_with(name), "{told}");
            assert!(told.contains("must be a whole number"), "{told}");
            for other in [
                json!(home),
                json!(format!("{home}/models")),
                json!("1".repeat(100_000)),
                json!([home]),
                json!(-1),
                json!(1.5),
                json!(5_000_000_000_u64),
            ] {
                assert_eq!(reason(name, other), told);
            }
        }
        for name in ["model", "prompt", "size", "response_format"] {
            let told = reason(name, json!(["other"]));
            assert!(told.starts_with(name) && told.contains("text"), "{told}");
            assert_eq!(reason(name, json!([home])), told);
        }
        // Texts, but not ones that the field takes.
        for name in ["size", "response_format"] {
            assert_eq!(reason(name, json!(home)), reason(name, json!("other")));
        }
        let unknown = reason("steps", json!(home));
        assert!(unknown.contains("\"steps\" is not supported"), "{unknown}");
        assert_eq!(unknown, reason("steps", json!(30)));
        assert_eq!(parse(&json!([home])), parse(&json!("other")));
        let long = reason(&"s".repeat(100_000), json!(1));
        assert!(long.chars().count() < 300, "{long}");
    }

    #[test]
    fn openai_size_states_the_dimensions_that_are_missing() {
        let parsed = |extra: Value| {
            let mut body = json!({"model":"image", "prompt":"a watercolor bird", "n": 1});
            body.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            parse(&body).map(|request| (request.width, request.height))
        };
        // Open WebUI sends only size.
        for (extra, expected) in [
            (json!({"size": "512x768"}), (512, 768)),
            (json!({"size": "512x768", "width": 512}), (512, 768)),
            (
                json!({"size": "512x768", "width": 512, "height": 768}),
                (512, 768),
            ),
            (
                json!({"size": "auto", "width": 640, "height": 480}),
                (640, 480),
            ),
            (
                json!({"size": null, "width": 640, "height": 480}),
                (640, 480),
            ),
        ] {
            assert_eq!(parsed(extra.clone()), Ok(expected), "{extra}");
        }
        for (extra, reason) in [
            (json!({"size": "512x768", "width": 768}), "contradicts"),
            (json!({"size": "512x768", "height": 512}), "contradicts"),
            (json!({"size": "auto"}), "are required"),
            (json!({"size": "auto", "width": 640}), "are required"),
            (json!({}), "are required"),
            (json!({"size": "0x512"}), "positive"),
            (json!({"size": "512"}), "size must be"),
            (json!({"size": "512x"}), "size must be"),
            (json!({"size": "512x512x512"}), "size must be"),
            (json!({"size": "+512x512"}), "size must be"),
            (json!({"size": "-512x512"}), "size must be"),
            (json!({"size": "99999999999x512"}), "size must be"),
        ] {
            let refused = parsed(extra.clone()).unwrap_err();
            assert!(refused.contains(reason), "{extra}: {refused}");
        }
    }

    #[tokio::test]
    async fn success_projects_typed_result_into_public_shape() {
        let response = success(&TorchImageResult {
            png_base64: "aGVsbG8=".to_string(),
            seed: 7,
            steps: 8,
            guidance: 0.0,
            memory_policy: "sequential_cpu_offload".to_string(),
            duration_seconds: 1.5,
        });
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        assert_eq!(body["data"][0]["b64_json"], "aGVsbG8=");
        assert_eq!(body["data"].as_array().unwrap().len(), 1);
        assert_eq!(body["metadata"]["seed"], 7);
        assert_eq!(body["metadata"]["steps"], 8);
        assert_eq!(body["metadata"]["memory_policy"], "sequential_cpu_offload");
        assert!(body["created"].as_u64().is_some());
    }

    #[tokio::test]
    async fn provider_errors_keep_existing_messages() {
        for (error, code, message) in [
            (
                TorchImageError::RuntimeBusy,
                "runtime_busy",
                "Image runtime is busy",
            ),
            (
                TorchImageError::ModelUnavailable,
                "model_unavailable",
                "Load the image model in Pumas first",
            ),
            (
                TorchImageError::UnsupportedModel,
                "unsupported_model",
                "Selected model does not support image generation",
            ),
            (
                TorchImageError::OutOfMemory,
                "out_of_memory",
                "Insufficient GPU memory",
            ),
            (
                TorchImageError::Cancelled,
                "cancelled",
                "Image generation stopped",
            ),
            (
                TorchImageError::BackendFailure,
                "backend_failure",
                "Image runtime failed; inspect its Pumas log",
            ),
        ] {
            let response = provider_error(&error);
            assert_eq!(response.status(), provider_expected_status(&error));
            let status = response.status();
            let body: Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
                    .unwrap();
            assert_eq!(status, provider_expected_status(&error));
            assert_eq!(body["error"]["code"], code, "{error:?}");
            assert_eq!(body["error"]["message"], message, "{error:?}");
        }
    }

    #[tokio::test]
    async fn oversized_dimensions_are_refused_with_the_model_limit() {
        for (max_pixels, message) in [
            (
                Some(4_194_304),
                "Requested dimensions exceed this model's maximum of 4194304 pixels",
            ),
            (None, "Requested dimensions exceed this model's maximum"),
        ] {
            let response = provider_error(&TorchImageError::DimensionsExceedLimit { max_pixels });
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let body: Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
                    .unwrap();
            assert_eq!(body["error"]["code"], "dimensions_exceed_limit");
            assert_eq!(body["error"]["message"], message);
        }
    }

    #[tokio::test]
    async fn public_projection_exposes_only_safe_owned_fields() {
        let response = success(&TorchImageResult {
            png_base64: "aGVsbG8=".to_string(),
            seed: 7,
            steps: 8,
            guidance: 0.0,
            memory_policy: "sequential_cpu_offload".to_string(),
            duration_seconds: 1.5,
        });
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        // Private additive fields are never projected: the public shape owns
        // exactly these keys.
        let data_keys: Vec<&str> = body["data"][0]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(data_keys, vec!["b64_json"]);
        let mut metadata_keys: Vec<&str> = body["metadata"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        metadata_keys.sort_unstable();
        assert_eq!(
            metadata_keys,
            vec![
                "duration_seconds",
                "guidance",
                "memory_policy",
                "seed",
                "steps"
            ]
        );
        assert!(body.get("peak_vram_bytes").is_none());
        assert!(body["metadata"].get("peak_vram_bytes").is_none());
    }

    #[tokio::test]
    async fn public_projection_has_no_deadline_outcome() {
        for error in [
            TorchImageError::RuntimeBusy,
            TorchImageError::ModelUnavailable,
            TorchImageError::UnsupportedModel,
            TorchImageError::OutOfMemory,
            TorchImageError::Cancelled,
            TorchImageError::BackendFailure,
            TorchImageError::Unreached,
            TorchImageError::Transport,
            TorchImageError::InvalidBackendResult,
            TorchImageError::WrongSize {
                width: 640,
                height: 480,
            },
            TorchImageError::TooManyBytes { max_bytes: 80 },
        ] {
            let response = provider_error(&error);
            let body: Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
                    .unwrap();
            let code = body["error"]["code"].as_str().unwrap();
            assert_ne!(code, "deadline_exceeded", "{error:?}");
        }
    }

    fn provider_expected_status(error: &TorchImageError) -> StatusCode {
        match error {
            TorchImageError::RuntimeBusy => StatusCode::CONFLICT,
            TorchImageError::ModelUnavailable => StatusCode::SERVICE_UNAVAILABLE,
            TorchImageError::UnsupportedModel => StatusCode::BAD_REQUEST,
            TorchImageError::OutOfMemory => StatusCode::INSUFFICIENT_STORAGE,
            TorchImageError::Cancelled => cancelled_status(),
            TorchImageError::BackendFailure => StatusCode::BAD_GATEWAY,
            _ => StatusCode::BAD_GATEWAY,
        }
    }
}
