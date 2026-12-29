//! One connector process on a supervising thread of its own.
//!
//! The thread spawns the process (bound to it, so the kernel stops the
//! process if Pumas dies), reads its standard output as bounded lines and
//! hands them to the supervisor, then observes the exit and reaps the
//! process group. Standard output is never logged: one-shot results can
//! carry a secret. Standard error holds the connector's human lines: each
//! bounded line goes to Pumas's log for that connector with the launch's
//! secrets redacted, and the last one is reported when the process fails.

use pumas_library::connectors::events::{read_bounded_line, BoundedLine, MAX_LINE_BYTES};
use pumas_library::connectors::process::{
    send_signal, spawn_with_secret_pipes, ConnectorSignal, SecretPipes,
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
    /// The last line the process wrote on standard error, redacted; sent
    /// just before `Exited` when the process exited non-zero.
    StderrTail {
        line: String,
    },
    /// A signal Pumas sent could not be delivered.
    SignalFailed {
        reason: String,
    },
    /// The process, or one it started, did not end when Pumas ended it. Pumas
    /// tries again until it has; `Exited` follows then.
    NotEnded {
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
    /// The connector and command, for the log.
    pub(crate) label: String,
    /// Whether standard-error lines go to the log. Off for enrolment, whose
    /// output may carry the new box token Pumas cannot redact by value; its
    /// failure line is still reported, redacted.
    pub(crate) log_stderr: bool,
    pub(crate) program: PathBuf,
    pub(crate) args: Vec<String>,
    pub(crate) working_dir: PathBuf,
    pub(crate) secrets: SecretPipes,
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
/// How long to wait before a group that did not end is ended again.
const END_AGAIN: Duration = Duration::from_secs(1);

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
        .stderr(Stdio::piped());
    let redactions = spec.secrets.values();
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
    let stderr_tail = Arc::new(std::sync::Mutex::new(None::<String>));
    let stderr_reader = child.take_stderr().and_then(|stderr| {
        let tail = stderr_tail.clone();
        let label = spec.label.clone();
        let log_stderr = spec.log_stderr;
        std::thread::Builder::new()
            .name("connector-stderr".into())
            .spawn(move || {
                let mut stderr = std::io::BufReader::new(stderr);
                while let Ok(Some(line)) = read_bounded_line(&mut stderr, MAX_LINE_BYTES) {
                    let text = match line {
                        BoundedLine::Line(bytes) => {
                            redact_line(&String::from_utf8_lossy(&bytes), &redactions)
                        }
                        BoundedLine::TooLong { bytes } => {
                            format!("(a line of {bytes} bytes, longer than Pumas reads)")
                        }
                    };
                    if text.is_empty() {
                        continue;
                    }
                    if log_stderr {
                        tracing::info!(target: "pumas::connector", connector = %label, "{text}");
                    }
                    if let Ok(mut tail) = tail.lock() {
                        *tail = Some(text);
                    }
                }
            })
            .ok()
    });
    let report_tail = |status: &ChildMessage| {
        if let Some(reader) = stderr_reader {
            join_within(reader, KILL_DEADLINE);
        }
        let failed = matches!(status, ChildMessage::Exited { code, .. } if *code != Some(0));
        if failed {
            if let Some(line) = stderr_tail.lock().ok().and_then(|mut tail| tail.take()) {
                let _ = sender.send(ChildMessage::StderrTail { line });
            }
        }
    };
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
            join_within(reader, KILL_DEADLINE);
        }
        report_tail(&status);
        let _ = sender.send(status);
    } else {
        let status = wait(&mut child, &kill, &signals, &sender);
        report_tail(&status);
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
            return finish(child, sender, None, Some("stopped by Pumas".into()));
        }
        match child.observe_exit() {
            Ok(Some(status)) => return finish(child, sender, Some(status), None),
            Ok(None) => std::thread::sleep(POLL),
            Err(error) => {
                return finish(
                    child,
                    sender,
                    None,
                    Some(format!("the connector could not be observed: {error}")),
                )
            }
        }
    }
}

/// End what is left of the process's group. The exit is reported once nothing
/// is, or once nobody listens because Pumas quits.
fn finish(
    child: &mut pumas_library::platform::managed_child::ManagedChild,
    sender: &mpsc::UnboundedSender<ChildMessage>,
    observed: Option<std::process::ExitStatus>,
    reason: Option<String>,
) -> ChildMessage {
    loop {
        #[cfg(all(test, unix))]
        let ended = super::tests::end(child, KILL_DEADLINE);
        #[cfg(not(all(test, unix)))]
        let ended = child.terminate_and_drain(KILL_DEADLINE);
        let error = match ended {
            Ok(status) => {
                return ChildMessage::Exited {
                    code: observed.unwrap_or(status).code(),
                    reason,
                }
            }
            Err(error) => error,
        };
        let reason = format!(
            "the connector could not be ended yet ({error}); Pumas tries again until it has ended"
        );
        if sender
            .send(ChildMessage::NotEnded {
                reason: reason.clone(),
            })
            .is_err()
        {
            return ChildMessage::Exited {
                code: None,
                reason: Some(reason),
            };
        }
        std::thread::sleep(END_AGAIN);
    }
}

/// Join a pipe reader, but give up after `deadline`: a process that left
/// the group (or a group that did not drain) may hold the pipe open, and
/// the exit must still be reported. The reader then ends with the pipe.
fn join_within(reader: std::thread::JoinHandle<()>, deadline: Duration) {
    let until = std::time::Instant::now() + deadline;
    while !reader.is_finished() {
        if std::time::Instant::now() >= until {
            return;
        }
        std::thread::sleep(POLL);
    }
    let _ = reader.join();
}

/// One standard-error line as Pumas may log it: every secret of this launch
/// replaced, then trimmed to public text.
fn redact_line(line: &str, secrets: &[pumas_library::secret_store::Secret]) -> String {
    let mut text = line.trim_end().to_owned();
    for secret in secrets {
        let value = secret.expose().trim();
        if !value.is_empty() {
            text = text.replace(value, "[redacted]");
        }
    }
    crate::public_text::public_reason_within(&text, 512)
}

#[cfg(all(test, unix))]
mod signal_tests {
    use super::*;

    #[tokio::test]
    async fn a_signal_sent_before_the_process_starts_is_delivered() {
        let dir = std::env::temp_dir();
        let (handle, mut messages) = start(ChildSpec {
            label: "test".into(),
            log_stderr: true,
            program: "/bin/sleep".into(),
            args: vec!["30".into()],
            working_dir: dir,
            secrets: SecretPipes::new(Vec::new()).expect("no pipes to make"),
        });
        // Sent at once, before the supervising thread has spawned it: the
        // signal waits in the queue and reaches the process once it exists.
        handle.signal(ConnectorSignal::Term);
        let exited = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match messages.recv().await {
                    Some(ChildMessage::Exited { code, .. }) => return code,
                    Some(_) => continue,
                    None => panic!("no exit"),
                }
            }
        })
        .await
        .expect("the queued SIGTERM ended sleep");
        assert_eq!(exited, None, "ended by the signal");
    }
}

#[cfg(test)]
mod redact_tests {
    use super::redact_line;
    use pumas_library::secret_store::Secret;

    #[test]
    fn launch_secrets_never_reach_the_log() {
        let secrets = [Secret::new("ctt_box_token"), Secret::new("engine-key-123")];
        let line = redact_line("auth ctt_box_token with engine-key-123 failed\n", &secrets);
        assert!(
            !line.contains("ctt_box_token") && !line.contains("engine-key-123"),
            "{line}"
        );
        assert!(line.contains("[redacted]"), "{line}");
    }
}
