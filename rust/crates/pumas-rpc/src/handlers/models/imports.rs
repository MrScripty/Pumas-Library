//! Model import and metadata handlers.

use crate::handlers::{
    extract_safetensors_header, get_bool_param, get_str_param, parse_params, require_str_param,
    validate_existing_local_directory_path, validate_existing_local_file_path,
    validate_existing_local_path, validate_non_empty,
};
use crate::server::AppState;
use pumas_library::model_library::get_diffusers_component_manifest;
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ImportModelParams {
    #[serde(alias = "localPath")]
    local_path: String,
    family: String,
    #[serde(alias = "officialName")]
    official_name: String,
    #[serde(default, alias = "repoId")]
    repo_id: Option<String>,
    #[serde(default, alias = "modelType")]
    model_type: Option<String>,
    #[serde(default)]
    subtype: Option<String>,
    #[serde(default, alias = "securityAcknowledged")]
    security_acknowledged: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct ExternalDiffusersImportParams {
    #[serde(alias = "sourcePath")]
    source_path: String,
    family: String,
    #[serde(alias = "officialName")]
    official_name: String,
    #[serde(default, alias = "repoId")]
    repo_id: Option<String>,
    #[serde(default)]
    tags: Option<Vec<String>>,
}

async fn extract_gguf_metadata_value(path: std::path::PathBuf) -> pumas_library::Result<Value> {
    tokio::task::spawn_blocking(move || {
        let metadata = pumas_library::model_library::extract_gguf_metadata(&path)?;
        let metadata_value: serde_json::Map<String, Value> = metadata
            .into_iter()
            .map(|(key, value)| (key, Value::String(value)))
            .collect();
        Ok(Value::Object(metadata_value))
    })
    .await
    .map_err(|err| {
        pumas_library::error::PumasError::Other(format!(
            "Failed to join GGUF metadata extraction task: {}",
            err
        ))
    })?
}

async fn load_library_model_snapshot(
    library: Arc<pumas_library::ModelLibrary>,
    model_id: String,
) -> pumas_library::Result<(
    Option<pumas_library::model_library::ModelMetadata>,
    Option<PathBuf>,
)> {
    tokio::task::spawn_blocking(move || {
        let model_dir = library.library_root().join(&model_id);
        let stored_metadata = library.load_metadata(&model_dir)?;
        let primary_file = library.get_primary_model_file(&model_id);
        Ok((stored_metadata, primary_file))
    })
    .await
    .map_err(|err| {
        pumas_library::error::PumasError::Other(format!(
            "Failed to join library metadata snapshot task: {}",
            err
        ))
    })?
}

async fn extract_diffusers_component_manifest(
    entry_path: PathBuf,
) -> pumas_library::Result<Option<Vec<pumas_library::BundleComponentManifestEntry>>> {
    tokio::task::spawn_blocking(move || Ok(get_diffusers_component_manifest(&entry_path)))
        .await
        .map_err(|err| {
            pumas_library::error::PumasError::Other(format!(
                "Failed to join diffusers component manifest task: {}",
                err
            ))
        })?
}

pub async fn import_model(state: &AppState, params: &Value) -> pumas_library::Result<Value> {
    let command: ImportModelParams = parse_params("import_model", params)?;
    let local_path: PathBuf =
        validate_existing_local_path(command.local_path, "local_path").await?;

    let spec = pumas_library::model_library::ModelImportSpec {
        path: local_path.to_string_lossy().to_string(),
        family: validate_non_empty(command.family, "family")?,
        official_name: validate_non_empty(command.official_name, "official_name")?,
        repo_id: command.repo_id,
        model_type: command.model_type,
        subtype: command.subtype,
        tags: None,
        security_acknowledged: command.security_acknowledged,
    };

    let result = state.api.import_model(&spec).await?;
    Ok(serde_json::to_value(result)?)
}

/// A required list parameter. A missing or malformed list is refused with its
/// reason; it never becomes an empty list that reports success.
fn required_list<T: serde::de::DeserializeOwned>(
    params: &Value,
    key: &str,
) -> pumas_library::Result<Vec<T>> {
    let value = params
        .get(key)
        .ok_or_else(|| pumas_library::PumasError::InvalidParams {
            message: format!("`{key}` is required"),
        })?;
    serde_json::from_value(value.clone()).map_err(|error| {
        pumas_library::PumasError::InvalidParams {
            message: format!("`{key}` is invalid: {error}"),
        }
    })
}

pub async fn import_batch(state: &AppState, params: &Value) -> pumas_library::Result<Value> {
    let imports: Vec<pumas_library::model_library::ModelImportSpec> =
        required_list(params, "imports")?;

    let results = state.api.import_models_batch(imports).await;
    let imported = results.iter().filter(|r| r.success).count();
    let failed = results.iter().filter(|r| !r.success).count();

    Ok(json!({
        "success": true,
        "imported": imported,
        "failed": failed,
        "results": results
    }))
}

pub async fn import_external_diffusers_directory(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let command: ExternalDiffusersImportParams =
        parse_params("import_external_diffusers_directory", params)?;
    let source_path: PathBuf =
        validate_existing_local_directory_path(command.source_path, "source_path").await?;

    let spec = pumas_library::model_library::ExternalDiffusersImportSpec {
        source_path: source_path.to_string_lossy().to_string(),
        family: validate_non_empty(command.family, "family")?,
        official_name: validate_non_empty(command.official_name, "official_name")?,
        repo_id: command.repo_id,
        tags: command.tags,
    };

    let result = state.api.import_external_diffusers_directory(&spec).await?;
    Ok(serde_json::to_value(result)?)
}

pub async fn classify_model_import_paths(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let paths: Vec<String> = required_list(params, "paths")?;

    let result = state.api.classify_model_import_paths(&paths).await?;
    Ok(serde_json::to_value(result)?)
}

pub async fn lookup_hf_metadata_for_file(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let file_path: PathBuf = validate_existing_local_file_path(
        require_str_param(params, "file_path", "filePath")?,
        "file_path",
    )
    .await?;

    match state
        .api
        .lookup_hf_metadata_for_file(&file_path.to_string_lossy())
        .await
    {
        Ok(Some(metadata)) => Ok(json!({
            "success": true,
            "found": true,
            "metadata": metadata
        })),
        Ok(None) => Ok(json!({
            "success": true,
            "found": false,
            "metadata": null
        })),
        Err(e) => Ok(json!({
            "success": false,
            "found": false,
            "error": crate::contract::PublicError::from(&e).message
        })),
    }
}

pub async fn lookup_hf_metadata_for_bundle_directory(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let directory_path: PathBuf = validate_existing_local_directory_path(
        require_str_param(params, "directory_path", "directoryPath")?,
        "directory_path",
    )
    .await?;

    match state
        .api
        .lookup_hf_metadata_for_bundle_directory(&directory_path.to_string_lossy())
        .await
    {
        Ok(Some(metadata)) => Ok(json!({
            "success": true,
            "found": true,
            "metadata": metadata
        })),
        Ok(None) => Ok(json!({
            "success": true,
            "found": false,
            "metadata": null
        })),
        Err(e) => Ok(json!({
            "success": false,
            "found": false,
            "error": crate::contract::PublicError::from(&e).message
        })),
    }
}

pub async fn detect_sharded_sets(
    _state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let files: Vec<String> = required_list(params, "files")?;

    let mut paths = Vec::with_capacity(files.len());
    for file in files {
        paths.push(validate_existing_local_file_path(file, "files").await?);
    }

    // Detect sharded sets
    let sets =
        tokio::task::spawn_blocking(move || pumas_library::sharding::detect_sharded_sets(&paths))
            .await
            .map_err(|err| {
                pumas_library::error::PumasError::Other(format!(
                    "Failed to join shard detection task: {}",
                    err
                ))
            })?;

    // Convert to serializable format
    let result: std::collections::HashMap<String, Vec<String>> = sets
        .into_iter()
        .map(|(k, v)| {
            (
                k,
                v.into_iter()
                    .map(|p| p.to_string_lossy().to_string())
                    .collect(),
            )
        })
        .collect();

    Ok(json!({
        "success": true,
        "sets": result
    }))
}

pub async fn validate_file_type(state: &AppState, params: &Value) -> pumas_library::Result<Value> {
    let file_path: PathBuf = validate_existing_local_file_path(
        require_str_param(params, "file_path", "filePath")?,
        "file_path",
    )
    .await?;
    let response = state
        .api
        .validate_file_type(&file_path.to_string_lossy())
        .await?;
    Ok(serde_json::to_value(response)?)
}

pub async fn get_embedded_metadata(
    _state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let path: PathBuf = validate_existing_local_file_path(
        require_str_param(params, "file_path", "filePath")?,
        "file_path",
    )
    .await?;
    let file_path = path.to_string_lossy().to_string();

    // Detect file type from extension
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_lowercase())
        .unwrap_or_default();

    match extension.as_str() {
        "gguf" => match extract_gguf_metadata_value(path).await {
            Ok(metadata) => Ok(json!({
                "success": true,
                "file_type": "gguf",
                "metadata": metadata
            })),
            Err(e) => Ok(json!({
                "success": false,
                "file_type": "gguf",
                "error": crate::contract::PublicError::from(&e).message,
                "metadata": null
            })),
        },
        "safetensors" => {
            // Read safetensors JSON header
            match extract_safetensors_header(&file_path).await {
                Ok(header) => Ok(json!({
                    "success": true,
                    "file_type": "safetensors",
                    "metadata": header
                })),
                Err(e) => Ok(json!({
                    "success": false,
                    "file_type": "safetensors",
                    "error": e,
                    "metadata": null
                })),
            }
        }
        _ => Ok(json!({
            "success": false,
            "file_type": "unsupported",
            "error": format!("Unsupported file type: {}", extension),
            "metadata": null
        })),
    }
}

pub async fn get_library_model_metadata(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<crate::contract::LibraryModelMetadataOutcome> {
    let model_id = require_str_param(params, "model_id", "modelId")?;

    // Get the library
    let library = state.api.model_library().clone();
    let (stored_metadata, primary_file) =
        load_library_model_snapshot(library.clone(), model_id.clone()).await?;
    let effective_metadata = state.api.get_effective_model_metadata(&model_id).await?;

    // Find primary model file and get embedded metadata
    let embedded_metadata: Option<pumas_library::EmbeddedMetadataResponse> =
        if let Some(ref file_path) = primary_file {
            let extension = file_path
                .extension()
                .and_then(|e: &std::ffi::OsStr| e.to_str())
                .map(|s: &str| s.to_lowercase())
                .unwrap_or_default();

            match extension.as_str() {
                "gguf" => match extract_gguf_metadata_value(file_path.to_path_buf()).await {
                    Ok(metadata) => Some(pumas_library::EmbeddedMetadataResponse {
                        file_type: "gguf".to_string(),
                        metadata,
                    }),
                    Err(_) => None,
                },
                "safetensors" => {
                    match extract_safetensors_header(&file_path.to_string_lossy()).await {
                        Ok(header) => Some(pumas_library::EmbeddedMetadataResponse {
                            file_type: "safetensors".to_string(),
                            metadata: header,
                        }),
                        Err(_) => None,
                    }
                }
                _ => None,
            }
        } else {
            None
        };

    let primary_file_str =
        primary_file.map(|p: std::path::PathBuf| p.to_string_lossy().to_string());

    let component_manifest = if let Some(entry_path) = effective_metadata
        .as_ref()
        .filter(|metadata| {
            metadata.bundle_format == Some(pumas_library::BundleFormat::DiffusersDirectory)
        })
        .and_then(|metadata| {
            metadata
                .entry_path
                .as_deref()
                .or(primary_file_str.as_deref())
                .map(PathBuf::from)
        }) {
        extract_diffusers_component_manifest(entry_path).await?
    } else {
        None
    };

    let response = pumas_library::LibraryModelMetadataResponse {
        success: true,
        model_id: model_id.clone(),
        stored_metadata: stored_metadata.map(serde_json::to_value).transpose()?,
        effective_metadata: effective_metadata.map(serde_json::to_value).transpose()?,
        embedded_metadata,
        primary_file: primary_file_str,
        component_manifest,
    };
    crate::contract::LibraryModelMetadataOutcome::new(&model_id, response)
}

pub async fn resolve_model_execution_descriptor(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let model_id = require_str_param(params, "model_id", "modelId")?;
    let descriptor = state
        .api
        .resolve_model_execution_descriptor(&model_id)
        .await?;
    Ok(serde_json::to_value(descriptor)?)
}

pub async fn resolve_model_artifact_load_target(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let request_value = params
        .get("request")
        .cloned()
        .unwrap_or_else(|| params.clone());
    let request: pumas_library::models::ResolveModelArtifactLoadTargetRequest =
        serde_json::from_value(request_value).map_err(|err| pumas_library::PumasError::Json {
            message: format!("Invalid resolve_model_artifact_load_target request: {err}"),
            source: Some(err),
        })?;
    let response = state
        .api
        .resolve_model_artifact_load_target(request)
        .await?;
    Ok(serde_json::to_value(response)?)
}

pub async fn resolve_model_package_facts(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let model_id = require_str_param(params, "model_id", "modelId")?;
    let facts = state.api.resolve_model_package_facts(&model_id).await?;
    Ok(serde_json::to_value(facts)?)
}

/// The feed page has the update notification's shape, so it is sent as one.
pub async fn list_model_library_updates_since(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: crate::contract::ModelLibraryUpdatesSinceParams =
        parse_params("list_model_library_updates_since", params)?;
    let limit = params
        .limit
        .unwrap_or(crate::contract::DEFAULT_MODEL_LIBRARY_UPDATES_LIMIT);
    let updates = state
        .api
        .list_model_library_updates_since(params.cursor.as_deref(), limit)
        .await?;
    Ok(serde_json::to_value(
        pumas_library::models::ModelLibraryUpdateNotification::from(updates),
    )?)
}

pub async fn resolve_model_package_facts_summary(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let model_id = require_str_param(params, "model_id", "modelId")?;
    let summary = state
        .api
        .resolve_model_package_facts_summary(&model_id)
        .await?;
    Ok(serde_json::to_value(summary)?)
}

pub async fn model_package_facts_summary_snapshot(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: crate::contract::ModelPackageFactsSummarySnapshotParams =
        parse_params("model_package_facts_summary_snapshot", params)?;
    let limit = params
        .limit
        .unwrap_or(crate::contract::DEFAULT_PACKAGE_FACTS_SNAPSHOT_LIMIT);
    let snapshot = state
        .api
        .model_package_facts_summary_snapshot(limit, params.offset.unwrap_or(0))
        .await?;
    Ok(serde_json::to_value(snapshot)?)
}

/// Resolve a canonical model id or a local path inside the library into a
/// Pumas model ref.
pub async fn resolve_pumas_model_ref(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: crate::contract::ResolvePumasModelRefParams =
        parse_params("resolve_pumas_model_ref", params)?;
    Ok(serde_json::to_value(
        state.api.resolve_pumas_model_ref(&params.input).await?,
    )?)
}

pub async fn adopt_orphan_models(
    state: &AppState,
    _params: &Value,
) -> pumas_library::Result<Value> {
    let result = state.api.adopt_orphan_models().await?;
    Ok(serde_json::to_value(result)?)
}

pub async fn import_model_in_place(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let model_dir = validate_existing_local_directory_path(
        require_str_param(params, "model_dir", "modelDir")?,
        "model_dir",
    )
    .await?;
    let official_name = require_str_param(params, "official_name", "officialName")?;
    let family = require_str_param(params, "family", "family")?;
    let model_type = get_str_param(params, "model_type", "modelType").map(String::from);
    let repo_id = get_str_param(params, "repo_id", "repoId").map(String::from);
    let known_sha256 = get_str_param(params, "known_sha256", "knownSha256").map(String::from);
    let compute_hashes = get_bool_param(params, "compute_hashes", "computeHashes").unwrap_or(false);

    let expected_files: Option<Vec<String>> = params
        .get("expected_files")
        .or_else(|| params.get("expectedFiles"))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        });

    let pipeline_tag: Option<String> = params
        .get("pipeline_tag")
        .or_else(|| params.get("pipelineTag"))
        .and_then(|v| v.as_str())
        .map(String::from);
    let release_date = get_str_param(params, "release_date", "releaseDate").map(String::from);
    let download_url = get_str_param(params, "download_url", "downloadUrl").map(String::from);
    let model_card_json =
        get_str_param(params, "model_card_json", "modelCardJson").map(String::from);
    let license_status = get_str_param(params, "license_status", "licenseStatus").map(String::from);
    let huggingface_evidence: Option<pumas_library::model_library::HuggingFaceEvidence> = params
        .get("huggingface_evidence")
        .or_else(|| params.get("huggingFaceEvidence"))
        .and_then(|value| serde_json::from_value(value.clone()).ok());

    let spec = pumas_library::model_library::InPlaceImportSpec {
        model_dir,
        official_name,
        family,
        model_type,
        repo_id,
        download_request: None,
        known_sha256,
        compute_hashes,
        expected_files,
        pipeline_tag,
        huggingface_evidence,
        release_date,
        download_url,
        model_card_json,
        license_status,
    };

    let result = state.api.import_model_in_place(&spec).await?;
    Ok(serde_json::to_value(result)?)
}

#[derive(Debug, Deserialize)]
struct PlanModelImportParams {
    items: Vec<pumas_library::models::ModelImportPlanItem>,
}

/// Identify where local files came from and plan their import as the
/// download of that source. Read-only.
pub async fn plan_model_import(state: &AppState, params: &Value) -> pumas_library::Result<Value> {
    let params: PlanModelImportParams = parse_params("plan_model_import", params)?;
    if params.items.is_empty() {
        return Err(pumas_library::PumasError::InvalidParams {
            message: "items must name at least one path".into(),
        });
    }
    let plans = state.api.plan_model_import(params.items).await?;
    Ok(json!({ "success": true, "plans": plans }))
}

/// Ingest a local path through the download of its confirmed source.
pub async fn start_source_import(state: &AppState, params: &Value) -> pumas_library::Result<Value> {
    let request: pumas_library::models::SourceImportRequest =
        parse_params("start_source_import", params)?;
    let started = state.api.start_source_import(request).await?;
    Ok(json!({ "success": true, "import": started }))
}

/// Re-identify existing records whose source is not established. `dry_run`
/// defaults to true: writing must be asked for.
pub async fn reidentify_imported_models(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let dry_run = get_bool_param(params, "dry_run", "dryRun").unwrap_or(true);
    let model_ids = params
        .get("model_ids")
        .or_else(|| params.get("modelIds"))
        .filter(|value| !value.is_null())
        .map(|value| {
            serde_json::from_value::<Vec<String>>(value.clone()).map_err(|error| {
                pumas_library::PumasError::InvalidParams {
                    message: format!("model_ids must be a list of model IDs: {error}"),
                }
            })
        })
        .transpose()?;
    let claims = params
        .get("claims")
        .filter(|value| !value.is_null())
        .map(|value| {
            serde_json::from_value::<std::collections::BTreeMap<String, String>>(value.clone())
                .map_err(|error| pumas_library::PumasError::InvalidParams {
                    message: format!("claims must map model IDs to repository IDs: {error}"),
                })
        })
        .transpose()?
        .unwrap_or_default();
    // Boxed: the re-identification future is large, and a written (non-dry)
    // run nested inline in the dispatch future overflowed the RPC thread's
    // stack in debug builds.
    let report = Box::pin(
        state
            .api
            .reidentify_imported_models(model_ids, dry_run, claims),
    )
    .await?;
    Ok(json!({ "success": true, "report": report }))
}

/// Progress of the automatic background source lookup, and the lookup answer
/// each library record holds (`records`), whoever recorded it.
pub async fn get_source_lookup_status(
    state: &AppState,
    _params: &Value,
) -> pumas_library::Result<Value> {
    let status = state.api.source_lookup_status()?;
    let records = state.api.source_lookup_records().await?;
    Ok(json!({ "success": true, "status": status, "records": records }))
}
