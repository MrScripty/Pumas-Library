use super::*;
use crate::sd_cpp_runtime::{Capabilities, Recipe};

fn facts(recipe: serde_json::Value, capabilities: serde_json::Value, audio: bool) -> ServedFacts {
    ServedFacts {
        endpoint: "http://127.0.0.1:20180".into(),
        key: "key".into(),
        recipe: serde_json::from_value::<Recipe>(recipe).unwrap(),
        capabilities: serde_json::from_value::<Capabilities>(capabilities).unwrap(),
        audio,
    }
}

/// FLUX.3 Image Klein as the runtime declares it: text-to-image plus editing.
fn klein() -> ServedFacts {
    facts(
        serde_json::json!({
            "id": "flux3-klein",
            "size_multiple": 16,
            "effective_features": {"ref_images": true, "flow_shift": true},
            "defaults": {"width": 1024, "height": 1024, "steps": 16}
        }),
        serde_json::json!({
            "supported_modes": ["img_gen"],
            "features_by_mode": {"img_gen": {"ref_images": true}},
            "limits": {"min_width": 64, "max_width": 4096, "min_height": 64, "max_height": 4096}
        }),
        false,
    )
}

/// LTX-2.5 with its audio VAE declared.
fn ltx() -> ServedFacts {
    facts(
        serde_json::json!({
            "id": "ltx25-dev",
            "size_multiple": 32,
            "video_constraints": {"frame_step": 8, "frame_offset": 1},
            "effective_features": {"init_image": true, "end_image": true},
            "defaults": {"fps": 24, "video_frames": 33, "width": 768, "height": 512}
        }),
        serde_json::json!({
            "supported_modes": ["vid_gen"],
            "features_by_mode": {"vid_gen": {"init_image": true, "end_image": true}},
            "limits": {"min_width": 64, "max_width": 4096}
        }),
        true,
    )
}

fn request(
    capability: Capability,
    input: OperationInput,
    options: OperationOptions,
) -> OperationRequest {
    OperationRequest {
        contract_version: CONTRACT_VERSION,
        request_id: "r:1".into(),
        model: "m".into(),
        profile: None,
        capability,
        input,
        output: if capability == Capability::VideoGeneration {
            OutputFormat::VideoArtifact
        } else {
            OutputFormat::PngBase64
        },
        options,
        stream: false,
    }
}

fn edit_prompt() -> OperationInput {
    OperationInput::Prompt {
        parts: vec![
            ContentPart::Text {
                text: "make the sky orange".into(),
            },
            ContentPart::Image {
                encoding: ImageEncoding::Png,
                data_base64: "iVBORw0KGgo=".into(),
            },
        ],
    }
}

#[test]
fn modalities_follow_the_runtime_declaration() {
    assert_eq!(
        modalities(&klein()),
        (vec![Modality::Text, Modality::Image], vec![Modality::Image])
    );
    assert_eq!(
        modalities(&ltx()),
        (
            vec![Modality::Text, Modality::Image],
            vec![Modality::Video, Modality::Audio]
        )
    );
    let mut silent = ltx();
    silent.audio = false;
    assert_eq!(modalities(&silent).1, vec![Modality::Video]);
    assert!(supports(&klein(), Capability::ImageGeneration));
    assert!(!supports(&klein(), Capability::VideoGeneration));
}

#[test]
fn an_edit_is_an_image_generation_with_a_reference_image() {
    let prepared = prepare(
        &request(
            Capability::ImageGeneration,
            edit_prompt(),
            OperationOptions::ImageGeneration {
                width: 1024,
                height: 1024,
                seed: Some(7),
            },
        ),
        &klein(),
        || unreachable!(),
    )
    .unwrap();
    let body = job_body(&prepared);
    assert_eq!(body["prompt"], "make the sky orange");
    assert_eq!(body["seed"], 7);
    assert_eq!(body["ref_images"][0], "data:image/png;base64,iVBORw0KGgo=");
    assert_eq!(body["output_format"], "png");
    assert!(body.get("sample_params").is_none());
}

#[test]
fn image_to_video_sends_the_start_frame_and_the_declared_rate() {
    let prepared = prepare(
        &request(
            Capability::VideoGeneration,
            edit_prompt(),
            OperationOptions::VideoGeneration {
                width: 768,
                height: 512,
                frames: 41,
                fps: None,
                seed: None,
                steps: Some(8),
                guidance: Some(1.0),
            },
        ),
        &ltx(),
        || 42,
    )
    .unwrap();
    let body = job_body(&prepared);
    assert_eq!(body["init_image"], "data:image/png;base64,iVBORw0KGgo=");
    assert_eq!(body["fps"], 24);
    assert_eq!(body["video_frames"], 41);
    assert_eq!(body["seed"], 42);
    assert_eq!(body["output_format"], "webm");
    assert_eq!(body["sample_params"]["sample_steps"], 8);
    assert_eq!(body["sample_params"]["guidance"]["txt_cfg"], 1.0);
}

#[test]
fn requests_the_runtime_does_not_declare_are_refused_with_the_reason() {
    let video = |width, frames| {
        request(
            Capability::VideoGeneration,
            OperationInput::Text {
                text: "a cat".into(),
            },
            OperationOptions::VideoGeneration {
                width,
                height: 512,
                frames,
                fps: Some(24),
                seed: None,
                steps: None,
                guidance: None,
            },
        )
    };
    let wrong_size = prepare(&video(770, 33), &ltx(), || 0).unwrap_err();
    assert!(
        wrong_size.message.contains("multiples of 32"),
        "{}",
        wrong_size.message
    );
    let wrong_frames = prepare(&video(768, 32), &ltx(), || 0).unwrap_err();
    assert!(
        wrong_frames.message.contains("1 more than a multiple of 8"),
        "{}",
        wrong_frames.message
    );
    let too_large = prepare(&video(8192, 33), &ltx(), || 0).unwrap_err();
    assert_eq!(too_large.code, ErrorCode::RequestLimit);
    // A model whose runtime takes no reference image refuses one.
    let mut text_only = klein();
    text_only
        .recipe
        .effective_features
        .insert("ref_images".into(), false);
    let refused = prepare(
        &request(
            Capability::ImageGeneration,
            edit_prompt(),
            OperationOptions::ImageGeneration {
                width: 1024,
                height: 1024,
                seed: None,
            },
        ),
        &text_only,
        || 0,
    )
    .unwrap_err();
    assert_eq!(refused.code, ErrorCode::UnsupportedModality);
    // The image model does not generate video.
    let wrong_mode = prepare(&video(768, 33), &klein(), || 0).unwrap_err();
    assert_eq!(wrong_mode.code, ErrorCode::CapabilityUnavailable);
}

#[test]
fn bounds_report_the_declared_alignment_and_defaults() {
    let bounds = video_bounds(&ltx());
    let frames = bounds
        .iter()
        .find(|bound| matches!(bound.option, OptionName::Frames))
        .unwrap();
    assert_eq!(frames.multiple_of, Some(8.));
    assert_eq!(frames.offset, Some(1.));
    assert_eq!(frames.default, Some(33.));
    let width = bounds
        .iter()
        .find(|bound| matches!(bound.option, OptionName::Width))
        .unwrap();
    assert_eq!((width.multiple_of, width.default), (Some(32.), Some(768.)));
    assert!(image_bounds(&klein())
        .iter()
        .any(|bound| matches!(bound.option, OptionName::ImageBytes)));
}

#[test]
fn bounds_add_no_limit_the_runtime_did_not_declare() {
    // No frame offset: the smallest legal count is one frame step.
    let stepped = facts(
        serde_json::json!({
            "id": "wan",
            "size_multiple": 16,
            "video_constraints": {"frame_step": 4}
        }),
        serde_json::json!({"supported_modes": ["vid_gen"]}),
        false,
    );
    let bounds = video_bounds(&stepped);
    let bound = |option: OptionName| {
        bounds
            .iter()
            .find(|bound| std::mem::discriminant(&bound.option) == std::mem::discriminant(&option))
            .unwrap()
    };
    let frames = bound(OptionName::Frames);
    assert_eq!((frames.minimum, frames.offset), (4., None));
    // Without a declared size limit, and for frames, rate, steps and
    // guidance, Pumas sets no ceiling of its own.
    for option in [
        OptionName::Width,
        OptionName::Frames,
        OptionName::Fps,
        OptionName::Steps,
        OptionName::Guidance,
    ] {
        assert_eq!(bound(option).maximum, f64::from(u32::MAX));
    }
    // A declared limit is reported as is.
    let declared = video_bounds(&ltx());
    let width = declared
        .iter()
        .find(|bound| matches!(bound.option, OptionName::Width))
        .unwrap();
    assert_eq!((width.minimum, width.maximum), (64., 4096.));
}
