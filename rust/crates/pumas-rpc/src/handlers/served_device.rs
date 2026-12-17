//! Where a served model runs, as the model list reports it.
//!
//! `/v1/models` (and the connector listener, which lists the same entries)
//! carries an optional `device` on each model: `cpu`, or the GPU kind
//! (`cuda`, `rocm`, `vulkan`, `metal`, `sycl`, `opencl`). It is derived only
//! from what Pumas set or observed for the serving instance, and omitted when
//! that does not settle it; it is never guessed.

use pumas_library::models::{RuntimeDeviceMode, RuntimeProviderId, ServedModelStatus};
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::Path;

/// The device a served model runs on, or `None` when unknown.
///
/// `runtime_gpu_kinds` is the set of GPU backends the serving runtime build
/// carries, when Pumas inspected it (llama.cpp); `None` when not inspected.
/// - A CPU device mode is `cpu` for the providers whose launch honours it
///   (llama.cpp `-ngl 0`, Torch, ONNX Runtime CPU provider).
/// - A GPU, hybrid or specific-device mode with offload is the GPU kind its
///   device ID names (`cuda:0`), else the runtime build's only GPU backend.
/// - Auto placement, zero offloaded layers in a GPU mode, an empty backend
///   scan (a static build may carry its GPU code inside the binary), or
///   several possible GPU kinds is unknown.
pub(crate) fn served_model_device(
    model: &ServedModelStatus,
    runtime_gpu_kinds: Option<&BTreeSet<&'static str>>,
) -> Option<&'static str> {
    if model.device_mode == RuntimeDeviceMode::Cpu {
        return matches!(
            model.provider,
            RuntimeProviderId::LlamaCpp | RuntimeProviderId::Torch | RuntimeProviderId::OnnxRuntime
        )
        .then_some("cpu");
    }
    if model.gpu_layers == Some(0) {
        return None;
    }
    match model.device_mode {
        RuntimeDeviceMode::Gpu | RuntimeDeviceMode::Hybrid | RuntimeDeviceMode::SpecificDevice => {
            model
                .device_id
                .as_deref()
                .and_then(device_id_gpu_kind)
                .or_else(|| {
                    let kinds = runtime_gpu_kinds.filter(|kinds| kinds.len() == 1)?;
                    kinds.iter().next().copied()
                })
        }
        RuntimeDeviceMode::Auto | RuntimeDeviceMode::Cpu => None,
    }
}

/// The GPU kind a device ID names by its prefix (`cuda:0`, `vulkan1`), if any.
fn device_id_gpu_kind(device_id: &str) -> Option<&'static str> {
    let prefix: String = device_id
        .trim()
        .chars()
        .take_while(char::is_ascii_alphabetic)
        .collect::<String>()
        .to_ascii_lowercase();
    match prefix.as_str() {
        "cuda" => Some("cuda"),
        "rocm" | "hip" => Some("rocm"),
        "vulkan" => Some("vulkan"),
        "metal" | "mps" => Some("metal"),
        "sycl" | "xpu" => Some("sycl"),
        _ => None,
    }
}

/// The GPU kinds an installed llama.cpp runtime carries a ggml backend
/// library for; empty for a CPU-only build.
pub(crate) fn llama_cpp_runtime_gpu_backends(version_dir: &Path) -> BTreeSet<&'static str> {
    let mut kinds = BTreeSet::new();
    let mut stack = vec![version_dir.to_path_buf()];
    while let Some(path) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&path) else {
            continue;
        };
        for entry in entries.filter_map(std::result::Result::ok) {
            let entry_path = entry.path();
            // Symlinked directories are not followed, so a cycle cannot loop.
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                stack.push(entry_path);
                continue;
            }
            if let Some(kind) = llama_cpp_backend_filename_gpu_kind(entry_path.file_name()) {
                kinds.insert(kind);
            }
        }
    }
    kinds
}

fn llama_cpp_backend_filename_gpu_kind(file_name: Option<&OsStr>) -> Option<&'static str> {
    let file_name = file_name?.to_string_lossy().to_ascii_lowercase();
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
    use super::*;
    use pumas_library::models::{RuntimeProfileId, ServedModelLoadState};

    fn served(mode: RuntimeDeviceMode, device_id: Option<&str>) -> ServedModelStatus {
        ServedModelStatus {
            model_id: "m".into(),
            model_alias: None,
            provider: RuntimeProviderId::LlamaCpp,
            profile_id: RuntimeProfileId::parse("p").unwrap(),
            load_state: ServedModelLoadState::Loaded,
            device_mode: mode,
            device_id: device_id.map(str::to_owned),
            gpu_layers: None,
            tensor_split: None,
            context_size: None,
            keep_loaded: true,
            endpoint_url: None,
            memory_bytes: None,
            loaded_at: None,
            last_error: None,
        }
    }

    fn runtime_with(files: &[&str]) -> (tempfile::TempDir, BTreeSet<&'static str>) {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir(dir.path().join("lib")).unwrap();
        for file in files {
            std::fs::write(dir.path().join("lib").join(file), b"").unwrap();
        }
        let kinds = llama_cpp_runtime_gpu_backends(dir.path());
        (dir, kinds)
    }

    #[test]
    fn a_cpu_profile_reports_cpu() {
        let (_dir, kinds) = runtime_with(&["libggml-cuda.so", "libggml-cpu.so"]);
        let cpu = served(RuntimeDeviceMode::Cpu, None);
        assert_eq!(served_model_device(&cpu, Some(&kinds)), Some("cpu"));
        assert_eq!(served_model_device(&cpu, None), Some("cpu"));
        // A provider whose CPU mode is not verified is not claimed.
        let mut ollama = served(RuntimeDeviceMode::Cpu, None);
        ollama.provider = RuntimeProviderId::Ollama;
        assert_eq!(served_model_device(&ollama, None), None);
    }

    #[test]
    fn a_gpu_profile_reports_the_gpu_kind() {
        let (_dir, cuda) = runtime_with(&["libggml-cuda.so", "libggml-cpu.so"]);
        let gpu = served(RuntimeDeviceMode::Gpu, None);
        assert_eq!(served_model_device(&gpu, Some(&cuda)), Some("cuda"));
        let (_dir, hip) = runtime_with(&["libggml-hip.so"]);
        let hybrid = served(RuntimeDeviceMode::Hybrid, None);
        assert_eq!(served_model_device(&hybrid, Some(&hip)), Some("rocm"));
        // The device ID names the kind without inspecting the runtime.
        let torch = served(RuntimeDeviceMode::SpecificDevice, Some("cuda:1"));
        assert_eq!(served_model_device(&torch, None), Some("cuda"));
        let vulkan = served(RuntimeDeviceMode::Gpu, Some("Vulkan0"));
        assert_eq!(served_model_device(&vulkan, None), Some("vulkan"));
    }

    #[test]
    fn an_unknown_placement_is_omitted() {
        let (_dir, cuda) = runtime_with(&["libggml-cuda.so"]);
        // Auto placement on a GPU build may or may not offload.
        let auto = served(RuntimeDeviceMode::Auto, None);
        assert_eq!(served_model_device(&auto, Some(&cuda)), None);
        assert_eq!(served_model_device(&auto, None), None);
        // A GPU mode with no named device and no inspected runtime.
        let gpu = served(RuntimeDeviceMode::Gpu, Some("1"));
        assert_eq!(served_model_device(&gpu, None), None);
        // Several GPU backends: which one serves is not known.
        let (_dir, both) = runtime_with(&["libggml-cuda.so", "libggml-vulkan.so"]);
        assert_eq!(served_model_device(&gpu, Some(&both)), None);
        // An empty scan may be a static GPU build: not claimed as CPU.
        let (_dir, none) = runtime_with(&["libggml-cpu.so", "llama-server"]);
        assert!(none.is_empty());
        assert_eq!(served_model_device(&auto, Some(&none)), None);
        assert_eq!(served_model_device(&gpu, Some(&none)), None);
        // A GPU mode offloading no layers runs on the CPU, not the GPU.
        let mut no_offload = served(RuntimeDeviceMode::Gpu, Some("cuda:0"));
        no_offload.gpu_layers = Some(0);
        assert_eq!(served_model_device(&no_offload, Some(&cuda)), None);
    }
}
