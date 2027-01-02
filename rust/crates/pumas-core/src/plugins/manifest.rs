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
//! the default when `kind` is omitted. `connector` (ADR 0017) is a supervised
//! outbound process that exposes models Pumas serves to an outside network;
//! its `connector` section ([`super::connector`]) replaces `worker` and
//! `adapter`. `remote_provider` (ADR 0018) is a cloud service whose models
//! Pumas describes and calls; its `remote` section
//! ([`super::remote_provider`]) says how to read the service, and nothing is
//! installed or launched for it. Each kind has its own decoder, so adding one never changes how
//! another decodes. A manifest that carries a section of the other kind is
//! refused with a reason that names it.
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

use super::connector::{is_one_line_text, ConnectorManifest, ConnectorPresentation};
use super::ids::{PluginId, PluginModeId};
use super::remote_provider::RemoteProviderManifest;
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
    /// A supervised outbound process that exposes models Pumas serves to an
    /// outside network (ADR 0017). Never an inference backend.
    Connector,
    /// A cloud service whose models Pumas describes and calls (ADR 0018).
    /// Never an inference backend.
    RemoteProvider,
}

impl PluginKind {
    /// Kinds this Pumas reads, by their manifest names.
    pub const SUPPORTED: &'static [&'static str] =
        &["inference_backend", "connector", "remote_provider"];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::InferenceBackend => "inference_backend",
            Self::Connector => "connector",
            Self::RemoteProvider => "remote_provider",
        }
    }
}

/// Why a manifest was not accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestError {
    /// The manifest's source name, such as `llama-cpp.json`.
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
    Connector(Box<ConnectorManifest>),
    RemoteProvider(Box<RemoteProviderManifest>),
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
        let misplaced = misplaced_sections(kind, object);
        if !misplaced.is_empty() {
            return Err(ManifestError::new(source, plugin_id, misplaced));
        }
        match kind {
            PluginKind::Connector => {
                let manifest: ConnectorManifest =
                    serde_json::from_value(value.clone()).map_err(|error| {
                        ManifestError::new(source, plugin_id, vec![error.to_string()])
                    })?;
                let reasons = manifest.rule_violations();
                if !reasons.is_empty() {
                    return Err(ManifestError::new(source, Some(&manifest.id), reasons));
                }
                Ok(Self::Connector(Box::new(manifest)))
            }
            PluginKind::RemoteProvider => {
                let manifest: RemoteProviderManifest = serde_json::from_value(value.clone())
                    .map_err(|error| {
                        ManifestError::new(source, plugin_id, vec![error.to_string()])
                    })?;
                let reasons = manifest.rule_violations();
                if !reasons.is_empty() {
                    return Err(ManifestError::new(source, Some(&manifest.id), reasons));
                }
                Ok(Self::RemoteProvider(Box::new(manifest)))
            }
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
            Self::Connector(_) => PluginKind::Connector,
            Self::RemoteProvider(_) => PluginKind::RemoteProvider,
        }
    }

    /// The plugin's app id (`[a-z0-9-]`), such as `llama-cpp`.
    pub fn id(&self) -> &str {
        match self {
            Self::InferenceBackend(manifest) => &manifest.id,
            Self::Connector(manifest) => &manifest.id,
            Self::RemoteProvider(manifest) => &manifest.id,
        }
    }

    /// The plugin's persisted provider id, such as `llama_cpp`. A connector
    /// serves nothing, and a remote provider is named by its app id, but their
    /// derived ids are still reserved so that no inference backend can take a
    /// provider id that names one.
    pub fn provider_id(&self) -> PluginId {
        match self {
            Self::InferenceBackend(manifest) => manifest.provider_id(),
            Self::Connector(manifest) => derived_provider_id(&manifest.id),
            Self::RemoteProvider(manifest) => derived_provider_id(&manifest.id),
        }
    }

    pub fn display_name(&self) -> &str {
        match self {
            Self::InferenceBackend(manifest) => &manifest.display_name,
            Self::Connector(manifest) => &manifest.display_name,
            Self::RemoteProvider(manifest) => &manifest.display_name,
        }
    }

    pub fn description(&self) -> &str {
        match self {
            Self::InferenceBackend(manifest) => &manifest.description,
            Self::Connector(manifest) => &manifest.description,
            Self::RemoteProvider(manifest) => &manifest.description,
        }
    }

    /// The generic icon name `get_plugins` reports, such as `cpu`.
    pub fn icon(&self) -> Option<&str> {
        match self {
            Self::InferenceBackend(manifest) => manifest.icon.as_deref(),
            Self::Connector(manifest) => manifest.icon.as_deref(),
            Self::RemoteProvider(manifest) => manifest.icon.as_deref(),
        }
    }

    /// The engine presentation. A connector or remote provider is no engine:
    /// it sorts last and is never enabled as one.
    pub fn presentation(&self) -> Presentation {
        match self {
            Self::InferenceBackend(manifest) => manifest.presentation(),
            Self::Connector(_) | Self::RemoteProvider(_) => Presentation::absent(),
        }
    }

    /// Modes the plugin declares, in manifest order. Only an inference
    /// backend has any.
    pub fn mode_ids(&self) -> Vec<PluginModeId> {
        match self {
            Self::Connector(_) | Self::RemoteProvider(_) => Vec::new(),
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
            Self::Connector(manifest) => manifest
                .storage
                .as_ref()
                .map(|storage| storage.app_id_aliases.clone())
                .unwrap_or_default(),
            Self::RemoteProvider(_) => Vec::new(),
        }
    }

    pub fn as_inference_backend(&self) -> Option<&InferenceBackendManifest> {
        match self {
            Self::InferenceBackend(manifest) => Some(manifest),
            Self::Connector(_) | Self::RemoteProvider(_) => None,
        }
    }

    /// The platforms the plugin's builds target. A remote provider has no
    /// builds.
    pub fn variants(&self) -> &[Variant] {
        match self {
            Self::InferenceBackend(manifest) => &manifest.variants,
            Self::Connector(manifest) => &manifest.variants,
            Self::RemoteProvider(_) => &[],
        }
    }

    /// Where the plugin's program comes from. A remote provider has none, so
    /// its release names no source.
    pub fn release(&self) -> &Release {
        static NO_RELEASE: Release = Release {
            sources: Vec::new(),
            acquisition_consumer: None,
            build_tools: Vec::new(),
            entry: BTreeMap::new(),
            version_args: Vec::new(),
            builds: Vec::new(),
        };
        match self {
            Self::InferenceBackend(manifest) => &manifest.release,
            Self::Connector(manifest) => &manifest.release,
            Self::RemoteProvider(_) => &NO_RELEASE,
        }
    }

    pub fn as_connector(&self) -> Option<&ConnectorManifest> {
        match self {
            Self::Connector(manifest) => Some(manifest),
            Self::InferenceBackend(_) | Self::RemoteProvider(_) => None,
        }
    }

    pub fn as_remote_provider(&self) -> Option<&RemoteProviderManifest> {
        match self {
            Self::RemoteProvider(manifest) => Some(manifest),
            Self::InferenceBackend(_) | Self::Connector(_) => None,
        }
    }

    /// The deprecated `PluginConfig` that `get_plugins` and `get_plugin`
    /// return: identity and presentation from the manifest, everything else
    /// from `legacy` (ADR 0014 section 12). Without `legacy`, the other
    /// fields take their schema defaults and `installationType` follows the
    /// release sources. Only an engine has one.
    pub fn plugin_config(&self) -> Option<PluginConfig> {
        match self {
            Self::InferenceBackend(manifest) => Some(manifest.plugin_config()),
            Self::Connector(_) | Self::RemoteProvider(_) => None,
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
    /// Host build tools a `source_build` installer needs. Pumas detects and
    /// explains them and never installs them.
    #[serde(default)]
    pub build_tools: Vec<BuildToolRequirement>,
    /// The executable's file name in an install, per operating system.
    #[serde(default)]
    pub entry: BTreeMap<VariantOs, String>,
    /// The arguments that make the installed executable print its version
    /// and exit. An install that declares them replaces the one before it
    /// only once the new executable has started and answered.
    #[serde(default)]
    pub version_args: Vec<String>,
    /// The builds of a Tier 1 Python server an install chooses between,
    /// each from one `python_index` venv source (`worker.launch`).
    #[serde(default)]
    pub builds: Vec<ReleaseBuild>,
}

/// One build of a Tier 1 Python server (ADR 0014, sections 1 and 7).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct ReleaseBuild {
    /// Appended to the upstream tag of an install: `v0.35.0+cpu`.
    pub id: String,
    /// The release source it installs from.
    pub source: String,
    /// The device modes a profile may run it with.
    pub device_modes: Vec<RuntimeDeviceMode>,
    /// The device it computes on (`cuda`, `cpu`).
    pub device: crate::providers::openai_server::BuildDevice,
    /// Libraries from the environment's `lib` directory put in `LD_PRELOAD`.
    #[serde(default)]
    pub preload: Vec<String>,
    /// Architectures it exists for; empty for all its variants cover.
    #[serde(default)]
    pub arch: Vec<VariantArch>,
    /// Programs the host must have for it to run. Checked before an
    /// install downloads anything and before every launch; never installed.
    #[serde(default)]
    pub host_programs: Vec<HostProgramRequirement>,
}

/// A program a Tier 1 build runs that the host owns, such as the CUDA
/// compiler, and where the build's libraries look for it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct HostProgramRequirement {
    /// The program's file name (`nvcc`).
    pub program: String,
    /// What the build uses it for, completing "it ...".
    pub purpose: String,
    /// What the host installs to have it (`the CUDA toolkit`).
    pub provided_by: String,
    /// Variables naming a directory whose `bin` holds it, searched after
    /// `PATH`; each must be one owned runtimes inherit.
    #[serde(default)]
    pub home_variables: Vec<String>,
    /// Absolute directories searched last.
    #[serde(default)]
    pub directories: Vec<String>,
}

/// A host build tool and where its version floor comes from.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct BuildToolRequirement {
    pub tool: BuildTool,
    pub min_version: BuildToolFloor,
}

/// Where a build tool's version floor is read at build time. It is never
/// written in the manifest, so a manifest cannot pin a tool version.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct BuildToolFloor {
    pub from: BuildToolFloorSource,
    pub directive: GoModDirective,
}

/// Host build tools this Pumas knows how to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum BuildTool {
    Go,
}

impl BuildTool {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Go => "go",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub enum BuildToolFloorSource {
    /// The fetched commit's `go.mod`.
    #[serde(rename = "go.mod")]
    GoMod,
}

/// The `go.mod` directive that states the floor. `toolchain` is only the
/// publisher's preference, and reading it as required would act as a pin, so
/// it is not accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum GoModDirective {
    Go,
}

/// How a `git_source` is built.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct SourceBuild {
    pub tool: BuildTool,
    /// The package to build, relative to the repository root (`./cmd/x`).
    pub package: String,
    /// The one module proxy the build may fetch from (an https URL, no
    /// fallback list).
    pub module_proxy: String,
    pub sumdb: SumDb,
}

/// Checksum database use. `off`: every module is checked against the
/// commit's `go.sum` alone, so no undeclared origin is reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SumDb {
    Off,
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
    /// The branch or tag a `git_source` lists at its head and fetches by
    /// commit.
    #[serde(default, rename = "ref")]
    pub git_ref: Option<String>,
    /// How a `git_source` is built.
    #[serde(default)]
    pub build: Option<SourceBuild>,
    /// The package indexes a `python_index` venv resolves from: the first is
    /// pip's index, the rest extra indexes, as the upstream install says.
    #[serde(default)]
    pub indexes: Vec<String>,
    /// URL prefixes a venv's resolved artifacts may come from.
    #[serde(default)]
    pub artifact_origins: Vec<String>,
    /// The name pattern of a `github_release` source's wheel asset, with `*`
    /// and `{arch}`, installed by the `python_index` installer.
    #[serde(default)]
    pub asset: Option<String>,
    /// Whether a venv's dependencies may resolve to pre-releases, as the
    /// upstream install allows.
    #[serde(default)]
    pub allow_prerelease_dependencies: bool,
    /// The file of a `release_binary` source that lists the SHA-256 of
    /// every other file (`SHA256SUMS`): a release asset, or a file under
    /// `baseUrl`.
    #[serde(default)]
    pub checksums: Option<String>,
    /// The https directory a `direct_download` source's files are in, ending
    /// in `/`.
    #[serde(default)]
    pub base_url: Option<String>,
    /// The response header in which a `direct_download` site names the
    /// version it offers.
    #[serde(default)]
    pub version_header: Option<String>,
    /// License and notice files a `direct_download` site offers, kept beside
    /// the installed executable.
    #[serde(default)]
    pub notices: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ReleaseSourceKind {
    PythonIndex,
    GithubRelease,
    /// A repository on github.com, listed at a declared ref and built from
    /// source on the user's machine (a development source, ADR 0017
    /// section 7).
    GitSource,
    /// Ready-made executables on the publisher's own site, always its newest
    /// version, with a checksum file beside them.
    DirectDownload,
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
    /// Build a `git_source` with its declared host build tool.
    SourceBuild,
    /// One executable chosen by the host's variant and installed as it is:
    /// an asset of a `github_release`, checked against the SHA-256 GitHub
    /// publishes for it and against the release's checksum file, or a file of
    /// a `direct_download` site, checked against that site's checksum file.
    ReleaseBinary,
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
    /// Why a `planned` or `out_of_scope` variant is not offered, or what has
    /// not been tested of an `untested` one.
    #[serde(default)]
    pub reason: Option<String>,
    /// The id of the evidence record a `qualified` variant rests on.
    #[serde(default)]
    pub evidence: Option<String>,
    /// The release source this variant installs from.
    #[serde(default)]
    pub source: Option<String>,
    /// The release asset this variant installs, for a `release_binary`
    /// source: upstream's file name for this platform.
    #[serde(default)]
    pub asset: Option<String>,
}

impl Variant {
    /// Whether this variant targets `os` and `arch` (`std::env::consts`).
    pub fn targets(&self, os: &str, arch: &str) -> bool {
        self.os.as_str() == os && self.arch.is_none_or(|declared| declared.as_str() == arch)
    }
}

/// The variant for the host Pumas runs on, if any: the first qualified one
/// that targets it, else the first untested one, else the first that targets
/// it. A plugin lists the
/// variants for one host in the order it prefers them (a release before a
/// source build).
pub fn host_variant(variants: &[Variant]) -> Option<&Variant> {
    variant_for(variants, std::env::consts::OS, std::env::consts::ARCH)
}

/// The variants the host Pumas runs on can install, in the plugin's order,
/// one for each release source. [`host_variant`] is the default; the others
/// are the user's choice.
pub fn host_choices(variants: &[Variant]) -> Vec<&Variant> {
    let mut choices: Vec<&Variant> = Vec::new();
    for variant in variants {
        if variant.targets(std::env::consts::OS, std::env::consts::ARCH)
            && variant.qualification.is_offered()
            && !choices.iter().any(|chosen| chosen.source == variant.source)
        {
            choices.push(variant);
        }
    }
    choices
}

/// [`host_variant`] for `os` and `arch` (`std::env::consts` values).
pub fn variant_for<'a>(variants: &'a [Variant], os: &str, arch: &str) -> Option<&'a Variant> {
    let targeting = || {
        variants
            .iter()
            .filter(move |variant| variant.targets(os, arch))
    };
    let rated =
        |qualification| targeting().find(move |variant| variant.qualification == qualification);
    rated(Qualification::Qualified)
        .or_else(|| rated(Qualification::Untested))
        .or_else(|| targeting().next())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize)]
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
    /// Offered for install and launch with its reason: what has not been
    /// tested on this platform.
    Untested,
    /// Listed with its reason and never chosen; support is planned.
    Planned,
    /// Listed with its reason; not planned.
    OutOfScope,
}

impl Qualification {
    /// Whether Pumas installs and runs the variant.
    pub fn is_offered(self) -> bool {
        matches!(self, Self::Qualified | Self::Untested)
    }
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
    /// How a Tier 1 Python server is launched and probed. Only an
    /// `openai_compatible` adapter has one, and it must.
    #[serde(default)]
    pub launch: Option<WorkerLaunch>,
}

/// A Tier 1 Python server's launch: what differs between such servers.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct WorkerLaunch {
    /// The module the managed environment's interpreter runs.
    pub python_module: String,
    /// Arguments after the module, with `{model_dir}` `{alias}` `{host}`
    /// `{port}`.
    pub args: Vec<String>,
    /// Variables the server always gets: its telemetry off, its hubs offline.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    pub readiness: WorkerReadiness,
    /// The argument bounding the server's memory, computed from what is free
    /// at launch, and the headroom it leaves.
    #[serde(default)]
    pub memory_fraction: Option<WorkerMemoryFraction>,
    /// How the server is told its tool-call parser, and the rules that pick
    /// one from a model's chat template and `config.json`.
    #[serde(default)]
    pub tool_calls: Option<crate::providers::output_parsers::ParserSelection>,
    /// How the server is told its reasoning parser, and the rules that pick
    /// one from a model's chat template and `config.json`.
    #[serde(default)]
    pub reasoning: Option<crate::providers::output_parsers::ParserSelection>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct WorkerReadiness {
    /// Answers HTTP 200 while the server is up.
    pub health: String,
    /// Lists the served alias in `data[].id` once the model is loaded.
    pub models: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct WorkerMemoryFraction {
    /// The argument template, with `{value}`.
    pub args: Vec<String>,
    pub headroom: WorkerHeadroom,
}

impl Eq for WorkerMemoryFraction {}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct WorkerHeadroom {
    pub gpu: HeadroomAmount,
    #[serde(default)]
    pub cpu: Option<HeadroomAmount>,
}

/// Memory left to the rest of the machine: a share of total memory and a
/// byte minimum.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct HeadroomAmount {
    /// A share of the device's total memory, from 0 to 1.
    pub fraction: f64,
    #[serde(default)]
    pub bytes: u64,
}

impl HeadroomAmount {
    fn basis_points(self) -> Option<u32> {
        (self.fraction.is_finite() && (0.0..1.0).contains(&self.fraction))
            .then(|| (self.fraction * 10_000.0).round() as u32)
    }

    fn project(self) -> crate::providers::openai_server::Headroom {
        crate::providers::openai_server::Headroom {
            basis_points: self.basis_points().unwrap_or(0),
            bytes: self.bytes,
        }
    }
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
    /// The key of a gateway endpoint that takes requests for models.
    pub fn of(endpoint: OpenAiGatewayEndpoint) -> Option<Self> {
        [
            Self::Chat,
            Self::Completion,
            Self::Embedding,
            Self::ImageGeneration,
            Self::Systemone,
            Self::Rerank,
        ]
        .into_iter()
        .find(|key| key.gateway_endpoint() == endpoint)
    }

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
    /// Launch options of the runtime's managed presets, which the desktop
    /// offers and each launch turns into the arguments declared here.
    #[serde(default)]
    pub(crate) preset_options: Vec<crate::providers::preset_options::ManifestPresetOption>,
}

impl Default for Placement {
    fn default() -> Self {
        Self {
            device_modes: default_device_modes(),
            controls: BTreeMap::new(),
            preset_options: Vec::new(),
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
    /// The arguments a Tier 1 server takes the control's value in, with
    /// `{value}`.
    #[serde(default)]
    pub args: Vec<String>,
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

impl Presentation {
    /// A plugin with no presentation: sorts last and is disabled.
    fn absent() -> Self {
        Self {
            sidebar_priority: i32::MAX,
            enabled_by_default: false,
            engine_image: None,
            engine_image_dark: None,
        }
    }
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
        self.provider_id
            .clone()
            .unwrap_or_else(|| derived_provider_id(&self.id))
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
            None => Presentation::absent(),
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

        identity_violations(
            Identity {
                id: &self.id,
                derives_provider_id: self.provider_id.is_none(),
                display_name: &self.display_name,
                description: &self.description,
                icon: self.icon.as_deref(),
                license: Some(&self.license),
            },
            &mut fail,
        );
        release_violations(&self.release, &mut fail);
        self.storage_violations(&mut fail);
        variant_violations(&self.variants, &self.release, &mut fail);
        for variant in &self.variants {
            if variant.qualification == Qualification::Untested {
                fail(format!(
                    "variant {:?} is untested, which only a connector's variant may be",
                    variant.id
                ));
            }
        }
        self.worker_violations(&mut fail);
        self.adapter_violations(&mut fail);
        self.placement_violations(&mut fail);
        self.python_server_violations(&mut fail);
        if let Some(legacy) = &self.legacy {
            legacy.violations(&mut fail);
        }

        if let Some(presentation) = &self.presentation {
            for (field, image) in [
                ("engineImage", &presentation.engine_image),
                ("engineImageDark", &presentation.engine_image_dark),
            ] {
                let Some(image) = image else { continue };
                if !is_shipped_image(image) {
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
        adapter_endpoint_violations(&adapter.tasks, &adapter.endpoints, fail);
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
    }

    /// The Tier 1 Python server this manifest declares, when its adapter is
    /// `openai_compatible` and its launch and builds are declared.
    pub fn openai_server_spec(&self) -> Option<crate::providers::openai_server::OpenAiServerSpec> {
        use crate::providers::openai_server as spec;
        if self.adapter.tier != AdapterTier::OpenAiCompatible || self.adapter.custom.is_some() {
            return None;
        }
        let launch = self.worker.launch.as_ref()?;
        let builds = self
            .release
            .builds
            .iter()
            .map(|build| {
                let source = self
                    .release
                    .sources
                    .iter()
                    .find(|source| source.id == build.source)?;
                Some(spec::PythonServerBuild {
                    id: build.id.clone(),
                    device_modes: build.device_modes.clone(),
                    device: build.device,
                    preload: build.preload.clone(),
                    host_programs: build
                        .host_programs
                        .iter()
                        .map(|needed| spec::HostProgram {
                            program: needed.program.clone(),
                            purpose: needed.purpose.clone(),
                            provided_by: needed.provided_by.clone(),
                            home_variables: needed.home_variables.clone(),
                            directories: needed.directories.clone(),
                        })
                        .collect(),
                    arch: build
                        .arch
                        .iter()
                        .map(|arch| arch.as_str().to_string())
                        .collect(),
                    source: spec::PythonServerSource {
                        project: source.project.clone()?,
                        indexes: source.indexes.clone(),
                        artifact_origins: source.artifact_origins.clone(),
                        release_asset: match (source.kind, &source.repo, &source.asset) {
                            (ReleaseSourceKind::GithubRelease, Some(repo), Some(name)) => {
                                Some(spec::ReleaseAssetPattern {
                                    repo: repo.clone(),
                                    name: name.clone(),
                                })
                            }
                            _ => None,
                        },
                        allow_prerelease_dependencies: source.allow_prerelease_dependencies,
                    },
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(spec::OpenAiServerSpec {
            platforms: self
                .variants
                .iter()
                .map(|variant| spec::PlatformSupport {
                    os: variant.os.as_str().to_string(),
                    arch: variant.arch.map(|arch| arch.as_str().to_string()),
                    qualified: variant.qualification == Qualification::Qualified,
                    reason: variant.reason.clone(),
                })
                .collect(),
            launch: spec::OpenAiServerLaunch {
                module: launch.python_module.clone(),
                args: launch.args.clone(),
                context_size_args: self
                    .placement
                    .controls
                    .get(&ServingRequestControl::ContextSize)
                    .map(|control| control.args.clone())
                    .unwrap_or_default(),
                memory_fraction: launch.memory_fraction.as_ref().map(|fraction| {
                    spec::MemoryFraction {
                        args: fraction.args.clone(),
                        gpu: fraction.headroom.gpu.project(),
                        cpu: fraction.headroom.cpu.map(HeadroomAmount::project),
                    }
                }),
                env: launch.env.clone(),
                health_path: launch.readiness.health.clone(),
                models_path: launch.readiness.models.clone(),
                tool_calls: launch.tool_calls.clone(),
                reasoning: launch.reasoning.clone(),
            },
            builds,
        })
    }

    /// The rules of a Tier 1 Python server's launch and builds.
    fn python_server_violations(&self, fail: &mut impl FnMut(String)) {
        use crate::providers::openai_server::{TEMPLATE_PLACEHOLDERS, VALUE_PLACEHOLDER};
        let tier1 =
            self.adapter.tier == AdapterTier::OpenAiCompatible && self.adapter.custom.is_none();
        let Some(launch) = &self.worker.launch else {
            if tier1 {
                fail(
                    "an openai_compatible adapter without a custom module needs worker.launch"
                        .to_string(),
                );
            }
            if !self.release.builds.is_empty() {
                fail("release.builds are only read with worker.launch".to_string());
            }
            for (control, spec) in &self.placement.controls {
                if !spec.args.is_empty() {
                    fail(format!(
                        "placement control {control:?} declares args, which only worker.launch \
                         reads"
                    ));
                }
            }
            return;
        };
        if !tier1 {
            fail(
                "worker.launch is only read by an openai_compatible adapter without a custom \
                 module"
                    .to_string(),
            );
        }
        let template_ok = placeholders_only;
        let module_ok = !launch.python_module.is_empty()
            && launch.python_module.split('.').all(|part| {
                part.chars()
                    .next()
                    .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_')
                    && part
                        .chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
            });
        if !module_ok {
            fail(format!(
                "worker.launch.pythonModule {:?} must be a dotted Python module name",
                launch.python_module
            ));
        }
        for template in &launch.args {
            if !template_ok(template, TEMPLATE_PLACEHOLDERS) {
                fail(format!(
                    "worker.launch argument {template:?} may use only {TEMPLATE_PLACEHOLDERS:?}"
                ));
            }
        }
        for placeholder in ["{model_dir}", "{alias}", "{port}"] {
            if !launch.args.iter().any(|arg| arg.contains(placeholder)) {
                fail(format!("worker.launch.args must pass {placeholder}"));
            }
        }
        for (name, value) in &launch.env {
            let valid = !name.is_empty()
                && name
                    .chars()
                    .all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_')
                && !name.starts_with(|ch: char| ch.is_ascii_digit());
            if !valid || value.contains('\0') {
                fail(format!(
                    "worker.launch.env {name:?} is not a valid variable"
                ));
            }
            // The loader, search paths and Python's own startup stay Pumas's,
            // as do the telemetry and Hub opt-outs every owned child gets.
            if name == "PATH"
                || ["LD_", "DYLD_", "PYTHON"]
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
                || crate::platform::child_environment::third_party_library_environment()
                    .any(|(owned, _)| owned == name)
            {
                fail(format!("worker.launch.env may not set {name}"));
            }
        }
        for (field, path) in [
            ("health", &launch.readiness.health),
            ("models", &launch.readiness.models),
        ] {
            if !is_request_path(path) {
                fail(format!(
                    "worker.launch.readiness.{field} {path:?} must be an absolute URL path"
                ));
            }
        }
        if let Some(fraction) = &launch.memory_fraction {
            if fraction.args.is_empty()
                || !fraction
                    .args
                    .iter()
                    .any(|arg| arg.contains(VALUE_PLACEHOLDER))
                || !fraction
                    .args
                    .iter()
                    .all(|arg| template_ok(arg, &[VALUE_PLACEHOLDER]))
            {
                fail(
                    "worker.launch.memoryFraction.args must pass {value} and nothing else"
                        .to_string(),
                );
            }
            for (class, amount) in [
                ("gpu", Some(fraction.headroom.gpu)),
                ("cpu", fraction.headroom.cpu),
            ] {
                if amount.is_some_and(|amount| amount.basis_points().is_none()) {
                    fail(format!(
                        "worker.launch.memoryFraction.headroom.{class}.fraction must be at least \
                         0 and below 1"
                    ));
                }
            }
        }
        for kind in crate::providers::output_parsers::ParserKind::ALL {
            let parsers = match kind {
                crate::providers::output_parsers::ParserKind::ToolCalls => &launch.tool_calls,
                crate::providers::output_parsers::ParserKind::Reasoning => &launch.reasoning,
            };
            let Some(parsers) = parsers else { continue };
            parsers.violations(kind, fail);
            let option = kind.preset_option_id();
            if self
                .placement
                .preset_options
                .iter()
                .any(|declared| declared.id == option)
            {
                fail(format!(
                    "placement.presetOptions declares {option:?}, which worker.launch.{} \
                     projects to",
                    kind.manifest_field()
                ));
            }
        }
        for (control, spec) in &self.placement.controls {
            let ok = !spec.args.is_empty()
                && spec.args.iter().any(|arg| arg.contains(VALUE_PLACEHOLDER))
                && spec
                    .args
                    .iter()
                    .all(|arg| template_ok(arg, &[VALUE_PLACEHOLDER]));
            if !ok {
                fail(format!(
                    "placement control {control:?} of a Tier 1 server must declare args that \
                     pass {{value}}"
                ));
            }
        }
        if self.release.builds.is_empty() {
            fail("worker.launch needs at least one release.builds entry".to_string());
        }
        let mut ids = BTreeSet::new();
        for build in &self.release.builds {
            let id = &build.id;
            let id_ok = !id.is_empty()
                && id.len() <= 32
                && id
                    .chars()
                    .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit());
            if !id_ok {
                fail(format!(
                    "release build id {id:?} must be lowercase letters and digits"
                ));
            }
            if !ids.insert(id.as_str()) {
                fail(format!("release build {id:?} is declared twice"));
            }
            match self
                .release
                .sources
                .iter()
                .find(|source| source.id == build.source)
            {
                None => fail(format!(
                    "release build {id:?} names source {:?}, which release.sources does not \
                     declare",
                    build.source
                )),
                Some(source) => {
                    if source.installer != InstallerStrategy::PythonIndex || !source.venv {
                        fail(format!(
                            "release build {id:?} needs a python_index venv source"
                        ));
                    }
                    if source.project.is_none() {
                        fail(format!(
                            "release build {id:?} needs a source with a project"
                        ));
                    }
                    if source.indexes.is_empty() || source.artifact_origins.is_empty() {
                        fail(format!(
                            "release build {id:?} needs a source with indexes and \
                             artifactOrigins"
                        ));
                    }
                }
            }
            if build.device_modes.is_empty() {
                fail(format!("release build {id:?} needs device modes"));
            }
            for mode in &build.device_modes {
                if *mode == RuntimeDeviceMode::Auto || !self.placement.device_modes.contains(mode) {
                    fail(format!(
                        "release build {id:?} names device mode {mode:?}, which must be a \
                         placement.deviceModes entry other than auto"
                    ));
                }
            }
            for library in &build.preload {
                if !is_path_component(library) || !library.contains(".so") {
                    fail(format!(
                        "release build {id:?} preload {library:?} must be a shared library's \
                         file name"
                    ));
                }
            }
            for needed in &build.host_programs {
                let program = &needed.program;
                if !is_path_component(program) {
                    fail(format!(
                        "release build {id:?} host program {program:?} must be a file name"
                    ));
                }
                if needed.purpose.trim().is_empty() || needed.provided_by.trim().is_empty() {
                    fail(format!(
                        "release build {id:?} host program {program:?} needs a purpose and \
                         what provides it, for the refusal that names it"
                    ));
                }
                // The server only sees variables owned runtimes inherit, so
                // a home it would not see cannot be where it finds the program.
                for home in &needed.home_variables {
                    if !crate::platform::child_environment::is_inherited_on_every_host(home) {
                        fail(format!(
                            "release build {id:?} host program {program:?} home variable \
                             {home:?} is not one owned runtimes inherit"
                        ));
                    }
                }
                // Validated the same on every host: `/...`, or a drive path
                // such as `C:\...`, wherever the manifest is read.
                for directory in &needed.directories {
                    let bytes = directory.as_bytes();
                    let drive = bytes.len() >= 3
                        && bytes[0].is_ascii_alphabetic()
                        && bytes[1] == b':'
                        && matches!(bytes[2], b'\\' | b'/');
                    if !(directory.starts_with('/') || drive) {
                        fail(format!(
                            "release build {id:?} host program {program:?} directory \
                             {directory:?} must be absolute"
                        ));
                    }
                }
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
        let mut option_ids = Vec::new();
        for option in &self.placement.preset_options {
            if option_ids.contains(&&option.id) {
                fail(format!("preset option {:?} is listed twice", option.id));
            }
            option_ids.push(&option.id);
            option.violations(fail);
            for device_mode in &option.device_modes {
                if !self.placement.device_modes.contains(device_mode) {
                    fail(format!(
                        "preset option {:?} names device mode {device_mode:?}, which \
                         placement.deviceModes does not declare",
                        option.id
                    ));
                }
            }
            for mode in &option.modes {
                if self.mode(mode).is_none() {
                    fail(format!(
                        "preset option {:?} names mode {:?}, which worker.modes does not declare",
                        option.id,
                        mode.as_str()
                    ));
                }
            }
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

/// The identity fields every manifest kind shares.
pub(super) struct Identity<'a> {
    pub id: &'a str,
    pub derives_provider_id: bool,
    pub display_name: &'a str,
    pub description: &'a str,
    pub icon: Option<&'a str>,
    /// A remote provider ships no program, so it has none.
    pub license: Option<&'a License>,
}

pub(super) fn identity_violations(identity: Identity<'_>, fail: &mut impl FnMut(String)) {
    let id = identity.id;
    if !is_app_id(id) {
        fail(format!(
            "id {id:?} must be 1 to 64 characters of lowercase ASCII letters, digits and '-', \
             starting with a letter"
        ));
    } else if identity.derives_provider_id && PluginId::parse(id.replace('-', "_")).is_err() {
        fail(format!("id {id:?} does not derive a valid provider id"));
    }
    for (field, value) in [
        ("displayName", identity.display_name),
        ("description", identity.description),
        (
            "license.spdx",
            identity
                .license
                .map_or("not applicable", |license| license.spdx.as_str()),
        ),
    ] {
        if value.trim().is_empty() {
            fail(format!("{field} must not be empty"));
        }
    }
    if let Some(icon) = identity.icon {
        if !is_app_id(icon) {
            fail(format!(
                "icon {icon:?} must be a generic icon name such as \"cpu\""
            ));
        }
    }
    if identity
        .license
        .is_some_and(|license| !license.source.starts_with("https://"))
    {
        fail("license.source must be an https URL".to_string());
    }
}

/// The rules every kind's adapter shares: tasks are declared once, and each
/// endpoint belongs to one of them.
pub(super) fn adapter_endpoint_violations(
    declared: &[ServingTask],
    endpoints: &BTreeMap<GatewayEndpointKey, String>,
    fail: &mut impl FnMut(String),
) {
    if declared.is_empty() {
        fail("adapter.tasks must declare at least one task".to_string());
    }
    let mut tasks = Vec::new();
    for task in declared {
        if tasks.contains(task) {
            fail(format!("adapter task {task:?} is listed twice"));
        }
        tasks.push(*task);
    }
    for (key, path) in endpoints {
        if !declared.contains(&key.task()) {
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

/// The rules of a plugin's mark: shipped image files, with a one-line credit.
pub(super) fn presentation_mark_violations(
    presentation: &ConnectorPresentation,
    fail: &mut impl FnMut(String),
) {
    for (field, image) in [
        ("image", &presentation.image),
        ("imageDark", &presentation.image_dark),
    ] {
        if let Some(image) = image {
            if !is_shipped_image(image) {
                fail(format!(
                    "presentation.{field} {image:?} must be a shipped file name such as \
                     \"community-tokens-icon.png\""
                ));
            }
        }
    }
    if presentation.image.is_none()
        && (presentation.image_dark.is_some() || presentation.credit.is_some())
    {
        fail("presentation.imageDark and presentation.credit need an image".to_string());
    }
    if let Some(credit) = &presentation.credit {
        if !is_one_line_text(credit) {
            fail(format!(
                "presentation.credit {credit:?} must be one line of text"
            ));
        }
    }
}

/// The provider id an app id derives: `-` becomes `_`.
pub(super) fn derived_provider_id(id: &str) -> PluginId {
    PluginId::parse(id.replace('-', "_"))
        .unwrap_or_else(|_| unreachable!("a validated app id derives a valid provider id"))
}

/// `owner/name` of a repository on github.com.
fn is_github_repo(repo: &str) -> bool {
    let mut parts = repo.split('/');
    let (Some(owner), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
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
}

/// A branch or tag name: no whitespace, control characters, `..`, `~^:?*[\`
/// or leading `-` (which git would read as an option).
fn is_git_ref(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('-')
        && !value.starts_with('/')
        && !value.ends_with('/')
        && !value.ends_with(".lock")
        && !value.contains("..")
        && !value.contains("//")
        && !value.contains("@{")
        && !value
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || "~^:?*[\\".contains(ch))
}

/// A Go package path inside the fetched repository: `./` then plain path
/// components.
fn is_relative_go_package(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("./") else {
        return false;
    };
    rest.is_empty()
        || rest.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && part
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || "-_.".contains(ch))
        })
}

/// One https origin with an optional path: no credentials, query, fragment,
/// whitespace, or `,`/`|` (Go's proxy fallback separators).
fn is_single_https_url(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split('/').next().unwrap_or_default();
    !host.is_empty()
        && !host.contains('@')
        && !value
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || ",|?#".contains(ch))
}

pub(super) fn release_violations(release: &Release, fail: &mut impl FnMut(String)) {
    if release.sources.is_empty() {
        fail("release.sources must name at least one source".to_string());
    }
    let mut ids = BTreeSet::new();
    let mut built_with = BTreeSet::new();
    for source in &release.sources {
        let id = &source.id;
        if !is_app_id(id) {
            fail(format!("release source id {id:?} is not a valid id"));
        }
        if !ids.insert(id.as_str()) {
            fail(format!("release source id {id:?} is declared twice"));
        }
        let git_only = |fail: &mut dyn FnMut(String), kind: &str| {
            if source.git_ref.is_some() {
                fail(format!("{kind} source {id:?} takes no ref"));
            }
            if source.build.is_some() {
                fail(format!("{kind} source {id:?} takes no build"));
            }
        };
        match source.kind {
            ReleaseSourceKind::GithubRelease => {
                if !source.repo.as_deref().is_some_and(is_github_repo) {
                    fail(format!(
                        "github_release source {id:?} needs a repo of the form owner/name"
                    ));
                }
                if source.installer == InstallerStrategy::ReleaseBinary
                    && !source.checksums.as_deref().is_some_and(is_path_component)
                {
                    fail(format!(
                        "github_release source {id:?} installed by release_binary needs the \
                         file name of its checksum asset (checksums)"
                    ));
                }
                // A wheel asset installed into a venv names the project it is.
                if source.project.is_some() && source.installer != InstallerStrategy::PythonIndex {
                    fail(format!("github_release source {id:?} takes no project"));
                }
                if source.installer == InstallerStrategy::PythonIndex
                    && (source.project.is_none() || source.asset.is_none())
                {
                    fail(format!(
                        "github_release source {id:?} installed by python_index needs the \
                         project and the asset pattern of its wheel"
                    ));
                }
                git_only(fail, "github_release");
            }
            ReleaseSourceKind::PythonIndex => {
                if source
                    .project
                    .as_deref()
                    .is_none_or(|project| project.trim().is_empty())
                {
                    fail(format!("python_index source {id:?} needs a project"));
                }
                if source.repo.is_some() {
                    fail(format!("python_index source {id:?} takes no repo"));
                }
                if source.installer != InstallerStrategy::PythonIndex {
                    fail(format!(
                        "python_index source {id:?} must use the python_index installer"
                    ));
                }
                git_only(fail, "python_index");
            }
            ReleaseSourceKind::DirectDownload => {
                // The site's files are named after this one directory, so no
                // other host or path can be reached.
                let directory = source.base_url.as_deref().is_some_and(|base| {
                    is_single_https_url(base)
                        && base.ends_with('/')
                        && url::Url::parse(base).is_ok_and(|parsed| {
                            parsed.as_str() == base
                                && parsed.username().is_empty()
                                && parsed.password().is_none()
                        })
                });
                if !directory {
                    fail(format!(
                        "direct_download source {id:?} needs a baseUrl: one normalized https \
                         URL ending in /"
                    ));
                }
                if source.installer != InstallerStrategy::ReleaseBinary {
                    fail(format!(
                        "direct_download source {id:?} must use the release_binary installer"
                    ));
                }
                if !source.checksums.as_deref().is_some_and(is_path_component) {
                    fail(format!(
                        "direct_download source {id:?} needs the file name of its checksum \
                         file (checksums)"
                    ));
                }
                if source.version_header.as_deref().is_some_and(|header| {
                    header.is_empty()
                        || !header
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || c == '-')
                }) {
                    fail(format!(
                        "direct_download source {id:?} versionHeader must be a header name"
                    ));
                }
                if let Some(notice) = source.notices.iter().find(|name| !is_path_component(name)) {
                    fail(format!(
                        "direct_download source {id:?} notice {notice:?} must be one plain file \
                         name"
                    ));
                }
                if source.repo.is_some() || source.project.is_some() {
                    fail(format!(
                        "direct_download source {id:?} takes no repo or project"
                    ));
                }
                git_only(fail, "direct_download");
            }
            ReleaseSourceKind::GitSource => {
                if !source.repo.as_deref().is_some_and(is_github_repo) {
                    fail(format!(
                        "git_source {id:?} needs a repo of the form owner/name; git sources are \
                         fetched from github.com only"
                    ));
                }
                if source.project.is_some() {
                    fail(format!("git_source {id:?} takes no project"));
                }
                match source.git_ref.as_deref() {
                    None => fail(format!(
                        "git_source {id:?} needs a ref (the branch or tag it is listed at)"
                    )),
                    Some(git_ref) if !is_git_ref(git_ref) => fail(format!(
                        "git_source {id:?} ref {git_ref:?} is not a valid branch or tag name"
                    )),
                    Some(_) => {}
                }
                if source.installer != InstallerStrategy::SourceBuild {
                    fail(format!(
                        "git_source {id:?} must use the source_build installer"
                    ));
                }
                match &source.build {
                    None => fail(format!(
                        "git_source {id:?} needs a build section naming its tool and package"
                    )),
                    Some(build) => {
                        built_with.insert(build.tool);
                        if !is_relative_go_package(&build.package) {
                            fail(format!(
                                "git_source {id:?} build.package {:?} must be a package path \
                                 inside the repository, such as \"./cmd/tool\"",
                                build.package
                            ));
                        }
                        if !is_single_https_url(&build.module_proxy) {
                            fail(format!(
                                "git_source {id:?} build.moduleProxy {:?} must be one https URL \
                                 with no fallback list",
                                build.module_proxy
                            ));
                        }
                    }
                }
            }
        }
        if source.installer == InstallerStrategy::ReleaseBinary
            && !matches!(
                source.kind,
                ReleaseSourceKind::GithubRelease | ReleaseSourceKind::DirectDownload
            )
        {
            fail(format!(
                "source {id:?} uses the release_binary installer, which only installs a \
                 github_release asset or a direct_download file"
            ));
        }
        if source.kind != ReleaseSourceKind::DirectDownload
            && (source.base_url.is_some()
                || source.version_header.is_some()
                || !source.notices.is_empty())
        {
            fail(format!(
                "source {id:?} declares baseUrl, versionHeader or notices, which only a \
                 direct_download source has"
            ));
        }
        if source.checksums.is_some() && source.installer != InstallerStrategy::ReleaseBinary {
            fail(format!(
                "source {id:?} names a checksum asset, which only the release_binary installer \
                 reads"
            ));
        }
        if source.installer == InstallerStrategy::SourceBuild
            && source.kind != ReleaseSourceKind::GitSource
        {
            fail(format!(
                "source {id:?} uses the source_build installer, which only builds a git_source"
            ));
        }
        for (field, urls) in [
            ("indexes", &source.indexes),
            ("artifactOrigins", &source.artifact_origins),
        ] {
            for url in urls {
                if !is_single_https_url(url) {
                    fail(format!(
                        "source {id:?} {field} entry {url:?} must be an https URL"
                    ));
                }
            }
        }
        // An origin is a host and a directory: a wheel URL is checked against
        // it by host and whole path segments, never by text alone.
        for origin in &source.artifact_origins {
            let parsed = url::Url::parse(origin).ok();
            if !origin.ends_with('/')
                || parsed.is_none_or(|parsed| parsed.as_str() != origin.as_str())
            {
                fail(format!(
                    "source {id:?} artifactOrigins entry {origin:?} must be a normalized URL \
                     ending in /"
                ));
            }
        }
        if (!source.indexes.is_empty()
            || !source.artifact_origins.is_empty()
            || source.allow_prerelease_dependencies)
            && !source.venv
        {
            fail(format!(
                "source {id:?} declares how a venv resolves, but builds no venv"
            ));
        }
        if let Some(asset) = &source.asset {
            if source.kind != ReleaseSourceKind::GithubRelease
                || asset.is_empty()
                || asset.contains('/')
                || !asset.ends_with(".whl")
            {
                fail(format!(
                    "source {id:?} asset {asset:?} must be a github_release wheel name pattern"
                ));
            }
        }
        if source.venv && source.installer != InstallerStrategy::PythonIndex {
            fail(format!(
                "source {id:?} sets venv, which only the python_index installer builds"
            ));
        }
    }
    if let Some(consumer) = &release.acquisition_consumer {
        if consumer.trim().is_empty() || consumer.chars().any(char::is_whitespace) {
            fail("release.acquisitionConsumer must be a non-empty name".to_string());
        }
    }
    let mut declared = BTreeSet::new();
    for requirement in &release.build_tools {
        let tool = requirement.tool.as_str();
        if !declared.insert(requirement.tool) {
            fail(format!("release.buildTools declares {tool} twice"));
        }
        if !built_with.contains(&requirement.tool) {
            fail(format!(
                "release.buildTools declares {tool}, which no git_source builds with"
            ));
        }
    }
    for tool in built_with.difference(&declared) {
        fail(format!(
            "a git_source builds with {}, which release.buildTools does not declare",
            tool.as_str()
        ));
    }
    if release
        .version_args
        .iter()
        .any(|arg| arg.is_empty() || arg.chars().any(char::is_control))
    {
        fail("release.versionArgs must be plain arguments".to_string());
    }
    for (os, entry) in &release.entry {
        if !is_path_component(entry) {
            fail(format!(
                "release.entry.{} {entry:?} must be one plain file name",
                os.as_str()
            ));
        }
    }
}

pub(super) fn variant_violations(
    variants: &[Variant],
    release: &Release,
    fail: &mut impl FnMut(String),
) {
    if variants.is_empty() {
        fail("variants must declare at least one platform".to_string());
    }
    let mut ids = BTreeSet::new();
    for variant in variants {
        // Variant ids may hold `_` so they can spell an architecture
        // (`linux-x86_64`).
        let valid = is_app_id(&variant.id.replace('_', "-"));
        if !valid {
            fail(format!("variant id {:?} is not a valid id", variant.id));
        }
        if !ids.insert(variant.id.as_str()) {
            fail(format!("variant id {:?} is declared twice", variant.id));
        }
        if variant.os == VariantOs::Macos && variant.arch == Some(VariantArch::X86_64) {
            fail(format!(
                "variant {:?} targets an Intel Mac; on macOS, plugins run on Apple Silicon only",
                variant.id
            ));
        }
        let source = variant.source.as_ref().and_then(|source| {
            let declared = release
                .sources
                .iter()
                .find(|declared| &declared.id == source);
            if declared.is_none() {
                fail(format!(
                    "variant {:?} names source {source:?}, which release.sources does not declare",
                    variant.id
                ));
            }
            declared
        });
        let installs_asset =
            source.is_some_and(|source| source.installer == InstallerStrategy::ReleaseBinary);
        match (&variant.asset, installs_asset) {
            (Some(asset), true) if is_path_component(asset) => {}
            (Some(asset), true) => fail(format!(
                "variant {:?} asset {asset:?} must be one plain file name",
                variant.id
            )),
            (None, true) => fail(format!(
                "variant {:?} installs from a release_binary source and must name its asset",
                variant.id
            )),
            (Some(_), false) => fail(format!(
                "variant {:?} names an asset, which only a release_binary source installs",
                variant.id
            )),
            (None, false) => {}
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
            Qualification::Untested | Qualification::Planned | Qualification::OutOfScope => {
                if blank(&variant.reason) {
                    fail(format!(
                        "untested, planned or out_of_scope variant {:?} must give its reason",
                        variant.id
                    ));
                }
            }
        }
    }
}

/// Sections of the other kind, each with the reason it is refused. They are
/// named before decoding so the reason says which kind owns them.
fn misplaced_sections(
    kind: PluginKind,
    object: &serde_json::Map<String, serde_json::Value>,
) -> Vec<String> {
    const RUNS_A_PROGRAM: &[&str] = &["license", "release", "variants", "storage"];
    const BACKEND_ONLY: &[&str] = &["worker", "access", "models", "placement"];
    let article = match kind {
        PluginKind::InferenceBackend => "an",
        PluginKind::Connector | PluginKind::RemoteProvider => "a",
    };
    let refused = |sections: &[&str], reason: &str| -> Vec<String> {
        sections
            .iter()
            .filter(|section| object.contains_key(**section))
            .map(|section| {
                format!(
                    "{article} {} manifest takes no `{section}` section; {reason}",
                    kind.as_str()
                )
            })
            .collect()
    };
    let missing = |section: &str, holds: &str| -> Option<String> {
        (!object.contains_key(section)).then(|| {
            format!(
                "{article} {} manifest needs a `{section}` section ({holds})",
                kind.as_str()
            )
        })
    };
    match kind {
        PluginKind::Connector => {
            let mut reasons = refused(BACKEND_ONLY, "it belongs to inference backends");
            reasons.extend(refused(
                &["adapter", "pipeline"],
                "it belongs to inference backends",
            ));
            reasons.extend(refused(&["remote"], "it belongs to remote providers"));
            reasons.extend(missing("connector", "its commands, secrets and events"));
            reasons
        }
        PluginKind::RemoteProvider => {
            let mut reasons = refused(RUNS_A_PROGRAM, "nothing is installed for it");
            reasons.extend(refused(
                BACKEND_ONLY,
                "Pumas launches nothing and holds no files for it",
            ));
            reasons.extend(refused(&["connector"], "it belongs to connectors"));
            reasons.extend(missing("remote", "its origin, model list and prices"));
            reasons
        }
        PluginKind::InferenceBackend => {
            let mut reasons = refused(
                &["connector"],
                "set \"kind\": \"connector\" for a connector",
            );
            reasons.extend(refused(
                &["remote"],
                "set \"kind\": \"remote_provider\" for a remote provider",
            ));
            reasons
        }
    }
}

/// `[a-z][a-z0-9-]*`, at most 64 characters.
/// A file name the desktop ships beside its other plugin marks: an app id
/// with `.svg` or `.png`, never a path.
pub(super) fn is_shipped_image(image: &str) -> bool {
    image
        .strip_suffix(".svg")
        .or_else(|| image.strip_suffix(".png"))
        .is_some_and(is_app_id)
}

pub(super) fn is_app_id(value: &str) -> bool {
    let mut chars = value.chars();
    matches!(chars.next(), Some('a'..='z'))
        && value.len() <= 64
        && chars.all(|ch| matches!(ch, 'a'..='z' | '0'..='9' | '-'))
}

/// A request path for the worker's origin: `/` first, no whitespace or
/// control characters.
pub(super) fn is_request_path(value: &str) -> bool {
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

pub(super) fn is_path_component(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value.len() <= 128
        && !value.contains(['/', '\\', '\0', ':'])
        && value.trim() == value
}

/// Whether `template` holds no placeholder but the `allowed` ones.
pub(crate) fn placeholders_only(template: &str, allowed: &[&str]) -> bool {
    let mut rest = template.to_string();
    for placeholder in allowed {
        rest = rest.replace(placeholder, "");
    }
    !rest.contains('{') && !rest.contains('}')
}

#[cfg(test)]
#[path = "manifest_tests.rs"]
mod tests;
