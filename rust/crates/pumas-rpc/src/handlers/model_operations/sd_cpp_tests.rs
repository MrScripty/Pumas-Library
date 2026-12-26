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
            "effective_features": {
                "img2img": true, "mask_image": true, "ref_images": true, "flow_shift": true
            },
            "defaults": {"width": 1024, "height": 1024, "steps": 16}
        }),
        serde_json::json!({
            "supported_modes": ["img_gen"],
            "features_by_mode": {"img_gen": {
                "init_image": true, "mask_image": true, "ref_images": true
            }},
            "defaults_by_mode": {"img_gen": {"strength": null}},
            "limits": {"min_width": 64, "max_width": 4096, "min_height": 64, "max_height": 4096}
        }),
        false,
    )
}

/// FLUX.1 Fill as the runtime declares it: an inpainting model that starts
/// from a source image and a mask and takes no reference images.
fn flux1_fill() -> ServedFacts {
    facts(
        serde_json::json!({
            "id": "flux1-fill",
            "size_multiple": 16,
            "effective_features": {"img2img": true, "mask_image": true, "distilled_guidance": true},
            "defaults": {"width": 1024, "height": 1024, "steps": 20, "strength": 1.0}
        }),
        serde_json::json!({
            "supported_modes": ["img_gen"],
            "features_by_mode": {"img_gen": {
                "init_image": true, "mask_image": true, "ref_images": false
            }},
            "defaults_by_mode": {"img_gen": {"strength": null}},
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
                role: None,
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
                strength: None,
            },
        ),
        &klein(),
        &[],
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

const SOURCE: &str = "data:image/png;base64,iVBORw0KGgo=";
const MASK: &str = "data:image/png;base64,bWFzaw==";

fn masked_prompt() -> OperationInput {
    let OperationInput::Prompt { mut parts } = edit_prompt() else {
        unreachable!("the edit is a prompt")
    };
    parts.push(ContentPart::Image {
        encoding: ImageEncoding::Png,
        data_base64: "bWFzaw==".into(),
        role: Some(ImageRole::Mask),
    });
    OperationInput::Prompt { parts }
}

fn edit_with(
    facts: &ServedFacts,
    input: OperationInput,
    strength: Option<f64>,
) -> Result<serde_json::Value, Rejection> {
    let mut options = image_options(None, None, None);
    if let OperationOptions::ImageGeneration {
        strength: value, ..
    } = &mut options
    {
        *value = strength;
    }
    prepare(
        &request(Capability::ImageGeneration, input, options),
        facts,
        &[],
        || unreachable!("the request states its seed"),
    )
    .map(|prepared| job_body(&prepared))
}

#[test]
fn an_edit_without_a_mask_sends_what_it_did_before_masks() {
    assert_eq!(
        edit_with(&klein(), edit_prompt(), None).unwrap(),
        serde_json::json!({
            "prompt": "make the sky orange", "width": 1024, "height": 1024, "seed": 1,
            "preview": "none", "batch_count": 1, "output_format": "png", "ref_images": [SOURCE]
        })
    );
    assert_eq!(
        edit_with(
            &klein(),
            OperationInput::Text {
                text: "a fox".into()
            },
            None
        )
        .unwrap(),
        serde_json::json!({
            "prompt": "a fox", "width": 1024, "height": 1024, "seed": 1,
            "preview": "none", "batch_count": 1, "output_format": "png", "ref_images": []
        })
    );
}

#[test]
fn a_masked_edit_starts_from_the_source_and_references_it_where_the_model_does() {
    let body = edit_with(&klein(), masked_prompt(), None).unwrap();
    assert_eq!(body["init_image"], SOURCE);
    assert_eq!(body["mask_image"], MASK);
    assert_eq!(body["ref_images"], serde_json::json!([SOURCE]));
    // The runtime's own strength applies unless the caller states one.
    assert!(body.get("strength").is_none());
    let body = edit_with(&klein(), masked_prompt(), Some(1.0)).unwrap();
    assert_eq!(body["strength"], 1.0);
    // An inpainting model takes the source and mask only.
    let body = edit_with(&flux1_fill(), masked_prompt(), None).unwrap();
    assert_eq!(body["init_image"], SOURCE);
    assert_eq!(body["mask_image"], MASK);
    assert_eq!(body["ref_images"], serde_json::json!([]));
    // Without a mask it is a plain image-to-image generation.
    let body = edit_with(&flux1_fill(), edit_prompt(), Some(0.5)).unwrap();
    assert_eq!(body["init_image"], SOURCE);
    assert!(body.get("mask_image").is_none());
    assert_eq!(body["strength"], 0.5);
}

#[tokio::test]
async fn a_masked_request_has_its_mask_checked_against_its_image() {
    const RED_BLUE: &[u8] = include_bytes!("../../../tests/fixtures/image-text/red-blue.png");
    let image = (ImageEncoding::Png, STANDARD.encode(RED_BLUE));
    let request = request(
        Capability::ImageGeneration,
        masked_prompt(),
        image_options(None, None, None),
    );
    let prepared = prepare(&request, &klein(), &[], || 0).unwrap();
    let size = (prepared.width, prepared.height);
    // Without its mask the image passes; red and blue are both darker than
    // half brightness, so as a mask it marks nothing.
    check_images(Some(image.clone()), None, size).await.unwrap();
    let refused = check_images(Some(image.clone()), Some(image), size)
        .await
        .unwrap_err();
    assert!(
        refused.message.contains("marks nothing to change"),
        "{}",
        refused.message
    );
}

#[test]
fn image_input_and_the_mask_role_follow_the_runtime_declaration() {
    let image = Capability::ImageGeneration;
    for facts in [klein(), flux1_fill()] {
        assert!(accepts_image(&facts, image));
        assert_eq!(image_roles(&facts, image), [ImageRole::Mask]);
        assert_eq!(modalities(&facts).0, [Modality::Text, Modality::Image]);
    }
    assert!(image_roles(&ltx(), Capability::VideoGeneration).is_empty());
    let strength = |facts: &ServedFacts| {
        image_bounds(facts)
            .into_iter()
            .find(|bound| matches!(bound.option, OptionName::Strength))
            .map(|bound| (bound.minimum, bound.maximum, bound.default))
    };
    // The runtime does not say what it uses when no recipe default is set.
    assert_eq!(strength(&klein()), Some((0., 1., None)));
    assert_eq!(strength(&flux1_fill()), Some((0., 1., Some(1.0))));
    // Both the recipe and the loaded model must offer the source and mask.
    type Withdraw = fn(&mut ServedFacts);
    let withdrawals: [Withdraw; 4] = [
        |facts| {
            facts.recipe.effective_features.remove("img2img");
        },
        |facts| {
            facts.recipe.effective_features.remove("mask_image");
        },
        |facts| {
            let features = facts.capabilities.features_by_mode.get_mut("img_gen");
            features.unwrap().remove("init_image");
        },
        |facts| {
            let features = facts.capabilities.features_by_mode.get_mut("img_gen");
            features.unwrap().remove("mask_image");
        },
    ];
    for withdraw in withdrawals {
        let (mut reference, mut inpainting) = (klein(), flux1_fill());
        withdraw(&mut reference);
        withdraw(&mut inpainting);
        assert!(accepts_image(&reference, image));
        assert!(!accepts_image(&inpainting, image));
        for facts in [reference, inpainting] {
            assert!(image_roles(&facts, image).is_empty());
            assert_eq!(strength(&facts), None);
            let refused = edit_with(&facts, masked_prompt(), None).unwrap_err();
            assert_eq!(refused.code, ErrorCode::UnsupportedModality);
        }
    }
}

#[test]
fn a_strength_the_runtime_would_ignore_is_refused_with_the_reason() {
    let text = || OperationInput::Text {
        text: "a fox".into(),
    };
    let mut reference_only = klein();
    reference_only.recipe.effective_features.remove("img2img");
    for (facts, input, strength, reason) in [
        (
            klein(),
            masked_prompt(),
            1.5,
            "a number from 0 to 1; got 1.5",
        ),
        (klein(), masked_prompt(), -0.1, "a number from 0 to 1"),
        (klein(), masked_prompt(), f64::NAN, "a number from 0 to 1"),
        (klein(), text(), 0.5, "send an image or omit it"),
        (
            klein(),
            edit_prompt(),
            0.5,
            "as a reference, which has no strength",
        ),
        (
            reference_only,
            edit_prompt(),
            0.5,
            "does not start from a source image",
        ),
    ] {
        let refused = edit_with(&facts, input, Some(strength)).unwrap_err();
        assert_eq!(refused.code, ErrorCode::InvalidRequest);
        assert!(refused.message.contains(reason), "{}", refused.message);
    }
}

#[test]
fn saved_settings_fill_what_the_request_leaves_out() {
    use pumas_library::models::InferenceParamSchema;
    let saved: Vec<InferenceParamSchema> = serde_json::from_value(serde_json::json!([
        {"key": "seed", "label": "Seed", "param_type": "Integer", "default": 11},
        {"key": "num_inference_steps", "label": "Inference Steps", "param_type": "Integer", "default": 4},
        {"key": "guidance_scale", "label": "Guidance Scale", "param_type": "Number", "default": 1.5}
    ]))
    .unwrap();
    let request = |seed| {
        request(
            Capability::ImageGeneration,
            OperationInput::Text {
                text: "a fox".into(),
            },
            OperationOptions::ImageGeneration {
                width: 1024,
                height: 1024,
                seed,
                steps: None,
                guidance: None,
                sampling_method: None,
                scheduler: None,
                strength: None,
            },
        )
    };
    let prepared = prepare(&request(None), &klein(), &saved, || unreachable!()).unwrap();
    assert_eq!(prepared.seed, 11);
    assert_eq!(prepared.steps, Some(4));
    assert_eq!(prepared.guidance, Some(1.5));
    // A stated option wins over the saved one.
    let prepared = prepare(&request(Some(3)), &klein(), &saved, || unreachable!()).unwrap();
    assert_eq!(prepared.seed, 3);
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
        &[],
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
    let wrong_size = prepare(&video(770, 33), &ltx(), &[], || 0).unwrap_err();
    assert!(
        wrong_size.message.contains("multiples of 32"),
        "{}",
        wrong_size.message
    );
    let wrong_frames = prepare(&video(768, 32), &ltx(), &[], || 0).unwrap_err();
    assert!(
        wrong_frames.message.contains("1 more than a multiple of 8"),
        "{}",
        wrong_frames.message
    );
    let too_large = prepare(&video(8192, 33), &ltx(), &[], || 0).unwrap_err();
    assert_eq!(too_large.code, ErrorCode::RequestLimit);
    // A model whose runtime takes no reference image refuses one.
    let mut text_only = klein();
    text_only
        .recipe
        .effective_features
        .insert("ref_images".into(), false);
    text_only
        .recipe
        .effective_features
        .insert("mask_image".into(), false);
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
                strength: None,
            },
        ),
        &text_only,
        &[],
        || 0,
    )
    .unwrap_err();
    assert_eq!(refused.code, ErrorCode::UnsupportedModality);
    // The image model does not generate video.
    let wrong_mode = prepare(&video(768, 33), &klein(), &[], || 0).unwrap_err();
    assert_eq!(wrong_mode.code, ErrorCode::CapabilityUnavailable);
}

#[test]
fn an_option_is_described_once_with_the_size_of_the_output() {
    for bounds in [image_bounds(&klein()), video_bounds(&ltx())] {
        for (index, bound) in bounds.iter().enumerate() {
            assert!(
                bounds[..index]
                    .iter()
                    .all(|other| other.option != bound.option),
                "{:?} is listed twice",
                bound.option
            );
        }
    }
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
        strength: None,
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
            .find(|bound| serde_json::to_value(bound.option).unwrap() == name)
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
        &[],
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
        &[],
        || 0,
    )
    .unwrap();
    assert!(!six.generated_schedule);
    for options in [
        image_options(None, Some("euler"), Some("karras")),
        image_options(Some(12), None, None),
    ] {
        let prepared = prepare(&image_request(options), &facts, &[], || 0).unwrap();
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
        &[],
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
        prepare(&image_request(options), facts, &[], || 0)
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

/// A loopback `sd-server` whose image job answers `job` at every poll and
/// that records the jobs it is asked to cancel.
async fn job_runtime(job: serde_json::Value) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
    use axum::{extract::Path, routing::get, routing::post, Json, Router};
    let cancels = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = cancels.clone();
    let app = Router::new()
        .route(
            "/sdcpp/v1/img_gen",
            post(|| async { Json(serde_json::json!({"id": "job-1"})) }),
        )
        .route(
            "/sdcpp/v1/jobs/{id}",
            get(move || {
                let job = job.clone();
                async move { Json(job) }
            }),
        )
        .route(
            "/sdcpp/v1/jobs/{id}/cancel",
            post(move |Path(id): Path<String>| {
                let recorded = recorded.clone();
                async move {
                    recorded.lock().unwrap().push(id);
                    Json(serde_json::json!({}))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (endpoint, cancels)
}

/// An image generation of the Klein fixture on the runtime at `endpoint`,
/// with its event channel.
async fn image_generation(
    root: &std::path::Path,
    endpoint: &str,
    max_job_bytes: usize,
) -> (
    Generation,
    Arc<AppState>,
    tokio::sync::mpsc::UnboundedReceiver<StreamEvent>,
) {
    let state = Arc::new(crate::handlers::test_support::build_test_app_state(root).await);
    let mut facts = klein();
    facts.endpoint = endpoint.to_owned();
    let request = request(
        Capability::ImageGeneration,
        OperationInput::Text {
            text: "an orange sky".into(),
        },
        OperationOptions::ImageGeneration {
            width: 1024,
            height: 1024,
            seed: Some(7),
            steps: None,
            guidance: None,
            sampling_method: None,
            scheduler: None,
            strength: None,
        },
    );
    let prepared = prepare(&request, &facts, &[], || 0).unwrap();
    let (events, received) = tokio::sync::mpsc::unbounded_channel();
    let generation = Generation {
        state: state.clone(),
        request,
        facts: Arc::new(facts),
        prepared,
        store: store(&state),
        staged: None,
        job_bound: JobBound {
            bytes: max_job_bytes,
            from_store: true,
        },
        engine: EngineWatch::of_profile(&state, "sd-cpp-default"),
        events,
    };
    (generation, state, received)
}

/// The engine aborts while it computes: the caller learns that it is gone and
/// why, not only that the connection was lost.
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
#[tokio::test]
async fn an_engine_that_runs_out_of_gpu_memory_is_named_as_the_reason() {
    use crate::handlers::engine_exit::tests::{assert_out_of_gpu_memory, FakeEngine};
    let engine = FakeEngine::start().await;
    let endpoint = engine.served.endpoint_url.clone().unwrap();
    let root = tempfile::tempdir().unwrap();
    let (mut generation, _state, mut received) =
        image_generation(root.path(), endpoint.as_str(), 1 << 20).await;
    generation.engine = EngineWatch::new(&engine.state, &engine.served);
    tokio::time::timeout(Duration::from_secs(20), generation.run())
        .await
        .unwrap();
    let StreamEvent::Failed { error, .. } = received.recv().await.unwrap() else {
        panic!("a dead engine is reported");
    };
    assert_eq!(error.code, ErrorCode::TransportLost);
    assert_eq!(error.outcome, Outcome::Unknown);
    assert_out_of_gpu_memory(&error.message);
}

#[test]
fn a_malformed_or_oversized_runtime_answer_keeps_its_reason() {
    let Failure::Report(malformed, admitted) = runtime_failure(
        RuntimeError::Malformed("expected value at line 1".into()),
        true,
    ) else {
        panic!("a malformed answer is reported");
    };
    assert!(admitted);
    assert_eq!(malformed.code, ErrorCode::InvalidProviderResult);
    assert!(
        malformed.message.contains("expected value at line 1"),
        "{}",
        malformed.message
    );
    let Failure::Report(oversized, _) = runtime_failure(RuntimeError::TooLarge(1 << 20), true)
    else {
        panic!("an oversized answer is reported");
    };
    assert_eq!(oversized.code, ErrorCode::InvalidProviderResult);
    assert!(
        oversized.message.contains("1048576"),
        "{}",
        oversized.message
    );
}

#[test]
fn an_oversized_result_names_the_bound_that_applied() {
    let store = JobBound::of(Some(3 * 1024));
    assert_eq!(
        store,
        JobBound {
            bytes: 4 * 1024 + (1 << 20),
            from_store: true
        }
    );
    let Failure::Report(refusal, _) = store.refusal() else {
        panic!("an oversized result is reported");
    };
    assert_eq!(refusal.code, ErrorCode::RequestLimit);
    assert!(
        refusal
            .message
            .contains(crate::artifacts::retention::MAX_BYTES_SETTING),
        "{}",
        refusal.message
    );
    // No store limit: the adapter's own bound, said as such.
    let unlimited = JobBound::of(None);
    assert_eq!(unlimited.bytes, DEFAULT_MAX_JOB_BYTES);
    let Failure::Report(refusal, _) = unlimited.refusal() else {
        panic!("an oversized result is reported");
    };
    assert!(
        refusal.message.contains("sets no size limit")
            && !refusal
                .message
                .contains(crate::artifacts::retention::MAX_BYTES_SETTING),
        "{}",
        refusal.message
    );
}

fn generating() -> serde_json::Value {
    serde_json::json!({
        "status": "generating",
        "progress": {"stage": "sampling", "completed": 1, "total": 16}
    })
}

#[tokio::test]
async fn a_caller_that_leaves_cancels_the_runtime_job() {
    let root = tempfile::tempdir().unwrap();
    let (endpoint, cancels) = job_runtime(generating()).await;
    let (generation, _state, mut received) =
        image_generation(root.path(), &endpoint, 1 << 20).await;
    let run = tokio::spawn(generation.run());
    // The job is admitted and reports its progress; then the caller leaves.
    let StreamEvent::Progress {
        step, total_steps, ..
    } = received.recv().await.unwrap()
    else {
        panic!("the admitted job reports its progress");
    };
    assert_eq!((step, total_steps), (1, 16));
    drop(received);
    tokio::time::timeout(Duration::from_secs(10), run)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(*cancels.lock().unwrap(), ["job-1"]);
}

#[tokio::test]
async fn shutdown_cancels_the_runtime_job_and_reports_the_lost_transport() {
    let root = tempfile::tempdir().unwrap();
    let (endpoint, cancels) = job_runtime(generating()).await;
    let (generation, state, mut received) = image_generation(root.path(), &endpoint, 1 << 20).await;
    let run = tokio::spawn(generation.run());
    assert!(matches!(
        received.recv().await.unwrap(),
        StreamEvent::Progress { .. }
    ));
    state.shutdown_request.request();
    tokio::time::timeout(Duration::from_secs(10), run)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(*cancels.lock().unwrap(), ["job-1"]);
    let StreamEvent::Failed { error, .. } = received.recv().await.unwrap() else {
        panic!("a shutdown is reported");
    };
    assert_eq!(error.code, ErrorCode::TransportLost);
}

#[tokio::test]
async fn a_result_past_the_byte_bound_is_refused_naming_the_setting_and_discards_staging() {
    let root = tempfile::tempdir().unwrap();
    let completed = serde_json::json!({
        "status": "completed",
        "result": {"images": [{"b64_json": "A".repeat(64 * 1024)}]}
    });
    let (endpoint, cancels) = job_runtime(completed).await;
    let (mut generation, _state, mut received) =
        image_generation(root.path(), &endpoint, 1024).await;
    // Output staged for the job is discarded when it fails.
    let staged = generation.store.stage().await.unwrap();
    let staging = staged.1.clone();
    assert!(staging.exists());
    generation.staged = Some(staged);
    tokio::time::timeout(Duration::from_secs(10), generation.run())
        .await
        .unwrap();
    assert!(!staging.exists(), "the staged output is discarded");
    // The job it gave up on is cancelled in the runtime.
    assert_eq!(*cancels.lock().unwrap(), ["job-1"]);
    let StreamEvent::Failed { error, .. } = received.recv().await.unwrap() else {
        panic!("an oversized result is refused");
    };
    assert_eq!(error.code, ErrorCode::RequestLimit);
    assert!(
        error
            .message
            .contains(crate::artifacts::retention::MAX_BYTES_SETTING),
        "{}",
        error.message
    );
}

/// The runtime answers with a picture that is grey all over. What the mask
/// keeps comes back as the source's own pixels.
#[tokio::test]
async fn an_edit_keeps_the_sources_pixels_outside_its_mask() {
    use image::{DynamicImage, GrayImage, Luma, Rgb, RgbImage};
    let png = |image: DynamicImage| {
        let mut bytes = std::io::Cursor::new(Vec::new());
        image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        STANDARD.encode(bytes.into_inner())
    };
    let grey = png(RgbImage::from_pixel(64, 64, Rgb([9; 3])).into());
    let completed = serde_json::json!({
        "status": "completed", "result": {"images": [{"b64_json": grey}]}
    });
    let (endpoint, _) = job_runtime(completed).await;
    let root = tempfile::tempdir().unwrap();
    let (mut generation, _state, mut received) =
        image_generation(root.path(), &endpoint, 1 << 20).await;
    let part = |image: DynamicImage, role| ContentPart::Image {
        encoding: ImageEncoding::Png,
        data_base64: png(image),
        role,
    };
    let right = GrayImage::from_fn(64, 64, |x, _| Luma([if x < 32 { 0 } else { 255 }]));
    generation.request.input = OperationInput::Prompt {
        parts: vec![
            part(
                RgbImage::from_pixel(64, 64, Rgb([200, 30, 40])).into(),
                None,
            ),
            part(right.into(), Some(ImageRole::Mask)),
        ],
    };
    if let OperationOptions::ImageGeneration { width, height, .. } = &mut generation.request.options
    {
        (*width, *height) = (64, 64);
    }
    generation.run().await;
    let StreamEvent::Completed {
        result:
            Some(OperationResult::Image {
                png_base64,
                kept_area: Some(kept_area),
                ..
            }),
        ..
    } = received.recv().await.unwrap()
    else {
        panic!("the edit completes with what became of the kept area");
    };
    assert_eq!(kept_area.state, KeptAreaState::Exact);
    let answer = image::load_from_memory(&STANDARD.decode(png_base64).unwrap())
        .unwrap()
        .into_rgb8();
    for (x, _, pixel) in answer.enumerate_pixels() {
        match x {
            0..32 => assert_eq!(pixel.0, [200, 30, 40]),
            35.. => assert_eq!(pixel.0, [9; 3]),
            _ => {}
        }
    }
}
