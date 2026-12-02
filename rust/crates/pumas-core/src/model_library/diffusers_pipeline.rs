//! What a diffusers package generates, read from its own `model_index.json`.
//!
//! A diffusers package declares its pipeline class (`_class_name`) and the
//! class of every component (`"vae": ["diffusers", "AutoencoderKLWan"]`). Those
//! declarations are the package's file facts: they decide its category ahead
//! of a repository's task tag, which is set per repository and is often wrong
//! for packages that generate several kinds of output (LTX-2 is tagged
//! `text-to-audio` although it generates video with sound).
//!
//! The rules read the diffusers naming conventions for classes, never a model
//! name: a pipeline whose class or components name video or a temporal
//! denoiser (`*Video*`, `*Transformer3DModel`, `UNet3D*`, `*SpatioTemporal*`,
//! `*TemporalDecoder*`, `*Motion*`) generates video; otherwise one with audio
//! components (`*Audio*`, a vocoder, `*Oobleck*`, `*HifiGan*`) generates audio;
//! otherwise one with image components (`*Image*`, a 2D denoiser, an
//! autoencoder) generates images. Video outranks audio because a video model
//! may also carry an audio decoder for its soundtrack; its primary output is
//! still video. A package whose classes name none of these is not classified
//! here, and the caller falls back to its other evidence.

use crate::model_library::types::ModelType;
use serde_json::Value;
use std::path::Path;

/// `model_type_resolution_source` for a category read from `model_index.json`.
pub(crate) const DIFFUSERS_PIPELINE_SOURCE: &str = "model-type-diffusers-pipeline";

/// The bound on a `model_index.json` read for classification. Real indexes are
/// a few hundred bytes.
const MODEL_INDEX_LIMIT: u64 = 1024 * 1024;

/// What a diffusers pipeline generates and from what.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiffusersPipelineClass {
    /// The declared `_class_name`.
    pub pipeline_class: String,
    /// The category its primary output implies: `video`, `diffusion` or `audio`.
    pub model_type: ModelType,
    /// The pipeline task (`text-to-video`, `image-to-video`, `text-to-image`,
    /// `image-to-image` or `text-to-audio`).
    pub task: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Output {
    Video,
    Audio,
    Image,
}

const VIDEO_MARKERS: &[&str] = &[
    "video",
    "3dmodel",
    "unet3d",
    "spatiotemporal",
    "temporaldecoder",
    "motion",
    "t2v",
    "i2v",
    "v2v",
];
const AUDIO_MARKERS: &[&str] = &[
    "audio", "speech", "music", "sound", "vocoder", "oobleck", "hifigan",
];
/// Class-name spellings of an image output in a pipeline class.
const IMAGE_PIPELINE_MARKERS: &[&str] = &[
    "texttoimage",
    "text2image",
    "text2img",
    "img2img",
    "imagetoimage",
    "image2image",
    "inpaint",
    "t2i",
];
const IMAGE_COMPONENT_MARKERS: &[&str] = &[
    "image",
    "img",
    "unet2d",
    "2dmodel",
    "autoencoder",
    "vqmodel",
];
/// Class-name spellings of an image input in a pipeline class.
const IMAGE_INPUT_MARKERS: &[&str] = &[
    "imagetovideo",
    "image2video",
    "img2vid",
    "i2v",
    "img2img",
    "imagetoimage",
    "image2image",
    "inpaint",
    "imagevariation",
    // A ControlNet pipeline is conditioned on a control image.
    "controlnet",
];

fn contains_any(value: &str, markers: &[&str]) -> bool {
    markers.iter().any(|marker| value.contains(marker))
}

/// Classify a parsed `model_index.json`. `None` when it declares no pipeline
/// class or its classes name no output this module recognises.
pub(crate) fn classify_diffusers_pipeline(model_index: &Value) -> Option<DiffusersPipelineClass> {
    let object = model_index.as_object()?;
    let pipeline_class = object
        .get("_class_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|class| !class.is_empty())?;
    let pipeline = pipeline_class.to_ascii_lowercase();
    if !pipeline.contains("pipeline") {
        return None;
    }
    // Component entries are `[library, class]`; optional ones are nulls.
    let components: Vec<(String, String)> = object
        .iter()
        .filter(|(key, _)| !key.starts_with('_'))
        .filter_map(|(key, value)| {
            let class = value.as_array()?.get(1)?.as_str()?.trim();
            (!class.is_empty()).then(|| (key.to_ascii_lowercase(), class.to_ascii_lowercase()))
        })
        .collect();
    let component_names = || {
        components
            .iter()
            .flat_map(|(key, class)| [key.as_str(), class.as_str()])
    };

    let output = if contains_any(&pipeline, VIDEO_MARKERS) {
        Output::Video
    } else if contains_any(&pipeline, IMAGE_PIPELINE_MARKERS) {
        Output::Image
    } else if contains_any(&pipeline, AUDIO_MARKERS) {
        Output::Audio
    } else if components
        .iter()
        .any(|(_, class)| contains_any(class, VIDEO_MARKERS))
    {
        Output::Video
    } else if component_names().any(|name| contains_any(name, AUDIO_MARKERS)) {
        Output::Audio
    } else if components
        .iter()
        .any(|(_, class)| contains_any(class, IMAGE_COMPONENT_MARKERS))
        || pipeline.contains("image")
    {
        Output::Image
    } else {
        return None;
    };

    let image_input = contains_any(&pipeline, IMAGE_INPUT_MARKERS)
        || components.iter().any(|(key, _)| key == "image_encoder");
    let (model_type, task) = match output {
        Output::Video if image_input => (ModelType::Video, "image-to-video"),
        Output::Video => (ModelType::Video, "text-to-video"),
        Output::Image if image_input => (ModelType::Diffusion, "image-to-image"),
        Output::Image => (ModelType::Diffusion, "text-to-image"),
        Output::Audio => (ModelType::Audio, "text-to-audio"),
    };
    Some(DiffusersPipelineClass {
        pipeline_class: pipeline_class.to_string(),
        model_type,
        task,
    })
}

/// Classify the `model_index.json` text of a package (local or remote).
pub(crate) fn classify_diffusers_model_index_text(text: &str) -> Option<DiffusersPipelineClass> {
    classify_diffusers_pipeline(&serde_json::from_str::<Value>(text).ok()?)
}

/// Classify the package in `model_dir` from its top-level `model_index.json`.
/// `None` when there is none, it is unreadable, or it names no known output.
/// Blocking.
pub(crate) fn classify_diffusers_directory(model_dir: &Path) -> Option<DiffusersPipelineClass> {
    use std::io::Read;
    let file = std::fs::File::open(model_dir.join("model_index.json")).ok()?;
    let mut text = String::new();
    file.take(MODEL_INDEX_LIMIT)
        .read_to_string(&mut text)
        .ok()?;
    classify_diffusers_model_index_text(&text)
}

/// The task a diffusers package of `category` performs, from its record:
/// image input declared by its pipeline class, or recorded by the pipeline
/// classification (an `image_encoder` component) for a task of the same
/// category, makes it image-conditioned. Used when re-projecting a record
/// whose category was read from its `model_index.json`.
pub(crate) fn diffusers_category_task(
    category: ModelType,
    pipeline_class: Option<&str>,
    recorded_task: Option<&str>,
    recorded_inputs: Option<&[String]>,
) -> Option<&'static str> {
    let recorded_image_input = recorded_task
        .is_some_and(|task| ModelType::from_pipeline_tag(task) == category)
        && recorded_inputs.is_some_and(|inputs| inputs.iter().any(|input| input == "image"));
    let image_input = recorded_image_input
        || pipeline_class
            .map(str::to_ascii_lowercase)
            .is_some_and(|class| contains_any(&class, IMAGE_INPUT_MARKERS));
    Some(match category {
        ModelType::Video if image_input => "image-to-video",
        ModelType::Video => "text-to-video",
        ModelType::Diffusion if image_input => "image-to-image",
        ModelType::Diffusion => "text-to-image",
        ModelType::Audio => "text-to-audio",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn classify(value: Value) -> Option<(ModelType, &'static str)> {
        classify_diffusers_pipeline(&value).map(|class| (class.model_type, class.task))
    }

    #[test]
    fn video_with_soundtrack_components_is_video() {
        // LTX-2: an audio VAE and a vocoder beside a video VAE and a 3D
        // transformer. Its primary output is video.
        assert_eq!(
            classify(json!({
                "_class_name": "LTX2Pipeline",
                "audio_vae": ["diffusers", "AutoencoderKLLTX2Audio"],
                "connectors": ["ltx2", "LTX2TextConnectors"],
                "scheduler": ["diffusers", "FlowMatchEulerDiscreteScheduler"],
                "text_encoder": ["transformers", "Gemma3ForConditionalGeneration"],
                "tokenizer": ["transformers", "GemmaTokenizerFast"],
                "transformer": ["diffusers", "LTX2VideoTransformer3DModel"],
                "vae": ["diffusers", "AutoencoderKLLTX2Video"],
                "vocoder": ["ltx2", "LTX2VocoderWithBWE"]
            })),
            Some((ModelType::Video, "text-to-video"))
        );
    }

    #[test]
    fn a_temporal_transformer_makes_a_pipeline_without_video_in_its_name_video() {
        assert_eq!(
            classify(json!({
                "_class_name": "WanPipeline",
                "scheduler": ["diffusers", "UniPCMultistepScheduler"],
                "text_encoder": ["transformers", "UMT5EncoderModel"],
                "tokenizer": ["transformers", "T5TokenizerFast"],
                "transformer": ["diffusers", "WanTransformer3DModel"],
                "vae": ["diffusers", "AutoencoderKLWan"]
            })),
            Some((ModelType::Video, "text-to-video"))
        );
    }

    #[test]
    fn an_image_to_video_pipeline_declares_image_input() {
        assert_eq!(
            classify(json!({
                "_class_name": "WanImageToVideoPipeline",
                "image_encoder": ["transformers", "CLIPVisionModel"],
                "image_processor": ["transformers", "CLIPImageProcessor"],
                "text_encoder": ["transformers", "UMT5EncoderModel"],
                "transformer": ["diffusers", "WanTransformer3DModel"],
                "vae": ["diffusers", "AutoencoderKLWan"]
            })),
            Some((ModelType::Video, "image-to-video"))
        );
    }

    #[test]
    fn image_pipelines_stay_image_generation() {
        assert_eq!(
            classify(json!({
                "_class_name": "StableDiffusionPipeline",
                "unet": ["diffusers", "UNet2DConditionModel"],
                "vae": ["diffusers", "AutoencoderKL"],
                "text_encoder": ["transformers", "CLIPTextModel"],
                "safety_checker": [null, null]
            })),
            Some((ModelType::Diffusion, "text-to-image"))
        );
        assert_eq!(
            classify(json!({
                "_class_name": "QwenImagePipeline",
                "transformer": ["diffusers", "QwenImageTransformer2DModel"],
                "vae": ["diffusers", "AutoencoderKLQwenImage"]
            })),
            Some((ModelType::Diffusion, "text-to-image"))
        );
        // A pipeline class that names an image output wins over a 3D
        // transformer it shares with a video family.
        assert_eq!(
            classify(json!({
                "_class_name": "Cosmos2TextToImagePipeline",
                "transformer": ["diffusers", "CosmosTransformer3DModel"],
                "vae": ["diffusers", "AutoencoderKLWan"]
            })),
            Some((ModelType::Diffusion, "text-to-image"))
        );
        assert_eq!(
            classify(json!({
                "_class_name": "StableDiffusionXLImg2ImgPipeline",
                "unet": ["diffusers", "UNet2DConditionModel"],
                "vae": ["diffusers", "AutoencoderKL"]
            })),
            Some((ModelType::Diffusion, "image-to-image"))
        );
    }

    #[test]
    fn audio_pipelines_are_audio() {
        assert_eq!(
            classify(json!({
                "_class_name": "AudioLDMPipeline",
                "unet": ["diffusers", "UNet2DConditionModel"],
                "vae": ["diffusers", "AutoencoderKL"],
                "vocoder": ["transformers", "SpeechT5HifiGan"]
            })),
            Some((ModelType::Audio, "text-to-audio"))
        );
        assert_eq!(
            classify(json!({
                "_class_name": "StableAudioPipeline",
                "transformer": ["diffusers", "StableAudioDiTModel"],
                "vae": ["diffusers", "AutoencoderOobleck"]
            })),
            Some((ModelType::Audio, "text-to-audio"))
        );
    }

    #[test]
    fn undeclared_or_unrecognised_pipelines_are_not_classified() {
        assert_eq!(
            classify(json!({"unet": ["diffusers", "UNet2DConditionModel"]})),
            None
        );
        assert_eq!(classify(json!({"_class_name": "Model"})), None);
        assert_eq!(
            classify(json!({"_class_name": "CustomPipeline", "prior": ["x", "PriorModel"]})),
            None
        );
        assert_eq!(classify(json!([1, 2])), None);
        assert_eq!(classify_diffusers_model_index_text("not json"), None);
    }

    #[test]
    fn recorded_pipeline_class_refines_the_category_task() {
        assert_eq!(
            diffusers_category_task(
                ModelType::Video,
                Some("LTX2ImageToVideoPipeline"),
                None,
                None
            ),
            Some("image-to-video")
        );
        assert_eq!(
            diffusers_category_task(ModelType::Video, Some("LTX2Pipeline"), None, None),
            Some("text-to-video")
        );
        assert_eq!(
            diffusers_category_task(ModelType::Audio, None, None, None),
            Some("text-to-audio")
        );
        assert_eq!(
            diffusers_category_task(ModelType::Llm, None, None, None),
            None
        );
        // Image input the classification recorded from an `image_encoder`
        // component survives re-projection; one recorded for another
        // category's task does not.
        let inputs = vec!["text".to_string(), "image".to_string()];
        assert_eq!(
            diffusers_category_task(
                ModelType::Video,
                Some("SkyReelsV2Pipeline"),
                Some("image-to-video"),
                Some(&inputs)
            ),
            Some("image-to-video")
        );
        assert_eq!(
            diffusers_category_task(
                ModelType::Video,
                Some("LTX2Pipeline"),
                Some("image-to-image"),
                Some(&inputs)
            ),
            Some("text-to-video")
        );
    }
}
