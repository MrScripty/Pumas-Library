//! Primary instance state and IPC dispatch.

use std::collections::HashSet;
use std::sync::Arc;
use tokio::sync::RwLock;

use super::state_hf::{
    cancel_hf_download, clear_hf_token, get_hf_auth_status, get_hf_download_details,
    get_hf_download_progress, get_hf_repo_files, list_hf_downloads, list_interrupted_downloads,
    lookup_hf_metadata_for_bundle_directory, lookup_hf_metadata_for_file, pause_hf_download,
    recover_download, refetch_metadata_from_hf, resume_hf_download, resume_partial_download,
    search_hf_models, search_hf_models_with_hydration, set_hf_token, start_hf_download,
};
use super::state_process::{
    get_last_launch_error, get_last_launch_log, is_ollama_running, is_torch_running, launch_ollama,
    launch_torch, stop_ollama, stop_torch,
};
use super::state_runtime::{
    disk_space_response, network_status_response, status_response, system_resources_response,
};
use super::state_runtime_profiles::{launch_runtime_profile, stop_runtime_profile};
use super::{reconcile_on_demand, ReconcileScope, ReconciliationCoordinator, RuntimeTasks};
use crate::conversion;
use crate::error::PumasError;
use crate::ipc;
use crate::model_library;
use crate::models;
use crate::network;
use crate::process;
use crate::registry;
use crate::runtime_profiles;
use crate::serving;
use crate::system;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use tokio::fs;

async fn path_exists(path: &Path) -> std::result::Result<bool, PumasError> {
    fs::try_exists(path)
        .await
        .map_err(|err| PumasError::io_with_path(err, path))
}

async fn path_is_symlink(path: &Path) -> std::result::Result<bool, PumasError> {
    match fs::symlink_metadata(path).await {
        Ok(metadata) => Ok(metadata.file_type().is_symlink()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(PumasError::io_with_path(err, path)),
    }
}

fn normalize_absolute_local_path(
    value: &str,
    field: &str,
) -> std::result::Result<PathBuf, PumasError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(PumasError::InvalidParams {
            message: format!("{field} is required"),
        });
    }

    let raw = PathBuf::from(trimmed);
    let mut normalized = if raw.is_absolute() {
        PathBuf::new()
    } else {
        std::env::current_dir().map_err(|err| {
            PumasError::Other(format!(
                "Failed to resolve current directory for {field}: {}",
                err
            ))
        })?
    };

    for component in raw.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Normal(part) => normalized.push(part),
        }
    }

    Ok(normalized)
}

async fn validate_local_directory_target_path(
    value: &str,
    field: &str,
) -> std::result::Result<PathBuf, PumasError> {
    let candidate = normalize_absolute_local_path(value, field)?;

    match fs::metadata(&candidate).await {
        Ok(metadata) => {
            if !metadata.is_dir() {
                return Err(PumasError::InvalidParams {
                    message: format!(
                        "{field} must reference a directory: {}",
                        candidate.display()
                    ),
                });
            }

            return fs::canonicalize(&candidate)
                .await
                .map_err(|err| PumasError::io_with_path(err, &candidate));
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => return Err(PumasError::io_with_path(err, &candidate)),
    }

    let mut existing_ancestor = candidate.as_path();
    loop {
        match fs::metadata(existing_ancestor).await {
            Ok(metadata) => {
                if !metadata.is_dir() {
                    return Err(PumasError::InvalidParams {
                        message: format!(
                            "{field} must resolve under a directory: {}",
                            existing_ancestor.display()
                        ),
                    });
                }

                let canonical_ancestor = fs::canonicalize(existing_ancestor)
                    .await
                    .map_err(|err| PumasError::io_with_path(err, existing_ancestor))?;
                let suffix = candidate.strip_prefix(existing_ancestor).map_err(|_| {
                    PumasError::Other(format!(
                        "Failed to resolve normalized directory target for {}",
                        candidate.display()
                    ))
                })?;

                return Ok(if suffix.as_os_str().is_empty() {
                    canonical_ancestor
                } else {
                    canonical_ancestor.join(suffix)
                });
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                existing_ancestor =
                    existing_ancestor
                        .parent()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: format!(
                                "{field} path is not rooted under an accessible directory: {}",
                                candidate.display()
                            ),
                        })?;
            }
            Err(err) => return Err(PumasError::io_with_path(err, existing_ancestor)),
        }
    }
}

async fn load_model_metadata_or_default(
    library: Arc<model_library::ModelLibrary>,
    model_dir: PathBuf,
) -> std::result::Result<models::ModelMetadata, PumasError> {
    tokio::task::spawn_blocking(move || Ok(library.load_metadata(&model_dir)?.unwrap_or_default()))
        .await
        .map_err(|err| {
            PumasError::Other(format!("Failed to join model metadata load task: {}", err))
        })?
}

async fn load_effective_model_metadata(
    library: Arc<model_library::ModelLibrary>,
    model_id: String,
) -> std::result::Result<Option<models::ModelMetadata>, PumasError> {
    tokio::task::spawn_blocking(move || library.get_effective_metadata(&model_id))
        .await
        .map_err(|err| {
            PumasError::Other(format!(
                "Failed to join effective model metadata task: {}",
                err
            ))
        })?
}

async fn load_model_count(
    library: Arc<model_library::ModelLibrary>,
) -> std::result::Result<usize, PumasError> {
    tokio::task::spawn_blocking(move || library.model_count())
        .await
        .map_err(|err| PumasError::Other(format!("Failed to join model count task: {}", err)))?
}

/// All state owned by a primary instance.
///
/// This is the full set of subsystems that were previously fields on `PumasApi`.
/// Wrapped in `Arc` so it can be shared with the IPC server dispatch.
pub(crate) struct PrimaryState {
    pub(crate) _state: Arc<RwLock<ApiState>>,
    pub(crate) network_manager: Arc<network::NetworkManager>,
    pub(crate) process_manager: Arc<RwLock<Option<process::ProcessManager>>>,
    pub(crate) resource_tracker: Arc<system::ResourceTracker>,
    pub(crate) status_telemetry: Arc<super::status_telemetry::StatusTelemetryService>,
    pub(crate) system_utils: Arc<system::SystemUtils>,
    pub(crate) model_library: Arc<model_library::ModelLibrary>,
    pub(crate) hf_client: Option<Arc<model_library::HuggingFaceClient>>,
    /// The one store of secrets kept between sessions (ADR 0016).
    pub(crate) secret_store: crate::secret_store::SecretStore,
    /// Who may use which model (ADR 0018 section 6).
    pub(crate) access_policy: crate::access::AccessPolicy,
    /// What each model request used (ADR 0018 section 7).
    pub(crate) usage_ledger: crate::usage::UsageLedger,
    pub(crate) acquisition: Arc<crate::acquisition::AcquisitionService>,
    pub(crate) intent_service: Arc<crate::intent::IntentService>,
    pub(crate) card_media: Arc<super::card_media::CardMediaService>,
    pub(crate) model_importer: model_library::ModelImporter,
    pub(crate) conversion_manager: Arc<conversion::ConversionManager>,
    pub(crate) runtime_profile_service: Arc<runtime_profiles::RuntimeProfileService>,
    pub(crate) serving_service: Arc<serving::ServingService>,
    /// Shared owner for primary runtime task handles.
    pub(crate) runtime_tasks: RuntimeTasks,
    /// Internal scheduler for event-driven reconciliation.
    pub(crate) reconciliation: Arc<ReconciliationCoordinator>,
    /// Primary-local suppressor for Pumas-owned watcher feedback paths.
    pub(crate) watcher_write_suppressor: Arc<super::WatcherWriteSuppressor>,
    /// Progress of the automatic background source lookup.
    pub(crate) source_lookup: Arc<super::source_lookup::SourceLookupService>,
    /// IPC server handle (Primary only). Protected by async Mutex for shutdown.
    pub(crate) server_handle: tokio::sync::Mutex<Option<ipc::IpcServerHandle>>,
    /// Global registry connection used for singleton claim ownership.
    pub(crate) registry: Option<registry::LibraryRegistry>,
    /// Immutable ready generation retained by this owner for authentication and release.
    pub(crate) ready_instance: std::sync::OnceLock<registry::InstanceEntry>,
    pub(crate) external_service_tasks: RuntimeTasks,
    pub(crate) instance_shutdown:
        std::sync::OnceLock<super::instance_shutdown::InstanceShutdownReceipt>,
    /// Pending startup claim that will be promoted to a ready instance row once IPC starts.
    pub(crate) instance_claim: tokio::sync::Mutex<Option<registry::PrimaryInstanceClaim>>,
}

/// Build one IPC method's future in this function's own frame and box it.
///
/// An unoptimized build gives each future an `async fn` builds its own stack
/// slots, and every poll of that function reserves all of them. The dispatcher
/// below builds one future per method, so its poll frame was 1 MB, held under
/// every IPC request on a 2 MiB tokio worker stack. Through this helper a
/// method costs the dispatcher a closure and a box pointer. Optimized builds
/// reuse the slots, so this changes nothing there but one allocation per call.
/// (`pumas-rpc` boxes its RPC dispatch arms the same way.)
fn boxed<'a, F>(
    make: impl FnOnce() -> F,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = F::Output> + Send + 'a>>
where
    F: std::future::Future + Send + 'a,
{
    Box::pin(make())
}

/// IPC dispatch implementation for the primary state.
///
/// Routes incoming JSON-RPC method calls to the appropriate PrimaryState methods.
/// Each method deserializes params, calls the real implementation, and serializes the result.
#[async_trait::async_trait]
impl ipc::server::IpcDispatch for PrimaryState {
    async fn dispatch(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> std::result::Result<serde_json::Value, PumasError> {
        match method {
            "describe_instance" => {
                validate_local_client_connection_token(self, &params)?;
                let registry = self
                    .registry
                    .as_ref()
                    .ok_or_else(|| PumasError::Other("registry unavailable".into()))?;
                let instance = self
                    .ready_instance
                    .get()
                    .ok_or_else(|| PumasError::Other("owner is not ready".into()))?;
                let library = registry
                    .get_by_path(&instance.library_path)?
                    .ok_or_else(|| PumasError::Other("library registration unavailable".into()))?;
                Ok(serde_json::to_value(
                    crate::discovery::InstanceDescription::local(&library, instance),
                )?)
            }
            "intent_query_models" => {
                validate_local_client_connection_token(self, &params)?;
                let requirement = parse_ipc_param(&params, "requirement")?;
                let intent = crate::intent::IntentApi::new(&self.intent_service);
                Ok(serde_json::to_value(
                    boxed(|| intent.query_models(&requirement)).await?,
                )?)
            }
            "intent_get_model" => {
                validate_local_client_connection_token(self, &params)?;
                let requirement = parse_ipc_param(&params, "requirement")?;
                let intent = crate::intent::IntentApi::new(&self.intent_service);
                Ok(serde_json::to_value(
                    boxed(|| intent.get_model(&requirement)).await?,
                )?)
            }
            "intent_get_model_status" => {
                validate_local_client_connection_token(self, &params)?;
                let requirement = parse_ipc_param(&params, "requirement")?;
                let intent = crate::intent::IntentApi::new(&self.intent_service);
                Ok(serde_json::to_value(
                    boxed(|| intent.get_model_status(&requirement)).await?,
                )?)
            }
            "intent_ensure_model" => {
                validate_local_client_connection_token(self, &params)?;
                let request = parse_ipc_param(&params, "request")?;
                let intent = crate::intent::IntentApi::new(&self.intent_service);
                Ok(serde_json::to_value(
                    boxed(|| intent.ensure_model(&request)).await?,
                )?)
            }
            "intent_release_model" => {
                validate_local_client_connection_token(self, &params)?;
                let reference = parse_ipc_param(&params, "reference")?;
                let intent = crate::intent::IntentApi::new(&self.intent_service);
                Ok(serde_json::to_value(
                    boxed(|| intent.release_model(&reference)).await?,
                )?)
            }
            "intent_get_ensure_status" => {
                validate_local_client_connection_token(self, &params)?;
                let reference = parse_ipc_param(&params, "reference")?;
                let intent = crate::intent::IntentApi::new(&self.intent_service);
                Ok(serde_json::to_value(
                    boxed(|| intent.get_ensure_status(&reference)).await?,
                )?)
            }
            "intent_list_declarations" => {
                validate_local_client_connection_token(self, &params)?;
                let intent = crate::intent::IntentApi::new(&self.intent_service);
                Ok(serde_json::to_value(
                    boxed(|| intent.list_declarations()).await?,
                )?)
            }
            "list_models" => {
                let _ = boxed(|| {
                    reconcile_on_demand(self, ReconcileScope::AllModels, "ipc-list-models")
                })
                .await?;
                let models = boxed(|| self.model_library.list_models()).await?;
                Ok(serde_json::to_value(models)?)
            }
            "search_models" => {
                let query = params["query"].as_str().unwrap_or("");
                let limit = params["limit"].as_u64().unwrap_or(50) as usize;
                let offset = params["offset"].as_u64().unwrap_or(0) as usize;

                let result = if query.trim().is_empty() {
                    let _ = boxed(|| {
                        reconcile_on_demand(
                            self,
                            ReconcileScope::AllModels,
                            "ipc-search-empty-query",
                        )
                    })
                    .await?;
                    boxed(|| self.model_library.search_models(query, limit, offset)).await?
                } else {
                    let mut result =
                        boxed(|| self.model_library.search_models(query, limit, offset)).await?;
                    let mut model_ids = HashSet::new();
                    for model in &result.models {
                        model_ids.insert(model.id.clone());
                    }

                    let mut reconciled_any = false;
                    for model_id in model_ids {
                        if boxed(|| {
                            reconcile_on_demand(
                                self,
                                ReconcileScope::Model(model_id),
                                "ipc-search-model-hit",
                            )
                        })
                        .await?
                        {
                            reconciled_any = true;
                        }
                    }

                    if reconciled_any {
                        result = boxed(|| self.model_library.search_models(query, limit, offset))
                            .await?;
                    }

                    result
                };
                Ok(serde_json::to_value(result)?)
            }
            "get_model" => {
                let model_id =
                    params["model_id"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "model_id is required".to_string(),
                        })?;
                let _ = boxed(|| {
                    reconcile_on_demand(
                        self,
                        ReconcileScope::Model(model_id.to_string()),
                        "ipc-get-model",
                    )
                })
                .await?;
                let model = boxed(|| self.model_library.get_model(model_id)).await?;
                Ok(serde_json::to_value(model)?)
            }
            "delete_model_with_cascade" => {
                let model_id =
                    params["model_id"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "model_id is required".to_string(),
                        })?;
                boxed(|| self.delete_library_model(model_id)).await?;
                Ok(serde_json::to_value(models::DeleteModelResponse {
                    success: true,
                    error: None,
                })?)
            }
            "import_model" => {
                let spec: model_library::ModelImportSpec =
                    serde_json::from_value(params["spec"].clone()).map_err(|e| {
                        PumasError::InvalidParams {
                            message: format!("Invalid import spec: {e}"),
                        }
                    })?;
                let result = boxed(|| super::models::import_copy(self, &spec)).await?;
                Ok(serde_json::to_value(result)?)
            }
            "import_models_batch" => {
                let specs: Vec<model_library::ModelImportSpec> =
                    serde_json::from_value(params["specs"].clone()).map_err(|e| {
                        PumasError::InvalidParams {
                            message: format!("Invalid import specs: {e}"),
                        }
                    })?;
                let result = boxed(|| super::models::import_copies(self, specs)).await;
                Ok(serde_json::to_value(result)?)
            }
            "rebuild_model_index" => {
                boxed(|| super::reconcile_required_model_index(self, "ipc-rebuild-index")).await?;
                let model_count = boxed(|| load_model_count(self.model_library.clone())).await?;
                Ok(serde_json::to_value(model_count)?)
            }
            "reclassify_model" => {
                let model_id =
                    params["model_id"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "model_id is required".to_string(),
                        })?;
                let result = boxed(|| self.model_library.reclassify_model(model_id)).await?;
                Ok(serde_json::to_value(result)?)
            }
            "reclassify_all_models" => {
                let result = boxed(|| self.model_library.reclassify_all_models()).await?;
                Ok(serde_json::to_value(result)?)
            }
            "get_inference_settings" => {
                let model_id =
                    params["model_id"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "model_id is required".to_string(),
                        })?;
                let settings = boxed(|| load_inference_settings(self, model_id)).await?;
                Ok(serde_json::to_value(settings)?)
            }
            "get_inference_settings_batch" => {
                validate_local_client_connection_token(self, &params)?;
                let model_ids = parse_model_ids_param(&params)?;
                let mut items = Vec::with_capacity(model_ids.len());
                for model_id in model_ids {
                    match boxed(|| load_inference_settings(self, &model_id)).await {
                        Ok(settings) => items.push(models::ModelInferenceSettingsBatchItem {
                            model_id,
                            settings,
                            error: None,
                        }),
                        Err(err) => items.push(models::ModelInferenceSettingsBatchItem {
                            model_id,
                            settings: Vec::new(),
                            error: Some(err.to_string()),
                        }),
                    }
                }
                Ok(serde_json::to_value(items)?)
            }
            "update_inference_settings" => {
                let model_id =
                    params["model_id"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "model_id is required".to_string(),
                        })?;
                let settings_value = if !params["settings"].is_null() {
                    params["settings"].clone()
                } else {
                    params["inference_settings"].clone()
                };
                let settings: Vec<models::InferenceParamSchema> =
                    serde_json::from_value(settings_value).map_err(|e| {
                        PumasError::InvalidParams {
                            message: format!("Invalid inference settings: {e}"),
                        }
                    })?;
                boxed(|| store_inference_settings(self, model_id, settings)).await?;
                Ok(serde_json::json!({ "success": true }))
            }
            "update_model_notes" => {
                let model_id =
                    params["model_id"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "model_id is required".to_string(),
                        })?;
                let notes = params["notes"].as_str().map(ToOwned::to_owned);
                let response = boxed(|| store_model_notes(self, model_id, notes)).await?;
                Ok(serde_json::to_value(response)?)
            }
            "get_library_status" => {
                let _ = boxed(|| {
                    reconcile_on_demand(self, ReconcileScope::AllModels, "ipc-get-library-status")
                })
                .await?;
                let model_count =
                    boxed(|| load_model_count(self.model_library.clone())).await? as u32;
                let pending_lookups = boxed(|| self.model_library.get_pending_lookups())
                    .await?
                    .len() as u32;
                Ok(serde_json::to_value(models::LibraryStatusResponse {
                    success: true,
                    error: None,
                    indexing: false,
                    deep_scan_in_progress: false,
                    model_count,
                    pending_lookups: Some(pending_lookups),
                    deep_scan_progress: None,
                })?)
            }
            "resolve_model_dependency_requirements" => {
                let model_id =
                    params["model_id"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "model_id is required".to_string(),
                        })?;
                let platform_context = params["platform_context"].as_str().ok_or_else(|| {
                    PumasError::InvalidParams {
                        message: "platform_context is required".to_string(),
                    }
                })?;
                let backend_key = params["backend_key"].as_str();
                let resolution = boxed(|| {
                    self.model_library.resolve_model_dependency_requirements(
                        model_id,
                        platform_context,
                        backend_key,
                    )
                })
                .await?;
                Ok(serde_json::to_value(resolution)?)
            }
            "resolve_model_execution_descriptor" => {
                let model_id =
                    params["model_id"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "model_id is required".to_string(),
                        })?;
                let descriptor = boxed(|| {
                    self.model_library
                        .resolve_model_execution_descriptor(model_id)
                })
                .await?;
                Ok(serde_json::to_value(descriptor)?)
            }
            "resolve_model_artifact_load_target" => {
                validate_local_client_connection_token(self, &params)?;
                let request_value = params
                    .get("request")
                    .cloned()
                    .unwrap_or_else(|| params.clone());
                let request: crate::models::ResolveModelArtifactLoadTargetRequest =
                    serde_json::from_value(request_value).map_err(|err| PumasError::Json {
                        message: format!(
                            "Invalid resolve_model_artifact_load_target request: {err}"
                        ),
                        source: Some(err),
                    })?;
                let response = boxed(|| {
                    self.model_library
                        .resolve_model_artifact_load_target(request)
                })
                .await?;
                Ok(serde_json::to_value(response)?)
            }
            "resolve_model_execution_descriptors_batch" => {
                validate_local_client_connection_token(self, &params)?;
                let model_ids = parse_model_ids_param(&params)?;
                let descriptors = boxed(|| {
                    self.model_library
                        .resolve_model_execution_descriptors_batch(&model_ids)
                })
                .await?;
                Ok(serde_json::to_value(descriptors)?)
            }
            "resolve_model_package_facts" => {
                validate_local_client_connection_token(self, &params)?;
                let object = params
                    .as_object()
                    .ok_or_else(|| PumasError::InvalidParams {
                        message: "model_id is required".to_string(),
                    })?;
                let model_id = ipc::protocol::bounded_model_id(object).map_err(|_| {
                    PumasError::InvalidParams {
                        message: "model_id must be a bounded relative model identity".to_string(),
                    }
                })?;
                let facts =
                    boxed(|| self.model_library.resolve_model_package_facts(&model_id)).await?;
                Ok(serde_json::to_value(facts)?)
            }
            "list_model_library_updates_since" => {
                let cursor = params["cursor"].as_str();
                let limit = params
                    .get("limit")
                    .and_then(|value| value.as_u64())
                    .map(|value| value as usize)
                    .unwrap_or(100);
                let updates = boxed(|| {
                    self.model_library
                        .list_model_library_updates_since(cursor, limit)
                })
                .await?;
                Ok(serde_json::to_value(updates)?)
            }
            "model_library_selector_snapshot" => {
                validate_local_client_connection_token(self, &params)?;
                let request_value = params
                    .get("request")
                    .cloned()
                    .unwrap_or_else(|| params.clone());
                let request: crate::models::ModelLibrarySelectorSnapshotRequest =
                    serde_json::from_value(request_value).map_err(|err| PumasError::Json {
                        message: format!("Invalid model_library_selector_snapshot request: {err}"),
                        source: Some(err),
                    })?;
                let snapshot =
                    boxed(|| self.model_library.model_library_selector_snapshot(request)).await?;
                Ok(serde_json::to_value(snapshot)?)
            }
            "get_runtime_profiles_snapshot" => {
                let snapshot = boxed(|| self.runtime_profile_service.snapshot()).await?;
                Ok(serde_json::to_value(snapshot)?)
            }
            "list_runtime_profile_updates_since" => {
                let cursor = params["cursor"].as_str();
                let feed =
                    boxed(|| self.runtime_profile_service.list_updates_since(cursor)).await?;
                Ok(serde_json::to_value(feed)?)
            }
            "upsert_runtime_profile" => {
                let profile: models::RuntimeProfileConfig =
                    serde_json::from_value(params["profile"].clone()).map_err(|e| {
                        PumasError::InvalidParams {
                            message: format!("Invalid runtime profile: {e}"),
                        }
                    })?;
                let response =
                    boxed(|| self.runtime_profile_service.upsert_profile(profile)).await?;
                Ok(serde_json::to_value(response)?)
            }
            "delete_runtime_profile" => {
                let profile_id: models::RuntimeProfileId =
                    serde_json::from_value(params["profile_id"].clone()).map_err(|e| {
                        PumasError::InvalidParams {
                            message: format!("Invalid runtime profile id: {e}"),
                        }
                    })?;
                let response =
                    boxed(|| self.runtime_profile_service.delete_profile(profile_id)).await?;
                Ok(serde_json::to_value(response)?)
            }
            "set_model_runtime_route" => {
                let route: models::ModelRuntimeRoute =
                    serde_json::from_value(params["route"].clone()).map_err(|e| {
                        PumasError::InvalidParams {
                            message: format!("Invalid model runtime route: {e}"),
                        }
                    })?;
                let response =
                    boxed(|| self.runtime_profile_service.set_model_route(route)).await?;
                Ok(serde_json::to_value(response)?)
            }
            "clear_model_runtime_route" => {
                let provider: models::RuntimeProviderId =
                    serde_json::from_value(params["provider"].clone()).map_err(|e| {
                        PumasError::InvalidParams {
                            message: format!("Invalid runtime provider: {e}"),
                        }
                    })?;
                let model_id =
                    params["model_id"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "model_id is required".to_string(),
                        })?;
                let response = boxed(|| {
                    self.runtime_profile_service
                        .clear_model_route(provider, model_id.to_string())
                })
                .await?;
                Ok(serde_json::to_value(response)?)
            }
            "resolve_runtime_profile_endpoint" => {
                let provider: models::RuntimeProviderId =
                    serde_json::from_value(params["provider"].clone()).map_err(|e| {
                        PumasError::InvalidParams {
                            message: format!("Invalid runtime provider: {e}"),
                        }
                    })?;
                let profile_id = if params["profile_id"].is_null() {
                    None
                } else {
                    Some(
                        serde_json::from_value(params["profile_id"].clone()).map_err(|e| {
                            PumasError::InvalidParams {
                                message: format!("Invalid runtime profile id: {e}"),
                            }
                        })?,
                    )
                };
                let endpoint = boxed(|| {
                    self.runtime_profile_service
                        .resolve_profile_endpoint(provider, profile_id)
                })
                .await?;
                Ok(serde_json::to_value(endpoint)?)
            }
            "resolve_runtime_profile_endpoint_for_operation" => {
                let provider: models::RuntimeProviderId =
                    serde_json::from_value(params["provider"].clone()).map_err(|e| {
                        PumasError::InvalidParams {
                            message: format!("Invalid runtime provider: {e}"),
                        }
                    })?;
                let profile_id = if params["profile_id"].is_null() {
                    None
                } else {
                    Some(
                        serde_json::from_value(params["profile_id"].clone()).map_err(|e| {
                            PumasError::InvalidParams {
                                message: format!("Invalid runtime profile id: {e}"),
                            }
                        })?,
                    )
                };
                let endpoint = boxed(|| {
                    self.runtime_profile_service
                        .resolve_profile_endpoint_for_operation(provider, profile_id)
                })
                .await?;
                Ok(serde_json::to_value(endpoint)?)
            }
            "resolve_model_runtime_profile_endpoint" => {
                let provider: models::RuntimeProviderId =
                    serde_json::from_value(params["provider"].clone()).map_err(|e| {
                        PumasError::InvalidParams {
                            message: format!("Invalid runtime provider: {e}"),
                        }
                    })?;
                let model_id =
                    params["model_id"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "model_id is required".to_string(),
                        })?;
                let profile_id = if params["profile_id"].is_null() {
                    None
                } else {
                    Some(
                        serde_json::from_value(params["profile_id"].clone()).map_err(|e| {
                            PumasError::InvalidParams {
                                message: format!("Invalid runtime profile id: {e}"),
                            }
                        })?,
                    )
                };
                let endpoint = boxed(|| {
                    self.runtime_profile_service
                        .resolve_model_endpoint(provider, model_id, profile_id)
                })
                .await?;
                Ok(serde_json::to_value(endpoint)?)
            }
            "resolve_model_runtime_profile_endpoint_for_operation" => {
                let provider: models::RuntimeProviderId =
                    serde_json::from_value(params["provider"].clone()).map_err(|e| {
                        PumasError::InvalidParams {
                            message: format!("Invalid runtime provider: {e}"),
                        }
                    })?;
                let model_id =
                    params["model_id"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "model_id is required".to_string(),
                        })?;
                let profile_id = if params["profile_id"].is_null() {
                    None
                } else {
                    Some(
                        serde_json::from_value(params["profile_id"].clone()).map_err(|e| {
                            PumasError::InvalidParams {
                                message: format!("Invalid runtime profile id: {e}"),
                            }
                        })?,
                    )
                };
                let endpoint = boxed(|| {
                    self.runtime_profile_service
                        .resolve_model_endpoint_for_operation(provider, model_id, profile_id)
                })
                .await?;
                Ok(serde_json::to_value(endpoint)?)
            }
            "model_runtime_route_auto_load" => {
                let provider: models::RuntimeProviderId =
                    serde_json::from_value(params["provider"].clone()).map_err(|e| {
                        PumasError::InvalidParams {
                            message: format!("Invalid runtime provider: {e}"),
                        }
                    })?;
                let model_id =
                    params["model_id"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "model_id is required".to_string(),
                        })?;
                let auto_load = boxed(|| {
                    self.runtime_profile_service
                        .model_route_auto_load(provider, model_id)
                })
                .await?;
                Ok(serde_json::to_value(auto_load)?)
            }
            "resolve_model_package_facts_summary" => {
                let model_id =
                    params["model_id"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "model_id is required".to_string(),
                        })?;
                let summary = boxed(|| {
                    self.model_library
                        .resolve_model_package_facts_summary(model_id)
                })
                .await?;
                Ok(serde_json::to_value(summary)?)
            }
            "resolve_model_package_facts_summaries" => {
                validate_local_client_connection_token(self, &params)?;
                let model_ids = parse_model_ids_param(&params)?;
                let summaries = boxed(|| {
                    self.model_library
                        .resolve_model_package_facts_summaries(&model_ids)
                })
                .await?;
                Ok(serde_json::to_value(summaries)?)
            }
            "model_package_facts_summary_snapshot" => {
                let limit = params
                    .get("limit")
                    .and_then(|value| value.as_u64())
                    .map(|value| value as usize)
                    .unwrap_or(500);
                let offset = params
                    .get("offset")
                    .and_then(|value| value.as_u64())
                    .map(|value| value as usize)
                    .unwrap_or(0);
                let snapshot = boxed(|| {
                    self.model_library
                        .model_package_facts_summary_snapshot(limit, offset)
                })
                .await?;
                Ok(serde_json::to_value(snapshot)?)
            }
            "resolve_pumas_model_ref" => {
                let input = params["input"]
                    .as_str()
                    .ok_or_else(|| PumasError::InvalidParams {
                        message: "input is required".to_string(),
                    })?;
                let model_ref = boxed(|| self.model_library.resolve_pumas_model_ref(input)).await?;
                Ok(serde_json::to_value(model_ref)?)
            }
            "audit_dependency_pin_compliance" => {
                let report = boxed(|| self.model_library.audit_dependency_pin_compliance()).await?;
                Ok(serde_json::to_value(report)?)
            }
            "list_models_needing_review" => {
                let filter: Option<model_library::ModelReviewFilter> =
                    serde_json::from_value(params["filter"].clone()).map_err(|e| {
                        PumasError::InvalidParams {
                            message: format!("Invalid review filter: {e}"),
                        }
                    })?;
                let items = boxed(|| self.model_library.list_models_needing_review(filter)).await?;
                Ok(serde_json::to_value(items)?)
            }
            "submit_model_review" => {
                let model_id =
                    params["model_id"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "model_id is required".to_string(),
                        })?;
                let patch = params["patch"].clone();
                let reviewer =
                    params["reviewer"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "reviewer is required".to_string(),
                        })?;
                let reason = params["reason"].as_str();
                let result = boxed(|| {
                    self.model_library
                        .submit_model_review(model_id, patch, reviewer, reason)
                })
                .await?;
                Ok(serde_json::to_value(result)?)
            }
            "reset_model_review" => {
                let model_id =
                    params["model_id"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "model_id is required".to_string(),
                        })?;
                let reviewer =
                    params["reviewer"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "reviewer is required".to_string(),
                        })?;
                let reason = params["reason"].as_str();
                let reset = boxed(|| {
                    self.model_library
                        .reset_model_review(model_id, reviewer, reason)
                })
                .await?;
                Ok(serde_json::to_value(reset)?)
            }
            "get_effective_model_metadata" => {
                let model_id =
                    params["model_id"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "model_id is required".to_string(),
                        })?;
                let _ = boxed(|| {
                    reconcile_on_demand(
                        self,
                        ReconcileScope::Model(model_id.to_string()),
                        "ipc-get-effective-metadata",
                    )
                })
                .await?;
                let metadata = boxed(|| {
                    load_effective_model_metadata(self.model_library.clone(), model_id.to_string())
                })
                .await?;
                Ok(serde_json::to_value(metadata)?)
            }
            "import_external_diffusers_directory" => {
                let spec: model_library::ExternalDiffusersImportSpec =
                    serde_json::from_value(params["spec"].clone()).map_err(|e| {
                        PumasError::InvalidParams {
                            message: format!("Invalid external diffusers import spec: {e}"),
                        }
                    })?;
                let result = boxed(|| {
                    self.model_importer
                        .import_external_diffusers_directory(&spec)
                })
                .await?;
                Ok(serde_json::to_value(result)?)
            }
            "import_model_in_place" => {
                let spec: model_library::InPlaceImportSpec =
                    serde_json::from_value(params["spec"].clone()).map_err(|e| {
                        PumasError::InvalidParams {
                            message: format!("Invalid in-place import spec: {e}"),
                        }
                    })?;
                let result =
                    boxed(|| super::models::import_in_place_with_source(self, &spec)).await?;
                Ok(serde_json::to_value(result)?)
            }
            "adopt_orphan_models" => {
                let result = boxed(|| self.model_importer.adopt_orphans(false)).await;
                Ok(serde_json::to_value(result)?)
            }
            "get_link_health" => {
                let registry = self.model_library.link_registry().read().await;
                Ok(serde_json::to_value(boxed(|| registry.health()).await?)?)
            }
            "clean_broken_links" => {
                let registry = self.model_library.link_registry().write().await;
                let broken = boxed(|| registry.cleanup_broken()).await?;
                for entry in &broken {
                    if boxed(|| path_exists(&entry.target)).await?
                        || boxed(|| path_is_symlink(&entry.target)).await?
                    {
                        let _ = boxed(|| self.model_library.remove_link_file(&entry.target)).await;
                    }
                }
                Ok(serde_json::to_value(models::CleanBrokenLinksResponse {
                    success: true,
                    cleaned: broken.len(),
                })?)
            }
            "get_links_for_model" => {
                let model_id =
                    params["model_id"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "model_id is required".to_string(),
                        })?;
                let registry = self.model_library.link_registry().read().await;
                let links = boxed(|| registry.get_links_for_model(model_id)).await;

                let link_info: Vec<models::LinkInfo> = links
                    .into_iter()
                    .map(|l| models::LinkInfo {
                        source: l.source.to_string_lossy().to_string(),
                        target: l.target.to_string_lossy().to_string(),
                        link_type: format!("{:?}", l.link_type).to_lowercase(),
                        app_id: l.app_id,
                        app_version: l.app_version,
                        created_at: l.created_at,
                    })
                    .collect();

                Ok(serde_json::to_value(models::LinksForModelResponse {
                    success: true,
                    links: link_info,
                })?)
            }
            "set_model_link_exclusion" => {
                let model_id =
                    params["model_id"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "model_id is required".to_string(),
                        })?;
                let app_id =
                    params["app_id"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "app_id is required".to_string(),
                        })?;
                let excluded = params
                    .get("excluded")
                    .and_then(|value| value.as_bool())
                    .unwrap_or(true);
                self.model_library
                    .index()
                    .set_link_exclusion(model_id, app_id, excluded)?;
                Ok(serde_json::to_value(models::BaseResponse::success())?)
            }
            "get_link_exclusions" => {
                let app_id =
                    params["app_id"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "app_id is required".to_string(),
                        })?;
                let excluded = self.model_library.index().get_excluded_model_ids(app_id)?;
                Ok(serde_json::to_value(models::LinkExclusionsResponse {
                    success: true,
                    error: None,
                    excluded_model_ids: excluded,
                })?)
            }
            "generate_model_migration_dry_run_report" => {
                let report = boxed(|| {
                    super::migration::generate_migration_dry_run_report_with_artifacts(
                        self.model_library.clone(),
                    )
                })
                .await?;
                Ok(serde_json::to_value(report)?)
            }
            "execute_model_migration" => {
                let mut report =
                    boxed(|| self.model_library.execute_migration_with_checkpoint()).await?;
                let mutated =
                    super::migration::mark_partial_download_moves_unsupported(&mut report);
                if mutated {
                    super::migration::recompute_execution_report_counts(&mut report);
                    boxed(|| {
                        super::migration::rewrite_migration_execution_report(
                            self.model_library.clone(),
                            report.clone(),
                        )
                    })
                    .await?;
                }
                self.model_library
                    .notify_model_library_refresh("migration_execution")?;
                Ok(serde_json::to_value(report)?)
            }
            "list_model_migration_reports" => {
                let reports =
                    boxed(|| super::migration::list_migration_reports(self.model_library.clone()))
                        .await?;
                Ok(serde_json::to_value(reports)?)
            }
            "delete_model_migration_report" => {
                let report_path =
                    params["report_path"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "report_path is required".to_string(),
                        })?;
                let report_path = crate::api::migration::normalize_migration_report_path(
                    self.model_library.library_root(),
                    report_path,
                )?;
                let deleted = boxed(|| {
                    super::migration::delete_migration_report(
                        self.model_library.clone(),
                        report_path.to_string_lossy().to_string(),
                    )
                })
                .await?;
                Ok(serde_json::to_value(deleted)?)
            }
            "prune_model_migration_reports" => {
                let keep_latest =
                    params["keep_latest"]
                        .as_u64()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "keep_latest is required".to_string(),
                        })? as usize;
                let pruned = boxed(|| {
                    super::migration::prune_migration_reports(
                        self.model_library.clone(),
                        keep_latest,
                    )
                })
                .await?;
                Ok(serde_json::to_value(pruned)?)
            }
            "search_hf_models" => {
                let query = params["query"].as_str().unwrap_or("");
                let kind = params["kind"].as_str();
                let limit = params["limit"].as_u64().unwrap_or(50) as usize;
                let models = boxed(|| search_hf_models(self, query, kind, limit)).await?;
                Ok(serde_json::to_value(models)?)
            }
            "search_hf_models_with_hydration" => {
                let query = params["query"].as_str().unwrap_or("");
                let kind = params["kind"].as_str();
                let limit = params["limit"].as_u64().unwrap_or(50) as usize;
                let hydrate_limit =
                    params["hydrate_limit"].as_u64().unwrap_or(limit as u64) as usize;
                let models = boxed(|| {
                    search_hf_models_with_hydration(self, query, kind, limit, hydrate_limit)
                })
                .await?;
                Ok(serde_json::to_value(models)?)
            }
            "get_hf_download_details" => {
                let repo_id =
                    params["repo_id"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "repo_id is required".to_string(),
                        })?;
                let quants: Vec<String> = serde_json::from_value(params["quants"].clone())
                    .map_err(|e| PumasError::InvalidParams {
                        message: format!("Invalid quants: {e}"),
                    })?;
                let details = boxed(|| get_hf_download_details(self, repo_id, &quants)).await?;
                Ok(serde_json::to_value(details)?)
            }
            "start_hf_download" => {
                let request: model_library::DownloadRequest =
                    serde_json::from_value(params["request"].clone()).map_err(|e| {
                        PumasError::InvalidParams {
                            message: format!("Invalid download request: {e}"),
                        }
                    })?;
                let download_id = boxed(|| start_hf_download(self, &request)).await?;
                Ok(serde_json::to_value(download_id)?)
            }
            "get_hf_download_progress" => {
                let download_id =
                    params["download_id"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "download_id is required".to_string(),
                        })?;
                let progress = boxed(|| get_hf_download_progress(self, download_id)).await?;
                Ok(serde_json::to_value(progress)?)
            }
            "cancel_hf_download" => {
                let download_id =
                    params["download_id"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "download_id is required".to_string(),
                        })?;
                let cancelled = boxed(|| cancel_hf_download(self, download_id)).await?;
                Ok(serde_json::to_value(cancelled)?)
            }
            "pause_hf_download" => {
                let download_id =
                    params["download_id"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "download_id is required".to_string(),
                        })?;
                let paused = boxed(|| pause_hf_download(self, download_id)).await?;
                Ok(serde_json::to_value(paused)?)
            }
            "resume_hf_download" => {
                let download_id =
                    params["download_id"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "download_id is required".to_string(),
                        })?;
                let resumed = boxed(|| resume_hf_download(self, download_id)).await?;
                Ok(serde_json::to_value(resumed)?)
            }
            "list_hf_downloads" => {
                let downloads = boxed(|| list_hf_downloads(self)).await?;
                Ok(serde_json::to_value(downloads)?)
            }
            "list_interrupted_downloads" => {
                let downloads = boxed(|| list_interrupted_downloads(self)).await?;
                Ok(serde_json::to_value(downloads)?)
            }
            "recover_download" => {
                let repo_id =
                    params["repo_id"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "repo_id is required".to_string(),
                        })?;
                let dest_dir =
                    params["dest_dir"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "dest_dir is required".to_string(),
                        })?;
                let download_id = boxed(|| recover_download(self, repo_id, dest_dir)).await?;
                Ok(serde_json::to_value(download_id)?)
            }
            "resume_partial_download" => {
                let repo_id =
                    params["repo_id"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "repo_id is required".to_string(),
                        })?;
                let dest_dir =
                    params["dest_dir"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "dest_dir is required".to_string(),
                        })?;
                let action = boxed(|| resume_partial_download(self, repo_id, dest_dir)).await?;
                Ok(serde_json::to_value(action)?)
            }
            "refetch_metadata_from_hf" => {
                let model_id =
                    params["model_id"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "model_id is required".to_string(),
                        })?;
                let metadata = boxed(|| refetch_metadata_from_hf(self, model_id)).await?;
                Ok(serde_json::to_value(metadata)?)
            }
            "lookup_hf_metadata_for_file" => {
                let file_path =
                    params["file_path"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "file_path is required".to_string(),
                        })?;
                let result = boxed(|| lookup_hf_metadata_for_file(self, file_path)).await?;
                Ok(serde_json::to_value(result)?)
            }
            "lookup_hf_metadata_for_bundle_directory" => {
                let dir_path =
                    params["dir_path"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "dir_path is required".to_string(),
                        })?;
                let result =
                    boxed(|| lookup_hf_metadata_for_bundle_directory(self, dir_path)).await?;
                Ok(serde_json::to_value(result)?)
            }
            "set_hf_token" => {
                let token = params["token"]
                    .as_str()
                    .ok_or_else(|| PumasError::InvalidParams {
                        message: "token is required".to_string(),
                    })?;
                boxed(|| set_hf_token(self, token)).await?;
                Ok(serde_json::json!({ "success": true }))
            }
            "clear_hf_token" => {
                boxed(|| clear_hf_token(self)).await?;
                Ok(serde_json::json!({ "success": true }))
            }
            "get_hf_auth_status" => {
                let status = boxed(|| get_hf_auth_status(self)).await?;
                Ok(serde_json::to_value(status)?)
            }
            "get_hf_repo_files" => {
                let repo_id =
                    params["repo_id"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "repo_id is required".to_string(),
                        })?;
                let tree = boxed(|| get_hf_repo_files(self, repo_id)).await?;
                Ok(serde_json::to_value(tree)?)
            }
            "is_online" => Ok(serde_json::to_value(self.network_manager.is_online())?),
            "connectivity_state" => Ok(serde_json::to_value(self.network_manager.connectivity())?),
            "check_connectivity" => {
                let state = boxed(|| self.network_manager.check_connectivity()).await;
                Ok(serde_json::to_value(state)?)
            }
            "network_status" => {
                let status = boxed(|| self.network_manager.status()).await;
                Ok(serde_json::to_value(status)?)
            }
            "get_network_status_response" => {
                let response = boxed(|| network_status_response(self)).await;
                Ok(serde_json::to_value(response)?)
            }
            "get_disk_space" => {
                let response = boxed(|| disk_space_response(self)).await?;
                Ok(serde_json::to_value(response)?)
            }
            "get_status_response" => {
                let response = boxed(|| status_response(self)).await?;
                Ok(serde_json::to_value(response)?)
            }
            "get_system_resources" => {
                let response = boxed(|| system_resources_response(self)).await?;
                Ok(serde_json::to_value(response)?)
            }
            "is_ollama_running" => Ok(serde_json::to_value(
                boxed(|| is_ollama_running(self)).await,
            )?),
            "stop_ollama" => {
                let stopped = boxed(|| stop_ollama(self)).await?;
                Ok(serde_json::to_value(stopped)?)
            }
            "launch_ollama" => {
                let tag = params["tag"]
                    .as_str()
                    .ok_or_else(|| PumasError::InvalidParams {
                        message: "tag is required".to_string(),
                    })?;
                let version_dir =
                    params["version_dir"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "version_dir is required".to_string(),
                        })?;
                let version_dir =
                    boxed(|| validate_local_directory_target_path(version_dir, "version_dir"))
                        .await?;
                let response = boxed(|| launch_ollama(self, tag, version_dir.as_path())).await?;
                Ok(serde_json::to_value(response)?)
            }
            "launch_runtime_profile" => {
                let profile_id: models::RuntimeProfileId =
                    serde_json::from_value(params["profile_id"].clone()).map_err(|e| {
                        PumasError::InvalidParams {
                            message: format!("Invalid runtime profile id: {e}"),
                        }
                    })?;
                let tag = params["tag"]
                    .as_str()
                    .ok_or_else(|| PumasError::InvalidParams {
                        message: "tag is required".to_string(),
                    })?;
                let version_dir =
                    params["version_dir"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "version_dir is required".to_string(),
                        })?;
                let version_dir =
                    boxed(|| validate_local_directory_target_path(version_dir, "version_dir"))
                        .await?;
                let model_id = params["model_id"].as_str().map(ToOwned::to_owned);
                let response = boxed(|| {
                    launch_runtime_profile(
                        self,
                        profile_id,
                        tag,
                        version_dir.as_path(),
                        model_id,
                        None,
                    )
                })
                .await?;
                Ok(serde_json::to_value(response)?)
            }
            "stop_runtime_profile" => {
                let profile_id: models::RuntimeProfileId =
                    serde_json::from_value(params["profile_id"].clone()).map_err(|e| {
                        PumasError::InvalidParams {
                            message: format!("Invalid runtime profile id: {e}"),
                        }
                    })?;
                let stopped = boxed(|| stop_runtime_profile(self, profile_id)).await?;
                Ok(serde_json::to_value(stopped)?)
            }
            "is_torch_running" => Ok(serde_json::to_value(
                boxed(|| is_torch_running(self)).await,
            )?),
            "stop_torch" => {
                let stopped = boxed(|| stop_torch(self)).await?;
                Ok(serde_json::to_value(stopped)?)
            }
            "launch_torch" => {
                let tag = params["tag"]
                    .as_str()
                    .ok_or_else(|| PumasError::InvalidParams {
                        message: "tag is required".to_string(),
                    })?;
                let version_dir =
                    params["version_dir"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "version_dir is required".to_string(),
                        })?;
                let version_dir =
                    boxed(|| validate_local_directory_target_path(version_dir, "version_dir"))
                        .await?;
                let response = boxed(|| launch_torch(self, tag, version_dir.as_path())).await?;
                Ok(serde_json::to_value(response)?)
            }
            "get_last_launch_log" => {
                let log = boxed(|| get_last_launch_log(self)).await;
                Ok(serde_json::to_value(log)?)
            }
            "get_last_launch_error" => {
                let error = boxed(|| get_last_launch_error(self)).await;
                Ok(serde_json::to_value(error)?)
            }
            "get_status" => Ok(serde_json::json!({
                "success": true,
                "version": env!("CARGO_PKG_VERSION"),
                "is_primary": true,
            })),
            "has_background_fetch_completed" => {
                let completed = self._state.read().await.background_fetch_completed;
                Ok(serde_json::to_value(completed)?)
            }
            "reset_background_fetch_flag" => {
                self._state.write().await.background_fetch_completed = false;
                Ok(serde_json::json!({ "success": true }))
            }
            "get_launcher_version" => {
                let launcher_root = launcher_root_from_primary(self);
                let response = tokio::task::spawn_blocking(move || {
                    let updater = crate::launcher::LauncherUpdater::new(&launcher_root);
                    updater.get_version_info()
                })
                .await
                .map_err(|e| {
                    crate::error::PumasError::Other(format!(
                        "Failed to join get_launcher_version task: {}",
                        e
                    ))
                })?;
                Ok(response)
            }
            "check_launcher_updates" => {
                let force_refresh = params["force_refresh"].as_bool().unwrap_or(false);
                let updater =
                    crate::launcher::LauncherUpdater::new(launcher_root_from_primary(self));
                let result = boxed(|| updater.check_for_updates(force_refresh)).await;
                Ok(serde_json::to_value(result)?)
            }
            "apply_launcher_update" => {
                let updater =
                    crate::launcher::LauncherUpdater::new(launcher_root_from_primary(self));
                let result = boxed(|| updater.apply_update()).await;
                Ok(serde_json::to_value(result)?)
            }
            "ping" => Ok(serde_json::json!("pong")),
            // Conversion methods
            "start_conversion" => {
                let request: conversion::ConversionRequest = serde_json::from_value(params)
                    .map_err(|e| PumasError::InvalidParams {
                        message: format!("Invalid conversion request: {e}"),
                    })?;
                let id = boxed(|| self.conversion_manager.start_conversion(request)).await?;
                Ok(serde_json::json!({ "conversion_id": id }))
            }
            "get_conversion_progress" => {
                let id =
                    params["conversion_id"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "conversion_id is required".to_string(),
                        })?;
                let progress = self.conversion_manager.get_progress(id);
                Ok(serde_json::to_value(progress)?)
            }
            "cancel_conversion" => {
                let id =
                    params["conversion_id"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "conversion_id is required".to_string(),
                        })?;
                let cancelled = boxed(|| self.conversion_manager.cancel_conversion(id)).await?;
                Ok(serde_json::json!({ "cancelled": cancelled }))
            }
            "list_conversions" => {
                let conversions = self.conversion_manager.list_conversions();
                Ok(serde_json::to_value(conversions)?)
            }
            "is_conversion_environment_ready" => {
                let ready = boxed(|| self.conversion_manager.is_environment_ready_async()).await?;
                Ok(serde_json::json!({ "ready": ready }))
            }
            "ensure_conversion_environment" => {
                boxed(|| self.conversion_manager.ensure_environment()).await?;
                Ok(serde_json::json!({ "success": true }))
            }
            "supported_quant_types" => {
                let types = boxed(|| self.conversion_manager.supported_quant_types_async()).await?;
                Ok(serde_json::to_value(types)?)
            }
            // Quantization backend methods
            "backend_status" => {
                let status = boxed(|| self.conversion_manager.backend_status_async()).await?;
                Ok(serde_json::to_value(status)?)
            }
            "ensure_backend_environment" => {
                let backend_str =
                    params["backend"]
                        .as_str()
                        .ok_or_else(|| PumasError::InvalidParams {
                            message: "backend is required".to_string(),
                        })?;
                let backend: conversion::QuantBackend =
                    serde_json::from_value(serde_json::json!(backend_str)).map_err(|e| {
                        PumasError::InvalidParams {
                            message: format!("Invalid backend: {e}"),
                        }
                    })?;
                boxed(|| self.conversion_manager.ensure_backend_environment(backend)).await?;
                Ok(serde_json::json!({ "success": true }))
            }
            _ => Err(PumasError::InvalidParams {
                message: format!("Unknown IPC method: {}", method),
            }),
        }
    }

    async fn subscribe_model_library_update_stream_since(
        &self,
        cursor: &str,
        connection_token: Option<&str>,
    ) -> std::result::Result<Option<model_library::ModelLibraryUpdateSubscriber>, PumasError> {
        validate_local_client_connection_token_value(self, connection_token)?;
        Ok(Some(
            self.model_library
                .subscribe_model_library_update_stream_since(cursor)
                .await?,
        ))
    }
}

#[cfg(test)]
impl PrimaryState {
    /// Disposable owner composition without ambient credentials or background probes.
    pub(crate) async fn package_facts_test_owner(root: &Path) -> Arc<Self> {
        use super::{ReconciliationCoordinator, RuntimeTasks, WatcherWriteSuppressor};
        use std::time::Duration;
        use tokio::sync::Mutex;

        let library = Arc::new(
            model_library::ModelLibrary::new(root.join("shared-resources/models"))
                .await
                .unwrap(),
        );
        let tasks = RuntimeTasks::new();
        std::fs::create_dir_all(root.join("state")).unwrap();
        let persistence = Arc::new(model_library::DownloadPersistence::new(&root.join("state")));
        library
            .install_mutation_authority(
                tasks.clone(),
                model_library::DownloadDestinationRoot::open(library.library_root()).unwrap(),
                persistence,
            )
            .unwrap();
        let acquisition = Arc::new(crate::acquisition::AcquisitionService::new(Arc::new(
            crate::acquisition::AcquisitionStore::new(&root.join("state")),
        )));
        let provider_registry = crate::providers::ProviderRegistry::builtin();
        Arc::new(Self {
            _state: Arc::new(RwLock::new(ApiState {
                background_fetch_completed: false,
            })),
            network_manager: Arc::new(network::NetworkManager::new().unwrap()),
            process_manager: Arc::new(RwLock::new(None)),
            resource_tracker: Arc::new(system::ResourceTracker::default()),
            status_telemetry: Arc::new(super::status_telemetry::StatusTelemetryService::default()),
            system_utils: Arc::new(system::SystemUtils::new(root)),
            model_importer: model_library::ModelImporter::new(library.clone()),
            conversion_manager: Arc::new(conversion::ConversionManager::new(
                root.to_path_buf(),
                library.clone(),
                Arc::new(model_library::ModelImporter::new(library.clone())),
            )),
            runtime_profile_service: Arc::new(
                crate::runtime_profiles::RuntimeProfileService::with_provider_registry_and_adapters(
                    root,
                    provider_registry.clone(),
                    crate::runtime_profiles::RuntimeProviderAdapters::builtin(),
                ),
            ),
            serving_service: Arc::new(crate::serving::ServingService::with_provider_registry(
                provider_registry,
            )),
            intent_service: Arc::new(crate::intent::IntentService::new(
                library.clone(),
                None,
                tasks.clone(),
            )),
            card_media: super::card_media::start(
                &root.join("launcher-data"),
                &library,
                None,
                &tasks,
            ),
            model_library: library,
            acquisition,
            hf_client: None,
            secret_store: crate::secret_store::SecretStore::platform_default(),
            access_policy: crate::access::AccessPolicy::open(
                root,
                crate::secret_store::SecretStore::platform_default(),
            ),
            usage_ledger: crate::usage::UsageLedger::open(&root.join("usage")),
            runtime_tasks: tasks,
            reconciliation: Arc::new(ReconciliationCoordinator::new(
                Duration::ZERO,
                Duration::ZERO,
            )),
            watcher_write_suppressor: Arc::new(WatcherWriteSuppressor::new(Duration::from_secs(1))),
            source_lookup: crate::api::source_lookup::SourceLookupService::new(),
            server_handle: Mutex::new(None),
            registry: Some(registry::LibraryRegistry::open_at(&root.join("registry.db")).unwrap()),
            instance_claim: Mutex::new(None),
            ready_instance: std::sync::OnceLock::new(),
            external_service_tasks: RuntimeTasks::default(),
            instance_shutdown: std::sync::OnceLock::new(),
        })
    }
}

/// Internal state for the API.
pub(crate) struct ApiState {
    /// Whether background fetch has completed
    pub(crate) background_fetch_completed: bool,
}

pub(super) fn launcher_root_from_primary(primary: &PrimaryState) -> PathBuf {
    primary
        .model_library
        .library_root()
        .parent()
        .and_then(Path::parent)
        .unwrap_or_else(|| primary.model_library.library_root())
        .to_path_buf()
}

fn validate_local_client_connection_token(
    primary: &PrimaryState,
    params: &serde_json::Value,
) -> std::result::Result<(), PumasError> {
    validate_local_client_connection_token_value(primary, params["connection_token"].as_str())
}

fn parse_model_ids_param(
    params: &serde_json::Value,
) -> std::result::Result<Vec<String>, PumasError> {
    serde_json::from_value(params["model_ids"].clone()).map_err(|err| PumasError::InvalidParams {
        message: format!("model_ids must be an array of strings: {err}"),
    })
}

fn parse_ipc_param<T>(params: &serde_json::Value, field: &str) -> std::result::Result<T, PumasError>
where
    T: serde::de::DeserializeOwned,
{
    serde_json::from_value(params[field].clone()).map_err(|_| PumasError::InvalidParams {
        message: format!("{field} is invalid"),
    })
}

fn validate_local_client_connection_token_value(
    primary: &PrimaryState,
    provided: Option<&str>,
) -> std::result::Result<(), PumasError> {
    let Some(registry) = &primary.registry else {
        return Err(PumasError::InvalidParams {
            message: "local client token validation requires a registry-backed instance"
                .to_string(),
        });
    };
    let owned = primary
        .ready_instance
        .get()
        .ok_or_else(|| PumasError::Other("owner is not ready".into()))?;
    let current = registry
        .get_instance(&owned.library_path)?
        .ok_or_else(|| PumasError::Other("owner generation unavailable".into()))?;
    if current.started_at != owned.started_at || current.connection_token != owned.connection_token
    {
        return Err(PumasError::Other("owner generation changed".into()));
    }
    let expected = owned
        .connection_token
        .clone()
        .ok_or_else(|| PumasError::InvalidParams {
            message: "running Pumas instance is missing a local client connection token"
                .to_string(),
        })?;

    if provided != Some(expected.as_str()) {
        return Err(PumasError::InvalidParams {
            message: "invalid local client connection token".to_string(),
        });
    }

    Ok(())
}

async fn load_inference_settings(
    primary: &PrimaryState,
    model_id: &str,
) -> std::result::Result<Vec<models::InferenceParamSchema>, PumasError> {
    super::models::load_inference_settings_for_model(
        primary.model_library.clone(),
        model_id.to_owned(),
    )
    .await
}

async fn store_inference_settings(
    primary: &PrimaryState,
    model_id: &str,
    settings: Vec<models::InferenceParamSchema>,
) -> std::result::Result<(), PumasError> {
    super::models::store_inference_settings_for_model(
        primary.model_library.clone(),
        model_id.to_owned(),
        settings,
    )
    .await
}

async fn store_model_notes(
    primary: &PrimaryState,
    model_id: &str,
    notes: Option<String>,
) -> std::result::Result<models::UpdateModelNotesResponse, PumasError> {
    let library = &primary.model_library;
    let model_dir = library.library_root().join(model_id);

    if !path_exists(&model_dir).await? {
        return Ok(models::UpdateModelNotesResponse {
            success: false,
            error: Some(format!("Model not found: {}", model_id)),
            model_id: model_id.to_string(),
            notes: None,
        });
    }

    let mut metadata =
        load_model_metadata_or_default(primary.model_library.clone(), model_dir.clone()).await?;
    let normalized_notes = notes.filter(|value| !value.trim().is_empty());
    metadata.notes = normalized_notes.clone();
    metadata.updated_date = Some(chrono::Utc::now().to_rfc3339());

    library.save_metadata(&model_dir, &metadata).await?;
    library.index_model_dir(&model_dir).await?;

    Ok(models::UpdateModelNotesResponse {
        success: true,
        error: None,
        model_id: model_id.to_string(),
        notes: normalized_notes,
    })
}

#[cfg(test)]
mod tests {
    use super::validate_local_directory_target_path;
    use tempfile::TempDir;

    /// Every IPC request runs through the dispatcher, so its poll frame comes
    /// out of the stack the method has. In an unoptimized build it took 1 MB
    /// of a tokio worker's 2 MiB stack. An unknown method passes through it
    /// and stops; that must fit in a quarter of a worker stack. (Overflowing
    /// aborts the test process with "thread 'ipc-dispatch-stack-budget' has
    /// overflowed its stack".)
    #[tokio::test]
    async fn ipc_dispatch_leaves_the_worker_stack_to_the_method() {
        use crate::ipc::server::IpcDispatch;
        const DISPATCH_STACK_BUDGET: usize = 512 * 1024;
        let root = TempDir::new().unwrap();
        let owner = super::PrimaryState::package_facts_test_owner(root.path()).await;
        // The last reference stays here, so the owner drops on the runtime.
        let dispatched = owner.clone();
        let error = std::thread::Builder::new()
            .name("ipc-dispatch-stack-budget".into())
            .stack_size(DISPATCH_STACK_BUDGET)
            .spawn(move || {
                futures::executor::block_on(
                    dispatched.dispatch("no_such_method", serde_json::json!({})),
                )
            })
            .unwrap()
            .join()
            .unwrap()
            .unwrap_err();
        assert!(error.to_string().contains("Unknown IPC method"), "{error}");
        drop(owner);
    }

    #[tokio::test]
    async fn validate_local_directory_target_path_canonicalizes_existing_directory() {
        let temp_dir = TempDir::new().expect("temp dir");
        let validated = validate_local_directory_target_path(
            temp_dir.path().to_string_lossy().as_ref(),
            "models_path",
        )
        .await
        .expect("existing directory should validate");

        assert_eq!(
            validated,
            temp_dir.path().canonicalize().expect("canonical path")
        );
    }

    #[tokio::test]
    async fn validate_local_directory_target_path_preserves_missing_child_under_existing_parent() {
        let temp_dir = TempDir::new().expect("temp dir");
        let nested = temp_dir.path().join("models").join("incoming");
        let validated =
            validate_local_directory_target_path(nested.to_string_lossy().as_ref(), "models_path")
                .await
                .expect("missing child path should validate against existing parent");

        assert_eq!(
            validated,
            temp_dir
                .path()
                .canonicalize()
                .expect("canonical temp dir")
                .join("models")
                .join("incoming")
        );
    }

    #[tokio::test]
    async fn validate_local_directory_target_path_rejects_existing_file() {
        let temp_dir = TempDir::new().expect("temp dir");
        let file_path = temp_dir.path().join("metadata.json");
        tokio::fs::write(&file_path, "{}")
            .await
            .expect("write test file");

        let error = validate_local_directory_target_path(
            file_path.to_string_lossy().as_ref(),
            "models_path",
        )
        .await
        .expect_err("file path should be rejected");

        assert!(matches!(
            error,
            crate::error::PumasError::InvalidParams { message }
                if message.contains("models_path must reference a directory")
        ));
    }
}
