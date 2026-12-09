//! Version lifecycle handlers.

use crate::handlers::{get_version_manager, require_str_param, require_version_manager};
use crate::server::AppState;
use serde_json::Value;
use tracing::warn;

pub async fn get_installed_versions(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<crate::contract::InstalledVersionsOutcome> {
    let app_id_str = require_str_param(params, "app_id", "appId")?;
    if let Some(vm) = get_version_manager(state, &app_id_str).await {
        let versions = vm.get_installed_versions().await?;
        Ok(crate::contract::InstalledVersionsOutcome::new(versions))
    } else {
        Ok(crate::contract::InstalledVersionsOutcome::new(vec![]))
    }
}

pub async fn get_active_version(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<crate::contract::SelectedVersionOutcome> {
    let app_id_str = require_str_param(params, "app_id", "appId")?;
    if let Some(vm) = get_version_manager(state, app_id_str).await {
        let version = vm.get_active_version().await?;
        Ok(crate::contract::SelectedVersionOutcome::new(version))
    } else {
        Ok(crate::contract::SelectedVersionOutcome::new(None))
    }
}

pub async fn get_default_version(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<crate::contract::SelectedVersionOutcome> {
    let app_id_str = require_str_param(params, "app_id", "appId")?;
    if let Some(vm) = get_version_manager(state, app_id_str).await {
        let version = vm.get_default_version().await?;
        Ok(crate::contract::SelectedVersionOutcome::new(version))
    } else {
        Ok(crate::contract::SelectedVersionOutcome::new(None))
    }
}

pub async fn set_default_version(
    state: &AppState,
    app_id: &str,
    tag: Option<&str>,
) -> pumas_library::Result<crate::contract::SetDefaultVersionOutcome> {
    let vm = require_version_manager(state, app_id).await?;
    let result = vm.set_default_version(tag).await?;
    Ok(crate::contract::SetDefaultVersionOutcome::new(result))
}

pub async fn switch_version(
    state: &AppState,
    app_id: &str,
    tag: &str,
) -> pumas_library::Result<crate::contract::SwitchVersionOutcome> {
    let vm = require_version_manager(state, app_id).await?;
    let result = vm.set_active_version(tag).await?;
    Ok(crate::contract::SwitchVersionOutcome::new(result))
}

pub async fn install_version(
    state: &AppState,
    app_id_str: &str,
    tag: &str,
    preview_id: Option<&str>,
) -> pumas_library::Result<crate::contract::InstallVersionOutcome> {
    use crate::contract::InstallVersionOutcome;

    if let Some(vm) = get_version_manager(state, &app_id_str).await {
        // Start the installation (returns a progress receiver)
        match vm.install_version_with_preview(tag, preview_id).await {
            Ok(_rx) => {
                // Installation started successfully
                // Progress can be monitored via get_installation_progress
                Ok(InstallVersionOutcome::started(tag))
            }
            Err(e) => {
                warn!("Failed to start requested version installation");
                Ok(InstallVersionOutcome::failed(&e))
            }
        }
    } else {
        Ok(InstallVersionOutcome::missing_manager(app_id_str))
    }
}

pub async fn remove_version(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<crate::contract::RemoveVersionOutcome> {
    let tag = require_str_param(params, "tag", "tag")?;
    let app_id_str = require_str_param(params, "app_id", "appId")?;
    let vm = require_version_manager(state, app_id_str).await?;
    let result = vm.remove_version(&tag).await?;
    Ok(crate::contract::RemoveVersionOutcome::new(result))
}

pub async fn cancel_installation(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<crate::contract::CancelInstallationOutcome> {
    let app_id_str = require_str_param(params, "app_id", "appId")?;
    if let Some(vm) = get_version_manager(state, app_id_str).await {
        let result = vm.cancel_installation().await?;
        Ok(crate::contract::CancelInstallationOutcome::new(result))
    } else {
        Ok(crate::contract::CancelInstallationOutcome::new(false))
    }
}

pub async fn get_installation_progress(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<crate::contract::InstallationProgressOutcome> {
    let app_id_str = require_str_param(params, "app_id", "appId")?;
    if let Some(vm) = get_version_manager(state, app_id_str).await {
        let progress = vm.get_installation_progress().await;
        crate::contract::InstallationProgressOutcome::new(progress)
    } else {
        crate::contract::InstallationProgressOutcome::new(None)
    }
}

pub async fn validate_installations(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<crate::contract::ValidateInstallationsOutcome> {
    let app_id_str = require_str_param(params, "app_id", "appId")?;
    if let Some(vm) = get_version_manager(state, app_id_str).await {
        let result = vm.validate_installations().await?;
        crate::contract::ValidateInstallationsOutcome::new(
            result.removed_tags,
            result.orphaned_dirs,
            result.valid_count,
        )
    } else {
        crate::contract::ValidateInstallationsOutcome::new(vec![], vec![], 0)
    }
}

/// What repairing an installed version would download: `{success, repair}`,
/// where `repair` is `null` when the version needs none, or its reason,
/// download size in bytes and the packages it downloads.
pub async fn get_version_repair(state: &AppState, params: &Value) -> pumas_library::Result<Value> {
    let app_id = require_str_param(params, "app_id", "appId")?;
    let tag = require_str_param(params, "tag", "tag")?;
    let vm = require_version_manager(state, &app_id).await?;
    let repair = vm.version_repair(&tag).await?;
    Ok(serde_json::json!({ "success": true, "repair": repair }))
}

/// Start repairing an installed version in the background. Its progress is
/// the installation progress of the version.
pub async fn repair_version(state: &AppState, params: &Value) -> pumas_library::Result<Value> {
    let app_id = require_str_param(params, "app_id", "appId")?;
    let tag = require_str_param(params, "tag", "tag")?;
    let vm = require_version_manager(state, &app_id).await?;
    vm.repair_version(&tag).await?;
    Ok(serde_json::json!({
        "success": true,
        "message": format!("Repair of {tag} started"),
    }))
}
