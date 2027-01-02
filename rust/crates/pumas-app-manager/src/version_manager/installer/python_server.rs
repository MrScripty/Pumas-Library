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
//! The locked wheels download through the shared resumable acquisition
//! Torch's use (each runtime in its own consumer scope), and the install
//! report is checked by the same verifier as Torch's.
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
/// The lock by name, version and hash, which pip installs from the acquired
/// wheels (`--find-links`) instead of downloading them.
const LOCAL_LOCK_FILE: &str = "requirements-local.txt";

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
    /// The install of the lock, with pip downloading its URLs.
    pub install: PlannedCommand,
    /// The install of the lock from acquired wheels; see
    /// [`InstallPlan::install_from_wheels`].
    install_local: PlannedCommand,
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
    /// The wheel's verified local copy, once the shared download holds it:
    /// the resolution then reads it instead of downloading it again.
    pub local: Option<PathBuf>,
}

impl VerifiedWheel {
    /// Where the resolution reads the wheel from: its held local copy as a
    /// `file:` URL, else the publisher's URL.
    fn requirement_url(&self) -> Result<String> {
        match &self.local {
            Some(path) => reqwest::Url::from_file_path(path)
                .map(String::from)
                .map_err(|()| {
                    failed(format!(
                        "the verified wheel {} is not at an absolute path",
                        path.display()
                    ))
                }),
            None => Ok(self.url.clone()),
        }
    }

    /// Whether a resolved `url` is this wheel's held local copy.
    fn is_local_copy(&self, url: &str) -> bool {
        self.local.as_ref().is_some_and(|local| {
            reqwest::Url::parse(url)
                .ok()
                .filter(|url| url.scheme() == "file")
                .and_then(|url| url.to_file_path().ok())
                .is_some_and(|path| &path == local)
        })
    }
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
                format!(
                    "{project} @ {}#sha256={}",
                    wheel.requirement_url()?,
                    wheel.sha256
                )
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
        ]);
        let mut install_local = install.clone();
        install.extend([
            os("--requirement"),
            paths.runtime.join(LOCK_FILE).into_os_string(),
        ]);
        install_local.extend([
            os("--requirement"),
            paths.records().join(LOCAL_LOCK_FILE).into_os_string(),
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
                program: python.clone(),
                args: install,
            },
            install_local: PlannedCommand {
                program: python,
                args: install_local,
            },
        })
    }

    /// The install of the lock from the acquired wheels in `wheels`: pip
    /// reads only those directories, by each wheel's name, version and hash.
    pub(super) fn install_from_wheels(&self, wheels: &[&Path]) -> PlannedCommand {
        let mut command = self.install_local.clone();
        let at = command.args.len() - 2;
        command.args.splice(
            at..at,
            wheels
                .iter()
                .flat_map(|dir| [OsString::from("--find-links"), dir.as_os_str().to_owned()]),
        );
        command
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

    fn local_lock_line(&self) -> String {
        format!(
            "{}=={} --hash=sha256:{}",
            self.name, self.version, self.sha256
        )
    }

    fn source(&self) -> torch::LockedSource<'_> {
        torch::LockedSource {
            name: &self.name,
            version: &self.version,
            url: &self.url,
            sha256: &self.sha256,
        }
    }
}

/// The name of a distribution as the lock and the install report compare it.
fn distribution_name(name: &str) -> String {
    torch::report_distribution_name(name)
}

/// Whether `raw` is a plain https wheel URL under one of `origins`: the same
/// host and port, and a path inside the origin's directory, read from the
/// parsed URL. A URL that parsing would rewrite (dot segments, escapes of
/// them, stray characters) is refused, so what pip fetches is what was
/// checked.
fn from_declared_origin(raw: &str, origins: &[String]) -> bool {
    let Ok(url) = reqwest::Url::parse(raw) else {
        return false;
    };
    torch::plain_https_wheel_url(&url, raw)
        && url.as_str() == raw
        && !raw.to_ascii_lowercase().contains("%2e")
        && origins.iter().any(|origin| {
            reqwest::Url::parse(origin).is_ok_and(|origin| {
                origin.scheme() == url.scheme()
                    && origin.host_str() == url.host_str()
                    && origin.port_or_known_default() == url.port_or_known_default()
                    && origin.path().ends_with('/')
                    && url.path().starts_with(origin.path())
            })
        })
}

/// The public part of a version (`0.35.0` of `0.35.0+cpu`).
fn public_version(version: &str) -> &str {
    version
        .split_once('+')
        .map_or(version, |(public, _)| public)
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
        // The verified release-asset wheel, read from its held local copy,
        // is locked by the publisher's URL it was verified against.
        let url = match wheel {
            Some(wheel) if name == project && wheel.is_local_copy(&url) => wheel.url.clone(),
            _ => url,
        };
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
        if !file.to_ascii_lowercase().ends_with(".whl") {
            return Err(format!("{name} {version} is not a binary wheel ({url})"));
        }
        if !from_declared_origin(&url, &build.source.artifact_origins) {
            return Err(format!(
                "{name} {version} comes from {url}, which is none of the build's declared \
                 origins"
            ));
        }
        if name == project {
            // A release-asset wheel may carry a local version (`0.35.0+cpu`);
            // its URL and SHA-256 below prove it is the verified wheel.
            let chosen = if wheel.is_some() {
                public_version(&version)
            } else {
                version.as_str()
            };
            if chosen != plan.version {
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

/// The lock by name, version and hash, for an install from acquired wheels.
pub(super) fn local_lock_text(artifacts: &[LockedArtifact]) -> String {
    artifacts
        .iter()
        .map(|artifact| artifact.local_lock_line() + "\n")
        .collect()
}

/// Check that the install's report installed exactly the lock, with the
/// verifier Torch installs use; a wheel in `local_files` must come from that
/// acquired file.
pub(super) fn verify_install_report(
    label: &str,
    report: &serde_json::Value,
    lock: &[LockedArtifact],
    local_files: &std::collections::HashMap<String, PathBuf>,
) -> Result<()> {
    torch::verify_locked_install(
        label,
        lock.iter().map(LockedArtifact::source),
        report,
        local_files,
    )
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
        let _attempt = self
            .torch_attempt_lock
            .try_lock()
            .map_err(|_| failed(format!("{} installation already active", self.display_name)))?;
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
        let name = &self.display_name;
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
        // Before anything is downloaded: a build the host cannot run is not
        // installed, and the reason names the program it lacks.
        // The server will see what its launch sets, else what owned
        // runtimes inherit from this process.
        let server_variable = |variable: &str| {
            pumas_library::platform::child_environment::owned_child_variable(
                variable,
                spec.launch.env.get(variable).map(String::as_str),
            )
        };
        if let Some(reason) = build.host_program_refusal(name, server_variable) {
            return Err(failed(reason));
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
        Ok(VerifiedWheel {
            url: selection.download_url().to_owned(),
            sha256: publisher_sha256(&selection)?,
            local: None,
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
        let name = &self.display_name;
        let python_root = self.launcher_root.join("launcher-data/managed-python");
        let minors = super::super::torch_alternatives::managed_torch_candidate_minors(
            &python_root,
            &self.torch_cleanup,
        )
        .await?;
        let pip_cache = super::super::torch_workspace::managed_pip_cache_dir(&self.launcher_root)?;
        let runtime = staging.path().join("runtime");
        let (wheel, held_release) = match wheel {
            Some(wheel) => {
                let (wheel, held) = self
                    .acquire_release_wheel(
                        tag,
                        &build.source.project,
                        wheel,
                        staging,
                        log_path,
                        progress_tx,
                    )
                    .await?;
                (Some(wheel), held)
            }
            None => (None, None),
        };
        let wheel = wheel.as_ref();
        // The held release wheel, by the name the lock gives it.
        let held_already: std::collections::HashMap<String, PathBuf> = wheel
            .and_then(|wheel| wheel.local.clone())
            .map(|file| (distribution_name(&build.source.project), file))
            .into_iter()
            .collect();
        let staged: Result<torch::StagedPythonRuntime> = async {
            for minor in &minors {
                self.check_cancelled()?;
                let interpreter =
                    super::super::torch_alternatives::ensure_managed_torch_interpreter(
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
                    PythonInstallStep::Environment,
                    &format!("Creating managed Python {minor} environment"),
                    progress_tx,
                    Some(staging.clone()),
                )
                .await?;
                let status = self
                    .run_runtime_command_status(
                        plan.resolve.command(),
                        log_path,
                        PythonInstallStep::Resolve,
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
                std::fs::write(runtime.join(LOCK_FILE), lock_text(&lock))
                    .map_err(PumasError::from)?;
                std::fs::write(
                    runtime.join(RESOLUTION_FILE),
                    serde_json::to_vec_pretty(&lock)?,
                )
                .map_err(PumasError::from)?;
                std::fs::write(records.join(LOCAL_LOCK_FILE), local_lock_text(&lock))
                    .map_err(PumasError::from)?;
                let (held, local_files) = self
                    .acquire_locked_wheels(
                        tag,
                        minor,
                        &lock,
                        &held_already,
                        staging,
                        log_path,
                        progress_tx,
                    )
                    .await?;
                let installed = async {
                    let install = match &held {
                        Some(held) => {
                            let mut dirs: Vec<&Path> = held_release
                                .iter()
                                .map(super::torch_wheels::HeldWheels::directory)
                                .collect();
                            dirs.push(held.directory());
                            plan.install_from_wheels(&dirs)
                        }
                        None => plan.install.clone(),
                    };
                    self.run_runtime_command(
                        install.command(),
                        log_path,
                        if held.is_some() {
                            PythonInstallStep::Install
                        } else {
                            PythonInstallStep::DownloadAndInstall
                        },
                        &format!("Installing {name} {version} ({})", build.id),
                        progress_tx,
                        Some(staging.clone()),
                    )
                    .await?;
                    verify_install_report(
                        name,
                        &read_json(&records.join("pip-install.json"))?,
                        &lock,
                        &local_files,
                    )?;
                    let record = RuntimeRecord {
                        app: self.app_id.as_str().to_owned(),
                        tag: tag.to_owned(),
                        build: build.id.clone(),
                        project: plan.project.clone(),
                        version: version.to_owned(),
                        python: minor.clone(),
                        artifacts: lock.clone(),
                    };
                    std::fs::write(
                        runtime.join(RUNTIME_RECORD_FILE),
                        serde_json::to_vec_pretty(&record)?,
                    )
                    .map_err(PumasError::from)?;
                    Ok(torch::StagedPythonRuntime {
                        path: runtime.clone(),
                        python_version: Some(minor.clone()),
                    })
                }
                .await;
                // A failed attempt keeps its verified wheels for the next try; a
                // cancelled one removes them, as Torch's do.
                return match held {
                    Some(held) => {
                        let usage = self.torch_wheel_use(installed.is_ok());
                        settled_result(installed, held.finish(usage).await)
                    }
                    None => installed,
                };
            }
            Err(failed(format!(
                "{name} {version} ({}) resolves for none of the managed Python versions ({}); see \
             the installation log",
                build.id,
                minors.join(", ")
            )))
        }
        .await;
        // The release wheel is held until the outcome is known: kept for the
        // next try when the attempt fails, and removed when it is cancelled,
        // as Torch's wheels are.
        match held_release {
            Some(held) => {
                let usage = self.torch_wheel_use(staged.is_ok());
                settled_result(staged, held.finish(usage).await)
            }
            None => staged,
        }
    }
}

impl VersionInstaller {
    /// Download the locked wheels through the shared resumable acquisition
    /// and hold them for the install, or say in the log why pip downloads
    /// them (as Torch installs do when acquisition cannot serve a set).
    #[allow(clippy::too_many_arguments)]
    async fn acquire_locked_wheels(
        &self,
        tag: &str,
        minor: &str,
        lock: &[LockedArtifact],
        held_already: &std::collections::HashMap<String, PathBuf>,
        staging: &Arc<torch::TorchPendingStage>,
        log_path: &Path,
        progress_tx: &mpsc::Sender<ProgressUpdate>,
    ) -> Result<(
        Option<super::torch_wheels::HeldWheels>,
        std::collections::HashMap<String, PathBuf>,
    )> {
        let mut local_files = std::collections::HashMap::new();
        let acquisition = match self.runtime_wheel_acquisition(staging, log_path) {
            Ok(acquisition) => acquisition,
            Err(reason) => {
                self.note_torch_pip_downloads(log_path, &reason);
                return Ok((None, local_files));
            }
        };
        let wheels = match lock
            .iter()
            .filter(|artifact| !held_already.contains_key(&artifact.name))
            .map(|artifact| {
                super::torch_wheels::LockedWheel::new(
                    &artifact.name,
                    &artifact.url,
                    &artifact.sha256,
                )
            })
            .collect::<std::result::Result<Vec<_>, String>>()
        {
            Ok(wheels) => wheels,
            Err(reason) => {
                self.note_torch_pip_downloads(
                    log_path,
                    &format!("a wheel cannot use it: {reason}"),
                );
                return Ok((None, local_files));
            }
        };
        let name = &self.display_name;
        self.announce_torch_wheel_download(
            progress_tx,
            PythonInstallStep::Wheels,
            &format!("Downloading {} verified {name} wheels", wheels.len()),
        )
        .await;
        let selection = format!(
            "{}|{tag}|python{minor}|{}-{}|wheels",
            self.app_id.as_str(),
            std::env::consts::OS,
            std::env::consts::ARCH
        );
        match acquisition.hold(&selection, wheels.clone(), true).await? {
            Ok(held) => {
                local_files.extend(held_already.clone());
                for wheel in &wheels {
                    local_files.insert(wheel.name.clone(), held.file(wheel));
                }
                Ok((Some(held), local_files))
            }
            Err(reason) => {
                self.note_torch_pip_downloads(
                    log_path,
                    &format!("the wheels cannot use it: {reason}"),
                );
                Ok((None, local_files))
            }
        }
    }
}

impl VersionInstaller {
    /// Download a build's verified release-asset wheel through the shared
    /// resumable acquisition before anything resolves, and hold it, so the
    /// dry run reads that copy instead of fetching the wheel whole without
    /// resume. Without acquisition the wheel resolves from its URL, and the
    /// log says why.
    async fn acquire_release_wheel(
        &self,
        tag: &str,
        project: &str,
        wheel: &VerifiedWheel,
        staging: &Arc<torch::TorchPendingStage>,
        log_path: &Path,
        progress_tx: &mpsc::Sender<ProgressUpdate>,
    ) -> Result<(VerifiedWheel, Option<super::torch_wheels::HeldWheels>)> {
        let acquisition = match self.runtime_wheel_acquisition(staging, log_path) {
            Ok(acquisition) => acquisition,
            Err(reason) => {
                self.note_torch_pip_downloads(log_path, &reason);
                return Ok((wheel.clone(), None));
            }
        };
        let locked = match super::torch_wheels::LockedWheel::new(project, &wheel.url, &wheel.sha256)
        {
            Ok(locked) => locked,
            Err(reason) => {
                self.note_torch_pip_downloads(
                    log_path,
                    &format!("the release wheel cannot use it: {reason}"),
                );
                return Ok((wheel.clone(), None));
            }
        };
        let name = &self.display_name;
        self.announce_torch_wheel_download(
            progress_tx,
            PythonInstallStep::LeadWheel,
            &format!("Downloading the verified {name} release wheel"),
        )
        .await;
        let selection = format!(
            "{}|{tag}|{}-{}|release-wheel",
            self.app_id.as_str(),
            std::env::consts::OS,
            std::env::consts::ARCH
        );
        match acquisition
            .hold(&selection, vec![locked.clone()], false)
            .await?
        {
            Ok(held) => {
                let verified = VerifiedWheel {
                    local: Some(held.file(&locked)),
                    ..wheel.clone()
                };
                Ok((verified, Some(held)))
            }
            Err(reason) => {
                self.note_torch_pip_downloads(
                    log_path,
                    &format!("the release wheel cannot use it: {reason}"),
                );
                Ok((wheel.clone(), None))
            }
        }
    }
}

fn read_json(path: &Path) -> Result<serde_json::Value> {
    let bytes = std::fs::read(path).map_err(|error| PumasError::io_with_path(error, path))?;
    Ok(serde_json::from_slice(&bytes)?)
}

#[cfg(test)]
#[path = "python_server_tests.rs"]
mod tests;
