//! Reading an installed version's recipes without a model.
//!
//! `sd-server` answers its recipe catalog as soon as it listens, whether or
//! not it was given a model. So the recipes an installed version knows are
//! read from the version itself: started with an empty model folder, on the
//! CPU, behind a fresh key on a loopback port, and stopped once it answered.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::platform::managed_child::{ManagedChild, ManagedChildCustodySlot};
use crate::{PumasError, Result};

/// An `sd-server` without a model, running until it is dropped.
pub struct RecipeServer {
    endpoint: String,
    key: String,
    stop: Arc<AtomicBool>,
    /// Why the server ended before it was stopped.
    ended: Arc<Mutex<Option<String>>>,
}

impl Drop for RecipeServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl RecipeServer {
    /// Start the server of the version installed in `version_dir`. `hold` is
    /// kept until the process is gone, so the version cannot be removed
    /// under it.
    pub async fn start(version_dir: &Path, hold: impl Send + 'static) -> Result<Self> {
        let config = crate::process::BinaryLaunchConfig::sd_server("recipes", version_dir);
        let scratch = tempfile::Builder::new()
            .prefix("pumas-sd-recipes-")
            .tempdir()
            .map_err(|error| PumasError::Other(format!("no temporary folder: {error}")))?;
        let models = scratch.path().join("models");
        let failed = |path: &Path| {
            let path: PathBuf = path.to_path_buf();
            move |error| PumasError::io_with_path(error, &path)
        };
        std::fs::create_dir(&models).map_err(failed(&models))?;
        let key_file = scratch.path().join(super::API_KEY_FILE);
        let key = super::write_api_key(&key_file).map_err(failed(&key_file))?;
        let log_path = scratch.path().join("sd-server.log");
        let log = std::fs::File::create(&log_path).map_err(failed(&log_path))?;
        let log_copy = log.try_clone().map_err(failed(&log_path))?;
        // The server reports no port it chose itself, so it is given a free
        // one. Should another process take it first, that process does not
        // know the key's answer and this server ends with its own reason.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .map_err(|error| PumasError::Other(format!("no free loopback port: {error}")))?
            .port();
        let mut command = std::process::Command::new(&config.binary_path);
        crate::platform::child_environment::apply_owned_child_environment(&mut command);
        command
            .arg("--model-dir")
            .arg(&models)
            .args(["--listen-ip", "127.0.0.1", "--listen-port"])
            .arg(port.to_string())
            .arg("--api-key-file")
            .arg(&key_file)
            .args(super::cpu_only_args())
            .envs(&config.env_vars)
            // The CUDA build otherwise opens the GPU while it starts.
            .env("CUDA_VISIBLE_DEVICES", "")
            .current_dir(scratch.path())
            .stdin(std::process::Stdio::null())
            .stdout(log)
            .stderr(log_copy);
        let stop = Arc::new(AtomicBool::new(false));
        let ended = Arc::new(Mutex::new(None));
        let (stop_seen, end) = (stop.clone(), ended.clone());
        // The thread that starts the child supervises it to its end: the
        // child ends with this thread, and so with Pumas.
        tokio::task::spawn_blocking(move || {
            let _held_until_the_child_is_gone = (hold, scratch);
            let reason = supervise(&mut command, &stop_seen, &log_path);
            *end.lock().unwrap_or_else(PoisonError::into_inner) = Some(reason);
        });
        Ok(Self {
            endpoint: format!("http://127.0.0.1:{port}"),
            key,
            stop,
            ended,
        })
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    /// Why the server is no longer running, once it is not.
    pub fn ended(&self) -> Option<String> {
        self.ended
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// Run the child until it ends or `stop` is set; returns how it ended.
fn supervise(command: &mut std::process::Command, stop: &AtomicBool, log: &Path) -> String {
    const DRAIN: Duration = Duration::from_secs(10);
    let spawned = ManagedChild::spawn_bound_to_thread(command, ManagedChildCustodySlot::new());
    let mut child = match spawned {
        Ok(child) => child,
        Err(error) => return format!("it could not be started: {error}"),
    };
    let ended = loop {
        if stop.load(Ordering::SeqCst) {
            break "it was stopped".to_string();
        }
        match child.observe_exit() {
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Ok(Some(status)) => {
                let last = std::fs::read(log).ok().and_then(|log| {
                    String::from_utf8_lossy(&log)
                        .lines()
                        .rev()
                        .map(str::trim)
                        .find(|line| !line.is_empty())
                        .map(str::to_owned)
                });
                break match last {
                    Some(line) => format!("it stopped ({status}): {line}"),
                    None => format!("it stopped ({status})"),
                };
            }
            Err(error) => break format!("it could not be watched: {error}"),
        }
    };
    if let Err(error) = child.terminate_and_drain(DRAIN) {
        tracing::warn!(%error, "stable-diffusion.cpp's recipe server could not be stopped");
    }
    ended
}
