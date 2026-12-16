//! Facts about upstream llama.cpp release builds that the release listing,
//! the installer and the launcher share.
//!
//! Upstream's CUDA builds link NVIDIA's CUDA runtime and cuBLAS but do not
//! ship them in the build archive. Pumas installs them with the build: on
//! Linux from NVIDIA's CUDA wheels into [`crate::cuda_libraries::CUDA_LIBRARY_DIR`]
//! (see the installer), and on Windows from the `cudart-llama-bin-win-cuda-*`
//! archive upstream publishes beside each CUDA build, next to the server. A
//! CUDA build installed without them would load the host's CUDA toolkit, or
//! fall back to the CPU where the host has none, so it is not launched.

use std::path::Path;

/// The CUDA backend library of a llama.cpp build, beside its server.
pub const fn cuda_backend_library() -> &'static str {
    if cfg!(windows) {
        "ggml-cuda.dll"
    } else {
        "libggml-cuda.so"
    }
}

/// The CUDA toolkit release a build was compiled with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CudaToolkit {
    pub major: u32,
    pub minor: u32,
}

impl std::fmt::Display for CudaToolkit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}.{}", self.major, self.minor)
    }
}

/// The CUDA toolkit a build archive was compiled with, read from upstream's
/// asset name (`llama-b12969-bin-ubuntu-cuda-12.8-x64.tar.gz` is CUDA 12.8).
/// `None` for a build that is not a CUDA build. A name without a minor
/// version (`cuda-12`) reads as `.0`.
pub fn cuda_toolkit(asset_name: &str) -> Option<CudaToolkit> {
    let name = asset_name.to_ascii_lowercase();
    if !name.starts_with("llama-") {
        return None;
    }
    let (_, rest) = name.split_once("-cuda-")?;
    let version: String = rest
        .chars()
        .take_while(|character| character.is_ascii_digit() || *character == '.')
        .collect();
    let mut parts = version.trim_end_matches('.').split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = match parts.next() {
        Some(minor) => minor.parse().ok()?,
        None => 0,
    };
    Some(CudaToolkit { major, minor })
}

/// The platform word upstream's archive names use for `os` (`std::env::consts`
/// spelling) on `arch` (upstream's spelling: `x64`, `arm64`):
/// `llama-b12994-bin-ubuntu-x64.tar.gz` is `ubuntu`, `-bin-win-` is `win`.
///
/// macOS means Apple Silicon only (ADR 0014): upstream's `macos-x64` build is
/// not offered, and an Intel Mac is refused with the reason.
pub fn archive_platform<'a>(os: &'a str, arch: &str) -> Result<&'a str, &'static str> {
    match os {
        "linux" => Ok("ubuntu"),
        "macos" if arch == "arm64" => Ok("macos"),
        "macos" => Err(crate::platform::INTEL_MAC_RUNTIME_REFUSAL),
        "windows" => Ok("win"),
        other => Ok(other),
    }
}

/// The archive of CUDA runtime DLLs upstream publishes for a Windows CUDA
/// build (`llama-b12969-bin-win-cuda-12.4-x64.zip` pairs with
/// `cudart-llama-bin-win-cuda-12.4-x64.zip`). `None` for every other asset.
pub fn windows_cudart_asset_name(asset_name: &str) -> Option<String> {
    let lower = asset_name.to_ascii_lowercase();
    if !lower.starts_with("llama-") || !lower.ends_with(".zip") {
        return None;
    }
    let start = lower.find("-bin-win-cuda-")?;
    Some(format!("cudart-llama{}", &asset_name[start..]))
}

/// Why the llama.cpp build whose server sits in `binary_dir` (installed at
/// `version_dir`) cannot be launched: it is a CUDA build that was installed
/// without its own CUDA libraries. `None` for every other build.
pub fn missing_cuda_libraries(binary_dir: &Path, version_dir: &Path) -> Option<String> {
    if !binary_dir.join(cuda_backend_library()).is_file() {
        return None;
    }
    if cfg!(windows) {
        let has_runtime = std::fs::read_dir(binary_dir).is_ok_and(|entries| {
            entries.flatten().any(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .starts_with("cudart64_")
            })
        });
        (!has_runtime).then(|| {
            "This llama.cpp CUDA build was installed without upstream's CUDA runtime DLLs \
             (the cudart-llama-bin-win-cuda archive), so its CUDA backend would load the \
             host's CUDA toolkit or fall back to the CPU. Remove this version and install \
             it again; the install now brings those DLLs with it."
                .to_owned()
        })
    } else if cfg!(target_os = "linux") {
        crate::cuda_libraries::installed_cuda_library_dir(version_dir)
            .is_none()
            .then(|| {
                "This llama.cpp CUDA build was installed without its own CUDA libraries, so \
                 its CUDA backend would load the host's CUDA toolkit or fall back to the CPU. \
                 Open its versions in Pumas and choose Repair: Pumas then downloads \
                 NVIDIA's CUDA runtime and cuBLAS into this version, and shows the download \
                 size first. Nothing is downloaded at launch."
                    .to_owned()
            })
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_platform_names_upstream_words_and_refuses_intel_macs() {
        assert_eq!(archive_platform("linux", "x64"), Ok("ubuntu"));
        assert_eq!(archive_platform("linux", "arm64"), Ok("ubuntu"));
        assert_eq!(archive_platform("windows", "x64"), Ok("win"));
        assert_eq!(archive_platform("windows", "arm64"), Ok("win"));
        assert_eq!(archive_platform("macos", "arm64"), Ok("macos"));
        assert_eq!(
            archive_platform("macos", "x64"),
            Err(crate::platform::INTEL_MAC_RUNTIME_REFUSAL)
        );
    }

    #[test]
    fn the_toolkit_is_read_from_the_asset_name() {
        assert_eq!(
            cuda_toolkit("llama-b12969-bin-ubuntu-cuda-12.8-x64.tar.gz"),
            Some(CudaToolkit {
                major: 12,
                minor: 8
            })
        );
        assert_eq!(
            cuda_toolkit("llama-b12969-bin-win-cuda-13.5-x64.zip"),
            Some(CudaToolkit {
                major: 13,
                minor: 5
            })
        );
        assert_eq!(
            cuda_toolkit("llama-b4000-bin-win-cuda-12-x64.zip"),
            Some(CudaToolkit {
                major: 12,
                minor: 0
            })
        );
        assert_eq!(cuda_toolkit("llama-b12969-bin-ubuntu-x64.tar.gz"), None);
        assert_eq!(
            cuda_toolkit("llama-b12969-bin-ubuntu-vulkan-x64.tar.gz"),
            None
        );
        assert_eq!(
            cuda_toolkit("cudart-llama-b12969-bin-ubuntu-cuda-12.8-x64.tar.gz"),
            None
        );
    }

    #[test]
    fn a_windows_cuda_build_pairs_with_its_cudart_archive() {
        assert_eq!(
            windows_cudart_asset_name("llama-b12969-bin-win-cuda-12.4-x64.zip").as_deref(),
            Some("cudart-llama-bin-win-cuda-12.4-x64.zip")
        );
        assert_eq!(
            windows_cudart_asset_name("llama-b12969-bin-win-cuda-13.5-arm64.zip").as_deref(),
            Some("cudart-llama-bin-win-cuda-13.5-arm64.zip")
        );
        assert_eq!(
            windows_cudart_asset_name("llama-b12969-bin-win-vulkan-x64.zip"),
            None
        );
        assert_eq!(
            windows_cudart_asset_name("llama-b12969-bin-ubuntu-cuda-12.8-x64.tar.gz"),
            None
        );
    }

    #[cfg(any(target_os = "linux", windows))]
    #[test]
    fn a_cuda_build_without_its_libraries_is_not_launched() {
        let root = tempfile::TempDir::new().unwrap();
        let version_dir = root.path().join("b12969+cuda-12");
        let binary_dir = version_dir.join("llama-b12969");
        std::fs::create_dir_all(&binary_dir).unwrap();
        std::fs::write(binary_dir.join("llama-server"), b"server").unwrap();
        // Not a CUDA build: nothing to refuse.
        assert_eq!(missing_cuda_libraries(&binary_dir, &version_dir), None);

        std::fs::write(binary_dir.join(cuda_backend_library()), b"backend").unwrap();
        let reason = missing_cuda_libraries(&binary_dir, &version_dir).unwrap();
        if cfg!(windows) {
            assert!(reason.contains("install it again"), "{reason}");
        } else {
            assert!(reason.contains("choose Repair"), "{reason}");
        }

        if cfg!(windows) {
            std::fs::write(binary_dir.join("cudart64_12.dll"), b"runtime").unwrap();
        } else {
            let libraries = version_dir.join("cuda").join("lib");
            std::fs::create_dir_all(&libraries).unwrap();
            // A directory without its record is not an install.
            assert!(missing_cuda_libraries(&binary_dir, &version_dir).is_some());
            std::fs::write(version_dir.join("cuda").join("libraries.json"), b"{}").unwrap();
        }
        assert_eq!(missing_cuda_libraries(&binary_dir, &version_dir), None);
    }
}
