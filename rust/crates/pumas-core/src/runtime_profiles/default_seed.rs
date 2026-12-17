//! One default profile per installed runtime, built from the provider's own
//! declarations so the runtime can be picked right after it is installed.

use tracing::warn;

use super::launch_specs::derive_managed_profile_launch_specs;
use super::route_config::load_or_initialize_config;
use super::{bump_cursor, validate_profile_config, RuntimeProfileService};
use crate::metadata::atomic_write_json;
use crate::models::{
    RuntimeDeviceSettings, RuntimeManagementMode, RuntimeProfileConfig, RuntimeProfileId,
    RuntimeProfileUpdateFeed, RuntimeSchedulerSettings,
};
use crate::providers::ProviderBehavior;
use crate::{PumasError, Result};

/// The default profile a provider declares: its first provider mode and its
/// first (default) device mode, launched by Pumas, following the runtime's
/// active version. `None` when the provider has no Pumas-launched profile.
pub(crate) fn default_profile_for(behavior: &ProviderBehavior) -> Option<RuntimeProfileConfig> {
    if !behavior.supports_managed_profiles
        || !behavior.supports_management_mode(RuntimeManagementMode::Managed)
    {
        return None;
    }
    let provider_mode = *behavior.provider_modes.first()?;
    let device_mode = *behavior.device_modes.first()?;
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
    })
}

impl RuntimeProfileService {
    /// Gives each provider whose runtime is installed (named by its managed
    /// runtime app id) one default profile, once. A provider that already
    /// has a profile keeps it, and a provider seeded before never gets
    /// another, so a deleted default stays deleted. Returns the profiles
    /// created.
    pub async fn seed_default_profiles(
        &self,
        installed_app_ids: &[String],
    ) -> Result<Vec<RuntimeProfileId>> {
        let mut candidates = Vec::new();
        for behavior in self.provider_registry.providers() {
            if !installed_app_ids
                .iter()
                .any(|app_id| *app_id == behavior.managed_runtime_app_id)
            {
                continue;
            }
            let Some(profile) = default_profile_for(behavior) else {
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
