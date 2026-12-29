//! Model metadata types.

use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashMap;

use crate::conversion::ConversionSource;

/// Hashes for a model's primary file.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ModelHashes {
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub blake3: Option<String>,
}

/// Custom deserializer that accepts either a string or array of strings for base_model.
/// Returns the first element if array, or the string itself.
fn deserialize_string_or_vec<'de, D>(deserializer: D) -> Result<Option<Vec<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    use serde::de;

    struct StringOrVec;

    impl<'de> de::Visitor<'de> for StringOrVec {
        type Value = Option<Vec<String>>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("null, a string, or an array of strings")
        }

        fn visit_none<E>(self) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            Ok(None)
        }

        fn visit_unit<E>(self) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            Ok(None)
        }

        fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            Ok(Some(vec![value.to_string()]))
        }

        fn visit_string<E>(self, value: String) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            Ok(Some(vec![value]))
        }

        fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
        where
            A: de::SeqAccess<'de>,
        {
            let mut vec = Vec::new();
            while let Some(item) = seq.next_element::<String>()? {
                vec.push(item);
            }
            if vec.is_empty() {
                Ok(None)
            } else {
                Ok(Some(vec))
            }
        }
    }

    deserializer.deserialize_any(StringOrVec)
}

/// Custom deserializer for inference_settings that accepts null, an array, or
/// an object (legacy format). Objects are discarded as `None` since the field
/// was changed from a HashMap to Vec<InferenceParamSchema>.
fn deserialize_inference_settings<'de, D>(
    deserializer: D,
) -> Result<Option<Vec<InferenceParamSchema>>, D::Error>
where
    D: Deserializer<'de>,
{
    use serde::de;

    struct ArrayOrObject;

    impl<'de> de::Visitor<'de> for ArrayOrObject {
        type Value = Option<Vec<InferenceParamSchema>>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("null, an array of InferenceParamSchema, or an object (ignored)")
        }

        fn visit_none<E>(self) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            Ok(None)
        }

        fn visit_unit<E>(self) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            Ok(None)
        }

        fn visit_seq<A>(self, seq: A) -> Result<Self::Value, A::Error>
        where
            A: de::SeqAccess<'de>,
        {
            let vec: Vec<InferenceParamSchema> =
                de::Deserialize::deserialize(de::value::SeqAccessDeserializer::new(seq))?;
            if vec.is_empty() {
                Ok(None)
            } else {
                Ok(Some(vec))
            }
        }

        fn visit_map<M>(self, mut map: M) -> Result<Self::Value, M::Error>
        where
            M: de::MapAccess<'de>,
        {
            // Drain the map to keep the deserializer happy, then discard.
            while let Some((_, _)) = map.next_entry::<de::IgnoredAny, de::IgnoredAny>()? {}
            Ok(None)
        }
    }

    deserializer.deserialize_any(ArrayOrObject)
}

/// Metadata about an individual file in a model directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ModelFileInfo {
    pub name: String,
    #[serde(default)]
    pub original_name: Option<String>,
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub blake3: Option<String>,
}

/// Data type for an inference parameter.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum ParamType {
    Number,
    Integer,
    String,
    Boolean,
}

/// Constraints on an inference parameter value.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ParamConstraints {
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    /// If set, value must be one of these (enum-style dropdown).
    #[serde(default)]
    pub allowed_values: Option<Vec<serde_json::Value>>,
}

/// Describes a single configurable inference parameter with its type,
/// default value, and optional constraints.
///
/// Downstream consumers (e.g. Pantograph node graph) use this schema
/// to dynamically render UI controls for model-specific settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct InferenceParamSchema {
    /// Machine-readable key (e.g. "context_length", "denoising_steps").
    pub key: String,
    /// Human-readable label (e.g. "Context Length").
    pub label: String,
    /// Data type of this parameter.
    pub param_type: ParamType,
    /// The value requests use when they omit this parameter. On settings
    /// Pumas applies this is the saved value, and null leaves the runtime's
    /// or model's own default in place.
    pub default: serde_json::Value,
    /// Optional description / tooltip.
    #[serde(default)]
    pub description: Option<String>,
    /// Optional numeric/enum constraints.
    #[serde(default)]
    pub constraints: Option<ParamConstraints>,
    /// What leaving the value blank means (for example "Model default").
    /// Present when a blank value is valid and is not sent to the runtime.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blank_means: Option<String>,
    /// How each serving runtime treats a saved value. Present only on
    /// settings Pumas applies; absent on settings stored for other apps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtimes: Option<Vec<InferenceSettingRuntime>>,
}

/// Whether one serving runtime applies a saved inference setting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct InferenceSettingRuntime {
    pub provider: super::RuntimeProviderId,
    /// True when Pumas sends a saved value to this runtime.
    pub applied: bool,
    /// Why the runtime does not apply the setting. Present when not applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<InferenceSettingRefusal>,
    /// A reason when not applied, or a qualification when applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Stable reasons a runtime does not apply a saved setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum InferenceSettingRefusal {
    /// The API Pumas uses for this runtime has no field for the setting.
    NotAcceptedByRuntime,
}

/// Reference to a dependency binding row for this model.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub struct DependencyBindingRef {
    #[serde(default)]
    pub binding_id: Option<String>,
    #[serde(default)]
    pub profile_id: Option<String>,
    #[serde(default)]
    pub profile_version: Option<i64>,
    #[serde(default)]
    pub binding_kind: Option<String>,
    #[serde(default)]
    pub backend_key: Option<String>,
    #[serde(default)]
    pub platform_selector: Option<String>,
}

/// Stored artifact metadata for license/model-card governance.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub struct MetadataArtifactRef {
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub source_url: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
}

/// Ownership/storage classification for a model asset.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum StorageKind {
    /// Model files are owned and stored inside the library root.
    LibraryOwned,
    /// Library stores only a registry artifact; executable files stay external.
    ExternalReference,
}

/// Bundle layout classification for multi-file executable assets.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum BundleFormat {
    /// Directory rooted by `model_index.json` for diffusers pipelines.
    DiffusersDirectory,
}

/// Lifecycle state of a model import/registration flow.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum ImportState {
    /// Registry artifact exists, but import/validation is not complete yet.
    Pending,
    /// Import completed and the asset is currently usable.
    Ready,
    /// Import could not produce a usable asset contract.
    Failed,
}

/// Producer-owned identity of a copied import's durable publication receipt.
/// Absence preserves the contract of assets created before this protocol.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ImportPublicationIdentity {
    pub version: u32,
    pub id: String,
    pub confirmed: bool,
}

fn import_publication_ready(
    identity: Option<&ImportPublicationIdentity>,
    import_state: Option<ImportState>,
    validation_state: Option<AssetValidationState>,
) -> bool {
    identity.is_none_or(|identity| {
        identity.version == 1
            && uuid::Uuid::parse_str(&identity.id).is_ok_and(|id| !id.is_nil())
            && identity.confirmed
            && import_state == Some(ImportState::Ready)
            && validation_state == Some(AssetValidationState::Valid)
    })
}

/// Index/cache projections must not let cached facts promote an unconfirmed
/// copied import. Malformed new identities fail closed; legacy rows are unchanged.
pub(crate) fn copied_import_ready_value(metadata: &serde_json::Value) -> bool {
    let Some(value) = metadata
        .get("import_publication")
        .filter(|value| !value.is_null())
    else {
        return true;
    };
    let Ok(identity) = serde_json::from_value::<ImportPublicationIdentity>(value.clone()) else {
        return false;
    };
    import_publication_ready(
        Some(&identity),
        metadata
            .get("import_state")
            .and_then(|value| serde_json::from_value(value.clone()).ok()),
        metadata
            .get("validation_state")
            .and_then(|value| serde_json::from_value(value.clone()).ok()),
    )
}

impl ModelMetadata {
    pub(crate) fn copied_import_ready(&self) -> bool {
        import_publication_ready(
            self.import_publication.as_ref(),
            self.import_state,
            self.validation_state,
        )
    }
}

/// Current validation health of an external asset reference.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum AssetValidationState {
    /// Asset is present and satisfies the current validation rules.
    Valid,
    /// Registry exists, but asset drift or partial loss has reduced usability.
    Degraded,
    /// Asset cannot be executed under the supported contract.
    Invalid,
}

/// Current-state validation finding for an external asset.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct AssetValidationError {
    pub code: String,
    pub message: String,
    #[serde(default)]
    pub path: Option<String>,
}

/// Presence/state of a bundle component derived from bundle metadata.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum BundleComponentState {
    Present,
    Missing,
    Unreadable,
    PathEscape,
}

/// Derived component metadata for a directory-root bundle model.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct BundleComponentManifestEntry {
    pub name: String,
    pub relative_path: String,
    #[serde(default)]
    pub source_library: Option<String>,
    #[serde(default)]
    pub class_name: Option<String>,
    pub state: BundleComponentState,
}

/// Normalized HuggingFace evidence captured for a model.
///
/// This preserves the source facts used for classification so local re-evaluation
/// does not need to reconstruct transient remote hints after download/import.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct HuggingFaceEvidence {
    #[serde(default)]
    pub repo_id: Option<String>,
    #[serde(default)]
    pub captured_at: Option<String>,
    /// Normalized remote kind used by search/download classification.
    #[serde(default)]
    pub remote_kind: Option<String>,
    /// Raw or inferred HuggingFace pipeline tag.
    #[serde(default)]
    pub pipeline_tag: Option<String>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub architectures: Option<Vec<String>>,
    #[serde(default)]
    pub config_model_type: Option<String>,
    #[serde(default)]
    pub sibling_filenames: Option<Vec<String>>,
    #[serde(default)]
    pub selected_filenames: Option<Vec<String>>,
    #[serde(default)]
    pub requested_model_type: Option<String>,
    #[serde(default)]
    pub requested_pipeline_tag: Option<String>,
    #[serde(default)]
    pub requested_quant: Option<String>,
}

/// Canonical metadata stored with each model directory.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub struct ModelMetadata {
    #[serde(default)]
    pub schema_version: Option<u32>,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub family: Option<String>,
    #[serde(default)]
    pub model_type: Option<String>,
    #[serde(default)]
    pub subtype: Option<String>,
    #[serde(default)]
    pub official_name: Option<String>,
    #[serde(default)]
    pub cleaned_name: Option<String>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_string_or_vec")]
    pub base_model: Option<Vec<String>>,
    #[serde(default)]
    pub preview_image: Option<String>,
    #[serde(default)]
    pub release_date: Option<String>,
    #[serde(default)]
    pub download_url: Option<String>,
    #[serde(default)]
    pub model_card: Option<HashMap<String, serde_json::Value>>,
    #[serde(default, deserialize_with = "deserialize_inference_settings")]
    pub inference_settings: Option<Vec<InferenceParamSchema>>,
    /// Revision of the stored `inference_settings` for settings Pumas
    /// applies. Absent on settings written before Pumas applied them, whose
    /// import-time placeholder values are not choices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inference_settings_revision: Option<u32>,
    #[serde(default)]
    pub compatible_apps: Option<Vec<String>>,
    #[serde(default)]
    pub hashes: Option<ModelHashes>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub added_date: Option<String>,
    #[serde(default)]
    pub updated_date: Option<String>,
    #[serde(default)]
    pub size_bytes: Option<u64>,
    #[serde(default)]
    pub files: Option<Vec<ModelFileInfo>>,
    // Metadata source tracking
    #[serde(default)]
    pub match_source: Option<String>,
    #[serde(default)]
    pub match_method: Option<String>,
    #[serde(default)]
    pub match_confidence: Option<f64>,
    // Offline fallback tracking
    #[serde(default)]
    pub pending_online_lookup: Option<bool>,
    #[serde(default)]
    pub lookup_attempts: Option<u32>,
    #[serde(default)]
    pub last_lookup_attempt: Option<String>,
    /// Outcome of the last reverse lookup of this record's source, manual or
    /// automatic. Absent until a lookup reached an answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_lookup: Option<super::SourceLookupRecord>,
    // Conversion provenance tracking
    #[serde(default)]
    pub conversion_source: Option<ConversionSource>,
    /// Sentence-transformers declarations (pooling, normalization, scoring)
    /// resolved from the package or its upstream lineage (ADR 0007).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sentence_transformers:
        Option<crate::model_library::declarations::SentenceTransformersDeclarations>,
    /// Which file fills each of the model's runtime component slots, for
    /// models a runtime loads from several files (ADR 0011, ADR 0012). Boxed: metadata
    /// is held in many request frames, and the box keeps it one pointer
    /// larger, not a whole declaration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub components: Option<Box<crate::model_library::components::ModelComponents>>,
    // Download provenance
    /// HuggingFace repository ID (e.g. "TheBloke/Llama-2-7B-GGUF").
    #[serde(default)]
    pub repo_id: Option<String>,
    /// Earlier IDs of `repo_id`: names the Hub redirected to it after the
    /// publisher renamed or moved the repository, oldest first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id_aliases: Option<Vec<String>>,
    /// Upstream publisher or organization segment from the repository ID.
    #[serde(default)]
    pub publisher: Option<String>,
    /// Transformers-style architecture/config family used for library layout.
    #[serde(default)]
    pub architecture_family: Option<String>,
    /// HuggingFace config `model_type` when available.
    #[serde(default)]
    pub config_model_type: Option<String>,
    /// Stable selected artifact identity within the upstream repository.
    #[serde(default)]
    pub selected_artifact_id: Option<String>,
    /// Requested artifact files that define the selected artifact.
    #[serde(default)]
    pub selected_artifact_files: Option<Vec<String>>,
    /// Requested quantization selector, normalized for artifact identity.
    #[serde(default)]
    pub selected_artifact_quant: Option<String>,
    /// Upstream revision used for the selected artifact.
    #[serde(default)]
    pub upstream_revision: Option<String>,
    /// Files that should exist for this model to be complete.
    /// Populated from the download file list; enables incomplete detection.
    #[serde(default)]
    pub expected_files: Option<Vec<String>>,
    /// Original imported asset location selected by the operator.
    #[serde(default)]
    pub source_path: Option<String>,
    /// Canonical executable root for runtime consumers.
    #[serde(default)]
    pub entry_path: Option<String>,
    /// Storage ownership classification for the model asset.
    #[serde(default)]
    pub storage_kind: Option<StorageKind>,
    /// Bundle layout format for executable directory-root assets.
    #[serde(default)]
    pub bundle_format: Option<BundleFormat>,
    /// Pipeline class derived from external bundle metadata when available.
    #[serde(default)]
    pub pipeline_class: Option<String>,
    /// Current import lifecycle state for this model asset.
    #[serde(default)]
    pub import_state: Option<ImportState>,
    /// Copied-import publication provenance; only its producing owner confirms it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub import_publication: Option<ImportPublicationIdentity>,
    /// Current health of the persisted asset reference.
    #[serde(default)]
    pub validation_state: Option<AssetValidationState>,
    /// Current-state asset validation findings.
    #[serde(default)]
    pub validation_errors: Option<Vec<AssetValidationError>>,
    /// Raw HuggingFace pipeline_tag (e.g. "automatic-speech-recognition").
    /// Cached for auditing and reclassification without re-querying HF.
    #[serde(default)]
    pub pipeline_tag: Option<String>,
    /// Normalized HuggingFace evidence used for local re-evaluation and auditing.
    #[serde(default)]
    pub huggingface_evidence: Option<HuggingFaceEvidence>,
    // Metadata v2 classification contract fields
    #[serde(default)]
    pub task_type_primary: Option<String>,
    #[serde(default)]
    pub task_type_secondary: Option<String>,
    #[serde(default)]
    pub input_modalities: Option<Vec<String>>,
    #[serde(default)]
    pub output_modalities: Option<Vec<String>>,
    #[serde(default)]
    pub task_classification_source: Option<String>,
    #[serde(default)]
    pub task_classification_confidence: Option<f64>,
    #[serde(default)]
    pub model_type_resolution_source: Option<String>,
    #[serde(default)]
    pub model_type_resolution_confidence: Option<f64>,
    #[serde(default)]
    pub recommended_backend: Option<String>,
    #[serde(default)]
    pub runtime_engine_hints: Option<Vec<String>>,
    #[serde(default)]
    pub dependency_bindings: Option<Vec<DependencyBindingRef>>,
    #[serde(default)]
    pub requires_custom_code: Option<bool>,
    #[serde(default)]
    pub custom_code_sources: Option<Vec<String>>,
    #[serde(default)]
    pub metadata_needs_review: Option<bool>,
    #[serde(default)]
    pub review_reasons: Option<Vec<String>>,
    #[serde(default)]
    pub review_status: Option<String>,
    #[serde(default)]
    pub reviewed_by: Option<String>,
    #[serde(default)]
    pub reviewed_at: Option<String>,
    #[serde(default)]
    pub model_card_artifact: Option<MetadataArtifactRef>,
    #[serde(default)]
    pub license_artifact: Option<MetadataArtifactRef>,
    #[serde(default)]
    pub license_status: Option<String>,
}

/// User overrides for model mapping.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub struct ModelOverrides {
    #[serde(default)]
    pub version_ranges: Option<HashMap<String, String>>,
}

/// Model data as returned by get_models API.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ModelData {
    pub model_type: String,
    #[serde(default)]
    pub official_name: Option<String>,
    #[serde(default)]
    pub cleaned_name: Option<String>,
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default)]
    pub added_date: Option<String>,
    #[serde(default)]
    pub related_available: Option<bool>,
}

/// HuggingFace model search result.
///
/// Note: Fields like `developer`, `kind`, `formats`, `quants`, and `url` are
/// non-optional to match frontend TypeScript expectations. The frontend cannot
/// handle null values for these fields. Use empty strings/arrays as defaults.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct HuggingFaceModel {
    pub repo_id: String,
    pub name: String,
    /// Developer/organization name (empty string if unknown)
    #[serde(default)]
    pub developer: String,
    /// Model kind/type (e.g., "text-generation", defaults to "unknown")
    #[serde(default = "default_kind")]
    pub kind: String,
    /// Supported formats (e.g., ["safetensors", "gguf"])
    #[serde(default)]
    pub formats: Vec<String>,
    /// Available quantization levels (e.g., ["Q4_K_M", "Q8_0"])
    #[serde(default)]
    pub quants: Vec<String>,
    /// Detailed download options with sizes
    #[serde(default)]
    pub download_options: Vec<DownloadOption>,
    /// URL to the model page (empty string if unknown)
    #[serde(default)]
    pub url: String,
    /// Release/last modified date
    #[serde(default)]
    pub release_date: Option<String>,
    /// Parsed HuggingFace cardData payload when available
    #[serde(default)]
    pub model_card: Option<HashMap<String, serde_json::Value>>,
    /// License identifier resolved from HuggingFace metadata
    #[serde(default)]
    pub license: Option<String>,
    /// Total download count
    #[serde(default)]
    pub downloads: Option<u64>,
    /// Total size in bytes (all files)
    #[serde(default)]
    pub total_size_bytes: Option<u64>,
    /// Size in bytes per quantization level
    #[serde(default)]
    pub quant_sizes: Option<HashMap<String, u64>>,
    /// Deprecated: engine names from a fixed format-to-engine table, kept
    /// unchanged for existing consumers. It names engines Pumas does not run
    /// and ignores the model's task; read `runtime_providers` instead.
    #[serde(default)]
    pub compatible_engines: Vec<String>,
    /// Every registered engine's answer for this repository, in registry
    /// order: whether it serves the repository's task (`serving_task`) and
    /// loads one of its formats, with the reason when it does not. The same
    /// answer run options give the model once it is in the library. Empty
    /// when the result was not matched (a cached discovery result).
    #[serde(default)]
    pub runtime_providers: Vec<crate::serving::RuntimeProviderMatch>,
    /// The task the engines were matched on, from the repository's pipeline
    /// tag; absent when the result was not matched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serving_task: Option<crate::serving::ModelServingTask>,
    /// When this metadata was observed from HuggingFace (RFC 3339): the
    /// original search time for a cached search result, the fetch time for a
    /// live one. `None` when the source did not record it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<String>,
    /// Whether this result was served from the local search cache rather
    /// than fetched from HuggingFace for this request.
    #[serde(default)]
    pub cached: bool,
    /// How a cached result was seen. With the user's token it can describe a
    /// private or gated repository, and it stays after sign-out. Absent for a
    /// live result and for a record from before this was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen_with: Option<crate::model_library::HfSeenWith>,
}

/// Exact download details derived from a repository file tree.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct HfDownloadDetails {
    pub repo_id: String,
    #[serde(default)]
    pub download_options: Vec<DownloadOption>,
    #[serde(default)]
    pub total_size_bytes: Option<u64>,
}

fn default_kind() -> String {
    "unknown".to_string()
}

/// Detect compatible inference engines based on model formats.
///
/// Maps file formats to the inference engines that can load them:
/// - GGUF: llama.cpp
/// - SafeTensors: Candle, Diffusers, transformers, vLLM, MLX
/// - ONNX: ONNX Runtime
/// - Basalt: Basalt
/// - PyTorch (.bin, .pt, .pth): transformers, Diffusers, vLLM, MLX
pub fn detect_compatible_engines(formats: &[String]) -> Vec<String> {
    use std::collections::HashSet;

    let mut engines: HashSet<&str> = HashSet::new();

    for format in formats {
        match format.to_lowercase().as_str() {
            "gguf" => {
                engines.insert("llama.cpp");
            }
            "ggml" => {
                engines.insert("llama.cpp");
            }
            "safetensors" => {
                engines.insert("candle");
                engines.insert("transformers");
                engines.insert("diffusers");
                engines.insert("vllm");
                engines.insert("mlx");
            }
            "pytorch" | "bin" => {
                engines.insert("transformers");
                engines.insert("diffusers");
                engines.insert("vllm");
                engines.insert("mlx");
            }
            "onnx" => {
                engines.insert("onnx-runtime");
            }
            "basalt" => {
                engines.insert("basalt");
            }
            "tensorrt" => {
                engines.insert("tensorrt");
            }
            _ => {}
        }
    }

    let mut sorted: Vec<String> = engines.into_iter().map(String::from).collect();
    sorted.sort();
    sorted
}

/// A group of files that form a single logical download unit.
///
/// Used for sharded safetensors/bin repos where multiple shard files
/// (e.g. `model-00001-of-00003.safetensors`) should be treated as one entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct FileGroup {
    /// Full repo-relative paths of all files in this group.
    pub filenames: Vec<String>,
    /// Number of shards (1 for standalone files).
    pub shard_count: u32,
    /// Human-readable label (e.g. "transformer/diffusion_pytorch_model.safetensors").
    pub label: String,
}

/// Download option for a quantization variant or file group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct DownloadOption {
    pub quant: String,
    #[serde(default)]
    pub size_bytes: Option<u64>,
    /// When present, this option represents a grouped set of files
    /// rather than a quant-based selection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_group: Option<FileGroup>,
    /// Bytes of the model card, license, code and other metadata files that
    /// download with this option, in addition to `size_bytes`. Absent when
    /// the Hub did not report every companion's size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub companion_size_bytes: Option<u64>,
    /// The library models that already hold this choice: complete models
    /// downloaded from the same repository whose files include it. Empty
    /// when the library holds none; absent when the library was not checked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub library_model_ids: Option<Vec<String>>,
}

/// Model download status.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum DownloadStatus {
    Queued,
    Downloading,
    Pausing,
    Paused,
    Cancelling,
    Completed,
    Cancelled,
    Error,
}

/// Model download progress tracking.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ModelDownloadProgress {
    pub download_id: String,
    /// Exact root-relative catalog ID from the bound download destination; for
    /// a completed download, the model it published, following the model when
    /// the library relocates it. Absent when this activity has no retained
    /// library association.
    #[serde(default)]
    pub library_model_id: Option<String>,
    #[serde(default)]
    pub repo_id: Option<String>,
    #[serde(default)]
    pub selected_artifact_id: Option<String>,
    #[serde(default)]
    pub model_name: Option<String>,
    #[serde(default)]
    pub model_type: Option<String>,
    pub status: DownloadStatus,
    #[serde(default)]
    pub progress: Option<f32>,
    #[serde(default)]
    pub downloaded_bytes: Option<u64>,
    #[serde(default)]
    pub total_bytes: Option<u64>,
    #[serde(default)]
    pub speed: Option<f64>,
    #[serde(default)]
    pub eta_seconds: Option<f64>,
    #[serde(default)]
    pub retry_attempt: Option<u32>,
    #[serde(default)]
    pub retry_limit: Option<u32>,
    #[serde(default)]
    pub retrying: Option<bool>,
    #[serde(default)]
    pub next_retry_delay_seconds: Option<f64>,
    #[serde(default)]
    pub error: Option<String>,
    /// Non-fatal events the user should know about, oldest first: a file
    /// whose bytes on disk were not its start was fetched whole, for
    /// example. They never mean the download failed (`error` does), and
    /// they are kept with the saved download across pause, resume and
    /// restart.
    #[serde(default)]
    pub notices: Vec<String>,
    /// The library volume its files go to. `None` for the main drive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_id: Option<String>,
    /// Why the download waits for that volume. It goes on by itself when the
    /// volume is back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_for_volume: Option<String>,
}

impl ModelDownloadProgress {
    /// Bounded public guidance for refused HTTP continuation. Raw source
    /// diagnostics remain local and must not cross the RPC boundary.
    pub const CONTINUATION_REFUSED_MESSAGE: &'static str =
        "Download continuation was refused. Any partial download has been retained; retry when the source supports resume.";
}

/// Snapshot of all tracked HuggingFace model downloads.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelDownloadSnapshot {
    pub cursor: String,
    pub revision: u64,
    pub downloads: Vec<ModelDownloadProgress>,
}

/// Download-state notification delivered to local GUI clients.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelDownloadUpdateNotification {
    pub cursor: String,
    pub snapshot: ModelDownloadSnapshot,
    #[serde(rename = "stale_cursor")]
    pub stale_cursor: bool,
    #[serde(rename = "snapshot_required")]
    pub snapshot_required: bool,
}

/// Action selected when resuming a partial download.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct PartialDownloadAction {
    /// Chosen action: `resume`, `recover`, `attach`, or `none`.
    pub action: String,
    /// Download ID when an existing/new tracked download is available.
    #[serde(default)]
    pub download_id: Option<String>,
    /// Current status for tracked downloads.
    #[serde(default)]
    pub status: Option<DownloadStatus>,
    /// Machine-readable reason code for failures/non-action outcomes.
    #[serde(default)]
    pub reason_code: Option<String>,
    /// Optional human-readable detail.
    #[serde(default)]
    pub message: Option<String>,
}

/// Security tier for pickle scanning.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum SecurityTier {
    Safe,
    Unknown,
    Pickle,
}

/// Detected file type from magic bytes.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum DetectedFileType {
    Safetensors,
    Gguf,
    Ggml,
    Pickle,
    Onnx,
    Basalt,
    Unknown,
    Error,
}

/// Match method for metadata lookup.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum MatchMethod {
    Hash,
    FilenameExact,
    FilenameFuzzy,
    Manual,
    None,
}

/// Import stage for progress tracking.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum ImportStage {
    Copying,
    Hashing,
    WritingMetadata,
    Indexing,
    Syncing,
    Complete,
}

/// Model import specification.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ModelImportSpec {
    pub path: String,
    pub family: String,
    pub official_name: String,
    #[serde(default)]
    pub repo_id: Option<String>,
    #[serde(default)]
    pub model_type: Option<String>,
    #[serde(default)]
    pub subtype: Option<String>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub security_acknowledged: Option<bool>,
}

/// External diffusers-directory import specification.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ExternalDiffusersImportSpec {
    pub source_path: String,
    pub family: String,
    pub official_name: String,
    #[serde(default)]
    pub repo_id: Option<String>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
}

/// Model import result.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ModelImportResult {
    pub path: String,
    pub success: bool,
    #[serde(default)]
    pub model_id: Option<String>,
    /// Deprecated compatibility field. This is not an execution path contract.
    #[serde(default)]
    pub model_path: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub security_tier: Option<SecurityTier>,
}

/// Classification of an import path before any persistence side effects occur.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum ImportPathClassificationKind {
    SingleFile,
    SingleBundle,
    SingleModelDirectory,
    MultiModelContainer,
    Ambiguous,
    Unsupported,
}

/// Candidate routing kind discovered during import-path classification.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum ImportPathCandidateKind {
    FileModel,
    DirectoryModel,
    ExternalDiffusersBundle,
}

/// Child candidate returned from directory/container classification.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ImportPathCandidate {
    pub path: String,
    pub kind: ImportPathCandidateKind,
    pub display_name: String,
    #[serde(default)]
    pub model_type: Option<String>,
    #[serde(default)]
    pub bundle_format: Option<BundleFormat>,
    #[serde(default)]
    pub pipeline_class: Option<String>,
    #[serde(default)]
    pub component_manifest: Option<Vec<BundleComponentManifestEntry>>,
    #[serde(default)]
    pub reasons: Vec<String>,
}

/// Side-effect-free classification result for a proposed import path.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ImportPathClassification {
    pub path: String,
    pub kind: ImportPathClassificationKind,
    #[serde(default)]
    pub suggested_family: Option<String>,
    #[serde(default)]
    pub suggested_official_name: Option<String>,
    #[serde(default)]
    pub model_type: Option<String>,
    #[serde(default)]
    pub bundle_format: Option<BundleFormat>,
    #[serde(default)]
    pub pipeline_class: Option<String>,
    #[serde(default)]
    pub component_manifest: Option<Vec<BundleComponentManifestEntry>>,
    #[serde(default)]
    pub reasons: Vec<String>,
    #[serde(default)]
    pub candidates: Vec<ImportPathCandidate>,
}

/// Versioned runtime execution descriptor for model consumers.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ModelExecutionDescriptor {
    pub execution_contract_version: u32,
    pub model_id: String,
    pub entry_path: String,
    pub model_type: String,
    pub task_type_primary: String,
    #[serde(default)]
    pub recommended_backend: Option<String>,
    #[serde(default)]
    pub runtime_engine_hints: Vec<String>,
    pub storage_kind: StorageKind,
    pub validation_state: AssetValidationState,
    #[serde(default)]
    pub dependency_resolution: Option<serde_json::Value>,
}

/// Per-model result for cheap batch execution descriptor hydration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ModelExecutionDescriptorBatchItem {
    pub model_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub descriptor: Option<ModelExecutionDescriptor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Per-model result for batch inference-settings hydration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ModelInferenceSettingsBatchItem {
    pub model_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub settings: Vec<InferenceParamSchema>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// FTS5 search result model entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FtsSearchModel {
    pub model_id: String,
    #[serde(default)]
    pub repo_id: Option<String>,
    pub official_name: String,
    pub family: String,
    #[serde(default)]
    pub model_type: Option<String>,
    #[serde(default)]
    pub subtype: Option<String>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub description: Option<String>,
    pub file_path: String,
    #[serde(default)]
    pub size_bytes: Option<u64>,
    #[serde(default)]
    pub security_tier: Option<SecurityTier>,
    #[serde(default)]
    pub added_date: Option<String>,
    #[serde(default)]
    pub last_used: Option<String>,
    #[serde(default)]
    pub related_available: Option<bool>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_download_status_serialization() {
        let status = DownloadStatus::Downloading;
        let json = serde_json::to_string(&status).unwrap();
        assert_eq!(json, "\"downloading\"");
    }

    #[test]
    fn test_model_metadata_default() {
        let metadata = ModelMetadata::default();
        assert!(metadata.model_id.is_none());
        assert!(metadata.tags.is_none());
        assert!(metadata.source_path.is_none());
        assert!(metadata.entry_path.is_none());
        assert!(metadata.storage_kind.is_none());
    }

    #[test]
    fn detect_compatible_engines_includes_hf_search_transformers_tags() {
        let engines = detect_compatible_engines(&["safetensors".to_string()]);

        assert!(engines.contains(&"transformers".to_string()));
        assert!(engines.contains(&"vllm".to_string()));
        assert!(engines.contains(&"mlx".to_string()));
    }

    #[test]
    fn test_storage_kind_serialization() {
        let value = serde_json::to_string(&StorageKind::ExternalReference).unwrap();
        assert_eq!(value, "\"external_reference\"");
    }

    #[test]
    fn test_asset_validation_state_serialization() {
        let value = serde_json::to_string(&AssetValidationState::Degraded).unwrap();
        assert_eq!(value, "\"degraded\"");
    }

    #[test]
    fn test_model_download_update_notification_uses_renderer_flag_names() {
        let notification = ModelDownloadUpdateNotification {
            cursor: "download:1".to_string(),
            snapshot: ModelDownloadSnapshot {
                cursor: "download:1".to_string(),
                revision: 1,
                downloads: vec![ModelDownloadProgress {
                    download_id: "dl-1".to_string(),
                    library_model_id: Some("llm/owner/model".to_string()),
                    repo_id: Some("owner/model".to_string()),
                    selected_artifact_id: None,
                    model_name: None,
                    model_type: None,
                    status: DownloadStatus::Downloading,
                    progress: Some(0.5),
                    downloaded_bytes: Some(512),
                    total_bytes: Some(1024),
                    speed: None,
                    eta_seconds: None,
                    retry_attempt: None,
                    retry_limit: None,
                    retrying: None,
                    next_retry_delay_seconds: None,
                    error: None,
                    notices: Vec::new(),
                    volume_id: None,
                    waiting_for_volume: None,
                }],
            },
            stale_cursor: false,
            snapshot_required: true,
        };

        let value = serde_json::to_value(notification).unwrap();
        assert_eq!(value["stale_cursor"], false);
        assert_eq!(value["snapshot_required"], true);
        assert!(value.get("staleCursor").is_none());
        assert!(value.get("snapshotRequired").is_none());
        assert_eq!(value["snapshot"]["downloads"][0]["downloadId"], "dl-1");
        assert_eq!(
            value["snapshot"]["downloads"][0]["libraryModelId"],
            "llm/owner/model"
        );
        assert_eq!(value["snapshot"]["downloads"][0]["downloadedBytes"], 512);
    }

    #[test]
    fn test_import_path_classification_serialization() {
        let value =
            serde_json::to_string(&ImportPathClassificationKind::MultiModelContainer).unwrap();
        assert_eq!(value, "\"multi_model_container\"");

        let value =
            serde_json::to_string(&ImportPathCandidateKind::ExternalDiffusersBundle).unwrap();
        assert_eq!(value, "\"external_diffusers_bundle\"");
    }

    #[test]
    fn test_model_metadata_external_asset_fields_round_trip() {
        let json = r#"{
            "source_path": "/models/external/tiny-sd-turbo",
            "entry_path": "/models/external/tiny-sd-turbo",
            "storage_kind": "external_reference",
            "bundle_format": "diffusers_directory",
            "pipeline_class": "AutoPipelineForText2Image",
            "import_state": "ready",
            "validation_state": "valid",
            "validation_errors": [
                { "code": "none", "message": "ok" }
            ]
        }"#;
        let metadata: ModelMetadata = serde_json::from_str(json).unwrap();
        assert_eq!(metadata.storage_kind, Some(StorageKind::ExternalReference));
        assert_eq!(
            metadata.bundle_format,
            Some(BundleFormat::DiffusersDirectory)
        );
        assert_eq!(metadata.import_state, Some(ImportState::Ready));
        assert_eq!(metadata.validation_state, Some(AssetValidationState::Valid));
        assert_eq!(
            metadata.pipeline_class.as_deref(),
            Some("AutoPipelineForText2Image")
        );
        assert_eq!(metadata.validation_errors.as_ref().unwrap()[0].code, "none");
    }

    #[test]
    fn test_inference_settings_null() {
        let json = r#"{"inference_settings": null}"#;
        let metadata: ModelMetadata = serde_json::from_str(json).unwrap();
        assert!(metadata.inference_settings.is_none());
    }

    #[test]
    fn test_inference_settings_empty_object() {
        let json = r#"{"inference_settings": {}}"#;
        let metadata: ModelMetadata = serde_json::from_str(json).unwrap();
        assert!(metadata.inference_settings.is_none());
    }

    #[test]
    fn test_inference_settings_nonempty_object() {
        let json = r#"{"inference_settings": {"temperature": 0.7}}"#;
        let metadata: ModelMetadata = serde_json::from_str(json).unwrap();
        assert!(metadata.inference_settings.is_none());
    }

    #[test]
    fn test_inference_settings_array() {
        let json = r#"{"inference_settings": [{"key":"temperature","label":"Temperature","param_type":"Number","default":0.7}]}"#;
        let metadata: ModelMetadata = serde_json::from_str(json).unwrap();
        let settings = metadata.inference_settings.unwrap();
        assert_eq!(settings.len(), 1);
        assert_eq!(settings[0].key, "temperature");
    }

    #[test]
    fn test_inference_settings_empty_array() {
        let json = r#"{"inference_settings": []}"#;
        let metadata: ModelMetadata = serde_json::from_str(json).unwrap();
        assert!(metadata.inference_settings.is_none());
    }

    #[test]
    fn test_inference_settings_missing() {
        let json = r#"{}"#;
        let metadata: ModelMetadata = serde_json::from_str(json).unwrap();
        assert!(metadata.inference_settings.is_none());
    }
}
