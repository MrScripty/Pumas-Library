//! Serving a model with an installed Strata version: the scan, setup's
//! preparation and the server's launch (ADR 0012).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::{COMPONENTS_DIR, COMPONENTS_RUNTIME, LAUNCHER};

/// Files kept in a profile's runtime directory.
pub const RUN_CONFIG_FILE: &str = "strata-run.json";
pub const READY_FILE: &str = "strata-ready.json";
pub const ENGINE_LOG_FILE: &str = "strata-engine.log";
/// The server's own output, the managed process's log.
pub const SERVER_LOG_FILE: &str = "runtime.log";
pub const PREPARE_LOG_FILE: &str = "strata-prepare.log";

/// The bound on what `strata scan` and setup print to their output.
pub(super) const MAX_TOOL_OUTPUT_BYTES: u64 = 8 * 1024 * 1024;
/// The bound on a run configuration setup writes.
pub(super) const MAX_RUN_CONFIG_BYTES: u64 = 1024 * 1024;

/// Where Strata keeps its own state for Pumas. Strata runs here as an
/// embedded host, as its desktop app does: its settings, profiles and
/// prepared model files are Pumas's, and nothing another Strata install
/// keeps in the user's own folders is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrataHome {
    root: PathBuf,
}

impl StrataHome {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The folder Strata prepares one model's files in. Each model has its
    /// own: Strata names prepared files after the build, so two models of
    /// the same build would otherwise overwrite each other's.
    pub fn model_data_dir(&self, package: &Path) -> PathBuf {
        use sha2::{Digest, Sha256};
        let digest = hex::encode(Sha256::digest(package.to_string_lossy().as_bytes()));
        self.root.join("models").join(&digest[..32])
    }

    /// The environment of a Strata process that only reads: the scan, the
    /// server and the engine installs. Strata refuses any download or
    /// install step in it.
    pub fn environment(&self, version_dir: &Path) -> Vec<(String, String)> {
        let mut environment = self.private_environment(version_dir);
        environment.push(("STRATA_NO_ACQUIRE".into(), "1".into()));
        environment
    }

    /// The environment of Strata's setup, which prepares a model's files.
    /// Setup runs its bundled preparation tools as install steps, which
    /// `STRATA_NO_ACQUIRE` refuses, so it is not set here. Pumas owns every
    /// download instead: setup's network goes through a proxy on a host that
    /// never resolves (RFC 6761 `.invalid`), so any fetch fails at once and
    /// setup carries on as offline. Strata reaches the network only through
    /// Python's urllib, which honors these variables.
    pub fn preparation_environment(&self, version_dir: &Path) -> Vec<(String, String)> {
        let mut environment = self.private_environment(version_dir);
        for name in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            environment.push((name.into(), OFFLINE_PROXY.into()));
        }
        // An inherited exception list must not let a host past the proxy.
        environment.push(("NO_PROXY".into(), String::new()));
        environment.push(("no_proxy".into(), String::new()));
        environment
    }

    fn private_environment(&self, version_dir: &Path) -> Vec<(String, String)> {
        let path = |path: PathBuf| path.to_string_lossy().into_owned();
        let home = |name: &str| path(self.root.join("home").join(name));
        vec![
            ("PYTHONNOUSERSITE".into(), "1".into()),
            ("PYTHONDONTWRITEBYTECODE".into(), "1".into()),
            (
                "STRATA_COMPONENTS_DIR".into(),
                path(version_dir.join(COMPONENTS_DIR)),
            ),
            (
                "STRATA_SETTINGS_FILE".into(),
                path(self.root.join("settings.json")),
            ),
            ("STRATA_PROFILE_DIR".into(), home("profiles")),
            ("STRATA_HOME".into(), home("strata")),
            ("STRATA_STATE_DIR".into(), home("state")),
            ("XDG_CONFIG_HOME".into(), home("config")),
            ("XDG_DATA_HOME".into(), home("data")),
            ("XDG_STATE_HOME".into(), home("state")),
            ("XDG_CACHE_HOME".into(), home("cache")),
            // Tuning saved by another Strata install must not change a launch.
            ("STRATA_NO_PRESET".into(), "1".into()),
        ]
    }
}

/// The proxy of Strata's setup: a host that never resolves, so setup has no
/// network.
pub const OFFLINE_PROXY: &str = "http://strata-offline.invalid:9";

/// What `strata scan` reports. Members this version does not use are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ScanReport {
    #[serde(default, rename = "use")]
    pub chosen: Option<ScanUse>,
    #[serde(default)]
    pub builds: Vec<ScanBuild>,
    #[serde(default)]
    pub problems: Vec<serde_json::Value>,
}

/// The build `strata scan` would install from the scanned folder.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ScanUse {
    pub family: String,
    pub model: String,
    pub gguf_dir: PathBuf,
    #[serde(default)]
    pub files: BTreeMap<String, PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ScanBuild {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub can_start: bool,
    #[serde(default)]
    pub missing: Vec<serde_json::Value>,
}

impl ScanReport {
    /// Why Strata found nothing it can start in the scanned folder.
    pub fn refusal(&self, folder: &Path) -> String {
        let describe = |value: &serde_json::Value| match value {
            serde_json::Value::String(text) => text.clone(),
            other => other
                .get("message")
                .or_else(|| other.get("name"))
                .and_then(serde_json::Value::as_str)
                .map_or_else(|| other.to_string(), str::to_owned),
        };
        let mut reasons: Vec<String> = self.problems.iter().map(describe).collect();
        for build in &self.builds {
            if !build.missing.is_empty() {
                reasons.push(format!(
                    "{} is missing {}",
                    build.title.as_deref().unwrap_or("a build"),
                    build
                        .missing
                        .iter()
                        .map(describe)
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        }
        let detail = if reasons.is_empty() {
            "it recognizes no model it runs there".to_string()
        } else {
            reasons.join("; ")
        };
        format!(
            "Strata cannot serve the files in {}: {detail}",
            folder.display()
        )
    }
}

/// One line of setup's JSONL output.
#[derive(Debug, Clone, Deserialize)]
struct SetupEvent {
    event: String,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    hint: Option<String>,
    #[serde(default)]
    run_config: Option<PathBuf>,
    #[serde(default)]
    exit_code: Option<i64>,
}

/// What setup's output says: the run configuration it wrote, or why it
/// stopped.
pub fn setup_outcome(output: &[u8]) -> Result<PathBuf, String> {
    let mut failure = None;
    let mut done = None;
    for line in String::from_utf8_lossy(output).lines() {
        let Ok(event) = serde_json::from_str::<SetupEvent>(line) else {
            continue;
        };
        match event.event.as_str() {
            "error" => {
                failure = Some(match (event.message, event.hint) {
                    (Some(message), Some(hint)) => format!("{message}. {hint}"),
                    (Some(message), None) => message,
                    (None, Some(hint)) => hint,
                    (None, None) => "setup reported an error".into(),
                });
            }
            "done" => done = Some((event.exit_code.unwrap_or(0), event.run_config)),
            _ => {}
        }
    }
    match (done, failure) {
        (Some((0, Some(config))), _) => Ok(config),
        (_, Some(failure)) => Err(failure),
        (Some((0, None)), None) => Err("setup finished without naming a run configuration".into()),
        (Some((code, _)), None) => Err(format!("setup stopped with exit code {code}")),
        (None, None) => Err("setup stopped without reporting its result".into()),
    }
}

/// The run configuration Pumas serves from: setup's own, with the served
/// name, the engine log and the context Pumas asks for, and with sleep never
/// blocked.
pub fn serving_config(
    mut config: serde_json::Value,
    model_name: &str,
    engine_log: &Path,
    context: Option<u32>,
) -> Result<serde_json::Value, String> {
    let object = config
        .as_object_mut()
        .ok_or("the run configuration Strata wrote is not a JSON object")?;
    object.insert("model_name".into(), model_name.into());
    object.insert(
        "log".into(),
        engine_log.to_string_lossy().into_owned().into(),
    );
    object.insert("prevent_sleep".into(), false.into());
    if let Some(context) = context {
        let args = object
            .get_mut("args")
            .and_then(serde_json::Value::as_array_mut)
            .ok_or("the run configuration Strata wrote has no engine arguments")?;
        set_engine_option(args, "--max-context", &context.to_string());
    }
    Ok(config)
}

/// Set `option` to `value` in an engine argument list, replacing an earlier
/// value.
pub(super) fn set_engine_option(args: &mut Vec<serde_json::Value>, option: &str, value: &str) {
    if let Some(index) = args.iter().position(|arg| arg.as_str() == Some(option)) {
        if index + 1 < args.len() {
            args[index + 1] = value.into();
            return;
        }
        args.truncate(index);
    }
    args.push(option.into());
    args.push(value.into());
}

/// The roles and files a launch passes to setup: what the scan chose, with
/// the declared slots in place of the scan's choice for their roles.
pub fn model_files(
    scanned: &BTreeMap<String, PathBuf>,
    declared: &[crate::model_library::components::ResolvedComponent],
) -> BTreeMap<String, PathBuf> {
    let mut files = scanned.clone();
    for component in declared {
        files.insert(component.slot.clone(), component.path.clone());
    }
    files
}

/// Setup's arguments for one model: install it offline, start nothing.
pub fn setup_args(
    chosen: &ScanUse,
    files: &BTreeMap<String, PathBuf>,
    data_dir: &Path,
) -> Vec<String> {
    let path = |path: &Path| path.to_string_lossy().into_owned();
    let mut args = vec![
        "install".into(),
        "--".into(),
        "--family".into(),
        chosen.family.clone(),
        "--model".into(),
        chosen.model.clone(),
        "--gguf-dir".into(),
        path(&chosen.gguf_dir),
    ];
    for (role, file) in files {
        args.push("--gguf-file".into());
        args.push(format!("{role}={}", path(file)));
    }
    args.extend([
        "--data-dir".into(),
        path(data_dir),
        "--vision".into(),
        if files.contains_key("mmproj") {
            "yes"
        } else {
            "no"
        }
        .into(),
        // Strata fetches the draft layer from Hugging Face unless one is
        // declared; Pumas owns model downloads, so without one it is off.
        "--mtp".into(),
        if files.contains_key("mtp") {
            "on"
        } else {
            "off"
        }
        .into(),
        "--yes".into(),
        "--no-start".into(),
        "--output".into(),
        "jsonl".into(),
    ]);
    args
}

/// Why the Strata server of the profile whose runtime directory is
/// `runtime_dir` stopped, from the last line of the engine's log or else the
/// server's.
pub fn stop_reason(runtime_dir: &Path) -> Option<String> {
    [ENGINE_LOG_FILE, SERVER_LOG_FILE]
        .iter()
        .find_map(|name| last_line(&std::fs::read(runtime_dir.join(name)).ok()?))
}

type PrepareLocks =
    std::sync::Mutex<std::collections::HashMap<PathBuf, std::sync::Arc<tokio::sync::Mutex<()>>>>;

static PREPARE_LOCKS: std::sync::LazyLock<PrepareLocks> =
    std::sync::LazyLock::new(Default::default);

/// One lock per model data folder: two launches of the same model prepare
/// it once, the second waiting for the first.
pub(super) fn prepare_lock(data_dir: &Path) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    let mut locks = PREPARE_LOCKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    locks.retain(|_, lock| std::sync::Arc::strong_count(lock) > 1);
    locks.entry(data_dir.to_path_buf()).or_default().clone()
}

/// The record a model's prepared folder keeps of the package it serves.
pub const MODEL_SOURCE_FILE: &str = "pumas-source.json";

/// Remove the prepared folders of models whose package is gone, and folders
/// without a record. A folder a launch is preparing is left alone: each
/// removal holds that folder's lock, so no launch can start preparing it
/// meanwhile. Prepared files are tens of GB, so they do not outlive their
/// model.
pub fn prune_model_data(home: &StrataHome) -> std::io::Result<Vec<PathBuf>> {
    let models = home.root.join("models");
    let entries = match std::fs::read_dir(&models) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut removed = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let lock = prepare_lock(&path);
        let Ok(_removing) = lock.try_lock() else {
            continue;
        };
        let current = std::fs::read(path.join(MODEL_SOURCE_FILE))
            .ok()
            .and_then(|record| serde_json::from_slice::<serde_json::Value>(&record).ok())
            .and_then(|record| record.get("package")?.as_str().map(PathBuf::from))
            .is_some_and(|package| package.is_dir() && home.model_data_dir(&package) == path);
        if current {
            continue;
        }
        let removal = if entry.file_type()?.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        match removal {
            Ok(()) => removed.push(path),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(removed)
}

/// Record in a model's prepared folder which package it serves.
pub(super) fn record_model_source(data_dir: &Path, package: &Path) -> crate::Result<()> {
    std::fs::create_dir_all(data_dir)
        .map_err(|error| crate::PumasError::io_with_path(error, data_dir))?;
    let package = package
        .to_str()
        .ok_or_else(|| crate::PumasError::InvalidParams {
            message: format!(
                "Strata cannot serve {}: its path is not valid UTF-8",
                package.display()
            ),
        })?;
    let record = data_dir.join(MODEL_SOURCE_FILE);
    std::fs::write(
        &record,
        serde_json::to_vec(&serde_json::json!({ "package": package }))?,
    )
    .map_err(|error| crate::PumasError::io_with_path(error, &record))
}

/// Run one Strata command of an installed version to completion as an owned
/// child, with its output in `output` and its diagnostics in `log`. The child
/// ends with Pumas and with the launch that asked for it.
pub(super) async fn run_strata(
    version_dir: &Path,
    environment: Vec<(String, String)>,
    args: Vec<String>,
    output: &Path,
    log: &Path,
) -> crate::Result<(std::process::ExitStatus, Vec<u8>)> {
    let launcher = version_dir.join(LAUNCHER);
    for file in [output, log] {
        if let Some(parent) = file.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|error| crate::PumasError::io_with_path(error, parent))?;
        }
    }
    let stdout = std::fs::File::create(output)
        .map_err(|error| crate::PumasError::io_with_path(error, output))?;
    let stderr = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .map_err(|error| crate::PumasError::io_with_path(error, log))?;
    let mut command = std::process::Command::new(&launcher);
    crate::platform::child_environment::apply_owned_child_environment(&mut command);
    command
        .args(&args)
        .envs(environment)
        .current_dir(version_dir)
        .stdin(std::process::Stdio::null())
        .stdout(stdout)
        .stderr(stderr);
    let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    struct CancelOnDrop(std::sync::Arc<std::sync::atomic::AtomicBool>);
    impl Drop for CancelOnDrop {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
    let _cancel_on_drop = CancelOnDrop(cancelled.clone());
    let status = tokio::task::spawn_blocking(
        move || -> std::io::Result<Option<std::process::ExitStatus>> {
            use crate::platform::managed_child::{ManagedChild, ManagedChildCustodySlot};
            let mut child =
                ManagedChild::spawn_bound_to_thread(&mut command, ManagedChildCustodySlot::new())?;
            loop {
                if cancelled.load(std::sync::atomic::Ordering::SeqCst) {
                    child.terminate_and_drain(std::time::Duration::from_secs(10))?;
                    return Ok(None);
                }
                if let Some(status) = child.observe_exit()? {
                    child.terminate_and_drain(std::time::Duration::from_secs(10))?;
                    return Ok(Some(status));
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
        },
    )
    .await
    .map_err(|error| crate::PumasError::Other(format!("Strata's supervisor failed: {error}")))?
    .map_err(|error| crate::PumasError::io_with_path(error, &launcher))?
    .ok_or_else(|| {
        crate::PumasError::Other("Strata's step was cancelled with its launch".into())
    })?;
    let bytes = read_bounded(output, MAX_TOOL_OUTPUT_BYTES).await?;
    Ok((status, bytes))
}

pub(super) async fn read_bounded(path: &Path, limit: u64) -> crate::Result<Vec<u8>> {
    let length = tokio::fs::metadata(path)
        .await
        .map_err(|error| crate::PumasError::io_with_path(error, path))?
        .len();
    if length > limit {
        return Err(crate::PumasError::Other(format!(
            "{} is {length} bytes, more than the {limit} a Strata step writes",
            path.display()
        )));
    }
    tokio::fs::read(path)
        .await
        .map_err(|error| crate::PumasError::io_with_path(error, path))
}

/// Prepare the launch of one model: find its files with `strata scan`, have
/// setup prepare them, and write the run configuration the server reads.
/// `primary_file` is the library's primary file of the model, when it has
/// one. Returns the model's first shard.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn prepare_launch(
    config: &mut crate::process::BinaryLaunchConfig,
    library_root: &Path,
    model_id: &str,
    primary_file: Option<PathBuf>,
    components: Option<crate::model_library::components::ModelComponents>,
    home: &StrataHome,
    runtime_dir: &Path,
    overrides: Option<&crate::runtime_profiles::RuntimeProfileLaunchOverrides>,
) -> crate::Result<PathBuf> {
    let invalid = |message: String| crate::PumasError::InvalidParams { message };
    let declared = match components {
        Some(components) if components.runtime != COMPONENTS_RUNTIME => {
            return Err(invalid(format!(
                "{model_id} declares components for {}, not Strata",
                components.runtime
            )));
        }
        Some(components) => {
            let root = library_root.to_path_buf();
            let own = model_id.to_owned();
            tokio::task::spawn_blocking(move || components.resolve(&root, &own))
                .await
                .map_err(|error| {
                    crate::PumasError::Other(format!("component check failed: {error}"))
                })?
                .map_err(invalid)?
        }
        None => Vec::new(),
    };
    let package = library_root.join(model_id);
    let folder = scan_folder(&declared, primary_file.as_deref(), &package);
    let version_dir = config.version_dir.clone();
    let prepare_log = runtime_dir.join(PREPARE_LOG_FILE);
    let (status, output) = run_strata(
        &version_dir,
        home.environment(&version_dir),
        vec![
            "scan".into(),
            folder.to_string_lossy().into_owned(),
            "--output".into(),
            "json".into(),
            "--no-pictures".into(),
            "--no-draft".into(),
        ],
        &runtime_dir.join("strata-scan.json"),
        &prepare_log,
    )
    .await?;
    let report: ScanReport = serde_json::from_slice(&output).map_err(|error| {
        invalid(format!(
            "strata scan ({status}) did not report its result ({error}); its output is in {}",
            prepare_log.display()
        ))
    })?;
    let chosen = report
        .chosen
        .clone()
        .ok_or_else(|| invalid(report.refusal(&folder)))?;
    let files = model_files(&chosen.files, &declared);
    let primary = files.get("shard1").cloned().ok_or_else(|| {
        invalid(format!(
            "Strata found no first shard in {}",
            folder.display()
        ))
    })?;

    let data_dir = home.model_data_dir(&package);
    let pruning = home.clone();
    match tokio::task::spawn_blocking(move || prune_model_data(&pruning)).await {
        Ok(Ok(removed)) if !removed.is_empty() => {
            tracing::info!(
                ?removed,
                "Removed Strata's prepared files of models that are gone"
            );
        }
        Ok(Ok(_)) => {}
        Ok(Err(error)) => tracing::warn!(%error, "Could not prune Strata's prepared files"),
        Err(error) => tracing::warn!(%error, "Strata's prepared-files check failed"),
    }
    let setup_config = {
        let lock = prepare_lock(&data_dir);
        let _preparing = lock.lock().await;
        record_model_source(&data_dir, &package)?;
        let (status, output) = run_strata(
            &version_dir,
            home.preparation_environment(&version_dir),
            setup_args(&chosen, &files, &data_dir),
            &runtime_dir.join("strata-setup.jsonl"),
            &prepare_log,
        )
        .await?;
        setup_outcome(&output).map_err(|reason| {
            invalid(format!(
                "Strata could not prepare {model_id} ({status}): {reason}. Its output is in {}",
                prepare_log.display()
            ))
        })?
    };
    let setup_bytes = read_bounded(&setup_config, MAX_RUN_CONFIG_BYTES).await?;
    let setup_value: serde_json::Value = serde_json::from_slice(&setup_bytes)?;
    let served = serving_config(
        setup_value,
        model_id,
        &runtime_dir.join(ENGINE_LOG_FILE),
        overrides.and_then(|overrides| overrides.context_size),
    )
    .map_err(invalid)?;
    let run_config = runtime_dir.join(RUN_CONFIG_FILE);
    tokio::fs::write(&run_config, serde_json::to_vec_pretty(&served)?)
        .await
        .map_err(|error| crate::PumasError::io_with_path(error, &run_config))?;
    clear_stale_run_files(runtime_dir).await?;
    let path = |path: &Path| path.to_string_lossy().into_owned();
    config.extra_args.extend([
        "--config".into(),
        path(&run_config),
        "--ready-file".into(),
        path(&runtime_dir.join(READY_FILE)),
    ]);
    config.env_vars.extend(home.environment(&version_dir));
    if let Some(device_id) = overrides
        .and_then(|overrides| overrides.device.as_ref())
        .and_then(|device| device.device_id.as_ref())
    {
        config
            .env_vars
            .insert("CUDA_VISIBLE_DEVICES".into(), device_id.clone());
    }
    Ok(primary)
}

/// The folder `strata scan` reads: the declared first shard's, else the
/// primary file's, else the model's package.
pub(super) fn scan_folder(
    declared: &[crate::model_library::components::ResolvedComponent],
    primary_file: Option<&Path>,
    package: &Path,
) -> PathBuf {
    declared
        .iter()
        .find(|component| component.slot == "shard1")
        .map(|component| component.path.as_path())
        .or(primary_file)
        .and_then(Path::parent)
        .map_or_else(|| package.to_path_buf(), Path::to_path_buf)
}

/// Remove what an earlier process of this profile left that would mislead
/// this launch: the server refuses a ready file that already exists, and an
/// old engine log would give a stop reason that is not this launch's.
pub(super) async fn clear_stale_run_files(runtime_dir: &Path) -> crate::Result<()> {
    for stale in [READY_FILE, ENGINE_LOG_FILE] {
        let stale = runtime_dir.join(stale);
        match tokio::fs::remove_file(&stale).await {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(crate::PumasError::io_with_path(error, &stale)),
        }
    }
    Ok(())
}

pub(super) const REFUSAL_LINE_CHARS: usize = 400;

/// The last non-empty line of a log, bounded for a refusal: what a server or
/// engine said as it stopped.
pub(super) fn last_line(output: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(output);
    let line = text
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    Some(line.chars().take(REFUSAL_LINE_CHARS).collect())
}
