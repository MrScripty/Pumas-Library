//! The plugin registry: the manifests a build embeds, decoded and checked
//! (ADR 0014 section 1, "Where the registry lives").
//!
//! `pumas-core` takes manifests as input and embeds none; `pumas-rpc`, the
//! composition root, embeds them and builds the registry once. A manifest
//! that fails a rule disables only that plugin, with its reason, and never
//! yields a partial plugin or fails startup. The registry test in `pumas-rpc`
//! decodes every embedded manifest strictly, so such a defect is caught
//! before it ships.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use super::ids::PluginId;
use super::manifest::PluginManifest;
use super::schema::PluginConfig;

/// One manifest as a build embeds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ManifestSource<'a> {
    /// The manifest's file name, used in reasons (such as `ollama.json`).
    pub name: &'a str,
    pub json: &'a str,
}

/// A manifest the registry refused, with why.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct UnavailablePlugin {
    pub source: String,
    pub plugin_id: Option<String>,
    pub reason: String,
}

/// The accepted plugins, in embedding order.
#[derive(Debug, Clone, Default)]
pub struct PluginRegistry {
    plugins: Vec<Arc<PluginManifest>>,
    unavailable: Vec<UnavailablePlugin>,
}

impl PluginRegistry {
    /// A registry with no plugins (the library-only build).
    pub fn empty() -> Self {
        Self::default()
    }

    /// Decodes `sources` in order. Registry order is embedding order. A
    /// manifest that is invalid, or that repeats another plugin's id,
    /// provider id, mode id or alias, is left out with its reason.
    pub fn from_sources<'a>(sources: impl IntoIterator<Item = ManifestSource<'a>>) -> Self {
        let mut registry = Self::default();
        let mut names: BTreeMap<String, String> = BTreeMap::new();
        let mut providers: BTreeSet<PluginId> = BTreeSet::new();
        let mut modes: BTreeMap<String, String> = BTreeMap::new();
        for source in sources {
            let manifest = match PluginManifest::decode(source.name, source.json) {
                Ok(manifest) => manifest,
                Err(error) => {
                    tracing::warn!(reason = %error, "Plugin disabled");
                    registry.unavailable.push(UnavailablePlugin {
                        source: source.name.to_string(),
                        plugin_id: error.plugin_id.clone(),
                        reason: error.reason(),
                    });
                    continue;
                }
            };
            let mut conflicts = Vec::new();
            let mut claimed_names = vec![manifest.id().to_string()];
            claimed_names.extend(manifest.app_id_aliases());
            for name in &claimed_names {
                if let Some(owner) = names.get(name) {
                    conflicts.push(format!("the app id or alias {name:?} is already {owner}'s"));
                }
            }
            if providers.contains(&manifest.provider_id()) {
                conflicts.push(format!(
                    "the provider id {:?} is already registered",
                    manifest.provider_id().as_str()
                ));
            }
            for mode in manifest.mode_ids() {
                if let Some(owner) = modes.get(mode.as_str()) {
                    conflicts.push(format!("the mode {:?} is already {owner}'s", mode.as_str()));
                }
            }
            if !conflicts.is_empty() {
                let reason = format!(
                    "plugin manifest {} ({}) is invalid: {}",
                    source.name,
                    manifest.id(),
                    conflicts.join("; ")
                );
                tracing::warn!(%reason, "Plugin disabled");
                registry.unavailable.push(UnavailablePlugin {
                    source: source.name.to_string(),
                    plugin_id: Some(manifest.id().to_string()),
                    reason,
                });
                continue;
            }
            for name in claimed_names {
                names.insert(name, manifest.id().to_string());
            }
            providers.insert(manifest.provider_id());
            for mode in manifest.mode_ids() {
                modes.insert(mode.as_str().to_string(), manifest.id().to_string());
            }
            registry.plugins.push(Arc::new(manifest));
        }
        registry
    }

    /// Accepted plugins in registry order.
    pub fn plugins(&self) -> impl Iterator<Item = &PluginManifest> {
        self.plugins.iter().map(Arc::as_ref)
    }

    /// Manifests the registry refused, with their reasons.
    pub fn unavailable(&self) -> &[UnavailablePlugin] {
        &self.unavailable
    }

    /// Why the plugin `id` is unavailable, when the registry refused its
    /// manifest.
    pub fn unavailable_reason(&self, id: &str) -> Option<&str> {
        let file = format!("{id}.json");
        self.unavailable
            .iter()
            .find(|plugin| plugin.plugin_id.as_deref() == Some(id) || plugin.source == file)
            .map(|plugin| plugin.reason.as_str())
    }

    /// The plugin whose app id is `id`.
    pub fn get(&self, id: &str) -> Option<&PluginManifest> {
        self.plugins().find(|plugin| plugin.id() == id)
    }

    /// The plugin whose app id or one of its aliases is `name`.
    pub fn resolve_app_id(&self, name: &str) -> Option<&PluginManifest> {
        self.get(name).or_else(|| {
            self.plugins()
                .find(|plugin| plugin.app_id_aliases().iter().any(|alias| alias == name))
        })
    }

    /// The plugin whose persisted provider id is `provider`.
    pub fn by_provider(&self, provider: &PluginId) -> Option<&PluginManifest> {
        self.plugins()
            .find(|plugin| &plugin.provider_id() == provider)
    }

    /// `get_plugins`: the enabled plugins' `PluginConfig`s, ordered by
    /// `sidebarPriority`, ties in registry order.
    pub fn enabled_plugin_configs(&self) -> Vec<PluginConfig> {
        let mut enabled: Vec<PluginConfig> = self
            .plugins()
            .map(PluginManifest::plugin_config)
            .filter(|config| config.enabled_by_default)
            .collect();
        // A stable sort keeps registry order between equal priorities.
        enabled.sort_by_key(|config| config.sidebar_priority);
        enabled
    }

    /// `get_plugin`: one plugin's `PluginConfig`, enabled or not.
    pub fn plugin_config(&self, id: &str) -> Option<PluginConfig> {
        self.get(id).map(PluginManifest::plugin_config)
    }
}

#[cfg(test)]
#[path = "registry_tests.rs"]
mod tests;
