//! Time limits for the probes. A vendor's tool or driver that hangs must not
//! hang Pumas with it.

use std::io::Read;
use std::process::{Child, Command, Output, Stdio};
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};

/// How long one probe may take. Generous on purpose: `nvidia-smi` needs
/// several seconds on a server whose driver has to wake many cards first.
pub(crate) const PROBE_TIME_LIMIT: Duration = Duration::from_secs(15);

/// How long a probe that ran out of time is left alone. Without it each
/// reading of a hung driver would wait again and leave another stuck process.
pub(crate) const PAUSE_AFTER_TIMEOUT: Duration = Duration::from_secs(60);

/// Why a probe gave no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProbeFailure {
    /// The program is not installed.
    Missing,
    /// It gave no answer in time.
    TimedOut,
    /// It ran and failed, or could not be started.
    Failed(String),
}

impl ProbeFailure {
    /// The failure in words, for a probe called `name`.
    pub(crate) fn describe(&self, name: &str) -> String {
        match self {
            Self::Missing => format!("{name} is not installed"),
            Self::TimedOut => format!(
                "{name} gave no answer within {} seconds",
                PROBE_TIME_LIMIT.as_secs()
            ),
            Self::Failed(reason) => format!("{name}: {reason}"),
        }
    }
}

/// Lets one call of a probe run at a time, and none for a while after one ran
/// out of time.
pub(crate) struct ProbeGate {
    limit: Duration,
    pause: Duration,
    hung_at: Mutex<Option<Instant>>,
}

impl ProbeGate {
    pub(crate) const fn new(limit: Duration, pause: Duration) -> Self {
        Self {
            limit,
            pause,
            hung_at: Mutex::new(None),
        }
    }

    /// Run `probe` with the time limit, unless one just ran out of time.
    pub(crate) fn run<T>(
        &self,
        probe: impl FnOnce(Duration) -> Result<T, ProbeFailure>,
    ) -> Result<T, ProbeFailure> {
        // Held while the probe runs: callers that come meanwhile wait for
        // this one instead of each starting a process that hangs.
        let mut hung_at = self
            .hung_at
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if hung_at.is_some_and(|at| at.elapsed() < self.pause) {
            return Err(ProbeFailure::TimedOut);
        }
        let result = probe(self.limit);
        *hung_at = matches!(result, Err(ProbeFailure::TimedOut)).then(Instant::now);
        result
    }
}

/// Run a program to its end and take its output, or end it after `limit`.
pub(crate) fn output_within(
    command: &mut Command,
    limit: Duration,
) -> Result<Output, ProbeFailure> {
    let started = Instant::now();
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => ProbeFailure::Missing,
            _ => ProbeFailure::Failed(error.to_string()),
        })?;
    // The pipes are read while the program runs, so that it never waits for a
    // full one.
    let stdout = read_aside(child.stdout.take());
    let stderr = read_aside(child.stderr.take());
    let left = |started: Instant| limit.saturating_sub(started.elapsed());
    let (stdout, stderr) = match (
        stdout.recv_timeout(left(started)),
        stderr.recv_timeout(left(started)),
    ) {
        (Ok(stdout), Ok(stderr)) => (stdout, stderr),
        _ => {
            end_aside(child);
            return Err(ProbeFailure::TimedOut);
        }
    };
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return Ok(Output {
                    status,
                    stdout,
                    stderr,
                })
            }
            Ok(None) if started.elapsed() < limit => {
                std::thread::sleep(Duration::from_millis(2));
            }
            Ok(None) => {
                end_aside(child);
                return Err(ProbeFailure::TimedOut);
            }
            Err(error) => {
                end_aside(child);
                return Err(ProbeFailure::Failed(error.to_string()));
            }
        }
    }
}

fn read_aside(pipe: Option<impl Read + Send + 'static>) -> mpsc::Receiver<Vec<u8>> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            // What came before a failed read is still what the program said.
            let _ = pipe.read_to_end(&mut bytes);
        }
        let _ = sender.send(bytes);
    });
    receiver
}

/// Kill `child` and wait for its end on a thread of its own: a process stuck
/// in a driver call dies only when that call returns.
fn end_aside(mut child: Child) {
    let _ = child.kill();
    std::thread::spawn(move || {
        let _ = child.wait();
    });
}

/// Run `work` on a thread of its own and wait for it at most `limit`. A call
/// into a driver cannot be ended, so a thread that hangs stays behind.
pub(crate) fn call_within<T: Send + 'static>(
    limit: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ProbeFailure> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(work());
    });
    receiver.recv_timeout(limit).map_err(|error| match error {
        mpsc::RecvTimeoutError::Timeout => ProbeFailure::TimedOut,
        mpsc::RecvTimeoutError::Disconnected => {
            ProbeFailure::Failed("the probe ended without an answer".into())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn a_program_that_is_not_installed_is_missing() {
        let result = output_within(
            &mut Command::new("pumas-no-such-vendor-tool"),
            Duration::from_secs(5),
        );
        assert_eq!(result.unwrap_err(), ProbeFailure::Missing);
    }

    #[cfg(unix)]
    #[test]
    fn a_hung_program_is_ended_when_its_time_is_up() {
        let started = Instant::now();
        let result = output_within(Command::new("sleep").arg("600"), Duration::from_millis(200));
        assert_eq!(result.unwrap_err(), ProbeFailure::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(60));
    }

    #[cfg(unix)]
    #[test]
    fn a_program_writes_more_than_a_pipe_holds() {
        let output = output_within(
            Command::new("sh").args(["-c", "head -c 300000 /dev/zero; echo oops >&2; exit 3"]),
            Duration::from_secs(60),
        )
        .unwrap();
        assert_eq!(output.stdout.len(), 300_000);
        assert_eq!(output.stderr, b"oops\n");
        assert_eq!(output.status.code(), Some(3));
    }

    #[test]
    fn a_hung_driver_call_is_left_behind() {
        let (release, held) = mpsc::channel::<()>();
        let result = call_within(Duration::from_millis(50), move || {
            let _ = held.recv();
        });
        assert_eq!(result.unwrap_err(), ProbeFailure::TimedOut);
        drop(release);
        assert_eq!(call_within(Duration::from_secs(60), || 7), Ok(7));
    }

    #[test]
    fn a_probe_that_ran_out_of_time_rests_before_the_next_try() {
        let gate = ProbeGate::new(Duration::from_secs(1), Duration::from_secs(3600));
        let calls = Cell::new(0);
        let call = |result: Result<u8, ProbeFailure>| {
            gate.run(|_| {
                calls.set(calls.get() + 1);
                result
            })
        };
        assert_eq!(call(Ok(1)), Ok(1));
        // A plain failure may be over at the next reading.
        assert!(call(Err(ProbeFailure::Missing)).is_err());
        assert_eq!(
            call(Err(ProbeFailure::TimedOut)),
            Err(ProbeFailure::TimedOut)
        );
        assert_eq!(calls.get(), 3);
        assert_eq!(call(Ok(1)), Err(ProbeFailure::TimedOut));
        assert_eq!(calls.get(), 3, "the hung probe is not run again");

        let brief = ProbeGate::new(Duration::from_secs(1), Duration::ZERO);
        assert!(brief.run(|_| Err::<u8, _>(ProbeFailure::TimedOut)).is_err());
        assert_eq!(brief.run(|_| Ok(1)), Ok(1), "and is tried again later");
    }
}
