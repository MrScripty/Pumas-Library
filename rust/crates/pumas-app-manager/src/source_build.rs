//! The `source_build` installer for a Go `git_source` (ADR 0017 section 7).
//!
//! A development source is built on the user's machine from a declared ref
//! of a github.com repository:
//!
//! 1. The ref is listed at its head (`git ls-remote`) and resolved to one
//!    commit. A new head is a new install; nothing is pinned.
//! 2. Exactly that commit is fetched into a scratch directory, with object
//!    checks on, and the checkout is verified to be that commit.
//! 3. The host's Go is detected and checked against the fetched `go.mod`'s
//!    `go` line. Go is never installed: a missing or older Go is refused
//!    with that reason.
//! 4. The package is built with the host's own toolchain only
//!    (`GOTOOLCHAIN=local`), the declared module proxy only (no `direct`),
//!    `go.sum` as the only checksum source (`GOSUMDB=off`), no cgo, and
//!    scratch module, build, path and configuration directories, so nothing
//!    from the user's Go setup applies.
//! 5. The executable is copied into `<install root>/<commit>/` with a
//!    receipt that records the source as development: repository, ref,
//!    commit, Go version and the executable's SHA-256.
//!
//! Every process gets an argument vector and a cleared environment; no
//! value reaches a shell. Git reaches only `https://github.com`, and Go only
//! the declared proxy.

use pumas_library::plugins::manifest::{ReleaseSource, ReleaseSourceKind, SumDb};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

/// What a Go `git_source` build needs from the manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoSourceSpec {
    /// `owner/name` on github.com.
    pub repo: String,
    pub git_ref: String,
    /// `./cmd/x`, relative to the repository root.
    pub package: String,
    /// The one module proxy, an https URL.
    pub module_proxy: String,
    /// The executable's file name in the install.
    pub entry: String,
}

impl GoSourceSpec {
    /// The spec of a manifest's `git_source`, or why it cannot be built.
    pub fn from_source(source: &ReleaseSource, entry: &str) -> Result<Self, String> {
        if source.kind != ReleaseSourceKind::GitSource {
            return Err(format!("source {:?} is not a git_source", source.id));
        }
        let build = source
            .build
            .as_ref()
            .ok_or_else(|| format!("git_source {:?} declares no build", source.id))?;
        if build.sumdb != SumDb::Off {
            return Err("only sumdb off is supported".into());
        }
        let spec = Self {
            repo: source.repo.clone().unwrap_or_default(),
            git_ref: source.git_ref.clone().unwrap_or_default(),
            package: build.package.clone(),
            module_proxy: build.module_proxy.clone(),
            entry: entry.to_owned(),
        };
        spec.validate()?;
        Ok(spec)
    }

    fn validate(&self) -> Result<(), String> {
        let name = |part: &str| {
            !part.is_empty()
                && !part.starts_with(['-', '.'])
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        };
        match self.repo.split_once('/') {
            Some((owner, repo)) if name(owner) && name(repo) => {}
            _ => return Err(format!("{:?} is not an owner/name repository", self.repo)),
        }
        if self.git_ref.is_empty()
            || self.git_ref.starts_with(['-', '/'])
            || self.git_ref.contains("..")
            || !self
                .git_ref
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
        {
            return Err(format!("{:?} is not a branch or tag name", self.git_ref));
        }
        let package = self.package.strip_prefix("./").unwrap_or("");
        if package.is_empty() || package.split('/').any(|part| !name(part)) {
            return Err(format!(
                "{:?} is not a package path inside the repository (./dir/...)",
                self.package
            ));
        }
        let proxy = url::Url::parse(&self.module_proxy)
            .map_err(|_| format!("{:?} is not a URL", self.module_proxy))?;
        if proxy.scheme() != "https" || self.module_proxy.contains([',', '|']) {
            return Err(format!(
                "{:?} must be one https module proxy, with no fallback list",
                self.module_proxy
            ));
        }
        if !name(&self.entry) {
            return Err(format!("{:?} is not an executable file name", self.entry));
        }
        Ok(())
    }

    fn url(&self) -> String {
        format!("https://github.com/{}", self.repo)
    }
}

/// The host tools a build runs. Found on `PATH`; never installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostTools {
    pub git: Option<PathBuf>,
    pub go: Option<PathBuf>,
    /// Passed on to git and Go so they find each other and the system's
    /// certificate tools.
    pub path: OsString,
}

impl HostTools {
    /// Look `git` and `go` up on this process's `PATH` (`git.exe` and
    /// `go.exe` on Windows).
    pub fn detect() -> Self {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let find =
            |name: &str| pumas_library::platform::host_program::locate_on_path(Some(&path), name);
        Self {
            git: find("git"),
            go: find("go"),
            path,
        }
    }
}

/// The install record of a connector's executable: a development build
/// ([`build_and_install`]) or a published release
/// ([`crate::release_binary`]). One record and one install layout serve
/// both.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceBuildReceipt {
    /// `development` for a build from a repository ref, `release` for a
    /// published release.
    pub source: String,
    pub repo: String,
    /// The branch a development build was listed at, or a release's tag.
    #[serde(rename = "ref")]
    pub git_ref: String,
    /// The commit built, or the one a release's tag points at.
    pub commit: String,
    /// The Go a development build ran; empty for a release, which Pumas
    /// did not build.
    pub go_version: String,
    /// The `go.mod` `go` line a development build was checked against.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go_mod_go: Option<String>,
    /// The release asset a release install is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset: Option<String>,
    /// SHA-256 of the installed executable, lowercase hex.
    pub sha256: String,
    pub built_at: String,
    /// The executable's path.
    pub executable: PathBuf,
}

/// A stage of the build, for progress and refusals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildStage {
    DetectTools,
    ResolveRef,
    Fetch,
    CheckGo,
    Build,
    Install,
}

impl BuildStage {
    /// Every stage, in the order a build runs them.
    pub const ALL: [BuildStage; 6] = [
        BuildStage::DetectTools,
        BuildStage::ResolveRef,
        BuildStage::Fetch,
        BuildStage::CheckGo,
        BuildStage::Build,
        BuildStage::Install,
    ];

    /// This stage's place in [`BuildStage::ALL`], counting from 1.
    pub fn step(self) -> u32 {
        // ALL holds every variant, so the position always exists.
        Self::ALL
            .iter()
            .position(|stage| *stage == self)
            .map_or(1, |index| index as u32 + 1)
    }
}

/// Why a build was refused or failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceBuildError {
    pub stage: BuildStage,
    pub reason: String,
}

impl std::fmt::Display for SourceBuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for SourceBuildError {}

fn fail(stage: BuildStage, reason: impl Into<String>) -> SourceBuildError {
    SourceBuildError {
        stage,
        reason: reason.into(),
    }
}

const RECEIPT: &str = "receipt.json";
const CURRENT: &str = "current";

/// The install a connector runs now, verified against its receipt's digest.
pub fn installed(install_root: &Path) -> Result<Option<SourceBuildReceipt>, String> {
    let commit = match std::fs::read_to_string(install_root.join(CURRENT)) {
        Ok(commit) => commit.trim().to_owned(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("the install record cannot be read: {error}")),
    };
    if !is_commit(&commit) {
        return Err("the install record names no commit".into());
    }
    let receipt: SourceBuildReceipt = std::fs::read(install_root.join(&commit).join(RECEIPT))
        .map_err(|error| format!("the install receipt cannot be read: {error}"))
        .and_then(|bytes| {
            serde_json::from_slice(&bytes)
                .map_err(|error| format!("the install receipt does not decode: {error}"))
        })?;
    let digest = sha256_file(&receipt.executable)
        .map_err(|error| format!("the installed executable cannot be read: {error}"))?;
    if digest != receipt.sha256 {
        return Err(format!(
            "the installed executable's SHA-256 is {digest}, not the {} its receipt records; install again",
            receipt.sha256
        ));
    }
    Ok(Some(receipt))
}

/// Resolve, fetch, check and build `spec`, and install it under
/// `install_root`. `scratch` is a directory this build owns; it is removed
/// afterwards. `cancel` is checked between stages. `progress` hears each
/// stage as it starts.
pub fn build_and_install(
    spec: &GoSourceSpec,
    tools: &HostTools,
    install_root: &Path,
    scratch: &Path,
    cancel: &AtomicBool,
    mut progress: impl FnMut(BuildStage),
) -> Result<SourceBuildReceipt, SourceBuildError> {
    spec.validate()
        .map_err(|reason| fail(BuildStage::DetectTools, reason))?;
    progress(BuildStage::DetectTools);
    let git = tools.git.clone().ok_or_else(|| {
        fail(
            BuildStage::DetectTools,
            "git is not installed; install git from your system's package manager",
        )
    })?;
    let go = tools.go.clone().ok_or_else(|| {
        fail(
            BuildStage::DetectTools,
            "Go is not installed; Pumas builds this connector with the Go on your PATH and never installs one. Install Go from your system's package manager or go.dev",
        )
    })?;
    remove_scratch(scratch);
    let dirs = Scratch::create(scratch).map_err(|reason| fail(BuildStage::DetectTools, reason))?;
    let result = (|| {
        let check = |stage| {
            if cancel.load(Ordering::SeqCst) {
                Err(fail(stage, "the install was cancelled"))
            } else {
                Ok(())
            }
        };
        let go_version = go_version(&go, tools, &dirs, spec)?;

        check(BuildStage::ResolveRef)?;
        progress(BuildStage::ResolveRef);
        let commit = resolve_ref(&git, tools, &dirs, spec)?;
        if let Ok(Some(current)) = installed(install_root) {
            if current.commit == commit {
                return Ok(current);
            }
        }

        check(BuildStage::Fetch)?;
        progress(BuildStage::Fetch);
        fetch_commit(&git, tools, &dirs, spec, &commit)?;

        check(BuildStage::CheckGo)?;
        progress(BuildStage::CheckGo);
        let go_mod_go = go_mod_floor(&dirs.source)?;
        if compare_versions(go_version.trim_start_matches("go"), &go_mod_go)
            == std::cmp::Ordering::Less
        {
            return Err(fail(
                BuildStage::CheckGo,
                format!(
                    "this connector needs Go {go_mod_go} or newer (its go.mod's go line), and the Go on your PATH is {go_version}; Pumas never installs Go, so update it from your system's package manager or go.dev"
                ),
            ));
        }

        check(BuildStage::Build)?;
        progress(BuildStage::Build);
        let built = dirs.root.join("out").join(&spec.entry);
        let mut build = Command::new(&go);
        build
            .arg("build")
            .arg("-trimpath")
            .arg("-o")
            .arg(&built)
            .arg(&spec.package)
            .current_dir(&dirs.source);
        go_environment(&mut build, tools, &dirs, spec);
        run(build, BuildStage::Build, "go build")?;

        check(BuildStage::Install)?;
        progress(BuildStage::Install);
        install(spec, install_root, &built, &commit, &go_version, &go_mod_go)
    })();
    remove_scratch(scratch);
    result
}

/// Remove the build scratch. Go writes its module cache read-only, so a
/// plain remove fails part-way; every directory is made writable first.
fn remove_scratch(scratch: &Path) {
    fn writable(dir: &Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    writable(&entry.path());
                }
            }
        }
    }
    if scratch.exists() {
        writable(scratch);
        if let Err(error) = std::fs::remove_dir_all(scratch) {
            tracing::warn!(
                "the build scratch {} was not removed: {error}",
                scratch.display()
            );
        }
    }
}

struct Scratch {
    root: PathBuf,
    home: PathBuf,
    source: PathBuf,
}

impl Scratch {
    fn create(root: &Path) -> Result<Self, String> {
        let dirs = Self {
            root: root.to_owned(),
            home: root.join("home"),
            source: root.join("src"),
        };
        for dir in [
            &dirs.home,
            &dirs.source,
            &root.join("config"),
            &root.join("gopath"),
            &root.join("gomodcache"),
            &root.join("gocache"),
            &root.join("out"),
            &root.join("tmp"),
            &root.join("no-hooks"),
        ] {
            std::fs::create_dir_all(dir)
                .map_err(|error| format!("{} cannot be created: {error}", dir.display()))?;
        }
        Ok(dirs)
    }
}

/// Variables a tool may need from the host to verify TLS; nothing else of
/// the user's environment is passed.
const PASSED_THROUGH: [&str; 2] = ["SSL_CERT_FILE", "SSL_CERT_DIR"];

fn base_environment(command: &mut Command, tools: &HostTools, dirs: &Scratch) {
    command.env_clear();
    command.env("PATH", &tools.path);
    command.env("HOME", &dirs.home);
    command.env("XDG_CONFIG_HOME", dirs.root.join("config"));
    command.env("LANG", "C");
    // Windows: Go and Git find their profile and temporary files through
    // these rather than HOME and TMPDIR, and the system's own directory
    // through SystemRoot.
    #[cfg(windows)]
    {
        command.env("USERPROFILE", &dirs.home);
        command.env("TMP", dirs.root.join("tmp"));
        command.env("TEMP", dirs.root.join("tmp"));
        if let Some(value) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", value);
        }
    }
    for name in PASSED_THROUGH {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command.stdin(Stdio::null());
}

/// No global configuration and no hooks. On Windows Git reads `NUL` as the
/// empty file, and hooks come from an empty scratch directory: a path under
/// `/dev/null` would resolve to a folder on the current drive that any user
/// may create.
#[cfg(not(windows))]
fn no_git_config_or_hooks(_dirs: &Scratch) -> (std::ffi::OsString, String) {
    ("/dev/null".into(), "core.hooksPath=/dev/null".to_owned())
}

#[cfg(windows)]
fn no_git_config_or_hooks(dirs: &Scratch) -> (std::ffi::OsString, String) {
    (
        "NUL".into(),
        format!("core.hooksPath={}", dirs.root.join("no-hooks").display()),
    )
}

fn git_command(git: &Path, tools: &HostTools, dirs: &Scratch) -> Command {
    let mut command = Command::new(git);
    base_environment(&mut command, tools, dirs);
    let (global_config, hooks) = no_git_config_or_hooks(dirs);
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", global_config)
        .env("GIT_TERMINAL_PROMPT", "0")
        // https only, no redirects to another host, objects checked.
        .args([
            "-c",
            "protocol.allow=never",
            "-c",
            "protocol.https.allow=always",
            "-c",
            "http.followRedirects=false",
            "-c",
            "transfer.fsckObjects=true",
            "-c",
        ])
        .arg(hooks);
    command
}

/// The Go settings of section 7: the host toolchain only, the declared proxy
/// only, go.sum as the only checksum source, no cgo, scratch directories.
fn go_environment(command: &mut Command, tools: &HostTools, dirs: &Scratch, spec: &GoSourceSpec) {
    base_environment(command, tools, dirs);
    command
        .env("GOTOOLCHAIN", "local")
        .env("GOFLAGS", "-mod=readonly")
        .env("CGO_ENABLED", "0")
        .env("GOPROXY", &spec.module_proxy)
        .env("GONOPROXY", "")
        .env("GOPRIVATE", "")
        .env("GONOSUMDB", "")
        .env("GOINSECURE", "")
        .env("GOSUMDB", "off")
        .env("GOVCS", "*:off")
        .env("GOWORK", "off")
        .env("GOENV", dirs.root.join("config").join("go.env"))
        .env("GOPATH", dirs.root.join("gopath"))
        .env("GOMODCACHE", dirs.root.join("gomodcache"))
        .env("GOCACHE", dirs.root.join("gocache"));
}

fn run(mut command: Command, stage: BuildStage, what: &str) -> Result<Output, SourceBuildError> {
    let output = command
        .output()
        .map_err(|error| fail(stage, format!("{what} could not start: {error}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail: String = stderr
            .lines()
            .rev()
            .take(6)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n");
        return Err(fail(
            stage,
            format!("{what} failed ({}): {tail}", output.status),
        ));
    }
    Ok(output)
}

fn go_version(
    go: &Path,
    tools: &HostTools,
    dirs: &Scratch,
    spec: &GoSourceSpec,
) -> Result<String, SourceBuildError> {
    let mut command = Command::new(go);
    command.args(["env", "GOVERSION"]);
    go_environment(&mut command, tools, dirs, spec);
    let output = run(command, BuildStage::DetectTools, "go env GOVERSION")?;
    let version = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if !version.starts_with("go") {
        return Err(fail(
            BuildStage::DetectTools,
            format!("the Go on your PATH reports {version:?}, not a Go version"),
        ));
    }
    Ok(version)
}

fn is_commit(value: &str) -> bool {
    value.len() == 40
        && value
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

fn resolve_ref(
    git: &Path,
    tools: &HostTools,
    dirs: &Scratch,
    spec: &GoSourceSpec,
) -> Result<String, SourceBuildError> {
    let head = format!("refs/heads/{}", spec.git_ref);
    let tag = format!("refs/tags/{}", spec.git_ref);
    let peeled = format!("{tag}^{{}}");
    let mut command = git_command(git, tools, dirs);
    command
        .arg("ls-remote")
        .arg("--")
        .arg(spec.url())
        .arg(&head)
        .arg(&tag);
    let output = run(command, BuildStage::ResolveRef, "git ls-remote")?;
    let listing = String::from_utf8_lossy(&output.stdout);
    let find = |name: &str| {
        listing.lines().find_map(|line| {
            let (commit, reference) = line.split_once('\t')?;
            (reference == name && is_commit(commit)).then(|| commit.to_owned())
        })
    };
    match (find(&head), find(&peeled).or_else(|| find(&tag))) {
        (Some(_), Some(_)) => Err(fail(
            BuildStage::ResolveRef,
            format!(
                "{} is both a branch and a tag in {}; the manifest must name one",
                spec.git_ref, spec.repo
            ),
        )),
        (Some(commit), None) | (None, Some(commit)) => Ok(commit),
        (None, None) => Err(fail(
            BuildStage::ResolveRef,
            format!("{} has no branch or tag named {}", spec.repo, spec.git_ref),
        )),
    }
}

fn fetch_commit(
    git: &Path,
    tools: &HostTools,
    dirs: &Scratch,
    spec: &GoSourceSpec,
    commit: &str,
) -> Result<(), SourceBuildError> {
    let source = dirs.source.as_os_str();
    let mut init = git_command(git, tools, dirs);
    init.arg("init").arg("-q").arg(source);
    run(init, BuildStage::Fetch, "git init")?;
    let mut fetch = git_command(git, tools, dirs);
    fetch
        .arg("-C")
        .arg(source)
        .args([
            "fetch",
            "-q",
            "--depth=1",
            "--no-tags",
            "--no-recurse-submodules",
            "--",
        ])
        .arg(spec.url())
        .arg(commit);
    run(fetch, BuildStage::Fetch, "git fetch")?;
    let mut checkout = git_command(git, tools, dirs);
    checkout
        .arg("-C")
        .arg(source)
        .args(["checkout", "-q", "--detach"])
        .arg(commit);
    run(checkout, BuildStage::Fetch, "git checkout")?;
    let mut verify = git_command(git, tools, dirs);
    verify
        .arg("-C")
        .arg(source)
        .args(["rev-parse", "--verify", "HEAD^{commit}"]);
    let output = run(verify, BuildStage::Fetch, "git rev-parse")?;
    let head = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if head != commit {
        return Err(fail(
            BuildStage::Fetch,
            format!("the fetched checkout is {head}, not the listed commit {commit}"),
        ));
    }
    Ok(())
}

/// The `go` line of the fetched `go.mod`: the floor (never `toolchain`).
fn go_mod_floor(source: &Path) -> Result<String, SourceBuildError> {
    let text = std::fs::read_to_string(source.join("go.mod")).map_err(|error| {
        fail(
            BuildStage::CheckGo,
            format!("go.mod cannot be read: {error}"),
        )
    })?;
    text.lines()
        .find_map(|line| {
            let line = line.split("//").next()?.trim();
            line.strip_prefix("go ")
                .map(|version| version.trim().to_owned())
        })
        .filter(|version| version.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .ok_or_else(|| fail(BuildStage::CheckGo, "go.mod has no go line"))
}

/// Compare dotted Go versions numerically (`1.27.5` vs `1.27`); a
/// pre-release suffix counts as its release.
pub fn compare_versions(left: &str, right: &str) -> std::cmp::Ordering {
    let parts = |version: &str| -> Vec<u64> {
        version
            .split('.')
            .map(|part| {
                part.chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>()
                    .parse()
                    .unwrap_or(0)
            })
            .collect()
    };
    let (mut left, mut right) = (parts(left), parts(right));
    let length = left.len().max(right.len());
    left.resize(length, 0);
    right.resize(length, 0);
    left.cmp(&right)
}

pub(crate) fn sha256_file(path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn install(
    spec: &GoSourceSpec,
    install_root: &Path,
    built: &Path,
    commit: &str,
    go_version: &str,
    go_mod_go: &str,
) -> Result<SourceBuildReceipt, SourceBuildError> {
    publish(
        install_root,
        &spec.entry,
        commit,
        built,
        None,
        |sha256, executable| SourceBuildReceipt {
            source: "development".into(),
            repo: spec.repo.clone(),
            git_ref: spec.git_ref.clone(),
            commit: commit.to_owned(),
            go_version: go_version.to_owned(),
            go_mod_go: Some(go_mod_go.to_owned()),
            asset: None,
            sha256,
            built_at: chrono::Utc::now().to_rfc3339(),
            executable,
        },
    )
    .map_err(|reason| fail(BuildStage::Install, reason))
}

/// Install the executable at `from` as `install_root/<commit>/<entry>` with
/// the receipt `receipt` makes from its SHA-256 and path, and make it the
/// install that runs. The previous install stays current until the new one
/// is whole. With `expected`, a staged copy whose SHA-256 differs is refused
/// before anything is replaced.
pub(crate) fn publish(
    install_root: &Path,
    entry: &str,
    commit: &str,
    from: &Path,
    expected: Option<&str>,
    receipt: impl FnOnce(String, PathBuf) -> SourceBuildReceipt,
) -> Result<SourceBuildReceipt, String> {
    if !is_commit(commit) {
        return Err(format!("{commit:?} is not a full commit id"));
    }
    let io = |error: std::io::Error| format!("the install failed: {error}");
    let dir = install_root.join(commit);
    let staging = install_root.join(format!(".{commit}.staging"));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(io)?;
    let staged = staging.join(entry);
    std::fs::copy(from, &staged).map_err(io)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755)).map_err(io)?;
    }
    let sha256 = sha256_file(&staged).map_err(io)?;
    if let Some(expected) = expected.filter(|expected| *expected != sha256) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(format!(
            "the staged {entry} has SHA-256 {sha256}, not the {expected} checked; it was not \
             installed"
        ));
    }
    let receipt = receipt(sha256, dir.join(entry));
    let bytes = serde_json::to_vec_pretty(&receipt).map_err(|error| error.to_string())?;
    std::fs::write(staging.join(RECEIPT), bytes).map_err(io)?;
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::rename(&staging, &dir).map_err(io)?;
    let pointer = install_root.join(format!("{CURRENT}.tmp"));
    std::fs::write(&pointer, commit)
        .and_then(|()| std::fs::rename(&pointer, install_root.join(CURRENT)))
        .map_err(io)?;
    Ok(receipt)
}

#[cfg(all(test, unix))]
#[path = "source_build_tests.rs"]
mod tests;
