//! Process launching functionality.

use crate::config::AppId;
use crate::error::{PumasError, Result};
use crate::platform;
use crate::platform::process_identity;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use tracing::{error, info, warn};

/// Configuration for launching a binary application (like Ollama).
#[derive(Debug, Clone)]
pub struct BinaryLaunchConfig {
    /// Version tag being launched.
    pub tag: String,
    /// Path to the version directory.
    pub version_dir: PathBuf,
    /// Path to the binary executable.
    pub binary_path: PathBuf,
    /// Command to run (e.g., "serve" for "ollama serve").
    pub command: Option<String>,
    /// Additional arguments to pass.
    pub extra_args: Vec<String>,
    /// Environment variables to set.
    pub env_vars: HashMap<String, String>,
    /// Path to write the PID file.
    pub pid_file: PathBuf,
    /// Path to write stdout/stderr logs.
    pub log_file: Option<PathBuf>,
    /// Timeout for server readiness check.
    pub ready_timeout: Duration,
    /// URL to check for server readiness.
    pub health_check_url: Option<String>,
}

impl BinaryLaunchConfig {
    /// Create a new binary launch config for Ollama.
    pub fn ollama(tag: impl Into<String>, version_dir: impl AsRef<Path>) -> Self {
        let version_dir = version_dir.as_ref().to_path_buf();
        // The installer places `ollama` (`ollama.exe` on Windows) at the
        // version root, beside upstream's `lib/ollama` runners.
        let binary_path = crate::ollama_distribution::launch_binary(&version_dir);
        let pid_file = version_dir.join("ollama.pid");

        Self {
            tag: tag.into(),
            version_dir: version_dir.clone(),
            binary_path,
            command: Some("serve".to_string()),
            extra_args: vec![],
            env_vars: HashMap::new(),
            pid_file,
            log_file: None,
            ready_timeout: Duration::from_secs(30),
            health_check_url: Some(AppId::Ollama.default_base_url().to_string()),
        }
    }

    /// Create a new binary launch config for the Torch inference server.
    ///
    /// The Torch server is a Python-based FastAPI app launched via its venv
    /// Python. The runtime in `version_dir` supplies the interpreter and
    /// packages; `entry` is the sidecar shipped with this Pumas (see
    /// [`crate::runtime_profiles::torch_sidecar_entry`]), shared by every
    /// installed runtime.
    pub fn torch(
        tag: impl Into<String>,
        version_dir: impl AsRef<Path>,
        entry: impl AsRef<Path>,
    ) -> Self {
        let version_dir = version_dir.as_ref().to_path_buf();
        // The "binary" here is the venv's Python interpreter, at its
        // OS-native place (`Scripts\python.exe` on Windows).
        let binary_path = crate::platform::venv_python(&version_dir);
        let pid_file = version_dir.join("torch.pid");

        Self {
            tag: tag.into(),
            version_dir: version_dir.clone(),
            binary_path,
            command: None,
            // Imports must preserve the installed package byte manifest and
            // write nothing next to the shared sidecar.
            extra_args: vec![
                "-B".to_string(),
                entry.as_ref().to_string_lossy().into_owned(),
            ],
            env_vars: HashMap::new(),
            pid_file,
            log_file: None,
            ready_timeout: Duration::from_secs(60),
            health_check_url: Some(format!("{}/health", AppId::Torch.default_base_url())),
        }
    }

    /// Create a new binary launch config for llama.cpp router mode.
    ///
    /// Router mode is selected by launching `llama-server` without a model path.
    /// Pumas passes a models directory so the router can discover local GGUF
    /// artifacts without coupling process launch to model catalog generation.
    pub fn llama_cpp_router(
        tag: impl Into<String>,
        version_dir: impl AsRef<Path>,
        host: impl Into<String>,
        port: u16,
        models_dir: impl AsRef<Path>,
    ) -> Self {
        let version_dir = version_dir.as_ref().to_path_buf();
        let host = host.into();
        let binary_path = llama_cpp_server_binary_path(&version_dir);
        let env_vars = llama_cpp_runtime_env(&binary_path, &version_dir);
        let pid_file = version_dir.join("llama-server.pid");

        Self {
            tag: tag.into(),
            version_dir: version_dir.clone(),
            binary_path,
            command: None,
            extra_args: vec![
                "--host".to_string(),
                host.clone(),
                "--port".to_string(),
                port.to_string(),
                "--models-dir".to_string(),
                models_dir.as_ref().to_string_lossy().to_string(),
            ],
            env_vars,
            pid_file,
            log_file: None,
            ready_timeout: Duration::from_secs(60),
            health_check_url: Some(format!("http://{host}:{port}")),
        }
    }

    /// Create a new binary launch config for a dedicated llama.cpp model server.
    pub fn llama_cpp_dedicated(
        tag: impl Into<String>,
        version_dir: impl AsRef<Path>,
        host: impl Into<String>,
        port: u16,
        model_path: impl AsRef<Path>,
    ) -> Self {
        let version_dir = version_dir.as_ref().to_path_buf();
        let host = host.into();
        let binary_path = llama_cpp_server_binary_path(&version_dir);
        let env_vars = llama_cpp_runtime_env(&binary_path, &version_dir);
        let pid_file = version_dir.join("llama-server.pid");

        Self {
            tag: tag.into(),
            version_dir: version_dir.clone(),
            binary_path,
            command: None,
            extra_args: vec![
                "--host".to_string(),
                host.clone(),
                "--port".to_string(),
                port.to_string(),
                "--model".to_string(),
                model_path.as_ref().to_string_lossy().to_string(),
            ],
            env_vars,
            pid_file,
            log_file: None,
            ready_timeout: Duration::from_secs(60),
            health_check_url: Some(format!("http://{host}:{port}")),
        }
    }

    pub(crate) fn basalt(tag: &str, version_dir: &Path) -> Self {
        Self {
            tag: tag.to_owned(),
            version_dir: version_dir.to_path_buf(),
            binary_path: version_dir.join(crate::basalt_distribution::SERVER_PYTHON),
            command: None,
            extra_args: Vec::new(),
            env_vars: HashMap::new(),
            pid_file: version_dir.join("basalt.pid"),
            log_file: None,
            ready_timeout: Duration::from_secs(120),
            health_check_url: None,
        }
    }

    /// Create a launch config for the ONNX host of an ONNX Runtime profile:
    /// `host_executable --onnx-host`, loading the installed version at
    /// `version_dir`. The listener and device-mode arguments come from the
    /// profile's launch spec.
    #[cfg(feature = "onnx-runtime")]
    pub fn onnx_host(
        tag: impl Into<String>,
        version_dir: impl AsRef<Path>,
        host_executable: impl AsRef<Path>,
    ) -> Self {
        use crate::onnx_runtime::host_protocol;
        let tag = tag.into();
        let version_dir = version_dir.as_ref().to_path_buf();
        let mut env_vars = HashMap::from([
            (
                host_protocol::RUNTIME_DIR_ENV.to_string(),
                version_dir.to_string_lossy().into_owned(),
            ),
            (host_protocol::RUNTIME_VERSION_ENV.to_string(), tag.clone()),
            (
                host_protocol::ORT_DISABLE_TELEMETRY_ENV.to_string(),
                "1".to_string(),
            ),
        ]);
        // The owned child environment drops inherited variables, so a
        // developer's explicit library override is forwarded on purpose.
        if let Some(library) = std::env::var_os(host_protocol::ORT_DYLIB_PATH_ENV) {
            env_vars.insert(
                host_protocol::ORT_DYLIB_PATH_ENV.to_string(),
                library.to_string_lossy().into_owned(),
            );
        }
        env_vars.extend(onnx_host_library_search_path(&version_dir));
        Self {
            tag,
            pid_file: version_dir.join("onnx-host.pid"),
            version_dir,
            binary_path: host_executable.as_ref().to_path_buf(),
            command: Some(host_protocol::HOST_FLAG.to_string()),
            extra_args: vec![],
            env_vars,
            log_file: None,
            ready_timeout: Duration::from_secs(60),
            health_check_url: None,
        }
    }

    /// Create a launch config for trellis.cpp's `trellis-server` from an
    /// installed version. The listener, model directory and device arguments
    /// come from the profile's launch spec. The server loads its CUDA and ggml
    /// libraries beside itself: upstream links them with an `$ORIGIN` run path
    /// on Linux, and Windows searches the executable's directory first.
    pub fn trellis_server(tag: impl Into<String>, version_dir: impl AsRef<Path>) -> Self {
        let version_dir = version_dir.as_ref().to_path_buf();
        Self {
            tag: tag.into(),
            binary_path: version_dir.join(crate::trellis_cpp_distribution::entry_relative_path()),
            pid_file: version_dir.join("trellis-server.pid"),
            version_dir,
            command: None,
            extra_args: vec![],
            env_vars: HashMap::new(),
            log_file: None,
            ready_timeout: Duration::from_secs(60),
            health_check_url: None,
        }
    }

    /// Create a launch config for stable-diffusion.cpp's `sd-server` from an
    /// installed version. The listener, component and memory arguments come
    /// from the profile's launch spec and the served model's declaration. The
    /// server loads its ggml and CUDA libraries beside itself (`$ORIGIN`).
    pub fn sd_server(tag: impl Into<String>, version_dir: impl AsRef<Path>) -> Self {
        let version_dir = version_dir.as_ref().to_path_buf();
        Self {
            tag: tag.into(),
            binary_path: version_dir.join(crate::sd_cpp_distribution::entry_relative_path()),
            pid_file: version_dir.join("sd-server.pid"),
            env_vars: sd_server_library_path(
                &version_dir,
                std::env::var_os("LD_LIBRARY_PATH").as_deref(),
            )
            .map(|path| HashMap::from([("LD_LIBRARY_PATH".to_string(), path)]))
            .unwrap_or_default(),
            version_dir,
            command: None,
            extra_args: vec![],
            log_file: None,
            ready_timeout: Duration::from_secs(60),
            health_check_url: None,
        }
    }

    /// Create a launch config for Strata's API server from an installed
    /// version: its Control's launcher (`bin/strata serve`) runs the server,
    /// which starts the engine with the run configuration written at launch.
    pub fn strata_server(tag: impl Into<String>, version_dir: impl AsRef<Path>) -> Self {
        let version_dir = version_dir.as_ref().to_path_buf();
        Self {
            tag: tag.into(),
            binary_path: version_dir.join(crate::strata_distribution::LAUNCHER),
            pid_file: version_dir.join("strata-server.pid"),
            version_dir,
            command: None,
            extra_args: vec![],
            env_vars: HashMap::new(),
            log_file: None,
            // Unused: with no health URL the launcher does not wait. A Strata
            // serve waits for readiness itself, with no fixed deadline.
            ready_timeout: Duration::from_secs(60),
            health_check_url: None,
        }
    }

    /// Create a launch config for a Tier 1 upstream OpenAI-compatible Python
    /// server (vLLM, SGLang) from an installed build: the build's managed
    /// environment's interpreter. The `-I -B -m <module>` arguments, the
    /// model and the listener come from the plugin's declaration, rendered
    /// per model at launch.
    pub fn openai_server(tag: impl Into<String>, version_dir: impl AsRef<Path>) -> Self {
        let version_dir = version_dir.as_ref().to_path_buf();
        Self {
            tag: tag.into(),
            binary_path: crate::platform::venv_python(&version_dir),
            pid_file: version_dir.join("openai-server.pid"),
            version_dir,
            command: None,
            extra_args: vec![],
            env_vars: HashMap::new(),
            log_file: None,
            // The serve waits for the model itself, with no fixed deadline,
            // while the owned process runs: loading and compiling a model
            // takes as long as its size and the device make it.
            ready_timeout: Duration::ZERO,
            health_check_url: None,
        }
    }

    /// Set extra arguments.
    pub fn with_extra_args(mut self, args: Vec<String>) -> Self {
        self.extra_args = args;
        self
    }

    /// Set the log file path.
    pub fn with_log_file(mut self, path: impl AsRef<Path>) -> Self {
        self.log_file = Some(path.as_ref().to_path_buf());
        self
    }

    /// Set the PID file path.
    pub fn with_pid_file(mut self, path: impl AsRef<Path>) -> Self {
        self.pid_file = path.as_ref().to_path_buf();
        self
    }

    /// Set the health check URL.
    pub fn with_health_check_url(mut self, url: impl Into<String>) -> Self {
        self.health_check_url = Some(url.into());
        self
    }

    /// Add an environment variable.
    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env_vars.insert(key.into(), value.into());
        self
    }

    /// Add environment variables.
    pub fn with_env_vars<I, K, V>(mut self, env_vars: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        for (key, value) in env_vars {
            self.env_vars.insert(key.into(), value.into());
        }
        self
    }
}

/// The library search path an ONNX host needs so ONNX Runtime's CUDA
/// execution provider finds the CUDA runtime and cuDNN libraries Pumas
/// installed with the version. The loader reads it when the host starts, and
/// the provider loads those libraries by name. On Windows the inherited `PATH`
/// follows the library directory; on Linux the inherited `LD_LIBRARY_PATH` is
/// never passed to owned children, so the path is that directory alone.
#[cfg(feature = "onnx-runtime")]
fn onnx_host_library_search_path(version_dir: &Path) -> Option<(String, String)> {
    let directory = crate::onnx_runtime_distribution::installed_cuda_library_dir(version_dir)?;
    let (variable, separator) = crate::onnx_runtime_distribution::library_search_path_variable()?;
    let mut value = directory.to_string_lossy().into_owned();
    if variable == "PATH" {
        if let Some(inherited) = std::env::var_os("PATH").filter(|value| !value.is_empty()) {
            value.push(separator);
            value.push_str(&inherited.to_string_lossy());
        }
    }
    Some((variable.to_string(), value))
}

fn executable_name(name: &str) -> String {
    #[cfg(windows)]
    {
        format!("{name}.exe")
    }
    #[cfg(not(windows))]
    {
        name.to_string()
    }
}

fn llama_cpp_server_binary_path(version_dir: &Path) -> PathBuf {
    let binary_name = executable_name("llama-server");
    if let Some(portable_binary) = find_llama_cpp_runtime_binary(version_dir, &binary_name) {
        return portable_binary;
    }

    let legacy_path = version_dir.join("build").join("bin").join(&binary_name);
    let candidates = [
        version_dir.join("bin").join(&binary_name),
        version_dir.join(&binary_name),
        legacy_path.clone(),
        version_dir
            .join("build")
            .join("bin")
            .join("Release")
            .join(&binary_name),
    ];

    candidates
        .into_iter()
        .find(|path| path.exists())
        .or_else(|| find_named_binary(version_dir, &binary_name))
        .unwrap_or(legacy_path)
}

/// The library search path of a llama.cpp server: the directory of the server
/// itself, which holds its ggml and llama libraries, then the CUDA libraries
/// Pumas installed with a CUDA build, then the path Pumas inherited. The
/// version's own directories come first, and the install checked that they
/// hold every CUDA toolkit library the build links, so the host's toolkit is
/// never loaded. The inherited path stays last because some hosts reach the
/// driver's `libcuda.so.1` only through it (NixOS, some containers).
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn llama_cpp_runtime_env(binary_path: &Path, version_dir: &Path) -> HashMap<String, String> {
    let mut env_vars = HashMap::new();

    if let Some(binary_dir) = binary_path.parent() {
        let key = if cfg!(target_os = "macos") {
            "DYLD_LIBRARY_PATH"
        } else {
            "LD_LIBRARY_PATH"
        };
        let mut value = binary_dir.to_string_lossy().to_string();
        if let Some(cuda) = crate::cuda_libraries::installed_cuda_library_dir(version_dir) {
            value.push(':');
            value.push_str(&cuda.to_string_lossy());
        }
        if let Some(existing) = std::env::var_os(key).filter(|existing| !existing.is_empty()) {
            value.push(':');
            value.push_str(&existing.to_string_lossy());
        }
        env_vars.insert(key.to_string(), value);
    }

    env_vars
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn llama_cpp_runtime_env(_binary_path: &Path, _version_dir: &Path) -> HashMap<String, String> {
    HashMap::new()
}

/// Why the llama.cpp version at `version_dir` cannot be launched, if it is a
/// CUDA build installed without its own CUDA libraries.
pub(crate) fn llama_cpp_launch_refusal(version_dir: &Path) -> Option<String> {
    let binary_path = llama_cpp_server_binary_path(version_dir);
    let binary_dir = binary_path.parent()?;
    crate::llama_cpp_distribution::missing_cuda_libraries(binary_dir, version_dir)
}

fn find_llama_cpp_runtime_binary(root: &Path, binary_name: &str) -> Option<PathBuf> {
    find_all_named_binaries(root, binary_name)
        .into_iter()
        .filter(|path| {
            path.parent()
                .is_some_and(llama_cpp_binary_dir_has_runtime_libraries)
        })
        .min_by_key(|path| path.components().count())
}

fn find_all_named_binaries(root: &Path, binary_name: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name == binary_name)
            {
                found.push(path);
            } else if path.is_dir() {
                pending.push(path);
            }
        }
    }
    found
}

fn llama_cpp_binary_dir_has_runtime_libraries(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        if !path.is_file() {
            return false;
        }
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                let name = name.to_ascii_lowercase();
                name.starts_with("libllama")
                    || name.starts_with("libggml")
                    || name.starts_with("libmtmd")
                    || name.ends_with(".dll")
            })
    })
}

fn find_named_binary(root: &Path, binary_name: &str) -> Option<PathBuf> {
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let entries = std::fs::read_dir(&dir).ok()?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name == binary_name)
            {
                return Some(path);
            }
            if path.is_dir() {
                pending.push(path);
            }
        }
    }
    None
}

/// Result of launching a process.
#[derive(Debug)]
pub struct LaunchResult {
    /// Whether the launch was successful.
    pub success: bool,
    /// The child process (if launched successfully).
    pub process: Option<Child>,
    /// Path to the log file.
    pub log_path: Option<PathBuf>,
    /// Error message (if failed).
    pub error: Option<String>,
    /// Whether the server is ready (passed health check).
    pub ready: bool,
}

/// Process launcher for managed applications.
pub struct ProcessLauncher;

impl ProcessLauncher {
    /// Wait for the server to become ready.
    fn wait_for_ready(url: &str, timeout: Duration) -> bool {
        let start = Instant::now();
        let check_interval = Duration::from_millis(500);

        info!("Waiting for server at {} to become ready...", url);

        while start.elapsed() < timeout {
            if Self::check_health(url) {
                info!("Server is ready");
                return true;
            }
            std::thread::sleep(check_interval);
        }

        warn!("Server did not become ready within {:?}", timeout);
        false
    }

    /// Check if the server is responding.
    fn check_health(url: &str) -> bool {
        // Simple TCP connect check
        if let Some(host_port) = url.strip_prefix("http://") {
            let addr = host_port.split('/').next().unwrap_or(host_port);
            addr.parse().is_ok_and(|addr| {
                std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(1)).is_ok()
            })
        } else {
            false
        }
    }

    /// Stop an exclusively borrowed Linux child while retaining its PID pin.
    /// The manager holds the same child mutex for observation and final reap.
    #[cfg(target_os = "linux")]
    pub(crate) fn stop_owned_process(child: &mut Child, timeout_ms: u64) -> Result<bool> {
        platform::process::terminate_owned_linux_group(child, timeout_ms)
    }

    /// Remove a PID file and its identity record.
    pub fn remove_pid_file(pid_file: &Path) -> Result<()> {
        process_identity::remove_record(pid_file).map_err(|e| PumasError::Io {
            message: "remove PID file".to_string(),
            path: Some(pid_file.to_path_buf()),
            source: Some(e),
        })
    }

    /// Launch a binary application (like Ollama) with the given configuration.
    pub fn launch_binary(config: &BinaryLaunchConfig) -> Result<LaunchResult> {
        // Validate prerequisites
        if !config.binary_path.exists() {
            return Ok(LaunchResult {
                success: false,
                process: None,
                log_path: None,
                error: Some(format!(
                    "Binary not found: {}",
                    config.binary_path.display()
                )),
                ready: false,
            });
        }

        let mut cmd = launch_command(config);

        // Set up stdio
        let log_path = config.log_file.clone();
        if let Some(ref log_file) = log_path {
            // Ensure parent directory exists
            if let Some(parent) = log_file.parent() {
                fs::create_dir_all(parent).ok();
            }

            // Open log file for writing
            let file = fs::File::create(log_file).map_err(|e| PumasError::Io {
                message: "create log file".to_string(),
                path: Some(log_file.clone()),
                source: Some(e),
            })?;
            let stdout_file = file.try_clone().map_err(|e| PumasError::Io {
                message: "clone log file handle".to_string(),
                path: Some(log_file.clone()),
                source: Some(e),
            })?;
            cmd.stdout(Stdio::from(stdout_file));
            cmd.stderr(Stdio::from(file));
        } else {
            cmd.stdout(Stdio::null());
            cmd.stderr(Stdio::null());
        }

        // Detach the process so it runs independently.
        platform::configure_detached_command(&mut cmd);

        // Spawn the process
        info!(
            "Launching binary {} from {}",
            config.tag,
            config.version_dir.display()
        );

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                error!("Failed to spawn binary process: {}", e);
                return Ok(LaunchResult {
                    success: false,
                    process: None,
                    log_path,
                    error: Some(format!("Failed to spawn process: {}", e)),
                    ready: false,
                });
            }
        };

        let pid = child.id();

        // Record the PID with the identity that later proves custody. Without
        // an identity, write nothing: a bare PID is never signalled anyway.
        match process_identity::capture(pid) {
            Ok(identity) => {
                if let Err(e) = process_identity::write_record(&config.pid_file, &identity) {
                    warn!("Failed to write PID record: {}", e);
                }
            }
            Err(e) => warn!("Failed to record identity of process {}: {}", pid, e),
        }

        info!("Launched binary process with PID {}", pid);

        // Check for readiness (if health check URL is configured)
        let ready = if let Some(ref url) = config.health_check_url {
            Self::wait_for_ready(url, config.ready_timeout)
        } else {
            true
        };

        if let Ok(Some(status)) = child.try_wait() {
            let error =
                format!("Process exited before it became the managed runtime (status={status})");
            error!("{}", error);
            let _ = process_identity::remove_record(&config.pid_file);
            return Ok(LaunchResult {
                success: false,
                process: None,
                log_path,
                error: Some(error),
                ready: false,
            });
        }

        Ok(LaunchResult {
            success: true,
            process: Some(child),
            log_path,
            error: None,
            ready,
        })
    }
}

/// The library path `sd-server` runs with: the version's own CUDA libraries
/// first, then the host's `LD_LIBRARY_PATH`. On NixOS and in some containers
/// the driver's `libcuda.so.1` (and `libvulkan.so.1`) are reachable only
/// through that path; without it the backend falls back to the CPU. Putting
/// the version's directory first keeps its CUDA libraries the ones loaded,
/// and the installer's library check already refused any build that would
/// take a library other than the host-owned set from the host.
fn sd_server_library_path(
    version_dir: &Path,
    inherited: Option<&std::ffi::OsStr>,
) -> Option<String> {
    let mut dirs: Vec<PathBuf> = crate::sd_cpp_distribution::library_path(version_dir)
        .into_iter()
        .collect();
    for dir in inherited.map(std::env::split_paths).into_iter().flatten() {
        if !dir.as_os_str().is_empty() && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    if dirs.is_empty() {
        return None;
    }
    std::env::join_paths(dirs)
        .ok()
        .map(|path| path.to_string_lossy().into_owned())
}

/// The command that runs `config`: its binary, arguments and working
/// directory, the allowlisted runtime environment, then the configuration's
/// own variables on top.
fn launch_command(config: &BinaryLaunchConfig) -> Command {
    let mut cmd = Command::new(&config.binary_path);
    // The subcommand, e.g. "serve" for "ollama serve".
    if let Some(ref command) = config.command {
        cmd.arg(command);
    }
    cmd.args(&config.extra_args);
    cmd.current_dir(&config.version_dir);
    platform::child_environment::apply_owned_child_environment(&mut cmd);
    for (key, value) in &config.env_vars {
        cmd.env(key, value);
    }
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    // `LD_LIBRARY_PATH` and its `:` separator are unix only.
    #[cfg(unix)]
    #[test]
    fn sd_server_loads_its_own_cuda_libraries_before_the_hosts_path() {
        let temp_dir = TempDir::new().unwrap();
        let version_dir = temp_dir.path().join("master-1187-5fdf590+cuda");
        std::fs::create_dir_all(&version_dir).unwrap();
        let library_path = |config: &BinaryLaunchConfig| {
            let command = launch_command(config);
            let mut paths = command
                .get_envs()
                .filter(|(name, _)| *name == std::ffi::OsStr::new("LD_LIBRARY_PATH"))
                .map(|(_, value)| value.map(std::ffi::OsStr::to_os_string));
            let first = paths.next();
            assert!(paths.next().is_none());
            first
        };
        let host = std::ffi::OsString::from("/run/opengl-driver/lib::/usr/lib/wsl/lib");
        // A build without its own CUDA libraries passes the host's path on,
        // and sets none when the host has none.
        assert_eq!(sd_server_library_path(&version_dir, None), None);
        assert_eq!(
            sd_server_library_path(&version_dir, Some(&host)).as_deref(),
            Some("/run/opengl-driver/lib:/usr/lib/wsl/lib")
        );
        let cuda = version_dir.join("cuda/lib");
        std::fs::create_dir_all(&cuda).unwrap();
        // The version's CUDA libraries come first; the host's driver
        // directories stay reachable after them.
        let ours = cuda.to_string_lossy().into_owned();
        assert_eq!(
            sd_server_library_path(&version_dir, None),
            Some(ours.clone())
        );
        let repeated = std::ffi::OsString::from(format!("/run/opengl-driver/lib:{ours}"));
        assert_eq!(
            sd_server_library_path(&version_dir, Some(&repeated)),
            Some(format!("{ours}:/run/opengl-driver/lib"))
        );
        // The launched child gets exactly the configured path.
        let config = BinaryLaunchConfig::sd_server("master-1187-5fdf590+cuda", &version_dir);
        let configured = config.env_vars["LD_LIBRARY_PATH"].clone();
        assert!(configured.starts_with(&ours), "{configured}");
        assert_eq!(
            library_path(&config),
            Some(Some(std::ffi::OsString::from(configured)))
        );
        let command = launch_command(&config);
        assert_eq!(command.get_current_dir(), Some(version_dir.as_path()));
        assert!(!command
            .get_envs()
            .any(|(name, _)| name == std::ffi::OsStr::new("LD_PRELOAD")));
    }

    #[test]
    fn torch_launches_the_venv_python_at_its_native_path() {
        let version_dir = Path::new("torch-versions").join("v2.14.0");
        let config = BinaryLaunchConfig::torch("v2.14.0", &version_dir, "serve.py");
        let expected = if cfg!(windows) {
            version_dir.join("venv").join("Scripts").join("python.exe")
        } else {
            version_dir.join("venv").join("bin").join("python")
        };
        assert_eq!(config.binary_path, expected);
    }

    #[test]
    fn test_binary_launch_config_profile_overrides() {
        let temp_dir = TempDir::new().unwrap();
        let version_dir = temp_dir.path().join("ollama-v1");
        let pid_file = temp_dir.path().join("profiles/ollama-gpu/runtime.pid");
        let log_file = temp_dir.path().join("profiles/ollama-gpu/runtime.log");

        let config = BinaryLaunchConfig::ollama("v1", &version_dir)
            .with_pid_file(&pid_file)
            .with_log_file(&log_file)
            .with_health_check_url("http://127.0.0.1:12000")
            .with_env_vars([
                ("OLLAMA_HOST", "127.0.0.1:12000"),
                ("CUDA_VISIBLE_DEVICES", "0"),
            ]);

        assert_eq!(config.pid_file, pid_file);
        assert_eq!(config.log_file, Some(log_file));
        assert_eq!(
            config.health_check_url.as_deref(),
            Some("http://127.0.0.1:12000")
        );
        assert_eq!(
            config.env_vars.get("OLLAMA_HOST").map(String::as_str),
            Some("127.0.0.1:12000")
        );
        assert_eq!(
            config
                .env_vars
                .get("CUDA_VISIBLE_DEVICES")
                .map(String::as_str),
            Some("0")
        );
    }

    #[test]
    fn test_llama_cpp_router_binary_launch_config() {
        let temp_dir = TempDir::new().unwrap();
        let version_dir = temp_dir.path().join("launcher-data/llama-cpp");
        let models_dir = temp_dir.path().join("shared-resources/models");

        let config = BinaryLaunchConfig::llama_cpp_router(
            "local-build",
            &version_dir,
            "127.0.0.1",
            18080,
            &models_dir,
        );

        assert!(config.binary_path.ends_with(
            Path::new("build")
                .join("bin")
                .join(executable_name("llama-server"))
        ));
        assert_eq!(config.command, None);
        assert_eq!(
            config.extra_args,
            vec![
                "--host".to_string(),
                "127.0.0.1".to_string(),
                "--port".to_string(),
                "18080".to_string(),
                "--models-dir".to_string(),
                models_dir.to_string_lossy().to_string(),
            ]
        );
        assert_eq!(
            config.health_check_url.as_deref(),
            Some("http://127.0.0.1:18080")
        );
        assert_eq!(config.ready_timeout, Duration::from_secs(60));
    }

    #[test]
    fn test_llama_cpp_router_prefers_archive_binary_with_runtime_libraries() {
        let temp_dir = TempDir::new().unwrap();
        let version_dir = temp_dir.path().join("llama-cpp-versions/b9090+vulkan");
        let copied_bin_dir = version_dir.join("bin");
        let archive_dir = version_dir.join("llama-b9090");
        let binary_name = executable_name("llama-server");
        fs::create_dir_all(&copied_bin_dir).unwrap();
        fs::create_dir_all(&archive_dir).unwrap();
        fs::write(copied_bin_dir.join(&binary_name), b"copied").unwrap();
        fs::write(archive_dir.join(&binary_name), b"archive").unwrap();
        fs::write(archive_dir.join("libggml-vulkan.so"), b"library").unwrap();

        let config = BinaryLaunchConfig::llama_cpp_router(
            "b9090+vulkan",
            &version_dir,
            "127.0.0.1",
            18080,
            temp_dir.path().join("models"),
        );

        assert_eq!(config.binary_path, archive_dir.join(binary_name));
        if !cfg!(any(target_os = "linux", target_os = "macos")) {
            assert!(config.env_vars.is_empty());
            return;
        }
        let library_path_key = if cfg!(target_os = "macos") {
            "DYLD_LIBRARY_PATH"
        } else {
            "LD_LIBRARY_PATH"
        };
        assert!(config
            .env_vars
            .get(library_path_key)
            .is_some_and(|value| value.contains(archive_dir.to_string_lossy().as_ref())));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_llama_cpp_cuda_build_searches_only_its_own_libraries() {
        let temp_dir = TempDir::new().unwrap();
        let version_dir = temp_dir.path().join("llama-cpp-versions/b12969+cuda-12");
        let archive_dir = version_dir.join("llama-b12969");
        fs::create_dir_all(&archive_dir).unwrap();
        fs::write(archive_dir.join("llama-server"), b"archive").unwrap();
        fs::write(archive_dir.join("libggml-cuda.so"), b"backend").unwrap();
        let cuda = version_dir.join("cuda").join("lib");
        fs::create_dir_all(&cuda).unwrap();
        fs::write(version_dir.join("cuda").join("libraries.json"), b"{}").unwrap();

        let config = BinaryLaunchConfig::llama_cpp_dedicated(
            "b12969+cuda-12",
            &version_dir,
            "127.0.0.1",
            18081,
            temp_dir.path().join("model.gguf"),
        );

        assert_eq!(config.binary_path, archive_dir.join("llama-server"));
        // The version's directories first; whatever path Pumas inherited
        // (the driver's, on some hosts) after them.
        let path = config.env_vars.get("LD_LIBRARY_PATH").unwrap();
        assert!(
            path.starts_with(&format!("{}:{}", archive_dir.display(), cuda.display())),
            "{path}"
        );
        assert_eq!(llama_cpp_launch_refusal(&version_dir), None);

        // Installed before Pumas brought the CUDA libraries: not launched.
        fs::remove_file(version_dir.join("cuda").join("libraries.json")).unwrap();
        let reason = llama_cpp_launch_refusal(&version_dir).unwrap();
        assert!(reason.contains("choose Repair"), "{reason}");
    }

    #[test]
    fn test_llama_cpp_dedicated_binary_launch_config() {
        let temp_dir = TempDir::new().unwrap();
        let version_dir = temp_dir.path().join("launcher-data/llama-cpp");
        let model_path = temp_dir
            .path()
            .join("shared-resources/models/llm/test/model/model.gguf");

        let config = BinaryLaunchConfig::llama_cpp_dedicated(
            "local-build",
            &version_dir,
            "127.0.0.1",
            18081,
            &model_path,
        );

        assert!(config.binary_path.ends_with(
            Path::new("build")
                .join("bin")
                .join(executable_name("llama-server"))
        ));
        assert_eq!(
            config.extra_args,
            vec![
                "--host".to_string(),
                "127.0.0.1".to_string(),
                "--port".to_string(),
                "18081".to_string(),
                "--model".to_string(),
                model_path.to_string_lossy().to_string(),
            ]
        );
        assert_eq!(
            config.health_check_url.as_deref(),
            Some("http://127.0.0.1:18081")
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_binary_launch_fails_when_spawned_process_exits_immediately() {
        use std::os::unix::fs::PermissionsExt;

        let temp_dir = TempDir::new().unwrap();
        let script_path = temp_dir.path().join("exits-immediately");
        fs::write(&script_path, "#!/bin/sh\nexit 42\n").unwrap();
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755)).unwrap();
        let pid_file = temp_dir.path().join("runtime.pid");

        let config = BinaryLaunchConfig {
            tag: "test".to_string(),
            version_dir: temp_dir.path().to_path_buf(),
            binary_path: script_path,
            command: None,
            extra_args: Vec::new(),
            env_vars: HashMap::new(),
            pid_file: pid_file.clone(),
            log_file: None,
            ready_timeout: Duration::from_secs(1),
            health_check_url: Some("http://127.0.0.1:1".to_string()),
        };

        let result = ProcessLauncher::launch_binary(&config).unwrap();

        assert!(!result.success);
        assert!(!pid_file.exists());
        assert!(result
            .error
            .as_deref()
            .is_some_and(|message| message.contains("Process exited before")));
    }
}
