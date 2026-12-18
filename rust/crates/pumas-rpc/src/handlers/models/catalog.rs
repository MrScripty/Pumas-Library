//! Model catalog and mapping handlers.

use crate::contract::{
    BackfillLibraryCompanionFilesParams, BackfillModelCompanionFilesParams,
    ModelIndexRefreshOutcome, ModelLookupOutcome, ModelsOutcome, RefetchModelMetadataOutcome,
    RemoveModelPreparedFilesParams, SharedStorageScanOutcome,
};
use crate::handlers::{parse_params, require_str_param};
use crate::server::AppState;
use serde_json::Value;

pub async fn get_models(state: &AppState) -> pumas_library::Result<ModelsOutcome> {
    let library_root = state
        .api
        .launcher_root()
        .join("shared-resources")
        .join("models");
    state
        .catalog_projection
        .models(state.api.list_models().await?, library_root)
        .await
}

pub async fn refresh_model_index(
    state: &AppState,
) -> pumas_library::Result<ModelIndexRefreshOutcome> {
    let count = state.api.rebuild_model_index().await?;
    count.try_into()
}

pub async fn scan_shared_storage(
    state: &AppState,
    _params: &Value,
) -> pumas_library::Result<Value> {
    // Rebuild the model index from metadata files on disk
    let count = state.api.rebuild_model_index().await?;
    Ok(serde_json::to_value(SharedStorageScanOutcome::indexed(
        count,
    ))?)
}

pub async fn refetch_model_metadata_from_hf(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let model_id = require_str_param(params, "model_id", "modelId")?;

    let updated = state.api.refetch_metadata_from_hf(&model_id).await?;
    Ok(serde_json::to_value(RefetchModelMetadataOutcome::new(
        model_id, updated,
    ))?)
}

/// The model card, license documents and code stored with a library model.
pub async fn get_model_documents(state: &AppState, params: &Value) -> pumas_library::Result<Value> {
    let model_id = require_str_param(params, "model_id", "modelId")?;
    Ok(serde_json::to_value(
        state.api.get_model_documents(&model_id).await?,
    )?)
}

/// The prepared files runtimes keep for a library model.
pub async fn get_model_prepared_files(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let model_id = require_str_param(params, "model_id", "modelId")?;
    Ok(serde_json::to_value(
        state.api.get_model_prepared_files(&model_id).await?,
    )?)
}

/// Remove one set of a model's prepared files: the reply says whether it was
/// removed, or why not.
pub async fn remove_model_prepared_files(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: RemoveModelPreparedFilesParams =
        parse_params("remove_model_prepared_files", params)?;
    Ok(serde_json::to_value(
        state
            .api
            .remove_model_prepared_files(&params.model_id, params.provider, &params.set_id)
            .await?,
    )?)
}

/// Fetch the companion files one library model is missing. `dry_run`
/// defaults to true: fetching and writing must be asked for.
pub async fn backfill_model_companion_files(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: BackfillModelCompanionFilesParams = parse_params(
        "backfill_model_companion_files",
        &crate::handlers::ignoring_malformed_optionals(
            "backfill_model_companion_files",
            params,
            &[
                ("dry_run", crate::handlers::OptionalParam::Bool),
                ("dryRun", crate::handlers::OptionalParam::Bool),
            ],
        ),
    )?;
    Ok(serde_json::to_value(
        state
            .api
            .backfill_model_companion_files(&params.model_id, params.dry_run.unwrap_or(true))
            .await?,
    )?)
}

/// Fetch the companion files every library model is missing; `dry_run`
/// defaults to true.
pub async fn backfill_library_companion_files(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: BackfillLibraryCompanionFilesParams = parse_params(
        "backfill_library_companion_files",
        &crate::handlers::ignoring_malformed_optionals(
            "backfill_library_companion_files",
            params,
            &[
                ("dry_run", crate::handlers::OptionalParam::Bool),
                ("dryRun", crate::handlers::OptionalParam::Bool),
            ],
        ),
    )?;
    Ok(serde_json::to_value(
        state
            .api
            .backfill_library_companion_files(params.dry_run.unwrap_or(true))
            .await?,
    )?)
}

/// The caller refreshes selection explicitly after observing a replacement ID.
pub async fn lookup_model(
    state: &AppState,
    model_id: &str,
) -> pumas_library::Result<ModelLookupOutcome> {
    state.api.lookup_model(model_id).await.map(Into::into)
}
