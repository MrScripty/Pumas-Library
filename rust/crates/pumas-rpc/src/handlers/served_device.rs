//! Where a served model runs, as the model list reports it.
//!
//! `/v1/models` (and the connector listener, which lists the same entries)
//! carries an optional `device` on each model: `cpu`, or the GPU kind
//! (`cuda`, `rocm`, `vulkan`, `metal`, `sycl`, `opencl`). It is derived only
//! from what Pumas set or observed for the serving instance, and omitted when
//! that does not settle it; it is never guessed.

use pumas_library::models::{RuntimeDeviceMode, RuntimeProviderId, ServedModelStatus};
use std::collections::BTreeSet;

/// The device a served model runs on, or `None` when unknown.
///
/// `runtime_gpu_kinds` is the set of GPU backends the serving runtime build
/// carries, when Pumas inspected it (llama.cpp); `None` when not inspected.
/// - A CPU device mode is `cpu` for the providers whose launch honours it
///   (llama.cpp `--device none` with `-ngl 0`, Torch, ONNX Runtime CPU
///   provider, stable-diffusion.cpp `--backend cpu` with the GPUs hidden).
/// - A GPU, hybrid or specific-device mode with offload is the GPU kind its
///   device ID names (`cuda:0`), else the runtime build's only GPU backend.
/// - Auto placement, zero offloaded layers, a hybrid placement with no layer
///   count, an empty or ambiguous backend scan is unknown. An empty scan
///   never yields `cpu` here: the scan reads backend libraries, and only the
///   CPU launch above is a confirmed CPU placement. (Preset seeding reads the
///   same empty scan as CPU-only, the safe side there; see
///   `installed_devices`.)
pub(crate) fn served_model_device(
    model: &ServedModelStatus,
    runtime_gpu_kinds: Option<&BTreeSet<&'static str>>,
) -> Option<&'static str> {
    if model.device_mode == RuntimeDeviceMode::Cpu {
        return matches!(
            model.provider,
            RuntimeProviderId::LlamaCpp
                | RuntimeProviderId::Torch
                | RuntimeProviderId::OnnxRuntime
                | RuntimeProviderId::SdCpp
        )
        .then_some("cpu");
    }
    // No offloaded layers, or a hybrid placement that leaves the layer
    // count to llama.cpp's own default, does not settle where it runs.
    if model.gpu_layers == Some(0)
        || (model.device_mode == RuntimeDeviceMode::Hybrid && model.gpu_layers.is_none())
    {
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
            tool_calls: None,
            reasoning: None,
        }
    }

    /// A temp llama.cpp install with these library files, and the kinds the
    /// shared scan reports for it.
    fn runtime_with(files: &[&str]) -> (tempfile::TempDir, BTreeSet<&'static str>) {
        let dir = tempfile::TempDir::new().unwrap();
        for file in files {
            std::fs::write(dir.path().join(file), b"").unwrap();
        }
        let kinds = pumas_app_manager::version_manager::llama_cpp_runtime_gpu_backends(dir.path());
        (dir, kinds)
    }

    #[test]
    fn a_cpu_profile_reports_cpu() {
        let (_dir, kinds) = runtime_with(&["libggml-cuda.so", "libggml-cpu.so"]);
        let cpu = served(RuntimeDeviceMode::Cpu, None);
        assert_eq!(served_model_device(&cpu, Some(&kinds)), Some("cpu"));
        assert_eq!(served_model_device(&cpu, None), Some("cpu"));
        // A provider whose CPU mode is not verified is not claimed.
        let mut strata = served(RuntimeDeviceMode::Cpu, None);
        strata.provider = RuntimeProviderId::Strata;
        assert_eq!(served_model_device(&strata, None), None);
    }

    #[test]
    fn stable_diffusion_cpp_reports_cpu_and_omits_an_unsettled_gpu() {
        let mut cpu = served(RuntimeDeviceMode::Cpu, None);
        cpu.provider = RuntimeProviderId::SdCpp;
        assert_eq!(served_model_device(&cpu, None), Some("cpu"));
        // Pumas does not inspect an sd.cpp build's backends: a GPU preset
        // without a device id that names its kind is unknown, so omitted.
        let mut gpu = served(RuntimeDeviceMode::Gpu, None);
        gpu.provider = RuntimeProviderId::SdCpp;
        assert_eq!(served_model_device(&gpu, None), None);
        gpu.device_id = Some("cuda:0".into());
        assert_eq!(served_model_device(&gpu, None), Some("cuda"));
    }

    #[test]
    fn a_gpu_profile_reports_the_gpu_kind() {
        let (_dir, cuda) = runtime_with(&["libggml-cuda.so", "libggml-cpu.so"]);
        let gpu = served(RuntimeDeviceMode::Gpu, None);
        assert_eq!(served_model_device(&gpu, Some(&cuda)), Some("cuda"));
        let (_dir, hip) = runtime_with(&["libggml-hip.so"]);
        let mut hybrid = served(RuntimeDeviceMode::Hybrid, None);
        hybrid.gpu_layers = Some(20);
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
        // Hybrid with no layer count: llama.cpp's own default decides.
        let hybrid = served(RuntimeDeviceMode::Hybrid, Some("cuda:0"));
        assert_eq!(served_model_device(&hybrid, Some(&cuda)), None);
    }
}
