use super::*;

/// A GGUF with these text keys, number keys and tensors. Shapes are given
/// outermost first and written in GGUF's own order.
pub(crate) fn gguf(
    texts: &[(&str, &str)],
    numbers: &[(&str, u32)],
    tensors: &[(&str, &[u64])],
) -> Vec<u8> {
    fn text(bytes: &mut Vec<u8>, value: &str) {
        bytes.extend((value.len() as u64).to_le_bytes());
        bytes.extend(value.as_bytes());
    }
    let mut bytes = b"GGUF".to_vec();
    bytes.extend(3_u32.to_le_bytes());
    bytes.extend((tensors.len() as u64).to_le_bytes());
    bytes.extend(((texts.len() + numbers.len()) as u64).to_le_bytes());
    for (key, value) in texts {
        text(&mut bytes, key);
        bytes.extend(8_u32.to_le_bytes());
        text(&mut bytes, value);
    }
    for (key, value) in numbers {
        text(&mut bytes, key);
        bytes.extend(4_u32.to_le_bytes());
        bytes.extend(value.to_le_bytes());
    }
    for (name, shape) in tensors {
        text(&mut bytes, name);
        bytes.extend((shape.len() as u32).to_le_bytes());
        for length in shape.iter().rev() {
            bytes.extend(length.to_le_bytes());
        }
        bytes.extend(0_u32.to_le_bytes());
        bytes.extend(0_u64.to_le_bytes());
    }
    bytes
}

/// A safetensors file with these tensors and no data.
pub(crate) fn safetensors(tensors: &[(&str, &[u64])]) -> Vec<u8> {
    let header: serde_json::Map<String, serde_json::Value> = tensors
        .iter()
        .map(|(name, shape)| {
            (
                name.to_string(),
                serde_json::json!({"dtype": "F16", "shape": shape, "data_offsets": [0, 0]}),
            )
        })
        .collect();
    let header = serde_json::to_vec(&header).unwrap();
    let mut bytes = (header.len() as u64).to_le_bytes().to_vec();
    bytes.extend(header);
    bytes
}

fn read(name: &str, bytes: Vec<u8>) -> PartFileFacts {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(name);
    std::fs::write(&path, bytes).unwrap();
    part_file_facts(&path)
}

fn kind_of(tensors: &[(&str, &[u64])]) -> Option<PartKind> {
    read("model.safetensors", safetensors(tensors)).kind
}

#[test]
fn a_gguf_without_a_language_models_keys_is_read_by_its_tensors() {
    let diffusion = read(
        "flux.gguf",
        gguf(
            &[("general.architecture", "flux")],
            &[],
            &[
                ("txt_in.weight", &[3072, 20480]),
                ("img_in.weight", &[3072, 128]),
                ("double_blocks.0.img_attn.qkv.weight", &[9216, 3072]),
            ],
        ),
    );
    assert_eq!(diffusion.kind, Some(PartKind::Diffusion));
    assert_eq!(diffusion.architecture.as_deref(), Some("flux"));
    assert!(!diffusion.language_header);
    assert_eq!(diffusion.inputs, BTreeSet::from([128, 20480]));
}

#[test]
fn a_language_model_and_its_projector_say_their_name_size_and_width() {
    let encoder = read(
        "encoder.gguf",
        gguf(
            &[
                ("general.architecture", "qwen3vl"),
                ("general.basename", "Qwen3-VL"),
                ("general.size_label", "4B"),
                (
                    "general.base_model.0.repo_url",
                    "https://huggingface.co/Qwen/Qwen3-VL-4B-Instruct",
                ),
            ],
            &[
                ("qwen3vl.context_length", 262_144),
                ("qwen3vl.embedding_length", 2560),
            ],
            &[("token_embd.weight", &[151_936, 2560])],
        ),
    );
    assert_eq!(encoder.kind, Some(PartKind::LanguageModel));
    assert_eq!(encoder.names[0], "Qwen3-VL 4B");
    assert_eq!(encoder.width, Some(2560));
    assert_eq!(encoder.repositories, ["Qwen/Qwen3-VL-4B-Instruct"]);
    assert!(encoder.language_header);

    let projector = read(
        "mmproj.gguf",
        gguf(
            &[("general.architecture", "clip"), ("general.type", "mmproj")],
            &[("clip.vision.projection_dim", 2560)],
            &[],
        ),
    );
    assert_eq!(projector.kind, Some(PartKind::VisionProjector));
    assert_eq!(projector.width, Some(2560));
}

#[test]
fn safetensors_layouts_say_which_component_they_hold() {
    let vae = read(
        "vae.safetensors",
        safetensors(&[("decoder.conv_in.weight", &[512, 32, 3, 3])]),
    );
    assert_eq!((vae.kind, vae.width), (Some(PartKind::Vae), Some(32)));

    type Tensors<'a> = &'a [(&'a str, &'a [u64])];
    let cases: [(Tensors, PartKind); 9] = [
        (
            &[("model.embed_tokens.weight", &[151_936, 2560])],
            PartKind::LanguageModel,
        ),
        (
            &[(
                "encoder.block.0.layer.0.SelfAttention.q.weight",
                &[4096, 4096],
            )],
            PartKind::T5Encoder,
        ),
        (
            &[("text_model.encoder.layers.0.mlp.fc1.weight", &[3072, 768])],
            PartKind::ClipText,
        ),
        (
            &[("time_in.in_layer.weight", &[3072, 256])],
            PartKind::Diffusion,
        ),
        (
            &[
                (
                    "model.diffusion_model.input_blocks.0.0.weight",
                    &[320, 4, 3, 3],
                ),
                ("first_stage_model.decoder.conv_in.weight", &[512, 4, 3, 3]),
            ],
            PartKind::Checkpoint,
        ),
        (
            &[("transformer_blocks.0.attn.to_q.lora_A.weight", &[16, 3072])],
            PartKind::Lora,
        ),
        (
            &[("decoder.layers.1.weight", &[64, 4, 3, 3])],
            PartKind::TinyVae,
        ),
        (
            &[("audio_vae.decoder.conv_in.conv.weight", &[512, 8, 3, 3])],
            PartKind::AudioVae,
        ),
        (
            &[("model.encoder.conv1.weight", &[1280, 128, 3])],
            PartKind::Speech,
        ),
    ];
    for (tensors, kind) in cases {
        assert_eq!(kind_of(tensors), Some(kind), "{tensors:?}");
    }
}

#[test]
fn a_file_that_cannot_be_placed_says_so_instead_of_guessing() {
    assert_eq!(kind_of(&[("weight", &[8, 8])]), None);
    let pickled = read("vae.pt", b"PK".to_vec());
    assert_eq!(pickled.kind, None);
    assert!(pickled.unreadable.is_some());
    let broken = read("model.safetensors", b"not a header".to_vec());
    assert!(broken.unreadable.is_some());
}

#[test]
fn a_header_that_is_not_a_tensor_table_says_so_and_is_read_again() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("model.safetensors");
    let write = |header: &str| {
        let mut bytes = (header.len() as u64).to_le_bytes().to_vec();
        bytes.extend(header.as_bytes());
        std::fs::write(&path, bytes).unwrap();
        part_file_facts(&path)
    };
    let dimensions = vec!["1"; 40].join(",");
    for header in [
        format!(r#"{{"a":{{"shape":[{dimensions}]}}}}"#),
        r#"{"a":[1,2]}"#.to_string(),
        r#"{"a":{"shape":[1"#.to_string(),
    ] {
        assert_eq!(
            write(&header).unreadable.as_deref(),
            Some("not a safetensors file"),
            "{header}"
        );
    }
    // A failure is not remembered, and a file's notes are not a tensor.
    let vae = write(
        r#"{"__metadata__":{"shape":"x"},"decoder.conv_in.weight":{"dtype":"F16","shape":[512,32,3,3],"data_offsets":[0,1]}}"#,
    );
    assert_eq!((vae.kind, vae.width), (Some(PartKind::Vae), Some(32)));
}
