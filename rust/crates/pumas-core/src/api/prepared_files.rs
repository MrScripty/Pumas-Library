//! Prepared files: the copies a runtime derives from a library model and
//! keeps outside the library, listed per model and removed one set at a
//! time. A runtime declares that it keeps them (its manifest's
//! `prepared_files` adapter part, `ProviderBehavior::keeps_prepared_files`);
//! its adapter module reads and removes them. Strata is the first.

use crate::models::{
    ModelPreparedFilesResponse, PreparedFileSet, PreparedFilesPlan, PreparedFilesRefusal,
    PreparedFilesRefusalCode, RemovePreparedFilesResponse, RuntimeDeviceSettings,
    RuntimeProfileConfig, RuntimeProviderId, ServedModelLoadState, ServedModelStatus,
};
use crate::providers::{ProviderBehavior, ProviderServingAdapterKind};
use crate::{PumasApi, PumasError, Result};

use super::state::PrimaryState;

/// Where one runtime keeps its prepared files.
enum PreparedStore {
    Strata(crate::strata_distribution::StrataHome),
}

impl PreparedStore {
    /// The store of a runtime that declares prepared files. `None` for one
    /// whose adapter has no prepared-files code: the manifest projection
    /// refuses such a declaration, so this is only a registry built in code.
    fn of(primary: &PrimaryState, behavior: &ProviderBehavior) -> Option<Self> {
        match behavior.serving_adapter_kind {
            ProviderServingAdapterKind::StrataRuntime => Some(Self::Strata(
                super::state_runtime_profiles::strata_home(primary),
            )),
            _ => None,
        }
    }

    /// The device a serving instance runs on, as this runtime names the
    /// device of its prepared files.
    fn instance_device(&self, device: &RuntimeDeviceSettings) -> Option<String> {
        match self {
            Self::Strata(_) => crate::strata_distribution::launch_device(device),
        }
    }
}

/// Load states in which an instance may read its prepared files.
fn instance_active(state: ServedModelLoadState) -> bool {
    matches!(
        state,
        ServedModelLoadState::Requested
            | ServedModelLoadState::Loading
            | ServedModelLoadState::Loaded
            | ServedModelLoadState::Unloading
    )
}

fn state_name(state: ServedModelLoadState) -> &'static str {
    match state {
        ServedModelLoadState::Requested => "starting",
        ServedModelLoadState::Loading => "loading",
        ServedModelLoadState::Loaded => "running",
        ServedModelLoadState::Unloading => "stopping",
        ServedModelLoadState::Unloaded => "stopped",
        ServedModelLoadState::Failed => "failed",
    }
}

/// Why the set of `model_id` prepared by `provider` for `device` cannot be
/// removed now: an instance of the model on that runtime that is starting,
/// loading, running or stopping on that device. The device is read both
/// from the instance's own placement and from its profile, and either one
/// matching counts, so an instance is never missed.
fn instance_in_use_reason(
    store: &PreparedStore,
    served: &[ServedModelStatus],
    profiles: &[(RuntimeProfileConfig, bool)],
    provider: RuntimeProviderId,
    model_id: &str,
    device: Option<&str>,
) -> Option<String> {
    served_in_use_reason(store, served, profiles, provider, model_id, device)
        .or_else(|| process_in_use_reason(store, profiles, provider, device))
}

/// A running process of a profile of this runtime on this device, which may
/// serve the model from these files without a served-model record (a
/// profile launched with a model directly). Which model it runs is not
/// recorded, so any such process holds the device's sets.
fn process_in_use_reason(
    store: &PreparedStore,
    profiles: &[(RuntimeProfileConfig, bool)],
    provider: RuntimeProviderId,
    device: Option<&str>,
) -> Option<String> {
    profiles
        .iter()
        .find(|(profile, running)| {
            *running
                && profile.provider == provider
                && store.instance_device(&profile.device).as_deref() == device
        })
        .map(|(profile, _)| {
            format!(
                "profile {} is running on this device and may be serving from these files; stop it first",
                profile.profile_id.as_str()
            )
        })
}

fn served_in_use_reason(
    store: &PreparedStore,
    served: &[ServedModelStatus],
    profiles: &[(RuntimeProfileConfig, bool)],
    provider: RuntimeProviderId,
    model_id: &str,
    device: Option<&str>,
) -> Option<String> {
    served
        .iter()
        .filter(|instance| {
            instance.provider == provider
                && instance.model_id == model_id
                && instance_active(instance.load_state)
        })
        .find(|instance| {
            let placed = RuntimeDeviceSettings {
                mode: instance.device_mode,
                device_id: instance.device_id.clone(),
                ..RuntimeDeviceSettings::default()
            };
            let profile = profiles
                .iter()
                .map(|(profile, _)| profile)
                .find(|profile| profile.profile_id == instance.profile_id);
            store.instance_device(&placed).as_deref() == device
                || profile.is_none_or(|profile| {
                    store.instance_device(&profile.device).as_deref() == device
                })
        })
        .map(|instance| {
            format!(
                "the model is {} from these files (profile {}); stop it first",
                state_name(instance.load_state),
                instance.profile_id.as_str()
            )
        })
}

fn refused(
    model_id: &str,
    set_id: &str,
    code: PreparedFilesRefusalCode,
    message: String,
) -> RemovePreparedFilesResponse {
    RemovePreparedFilesResponse {
        model_id: model_id.to_owned(),
        set_id: set_id.to_owned(),
        removed: false,
        freed_bytes: 0,
        refusal: Some(PreparedFilesRefusal { code, message }),
    }
}

impl PumasApi {
    async fn serving_instances(
        &self,
    ) -> Result<(Vec<ServedModelStatus>, Vec<(RuntimeProfileConfig, bool)>)> {
        let primary = self.try_primary()?;
        let served = primary
            .serving_service
            .status()
            .await
            .snapshot
            .served_models;
        let profiles = primary
            .runtime_profile_service
            .snapshot()
            .await?
            .snapshot
            .profiles;
        // A profile launched with a model directly (not through a serve)
        // runs its server from the prepared files without a served-model
        // record or the folder's lock: its live process counts.
        let profiles = profiles
            .into_iter()
            .map(|profile| {
                let running = primary
                    .runtime_profile_service
                    .process_owner
                    .ensure_inactive(&profile.profile_id)
                    .is_err();
                (profile, running)
            })
            .collect();
        Ok((served, profiles))
    }

    /// Every set of prepared files the runtimes keep for one library model:
    /// its runtime, device, plan and size, and why it cannot be removed now,
    /// when it cannot.
    pub async fn get_model_prepared_files(
        &self,
        model_id: &str,
    ) -> Result<ModelPreparedFilesResponse> {
        let primary = self.try_primary()?.clone();
        let package = model_package(&primary, model_id).await?;
        let (served, profiles) = self.serving_instances().await?;
        let mut sets = Vec::new();
        for behavior in primary.serving_service.provider_registry().providers() {
            if !behavior.keeps_prepared_files {
                continue;
            }
            let Some(store) = PreparedStore::of(&primary, behavior) else {
                continue;
            };
            let PreparedStore::Strata(home) = &store;
            let (home, package) = (home.clone(), package.clone());
            let folders = tokio::task::spawn_blocking(move || {
                crate::strata_distribution::list_prepared_folders(&home, &package)
            })
            .await
            .map_err(|error| {
                PumasError::Other(format!("reading Strata's prepared files failed: {error}"))
            })?
            .map_err(|error| {
                PumasError::Other(format!(
                    "Strata's prepared files could not be read: {error}"
                ))
            })?;
            for folder in folders {
                let in_use_reason = instance_in_use_reason(
                    &store,
                    &served,
                    &profiles,
                    behavior.provider,
                    model_id,
                    folder.device.as_deref(),
                )
                .or_else(|| {
                    folder.preparing.then(|| {
                        format!(
                            "{} is preparing or loading these files now",
                            behavior.display_name
                        )
                    })
                });
                let plan = (folder.build.is_some() || folder.context_size.is_some()).then_some(
                    PreparedFilesPlan {
                        build: folder.build,
                        context_size: folder.context_size,
                    },
                );
                sets.push(PreparedFileSet {
                    set_id: folder.id,
                    provider: behavior.provider,
                    runtime_name: behavior.display_name.clone(),
                    device: folder.device,
                    size_bytes: folder.size_bytes,
                    finished: folder.finished,
                    plan,
                    in_use_reason,
                });
            }
        }
        let total_bytes = sets.iter().map(|set| set.size_bytes).sum();
        Ok(ModelPreparedFilesResponse {
            model_id: model_id.to_owned(),
            sets,
            total_bytes,
        })
    }

    /// Remove one set of a model's prepared files. Refused, with the reason,
    /// while the runtime is preparing or loading it, or while an instance
    /// that serves the model from it is starting, loading, running or
    /// stopping. The next load prepares the files again.
    pub async fn remove_model_prepared_files(
        &self,
        model_id: &str,
        provider: RuntimeProviderId,
        set_id: &str,
    ) -> Result<RemovePreparedFilesResponse> {
        let primary = self.try_primary()?.clone();
        let package = model_package(&primary, model_id).await?;
        let registry = primary.serving_service.provider_registry();
        let not_found =
            |reason: String| refused(model_id, set_id, PreparedFilesRefusalCode::NotFound, reason);
        let Some(behavior) = registry
            .get(provider)
            .filter(|behavior| behavior.keeps_prepared_files)
        else {
            return Ok(not_found(format!(
                "runtime {provider:?} keeps no prepared files"
            )));
        };
        let Some(store) = PreparedStore::of(&primary, behavior) else {
            return Ok(not_found(format!(
                "{} has no prepared-files code in this Pumas",
                behavior.display_name
            )));
        };
        let PreparedStore::Strata(home) = &store;
        let hold = {
            let (home, package, id) = (home.clone(), package.clone(), set_id.to_owned());
            tokio::task::spawn_blocking(move || {
                crate::strata_distribution::hold_prepared_folder(&home, &package, &id)
            })
            .await
            .map_err(|error| {
                PumasError::Other(format!("reading Strata's prepared files failed: {error}"))
            })?
        };
        let hold = match hold {
            Ok(hold) => hold,
            Err(crate::strata_distribution::PreparedFolderRefusal::NotFound(reason)) => {
                return Ok(not_found(reason));
            }
            Err(crate::strata_distribution::PreparedFolderRefusal::Preparing(reason)) => {
                return Ok(refused(
                    model_id,
                    set_id,
                    PreparedFilesRefusalCode::Preparing,
                    reason,
                ));
            }
        };
        // Read under the hold: a serve that starts from now on cannot
        // prepare or launch from the files, and one that already launched
        // has published its instance.
        let (served, profiles) = self.serving_instances().await?;
        if let Some(reason) = instance_in_use_reason(
            &store,
            &served,
            &profiles,
            provider,
            model_id,
            hold.folder().device.as_deref(),
        ) {
            return Ok(refused(
                model_id,
                set_id,
                PreparedFilesRefusalCode::InUse,
                reason,
            ));
        }
        let folder = hold.folder().path.clone();
        let freed_bytes = tokio::task::spawn_blocking(move || hold.remove())
            .await
            .map_err(|error| {
                PumasError::Other(format!("removing Strata's prepared files failed: {error}"))
            })?
            .map_err(|error| PumasError::io_with_path(error, &folder))?;
        tracing::info!(
            model_id,
            set_id,
            freed_bytes,
            "Removed a model's prepared files"
        );
        Ok(RemovePreparedFilesResponse {
            model_id: model_id.to_owned(),
            set_id: set_id.to_owned(),
            removed: true,
            freed_bytes,
            refusal: None,
        })
    }
}

/// The package directory of a library model; a model that is not in the
/// library is refused.
async fn model_package(primary: &PrimaryState, model_id: &str) -> Result<std::path::PathBuf> {
    let library = &primary.model_library;
    if library.get_model(model_id).await?.is_none() {
        return Err(PumasError::ModelNotFound {
            model_id: model_id.to_owned(),
        });
    }
    Ok(library.library_root().join(model_id))
}

#[cfg(test)]
#[path = "prepared_files_tests.rs"]
mod tests;
