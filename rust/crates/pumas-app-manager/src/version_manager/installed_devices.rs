//! The device modes a runtime's installed builds record they run, read from
//! what each install left on disk. A runtime that records nothing answers
//! `None`, and its declared device modes stand.

use std::collections::BTreeSet;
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
            AppId::Vllm | AppId::Sglang => {
                // Each installed build runs the device modes its manifest
                // build declares (`v0.35.0+cpu` runs on the CPU).
                let Some(spec) = &self.python_server else {
                    return Ok(None);
                };
                let tags = self.get_installed_versions().await?;
                let builds: Vec<_> = tags
                    .iter()
                    .filter_map(|tag| spec.build_of_tag(tag))
                    .collect();
                if builds.is_empty() {
                    return Ok(None);
                }
                let mut modes = vec![RuntimeDeviceMode::Auto];
                for build in builds {
                    for mode in &build.device_modes {
                        if !modes.contains(mode) {
                            modes.push(*mode);
                        }
                    }
                }
                Ok(Some(modes))
            }
            _ => Ok(None),
        }
    }
}

/// Whether a llama.cpp install under `version_dir` ships a GPU ggml backend.
/// Without one it is CPU-only.
pub fn llama_cpp_runtime_has_gpu_backend(version_dir: &Path) -> bool {
    !llama_cpp_runtime_gpu_backends(version_dir).is_empty()
}

/// The GPU kinds (`cuda`, `rocm`, `vulkan`, `metal`, `sycl`, `opencl`) a
/// llama.cpp install under `version_dir` ships a ggml backend library for;
/// empty for a CPU-only archive. Symlinked directories are not followed, so a
/// cycle cannot loop. Pumas installs the official release archives, which
/// ship each backend as a separate library, so preset seeding reads an empty
/// set as CPU-only: the safe side, since it never seeds a GPU preset that
/// cannot run. An empty set is still only "no backend library found" (a
/// statically linked GPU build has none either), so the model list's
/// `device` never reports `cpu` from it; only a CPU launch (`--device none`)
/// is a confirmed CPU placement there.
pub fn llama_cpp_runtime_gpu_backends(version_dir: &Path) -> BTreeSet<&'static str> {
    let mut kinds = BTreeSet::new();
    let mut stack = vec![version_dir.to_path_buf()];
    while let Some(path) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&path) else {
            continue;
        };
        for entry in entries.filter_map(std::result::Result::ok) {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                stack.push(entry.path());
                continue;
            }
            if let Some(kind) = llama_cpp_backend_gpu_kind(&entry.file_name()) {
                kinds.insert(kind);
            }
        }
    }
    kinds
}

fn llama_cpp_backend_gpu_kind(file_name: &OsStr) -> Option<&'static str> {
    let file_name = file_name.to_string_lossy().to_ascii_lowercase();
    [
        ("ggml-vulkan", "vulkan"),
        ("ggml-cuda", "cuda"),
        ("ggml-hip", "rocm"),
        ("ggml-rocm", "rocm"),
        ("ggml-sycl", "sycl"),
        ("ggml-metal", "metal"),
        ("ggml-kompute", "vulkan"),
        ("ggml-opencl", "opencl"),
    ]
    .iter()
    .find(|(backend, _)| file_name.contains(backend))
    .map(|(_, kind)| *kind)
}

#[cfg(test)]
mod tests {
    use super::{llama_cpp_runtime_gpu_backends, llama_cpp_runtime_has_gpu_backend};

    #[test]
    fn llama_cpp_runtime_gpu_backend_detection_requires_gpu_library() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        std::fs::write(temp_dir.path().join("libggml-cpu-alderlake.so"), b"cpu").unwrap();

        assert!(!llama_cpp_runtime_has_gpu_backend(temp_dir.path()));

        std::fs::write(temp_dir.path().join("libggml-vulkan.so"), b"vulkan").unwrap();

        assert!(llama_cpp_runtime_has_gpu_backend(temp_dir.path()));
    }

    #[test]
    fn llama_cpp_runtime_gpu_backends_name_each_kind_found() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir(temp_dir.path().join("lib")).unwrap();
        std::fs::write(temp_dir.path().join("lib/libggml-hip.so"), b"").unwrap();
        std::fs::write(temp_dir.path().join("libggml-cuda.so"), b"").unwrap();
        let kinds: Vec<_> = llama_cpp_runtime_gpu_backends(temp_dir.path())
            .into_iter()
            .collect();
        assert_eq!(kinds, ["cuda", "rocm"]);
    }
}
