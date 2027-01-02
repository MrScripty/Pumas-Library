//! One default profile per installed runtime, built from the provider's own
//! declarations so the runtime can be picked right after it is installed.

use tracing::warn;

use super::launch_specs::derive_managed_profile_launch_specs;
use super::route_config::load_or_initialize_config;
use super::{bump_cursor, validate_profile_config, RuntimeProfileService};
use crate::local_ollama::first_supported_profile;
use crate::metadata::atomic_write_json;
use crate::models::{
    RuntimeDeviceMode, RuntimeDeviceSettings, RuntimeManagementMode, RuntimeProfileConfig,
    RuntimeProfileId, RuntimeProfileUpdateFeed, RuntimeSchedulerSettings,
};
use crate::providers::ProviderBehavior;
use crate::{PumasError, Result};

/// One installed runtime and the device modes its installed builds record
/// they run. `device_modes` is `None` when the runtime records nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledRuntime {
    /// The managed runtime app id, such as `torch`.
    pub app_id: String,
    pub device_modes: Option<Vec<RuntimeDeviceMode>>,
}

/// A runtime's declared device modes narrowed to what its installed builds
/// support, with the mode a new preset defaults to and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceModeSupport {
    /// Declared modes the installed builds support, in declared order. The
    /// declared list when the runtime records nothing.
    pub modes: Vec<RuntimeDeviceMode>,
    /// The first of `modes`; `None` when the installed builds support none
    /// of the declared modes, and then no default preset is made.
    pub default_mode: Option<RuntimeDeviceMode>,
    /// Why `default_mode` is what it is, for the GUI to show.
    pub reason: String,
}

impl DeviceModeSupport {
    /// Narrows `declared` to `installed`, the modes the installed builds
    /// record they run. `None` means nothing is recorded: the declared order
    /// stands and the reason says so. Nothing is guessed beyond the record.
    pub fn narrow(declared: &[RuntimeDeviceMode], installed: Option<&[RuntimeDeviceMode]>) -> Self {
        let Some(installed) = installed else {
            return Self {
                modes: declared.to_vec(),
                default_mode: declared.first().copied(),
                reason: "The installed runtime records no device support, so the default \
                         follows the runtime's declared device order."
                    .to_string(),
            };
        };
        let modes: Vec<_> = declared
            .iter()
            .copied()
            .filter(|mode| installed.contains(mode))
            .collect();
        let reason = if modes.is_empty() {
            format!(
                "The installed runtime build supports none of this runtime's device modes \
                 ({}), so no default preset was made; install a build that runs one of them.",
                mode_names(declared)
            )
        } else {
            format!(
                "The default is the first device mode the installed runtime build supports ({}).",
                mode_names(&modes)
            )
        };
        Self {
            default_mode: modes.first().copied(),
            modes,
            reason,
        }
    }
}

fn mode_names(modes: &[RuntimeDeviceMode]) -> String {
    modes
        .iter()
        .map(|mode| match mode {
            RuntimeDeviceMode::Auto => "auto",
            RuntimeDeviceMode::Cpu => "CPU",
            RuntimeDeviceMode::Gpu => "GPU",
            RuntimeDeviceMode::Hybrid => "hybrid",
            RuntimeDeviceMode::SpecificDevice => "specific device",
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The default profile a provider declares: its first provider mode and
/// `device_mode`, launched by Pumas, following the runtime's active version.
/// `None` when the provider has no Pumas-launched profile.
pub(crate) fn default_profile_for(
    behavior: &ProviderBehavior,
    device_mode: RuntimeDeviceMode,
) -> Option<RuntimeProfileConfig> {
    if !behavior.supports_managed_profiles
        || !behavior.supports_management_mode(RuntimeManagementMode::Managed)
    {
        return None;
    }
    let provider_mode = *behavior.provider_modes.first()?;
    let profile_id =
        RuntimeProfileId::parse(format!("{}-default", behavior.managed_runtime_path_segment))
            .ok()?;
    let name = if behavior.display_name.is_empty() {
        behavior.managed_runtime_app_id.clone()
    } else {
        behavior.display_name.clone()
    };
    Some(RuntimeProfileConfig {
        profile_id,
        provider: behavior.provider,
        provider_mode,
        management_mode: RuntimeManagementMode::Managed,
        name: format!("{name} Default"),
        enabled: true,
        endpoint_url: None,
        port: None,
        device: RuntimeDeviceSettings {
            mode: device_mode,
            ..RuntimeDeviceSettings::default()
        },
        scheduler: RuntimeSchedulerSettings::default(),
        runtime_version: None,
        options: Default::default(),
    })
}

impl RuntimeProfileService {
    /// Gives each provider whose runtime is installed one default profile,
    /// once, on the first device mode its installed builds support (see
    /// [`DeviceModeSupport::narrow`]). A runtime whose builds support none of
    /// its device modes gets none, and is not marked seeded, so a later
    /// install of a build that does still seeds it. A provider that already
    /// has a profile keeps it, and a provider seeded before never gets
    /// another, so a deleted default stays deleted. Returns the profiles
    /// created.
    pub async fn seed_default_profiles(
        &self,
        installed: &[InstalledRuntime],
    ) -> Result<Vec<RuntimeProfileId>> {
        let mut candidates = Vec::new();
        for behavior in self.provider_registry.providers() {
            let Some(runtime) = installed
                .iter()
                .find(|runtime| runtime.app_id == behavior.managed_runtime_app_id)
            else {
                continue;
            };
            let support =
                DeviceModeSupport::narrow(&behavior.device_modes, runtime.device_modes.as_deref());
            let Some(device_mode) = support.default_mode else {
                warn!(
                    app_id = runtime.app_id.as_str(),
                    reason = support.reason.as_str(),
                    "no default profile was created"
                );
                continue;
            };
            let Some(profile) = default_profile_for(behavior, device_mode) else {
                continue;
            };
            match validate_profile_config(
                &profile,
                &self.provider_registry,
                &self.provider_adapters,
            )
            .await
            {
                Ok(()) => candidates.push(profile),
                Err(error) => warn!(
                    profile_id = profile.profile_id.as_str(),
                    %error,
                    "the runtime's declared default profile is not valid; none was created"
                ),
            }
        }
        if candidates.is_empty() {
            return Ok(Vec::new());
        }

        let config_path = self.config_path.clone();
        let write_lock = self.write_lock.clone();
        let launcher_root = self.launcher_root.clone();
        let provider_registry = self.provider_registry.clone();
        let (created, cursor) = self
            .store_lifetime
            .spawn_blocking(move || {
                let _guard = write_lock.write().map_err(|_| {
                    PumasError::Other("Failed to acquire runtime profile config lock".to_string())
                })?;
                let mut config = load_or_initialize_config(&config_path)?;
                let mut changed = false;
                let mut created = Vec::new();
                for profile in candidates {
                    if config.seeded_default_providers.contains(&profile.provider) {
                        continue;
                    }
                    config.seeded_default_providers.push(profile.provider);
                    changed = true;
                    let has_profile = config
                        .profiles
                        .iter()
                        .any(|existing| existing.provider == profile.provider);
                    let id_taken = config
                        .profiles
                        .iter()
                        .any(|existing| existing.profile_id == profile.profile_id);
                    if has_profile || id_taken {
                        continue;
                    }
                    created.push(profile.profile_id.clone());
                    config.profiles.push(profile);
                }
                // The first runtime installed gives a new install its default.
                if config.default_profile_id.is_none() && !created.is_empty() {
                    config.default_profile_id = first_supported_profile(&config.profiles);
                }
                if !changed {
                    return Ok::<_, PumasError>((created, None));
                }
                derive_managed_profile_launch_specs(&launcher_root, &config, &provider_registry)?;
                bump_cursor(&mut config);
                atomic_write_json(&config_path, &config, true)?;
                Ok((created, Some(config.cursor.clone())))
            })
            .await
            .map_err(|err| {
                PumasError::Other(format!("Failed to join runtime profile seed task: {err}"))
            })??;
        if let Some(cursor) = cursor {
            self.publish_feed(RuntimeProfileUpdateFeed::snapshot_required(cursor));
        }
        Ok(created)
    }
}

#[cfg(test)]
#[path = "default_seed_tests.rs"]
mod tests;
