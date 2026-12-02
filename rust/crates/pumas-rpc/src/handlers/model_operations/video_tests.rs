//! Video and mesh primitives in the grammar and resolution (ADR 0010).
use super::{modality::ModalityRequest, parts, protocol_modalities, types::*};
use serde_json::{json, Value};

/// Base64 of a minimal ISO-BMFF head (`ftyp` box) and of an EBML head.
const MP4_HEAD: &str = "AAAAGGZ0eXBpc29tAAACAGlzb21pc28y";
const WEBM_HEAD: &str = "GkXfo6NChoEBQveBAQ==";

fn descriptor(capability: Capability, input_modalities: &[Modality]) -> CapabilityDescriptor {
    let (semantic_task, input_formats, output_formats) = match capability {
        Capability::ChatGeneration => (
            SemanticTask::ChatGeneration,
            vec![InputFormat::MessagesText, InputFormat::MessagesMultimodal],
            vec![OutputFormat::Text],
        ),
        Capability::VideoGeneration => (
            SemanticTask::TextToVideo,
            super::generation_input_formats(),
            vec![OutputFormat::VideoArtifact],
        ),
        Capability::MeshGeneration => (
            SemanticTask::ImageTo3d,
            super::generation_input_formats(),
            vec![OutputFormat::MeshArtifact],
        ),
        other => panic!("no fixture for {other:?}"),
    };
    CapabilityDescriptor {
        capability,
        semantic_task,
        input_formats,
        output_formats,
        input_modalities: input_modalities.to_vec(),
        output_modalities: protocol_modalities(capability).1.to_vec(),
        streaming: false,
        availability: Availability::Available,
        option_bounds: vec![],
        voices: vec![],
    }
}

fn request(input: Value, output: &str) -> ModalityRequest {
    serde_json::from_value(json!({
        "contract_version": 1,
        "request_id": "video-1",
        "model": "vl",
        "input": input,
        "output": output,
    }))
    .unwrap()
}

fn video_messages(encoding: &str, data: &str) -> Value {
    json!({"kind":"messages","messages":[{"role":"user","content":[
        {"kind":"text","text":"What moves?"},
        {"kind":"video","encoding":encoding,"data_base64":data}
    ]}]})
}

#[test]
fn a_video_part_is_checked_against_its_declared_container() {
    for (encoding, data) in [("mp4", MP4_HEAD), ("webm", WEBM_HEAD)] {
        request(video_messages(encoding, data), "text")
            .validate()
            .unwrap();
    }
    // Nonzero padding bits make the base64 noncanonical.
    let noncanonical = WEBM_HEAD.replace("AQ==", "AR==");
    for (encoding, data) in [
        ("mp4", WEBM_HEAD),
        ("webm", MP4_HEAD),
        ("mp4", "not base64"),
        ("webm", noncanonical.as_str()),
    ] {
        let rejection = request(video_messages(encoding, data), "text")
            .validate()
            .unwrap_err();
        assert_eq!(
            rejection.code,
            ErrorCode::InvalidRequest,
            "{encoding} {data}"
        );
    }
    // The container list is closed.
    let parsed = serde_json::from_value::<ModalityRequest>(json!({
        "contract_version": 1, "request_id": "video-1", "model": "vl",
        "input": video_messages("avi", MP4_HEAD), "output": "text",
    }));
    assert!(parsed.is_err());
}

#[test]
fn video_messages_resolve_to_chat_when_the_model_declares_video() {
    let chat = descriptor(
        Capability::ChatGeneration,
        &[Modality::Text, Modality::Image, Modality::Video],
    );
    let operation = request(video_messages("mp4", MP4_HEAD), "text")
        .resolve(&[chat])
        .unwrap();
    assert_eq!(operation.capability, Capability::ChatGeneration);
    let body = parts::provider_messages(&operation.input).unwrap();
    assert_eq!(
        body[0]["content"][1],
        json!({"type":"input_video","input_video":{"data":MP4_HEAD}})
    );
}

#[test]
fn a_video_part_for_a_model_without_video_names_the_declared_set() {
    let chat = descriptor(
        Capability::ChatGeneration,
        &[Modality::Text, Modality::Image],
    );
    let rejection = request(video_messages("mp4", MP4_HEAD), "text")
        .resolve(&[chat])
        .unwrap_err();
    assert_eq!(rejection.code, ErrorCode::UnsupportedModality);
    assert!(
        rejection
            .message
            .contains("chat_generation accepts text, image"),
        "{}",
        rejection.message
    );
}

#[test]
fn video_parts_are_user_content_only() {
    let input: OperationInput = serde_json::from_value(json!({"kind":"image_messages","messages":[
        {"role":"user","content":[{"kind":"text","text":"Describe"}]},
        {"role":"assistant","content":[{"kind":"video","encoding":"mp4","data_base64":MP4_HEAD}]}
    ]}))
    .unwrap();
    let rejection = parts::provider_messages(&input).unwrap_err();
    assert_eq!(rejection.code, ErrorCode::InvalidRequest);
}

#[test]
fn generation_resolves_from_declared_outputs_and_requires_its_options() {
    let video = descriptor(
        Capability::VideoGeneration,
        &[Modality::Text, Modality::Image],
    );
    let mut value = json!({
        "contract_version": 1, "request_id": "video-1", "model": "wan",
        "input": {"kind":"text","text":"a kingfisher"}, "output": "video_artifact",
    });
    let rejection = serde_json::from_value::<ModalityRequest>(value.clone())
        .unwrap()
        .resolve(std::slice::from_ref(&video))
        .unwrap_err();
    assert_eq!(rejection.code, ErrorCode::InvalidRequest);
    assert!(rejection
        .message
        .contains("video_generation requires options"));
    value["options"] =
        json!({"kind":"video_generation","width":832,"height":480,"frames":49,"seed":7});
    let operation = serde_json::from_value::<ModalityRequest>(value.clone())
        .unwrap()
        .resolve(std::slice::from_ref(&video))
        .unwrap();
    assert_eq!(operation.capability, Capability::VideoGeneration);
    assert_eq!(operation.output, OutputFormat::VideoArtifact);

    // An image-conditioned prompt carries text and image parts.
    value["input"] = json!({"kind":"prompt","parts":[
        {"kind":"text","text":"make it fly"},
        {"kind":"image","encoding":"png","data_base64":"AA=="}
    ]});
    let request = serde_json::from_value::<ModalityRequest>(value.clone()).unwrap();
    request.validate().unwrap();
    let operation = request.resolve(std::slice::from_ref(&video)).unwrap();
    assert!(matches!(operation.input, OperationInput::Prompt { .. }));

    // A text-only video model refuses the image, naming what it accepts.
    let text_only = descriptor(Capability::VideoGeneration, &[Modality::Text]);
    let rejection = serde_json::from_value::<ModalityRequest>(value)
        .unwrap()
        .resolve(&[text_only])
        .unwrap_err();
    assert_eq!(rejection.code, ErrorCode::UnsupportedModality);
    assert!(rejection.message.contains("video_generation accepts text"));
}

#[test]
fn mesh_generation_takes_an_image_and_defaults_its_options() {
    let mesh = descriptor(Capability::MeshGeneration, &[Modality::Image]);
    let operation = request(
        json!({"kind":"image","encoding":"png","data_base64":"AA=="}),
        "mesh_artifact",
    );
    // Image input reaches image preflight only for text output; mesh output
    // resolves through the declared descriptors.
    let operation = operation.resolve(&[mesh]).unwrap();
    assert_eq!(operation.capability, Capability::MeshGeneration);
    assert!(matches!(
        operation.options,
        OperationOptions::MeshGeneration {
            seed: None,
            resolution: None,
            ..
        }
    ));
}

#[test]
fn new_names_serialize_additively() {
    assert_eq!(serde_json::to_value(Modality::Mesh).unwrap(), "mesh");
    assert_eq!(
        serde_json::to_value(SemanticTask::ImageTo3d).unwrap(),
        "image_to_3d"
    );
    assert_eq!(
        serde_json::to_value(Capability::VideoGeneration).unwrap(),
        "video_generation"
    );
    // A bound without a declared step omits `multiple_of`.
    let bound = serde_json::to_value(super::bound(OptionName::TotalVideoBytes, 1., 2.)).unwrap();
    assert!(bound.get("multiple_of").is_none());
    // A served model with no unavailable modality omits the list.
    let set = serde_json::to_value(ModalitySet::default()).unwrap();
    assert!(set.get("unavailable").is_none());
}

#[test]
fn generation_refuses_mismatched_options_and_extra_media() {
    let video = descriptor(
        Capability::VideoGeneration,
        &[Modality::Text, Modality::Image],
    );
    let base = json!({
        "contract_version": 1, "request_id": "video-1", "model": "wan",
        "input": {"kind":"text","text":"a kingfisher"}, "output": "video_artifact",
        "options": {"kind":"video_generation","width":832,"height":480,"frames":0},
    });
    let refuse = |value: Value| {
        serde_json::from_value::<ModalityRequest>(value)
            .unwrap()
            .resolve(std::slice::from_ref(&video))
            .unwrap_err()
            .code
    };
    assert_eq!(refuse(base.clone()), ErrorCode::InvalidRequest);
    let mut value = base.clone();
    value["options"] = json!({"kind":"mesh_generation"});
    assert_eq!(refuse(value), ErrorCode::InvalidRequest);
}

#[test]
fn a_declared_but_unusable_video_part_is_refused_with_its_reason() {
    let chat = descriptor(
        Capability::ChatGeneration,
        &[Modality::Text, Modality::Image],
    );
    let unavailable = [UnavailableModality {
        modality: Modality::Video,
        reason: "video input needs ffprobe on the PATH of the runtime".into(),
    }];
    let rejection = request(video_messages("mp4", MP4_HEAD), "text")
        .resolve_with(&[chat], &unavailable)
        .unwrap_err();
    assert_eq!(rejection.code, ErrorCode::CapabilityUnavailable);
    assert!(
        rejection.message.contains("needs ffprobe"),
        "{}",
        rejection.message
    );
}

#[test]
fn video_sampling_options_are_optional_bounded_and_finite() {
    let base = json!({
        "contract_version": 1, "request_id": "video-1", "model": "ltx",
        "capability": "video_generation",
        "input": {"kind":"text","text":"a kingfisher"}, "output": "video_artifact",
        "options": {"kind":"video_generation","width":768,"height":512,"frames":121},
    });
    let check = |options: Value| {
        let mut value = base.clone();
        value["options"] = options;
        let request: OperationRequest = serde_json::from_value(value).unwrap();
        super::projection::validate_generation_request(&request).map(|()| request.options)
    };
    // Omitted, both stay unset so the pipeline's own call defaults apply.
    let omitted = check(base["options"].clone()).unwrap();
    assert!(matches!(
        omitted,
        OperationOptions::VideoGeneration {
            steps: None,
            guidance: None,
            ..
        }
    ));
    let options = check(json!({"kind":"video_generation","width":768,"height":512,
        "frames":121,"steps":8,"guidance":3.5}))
    .unwrap();
    assert!(matches!(
        options,
        OperationOptions::VideoGeneration {
            steps: Some(8),
            guidance: Some(guidance),
            ..
        } if guidance == 3.5
    ));
    // Serialization round-trips the additive fields.
    let value = serde_json::to_value(&options).unwrap();
    assert_eq!(
        (&value["steps"], &value["guidance"]),
        (&json!(8), &json!(3.5))
    );
    for (field, bad) in [("steps", json!(0)), ("guidance", json!(-0.5))] {
        let mut options = base["options"].clone();
        options[field] = bad;
        let rejection = check(options).unwrap_err();
        assert_eq!(rejection.code, ErrorCode::InvalidRequest);
        assert!(rejection.message.contains(field), "{}", rejection.message);
    }
    // JSON cannot carry NaN or infinity; a request built in process can.
    for guidance in [f64::NAN, f64::INFINITY] {
        let mut request: OperationRequest = serde_json::from_value(base.clone()).unwrap();
        if let OperationOptions::VideoGeneration { guidance: slot, .. } = &mut request.options {
            *slot = Some(guidance);
        }
        assert!(super::projection::validate_generation_request(&request).is_err());
    }
    // Wrong types and unknown fields are refused by the closed DTO.
    for options in [
        json!({"kind":"video_generation","width":768,"height":512,"frames":121,"steps":-1}),
        json!({"kind":"video_generation","width":768,"height":512,"frames":121,"steps":2.5}),
        json!({"kind":"video_generation","width":768,"height":512,"frames":121,"guidance":"3"}),
        json!({"kind":"video_generation","width":768,"height":512,"frames":121,"cfg":3}),
    ] {
        let mut value = base.clone();
        value["options"] = options;
        assert!(serde_json::from_value::<OperationRequest>(value).is_err());
    }
}

#[test]
fn video_bounds_advertise_steps_and_guidance_without_model_limits() {
    let facts = pumas_app_manager::torch_client::VideoGenerationFacts {
        dimension_multiple: 32,
        frame_multiple: 8,
        accepts_image: true,
        default_fps: Some(24),
        default_frames: None,
        default_width: Some(768),
        default_height: Some(512),
        memory_policy: "model_cpu_offload".into(),
    };
    let bounds = serde_json::to_value(super::video_generation_bounds(Some(&facts))).unwrap();
    let bound = |name: &str| {
        bounds
            .as_array()
            .unwrap()
            .iter()
            .find(|bound| bound["option"] == name)
            .cloned()
            .unwrap_or_else(|| panic!("{name} bound"))
    };
    assert_eq!(
        bound("steps"),
        json!({"option":"steps","minimum":1.0,"maximum":f64::from(u32::MAX)})
    );
    assert_eq!(
        bound("guidance"),
        json!({"option":"guidance","minimum":0.0,"maximum":f64::from(u32::MAX)})
    );
    assert!(super::video_generation_bounds(None).is_empty());
}

#[test]
fn generation_inputs_follow_the_model_declaration() {
    // An image-to-3D model declares image input only: text is refused,
    // naming what the model accepts; a text-to-3D model would declare text.
    let image_to_3d = descriptor(Capability::MeshGeneration, &[Modality::Image]);
    let text = json!({"kind":"text","text":"a ceramic teapot"});
    let rejection = request(text.clone(), "mesh_artifact")
        .resolve(std::slice::from_ref(&image_to_3d))
        .unwrap_err();
    assert_eq!(rejection.code, ErrorCode::UnsupportedModality);
    assert!(
        rejection.message.contains("mesh_generation accepts image"),
        "{}",
        rejection.message
    );
    let text_to_3d = descriptor(Capability::MeshGeneration, &[Modality::Text]);
    let operation = request(text, "mesh_artifact")
        .resolve(&[text_to_3d])
        .unwrap();
    assert_eq!(operation.capability, Capability::MeshGeneration);

    // An image-to-video model takes image input, alone or with text; how many
    // images it takes is the adapter's declaration, checked at admission.
    let video = descriptor(
        Capability::VideoGeneration,
        &[Modality::Text, Modality::Image],
    );
    let mut value = json!({
        "contract_version": 1, "request_id": "video-1", "model": "ltx",
        "input": {"kind":"image","encoding":"png","data_base64":"AA=="},
        "output": "video_artifact",
        "options": {"kind":"video_generation","width":768,"height":512,"frames":121},
    });
    let operation = serde_json::from_value::<ModalityRequest>(value.clone())
        .unwrap()
        .resolve(std::slice::from_ref(&video))
        .unwrap();
    assert!(matches!(operation.input, OperationInput::Image { .. }));
    let text_only = descriptor(Capability::VideoGeneration, &[Modality::Text]);
    value["input"] = json!({"kind":"prompt","parts":[
        {"kind":"text","text":"fly"},
        {"kind":"image","encoding":"png","data_base64":"AA=="}
    ]});
    let rejection = serde_json::from_value::<ModalityRequest>(value)
        .unwrap()
        .resolve(&[text_only])
        .unwrap_err();
    assert!(
        rejection.message.contains("video_generation accepts text"),
        "{}",
        rejection.message
    );
}
