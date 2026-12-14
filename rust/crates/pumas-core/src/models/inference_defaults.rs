//! Inference settings schemas, by model.
//!
//! Models Pumas serves with saved settings have a surface in
//! [`super::inference_surfaces`]: Pumas owns those settings and applies them.
//! Every other model keeps the schemas below as metadata for other apps;
//! Pumas stores them without applying them. Used during import (to populate
//! metadata.json) and at read time (lazy fallback for models without
//! settings).

use serde_json::{json, Value};

use super::inference_surfaces::{ChatTemplateThinking, InferenceSurface, InferenceSurfaceFacts};
use super::model::{InferenceParamSchema, ModelMetadata, ParamConstraints, ParamType};

/// Return the stored-for-other-apps schema for a model type.
///
/// Returns `None` for model types without such a schema.
///
/// # Arguments
///
/// * `model_type` - e.g. "llm", "diffusion", "embedding"
/// * `file_format` - e.g. "gguf", "safetensors", "pickle"
/// * `subtype` - e.g. Some("dllm") for diffusion-decoding LLMs
pub fn default_inference_settings(
    model_type: &str,
    file_format: &str,
    subtype: Option<&str>,
) -> Option<Vec<InferenceParamSchema>> {
    if file_format == "basalt" {
        return Some(basalt_inference_settings());
    }
    match model_type {
        "llm" => {
            let mut params = common_llm_params();
            // dLLM-specific: diffusion decoding parameters
            if subtype == Some("dllm") {
                params.push(metadata_param(
                    "denoising_steps",
                    "Denoising Steps",
                    ParamType::Integer,
                    json!(8),
                    "Number of refinement iterations per block",
                    Some(1.0),
                    Some(64.0),
                ));
                params.push(metadata_param(
                    "block_length",
                    "Block Length",
                    ParamType::Integer,
                    json!(8),
                    "Tokens generated per diffusion block",
                    Some(1.0),
                    Some(64.0),
                ));
            }
            Some(params)
        }
        "diffusion" => Some(vec![
            metadata_param(
                "num_inference_steps",
                "Inference Steps",
                ParamType::Integer,
                json!(20),
                "Number of diffusion steps",
                Some(1.0),
                Some(150.0),
            ),
            metadata_param(
                "guidance_scale",
                "Guidance Scale",
                ParamType::Number,
                json!(7.0),
                "Classifier-free guidance scale",
                Some(1.0),
                Some(30.0),
            ),
            metadata_param(
                "width",
                "Width",
                ParamType::Integer,
                json!(1024),
                "Output image width in pixels",
                Some(64.0),
                Some(4096.0),
            ),
            metadata_param(
                "height",
                "Height",
                ParamType::Integer,
                json!(1024),
                "Output image height in pixels",
                Some(64.0),
                Some(4096.0),
            ),
            metadata_param(
                "seed",
                "Seed",
                ParamType::Integer,
                json!(-1),
                "Random seed (-1 = random)",
                Some(-1.0),
                None,
            ),
        ]),
        _ => None,
    }
}

/// The settings surface Pumas owns for a model, from its metadata, primary
/// file format and (for GGUF) chat template thinking controls.
pub fn inference_surface(
    metadata: &ModelMetadata,
    file_format: &str,
    thinking: ChatTemplateThinking,
) -> Option<InferenceSurface> {
    InferenceSurface::for_model(&InferenceSurfaceFacts {
        file_format,
        model_type: metadata.model_type.as_deref().unwrap_or(""),
        subtype: metadata.subtype.as_deref(),
        task: metadata.task_type_primary.as_deref(),
        thinking,
    })
}

/// Resolve the stored-for-other-apps schema with metadata-aware overrides.
///
/// Returns `None` for models whose settings Pumas owns: their schema comes
/// from their surface on every read and nothing is persisted for them until
/// a user saves a value.
pub fn resolve_inference_settings(
    metadata: &ModelMetadata,
    file_format: &str,
) -> Option<Vec<InferenceParamSchema>> {
    if inference_surface(metadata, file_format, ChatTemplateThinking::NONE).is_some() {
        return None;
    }
    let model_type = metadata.model_type.as_deref().unwrap_or("");
    let subtype = metadata.subtype.as_deref();
    let mut params = default_inference_settings(model_type, file_format, subtype)?;

    if model_type == "diffusion" && is_qwen_image_text_to_image(metadata) {
        replace_param(
            &mut params,
            &["guidance_scale", "cfg_scale"],
            metadata_param(
                "true_cfg_scale",
                "True CFG Scale",
                ParamType::Number,
                json!(4.0),
                "QwenImage true CFG scale. guidance_scale is ineffective for CFG.",
                Some(1.0),
                Some(30.0),
            ),
        );
    }

    Some(params)
}

fn replace_param(
    params: &mut Vec<InferenceParamSchema>,
    replaced_keys: &[&str],
    replacement: InferenceParamSchema,
) {
    if let Some(index) = params
        .iter()
        .position(|param| replaced_keys.contains(&param.key.as_str()))
    {
        params[index] = replacement;
    } else {
        params.push(replacement);
    }
}

fn is_qwen_image_text_to_image(metadata: &ModelMetadata) -> bool {
    let family_is_qwen = metadata
        .family
        .as_deref()
        .is_some_and(|family| family.eq_ignore_ascii_case("qwen"));

    if !family_is_qwen {
        return false;
    }

    let names = [
        metadata.official_name.as_deref(),
        metadata.cleaned_name.as_deref(),
        metadata.repo_id.as_deref(),
    ];

    names.iter().flatten().any(|value| {
        let lower = value.to_ascii_lowercase();
        lower.contains("qwen-image") && !lower.contains("edit")
    })
}

/// Basalt model settings. A null value delegates to the model pack or server.
pub fn basalt_inference_settings() -> Vec<InferenceParamSchema> {
    InferenceSurface::Basalt.settings()
}

/// Validate the supported sampling fields in a typed model operation.
pub fn validate_basalt_sampling_options(
    request: &serde_json::Map<String, Value>,
) -> crate::Result<()> {
    InferenceSurface::Basalt.validate_request_options(request)
}

/// Common LLM sampling parameters stored for other apps.
fn common_llm_params() -> Vec<InferenceParamSchema> {
    vec![
        metadata_param(
            "temperature",
            "Temperature",
            ParamType::Number,
            json!(0.7),
            "Sampling temperature (higher = more creative)",
            Some(0.0),
            Some(5.0),
        ),
        metadata_param(
            "top_p",
            "Top P",
            ParamType::Number,
            json!(0.9),
            "Nucleus sampling threshold",
            Some(0.0),
            Some(1.0),
        ),
        metadata_param(
            "top_k",
            "Top K",
            ParamType::Integer,
            json!(40),
            "Top-K sampling (0 = disabled)",
            Some(0.0),
            Some(1000.0),
        ),
        metadata_param(
            "repeat_penalty",
            "Repeat Penalty",
            ParamType::Number,
            json!(1.1),
            "Penalty for repeated tokens",
            Some(0.0),
            Some(5.0),
        ),
        metadata_param(
            "seed",
            "Seed",
            ParamType::Integer,
            json!(-1),
            "Random seed (-1 = random)",
            Some(-1.0),
            None,
        ),
    ]
}

/// One setting stored for other apps.
fn metadata_param(
    key: &str,
    label: &str,
    param_type: ParamType,
    default: Value,
    description: &str,
    min: Option<f64>,
    max: Option<f64>,
) -> InferenceParamSchema {
    InferenceParamSchema {
        key: key.into(),
        label: label.into(),
        param_type,
        default,
        description: Some(description.into()),
        constraints: Some(ParamConstraints {
            min,
            max,
            allowed_values: None,
        }),
        blank_means: None,
        runtimes: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_safetensors_llm_defaults() {
        let settings = default_inference_settings("llm", "safetensors", None).unwrap();
        let keys: Vec<&str> = settings.iter().map(|s| s.key.as_str()).collect();
        assert!(!keys.contains(&"gpu_layers"));
        assert!(!keys.contains(&"context_length"));
        assert!(keys.contains(&"temperature"));
    }

    #[test]
    fn gguf_text_models_have_an_owned_surface_and_no_import_placeholders() {
        let metadata = ModelMetadata {
            model_type: Some("llm".into()),
            ..Default::default()
        };
        assert!(resolve_inference_settings(&metadata, "gguf").is_none());
        assert!(matches!(
            inference_surface(&metadata, "gguf", ChatTemplateThinking::NONE),
            Some(InferenceSurface::GgufText { .. })
        ));
        // Run options own placement and context; the surface does not offer them.
        let keys: Vec<String> = inference_surface(&metadata, "gguf", ChatTemplateThinking::NONE)
            .unwrap()
            .settings()
            .into_iter()
            .map(|setting| setting.key)
            .collect();
        assert!(!keys
            .iter()
            .any(|key| key == "gpu_layers" || key == "context_length"));
    }

    #[test]
    fn test_dllm_gets_both_llm_and_diffusion_params() {
        let settings = default_inference_settings("llm", "safetensors", Some("dllm")).unwrap();
        let keys: Vec<&str> = settings.iter().map(|s| s.key.as_str()).collect();
        assert!(keys.contains(&"temperature"));
        assert!(keys.contains(&"denoising_steps"));
        assert!(keys.contains(&"block_length"));
    }

    #[test]
    fn test_diffusion_defaults() {
        let settings = default_inference_settings("diffusion", "safetensors", None).unwrap();
        let keys: Vec<&str> = settings.iter().map(|s| s.key.as_str()).collect();
        assert!(keys.contains(&"num_inference_steps"));
        assert!(keys.contains(&"guidance_scale"));
        assert!(keys.contains(&"width"));
        assert!(keys.contains(&"height"));
        assert!(keys.contains(&"seed"));
    }

    #[test]
    fn test_resolve_inference_settings_for_qwen_image_replaces_guidance_scale() {
        // A Qwen-Image package without a classified task is not a Torch
        // text-to-image surface, so its stored-for-other-apps schema applies.
        let metadata = ModelMetadata {
            model_type: Some("diffusion".into()),
            family: Some("Qwen".into()),
            official_name: Some("Qwen-Image-2512".into()),
            cleaned_name: Some("qwen-image-2512".into()),
            repo_id: Some("Qwen/Qwen-Image-2512".into()),
            ..Default::default()
        };

        let settings = resolve_inference_settings(&metadata, "safetensors").unwrap();
        let keys: Vec<&str> = settings.iter().map(|s| s.key.as_str()).collect();

        assert!(keys.contains(&"num_inference_steps"));
        assert!(keys.contains(&"true_cfg_scale"));
        assert!(keys.contains(&"width"));
        assert!(keys.contains(&"height"));
        assert!(!keys.contains(&"guidance_scale"));
    }

    #[test]
    fn torch_text_to_image_models_have_an_owned_surface() {
        let metadata = ModelMetadata {
            model_type: Some("diffusion".into()),
            task_type_primary: Some("text-to-image".into()),
            ..Default::default()
        };
        assert!(resolve_inference_settings(&metadata, "safetensors").is_none());
        assert_eq!(
            inference_surface(&metadata, "safetensors", ChatTemplateThinking::NONE),
            Some(InferenceSurface::TorchImage)
        );
    }

    #[test]
    fn test_unknown_type_returns_none() {
        assert!(default_inference_settings("embedding", "safetensors", None).is_none());
        assert!(default_inference_settings("audio", "gguf", None).is_none());
    }
}
