//! Basalt releases for Pumas-managed installations: the archive a release
//! installs on this platform, the Python environment its archive declares,
//! and what a launch needs from the host.
//!
//! Every published Basalt release is listed. Pumas drives a release by what
//! the installed archive declares (its Python requirements, the flags its
//! server and engine accept) rather than by its version number; see
//! `docs/runtimes/basalt.md`.

use std::path::{Path, PathBuf};

use crate::models::InstallAvailability;
use crate::network::{GitHubAsset, GitHubRelease};

/// The engine, relative to an installed version.
pub const ENTRY: &str = if cfg!(windows) {
    "bin/basalt.exe"
} else {
    "bin/basalt"
};

/// Interpreter of the server environment Pumas builds in the installed
/// version; launches run `serve.server` with it. It is where Basalt's own
/// `basalt serve` looks for it.
pub const SERVER_PYTHON: &str = if cfg!(windows) {
    ".venv/Scripts/python.exe"
} else {
    ".venv/bin/python"
};

/// Files an installed Basalt version needs before it can serve: the engine
/// and the interpreter that runs its server. A version missing either is
/// reported as incomplete instead of failing at launch.
pub const REQUIRED_FILES: [&str; 2] = [ENTRY, SERVER_PYTHON];

/// The pinned server requirements of archives up to Basalt 0.7.
pub const REQUIREMENTS_FILE: &str = "requirements.txt";
/// The project file that declares the server requirements from Basalt 0.8.
pub const PYPROJECT_FILE: &str = "pyproject.toml";
/// Where Pumas writes the dependencies a `pyproject.toml` declares, for pip.
pub const PROJECT_REQUIREMENTS_FILE: &str = ".pumas-requirements.txt";

/// Whether this Pumas build includes Basalt: its plugin, version manager and
/// provider. Which platforms it runs on is decided per release by
/// [`select_archive`] and per launch by the host.
pub const fn available() -> bool {
    cfg!(feature = "basalt")
}

/// A platform Basalt publishes release archives for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchivePlatform {
    LinuxX64,
    LinuxArm64,
    WindowsX64,
    WindowsArm64,
}

impl ArchivePlatform {
    /// The archive platform of `os` and `arch` (`std::env::consts`), or why
    /// Basalt publishes none for it.
    pub fn for_host(os: &str, arch: &str) -> Result<Self, String> {
        match (os, arch) {
            ("linux", "x86_64") => Ok(Self::LinuxX64),
            ("linux", "aarch64") => Ok(Self::LinuxArm64),
            ("windows", "x86_64") => Ok(Self::WindowsX64),
            ("windows", "aarch64") => Ok(Self::WindowsArm64),
            ("macos", _) => Err("Basalt publishes no macOS build".to_string()),
            ("linux" | "windows", other) => Err(format!(
                "Basalt publishes x64 and Arm64 builds only; this host is {other}"
            )),
            (other, _) => Err(format!("Basalt publishes no build for {other}")),
        }
    }

    /// Upstream's name for the platform (`linux-x64`), as its archive names
    /// and `release.json` give it.
    pub fn name(self) -> &'static str {
        match self {
            Self::LinuxX64 => "linux-x64",
            Self::LinuxArm64 => "linux-arm64",
            Self::WindowsX64 => "windows-x64",
            Self::WindowsArm64 => "windows-arm64",
        }
    }

    pub fn is_windows(self) -> bool {
        matches!(self, Self::WindowsX64 | Self::WindowsArm64)
    }

    /// The release archive of `tag` for this platform:
    /// `basalt-v0.10.0-windows-x64.zip`.
    pub fn archive_name(self, tag: &str) -> String {
        let extension = if self.is_windows() { "zip" } else { "tar.gz" };
        format!("basalt-{tag}-{}.{extension}", self.name())
    }
}

/// The archive of release `tag` for `os` and `arch`, or why it has none.
pub fn select_archive<'a>(
    tag: &str,
    assets: &'a [GitHubAsset],
    os: &str,
    arch: &str,
) -> Result<&'a GitHubAsset, String> {
    let platform = ArchivePlatform::for_host(os, arch)?;
    let name = platform.archive_name(tag);
    assets
        .iter()
        .find(|asset| asset.name == name)
        .ok_or_else(|| {
            if assets.iter().any(|asset| asset.name.starts_with("basalt-")) {
                format!(
                    "Basalt {tag} publishes no {} archive ({name}); install a release that \
                     publishes one",
                    platform.name()
                )
            } else {
                format!("Basalt {tag} publishes no release archives; install a later release")
            }
        })
}

/// Every Basalt release, each sized by its archive for `os` and `arch`. A
/// release without one stays listed, unavailable, with the reason.
pub fn installable_releases(
    releases: Vec<GitHubRelease>,
    os: &str,
    arch: &str,
) -> Vec<GitHubRelease> {
    releases
        .into_iter()
        .map(
            |mut release| match select_archive(&release.tag_name, &release.assets, os, arch) {
                Ok(asset) => {
                    release.archive_size = Some(asset.size);
                    release.total_size = Some(asset.size);
                    release
                }
                Err(reason) => GitHubRelease {
                    unavailable_reason: Some(reason),
                    install_availability: Some(InstallAvailability::Unavailable),
                    archive_size: None,
                    total_size: None,
                    ..release
                },
            },
        )
        .collect()
}

/// How an extracted archive declares its server's Python requirements.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PythonRequirements {
    /// A pinned `requirements.txt` (Basalt up to 0.7).
    RequirementsFile(PathBuf),
    /// A `pyproject.toml` whose `[project]` table names the dependencies and
    /// `requires-python` (Basalt 0.8 on). Pumas reads it with
    /// [`PYPROJECT_REQUIREMENTS_SCRIPT`].
    Project(PathBuf),
}

/// The Python requirements the archive extracted at `root` declares, or why
/// it declares none Pumas can install.
pub fn declared_python_requirements(root: &Path) -> Result<PythonRequirements, String> {
    let requirements = root.join(REQUIREMENTS_FILE);
    if requirements.is_file() {
        return Ok(PythonRequirements::RequirementsFile(requirements));
    }
    let project = root.join(PYPROJECT_FILE);
    if project.is_file() {
        return Ok(PythonRequirements::Project(project));
    }
    Err(format!(
        "This Basalt archive declares no server requirements: it has neither \
         {REQUIREMENTS_FILE} nor {PYPROJECT_FILE}"
    ))
}

/// Run as `python -I -c SCRIPT PYPROJECT OUT` with the interpreter that will
/// build the server environment. It refuses an interpreter outside the
/// project's `requires-python`, then writes the `[project].dependencies` to
/// `OUT`, one requirement per line, for `pip install -r`; an entry that pip
/// would read as an option or a second line is refused. Version clauses
/// compare as PEP 440 release numbers padded with zeros (`==3.12` is
/// 3.12.0), and `==`/`!=` take a trailing `.*`. A refusal is its last line
/// on standard error.
pub const PYPROJECT_REQUIREMENTS_SCRIPT: &str = r#"
import sys
try:
    import tomllib
except ImportError:
    sys.exit("Reading this Basalt release's pyproject.toml needs Python 3.11 or newer; this "
             "interpreter is %d.%d" % sys.version_info[:2])
source, out = sys.argv[1], sys.argv[2]
with open(source, "rb") as file:
    project = tomllib.load(file).get("project", {})
spec = project.get("requires-python", "")
have = tuple(sys.version_info[:3])
ops = {">=": lambda a, b: a >= b, "<=": lambda a, b: a <= b, ">": lambda a, b: a > b,
       "<": lambda a, b: a < b, "==": lambda a, b: a == b, "!=": lambda a, b: a != b}
for clause in [c.strip() for c in spec.split(",") if c.strip()]:
    op = next((o for o in (">=", "<=", "==", "!=", ">", "<") if clause.startswith(o)), None)
    text = clause[len(op):].strip() if op else ""
    wildcard = text.endswith(".*") and op in ("==", "!=")
    parts = text[:-2] if wildcard else text
    if not op or not parts.replace(".", "").isdigit():
        sys.exit("This Basalt release declares requires-python %r, which Pumas cannot evaluate" % spec)
    want = tuple(int(p) for p in parts.split("."))
    if wildcard:
        held = (have[:len(want)] == want) == (op == "==")
    else:
        width = max(len(want), len(have))
        held = ops[op](have + (0,) * (width - len(have)), want + (0,) * (width - len(want)))
    if not held:
        sys.exit("This Basalt release needs Python %s; this interpreter is %s" % (
            spec, ".".join(map(str, have))))
dependencies = project.get("dependencies")
if not isinstance(dependencies, list) or not all(isinstance(d, str) for d in dependencies):
    sys.exit("This Basalt release's pyproject.toml declares no [project] dependencies list")
for d in dependencies:
    # One requirement per line for pip: never an option or a second line.
    if not d.strip() or d.lstrip().startswith("-") or any(c in d for c in "\r\n\x00"):
        sys.exit("This Basalt release's pyproject.toml declares a dependency Pumas will not "
                 "pass to pip: %r" % d)
with open(out, "w", encoding="utf-8", newline="\n") as file:
    file.writelines(d + "\n" for d in dependencies)
"#;

/// The host's Python 3 that builds a release's server environment: the first
/// `python3` or `python` (`python` first on Windows, where python.org installs
/// it under that name) in any directory of the search path `path`, skipping
/// the Microsoft Store aliases in `WindowsApps`, which are not Python.
///
/// Basalt uses the host's Python, not Pumas's managed CPython, because the
/// managed CPython has no Linux or Windows Arm64 build, and Basalt publishes
/// both.
pub fn host_python(path: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let names: &[&str] = if cfg!(windows) {
        &["python", "python3"]
    } else {
        &["python3", "python"]
    };
    let directories: Vec<PathBuf> = path
        .map(|path| std::env::split_paths(path).collect())
        .unwrap_or_default();
    names.iter().find_map(|name| {
        directories
            .iter()
            .filter(|directory| {
                !directory
                    .components()
                    .any(|part| part.as_os_str().eq_ignore_ascii_case("WindowsApps"))
            })
            .find_map(|directory| {
                crate::platform::host_program::locate_in([directory.clone()], name)
            })
    })
}

/// The flags an installed release's server and engine declare, read from
/// their help (`serve.server --help`) and flag list (`basalt --list-flags`),
/// without their dashes, each with the most its help says it accepts
/// (`1..64`) when it says.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DeclaredFlags(std::collections::BTreeMap<String, Option<u32>>);

impl DeclaredFlags {
    /// Add the flags `text` names: every `--word` in help text, and a bare
    /// flag name standing alone on its line in a flag list. An option's help
    /// runs from the line that starts with it to the next line that starts
    /// with a dash.
    pub fn read(&mut self, text: &str) {
        let is_name = |word: &str| {
            word.starts_with(|c: char| c.is_ascii_lowercase())
                && word
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        };
        let mut current: Option<String> = None;
        for line in text.lines() {
            let line = line.trim();
            if is_name(line) {
                self.0.entry(line.to_string()).or_insert(None);
                current = None;
                continue;
            }
            if line.starts_with('-') {
                current = None;
            }
            for word in line.split(|c: char| c.is_whitespace() || c == ',' || c == '=' || c == '[')
            {
                if let Some(name) = word.strip_prefix("--") {
                    let name = name.trim_end_matches(|c: char| !c.is_ascii_alphanumeric());
                    if is_name(name) {
                        if line.starts_with('-') && current.is_none() {
                            current = Some(name.to_string());
                        }
                        self.0.entry(name.to_string()).or_insert(None);
                    }
                }
            }
            if let (Some(flag), Some(maximum)) = (&current, range_maximum(line)) {
                let entry = self.0.entry(flag.clone()).or_insert(None);
                entry.get_or_insert(maximum);
            }
        }
    }

    pub fn declares(&self, flag: &str) -> bool {
        self.0.contains_key(flag)
    }

    /// The most `flag`'s help says it accepts, when it says.
    pub fn maximum(&self, flag: &str) -> Option<u32> {
        self.0.get(flag).copied().flatten()
    }

    /// The arguments that run `slots` requests at once, in the form this
    /// release declares, or why it cannot.
    ///
    /// Basalt 0.7 replaced `--parallel N` (with `--slot-full-context` for
    /// each slot to keep the whole context, until 0.6 gave every slot a KV
    /// pool that reaches it) by `--max-running N`.
    pub fn slot_args(&self, slots: u32) -> Result<Vec<String>, String> {
        let flag = ["max-running", "parallel"]
            .into_iter()
            .find(|flag| self.declares(flag))
            .ok_or_else(|| {
                "This Basalt release declares no setting for serving several requests at once \
                 (neither --max-running nor --parallel); set Requests at Once to 1 or unset on \
                 this profile, or install another Basalt release"
                    .to_string()
            })?;
        if let Some(maximum) = self.maximum(flag).filter(|maximum| slots > *maximum) {
            return Err(format!(
                "This Basalt release serves at most {maximum} requests at once (--{flag} \
                 1..{maximum}); set Requests at Once to {maximum} or fewer on this profile, or \
                 install another Basalt release"
            ));
        }
        let mut args = vec![format!("--{flag}"), slots.to_string()];
        if flag == "parallel" && slots > 1 && self.declares("slot-full-context") {
            args.push("--slot-full-context".into());
        }
        Ok(args)
    }
}

/// `N` of the first `1..N` range in `text`.
fn range_maximum(text: &str) -> Option<u32> {
    text.match_indices("1..").find_map(|(at, _)| {
        let before = text[..at].chars().next_back();
        if before.is_some_and(|c| c.is_ascii_digit() || c == '.') {
            return None;
        }
        let digits: String = text[at + 3..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        digits.parse().ok()
    })
}

/// The CUDA libraries Basalt documents every release needs from the host
/// for `platform`: cuBLAS 13 and cuBLASLt 13. Basalt loads them at run time,
/// so they are not among the libraries its engine links.
pub fn documented_host_libraries(platform: ArchivePlatform) -> [&'static str; 2] {
    if platform.is_windows() {
        ["cublas64_13.dll", "cublasLt64_13.dll"]
    } else {
        ["libcublas.so.13", "libcublasLt.so.13"]
    }
}

/// Whether a library the engine links is one the host must provide and Pumas
/// checks before launch: a CUDA toolkit library (Basalt up to 0.7 linked the
/// CUDA runtime), or on Windows the Microsoft Visual C++ runtime (Windows
/// archives built with the dynamic MSVC runtime).
pub fn is_checked_host_library(name: &str, platform: ArchivePlatform) -> bool {
    let name = name.to_ascii_lowercase();
    if platform.is_windows() {
        name.starts_with("cudart64_")
            || name.starts_with("cublas")
            || name.starts_with("vcruntime140")
            || name.starts_with("msvcp140")
    } else {
        name.starts_with("libcudart.so") || name.starts_with("libcublas")
    }
}

/// Why a launch is refused when `missing` host libraries (by file name) are
/// not found where `platform`'s loader looks, or `None` when none is missing.
/// `engine` is the installed engine's path, for where to copy DLLs to.
pub fn missing_host_libraries_reason(
    platform: ArchivePlatform,
    engine: &Path,
    missing: &[String],
) -> Option<String> {
    if missing.is_empty() {
        return None;
    }
    let lower: Vec<String> = missing
        .iter()
        .map(|name| name.to_ascii_lowercase())
        .collect();
    let mut reasons = Vec::new();
    let is_msvc = |lower: &str| lower.starts_with("vcruntime") || lower.starts_with("msvcp");
    let is_cublas = |lower: &str| lower.starts_with("cublas") || lower.starts_with("libcublas");
    let pick = |keep: &dyn Fn(&str) -> bool| -> Vec<&String> {
        missing
            .iter()
            .zip(&lower)
            .filter(|(_, lower)| keep(lower))
            .map(|(name, _)| name)
            .collect()
    };
    let cublas = pick(&|lower| is_cublas(lower));
    let runtime = pick(&|lower| !is_cublas(lower) && !is_msvc(lower));
    let msvc = pick(&|lower| is_msvc(lower));
    let list = |names: &[&String]| {
        names
            .iter()
            .map(|name| name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let arch = match platform {
        ArchivePlatform::WindowsArm64 | ArchivePlatform::LinuxArm64 => "arm64",
        ArchivePlatform::WindowsX64 | ArchivePlatform::LinuxX64 => "x64",
    };
    if !msvc.is_empty() {
        reasons.push(format!(
            "this Basalt build links the Microsoft Visual C++ runtime, and {} is not \
             installed: install the Visual C++ v14 Redistributable for {arch} from \
             https://learn.microsoft.com/en-us/cpp/windows/latest-supported-vc-redist",
            list(&msvc)
        ));
    }
    let folder = match platform {
        ArchivePlatform::WindowsArm64 => "windows-arm64",
        _ => "windows-x86_64",
    };
    if !cublas.is_empty() {
        reasons.push(if platform.is_windows() {
            format!(
                "Basalt needs NVIDIA's CUDA 13 cuBLAS ({}), which Pumas does not install: \
                 download a CUDA 13 libcublas zip from \
                 https://developer.download.nvidia.com/compute/cuda/redist/libcublas/{folder}/ \
                 and copy bin\\{arch}\\cublas64_13.dll and cublasLt64_13.dll beside {} (or \
                 put their folder on PATH), or install the CUDA 13 toolkit",
                list(&cublas),
                engine.display()
            )
        } else {
            format!(
                "Basalt needs NVIDIA's CUDA 13 cuBLAS ({}), which Pumas does not install: \
                 install CUDA 13's cuBLAS so the system loader finds it (ldconfig), or start \
                 Pumas with PUMAS_BASALT_CUDA_LIB_DIR set to the directory that holds it",
                list(&cublas)
            )
        });
    }
    if !runtime.is_empty() {
        reasons.push(if platform.is_windows() {
            format!(
                "this Basalt build links NVIDIA's CUDA runtime ({}), which Pumas does not \
                 install: download the matching cuda_cudart zip from \
                 https://developer.download.nvidia.com/compute/cuda/redist/cuda_cudart/{folder}/ \
                 and copy the DLL from its bin folder beside {} (or put that folder on PATH), \
                 or install the CUDA toolkit of that version",
                list(&runtime),
                engine.display()
            )
        } else {
            format!(
                "this Basalt build links NVIDIA's CUDA runtime ({}), which Pumas does not \
                 install: install the CUDA toolkit of that version so the system loader finds \
                 it (ldconfig), or start Pumas with PUMAS_BASALT_CUDA_LIB_DIR set to the \
                 directory that holds it and cuBLAS",
                list(&runtime)
            )
        });
    }
    Some(reasons.join("; "))
}

pub(crate) async fn prepare_launch(
    config: &mut crate::process::BinaryLaunchConfig,
    parallel_requests: Option<u32>,
) -> crate::Result<()> {
    use std::{process::Stdio, time::Duration};

    fn unavailable(message: impl Into<String>) -> crate::PumasError {
        crate::PumasError::InvalidParams {
            message: message.into(),
        }
    }

    let platform = ArchivePlatform::for_host(std::env::consts::OS, std::env::consts::ARCH)
        .map_err(unavailable)?;
    let engine = crate::cuda_libraries::join_relative(&config.version_dir, ENTRY);
    let engine_arg = engine
        .to_str()
        .ok_or_else(|| unavailable("Basalt executable path must be Unicode"))?
        .to_string();
    if !tokio::fs::metadata(&config.binary_path)
        .await
        .is_ok_and(|metadata| metadata.is_file())
    {
        return Err(unavailable(
            "Basalt server Python is missing from the installed runtime",
        ));
    }

    let cuda_dir = match std::env::var_os("PUMAS_BASALT_CUDA_LIB_DIR") {
        Some(path) => Some(cuda_library_dir(PathBuf::from(path)).await?),
        None => None,
    };
    if let Some(directory) = &cuda_dir {
        let separator = crate::cuda_libraries::library_search_path_variable()
            .map_or(':', |(_, separator)| separator);
        let Some(text) = directory.to_str() else {
            return Err(unavailable(
                "PUMAS_BASALT_CUDA_LIB_DIR must be a Unicode path; move cuBLAS to a directory \
                 whose name is",
            ));
        };
        if text.contains(separator) {
            return Err(unavailable(
                "PUMAS_BASALT_CUDA_LIB_DIR cannot be used as a loader path entry: it contains \
                 the path separator; move cuBLAS to a directory without one",
            ));
        }
        if let Some((variable, value)) = crate::cuda_libraries::library_search_path(directory) {
            config.env_vars.insert(variable.into(), value);
        }
    }

    // What the host must provide: the cuBLAS Basalt documents, and the CUDA
    // and C++ runtime libraries this engine build links by name.
    let linked = {
        let engine = engine.clone();
        tokio::task::spawn_blocking(move || {
            let mut file = std::fs::File::open(&engine).ok()?;
            match if platform.is_windows() {
                crate::native_links::pe_links(&mut file)
            } else {
                crate::native_links::elf_links(&mut file)
            } {
                crate::native_links::Links::Libraries(libraries) => Some(libraries),
                _ => None,
            }
        })
        .await
        .ok()
        .flatten()
        .ok_or_else(|| unavailable("The installed Basalt engine cannot be read; reinstall it"))?
    };
    let mut needed: Vec<String> = documented_host_libraries(platform)
        .iter()
        .map(|name| (*name).to_string())
        .collect();
    for library in linked {
        if is_checked_host_library(&library, platform)
            && !needed
                .iter()
                .any(|name| name.eq_ignore_ascii_case(&library))
        {
            needed.push(library);
        }
    }
    let search = host_library_dirs(platform, &engine, cuda_dir.as_deref());
    let missing: Vec<String> = needed
        .into_iter()
        .filter(|name| !host_library_found(platform, &search, name))
        .collect();
    if let Some(reason) = missing_host_libraries_reason(platform, &engine, &missing) {
        return Err(unavailable(reason));
    }

    // Use the engine's authoritative GPU selection under exactly the same
    // device visibility and loader environment as the subsequent server. No
    // `--gpu`: every release then plans the first visible card, which the
    // profile's device visibility selects (`--gpu auto` ended in 0.5.7).
    let mut command = std::process::Command::new(&engine);
    crate::platform::child_environment::apply_owned_child_environment(&mut command);
    command
        .envs(&config.env_vars)
        .current_dir(&config.version_dir)
        .arg("--gpu-plan")
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    let mut command = tokio::process::Command::from(command);
    command.kill_on_drop(true);
    #[derive(serde::Deserialize)]
    struct GpuPlan {
        devices: String,
        error: String,
    }
    let output = tokio::time::timeout(Duration::from_secs(10), command.output())
        .await
        .map_err(|_| device_unavailable("Basalt CUDA compatibility check timed out"))?
        .map_err(|_| {
            device_unavailable("Could not run the installed Basalt GPU compatibility check")
        })?;
    let plan: GpuPlan = serde_json::from_slice(&output.stdout)
        .map_err(|_| device_unavailable("Basalt requires a working CUDA 13 loader and a visible NVIDIA Blackwell GPU (compute capability 12.0 on x64, 12.1 on Arm64)"))?;
    if !output.status.success() || !plan.error.is_empty() || plan.devices.is_empty() {
        let detail = if plan.error.is_empty() {
            "no compatible GPU is visible".to_string()
        } else {
            plan.error
        };
        return Err(device_unavailable(&format!(
            "Basalt requires a visible NVIDIA Blackwell GPU and a compatible driver: {detail}"
        )));
    }

    if let Some(slots) = parallel_requests.filter(|slots| *slots > 1) {
        let flags = declared_flags(config, &engine).await.map_err(unavailable)?;
        config
            .extra_args
            .extend(flags.slot_args(slots).map_err(unavailable)?);
    }

    config
        .extra_args
        .extend(["--engine-bin".into(), engine_arg]);
    config
        .env_vars
        .insert("PYTHONNOUSERSITE".into(), "1".into());
    config
        .env_vars
        .insert("PYTHONDONTWRITEBYTECODE".into(), "1".into());
    Ok(())
}

/// `PUMAS_BASALT_CUDA_LIB_DIR`, resolved: an absolute directory.
async fn cuda_library_dir(directory: PathBuf) -> crate::Result<PathBuf> {
    let unavailable = |message: &str| crate::PumasError::InvalidParams {
        message: message.into(),
    };
    if !directory.is_absolute() {
        return Err(unavailable(
            "PUMAS_BASALT_CUDA_LIB_DIR must be an absolute directory",
        ));
    }
    let directory = tokio::fs::canonicalize(directory)
        .await
        .map_err(|_| unavailable("PUMAS_BASALT_CUDA_LIB_DIR cannot be resolved"))?;
    if !tokio::fs::metadata(&directory)
        .await
        .is_ok_and(|metadata| metadata.is_dir())
    {
        return Err(unavailable("PUMAS_BASALT_CUDA_LIB_DIR is not a directory"));
    }
    // A loader path entry, so never Windows' verbatim (`\\?\`) form.
    Ok(crate::platform::paths::child_process_path(&directory))
}

/// The directories `platform`'s loader searches for a library the engine
/// loads, in its order, before any system lookup: the CUDA library directory
/// Pumas puts on the loader path; on Windows also the engine's own folder,
/// the system folder and `PATH`.
pub fn host_library_dirs(
    platform: ArchivePlatform,
    engine: &Path,
    cuda_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = cuda_dir.map(Path::to_path_buf).into_iter().collect();
    if platform.is_windows() {
        dirs.extend(engine.parent().map(Path::to_path_buf));
        if let Some(root) = std::env::var_os("SystemRoot") {
            dirs.push(PathBuf::from(root).join("System32"));
        }
        dirs.extend(
            std::env::var_os("PATH")
                .map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
                .unwrap_or_default(),
        );
    }
    dirs
}

/// Whether `name` is found in `dirs`, or on Linux where the system loader
/// finds it (its cache and standard directories).
fn host_library_found(platform: ArchivePlatform, dirs: &[PathBuf], name: &str) -> bool {
    crate::platform::host_program::locate_file_in(dirs.iter().cloned(), name).is_some()
        || (!platform.is_windows() && cfg!(target_os = "linux") && host_system_library(name))
}

#[cfg(target_os = "linux")]
fn host_system_library(name: &str) -> bool {
    crate::native_elf::host_library(name).is_some()
}

#[cfg(not(target_os = "linux"))]
fn host_system_library(_name: &str) -> bool {
    false
}

/// The flags the installed server declares in its help and, when that names
/// no slot setting, the flags the engine lists, or why neither could be read.
/// Both run in the launch's own environment.
async fn declared_flags(
    config: &crate::process::BinaryLaunchConfig,
    engine: &Path,
) -> Result<DeclaredFlags, String> {
    use std::{process::Stdio, time::Duration};
    let command = |program: &Path, args: &[&str]| {
        let mut command = std::process::Command::new(program);
        // The owned environment first: it clears the inherited one, so the
        // launch's own variables go on after it.
        crate::platform::child_environment::apply_owned_child_environment(&mut command);
        command
            .envs(&config.env_vars)
            .env("PYTHONNOUSERSITE", "1")
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .current_dir(&config.version_dir)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        command
    };
    async fn output_of(command: std::process::Command, label: &str) -> Result<String, String> {
        let mut command = tokio::process::Command::from(command);
        command.kill_on_drop(true);
        let output = tokio::time::timeout(Duration::from_secs(30), command.output())
            .await
            .map_err(|_| format!("{label} did not answer within 30 seconds"))?
            .map_err(|error| format!("{label} could not run: {error}"))?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        } else {
            Err(format!("{label} failed ({})", output.status))
        }
    }
    let mut flags = DeclaredFlags::default();
    let help = output_of(
        command(&config.binary_path, &["-B", "-m", "serve.server", "--help"]),
        "The Basalt server's --help",
    )
    .await;
    if let Ok(help) = &help {
        flags.read(help);
    }
    if flags.declares("max-running") || flags.declares("parallel") {
        return Ok(flags);
    }
    match output_of(command(engine, &["--list-flags"]), "basalt --list-flags").await {
        Ok(listed) => {
            flags.read(&listed);
            Ok(flags)
        }
        // A release before 0.7 has no flag list; its help is what it declares.
        Err(_) if help.is_ok() => Ok(flags),
        Err(error) => Err(format!(
            "Pumas could not read which settings this Basalt release accepts ({}; {error}); \
             set Requests at Once to 1 or unset on this profile, or reinstall the release",
            help.unwrap_err()
        )),
    }
}

fn device_unavailable(device: &str) -> crate::PumasError {
    crate::PumasError::DeviceNotAvailable {
        device: device.into(),
    }
}

#[cfg(test)]
#[path = "basalt_distribution_tests.rs"]
mod tests;
