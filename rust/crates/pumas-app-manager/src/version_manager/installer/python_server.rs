//! The managed Python environment of a Tier 1 upstream server (vLLM, SGLang;
//! ADR 0014 sections 4 and 7).
//!
//! One installer serves every such plugin; its manifest's `release.builds`
//! say what differs. Each installed version is its own environment, named by
//! the upstream release and build (`v0.35.0+cuda`), built by the same means
//! as a Torch runtime: a Pumas-managed CPython, `-I -B -m venv`, a pip dry
//! run whose report becomes a SHA-256 hash lock, and a locked install that
//! may fetch nothing else. The server's own release metadata decides every
//! dependency, its Torch included: Pumas writes no version of anything but
//! the release chosen, and the Torch plugin's environments are not touched.
//!
//! The plan of those commands is pure ([`InstallPlan`]), so what an install
//! runs is tested without running it.

use super::*;
use pumas_library::providers::openai_server::{
    split_build_tag, OpenAiServerSpec, PythonServerBuild, RUNTIME_RECORD_FILE,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::ffi::OsString;
use tokio::process::Command;

/// The lock the dry run's report becomes, one hash-locked line per wheel.
pub(super) const LOCK_FILE: &str = "requirements.txt";
/// The validated resolution beside the lock: what was resolved, and from where.
pub(super) const RESOLUTION_FILE: &str = "resolution.json";
/// Where the pip reports and other install records are kept.
const RECORDS_DIR: &str = "install-records";

fn failed(message: impl Into<String>) -> PumasError {
    PumasError::InstallationFailed {
        message: message.into(),
    }
}

/// The version of a stable upstream release tag (`v0.35.0` is `0.35.0`;
/// `v0.4.0.post1` is `0.4.0.post1`): release segments and an optional
/// post-release, never a pre-release, a development release or a tag of
/// another product sharing the repository (`gateway-v0.2.3`).
pub(super) fn stable_release_version(tag: &str) -> Option<&str> {
    let version = tag.strip_prefix('v')?;
    let (release, post) = match version.split_once(".post") {
        Some((release, post)) => (release, Some(post)),
        None => (version, None),
    };
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    let segments: Vec<&str> = release.split('.').collect();
    (segments.len() >= 2
        && segments.len() <= 4
        && segments.iter().all(|segment| digits(segment))
        && post.is_none_or(digits))
    .then_some(version)
}

/// Whether `tag` names an installed version: a stable release and a build
/// id (`v0.35.0+cuda`).
pub(crate) fn is_build_tag(tag: &str) -> bool {
    split_build_tag(tag).is_some_and(|(upstream, build)| {
        stable_release_version(upstream).is_some()
            && build.len() <= 32
            && build
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
    })
}

/// The installable entries of `releases` for a host of `arch`: each stable
/// release once per build that exists there, tagged `<release>+<build>` in
/// the manifest's build order. A build whose wheel is a release asset the
/// release does not publish for `arch` is listed with the reason.
pub(crate) fn installable_releases(
    spec: &OpenAiServerSpec,
    releases: Vec<GitHubRelease>,
    arch: &str,
) -> Vec<GitHubRelease> {
    releases
        .into_iter()
        .filter(|release| {
            !release.is_prerelease() && stable_release_version(&release.tag_name).is_some()
        })
        .flat_map(|release| {
            spec.builds_for_arch(arch)
                .map(|build| {
                    let mut entry = release.clone();
                    entry.tag_name = format!("{}+{}", release.tag_name, build.id);
                    entry.name = format!("{} ({})", release.tag_name, build.id);
                    // pip resolves the size with the dependencies at install.
                    entry.archive_size = None;
                    entry.total_size = None;
                    entry.dependencies_size = None;
                    if let Some(pattern) = &build.source.release_asset {
                        let asset = release
                            .assets
                            .iter()
                            .find(|asset| pattern.matches(&asset.name, arch));
                        match asset {
                            Some(asset) => entry.archive_size = Some(asset.size),
                            None => {
                                entry.unavailable_reason = Some(format!(
                                    "this release publishes no {} wheel for {arch} ({})",
                                    build.id, pattern.name
                                ))
                            }
                        }
                    }
                    entry
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// The paths one install attempt uses, all inside its pending stage except
/// the managed interpreter and the shared pip cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct InstallPaths {
    /// The managed CPython the environment is created from.
    pub interpreter: PathBuf,
    /// The staged runtime directory published as the version directory.
    pub runtime: PathBuf,
    /// pip's download cache, shared with Torch installs.
    pub pip_cache: PathBuf,
}

impl InstallPaths {
    fn venv_python(&self) -> PathBuf {
        pumas_library::platform::paths::venv_python(&self.runtime)
    }

    fn records(&self) -> PathBuf {
        self.runtime.join(RECORDS_DIR)
    }
}

/// What one install attempt runs, in order: create the environment, resolve
/// (a dry run that reports), then install exactly the lock written from that
/// report. Pure: built from the build, the release and the paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct InstallPlan {
    pub project: String,
    /// The exact upstream version installed.
    pub version: String,
    /// The requirement the resolution starts from: the exact release on the
    /// index, or its release-asset wheel by URL with the publisher's SHA-256.
    pub root: String,
    pub venv: PlannedCommand,
    pub resolve: PlannedCommand,
    pub install: PlannedCommand,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PlannedCommand {
    pub program: PathBuf,
    pub args: Vec<OsString>,
}

impl PlannedCommand {
    fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.args).env("PYTHONDONTWRITEBYTECODE", "1");
        command
    }
}

/// The publisher-verified release-asset wheel of a build: its URL and the
/// SHA-256 GitHub reports for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct VerifiedWheel {
    pub url: String,
    pub sha256: String,
}

impl InstallPlan {
    pub(super) fn new(
        build: &PythonServerBuild,
        version: &str,
        wheel: Option<&VerifiedWheel>,
        paths: &InstallPaths,
    ) -> Result<Self> {
        let source = &build.source;
        let project = source.project.clone();
        let root = match (&source.release_asset, wheel) {
            (Some(_), Some(wheel)) => {
                format!("{project} @ {}#sha256={}", wheel.url, wheel.sha256)
            }
            (None, None) => format!("{project}=={version}"),
            (Some(_), None) => {
                return Err(failed(format!(
                    "the {} build installs a release-asset wheel, and none was verified",
                    build.id
                )))
            }
            (None, Some(_)) => {
                return Err(failed(format!(
                    "the {} build installs from its index, not a release asset",
                    build.id
                )))
            }
        };
        let (index, extra) = source
            .indexes
            .split_first()
            .ok_or_else(|| failed(format!("the {} build declares no index", build.id)))?;
        let python = paths.venv_python();
        let os = |value: &str| OsString::from(value);
        let pip = |verb: &str| -> Vec<OsString> {
            ["-I", "-B", "-m", "pip", "--isolated", "--no-input"]
                .into_iter()
                .chain(["--disable-pip-version-check", verb])
                .map(os)
                .chain([os("--cache-dir"), paths.pip_cache.clone().into_os_string()])
                .collect()
        };
        let mut resolve = pip("install");
        resolve.extend(
            ["--dry-run", "--ignore-installed", "--only-binary=:all:"]
                .into_iter()
                .map(os),
        );
        if source.allow_prerelease_dependencies {
            resolve.push(os("--pre"));
        }
        resolve.extend([os("--index-url"), os(index)]);
        for index in extra {
            resolve.extend([os("--extra-index-url"), os(index)]);
        }
        resolve.extend([
            os("--report"),
            paths.records().join("pip-resolution.json").into_os_string(),
            os(&root),
        ]);
        let mut install = pip("install");
        install.extend(
            [
                "--no-deps",
                "--no-index",
                "--require-hashes",
                "--ignore-installed",
                "--only-binary=:all:",
            ]
            .into_iter()
            .map(os),
        );
        install.extend([
            os("--report"),
            paths.records().join("pip-install.json").into_os_string(),
            os("--requirement"),
            paths.runtime.join(LOCK_FILE).into_os_string(),
        ]);
        Ok(Self {
            project,
            version: version.to_owned(),
            root,
            venv: PlannedCommand {
                program: paths.interpreter.clone(),
                args: vec![
                    os("-I"),
                    os("-B"),
                    os("-m"),
                    os("venv"),
                    paths.runtime.join("venv").into_os_string(),
                ],
            },
            resolve: PlannedCommand {
                program: python.clone(),
                args: resolve,
            },
            install: PlannedCommand {
                program: python,
                args: install,
            },
        })
    }
}

/// One resolved wheel of the lock.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct LockedArtifact {
    pub name: String,
    pub version: String,
    pub url: String,
    pub sha256: String,
}

impl LockedArtifact {
    fn lock_line(&self) -> String {
        format!("{} @ {} --hash=sha256:{}", self.name, self.url, self.sha256)
    }
}

/// The normalized name of a distribution (PEP 503).
fn distribution_name(name: &str) -> String {
    super::python_index::normalize_name(name)
}

fn report_entries(
    report: &serde_json::Value,
) -> std::result::Result<&Vec<serde_json::Value>, String> {
    report
        .get("install")
        .and_then(serde_json::Value::as_array)
        .filter(|entries| !entries.is_empty())
        .ok_or_else(|| "the pip report names no resolved artifacts".to_string())
}

/// The hash lock of a dry run's report: every artifact a binary wheel with a
/// SHA-256, from a declared origin, each distribution once, the project at
/// exactly the release chosen and, for a release-asset build, the verified
/// wheel itself. Anything else is refused with the artifact and why.
pub(super) fn lock_from_report(
    report: &serde_json::Value,
    plan: &InstallPlan,
    build: &PythonServerBuild,
    wheel: Option<&VerifiedWheel>,
) -> std::result::Result<Vec<LockedArtifact>, String> {
    let mut artifacts = Vec::new();
    let mut seen = BTreeSet::new();
    let project = distribution_name(&plan.project);
    for entry in report_entries(report)? {
        let name = entry
            .pointer("/metadata/name")
            .and_then(serde_json::Value::as_str)
            .map(distribution_name)
            .filter(|name| {
                !name.is_empty()
                    && name
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"-.".contains(&byte))
            })
            .ok_or("a resolved artifact names no valid distribution")?;
        if !seen.insert(name.clone()) {
            return Err(format!("{name} is resolved twice"));
        }
        let version = entry
            .pointer("/metadata/version")
            .and_then(serde_json::Value::as_str)
            .ok_or(format!("{name} has no resolved version"))?
            .to_owned();
        let url = entry
            .pointer("/download_info/url")
            .and_then(serde_json::Value::as_str)
            .ok_or(format!("{name} has no download URL"))?;
        let url = url.split_once('#').map_or(url, |(url, _)| url).to_owned();
        let sha256 = entry
            .pointer("/download_info/archive_info/hashes/sha256")
            .and_then(serde_json::Value::as_str)
            .filter(|digest| {
                digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
            .ok_or(format!(
                "{name} {version} has no SHA-256 in the resolution ({url})"
            ))?
            .to_ascii_lowercase();
        let file = url.rsplit('/').next().unwrap_or_default();
        if !file.ends_with(".whl") {
            return Err(format!("{name} {version} is not a binary wheel ({url})"));
        }
        if !build
            .source
            .artifact_origins
            .iter()
            .any(|origin| url.starts_with(origin.as_str()))
        {
            return Err(format!(
                "{name} {version} comes from {url}, which is none of the build's declared \
                 origins"
            ));
        }
        if name == project {
            if version != plan.version {
                return Err(format!(
                    "{name} resolved to {version}, not the release chosen ({})",
                    plan.version
                ));
            }
            if let Some(wheel) = wheel {
                if url != wheel.url || sha256 != wheel.sha256.to_ascii_lowercase() {
                    return Err(format!(
                        "{name} resolved to {url}, not the publisher-verified wheel {}",
                        wheel.url
                    ));
                }
            }
        }
        artifacts.push(LockedArtifact {
            name,
            version,
            url,
            sha256,
        });
    }
    if !seen.contains(&project) {
        return Err(format!("the resolution does not install {project}"));
    }
    Ok(artifacts)
}

/// The lock file's text: one hash-locked requirement per line.
pub(super) fn lock_text(artifacts: &[LockedArtifact]) -> String {
    artifacts
        .iter()
        .map(|artifact| artifact.lock_line() + "\n")
        .collect()
}

/// Check that the install's report installed exactly the lock: the same
/// distributions, versions and SHA-256s, nothing more.
pub(super) fn verify_install_report(
    report: &serde_json::Value,
    lock: &[LockedArtifact],
) -> std::result::Result<(), String> {
    let mut installed = BTreeSet::new();
    for entry in report_entries(report)? {
        let name = entry
            .pointer("/metadata/name")
            .and_then(serde_json::Value::as_str)
            .map(distribution_name)
            .ok_or("an installed artifact names no distribution")?;
        let version = entry
            .pointer("/metadata/version")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let sha256 = entry
            .pointer("/download_info/archive_info/hashes/sha256")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_ascii_lowercase();
        let locked = lock
            .iter()
            .find(|artifact| artifact.name == name)
            .ok_or(format!(
                "{name} was installed, and the lock does not name it"
            ))?;
        if locked.version != version || locked.sha256 != sha256 {
            return Err(format!(
                "{name} was installed as {version}, not the locked {}",
                locked.version
            ));
        }
        installed.insert(name);
    }
    if let Some(missing) = lock
        .iter()
        .find(|artifact| !installed.contains(&artifact.name))
    {
        return Err(format!("{} was locked and not installed", missing.name));
    }
    Ok(())
}

/// What an installed version records about itself, written last: an install
/// without it is incomplete.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct RuntimeRecord {
    pub app: String,
    pub tag: String,
    pub build: String,
    pub project: String,
    pub version: String,
    /// The managed CPython minor the environment was created from.
    pub python: String,
    /// What the locked wheels resolved to, the server's Torch included.
    pub artifacts: Vec<LockedArtifact>,
}

impl VersionInstaller {
    /// Install a Tier 1 Python server's build `tag` (`v0.35.0+cuda`).
    pub(super) async fn install_python_server_runtime(
        &self,
        tag: &str,
        release: &GitHubRelease,
        progress_tx: mpsc::Sender<ProgressUpdate>,
    ) -> Result<()> {
        let _attempt = self.torch_attempt_lock.try_lock().map_err(|_| {
            failed(format!(
                "{} installation already active",
                torch::runtime_label(self.app_id)
            ))
        })?;
        self.torch_control.start();
        let result = self
            .install_python_server_runtime_inner(tag, release, progress_tx)
            .await;
        self.torch_control.finish();
        result
    }

    async fn install_python_server_runtime_inner(
        &self,
        tag: &str,
        release: &GitHubRelease,
        progress_tx: mpsc::Sender<ProgressUpdate>,
    ) -> Result<()> {
        let name = torch::runtime_label(self.app_id);
        let spec = self
            .python_server
            .clone()
            .ok_or_else(|| failed(format!("{name} has no plugin manifest in this Pumas")))?;
        let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
        if let Some(reason) = spec.host_refusal(name, os, arch) {
            return Err(PumasError::UnsupportedPlatform { reason });
        }
        if tag != release.tag_name || !is_build_tag(tag) {
            return Err(failed(format!(
                "{tag:?} is not an installable {name} build of a stable release"
            )));
        }
        let (upstream, _) = split_build_tag(tag).ok_or_else(|| failed("Invalid build tag"))?;
        let version = stable_release_version(upstream)
            .ok_or_else(|| failed("Invalid release tag"))?
            .to_owned();
        let build = spec
            .build_of_tag(tag)
            .filter(|build| build.targets_arch(arch))
            .ok_or_else(|| failed(format!("{name} has no build {tag:?} for {arch}")))?
            .clone();
        if let Some(reason) = &release.unavailable_reason {
            return Err(failed(reason.clone()));
        }
        let wheel = match &build.source.release_asset {
            Some(pattern) => Some(
                self.verified_release_wheel(pattern, upstream, release, arch)
                    .await?,
            ),
            None => None,
        };
        self.install_staged_python_runtime(
            tag,
            release,
            progress_tx,
            Ok(()),
            async |staging, log_path, progress_tx| {
                self.stage_python_server(
                    tag,
                    &build,
                    &version,
                    wheel.as_ref(),
                    staging,
                    log_path,
                    progress_tx,
                )
                .await
            },
        )
        .await
    }

    /// The release-asset wheel of a build, with the SHA-256 GitHub publishes
    /// for it in a fresh API response; a cached listing cannot authorize it.
    async fn verified_release_wheel(
        &self,
        pattern: &pumas_library::providers::openai_server::ReleaseAssetPattern,
        upstream: &str,
        release: &GitHubRelease,
        arch: &str,
    ) -> Result<VerifiedWheel> {
        let asset = release
            .assets
            .iter()
            .find(|asset| pattern.matches(&asset.name, arch))
            .ok_or_else(|| {
                failed(format!(
                    "release {upstream} publishes no wheel matching {}",
                    pattern.name
                ))
            })?;
        let github = self
            .github_client
            .as_ref()
            .ok_or_else(|| failed("release-asset wheels need the shared GitHub client"))?;
        let selection = github
            .resolve_release_asset(&pattern.repo, upstream, &asset.name)
            .await
            .map_err(|error| failed(format!("Could not verify {}: {error}", asset.name)))?;
        let expected = ExpectedArchive::from_selection(&selection)?;
        Ok(VerifiedWheel {
            url: selection.download_url().to_owned(),
            sha256: expected.sha256,
        })
    }

    /// Build the environment in `staging`, trying the managed CPython minors
    /// newest first: a release supports the minors its wheels declare, and a
    /// minor whose resolution fails is replaced by the next.
    #[allow(clippy::too_many_arguments)]
    async fn stage_python_server(
        &self,
        tag: &str,
        build: &PythonServerBuild,
        version: &str,
        wheel: Option<&VerifiedWheel>,
        staging: &Arc<torch::TorchPendingStage>,
        log_path: &Path,
        progress_tx: &mpsc::Sender<ProgressUpdate>,
    ) -> Result<torch::StagedPythonRuntime> {
        let name = torch::runtime_label(self.app_id);
        let python_root = self.launcher_root.join("launcher-data/managed-python");
        let minors = super::super::torch_alternatives::managed_torch_candidate_minors(
            &python_root,
            &self.torch_cleanup,
        )
        .await?;
        let pip_cache = super::super::torch_workspace::managed_pip_cache_dir(&self.launcher_root)?;
        let runtime = staging.path().join("runtime");
        for minor in &minors {
            self.check_cancelled()?;
            let interpreter = super::super::torch_alternatives::ensure_managed_torch_interpreter(
                &python_root,
                &self.torch_cleanup,
                minor,
            )
            .await?;
            let paths = InstallPaths {
                interpreter: interpreter.executable.clone(),
                runtime: runtime.clone(),
                pip_cache: pip_cache.clone(),
            };
            let plan = InstallPlan::new(build, version, wheel, &paths)?;
            let records = paths.records();
            let created = records.clone();
            torch::spawn_blocking_with_stage(staging.clone(), move || {
                std::fs::create_dir_all(created).map_err(PumasError::from)
            })
            .await
            .map_err(|error| failed(format!("Runtime staging task failed: {error}")))??;
            self.run_runtime_command(
                plan.venv.command(),
                log_path,
                &format!("Creating managed Python {minor} environment"),
                progress_tx,
                Some(staging.clone()),
            )
            .await?;
            let status = self
                .run_runtime_command_status(
                    plan.resolve.command(),
                    log_path,
                    &format!(
                        "Resolving {name} {version} ({}) for Python {minor}",
                        build.id
                    ),
                    progress_tx,
                    Some(staging.clone()),
                )
                .await?;
            if !status.success() {
                info!("{name} {version} does not resolve for Python {minor} ({status})");
                let retry = runtime.clone();
                torch::spawn_blocking_with_stage(staging.clone(), move || {
                    std::fs::remove_dir_all(retry)
                })
                .await
                .map_err(|error| failed(format!("Retry cleanup task failed: {error}")))?
                .map_err(PumasError::from)?;
                continue;
            }
            let report = read_json(&records.join("pip-resolution.json"))?;
            let lock = lock_from_report(&report, &plan, build, wheel).map_err(|reason| {
                failed(format!("{name} {version} resolution refused: {reason}"))
            })?;
            std::fs::write(runtime.join(LOCK_FILE), lock_text(&lock)).map_err(PumasError::from)?;
            std::fs::write(
                runtime.join(RESOLUTION_FILE),
                serde_json::to_vec_pretty(&lock)?,
            )
            .map_err(PumasError::from)?;
            self.run_runtime_command(
                plan.install.command(),
                log_path,
                &format!("Installing {name} {version} ({})", build.id),
                progress_tx,
                Some(staging.clone()),
            )
            .await?;
            verify_install_report(&read_json(&records.join("pip-install.json"))?, &lock)
                .map_err(|reason| failed(format!("{name} {version} install refused: {reason}")))?;
            let record = RuntimeRecord {
                app: self.app_id.as_str().to_owned(),
                tag: tag.to_owned(),
                build: build.id.clone(),
                project: plan.project.clone(),
                version: version.to_owned(),
                python: minor.clone(),
                artifacts: lock,
            };
            std::fs::write(
                runtime.join(RUNTIME_RECORD_FILE),
                serde_json::to_vec_pretty(&record)?,
            )
            .map_err(PumasError::from)?;
            return Ok(torch::StagedPythonRuntime {
                path: runtime,
                python_version: Some(minor.clone()),
            });
        }
        Err(failed(format!(
            "{name} {version} ({}) resolves for none of the managed Python versions ({}); see \
             the installation log",
            build.id,
            minors.join(", ")
        )))
    }
}

fn read_json(path: &Path) -> Result<serde_json::Value> {
    let bytes = std::fs::read(path).map_err(|error| PumasError::io_with_path(error, path))?;
    Ok(serde_json::from_slice(&bytes)?)
}

#[cfg(test)]
#[path = "python_server_tests.rs"]
mod tests;
