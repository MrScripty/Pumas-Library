//! External directory-root asset support for the model library.
//!
//! Milestone one supports diffusers-style text-to-image bundles that remain in
//! place on disk while Pumas stores only a metadata/registry artifact under the
//! library root.

use crate::error::{PumasError, Result};
use crate::model_library::diffusers_pipeline::{
    classify_diffusers_pipeline, DiffusersPipelineClass,
};
use crate::model_library::naming::normalize_name;
use crate::model_library::types::ModelType;
use crate::models::{
    resolve_inference_settings, AssetValidationError, AssetValidationState,
    BundleComponentManifestEntry, BundleComponentState, BundleFormat, ExternalDiffusersImportSpec,
    ImportState, ModelMetadata, StorageKind,
};
use serde_json::Value;
use std::path::{Component, Path, PathBuf};
use walkdir::WalkDir;

pub const MODEL_EXECUTION_CONTRACT_VERSION: u32 = 1;

#[derive(Debug, Clone)]
pub(crate) struct DiffusersValidationResult {
    pub entry_path: PathBuf,
    pub pipeline_class: Option<String>,
    /// What the declared pipeline generates, when its classes name it.
    pub classification: Option<DiffusersPipelineClass>,
    pub validation_state: AssetValidationState,
    pub validation_errors: Vec<AssetValidationError>,
    pub component_manifest: Vec<BundleComponentManifestEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiffusersBundleLookupHints {
    pub bundle_name: String,
    pub pipeline_class: Option<String>,
    pub name_or_path: Option<String>,
    pub diffusers_version: Option<String>,
}

pub(crate) struct DiffusersBundleMetadataSpec<'a> {
    pub family: &'a str,
    pub official_name: &'a str,
    pub repo_id: Option<&'a str>,
    pub tags: Option<&'a [String]>,
    pub source_path: &'a Path,
    pub storage_kind: StorageKind,
    pub match_source: &'a str,
    pub classification_source: &'a str,
    pub expected_files: Option<&'a [String]>,
    pub pipeline_tag: Option<&'a str>,
}

pub(crate) fn is_external_reference(metadata: &ModelMetadata) -> bool {
    metadata.storage_kind == Some(StorageKind::ExternalReference)
}

pub(crate) fn is_diffusers_bundle(metadata: &ModelMetadata) -> bool {
    metadata.bundle_format == Some(BundleFormat::DiffusersDirectory)
}

pub(crate) fn is_external_diffusers_bundle(metadata: &ModelMetadata) -> bool {
    is_external_reference(metadata) && is_diffusers_bundle(metadata)
}

pub(crate) fn validate_diffusers_directory_for_import(
    source_path: &Path,
) -> DiffusersValidationResult {
    validate_diffusers_directory(source_path, false)
}

pub(crate) fn revalidate_diffusers_directory(entry_path: &Path) -> DiffusersValidationResult {
    validate_diffusers_directory(entry_path, true)
}

fn describe_diffusers_directory(entry_path: &Path) -> Option<DiffusersValidationResult> {
    let validation = revalidate_diffusers_directory(entry_path);
    if validation.pipeline_class.is_some() || !validation.component_manifest.is_empty() {
        Some(validation)
    } else {
        None
    }
}

pub fn get_diffusers_component_manifest(
    entry_path: &Path,
) -> Option<Vec<BundleComponentManifestEntry>> {
    describe_diffusers_directory(entry_path).map(|validation| validation.component_manifest)
}

pub(crate) fn get_diffusers_bundle_lookup_hints(
    bundle_root: &Path,
) -> Option<DiffusersBundleLookupHints> {
    let bundle_name = bundle_root
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)?;

    let model_index_path = bundle_root.join("model_index.json");
    let model_index_data = std::fs::read_to_string(model_index_path).ok()?;
    let model_index: Value = serde_json::from_str(&model_index_data).ok()?;

    Some(diffusers_bundle_lookup_hints_from_json(
        bundle_name,
        &model_index,
    ))
}

pub(crate) fn diffusers_bundle_lookup_hints_from_json(
    bundle_name: String,
    model_index: &Value,
) -> DiffusersBundleLookupHints {
    DiffusersBundleLookupHints {
        bundle_name,
        pipeline_class: model_index
            .get("_class_name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        name_or_path: model_index
            .get("_name_or_path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        diffusers_version: model_index
            .get("_diffusers_version")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
    }
}

pub(crate) fn refresh_external_metadata_validation(metadata: &mut ModelMetadata) -> bool {
    if !is_external_diffusers_bundle(metadata) {
        return false;
    }

    let entry_path = metadata
        .entry_path
        .clone()
        .or_else(|| metadata.source_path.clone());
    let Some(entry_path) = entry_path else {
        let next_errors = vec![AssetValidationError {
            code: "missing_entry_path".to_string(),
            message: "external asset metadata is missing entry_path".to_string(),
            path: None,
        }];
        let changed = metadata.validation_state != Some(AssetValidationState::Invalid)
            || metadata.validation_errors.as_ref() != Some(&next_errors);
        metadata.validation_state = Some(AssetValidationState::Invalid);
        metadata.validation_errors = Some(next_errors);
        return changed;
    };

    let validation = revalidate_diffusers_directory(Path::new(&entry_path));
    apply_validation_result(metadata, &validation)
}

pub(crate) fn build_external_diffusers_metadata(
    spec: &ExternalDiffusersImportSpec,
    validation: &DiffusersValidationResult,
    model_id: &str,
) -> ModelMetadata {
    let source_path = Path::new(&spec.source_path);
    let metadata_spec = DiffusersBundleMetadataSpec {
        family: &spec.family,
        official_name: &spec.official_name,
        repo_id: spec.repo_id.as_deref(),
        tags: spec.tags.as_deref(),
        source_path,
        storage_kind: StorageKind::ExternalReference,
        match_source: "external_reference",
        classification_source: "external-diffusers-import",
        expected_files: None,
        // A local directory has no repository task tag; its own pipeline
        // declares the task.
        pipeline_tag: None,
    };
    build_diffusers_bundle_metadata(&metadata_spec, validation, model_id)
}

pub(crate) fn build_diffusers_bundle_metadata(
    spec: &DiffusersBundleMetadataSpec<'_>,
    validation: &DiffusersValidationResult,
    model_id: &str,
) -> ModelMetadata {
    let now = chrono::Utc::now().to_rfc3339();
    let cleaned_name = normalize_name(spec.official_name);
    let validation_errors = if validation.validation_errors.is_empty() {
        None
    } else {
        Some(validation.validation_errors.clone())
    };
    // The category and task are what the declared pipeline generates. A
    // repository task tag stays recorded as evidence; one that names another
    // category asks for review instead of overruling the package.
    let classification = validation.classification.as_ref();
    let model_type = classification.map_or(ModelType::Unknown, |class| class.model_type);
    let task = classification.map(|class| class.task);
    let signature = task.map(crate::model_library::task_signature::normalize_task_signature);
    let tag_conflict = spec.pipeline_tag.is_some_and(|tag| {
        let tag_type = ModelType::from_pipeline_tag(tag);
        tag_type != ModelType::Unknown && tag_type != model_type
    });
    let review_reasons = if tag_conflict {
        vec!["model-type-hint-conflict".to_string()]
    } else {
        Vec::new()
    };
    let mut metadata = ModelMetadata {
        schema_version: Some(2),
        model_id: Some(model_id.to_string()),
        family: Some(spec.family.to_string()),
        model_type: Some(model_type.as_str().to_string()),
        official_name: Some(spec.official_name.to_string()),
        cleaned_name: Some(cleaned_name),
        tags: spec.tags.map(|tags| tags.to_vec()),
        repo_id: spec.repo_id.map(str::to_string),
        source_path: Some(spec.source_path.display().to_string()),
        entry_path: Some(validation.entry_path.display().to_string()),
        storage_kind: Some(spec.storage_kind),
        bundle_format: Some(BundleFormat::DiffusersDirectory),
        pipeline_class: validation.pipeline_class.clone(),
        import_state: Some(match validation.validation_state {
            AssetValidationState::Valid => ImportState::Ready,
            _ => ImportState::Failed,
        }),
        validation_state: Some(validation.validation_state),
        validation_errors,
        expected_files: spec.expected_files.map(|files| files.to_vec()),
        pipeline_tag: spec.pipeline_tag.or(task).map(str::to_string),
        task_type_primary: task.map(str::to_string),
        input_modalities: signature
            .as_ref()
            .map(|signature| signature.input_modalities.clone()),
        output_modalities: signature
            .as_ref()
            .map(|signature| signature.output_modalities.clone()),
        task_classification_source: Some(spec.classification_source.to_string()),
        task_classification_confidence: Some(1.0),
        model_type_resolution_source: Some(
            if classification.is_some() {
                crate::model_library::diffusers_pipeline::DIFFUSERS_PIPELINE_SOURCE
            } else {
                spec.classification_source
            }
            .to_string(),
        ),
        model_type_resolution_confidence: Some(if tag_conflict { 0.75 } else { 1.0 }),
        recommended_backend: Some("diffusers".to_string()),
        runtime_engine_hints: Some(vec!["diffusers".to_string(), "pytorch".to_string()]),
        requires_custom_code: Some(false),
        metadata_needs_review: Some(tag_conflict),
        review_reasons: Some(review_reasons),
        review_status: Some("pending".to_string()),
        match_source: Some(spec.match_source.to_string()),
        added_date: Some(now.clone()),
        updated_date: Some(now),
        size_bytes: Some(calculate_directory_size(&validation.entry_path)),
        license_status: Some("license_unknown".to_string()),
        ..Default::default()
    };

    metadata.inference_settings = resolve_inference_settings(&metadata, "diffusers");
    metadata
}

fn apply_validation_result(
    metadata: &mut ModelMetadata,
    validation: &DiffusersValidationResult,
) -> bool {
    let next_errors = if validation.validation_errors.is_empty() {
        None
    } else {
        Some(validation.validation_errors.clone())
    };
    let next_pipeline_class = validation.pipeline_class.clone();
    let next_entry_path = Some(validation.entry_path.display().to_string());

    let changed = metadata.validation_state != Some(validation.validation_state)
        || metadata.validation_errors != next_errors
        || metadata.pipeline_class != next_pipeline_class
        || metadata.entry_path != next_entry_path;

    metadata.validation_state = Some(validation.validation_state);
    metadata.validation_errors = next_errors;
    metadata.pipeline_class = next_pipeline_class;
    metadata.entry_path = next_entry_path;

    if changed {
        metadata.updated_date = Some(chrono::Utc::now().to_rfc3339());
    }

    changed
}

fn validate_diffusers_directory(path: &Path, allow_degraded: bool) -> DiffusersValidationResult {
    let fallback_entry_path = path.to_path_buf();
    let canonical_entry_path = match path.canonicalize() {
        Ok(canonical) => canonical,
        Err(err) => {
            return DiffusersValidationResult {
                entry_path: fallback_entry_path,
                pipeline_class: None,
                classification: None,
                validation_state: if allow_degraded {
                    AssetValidationState::Degraded
                } else {
                    AssetValidationState::Invalid
                },
                validation_errors: vec![AssetValidationError {
                    code: "path_not_found".to_string(),
                    message: format!("could not access external bundle root: {}", err),
                    path: Some(path.display().to_string()),
                }],
                component_manifest: Vec::new(),
            };
        }
    };

    if !canonical_entry_path.is_dir() {
        return DiffusersValidationResult {
            entry_path: canonical_entry_path.clone(),
            pipeline_class: None,
            classification: None,
            validation_state: if allow_degraded {
                AssetValidationState::Degraded
            } else {
                AssetValidationState::Invalid
            },
            validation_errors: vec![AssetValidationError {
                code: "path_not_directory".to_string(),
                message: "external bundle root must be a directory".to_string(),
                path: Some(canonical_entry_path.display().to_string()),
            }],
            component_manifest: Vec::new(),
        };
    }

    let model_index_path = canonical_entry_path.join("model_index.json");
    let model_index_data = match std::fs::read_to_string(&model_index_path) {
        Ok(data) => data,
        Err(err) => {
            return DiffusersValidationResult {
                entry_path: canonical_entry_path.clone(),
                pipeline_class: None,
                classification: None,
                validation_state: if allow_degraded {
                    AssetValidationState::Degraded
                } else {
                    AssetValidationState::Invalid
                },
                validation_errors: vec![AssetValidationError {
                    code: "missing_model_index".to_string(),
                    message: format!("missing model_index.json: {}", err),
                    path: Some(model_index_path.display().to_string()),
                }],
                component_manifest: Vec::new(),
            };
        }
    };

    let model_index: Value = match serde_json::from_str(&model_index_data) {
        Ok(json) => json,
        Err(err) => {
            return DiffusersValidationResult {
                entry_path: canonical_entry_path.clone(),
                pipeline_class: None,
                classification: None,
                validation_state: if allow_degraded {
                    AssetValidationState::Degraded
                } else {
                    AssetValidationState::Invalid
                },
                validation_errors: vec![AssetValidationError {
                    code: "invalid_model_index_json".to_string(),
                    message: format!("model_index.json is not valid JSON: {}", err),
                    path: Some(model_index_path.display().to_string()),
                }],
                component_manifest: Vec::new(),
            };
        }
    };

    let component_manifest =
        collect_diffusers_component_manifest(&canonical_entry_path, &model_index);
    validate_diffusers_model_index(
        canonical_entry_path,
        &model_index,
        allow_degraded,
        component_manifest,
    )
}

/// Copied bundles are classified from the held staged bytes and components.
/// Source validation only selects the copy strategy; it cannot certify the copy.
/// Return the exact index bytes used by this proof so publication can reject a
/// later metadata-affecting rewrite, including a still-valid pipeline/index.
pub(crate) fn validate_staged_diffusers_directory(
    stage: &super::DownloadRecoveryDestination,
    final_path: &Path,
) -> Result<(DiffusersValidationResult, Vec<u8>)> {
    use std::io::Read;
    let mut model_index_bytes = Vec::new();
    stage
        .open_import_file("model_index.json")?
        .read_to_end(&mut model_index_bytes)?;
    let model_index: Value = serde_json::from_slice(&model_index_bytes)?;
    let mut observation_error = None;
    let manifest = collect_diffusers_component_manifest_with(&model_index, |path| {
        let relative = path
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/");
        match stage.import_component_exists(&relative) {
            Ok(true) => BundleComponentState::Present,
            Ok(false) => BundleComponentState::Missing,
            Err(error) => {
                if observation_error.is_none() {
                    observation_error = Some(error);
                }
                BundleComponentState::Unreadable
            }
        }
    });
    if let Some(error) = observation_error {
        return Err(error.into());
    }
    Ok((
        validate_diffusers_model_index(final_path.to_path_buf(), &model_index, false, manifest),
        model_index_bytes,
    ))
}

fn validate_diffusers_model_index(
    canonical_entry_path: PathBuf,
    model_index: &Value,
    allow_degraded: bool,
    component_manifest: Vec<BundleComponentManifestEntry>,
) -> DiffusersValidationResult {
    let model_index_path = canonical_entry_path.join("model_index.json");
    let pipeline_class = model_index
        .get("_class_name")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);

    let Some(pipeline_class) = pipeline_class else {
        return DiffusersValidationResult {
            entry_path: canonical_entry_path.clone(),
            pipeline_class: None,
            classification: None,
            validation_state: if allow_degraded {
                AssetValidationState::Degraded
            } else {
                AssetValidationState::Invalid
            },
            validation_errors: vec![AssetValidationError {
                code: "missing_pipeline_class".to_string(),
                message: "model_index.json is missing _class_name".to_string(),
                path: Some(model_index_path.display().to_string()),
            }],
            component_manifest: Vec::new(),
        };
    };

    let Some(classification) = classify_diffusers_pipeline(model_index) else {
        return DiffusersValidationResult {
            entry_path: canonical_entry_path.clone(),
            classification: None,
            validation_state: if allow_degraded {
                AssetValidationState::Degraded
            } else {
                AssetValidationState::Invalid
            },
            validation_errors: vec![AssetValidationError {
                code: "unsupported_pipeline".to_string(),
                message: format!(
                    "the classes model_index.json declares for {pipeline_class} name no video, \
                     image or audio output"
                ),
                path: Some(model_index_path.display().to_string()),
            }],
            component_manifest: Vec::new(),
            pipeline_class: Some(pipeline_class),
        };
    };

    let validation_errors = collect_component_validation_errors(&component_manifest);

    let validation_state = if validation_errors.is_empty() {
        AssetValidationState::Valid
    } else if allow_degraded {
        AssetValidationState::Degraded
    } else {
        AssetValidationState::Invalid
    };

    DiffusersValidationResult {
        entry_path: canonical_entry_path,
        pipeline_class: Some(pipeline_class),
        classification: Some(classification),
        validation_state,
        validation_errors,
        component_manifest,
    }
}

fn collect_diffusers_component_manifest(
    bundle_root: &Path,
    model_index: &Value,
) -> Vec<BundleComponentManifestEntry> {
    collect_diffusers_component_manifest_with(model_index, |path| {
        let candidate_path = bundle_root.join(path);
        if !candidate_path.exists() {
            BundleComponentState::Missing
        } else {
            match candidate_path.canonicalize() {
                Ok(canonical_component) => {
                    if canonical_component.starts_with(bundle_root) {
                        BundleComponentState::Present
                    } else {
                        BundleComponentState::PathEscape
                    }
                }
                Err(_) => BundleComponentState::Unreadable,
            }
        }
    })
}

fn collect_diffusers_component_manifest_with(
    model_index: &Value,
    mut inspect: impl FnMut(&Path) -> BundleComponentState,
) -> Vec<BundleComponentManifestEntry> {
    let Some(components) = model_index.as_object() else {
        return Vec::new();
    };

    let mut manifest = Vec::new();
    for (component_name, component_value) in components {
        if component_name.starts_with('_')
            || !is_diffusers_component_entry(component_value)
            || is_optional_component_marker(component_value)
        {
            continue;
        }

        let (source_library, class_name) = parse_component_signature(component_value);
        let relative_path = component_name.clone();
        let state = match normalized_component_relative_path(component_name) {
            Ok(path) => inspect(&path),
            Err(_) => BundleComponentState::PathEscape,
        };

        manifest.push(BundleComponentManifestEntry {
            name: component_name.clone(),
            relative_path,
            source_library,
            class_name,
            state,
        });
    }

    manifest.sort_by(|left, right| left.name.cmp(&right.name));
    manifest
}

fn parse_component_signature(value: &Value) -> (Option<String>, Option<String>) {
    let Some(entries) = value.as_array() else {
        return (None, None);
    };
    let source_library = entries
        .first()
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let class_name = entries
        .get(1)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    (source_library, class_name)
}

fn collect_component_validation_errors(
    component_manifest: &[BundleComponentManifestEntry],
) -> Vec<AssetValidationError> {
    component_manifest
        .iter()
        .filter_map(|component| match component.state {
            BundleComponentState::Present => None,
            BundleComponentState::Missing => Some(AssetValidationError {
                code: "missing_component".to_string(),
                message: format!("referenced component '{}' is missing", component.name),
                path: Some(component.relative_path.clone()),
            }),
            BundleComponentState::Unreadable => Some(AssetValidationError {
                code: "component_unreadable".to_string(),
                message: format!("could not access referenced component '{}'", component.name),
                path: Some(component.relative_path.clone()),
            }),
            BundleComponentState::PathEscape => Some(AssetValidationError {
                code: "path_escape".to_string(),
                message: format!(
                    "component '{}' must remain inside the bundle root",
                    component.name
                ),
                path: Some(component.relative_path.clone()),
            }),
        })
        .collect()
}

pub(crate) fn normalized_component_relative_path(component_name: &str) -> Result<PathBuf> {
    let candidate = PathBuf::from(component_name);
    if candidate.is_absolute() {
        return Err(PumasError::Validation {
            field: "component_name".to_string(),
            message: "component path must be relative to the bundle root".to_string(),
        });
    }

    if candidate.components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) {
        return Err(PumasError::Validation {
            field: "component_name".to_string(),
            message: "component path must remain inside the bundle root".to_string(),
        });
    }

    Ok(candidate)
}

pub(crate) fn is_optional_component_marker(value: &Value) -> bool {
    value.is_null()
        || value
            .as_array()
            .is_some_and(|entries| entries.iter().all(Value::is_null))
}

pub(crate) fn is_diffusers_component_entry(value: &Value) -> bool {
    matches!(value, Value::Array(entries) if !entries.is_empty())
}

/// A `model_index.json` declares a diffusers pipeline whose classes name what
/// it generates (video, images or audio). Other packages are not diffusers
/// bundles Pumas can classify.
pub(crate) fn is_supported_diffusers_pipeline(model_index: &Value) -> bool {
    classify_diffusers_pipeline(model_index).is_some()
}

/// Bytes of the package's own files. Pumas's control documents
/// (`metadata.json`, `overrides.json`, hidden markers and receipts) are not
/// part of the package, and which of them exist depends on how the package
/// arrived, so they are not counted.
fn calculate_directory_size(path: &Path) -> u64 {
    WalkDir::new(path)
        .into_iter()
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry
                .path()
                .strip_prefix(path)
                .ok()
                .and_then(Path::to_str)
                .map(|relative| relative.replace('\\', "/"))
                .is_some_and(|relative| {
                    !crate::model_library::companion_files::is_reserved_model_path(&relative)
                })
        })
        .filter(|entry| {
            crate::model_library::volumes::placement::is_payload_file(
                entry.path(),
                entry.file_type(),
            )
        })
        .filter_map(|entry| std::fs::metadata(entry.path()).ok())
        .map(|metadata| metadata.len())
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn create_valid_bundle() -> (TempDir, PathBuf) {
        let temp_dir = TempDir::new().unwrap();
        let bundle_root = temp_dir.path().join("tiny-sd-turbo");
        fs::create_dir_all(bundle_root.join("unet")).unwrap();
        fs::create_dir_all(bundle_root.join("vae")).unwrap();
        fs::create_dir_all(bundle_root.join("text_encoder")).unwrap();
        fs::create_dir_all(bundle_root.join("tokenizer")).unwrap();
        fs::write(
            bundle_root.join("model_index.json"),
            r#"{
  "_class_name": "StableDiffusionPipeline",
  "unet": ["diffusers", "UNet2DConditionModel"],
  "vae": ["diffusers", "AutoencoderKL"],
  "text_encoder": ["transformers", "CLIPTextModel"],
  "tokenizer": ["transformers", "CLIPTokenizer"]
}"#,
        )
        .unwrap();

        (temp_dir, bundle_root)
    }

    #[test]
    fn validates_supported_diffusers_bundle() {
        let (_temp_dir, bundle_root) = create_valid_bundle();

        let result = validate_diffusers_directory_for_import(&bundle_root);

        assert_eq!(result.validation_state, AssetValidationState::Valid);
        assert!(result.validation_errors.is_empty());
        assert_eq!(
            result.pipeline_class.as_deref(),
            Some("StableDiffusionPipeline")
        );
    }

    #[test]
    fn rejects_missing_model_index() {
        let temp_dir = TempDir::new().unwrap();
        let bundle_root = temp_dir.path().join("bundle");
        fs::create_dir_all(&bundle_root).unwrap();

        let result = validate_diffusers_directory_for_import(&bundle_root);

        assert_eq!(result.validation_state, AssetValidationState::Invalid);
        assert_eq!(result.validation_errors[0].code, "missing_model_index");
    }

    #[test]
    fn rejects_missing_referenced_component() {
        let (_temp_dir, bundle_root) = create_valid_bundle();
        fs::remove_dir_all(bundle_root.join("vae")).unwrap();

        let result = validate_diffusers_directory_for_import(&bundle_root);

        assert_eq!(result.validation_state, AssetValidationState::Invalid);
        assert!(result
            .validation_errors
            .iter()
            .any(|error| error.code == "missing_component"));
    }

    #[test]
    fn ignores_non_component_model_index_fields() {
        let temp_dir = TempDir::new().unwrap();
        let bundle_root = temp_dir.path().join("tiny-sd-turbo");
        fs::create_dir_all(bundle_root.join("scheduler")).unwrap();
        fs::create_dir_all(bundle_root.join("text_encoder")).unwrap();
        fs::create_dir_all(bundle_root.join("tokenizer")).unwrap();
        fs::create_dir_all(bundle_root.join("unet")).unwrap();
        fs::create_dir_all(bundle_root.join("vae")).unwrap();
        fs::write(
            bundle_root.join("model_index.json"),
            r#"{
  "_class_name": "StableDiffusionPipeline",
  "_diffusers_version": "0.32.0",
  "_name_or_path": "stabilityai/sd-turbo",
  "feature_extractor": [null, null],
  "image_encoder": [null, null],
  "requires_safety_checker": true,
  "safety_checker": [null, null],
  "scheduler": ["diffusers", "EulerDiscreteScheduler"],
  "text_encoder": ["transformers", "CLIPTextModel"],
  "tokenizer": ["transformers", "CLIPTokenizer"],
  "unet": ["diffusers", "UNet2DConditionModel"],
  "vae": ["diffusers", "AutoencoderTiny"]
}"#,
        )
        .unwrap();

        let result = validate_diffusers_directory_for_import(&bundle_root);

        assert_eq!(result.validation_state, AssetValidationState::Valid);
        assert!(result.validation_errors.is_empty());
        let component_names: Vec<&str> = result
            .component_manifest
            .iter()
            .map(|component| component.name.as_str())
            .collect();
        assert_eq!(
            component_names,
            vec!["scheduler", "text_encoder", "tokenizer", "unet", "vae"]
        );
        assert!(result
            .component_manifest
            .iter()
            .all(|component| component.state == BundleComponentState::Present));
    }

    #[test]
    fn revalidation_marks_missing_bundle_as_degraded() {
        let temp_dir = TempDir::new().unwrap();
        let bundle_root = temp_dir.path().join("missing-bundle");

        let result = revalidate_diffusers_directory(&bundle_root);

        assert_eq!(result.validation_state, AssetValidationState::Degraded);
        assert_eq!(result.validation_errors[0].code, "path_not_found");
    }

    #[test]
    fn extracts_lookup_hints_from_diffusers_bundle() {
        let temp_dir = TempDir::new().unwrap();
        let bundle_root = temp_dir.path().join("tiny-sd-turbo");
        fs::create_dir_all(&bundle_root).unwrap();
        fs::write(
            bundle_root.join("model_index.json"),
            r#"{
  "_class_name": "StableDiffusionPipeline",
  "_name_or_path": "stabilityai/sd-turbo",
  "unet": ["diffusers", "UNet2DConditionModel"]
}"#,
        )
        .unwrap();

        let hints = get_diffusers_bundle_lookup_hints(&bundle_root).unwrap();

        assert_eq!(hints.bundle_name, "tiny-sd-turbo");
        assert_eq!(
            hints.pipeline_class.as_deref(),
            Some("StableDiffusionPipeline")
        );
        assert_eq!(hints.name_or_path.as_deref(), Some("stabilityai/sd-turbo"));
        assert_eq!(hints.diffusers_version, None);
    }
}
