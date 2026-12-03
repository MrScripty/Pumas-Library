//! Strata as a managed source build (ADR 0012).
//!
//! The Strata fork that runs recurrent-depth loop adapters
//! (`alesha-pro/Strata`, branch `feat/looped-qwen4exp`, MIT) publishes no
//! binaries. Pumas builds it on the user's machine from the declared git ref:
//! the ref's current head is listed as the installable version (nothing is
//! pinned), the source is fetched at that exact commit, and the engine is
//! compiled with a CUDA toolkit assembled from NVIDIA's wheels inside the
//! version directory. The installed version keeps the engine, Strata's own
//! API server (`terminal/`), a Python environment for it, the CUDA libraries
//! the engine loads, and a build record naming every input.
//!
//! The facts in this module are shared by the installer (what to build and
//! check), the version listing (whether this host can build it) and the
//! launcher (how to start a model). Nothing here is specific to one model:
//! a model's files come from its component declaration.

use std::path::{Path, PathBuf};

use crate::models::GitHubRelease;

/// The repository whose ref is built.
pub const SOURCE_REPO: &str = "alesha-pro/Strata";
/// The declared ref. Its head at listing time is the installable version.
pub const SOURCE_REF: &str = "feat/looped-qwen4exp";
/// The CUDA major version builds target. CUDA 13 generates code for compute
/// capability 7.5 and newer.
pub const CUDA_MAJOR: u32 = 13;
pub const MIN_COMPUTE_CAPABILITY: (i32, i32) = (7, 5);
/// The oldest CMake the engine's build files accept (`cmake_minimum_required`).
pub const MIN_CMAKE: (u32, u32) = (3, 24);
/// The oldest Python Strata's server runs on.
pub const MIN_PYTHON: (u32, u32) = (3, 10);

/// Paths inside an installed version.
pub const ENGINE: &str = "engine/strata";
pub const TERMINAL_DIR: &str = "terminal";
pub const SERVER: &str = "terminal/serve/server.py";
pub const SERVER_REQUIREMENTS: &str = "terminal/requirements.txt";
pub const SERVER_PYTHON: &str = ".venv/bin/python";
pub const PACK_TOOL: &str = "terminal/tools/iq_pack.py";
pub const EXPERT_PROFILE: &str = "terminal/data/expert-profile.bin";
pub const CUDA_LIBRARY_DIR: &str = "cuda/lib";
pub const BUILD_RECORD: &str = "BUILD.json";

/// Files an installed version needs before it can serve. A version missing one
/// is reported as incomplete instead of failing at launch.
pub const REQUIRED_FILES: [&str; 6] = [
    ENGINE,
    SERVER,
    SERVER_PYTHON,
    PACK_TOOL,
    EXPERT_PROFILE,
    BUILD_RECORD,
];

/// NVIDIA's wheels that make up the build toolkit: the compiler and its
/// front ends, the CUDA runtime and cuBLAS (headers and libraries the engine
/// links), and the C++ core libraries CUDA code includes. The newest release
/// of each for [`CUDA_MAJOR`] is taken; the choice is recorded in the build
/// record.
pub const TOOLKIT_WHEELS: [&str; 6] = [
    "nvidia-cuda-nvcc",
    "nvidia-nvvm",
    "nvidia-cuda-crt",
    "nvidia-cuda-runtime",
    "nvidia-cublas",
    "nvidia-cuda-cccl",
];

/// The shared libraries the engine loads at run time, kept in
/// [`CUDA_LIBRARY_DIR`] after the build (the rest of the toolkit is removed).
pub const RUNTIME_LIBRARY_PREFIXES: [&str; 3] = ["libcudart.so", "libcublas.so", "libcublasLt.so"];

/// The `runtime` value of a Strata component declaration.
pub const COMPONENTS_RUNTIME: &str = "strata";
pub const SLOT_NATIVE: &str = "native";
pub const SLOT_PLE: &str = "ple";
pub const SLOT_LOOP_ADAPTER: &str = "loop_adapter";

/// Strata's component slots, named after the engine options they fill:
/// `native` is the model's first GGUF shard (`--native`), `ple` the shard
/// holding the n-gram table when the engine cannot find it beside the first
/// (`--ple-gguf`), and `loop_adapter` a recurrent-depth adapter
/// (`--loop-adapter`), usually in another library model's package. An
/// adapter's package is not a model Strata serves alone.
pub const COMPONENT_SLOTS: &[crate::model_library::components::SlotSpec] = {
    use crate::model_library::components::{SlotRole, SlotSpec};
    &[
        SlotSpec {
            id: SLOT_NATIVE,
            required: true,
            role: SlotRole::Weights,
        },
        SlotSpec {
            id: SLOT_PLE,
            required: false,
            role: SlotRole::Weights,
        },
        SlotSpec {
            id: SLOT_LOOP_ADAPTER,
            required: false,
            role: SlotRole::Adapter,
        },
    ]
};

/// Recurrent passes a loop adapter supports (`--loop-passes`). One pass is the
/// base model, which is served by omitting the adapter.
pub const LOOP_PASSES: std::ops::RangeInclusive<u8> = 2..=8;

/// The installable version for a commit of the declared ref:
/// `<ref>-<12 hex digits>+cuda<major>`, with the ref's `/` written as `-`.
pub fn version_tag(commit: &str) -> Option<String> {
    is_commit(commit).then(|| {
        format!(
            "{}-{}+cuda{CUDA_MAJOR}",
            SOURCE_REF.replace('/', "-"),
            &commit[..12]
        )
    })
}

/// The commit prefix a version tag names.
pub fn commit_prefix(tag: &str) -> Option<&str> {
    let rest = tag
        .strip_prefix(SOURCE_REF.replace('/', "-").as_str())?
        .strip_prefix('-')?;
    let (prefix, build) = rest.split_once('+')?;
    (build == format!("cuda{CUDA_MAJOR}")
        && prefix.len() == 12
        && prefix.bytes().all(|b| b.is_ascii_hexdigit()))
    .then_some(prefix)
}

fn is_commit(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The ref's head as the source listing reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceHead {
    pub commit: String,
    pub committed_at: String,
    pub subject: String,
}

/// The listing entry for a source head. The full commit is kept in the
/// release body, so an install builds exactly the commit that was listed.
pub fn source_release(head: &SourceHead) -> Option<GitHubRelease> {
    let tag = version_tag(&head.commit)?;
    Some(GitHubRelease {
        name: format!("{SOURCE_REF} @ {}", &head.commit[..12]),
        body: Some(format!("commit {}\n\n{}", head.commit, head.subject)),
        published_at: head.committed_at.clone(),
        tarball_url: None,
        zipball_url: None,
        prerelease: false,
        assets: Vec::new(),
        html_url: format!("https://github.com/{SOURCE_REPO}/commit/{}", head.commit),
        total_size: None,
        archive_size: None,
        dependencies_size: None,
        unavailable_reason: None,
        install_availability: None,
        tag_name: tag,
    })
}

/// The full commit a listed release names in its body.
pub fn listed_commit(release: &GitHubRelease) -> Option<&str> {
    let commit = release
        .body
        .as_deref()?
        .lines()
        .next()?
        .strip_prefix("commit ")?
        .trim();
    (is_commit(commit) && commit_prefix(&release.tag_name) == Some(&commit[..12])).then_some(commit)
}

/// The host facts that decide whether this host can build and run Strata.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HostFacts {
    pub os: &'static str,
    pub arch: &'static str,
    /// Compute capabilities of the NVIDIA devices; `None` without a driver.
    pub gpus: Option<Vec<(i32, i32)>>,
    /// The newest CUDA `(major, minor)` the driver supports.
    pub driver_cuda: Option<(u32, u32)>,
}

impl HostFacts {
    pub fn probe() -> Self {
        Self {
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            gpus: crate::trellis_cpp_distribution::HostGpu::probe()
                .nvidia_compute_capabilities
                .clone(),
            driver_cuda: driver_cuda(),
        }
    }
}

#[cfg(feature = "onnx-runtime")]
fn driver_cuda() -> Option<(u32, u32)> {
    crate::platform::nvidia_driver::probe().supported_cuda()
}

#[cfg(not(feature = "onnx-runtime"))]
fn driver_cuda() -> Option<(u32, u32)> {
    None
}

const DRIVER_DOWNLOAD_URL: &str = "https://www.nvidia.com/en-us/drivers/";

/// Why this host cannot build or run Strata, if it cannot. Every refusal
/// names what is missing.
pub fn host_refusal(host: &HostFacts) -> Option<String> {
    if host.os != "linux" || host.arch != "x86_64" {
        return Some(format!(
            "Strata's looped-adapter build runs on Linux x86-64 with an NVIDIA GPU; this host is \
             {} {}",
            host.os, host.arch
        ));
    }
    let gpus = match host.gpus.as_deref() {
        Some(gpus) if !gpus.is_empty() => gpus,
        _ => {
            return Some(
                "Strata's CUDA engine needs an NVIDIA GPU, and the NVIDIA driver reports none"
                    .into(),
            )
        }
    };
    if let Some((major, minor)) = gpus
        .iter()
        .copied()
        .find(|capability| *capability < MIN_COMPUTE_CAPABILITY)
    {
        return Some(format!(
            "a GPU of compute capability {major}.{minor} is present; CUDA {CUDA_MAJOR} builds \
             need {}.{} or newer on every visible GPU",
            MIN_COMPUTE_CAPABILITY.0, MIN_COMPUTE_CAPABILITY.1
        ));
    }
    match host.driver_cuda {
        None => Some(format!(
            "the NVIDIA driver did not report its CUDA version; Strata needs a driver that \
             supports CUDA {CUDA_MAJOR}. The driver is part of the operating system and Pumas \
             does not install it: {DRIVER_DOWNLOAD_URL}"
        )),
        Some((major, minor)) if major < CUDA_MAJOR => Some(format!(
            "the NVIDIA driver supports CUDA {major}.{minor}; Strata is built with CUDA \
             {CUDA_MAJOR} and needs a driver that supports it. The driver is part of the \
             operating system and Pumas does not install it: update it from \
             {DRIVER_DOWNLOAD_URL}"
        )),
        Some(_) => None,
    }
}

/// The CUDA architectures to compile for: real code for each distinct GPU on
/// this host (`120-real;89-real`), so no code is compiled at run time.
pub fn cuda_architectures(gpus: &[(i32, i32)]) -> Option<String> {
    let mut archs: Vec<i32> = gpus
        .iter()
        .filter(|capability| **capability >= MIN_COMPUTE_CAPABILITY)
        .map(|(major, minor)| major * 10 + minor)
        .collect();
    archs.sort_unstable();
    archs.dedup();
    (!archs.is_empty()).then(|| {
        archs
            .iter()
            .rev()
            .map(|arch| format!("{arch}-real"))
            .collect::<Vec<_>>()
            .join(";")
    })
}

/// Parallel compile jobs: one per CPU, bounded by the memory available now so
/// the build does not push the machine into swap. `per_job_bytes` is the
/// measured peak of one CUDA compile job.
pub fn build_jobs(available_memory: u64, cpus: usize, per_job_bytes: u64) -> usize {
    let by_memory = usize::try_from(available_memory / per_job_bytes.max(1)).unwrap_or(usize::MAX);
    cpus.min(by_memory).max(1)
}

/// The memory available to new work now, in bytes.
pub fn available_memory() -> u64 {
    let mut system = sysinfo::System::new();
    system.refresh_memory();
    system.available_memory()
}

/// The files of one served model, resolved from its component declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelFiles {
    /// The model's first GGUF shard; the engine opens the other shards beside it.
    pub native: PathBuf,
    /// The shard holding the n-gram (PLE) table, when the model declares it.
    /// Without it the engine finds the table among the native shards.
    pub ple: Option<PathBuf>,
    /// The loop adapter's weights. Its sibling `.json` is read by the engine.
    pub loop_adapter: Option<PathBuf>,
}

/// The loop setting of one launch: the base model, or the adapter's recurrent
/// core run `passes` times.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopSetting {
    Off,
    Passes(u8),
}

impl LoopSetting {
    /// The setting a serve request asks for. `None` or `1` serve the base
    /// model; a count needs a declared adapter and must be one the adapter
    /// supports.
    pub fn from_request(passes: Option<u32>, adapter_declared: bool) -> Result<Self, String> {
        match passes {
            None | Some(0) | Some(1) => Ok(Self::Off),
            Some(passes) => {
                let passes = u8::try_from(passes)
                    .ok()
                    .filter(|passes| LOOP_PASSES.contains(passes))
                    .ok_or_else(|| {
                        format!(
                            "loop_passes {passes} is outside what a loop adapter runs ({}..={}); \
                             1 serves the base model",
                            LOOP_PASSES.start(),
                            LOOP_PASSES.end()
                        )
                    })?;
                if !adapter_declared {
                    return Err(format!(
                        "loop_passes {passes} needs a loop adapter, and the model declares none: \
                         fill its loop_adapter component slot first"
                    ));
                }
                Ok(Self::Passes(passes))
            }
        }
    }
}

/// The engine arguments of one served model. The engine decides its own VRAM
/// expert cache and prompt chunking (`auto`). With no RAM option it keeps
/// every expert in RAM when they fit, and otherwise its own budgeted RAM copy
/// of the most used ones, sized from the memory available at its start,
/// reading the rest from the model files on the SSD.
pub fn engine_args(
    version_dir: &Path,
    pack_dir: &Path,
    files: &ModelFiles,
    looping: LoopSetting,
    max_context: Option<u32>,
) -> Vec<String> {
    let path = |path: &Path| path.to_string_lossy().into_owned();
    let mut args = vec![
        "--pack".into(),
        path(pack_dir),
        "--native".into(),
        path(&files.native),
    ];
    if let Some(ple) = &files.ple {
        args.extend(["--ple-gguf".into(), path(ple)]);
    }
    args.extend([
        "--expert-profile".into(),
        path(&version_dir.join(EXPERT_PROFILE)),
        "--expert-cache".into(),
        "auto".into(),
        "--prefill".into(),
        "auto".into(),
    ]);
    // Without a requested context the engine sizes its own and reports it.
    if let Some(context) = max_context {
        args.extend(["--max-context".into(), context.to_string()]);
    }
    if let (LoopSetting::Passes(passes), Some(adapter)) = (looping, &files.loop_adapter) {
        args.extend([
            "--loop-adapter".into(),
            path(adapter),
            "--loop-passes".into(),
            passes.to_string(),
        ]);
    }
    args
}

/// The run configuration Strata's API server reads (`--config`): the engine,
/// its arguments, the tokenizer of the prepared pack and the served name.
pub fn server_config(
    version_dir: &Path,
    pack_dir: &Path,
    engine_args: Vec<String>,
    model_name: &str,
    engine_log: &Path,
) -> serde_json::Value {
    let path = |path: &Path| path.to_string_lossy().into_owned();
    serde_json::json!({
        "exe": path(&version_dir.join(ENGINE)),
        "args": engine_args,
        "cwd": path(&version_dir.join(TERMINAL_DIR)),
        "tokenizer": path(&pack_dir.join("tokenizer")),
        "model_name": model_name,
        "log": path(engine_log),
        "lib_dirs": [path(&version_dir.join(CUDA_LIBRARY_DIR))],
        "prevent_sleep": false,
    })
}

/// Where a model's prepared pack is kept: a cache entry derived from the
/// native shard's identity (path, size, modification time) and the runtime
/// version that prepared it. The pack is derived data, rebuilt when missing.
pub fn pack_dir(cache_root: &Path, tag: &str, native: &Path) -> std::io::Result<PathBuf> {
    use sha2::{Digest, Sha256};
    let metadata = std::fs::metadata(native)?;
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |time| time.as_nanos());
    let mut hash = Sha256::new();
    hash.update(tag.as_bytes());
    hash.update([0]);
    hash.update(native.to_string_lossy().as_bytes());
    hash.update([0]);
    hash.update(metadata.len().to_le_bytes());
    hash.update(modified.to_le_bytes());
    let digest = hex::encode(hash.finalize());
    Ok(cache_root.join(&digest[..32]))
}

/// A pack is complete when its expert table and tokenizer exist; the pack
/// tool writes the expert table last.
pub fn pack_is_complete(pack: &Path) -> bool {
    pack.join("native_experts.txt").is_file() && pack.join("tokenizer/vocab.json").is_file()
}

/// The pack tool's arguments. `--compat-bf16` converts small projections the
/// engine reads as BF16 when a file stores them quantized; tensors already in
/// a float form are kept as they are.
pub fn pack_tool_args(version_dir: &Path, native: &Path, out: &Path) -> Vec<String> {
    vec![
        "-B".into(),
        version_dir.join(PACK_TOOL).to_string_lossy().into_owned(),
        "--gguf".into(),
        native.to_string_lossy().into_owned(),
        "--out".into(),
        out.to_string_lossy().into_owned(),
        "--compat-bf16".into(),
    ]
}

/// The files a Strata declaration names, by slot.
pub fn model_files(
    resolved: &[crate::model_library::components::ResolvedComponent],
) -> Result<ModelFiles, String> {
    let find = |slot: &str| {
        resolved
            .iter()
            .find(|component| component.slot == slot)
            .map(|component| component.path.clone())
    };
    Ok(ModelFiles {
        native: find(SLOT_NATIVE)
            .ok_or_else(|| format!("the declaration fills no {SLOT_NATIVE} slot"))?,
        ple: find(SLOT_PLE),
        loop_adapter: find(SLOT_LOOP_ADAPTER),
    })
}

/// Files Strata's server writes in a profile's runtime directory.
pub const RUN_CONFIG_FILE: &str = "strata-run.json";
pub const READY_FILE: &str = "strata-ready.json";
pub const ENGINE_LOG_FILE: &str = "strata-engine.log";
pub const PACK_LOG_FILE: &str = "strata-pack.log";
pub const STATE_DIR: &str = "strata-state";

/// Prepare the launch of one model: resolve its declared files, choose the
/// loop setting, prepare its pack when the cache has none, and write the run
/// configuration the server reads. Returns the native shard, the model's
/// primary file.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn prepare_launch(
    config: &mut crate::process::BinaryLaunchConfig,
    library_root: &Path,
    model_id: &str,
    components: Option<crate::model_library::components::ModelComponents>,
    pack_cache: &Path,
    runtime_dir: &Path,
    overrides: Option<&crate::runtime_profiles::RuntimeProfileLaunchOverrides>,
) -> crate::Result<PathBuf> {
    let invalid = |message: String| crate::PumasError::InvalidParams { message };
    let components = components.ok_or_else(|| {
        invalid(format!(
            "{model_id} declares no Strata components: record its {SLOT_NATIVE} file (and \
             {SLOT_LOOP_ADAPTER}, to loop) with set_model_components before serving it"
        ))
    })?;
    if components.runtime != COMPONENTS_RUNTIME {
        return Err(invalid(format!(
            "{model_id} declares components for {}, not Strata",
            components.runtime
        )));
    }
    let root = library_root.to_path_buf();
    let own = model_id.to_owned();
    let resolved = tokio::task::spawn_blocking(move || components.resolve(&root, &own))
        .await
        .map_err(|error| crate::PumasError::Other(format!("component check failed: {error}")))?
        .map_err(invalid)?;
    let files = model_files(&resolved).map_err(invalid)?;
    let looping = LoopSetting::from_request(
        overrides.and_then(|overrides| overrides.loop_passes),
        files.loop_adapter.is_some(),
    )
    .map_err(invalid)?;

    let version_dir = config.version_dir.clone();
    let pack = pack_dir(pack_cache, &config.tag, &files.native)
        .map_err(|error| crate::PumasError::io_with_path(error, &files.native))?;
    if !pack_is_complete(&pack) {
        build_pack(
            &version_dir,
            &files.native,
            &pack,
            &runtime_dir.join(PACK_LOG_FILE),
        )
        .await?;
    }

    tokio::fs::create_dir_all(runtime_dir)
        .await
        .map_err(|error| crate::PumasError::io_with_path(error, runtime_dir))?;
    let state = runtime_dir.join(STATE_DIR);
    tokio::fs::create_dir_all(&state)
        .await
        .map_err(|error| crate::PumasError::io_with_path(error, &state))?;
    let run_config = runtime_dir.join(RUN_CONFIG_FILE);
    let engine = engine_args(
        &version_dir,
        &pack,
        &files,
        looping,
        overrides.and_then(|overrides| overrides.context_size),
    );
    let body = server_config(
        &version_dir,
        &pack,
        engine,
        model_id,
        &runtime_dir.join(ENGINE_LOG_FILE),
    );
    tokio::fs::write(&run_config, serde_json::to_vec_pretty(&body)?)
        .await
        .map_err(|error| crate::PumasError::io_with_path(error, &run_config))?;
    // The server refuses a ready file that already exists; one left by an
    // earlier process of this profile is stale.
    let ready = runtime_dir.join(READY_FILE);
    match tokio::fs::remove_file(&ready).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(crate::PumasError::io_with_path(error, &ready)),
    }
    let path = |path: &Path| path.to_string_lossy().into_owned();
    config.extra_args.extend([
        "--config".into(),
        path(&run_config),
        "--ready-file".into(),
        path(&ready),
    ]);
    let state = path(&state);
    for (key, value) in [
        ("PYTHONNOUSERSITE", "1".to_string()),
        ("PYTHONDONTWRITEBYTECODE", "1".to_string()),
        // Tuning saved by another Strata install must not change this launch.
        ("STRATA_NO_PRESET", "1".to_string()),
        ("STRATA_HOME", state.clone()),
        ("STRATA_STATE_DIR", state.clone()),
        ("STRATA_RUNTIME_DIR", state),
    ] {
        config.env_vars.insert(key.into(), value);
    }
    if let Some(device_id) = overrides
        .and_then(|overrides| overrides.device.as_ref())
        .and_then(|device| device.device_id.as_ref())
    {
        config
            .env_vars
            .insert("CUDA_VISIBLE_DEVICES".into(), device_id.clone());
    }
    Ok(files.native)
}

/// Prepare a model's pack with the installed version's pack tool. It reads
/// the model's GGUF files and writes only the pack; nothing is downloaded.
/// The pack is written beside its final place and renamed when complete.
async fn build_pack(
    version_dir: &Path,
    native: &Path,
    pack: &Path,
    log_path: &Path,
) -> crate::Result<()> {
    let partial = pack.with_extension("partial");
    if tokio::fs::try_exists(&partial)
        .await
        .map_err(|error| crate::PumasError::io_with_path(error, &partial))?
    {
        tokio::fs::remove_dir_all(&partial)
            .await
            .map_err(|error| crate::PumasError::io_with_path(error, &partial))?;
    }
    if let Some(parent) = pack.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|error| crate::PumasError::io_with_path(error, parent))?;
    }
    if let Some(parent) = log_path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|error| crate::PumasError::io_with_path(error, parent))?;
    }
    let log = std::fs::File::create(log_path)
        .map_err(|error| crate::PumasError::io_with_path(error, log_path))?;
    let mut command = std::process::Command::new(version_dir.join(SERVER_PYTHON));
    crate::platform::child_environment::apply_owned_child_environment(&mut command);
    command
        .args(pack_tool_args(version_dir, native, &partial))
        .current_dir(version_dir.join(TERMINAL_DIR))
        .env("PYTHONNOUSERSITE", "1")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .stdin(std::process::Stdio::null())
        .stdout(
            log.try_clone()
                .map_err(|error| crate::PumasError::io_with_path(error, log_path))?,
        )
        .stderr(log);
    let mut command = tokio::process::Command::from(command);
    command.kill_on_drop(true);
    let status = command
        .status()
        .await
        .map_err(|error| crate::PumasError::io_with_path(error, version_dir.join(SERVER_PYTHON)))?;
    if !status.success() || !pack_is_complete(&partial) {
        // The partial pack is disposable; the tool's last line says why.
        let _ = tokio::fs::remove_dir_all(&partial).await;
        let reason = tokio::fs::read(log_path)
            .await
            .ok()
            .and_then(|log| last_line(&log))
            .map(|line| format!(": {line}"))
            .unwrap_or_default();
        return Err(crate::PumasError::InvalidParams {
            message: format!(
                "Strata could not prepare this model's pack from {} ({status}){reason}. The \
                 tool's output is in {}",
                native.display(),
                log_path.display()
            ),
        });
    }
    tokio::fs::rename(&partial, pack)
        .await
        .map_err(|error| crate::PumasError::io_with_path(error, pack))
}

/// The last non-empty line of a tool's output, bounded for a refusal.
fn last_line(output: &[u8]) -> Option<String> {
    const MAX_CHARS: usize = 400;
    let text = String::from_utf8_lossy(output);
    let line = text
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    Some(line.chars().take(MAX_CHARS).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMIT: &str = "aebf1cfa9b408e11e967a2c99fe2da5440665908";

    fn host() -> HostFacts {
        HostFacts {
            os: "linux",
            arch: "x86_64",
            gpus: Some(vec![(12, 0)]),
            driver_cuda: Some((13, 2)),
        }
    }

    #[test]
    fn a_listed_head_names_its_exact_commit() {
        let tag = version_tag(COMMIT).unwrap();
        assert_eq!(tag, "feat-looped-qwen4exp-aebf1cfa9b40+cuda13");
        assert_eq!(commit_prefix(&tag), Some("aebf1cfa9b40"));
        let release = source_release(&SourceHead {
            commit: COMMIT.into(),
            committed_at: "2026-12-01T18:06:21Z".into(),
            subject: "docs: rewrite README".into(),
        })
        .unwrap();
        assert_eq!(release.tag_name, tag);
        assert_eq!(listed_commit(&release), Some(COMMIT));
        assert!(release.html_url.ends_with(COMMIT));
    }

    #[test]
    fn malformed_commits_and_tags_are_not_versions() {
        assert_eq!(
            version_tag("AEBF1CFA9B408E11E967A2C99FE2DA5440665908"),
            None
        );
        assert_eq!(version_tag("aebf1cfa"), None);
        assert_eq!(
            commit_prefix("feat-looped-qwen4exp-aebf1cfa9b40+cuda12"),
            None
        );
        assert_eq!(
            commit_prefix("feat-looped-qwen4exp-aebf1cfa9b4+cuda13"),
            None
        );
        assert_eq!(commit_prefix("main-aebf1cfa9b40+cuda13"), None);
        let mut release = source_release(&SourceHead {
            commit: COMMIT.into(),
            committed_at: String::new(),
            subject: String::new(),
        })
        .unwrap();
        release.body = Some("commit 0000000000000000000000000000000000000000".into());
        assert_eq!(listed_commit(&release), None, "the body must match the tag");
    }

    #[test]
    fn hosts_that_cannot_build_say_why() {
        assert_eq!(host_refusal(&host()), None);
        let mut mac = host();
        mac.os = "macos";
        mac.arch = "aarch64";
        assert!(host_refusal(&mac).unwrap().contains("Linux x86-64"));
        let mut no_gpu = host();
        no_gpu.gpus = None;
        assert!(host_refusal(&no_gpu).unwrap().contains("NVIDIA GPU"));
        let mut old_gpu = host();
        old_gpu.gpus = Some(vec![(12, 0), (6, 1)]);
        assert!(host_refusal(&old_gpu).unwrap().contains("6.1"));
        let mut old_driver = host();
        old_driver.driver_cuda = Some((12, 8));
        let reason = host_refusal(&old_driver).unwrap();
        assert!(
            reason.contains("CUDA 12.8") && reason.contains("nvidia.com"),
            "{reason}"
        );
    }

    #[test]
    fn compiled_architectures_are_the_hosts_own() {
        assert_eq!(cuda_architectures(&[(12, 0)]).as_deref(), Some("120-real"));
        assert_eq!(
            cuda_architectures(&[(8, 9), (12, 0), (8, 9)]).as_deref(),
            Some("120-real;89-real")
        );
        assert_eq!(cuda_architectures(&[(6, 1)]), None);
    }

    #[test]
    fn build_jobs_follow_cpus_and_free_memory() {
        let gib = 1 << 30;
        assert_eq!(build_jobs(64 * gib, 24, 2 * gib), 24);
        assert_eq!(build_jobs(10 * gib, 24, 2 * gib), 5);
        assert_eq!(build_jobs(gib, 24, 2 * gib), 1);
    }

    #[test]
    fn loop_passes_need_an_adapter_and_a_supported_count() {
        assert_eq!(LoopSetting::from_request(None, false), Ok(LoopSetting::Off));
        assert_eq!(
            LoopSetting::from_request(Some(1), true),
            Ok(LoopSetting::Off)
        );
        assert_eq!(
            LoopSetting::from_request(Some(2), true),
            Ok(LoopSetting::Passes(2))
        );
        assert!(LoopSetting::from_request(Some(2), false)
            .unwrap_err()
            .contains("loop_adapter"));
        assert!(LoopSetting::from_request(Some(9), true)
            .unwrap_err()
            .contains("2..=8"));
    }

    #[test]
    fn engine_arguments_carry_the_declared_files_and_the_loop() {
        let version = Path::new("/v");
        let files = ModelFiles {
            native: PathBuf::from("/lib/m-00001-of-00004.gguf"),
            ple: None,
            loop_adapter: Some(PathBuf::from("/lib/a/ckpt_final.safetensors")),
        };
        let off = engine_args(version, Path::new("/p"), &files, LoopSetting::Off, None);
        assert!(!off.iter().any(|arg| arg.starts_with("--loop")));
        assert!(!off.contains(&"--max-context".to_string()));
        assert!(!off.contains(&"--ple-gguf".to_string()));
        let on = engine_args(
            version,
            Path::new("/p"),
            &files,
            LoopSetting::Passes(3),
            Some(32768),
        );
        let at_context = on.iter().position(|arg| arg == "--max-context").unwrap();
        assert_eq!(on[at_context + 1], "32768");
        let at = on.iter().position(|arg| arg == "--loop-adapter").unwrap();
        assert_eq!(on[at + 1], "/lib/a/ckpt_final.safetensors");
        assert_eq!(on[at + 2..at + 4], ["--loop-passes", "3"]);
        assert!(on.contains(&"/v/terminal/data/expert-profile.bin".to_string()));
    }

    #[test]
    fn a_tool_failure_is_reported_by_its_last_line() {
        assert_eq!(
            last_line(b"reading\nthe model has no expert tensors\n\n").as_deref(),
            Some("the model has no expert tensors")
        );
        assert_eq!(last_line(b"\n \n"), None);
        assert_eq!(last_line(&[b'x'; 1000]).unwrap().len(), 400);
    }

    #[test]
    fn the_pack_entry_follows_the_native_file_and_runtime() {
        let dir = tempfile::tempdir().unwrap();
        let native = dir.path().join("m.gguf");
        std::fs::write(&native, b"gguf").unwrap();
        let first = pack_dir(dir.path(), "t1", &native).unwrap();
        assert_eq!(first, pack_dir(dir.path(), "t1", &native).unwrap());
        assert_ne!(first, pack_dir(dir.path(), "t2", &native).unwrap());
        std::fs::write(&native, b"gguf2").unwrap();
        assert_ne!(first, pack_dir(dir.path(), "t1", &native).unwrap());
        assert!(!pack_is_complete(&first));
    }
}
