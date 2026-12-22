//! Where a managed runtime's own NVIDIA CUDA libraries live.
//!
//! A runtime build that links NVIDIA's CUDA runtime libraries (cudart,
//! cuBLAS, cuDNN and so on) brings them with its install: Pumas extracts them
//! from the wheels NVIDIA publishes on PyPI into [`CUDA_LIBRARY_DIR`] of the
//! installed version and records what it installed in
//! [`CUDA_LIBRARIES_RECORD`]. The runtime's library search path points at that
//! directory, so the host's own CUDA toolkit is never loaded. The NVIDIA
//! driver (`libcuda`) stays the host system's.

use std::path::{Path, PathBuf};

/// The directory, relative to an installed CUDA version, that holds the
/// NVIDIA CUDA shared libraries Pumas installs with it.
pub const CUDA_LIBRARY_DIR: &str = "cuda/lib";

/// The record, relative to an installed CUDA version, of the NVIDIA packages
/// and library digests that filled [`CUDA_LIBRARY_DIR`].
pub const CUDA_LIBRARIES_RECORD: &str = "cuda/libraries.json";

/// `relative` (one of the `/`-separated paths above) under `root`, joined
/// component by component so it uses the platform's separator.
pub fn join_relative(root: &Path, relative: &str) -> PathBuf {
    relative
        .split('/')
        .fold(root.to_path_buf(), |path, component| path.join(component))
}

/// The CUDA library directory Pumas installed with the version at
/// `version_dir`, if it has one.
pub fn installed_cuda_library_dir(version_dir: &Path) -> Option<PathBuf> {
    let directory = join_relative(version_dir, CUDA_LIBRARY_DIR);
    let installed = std::fs::symlink_metadata(&directory)
        .is_ok_and(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink())
        && join_relative(version_dir, CUDA_LIBRARIES_RECORD).is_file();
    installed.then_some(directory)
}

/// The environment variable the platform's dynamic loader searches for the
/// libraries a loaded library depends on, and the separator of its entries.
pub const fn library_search_path_variable() -> Option<(&'static str, char)> {
    if cfg!(target_os = "windows") {
        Some(("PATH", ';'))
    } else if cfg!(target_os = "linux") {
        Some(("LD_LIBRARY_PATH", ':'))
    } else {
        None
    }
}

/// The loader search path that makes a child process find libraries in
/// `directory` first, as `(variable, value)`, or `None` on a platform with
/// no such variable (macOS). On Windows the inherited `PATH` follows the
/// directory; on Linux the inherited `LD_LIBRARY_PATH` is never passed to
/// owned children, so the path is that directory alone.
pub fn library_search_path(directory: &Path) -> Option<(&'static str, String)> {
    let (variable, separator) = library_search_path_variable()?;
    let mut value = directory.to_string_lossy().into_owned();
    if variable == "PATH" {
        if let Some(inherited) = std::env::var_os("PATH").filter(|value| !value.is_empty()) {
            value.push(separator);
            value.push_str(&inherited.to_string_lossy());
        }
    }
    Some((variable, value))
}
