//! Strata's managed source build (ADR 0012).
//!
//! Strata's looped-adapter fork publishes no binaries, so an install builds
//! the listed commit on this host:
//!
//! 1. Before anything is downloaded, the host's own tools are checked: git,
//!    CMake, a C++20 compiler and Python 3 with venv. A missing or too-old
//!    tool refuses the install with its name and version.
//! 2. The CUDA toolkit is assembled from NVIDIA's wheels on PyPI. They are a
//!    verified download set (each wheel's SHA-256 as the index publishes it),
//!    resumed like every other runtime download. The newest CUDA 13 release
//!    of each is taken and recorded; nothing is pinned.
//! 3. The source is fetched at the listed commit with git, which checks every
//!    object against the commit's hash, and the engine is compiled for this
//!    host's GPUs.
//! 4. The version keeps the engine, Strata's API server and its Python
//!    environment, the CUDA libraries the engine loads, and `BUILD.json`,
//!    which names the commit, every toolkit wheel, the tool versions and the
//!    build options. The toolkit and the build tree are removed.

use super::onnx_cuda::CudaWheelSources;
use super::python_index::{
    best_wheel, platform_versions, IndexFile, PackageIndex, PyVersion, WheelPlatform,
};
use super::{ExtractionBudget, TorchCleanupTasks, VersionInstaller};
use pumas_library::acquisition::{
    AcquisitionHttpSource, ArtifactFile, ArtifactManifest, ArtifactRevisionEvidence,
    ArtifactSourceIdentity, FileVerificationRequirement, RevisionStrength, Sha256Evidence,
};
use pumas_library::models::GitHubRelease;
use pumas_library::strata_distribution as strata;
use pumas_library::{PumasError, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

/// The wheels that form the compiler: they are released together and must be
/// the same version.
const COMPILER_WHEELS: [&str; 3] = ["nvidia-cuda-nvcc", "nvidia-nvvm", "nvidia-cuda-crt"];
/// Memory allowed per compile job. One job of the engine build peaked at
/// 2.1 GiB (commit aebf1cfa, CUDA 13.4, sm_120; ADR 0012); the margin covers
/// translation units that grow. Jobs are bounded by the memory available
/// when the build starts.
const COMPILE_JOB_BYTES: u64 = 3 << 30;
/// The toolkit's root inside the extracted wheels.
const TOOLKIT_ROOT: &str = "nvidia/cu13";

fn refused(message: impl Into<String>) -> PumasError {
    PumasError::InstallationFailed {
        message: message.into(),
    }
}

/// One NVIDIA wheel of the build toolkit, as the package index lists it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ToolkitWheel {
    pub(super) project: String,
    pub(super) version: String,
    pub(super) filename: String,
    pub(super) url: String,
    pub(super) sha256: String,
    pub(super) size: Option<u64>,
}

/// The host tools a build uses, with the versions they reported.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct HostTools {
    pub(super) git: String,
    pub(super) cmake: String,
    pub(super) compiler: String,
    pub(super) python: String,
}

/// Everything an install of one listed version needs.
pub(super) struct StrataDownload {
    pub(super) commit: String,
    pub(super) wheels: Vec<ToolkitWheel>,
    pub(super) tools: HostTools,
    pub(super) manifest: ArtifactManifest,
    pub(super) sources: Vec<AcquisitionHttpSource>,
}

/// Resolve the download set of a listed version: check the host, then choose
/// the toolkit wheels.
pub(super) async fn download_set(
    release: &GitHubRelease,
    sources: &CudaWheelSources,
) -> Result<StrataDownload> {
    let commit = strata::listed_commit(release)
        .ok_or_else(|| {
            refused(format!(
                "{} does not name a commit of {}; refresh the Strata versions and install again",
                release.tag_name,
                strata::SOURCE_REF
            ))
        })?
        .to_owned();
    let host = tokio::task::spawn_blocking(strata::HostFacts::probe)
        .await
        .map_err(|error| refused(format!("could not read the host GPU facts: {error}")))?;
    if let Some(reason) = strata::host_refusal(&host) {
        return Err(refused(reason));
    }
    let tools = tokio::task::spawn_blocking(probe_host_tools)
        .await
        .map_err(|error| refused(format!("could not check the build tools: {error}")))?
        .map_err(refused)?;
    let platform = WheelPlatform::cuda_host()
        .ok_or_else(|| refused("NVIDIA publishes CUDA toolkit wheels for Linux x64 only here"))?;
    let index = PackageIndex::new(
        &sources.wheel_index,
        sources.client()?,
        sources.cache.clone(),
    )?;
    let mut listed = Vec::new();
    for project in strata::TOOLKIT_WHEELS {
        let files = index.files(project).await?.ok_or_else(|| {
            refused(format!(
                "{} lists no {project}; the CUDA toolkit cannot be assembled",
                index.display()
            ))
        })?;
        listed.push((project, files));
    }
    let wheels = choose_wheels(&listed, platform)?;
    let manifest = manifest(&commit, &wheels)?;
    let sources = wheels
        .iter()
        .map(|wheel| AcquisitionHttpSource {
            url: wheel.url.clone(),
            authorization: None,
        })
        .collect();
    Ok(StrataDownload {
        commit,
        wheels,
        tools,
        manifest,
        sources,
    })
}

fn same_release(version: &PyVersion, major: u64, minor: u64) -> bool {
    version.major() == major && minor_of(version) == Some(minor)
}

fn minor_of(version: &PyVersion) -> Option<u64> {
    version.as_str().split('.').nth(1)?.parse().ok()
}

/// Choose the toolkit: the newest CUDA 13 version every compiler wheel has,
/// the newest runtime of that same minor release, and the newest CUDA 13
/// cuBLAS and C++ core libraries.
fn choose_wheels(
    listed: &[(&str, Vec<IndexFile>)],
    platform: WheelPlatform,
) -> Result<Vec<ToolkitWheel>> {
    let major = u64::from(strata::CUDA_MAJOR);
    let versions = |project: &str| -> Vec<PyVersion> {
        listed
            .iter()
            .find(|(name, _)| *name == project)
            .map(|(_, files)| platform_versions(files, platform))
            .unwrap_or_default()
            .into_iter()
            .filter(|version| version.major() == major)
            .collect()
    };
    let compiler = versions(COMPILER_WHEELS[0])
        .into_iter()
        .find(|version| {
            COMPILER_WHEELS[1..]
                .iter()
                .all(|project| versions(project).contains(version))
        })
        .ok_or_else(|| {
            refused(format!(
                "no CUDA {major} release has all of {} for this host",
                COMPILER_WHEELS.join(", ")
            ))
        })?;
    let compiler_minor = minor_of(&compiler).ok_or_else(|| {
        refused(format!(
            "CUDA compiler version {} has no minor part",
            compiler.as_str()
        ))
    })?;
    let mut chosen = Vec::new();
    for project in strata::TOOLKIT_WHEELS {
        let version = if COMPILER_WHEELS.contains(&project) {
            compiler.clone()
        } else if project == "nvidia-cuda-runtime" {
            versions(project)
                .into_iter()
                .find(|version| same_release(version, major, compiler_minor))
                .ok_or_else(|| {
                    refused(format!(
                        "no {project} of CUDA {major}.{compiler_minor}, the compiler's release"
                    ))
                })?
        } else {
            versions(project).into_iter().next().ok_or_else(|| {
                refused(format!(
                    "no CUDA {major} release of {project} for this host"
                ))
            })?
        };
        let files = &listed
            .iter()
            .find(|(name, _)| *name == project)
            .ok_or_else(|| refused(format!("{project} was not listed")))?
            .1;
        let file = best_wheel(files, &version, platform).ok_or_else(|| {
            refused(format!(
                "{project} {} has no wheel for this host",
                version.as_str()
            ))
        })?;
        let sha256 = file.sha256.clone().ok_or_else(|| {
            refused(format!(
                "the index publishes no SHA-256 for {}; it cannot be verified",
                file.filename
            ))
        })?;
        chosen.push(ToolkitWheel {
            project: project.to_owned(),
            version: version.as_str().to_owned(),
            filename: file.filename.clone(),
            url: file.url.to_string(),
            sha256,
            size: file.size,
        });
    }
    Ok(chosen)
}

fn manifest(commit: &str, wheels: &[ToolkitWheel]) -> Result<ArtifactManifest> {
    let invalid = |error: pumas_library::acquisition::ManifestValidationError| {
        refused(format!(
            "the Strata toolkit download set is not valid: {error}"
        ))
    };
    let mut set = Sha256::new();
    set.update(commit.as_bytes());
    for wheel in wheels {
        set.update(b"\n");
        set.update(wheel.filename.as_bytes());
        set.update(b"\0");
        set.update(wheel.sha256.as_bytes());
    }
    let source = ArtifactSourceIdentity::new(
        "strata",
        strata::SOURCE_REPO,
        ArtifactRevisionEvidence::new(
            "pumas.strata.toolkit_set.sha256",
            format!("{:x}", set.finalize()),
            RevisionStrength::Weak,
        )
        .map_err(invalid)?,
    )
    .map_err(invalid)?;
    let files = wheels
        .iter()
        .map(|wheel| {
            ArtifactFile::new(
                wheel.filename.clone(),
                format!("python-index:{}:{}", wheel.project, wheel.filename),
                wheel.size,
                Some(
                    Sha256Evidence::new("python.package_index.sha256", wheel.sha256.clone())
                        .map_err(invalid)?,
                ),
                FileVerificationRequirement::Sha256,
            )
            .map_err(invalid)
        })
        .collect::<Result<Vec<_>>>()?;
    ArtifactManifest::new(source, files).map_err(invalid)
}

/// Run a tool and return the first line it printed, or why it could not run.
fn tool_line(program: &str, args: &[&str]) -> std::result::Result<String, String> {
    let mut command = Command::new(program);
    pumas_library::platform::child_environment::apply_owned_child_environment(&mut command);
    let output = command
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|error| format!("{program} is not available ({error})"))?;
    if !output.status.success() {
        return Err(format!(
            "{program} {} failed ({})",
            args.join(" "),
            output.status
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(text.lines().next().unwrap_or_default().trim().to_owned())
}

/// The leading `major.minor` of the first version-looking word in `line`.
fn version_in(line: &str) -> Option<(u32, u32)> {
    line.split(|c: char| c.is_whitespace() || c == '(' || c == ')')
        .find_map(|word| {
            let mut parts = word.split('.');
            let major = parts.next()?.parse().ok()?;
            let minor = parts
                .next()?
                .chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
                .parse()
                .ok()?;
            Some((major, minor))
        })
}

const HOST_TOOLS_HINT: &str =
    "Install it with the system's package manager (on Ubuntu or Mint: sudo apt install git \
     cmake build-essential python3-venv), then install Strata again";

/// Check the host's build tools before anything is downloaded.
pub(super) fn probe_host_tools() -> std::result::Result<HostTools, String> {
    let missing =
        |reason: String| format!("Strata is built on this computer: {reason}. {HOST_TOOLS_HINT}");
    let git = tool_line("git", &["--version"]).map_err(missing)?;
    let cmake = tool_line("cmake", &["--version"]).map_err(missing)?;
    let (cmake_major, cmake_minor) = version_in(&cmake)
        .ok_or_else(|| missing(format!("cmake reported no version ({cmake})")))?;
    if (cmake_major, cmake_minor) < strata::MIN_CMAKE {
        return Err(missing(format!(
            "CMake {cmake_major}.{cmake_minor} is installed; the engine needs {}.{} or newer",
            strata::MIN_CMAKE.0,
            strata::MIN_CMAKE.1
        )));
    }
    let compiler = tool_line("c++", &["--version"]).map_err(missing)?;
    let (compiler_major, _) = version_in(&compiler)
        .ok_or_else(|| missing(format!("c++ reported no version ({compiler})")))?;
    let lower = compiler.to_ascii_lowercase();
    let needed = if lower.contains("clang") { 14 } else { 11 };
    if compiler_major < needed {
        return Err(missing(format!(
            "the C++ compiler is {compiler}; the engine is C++20 and needs GCC 11 or Clang 14 \
             or newer"
        )));
    }
    let python = tool_line(
        "python3",
        &[
            "-I",
            "-c",
            "import sys, venv; print('Python %d.%d' % sys.version_info[:2])",
        ],
    )
    .map_err(|reason| {
        missing(format!(
            "{reason}; Strata's server needs Python 3 with venv"
        ))
    })?;
    let (python_major, python_minor) =
        version_in(&python).ok_or_else(|| missing(format!("python3 reported {python}")))?;
    if (python_major, python_minor) < strata::MIN_PYTHON {
        return Err(missing(format!(
            "{python} is installed; Strata's server needs Python {}.{} or newer",
            strata::MIN_PYTHON.0,
            strata::MIN_PYTHON.1
        )));
    }
    Ok(HostTools {
        git,
        cmake,
        compiler,
        python,
    })
}

/// Unpack one toolkit wheel's `nvidia/` tree into `prefix`, keeping the
/// executable bits of the compiler's programs. Links and paths that leave the
/// prefix are refused.
pub(super) fn extract_toolkit_wheel(file: File, wheel: &str, prefix: &Path) -> Result<()> {
    use std::io::Write;
    let mut budget = ExtractionBudget::for_archive(&file, prefix)?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|error| refused(format!("{wheel} is not a readable wheel: {error}")))?;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| refused(format!("{wheel}: {error}")))?;
        let relative = entry
            .enclosed_name()
            .ok_or_else(|| refused(format!("{wheel}: entry {index} leaves the wheel")))?;
        if !relative.starts_with("nvidia") {
            continue;
        }
        budget.admit(entry.size())?;
        let out = prefix.join(&relative);
        if entry.is_dir() {
            std::fs::create_dir_all(&out).map_err(|error| PumasError::io_with_path(error, &out))?;
            continue;
        }
        if super::onnx_cuda::is_link(&entry) {
            return Err(refused(format!(
                "{wheel}: {} is a link",
                relative.display()
            )));
        }
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| PumasError::io_with_path(error, parent))?;
        }
        let mut target =
            File::create(&out).map_err(|error| PumasError::io_with_path(error, &out))?;
        std::io::copy(&mut entry, &mut target)
            .map_err(|error| PumasError::io_with_path(error, &out))?;
        target
            .flush()
            .map_err(|error| PumasError::io_with_path(error, &out))?;
        #[cfg(unix)]
        if entry.unix_mode().is_some_and(|mode| mode & 0o111 != 0) {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o755))
                .map_err(|error| PumasError::io_with_path(error, &out))?;
        }
    }
    Ok(())
}

/// Give the toolkit's versioned libraries the development names CMake links
/// against (`libcudart.so` for `libcudart.so.13`).
fn link_development_names(toolkit: &Path) -> Result<()> {
    let lib = toolkit.join("lib");
    let entries = std::fs::read_dir(&lib).map_err(|error| PumasError::io_with_path(error, &lib))?;
    for entry in entries {
        let entry = entry.map_err(|error| PumasError::io_with_path(error, &lib))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some((stem, _)) = name.split_once(".so.") else {
            continue;
        };
        let development = lib.join(format!("{stem}.so"));
        if !development.exists() {
            #[cfg(unix)]
            std::os::unix::fs::symlink(&name, &development)
                .map_err(|error| PumasError::io_with_path(error, &development))?;
        }
    }
    Ok(())
}

/// What `BUILD.json` records about a build.
#[derive(Debug, Serialize)]
struct BuildRecord<'a> {
    schema_version: u32,
    source_repo: &'a str,
    source_ref: &'a str,
    commit: &'a str,
    cuda_major: u32,
    cuda_architectures: &'a str,
    cmake_options: &'a [String],
    compile_jobs: usize,
    toolkit_wheels: &'a [ToolkitWheel],
    host_tools: &'a HostTools,
    built_at: String,
    build_seconds: u64,
}

/// The parts of the install the build step needs from the installer.
pub(super) struct BuildContext<'a> {
    pub(super) cleanup: &'a Arc<TorchCleanupTasks>,
    pub(super) log_path: &'a Path,
    pub(super) cancel: &'a AtomicBool,
    pub(super) shutdown: &'a AtomicBool,
}

/// Build the version into `stage` from the verified toolkit wheels.
pub(super) fn build(
    stage: &Path,
    commit: &str,
    tools: &HostTools,
    wheels: &[ToolkitWheel],
    files: Vec<File>,
    context: &BuildContext<'_>,
) -> Result<()> {
    let started = std::time::Instant::now();
    let run = |command: Command, cwd: &Path, label: &str| {
        VersionInstaller::run_owned_install_child(
            command,
            cwd,
            label,
            None,
            context.cleanup,
            context.log_path,
            context.cancel,
            context.shutdown,
        )
    };
    let work = stage.join(".build");
    let toolkit_prefix = work.join("toolkit");
    for (file, wheel) in files.into_iter().zip(wheels) {
        extract_toolkit_wheel(file, &wheel.filename, &toolkit_prefix)?;
    }
    let toolkit = toolkit_prefix.join(TOOLKIT_ROOT);
    link_development_names(&toolkit)?;

    // The source at the listed commit. git checks every object it receives
    // against the commit's hash; the checked-out HEAD must be that commit.
    let source = work.join("source");
    std::fs::create_dir_all(&source).map_err(|error| PumasError::io_with_path(error, &source))?;
    let git = |args: &[&str]| {
        let mut command = Command::new("git");
        command
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null");
        command
    };
    run(
        git(&["init", "-q", "."]),
        &source,
        "Preparing the Strata source",
    )?;
    let remote = format!("https://github.com/{}.git", strata::SOURCE_REPO);
    run(
        git(&["fetch", "-q", "--depth", "1", "--no-tags", &remote, commit]),
        &source,
        "Fetching the Strata source",
    )?;
    run(
        git(&[
            "-c",
            "advice.detachedHead=false",
            "checkout",
            "-q",
            "--detach",
            "FETCH_HEAD",
        ]),
        &source,
        "Checking out the Strata source",
    )?;
    let head = std::fs::read_to_string(source.join(".git/HEAD"))
        .map_err(|error| PumasError::io_with_path(error, &source))?;
    if head.trim() != commit {
        return Err(refused(format!(
            "the fetched source is at {}, not the listed commit {commit}",
            head.trim()
        )));
    }

    // The engine, for this host's GPUs, with jobs bounded by free memory.
    let host = strata::HostFacts::probe();
    let archs = host
        .gpus
        .as_deref()
        .and_then(strata::cuda_architectures)
        .ok_or_else(|| refused("no NVIDIA GPU of a supported compute capability is visible"))?;
    let jobs = strata::build_jobs(
        strata::available_memory(),
        std::thread::available_parallelism().map_or(1, usize::from),
        COMPILE_JOB_BYTES,
    );
    let build_dir = work.join("build");
    let nvcc = toolkit.join("bin/nvcc");
    let options = vec![
        "-DCMAKE_BUILD_TYPE=Release".to_owned(),
        "-DSTRATA_ENABLE_CUDA=ON".to_owned(),
        "-DSTRATA_BUILD_TESTS=OFF".to_owned(),
        format!("-DCMAKE_CUDA_ARCHITECTURES={archs}"),
        // The engine finds the CUDA libraries kept beside it, not the build
        // toolkit, which is removed after the build.
        "-DCMAKE_SKIP_BUILD_RPATH=ON".to_owned(),
        format!(
            "-DCMAKE_EXE_LINKER_FLAGS=-Wl,-rpath,$ORIGIN/../{}",
            strata::CUDA_LIBRARY_DIR
        ),
    ];
    let cmake = |args: Vec<String>| {
        let mut command = Command::new("cmake");
        command
            .args(args)
            .env("CUDACXX", &nvcc)
            .env("CUDA_HOME", &toolkit)
            .env("CUDA_PATH", &toolkit)
            .env("CUDAToolkit_ROOT", &toolkit);
        command
    };
    let mut configure = vec![
        "-S".to_owned(),
        source.join("engine").to_string_lossy().into_owned(),
        "-B".to_owned(),
        build_dir.to_string_lossy().into_owned(),
        format!("-DCMAKE_CUDA_COMPILER={}", nvcc.display()),
        format!("-DCUDAToolkit_ROOT={}", toolkit.display()),
    ];
    configure.extend(options.iter().cloned());
    run(
        cmake(configure),
        &work,
        "Configuring the Strata engine build",
    )?;
    run(
        cmake(vec![
            "--build".to_owned(),
            build_dir.to_string_lossy().into_owned(),
            "--target".to_owned(),
            "strata".to_owned(),
            "-j".to_owned(),
            jobs.to_string(),
        ]),
        &work,
        "Compiling the Strata engine",
    )?;

    // Assemble the version.
    let engine = stage.join(strata::ENGINE);
    copy_file(&build_dir.join("strata"), &engine, true)?;
    copy_tree(
        &source.join(strata::TERMINAL_DIR),
        &stage.join(strata::TERMINAL_DIR),
    )?;
    let libraries = stage.join(strata::CUDA_LIBRARY_DIR);
    std::fs::create_dir_all(&libraries)
        .map_err(|error| PumasError::io_with_path(error, &libraries))?;
    let toolkit_lib = toolkit.join("lib");
    let entries = std::fs::read_dir(&toolkit_lib)
        .map_err(|error| PumasError::io_with_path(error, &toolkit_lib))?;
    for entry in entries {
        let entry = entry.map_err(|error| PumasError::io_with_path(error, &toolkit_lib))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let versioned = name.contains(".so.");
        if versioned
            && strata::RUNTIME_LIBRARY_PREFIXES
                .iter()
                .any(|prefix| name.starts_with(&format!("{prefix}.")))
        {
            copy_file(&entry.path(), &libraries.join(&name), false)?;
        }
    }
    VersionInstaller::prepare_server_python(
        stage,
        &stage.join(strata::SERVER_REQUIREMENTS),
        "Strata",
        context.cleanup,
        context.log_path,
        context.cancel,
        context.shutdown,
    )?;
    let record = BuildRecord {
        schema_version: 1,
        source_repo: strata::SOURCE_REPO,
        source_ref: strata::SOURCE_REF,
        commit,
        cuda_major: strata::CUDA_MAJOR,
        cuda_architectures: &archs,
        cmake_options: &options,
        compile_jobs: jobs,
        toolkit_wheels: wheels,
        host_tools: tools,
        built_at: chrono::Utc::now().to_rfc3339(),
        build_seconds: started.elapsed().as_secs(),
    };
    let record_path = stage.join(strata::BUILD_RECORD);
    std::fs::write(&record_path, serde_json::to_vec_pretty(&record)?)
        .map_err(|error| PumasError::io_with_path(error, &record_path))?;
    std::fs::remove_dir_all(&work).map_err(|error| PumasError::io_with_path(error, &work))?;
    Ok(())
}

fn copy_file(from: &Path, to: &Path, executable: bool) -> Result<()> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent).map_err(|error| PumasError::io_with_path(error, parent))?;
    }
    std::fs::copy(from, to).map_err(|error| PumasError::io_with_path(error, from))?;
    #[cfg(unix)]
    if executable {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(to, std::fs::Permissions::from_mode(0o755))
            .map_err(|error| PumasError::io_with_path(error, to))?;
    }
    #[cfg(not(unix))]
    let _ = executable;
    Ok(())
}

/// Copy a source tree of regular files and directories. A link in the
/// source would make the installed version depend on something outside it,
/// so links are refused.
fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    let mut pending: Vec<(PathBuf, PathBuf)> = vec![(from.to_path_buf(), to.to_path_buf())];
    while let Some((source, destination)) = pending.pop() {
        std::fs::create_dir_all(&destination)
            .map_err(|error| PumasError::io_with_path(error, &destination))?;
        let entries =
            std::fs::read_dir(&source).map_err(|error| PumasError::io_with_path(error, &source))?;
        for entry in entries {
            let entry = entry.map_err(|error| PumasError::io_with_path(error, &source))?;
            let kind = entry
                .file_type()
                .map_err(|error| PumasError::io_with_path(error, entry.path()))?;
            let target = destination.join(entry.file_name());
            if kind.is_dir() {
                pending.push((entry.path(), target));
            } else if kind.is_file() {
                #[cfg(unix)]
                let executable = {
                    use std::os::unix::fs::PermissionsExt;
                    entry
                        .metadata()
                        .map_err(|error| PumasError::io_with_path(error, entry.path()))?
                        .permissions()
                        .mode()
                        & 0o111
                        != 0
                };
                #[cfg(not(unix))]
                let executable = false;
                copy_file(&entry.path(), &target, executable)?;
            } else {
                return Err(refused(format!(
                    "the Strata source has a link at {}; it cannot be installed",
                    entry.path().display()
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_versions_are_read_from_their_banners() {
        assert_eq!(version_in("cmake version 3.28.3"), Some((3, 28)));
        assert_eq!(
            version_in("c++ (Ubuntu 13.3.0-6ubuntu2~24.04.1) 13.3.0"),
            Some((13, 3))
        );
        assert_eq!(
            version_in("Ubuntu clang version 18.1.3 (1ubuntu1)"),
            Some((18, 1))
        );
        assert_eq!(version_in("Python 3.12"), Some((3, 12)));
        assert_eq!(version_in("git version 2.43.0"), Some((2, 43)));
        assert_eq!(version_in("no version here"), None);
    }

    fn file(project: &str, version: &str, sha: char) -> IndexFile {
        let filename = format!(
            "{}-{version}-py3-none-manylinux2014_x86_64.manylinux_2_17_x86_64.whl",
            project.replace('-', "_")
        );
        IndexFile {
            url: format!("https://files.example/{filename}").parse().unwrap(),
            wheel: super::super::python_index::WheelName::parse(&filename),
            filename,
            sha256: Some(sha.to_string().repeat(64)),
            size: Some(1),
            upload_time: None,
            yanked: false,
            core_metadata: None,
        }
    }

    #[test]
    fn the_toolkit_is_the_newest_release_every_compiler_wheel_has() {
        let platform = WheelPlatform::for_target("linux", "x86_64").unwrap();
        let listed = vec![
            (
                "nvidia-cuda-nvcc",
                vec![
                    file("nvidia-cuda-nvcc", "13.5.37", 'a'),
                    file("nvidia-cuda-nvcc", "13.4.59", 'a'),
                    file("nvidia-cuda-nvcc", "12.9.86", 'a'),
                ],
            ),
            // nvvm has not published 13.5 yet: the compiler stays on 13.4.
            ("nvidia-nvvm", vec![file("nvidia-nvvm", "13.4.59", 'b')]),
            (
                "nvidia-cuda-crt",
                vec![
                    file("nvidia-cuda-crt", "13.5.37", 'c'),
                    file("nvidia-cuda-crt", "13.4.59", 'c'),
                ],
            ),
            (
                "nvidia-cuda-runtime",
                vec![
                    file("nvidia-cuda-runtime", "13.5.37", 'd'),
                    file("nvidia-cuda-runtime", "13.4.49", 'd'),
                ],
            ),
            (
                "nvidia-cublas",
                vec![
                    file("nvidia-cublas", "13.10.1.6", 'e'),
                    file("nvidia-cublas", "12.9.1.4", 'e'),
                ],
            ),
            (
                "nvidia-cuda-cccl",
                vec![file("nvidia-cuda-cccl", "13.3.5.0.6", 'f')],
            ),
        ];
        let chosen = choose_wheels(&listed, platform).unwrap();
        let versions: Vec<(&str, &str)> = chosen
            .iter()
            .map(|wheel| (wheel.project.as_str(), wheel.version.as_str()))
            .collect();
        assert_eq!(
            versions,
            [
                ("nvidia-cuda-nvcc", "13.4.59"),
                ("nvidia-nvvm", "13.4.59"),
                ("nvidia-cuda-crt", "13.4.59"),
                ("nvidia-cuda-runtime", "13.4.49"),
                ("nvidia-cublas", "13.10.1.6"),
                ("nvidia-cuda-cccl", "13.3.5.0.6"),
            ]
        );
        let manifest = manifest(&"a".repeat(40), &chosen).unwrap();
        assert_eq!(manifest.files().len(), 6);
    }

    #[test]
    fn a_missing_wheel_or_digest_is_refused_with_its_name() {
        let platform = WheelPlatform::for_target("linux", "x86_64").unwrap();
        let mut listed = vec![
            (
                "nvidia-cuda-nvcc",
                vec![file("nvidia-cuda-nvcc", "13.4.59", 'a')],
            ),
            ("nvidia-nvvm", vec![file("nvidia-nvvm", "13.4.59", 'b')]),
            (
                "nvidia-cuda-crt",
                vec![file("nvidia-cuda-crt", "13.4.59", 'c')],
            ),
            (
                "nvidia-cuda-runtime",
                vec![file("nvidia-cuda-runtime", "13.5.1", 'd')],
            ),
            (
                "nvidia-cublas",
                vec![file("nvidia-cublas", "13.10.1.6", 'e')],
            ),
            (
                "nvidia-cuda-cccl",
                vec![file("nvidia-cuda-cccl", "13.3.5.0.6", 'f')],
            ),
        ];
        let error = choose_wheels(&listed, platform).unwrap_err().to_string();
        assert!(
            error.contains("nvidia-cuda-runtime of CUDA 13.4"),
            "{error}"
        );
        listed[3].1 = vec![file("nvidia-cuda-runtime", "13.4.49", 'd')];
        listed[4].1[0].sha256 = None;
        let error = choose_wheels(&listed, platform).unwrap_err().to_string();
        assert!(error.contains("no SHA-256"), "{error}");
    }

    #[test]
    fn toolkit_wheels_unpack_inside_the_prefix_with_their_programs_executable() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let wheel = dir.path().join("w.whl");
        {
            let mut zip = zip::ZipWriter::new(File::create(&wheel).unwrap());
            let exec = zip::write::SimpleFileOptions::default().unix_permissions(0o755);
            let plain = zip::write::SimpleFileOptions::default().unix_permissions(0o644);
            zip.start_file("nvidia/cu13/bin/nvcc", exec).unwrap();
            zip.write_all(b"#!/bin/sh\n").unwrap();
            zip.start_file("nvidia/cu13/lib/libcudart.so.13", plain)
                .unwrap();
            zip.write_all(&[0; 4096]).unwrap();
            zip.start_file("w-1.dist-info/RECORD", plain).unwrap();
            zip.write_all(b"x").unwrap();
            zip.finish().unwrap();
        }
        let prefix = dir.path().join("toolkit");
        extract_toolkit_wheel(File::open(&wheel).unwrap(), "w.whl", &prefix).unwrap();
        let nvcc = prefix.join("nvidia/cu13/bin/nvcc");
        assert!(nvcc.is_file());
        assert!(!prefix.join("w-1.dist-info").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_ne!(
                std::fs::metadata(&nvcc).unwrap().permissions().mode() & 0o111,
                0
            );
            link_development_names(&prefix.join("nvidia/cu13")).unwrap();
            assert!(prefix.join("nvidia/cu13/lib/libcudart.so").exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_the_source_tree_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("terminal");
        std::fs::create_dir_all(source.join("serve")).unwrap();
        std::fs::write(source.join("serve/server.py"), b"print()").unwrap();
        copy_tree(&source, &dir.path().join("copy")).unwrap();
        assert!(dir.path().join("copy/serve/server.py").is_file());
        std::os::unix::fs::symlink("/etc/passwd", source.join("escape")).unwrap();
        let error = copy_tree(&source, &dir.path().join("copy2"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("link"), "{error}");
    }
}
