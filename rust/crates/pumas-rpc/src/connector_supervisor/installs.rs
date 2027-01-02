//! Which source a connector installs from on this host, and how.

use crate::contract::ConnectorBuild;
use pumas_app_manager::release_binary::{self, direct::DirectDownloadSpec, ReleaseBinarySpec};
use pumas_app_manager::source_build::{BuildStage, GoSourceSpec, SourceBuildReceipt};
use pumas_library::plugins::connector::ConnectorManifest;
use pumas_library::plugins::manifest::{
    host_choices, host_variant, InstallerStrategy, Qualification, ReleaseSource, ReleaseSourceKind,
    Variant,
};

/// The installer of one source, ready to run.
#[derive(Debug)]
pub(super) enum Installer {
    Build(GoSourceSpec),
    Release(ReleaseBinarySpec),
    Download(DirectDownloadSpec),
}

impl Installer {
    /// The receipt's name for this kind of source.
    pub(super) fn kind(&self) -> &'static str {
        match self {
            Self::Build(_) => "development",
            Self::Release(_) => "release",
            Self::Download(_) => "download",
        }
    }

    /// The stages an install goes through.
    pub(super) fn stages(&self) -> &'static [BuildStage] {
        match self {
            Self::Build(_) => &BuildStage::ALL,
            Self::Release(_) | Self::Download(_) => &release_binary::STAGES,
        }
    }
}

/// A variant of this host with its source and installer.
#[derive(Debug)]
pub(super) struct Choice<'a> {
    pub(super) variant: &'a Variant,
    pub(super) source: &'a ReleaseSource,
    pub(super) installer: Installer,
}

/// The install of `source` on this host, or of the default one.
pub(super) fn choose<'a>(
    manifest: &'a ConnectorManifest,
    source: Option<&str>,
) -> Result<Choice<'a>, String> {
    let variant = match source {
        None => host_variant(&manifest.variants).ok_or_else(|| {
            format!(
                "{} has no variant for this host ({} {})",
                manifest.display_name,
                std::env::consts::OS,
                std::env::consts::ARCH
            )
        })?,
        Some(id) => {
            let choices = host_choices(&manifest.variants);
            let named = |variant: &&&Variant| variant.source.as_deref() == Some(id);
            *choices.iter().find(named).ok_or_else(|| {
                let sources: Vec<&str> = choices
                    .iter()
                    .filter_map(|variant| variant.source.as_deref())
                    .collect();
                format!(
                    "{} cannot be installed from {id:?} here; its sources are: {}",
                    manifest.display_name,
                    if sources.is_empty() {
                        "none".to_owned()
                    } else {
                        sources.join(", ")
                    }
                )
            })?
        }
    };
    if variant.qualification == Qualification::OutOfScope {
        return Err(variant
            .reason
            .clone()
            .unwrap_or_else(|| "this host is out of scope".into()));
    }
    let release = &manifest.release;
    let source = variant
        .source
        .as_ref()
        .and_then(|id| release.sources.iter().find(|source| &source.id == id))
        .ok_or_else(|| format!("variant {} names no release source", variant.id))?;
    let entry = release
        .entry
        .get(&variant.os)
        .ok_or_else(|| format!("the manifest names no executable for {}", variant.id))?;
    let installer = match (source.installer, source.kind) {
        (InstallerStrategy::ReleaseBinary, ReleaseSourceKind::DirectDownload) => {
            Installer::Download(DirectDownloadSpec::from_variant(
                release, source, variant, entry,
            )?)
        }
        (InstallerStrategy::ReleaseBinary, _) => Installer::Release(
            ReleaseBinarySpec::from_variant(release, source, variant, entry)?,
        ),
        _ => Installer::Build(GoSourceSpec::from_source(release, source, entry)?),
    };
    Ok(Choice {
        variant,
        source,
        installer,
    })
}

/// What the status shows of an install.
pub(super) fn build(receipt: &SourceBuildReceipt) -> ConnectorBuild {
    ConnectorBuild {
        source: receipt.source.clone(),
        label: label(receipt),
        sha256: receipt.sha256.clone(),
        built_at: receipt.built_at.clone(),
    }
}

/// The version the program answered, or its commit and ref when Pumas never
/// asked it. A build names its commit as well: its version is only the one
/// its source was working towards.
pub(super) fn label(receipt: &SourceBuildReceipt) -> String {
    let commit: String = receipt.commit.chars().take(7).collect();
    match &receipt.version {
        Some(version) if receipt.source == "development" => {
            format!("{version}, built from {} {commit}", receipt.git_ref)
        }
        Some(version) => version.clone(),
        None => format!("{commit} ({})", receipt.git_ref),
    }
}
