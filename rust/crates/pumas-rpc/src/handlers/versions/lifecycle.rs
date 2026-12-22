//! Version lifecycle handlers.

use crate::contract::{RuntimeAppParams, RuntimeVersionParams};
use crate::handlers::{
    get_version_manager, parse_params, require_str_param, require_version_manager,
};
use crate::server::AppState;
use serde_json::Value;
use tracing::warn;

pub async fn get_installed_versions(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<crate::contract::InstalledVersionsOutcome> {
    let app_id_str = parse_params::<RuntimeAppParams>("get_installed_versions", params)?.app_id;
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
    let app_id_str = parse_params::<RuntimeAppParams>("get_active_version", params)?.app_id;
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
    let app_id_str = parse_params::<RuntimeAppParams>("get_default_version", params)?.app_id;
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
            Ok(rx) => {
                // Progress can be monitored via get_installation_progress.
                // Once the install succeeds, the runtime gets its default
                // profile so it can be picked right away.
                tokio::spawn(seed_profiles_after_install(
                    state.api.clone(),
                    state.version_managers.clone(),
                    rx,
                ));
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

type VersionManagers = std::sync::Arc<
    tokio::sync::RwLock<std::collections::HashMap<String, pumas_app_manager::VersionManager>>,
>;

async fn seed_profiles_after_install(
    api: std::sync::Arc<pumas_library::PumasApi>,
    managers: VersionManagers,
    progress: tokio::sync::mpsc::Receiver<pumas_app_manager::ProgressUpdate>,
) {
    if install_succeeded(progress).await {
        seed_installed_runtime_profiles(&api, &managers).await;
    }
}

/// Reads an install's progress to its end: true only when it reports a
/// successful completion. An error, a failed completion or a closed channel
/// is not a success.
async fn install_succeeded(
    mut progress: tokio::sync::mpsc::Receiver<pumas_app_manager::ProgressUpdate>,
) -> bool {
    while let Some(update) = progress.recv().await {
        if let pumas_app_manager::ProgressUpdate::Completed { success } = update {
            return success;
        }
    }
    false
}

/// Gives every runtime with an installed version its default profile, once
/// per runtime. Runs at startup for runtimes installed before this existed
/// and after each successful install.
pub(crate) async fn seed_default_runtime_profiles(state: &AppState) {
    seed_installed_runtime_profiles(&state.api, &state.version_managers).await;
}

async fn seed_installed_runtime_profiles(
    api: &pumas_library::PumasApi,
    managers: &VersionManagers,
) {
    let managers: Vec<(String, pumas_app_manager::VersionManager)> = managers
        .read()
        .await
        .iter()
        .map(|(app_id, manager)| (app_id.clone(), manager.clone()))
        .collect();
    let mut installed = Vec::new();
    for (app_id, manager) in managers {
        match manager.get_installed_versions().await {
            Ok(versions) if !versions.is_empty() => {}
            Ok(_) => continue,
            Err(error) => {
                warn!(%app_id, %error, "could not list installed runtime versions");
                continue;
            }
        }
        // The default preset uses only devices the installed build runs; an
        // unreadable record seeds nothing rather than guessing.
        match manager.installed_device_modes().await {
            Ok(device_modes) => installed.push(pumas_library::runtime_profiles::InstalledRuntime {
                app_id,
                device_modes,
            }),
            Err(error) => warn!(%app_id, %error, "could not read installed device modes"),
        }
    }
    if let Err(error) = api.seed_default_runtime_profiles(&installed).await {
        warn!(%error, "could not create default runtime profiles");
    }
}

pub async fn remove_version(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<crate::contract::RemoveVersionOutcome> {
    let RuntimeVersionParams {
        app_id: app_id_str,
        tag,
    } = parse_params("remove_version", params)?;
    let vm = require_version_manager(state, app_id_str).await?;
    let result = vm.remove_version(&tag).await?;
    Ok(crate::contract::RemoveVersionOutcome::new(result))
}

pub async fn cancel_installation(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<crate::contract::CancelInstallationOutcome> {
    let app_id_str = parse_params::<RuntimeAppParams>("cancel_installation", params)?.app_id;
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
    let app_id_str = parse_params::<RuntimeAppParams>("get_installation_progress", params)?.app_id;
    if let Some(vm) = get_version_manager(state, app_id_str).await {
        let progress = vm.get_installation_progress().await;
        crate::contract::InstallationProgressOutcome::new(progress)
    } else {
        crate::contract::InstallationProgressOutcome::new(None)
    }
}

/// The runtime installations in progress across every version-managed app,
/// each with its progress, so a client can show and reopen an install it did
/// not start or no longer watches.
pub async fn list_runtime_installs(
    state: &AppState,
) -> pumas_library::Result<crate::contract::RuntimeInstallsOutcome> {
    use crate::contract::{RuntimeInstall, RuntimeInstallFailure, RuntimeInstallsOutcome};
    let managers: Vec<(String, pumas_app_manager::VersionManager)> = state
        .version_managers
        .read()
        .await
        .iter()
        .map(|(app_id, manager)| (app_id.clone(), manager.clone()))
        .collect();
    let mut installs = Vec::new();
    let mut failures = Vec::new();
    for (app_id, manager) in managers {
        // One read per manager: an attempt that is ending is listed either
        // as running or as failed, never as neither.
        let status = manager.install_status().await;
        if let Some(failure) = status.last_failure {
            failures.push(RuntimeInstallFailure::new(
                app_id.clone(),
                failure.tag,
                failure.started_at,
                failure.error,
            ));
        }
        if let Some(tag) = status.installing_tag {
            installs.extend(RuntimeInstall::new(app_id, tag, status.progress));
        }
    }
    Ok(RuntimeInstallsOutcome::new(installs, failures))
}

/// Forget the failed attempt of `app_id` that started at `started_at`, so
/// `list_runtime_installs` no longer reports it. A failure that is not kept
/// (replaced by a later attempt, or already dismissed) is reported with a
/// reason rather than as an error.
pub async fn dismiss_runtime_install_failure(
    state: &AppState,
    app_id: &str,
    started_at: &str,
) -> pumas_library::Result<crate::contract::DismissRuntimeInstallFailureOutcome> {
    use crate::contract::DismissRuntimeInstallFailureOutcome;
    let manager = require_version_manager(state, app_id).await?;
    Ok(if manager.dismiss_install_failure(started_at).await {
        DismissRuntimeInstallFailureOutcome::dismissed()
    } else {
        DismissRuntimeInstallFailureOutcome::not_kept(manager.display_name(), started_at)
    })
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
pub async fn get_version_repair(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<crate::contract::VersionRepairOutcome> {
    use crate::contract::{VersionRepairOutcome, VersionRepairPackage, VersionRepairPlan};
    let params: RuntimeVersionParams = parse_params("get_version_repair", params)?;
    let vm = require_version_manager(state, &params.app_id).await?;
    let repair = vm.version_repair(&params.tag).await?.map(|repair| {
        VersionRepairPlan::new(
            repair.tag,
            repair.reason,
            repair.download_bytes,
            repair
                .packages
                .into_iter()
                .map(|package| {
                    VersionRepairPackage::new(
                        package.project,
                        package.version,
                        package.file,
                        package.size,
                    )
                })
                .collect(),
        )
    });
    Ok(VersionRepairOutcome::new(repair))
}

/// Start repairing an installed version in the background. Its progress is
/// the installation progress of the version; a repair that cannot start says
/// why.
pub async fn repair_version(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<crate::contract::RepairVersionOutcome> {
    use crate::contract::{PublicError, RepairVersionOutcome};
    let params: RuntimeVersionParams = parse_params("repair_version", params)?;
    let vm = require_version_manager(state, &params.app_id).await?;
    Ok(match vm.repair_version(&params.tag).await {
        Ok(_progress) => RepairVersionOutcome::started(&params.tag),
        Err(error) => {
            warn!("Failed to start the requested version repair");
            RepairVersionOutcome::failed(PublicError::from(&error).message.into())
        }
    })
}

#[cfg(test)]
mod install_seed_tests {
    use super::install_succeeded;
    use pumas_app_manager::ProgressUpdate;

    async fn outcome(updates: Vec<ProgressUpdate>) -> bool {
        let (sender, receiver) = tokio::sync::mpsc::channel(8);
        for update in updates {
            sender.send(update).await.unwrap();
        }
        drop(sender);
        install_succeeded(receiver).await
    }

    #[tokio::test]
    async fn only_a_successful_completion_seeds_profiles() {
        let error = || ProgressUpdate::Error {
            message: "failed".to_string(),
        };
        assert!(outcome(vec![error(), ProgressUpdate::Completed { success: true }]).await);
        assert!(!outcome(vec![error(), ProgressUpdate::Completed { success: false }]).await);
        assert!(!outcome(vec![error()]).await);
        assert!(!outcome(vec![]).await);
    }
}
