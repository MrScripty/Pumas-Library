//! Strata's managed install from its official releases (ADR 0012).
//!
//! 1. The release's update feed (`strata-feed.json`) is read and checked
//!    against the SHA-256 GitHub publishes for it.
//! 2. The feed's packages are chosen for this host: the headless Control
//!    package, and for each engine component the newest package that fits
//!    this host's platform, GPU architectures and driver. A component with
//!    no such package is recorded with the reasons.
//! 3. Every chosen package is a release asset of `Niko1221/Strata`. GitHub's
//!    SHA-256 and size for it must equal the feed's. The set is downloaded
//!    through the acquisition pipeline, which verifies each file.
//! 4. Control is unpacked into the version. Each engine package is installed
//!    by Control's own `strata components install-file`, which checks the
//!    package's signature, every file's hash and its fit, test-starts the
//!    engine, and lays it out the way Strata finds it.
//! 5. `STRATA.json` records the release, the feed and every package chosen.

use super::{TorchCleanupTasks, VersionInstaller};
use pumas_library::acquisition::{
    ArtifactFile, ArtifactManifest, ArtifactRevisionEvidence, ArtifactSourceIdentity,
    FileVerificationRequirement, RevisionStrength, Sha256Evidence,
};
use pumas_library::models::GitHubRelease;
use pumas_library::network::GitHubClient;
use pumas_library::sha256::Sha256Digest;
use pumas_library::strata_distribution as strata;
use pumas_library::{PumasError, Result};
use std::fs::File;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

/// Files the install keeps only while it runs, removed before the version is
/// validated.
const INCOMING_DIR: &str = ".strata-incoming";

fn refused(message: impl Into<String>) -> PumasError {
    PumasError::InstallationFailed {
        message: message.into(),
    }
}

/// Everything an install of one release needs.
pub(super) struct StrataDownload {
    pub(super) record: strata::InstallRecord,
    pub(super) manifest: ArtifactManifest,
    /// The packages' download URLs, in manifest order: Control first.
    pub(super) urls: Vec<String>,
}

/// Resolve the download set of a release: read its feed, choose its packages
/// for this host, and check each against GitHub's published digest.
pub(super) async fn download_set(
    release: &GitHubRelease,
    github: &GitHubClient,
) -> Result<StrataDownload> {
    let tag = release.tag_name.as_str();
    let host = tokio::task::spawn_blocking(strata::HostFacts::probe)
        .await
        .map_err(|error| refused(format!("could not read the host GPU facts: {error}")))?;
    if let Some(reason) = strata::host_refusal(&host) {
        return Err(refused(reason));
    }
    let platform = host.platform.unwrap_or_default();
    let feed_name = strata::feed_asset(platform);
    let feed_bytes = github
        .fetch_verified_release_asset(strata::REPO, tag, feed_name, strata::MAX_FEED_BYTES)
        .await?;
    let feed = strata::Feed::parse(&feed_bytes).map_err(refused)?;
    let selection = strata::select(&feed, &host).map_err(refused)?;
    for (component, reasons) in &selection.skipped {
        tracing::info!(%component, ?reasons, "Strata {tag} has no package of this component for this host");
    }
    let feed_sha256 = Sha256Digest::of(&feed_bytes).to_string();
    let packages = std::iter::once((
        selection.control.url.as_str(),
        selection.control.size,
        selection.control.sha256.as_str(),
    ))
    .chain(
        selection
            .engines
            .iter()
            .map(|package| (package.url.as_str(), package.size, package.sha256.as_str())),
    );
    let mut files = Vec::new();
    let mut urls = Vec::new();
    for (url, size, sha256) in packages {
        let (asset_release, name) = strata::release_asset(url, tag).ok_or_else(|| {
            refused(format!(
                "the {tag} feed names {url}, which is not a release asset of {}",
                strata::REPO
            ))
        })?;
        let selected = github
            .resolve_release_asset(strata::REPO, &asset_release, &name)
            .await
            .map_err(|error| {
                refused(format!(
                    "could not verify {name} of Strata {asset_release}: {error}"
                ))
            })?;
        let file = selected.manifest().files().first().ok_or_else(|| {
            refused(format!(
                "GitHub lists no file for {name} of {asset_release}"
            ))
        })?;
        let published = file
            .expected_sha256()
            .map(|digest| digest.value().to_ascii_lowercase());
        if published.as_deref() != Some(sha256.to_ascii_lowercase().as_str())
            || file.expected_size() != Some(size)
        {
            return Err(refused(format!(
                "{name} of Strata {asset_release} is not the package the {tag} feed names: \
                 GitHub publishes {} bytes with SHA-256 {}, the feed {size} bytes with {sha256}",
                file.expected_size()
                    .map_or_else(|| "an unknown size".into(), |size| size.to_string()),
                published.as_deref().unwrap_or("none")
            )));
        }
        files.push(file.clone());
        urls.push(selected.download_url().to_owned());
    }
    let invalid = |error: pumas_library::acquisition::ManifestValidationError| {
        refused(format!("the Strata download set is not valid: {error}"))
    };
    let source = ArtifactSourceIdentity::new(
        "github",
        strata::REPO,
        ArtifactRevisionEvidence::new(
            "strata.update_feed.sha256",
            feed_sha256.clone(),
            RevisionStrength::Weak,
        )
        .map_err(invalid)?,
    )
    .map_err(invalid)?;
    let files = files
        .into_iter()
        .map(|file| {
            let digest = file
                .expected_sha256()
                .map(|digest| Sha256Evidence::new("github.release_asset.digest", digest.value()))
                .transpose()
                .map_err(invalid)?;
            ArtifactFile::new(
                file.logical_path(),
                file.source_key(),
                file.expected_size(),
                digest,
                FileVerificationRequirement::Sha256,
            )
            .map_err(invalid)
        })
        .collect::<Result<Vec<_>>>()?;
    let manifest = ArtifactManifest::new(source, files).map_err(invalid)?;
    Ok(StrataDownload {
        record: strata::InstallRecord {
            release: tag.to_owned(),
            feed_sequence: feed.sequence,
            feed_sha256,
            control_version: selection.control_version,
            control: selection.control,
            engines: selection.engines,
            skipped: selection.skipped,
        },
        manifest,
        urls,
    })
}

/// What an install step needs from the installer.
pub(super) struct InstallContext<'a> {
    /// Told the percentage of the engine packages installed so far and the
    /// one being installed now.
    pub(super) progress: &'a (dyn Fn(f32, &str) + Sync),
    pub(super) cleanup: &'a Arc<TorchCleanupTasks>,
    pub(super) log_path: &'a Path,
    pub(super) cancel: &'a AtomicBool,
    pub(super) shutdown: &'a AtomicBool,
}

/// Install the version into `stage` from the verified packages, Control
/// first. The copies of the engine packages Control reads are removed
/// whether the install succeeds or fails.
pub(super) fn install(
    stage: &Path,
    record: &strata::InstallRecord,
    files: Vec<File>,
    context: &InstallContext<'_>,
) -> Result<()> {
    let incoming = stage.join(INCOMING_DIR);
    let installed = install_in(stage, &incoming, record, files, context);
    let removed = match std::fs::remove_dir_all(&incoming) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(PumasError::io_with_path(error, &incoming))
        }
        _ => Ok(()),
    };
    // An install failure is the reason to report; a removal failure only
    // when the install succeeded.
    installed.and(removed)
}

fn install_in(
    stage: &Path,
    incoming: &Path,
    record: &strata::InstallRecord,
    files: Vec<File>,
    context: &InstallContext<'_>,
) -> Result<()> {
    if files.len() != record.engines.len() + 1 {
        return Err(refused(format!(
            "the Strata download set has {} files for {} packages",
            files.len(),
            record.engines.len() + 1
        )));
    }
    let mut files = files.into_iter();
    let control = files
        .next()
        .ok_or_else(|| refused("the Strata download set has no Control package"))?;
    match record.control.format.as_str() {
        "tar.gz" => VersionInstaller::extract_tarball_from(control, stage)?,
        "zip" => VersionInstaller::extract_zip_from(control, stage)?,
        other => {
            return Err(refused(format!(
                "Strata's Control package is a {other} archive, which this Pumas does not unpack"
            )))
        }
    }
    // Every file an installed version needs, except the install record,
    // which Pumas writes.
    for required in strata::REQUIRED_FILES
        .into_iter()
        .filter(|file| *file != strata::RECORD)
    {
        let path = stage.join(required);
        let regular = std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_file());
        if !regular {
            return Err(refused(format!(
                "Strata's Control package has no {required} as a regular file"
            )));
        }
    }
    let components = stage.join(strata::COMPONENTS_DIR);
    std::fs::create_dir_all(&components)
        .map_err(|error| PumasError::io_with_path(error, &components))?;
    std::fs::create_dir_all(incoming).map_err(|error| PumasError::io_with_path(error, incoming))?;
    // Strata keeps its own state for the install in the incoming folder: no
    // folder of the user's is read or written.
    let home = strata::StrataHome::new(incoming.join("home"));
    let total = record.engines.len().max(1);
    for (index, (package, mut file)) in record.engines.iter().zip(files).enumerate() {
        (context.progress)(
            index as f32 * 100.0 / total as f32,
            &format!(
                "Installing the {} {} ({} of {})",
                package.component(),
                package.version,
                index + 1,
                record.engines.len()
            ),
        );
        let name = package
            .url
            .rsplit('/')
            .next()
            .filter(|name| !name.is_empty())
            .ok_or_else(|| refused(format!("{} has no file name", package.url)))?;
        // Control reads a package by its file name; the verified download is
        // copied to one.
        let copy = incoming.join(name);
        let mut target =
            File::create(&copy).map_err(|error| PumasError::io_with_path(error, &copy))?;
        std::io::copy(&mut file, &mut target)
            .map_err(|error| PumasError::io_with_path(error, &copy))?;
        drop(target);
        let mut command = Command::new(pumas_library::cuda_libraries::join_relative(
            stage,
            strata::LAUNCHER,
        ));
        command
            .args(["components", "install-file"])
            .arg(&copy)
            .arg("--components-dir")
            .arg(&components)
            .args(["--output", "json"])
            .envs(home.environment(stage));
        VersionInstaller::run_owned_install_child(
            command,
            stage,
            &format!("Installing {} {}", package.component(), package.version),
            context.cleanup,
            context.log_path,
            context.cancel,
            context.shutdown,
        )?;
        std::fs::remove_file(&copy).map_err(|error| PumasError::io_with_path(error, &copy))?;
    }
    (context.progress)(100.0, "Installed Strata's engines");
    let record_path = stage.join(strata::RECORD);
    std::fs::write(
        &record_path,
        serde_json::to_vec_pretty(record)
            .map_err(|error| refused(format!("could not write the install record: {error}")))?,
    )
    .map_err(|error| PumasError::io_with_path(error, &record_path))
}

#[cfg(test)]
#[path = "strata_tests.rs"]
mod tests;
