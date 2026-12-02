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
            vec![InputFormat::Text, InputFormat::Prompt],
            vec![OutputFormat::VideoArtifact],
        ),
        Capability::MeshGeneration => (
            SemanticTask::ImageTo3d,
            vec![InputFormat::PngBase64, InputFormat::JpegBase64],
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
        OperationOptions::MeshGeneration { seed: None }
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
    let mut value = base;
    value["options"] = json!({"kind":"video_generation","width":832,"height":480,"frames":49});
    value["input"] = json!({"kind":"prompt","parts":[
        {"kind":"text","text":"blend"},
        {"kind":"image","encoding":"png","data_base64":"AA=="},
        {"kind":"image","encoding":"png","data_base64":"AA=="}
    ]});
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
