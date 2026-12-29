//! Starting a connector process with its secrets on pipes, and signalling
//! it (ADR 0017 section 2).
//!
//! Each secret gets a pipe of its own, and the child is told where to read it
//! (`--token-fd N`). Pumas writes one line to the write end and closes it, so
//! the child reads the secret and then end of file. Secrets never travel on
//! the command line, in the environment or on standard input.
//!
//! - **macOS and Linux.** `N` is a descriptor number from 3. Both ends are
//!   close-on-exec in Pumas, so no other child inherits them; the forked
//!   child copies each read end to its number just before exec.
//! - **Windows.** `N` is the value of the read end's handle, which the child
//!   inherits with the same value (Community Tokens ADR 0031). The read ends
//!   are inheritable only while this child is created (see
//!   [`ManagedChild::spawn_in_process_group_inheriting`]). The child starts in
//!   a console process group of its own, so a drain reaches it alone as
//!   `CTRL_BREAK_EVENT` ([`ConnectorSignal::CtrlBreak`]).

use crate::platform::managed_child::{ManagedChild, ManagedChildCustodySlot};
use crate::secret_store::Secret;
use std::io::{self, PipeReader, PipeWriter, Write};
use std::process::Command;

/// The first descriptor number handed to secrets on macOS and Linux; 0 to 2
/// are the standard streams.
#[cfg(unix)]
const FIRST_SECRET_FD: i32 = 3;

/// The pipes that carry one launch's secrets, made before the command line
/// so it can name where the child reads each one.
pub struct SecretPipes {
    pipes: Vec<SecretPipe>,
}

struct SecretPipe {
    read: PipeReader,
    write: PipeWriter,
    value: Secret,
    /// What the command line names: the descriptor number the child reads
    /// (macOS and Linux) or the read end's handle value (Windows).
    child_number: i32,
}

impl SecretPipes {
    /// One pipe per secret, in order.
    pub fn new(values: Vec<Secret>) -> io::Result<Self> {
        let mut pipes = Vec::with_capacity(values.len());
        for (index, value) in values.into_iter().enumerate() {
            // std's pipes are close-on-exec (Unix) and not inheritable
            // (Windows) on both ends.
            let (read, write) = std::io::pipe()?;
            let child_number = child_number(index, &read)?;
            pipes.push(SecretPipe {
                read,
                write,
                value,
                child_number,
            });
        }
        Ok(Self { pipes })
    }

    /// Where the child reads each secret, in order: what `{fd}` renders to.
    pub fn child_numbers(&self) -> Vec<i32> {
        self.pipes.iter().map(|pipe| pipe.child_number).collect()
    }

    /// The secrets, for redacting the child's output.
    pub fn values(&self) -> Vec<Secret> {
        self.pipes.iter().map(|pipe| pipe.value.clone()).collect()
    }

    /// Write each secret and close its pipe, once the child holds the read
    /// ends. A line is far below a pipe's buffer, so this never blocks on a
    /// child that has not read yet. A child that exited already gives a
    /// broken pipe, which its own exit reports better.
    fn deliver(self) {
        for pipe in self.pipes {
            drop(pipe.read);
            let mut writer = pipe.write;
            let _ = writer
                .write_all(pipe.value.expose().as_bytes())
                .and_then(|()| writer.write_all(b"\n"));
        }
    }
}

#[cfg(unix)]
fn child_number(index: usize, _read: &PipeReader) -> io::Result<i32> {
    i32::try_from(index)
        .ok()
        .and_then(|index| FIRST_SECRET_FD.checked_add(index))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "too many secrets"))
}

/// The read end's handle value, which an inheriting child sees unchanged.
/// Windows keeps handle values within 32 bits so 32- and 64-bit processes
/// can share them.
#[cfg(windows)]
fn child_number(_index: usize, read: &PipeReader) -> io::Result<i32> {
    use std::os::windows::io::AsRawHandle;
    i32::try_from(read.as_raw_handle() as usize).map_err(|_| {
        io::Error::other("a secret pipe's handle value is too large to pass on the command line")
    })
}

/// Spawn `command` under a managed child custody bound to the calling
/// thread (see [`ManagedChild::spawn_bound_to_thread`]), with each secret on
/// its own pipe, then write the secrets.
#[cfg(unix)]
pub fn spawn_with_secret_pipes(
    command: &mut Command,
    secrets: SecretPipes,
) -> io::Result<ManagedChild> {
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;

    let moves: Vec<(i32, i32)> = secrets
        .pipes
        .iter()
        .map(|pipe| (pipe.read.as_raw_fd(), pipe.child_number))
        .collect();
    let floor = moves.iter().map(|(_, target)| *target).max().unwrap_or(0) + 1;
    // Reserved before the fork so the child pushes without allocating.
    let mut lifted: Vec<i32> = Vec::with_capacity(moves.len());
    // SAFETY: the closure runs in the forked child before exec and calls
    // only fcntl and dup2, which are async-signal-safe. It allocates
    // nothing: `moves` was built and `lifted` reserved before the fork, and the copy of each read
    // end lands at or above `floor`, above every target, so placing one
    // secret never overwrites another's source. Every target is 3 or more
    // (`child_number`), so no standard stream is replaced.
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
    secrets.deliver();
    Ok(child)
}

/// Spawn `command` in a console process group of its own under a managed
/// child custody (a kill-on-close Job), with each secret's read end
/// inherited at the handle value the command line names, then write the
/// secrets.
#[cfg(windows)]
pub fn spawn_with_secret_pipes(
    command: &mut Command,
    secrets: SecretPipes,
) -> io::Result<ManagedChild> {
    use std::os::windows::io::AsHandle;
    let child = {
        let inherit: Vec<_> = secrets
            .pipes
            .iter()
            .map(|pipe| pipe.read.as_handle())
            .collect();
        ManagedChild::spawn_in_process_group_inheriting(
            command,
            ManagedChildCustodySlot::new(),
            &inherit,
        )?
    };
    secrets.deliver();
    Ok(child)
}

/// A signal or console event Pumas sends a connector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectorSignal {
    Term,
    Int,
    Hup,
    Quit,
    /// Windows: `CTRL_BREAK_EVENT` to the connector's console process group.
    CtrlBreak,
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

impl From<crate::plugins::connector::ConsoleEvent> for ConnectorSignal {
    fn from(event: crate::plugins::connector::ConsoleEvent) -> Self {
        match event {
            crate::plugins::connector::ConsoleEvent::CtrlBreak => Self::CtrlBreak,
        }
    }
}

/// Send `signal` to the connector process `pid` (its leader only). Call it
/// only while holding the unreaped child (or after verifying the process
/// identity), or the PID may have been reused. A console event is refused
/// here: it exists only on Windows.
#[cfg(unix)]
pub fn send_signal(pid: u32, signal: ConnectorSignal) -> io::Result<()> {
    use nix::sys::signal::Signal;
    let signal = match signal {
        ConnectorSignal::Term => Signal::SIGTERM,
        ConnectorSignal::Int => Signal::SIGINT,
        ConnectorSignal::Hup => Signal::SIGHUP,
        ConnectorSignal::Quit => Signal::SIGQUIT,
        ConnectorSignal::CtrlBreak => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "a console event exists only on Windows",
            ))
        }
    };
    let pid = i32::try_from(pid).map_err(|_| io::Error::other("a PID out of range"))?;
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), signal)
        .map_err(|error| io::Error::from_raw_os_error(error as i32))
}

/// Send `CTRL_BREAK_EVENT` to the console process group the connector `pid`
/// leads ([`spawn_with_secret_pipes`] starts it as a group of its own, whose
/// id is its PID). Windows has no signals, so any other is refused. The event
/// needs a console Pumas shares with the connector, which a child of Pumas's
/// backend inherits; without one it fails with the reason.
#[cfg(windows)]
#[allow(unsafe_code)]
pub fn send_signal(pid: u32, signal: ConnectorSignal) -> io::Result<()> {
    use windows_sys::Win32::System::Console::{GenerateConsoleCtrlEvent, CTRL_BREAK_EVENT};
    if signal != ConnectorSignal::CtrlBreak {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("{signal:?} is a signal, which Windows does not have"),
        ));
    }
    // SAFETY: GenerateConsoleCtrlEvent takes two integers and borrows no
    // memory; a group id that names no group of this console fails.
    if unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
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

/// On Windows a connector lives in a kill-on-close Job that ends with the
/// Pumas that started it, so no earlier connector can be left running.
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
        let pipes =
            SecretPipes::new(vec![Secret::new("token-one"), Secret::new("key-two")]).unwrap();
        assert_eq!(pipes.child_numbers(), [3, 4]);
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "cat <&3; echo ---; cat <&4; echo ---"])
            .stdout(Stdio::piped())
            .stdin(Stdio::null());
        let mut child = spawn_with_secret_pipes(&mut command, pipes).unwrap();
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
    fn a_console_event_is_refused_off_windows() {
        let error = send_signal(std::process::id(), ConnectorSignal::CtrlBreak).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    }
}

/// The Windows secret handles and Ctrl-Break drain, against a fixture child:
/// this test binary started again with `PUMAS_CONNECTOR_FIXTURE` set, which
/// runs only [`windows_tests::connector_fixture_entry`]. It reads its secrets
/// from the handle values after `--token-fd` and `--engine-key-fd`, as
/// ct-agent does, and drains on `CTRL_BREAK_EVENT` with its own console
/// control handler, as ct-agent does (Community Tokens ADR 0038).
#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::os::windows::io::{FromRawHandle, RawHandle};
    use std::process::Stdio;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    use windows_sys::core::BOOL;
    use windows_sys::Win32::System::Console::{
        AllocConsole, GetConsoleProcessList, SetConsoleCtrlHandler, CTRL_BREAK_EVENT,
    };

    const ENTRY: &str = "connectors::process::windows_tests::connector_fixture_entry";
    /// Marks the fixture's own lines among the test harness's output.
    const MARK: &str = "fixture:";
    static BREAK: AtomicBool = AtomicBool::new(false);

    extern "system" fn on_console_event(event: u32) -> BOOL {
        if event == CTRL_BREAK_EVENT {
            BREAK.store(true, Ordering::SeqCst);
            1
        } else {
            0
        }
    }

    /// The fixture child; a no-op unless started by a test below.
    #[test]
    #[allow(unsafe_code)]
    fn connector_fixture_entry() {
        if std::env::var_os("PUMAS_CONNECTOR_FIXTURE").is_none() {
            return;
        }
        let args: Vec<String> = std::env::args().collect();
        let mut out = std::io::stdout();
        for flag in ["--token-fd", "--engine-key-fd"] {
            let Some(at) = args.iter().position(|arg| arg == flag) else {
                continue;
            };
            let value: usize = args[at + 1].parse().unwrap();
            // SAFETY: the value names the inherited read end the parent
            // passed for this flag; nothing else in this process owns it.
            let file = unsafe { std::fs::File::from_raw_handle(value as RawHandle) };
            let mut line = String::new();
            BufReader::new(file).read_line(&mut line).unwrap();
            writeln!(out, "{MARK}{flag}={}", line.trim_end()).unwrap();
        }
        let handler: unsafe extern "system" fn(u32) -> BOOL = on_console_event;
        // SAFETY: the handler is a plain function that only stores to an
        // atomic, valid for the life of the process.
        assert_ne!(unsafe { SetConsoleCtrlHandler(Some(handler), 1) }, 0);
        writeln!(out, "{MARK}ready").unwrap();
        out.flush().unwrap();
        let until = Instant::now() + Duration::from_secs(30);
        while !BREAK.load(Ordering::SeqCst) {
            if Instant::now() > until {
                std::process::exit(3);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        writeln!(out, "{MARK}drained").unwrap();
        out.flush().unwrap();
        std::process::exit(0);
    }

    /// A console the fixture shares, as Pumas's backend has one its
    /// children inherit. Made once for the test process, since tests run in
    /// parallel and a process has at most one console.
    #[allow(unsafe_code)]
    fn ensure_console() {
        static CONSOLE: std::sync::Once = std::sync::Once::new();
        CONSOLE.call_once(|| {
            let mut ids = [0u32; 1];
            // SAFETY: the buffer and its length describe `ids`.
            if unsafe { GetConsoleProcessList(ids.as_mut_ptr(), 1) } == 0 {
                // SAFETY: takes no arguments.
                assert_ne!(unsafe { AllocConsole() }, 0, "no console for the test");
            }
        });
    }

    /// Start the fixture with two secrets and read its lines up to `ready`.
    fn start_fixture() -> (ManagedChild, std::sync::mpsc::Receiver<String>, Vec<String>) {
        ensure_console();
        let pipes =
            SecretPipes::new(vec![Secret::new("token-one"), Secret::new("key-two")]).unwrap();
        let numbers = pipes.child_numbers();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([ENTRY, "--exact", "--nocapture", "--test-threads=1", "--"])
            .args(["--token-fd", &numbers[0].to_string()])
            .args(["--engine-key-fd", &numbers[1].to_string()])
            .env("PUMAS_CONNECTOR_FIXTURE", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = spawn_with_secret_pipes(&mut command, pipes).unwrap();
        let stdout = child.take_stdout().unwrap();
        let (lines, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let Some((_, own)) = line.split_once(MARK) else {
                    continue;
                };
                if lines.send(own.to_string()).is_err() {
                    break;
                }
            }
        });
        let mut seen = Vec::new();
        loop {
            let line = received
                .recv_timeout(Duration::from_secs(30))
                .unwrap_or_else(|_| panic!("the fixture never got ready; it wrote {seen:?}"));
            if line == "ready" {
                return (child, received, seen);
            }
            seen.push(line);
        }
    }

    #[test]
    fn secrets_arrive_on_the_inherited_handle_values_the_command_line_names() {
        let (mut child, _lines, seen) = start_fixture();
        assert!(
            seen.contains(&"--token-fd=token-one".to_string()),
            "{seen:?}"
        );
        assert!(
            seen.contains(&"--engine-key-fd=key-two".to_string()),
            "{seen:?}"
        );
        child.terminate_and_drain(Duration::from_secs(10)).unwrap();
    }

    #[test]
    fn ctrl_break_reaches_the_connectors_own_group_and_it_drains_to_exit_0() {
        let (mut child, lines, _) = start_fixture();
        send_signal(child.id(), ConnectorSignal::CtrlBreak).unwrap();
        let drained = lines.recv_timeout(Duration::from_secs(30)).unwrap();
        assert_eq!(drained, "drained");
        // It exits on its own with 0; a Job termination would give 1.
        let until = Instant::now() + Duration::from_secs(30);
        let status = loop {
            if let Some(status) = child.observe_exit().unwrap() {
                break status;
            }
            assert!(Instant::now() < until, "the drained fixture did not exit");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(status.code(), Some(0));
        child.terminate_and_drain(Duration::from_secs(10)).unwrap();
        // This process was not in the fixture's group: still here.
    }

    const PUMAS_ENTRY: &str = "connectors::process::windows_tests::pumas_fixture_entry";

    /// A Pumas that shares through the fixture connector until it is ended;
    /// a no-op unless started by the test below.
    #[test]
    fn pumas_fixture_entry() {
        if std::env::var_os("PUMAS_FIXTURE").is_none() {
            return;
        }
        let (child, _lines, _) = start_fixture();
        println!("connector-pid={}", child.id());
        std::thread::sleep(Duration::from_secs(60));
    }

    /// Issue #504: Pumas is ended while it shares, so nothing in it can clean
    /// up, and the connector ends with it.
    #[test]
    fn a_running_connector_ends_with_a_pumas_that_is_killed() {
        use crate::platform::managed_child::windows_watch::{ended_within, open, reported_pid};
        let mut pumas = Command::new(std::env::current_exe().unwrap())
            .args([
                PUMAS_ENTRY,
                "--exact",
                "--nocapture",
                "--test-threads=1",
                "--",
            ])
            .env("PUMAS_FIXTURE", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = reported_pid(pumas.stdout.take().unwrap(), "connector-pid=");
        let connector = open(pid);
        assert!(!ended_within(&connector, Duration::from_millis(200)));
        pumas.kill().unwrap();
        pumas.wait().unwrap();
        // The fixture would stay for 30 seconds by itself.
        assert!(ended_within(&connector, Duration::from_secs(10)));
    }

    #[test]
    fn a_unix_signal_is_refused_on_windows() {
        let error = send_signal(std::process::id(), ConnectorSignal::Term).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    }
}
