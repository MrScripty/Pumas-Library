//! Generation-owned child supervision for managed Torch operations.
//!
//! Unix children lead a private process group. Windows children are admitted
//! suspended to a retained kill-on-close Job before their first instruction,
//! and are created in a Job that ends with Pumas, so that one that has not
//! been admitted yet ends too.

use crate::models::RuntimeEndpointUrl;
use std::io;
use std::process::{Child, Command, ExitStatus};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const POLL_INTERVAL: Duration = Duration::from_millis(20);

// Field order releases the newly attached guard before earlier prerequisites.
// In runtime sessions the audio guard observes child drain before the retained
// physical-store lifetime can close its final native lock descriptor.
struct CompositeCleanupLease {
    _current: Arc<dyn Send + Sync>,
    _previous: Arc<dyn Send + Sync>,
}

pub struct ManagedChild {
    child: Option<Child>,
    drained: bool,
    cleanup_lease: Option<Arc<dyn Send + Sync>>,
    custody: Option<Arc<ManagedChildCustodySlot>>,
    #[cfg(test)]
    force_observation_failure: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(all(test, target_os = "linux"))]
    incomplete_group_observations: Arc<std::sync::atomic::AtomicUsize>,
    #[cfg(all(test, target_os = "macos"))]
    force_group_signal_permission_denied: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(windows)]
    job: std::sync::Arc<std::os::windows::io::OwnedHandle>,
    /// A member of the child's process group that ends the group when Pumas's
    /// end of its stdin pipe closes (see [`Self::spawn_bound_to_thread`]).
    #[cfg(target_os = "macos")]
    parent_watch: Option<Child>,
}

#[derive(Debug, Default)]
pub struct ManagedChildCustodySlot {
    parked: Mutex<Option<ManagedChild>>,
    active: std::sync::atomic::AtomicBool,
    cleanup_pending: std::sync::atomic::AtomicBool,
    admission_complete: std::sync::atomic::AtomicBool,
    changed: tokio::sync::Notify,
}

impl ManagedChildCustodySlot {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn has_parked_child(&self) -> bool {
        self.parked
            .lock()
            .expect("Child custody poisoned")
            .is_some()
    }

    pub fn is_active(&self) -> bool {
        self.active.load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn is_cleanup_pending(&self) -> bool {
        self.cleanup_pending
            .load(std::sync::atomic::Ordering::Acquire)
    }

    pub async fn wait_for_park_or_completion(&self) -> bool {
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.has_parked_child() {
                return true;
            }
            if self
                .admission_complete
                .load(std::sync::atomic::Ordering::Acquire)
                && !self.is_active()
            {
                return false;
            }
            notified.await;
        }
    }

    /// Retry a bounded process-tree drain. Failure leaves custody in this slot.
    pub fn drain(&self, deadline: Duration) -> io::Result<bool> {
        let Some(mut child) = self
            .parked
            .lock()
            .map_err(|_| io::Error::other("Child custody poisoned"))?
            .take()
        else {
            return if self.is_active() {
                Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "Owned child has not returned custody",
                ))
            } else {
                Ok(false)
            };
        };
        match child.terminate_and_drain(deadline) {
            Ok(_) => Ok(true),
            Err(error) => {
                *self
                    .parked
                    .lock()
                    .map_err(|_| io::Error::other("Child custody poisoned"))? = Some(child);
                Err(error)
            }
        }
    }
}

impl std::fmt::Debug for ManagedChild {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ManagedChild")
            .field("pid", &self.id())
            .field("drained", &self.drained)
            .finish()
    }
}

#[derive(Debug, Clone)]
pub struct ManagedListenerCustody {
    #[cfg(unix)]
    pid: u32,
    #[cfg(windows)]
    job: std::sync::Arc<std::os::windows::io::OwnedHandle>,
}

impl ManagedListenerCustody {
    pub fn owns_listener(&self, endpoint: &RuntimeEndpointUrl) -> io::Result<bool> {
        #[cfg(target_os = "linux")]
        {
            super::runtime_listener::owns_listener(self.pid, endpoint)
        }
        #[cfg(target_os = "macos")]
        {
            macos_owns_listener(self.pid, endpoint)
        }
        #[cfg(windows)]
        {
            windows::job_owns_listener(&self.job, endpoint)
        }
    }
}

impl ManagedChild {
    /// Spawn like [`Self::spawn`], and on Linux also ask the kernel to SIGKILL
    /// the child's leader when the spawning thread exits
    /// (`PR_SET_PDEATHSIG`), so a crashed Pumas does not leave it running.
    ///
    /// Linux delivers the signal when the *thread* that forked exits, not the
    /// whole process. Use this only when the calling thread supervises the
    /// child for its entire life (for example the runtime-profile worker
    /// thread). Only the leader receives the signal; descendants that survive
    /// it are not covered. Windows children already die with their
    /// kill-on-close Job.
    ///
    /// macOS has no parent-death signal. There a watcher joins the child's
    /// process group: a `/bin/sh` that reads its stdin, a pipe whose only
    /// writer is this process, and kills its own group when the read ends.
    /// The pipe ends when this process exits or is killed, so a crashed Pumas
    /// ends the whole group, descendants included. Should a child spawned
    /// concurrently inherit the pipe and outlive Pumas, the watcher still
    /// ends the group within seconds of being reparented to launchd. The watcher is a member of
    /// the group, so the group ID cannot be reused before it acts. A stop
    /// ends the watcher with the group. If the watcher cannot be started, the
    /// child is stopped and the spawn fails.
    pub fn spawn_bound_to_thread(
        command: &mut Command,
        custody: Arc<ManagedChildCustodySlot>,
    ) -> io::Result<Self> {
        #[cfg(target_os = "linux")]
        set_parent_death_signal(command);
        #[cfg(target_os = "macos")]
        {
            let mut child = Self::spawn(command, custody)?;
            match spawn_parent_watch(child.id()) {
                Ok(watch) => child.parent_watch = Some(watch),
                Err(error) => {
                    // A failed drain parks the child in its custody slot.
                    let _ = child.terminate_and_drain(Duration::from_secs(5));
                    return Err(io::Error::new(
                        error.kind(),
                        format!("could not start the parent-exit watcher: {error}"),
                    ));
                }
            }
            Ok(child)
        }
        #[cfg(not(target_os = "macos"))]
        Self::spawn(command, custody)
    }

    /// Windows: spawn like [`Self::spawn`], in a console process group of
    /// its own (`CREATE_NEW_PROCESS_GROUP`), with `inherit` the handles the
    /// child inherits beyond its standard streams.
    ///
    /// The group lets Pumas send the child `CTRL_BREAK_EVENT` alone; Pumas's
    /// own console events do not reach it, and Ctrl-C is off in it. Each
    /// handle in `inherit` is made inheritable only while the child is
    /// created, under the lock every managed child's creation takes, so no
    /// other managed child inherits it; it is not inheritable again before
    /// this returns. A process started outside managed-child custody in that
    /// window could still inherit it: Windows offers no stable Rust way to
    /// name a child's exact handle list.
    #[cfg(windows)]
    pub fn spawn_in_process_group_inheriting(
        command: &mut Command,
        custody: Arc<ManagedChildCustodySlot>,
        inherit: &[std::os::windows::io::BorrowedHandle<'_>],
    ) -> io::Result<Self> {
        use windows_sys::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP;
        Self::spawn_windows(command, custody, CREATE_NEW_PROCESS_GROUP, inherit)
    }

    pub fn spawn(command: &mut Command, custody: Arc<ManagedChildCustodySlot>) -> io::Result<Self> {
        #[cfg(windows)]
        {
            Self::spawn_windows(command, custody, 0, &[])
        }
        #[cfg(not(windows))]
        {
            Self::spawn_owned(command, custody)
        }
    }

    #[cfg(windows)]
    fn spawn_windows(
        command: &mut Command,
        custody: Arc<ManagedChildCustodySlot>,
        creation_flags: u32,
        inherit: &[std::os::windows::io::BorrowedHandle<'_>],
    ) -> io::Result<Self> {
        if custody
            .active
            .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "Custody slot already active",
            ));
        }
        let result = windows::spawn(command, custody.clone(), creation_flags, inherit);
        custody
            .admission_complete
            .store(true, std::sync::atomic::Ordering::Release);
        if result.is_err() && !custody.is_cleanup_pending() {
            custody
                .active
                .store(false, std::sync::atomic::Ordering::Release);
        }
        custody.changed.notify_waiters();
        result
    }

    #[cfg(not(windows))]
    fn spawn_owned(
        command: &mut Command,
        custody: Arc<ManagedChildCustodySlot>,
    ) -> io::Result<Self> {
        if custody
            .active
            .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "Custody slot already active",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
            let child = match command.spawn() {
                Ok(child) => child,
                Err(error) => {
                    custody
                        .active
                        .store(false, std::sync::atomic::Ordering::Release);
                    custody
                        .admission_complete
                        .store(true, std::sync::atomic::Ordering::Release);
                    custody.changed.notify_waiters();
                    return Err(error);
                }
            };
            custody
                .admission_complete
                .store(true, std::sync::atomic::Ordering::Release);
            custody.changed.notify_waiters();
            Ok(Self {
                child: Some(child),
                drained: false,
                cleanup_lease: None,
                custody: Some(custody),
                #[cfg(test)]
                force_observation_failure: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                #[cfg(all(test, target_os = "linux"))]
                incomplete_group_observations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                #[cfg(all(test, target_os = "macos"))]
                force_group_signal_permission_denied: Arc::new(std::sync::atomic::AtomicBool::new(
                    false,
                )),
                #[cfg(target_os = "macos")]
                parent_watch: None,
            })
        }
    }

    pub fn id(&self) -> u32 {
        self.child.as_ref().expect("managed child retained").id()
    }

    /// Take the child's piped standard output, once. `None` when it was not
    /// piped or was already taken.
    pub fn take_stdout(&mut self) -> Option<std::process::ChildStdout> {
        self.child.as_mut().and_then(|child| child.stdout.take())
    }

    pub fn take_stderr(&mut self) -> Option<std::process::ChildStderr> {
        self.child.as_mut().and_then(|child| child.stderr.take())
    }

    /// Retain every attached lease with this exact child until confirmed drain.
    /// Later guards drop before previously attached prerequisites.
    pub fn attach_cleanup_lease<T: Send + Sync + 'static>(&mut self, lease: Arc<T>) {
        let current: Arc<dyn Send + Sync> = lease;
        self.cleanup_lease = Some(match self.cleanup_lease.take() {
            Some(previous) => Arc::new(CompositeCleanupLease {
                _current: current,
                _previous: previous,
            }),
            None => current,
        });
    }

    /// Share the existing deterministic failure controller with lifecycle tests.
    /// This accessor is absent from shipping and test-support builds.
    #[cfg(all(test, target_os = "linux", not(target_env = "uclibc")))]
    pub(crate) fn test_observation_failure_control(&self) -> Arc<std::sync::atomic::AtomicBool> {
        self.force_observation_failure.clone()
    }

    pub fn listener_custody(&self) -> ManagedListenerCustody {
        ManagedListenerCustody {
            #[cfg(unix)]
            pid: self.id(),
            #[cfg(windows)]
            job: self.job.clone(),
        }
    }

    /// Observe the leader without releasing its Unix PID/PGID pin.
    pub fn observe_exit(&mut self) -> io::Result<Option<ExitStatus>> {
        #[cfg(target_os = "linux")]
        {
            super::linux_group::observe_exit(self.id())
        }
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::process::ExitStatusExt;
            // SAFETY: siginfo_t is a plain C struct; all-zero bytes are a
            // valid value, and waitid overwrites it before it is read.
            #[allow(unsafe_code)]
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            // SAFETY: `info` is a valid output buffer; WNOWAIT retains the
            // direct child's PID until all members have drained.
            #[allow(unsafe_code)]
            let result = unsafe {
                libc::waitid(
                    libc::P_PID,
                    self.id(),
                    &mut info,
                    libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
                )
            };
            if result != 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: waitid initialized siginfo_t on success.
            #[allow(unsafe_code)]
            if unsafe { info.si_pid() } == 0 {
                return Ok(None);
            }
            #[allow(unsafe_code)]
            let status = unsafe { info.si_status() };
            Ok(Some(ExitStatus::from_raw(
                if info.si_code == libc::CLD_EXITED {
                    status << 8
                } else {
                    status
                },
            )))
        }
        #[cfg(windows)]
        {
            self.child
                .as_mut()
                .expect("managed child retained")
                .try_wait()
        }
    }

    #[cfg(target_os = "linux")]
    fn observe_linux_group(&self) -> io::Result<bool> {
        #[cfg(test)]
        if self
            .incomplete_group_observations
            .try_update(
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
                |remaining| remaining.checked_sub(1),
            )
            .is_ok()
        {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Injected incomplete task observation",
            ));
        }
        super::linux_group::group_has_live_members(
            i32::try_from(self.id()).map_err(|_| io::Error::other("Invalid group ID"))?,
        )
    }

    /// Stop the owned generation, prove descendant drain, then reap its leader.
    /// On Unix the group first receives SIGTERM and has up to half of
    /// `deadline` to exit; SIGKILL follows on every later pass. Windows Jobs
    /// have no graceful signal and are terminated directly.
    /// An error retains custody so callers can retry rather than publishing or
    /// deleting a still-owned staging directory.
    pub fn terminate_and_drain(&mut self, deadline: Duration) -> io::Result<ExitStatus> {
        #[cfg(test)]
        if self
            .force_observation_failure
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return Err(io::Error::other("Injected process observation failure"));
        }
        let started = Instant::now();
        let until = started + deadline;
        // Graceful phase: one SIGTERM, then up to half of the caller's
        // deadline for the group to exit before SIGKILL on every pass.
        #[cfg(unix)]
        let grace_until = started + deadline / 2;
        #[cfg(unix)]
        let mut terminated = false;
        loop {
            #[cfg(unix)]
            let signal = if Instant::now() >= grace_until {
                Some(libc::SIGKILL)
            } else if !terminated {
                terminated = true;
                Some(libc::SIGTERM)
            } else {
                None
            };
            #[cfg(target_os = "linux")]
            let incomplete_observation = {
                if let Some(signal) = signal {
                    let signal = nix::sys::signal::Signal::try_from(signal)
                        .map_err(|error| io::Error::other(error.to_string()))?;
                    super::linux_group::signal_group_with(self.id(), signal)?;
                }
                match self.observe_linux_group() {
                    Ok(false) => break,
                    Ok(true) => None,
                    // A procfs disappearance race is uncertainty, not an empty
                    // group. Keep the unreaped leader, custody and caller budget.
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => Some(error),
                    Err(error) => return Err(error),
                }
            };
            #[cfg(target_os = "macos")]
            {
                let pid =
                    i32::try_from(self.id()).map_err(|_| io::Error::other("Invalid group ID"))?;
                let live = match signal {
                    Some(signal) => {
                        macos_drain_group_once(pid, macos_group_has_live_members, |group| {
                            #[cfg(test)]
                            if self
                                .force_group_signal_permission_denied
                                .load(std::sync::atomic::Ordering::Acquire)
                            {
                                return Err(io::Error::from_raw_os_error(libc::EPERM));
                            }
                            // SAFETY: the unreaped direct child pins its group
                            // ID; the group was created by this owner at spawn.
                            #[allow(unsafe_code)]
                            if unsafe { libc::killpg(group, signal) } != 0 {
                                return Err(io::Error::last_os_error());
                            }
                            Ok(())
                        })?
                    }
                    None => macos_group_has_live_members(pid)?,
                };
                if !live {
                    break;
                }
            }
            #[cfg(windows)]
            {
                if !windows::terminate_and_has_members(&self.job)? {
                    break;
                }
            }
            if Instant::now() >= until {
                #[cfg(target_os = "linux")]
                if let Some(error) = incomplete_observation {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!("Owned process-tree drain timed out with incomplete observation: {error}"),
                    ));
                }
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Owned process-tree drain timed out",
                ));
            }
            std::thread::sleep(POLL_INTERVAL);
        }
        // The watcher was a member of the drained group: reap it.
        #[cfg(target_os = "macos")]
        if let Some(mut watch) = self.parent_watch.take() {
            watch.wait()?;
        }
        let status = self
            .child
            .as_mut()
            .expect("managed child retained")
            .wait()?;
        self.drained = true;
        if let Some(custody) = &self.custody {
            custody
                .active
                .store(false, std::sync::atomic::Ordering::Release);
            custody
                .cleanup_pending
                .store(false, std::sync::atomic::Ordering::Release);
            custody.changed.notify_waiters();
        }
        Ok(status)
    }
}

impl Drop for ManagedChild {
    fn drop(&mut self) {
        if !self.drained {
            let Some(child) = self.child.take() else {
                return;
            };
            let lease = self.cleanup_lease.take();
            let custody = self
                .custody
                .take()
                .expect("Admitted child custody registered");
            #[cfg(windows)]
            let job = self.job.clone();
            #[cfg(test)]
            let force_observation_failure = self.force_observation_failure.clone();
            #[cfg(all(test, target_os = "linux"))]
            let incomplete_group_observations = self.incomplete_group_observations.clone();
            #[cfg(all(test, target_os = "macos"))]
            let force_group_signal_permission_denied =
                self.force_group_signal_permission_denied.clone();
            let parked = ManagedChild {
                child: Some(child),
                drained: false,
                cleanup_lease: lease,
                custody: Some(custody.clone()),
                #[cfg(windows)]
                job,
                #[cfg(test)]
                force_observation_failure,
                #[cfg(all(test, target_os = "linux"))]
                incomplete_group_observations,
                #[cfg(all(test, target_os = "macos"))]
                force_group_signal_permission_denied,
                // The parked child keeps the watcher and its pipe.
                #[cfg(target_os = "macos")]
                parent_watch: self.parent_watch.take(),
            };
            let mut slot = custody
                .parked
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert!(slot.is_none(), "Child custody slot already occupied");
            custody
                .cleanup_pending
                .store(true, std::sync::atomic::Ordering::Release);
            *slot = Some(parked);
            custody.changed.notify_waiters();
        }
    }
}

/// Make the kernel SIGKILL the child when the forking thread exits.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn set_parent_death_signal(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    let parent = libc::pid_t::try_from(std::process::id()).unwrap_or(0);
    // SAFETY: pre_exec runs in the forked child before exec. The closure only
    // calls the async-signal-safe prctl(2) and getppid(2) syscalls and builds
    // io::Error from a raw errno, which does not allocate, so it touches no
    // state shared with other threads of the forked parent.
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(
                libc::PR_SET_PDEATHSIG,
                libc::SIGKILL as libc::c_ulong,
                0 as libc::c_ulong,
                0 as libc::c_ulong,
                0 as libc::c_ulong,
            ) != 0
            {
                return Err(io::Error::last_os_error());
            }
            // The parent may have died before prctl took effect; then no
            // signal will ever arrive, so refuse to start orphaned.
            if libc::getppid() != parent {
                return Err(io::Error::from_raw_os_error(libc::ESRCH));
            }
            Ok(())
        });
    }
}

/// The parent-exit watcher's script. At end of its stdin it kills its own
/// process group (`kill` to process 0), itself included. A background loop
/// does the same once the watcher's parent is launchd (PID 1), where the
/// watcher goes when Pumas exits, in case Pumas's end of the pipe outlives
/// Pumas (see [`spawn_parent_watch`]); it checks every 5 seconds.
#[cfg(target_os = "macos")]
const PARENT_WATCH_SCRIPT: &str = "(while p=$(/bin/ps -o ppid= -p $$); [ \"${p##* }\" != 1 ]; \
     do /bin/sleep 5; done; kill -KILL 0) & read -r _; kill -KILL 0";

/// Start the parent-exit watcher in process group `group` (see
/// [`ManagedChild::spawn_bound_to_thread`]). Its stdin is a pipe whose write
/// end this process holds. macOS has no `pipe2`, so std creates the pipe and
/// only then marks it close-on-exec: a child that another thread of this
/// process spawns in between inherits the write end, and the watcher then
/// reads end of input only once that child has exited too. If that child
/// outlives Pumas, the watcher's reparenting check still ends the group.
#[cfg(target_os = "macos")]
fn spawn_parent_watch(group: u32) -> io::Result<Child> {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    let group = i32::try_from(group).map_err(|_| io::Error::other("Invalid group ID"))?;
    Command::new("/bin/sh")
        .args(["-c", PARENT_WATCH_SCRIPT])
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(group)
        .spawn()
}

#[cfg(target_os = "macos")]
fn macos_drain_group_once<O, S>(group: i32, mut observe: O, mut signal: S) -> io::Result<bool>
where
    O: FnMut(i32) -> io::Result<bool>,
    S: FnMut(i32) -> io::Result<()>,
{
    if !observe(group)? {
        return Ok(false);
    }
    match signal(group) {
        Ok(()) => {}
        Err(error) if error.raw_os_error() == Some(libc::ESRCH) => {}
        Err(error) if error.raw_os_error() == Some(libc::EPERM) => {
            if !observe(group)? {
                return Ok(false);
            }
            return Err(error);
        }
        Err(error) => return Err(error),
    }
    observe(group)
}

#[cfg(target_os = "macos")]
fn macos_group_has_live_members(group: i32) -> io::Result<bool> {
    let output = Command::new("/bin/ps")
        .args(["-A", "-o", "pgid=,stat="])
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other("Could not observe managed process group"));
    }
    let text = String::from_utf8(output.stdout)
        .map_err(|_| io::Error::other("Invalid process-group observation"))?;
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let Some(pgid) = fields.next() else { continue };
        if pgid.parse::<i32>().ok() == Some(group) {
            let state = fields
                .next()
                .ok_or_else(|| io::Error::other("Incomplete process state"))?;
            if !state.starts_with('Z') {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[cfg(target_os = "macos")]
fn macos_owns_listener(pid: u32, endpoint: &RuntimeEndpointUrl) -> io::Result<bool> {
    let url = url::Url::parse(endpoint.as_str()).map_err(io::Error::other)?;
    let host = url
        .host_str()
        .ok_or_else(|| io::Error::other("Listener host absent"))?;
    if !host
        .parse::<std::net::IpAddr>()
        .map_err(io::Error::other)?
        .is_loopback()
    {
        return Err(io::Error::other("Managed listener must be loopback"));
    }
    let port = url
        .port_or_known_default()
        .ok_or_else(|| io::Error::other("Listener port absent"))?;
    let output = Command::new("/usr/sbin/lsof")
        .args([
            "-nP",
            "-a",
            "-p",
            &pid.to_string(),
            "-iTCP",
            "-sTCP:LISTEN",
            "-FfnT",
        ])
        .output()?;
    if !output.status.success() {
        return Ok(false);
    }
    let text = String::from_utf8(output.stdout)
        .map_err(|_| io::Error::other("Invalid listener observation"))?;
    Ok(macos_lsof_has_listener(&text, host, port))
}

#[cfg(target_os = "macos")]
fn macos_lsof_has_listener(output: &str, host: &str, port: u16) -> bool {
    let mut name_matches = false;
    let mut listening = false;
    for line in output.lines().chain(std::iter::once("f")) {
        if line.starts_with('f') {
            if name_matches && listening {
                return true;
            }
            name_matches = false;
            listening = false;
        } else if let Some(name) = line.strip_prefix('n') {
            name_matches = name == format!("{host}:{port}") || name == format!("[{host}]:{port}");
        } else if line == "TST=LISTEN" {
            listening = true;
        }
    }
    false
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn macos_listener_attribution_requires_structured_listen_state() {
    let observation =
        "p42\nf1\nn127.0.0.1:8080\nTST=LISTEN\nf2\nn127.0.0.1:8081\nTST=ESTABLISHED\n";
    assert!(macos_lsof_has_listener(observation, "127.0.0.1", 8080));
    assert!(!macos_lsof_has_listener(observation, "127.0.0.1", 8081));
    assert!(!macos_lsof_has_listener(observation, "127.0.0.2", 8080));
}

// Each function below that crosses the Win32 FFI boundary carries its own
// `#[allow(unsafe_code)]`, and every unsafe block states why it is sound.
#[cfg(windows)]
mod windows {
    use super::*;
    use std::mem::{size_of, zeroed};
    use std::os::windows::io::{AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::{
        SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicAccountingInformation,
        JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
        TerminateJobObject, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenThread, ResumeThread, CREATE_SUSPENDED, THREAD_SUSPEND_RESUME,
    };

    fn checked_tcp_row_count(
        buffer_size: usize,
        reported_size: usize,
        count: usize,
        row_size: usize,
    ) -> io::Result<usize> {
        if reported_size < size_of::<u32>()
            || reported_size > buffer_size
            || row_size == 0
            || count > (reported_size - size_of::<u32>()) / row_size
        {
            return Err(io::Error::other("Invalid TCP owner table"));
        }
        Ok(count)
    }

    /// Held while a managed child is created, so a handle another managed
    /// child's creation marks inheritable reaches only that child.
    static CREATION: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Handles marked inheritable for one child's creation; dropping it
    /// clears the mark again.
    struct InheritedForCreation<'a>(&'a [BorrowedHandle<'a>]);

    impl<'a> InheritedForCreation<'a> {
        #[allow(unsafe_code)]
        fn mark(handles: &'a [BorrowedHandle<'a>]) -> io::Result<Self> {
            for (marked, handle) in handles.iter().enumerate() {
                // SAFETY: the BorrowedHandle keeps the handle open for the
                // call; SetHandleInformation changes only its inherit flag.
                if unsafe {
                    SetHandleInformation(
                        handle.as_raw_handle(),
                        HANDLE_FLAG_INHERIT,
                        HANDLE_FLAG_INHERIT,
                    )
                } == 0
                {
                    let error = io::Error::last_os_error();
                    drop(Self(&handles[..marked]));
                    return Err(error);
                }
            }
            Ok(Self(handles))
        }
    }

    impl Drop for InheritedForCreation<'_> {
        #[allow(unsafe_code)]
        fn drop(&mut self) {
            for handle in self.0 {
                // SAFETY: as in `mark`; clearing the flag cannot fail on a
                // live handle, and a failure leaves only that handle
                // inheritable until its owner closes it.
                unsafe { SetHandleInformation(handle.as_raw_handle(), HANDLE_FLAG_INHERIT, 0) };
            }
        }
    }

    /// A new Job with `limits`, whose handle no child inherits.
    #[allow(unsafe_code)]
    fn new_job(limits: JOB_OBJECT_LIMIT) -> io::Result<OwnedHandle> {
        // SAFETY: null security attributes and a null name are documented
        // valid arguments; the call borrows no Rust memory.
        let raw_job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if raw_job.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw_job` is a fresh, non-null Job handle that nothing else
        // owns; OwnedHandle closes it exactly once.
        let job = unsafe { OwnedHandle::from_raw_handle(raw_job) };
        limit_job(&job, limits)?;
        Ok(job)
    }

    #[allow(unsafe_code)]
    fn limit_job(job: &OwnedHandle, flags: JOB_OBJECT_LIMIT) -> io::Result<()> {
        // SAFETY: JOBOBJECT_EXTENDED_LIMIT_INFORMATION is a plain C struct of
        // integers for which all-zero bytes are a valid value.
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
        limits.BasicLimitInformation.LimitFlags = flags;
        // SAFETY: `job` borrows a live Job handle; the pointer and size
        // describe `limits`, which outlives the call and is only read.
        if unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// The Job this process is in itself, so that Windows creates managed
    /// children in it. This process holds its only handle, never closes it
    /// and passes it to nobody: Windows closes it when this process ends, in
    /// whatever way, and then ends what is still in the Job. Each managed
    /// child's own Job is nested in it.
    ///
    /// Without it, a Pumas that ends between creating a child and admitting
    /// it to its own Job would leave that child suspended for good. Naming
    /// the child's own Job at its creation (`PROC_THREAD_ATTRIBUTE_JOB_LIST`)
    /// would do the same, but std offers no stable way to pass it.
    ///
    /// Other children of this process, such as a browser opened for the user,
    /// stay out of it (`SILENT_BREAKAWAY`) except while a managed child is
    /// being created ([`BornInOwnJob`]).
    fn own_job() -> Option<&'static OwnedHandle> {
        static OWN_JOB: std::sync::OnceLock<Option<OwnedHandle>> = std::sync::OnceLock::new();
        OWN_JOB
            .get_or_init(|| match enter_own_job() {
                Ok(job) => Some(job),
                Err(error) => {
                    tracing::warn!(
                        %error,
                        "Pumas could not enter a Job of its own; a runtime or connector would be left suspended if Pumas ended at the moment it starts one"
                    );
                    None
                }
            })
            .as_ref()
    }

    /// A child that asks to leave the Job (`CREATE_BREAKAWAY_FROM_JOB`) still
    /// may, as before Pumas was in one.
    const CHILDREN_JOIN: JOB_OBJECT_LIMIT =
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
    const OTHERS_STAY_OUT: JOB_OBJECT_LIMIT = CHILDREN_JOIN | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;

    #[allow(unsafe_code)]
    fn enter_own_job() -> io::Result<OwnedHandle> {
        let job = new_job(OTHERS_STAY_OUT)?;
        // SAFETY: `job` owns a live Job handle, and GetCurrentProcess returns
        // a pseudo handle that is always valid and needs no closing.
        if unsafe { AssignProcessToJobObject(job.as_raw_handle(), GetCurrentProcess()) } == 0 {
            // Closing the Job ends nothing: this process is not in it.
            return Err(io::Error::last_os_error());
        }
        Ok(job)
    }

    /// While it lives, children of this process are created in its own Job.
    /// Hold it under [`CREATION`] and for the creation only: a child that is
    /// not managed and starts meanwhile would end with Pumas as well.
    struct BornInOwnJob(&'static OwnedHandle);

    impl BornInOwnJob {
        fn begin() -> Option<Self> {
            let job = own_job()?;
            match limit_job(job, CHILDREN_JOIN) {
                Ok(()) => Some(Self(job)),
                Err(error) => {
                    tracing::warn!(%error, "a child is not created in Pumas's own Job");
                    None
                }
            }
        }
    }

    impl Drop for BornInOwnJob {
        fn drop(&mut self) {
            if let Err(error) = limit_job(self.0, OTHERS_STAY_OUT) {
                tracing::warn!(%error, "every child of Pumas now ends with Pumas");
            }
        }
    }

    #[cfg(test)]
    #[allow(unsafe_code)]
    pub(super) fn in_own_job(process: &impl AsRawHandle) -> bool {
        use windows_sys::Win32::System::JobObjects::IsProcessInJob;
        let job = own_job().expect("this process has a Job of its own");
        let mut member = 0;
        // SAFETY: both handles are live for the call and `member` is a
        // writable BOOL.
        let asked =
            unsafe { IsProcessInJob(process.as_raw_handle(), job.as_raw_handle(), &mut member) };
        assert_ne!(asked, 0, "{}", io::Error::last_os_error());
        member != 0
    }

    #[allow(unsafe_code)]
    pub(super) fn spawn(
        command: &mut Command,
        custody: Arc<ManagedChildCustodySlot>,
        creation_flags: u32,
        inherit: &[BorrowedHandle<'_>],
    ) -> io::Result<ManagedChild> {
        use std::os::windows::process::CommandExt;
        // The child cannot execute or create descendants before Job admission.
        command.creation_flags(CREATE_SUSPENDED | creation_flags);
        let job = std::sync::Arc::new(new_job(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)?);
        let mut child = {
            let _creating = CREATION
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let marked = InheritedForCreation::mark(inherit)?;
            let born = BornInOwnJob::begin();
            let spawned = command.spawn();
            drop(born);
            drop(marked);
            spawned?
        };
        #[cfg(test)]
        if command
            .get_envs()
            .any(|(key, _)| key == "PUMAS_TEST_HOLD_BEFORE_ADMISSION")
        {
            println!("suspended-pid={}", child.id());
            loop {
                std::thread::park();
            }
        }
        // SAFETY: both handles are live: `job` owns the Job and `child` owns
        // the suspended process handle for the duration of the call.
        if unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) } == 0 {
            let error = io::Error::last_os_error();
            // Still suspended: no child code or descendant could have run.
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        #[cfg(test)]
        let forced_resume_failure = command.get_envs().any(|(key, value)| {
            key == "PUMAS_TEST_FORCE_RESUME_FAILURE" && value == Some(std::ffi::OsStr::new("1"))
        });
        let resumed = {
            #[cfg(test)]
            if forced_resume_failure {
                Err(io::Error::other("Injected resume failure"))
            } else {
                resume_initial_thread(child.id())
            }
            #[cfg(not(test))]
            {
                resume_initial_thread(child.id())
            }
        };
        if let Err(error) = resumed {
            // Still suspended and Job-owned. Park it for the registered
            // supervisor; caller failure never closes the Job prematurely.
            drop(ManagedChild {
                child: Some(child),
                job,
                drained: false,
                cleanup_lease: None,
                custody: Some(custody),
                #[cfg(test)]
                force_observation_failure: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            });
            return Err(error);
        }
        Ok(ManagedChild {
            child: Some(child),
            job,
            drained: false,
            cleanup_lease: None,
            custody: Some(custody),
            #[cfg(test)]
            force_observation_failure: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        })
    }

    #[allow(unsafe_code)]
    fn resume_initial_thread(pid: u32) -> io::Result<()> {
        // SAFETY: a thread snapshot takes no pointers; the result is checked
        // against INVALID_HANDLE_VALUE before use.
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `snapshot` is a fresh valid handle owned by nothing else;
        // OwnedHandle closes it exactly once.
        let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
        // SAFETY: THREADENTRY32 is a plain C struct of integers; all-zero is
        // a valid value, and dwSize is set before the first call.
        let mut entry: THREADENTRY32 = unsafe { zeroed() };
        entry.dwSize = size_of::<THREADENTRY32>() as u32;
        let mut found = Vec::new();
        // SAFETY: the snapshot handle is live and `entry` is a writable
        // THREADENTRY32 with dwSize set, as Thread32First requires.
        let mut has_entry = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) } != 0;
        while has_entry {
            if entry.th32OwnerProcessID == pid {
                found.push(entry.th32ThreadID);
            }
            // SAFETY: same live snapshot and writable entry as above.
            has_entry = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) } != 0;
        }
        if found.len() != 1 {
            return Err(io::Error::other(
                "Suspended child did not have one initial thread",
            ));
        }
        // SAFETY: OpenThread takes only integer arguments; a null result is
        // checked before use.
        let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, found[0]) };
        if thread.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `thread` is a fresh non-null handle owned by nothing else;
        // OwnedHandle closes it exactly once.
        let thread = unsafe { OwnedHandle::from_raw_handle(thread) };
        // SAFETY: the thread handle is live and was opened with
        // THREAD_SUSPEND_RESUME access.
        if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    #[allow(unsafe_code)]
    pub(super) fn terminate_and_has_members(job: &OwnedHandle) -> io::Result<bool> {
        let raw = job.as_raw_handle() as HANDLE;
        // SAFETY: `job` borrows a live Job handle for the whole call.
        if unsafe { TerminateJobObject(raw, 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the accounting struct is plain integers; all-zero is valid.
        let mut accounting: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { zeroed() };
        // SAFETY: the Job handle is live; the pointer and size describe the
        // writable `accounting` buffer, and the optional length is null.
        if unsafe {
            QueryInformationJobObject(
                raw,
                JobObjectBasicAccountingInformation,
                (&raw mut accounting).cast(),
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                std::ptr::null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(accounting.ActiveProcesses != 0)
    }

    #[allow(unsafe_code)]
    pub(super) fn job_owns_listener(
        job: &OwnedHandle,
        endpoint: &RuntimeEndpointUrl,
    ) -> io::Result<bool> {
        use std::net::{IpAddr, Ipv4Addr};
        use windows_sys::Win32::NetworkManagement::IpHelper::{
            GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, MIB_TCP_STATE_LISTEN,
            TCP_TABLE_OWNER_PID_LISTENER,
        };
        use windows_sys::Win32::Networking::WinSock::AF_INET;
        use windows_sys::Win32::System::JobObjects::IsProcessInJob;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        let url = url::Url::parse(endpoint.as_str()).map_err(io::Error::other)?;
        let address: IpAddr = url
            .host_str()
            .ok_or_else(|| io::Error::other("Listener host absent"))?
            .parse()
            .map_err(io::Error::other)?;
        if !address.is_loopback() {
            return Err(io::Error::other("Managed listener must be loopback"));
        }
        let port = url
            .port_or_known_default()
            .ok_or_else(|| io::Error::other("Listener port absent"))?;
        if !address.is_ipv4() {
            return Err(io::Error::other("IPv6 listener attribution unavailable"));
        }
        let mut size = 0;
        // SAFETY: a null table with a writable size asks only for the
        // required buffer size; nothing else is written.
        unsafe {
            GetExtendedTcpTable(
                std::ptr::null_mut(),
                &mut size,
                0,
                u32::from(AF_INET),
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        if size < size_of::<u32>() as u32 {
            return Err(io::Error::other("Invalid TCP owner table size"));
        }
        let mut table = vec![0u64; (size as usize).div_ceil(8)];
        // SAFETY: `table` is a writable, 8-byte-aligned buffer of at least
        // `size` bytes, and `size` is a writable in/out length.
        let code = unsafe {
            GetExtendedTcpTable(
                table.as_mut_ptr().cast(),
                &mut size,
                0,
                u32::from(AF_INET),
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        let reported_size = size as usize;
        if reported_size < size_of::<u32>() || reported_size > table.len() * size_of::<u64>() {
            return Err(io::Error::other("Invalid TCP owner table"));
        }
        // SAFETY: `reported_size` was checked to cover at least the leading
        // u32 row count inside `table`; read_unaligned needs no alignment.
        let count = unsafe { table.as_ptr().cast::<u32>().read_unaligned() } as usize;
        let row_size = size_of::<MIB_TCPROW_OWNER_PID>();
        for index in 0..checked_tcp_row_count(
            table.len() * size_of::<u64>(),
            reported_size,
            count,
            row_size,
        )? {
            let offset = size_of::<u32>() + index * row_size;
            // SAFETY: checked_tcp_row_count bounds every row inside the
            // reported table, so `offset..offset + row_size` is within
            // `table`; the row is a plain C struct read without alignment.
            let row = unsafe {
                table
                    .as_ptr()
                    .cast::<u8>()
                    .add(offset)
                    .cast::<MIB_TCPROW_OWNER_PID>()
                    .read_unaligned()
            };
            if row.dwState != MIB_TCP_STATE_LISTEN as u32
                || Ipv4Addr::from(row.dwLocalAddr.to_ne_bytes()) != address
                || u16::from_be(row.dwLocalPort as u16) != port
            {
                continue;
            }
            // SAFETY: OpenProcess takes only integer arguments; a null result
            // is checked before use.
            let process =
                unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, row.dwOwningPid) };
            if process.is_null() {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: `process` is a fresh non-null handle owned by nothing
            // else; OwnedHandle closes it exactly once.
            let process = unsafe { OwnedHandle::from_raw_handle(process) };
            let mut member = 0;
            // SAFETY: both handles are live for the call and `member` is a
            // writable BOOL.
            if unsafe { IsProcessInJob(process.as_raw_handle(), job.as_raw_handle(), &mut member) }
                == 0
            {
                return Err(io::Error::last_os_error());
            }
            if member != 0 {
                return Ok(true);
            }
        }
        Ok(false)
    }

    #[cfg(test)]
    #[test]
    fn tcp_table_bounds_reject_empty_and_truncated_rows() {
        assert!(checked_tcp_row_count(0, 0, 0, 24).is_err());
        assert_eq!(checked_tcp_row_count(4, 4, 0, 24).unwrap(), 0);
        assert!(checked_tcp_row_count(4, 4, 1, 24).is_err());
        assert!(checked_tcp_row_count(8, 12, 0, 24).is_err());
        assert_eq!(checked_tcp_row_count(28, 28, 1, 24).unwrap(), 1);
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod unix_tests {
    use super::*;

    fn wait_for(path: &std::path::Path) -> u32 {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(contents) = std::fs::read_to_string(path) {
                if let Ok(pid) = contents.trim().parse() {
                    return pid;
                }
            }
            assert!(
                Instant::now() < deadline,
                "fixture descendant did not start"
            );
            std::thread::sleep(POLL_INTERVAL);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn observed_exited_child_drains_without_signaling_zombie_group() {
        let custody = ManagedChildCustodySlot::new();
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "exit 0"]);
        let mut child = ManagedChild::spawn(&mut command, custody.clone()).unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        let observed = loop {
            if let Some(status) = child.observe_exit().unwrap() {
                break status;
            }
            assert!(Instant::now() < until, "child did not exit");
            std::thread::sleep(POLL_INTERVAL);
        };
        assert!(observed.success());
        assert!(!macos_group_has_live_members(child.id() as i32).unwrap());
        assert!(child
            .terminate_and_drain(Duration::from_secs(5))
            .unwrap()
            .success());
        assert!(!custody.is_active());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn permission_denied_with_live_descendant_retains_custody_and_lease_for_retry() {
        use std::sync::atomic::{AtomicBool, Ordering};
        struct Lease(Arc<AtomicBool>);
        impl Drop for Lease {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        struct Cleanup {
            child: Option<ManagedChild>,
            custody: Arc<ManagedChildCustodySlot>,
            force_eperm: Arc<AtomicBool>,
            armed: bool,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                if self.armed {
                    // Park the child, clear any injected denial, then retry a
                    // bounded drain through the normal signal path.
                    drop(self.child.take());
                    self.force_eperm.store(false, Ordering::Release);
                    let _ = self.custody.drain(Duration::from_secs(5));
                }
            }
        }

        let root = tempfile::tempdir().unwrap();
        let marker = root.path().join("descendant.pid");
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "sleep 30 & echo $! > \"$1\"; wait", "sh"])
            .arg(&marker);
        let custody = ManagedChildCustodySlot::new();
        let child = ManagedChild::spawn(&mut command, custody.clone()).unwrap();
        let force_eperm = child.force_group_signal_permission_denied.clone();
        let mut cleanup = Cleanup {
            child: Some(child),
            custody: custody.clone(),
            force_eperm: force_eperm.clone(),
            armed: true,
        };
        let group = cleanup.child.as_ref().unwrap().id() as i32;
        let descendant = wait_for(&marker);
        assert!(macos_group_has_live_members(group).unwrap());
        assert!(super::super::process::is_process_alive(descendant));

        let released = Arc::new(AtomicBool::new(false));
        cleanup
            .child
            .as_mut()
            .unwrap()
            .attach_cleanup_lease(Arc::new(Lease(released.clone())));
        force_eperm.store(true, Ordering::Release);
        let error = cleanup
            .child
            .as_mut()
            .unwrap()
            .terminate_and_drain(Duration::from_secs(5))
            .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::EPERM));
        assert!(macos_group_has_live_members(group).unwrap());
        assert!(custody.is_active());
        assert!(!released.load(Ordering::Acquire));

        drop(cleanup.child.take());
        assert!(custody.has_parked_child());
        assert_eq!(
            custody
                .drain(Duration::from_secs(5))
                .unwrap_err()
                .raw_os_error(),
            Some(libc::EPERM)
        );
        assert!(custody.has_parked_child());
        assert!(!released.load(Ordering::Acquire));

        force_eperm.store(false, Ordering::Release);
        assert!(custody.drain(Duration::from_secs(5)).unwrap());
        assert!(!macos_group_has_live_members(group).unwrap());
        assert!(!custody.has_parked_child());
        assert!(!custody.is_active());
        assert!(released.load(Ordering::Acquire));
        cleanup.armed = false;
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn permission_denied_after_group_exits_is_accepted() {
        let mut observations = 0;
        let mut signals = 0;
        let live = macos_drain_group_once(
            42,
            |_| {
                observations += 1;
                Ok(observations == 1)
            },
            |_| {
                signals += 1;
                Err(io::Error::from_raw_os_error(libc::EPERM))
            },
        )
        .unwrap();
        assert!(!live);
        assert_eq!(observations, 2);
        assert_eq!(signals, 1);
    }

    #[test]
    fn managed_child_drains_process_group_descendants() {
        let root = tempfile::tempdir().unwrap();
        let marker = root.path().join("descendant.pid");
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg("sleep 30 & echo $! > \"$1\"; wait")
            .arg("sh")
            .arg(&marker);
        let custody = ManagedChildCustodySlot::new();
        let mut child = ManagedChild::spawn(&mut command, custody).unwrap();
        let descendant = wait_for(&marker);
        assert!(super::super::process::is_process_alive(descendant));
        child.terminate_and_drain(Duration::from_secs(5)).unwrap();
        #[cfg(target_os = "linux")]
        assert!(!super::super::linux_group::group_has_live_members(child.id() as i32).unwrap());
        #[cfg(target_os = "macos")]
        assert!(!macos_group_has_live_members(child.id() as i32).unwrap());
    }

    #[test]
    fn drain_sends_sigterm_before_sigkill() {
        let root = tempfile::tempdir().unwrap();
        let marker = root.path().join("terminated");
        let ready = root.path().join("ready");
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg("trap 'touch \"$1\"; exit 0' TERM; touch \"$2\"; while :; do sleep 0.05; done")
            .arg("sh")
            .arg(&marker)
            .arg(&ready);
        let mut child = ManagedChild::spawn(&mut command, ManagedChildCustodySlot::new()).unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while !ready.exists() {
            assert!(Instant::now() < until, "fixture did not start");
            std::thread::sleep(POLL_INTERVAL);
        }
        let status = child.terminate_and_drain(Duration::from_secs(5)).unwrap();
        assert!(marker.exists(), "the group must see SIGTERM first");
        assert!(status.success(), "graceful exit status: {status:?}");
    }

    #[test]
    fn drain_escalates_to_sigkill_within_the_deadline() {
        use std::os::unix::process::ExitStatusExt;
        let root = tempfile::tempdir().unwrap();
        let ready = root.path().join("ready");
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg("trap '' TERM; touch \"$1\"; while :; do sleep 0.05; done")
            .arg("sh")
            .arg(&ready);
        let mut child = ManagedChild::spawn(&mut command, ManagedChildCustodySlot::new()).unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while !ready.exists() {
            assert!(Instant::now() < until, "fixture did not start");
            std::thread::sleep(POLL_INTERVAL);
        }
        let started = Instant::now();
        let status = child.terminate_and_drain(Duration::from_secs(2)).unwrap();
        assert_eq!(status.signal(), Some(libc::SIGKILL));
        assert!(started.elapsed() >= Duration::from_millis(900));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn thread_bound_child_dies_with_its_spawning_thread() {
        use std::os::unix::process::ExitStatusExt;
        let custody = ManagedChildCustodySlot::new();
        let mut child = std::thread::spawn({
            let custody = custody.clone();
            move || {
                let mut command = Command::new("sleep");
                command.arg("30");
                ManagedChild::spawn_bound_to_thread(&mut command, custody).unwrap()
            }
        })
        .join()
        .unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        let observed = loop {
            if let Some(status) = child.observe_exit().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < until,
                "child outlived its supervising thread"
            );
            std::thread::sleep(POLL_INTERVAL);
        };
        assert_eq!(observed.signal(), Some(libc::SIGKILL));
        child.terminate_and_drain(Duration::from_secs(5)).unwrap();
        assert!(!custody.is_active());
    }

    /// The supervisor half of the test below: a no-op unless launched by it.
    /// It binds a shell and the shell's descendant to itself, records both
    /// PIDs, and exits without stopping them, as a crashed Pumas would.
    #[cfg(target_os = "macos")]
    #[test]
    fn crashing_supervisor_entry() {
        let Ok(record) = std::env::var("PUMAS_CRASHING_SUPERVISOR_RECORD") else {
            return;
        };
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            "sleep 60 & echo $! > \"$1.descendant\"; wait",
            "sh",
            &record,
        ]);
        let child =
            ManagedChild::spawn_bound_to_thread(&mut command, ManagedChildCustodySlot::new())
                .unwrap();
        std::fs::write(format!("{record}.leader"), child.id().to_string()).unwrap();
        wait_for(std::path::Path::new(&format!("{record}.descendant")));
        std::process::exit(0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn bound_group_ends_when_its_supervisor_exits() {
        let root = tempfile::tempdir().unwrap();
        let record = root.path().join("record");
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "platform::managed_child::unix_tests::crashing_supervisor_entry",
                "--nocapture",
            ])
            .env("PUMAS_CRASHING_SUPERVISOR_RECORD", &record)
            .status()
            .unwrap();
        assert!(status.success());
        let leader = wait_for(&root.path().join("record.leader"));
        let descendant = wait_for(&root.path().join("record.descendant"));
        let until = Instant::now() + Duration::from_secs(10);
        // Orphans are reparented to launchd, which reaps them.
        while super::super::process::is_process_alive(leader)
            || super::super::process::is_process_alive(descendant)
        {
            assert!(
                Instant::now() < until,
                "the bound group outlived its supervisor"
            );
            std::thread::sleep(POLL_INTERVAL);
        }
    }

    /// The watcher's second exit: its stdin pipe stays open (another process
    /// holds the write end), but its parent exits, so it is reparented to
    /// launchd, and it ends its group anyway.
    #[cfg(target_os = "macos")]
    #[test]
    fn watcher_ends_its_group_once_reparented_even_with_its_pipe_held_open() {
        use std::os::unix::process::CommandExt;
        let mut holder = Command::new("/bin/sleep")
            .arg("60")
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let held = holder.stdout.take().unwrap();
        // The parent starts the watcher on the held pipe in the background
        // and exits at once.
        let mut parent = Command::new("/bin/sh")
            .args([
                "-c",
                "exec 3<&0; /bin/sh -c \"$1\" <&3 3<&- & exit 0",
                "sh",
                PARENT_WATCH_SCRIPT,
            ])
            .stdin(held)
            .process_group(0)
            .spawn()
            .unwrap();
        let group = parent.id() as i32;
        assert!(parent.wait().unwrap().success());
        let until = Instant::now() + Duration::from_secs(15);
        while macos_group_has_live_members(group).unwrap() {
            assert!(
                Instant::now() < until,
                "the watcher outlived its parent while its pipe was held open"
            );
            std::thread::sleep(POLL_INTERVAL);
        }
        let _ = holder.kill();
        let _ = holder.wait();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn stopping_a_bound_child_ends_and_reaps_its_watcher() {
        let custody = ManagedChildCustodySlot::new();
        let mut command = Command::new("sleep");
        command.arg("30");
        let mut child = ManagedChild::spawn_bound_to_thread(&mut command, custody.clone()).unwrap();
        let watcher = child.parent_watch.as_ref().expect("watcher started").id();
        let group = child.id() as i32;
        assert!(macos_group_has_live_members(group).unwrap());
        child.terminate_and_drain(Duration::from_secs(5)).unwrap();
        assert!(child.parent_watch.is_none());
        assert!(!macos_group_has_live_members(group).unwrap());
        assert!(!super::super::process::is_process_alive(watcher));
        assert!(!custody.is_active());
    }

    #[test]
    fn cancelled_managed_child_drop_drains_group() {
        let root = tempfile::tempdir().unwrap();
        let marker = root.path().join("descendant.pid");
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg("sleep 30 & echo $! > \"$1\"; wait")
            .arg("sh")
            .arg(&marker);
        let custody = ManagedChildCustodySlot::new();
        let child = ManagedChild::spawn(&mut command, custody.clone()).unwrap();
        let group = child.id() as i32;
        wait_for(&marker);
        drop(child);
        assert!(custody.has_parked_child());
        custody.drain(Duration::from_secs(5)).unwrap();
        #[cfg(target_os = "linux")]
        assert!(!super::super::linux_group::group_has_live_members(group).unwrap());
        #[cfg(target_os = "macos")]
        assert!(!macos_group_has_live_members(group).unwrap());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn transient_task_disappearance_retries_without_releasing_custody() {
        use std::sync::atomic::Ordering;
        let custody = ManagedChildCustodySlot::new();
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 30"]);
        let mut child = ManagedChild::spawn(&mut command, custody.clone()).unwrap();
        child
            .incomplete_group_observations
            .store(2, Ordering::Release);
        let result = child.terminate_and_drain(Duration::from_secs(5));
        // Always settle the real child before asserting a failing test result.
        child
            .incomplete_group_observations
            .store(0, Ordering::Release);
        if result.is_err() {
            let _ = child.terminate_and_drain(Duration::from_secs(5));
        }
        result.unwrap();
        assert!(!custody.is_active());
        assert!(child.drained);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn incomplete_task_observation_exhausts_existing_deadline_and_retains_owner() {
        use std::sync::atomic::Ordering;
        let custody = ManagedChildCustodySlot::new();
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 30"]);
        let mut child = ManagedChild::spawn(&mut command, custody.clone()).unwrap();
        let pid = child.id();
        child
            .incomplete_group_observations
            .store(usize::MAX, Ordering::Release);
        let result = child.terminate_and_drain(Duration::ZERO);
        let retained = custody.is_active() && !child.drained && child.id() == pid;
        child
            .incomplete_group_observations
            .store(0, Ordering::Release);
        child.terminate_and_drain(Duration::from_secs(5)).unwrap();
        let error = result.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(error.to_string().contains("incomplete observation"));
        assert!(
            retained,
            "uncertainty must not release or reap the owned generation"
        );
        assert!(!custody.is_active());
    }

    #[test]
    fn failed_observation_retains_lease_without_blocking_drop() {
        use std::sync::atomic::{AtomicBool, Ordering};
        struct Lease(Arc<AtomicBool>);
        impl Drop for Lease {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 30"]);
        let custody = ManagedChildCustodySlot::new();
        let mut child = ManagedChild::spawn(&mut command, custody.clone()).unwrap();
        let failure = child.force_observation_failure.clone();
        let released = Arc::new(AtomicBool::new(false));
        child.attach_cleanup_lease(Arc::new(Lease(released.clone())));
        failure.store(true, Ordering::Release);
        let started = Instant::now();
        drop(child);
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(custody.drain(Duration::from_millis(50)).is_err());
        assert!(!released.load(Ordering::Acquire));
        failure.store(false, Ordering::Release);
        custody.drain(Duration::from_secs(5)).unwrap();
        assert!(released.load(Ordering::Acquire));
    }
}

/// Watching a process that another one started, for the tests that end that
/// other one.
#[cfg(all(test, windows))]
#[allow(unsafe_code)]
pub(crate) mod windows_watch {
    use super::Duration;
    use std::io::BufRead;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    };

    /// The PID that a fixture writes after `label`.
    pub(crate) fn reported_pid(output: impl std::io::Read, label: &str) -> u32 {
        std::io::BufReader::new(output)
            .lines()
            .map_while(Result::ok)
            .find_map(|line| line.split_once(label)?.1.trim().parse().ok())
            .unwrap_or_else(|| panic!("the fixture ended without writing {label}"))
    }

    /// The running process `pid`. The handle names the same process even
    /// after its PID is used again.
    pub(crate) fn open(pid: u32) -> OwnedHandle {
        // SAFETY: OpenProcess takes only integer arguments; a null result is
        // checked before use.
        let process = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                pid,
            )
        };
        assert!(!process.is_null(), "{}", std::io::Error::last_os_error());
        // SAFETY: OpenProcess returned an owned handle, and OwnedHandle closes
        // it once.
        unsafe { OwnedHandle::from_raw_handle(process) }
    }

    pub(crate) fn ended_within(process: &OwnedHandle, wait: Duration) -> bool {
        let wait = u32::try_from(wait.as_millis()).unwrap();
        // SAFETY: OwnedHandle keeps the process handle live through this wait.
        unsafe { WaitForSingleObject(process.as_raw_handle(), wait) == WAIT_OBJECT_0 }
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::windows_watch::{ended_within, open, reported_pid};
    use super::*;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::JobObjects::IsProcessInJob;

    #[test]
    fn failed_resume_parks_suspended_job_for_bounded_retry() {
        let custody = ManagedChildCustodySlot::new();
        let mut command = Command::new("powershell");
        command
            .args(["-NoProfile", "-Command", "Start-Sleep 30"])
            .env("PUMAS_TEST_FORCE_RESUME_FAILURE", "1");
        let started = Instant::now();
        assert!(ManagedChild::spawn(&mut command, custody.clone()).is_err());
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(custody.is_cleanup_pending() && custody.has_parked_child());
        custody.drain(Duration::from_secs(10)).unwrap();
        assert!(!custody.is_active() && !custody.has_parked_child());
    }

    const FIXTURE_ROLE: &str = "PUMAS_TEST_DESCENDANT_FIXTURE";
    const DESCENDANT_REPORT: &str = "descendant-pid=";

    /// This test binary, running only `descendant_fixture` in `role`.
    fn fixture_command(role: &str) -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "platform::managed_child::windows_tests::descendant_fixture",
                "--nocapture",
            ])
            .env(FIXTURE_ROLE, role)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        command
    }

    /// Does nothing in an ordinary run. As `parent`, starts a descendant and
    /// reports its PID; as `held`, starts a managed child but never admits it
    /// to its Job. Every role then stays until it is ended.
    #[test]
    fn descendant_fixture() {
        let Ok(role) = std::env::var(FIXTURE_ROLE) else {
            return;
        };
        if role == "parent" {
            let descendant = fixture_command("descendant")
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            println!("{DESCENDANT_REPORT}{}", descendant.id());
        }
        if role == "held" {
            let mut command = fixture_command("descendant");
            command.env("PUMAS_TEST_HOLD_BEFORE_ADMISSION", "1");
            let _ = ManagedChild::spawn(&mut command, ManagedChildCustodySlot::new());
        }
        std::thread::sleep(Duration::from_secs(60));
    }

    #[test]
    #[allow(unsafe_code)]
    fn suspended_admission_assigns_descendants_to_job_and_drains_them() {
        let (reported, report) = std::io::pipe().unwrap();
        let mut command = fixture_command("parent");
        command.stdout(report);
        let custody = ManagedChildCustodySlot::new();
        let mut child = ManagedChild::spawn(&mut command, custody).unwrap();
        // Only the fixture processes hold the pipe now, so this wait ends with the PID
        // or with the fixture itself, however slow the machine is.
        drop(command);
        let descendant = reported_pid(reported, DESCENDANT_REPORT);
        let process = open(descendant);
        let mut member = 0;
        assert_ne!(
            // SAFETY: Both process and Job handles are live, and member is a
            // valid writable output pointer for the duration of the call.
            unsafe {
                IsProcessInJob(
                    process.as_raw_handle(),
                    child.job.as_raw_handle(),
                    &mut member,
                )
            },
            0
        );
        assert_ne!(member, 0, "descendant escaped the admitted Job");
        child.terminate_and_drain(Duration::from_secs(10)).unwrap();
        // The retained handle names the same process even after its PID can be reused.
        // Drain completes when the Job reports no active processes; Windows can
        // drop the Job count shortly before the terminated process object is
        // signaled, so allow a bounded wait rather than polling it once.
        assert!(ended_within(&process, Duration::from_secs(5)));
        assert!(!windows::terminate_and_has_members(&child.job).unwrap());
    }

    /// Issue #504: Pumas ends after it created a child and before it admitted
    /// the child to its Job.
    #[test]
    fn a_child_not_admitted_yet_ends_with_pumas() {
        let (reported, report) = std::io::pipe().unwrap();
        let mut command = fixture_command("held");
        command.stdout(report);
        let mut pumas = command.spawn().unwrap();
        drop(command);
        let child = open(reported_pid(reported, "suspended-pid="));
        assert!(!ended_within(&child, Duration::from_millis(200)));
        pumas.kill().unwrap();
        pumas.wait().unwrap();
        assert!(ended_within(&child, Duration::from_secs(10)));
    }

    /// Only managed children end with Pumas: not, say, a browser it opened.
    #[test]
    fn only_managed_children_are_created_in_pumas_own_job() {
        let mut command = fixture_command("descendant");
        command.stdout(std::process::Stdio::null());
        let mut managed =
            ManagedChild::spawn(&mut command, ManagedChildCustodySlot::new()).unwrap();
        assert!(windows::in_own_job(managed.child.as_ref().unwrap()));
        // Another test may create a managed child at this very moment, and
        // this one then joins as well, so it has more than one try.
        let stays_out = (0..5).any(|_| {
            let mut other = fixture_command("descendant")
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let stays_out = !windows::in_own_job(&other);
            other.kill().unwrap();
            other.wait().unwrap();
            stays_out
        });
        assert!(stays_out);
        managed
            .terminate_and_drain(Duration::from_secs(10))
            .unwrap();
    }
}
