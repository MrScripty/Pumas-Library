//! The `release_binary` installer: a connector's ready-made executable, from
//! a published GitHub release or, with [`direct`], from the publisher's own
//! download site.
//!
//! A release is listed with Pumas's shared GitHub client (its cache and
//! offline fallback), the host variant's asset is downloaded and checked
//! against the SHA-256 GitHub publishes for it, and then each
//! [`ReleaseCheck`] the source declares runs (the release's checksum file
//! today; an attestation check can join it). Both use the receipt and layout
//! source builds use, so the connector runs any of them the same way.

pub mod direct;

use crate::executable_installs::{hex_lower, publish, NewInstall};
use crate::source_build::{self, BuildStage, SourceBuildError, SourceBuildReceipt};
use pumas_library::models::GitHubRelease;
use pumas_library::network::GitHubClient;
use pumas_library::plugins::manifest::{
    InstallerStrategy, Release, ReleaseSource, ReleaseSourceKind, Variant,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// The stages a release install runs, in order.
pub const STAGES: [BuildStage; 3] = [
    BuildStage::ResolveRef,
    BuildStage::Fetch,
    BuildStage::Install,
];

/// What a `release_binary` install of one variant needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseBinarySpec {
    /// `owner/name` on github.com.
    pub repo: String,
    /// The release asset this variant installs.
    pub asset: String,
    /// The executable's file name in the install.
    pub entry: String,
    /// The checks a downloaded asset must pass besides GitHub's SHA-256.
    pub checks: Vec<ReleaseCheck>,
    /// Makes the installed executable print its version.
    pub version_args: Vec<String>,
}

impl ReleaseBinarySpec {
    /// The spec of `variant`, which installs from `source`.
    pub fn from_variant(
        release: &Release,
        source: &ReleaseSource,
        variant: &Variant,
        entry: &str,
    ) -> Result<Self, String> {
        if source.kind != ReleaseSourceKind::GithubRelease
            || source.installer != InstallerStrategy::ReleaseBinary
        {
            return Err(format!(
                "source {} is not a github_release installed by release_binary",
                source.id
            ));
        }
        let repo = source
            .repo
            .clone()
            .ok_or_else(|| format!("source {} names no repository", source.id))?;
        let asset = variant
            .asset
            .clone()
            .ok_or_else(|| format!("variant {} names no release asset", variant.id))?;
        let checks = source
            .checksums
            .iter()
            .map(|name| ReleaseCheck::ChecksumFile { name: name.clone() })
            .collect();
        Ok(Self {
            repo,
            asset,
            entry: entry.to_owned(),
            checks,
            version_args: release.version_args.clone(),
        })
    }

    /// The release assets the checks read.
    fn check_assets(&self) -> Vec<&str> {
        self.checks.iter().map(ReleaseCheck::asset).collect()
    }
}

/// A check a downloaded asset must pass before it is installed, besides the
/// SHA-256 GitHub publishes for it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ReleaseCheck {
    /// The release's checksum file (`sha256sum` output, as upstream's
    /// release script checks it) lists the asset with its SHA-256.
    ChecksumFile { name: String },
}

impl ReleaseCheck {
    /// The release asset the check reads.
    fn asset(&self) -> &str {
        match self {
            Self::ChecksumFile { name } => name,
        }
    }

    /// Check `asset`, whose SHA-256 is `sha256`, against `file`, the content
    /// of [`Self::asset`].
    fn check(&self, asset: &str, sha256: &str, file: &[u8]) -> Result<(), String> {
        match self {
            Self::ChecksumFile { name } => {
                let sums = parse_checksums(name, file)?;
                match sums.get(asset) {
                    Some(listed) if listed == sha256 => Ok(()),
                    Some(listed) => Err(format!(
                        "{asset} has SHA-256 {sha256}, but {name} lists {listed}; it was not installed"
                    )),
                    None => Err(format!("{name} does not list {asset}, so it cannot be checked")),
                }
            }
        }
    }
}

/// Parse a checksum file: each line a lowercase SHA-256, a space, a space or
/// `*`, and a bare file name. Any other line, or a name listed twice, refuses
/// the whole file.
pub fn parse_checksums(name: &str, file: &[u8]) -> Result<BTreeMap<String, String>, String> {
    let text = std::str::from_utf8(file).map_err(|_| format!("{name} is not text"))?;
    let mut sums = BTreeMap::new();
    for (index, line) in text.lines().enumerate() {
        let malformed = || {
            format!(
                "line {} of {name} is not a SHA-256 and a file name",
                index + 1
            )
        };
        let (digest, rest) = line.split_at_checked(64).ok_or_else(malformed)?;
        let file_name = rest
            .strip_prefix("  ")
            .or_else(|| rest.strip_prefix(" *"))
            .ok_or_else(malformed)?;
        let plain = file_name
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_alphanumeric())
            && file_name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
        if !digest
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
            || !plain
        {
            return Err(malformed());
        }
        if sums
            .insert(file_name.to_owned(), digest.to_owned())
            .is_some()
        {
            return Err(format!("{name} lists {file_name} twice"));
        }
    }
    if sums.is_empty() {
        return Err(format!("{name} lists no file"));
    }
    Ok(sums)
}

/// Why `release` cannot be installed for `spec`, or `None` when it can.
pub fn unavailable_reason(release: &GitHubRelease, spec: &ReleaseBinarySpec) -> Option<String> {
    let missing: Vec<&str> = std::iter::once(spec.asset.as_str())
        .chain(spec.check_assets())
        .filter(|name| !release.assets.iter().any(|asset| asset.name == *name))
        .collect();
    (!missing.is_empty()).then(|| {
        format!(
            "release {} publishes no {}",
            release.tag_name,
            missing.join(" or ")
        )
    })
}

/// The release an install chooses when none is named: the newest full
/// release that installs here, else the newest prerelease that does.
/// GitHub lists releases newest first.
pub fn default_release<'a>(
    releases: &'a [GitHubRelease],
    spec: &ReleaseBinarySpec,
) -> Option<&'a GitHubRelease> {
    let installable = || {
        releases
            .iter()
            .filter(|release| unavailable_reason(release, spec).is_none())
    };
    installable()
        .find(|release| !release.prerelease)
        .or_else(|| installable().next())
}

fn fail(stage: BuildStage, reason: impl Into<String>) -> SourceBuildError {
    SourceBuildError {
        stage,
        reason: reason.into(),
    }
}

/// Install release `tag` of `spec`, or [`default_release`] when `tag` is
/// `None`, under `install_root`. `scratch` is a directory this install owns;
/// it is removed afterwards. `cancel` is checked between stages; `progress`
/// hears each of [`STAGES`] as it starts.
pub async fn install(
    github: &GitHubClient,
    spec: &ReleaseBinarySpec,
    tag: Option<&str>,
    install_root: &Path,
    scratch: &Path,
    cancel: &AtomicBool,
    mut progress: impl FnMut(BuildStage),
) -> Result<SourceBuildReceipt, SourceBuildError> {
    let check = |stage| {
        if cancel.load(Ordering::SeqCst) {
            Err(fail(stage, "the install was cancelled"))
        } else {
            Ok(())
        }
    };
    let resolve = |reason: String| fail(BuildStage::ResolveRef, reason);
    progress(BuildStage::ResolveRef);
    let mut releases = github
        .get_releases(&spec.repo, false)
        .await
        .map_err(|error| {
            resolve(format!(
                "the releases of {} cannot be listed: {error}",
                spec.repo
            ))
        })?;
    if tag.is_some_and(|tag| !releases.iter().any(|release| release.tag_name == tag)) {
        // A release published since the listing was cached.
        releases = github
            .get_releases(&spec.repo, true)
            .await
            .map_err(|error| {
                resolve(format!(
                    "the releases of {} cannot be listed: {error}",
                    spec.repo
                ))
            })?;
    }
    let tagged;
    let release = match tag {
        Some(tag) => match releases.iter().find(|release| release.tag_name == tag) {
            Some(release) => release,
            // Older than the listing reaches.
            None => {
                tagged = github
                    .fetch_release_by_tag(&spec.repo, tag)
                    .await
                    .map_err(|error| {
                        resolve(format!(
                            "release {tag} of {} cannot be read: {error}",
                            spec.repo
                        ))
                    })?
                    .ok_or_else(|| resolve(format!("{} has no release {tag}", spec.repo)))?;
                &tagged
            }
        },
        None if releases.is_empty() => {
            return Err(resolve(format!(
                "{} has published no release yet",
                spec.repo
            )));
        }
        None => default_release(&releases, spec).ok_or_else(|| {
            resolve(format!(
                "no release of {} publishes {} with its checks",
                spec.repo, spec.asset
            ))
        })?,
    };
    if let Some(reason) = unavailable_reason(release, spec) {
        return Err(resolve(reason));
    }
    let tag = release.tag_name.clone();
    let commit = github
        .tag_commit(&spec.repo, &tag)
        .await
        .map_err(|error| resolve(format!("the commit of {tag} cannot be read: {error}")))?
        .ok_or_else(|| resolve(format!("{} has no tag {tag}", spec.repo)))?;
    if let Ok(Some(current)) = source_build::installed(install_root) {
        if current.source == "release"
            && current.repo == spec.repo
            && current.asset.as_deref() == Some(spec.asset.as_str())
            && current.git_ref == tag
            && current.commit == commit
        {
            return Ok(current);
        }
    }

    check(BuildStage::Fetch)?;
    progress(BuildStage::Fetch);
    let fetch = |name: String| {
        let size = release
            .assets
            .iter()
            .find(|asset| asset.name == name)
            .map(|asset| asset.size);
        let tag = tag.clone();
        async move {
            // unavailable_reason found every asset this reads.
            let size =
                size.ok_or_else(|| fail(BuildStage::Fetch, format!("{tag} has no {name}")))?;
            github
                .fetch_verified_release_asset(&spec.repo, &tag, &name, size)
                .await
                .map_err(|error| fail(BuildStage::Fetch, error.to_string()))
        }
    };
    let binary = fetch(spec.asset.clone()).await?;
    let sha256 = hex_lower(&Sha256::digest(&binary));
    for release_check in &spec.checks {
        check(BuildStage::Fetch)?;
        let file = fetch(release_check.asset().to_owned()).await?;
        release_check
            .check(&spec.asset, &sha256, &file)
            .map_err(|reason| fail(BuildStage::Fetch, reason))?;
    }

    check(BuildStage::Install)?;
    progress(BuildStage::Install);
    let io =
        |error: std::io::Error| fail(BuildStage::Install, format!("the install failed: {error}"));
    let _ = std::fs::remove_dir_all(scratch);
    std::fs::create_dir_all(scratch).map_err(io)?;
    let downloaded = scratch.join(&spec.asset);
    let result = match std::fs::write(&downloaded, &binary) {
        Ok(()) => {
            let new = NewInstall {
                install_root: install_root.to_owned(),
                id: sha256.clone(),
                entry: spec.entry.clone(),
                from: downloaded,
                expected: Some(sha256),
                version_args: spec.version_args.clone(),
                notices: Vec::new(),
            };
            let (repo, asset) = (spec.repo.clone(), spec.asset.clone());
            publish_blocking(new, cancel, move |staged| SourceBuildReceipt {
                source: "release".into(),
                repo,
                git_ref: tag,
                commit,
                go_version: String::new(),
                go_mod_go: None,
                asset: Some(asset),
                url: None,
                version: staged.version,
                sha256: staged.sha256,
                built_at: chrono::Utc::now().to_rfc3339(),
                executable: staged.executable,
            })
            .await
        }
        Err(error) => Err(io(error)),
    };
    let _ = std::fs::remove_dir_all(scratch);
    result
}

/// [`publish`] off the async runtime: it hashes the executable and runs it.
/// `cancel`, or dropping this, ends the program it runs.
async fn publish_blocking(
    new: NewInstall,
    cancel: &AtomicBool,
    receipt: impl FnOnce(crate::executable_installs::Staged) -> SourceBuildReceipt + Send + 'static,
) -> Result<SourceBuildReceipt, SourceBuildError> {
    struct StopOnDrop(Arc<AtomicBool>);
    impl Drop for StopOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let stop = StopOnDrop(Arc::default());
    let stopped = stop.0.clone();
    let mut task = tokio::task::spawn_blocking(move || publish(&new, &stopped, receipt));
    let result = loop {
        tokio::select! {
            result = &mut task => break result,
            () = tokio::time::sleep(std::time::Duration::from_millis(50)) => {
                if cancel.load(Ordering::SeqCst) {
                    stop.0.store(true, Ordering::SeqCst);
                }
            }
        }
    };
    result
        .map_err(|error| format!("the install task ended: {error}"))
        .and_then(|result| result)
        .map_err(|reason| fail(BuildStage::Install, reason))
}

#[cfg(test)]
#[path = "release_binary_tests.rs"]
mod tests;
