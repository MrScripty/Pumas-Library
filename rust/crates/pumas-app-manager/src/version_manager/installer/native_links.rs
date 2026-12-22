//! The check that every CUDA toolkit library a native runtime's files link
//! is part of the install. What a file links is read by
//! [`pumas_library::native_links`]; a file that is not of the format is
//! skipped, and a file of the format that cannot be read is refused by name.

use pumas_library::{PumasError, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub(super) use pumas_library::native_links::{elf_links, pe_links, Links};

/// The executable formats a runtime's files are checked in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NativeFormat {
    /// Linux shared objects and executables.
    Elf,
    /// Windows DLLs and executables; their names compare without case.
    Pe,
}

/// The NVIDIA driver's own Linux libraries. The driver is the host's.
const LINUX_DRIVER_LIBRARIES: [&str; 5] = [
    "libcuda.so",
    "libcudadebugger.so",
    "libnvidia-",
    "libnvcuvid.so",
    "libnvoptix.so",
];

/// The NVIDIA driver's own Windows DLLs. The driver is the host's.
const WINDOWS_DRIVER_LIBRARIES: [&str; 6] = [
    "nvcuda.dll",
    "nvml.dll",
    "nvapi64.dll",
    "nvcuvid.dll",
    "nvencodeapi64.dll",
    "nvoptix.dll",
];

/// Whether `name` is in NVIDIA's CUDA toolkit namespace (`libcu*`, `libnv*`,
/// `libnccl*` on Linux; `cu*`/`nv*` DLLs on Windows) and is not one of the
/// driver's own libraries, which the host provides.
pub(super) fn is_toolkit_library(name: &str, format: NativeFormat) -> bool {
    match format {
        NativeFormat::Elf => {
            (name.starts_with("libcu") || name.starts_with("libnv") || name.starts_with("libnccl"))
                && !LINUX_DRIVER_LIBRARIES
                    .iter()
                    .any(|driver| name.starts_with(driver))
        }
        NativeFormat::Pe => {
            let name = name.to_ascii_lowercase();
            (name.starts_with("cu") || name.starts_with("nv"))
                && name.ends_with(".dll")
                && !WINDOWS_DRIVER_LIBRARIES.contains(&name.as_str())
        }
    }
}

/// Check that every CUDA toolkit library a native file in `directories`
/// links is a file in one of them. `provided_by` names what should have
/// provided a missing one, for the refusal. A file of the format that cannot
/// be read is refused by name.
pub(super) fn check_toolkit_closure(
    directories: &[&Path],
    format: NativeFormat,
    provided_by: &str,
) -> Result<()> {
    let key = |name: &str| match format {
        NativeFormat::Elf => name.to_owned(),
        NativeFormat::Pe => name.to_ascii_lowercase(),
    };
    let mut present = BTreeSet::new();
    let mut files = Vec::new();
    for directory in directories {
        let entries = std::fs::read_dir(directory)
            .map_err(|error| PumasError::io_with_path(error, directory))?;
        for entry in entries {
            let entry = entry.map_err(|error| PumasError::io_with_path(error, directory))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let kind = entry
                .file_type()
                .map_err(|error| PumasError::io_with_path(error, entry.path()))?;
            let candidate = match format {
                NativeFormat::Elf => kind.is_file(),
                NativeFormat::Pe => {
                    let lower = name.to_ascii_lowercase();
                    kind.is_file() && (lower.ends_with(".dll") || lower.ends_with(".exe"))
                }
            };
            if candidate {
                files.push((name.clone(), entry.path()));
            }
            present.insert(key(&name));
        }
    }
    let mut missing: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (name, path) in files {
        let mut file =
            std::fs::File::open(&path).map_err(|error| PumasError::io_with_path(error, &path))?;
        let links = match format {
            NativeFormat::Elf => elf_links(&mut file),
            NativeFormat::Pe => pe_links(&mut file),
        };
        let libraries = match links {
            Links::NotNative => continue,
            Links::Malformed => {
                return Err(PumasError::InstallationFailed {
                    message: format!(
                        "{name} is a damaged or unreadable {} file; Pumas cannot check which \
                         CUDA libraries it needs",
                        match format {
                            NativeFormat::Elf => "ELF",
                            NativeFormat::Pe => "PE",
                        }
                    ),
                })
            }
            Links::Libraries(libraries) => libraries,
        };
        for library in libraries {
            if is_toolkit_library(&library, format) && !present.contains(&key(&library)) {
                missing.entry(library).or_default().insert(name.clone());
            }
        }
    }
    if missing.is_empty() {
        return Ok(());
    }
    let described: Vec<String> = missing
        .iter()
        .map(|(library, needed_by)| {
            format!(
                "{library} (needed by {})",
                needed_by.iter().cloned().collect::<Vec<_>>().join(", ")
            )
        })
        .collect();
    Err(PumasError::InstallationFailed {
        message: format!(
            "The llama.cpp CUDA build needs CUDA libraries that {provided_by} do not provide: \
             {}. Pumas does not load the host's CUDA toolkit; install another build or release \
             of llama.cpp",
            described.join("; ")
        ),
    })
}

#[cfg(test)]
#[path = "native_links_tests.rs"]
pub(super) mod tests;
