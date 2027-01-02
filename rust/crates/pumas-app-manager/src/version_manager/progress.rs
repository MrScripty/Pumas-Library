//! Installation progress tracking.
//!
//! Tracks installation progress with stages, package weights,
//! and persistence for recovery.

use pumas_library::models::{InstallationProgress, InstallationProgressItem, InstallationStage};
use pumas_library::network::{
    ActivityUpdate, CopyableSource, MeasurementBasis, MeasurementCoverage, NetworkActivityRegistry,
    OperationId, TransferDirection, TransferId, TransferState,
};
use pumas_library::{PumasError, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};
use tokio::fs;
use tracing::{debug, warn};

/// Progress update sent through channels.
#[derive(Debug, Clone)]
pub enum ProgressUpdate {
    /// Stage changed.
    StageChanged {
        stage: InstallationStage,
        message: String,
    },
    /// Download progress.
    Download {
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
        speed_bytes_per_sec: Option<f64>,
    },
    /// Extraction progress.
    Extract { progress_percent: f32 },
    /// Virtual environment creation.
    Venv { message: String },
    /// Dependency installation progress.
    Dependency {
        package: String,
        completed_count: u32,
        total_count: Option<u32>,
        package_size: Option<u64>,
    },
    /// Setup progress.
    Setup { message: String },
    /// Overall progress update.
    Overall {
        progress_percent: f32,
        message: String,
    },
    /// Error occurred.
    Error { message: String },
    /// Installation completed.
    Completed { success: bool },
}

/// Package weight configuration for progress calculation.
pub struct PackageWeights;

impl PackageWeights {
    /// Default weight for unknown packages.
    pub const DEFAULT_WEIGHT: u32 = 1;

    /// Known package weights based on download size/complexity.
    pub fn get_weight(package_name: &str) -> u32 {
        match package_name.to_lowercase().as_str() {
            // Heavy packages
            "torch" | "pytorch" => 15,
            "torchvision" => 5,
            "tensorflow" | "tensorflow-gpu" => 12,
            "jax" | "jaxlib" => 8,
            "triton" => 6,

            // Medium packages
            "opencv-python" | "opencv-python-headless" => 4,
            "transformers" => 3,
            "diffusers" => 3,
            "accelerate" => 2,
            "safetensors" => 2,
            "onnxruntime" | "onnxruntime-gpu" => 4,
            "xformers" => 5,
            "numpy" => 2,
            "scipy" => 3,
            "pandas" => 2,
            "pillow" => 2,

            // Light packages
            "tqdm" | "requests" | "aiohttp" | "httpx" => 1,
            _ => Self::DEFAULT_WEIGHT,
        }
    }

    /// Calculate total weight for a list of packages.
    pub fn total_weight(packages: &[String]) -> u32 {
        packages.iter().map(|p| Self::get_weight(p)).sum()
    }
}

/// The steps of a managed Python runtime install (Torch, or a Python server),
/// in the order Torch runs them.
///
/// The stage weights of [`InstallationStage`] describe an archive install. A
/// Python runtime spends its time on its wheels, so each of its steps covers
/// its own span of the whole install instead. The spans follow an observed
/// Torch 2.15.0 (CUDA) install: about three quarters of its time went to
/// resolving and downloading, most of the rest to installing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PythonInstallStep {
    /// Create the managed Python environment.
    Environment,
    /// Choose the wheel the rest is resolved around.
    SelectWheel,
    /// Download that wheel, before the other wheels are known.
    LeadWheel,
    /// Resolve every other package.
    Resolve,
    /// Download every other wheel.
    Wheels,
    /// Install the downloaded wheels.
    Install,
    /// Let pip download the wheels and install them, where the shared
    /// download could not.
    DownloadAndInstall,
    /// Check the installed runtime.
    Check,
}

impl PythonInstallStep {
    pub(crate) fn stage(self) -> InstallationStage {
        match self {
            Self::Environment => InstallationStage::Venv,
            Self::SelectWheel
            | Self::LeadWheel
            | Self::Resolve
            | Self::Wheels
            | Self::Install
            | Self::DownloadAndInstall => InstallationStage::Dependencies,
            Self::Check => InstallationStage::Setup,
        }
    }

    /// Where the step starts and ends, in percent of the whole install.
    fn span(self) -> (f32, f32) {
        match self {
            Self::Environment => (0.0, 2.0),
            Self::SelectWheel => (2.0, 3.0),
            Self::LeadWheel => (3.0, 25.0),
            Self::Resolve => (25.0, 30.0),
            Self::Wheels => (30.0, 75.0),
            Self::Install => (75.0, 95.0),
            Self::DownloadAndInstall => (30.0, 95.0),
            Self::Check => (95.0, 99.0),
        }
    }
}

/// How far the download of one wheel set is.
#[derive(Clone, Debug, Default)]
pub(crate) struct WheelSetTransfer<'a> {
    /// The wheel being transferred.
    pub(crate) source_url: Option<&'a str>,
    pub(crate) active: bool,
    /// Bytes of that wheel so far, from which its speed is measured.
    pub(crate) file_bytes: u64,
    /// Bytes of the whole set so far.
    pub(crate) set_bytes: u64,
    /// Share of the set done, from zero to one.
    pub(crate) share: f32,
    /// Bytes of the whole set, only when every size is known and no later set
    /// follows: what the install downloads in total is unknown before that.
    pub(crate) total_bytes: Option<u64>,
    pub(crate) eta_seconds: Option<f64>,
}

/// An install that has not completed never reports more than this.
const MAX_UNFINISHED_PERCENT: f32 = 99.0;

/// Installation progress tracker with persistence.
pub struct InstallationProgressTracker {
    /// Cache directory for state persistence.
    cache_dir: PathBuf,
    /// Current state file name.
    state_filename: String,
    /// Current installation state.
    state: Mutex<Option<InstallationProgressState>>,
    /// Transfer observations shared by the library's network producers.
    network_activity: NetworkActivityRegistry,
    /// Orders persisted snapshots; shared by every tracker of this file.
    persistence: Arc<PersistOrder>,
    /// When an in-flight transfer last reached the file (see
    /// [`Self::persist_transfer_state`]).
    last_transfer_persist: Mutex<Option<Instant>>,
}

/// In-flight transfers report once per network chunk. The file is a
/// diagnostic that Pumas does not reload, so their snapshots reach it at most
/// this often: an update within this interval of the last written one is
/// skipped, and the file catches up at the next written update. Every other
/// change, and a transfer's end, is written at once.
const TRANSFER_PERSIST_INTERVAL: Duration = Duration::from_secs(1);

/// Orders the state file's writes and removals.
///
/// Every app's tracker writes the same file, so one order exists per path in
/// the process (see [`PersistOrder::for_path`]). Every snapshot gets a
/// generation while its tracker's state lock is held, so one tracker's
/// generations follow its state changes, and generations from different
/// trackers follow the order they were taken in. Callers that change state
/// concurrently may reach the disk in either order; a write that finds a
/// newer generation already settled (a newer write or a removal) does
/// nothing. Each write replaces the file whole through a temporary file and a
/// rename, so a reader never sees a torn or interleaved file. The file is a
/// diagnostic snapshot that Pumas does not reload, so it is not fsynced.
#[derive(Debug, Default)]
struct PersistOrder {
    /// Last generation handed out.
    issued: AtomicU64,
    /// Generation of the write or removal that last reached the disk.
    settled: Mutex<u64>,
    /// Whether this process already judged the file left by an earlier one.
    swept: AtomicBool,
}

/// Temporary files for `name` are `<prefix><pid>.<sequence>.tmp`.
fn temp_prefix(name: &str) -> String {
    format!(".{name}.")
}

/// A temporary file lives from its creation to its rename, a few hundred
/// bytes later. One left untouched this long was abandoned by a process that
/// stopped in between, whichever process it was: a live writer, here or in
/// another instance sharing the directory, is never this slow, and a process
/// id says nothing once ids are reused.
const ABANDONED_TEMP_AGE: Duration = Duration::from_secs(60);

/// Remove temporary files for `state_path` that were abandoned between their
/// creation and their rename over the state file.
async fn remove_abandoned_temp_files(state_path: &Path) {
    let (Some(parent), Some(name)) = (state_path.parent(), state_path.file_name()) else {
        return;
    };
    let prefix = temp_prefix(&name.to_string_lossy());
    let Ok(mut entries) = fs::read_dir(parent).await else {
        return;
    };
    let now = SystemTime::now();
    while let Ok(Some(entry)) = entries.next_entry().await {
        let file_name = entry.file_name().to_string_lossy().into_owned();
        if !(file_name.starts_with(&prefix) && file_name.ends_with(".tmp")) {
            continue;
        }
        let abandoned = match entry.metadata().await.and_then(|meta| meta.modified()) {
            Ok(modified) => now
                .duration_since(modified)
                .is_ok_and(|age| age >= ABANDONED_TEMP_AGE),
            Err(_) => false,
        };
        if !abandoned {
            continue;
        }
        match fs::remove_file(entry.path()).await {
            Ok(()) => warn!(
                "Removed abandoned progress state temporary file {}",
                entry.path().display()
            ),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => warn!(
                "Failed to remove abandoned progress state {}: {}",
                entry.path().display(),
                err
            ),
        }
    }
}

impl PersistOrder {
    /// The one order for `state_path` in this process.
    fn for_path(state_path: &Path) -> Arc<Self> {
        static ORDERS: OnceLock<Mutex<HashMap<PathBuf, Arc<PersistOrder>>>> = OnceLock::new();
        ORDERS
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .entry(state_path.to_path_buf())
            .or_default()
            .clone()
    }

    fn next(&self) -> u64 {
        self.issued.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Replace the state file with `json` unless a newer generation settled.
    fn write(&self, state_path: &Path, json: &str, generation: u64) -> Result<()> {
        let mut settled = self
            .settled
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if generation <= *settled {
            return Ok(());
        }
        let parent = state_path.parent().ok_or_else(|| PumasError::Io {
            message: "Progress state path has no parent directory".into(),
            path: Some(state_path.to_path_buf()),
            source: None,
        })?;
        let name = state_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        // The process id and a process-wide sequence keep temporary names
        // unique across state files in this directory and across processes
        // that share it; writes to one path are already serialized above.
        static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let temp = parent.join(format!(
            "{}{}.{sequence}.tmp",
            temp_prefix(&name),
            std::process::id()
        ));
        let written = (|| {
            use std::io::Write;
            // The directory exists after the first write; create it only
            // when it is missing.
            let mut file = match std::fs::File::create(&temp) {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    std::fs::create_dir_all(parent)?;
                    std::fs::File::create(&temp)?
                }
                created => created?,
            };
            file.write_all(json.as_bytes())?;
            std::fs::rename(&temp, state_path)
        })();
        if let Err(e) = written {
            let _ = std::fs::remove_file(&temp);
            return Err(PumasError::Io {
                message: format!("Failed to write progress state: {}", e),
                path: Some(state_path.to_path_buf()),
                source: Some(e),
            });
        }
        *settled = generation;
        Ok(())
    }

    /// Remove the state file if it holds a completed installation from an
    /// earlier session, or cannot be read.
    ///
    /// Every app's version manager sweeps at startup, one after another, so
    /// only the first sweep of this path in the process judges the file, and
    /// only if this process has not written or removed it yet: a snapshot
    /// written this session (a recovery report, for example) is current. The
    /// file is read, judged and removed under the order's lock, so no write
    /// lands in between.
    fn remove_stale(&self, state_path: &Path) {
        let _settled = self
            .settled
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if self.swept.swap(true, Ordering::SeqCst) || self.issued.load(Ordering::SeqCst) > 0 {
            return;
        }
        match std::fs::read(state_path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
            Err(err) => warn!(
                "Removing unreadable installation state {}: {}",
                state_path.display(),
                err
            ),
            Ok(bytes) => match serde_json::from_slice::<InstallationProgressState>(&bytes) {
                Ok(state) if state.completed_at.is_none() => return,
                Ok(state) => debug!(
                    "Clearing stale completed installation state for {} from previous session",
                    state.tag
                ),
                // A torn, empty or otherwise unreadable record can never be
                // reloaded; keeping it would only mislead its readers.
                Err(err) => warn!(
                    "Removing unreadable installation state {}: {}",
                    state_path.display(),
                    err
                ),
            },
        }
        if let Err(err) = std::fs::remove_file(state_path) {
            if err.kind() != std::io::ErrorKind::NotFound {
                warn!(
                    "Failed to remove progress state {}: {}",
                    state_path.display(),
                    err
                );
            }
        }
    }

    /// Remove the state file and fence off every older pending write.
    fn remove(&self, state_path: &Path, generation: u64) {
        let mut settled = self
            .settled
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if generation <= *settled {
            return;
        }
        *settled = generation;
        if let Err(err) = std::fs::remove_file(state_path) {
            if err.kind() != std::io::ErrorKind::NotFound {
                warn!(
                    "Failed to remove progress state {}: {}",
                    state_path.display(),
                    err
                );
            }
        }
    }
}

/// Internal state for tracking.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstallationProgressState {
    tag: String,
    started_at: String,
    stage: InstallationStage,
    stage_progress: f32,
    overall_progress: f32,
    current_item: Option<String>,
    #[serde(default)]
    download_source_url: Option<String>,
    #[serde(default)]
    download_active: bool,
    #[serde(default)]
    download_measurement_available: Option<bool>,
    download_speed: Option<f64>,
    eta_seconds: Option<f64>,
    total_size: Option<u64>,
    downloaded_bytes: u64,
    dependency_count: Option<u32>,
    completed_dependencies: u32,
    completed_items: Vec<InstallationProgressItem>,
    error: Option<String>,
    completed_at: Option<String>,
    success: Option<bool>,
    log_path: Option<String>,
    total_weight: u32,
    completed_weight: u32,
    pid: Option<u32>,
    /// The step of a Python runtime install that the stage progress measures.
    #[serde(skip)]
    step: Option<PythonInstallStep>,
    /// Bytes of this install's finished transfers.
    #[serde(skip)]
    settled_bytes: u64,
    /// Bytes of the file pip is on, which are not settled yet.
    #[serde(skip)]
    pip_file_bytes: u64,
}

impl InstallationProgressTracker {
    /// Create a new progress tracker.
    pub fn new(cache_dir: PathBuf) -> Self {
        let state_filename = "installation-state.json".to_string();
        let persistence = PersistOrder::for_path(&cache_dir.join(&state_filename));
        Self {
            cache_dir,
            state_filename,
            state: Mutex::new(None),
            network_activity: NetworkActivityRegistry::new(),
            persistence,
            last_transfer_persist: Mutex::new(None),
        }
    }

    /// Create a new progress tracker and clear stale completed state asynchronously.
    pub async fn new_with_stale_cleanup(cache_dir: PathBuf) -> Self {
        let tracker = Self::new(cache_dir);
        tracker.clear_stale_state_file_async().await;
        tracker
    }

    /// Clear the state file if it contains a completed installation.
    /// This prevents stale "completed" states from persisting across restarts.
    async fn clear_stale_state_file_async(&self) {
        let state_path = self.cache_dir.join(&self.state_filename);
        remove_abandoned_temp_files(&state_path).await;
        let persistence = self.persistence.clone();
        if let Err(err) =
            tokio::task::spawn_blocking(move || persistence.remove_stale(&state_path)).await
        {
            warn!("Stale progress state cleanup task failed: {}", err);
        }
    }

    /// Start tracking a new installation.
    pub fn start_installation(
        &mut self,
        tag: &str,
        total_size: Option<u64>,
        dependency_count: Option<u32>,
        log_path: Option<&str>,
    ) {
        self.clear_network_activity();
        let state = InstallationProgressState {
            tag: tag.to_string(),
            started_at: chrono::Utc::now().to_rfc3339(),
            stage: InstallationStage::Download,
            stage_progress: 0.0,
            overall_progress: 0.0,
            current_item: None,
            download_source_url: None,
            download_active: false,
            download_measurement_available: None,
            download_speed: None,
            eta_seconds: None,
            total_size,
            downloaded_bytes: 0,
            dependency_count,
            completed_dependencies: 0,
            completed_items: Vec::new(),
            error: None,
            completed_at: None,
            success: None,
            log_path: log_path.map(String::from),
            total_weight: 0,
            completed_weight: 0,
            pid: None,
            step: None,
            settled_bytes: 0,
            pip_file_bytes: 0,
        };

        *self.state.lock().unwrap() = Some(state);
        let _ = self.persist_state();
        debug!("Started tracking installation for {}", tag);
    }

    /// Update the current stage.
    pub fn update_stage(
        &mut self,
        stage: InstallationStage,
        progress: f32,
        current_item: Option<&str>,
    ) {
        self.enter_stage(stage, None, progress, current_item);
    }

    /// Start a step of a managed Python runtime install.
    pub(crate) fn start_step(&mut self, step: PythonInstallStep, current_item: &str) {
        self.enter_stage(step.stage(), Some(step), 0.0, Some(current_item));
    }

    fn enter_stage(
        &mut self,
        stage: InstallationStage,
        step: Option<PythonInstallStep>,
        progress: f32,
        current_item: Option<&str>,
    ) {
        self.clear_network_activity();
        let mut guard = self.state.lock().unwrap();
        if let Some(ref mut state) = *guard {
            state.stage = stage;
            state.step = step;
            state.stage_progress = progress.clamp(0.0, 100.0);
            state.current_item = current_item.map(String::from);
            state.download_source_url = None;
            state.download_active = false;
            state.download_measurement_available = None;
            state.download_speed = None;
            state.eta_seconds = None;
            state.overall_progress = self.calculate_overall_progress(state);
        }
        drop(guard);
        let _ = self.persist_state();
    }

    /// Update download progress.
    pub fn update_download_progress(
        &mut self,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
        speed_bytes_per_sec: Option<f64>,
    ) {
        let active = total_bytes.is_none_or(|total| downloaded_bytes < total);
        let measured_speed = self
            .record_network_activity(
                "installer-download",
                None,
                active,
                downloaded_bytes,
                total_bytes,
            )
            .or(speed_bytes_per_sec);
        let mut guard = self.state.lock().unwrap();
        if let Some(ref mut state) = *guard {
            state.downloaded_bytes = downloaded_bytes;
            state.download_source_url = None;
            state.download_active = active;
            state.download_measurement_available = Some(true);
            if let Some(total) = total_bytes {
                state.total_size = Some(total);
                state.stage_progress = (downloaded_bytes as f32 / total as f32) * 100.0;
            }
            state.download_speed = active.then_some(measured_speed).flatten();

            // Calculate ETA
            if let (Some(speed), Some(total)) = (measured_speed, state.total_size) {
                if speed > 0.0 && downloaded_bytes < total {
                    let remaining = total - downloaded_bytes;
                    state.eta_seconds = Some(remaining as f64 / speed);
                }
            }

            state.overall_progress = self.calculate_overall_progress(state);
        }
        drop(guard);
        self.persist_transfer_state(active);
    }

    /// Record one transfer of pip's, without changing stage completion.
    ///
    /// pip names the size of the file it is on, never how much it will fetch
    /// in all, so the install's total size and time left are unknown here.
    /// What it fetches to resolve shows as activity and speed but is not
    /// counted: older versions read whole wheels for their metadata, and the
    /// shared download then fetches the chosen ones.
    pub fn update_network_transfer(
        &mut self,
        source_url: Option<&str>,
        active: bool,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
        speed_bytes_per_sec: Option<f64>,
        measurement_available: bool,
    ) {
        if !active && downloaded_bytes == 0 && source_url.is_none() {
            // pip is ready, or cannot be measured: nothing moved.
            if let Some(ref mut state) = *self.state.lock().unwrap() {
                state.download_active = false;
                state.download_speed = None;
                state.download_measurement_available = Some(measurement_available);
            }
            self.persist_transfer_state(false);
            return;
        }
        let transfer_key = source_url.map_or_else(
            || "torch-pip-download".to_owned(),
            |source| format!("torch-wheel:{source}"),
        );
        let measured_speed = self
            .record_network_activity(
                &transfer_key,
                source_url,
                active,
                downloaded_bytes,
                total_bytes,
            )
            .or(speed_bytes_per_sec);
        let mut guard = self.state.lock().unwrap();
        if let Some(ref mut state) = *guard {
            if state.step != Some(PythonInstallStep::Resolve) {
                // pip is sampled, so the end of a short file can go unseen:
                // another source or a smaller count means the last file is done.
                if state.download_source_url.as_deref() != source_url
                    || downloaded_bytes < state.pip_file_bytes
                {
                    state.settled_bytes = state.settled_bytes.saturating_add(state.pip_file_bytes);
                }
                state.downloaded_bytes = state.settled_bytes.saturating_add(downloaded_bytes);
                state.pip_file_bytes = downloaded_bytes;
                if !active {
                    state.settled_bytes = state.downloaded_bytes;
                    state.pip_file_bytes = 0;
                }
            }
            state.download_source_url = source_url.map(str::to_owned);
            state.download_active = active;
            state.download_measurement_available = Some(measurement_available);
            state.total_size = None;
            state.eta_seconds = None;
            state.download_speed = active
                .then_some(measured_speed)
                .flatten()
                .filter(|speed| speed.is_finite() && *speed >= 0.0);
        }
        drop(guard);
        self.persist_transfer_state(active);
    }

    /// Record how far the wheel set of the current step is downloaded. The
    /// bytes count on from the install's earlier transfers.
    pub(crate) fn update_wheel_set(&mut self, transfer: &WheelSetTransfer<'_>) {
        let measured_speed = self.record_network_activity(
            &format!("torch-wheel:{}", transfer.source_url.unwrap_or_default()),
            transfer.source_url,
            transfer.active,
            transfer.file_bytes,
            None,
        );
        let mut guard = self.state.lock().unwrap();
        if let Some(ref mut state) = *guard {
            state.download_source_url = transfer.source_url.map(str::to_owned);
            state.download_active = transfer.active;
            state.download_measurement_available = Some(true);
            state.downloaded_bytes = state.settled_bytes.saturating_add(transfer.set_bytes);
            state.total_size = transfer
                .total_bytes
                .map(|total| state.settled_bytes.saturating_add(total));
            state.eta_seconds = transfer.eta_seconds;
            state.download_speed = transfer
                .active
                .then_some(measured_speed)
                .flatten()
                .filter(|speed| speed.is_finite() && *speed >= 0.0);
            // A wheel fetched again from its start never moves the bar back.
            state.stage_progress = state
                .stage_progress
                .max((transfer.share * 100.0).clamp(0.0, 100.0));
            state.overall_progress = self.calculate_overall_progress(state);
        }
        drop(guard);
        self.persist_transfer_state(transfer.active);
    }

    /// The current wheel set is complete: later transfers count on from it.
    pub(crate) fn settle_wheel_set(&mut self, transfer: &WheelSetTransfer<'_>) {
        self.update_wheel_set(transfer);
        if let Some(ref mut state) = *self.state.lock().unwrap() {
            state.settled_bytes = state.downloaded_bytes;
        }
    }

    /// Persist a transfer update, at most once per
    /// [`TRANSFER_PERSIST_INTERVAL`] while the transfer is in flight, so
    /// chunk-rate updates do not each cost a file replacement on the caller's
    /// thread. The update that ends a transfer is always written.
    fn persist_transfer_state(&self, active: bool) {
        let now = Instant::now();
        {
            let mut last = self
                .last_transfer_persist
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if active && last.is_some_and(|at| now.duration_since(at) < TRANSFER_PERSIST_INTERVAL) {
                return;
            }
            *last = active.then_some(now);
        }
        let _ = self.persist_state();
    }

    fn record_network_activity(
        &self,
        transfer_key: &str,
        source_url: Option<&str>,
        active: bool,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
    ) -> Option<f64> {
        let (operation_id, transfer_id) = {
            let guard = self.state.lock().unwrap();
            let state = guard.as_ref()?;
            let operation_id = OperationId(format!("{}:{}", state.tag, state.started_at));
            let transfer_id = TransferId(format!("{}:{transfer_key}", operation_id.0));
            (operation_id, transfer_id)
        };
        let activity = self
            .network_activity
            .update(ActivityUpdate {
                operation_id,
                transfer_id: transfer_id.clone(),
                direction: TransferDirection::Download,
                source: Some(CopyableSource::new(source_url, None)),
                expected_bytes: total_bytes,
                cumulative_bytes: Some(downloaded_bytes),
                state: if active {
                    TransferState::Active
                } else {
                    TransferState::Completed
                },
                basis: MeasurementBasis::Payload,
                coverage: MeasurementCoverage::Complete,
                sampled_at: Instant::now(),
            })
            .ok()?;
        if !active {
            self.network_activity.remove(&transfer_id);
        }
        activity.rate_bytes_per_second
    }

    fn clear_network_activity(&self) {
        let operation_id = {
            let guard = self.state.lock().unwrap();
            guard
                .as_ref()
                .map(|state| OperationId(format!("{}:{}", state.tag, state.started_at)))
        };
        if let Some(operation_id) = operation_id {
            for activity in self.network_activity.for_operation(&operation_id) {
                self.network_activity.remove(&activity.transfer_id);
            }
        }
    }

    /// Update dependency installation progress.
    pub fn update_dependency_progress(
        &mut self,
        current_package: &str,
        completed_count: u32,
        total_count: Option<u32>,
        _package_size: Option<u64>,
    ) {
        let mut guard = self.state.lock().unwrap();
        if let Some(ref mut state) = *guard {
            state.current_item = Some(current_package.to_string());
            state.completed_dependencies = completed_count;
            if let Some(total) = total_count {
                state.dependency_count = Some(total);
            }

            // Calculate stage progress based on weights
            if state.total_weight > 0 {
                state.stage_progress =
                    (state.completed_weight as f32 / state.total_weight as f32) * 100.0;
            } else if let Some(total) = state.dependency_count {
                if total > 0 {
                    state.stage_progress = (completed_count as f32 / total as f32) * 100.0;
                }
            }

            state.overall_progress = self.calculate_overall_progress(state);
        }
        drop(guard);
        let _ = self.persist_state();
    }

    /// Set dependency weights for accurate progress tracking.
    pub fn set_dependency_weights(&mut self, packages: &[String]) {
        let mut guard = self.state.lock().unwrap();
        if let Some(ref mut state) = *guard {
            state.total_weight = PackageWeights::total_weight(packages);
            state.completed_weight = 0;
        }
        drop(guard);
        let _ = self.persist_state();
    }

    /// Mark a package as completed.
    pub fn complete_package(&mut self, package_name: &str) {
        let mut guard = self.state.lock().unwrap();
        if let Some(ref mut state) = *guard {
            state.completed_weight += PackageWeights::get_weight(package_name);
            state.completed_dependencies += 1;

            // Add to completed items
            state.completed_items.push(InstallationProgressItem {
                name: package_name.to_string(),
                item_type: "package".to_string(),
                size: None,
                completed_at: chrono::Utc::now().to_rfc3339(),
            });

            // Update stage progress
            if state.total_weight > 0 {
                state.stage_progress =
                    (state.completed_weight as f32 / state.total_weight as f32) * 100.0;
            }

            state.overall_progress = self.calculate_overall_progress(state);
        }
        drop(guard);
        let _ = self.persist_state();
    }

    /// Add a completed item (archive, package, etc.).
    pub fn add_completed_item(&mut self, item_name: &str, item_type: &str, size: Option<u64>) {
        let mut guard = self.state.lock().unwrap();
        if let Some(ref mut state) = *guard {
            state.completed_items.push(InstallationProgressItem {
                name: item_name.to_string(),
                item_type: item_type.to_string(),
                size,
                completed_at: chrono::Utc::now().to_rfc3339(),
            });
        }
        drop(guard);
        let _ = self.persist_state();
    }

    /// Set PID for process tracking.
    pub fn set_pid(&mut self, pid: u32) {
        let mut guard = self.state.lock().unwrap();
        if let Some(ref mut state) = *guard {
            state.pid = Some(pid);
        }
        drop(guard);
        let _ = self.persist_state();
    }

    /// Set an error.
    pub fn set_error(&mut self, error_msg: &str) {
        let mut guard = self.state.lock().unwrap();
        if let Some(ref mut state) = *guard {
            state.error = Some(error_msg.to_string());
        }
        drop(guard);
        let _ = self.persist_state();
    }

    /// Mark installation as completed.
    pub fn complete_installation(&mut self, success: bool) {
        self.clear_network_activity();
        let mut guard = self.state.lock().unwrap();
        if let Some(ref mut state) = *guard {
            state.completed_at = Some(chrono::Utc::now().to_rfc3339());
            state.success = Some(success);
            state.download_active = false;
            state.download_measurement_available = None;
            state.download_speed = None;
            if success {
                state.stage_progress = 100.0;
                state.overall_progress = 100.0;
                state.eta_seconds = None;
            }
        }
        drop(guard);
        let _ = self.persist_state();
        debug!("Installation completed: success={}", success);
    }

    /// Get the current state as InstallationProgress.
    pub fn get_current_state(&self) -> Option<InstallationProgress> {
        let guard = self.state.lock().unwrap();
        guard.as_ref().map(|state| InstallationProgress {
            tag: Some(state.tag.clone()),
            started_at: Some(state.started_at.clone()),
            stage: Some(state.stage),
            stage_progress: Some(state.stage_progress),
            overall_progress: Some(state.overall_progress),
            current_item: state.current_item.clone(),
            download_source_url: state.download_source_url.clone(),
            download_active: state.download_active,
            download_measurement_available: state.download_measurement_available,
            download_speed: state.download_speed,
            eta_seconds: state.eta_seconds,
            total_size: state.total_size,
            downloaded_bytes: Some(state.downloaded_bytes),
            dependency_count: state.dependency_count,
            completed_dependencies: Some(state.completed_dependencies),
            completed_items: Some(state.completed_items.clone()),
            error: state.error.clone(),
            completed_at: state.completed_at.clone(),
            success: state.success,
            log_path: state.log_path.clone(),
        })
    }

    /// Clear the current state.
    pub fn clear(&mut self) {
        let generation = self.clear_state();
        let state_path = self.cache_dir.join(&self.state_filename);
        self.persistence.remove(&state_path, generation);
    }

    /// Drop the in-memory state and take the generation of its removal.
    fn clear_state(&self) -> u64 {
        let mut guard = self.state.lock().unwrap();
        *guard = None;
        self.persistence.next()
    }

    /// Clear state only if installation is completed.
    /// Used to clean up after frontend has had time to poll final status.
    pub fn clear_completed_state(&mut self) {
        let should_clear = {
            let guard = self.state.lock().unwrap();
            guard
                .as_ref()
                .map(|s| s.completed_at.is_some())
                .unwrap_or(false)
        };
        if should_clear {
            debug!("Clearing completed installation state");
            self.clear();
        }
    }

    /// Clear completed state without blocking the async runtime on file removal.
    pub async fn clear_completed_state_async(&mut self) {
        let should_clear = {
            let guard = self.state.lock().unwrap();
            guard
                .as_ref()
                .map(|s| s.completed_at.is_some())
                .unwrap_or(false)
        };
        if should_clear {
            debug!("Clearing completed installation state");
            let generation = self.clear_state();
            let state_path = self.cache_dir.join(&self.state_filename);
            let persistence = self.persistence.clone();
            if let Err(err) =
                tokio::task::spawn_blocking(move || persistence.remove(&state_path, generation))
                    .await
            {
                warn!("Progress state removal task failed: {}", err);
            }
        }
    }

    /// The share of the whole install that is done. It never falls below what
    /// this install already reported (an attempt with another build starts its
    /// steps again), and only [`Self::complete_installation`] reports 100 %.
    fn calculate_overall_progress(&self, state: &InstallationProgressState) -> f32 {
        let reached = match state.step {
            Some(step) => {
                let (start, end) = step.span();
                start + (end - start) * state.stage_progress / 100.0
            }
            None => Self::staged_progress(state),
        };
        reached
            .min(MAX_UNFINISHED_PERCENT)
            .max(state.overall_progress)
    }

    fn staged_progress(state: &InstallationProgressState) -> f32 {
        let stage_weight = state.stage.weight();
        let stage_start = match state.stage {
            InstallationStage::Resolving => 0.0,
            InstallationStage::Download => InstallationStage::Resolving.cumulative_weight(),
            InstallationStage::Extract => InstallationStage::Download.cumulative_weight(),
            InstallationStage::Venv => InstallationStage::Extract.cumulative_weight(),
            InstallationStage::Dependencies => InstallationStage::Venv.cumulative_weight(),
            InstallationStage::Setup => InstallationStage::Dependencies.cumulative_weight(),
        };

        let stage_contribution = (state.stage_progress / 100.0) * stage_weight;
        ((stage_start + stage_contribution) * 100.0).clamp(0.0, 100.0)
    }

    fn snapshot_persist_payload(&self) -> Result<Option<(PathBuf, String, u64)>> {
        let guard = self.state.lock().unwrap();
        let Some(state) = guard.as_ref() else {
            return Ok(None);
        };

        let state_path = self.cache_dir.join(&self.state_filename);
        let json = serde_json::to_string_pretty(state)?;
        // Taken under the state lock, so generations follow state changes.
        let generation = self.persistence.next();
        Ok(Some((state_path, json, generation)))
    }

    /// Persist state to disk.
    ///
    /// The file is a diagnostic snapshot that Pumas does not reload, so a failed
    /// write is logged and never fails the operation that changed the state.
    fn persist_state(&self) -> Result<()> {
        let snapshot = match self.snapshot_persist_payload() {
            Ok(Some(snapshot)) => snapshot,
            Ok(None) => return Ok(()),
            Err(err) => {
                warn!("Failed to serialize progress state: {}", err);
                return Ok(());
            }
        };
        let (state_path, json, generation) = snapshot;
        // Written on the caller's thread before the change is reported. The
        // file is a few hundred bytes; stage changes are rare and chunk-rate
        // transfer updates are throttled by `persist_transfer_state`. It is
        // not a mirror of this tracker: skipped transfer updates appear only
        // with the next written one, a failed write is only logged, and
        // another app's tracker may since have written a newer snapshot.
        if let Err(err) = self.persistence.write(&state_path, &json, generation) {
            warn!("{}", err);
        }
        Ok(())
    }

    /// Load state from disk (for recovery).
    ///
    /// Pumas does not call this. The file is a diagnostic: it may omit
    /// in-flight transfer updates skipped by the throttle, may miss a write
    /// that failed, may hold another app's newer snapshot, and is not
    /// fsynced.
    pub fn load_from_disk(&mut self) -> Option<InstallationProgress> {
        let state_path = self.cache_dir.join(&self.state_filename);
        if !state_path.exists() {
            return None;
        }

        match std::fs::read_to_string(&state_path) {
            Ok(json) => match serde_json::from_str::<InstallationProgressState>(&json) {
                Ok(state) => {
                    let progress = InstallationProgress {
                        tag: Some(state.tag.clone()),
                        started_at: Some(state.started_at.clone()),
                        stage: Some(state.stage),
                        stage_progress: Some(state.stage_progress),
                        overall_progress: Some(state.overall_progress),
                        current_item: state.current_item.clone(),
                        download_source_url: state.download_source_url.clone(),
                        download_active: state.download_active,
                        download_measurement_available: state.download_measurement_available,
                        download_speed: state.download_speed,
                        eta_seconds: state.eta_seconds,
                        total_size: state.total_size,
                        downloaded_bytes: Some(state.downloaded_bytes),
                        dependency_count: state.dependency_count,
                        completed_dependencies: Some(state.completed_dependencies),
                        completed_items: Some(state.completed_items.clone()),
                        error: state.error.clone(),
                        completed_at: state.completed_at.clone(),
                        success: state.success,
                        log_path: state.log_path.clone(),
                    };
                    *self.state.lock().unwrap() = Some(state);
                    Some(progress)
                }
                Err(e) => {
                    warn!("Failed to parse progress state: {}", e);
                    None
                }
            },
            Err(e) => {
                warn!("Failed to read progress state: {}", e);
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_package_weights() {
        assert_eq!(PackageWeights::get_weight("torch"), 15);
        assert_eq!(PackageWeights::get_weight("numpy"), 2);
        assert_eq!(PackageWeights::get_weight("unknown-pkg"), 1);

        let packages = vec![
            "torch".to_string(),
            "numpy".to_string(),
            "requests".to_string(),
        ];
        assert_eq!(PackageWeights::total_weight(&packages), 15 + 2 + 1);
    }

    #[test]
    fn test_progress_tracker_start() {
        let temp_dir = TempDir::new().unwrap();
        let mut tracker = InstallationProgressTracker::new(temp_dir.path().to_path_buf());

        tracker.start_installation("v1.0.0", Some(1000), Some(10), None);

        let state = tracker.get_current_state().unwrap();
        assert_eq!(state.tag, Some("v1.0.0".to_string()));
        assert_eq!(state.stage, Some(InstallationStage::Download));
        assert_eq!(state.overall_progress, Some(0.0));
    }

    #[test]
    fn test_progress_tracker_update_stage() {
        let temp_dir = TempDir::new().unwrap();
        let mut tracker = InstallationProgressTracker::new(temp_dir.path().to_path_buf());

        tracker.start_installation("v1.0.0", None, None, None);
        tracker.update_stage(InstallationStage::Extract, 50.0, Some("archive.zip"));

        let state = tracker.get_current_state().unwrap();
        assert_eq!(state.stage, Some(InstallationStage::Extract));
        assert_eq!(state.stage_progress, Some(50.0));
        assert_eq!(state.current_item, Some("archive.zip".to_string()));
    }

    #[test]
    fn test_progress_tracker_download_progress() {
        let temp_dir = TempDir::new().unwrap();
        let mut tracker = InstallationProgressTracker::new(temp_dir.path().to_path_buf());

        tracker.start_installation("v1.0.0", Some(1000), None, None);
        tracker.update_download_progress(500, Some(1000), Some(100.0));

        let state = tracker.get_current_state().unwrap();
        assert_eq!(state.downloaded_bytes, Some(500));
        assert_eq!(state.download_speed, Some(100.0));
        assert!(state.eta_seconds.is_some());
    }

    #[test]
    fn network_transfer_preserves_source_and_speed_without_advancing_stage() {
        let temp_dir = TempDir::new().unwrap();
        let mut tracker = InstallationProgressTracker::new(temp_dir.path().to_path_buf());
        tracker.start_installation("v2.14.0", None, None, None);
        tracker.update_stage(
            InstallationStage::Setup,
            0.0,
            Some("Resolving Torch packages"),
        );
        tracker.update_network_transfer(
            Some("https://download.pytorch.org/whl/cu134/torch-2.14.0.whl"),
            true,
            1024,
            Some(4096),
            Some(512.0),
            true,
        );

        let state = tracker.get_current_state().unwrap();
        assert_eq!(state.stage, Some(InstallationStage::Setup));
        assert_eq!(state.stage_progress, Some(0.0));
        assert!(state.download_active);
        assert_eq!(
            state.download_source_url.as_deref(),
            Some("https://download.pytorch.org/whl/cu134/torch-2.14.0.whl")
        );
        assert_eq!(state.downloaded_bytes, Some(1024));
        // pip names one file's size, which is not what the install downloads.
        assert_eq!(state.total_size, None);
        assert_eq!(state.download_speed, Some(512.0));
        assert_eq!(state.download_measurement_available, Some(true));
    }

    #[test]
    fn stage_change_clears_previous_network_source_and_speed() {
        let temp_dir = TempDir::new().unwrap();
        let mut tracker = InstallationProgressTracker::new(temp_dir.path().to_path_buf());
        tracker.start_installation("v2.14.0", None, None, None);
        tracker.update_network_transfer(
            Some("https://files.pythonhosted.org/packages/pkg-1.0.whl"),
            true,
            20,
            Some(40),
            Some(10.0),
            true,
        );
        tracker.update_stage(
            InstallationStage::Setup,
            0.0,
            Some("Checking installed Torch"),
        );

        let state = tracker.get_current_state().unwrap();
        assert_eq!(state.download_source_url, None);
        assert!(!state.download_active);
        assert_eq!(state.download_speed, None);
        assert_eq!(state.download_measurement_available, None);
    }

    #[test]
    fn completed_transfer_and_installation_clear_active_rate() {
        let temp_dir = TempDir::new().unwrap();
        let mut tracker = InstallationProgressTracker::new(temp_dir.path().to_path_buf());
        tracker.start_installation("v2.14.0", None, None, None);
        tracker.update_network_transfer(
            Some("https://files.pythonhosted.org/packages/pkg-1.0.whl"),
            true,
            20,
            Some(40),
            Some(10.0),
            true,
        );
        tracker.update_network_transfer(
            Some("https://files.pythonhosted.org/packages/pkg-1.0.whl"),
            false,
            40,
            Some(40),
            None,
            true,
        );
        let transfer = tracker.get_current_state().unwrap();
        assert!(!transfer.download_active);
        assert_eq!(transfer.download_speed, None);

        tracker.update_network_transfer(
            Some("https://files.pythonhosted.org/packages/pkg-1.0.whl"),
            true,
            20,
            Some(40),
            Some(10.0),
            true,
        );
        tracker.complete_installation(false);
        let terminal = tracker.get_current_state().unwrap();
        assert!(!terminal.download_active);
        assert_eq!(terminal.download_speed, None);
    }

    #[test]
    fn network_activity_measures_downloads_without_exposing_unapproved_sources() {
        let temp_dir = TempDir::new().unwrap();
        let mut tracker = InstallationProgressTracker::new(temp_dir.path().to_path_buf());
        tracker.start_installation("v2.14.0", None, None, None);
        tracker.update_network_transfer(None, true, 0, Some(40), None, true);
        tracker.update_network_transfer(None, true, 40, Some(40), None, true);

        let state = tracker.get_current_state().unwrap();
        assert_eq!(state.download_source_url, None);
        assert!(state
            .download_speed
            .is_some_and(|speed| speed.is_finite() && speed > 0.0));
    }

    #[test]
    fn test_progress_tracker_complete_package() {
        let temp_dir = TempDir::new().unwrap();
        let mut tracker = InstallationProgressTracker::new(temp_dir.path().to_path_buf());

        tracker.start_installation("v1.0.0", None, Some(3), None);
        tracker.set_dependency_weights(&["torch".to_string(), "numpy".to_string()]);

        tracker.update_stage(InstallationStage::Dependencies, 0.0, None);
        tracker.complete_package("torch");

        let state = tracker.get_current_state().unwrap();
        assert_eq!(state.completed_dependencies, Some(1));
        assert!(state.completed_items.as_ref().unwrap().len() == 1);
    }

    #[test]
    fn test_progress_tracker_persistence() {
        let temp_dir = TempDir::new().unwrap();

        // Create and save state
        {
            let mut tracker = InstallationProgressTracker::new(temp_dir.path().to_path_buf());
            tracker.start_installation("v1.0.0", Some(1000), Some(10), None);
        }

        // Load from disk
        {
            let mut tracker = InstallationProgressTracker::new(temp_dir.path().to_path_buf());
            let loaded = tracker.load_from_disk();
            assert!(loaded.is_some());
            assert_eq!(loaded.unwrap().tag, Some("v1.0.0".to_string()));
        }
    }

    fn read_state_file(dir: &Path) -> Option<serde_json::Value> {
        let bytes = std::fs::read(dir.join("installation-state.json")).ok()?;
        Some(serde_json::from_slice(&bytes).expect("the state file is whole JSON"))
    }

    #[tokio::test]
    async fn a_cleanup_report_sequence_leaves_the_newest_whole_state() {
        let temp_dir = TempDir::new().unwrap();
        let mut tracker = InstallationProgressTracker::new(temp_dir.path().to_path_buf());
        // The sequence a native cleanup report runs: three snapshots of
        // different lengths written back to back, the last one longest.
        for round in 0..50 {
            let tag = format!("b{round}+cuda-12");
            tracker.start_installation(&tag, None, None, None);
            tracker.update_stage(
                InstallationStage::Setup,
                100.0,
                Some("Installed output verified; staging cleanup pending: reason"),
            );
            tracker.complete_installation(true);
            let persisted = read_state_file(temp_dir.path()).unwrap();
            assert_eq!(persisted["tag"], tag);
            assert_eq!(persisted["success"], true);
            assert!(persisted["completedAt"].is_string());
        }
        let leftovers: Vec<_> = std::fs::read_dir(temp_dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn an_older_or_shorter_write_never_tears_a_newer_one() {
        let temp_dir = TempDir::new().unwrap();
        let path = temp_dir.path().join("installation-state.json");
        let order = PersistOrder::default();
        let (first, second, third) = (order.next(), order.next(), order.next());
        order
            .write(&path, r#"{"n": "a much longer older record"}"#, second)
            .unwrap();
        // A write overtaken by a newer generation does nothing.
        order.write(&path, r#"{"n": 1}"#, first).unwrap();
        assert_eq!(
            read_state_file(temp_dir.path()).unwrap()["n"],
            "a much longer older record"
        );
        // A shorter newer write replaces the file whole.
        order.write(&path, r#"{"n": 3}"#, third).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), r#"{"n": 3}"#);
    }

    #[test]
    fn trackers_sharing_a_cache_dir_never_tear_the_file() {
        let temp_dir = TempDir::new().unwrap();
        let writers: Vec<_> = (0..4)
            .map(|writer| {
                let dir = temp_dir.path().to_path_buf();
                std::thread::spawn(move || {
                    // One tracker per app, all of the same file.
                    let mut tracker = InstallationProgressTracker::new(dir);
                    for round in 0..100 {
                        let tag = format!("{}-{round}", "x".repeat(writer * 40));
                        tracker.start_installation(&tag, None, None, None);
                        tracker.complete_installation(true);
                    }
                })
            })
            .collect();
        for _ in 0..200 {
            read_state_file(temp_dir.path());
        }
        for writer in writers {
            writer.join().unwrap();
        }
        assert!(read_state_file(temp_dir.path()).is_some());
    }

    #[tokio::test]
    async fn abandoned_temporary_files_are_removed_at_startup() {
        let temp_dir = TempDir::new().unwrap();
        let name = |pid: u32, sequence: u32| {
            temp_dir
                .path()
                .join(format!(".installation-state.json.{pid}.{sequence}.tmp"))
        };
        // Old files are abandoned whoever wrote them, this process id
        // included, since ids are reused. A recent one may be in flight.
        let abandoned = name(4_000_000_000, 7);
        let abandoned_own_id = name(std::process::id(), 8);
        let in_flight = name(4_000_000_000, 9);
        let unrelated = temp_dir.path().join(".other.json.4000000000.7.tmp");
        for path in [&abandoned, &abandoned_own_id, &in_flight, &unrelated] {
            std::fs::write(path, "{").unwrap();
        }
        let old = SystemTime::now() - ABANDONED_TEMP_AGE - Duration::from_secs(1);
        for path in [&abandoned, &abandoned_own_id, &unrelated] {
            std::fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
        InstallationProgressTracker::new_with_stale_cleanup(temp_dir.path().to_path_buf()).await;
        assert!(!abandoned.exists());
        assert!(!abandoned_own_id.exists());
        assert!(in_flight.exists());
        assert!(unrelated.exists());
    }

    #[test]
    fn in_flight_transfer_updates_are_throttled_but_their_end_is_written() {
        let temp_dir = TempDir::new().unwrap();
        let mut tracker = InstallationProgressTracker::new(temp_dir.path().to_path_buf());
        tracker.start_installation("v1", None, None, None);
        tracker.update_stage(InstallationStage::Download, 0.0, None);
        tracker.update_download_progress(10, Some(1000), None);
        // As if the first write had just happened, however slow the runner.
        *tracker.last_transfer_persist.lock().unwrap() =
            Some(Instant::now() + TRANSFER_PERSIST_INTERVAL);
        tracker.update_download_progress(20, Some(1000), None);
        let saved = read_state_file(temp_dir.path()).unwrap();
        assert_eq!(saved["downloadedBytes"], 10);
        assert_eq!(
            tracker.get_current_state().unwrap().downloaded_bytes,
            Some(20)
        );

        tracker.update_download_progress(1000, Some(1000), None);
        let saved = read_state_file(temp_dir.path()).unwrap();
        assert_eq!(saved["downloadedBytes"], 1000);
        tracker.clear();
    }

    #[test]
    fn trackers_of_one_file_share_its_order() {
        let temp_dir = TempDir::new().unwrap();
        let mut first = InstallationProgressTracker::new(temp_dir.path().to_path_buf());
        let mut second = InstallationProgressTracker::new(temp_dir.path().to_path_buf());
        assert!(Arc::ptr_eq(&first.persistence, &second.persistence));
        first.start_installation("v1", None, None, None);
        let (path, json, stale) = first.snapshot_persist_payload().unwrap().unwrap();
        // Another app's tracker clears the shared file after that snapshot.
        second.start_installation("v2", None, None, None);
        second.clear();
        first.persistence.write(&path, &json, stale).unwrap();
        assert!(!path.exists());
        first.clear();
    }

    #[test]
    fn a_write_issued_before_a_clear_cannot_resurrect_the_file() {
        let temp_dir = TempDir::new().unwrap();
        let mut tracker = InstallationProgressTracker::new(temp_dir.path().to_path_buf());
        tracker.start_installation("v1", None, None, None);
        tracker.complete_installation(true);
        let (path, json, stale) = tracker.snapshot_persist_payload().unwrap().unwrap();
        tracker.clear();
        tracker.persistence.write(&path, &json, stale).unwrap();
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn an_unreadable_state_file_is_removed_at_startup() {
        let temp_dir = TempDir::new().unwrap();
        let path = temp_dir.path().join("installation-state.json");
        // Torn the way one was found on a user's machine: a whole record
        // followed by the tail of a longer one.
        std::fs::write(
            &path,
            "{\n  \"tag\": \"b12099+cuda-12\",\n  \"completedAt\": null\n}pletedWeight\": 0,\n  \"pid\": null\n}",
        )
        .unwrap();
        let tracker =
            InstallationProgressTracker::new_with_stale_cleanup(temp_dir.path().to_path_buf())
                .await;
        assert!(!path.exists());
        assert!(tracker.get_current_state().is_none());
    }

    #[tokio::test]
    async fn startup_removes_torn_bytes_and_completed_records_but_keeps_in_progress_ones() {
        // Records as an earlier session left them.
        let source = TempDir::new().unwrap();
        let mut writer = InstallationProgressTracker::new(source.path().to_path_buf());
        writer.start_installation("v1", None, None, None);
        let in_progress = std::fs::read(source.path().join("installation-state.json")).unwrap();
        writer.complete_installation(true);
        let completed = std::fs::read(source.path().join("installation-state.json")).unwrap();
        writer.clear();

        // A splice inside a multi-byte character is not even UTF-8.
        let torn = b"{\"tag\": \"b\xe2\x80".to_vec();
        for (bytes, kept) in [(torn, false), (in_progress, true), (completed, false)] {
            let temp_dir = TempDir::new().unwrap();
            let path = temp_dir.path().join("installation-state.json");
            std::fs::write(&path, &bytes).unwrap();
            InstallationProgressTracker::new_with_stale_cleanup(temp_dir.path().to_path_buf())
                .await;
            assert_eq!(path.exists(), kept);
        }
    }

    #[tokio::test]
    async fn a_later_startup_sweep_keeps_what_this_session_wrote() {
        let temp_dir = TempDir::new().unwrap();
        let path = temp_dir.path().join("installation-state.json");
        // The first manager's recovery publishes a completed report...
        let mut first =
            InstallationProgressTracker::new_with_stale_cleanup(temp_dir.path().to_path_buf())
                .await;
        first.start_installation("b1", None, None, None);
        first.complete_installation(true);
        // ...and the next manager's startup sweep must leave it in place.
        InstallationProgressTracker::new_with_stale_cleanup(temp_dir.path().to_path_buf()).await;
        assert!(path.exists());
        first.clear();
    }

    #[tokio::test]
    async fn a_first_sweep_after_this_process_wrote_keeps_the_file() {
        let temp_dir = TempDir::new().unwrap();
        let path = temp_dir.path().join("installation-state.json");
        // A tracker built without a sweep writes before any manager sweeps.
        let mut writer = InstallationProgressTracker::new(temp_dir.path().to_path_buf());
        writer.start_installation("b1", None, None, None);
        writer.complete_installation(true);
        InstallationProgressTracker::new_with_stale_cleanup(temp_dir.path().to_path_buf()).await;
        assert!(path.exists());
        writer.clear();
    }

    #[test]
    fn pips_bytes_add_up_even_when_the_end_of_a_file_goes_unseen() {
        let temp_dir = TempDir::new().unwrap();
        let mut tracker = InstallationProgressTracker::new(temp_dir.path().to_path_buf());
        tracker.start_installation("v2.15.0", None, None, None);
        tracker.start_step(PythonInstallStep::DownloadAndInstall, "Installing");
        let mut shown = Vec::new();
        for (file, active, bytes) in [
            ("a", true, 50),
            ("a", false, 100),
            ("b", true, 40),
            // The end of b and the start of c fell between two samples.
            ("c", true, 70),
            ("c", false, 80),
        ] {
            let source = format!("https://files.pythonhosted.org/{file}.whl");
            tracker.update_network_transfer(Some(&source), active, bytes, Some(100), None, true);
            shown.push(
                tracker
                    .get_current_state()
                    .unwrap()
                    .downloaded_bytes
                    .unwrap(),
            );
        }
        assert_eq!(shown, [50, 100, 140, 210, 220]);
    }

    #[test]
    fn what_pip_says_around_the_shared_download_leaves_its_bytes_alone() {
        let temp_dir = TempDir::new().unwrap();
        let mut tracker = InstallationProgressTracker::new(temp_dir.path().to_path_buf());
        tracker.start_installation("v2.15.0", None, None, None);
        let set = |bytes, total| WheelSetTransfer {
            set_bytes: bytes,
            share: 1.0,
            total_bytes: total,
            ..WheelSetTransfer::default()
        };
        let shown = |tracker: &InstallationProgressTracker| {
            let state = tracker.get_current_state().unwrap();
            (state.downloaded_bytes, state.total_size)
        };
        tracker.start_step(PythonInstallStep::LeadWheel, "Downloading Torch");
        tracker.settle_wheel_set(&set(400, None));
        // An older pip reads whole wheels to resolve.
        tracker.start_step(PythonInstallStep::Resolve, "Resolving");
        tracker.update_network_transfer(None, false, 0, None, None, true);
        let source = Some("https://files.pythonhosted.org/a.whl");
        tracker.update_network_transfer(source, true, 700, Some(900), None, true);
        assert!(tracker.get_current_state().unwrap().download_active);
        tracker.update_network_transfer(source, false, 900, Some(900), None, true);
        assert_eq!(shown(&tracker), (Some(400), None));
        tracker.start_step(PythonInstallStep::Wheels, "Downloading the rest");
        tracker.settle_wheel_set(&set(1_200, Some(1_200)));
        assert_eq!(shown(&tracker), (Some(1_600), Some(1_600)));
        // pip reports that it is ready before it installs the local wheels.
        tracker.start_step(PythonInstallStep::Install, "Installing");
        tracker.update_network_transfer(None, false, 0, None, None, true);
        assert_eq!(shown(&tracker), (Some(1_600), Some(1_600)));
        let state = tracker.get_current_state().unwrap();
        assert_eq!(state.overall_progress, Some(75.0));
        assert_eq!(state.download_measurement_available, Some(true));
    }

    #[test]
    fn overall_progress_never_goes_back_and_ends_only_with_the_install() {
        let temp_dir = TempDir::new().unwrap();
        let mut tracker = InstallationProgressTracker::new(temp_dir.path().to_path_buf());
        let overall = |tracker: &InstallationProgressTracker| {
            tracker.get_current_state().unwrap().overall_progress
        };
        tracker.start_installation("v2.15.0", None, None, None);
        let mut last = 0.0;
        for step in [
            PythonInstallStep::Environment,
            PythonInstallStep::SelectWheel,
            PythonInstallStep::LeadWheel,
            // The next build starts its steps again.
            PythonInstallStep::Environment,
            PythonInstallStep::SelectWheel,
            PythonInstallStep::LeadWheel,
            PythonInstallStep::Resolve,
            PythonInstallStep::Wheels,
            PythonInstallStep::Install,
            PythonInstallStep::Check,
        ] {
            tracker.start_step(step, "step");
            let percent = overall(&tracker).unwrap();
            assert!(percent >= last, "{step:?}: {percent} after {last}");
            last = percent;
        }
        assert_eq!(last, 95.0);
        // Publication reports its stage as complete before the install is.
        tracker.update_stage(InstallationStage::Setup, 0.0, Some("Finalizing"));
        assert_eq!(overall(&tracker), Some(95.0));
        tracker.update_stage(InstallationStage::Setup, 100.0, Some("Complete"));
        assert_eq!(overall(&tracker), Some(99.0));
        tracker.complete_installation(true);
        assert_eq!(overall(&tracker), Some(100.0));
        // The next install starts over.
        tracker.start_installation("v2.15.0", None, None, None);
        assert_eq!(overall(&tracker), Some(0.0));
    }

    #[test]
    fn test_overall_progress_calculation() {
        let temp_dir = TempDir::new().unwrap();
        let mut tracker = InstallationProgressTracker::new(temp_dir.path().to_path_buf());

        tracker.start_installation("v1.0.0", None, None, None);

        // Download complete (15% weight)
        tracker.update_stage(InstallationStage::Download, 100.0, None);
        let state = tracker.get_current_state().unwrap();
        assert!((state.overall_progress.unwrap() - 15.0).abs() < 0.1);

        // Extract complete (+5% = 20%)
        tracker.update_stage(InstallationStage::Extract, 100.0, None);
        let state = tracker.get_current_state().unwrap();
        assert!((state.overall_progress.unwrap() - 20.0).abs() < 0.1);

        // Dependencies at 50% (25% + 35% = 60%)
        tracker.update_stage(InstallationStage::Dependencies, 50.0, None);
        let state = tracker.get_current_state().unwrap();
        assert!((state.overall_progress.unwrap() - 60.0).abs() < 0.1);
    }
}
