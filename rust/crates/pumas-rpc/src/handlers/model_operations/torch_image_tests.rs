//! Torch image editing: what a slot reports becomes the descriptor, an edit
//! reaches the sidecar whole, and what the model does not take is refused.
use super::super::tests::{json_body, operation, torch_audio_state, SPEECH_MODEL};
use super::super::{descriptors, CapabilityDescriptor};
use super::*;
use crate::server::AppState;
use axum::{
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::io::Cursor;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

fn png(width: u32, height: u32, colour: [u8; 3]) -> String {
    let image = image::RgbImage::from_pixel(width, height, image::Rgb(colour));
    let mut bytes = Cursor::new(Vec::new());
    image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    STANDARD.encode(bytes.into_inner())
}

/// What the sidecar reports for Z-Image: text, an image, and a mask.
fn every_kind() -> Value {
    json!({
        "accepts_text": true,
        "image": {"accepts_strength": true, "default_strength": 0.6},
        "mask": {"accepts_strength": true, "default_strength": 1.0},
    })
}

/// What it reports for an edit package that takes a reference and no mask.
fn reference_edit() -> Value {
    json!({
        "accepts_text": false,
        "image": {"accepts_strength": false, "default_strength": null},
    })
}

/// A served image model whose slot reports `facts`, and the generation
/// requests its sidecar saw. `refuse` answers them instead of an image.
async fn served(
    facts: Option<Value>,
    refuse: Option<Value>,
) -> (TempDir, Arc<AppState>, Arc<Mutex<Vec<Value>>>) {
    let mut slot = json!({
        "slot_id": "image", "model_name": SPEECH_MODEL, "model_path": "/fixture",
        "device": "cpu", "state": "ready", "model_type": "diffusers-image"
    });
    if let Some(facts) = facts {
        slot["image_generation"] = facts;
    }
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorded = seen.clone();
    let app = Router::new()
        .route(
            "/health",
            get(|| async {
                Json(json!({"status":"ok","protocol":3,"capabilities":["image_generation","image_sampling"]}))
            }),
        )
        .route(
            "/api/slots",
            get(move || {
                let slots = json!({"slots": [slot]});
                async move { Json(slots) }
            }),
        )
        .route(
            "/api/images/generate",
            post(move |Json(body): Json<Value>| {
                let side = |name: &str| body[name].as_u64().unwrap() as u32;
                let reply = match &refuse {
                    Some(detail) => (StatusCode::BAD_REQUEST, Json(json!({"detail": detail}))),
                    None => (
                        StatusCode::OK,
                        Json(json!({
                            "png_base64": png(side("width"), side("height"), [9, 9, 9]),
                            "seed": 7, "steps": 8, "guidance": 0.0,
                            "memory_policy": "cpu", "duration_seconds": 1.0
                        })),
                    ),
                };
                recorded.lock().unwrap().push(body);
                async move { reply }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (root, state) = torch_audio_state(&endpoint, "diffusion").await;
    (root, state, seen)
}

fn image_part(data: &str) -> Value {
    json!({"kind": "image", "encoding": "png", "data_base64": data})
}

fn mask_part(data: &str) -> Value {
    json!({"kind": "image", "encoding": "png", "data_base64": data, "role": "mask"})
}

/// An image request over `images`, or from text alone when there are none.
fn request(images: Vec<Value>, options: Value) -> Value {
    let mut parts = vec![json!({"kind": "text", "text": "a red door"})];
    let input = if images.is_empty() {
        parts.remove(0)
    } else {
        parts.extend(images);
        json!({"kind": "prompt", "parts": parts})
    };
    let mut all = json!({"kind": "image_generation", "width": 16, "height": 16});
    all.as_object_mut()
        .unwrap()
        .extend(options.as_object().unwrap().clone());
    json!({
        "contract_version": 1, "request_id": "edit-1", "model": "speech",
        "capability": "image_generation", "input": input, "output": "png_base64",
        "options": all,
    })
}

async fn image_descriptor(state: &AppState) -> CapabilityDescriptor {
    let snapshot = state.api.get_serving_status().await.unwrap().snapshot;
    descriptors(state, &snapshot.served_models[0])
        .await
        .into_iter()
        .find(|descriptor| descriptor.capability == Capability::ImageGeneration)
        .unwrap()
}

fn strength_bound(descriptor: &CapabilityDescriptor) -> Option<&OptionBound> {
    descriptor
        .option_bounds
        .iter()
        .find(|bound| matches!(bound.option, OptionName::Strength))
}

#[tokio::test]
async fn the_descriptor_follows_what_the_slot_reports() {
    let (_root, state, _) = served(Some(every_kind()), None).await;
    let descriptor = image_descriptor(&state).await;
    assert!(descriptor.availability.available());
    assert_eq!(
        descriptor.input_modalities,
        [Modality::Text, Modality::Image]
    );
    assert_eq!(
        descriptor.input_formats,
        [InputFormat::Text, InputFormat::Prompt]
    );
    assert_eq!(descriptor.image_roles, [ImageRole::Mask]);
    // The two kinds of edit have different defaults, so none is claimed.
    let strength = strength_bound(&descriptor).unwrap();
    assert_eq!(
        (strength.minimum, strength.maximum, strength.default),
        (0., 1., None)
    );

    // Each option has one bound: width and height are the output's.
    let bounds = &descriptor.option_bounds;
    let options: Vec<_> = bounds
        .iter()
        .map(|bound| serde_json::to_string(&bound.option).unwrap())
        .collect();
    let distinct: std::collections::BTreeSet<_> = options.iter().collect();
    assert_eq!(distinct.len(), options.len(), "{options:?}");

    let (_root, state, _) = served(Some(reference_edit()), None).await;
    let descriptor = image_descriptor(&state).await;
    assert!(descriptor.availability.available());
    assert_eq!(descriptor.input_formats, [InputFormat::Prompt]);
    assert!(descriptor.image_roles.is_empty());
    assert!(strength_bound(&descriptor).is_none());
}

#[test]
fn a_strength_default_is_reported_when_every_edit_that_takes_one_shares_it() {
    let kind = |accepts_strength, default_strength| {
        Some(ImageEditFacts {
            accepts_strength,
            default_strength,
        })
    };
    for (image, mask, expected) in [
        (None, kind(true, Some(1.0)), Some(1.0)),
        (kind(false, None), kind(true, Some(0.6)), Some(0.6)),
        (kind(true, Some(0.6)), kind(true, Some(0.6)), Some(0.6)),
        (kind(true, Some(0.6)), kind(true, Some(1.0)), None),
        (kind(true, None), kind(true, Some(1.0)), None),
    ] {
        let facts = ImageGenerationFacts {
            accepts_text: true,
            image,
            mask,
        };
        let bounds = edit_bounds(Some(&facts));
        let strength = bounds
            .iter()
            .find(|b| matches!(b.option, OptionName::Strength));
        assert_eq!(strength.unwrap().default, expected, "{facts:?}");
    }
}

#[tokio::test]
async fn an_older_sidecar_that_reports_nothing_stays_text_only() {
    let (_root, state, seen) = served(None, None).await;
    let descriptor = image_descriptor(&state).await;
    assert!(descriptor.availability.available());
    assert_eq!(descriptor.input_modalities, [Modality::Text]);
    assert_eq!(descriptor.input_formats, [InputFormat::Text]);
    assert!(descriptor.image_roles.is_empty() && strength_bound(&descriptor).is_none());

    let refused = operation(
        state.clone(),
        request(vec![image_part(&png(16, 16, [1, 2, 3]))], json!({})),
    )
    .await;
    assert!(refused.status().is_client_error());
    assert!(seen.lock().unwrap().is_empty());
    let response = operation(state, request(vec![], json!({"seed": 7}))).await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_text_request_sends_the_sidecar_what_it_did_before_edits() {
    let (_root, state, seen) = served(Some(every_kind()), None).await;
    let response = operation(state, request(vec![], json!({"seed": 7}))).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        seen.lock().unwrap()[0],
        json!({
            "model_id": SPEECH_MODEL, "prompt": "a red door", "width": 16, "height": 16, "seed": 7
        })
    );
}

/// Steps and guidance the request states reach the pipeline, over the
/// model's saved ones, and the descriptor offers them.
#[tokio::test]
async fn stated_steps_and_guidance_reach_the_sidecar() {
    let (_root, state, seen) = served(Some(every_kind()), None).await;
    let descriptor = image_descriptor(&state).await;
    let minimum = |option: OptionName| {
        descriptor
            .option_bounds
            .iter()
            .find(|bound| bound.option == option)
            .map(|bound| bound.minimum)
    };
    assert_eq!(minimum(OptionName::Steps), Some(1.));
    assert_eq!(minimum(OptionName::Guidance), Some(0.));

    for images in [vec![], vec![image_part(&png(16, 16, [1, 2, 3]))]] {
        let stated = json!({"steps": 8, "guidance": 1.5});
        let response = operation(state.clone(), request(images, stated)).await;
        let status = response.status();
        let body = json_body(response).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let sent = seen.lock().unwrap().pop().unwrap();
        assert_eq!(
            (&sent["steps"], &sent["guidance"]),
            (&json!(8), &json!(1.5))
        );
    }
}

#[tokio::test]
async fn a_stated_option_the_pipeline_lacks_is_refused_with_what_to_change() {
    let detail = json!({"code": "unsupported_option", "option": "guidance"});
    let (_root, state, _) = served(Some(every_kind()), Some(detail)).await;
    let stated = request(vec![], json!({"guidance": 1.5}));
    let body = json_body(operation(state, stated).await).await;
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.contains("omit guidance"), "{body}");
}

#[tokio::test]
async fn an_edit_reaches_the_sidecar_with_its_mask_and_strength() {
    let (_root, state, seen) = served(Some(every_kind()), None).await;
    let source = png(32, 16, [1, 2, 3]);
    let mask = png(32, 16, [255; 3]);
    let edit = request(
        vec![image_part(&source), mask_part(&mask)],
        json!({"strength": 0.5}),
    );
    let response = operation(state.clone(), edit).await;
    let status = response.status();
    let body = json_body(response).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let unmasked = request(vec![image_part(&source)], json!({}));
    assert_eq!(operation(state, unmasked).await.status(), StatusCode::OK);

    let seen = seen.lock().unwrap();
    let part = |data: &str| json!({"encoding": "png", "data_base64": data});
    assert_eq!(seen[0]["prompt"], "a red door");
    assert_eq!(seen[0]["image"], part(&source));
    assert_eq!(seen[0]["mask"], part(&mask));
    assert_eq!(seen[0]["strength"], 0.5);
    // What the request leaves out is left to the pipeline.
    assert_eq!(seen[1]["image"], part(&source));
    assert!(seen[1].get("mask").is_none() && seen[1].get("strength").is_none());
}

#[tokio::test]
async fn an_edit_the_model_does_not_take_is_refused_with_its_reason() {
    let source = png(16, 16, [1, 2, 3]);
    let white = png(16, 16, [255; 3]);
    let mask_only = json!({
        "accepts_text": false, "mask": {"accepts_strength": true, "default_strength": 1.0}
    });
    for (facts, images, options, reason) in [
        (
            reference_edit(),
            vec![image_part(&source), mask_part(&white)],
            json!({}),
            "mask",
        ),
        (
            reference_edit(),
            vec![image_part(&source)],
            json!({"strength": 0.5}),
            "as a reference, which has no strength",
        ),
        (
            reference_edit(),
            vec![],
            json!({}),
            "makes none from text alone",
        ),
        (
            mask_only,
            vec![image_part(&source)],
            json!({}),
            "only where a mask marks it",
        ),
        (
            every_kind(),
            vec![],
            json!({"strength": 0.5}),
            "send an image or omit it",
        ),
        (
            every_kind(),
            vec![image_part(&source)],
            json!({"strength": 1.5}),
            "from 0 to 1",
        ),
        // The shared checks: a mask of another size, and one that marks nothing.
        (
            every_kind(),
            vec![image_part(&source), mask_part(&png(8, 8, [255; 3]))],
            json!({}),
            "the size of the image it applies to",
        ),
        (
            every_kind(),
            vec![image_part(&source), mask_part(&png(16, 16, [127; 3]))],
            json!({}),
            "marks nothing to change",
        ),
        (
            every_kind(),
            vec![image_part(&source)],
            json!({"scheduler": "euler"}),
            "offers no sampling_method or scheduler choice",
        ),
        (
            every_kind(),
            vec![],
            json!({"steps": 0}),
            "options.steps must be at least 1",
        ),
        (
            every_kind(),
            vec![],
            json!({"guidance": -1.0}),
            "options.guidance must be",
        ),
    ] {
        let (_root, state, seen) = served(Some(facts), None).await;
        let response = operation(state, request(images, options)).await;
        let status = response.status();
        let body = json_body(response).await;
        assert!(status.is_client_error(), "{status} {body}");
        assert_eq!(body["error"]["outcome"], "not_admitted", "{body}");
        let message = body["error"]["message"].as_str().unwrap();
        assert!(message.contains(reason), "{reason}: {message}");
        assert!(seen.lock().unwrap().is_empty(), "{reason}");
    }
}

#[tokio::test]
async fn a_refusal_the_sidecar_finds_keeps_its_reason_and_not_its_text() {
    let detail = json!({"code": "strength_too_low", "message": "/srv/x", "steps": 8});
    let (_root, state, _) = served(Some(every_kind()), Some(detail)).await;
    let edit = request(
        vec![image_part(&png(16, 16, [1, 2, 3]))],
        json!({"strength": 0.01}),
    );
    let body = json_body(operation(state, edit).await).await;
    let message = body["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("none of the model's 8 inference steps"),
        "{body}"
    );
    assert!(!body.to_string().contains("/srv/x"));
}

/// The sidecar answers with a picture that is grey all over. What the mask
/// keeps comes back as the source's own pixels.
#[tokio::test]
async fn an_edit_keeps_the_sources_pixels_outside_its_mask() {
    let (_root, state, _) = served(Some(every_kind()), None).await;
    let source = png(16, 16, [200, 30, 40]);
    let mut half = image::GrayImage::new(16, 16);
    half.enumerate_pixels_mut()
        .filter(|(x, _, _)| *x >= 8)
        .for_each(|(_, _, pixel)| pixel.0 = [255]);
    let mut mask = Cursor::new(Vec::new());
    half.write_to(&mut mask, image::ImageFormat::Png).unwrap();
    let mask = STANDARD.encode(mask.into_inner());

    let edit = request(vec![image_part(&source), mask_part(&mask)], json!({}));
    let body = json_body(operation(state.clone(), edit).await).await;
    let result = &body["result"];
    assert_eq!(result["kept_area"], json!({"state": "exact"}), "{body}");
    let answer = STANDARD
        .decode(result["png_base64"].as_str().unwrap())
        .unwrap();
    let answer = image::load_from_memory(&answer).unwrap().into_rgb8();
    for (x, _, pixel) in answer.enumerate_pixels() {
        match x {
            0..8 => assert_eq!(pixel.0, [200, 30, 40]),
            11.. => assert_eq!(pixel.0, [9, 9, 9]),
            _ => {}
        }
    }

    // Without a mask nothing is kept, and the answer is what it was.
    let edit = request(vec![image_part(&source)], json!({}));
    let body = json_body(operation(state, edit).await).await;
    assert_eq!(
        body["result"],
        json!({"kind": "image", "png_base64": png(16, 16, [9, 9, 9]), "seed": 7})
    );
}
