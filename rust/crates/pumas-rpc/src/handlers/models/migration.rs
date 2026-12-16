//! Model migration report handlers.

use crate::contract::{
    DeleteModelMigrationReportParams, MigrationDryRunOutcome, MigrationExecutionOutcome,
    MigrationReportDeletedOutcome, MigrationReportsOutcome, MigrationReportsPrunedOutcome,
    PruneModelMigrationReportsParams,
};
use crate::handlers::{parse_params, validate_existing_local_file_path};
use crate::server::AppState;
use serde_json::Value;

pub async fn generate_model_migration_dry_run_report(
    state: &AppState,
    _params: &Value,
) -> pumas_library::Result<Value> {
    let report = state.api.generate_model_migration_dry_run_report().await?;
    Ok(serde_json::to_value(MigrationDryRunOutcome::new(report))?)
}

pub async fn execute_model_migration(
    state: &AppState,
    _params: &Value,
) -> pumas_library::Result<Value> {
    let report = state.api.execute_model_migration().await?;
    Ok(serde_json::to_value(MigrationExecutionOutcome::new(
        report,
    ))?)
}

pub async fn list_model_migration_reports(
    state: &AppState,
    _params: &Value,
) -> pumas_library::Result<Value> {
    let reports = state.api.list_model_migration_reports().await?;
    Ok(serde_json::to_value(MigrationReportsOutcome::new(reports))?)
}

pub async fn delete_model_migration_report(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: DeleteModelMigrationReportParams =
        parse_params("delete_model_migration_report", params)?;
    let report_path = validate_existing_local_file_path(params.report_path, "report_path").await?;
    let removed = state
        .api
        .delete_model_migration_report(&report_path.to_string_lossy())
        .await?;
    Ok(serde_json::to_value(MigrationReportDeletedOutcome::new(
        removed,
    ))?)
}

pub async fn prune_model_migration_reports(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let params: PruneModelMigrationReportsParams =
        parse_params("prune_model_migration_reports", params)?;
    let Ok(keep_latest) = usize::try_from(params.keep_latest) else {
        return Err(pumas_library::PumasError::InvalidParams {
            message: "keep_latest must be >= 0".to_string(),
        });
    };
    let removed = state.api.prune_model_migration_reports(keep_latest).await?;
    Ok(serde_json::to_value(MigrationReportsPrunedOutcome::new(
        removed,
        keep_latest,
    ))?)
}

#[cfg(test)]
mod tests {
    use crate::handlers::validate_existing_local_file_path;
    use tempfile::TempDir;

    #[tokio::test]
    async fn test_delete_model_migration_report_validates_report_path() {
        let temp_dir = TempDir::new().unwrap();
        let report_path = temp_dir.path().join("migration-report.md");
        tokio::fs::write(&report_path, b"# report").await.unwrap();

        let validated = validate_existing_local_file_path(
            report_path.to_string_lossy().to_string(),
            "report_path",
        )
        .await
        .unwrap();

        assert_eq!(
            validated,
            tokio::fs::canonicalize(report_path).await.unwrap()
        );
    }

    #[tokio::test]
    async fn test_delete_model_migration_report_rejects_directory_path() {
        let temp_dir = TempDir::new().unwrap();
        let directory = temp_dir.path().join("reports");
        tokio::fs::create_dir_all(&directory).await.unwrap();

        let error = validate_existing_local_file_path(
            directory.to_string_lossy().to_string(),
            "report_path",
        )
        .await
        .unwrap_err();

        assert!(matches!(
            error,
            pumas_library::PumasError::InvalidParams { .. }
        ));
    }
}
