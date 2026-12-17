//! Plugin manifest schema, version 1 (ADR 0014 section 1).
//!
//! A manifest is the single authority for a plugin's identity, release
//! sources, platforms, worker, serving adapter and presentation. Manifests are
//! reviewed in this repository and compiled into `pumas-rpc`; this module only
//! decodes and validates them, and embeds none.
//!
//! # Versioning and kinds
//!
//! Every manifest carries an integer `manifestVersion`; this Pumas reads the
//! versions in [`SUPPORTED_MANIFEST_VERSIONS`]. Unknown fields are rejected. A
//! new field arrives with the code that reads it and needs no version bump; a
//! field whose meaning changes needs a new version (ADR 0014 section 12).
//!
//! A manifest also names its [`PluginKind`]. Each kind has its own sections
//! after the shared identity and presentation fields. `inference_backend` is
//! the only kind so far, and the default when `kind` is omitted; another kind
//! (such as supervised outbound connector processes) arrives as a new
//! [`PluginKind`] value and [`PluginManifest`] variant with its own decoder,
//! without changing how inference backends decode.
//!
//! # Phase 1 scope
//!
//! Version 1 holds the fields phase 1 reads: identity, release sources,
//! storage names, platform variants with their qualification, worker modes
//! and messages, access, the serving adapter's tasks and endpoints, model
//! formats, placement, presentation, and the deprecated `legacy` fields that
//! `get_plugins` and `call_plugin_endpoint` still serve. Launch templates,
//! readiness, pipeline stages and native access arrive with their code in
//! later phases.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::Deserialize;

use super::ids::{PluginId, PluginModeId};
use super::schema::{
    ApiEndpoint, AppCapabilities, ConnectionConfig, InstallationType, ModelCompatibility,
    PanelSection, PluginConfig, PythonConfig, VersionFilter,
};
use crate::models::RuntimeDeviceMode;
use crate::providers::{
    ExecutableArtifactFormat, OpenAiGatewayEndpoint, ProviderGatewayAliasPolicy,
    ProviderModelIdPolicy, ServingRequestControl, ServingTask,
};

/// Manifest schema versions this Pumas reads.
pub const SUPPORTED_MANIFEST_VERSIONS: &[u32] = &[1];

/// What a plugin is. Each kind has its own manifest sections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum PluginKind {
    /// An inference runtime that Pumas installs, launches and serves through
    /// its gateway.
    InferenceBackend,
}

impl PluginKind {
    /// Kinds this Pumas reads, by their manifest names.
    pub const SUPPORTED: &'static [&'static str] = &["inference_backend"];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::InferenceBackend => "inference_backend",
        }
    }
}

/// Why a manifest was not accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestError {
    /// The manifest's source name, such as `ollama.json`.
    pub source: String,
    /// The plugin id, when the manifest got far enough to name one.
    pub plugin_id: Option<String>,
    /// Every rule the manifest broke.
    pub reasons: Vec<String>,
}

impl ManifestError {
    fn new(source: &str, plugin_id: Option<&str>, reasons: Vec<String>) -> Self {
        Self {
            source: source.to_string(),
            plugin_id: plugin_id.map(str::to_string),
            reasons,
        }
    }

    /// One sentence naming the manifest and every reason.
    pub fn reason(&self) -> String {
        let subject = match &self.plugin_id {
            Some(id) => format!("plugin manifest {} ({id})", self.source),
            None => format!("plugin manifest {}", self.source),
        };
        format!("{subject} is invalid: {}", self.reasons.join("; "))
    }
}

impl std::fmt::Display for ManifestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason())
    }
}

impl std::error::Error for ManifestError {}

/// One decoded and validated plugin manifest.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum PluginManifest {
    InferenceBackend(Box<InferenceBackendManifest>),
}

impl PluginManifest {
    /// Decodes `json` (named `source` in reasons) and checks every rule this
    /// version's schema states. An unsupported version or kind is refused
    /// with the supported set.
    pub fn decode(source: &str, json: &str) -> Result<Self, ManifestError> {
        let value: serde_json::Value = serde_json::from_str(json).map_err(|error| {
            ManifestError::new(source, None, vec![format!("not JSON: {error}")])
        })?;
        let object = value.as_object().ok_or_else(|| {
            ManifestError::new(
                source,
                None,
                vec!["the manifest is not a JSON object".into()],
            )
        })?;
        let plugin_id = object.get("id").and_then(|id| id.as_str());
        let version = object.get("manifestVersion").and_then(|v| v.as_u64());
        let Some(version) = version else {
            return Err(ManifestError::new(
                source,
                plugin_id,
                vec!["manifestVersion is required and must be an integer".into()],
            ));
        };
        if !SUPPORTED_MANIFEST_VERSIONS
            .iter()
            .any(|supported| u64::from(*supported) == version)
        {
            return Err(ManifestError::new(
                source,
                plugin_id,
                vec![format!(
                    "manifestVersion {version} is not supported; this Pumas reads versions {:?}",
                    SUPPORTED_MANIFEST_VERSIONS
                )],
            ));
        }
        let kind = match object.get("kind") {
            None => PluginKind::InferenceBackend,
            Some(kind) => serde_json::from_value::<PluginKind>(kind.clone()).map_err(|_| {
                ManifestError::new(
                    source,
                    plugin_id,
                    vec![format!(
                        "kind {kind} is not supported; this Pumas reads kinds {:?}",
                        PluginKind::SUPPORTED
                    )],
                )
            })?,
        };
        match kind {
            PluginKind::InferenceBackend => {
                let manifest: InferenceBackendManifest = serde_json::from_value(value.clone())
                    .map_err(|error| {
                        ManifestError::new(source, plugin_id, vec![error.to_string()])
                    })?;
                let mut reasons = manifest.rule_violations();
                if let (Some(input), Some(legacy)) = (object.get("legacy"), &manifest.legacy) {
                    legacy.unknown_fields(input, &mut reasons);
                }
                if !reasons.is_empty() {
                    return Err(ManifestError::new(source, Some(&manifest.id), reasons));
                }
                Ok(Self::InferenceBackend(Box::new(manifest)))
            }
        }
    }

    pub fn kind(&self) -> PluginKind {
        match self {
            Self::InferenceBackend(_) => PluginKind::InferenceBackend,
        }
    }

    /// The plugin's app id (`[a-z0-9-]`), such as `llama-cpp`.
    pub fn id(&self) -> &str {
        match self {
            Self::InferenceBackend(manifest) => &manifest.id,
        }
    }

    /// The plugin's persisted provider id, such as `llama_cpp`.
    pub fn provider_id(&self) -> PluginId {
        match self {
            Self::InferenceBackend(manifest) => manifest.provider_id(),
        }
    }

    pub fn display_name(&self) -> &str {
        match self {
            Self::InferenceBackend(manifest) => &manifest.display_name,
        }
    }

    pub fn description(&self) -> &str {
        match self {
            Self::InferenceBackend(manifest) => &manifest.description,
        }
    }

    /// The generic icon name `get_plugins` reports, such as `cpu`.
    pub fn icon(&self) -> Option<&str> {
        match self {
            Self::InferenceBackend(manifest) => manifest.icon.as_deref(),
        }
    }

    pub fn presentation(&self) -> Presentation {
        match self {
            Self::InferenceBackend(manifest) => manifest.presentation(),
        }
    }

    /// Modes the plugin declares, in manifest order.
    pub fn mode_ids(&self) -> Vec<PluginModeId> {
        match self {
            Self::InferenceBackend(manifest) => manifest
                .worker
                .modes
                .iter()
                .map(|mode| mode.id.clone())
                .collect(),
        }
    }

    /// Other names that resolve to this plugin's app id.
    pub fn app_id_aliases(&self) -> Vec<String> {
        match self {
            Self::InferenceBackend(manifest) => manifest.storage().app_id_aliases,
        }
    }

    pub fn as_inference_backend(&self) -> Option<&InferenceBackendManifest> {
        match self {
            Self::InferenceBackend(manifest) => Some(manifest),
        }
    }

    /// The deprecated `PluginConfig` that `get_plugins` and `get_plugin`
    /// return: identity and presentation from the manifest, everything else
    /// from `legacy` (ADR 0014 section 12). Without `legacy`, the other
    /// fields take their schema defaults and `installationType` follows the
    /// release sources.
    pub fn plugin_config(&self) -> PluginConfig {
        match self {
            Self::InferenceBackend(manifest) => manifest.plugin_config(),
        }
    }
}

/// An inference backend's manifest, schema version 1.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct InferenceBackendManifest {
    pub manifest_version: u32,
    #[serde(default = "inference_backend_kind")]
    pub kind: PluginKind,
    /// App id (`[a-z][a-z0-9-]*`).
    pub id: String,
    /// Persisted provider id; defaults to `id` with `-` replaced by `_`.
    #[serde(default)]
    pub provider_id: Option<PluginId>,
    pub display_name: String,
    pub description: String,
    /// A generic icon name for `get_plugins` (`cpu`, `circuit-board`, ...).
    #[serde(default)]
    pub icon: Option<String>,
    pub maintainer: Maintainer,
    pub license: License,
    pub release: Release,
    #[serde(default)]
    pub storage: Option<StorageNames>,
    pub variants: Vec<Variant>,
    pub worker: Worker,
    #[serde(default)]
    pub access: Access,
    pub adapter: Adapter,
    #[serde(default)]
    pub models: Models,
    #[serde(default)]
    pub placement: Placement,
    #[serde(default)]
    pub presentation: Option<PresentationSection>,
    /// Deprecated `get_plugins` fields, copied verbatim from the plugin's
    /// former `launcher-data/plugins` file. Nothing reads them for behavior
    /// except `call_plugin_endpoint`, which takes its templates from `api`.
    #[serde(default)]
    pub legacy: Option<LegacyPluginFields>,
}

fn inference_backend_kind() -> PluginKind {
    PluginKind::InferenceBackend
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Maintainer {
    /// The runtime's own project publishes it.
    Upstream,
    /// Pumas maintains the worker program.
    Pumas,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct License {
    /// SPDX expression of the runtime's license.
    pub spdx: String,
    /// Where the license and source are published.
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct Release {
    pub sources: Vec<ReleaseSource>,
    /// Persisted acquisition consumer name, kept verbatim (such as
    /// `runtime.llama.cpp`).
    #[serde(default)]
    pub acquisition_consumer: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct ReleaseSource {
    pub id: String,
    pub kind: ReleaseSourceKind,
    pub installer: InstallerStrategy,
    /// `owner/name` of a `github_release` source.
    #[serde(default)]
    pub repo: Option<String>,
    /// Project name of a `python_index` source.
    #[serde(default)]
    pub project: Option<String>,
    /// Whether a `python_index` installer builds a managed virtual
    /// environment rather than extracting native libraries.
    #[serde(default)]
    pub venv: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ReleaseSourceKind {
    PythonIndex,
    GithubRelease,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum InstallerStrategy {
    /// Pumas's native archive path: asset selection, publisher digest,
    /// extraction and entry check.
    NativeArchive,
    /// A PEP 691 package index with wheel digests.
    PythonIndex,
}

/// Names today's code derives for a runtime's persisted install state. A
/// manifest that omits a name gets the one derived from its `id`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct StorageNames {
    #[serde(default)]
    pub versions_dir: Option<String>,
    #[serde(default)]
    pub active_version_marker: Option<String>,
    #[serde(default)]
    pub runtime_dir_segment: Option<String>,
    #[serde(default)]
    pub app_id_aliases: Vec<String>,
}

/// Storage names with every default applied.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ResolvedStorageNames {
    pub versions_dir: String,
    pub active_version_marker: String,
    pub runtime_dir_segment: String,
    pub app_id_aliases: Vec<String>,
}

/// One platform a plugin's builds target, with its qualification.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct Variant {
    pub id: String,
    pub os: VariantOs,
    /// Absent: every architecture Pumas supports on `os`.
    #[serde(default)]
    pub arch: Option<VariantArch>,
    pub qualification: Qualification,
    /// Why a `planned` or `out_of_scope` variant is not offered.
    #[serde(default)]
    pub reason: Option<String>,
    /// The id of the evidence record a `qualified` variant rests on.
    #[serde(default)]
    pub evidence: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum VariantOs {
    Linux,
    Windows,
    Macos,
}

impl VariantOs {
    /// The `std::env::consts::OS` value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Linux => "linux",
            Self::Windows => "windows",
            Self::Macos => "macos",
        }
    }

    /// The platform name a reason shows.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Linux => "Linux",
            Self::Windows => "Windows",
            Self::Macos => "macOS",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[non_exhaustive]
pub enum VariantArch {
    #[serde(rename = "x86_64")]
    X86_64,
    #[serde(rename = "aarch64", alias = "arm64")]
    Aarch64,
}

impl VariantArch {
    /// The `std::env::consts::ARCH` value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::X86_64 => "x86_64",
            Self::Aarch64 => "aarch64",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Qualification {
    /// Supported: offered for install and launch.
    Qualified,
    /// Listed with its reason and never chosen; support is planned.
    Planned,
    /// Listed with its reason; not planned.
    OutOfScope,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct Worker {
    pub program: WorkerProgram,
    pub modes: Vec<WorkerMode>,
    /// Today's managed runtime base port (phases 1 and 2 only).
    #[serde(default)]
    pub base_port: Option<u16>,
    #[serde(default)]
    pub messages: Option<WorkerMessages>,
    pub unload: UnloadKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum WorkerProgram {
    /// The runtime's own server program.
    Upstream,
    /// A worker program Pumas maintains.
    Pumas,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct WorkerMode {
    pub id: PluginModeId,
    /// What the desktop shows for the mode, such as `Router`.
    pub label: String,
    /// Whether each served model gets its own process.
    #[serde(default)]
    pub process_per_model: bool,
    /// Whether a stopped managed profile starts itself on the first serve
    /// request.
    #[serde(default)]
    pub launch_on_serve: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct WorkerMessages {
    pub uninitialized: String,
    pub no_active_version: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum UnloadKind {
    StopProcess,
    ProtocolUnload,
    RouterUnload,
    HttpRequest,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct Access {
    #[serde(default = "default_true")]
    pub managed: bool,
    #[serde(default)]
    pub model_catalog: bool,
    #[serde(default)]
    pub default_profile_fallback: bool,
    #[serde(default)]
    pub external: ExternalAccess,
}

impl Default for Access {
    fn default() -> Self {
        Self {
            managed: true,
            model_catalog: false,
            default_profile_fallback: false,
            external: ExternalAccess::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct ExternalAccess {
    #[serde(default)]
    pub supported: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct Adapter {
    pub tier: AdapterTier,
    #[serde(default)]
    pub custom: Option<CustomAdapter>,
    pub tasks: Vec<ServingTask>,
    /// Gateway endpoints and the runtime path each one reaches. `/v1/models`
    /// is implied whenever any endpoint is declared.
    #[serde(default)]
    pub endpoints: BTreeMap<GatewayEndpointKey, String>,
    pub model_id_policy: ProviderModelIdPolicy,
    #[serde(default = "library_model_id")]
    pub gateway_alias_policy: ProviderGatewayAliasPolicy,
}

fn library_model_id() -> ProviderGatewayAliasPolicy {
    ProviderGatewayAliasPolicy::LibraryModelId
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub enum AdapterTier {
    #[serde(rename = "openai_compatible")]
    OpenAiCompatible,
    #[serde(rename = "pumas_protocol")]
    PumasProtocol,
    #[serde(rename = "custom")]
    Custom,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct CustomAdapter {
    /// The adapter module's id, keyed in code.
    pub id: String,
    /// The custom parts the module supplies.
    #[serde(default)]
    pub parts: Vec<AdapterPart>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum AdapterPart {
    Placement,
    ModelRegistration,
    VariantSelection,
    PrepareLaunch,
    /// The module keeps prepared copies of a model's files outside the
    /// library, which Pumas lists and removes through it.
    PreparedFiles,
}

/// A manifest's name for an OpenAI-style gateway endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum GatewayEndpointKey {
    Chat,
    Completion,
    Embedding,
    ImageGeneration,
    Systemone,
    Rerank,
}

impl GatewayEndpointKey {
    pub fn gateway_endpoint(self) -> OpenAiGatewayEndpoint {
        match self {
            Self::Chat => OpenAiGatewayEndpoint::ChatCompletions,
            Self::Completion => OpenAiGatewayEndpoint::Completions,
            Self::Embedding => OpenAiGatewayEndpoint::Embeddings,
            Self::ImageGeneration => OpenAiGatewayEndpoint::ImagesGenerations,
            Self::Systemone => OpenAiGatewayEndpoint::SystemOne,
            Self::Rerank => OpenAiGatewayEndpoint::Rerank,
        }
    }

    /// The serving task the endpoint belongs to.
    pub fn task(self) -> ServingTask {
        match self {
            Self::Chat => ServingTask::Chat,
            Self::Completion => ServingTask::Completion,
            Self::Embedding => ServingTask::Embedding,
            Self::ImageGeneration => ServingTask::ImageGeneration,
            Self::Systemone => ServingTask::Decision,
            Self::Rerank => ServingTask::Reranking,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct Models {
    /// Library artifact formats the plugin executes. Empty: it serves no
    /// library model.
    #[serde(default)]
    pub formats: Vec<ExecutableArtifactFormat>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct Placement {
    #[serde(default = "default_device_modes")]
    pub device_modes: Vec<RuntimeDeviceMode>,
    /// Serve-request fields that may differ from the profile, and the modes
    /// each applies to (all modes when `modes` is omitted).
    #[serde(default)]
    pub controls: BTreeMap<ServingRequestControl, PlacementControl>,
}

impl Default for Placement {
    fn default() -> Self {
        Self {
            device_modes: default_device_modes(),
            controls: BTreeMap::new(),
        }
    }
}

fn default_device_modes() -> Vec<RuntimeDeviceMode> {
    vec![RuntimeDeviceMode::Auto]
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct PlacementControl {
    #[serde(default)]
    pub modes: Option<Vec<PluginModeId>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct PresentationSection {
    #[serde(default = "default_priority")]
    pub sidebar_priority: i32,
    #[serde(default = "default_true")]
    pub enabled_by_default: bool,
    /// A branded image file Pumas ships for the calm shell, such as
    /// `torch-icon.svg`. Without one the shell draws a monogram.
    #[serde(default)]
    pub engine_image: Option<String>,
    /// The same image drawn for a dark background, for a mark whose colours
    /// suit only one theme. Without one the shell shows `engine_image` on
    /// both themes.
    #[serde(default)]
    pub engine_image_dark: Option<String>,
}

/// Presentation with defaults applied: a manifest without a `presentation`
/// section sorts last and is disabled.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Presentation {
    pub sidebar_priority: i32,
    pub enabled_by_default: bool,
    pub engine_image: Option<String>,
    pub engine_image_dark: Option<String>,
}

fn default_priority() -> i32 {
    100
}

fn default_true() -> bool {
    true
}

/// Today's `get_plugins` fields that are neither identity nor presentation.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct LegacyPluginFields {
    #[serde(default)]
    pub github_repo: Option<String>,
    pub installation_type: InstallationType,
    #[serde(default)]
    pub capabilities: AppCapabilities,
    #[serde(default)]
    pub connection: Option<ConnectionConfig>,
    #[serde(default)]
    pub version_filter: Option<VersionFilter>,
    #[serde(default)]
    pub model_compatibility: Option<ModelCompatibility>,
    #[serde(default)]
    pub python_config: Option<PythonConfig>,
    #[serde(default)]
    pub api: HashMap<String, ApiEndpoint>,
    #[serde(default)]
    pub panel_layout: Vec<PanelSection>,
}

impl PartialEq for LegacyPluginFields {
    fn eq(&self, other: &Self) -> bool {
        // The legacy schema types do not implement `PartialEq`; compare their
        // serialized form, which is what `get_plugins` returns.
        serde_json::to_value(self.as_config_fields()).ok()
            == serde_json::to_value(other.as_config_fields()).ok()
    }
}

impl LegacyPluginFields {
    /// Reports every key under `legacy` that the deprecated schema types do
    /// not know. Those types are shared with `PluginLoader`, which stays
    /// lenient, so the manifest checks them here: a known key survives a
    /// decode and re-encode, an unknown one is dropped.
    fn unknown_fields(&self, input: &serde_json::Value, reasons: &mut Vec<String>) {
        let Ok(known) = serde_json::to_value(self.as_config_fields()) else {
            reasons.push("legacy could not be re-encoded".to_string());
            return;
        };
        unknown_keys("legacy", input, &known, reasons);
    }

    /// The `legacy.connection.healthEndpoint` and `legacy.api` paths and
    /// methods. Pumas joins a path to the worker's origin, so it must start
    /// with `/` (`@host/x` would name another host).
    fn violations(&self, fail: &mut impl FnMut(String)) {
        let health = self
            .connection
            .as_ref()
            .and_then(|connection| connection.health_endpoint.as_deref());
        if let Some(path) = health {
            if !is_request_path(path) {
                fail(format!(
                    "legacy.connection.healthEndpoint {path:?} must be a path starting with '/'"
                ));
            }
        }
        let mut names: Vec<_> = self.api.keys().collect();
        names.sort();
        for name in names {
            let endpoint = &self.api[name];
            if !is_request_path(&endpoint.endpoint) {
                fail(format!(
                    "legacy.api.{name}.endpoint {:?} must be a path starting with '/'",
                    endpoint.endpoint
                ));
            }
            if !matches!(
                endpoint.method.to_ascii_uppercase().as_str(),
                "GET" | "POST"
            ) {
                fail(format!(
                    "legacy.api.{name}.method {:?} must be GET or POST",
                    endpoint.method
                ));
            }
        }
    }

    fn as_config_fields(&self) -> PluginConfig {
        PluginConfig {
            id: String::new(),
            display_name: String::new(),
            description: String::new(),
            icon: None,
            github_repo: self.github_repo.clone(),
            installation_type: self.installation_type,
            capabilities: self.capabilities.clone(),
            connection: self.connection.clone(),
            version_filter: self.version_filter.clone(),
            model_compatibility: self.model_compatibility.clone(),
            python_config: self.python_config.clone(),
            api: self.api.clone(),
            panel_layout: self.panel_layout.clone(),
            sidebar_priority: 0,
            enabled_by_default: false,
        }
    }
}

impl InferenceBackendManifest {
    pub fn provider_id(&self) -> PluginId {
        self.provider_id.clone().unwrap_or_else(|| {
            PluginId::parse(self.id.replace('-', "_"))
                .unwrap_or_else(|_| unreachable!("a validated app id derives a valid provider id"))
        })
    }

    pub fn storage(&self) -> ResolvedStorageNames {
        let declared = self.storage.clone().unwrap_or_default();
        ResolvedStorageNames {
            versions_dir: declared
                .versions_dir
                .unwrap_or_else(|| format!("{}-versions", self.id)),
            active_version_marker: declared
                .active_version_marker
                .unwrap_or_else(|| format!(".active-version-{}", self.id)),
            runtime_dir_segment: declared
                .runtime_dir_segment
                .unwrap_or_else(|| self.id.clone()),
            app_id_aliases: declared.app_id_aliases,
        }
    }

    pub fn presentation(&self) -> Presentation {
        match &self.presentation {
            Some(section) => Presentation {
                sidebar_priority: section.sidebar_priority,
                enabled_by_default: section.enabled_by_default,
                engine_image: section.engine_image.clone(),
                engine_image_dark: section.engine_image_dark.clone(),
            },
            None => Presentation {
                sidebar_priority: i32::MAX,
                enabled_by_default: false,
                engine_image: None,
                engine_image_dark: None,
            },
        }
    }

    /// The two managed-runtime messages, or generic ones naming the plugin.
    pub fn messages(&self) -> WorkerMessages {
        self.worker
            .messages
            .clone()
            .unwrap_or_else(|| WorkerMessages {
                uninitialized: format!("Version manager not initialized for {}", self.display_name),
                no_active_version: format!(
                    "No {} version is installed and active; install one from the {} versions",
                    self.display_name, self.display_name
                ),
            })
    }

    /// Gateway endpoints in the gateway's canonical order: `/v1/models`
    /// first when any endpoint is declared, then the declared ones.
    pub fn gateway_endpoints(&self) -> Vec<OpenAiGatewayEndpoint> {
        if self.adapter.endpoints.is_empty() {
            return Vec::new();
        }
        let declared: Vec<_> = self
            .adapter
            .endpoints
            .keys()
            .map(|key| key.gateway_endpoint())
            .collect();
        let mut endpoints = vec![OpenAiGatewayEndpoint::Models];
        endpoints.extend(
            [
                OpenAiGatewayEndpoint::ImagesGenerations,
                OpenAiGatewayEndpoint::ChatCompletions,
                OpenAiGatewayEndpoint::Completions,
                OpenAiGatewayEndpoint::Embeddings,
                OpenAiGatewayEndpoint::SystemOne,
                OpenAiGatewayEndpoint::Rerank,
            ]
            .into_iter()
            .filter(|endpoint| declared.contains(endpoint)),
        );
        endpoints
    }

    /// The serve-request controls `mode` accepts, in canonical order.
    pub fn request_controls(&self, mode: &PluginModeId) -> Vec<ServingRequestControl> {
        self.placement
            .controls
            .iter()
            .filter(|(_, control)| {
                control
                    .modes
                    .as_ref()
                    .is_none_or(|modes| modes.contains(mode))
            })
            .map(|(name, _)| *name)
            .collect()
    }

    pub fn mode(&self, mode: &PluginModeId) -> Option<&WorkerMode> {
        self.worker
            .modes
            .iter()
            .find(|declared| &declared.id == mode)
    }

    pub fn has_adapter_part(&self, part: AdapterPart) -> bool {
        self.adapter
            .custom
            .as_ref()
            .is_some_and(|custom| custom.parts.contains(&part))
    }

    fn plugin_config(&self) -> PluginConfig {
        let presentation = self.presentation();
        let mut config =
            match &self.legacy {
                Some(legacy) => legacy.as_config_fields(),
                None => PluginConfig {
                    id: String::new(),
                    display_name: String::new(),
                    description: String::new(),
                    icon: None,
                    github_repo: None,
                    installation_type: if self.release.sources.iter().any(|source| {
                        source.installer == InstallerStrategy::PythonIndex && source.venv
                    }) {
                        InstallationType::PythonVenv
                    } else {
                        InstallationType::Binary
                    },
                    capabilities: AppCapabilities::default(),
                    connection: None,
                    version_filter: None,
                    model_compatibility: None,
                    python_config: None,
                    api: HashMap::new(),
                    panel_layout: Vec::new(),
                    sidebar_priority: 0,
                    enabled_by_default: false,
                },
            };
        config.id = self.id.clone();
        config.display_name = self.display_name.clone();
        config.description = self.description.clone();
        config.icon = self.icon.clone();
        config.sidebar_priority = presentation.sidebar_priority;
        config.enabled_by_default = presentation.enabled_by_default;
        config
    }

    /// Every schema rule this manifest breaks, beyond what decoding checks.
    fn rule_violations(&self) -> Vec<String> {
        let mut reasons = Vec::new();
        let mut fail = |reason: String| reasons.push(reason);

        if !is_app_id(&self.id) {
            fail(format!(
                "id {:?} must be 1 to 64 characters of lowercase ASCII letters, digits and '-', \
                 starting with a letter",
                self.id
            ));
        } else if self.provider_id.is_none() && PluginId::parse(self.id.replace('-', "_")).is_err()
        {
            fail(format!(
                "id {:?} does not derive a valid provider id",
                self.id
            ));
        }
        for (field, value) in [
            ("displayName", &self.display_name),
            ("description", &self.description),
            ("license.spdx", &self.license.spdx),
        ] {
            if value.trim().is_empty() {
                fail(format!("{field} must not be empty"));
            }
        }
        if let Some(icon) = &self.icon {
            if !is_app_id(icon) {
                fail(format!(
                    "icon {icon:?} must be a generic icon name such as \"cpu\""
                ));
            }
        }
        if !self.license.source.starts_with("https://") {
            fail("license.source must be an https URL".to_string());
        }

        self.release_violations(&mut fail);
        self.storage_violations(&mut fail);
        self.variant_violations(&mut fail);
        self.worker_violations(&mut fail);
        self.adapter_violations(&mut fail);
        self.placement_violations(&mut fail);
        if let Some(legacy) = &self.legacy {
            legacy.violations(&mut fail);
        }

        if let Some(presentation) = &self.presentation {
            for (field, image) in [
                ("engineImage", &presentation.engine_image),
                ("engineImageDark", &presentation.engine_image_dark),
            ] {
                let Some(image) = image else { continue };
                let valid = image
                    .strip_suffix(".svg")
                    .or_else(|| image.strip_suffix(".png"))
                    .is_some_and(is_app_id);
                if !valid {
                    fail(format!(
                        "presentation.{field} {image:?} must be a shipped file name such as \
                         \"torch-icon.svg\""
                    ));
                }
            }
            if presentation.engine_image_dark.is_some() && presentation.engine_image.is_none() {
                fail(
                    "presentation.engineImageDark needs an engineImage for the light theme"
                        .to_string(),
                );
            }
        }
        reasons
    }

    fn release_violations(&self, fail: &mut impl FnMut(String)) {
        if self.release.sources.is_empty() {
            fail("release.sources must name at least one source".to_string());
        }
        let mut ids = BTreeSet::new();
        for source in &self.release.sources {
            if !is_app_id(&source.id) {
                fail(format!(
                    "release source id {:?} is not a valid id",
                    source.id
                ));
            }
            if !ids.insert(source.id.as_str()) {
                fail(format!(
                    "release source id {:?} is declared twice",
                    source.id
                ));
            }
            match source.kind {
                ReleaseSourceKind::GithubRelease => {
                    let valid = source.repo.as_deref().is_some_and(|repo| {
                        let mut parts = repo.split('/');
                        let (Some(owner), Some(name), None) =
                            (parts.next(), parts.next(), parts.next())
                        else {
                            return false;
                        };
                        [owner, name].iter().all(|part| {
                            !part.is_empty()
                                && *part != "."
                                && *part != ".."
                                && part
                                    .chars()
                                    .all(|ch| ch.is_ascii_alphanumeric() || "-_.".contains(ch))
                        })
                    });
                    if !valid {
                        fail(format!(
                            "github_release source {:?} needs a repo of the form owner/name",
                            source.id
                        ));
                    }
                    if source.project.is_some() {
                        fail(format!(
                            "github_release source {:?} takes no project",
                            source.id
                        ));
                    }
                }
                ReleaseSourceKind::PythonIndex => {
                    if source
                        .project
                        .as_deref()
                        .is_none_or(|project| project.trim().is_empty())
                    {
                        fail(format!(
                            "python_index source {:?} needs a project",
                            source.id
                        ));
                    }
                    if source.repo.is_some() {
                        fail(format!("python_index source {:?} takes no repo", source.id));
                    }
                    if source.installer != InstallerStrategy::PythonIndex {
                        fail(format!(
                            "python_index source {:?} must use the python_index installer",
                            source.id
                        ));
                    }
                }
            }
            if source.venv && source.installer != InstallerStrategy::PythonIndex {
                fail(format!(
                    "source {:?} sets venv, which only the python_index installer builds",
                    source.id
                ));
            }
        }
        if let Some(consumer) = &self.release.acquisition_consumer {
            if consumer.trim().is_empty() || consumer.chars().any(char::is_whitespace) {
                fail("release.acquisitionConsumer must be a non-empty name".to_string());
            }
        }
    }

    fn storage_violations(&self, fail: &mut impl FnMut(String)) {
        let storage = self.storage();
        for (field, value) in [
            ("storage.versionsDir", &storage.versions_dir),
            (
                "storage.activeVersionMarker",
                &storage.active_version_marker,
            ),
            ("storage.runtimeDirSegment", &storage.runtime_dir_segment),
        ] {
            if !is_path_component(value) {
                fail(format!("{field} {value:?} must be one plain file name"));
            }
        }
        let mut aliases = BTreeSet::new();
        for alias in &storage.app_id_aliases {
            let valid = !alias.is_empty()
                && alias
                    .chars()
                    .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || "-_.".contains(ch));
            if !valid || alias == &self.id {
                fail(format!(
                    "storage.appIdAliases entry {alias:?} is not a valid alias"
                ));
            }
            if !aliases.insert(alias) {
                fail(format!(
                    "storage.appIdAliases entry {alias:?} is listed twice"
                ));
            }
        }
    }

    fn variant_violations(&self, fail: &mut impl FnMut(String)) {
        if self.variants.is_empty() {
            fail("variants must declare at least one platform".to_string());
        }
        let mut ids = BTreeSet::new();
        for variant in &self.variants {
            if !is_app_id(&variant.id) {
                fail(format!("variant id {:?} is not a valid id", variant.id));
            }
            if !ids.insert(variant.id.as_str()) {
                fail(format!("variant id {:?} is declared twice", variant.id));
            }
            if variant.os == VariantOs::Macos && variant.arch == Some(VariantArch::X86_64) {
                fail(format!(
                    "variant {:?} targets an Intel Mac; on macOS, plugins run on Apple Silicon \
                     only",
                    variant.id
                ));
            }
            let blank =
                |value: &Option<String>| value.as_deref().is_none_or(|text| text.trim().is_empty());
            match variant.qualification {
                Qualification::Qualified => {
                    if blank(&variant.evidence) {
                        fail(format!(
                            "qualified variant {:?} must name its evidence record",
                            variant.id
                        ));
                    }
                }
                Qualification::Planned | Qualification::OutOfScope => {
                    if blank(&variant.reason) {
                        fail(format!(
                            "planned or out_of_scope variant {:?} must give its reason",
                            variant.id
                        ));
                    }
                }
            }
        }
    }

    fn worker_violations(&self, fail: &mut impl FnMut(String)) {
        if self.worker.modes.is_empty() {
            fail("worker.modes must declare at least one mode".to_string());
        }
        let mut ids = BTreeSet::new();
        for mode in &self.worker.modes {
            if !ids.insert(mode.id.as_str()) {
                fail(format!("mode {:?} is declared twice", mode.id.as_str()));
            }
            if mode.label.trim().is_empty() {
                fail(format!("mode {:?} needs a label", mode.id.as_str()));
            }
        }
        if self.worker.base_port == Some(0) {
            fail("worker.basePort must be greater than zero".to_string());
        }
        if let Some(messages) = &self.worker.messages {
            if messages.uninitialized.trim().is_empty()
                || messages.no_active_version.trim().is_empty()
            {
                fail("worker.messages must not be empty".to_string());
            }
        }
    }

    fn adapter_violations(&self, fail: &mut impl FnMut(String)) {
        let adapter = &self.adapter;
        if adapter.tasks.is_empty() {
            fail("adapter.tasks must declare at least one task".to_string());
        }
        let mut tasks = Vec::new();
        for task in &adapter.tasks {
            if tasks.contains(task) {
                fail(format!("adapter task {task:?} is listed twice"));
            }
            tasks.push(*task);
        }
        match (&adapter.tier, &adapter.custom) {
            (AdapterTier::Custom, None) => {
                fail("a custom adapter tier must name its custom adapter".to_string())
            }
            (_, Some(custom)) => {
                if !is_app_id(&custom.id) {
                    fail(format!(
                        "adapter.custom.id {:?} is not a valid id",
                        custom.id
                    ));
                }
                let mut parts = BTreeSet::new();
                for part in &custom.parts {
                    if !parts.insert(part) {
                        fail(format!("adapter.custom part {part:?} is listed twice"));
                    }
                }
            }
            _ => {}
        }
        for (key, path) in &adapter.endpoints {
            if !adapter.tasks.contains(&key.task()) {
                fail(format!(
                    "endpoint {key:?} belongs to task {:?}, which adapter.tasks does not declare",
                    key.task()
                ));
            }
            if !path.starts_with('/') || path.chars().any(char::is_whitespace) {
                fail(format!(
                    "endpoint {key:?} path {path:?} must be an absolute URL path"
                ));
            }
        }
    }

    fn placement_violations(&self, fail: &mut impl FnMut(String)) {
        if self.placement.device_modes.is_empty() {
            fail("placement.deviceModes must declare at least one mode".to_string());
        }
        let mut seen = Vec::new();
        for mode in &self.placement.device_modes {
            if seen.contains(mode) {
                fail(format!("device mode {mode:?} is listed twice"));
            }
            seen.push(*mode);
        }
        for (control, spec) in &self.placement.controls {
            for mode in spec.modes.iter().flatten() {
                if self.mode(mode).is_none() {
                    fail(format!(
                        "placement control {control:?} names mode {:?}, which worker.modes does \
                         not declare",
                        mode.as_str()
                    ));
                }
            }
        }
    }
}

/// `[a-z][a-z0-9-]*`, at most 64 characters.
fn is_app_id(value: &str) -> bool {
    let mut chars = value.chars();
    matches!(chars.next(), Some('a'..='z'))
        && value.len() <= 64
        && chars.all(|ch| matches!(ch, 'a'..='z' | '0'..='9' | '-'))
}

/// A request path for the worker's origin: `/` first, no whitespace or
/// control characters.
fn is_request_path(value: &str) -> bool {
    value.starts_with('/')
        && !value
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
}

/// Pushes a reason for every object key in `input` that `known` (its
/// decode and re-encode) lacks.
fn unknown_keys(
    path: &str,
    input: &serde_json::Value,
    known: &serde_json::Value,
    reasons: &mut Vec<String>,
) {
    match (input, known) {
        (serde_json::Value::Object(input), serde_json::Value::Object(known)) => {
            for (key, value) in input {
                let field = format!("{path}.{key}");
                match known.get(key) {
                    Some(known) => unknown_keys(&field, value, known, reasons),
                    None => reasons.push(format!("unknown field `{field}`")),
                }
            }
        }
        (serde_json::Value::Array(input), serde_json::Value::Array(known)) => {
            for (index, (value, known)) in input.iter().zip(known).enumerate() {
                unknown_keys(&format!("{path}[{index}]"), value, known, reasons);
            }
        }
        _ => {}
    }
}

fn is_path_component(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value.len() <= 128
        && !value.contains(['/', '\\', '\0', ':'])
        && value.trim() == value
}

#[cfg(test)]
#[path = "manifest_tests.rs"]
mod tests;
