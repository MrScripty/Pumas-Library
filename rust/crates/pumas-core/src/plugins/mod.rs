//! Plugins described by data (ADR 0014).
//!
//! A plugin is a reviewed manifest (`manifest`), validated and held by the
//! [`PluginRegistry`]. The composition root (`pumas-rpc`) embeds the
//! manifests and builds the registry; this crate embeds none.
//!
//! `PluginConfig` and `PluginLoader` are the deprecated `get_plugins` shape
//! and its former launcher-root reader. `PluginConfig` is now projected from
//! a manifest ([`PluginManifest::plugin_config`]); `PluginLoader` is kept for
//! library consumers until phase 5 and is no longer read for behavior.

pub mod connector;
mod ids;
mod loader;
pub mod manifest;
mod projection;
mod registry;
pub mod remote_provider;
mod schema;

pub use ids::{InvalidPluginId, PluginId, PluginModeId};
pub use loader::PluginLoader;
pub use manifest::{ManifestError, PluginKind, PluginManifest, SUPPORTED_MANIFEST_VERSIONS};
pub use projection::ProviderProjection;
pub use registry::{ManifestSource, PluginRegistry, UnavailablePlugin};
pub use schema::{
    ApiEndpoint, AppCapabilities, ConnectionConfig, InstallationType, ModelCompatibility,
    PanelSection, PluginConfig, VersionFilter,
};

/// Whether `value` can be the id of a plugin manifest: `[a-z][a-z0-9-]*`, at
/// most 64 characters. It never holds `:`.
pub fn is_manifest_id(value: &str) -> bool {
    manifest::is_app_id(value)
}
