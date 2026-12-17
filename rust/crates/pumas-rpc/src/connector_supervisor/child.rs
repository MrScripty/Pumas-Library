//! One connector process on a supervising thread of its own.
//!
//! The thread spawns the process (bound to it, so the kernel stops the
//! process if Pumas dies), reads its standard output as bounded lines and
//! hands them to the supervisor, then observes the exit and reaps the
//! process group. Standard output is never logged: one-shot results can
//! carry a secret. Standard error holds the connector's human lines and is
//! discarded.

use pumas_library::connectors::events::{read_bounded_line, BoundedLine, MAX_LINE_BYTES};
use pumas_library::connectors::process::{
    send_signal, spawn_with_secret_pipes, ConnectorSignal, SecretPipe,
};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

/// What the supervising thread reports.
#[derive(Debug)]
pub(crate) enum ChildMessage {
    Spawned {
        pid: u32,
    },
    Line(BoundedLine),
    /// A signal Pumas sent could not be delivered.
    SignalFailed {
        reason: String,
    },
    /// The process ended. `code` is its exit code, `None` when a signal
    /// ended it; `reason` is set when Pumas could not start or observe it.
    Exited {
        code: Option<i32>,
        reason: Option<String>,
    },
}

/// What a process to run is.
pub(crate) struct ChildSpec {
    pub(crate) program: PathBuf,
    pub(crate) args: Vec<String>,
    pub(crate) working_dir: PathBuf,
    pub(crate) secrets: Vec<SecretPipe>,
}

/// The supervisor's handle on one process.
pub(crate) struct ChildHandle {
    kill: Arc<AtomicBool>,
    signals: std::sync::mpsc::Sender<ConnectorSignal>,
}

impl ChildHandle {
    /// Send `signal` to the process. The supervising thread delivers it
    /// while it still holds the unreaped child (so the PID cannot have been
    /// reused); a signal sent before the process started is delivered once
    /// it has, and one sent after it ended is dropped.
    pub(crate) fn signal(&self, signal: ConnectorSignal) {
        let _ = self.signals.send(signal);
    }

    /// Stop the whole process group now (SIGTERM, then SIGKILL).
    pub(crate) fn kill(&self) {
        self.kill.store(true, Ordering::SeqCst);
    }
}

/// How long a killed group has to exit before SIGKILL, and how long an
/// exited leader's group has to drain before Pumas stops waiting.
const KILL_DEADLINE: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(25);

/// Start `spec` on a thread of its own. Messages arrive on the returned
/// receiver; `Exited` is always the last.
pub(crate) fn start(spec: ChildSpec) -> (ChildHandle, mpsc::UnboundedReceiver<ChildMessage>) {
    let (sender, receiver) = mpsc::unbounded_channel();
    let kill = Arc::new(AtomicBool::new(false));
    let thread_kill = kill.clone();
    let (signals, signal_receiver) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("connector-child".into())
        .spawn(move || supervise(spec, thread_kill, signal_receiver, sender.clone()));
    if let Err(error) = spawned {
        // The sender moved into the closure that never ran; report through
        // a fresh channel instead.
        let (sender, receiver) = mpsc::unbounded_channel();
        let _ = sender.send(ChildMessage::Exited {
            code: None,
            reason: Some(format!(
                "the connector's supervising thread could not start: {error}"
            )),
        });
        return (ChildHandle { kill, signals }, receiver);
    }
    (ChildHandle { kill, signals }, receiver)
}

fn supervise(
    spec: ChildSpec,
    kill: Arc<AtomicBool>,
    signals: std::sync::mpsc::Receiver<ConnectorSignal>,
    sender: mpsc::UnboundedSender<ChildMessage>,
) {
    let mut command = Command::new(&spec.program);
    pumas_library::platform::child_environment::apply_owned_child_environment(&mut command);
    command
        .args(&spec.args)
        .current_dir(&spec.working_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = match spawn_with_secret_pipes(&mut command, spec.secrets) {
        Ok(child) => child,
        Err(error) => {
            let _ = sender.send(ChildMessage::Exited {
                code: None,
                reason: Some(format!("the connector could not start: {error}")),
            });
            return;
        }
    };
    let _ = sender.send(ChildMessage::Spawned { pid: child.id() });
    if let Some(stdout) = child.take_stdout() {
        // Reading blocks this thread; a kill ends the process and with it
        // the pipe, which ends the read.
        let reader_kill = kill.clone();
        let reader_sender = sender.clone();
        let reader = std::thread::Builder::new()
            .name("connector-stdout".into())
            .spawn(move || {
                let mut stdout = std::io::BufReader::new(stdout);
                while let Ok(Some(line)) = read_bounded_line(&mut stdout, MAX_LINE_BYTES) {
                    if reader_sender.send(ChildMessage::Line(line)).is_err()
                        || reader_kill.load(Ordering::SeqCst)
                    {
                        break;
                    }
                }
            });
        let status = wait(&mut child, &kill, &signals, &sender);
        if let Ok(reader) = reader {
            let _ = reader.join();
        }
        let _ = sender.send(status);
    } else {
        let status = wait(&mut child, &kill, &signals, &sender);
        let _ = sender.send(status);
    }
}

fn wait(
    child: &mut pumas_library::platform::managed_child::ManagedChild,
    kill: &AtomicBool,
    signals: &std::sync::mpsc::Receiver<ConnectorSignal>,
    sender: &mpsc::UnboundedSender<ChildMessage>,
) -> ChildMessage {
    loop {
        // observe_exit leaves the child unreaped, so its PID is still ours.
        while let Ok(signal) = signals.try_recv() {
            if let Err(error) = send_signal(child.id(), signal) {
                let _ = sender.send(ChildMessage::SignalFailed {
                    reason: format!("{signal:?} could not be delivered: {error}"),
                });
            }
        }
        if kill.load(Ordering::SeqCst) {
            return finish(child, None, Some("stopped by Pumas".into()));
        }
        match child.observe_exit() {
            Ok(Some(status)) => return finish(child, Some(status), None),
            Ok(None) => std::thread::sleep(POLL),
            Err(error) => {
                return finish(
                    child,
                    None,
                    Some(format!("the connector could not be observed: {error}")),
                )
            }
        }
    }
}

fn finish(
    child: &mut pumas_library::platform::managed_child::ManagedChild,
    observed: Option<std::process::ExitStatus>,
    reason: Option<String>,
) -> ChildMessage {
    let status = match child.terminate_and_drain(KILL_DEADLINE) {
        Ok(status) => Some(status),
        Err(error) => {
            return ChildMessage::Exited {
                code: None,
                reason: Some(format!(
                    "the connector's process group did not drain: {error}"
                )),
            }
        }
    };
    let status = observed.or(status);
    ChildMessage::Exited {
        code: status.and_then(|status| status.code()),
        reason,
    }
}
