//! The device modes a runtime's installed builds record they run, read from
//! what each install left on disk. A runtime that records nothing answers
//! `None`, and its declared device modes stand.

use std::ffi::OsStr;
use std::path::Path;

use pumas_library::models::RuntimeDeviceMode;

use super::VersionManager;
use crate::{AppId, Result};

impl VersionManager {
    /// The device modes this runtime's installed builds run, or `None` when
    /// it records none (or nothing is installed). Torch reads each build's
    /// recipe and probe; llama.cpp reads which ggml backends each installed
    /// archive ships.
    pub async fn installed_device_modes(&self) -> Result<Option<Vec<RuntimeDeviceMode>>> {
        match self.app_id {
            AppId::Torch => self.torch_device_modes().await,
            AppId::LlamaCpp => {
                let tags = self.get_installed_versions().await?;
                if tags.is_empty() {
                    return Ok(None);
                }
                let versions_dir = self.versions_dir();
                let gpu = tokio::task::spawn_blocking(move || {
                    tags.iter()
                        .any(|tag| llama_cpp_runtime_has_gpu_backend(&versions_dir.join(tag)))
                })
                .await
                .map_err(|error| {
                    crate::PumasError::Other(format!(
                        "Failed to read the installed llama.cpp backends: {error}"
                    ))
                })?;
                let mut modes = vec![RuntimeDeviceMode::Auto, RuntimeDeviceMode::Cpu];
                if gpu {
                    modes.extend([
                        RuntimeDeviceMode::Gpu,
                        RuntimeDeviceMode::Hybrid,
                        RuntimeDeviceMode::SpecificDevice,
                    ]);
                }
                Ok(Some(modes))
            }
            _ => Ok(None),
        }
    }
}

/// Whether a llama.cpp install under `version_dir` ships a GPU ggml backend
/// (Vulkan, CUDA, HIP, SYCL, Metal and the like). Without one it is CPU-only.
pub fn llama_cpp_runtime_has_gpu_backend(version_dir: &Path) -> bool {
    let mut stack = vec![version_dir.to_path_buf()];
    while let Some(path) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&path) else {
            continue;
        };
        for entry in entries.filter_map(std::result::Result::ok) {
            let entry_path = entry.path();
            if entry_path.is_dir() {
                stack.push(entry_path);
                continue;
            }
            if llama_cpp_backend_filename_is_gpu(entry_path.file_name()) {
                return true;
            }
        }
    }
    false
}

fn llama_cpp_backend_filename_is_gpu(file_name: Option<&OsStr>) -> bool {
    let Some(file_name) = file_name else {
        return false;
    };
    let file_name = file_name.to_string_lossy().to_ascii_lowercase();
    [
        "ggml-vulkan",
        "ggml-cuda",
        "ggml-hip",
        "ggml-rocm",
        "ggml-sycl",
        "ggml-metal",
        "ggml-kompute",
        "ggml-opencl",
    ]
    .iter()
    .any(|backend| file_name.contains(backend))
}

#[cfg(test)]
mod tests {
    use super::llama_cpp_runtime_has_gpu_backend;

    #[test]
    fn llama_cpp_runtime_gpu_backend_detection_requires_gpu_library() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        std::fs::write(temp_dir.path().join("libggml-cpu-alderlake.so"), b"cpu").unwrap();

        assert!(!llama_cpp_runtime_has_gpu_backend(temp_dir.path()));

        std::fs::write(temp_dir.path().join("libggml-vulkan.so"), b"vulkan").unwrap();

        assert!(llama_cpp_runtime_has_gpu_backend(temp_dir.path()));
    }
}
