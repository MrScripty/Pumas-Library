//! Model library methods on PumasApi.

use super::{reconcile_on_demand, reconcile_required_model_index, ReconcileScope};
use crate::error::{PumasError, Result};
use crate::index::{ModelRecord, SearchResult};
use crate::model_library;
use crate::models;
use crate::PumasApi;
use serde_json::Value;
use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::Arc;
use tokio::fs;

async fn path_exists(path: &Path) -> Result<bool> {
    fs::try_exists(path)
        .await
        .map_err(|err| crate::error::PumasError::io_with_path(err, path))
}

async fn validate_existing_local_file_path(file_path: &str) -> Result<std::path::PathBuf> {
    let trimmed = file_path.trim();
    if trimmed.is_empty() {
        return Err(PumasError::InvalidParams {
            message: "file_path is required".to_string(),
        });
    }

    let path = std::path::PathBuf::from(trimmed);
    let canonical = fs::canonicalize(&path)
        .await
        .map_err(|source| match source.kind() {
            ErrorKind::NotFound => PumasError::InvalidParams {
                message: format!("file_path not found: {}", path.display()),
            },
            _ => PumasError::io_with_path(source, &path),
        })?;

    let metadata = fs::metadata(&canonical)
        .await
        .map_err(|source| PumasError::io_with_path(source, &canonical))?;
    if metadata.is_file() {
        Ok(canonical)
    } else {
        Err(PumasError::InvalidParams {
            message: format!("file_path must reference a file: {}", canonical.display()),
        })
    }
}

pub(crate) async fn validate_existing_local_directory_path(
    dir_path: &str,
) -> Result<std::path::PathBuf> {
    let trimmed = dir_path.trim();
    if trimmed.is_empty() {
        return Err(PumasError::InvalidParams {
            message: "model_dir is required".to_string(),
        });
    }

    let path = std::path::PathBuf::from(trimmed);
    let canonical = fs::canonicalize(&path)
        .await
        .map_err(|source| match source.kind() {
            ErrorKind::NotFound => PumasError::InvalidParams {
                message: format!("model_dir not found: {}", path.display()),
            },
            _ => PumasError::io_with_path(source, &path),
        })?;

    let metadata = fs::metadata(&canonical)
        .await
        .map_err(|source| PumasError::io_with_path(source, &canonical))?;
    if metadata.is_dir() {
        Ok(canonical)
    } else {
        Err(PumasError::InvalidParams {
            message: format!(
                "model_dir must reference a directory: {}",
                canonical.display()
            ),
        })
    }
}

async fn load_model_metadata_or_default(
    library: Arc<model_library::ModelLibrary>,
    model_dir: std::path::PathBuf,
) -> Result<models::ModelMetadata> {
    tokio::task::spawn_blocking(move || Ok(library.load_metadata(&model_dir)?.unwrap_or_default()))
        .await
        .map_err(|err| {
            PumasError::Other(format!("Failed to join model metadata load task: {}", err))
        })?
}

/// What resolving a model's inference settings reads.
struct InferenceSnapshot {
    metadata: models::ModelMetadata,
    file_format: String,
    /// The surface Pumas owns for the model, when it applies its settings.
    surface: Option<models::InferenceSurface>,
}

/// What an unreadable chat template does to resolving a surface.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TemplateRead {
    /// The read fails with its reason: a schema or save must not offer or
    /// accept thinking levels nobody checked.
    Required,
    /// The template is taken to have no thinking controls, so a request
    /// gets no saved thinking level, and the reason is logged.
    BestEffort,
}

async fn load_inference_snapshot(
    library: Arc<model_library::ModelLibrary>,
    model_dir: std::path::PathBuf,
    model_id: String,
    template: TemplateRead,
) -> Result<InferenceSnapshot> {
    let (blocking_dir, blocking_id) = (model_dir.clone(), model_id.clone());
    let mut snapshot = tokio::task::spawn_blocking(move || {
        let (model_dir, model_id) = (blocking_dir, blocking_id);
        let metadata = library.load_metadata(&model_dir)?.unwrap_or_default();
        let primary = library.get_primary_model_file(&model_id);
        let file_format = primary
            .as_deref()
            .and_then(|path| {
                path.extension()
                    .and_then(|ext| ext.to_str())
                    .map(|ext| ext.to_lowercase())
            })
            .unwrap_or_default();
        let mut surface =
            models::inference_surface(&metadata, &file_format, models::ChatTemplateThinking::NONE);
        // Only a GGUF text model's surface depends on its chat template; the
        // view, the save and every request read the same template facts.
        if let (Some(models::InferenceSurface::GgufText { .. }), Some(path)) =
            (surface, primary.as_deref())
        {
            let thinking = match model_library::gguf_chat_template_thinking(path) {
                Ok(thinking) => thinking,
                Err(err) if template == TemplateRead::BestEffort => {
                    tracing::warn!("Applying no saved thinking level to {model_id}: {err}");
                    models::ChatTemplateThinking::NONE
                }
                Err(err) => return Err(err),
            };
            surface = models::inference_surface(&metadata, &file_format, thinking);
        }
        Ok(InferenceSnapshot {
            metadata,
            file_format,
            surface,
        })
    })
    .await
    .map_err(|err| {
        PumasError::Other(format!(
            "Failed to join inference metadata snapshot task: {}",
            err
        ))
    })??;
    // A Transformers text model's surface depends on the chat template in
    // its own files, read as the launch reads them for its parsers.
    if let Some(models::InferenceSurface::TransformersText { .. }) = snapshot.surface {
        let thinking = match transformers_template_thinking(&model_dir).await {
            Ok(thinking) => thinking,
            Err(files) if template == TemplateRead::BestEffort => {
                tracing::warn!(
                    "Applying no saved thinking level to {model_id}: its chat template \
                     could not be read ({files})"
                );
                models::ChatTemplateThinking::NONE
            }
            Err(files) => {
                return Err(PumasError::Validation {
                    field: "chat_template".into(),
                    message: format!(
                        "The chat template of {} could not be read ({files})",
                        model_dir.display()
                    ),
                })
            }
        };
        snapshot.surface =
            models::inference_surface(&snapshot.metadata, &snapshot.file_format, thinking);
    }
    // A surface with no settings (embedding, reranking, decision) applies
    // nothing: its stored settings are for other apps, edited as such.
    snapshot.surface = snapshot
        .surface
        .filter(|surface| !surface.settings().is_empty());
    Ok(snapshot)
}

/// The thinking controls of a Transformers package's chat template, read
/// as the launch reads it for its parsers, or the template files that could
/// not be read. Every request reads them, so a successful read is kept per
/// package and read again when a template file's size, modification time or
/// (on Unix) status change time differs, which a permission change also
/// moves. A failed read is never kept: it is read again on every call.
async fn transformers_template_thinking(
    package: &std::path::Path,
) -> std::result::Result<models::ChatTemplateThinking, String> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static READ: OnceLock<
        Mutex<HashMap<std::path::PathBuf, (TemplateFilesIdentity, models::ChatTemplateThinking)>>,
    > = OnceLock::new();

    let identity = template_files_identity(package).await;
    let cache = READ.get_or_init(Default::default);
    if let Some((known, read)) = cache
        .lock()
        .ok()
        .and_then(|read| read.get(package).cloned())
    {
        if known == identity {
            return Ok(read);
        }
    }
    let format = crate::providers::output_parsers::ModelFormat::read(package).await;
    let read = match format.unreadable_templates() {
        None => Ok(models::ChatTemplateThinking::from_template(
            &format.chat_template,
        )),
        Some(files) => Err(files),
    };
    if let (Ok(thinking), Ok(mut cached)) = (&read, cache.lock()) {
        cached.insert(package.to_path_buf(), (identity, *thinking));
    }
    read
}

/// Each template source's path, size, modification time and status change
/// time (Unix only); a missing file has none.
type TemplateFilesIdentity = Vec<(
    std::path::PathBuf,
    u64,
    Option<std::time::SystemTime>,
    Option<(i64, i64)>,
)>;

/// The size, modification and status change times of every file a package's chat template
/// can come from, including the named templates in `additional_chat_templates/`.
async fn template_files_identity(package: &std::path::Path) -> TemplateFilesIdentity {
    let mut paths: Vec<std::path::PathBuf> = [
        "chat_template.jinja",
        "chat_template.json",
        "tokenizer_config.json",
        crate::providers::output_parsers::NAMED_TEMPLATES_DIR,
    ]
    .iter()
    .map(|name| package.join(name))
    .collect();
    if let Ok(mut entries) =
        fs::read_dir(package.join(crate::providers::output_parsers::NAMED_TEMPLATES_DIR)).await
    {
        while let Ok(Some(entry)) = entries.next_entry().await {
            paths.push(entry.path());
        }
    }
    paths.sort();
    let mut identity = Vec::with_capacity(paths.len());
    for path in paths {
        let (len, modified, changed) = match fs::metadata(&path).await {
            Ok(metadata) => (
                metadata.len(),
                metadata.modified().ok(),
                status_changed(&metadata),
            ),
            Err(_) => (0, None, None),
        };
        identity.push((path, len, modified, changed));
    }
    identity
}

/// When a file's status (permissions, owner, links) last changed.
#[cfg(unix)]
fn status_changed(metadata: &std::fs::Metadata) -> Option<(i64, i64)> {
    use std::os::unix::fs::MetadataExt;
    Some((metadata.ctime(), metadata.ctime_nsec()))
}

#[cfg(not(unix))]
fn status_changed(_metadata: &std::fs::Metadata) -> Option<(i64, i64)> {
    None
}

async fn load_effective_model_metadata(
    library: Arc<model_library::ModelLibrary>,
    model_id: String,
) -> Result<Option<models::ModelMetadata>> {
    tokio::task::spawn_blocking(move || library.get_effective_metadata(&model_id))
        .await
        .map_err(|err| {
            PumasError::Other(format!(
                "Failed to join effective model metadata task: {}",
                err
            ))
        })?
}

async fn load_model_count(library: Arc<model_library::ModelLibrary>) -> Result<usize> {
    tokio::task::spawn_blocking(move || library.model_count())
        .await
        .map_err(|err| PumasError::Other(format!("Failed to join model count task: {}", err)))?
}

async fn require_model_dir(
    library: &model_library::ModelLibrary,
    model_id: &str,
) -> Result<std::path::PathBuf> {
    let model_dir = library.library_root().join(model_id);
    if !path_exists(&model_dir).await? {
        return Err(crate::error::PumasError::Other(format!(
            "Model not found: {}",
            model_id
        )));
    }
    Ok(model_dir)
}

pub(super) async fn load_inference_settings_for_model(
    library: Arc<model_library::ModelLibrary>,
    model_id: String,
) -> Result<Vec<models::InferenceParamSchema>> {
    Ok(load_inference_settings_view(library, model_id)
        .await?
        .settings)
}

pub(super) async fn load_inference_settings_view(
    library: Arc<model_library::ModelLibrary>,
    model_id: String,
) -> Result<models::InferenceSettingsView> {
    let model_dir = require_model_dir(&library, &model_id).await?;
    let InferenceSnapshot {
        metadata,
        file_format,
        surface,
    } = load_inference_snapshot(library, model_dir, model_id, TemplateRead::Required).await?;

    if let Some(surface) = surface {
        // The surface's settings, then any stored for other apps, which
        // declare that no runtime receives them.
        let stored = metadata.inference_settings.as_deref();
        let mut settings = surface.read_stored(stored, metadata.inference_settings_revision);
        settings
            .extend(surface.stored_for_other_apps(stored, metadata.inference_settings_revision));
        return Ok(models::InferenceSettingsView {
            settings,
            applied_by_pumas: true,
        });
    }
    let settings = match metadata.inference_settings {
        Some(settings) => settings,
        None => models::resolve_inference_settings(&metadata, &file_format).unwrap_or_default(),
    };
    Ok(models::InferenceSettingsView {
        settings,
        applied_by_pumas: false,
    })
}

/// The saved settings Pumas applies to a model's requests: the values of
/// its surface, or none when Pumas owns no surface for it. A served model
/// that is not in the library (an external runtime's own model) has no
/// saved settings.
pub(super) async fn load_applied_inference_settings(
    library: Arc<model_library::ModelLibrary>,
    model_id: String,
) -> Result<Vec<models::InferenceParamSchema>> {
    let model_dir = library.library_root().join(&model_id);
    if model_id.is_empty() || !path_exists(&model_dir).await? {
        return Ok(Vec::new());
    }
    let snapshot =
        load_inference_snapshot(library, model_dir, model_id, TemplateRead::BestEffort).await?;
    Ok(snapshot
        .surface
        .map(|surface| {
            surface.read_stored(
                snapshot.metadata.inference_settings.as_deref(),
                snapshot.metadata.inference_settings_revision,
            )
        })
        .unwrap_or_default())
}

pub(super) async fn store_inference_settings_for_model(
    library: Arc<model_library::ModelLibrary>,
    model_id: String,
    settings: Vec<models::InferenceParamSchema>,
) -> Result<()> {
    let model_dir = require_model_dir(&library, &model_id).await?;
    let snapshot = load_inference_snapshot(
        library.clone(),
        model_dir.clone(),
        model_id,
        TemplateRead::Required,
    )
    .await?;
    // Settings Pumas applies are checked against the surface and stored at
    // the current revision; settings kept for other apps are stored as given.
    let Some(surface) = snapshot.surface else {
        let settings = (!settings.is_empty()).then(|| models::persisted_form(settings));
        let cleared = settings.is_none();
        library
            .update_metadata(&model_dir, move |metadata| {
                metadata.inference_settings = settings;
                if cleared {
                    metadata.inference_settings_revision = None;
                }
                metadata.updated_date = Some(chrono::Utc::now().to_rfc3339());
            })
            .await?;
        return library.index_model_dir(&model_dir).await;
    };
    let owned: Vec<String> = surface
        .settings()
        .into_iter()
        .map(|setting| setting.key)
        .collect();
    // Settings the surface does not list are stored for other apps, as on a
    // model Pumas does not apply settings to; they are never applied.
    let (applied, others): (Vec<_>, Vec<_>) = settings
        .into_iter()
        .partition(|setting| owned.contains(&setting.key));
    let mut seen = std::collections::BTreeSet::new();
    if let Some(duplicate) = others.iter().find(|setting| !seen.insert(&setting.key)) {
        return Err(PumasError::InvalidParams {
            message: format!(
                "Inference setting {} was refused: it appears more than once",
                duplicate.key
            ),
        });
    }
    // A setting for other apps submitted with no value is removed: a null
    // stores nothing, and this is how a save deletes one.
    let (others, removed): (Vec<_>, Vec<_>) = others
        .into_iter()
        .partition(|setting| !setting.default.is_null());
    let removed: Vec<String> = removed.into_iter().map(|setting| setting.key).collect();
    // A setting Pumas applies elsewhere but not to this model (a Thinking
    // Level without template controls) is refused when the save changes
    // it; a value already stored round-trips unchanged.
    let stored_before = snapshot
        .metadata
        .inference_settings
        .as_deref()
        .unwrap_or_default();
    if let Some((key, reason)) = others.iter().find_map(|setting| {
        let unchanged = stored_before
            .iter()
            .any(|stored| stored.key == setting.key && stored.default == setting.default);
        surface
            .withheld(&setting.key)
            .filter(|_| !unchanged)
            .map(|reason| (&setting.key, reason))
    }) {
        return Err(PumasError::InvalidParams {
            message: format!("Inference setting {key} was refused: {reason}"),
        });
    }
    // An empty list clears the surface's values; otherwise a save replaces
    // only the settings it submits.
    let clear = applied.is_empty() && others.is_empty() && removed.is_empty();
    let submitted: Vec<String> = applied.iter().map(|setting| setting.key.clone()).collect();
    let chosen: Vec<_> = if applied.is_empty() {
        Vec::new()
    } else {
        models::persisted_form(surface.validate(applied)?)
            .into_iter()
            .filter(|setting| submitted.contains(&setting.key))
            .collect()
    };
    let others = models::persisted_form(others);
    // The merge reads the record under the metadata update, so a concurrent
    // change is not lost. Stored entries this save does not submit are kept
    // as they are, and a stored value the surface cannot take is kept while
    // the save leaves that setting blank: a save never erases a value the
    // user was not shown. Moving a record to the current revision drops the
    // importer's placeholders, which were never choices.
    library
        .update_metadata(&model_dir, move |metadata| {
            let stored = metadata.inference_settings.take().unwrap_or_default();
            let revision = metadata.inference_settings_revision;
            let upgrading = !chosen.is_empty();
            let placeholder = |entry: &models::InferenceParamSchema| {
                surface.is_import_placeholder(revision, &entry.key, &entry.default)
            };
            let unshown = |key: &str| {
                stored.iter().find(|entry| {
                    entry.key == key
                        && !entry.default.is_null()
                        && !placeholder(entry)
                        && !surface.takes_value(key, &entry.default)
                })
            };
            let chosen = chosen
                .into_iter()
                .map(|setting| match unshown(&setting.key) {
                    Some(entry) if setting.default.is_null() => models::InferenceParamSchema {
                        default: entry.default.clone(),
                        ..setting
                    },
                    _ => setting,
                });
            let unsubmitted_owned = stored.iter().filter(|entry| {
                owned.contains(&entry.key)
                    && !submitted.contains(&entry.key)
                    && !clear
                    && (!upgrading || !placeholder(entry))
            });
            let kept_others: Vec<_> = stored
                .iter()
                .filter(|entry| {
                    !owned.contains(&entry.key)
                        && !removed.contains(&entry.key)
                        && !others.iter().any(|other| other.key == entry.key)
                        // An import placeholder under a name the surface
                        // does not use was never chosen; the view does not
                        // list it, so a save does not keep it.
                        && !placeholder(entry)
                })
                .cloned()
                .collect();
            let settings: Vec<_> = chosen
                .chain(unsubmitted_owned.cloned())
                .chain(others)
                .chain(kept_others)
                .collect();
            metadata.inference_settings = (!settings.is_empty()).then_some(settings);
            metadata.inference_settings_revision = if upgrading {
                Some(models::INFERENCE_SETTINGS_REVISION)
            } else if clear {
                None
            } else {
                revision
            };
            metadata.updated_date = Some(chrono::Utc::now().to_rfc3339());
        })
        .await?;
    library.index_model_dir(&model_dir).await
}

impl PumasApi {
    // ========================================
    // Model Library Methods
    // ========================================

    /// List models. CatalogQuery reads the acknowledged index only; Full reconciles.
    pub async fn list_models(&self) -> Result<Vec<ModelRecord>> {
        if let crate::ApiInner::Catalog(state) = &self.inner {
            let crate::CatalogQueryResponse::List(result) =
                state.query(crate::CatalogQueryRequest::List).await?
            else {
                unreachable!()
            };
            return Ok(result);
        }
        self.try_primary()?;
        let primary = self.primary();
        let _ = reconcile_on_demand(
            primary.as_ref(),
            ReconcileScope::AllModels,
            "api-list-models",
        )
        .await?;
        primary.model_library.list_models().await
    }

    /// List the models in the acknowledged index without starting a
    /// reconciliation.
    ///
    /// For read-only projections that follow the library update stream:
    /// reconciliation already announces its changes there, and a projection
    /// must not start an owner-wide reconciliation that races the owner's
    /// own reads.
    pub async fn list_indexed_models(&self) -> Result<Vec<ModelRecord>> {
        if let crate::ApiInner::Catalog(state) = &self.inner {
            let crate::CatalogQueryResponse::List(result) =
                state.query(crate::CatalogQueryRequest::List).await?
            else {
                unreachable!()
            };
            return Ok(result);
        }
        self.try_primary()?;
        self.primary().model_library.list_models().await
    }

    /// Search models. Full uses FTS; CatalogQuery uses literal case-insensitive
    /// substring matching of indexed ID, names, type and tags, without reconciliation.
    pub async fn search_models(
        &self,
        query: &str,
        limit: usize,
        offset: usize,
    ) -> Result<SearchResult> {
        if let crate::ApiInner::Catalog(state) = &self.inner {
            let crate::CatalogQueryResponse::Search(result) = state
                .query(crate::CatalogQueryRequest::Search {
                    query: query.into(),
                    limit,
                    offset,
                })
                .await?
            else {
                unreachable!()
            };
            return Ok(result);
        }
        self.try_primary()?;
        let primary = self.primary();

        if query.trim().is_empty() {
            let _ = reconcile_on_demand(
                primary.as_ref(),
                ReconcileScope::AllModels,
                "api-search-empty-query",
            )
            .await?;
            return primary
                .model_library
                .search_models(query, limit, offset)
                .await;
        }

        let mut result = primary
            .model_library
            .search_models(query, limit, offset)
            .await?;
        let mut model_ids = HashSet::new();
        for model in &result.models {
            model_ids.insert(model.id.clone());
        }

        let mut reconciled_any = false;
        for model_id in model_ids {
            if reconcile_on_demand(
                primary.as_ref(),
                ReconcileScope::Model(model_id),
                "api-search-model-hit",
            )
            .await?
            {
                reconciled_any = true;
            }
        }

        if reconciled_any {
            result = primary
                .model_library
                .search_models(query, limit, offset)
                .await?;
        }

        Ok(result)
    }

    /// Rebuild and reconcile the model index.
    ///
    /// This forces a full-scope reconciliation pass so SQLite remains the
    /// source-of-truth for both metadata-backed models and metadata-less
    /// partial downloads staged from persisted/HF download data.
    pub async fn rebuild_model_index(&self) -> Result<usize> {
        self.try_primary()?;
        let primary = self.primary();
        reconcile_required_model_index(primary.as_ref(), "api-rebuild-model-index").await?;
        load_model_count(primary.model_library.clone()).await
    }

    /// Get model-library status information for GUI polling.
    pub async fn get_library_status(&self) -> Result<models::LibraryStatusResponse> {
        self.try_primary()?;
        let primary = self.primary();
        let _ = reconcile_on_demand(
            primary.as_ref(),
            ReconcileScope::AllModels,
            "api-get-library-status",
        )
        .await?;

        let model_count = load_model_count(primary.model_library.clone()).await? as u32;
        let pending_lookups = primary.model_library.get_pending_lookups().await?.len() as u32;

        Ok(models::LibraryStatusResponse {
            success: true,
            error: None,
            indexing: false,
            deep_scan_in_progress: false,
            model_count,
            pending_lookups: Some(pending_lookups),
            deep_scan_progress: None,
        })
    }

    /// Validate model file type using content detection (magic bytes/header parsing).
    pub async fn validate_file_type(
        &self,
        file_path: &str,
    ) -> Result<models::FileTypeValidationResponse> {
        self.try_primary()?;
        let path = match validate_existing_local_file_path(file_path).await {
            Ok(path) => path,
            Err(err) => {
                return Ok(models::FileTypeValidationResponse {
                    success: false,
                    error: Some(err.to_string()),
                    valid: false,
                    detected_type: "error".to_string(),
                });
            }
        };
        tokio::task::spawn_blocking(move || {
            let response = match model_library::identify_model_type(&path) {
                Ok(info) => {
                    let detected_type = info.format.as_str().to_string();
                    let valid = info.format != model_library::FileFormat::Unknown;
                    models::FileTypeValidationResponse {
                        success: true,
                        error: None,
                        valid,
                        detected_type,
                    }
                }
                Err(err) => models::FileTypeValidationResponse {
                    success: false,
                    error: Some(err.to_string()),
                    valid: false,
                    detected_type: "error".to_string(),
                },
            };

            Ok(response)
        })
        .await
        .map_err(|e| PumasError::Other(format!("Failed to join validate_file_type task: {}", e)))?
    }

    /// Get a single model by ID.
    pub async fn get_model(&self, model_id: &str) -> Result<Option<ModelRecord>> {
        if let crate::ApiInner::Catalog(state) = &self.inner {
            let crate::CatalogQueryResponse::Get(result) = state
                .query(crate::CatalogQueryRequest::Get {
                    model_id: model_id.into(),
                })
                .await?
            else {
                unreachable!()
            };
            return Ok(result);
        }
        self.try_primary()?;
        let primary = self.primary();
        let _ = reconcile_on_demand(
            primary.as_ref(),
            ReconcileScope::Model(model_id.to_string()),
            "api-get-model",
        )
        .await?;
        primary.model_library.get_model(model_id).await
    }

    /// Observe a canonical ID and report a reclassification performed by this read.
    ///
    /// Requires the Full instance profile; indexed CatalogQuery reads retain `get_model`.
    /// Existing `get_model` semantics are unchanged. A replacement is an explicit
    /// selection refresh hint, not an alias. Missing means that no model is indexed at
    /// this path, or that the files of the one indexed there are missing;
    /// earlier moves are not reconstructed. Overlapping reconciliation returns a
    /// typed conflict rather than an ambiguous missing result.
    pub async fn lookup_model(&self, model_id: &str) -> Result<models::ModelLookupReport> {
        if model_id.len() > 4096 || !crate::intent::valid_relative_identity(model_id) {
            return Err(PumasError::InvalidParams {
                message: "model_id must be a canonical relative model path".into(),
            });
        }
        let primary = self.try_primary()?;
        let changes = super::reconciliation::reconcile_model_lookup(primary, model_id).await?;
        let resolution = if let Some((_, replacement_model_id)) = changes
            .into_iter()
            .find(|(from, to)| from == model_id && from != to)
        {
            models::ModelLookupResolution::Reclassified {
                replacement_model_id,
            }
        } else if primary
            .model_library
            .get_model(model_id)
            .await?
            .is_some_and(|model| !model.files_missing())
        {
            models::ModelLookupResolution::Found
        } else {
            models::ModelLookupResolution::Missing
        };
        Ok(models::ModelLookupReport {
            contract_version: models::MODEL_LOOKUP_CONTRACT_VERSION,
            requested_model_id: model_id.to_string(),
            resolution,
        })
    }

    /// Get inference settings schema for a model.
    ///
    /// For a model whose settings Pumas applies, the schema is its surface's
    /// with the stored values. Otherwise it returns the stored settings, or
    /// defaults computed from the model's type and file format without
    /// persisting them.
    pub async fn get_inference_settings(
        &self,
        model_id: &str,
    ) -> Result<Vec<models::InferenceParamSchema>> {
        self.try_primary()?;
        load_inference_settings_for_model(
            self.primary().model_library.clone(),
            model_id.to_string(),
        )
        .await
    }

    /// Get inference settings schemas for multiple models without calling the
    /// public single-model API per row.
    pub async fn get_inference_settings_batch(
        &self,
        model_ids: Vec<String>,
    ) -> Result<Vec<models::ModelInferenceSettingsBatchItem>> {
        self.try_primary()?;
        let library = self.primary().model_library.clone();
        let mut items = Vec::with_capacity(model_ids.len());
        for model_id in model_ids {
            match load_inference_settings_for_model(library.clone(), model_id.clone()).await {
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
        Ok(items)
    }

    /// A model's inference settings and whether Pumas applies them.
    ///
    /// Settings Pumas applies have a fixed schema the backend declares;
    /// settings it keeps for other apps may be extended by the user.
    pub async fn get_inference_settings_view(
        &self,
        model_id: &str,
    ) -> Result<models::InferenceSettingsView> {
        self.try_primary()?;
        load_inference_settings_view(self.primary().model_library.clone(), model_id.to_string())
            .await
    }

    /// The saved settings Pumas merges into a served model's requests.
    ///
    /// Empty when Pumas owns no settings surface for the model; settings
    /// stored for other apps are never applied.
    pub async fn get_applied_inference_settings(
        &self,
        model_id: &str,
    ) -> Result<Vec<models::InferenceParamSchema>> {
        self.try_primary()?;
        load_applied_inference_settings(self.primary().model_library.clone(), model_id.to_string())
            .await
    }

    /// Save inference settings for a model.
    ///
    /// For a model whose settings Pumas applies, a save replaces only the
    /// settings it submits; keys its runtimes do not take are stored for
    /// other apps. An empty `Vec` clears the applied settings and keeps
    /// those stored for other apps. For any other model it replaces all
    /// settings, and an empty `Vec` reverts to lazy defaults.
    pub async fn update_inference_settings(
        &self,
        model_id: &str,
        settings: Vec<models::InferenceParamSchema>,
    ) -> Result<()> {
        self.try_primary()?;
        store_inference_settings_for_model(
            self.primary().model_library.clone(),
            model_id.to_owned(),
            settings,
        )
        .await
    }

    /// Update user-authored markdown notes for a model.
    pub async fn update_model_notes(
        &self,
        model_id: &str,
        notes: Option<String>,
    ) -> Result<models::UpdateModelNotesResponse> {
        self.try_primary()?;
        let library = self.primary().model_library.clone();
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
            load_model_metadata_or_default(library.clone(), model_dir.clone()).await?;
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

    /// Resolve deterministic dependency requirements for a model in a specific runtime context.
    pub async fn resolve_model_dependency_requirements(
        &self,
        model_id: &str,
        platform_context: &str,
        backend_key: Option<&str>,
    ) -> Result<model_library::ModelDependencyRequirementsResolution> {
        self.try_primary()?;
        self.primary()
            .model_library
            .resolve_model_dependency_requirements(model_id, platform_context, backend_key)
            .await
    }

    /// Resolve a runtime execution descriptor for a model.
    pub async fn resolve_model_execution_descriptor(
        &self,
        model_id: &str,
    ) -> Result<models::ModelExecutionDescriptor> {
        self.try_primary()?;
        self.primary()
            .model_library
            .resolve_model_execution_descriptor(model_id)
            .await
    }

    /// Resolve a selected model artifact into an approved runtime load target.
    pub async fn resolve_model_artifact_load_target(
        &self,
        request: models::ResolveModelArtifactLoadTargetRequest,
    ) -> Result<models::ResolveModelArtifactLoadTargetResponse> {
        self.try_primary()?;
        self.try_primary()?
            .model_library
            .resolve_model_artifact_load_target(request)
            .await
    }

    /// Resolve cheap execution descriptors for multiple models.
    pub async fn resolve_model_execution_descriptors_batch(
        &self,
        model_ids: Vec<String>,
    ) -> Result<Vec<models::ModelExecutionDescriptorBatchItem>> {
        self.try_primary()?;
        self.primary()
            .model_library
            .resolve_model_execution_descriptors_batch(&model_ids)
            .await
    }

    /// Resolve package facts for a model on demand.
    pub async fn resolve_model_package_facts(
        &self,
        model_id: &str,
    ) -> Result<models::ResolvedModelPackageFacts> {
        self.try_primary()?;
        self.primary()
            .model_library
            .resolve_model_package_facts(model_id)
            .await
    }

    /// List model-library updates after an optional producer cursor.
    pub async fn list_model_library_updates_since(
        &self,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<models::ModelLibraryUpdateFeed> {
        self.try_primary()?;
        self.primary()
            .model_library
            .list_model_library_updates_since(cursor, limit)
            .await
    }

    /// Recover model-library updates after a snapshot cursor before live delivery.
    pub async fn subscribe_model_library_updates_since(
        &self,
        cursor: &str,
    ) -> Result<models::ModelLibraryUpdateSubscription> {
        self.try_primary()?;
        self.try_primary()?
            .model_library
            .subscribe_model_library_updates_since(cursor)
            .await
    }

    /// Subscribe to model-library updates from a snapshot cursor on the owning instance.
    pub async fn subscribe_model_library_update_stream_since(
        &self,
        cursor: &str,
    ) -> Result<model_library::ModelLibraryUpdateSubscriber> {
        self.try_primary()?;
        self.try_primary()?
            .model_library
            .subscribe_model_library_update_stream_since(cursor)
            .await
    }

    /// Resolve a compact package-facts summary for a single model.
    pub async fn resolve_model_package_facts_summary(
        &self,
        model_id: &str,
    ) -> Result<models::ModelPackageFactsSummaryResult> {
        self.try_primary()?;
        self.primary()
            .model_library
            .resolve_model_package_facts_summary(model_id)
            .await
    }

    /// Resolve package-facts summaries for multiple models.
    pub async fn resolve_model_package_facts_summaries(
        &self,
        model_ids: Vec<String>,
    ) -> Result<Vec<models::ModelPackageFactsSummaryBatchItem>> {
        self.try_primary()?;
        self.primary()
            .model_library
            .resolve_model_package_facts_summaries(&model_ids)
            .await
    }

    /// Return a bounded startup snapshot of cached package-facts summaries.
    pub async fn model_package_facts_summary_snapshot(
        &self,
        limit: usize,
        offset: usize,
    ) -> Result<models::ModelPackageFactsSummarySnapshot> {
        self.try_primary()?;
        self.primary()
            .model_library
            .model_package_facts_summary_snapshot(limit, offset)
            .await
    }

    /// Return a direct in-process model-library selector snapshot.
    ///
    /// This intentionally does not proxy through transparent IPC. External
    /// local-client transport will be exposed through an explicit client API.
    pub async fn model_library_selector_snapshot(
        &self,
        request: models::ModelLibrarySelectorSnapshotRequest,
    ) -> Result<models::ModelLibrarySelectorSnapshot> {
        self.try_primary()?;
        self.try_primary()?
            .model_library
            .model_library_selector_snapshot(request)
            .await
    }

    /// Resolve a canonical model id or legacy local path into a Pumas model ref.
    pub async fn resolve_pumas_model_ref(&self, input: &str) -> Result<models::PumasModelRef> {
        self.try_primary()?;
        self.primary()
            .model_library
            .resolve_pumas_model_ref(input)
            .await
    }

    /// Audit dependency pin compliance across active model bindings.
    pub async fn audit_dependency_pin_compliance(
        &self,
    ) -> Result<model_library::DependencyPinAuditReport> {
        self.try_primary()?;
        self.primary()
            .model_library
            .audit_dependency_pin_compliance()
            .await
    }

    /// List models that currently require metadata review.
    pub async fn list_models_needing_review(
        &self,
        filter: Option<model_library::ModelReviewFilter>,
    ) -> Result<Vec<model_library::ModelReviewItem>> {
        self.try_primary()?;
        self.primary()
            .model_library
            .list_models_needing_review(filter)
            .await
    }

    /// Submit a metadata review patch for a model.
    pub async fn submit_model_review(
        &self,
        model_id: &str,
        patch: Value,
        reviewer: &str,
        reason: Option<&str>,
    ) -> Result<model_library::SubmitModelReviewResult> {
        self.try_primary()?;
        self.primary()
            .model_library
            .submit_model_review(model_id, patch, reviewer, reason)
            .await
    }

    /// Reset a model's review edits to baseline metadata.
    pub async fn reset_model_review(
        &self,
        model_id: &str,
        reviewer: &str,
        reason: Option<&str>,
    ) -> Result<bool> {
        self.try_primary()?;
        self.primary()
            .model_library
            .reset_model_review(model_id, reviewer, reason)
            .await
    }

    /// Get effective metadata (`baseline + active overlay`) for a model.
    pub async fn get_effective_model_metadata(
        &self,
        model_id: &str,
    ) -> Result<Option<models::ModelMetadata>> {
        self.try_primary()?;
        let primary = self.primary();
        let _ = reconcile_on_demand(
            primary.as_ref(),
            ReconcileScope::Model(model_id.to_string()),
            "api-get-effective-metadata",
        )
        .await?;
        load_effective_model_metadata(primary.model_library.clone(), model_id.to_string()).await
    }

    /// Import a model from a local path. A spec that names its source
    /// repository is classified and recorded from that repository's
    /// declarations, as a download of it is.
    pub async fn import_model(
        &self,
        spec: &model_library::ModelImportSpec,
    ) -> Result<model_library::ModelImportResult> {
        self.try_primary()?;
        import_copy(self.primary(), spec).await
    }

    /// Import multiple models in batch.
    pub async fn import_models_batch(
        &self,
        specs: Vec<model_library::ModelImportSpec>,
    ) -> Vec<model_library::ModelImportResult> {
        import_copies(self.primary(), specs).await
    }

    /// Register an external diffusers directory without copying its contents.
    pub async fn import_external_diffusers_directory(
        &self,
        spec: &model_library::ExternalDiffusersImportSpec,
    ) -> Result<model_library::ModelImportResult> {
        self.try_primary()?;
        self.primary()
            .model_importer
            .import_external_diffusers_directory(spec)
            .await
    }

    /// Classify import paths without creating any library state.
    pub async fn classify_model_import_paths(
        &self,
        paths: &[String],
    ) -> Result<Vec<model_library::ImportPathClassification>> {
        self.try_primary()?;
        let paths = paths.to_vec();
        tokio::task::spawn_blocking(move || {
            Ok(paths
                .iter()
                .map(model_library::classify_import_path)
                .collect())
        })
        .await
        .map_err(|e| {
            PumasError::Other(format!(
                "Failed to join classify_model_import_paths task: {}",
                e
            ))
        })?
    }

    /// Import a model in-place (files already in library directory).
    ///
    /// Creates `metadata.json` and indexes without copying. Idempotent.
    pub async fn import_model_in_place(
        &self,
        spec: &model_library::InPlaceImportSpec,
    ) -> Result<model_library::ModelImportResult> {
        self.try_primary()?;
        import_in_place_with_source(self.primary(), spec).await
    }

    /// Scan for and adopt orphan model directories.
    ///
    /// Finds directories in the library with model files but no `metadata.json`,
    /// creates metadata from directory structure and file type detection, and
    /// indexes the models.
    pub async fn adopt_orphan_models(&self) -> Result<model_library::OrphanScanResult> {
        self.try_primary()?;
        Ok(self.primary().model_importer.adopt_orphans(false).await)
    }

    /// Record a person's choice of category for a model (`None` clears it and
    /// re-detects). The model keeps its folder and ID; later re-detection
    /// keeps a chosen category. Returns the category now recorded.
    pub async fn set_model_category(
        &self,
        model_id: &str,
        category: Option<model_library::ModelType>,
    ) -> Result<model_library::ModelType> {
        self.try_primary()?;
        self.primary()
            .model_library
            .set_model_category(model_id, category)
            .await
    }

    /// Reclassify a single model: re-detect its category and family. The
    /// category is metadata; only a family change moves the model.
    pub async fn reclassify_model(&self, model_id: &str) -> Result<Option<String>> {
        self.try_primary()?;
        self.primary()
            .model_library
            .reclassify_model(model_id)
            .await
    }

    /// Reclassify all models in the library (re-detect types and relocate directories).
    pub async fn reclassify_all_models(&self) -> Result<model_library::ReclassifyResult> {
        self.try_primary()?;
        self.primary().model_library.reclassify_all_models().await
    }

    /// Report where the library's placement and records disagree: misfiled
    /// models, empty directories, index rows without models and completed
    /// downloads that name no model. Changes nothing.
    pub async fn check_library_consistency(
        &self,
    ) -> Result<model_library::LibraryConsistencyReport> {
        self.repair_library_consistency(true).await
    }

    /// Repair what [`Self::check_library_consistency`] finds through the
    /// reclassification path. With `dry_run`, report the plan only.
    pub async fn repair_library_consistency(
        &self,
        dry_run: bool,
    ) -> Result<model_library::LibraryConsistencyReport> {
        self.try_primary()?;
        let primary = self.primary();
        // A check is a dry run: it lists the repairs a real run would attempt.
        let mut report = primary.model_library.repair_consistency(dry_run).await?;
        if let Some(client) = primary.hf_client.as_ref() {
            for download in client.list_downloads().await {
                if download.status == crate::models::DownloadStatus::Completed
                    && download.library_model_id.is_none()
                {
                    report
                        .downloads_without_model
                        .push(model_library::DownloadWithoutModel {
                            download_id: download.download_id,
                            repo_id: download.repo_id,
                            reason: "the completed download's record names no library model"
                                .to_string(),
                        });
                }
            }
        }
        Ok(report)
    }

    /// The library's volumes (primary and registered), which models have
    /// payload on a registered volume, and moves between them. A report also
    /// lets waiting recovery of interrupted moves run when a volume returns.
    pub async fn list_library_volumes(&self) -> Result<model_library::LibraryVolumesReport> {
        self.try_primary()?;
        self.primary().model_library.list_library_volumes().await
    }

    /// Look for library drives this library does not use, now and whenever a
    /// drive is connected, until the instance shuts down (ADR 0019 §7). Found
    /// drives are offered in [`Self::list_library_volumes`], never added.
    ///
    /// Off until this is called: it reads every local drive in `source`, and
    /// writes this library's marker at the top of its own drive.
    pub fn start_library_volume_search(&self, source: model_library::MountSource) -> Result<()> {
        self.try_primary()?;
        let search = self.primary().model_library.find_volumes(source);
        self.runtime_tasks.spawn(search);
        Ok(())
    }

    /// Look at every connected drive again. The search runs in the
    /// background; `found_search` in the report says how far it is.
    pub async fn find_library_volumes(&self) -> Result<model_library::LibraryVolumesReport> {
        self.try_primary()?;
        self.primary().model_library.find_library_volumes().await
    }

    /// What a found drive holds: its models, their files and sizes, and which
    /// library owns it. Nothing on the drive is changed.
    pub async fn open_found_library_volume(
        &self,
        found_id: &str,
    ) -> Result<model_library::OpenFoundVolumeOutcome> {
        self.try_primary()?;
        self.primary()
            .model_library
            .open_found_library_volume(found_id)
            .await
    }

    /// Dismiss the offer of a found drive, or with `dismissed: false` offer
    /// it again.
    pub async fn dismiss_found_library_volume(
        &self,
        found_id: &str,
        dismissed: bool,
    ) -> Result<model_library::DismissFoundVolumeOutcome> {
        self.try_primary()?;
        self.primary()
            .model_library
            .dismiss_found_library_volume(found_id, dismissed)
            .await
    }

    /// Register a directory on another filesystem as a library volume.
    ///
    /// `take_over` adopts a volume whose owning library cannot be checked
    /// (refusal `owner_unconfirmed`); never a volume its owner still uses.
    pub async fn register_library_volume(
        &self,
        path: &std::path::Path,
        label: Option<String>,
        take_over: bool,
    ) -> Result<model_library::RegisterVolumeOutcome> {
        self.try_primary()?;
        self.primary()
            .model_library
            .register_library_volume(path, label, take_over)
            .await
    }

    /// Whether the volume in `folder` can be opened by itself with
    /// [`crate::PumasApiBuilder::with_library_volume`], or why not. Nothing on
    /// the drive is changed.
    pub async fn check_library_volume(
        &self,
        folder: &std::path::Path,
    ) -> Result<model_library::CheckVolumeOutcome> {
        self.try_primary()?;
        self.primary()
            .model_library
            .check_library_volume(folder)
            .await
    }

    /// Remove a volume registration; refused while any model uses it.
    pub async fn unregister_library_volume(
        &self,
        volume_id: &str,
    ) -> Result<model_library::UnregisterVolumeOutcome> {
        self.try_primary()?;
        self.primary()
            .model_library
            .unregister_library_volume(volume_id)
            .await
    }

    /// Forget a volume whose drive is not coming back: its models leave the
    /// library, and nothing on the drive is touched. Without `confirmation`,
    /// or with one for another state than now, nothing changes and the answer
    /// says what would happen. Refused while the drive is connected.
    pub async fn forget_library_volume(
        &self,
        volume_id: &str,
        confirmation: Option<String>,
    ) -> Result<model_library::ForgetVolumeOutcome> {
        self.try_primary()?;
        self.primary()
            .model_library
            .forget_library_volume_with(volume_id, confirmation, |model_id, forgotten| async move {
                self.primary()
                    .delete_library_model_forgetting(&model_id, Some(forgotten))
                    .await
            })
            .await
    }

    /// Choose which records stay on a volume that holds others than the ones
    /// this library knows (`changes_refused` with `records_diverged`), as
    /// after an older copy of the drive was restored.
    pub async fn choose_library_volume_records(
        &self,
        volume_id: &str,
        keep: model_library::VolumeRecordsChoice,
    ) -> Result<model_library::VolumeRecordsOutcome> {
        self.try_primary()?;
        self.primary()
            .model_library
            .choose_library_volume_records(volume_id, keep)
            .await
    }

    /// Look whether an earlier change of `model_id` that did not finish is over
    /// by what is on the disks (`unfinished_changes` in the volumes report). If
    /// so, the model can be moved and deleted again. Otherwise nothing changes,
    /// and the reason says what was found.
    pub async fn check_unfinished_change(
        &self,
        model_id: &str,
    ) -> Result<model_library::UnfinishedChangeOutcome> {
        self.try_primary()?;
        self.primary()
            .model_library
            .check_unfinished_change(model_id)
            .await
    }

    /// Start moving a model's weights to a registered volume, or back with
    /// [`model_library::PRIMARY_VOLUME_ID`].
    pub async fn move_model_to_volume(
        &self,
        model_id: &str,
        volume_id: &str,
    ) -> Result<model_library::ModelMoveOutcome> {
        self.try_primary()?;
        self.primary()
            .model_library
            .move_model_to_volume(model_id, volume_id)
            .await
    }

    /// Cancel a running move of a model before its switch.
    pub async fn cancel_model_move(
        &self,
        model_id: &str,
    ) -> Result<model_library::ModelMoveOutcome> {
        self.try_primary()?;
        self.primary()
            .model_library
            .cancel_model_move(model_id)
            .await
    }

    /// Finish a copied import that is Ready on disk but whose final index
    /// commit was never acknowledged, after re-verifying its confirmed receipt
    /// and rehashing its payload. Refuses, with the reason, anything else.
    pub async fn finish_retained_import(
        &self,
        model_id: &str,
    ) -> Result<model_library::RetainedImportOutcome> {
        self.try_primary()?;
        self.primary()
            .model_library
            .finish_retained_import(model_id)
            .await
    }
}

/// The declarations of a copied import's source repository, fetched the way
/// a download of the repository fetches them. `None` without a repository, a
/// Hugging Face client, or an answer from the Hub; the record then stays
/// marked for the online lookup, as any import without a source is.
pub(super) async fn copy_import_source(
    primary: &super::state::PrimaryState,
    repo_id: Option<&str>,
) -> Option<model_library::SourceDeclarations> {
    let repo_id = repo_id?.trim();
    if repo_id.is_empty() {
        return None;
    }
    let Some(client) = primary.hf_client.as_ref() else {
        return Some(model_library::SourceDeclarations::unavailable(format!(
            "{repo_id} was not read: no Hugging Face client is configured"
        )));
    };
    let (model, evidence) = match client.get_model_snapshot(repo_id).await {
        Ok(snapshot) => snapshot,
        Err(error) => {
            tracing::warn!(
                "Could not read {repo_id} on Hugging Face for an import; it is classified \
                 from its files until the online lookup completes: {error}"
            );
            return Some(model_library::SourceDeclarations::unavailable(format!(
                "{repo_id} could not be read on Hugging Face: {error}"
            )));
        }
    };
    // As a download: the repository's task tag, else the kind of its listing.
    let pipeline_tag = super::hf::normalized_download_hint(evidence.pipeline_tag.as_deref())
        .or_else(|| super::hf::normalized_download_hint(Some(model.kind.as_str())))
        .map(str::to_string);
    Some(model_library::SourceDeclarations {
        pipeline_tag,
        evidence: Some(evidence),
        model_card_json: super::hf::serialize_model_card_json(model.model_card.as_ref()),
        license: model.license.clone(),
        release_date: model.release_date.clone(),
        download_url: Some(model.url.clone()),
        unavailable: None,
    })
}

/// An in-place import. A spec that names its repository but brings none of
/// its declarations takes them from the Hub, as a download does. Shared by
/// the API and IPC.
pub(super) async fn import_in_place_with_source(
    primary: &super::state::PrimaryState,
    spec: &model_library::InPlaceImportSpec,
) -> Result<model_library::ModelImportResult> {
    let mut spec = spec.clone();
    spec.model_dir =
        validate_existing_local_directory_path(spec.model_dir.to_string_lossy().as_ref()).await?;
    if spec.pipeline_tag.is_none() && spec.huggingface_evidence.is_none() {
        if let Some(source) = copy_import_source(primary, spec.repo_id.as_deref()).await {
            // Recorded in the import's own write, as a copy records it.
            spec.source_unavailable = spec.source_unavailable.or(source.unavailable);
            spec.pipeline_tag = source.pipeline_tag;
            spec.huggingface_evidence = source.evidence;
            spec.model_card_json = spec.model_card_json.or(source.model_card_json);
            spec.license_status = spec.license_status.or(source.license);
            spec.release_date = spec.release_date.or(source.release_date);
            spec.download_url = spec.download_url.or(source.download_url);
        }
    }
    // Importing a model that the library already lists changes nothing.
    let library = &primary.model_library;
    let existing = match library.get_model_id(&spec.model_dir) {
        Some(model_id) => library.get_model(&model_id).await?.is_some(),
        None => false,
    };
    let result = primary.model_importer.import_in_place(&spec).await?;
    if !existing {
        notify_imported(primary, &result);
    }
    Ok(result)
}

/// A model a person imported has its card's media saved, in the background.
fn notify_imported(
    primary: &super::state::PrimaryState,
    result: &model_library::ModelImportResult,
) {
    if let (true, Some(model_id)) = (result.success, result.model_id.as_deref()) {
        primary.model_library.notify_model_imported(model_id);
    }
}

/// One copied import with its source repository's declarations.
pub(super) async fn import_copy(
    primary: &super::state::PrimaryState,
    spec: &model_library::ModelImportSpec,
) -> Result<model_library::ModelImportResult> {
    let source = copy_import_source(primary, spec.repo_id.as_deref()).await;
    let result = primary
        .model_importer
        .import_with_source(spec, source)
        .await?;
    notify_imported(primary, &result);
    Ok(result)
}

/// Copied imports in order, each with its source repository's declarations.
pub(super) async fn import_copies(
    primary: &super::state::PrimaryState,
    specs: Vec<model_library::ModelImportSpec>,
) -> Vec<model_library::ModelImportResult> {
    let mut results = Vec::with_capacity(specs.len());
    // One lookup per repository: a batch of one repository's files waits on
    // the Hub once, not once per file.
    let mut sources: std::collections::HashMap<String, Option<model_library::SourceDeclarations>> =
        std::collections::HashMap::new();
    for spec in specs {
        let key = spec
            .repo_id
            .as_deref()
            .map(str::trim)
            .unwrap_or_default()
            .to_string();
        let source = match sources.get(&key) {
            Some(source) => source.clone(),
            None => {
                let source = copy_import_source(primary, spec.repo_id.as_deref()).await;
                sources.insert(key, source.clone());
                source
            }
        };
        let result = primary
            .model_importer
            .import_with_source(&spec, source)
            .await
            .unwrap_or_else(|error| model_library::ModelImportResult {
                path: spec.path.clone(),
                success: false,
                model_id: None,
                model_path: None,
                error: Some(error.to_string()),
                security_tier: None,
            });
        notify_imported(primary, &result);
        results.push(result);
    }
    results
}

#[cfg(test)]
mod tests {
    use super::{validate_existing_local_directory_path, validate_existing_local_file_path};
    use crate::api::reconciliation::{ReconcileIntent, StartOutcome};
    use crate::api::ReconcileScope;
    use crate::error::PumasError;
    use crate::models::ModelMetadata;
    use crate::PumasApi;
    use tempfile::TempDir;

    async fn lookup_fixture(api: &PumasApi, model_id: &str) -> Vec<u8> {
        let dir = api.primary().model_library.library_root().join(model_id);
        std::fs::create_dir_all(&dir).unwrap();
        let header = br#"{"weight":{"dtype":"F32","shape":[1],"data_offsets":[0,4]}}"#;
        let bytes = [
            (header.len() as u64).to_le_bytes().as_slice(),
            header.as_slice(),
            1.0_f32.to_le_bytes().as_slice(),
        ]
        .concat();
        std::fs::write(dir.join("weights.safetensors"), &bytes).unwrap();
        let metadata = ModelMetadata {
            schema_version: Some(1),
            model_id: Some(model_id.into()),
            model_type: Some(model_id.split('/').next().unwrap().into()),
            family: Some("fixture".into()),
            official_name: Some("lookup".into()),
            cleaned_name: Some("lookup".into()),
            subtype: Some("stale-subtype".into()),
            ..Default::default()
        };
        api.primary()
            .model_library
            .save_metadata(&dir, &metadata)
            .await
            .unwrap();
        bytes
    }

    #[tokio::test]
    async fn lookup_model_reports_actual_reclassification_and_preserves_legacy_lookup() {
        use crate::models::ModelLookupResolution;
        let root = TempDir::new().unwrap();
        let api = super::super::hf::tests::recovery_api_fixture(root.path(), None).await;
        // The category is metadata and never changes an ID: only the stale path
        // family (metadata records `fixture`) moves the model within its bucket.
        let old = "llm/old-family/lookup";
        let replacement = "llm/fixture/lookup";
        let bytes = lookup_fixture(&api, old).await;
        let report = api.lookup_model(old).await.unwrap();
        assert_eq!(report.contract_version, 1);
        assert_eq!(report.requested_model_id, old);
        assert_eq!(
            report.resolution,
            ModelLookupResolution::Reclassified {
                replacement_model_id: replacement.into()
            }
        );
        assert!(!api
            .primary()
            .model_library
            .library_root()
            .join(old)
            .exists());
        assert_eq!(
            std::fs::read(
                api.primary()
                    .model_library
                    .library_root()
                    .join(replacement)
                    .join("weights.safetensors")
            )
            .unwrap(),
            bytes
        );
        assert!(api.get_model(old).await.unwrap().is_none());
        assert!(api.get_model(replacement).await.unwrap().is_some());
        assert_eq!(
            api.lookup_model(old).await.unwrap().resolution,
            ModelLookupResolution::Missing,
            "no alias history is retained after the reporting read"
        );
    }

    #[tokio::test]
    async fn lookup_model_unchanged_reads_and_missing_are_explicit() {
        use crate::models::ModelLookupResolution;
        let root = TempDir::new().unwrap();
        let api = super::super::hf::tests::recovery_api_fixture(root.path(), None).await;
        let id = "unknown/fixture/lookup";
        let bytes = lookup_fixture(&api, id).await;
        for _ in 0..3 {
            assert_eq!(
                api.lookup_model(id).await.unwrap().resolution,
                ModelLookupResolution::Found
            );
            assert_eq!(api.get_model(id).await.unwrap().unwrap().id, id);
        }
        assert_eq!(
            std::fs::read(
                api.primary()
                    .model_library
                    .library_root()
                    .join(id)
                    .join("weights.safetensors")
            )
            .unwrap(),
            bytes
        );
        assert_eq!(
            api.lookup_model("unknown/fixture/missing")
                .await
                .unwrap()
                .resolution,
            ModelLookupResolution::Missing
        );
        std::fs::remove_dir_all(api.primary().model_library.library_root().join(id)).unwrap();
        assert_eq!(
            api.lookup_model(id).await.unwrap().resolution,
            ModelLookupResolution::Missing
        );
        assert!(api.get_model(id).await.unwrap().unwrap().files_missing());
        for invalid in ["", "../escape", "/absolute"] {
            assert!(matches!(
                api.lookup_model(invalid).await,
                Err(PumasError::InvalidParams { .. })
            ));
        }
    }

    #[tokio::test]
    async fn lookup_model_in_flight_returns_conflict_instead_of_missing() {
        let root = TempDir::new().unwrap();
        let api = super::super::hf::tests::recovery_api_fixture(root.path(), None).await;
        let scope = ReconcileScope::AllModels;
        let primary = api.primary();
        let run = match primary
            .reconciliation
            .try_start(&scope, ReconcileIntent::Forced)
            .await
        {
            StartOutcome::Started(run) => run,
            _ => panic!("fixture must admit reconciliation"),
        };
        assert!(matches!(
            api.lookup_model("unknown/fixture/missing").await,
            Err(PumasError::ModelIndexRefreshInProgress)
        ));
        run.finish_failure().await;
    }

    #[tokio::test]
    async fn lookup_model_busy_custody_is_a_conflict_without_poisoning_shutdown() {
        let root = TempDir::new().unwrap();
        let api = super::super::hf::tests::recovery_api_fixture(root.path(), None).await;
        lookup_fixture(&api, "llm/fixture/lookup").await;
        let custody = crate::model_library::DownloadDestinationRoot::open(
            api.primary().model_library.library_root(),
        )
        .unwrap();
        let grant = custody.try_acquire_execution_grant().unwrap();
        assert!(matches!(
            api.lookup_model("llm/fixture/lookup").await,
            Err(PumasError::DownloadRootBusy)
        ));
        drop(grant);
        api.primary().runtime_tasks.shutdown_owned().await.unwrap();
    }

    #[tokio::test]
    async fn validate_existing_local_file_path_canonicalizes_existing_file() {
        let temp_dir = TempDir::new().unwrap();
        let file_path = temp_dir.path().join("model.gguf");
        std::fs::write(&file_path, b"gguf").unwrap();

        let validated = validate_existing_local_file_path(file_path.to_string_lossy().as_ref())
            .await
            .unwrap();

        assert_eq!(validated, file_path.canonicalize().unwrap());
    }

    #[tokio::test]
    async fn validate_existing_local_directory_path_canonicalizes_existing_directory() {
        let temp_dir = TempDir::new().unwrap();

        let validated =
            validate_existing_local_directory_path(temp_dir.path().to_string_lossy().as_ref())
                .await
                .unwrap();

        assert_eq!(validated, temp_dir.path().canonicalize().unwrap());
    }

    #[tokio::test]
    async fn get_inference_settings_batch_reports_per_model_errors() {
        let temp_dir = TempDir::new().unwrap();
        let api = PumasApi::builder(temp_dir.path())
            .with_registry(
                crate::registry::LibraryRegistry::open_at(&temp_dir.path().join("registry.db"))
                    .unwrap(),
            )
            .with_connectivity_probe(false)
            .with_hf_client(false)
            .with_process_manager(false)
            .build()
            .await
            .unwrap();
        let model_id = "llm/batch/inference";
        let model_dir = api.shared_resources_dir().join("models").join(model_id);
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(
            model_dir.join("model.gguf"),
            crate::model_library::test_gguf_with_string_keys(&[], 0),
        )
        .unwrap();

        let metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some(model_id.to_string()),
            model_type: Some("llm".to_string()),
            family: Some("batch".to_string()),
            official_name: Some("inference".to_string()),
            cleaned_name: Some("inference".to_string()),
            ..Default::default()
        };
        api.primary()
            .model_library
            .save_metadata(&model_dir, &metadata)
            .await
            .unwrap();

        let items = api
            .get_inference_settings_batch(vec![
                model_id.to_string(),
                "llm/batch/missing".to_string(),
            ])
            .await
            .unwrap();

        assert_eq!(items.len(), 2);
        assert_eq!(items[0].model_id, model_id);
        assert!(!items[0].settings.is_empty());
        assert!(items[0].error.is_none());
        assert!(items[1].settings.is_empty());
        assert!(items[1].error.is_some());
    }

    #[tokio::test]
    async fn rebuild_model_index_reports_in_flight_reconciliation() {
        let temp_dir = TempDir::new().unwrap();
        let api = super::super::hf::tests::recovery_api_fixture(temp_dir.path(), None).await;
        let scope = ReconcileScope::AllModels;
        let primary = api.primary();
        let ready = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        let release = std::sync::Arc::new(tokio::sync::Notify::new());
        let run = match primary
            .reconciliation
            .try_start(&scope, ReconcileIntent::Opportunistic)
            .await
        {
            StartOutcome::Started(run) => run,
            _ => panic!("fresh coordinator must admit the held reconciliation"),
        };
        let holder = tokio::spawn({
            let ready = ready.clone();
            let release = release.clone();
            async move {
                ready.wait().await;
                release.notified().await;
                run.finish_failure().await;
            }
        });
        ready.wait().await;

        let error = api.rebuild_model_index().await.unwrap_err();
        assert!(matches!(error, PumasError::ModelIndexRefreshInProgress));

        release.notify_one();
        holder.await.unwrap();
    }
}
