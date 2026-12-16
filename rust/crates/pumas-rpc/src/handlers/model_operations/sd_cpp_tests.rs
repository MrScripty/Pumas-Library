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
                steps: None,
                guidance: None,
                sampling_method: None,
                scheduler: None,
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
                sampling_method: None,
                scheduler: None,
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
                sampling_method: None,
                scheduler: None,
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
                steps: None,
                guidance: None,
                sampling_method: None,
                scheduler: None,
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

/// MiniMax-H3-Image as upstream's `minimax-h3-image` recipe declares it: a
/// six-step fixed sigma schedule, reference-image editing, and the build's
/// samplers and schedulers.
fn minimax_h3_image() -> ServedFacts {
    facts(
        serde_json::json!({
            "id": "minimax-h3-image",
            "size_multiple": 32,
            "slots": [
                {"id": "diffusion_model", "required": true},
                {"id": "llm", "required": true},
                {"id": "llm_vision", "required": false},
                {"id": "embeddings_connectors", "required": false},
                {"id": "vae", "required": true}
            ],
            "effective_features": {"ref_images": true},
            "defaults": {
                "sampling_method": "euler", "cfg_scale": 1, "steps": 6,
                "width": 1024, "height": 1024,
                "custom_sigmas": [1.0, 0.9675, 0.8875, 0.75, 0.5328, 0.232, 0.0]
            }
        }),
        serde_json::json!({
            "supported_modes": ["img_gen"],
            "features_by_mode": {"img_gen": {"ref_images": true}},
            "samplers": ["euler", "euler_a", "lcm", "dpm++2m"],
            "schedulers": ["discrete", "karras", "simple", "lcm"],
            "limits": {"min_width": 64, "max_width": 4096, "min_height": 64, "max_height": 4096}
        }),
        false,
    )
}

fn image_options(
    steps: Option<u32>,
    sampling_method: Option<&str>,
    scheduler: Option<&str>,
) -> OperationOptions {
    OperationOptions::ImageGeneration {
        width: 1024,
        height: 1024,
        seed: Some(1),
        steps,
        guidance: None,
        sampling_method: sampling_method.map(str::to_owned),
        scheduler: scheduler.map(str::to_owned),
    }
}

fn image_request(options: OperationOptions) -> OperationRequest {
    request(Capability::ImageGeneration, edit_prompt(), options)
}

#[test]
fn the_runtime_reports_its_samplers_and_schedulers_with_the_models_defaults() {
    let facts = minimax_h3_image();
    let offered = choices(&facts, Capability::ImageGeneration);
    assert_eq!(offered.len(), 2);
    assert_eq!(offered[0].option, ChoiceOptionName::SamplingMethod);
    assert_eq!(offered[0].values, ["euler", "euler_a", "lcm", "dpm++2m"]);
    assert_eq!(offered[0].default.as_deref(), Some("euler"));
    assert_eq!(offered[1].option, ChoiceOptionName::Scheduler);
    assert_eq!(offered[1].default, None);
    let bounds = image_bounds(&facts);
    let default = |name: &str| {
        bounds
            .iter()
            .find(|bound| serde_json::to_value(&bound.option).unwrap() == name)
            .and_then(|bound| bound.default)
    };
    // The fixed schedule's six steps and the recipe's guidance.
    assert_eq!(default("steps"), Some(6.));
    assert_eq!(default("guidance"), Some(1.));
    // A build that reports none offers no choice.
    assert!(choices(&klein(), Capability::ImageGeneration).is_empty());
}

#[test]
fn a_sampler_choice_keeps_the_fixed_schedule_and_a_scheduler_replaces_it() {
    let facts = minimax_h3_image();
    let lcm = prepare(
        &image_request(image_options(None, Some("lcm"), None)),
        &facts,
        || 0,
    )
    .unwrap();
    let body = job_body(&lcm);
    assert_eq!(body["sample_params"]["sample_method"], "lcm");
    assert!(body["sample_params"].get("custom_sigmas").is_none());
    assert!(body["sample_params"].get("scheduler").is_none());
    // The recipe's own step count keeps its schedule too.
    let six = prepare(
        &image_request(image_options(Some(6), None, None)),
        &facts,
        || 0,
    )
    .unwrap();
    assert!(!six.generated_schedule);
    for options in [
        image_options(None, Some("euler"), Some("karras")),
        image_options(Some(12), None, None),
    ] {
        let prepared = prepare(&image_request(options), &facts, || 0).unwrap();
        let body = job_body(&prepared);
        assert_eq!(
            body["sample_params"]["custom_sigmas"],
            serde_json::json!([])
        );
    }
    // Without a fixed schedule a scheduler is just passed on.
    let mut generated = facts.clone();
    generated.recipe.defaults.remove("custom_sigmas");
    let karras = prepare(
        &image_request(image_options(Some(20), None, Some("karras"))),
        &generated,
        || 0,
    )
    .unwrap();
    let body = job_body(&karras);
    assert_eq!(body["sample_params"]["scheduler"], "karras");
    assert_eq!(body["sample_params"]["sample_steps"], 20);
    assert!(body["sample_params"].get("custom_sigmas").is_none());
}

#[test]
fn unknown_samplers_and_schedulers_are_refused_with_the_offered_list() {
    let facts = minimax_h3_image();
    let refusal = |options: OperationOptions, facts: &ServedFacts| {
        prepare(&image_request(options), facts, || 0)
            .unwrap_err()
            .message
    };
    let message = refusal(image_options(None, Some("ddpm"), None), &facts);
    assert!(
        message.contains(
            "\"ddpm\" is not offered by this runtime; use one of euler, euler_a, lcm, dpm++2m"
        ),
        "{message}"
    );
    let message = refusal(image_options(None, None, Some("cosine")), &facts);
    assert!(
        message.contains("discrete, karras, simple, lcm"),
        "{message}"
    );
    let message = refusal(image_options(None, Some("lcm"), None), &klein());
    assert!(
        message.contains("reports no sampling_method values"),
        "{message}"
    );
    let message = refusal(image_options(Some(0), None, None), &facts);
    assert!(message.contains("steps must be at least 1"), "{message}");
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
