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

use super::connector::ConnectorManifest;
use super::ids::PluginId;
use super::manifest::{PluginKind, PluginManifest};
use super::remote_provider::RemoteProviderManifest;
use super::schema::PluginConfig;

/// One manifest as a build embeds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ManifestSource<'a> {
    /// The manifest's file name, used in reasons (such as `llama-cpp.json`).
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
    /// provider id, mode id, alias or API key variable, is left out with its reason.
    pub fn from_sources<'a>(sources: impl IntoIterator<Item = ManifestSource<'a>>) -> Self {
        let mut registry = Self::default();
        let mut names: BTreeMap<String, String> = BTreeMap::new();
        let mut providers: BTreeSet<PluginId> = BTreeSet::new();
        let mut modes: BTreeMap<String, String> = BTreeMap::new();
        let mut key_variables: BTreeMap<String, String> = BTreeMap::new();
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
            // One provider's key must never go to another.
            let key_variable = manifest
                .as_remote_provider()
                .and_then(|provider| provider.remote.credential.env.clone());
            if let Some((name, owner)) = key_variable
                .as_ref()
                .and_then(|name| Some((name, key_variables.get(name)?)))
            {
                conflicts.push(format!("the variable {name:?} holds {owner}'s API key"));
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
            if let Some(name) = key_variable {
                key_variables.insert(name, manifest.id().to_string());
            }
            for mode in manifest.mode_ids() {
                modes.insert(mode.as_str().to_string(), manifest.id().to_string());
            }
            registry.plugins.push(Arc::new(manifest));
        }
        registry
    }

    /// Accepted plugins of every kind, in registry order.
    pub fn plugins(&self) -> impl Iterator<Item = &PluginManifest> {
        self.plugins.iter().map(Arc::as_ref)
    }

    /// Accepted inference backends, in registry order. Every engine-facing
    /// lookup below reads only these, so a connector or a remote provider
    /// never appears as an engine.
    pub fn inference_backends(&self) -> impl Iterator<Item = &PluginManifest> {
        self.plugins()
            .filter(|plugin| plugin.kind() == PluginKind::InferenceBackend)
    }

    /// Accepted connectors (ADR 0017), in registry order.
    pub fn connectors(&self) -> impl Iterator<Item = &ConnectorManifest> {
        self.plugins().filter_map(PluginManifest::as_connector)
    }

    /// The connector whose app id is `id`.
    pub fn connector(&self, id: &str) -> Option<&ConnectorManifest> {
        self.connectors().find(|connector| connector.id == id)
    }

    /// Accepted remote providers (ADR 0018), in registry order.
    pub fn remote_providers(&self) -> impl Iterator<Item = &RemoteProviderManifest> {
        self.plugins()
            .filter_map(PluginManifest::as_remote_provider)
    }

    /// The remote provider whose app id is `id`.
    pub fn remote_provider(&self, id: &str) -> Option<&RemoteProviderManifest> {
        self.remote_providers().find(|provider| provider.id == id)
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

    /// The inference backend whose app id is `id`.
    pub fn get(&self, id: &str) -> Option<&PluginManifest> {
        self.inference_backends().find(|plugin| plugin.id() == id)
    }

    /// The inference backend whose app id or one of its aliases is `name`.
    pub fn resolve_app_id(&self, name: &str) -> Option<&PluginManifest> {
        self.get(name).or_else(|| {
            self.inference_backends()
                .find(|plugin| plugin.app_id_aliases().iter().any(|alias| alias == name))
        })
    }

    /// The inference backend whose persisted provider id is `provider`.
    pub fn by_provider(&self, provider: &PluginId) -> Option<&PluginManifest> {
        self.inference_backends()
            .find(|plugin| &plugin.provider_id() == provider)
    }

    /// `get_plugins`: the enabled inference backends' `PluginConfig`s, ordered by
    /// `sidebarPriority`, ties in registry order.
    pub fn enabled_plugin_configs(&self) -> Vec<PluginConfig> {
        let mut enabled: Vec<PluginConfig> = self
            .inference_backends()
            .filter_map(PluginManifest::plugin_config)
            .filter(|config| config.enabled_by_default)
            .collect();
        // A stable sort keeps registry order between equal priorities.
        enabled.sort_by_key(|config| config.sidebar_priority);
        enabled
    }

    /// `get_plugin`: one plugin's `PluginConfig`, enabled or not.
    pub fn plugin_config(&self, id: &str) -> Option<PluginConfig> {
        self.get(id).and_then(PluginManifest::plugin_config)
    }
}

#[cfg(test)]
#[path = "registry_tests.rs"]
mod tests;
