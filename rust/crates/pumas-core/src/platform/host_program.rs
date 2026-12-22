//! Finding programs the host owns.
//!
//! Some runtimes run a program Pumas never installs: FFmpeg for audio and
//! video, or the CUDA compiler a server builds its kernels with. Pumas finds
//! such a program where the runtime would, and reports its absence as the
//! reason a feature is refused.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// A regular file the runtime can execute (on Unix, with an execute bit).
pub fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        metadata.is_file()
    }
}

/// The first of `directories` holding `program` as an executable
/// (`program.exe` on Windows).
pub fn locate_in(directories: impl IntoIterator<Item = PathBuf>, program: &str) -> Option<PathBuf> {
    let file = format!("{program}{}", std::env::consts::EXE_SUFFIX);
    directories
        .into_iter()
        .map(|directory| directory.join(&file))
        .find(|candidate| is_executable(candidate))
}

/// The first of `directories` holding a regular file named `file` (a
/// library, say), with no suffix added.
pub fn locate_file_in(
    directories: impl IntoIterator<Item = PathBuf>,
    file: &str,
) -> Option<PathBuf> {
    directories
        .into_iter()
        .map(|directory| directory.join(file))
        .find(|candidate| std::fs::metadata(candidate).is_ok_and(|metadata| metadata.is_file()))
}

/// `program`'s executable on the search path `path`.
pub fn locate_on_path(path: Option<&OsStr>, program: &str) -> Option<PathBuf> {
    locate_in(
        path.map(std::env::split_paths).into_iter().flatten(),
        program,
    )
}

// The execute bit is Unix's; on Windows any file is executable.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_program_is_found_only_as_an_executable_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (plain, runnable) = (dir.path().join("plain"), dir.path().join("bin"));
        std::fs::create_dir(&plain).unwrap();
        std::fs::create_dir(&runnable).unwrap();
        std::fs::write(plain.join("tool"), "").unwrap();
        std::fs::write(runnable.join("tool"), "").unwrap();
        std::fs::set_permissions(
            runnable.join("tool"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        assert_eq!(
            locate_in([plain.clone(), runnable.clone()], "tool"),
            Some(runnable.join("tool"))
        );
        assert_eq!(locate_in([plain], "tool"), None);
        let path = std::env::join_paths([dir.path().join("missing"), runnable.clone()]).unwrap();
        assert_eq!(
            locate_on_path(Some(&path), "tool"),
            Some(runnable.join("tool"))
        );
        assert_eq!(locate_on_path(None, "tool"), None);
    }
}
