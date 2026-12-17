//! Starting a connector process with its secrets on pipes (ADR 0017
//! section 2).
//!
//! Each secret gets a pipe of its own. Its read end is placed at the
//! descriptor number the command line names (`--token-fd 3`) in that child
//! only: both ends are close-on-exec in Pumas, so no other child inherits
//! them, and the child's copy is made in the forked child just before exec.
//! Pumas writes one line to the write end and closes it, so the child reads
//! the secret and then end of file. Secrets never travel in the environment
//! or on standard input.

use crate::platform::managed_child::ManagedChild;
#[cfg(unix)]
use crate::platform::managed_child::ManagedChildCustodySlot;
use crate::secret_store::Secret;
use std::io;
use std::process::Command;

/// The first descriptor number handed to secrets; 0 to 2 are the standard
/// streams.
pub const FIRST_SECRET_FD: i32 = 3;

/// A secret and the descriptor number the child reads it from.
pub struct SecretPipe {
    pub fd: i32,
    pub value: Secret,
}

/// Descriptor numbers for `count` secrets, in order.
pub fn secret_fds(count: usize) -> Vec<i32> {
    (0..count)
        .map(|index| FIRST_SECRET_FD + i32::try_from(index).unwrap_or(i32::MAX - FIRST_SECRET_FD))
        .collect()
}

/// Spawn `command` under a managed child custody bound to the calling
/// thread (see [`ManagedChild::spawn_bound_to_thread`]), with each secret on
/// its own pipe at its descriptor.
#[cfg(unix)]
pub fn spawn_with_secret_pipes(
    command: &mut Command,
    secrets: Vec<SecretPipe>,
) -> io::Result<ManagedChild> {
    use std::io::Write;
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;

    let mut readers: Vec<(OwnedFd, i32)> = Vec::new();
    let mut writers: Vec<(std::io::PipeWriter, Secret)> = Vec::new();
    for pipe in secrets {
        if pipe.fd < FIRST_SECRET_FD {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a secret descriptor may not replace a standard stream",
            ));
        }
        // std's pipes are close-on-exec on both ends.
        let (read, write) = std::io::pipe()?;
        readers.push((OwnedFd::from(read), pipe.fd));
        writers.push((write, pipe.value));
    }
    let moves: Vec<(i32, i32)> = readers
        .iter()
        .map(|(read, target)| (read.as_raw_fd(), *target))
        .collect();
    let floor = moves.iter().map(|(_, target)| *target).max().unwrap_or(0) + 1;
    // Reserved before the fork so the child pushes without allocating.
    let mut lifted: Vec<i32> = Vec::with_capacity(moves.len());
    // SAFETY: the closure runs in the forked child before exec and calls
    // only fcntl and dup2, which are async-signal-safe. It allocates
    // nothing: `moves` was built and `lifted` reserved before the fork, and the copy of each read
    // end lands at or above `floor`, above every target, so placing one
    // secret never overwrites another's source.
    #[allow(unsafe_code)]
    unsafe {
        command.pre_exec(move || {
            lifted.clear();
            for (source, _) in &moves {
                let copy = libc::fcntl(*source, libc::F_DUPFD_CLOEXEC, floor);
                if copy < 0 {
                    return Err(io::Error::last_os_error());
                }
                lifted.push(copy);
            }
            for (index, (_, target)) in moves.iter().enumerate() {
                // dup2 clears close-on-exec on the target: only it survives.
                if libc::dup2(lifted[index], *target) < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    let child = ManagedChild::spawn_bound_to_thread(command, ManagedChildCustodySlot::new())?;
    drop(readers);
    for (mut writer, secret) in writers {
        // A line is far below a pipe's buffer, so this never blocks on a
        // child that has not read yet. A child that exited already gives
        // EPIPE, which its own exit reports better.
        let _ = writer
            .write_all(secret.expose().as_bytes())
            .and_then(|()| writer.write_all(b"\n"));
    }
    Ok(child)
}

/// Secret pipes need descriptor inheritance, which this platform's
/// connectors do not offer.
#[cfg(not(unix))]
pub fn spawn_with_secret_pipes(
    _command: &mut Command,
    _secrets: Vec<SecretPipe>,
) -> io::Result<ManagedChild> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "connectors receive secrets on inherited descriptors, which exist only on Linux and macOS",
    ))
}

/// A signal Pumas sends a connector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectorSignal {
    Term,
    Int,
    Hup,
    Quit,
}

impl From<crate::plugins::connector::Signal> for ConnectorSignal {
    fn from(signal: crate::plugins::connector::Signal) -> Self {
        use crate::plugins::connector::Signal;
        match signal {
            Signal::Term => Self::Term,
            Signal::Int => Self::Int,
            Signal::Hup => Self::Hup,
            Signal::Quit => Self::Quit,
        }
    }
}

/// Send `signal` to the connector process `pid` (its leader only). Call it
/// only while holding the unreaped child (or after verifying the process
/// identity), or the PID may have been reused.
#[cfg(unix)]
pub fn send_signal(pid: u32, signal: ConnectorSignal) -> io::Result<()> {
    use nix::sys::signal::Signal;
    let signal = match signal {
        ConnectorSignal::Term => Signal::SIGTERM,
        ConnectorSignal::Int => Signal::SIGINT,
        ConnectorSignal::Hup => Signal::SIGHUP,
        ConnectorSignal::Quit => Signal::SIGQUIT,
    };
    let pid = i32::try_from(pid).map_err(|_| io::Error::other("a PID out of range"))?;
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), signal)
        .map_err(|error| io::Error::from_raw_os_error(error as i32))
}

#[cfg(not(unix))]
pub fn send_signal(_pid: u32, _signal: ConnectorSignal) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "connector signals exist only on Linux and macOS",
    ))
}

/// Record a running connector's identity, for the stale-instance scan.
pub fn record_process(pid_file: &std::path::Path, pid: u32) -> io::Result<()> {
    use crate::platform::process_identity::{capture, write_record};
    write_record(pid_file, &capture(pid)?)
}

/// Forget a connector's identity record once it has exited.
pub fn forget_process(pid_file: &std::path::Path) {
    let _ = crate::platform::process_identity::remove_record(pid_file);
}

/// The stale-instance scan for one connector instance: a process a crashed
/// Pumas left running, proven by its identity record, is stopped (its drain
/// signal, then SIGKILL after `grace`). Returns what was found, for status.
#[cfg(unix)]
pub fn stop_stale(pid_file: &std::path::Path, grace: std::time::Duration) -> Option<String> {
    use crate::platform::process_identity::{read_record, verify, IdentityCheck, PidRecord};
    let record = match read_record(pid_file) {
        Ok(Some(record)) => record,
        Ok(None) => return None,
        Err(error) => {
            forget_process(pid_file);
            return Some(format!(
                "an unreadable connector PID record was removed: {error}"
            ));
        }
    };
    let found = match record {
        PidRecord::Verified(identity) => match verify(&identity) {
            IdentityCheck::Alive => {
                let pid = identity.pid;
                let _ = send_signal(pid, ConnectorSignal::Term);
                let until = std::time::Instant::now() + grace;
                while std::time::Instant::now() < until
                    && matches!(verify(&identity), IdentityCheck::Alive)
                {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                if matches!(verify(&identity), IdentityCheck::Alive) {
                    if let Ok(raw) = i32::try_from(pid) {
                        let _ = nix::sys::signal::kill(
                            nix::unistd::Pid::from_raw(raw),
                            nix::sys::signal::Signal::SIGKILL,
                        );
                    }
                }
                format!("stopped connector process {pid}, which an earlier Pumas left running")
            }
            IdentityCheck::Gone { reason } => {
                format!("the earlier connector process is gone: {reason}")
            }
            IdentityCheck::Unverifiable { reason } => {
                format!("the earlier connector process could not be verified and was left alone: {reason}")
            }
        },
        PidRecord::Unverified { reason, .. } => {
            format!("an unverifiable connector PID record was left alone: {reason}")
        }
    };
    forget_process(pid_file);
    Some(found)
}

#[cfg(not(unix))]
pub fn stop_stale(_pid_file: &std::path::Path, _grace: std::time::Duration) -> Option<String> {
    None
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::Read;
    use std::process::Stdio;

    #[test]
    fn each_secret_arrives_on_its_own_descriptor_and_then_end_of_file() {
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "cat <&3; echo ---; cat <&4; echo ---"])
            .stdout(Stdio::piped())
            .stdin(Stdio::null());
        let mut child = spawn_with_secret_pipes(
            &mut command,
            vec![
                SecretPipe {
                    fd: 3,
                    value: Secret::new("token-one"),
                },
                SecretPipe {
                    fd: 4,
                    value: Secret::new("key-two"),
                },
            ],
        )
        .unwrap();
        let mut output = String::new();
        child
            .take_stdout()
            .unwrap()
            .read_to_string(&mut output)
            .unwrap();
        child
            .terminate_and_drain(std::time::Duration::from_secs(5))
            .unwrap();
        assert_eq!(output, "token-one\n---\nkey-two\n---\n");
    }

    #[test]
    fn a_secret_may_not_replace_a_standard_stream() {
        let mut command = Command::new("/bin/true");
        let error = spawn_with_secret_pipes(
            &mut command,
            vec![SecretPipe {
                fd: 0,
                value: Secret::new("x"),
            }],
        )
        .err()
        .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }
}
