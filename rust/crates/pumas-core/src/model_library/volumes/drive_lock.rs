//! The lock on `.pumas-volume`, the folder Pumas marks a drive with.
//!
//! Every Pumas on this computer that changes the marker holds it alone from
//! reading the marker to placing the new one, so a marker is never decided on
//! what another one replaced meanwhile.
//!
//! It is the folder's own lock, which ends with the process and leaves nothing
//! on the drive. Windows locks files only, so there an empty
//! [`LOCK_FILENAME`] stays in the folder. A drive is connected to one computer
//! at a time, so a lock of this computer is enough.

use std::fs::File;
use std::path::Path;
use std::time::{Duration, Instant};

#[cfg(windows)]
pub(super) const LOCK_FILENAME: &str = "volume.lock";

/// Between two attempts to take a lock that another program holds.
const RETRY: Duration = Duration::from_millis(20);

#[derive(Debug)]
pub(crate) enum DriveLockError {
    /// Another program holds it, and still did after the time given.
    Held,
    /// The folder is not there, or was replaced while it was locked.
    Gone,
    Io(std::io::Error),
}

impl std::fmt::Display for DriveLockError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Held => write!(formatter, "another Pumas is using it"),
            Self::Gone => write!(formatter, "it is not there any more"),
            Self::Io(error) => write!(formatter, "{error}"),
        }
    }
}

/// Held until it is dropped.
#[derive(Debug)]
pub(crate) struct DriveLock {
    /// `None` on a filesystem without locks for folders, such as a network
    /// drive. Nothing is kept out there.
    file: Option<File>,
}

impl DriveLock {
    /// Lock the existing folder `state`, waiting up to `patience` while
    /// another program holds it.
    pub(crate) fn alone(state: &Path, patience: Duration) -> Result<Self, DriveLockError> {
        Self::take(state, patience, fs2::FileExt::try_lock_exclusive)
    }

    /// Lock it together with others that do the same: a library that writes
    /// to its own volume. Keeps out who wants it alone.
    pub(crate) fn shared(state: &Path, patience: Duration) -> Result<Self, DriveLockError> {
        Self::take(state, patience, fs2::FileExt::try_lock_shared)
    }

    fn take(
        state: &Path,
        patience: Duration,
        try_lock: fn(&File) -> std::io::Result<()>,
    ) -> Result<Self, DriveLockError> {
        let until = Instant::now() + patience;
        loop {
            match open(state) {
                Ok(file) => match try_lock(&file) {
                    // Removed and made again since it was opened: this lock is
                    // on a folder nobody else will look at.
                    Ok(()) if !still_named(state, &file) => return Err(DriveLockError::Gone),
                    Ok(()) => return Ok(Self { file: Some(file) }),
                    Err(error) if held(&error) => {}
                    Err(error) if no_locks(&error) => {
                        tracing::debug!(%error, folder = %state.display(), "This drive has no locks");
                        return Ok(Self { file: None });
                    }
                    Err(error) => return Err(DriveLockError::Io(error)),
                },
                Err(DriveLockError::Held) => {}
                Err(error) => return Err(error),
            }
            if Instant::now() >= until {
                return Err(DriveLockError::Held);
            }
            std::thread::sleep(RETRY);
        }
    }

    /// Whether `state` still is the folder that was locked.
    pub(super) fn in_place(&self, state: &Path) -> bool {
        match &self.file {
            Some(file) => still_named(state, file),
            None => state.is_dir(),
        }
    }

    /// Remove `state`, the locked folder, when nothing else is in it. Whoever
    /// waits for the lock finds it gone, and never holds one of a removed
    /// folder.
    pub(super) fn remove_empty_folder(self, state: &Path) {
        // Windows can remove neither while the file is open. The file stays with
        // a folder that stays: whoever comes next needs it.
        #[cfg(windows)]
        {
            let empty = std::fs::read_dir(state).is_ok_and(|mut entries| {
                entries.all(|entry| entry.is_ok_and(|entry| entry.file_name() == LOCK_FILENAME))
            });
            drop(self);
            if empty {
                let _ = std::fs::remove_file(lock_file(state));
                let _ = std::fs::remove_dir(state);
            }
        }
        #[cfg(not(windows))]
        let _ = std::fs::remove_dir(state);
    }
}

impl Drop for DriveLock {
    fn drop(&mut self) {
        // A child process that is being started may hold a copy of the handle
        // for a moment, which closing this one would not end.
        if let Some(file) = &self.file {
            let _ = fs2::FileExt::unlock(file);
        }
    }
}

fn held(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::WouldBlock
        || error.raw_os_error() == fs2::lock_contended_error().raw_os_error()
}

fn no_locks(error: &std::io::Error) -> bool {
    // The handle is good, so the others are said of the filesystem: a network
    // drive locks only what is open for writing, which a folder never is.
    #[cfg(unix)]
    if matches!(
        error.raw_os_error(),
        Some(
            libc::ENOTSUP | libc::ENOLCK | libc::ENOSYS | libc::ENOTTY | libc::EBADF | libc::EINVAL
        )
    ) {
        return true;
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED};
        let said = |code: u32| error.raw_os_error() == i32::try_from(code).ok();
        if said(ERROR_INVALID_FUNCTION) || said(ERROR_NOT_SUPPORTED) {
            return true;
        }
    }
    error.kind() == std::io::ErrorKind::Unsupported
}

fn problem(error: std::io::Error) -> DriveLockError {
    // Another Pumas is just removing the lock file with its folder.
    #[cfg(windows)]
    if error.raw_os_error()
        == i32::try_from(windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION).ok()
    {
        return DriveLockError::Held;
    }
    if error.kind() == std::io::ErrorKind::NotFound {
        DriveLockError::Gone
    } else {
        DriveLockError::Io(error)
    }
}

#[cfg(unix)]
fn open(state: &Path) -> Result<File, DriveLockError> {
    // A link is refused.
    crate::platform::capability_fs::open_pinned_directory(state)
        .map(|folder| folder.into_std_file())
        .map_err(problem)
}

#[cfg(unix)]
fn still_named(state: &Path, file: &File) -> bool {
    use std::os::unix::fs::MetadataExt;
    let identity = |metadata: &std::fs::Metadata| (metadata.dev(), metadata.ino());
    matches!(
        (std::fs::symlink_metadata(state), file.metadata()),
        (Ok(named), Ok(held)) if identity(&named) == identity(&held)
    )
}

/// Without the right to delete it, the file and its folder keep their names
/// while anyone has it open.
#[cfg(windows)]
fn open(state: &Path) -> Result<File, DriveLockError> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let folder = std::fs::symlink_metadata(state).map_err(problem)?;
    if !folder.is_dir() {
        return Err(DriveLockError::Io(std::io::Error::other(
            "it is not a folder",
        )));
    }
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(lock_file(state))
        .map_err(problem)
}

#[cfg(windows)]
fn still_named(state: &Path, _file: &File) -> bool {
    std::fs::metadata(lock_file(state)).is_ok()
}

/// What the lock leaves in the folder, if anything.
#[cfg(windows)]
fn lock_file(state: &Path) -> std::path::PathBuf {
    state.join(LOCK_FILENAME)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_at_a_time_and_free_again_when_dropped() {
        let temp = tempfile::tempdir().unwrap();
        let first = DriveLock::alone(temp.path(), Duration::ZERO).unwrap();
        assert!(matches!(
            DriveLock::alone(temp.path(), Duration::ZERO),
            Err(DriveLockError::Held)
        ));
        std::thread::scope(|scope| {
            let waiting = scope.spawn(|| DriveLock::alone(temp.path(), Duration::from_secs(60)));
            std::thread::sleep(3 * RETRY);
            drop(first);
            waiting.join().unwrap().unwrap();
        });
        DriveLock::alone(temp.path(), Duration::ZERO).unwrap();
    }

    #[test]
    fn those_who_share_it_keep_out_who_wants_it_alone() {
        let temp = tempfile::tempdir().unwrap();
        let alone = || DriveLock::alone(temp.path(), Duration::ZERO);
        let shared = || DriveLock::shared(temp.path(), Duration::ZERO);
        let both = (shared().unwrap(), shared().unwrap());
        assert!(matches!(alone(), Err(DriveLockError::Held)));
        drop(both);
        let _alone = alone().unwrap();
        assert!(matches!(shared(), Err(DriveLockError::Held)));
    }

    #[test]
    fn a_folder_that_is_not_there_is_told_and_not_made() {
        let temp = tempfile::tempdir().unwrap();
        let state = temp.path().join("state");
        assert!(matches!(
            DriveLock::alone(&state, Duration::ZERO),
            Err(DriveLockError::Gone)
        ));
        assert!(!state.exists());
    }

    /// One that made the folder may find that another library marked the drive
    /// first. What that one left stays, on Windows with its lock file.
    #[test]
    fn a_folder_with_something_else_in_it_stays_as_it_is() {
        let temp = tempfile::tempdir().unwrap();
        let state = temp.path().join("state");
        std::fs::create_dir(&state).unwrap();
        let lock = || DriveLock::alone(&state, Duration::ZERO).unwrap();
        let names = || {
            let entries = std::fs::read_dir(&state).unwrap();
            let mut names: Vec<_> = entries.map(|entry| entry.unwrap().file_name()).collect();
            names.sort();
            names
        };
        std::fs::write(state.join("volume.json"), "{}").unwrap();
        let held = lock();
        let before = names();
        held.remove_empty_folder(&state);
        assert_eq!(names(), before);
        std::fs::remove_file(state.join("volume.json")).unwrap();
        lock().remove_empty_folder(&state);
        assert!(!state.exists());
    }

    /// While a program removes the lock file, Windows lets nobody open it.
    #[cfg(windows)]
    #[test]
    fn a_lock_file_that_is_being_removed_is_waited_for() {
        use std::os::windows::fs::OpenOptionsExt;
        const DELETE: u32 = 0x0001_0000;
        let temp = tempfile::tempdir().unwrap();
        drop(DriveLock::alone(temp.path(), Duration::ZERO).unwrap());
        let removing = std::fs::OpenOptions::new()
            .access_mode(DELETE)
            .open(lock_file(temp.path()))
            .unwrap();
        assert!(matches!(
            DriveLock::alone(temp.path(), Duration::ZERO),
            Err(DriveLockError::Held)
        ));
        std::thread::scope(|scope| {
            let waiting = scope.spawn(|| DriveLock::alone(temp.path(), Duration::from_secs(60)));
            std::thread::sleep(3 * RETRY);
            drop(removing);
            waiting.join().unwrap().unwrap();
        });
    }

    #[cfg(unix)]
    #[test]
    fn the_lock_of_a_folder_that_was_replaced_does_not_count() {
        let temp = tempfile::tempdir().unwrap();
        let state = temp.path().join("state");
        std::fs::create_dir(&state).unwrap();
        let file = open(&state).unwrap();
        assert!(still_named(&state, &file));
        std::fs::rename(&state, temp.path().join("former")).unwrap();
        assert!(!still_named(&state, &file));
        std::fs::create_dir(&state).unwrap();
        assert!(!still_named(&state, &file));
    }

    #[test]
    fn only_a_drive_that_has_no_locks_goes_without_one() {
        #[cfg(unix)]
        let (none, others) = (
            [libc::ENOLCK, libc::ENOTSUP],
            [libc::EIO, libc::EACCES, libc::EWOULDBLOCK],
        );
        // Not supported, invalid function; I/O device error, access denied,
        // lock violation.
        #[cfg(windows)]
        let (none, others) = ([50, 1], [1117, 5, 33]);
        let error = std::io::Error::from_raw_os_error;
        assert!(none.into_iter().all(|code| no_locks(&error(code))));
        assert!(!others.into_iter().any(|code| no_locks(&error(code))));
    }
}
