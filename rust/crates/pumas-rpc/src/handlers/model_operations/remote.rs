//! Typed operations on a cloud provider's model (ADR 0018 section 3): the
//! request in OpenAI's form goes the way of `/v1`'s own, and its answer comes
//! back as a typed result.

use super::super::remote_requests::{Refusal, RemoteRequest, Reply};
use super::super::{remote_models, remote_requests};
use super::*;
use pumas_library::models::RuntimeProviderId;
use serde_json::{json, Value};

/// Every PNG begins with these, in base64.
const PNG: &str = "iVBORw0KGgo";

/// `image_body` is the request in OpenAI's form when its images are decoded
/// already.
pub(super) async fn run(
    state: &Arc<AppState>,
    caller: &Caller,
    disconnect: Option<Extension<RequestDisconnect>>,
    request: modality::ModalityRequest,
    image_body: Option<Value>,
    model: &DiscoveredRemoteModel,
) -> Response {
    let id = Some(request.request_id.clone());
    let policy = match access_policy(state) {
        Ok(policy) => policy,
        Err(rejection) => return reject(id, rejection),
    };
    let denied = |capability| {
        let operation = access::capability_names(capability);
        caller.record(|record| record.set_operation(&operation));
        remote_models::denied(state, model, &policy, caller, &operation)
            .map(|denial| Rejection::new(ErrorCode::AccessDenied, denial.reason))
    };
    // "You may not" comes before "it cannot".
    if let Some(denial) = request.capability.and_then(denied) {
        return reject(id, denial);
    }
    let limited = matches!(
        request.options,
        Some(OperationOptions::TextGeneration {
            max_tokens: Some(_),
            ..
        })
    );
    let request = match request.resolve_with(&remote_models::capabilities_of(state, model), &[]) {
        Ok(request) => request,
        Err(rejection) => return reject(id, rejection),
    };
    if let Some(denial) = denied(request.capability) {
        return reject(id, denial);
    }
    let body = match body(&request, image_body, limited) {
        Ok(body) => body,
        Err(rejection) => return reject(id, rejection),
    };
    let Some(endpoint) = endpoint(request.capability) else {
        return reject(id, ErrorCode::CapabilityUnavailable);
    };
    let operation = access::capability_names(request.capability);
    let asked = RemoteRequest {
        caller,
        endpoint,
        operation: &operation,
        body,
        disconnect: disconnect.map(|Extension(signal)| signal),
        only_text: true,
    };
    let answer = match remote_requests::answer(state, model, asked).await {
        Ok(Reply::Whole(answer)) => Value::Object(answer),
        Ok(Reply::Stream(events)) => {
            return stream::response(
                events,
                &request,
                &model.provider_id,
                None::<RuntimeProviderId>,
                None,
                caller.clone(),
            )
        }
        Err(refusal) => return refused(id, refusal),
    };
    match result(&request, answer) {
        Ok(result) => {
            let reply = ModelOperationReply::Completed(OperationResponse {
                contract_version: CONTRACT_VERSION,
                request_id: request.request_id,
                result,
            });
            Json(reply).into_response()
        }
        Err(rejection) => error(StatusCode::BAD_GATEWAY, id, rejection, true),
    }
}

fn refused(id: Option<String>, refusal: Refusal) -> Response {
    let rejection = Rejection::new(refusal.code, refusal.message.clone());
    let mut response = error(refusal.status(), id, rejection, refusal.sent);
    refusal.advise(&mut response);
    response
}

fn endpoint(capability: Capability) -> Option<OpenAiGatewayEndpoint> {
    Some(match capability {
        Capability::ChatGeneration | Capability::ImageToText => {
            OpenAiGatewayEndpoint::ChatCompletions
        }
        Capability::TextEmbedding => OpenAiGatewayEndpoint::Embeddings,
        Capability::ImageGeneration => OpenAiGatewayEndpoint::ImagesGenerations,
        _ => return None,
    })
}

/// The request in OpenAI's form.
fn body(
    request: &OperationRequest,
    image_body: Option<Value>,
    limited: bool,
) -> Result<Value, Rejection> {
    if let OperationOptions::TextGeneration {
        sampling: Some(_), ..
    } = request.options
    {
        return Err(Rejection::invalid(
            "options.sampling is for local runtimes; a cloud provider takes none of it",
        ));
    }
    if request.capability == Capability::ImageGeneration {
        return image_request(request);
    }
    let mut body = match image_body {
        Some(body) => body,
        None => projection::provider_request(request)?,
    };
    if request.stream {
        body["stream"] = json!(true);
    }
    // The local vision projection has a limit of its own. The provider's
    // applies here.
    if request.capability == Capability::ImageToText && !limited {
        if let Some(body) = body.as_object_mut() {
            body.remove("max_tokens");
        }
    }
    Ok(body)
}

fn image_request(request: &OperationRequest) -> Result<Value, Rejection> {
    let OperationOptions::ImageGeneration {
        width,
        height,
        seed: None,
        steps: None,
        guidance: None,
        sampling_method: None,
        scheduler: None,
        strength: None,
    } = request.options
    else {
        return Err(Rejection::invalid(
            "a cloud provider's image model takes only options.width and options.height here",
        ));
    };
    if width == 0 || height == 0 {
        return Err(Rejection::invalid(
            "options.width and options.height must be at least 1",
        ));
    }
    match &request.input {
        OperationInput::Text { text } if !text.trim().is_empty() => Ok(json!({
            "model": request.model,
            "prompt": text,
            "size": format!("{width}x{height}"),
        })),
        _ => Err(Rejection::invalid("input.text must not be blank")),
    }
}

fn result(request: &OperationRequest, mut answer: Value) -> Result<OperationResult, Rejection> {
    if request.capability != Capability::ImageGeneration {
        return Ok(projection::result(request, answer, None)?);
    }
    match answer["data"][0]["b64_json"].take() {
        Value::String(image) if image.starts_with(PNG) => Ok(OperationResult::Image {
            png_base64: image,
            seed: None,
            kept_area: None,
        }),
        _ => Err(Rejection::new(
            ErrorCode::InvalidProviderResult,
            "the provider's answer holds no PNG image. POST /v1/images/generations gives its \
             answer as it is",
        )),
    }
}
