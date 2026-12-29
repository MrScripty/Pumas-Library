//! Shared llama.cpp serving adapter helpers.

use super::serving::serving_error;
use crate::provider_clients::LlamaModelState;
use crate::server::AppState;
use pumas_app_manager::version_manager::llama_cpp_runtime_has_gpu_backend;
use pumas_library::models::{
    ModelServeError, ModelServeErrorCode, RuntimeDeviceMode, RuntimeDeviceSettings,
    ServeModelRequest,
};
use pumas_library::runtime_profiles::RuntimeProfileLaunchOverrides;
use pumas_library::serving::ServingLoadOperation;
use pumas_library::ProviderRegistry;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tracing::warn;

/// How long a server may give no sign that it is loading a model before nobody
/// can say what became of the load. A load has no limit of its own: a large model
/// on a hard disk takes minutes, and the server says that it goes on.
pub(super) const LOAD_SILENCE: Duration = Duration::from_secs(60);

/// Follows a load by what the llama.cpp server says about it.
pub(super) struct LoadWatch {
    silence: Duration,
    last_sign: tokio::time::Instant,
    /// The server accepted the load. What it says before is about earlier ones.
    pub(super) accepted: bool,
}

impl LoadWatch {
    pub(super) fn new(silence: Duration, now: tokio::time::Instant) -> Self {
        Self {
            silence,
            last_sign: now,
            accepted: false,
        }
    }

    pub(super) fn accepted(&mut self, now: tokio::time::Instant) {
        self.accepted = true;
        self.last_sign = now;
    }

    /// When to stop waiting for a sign.
    pub(super) fn gives_up_at(&self) -> tokio::time::Instant {
        self.last_sign + self.silence
    }

    /// How the load ended, if it did. `heard` is what it said, `None`
    /// when it did not answer.
    pub(super) fn ended(
        &mut self,
        now: tokio::time::Instant,
        heard: Result<Option<LlamaModelState>, String>,
    ) -> Option<Result<(), String>> {
        match heard {
            Err(reason) => return Some(Err(reason)),
            Ok(Some(LlamaModelState::Loaded)) if self.accepted => return Some(Ok(())),
            Ok(Some(LlamaModelState::Loading)) => self.last_sign = now,
            _ => {}
        }
        (now >= self.gives_up_at()).then(|| {
            Err(format!(
                "llama.cpp gave no sign of loading the selected model for {} s",
                self.silence.as_secs()
            ))
        })
    }
}

/// Why nobody waits for a load any more that the server goes on with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CalledOff {
    /// The owner stopped it, or its runtime profile.
    Stopped,
    Quitting,
}

impl CalledOff {
    pub(super) fn reason(self) -> String {
        match self {
            Self::Stopped => "the load was stopped".into(),
            Self::Quitting => "Pumas is quitting".into(),
        }
    }
}

/// Until the load is called off.
pub(super) async fn called_off(state: &AppState, load: &ServingLoadOperation) -> CalledOff {
    tokio::select! {
        () = load.stopped() => CalledOff::Stopped,
        () = state.shutdown_request.clone().requested() => CalledOff::Quitting,
    }
}

pub(super) fn provider_request_model_id(
    request: &ServeModelRequest,
    registry: &ProviderRegistry,
) -> String {
    let library_model_id = request.model_id.trim();
    registry
        .get(request.config.provider)
        .map(|behavior| {
            behavior
                .provider_request_model_id(library_model_id, request.config.model_alias.as_deref())
        })
        .unwrap_or_else(|| library_model_id.to_string())
}

/// The llama.cpp version a serving request's profile launches: its pinned
/// `runtime_version`, else the active version. `Err` carries the reason.
pub(super) async fn profile_llama_cpp_runtime(
    state: &AppState,
    request: &ServeModelRequest,
) -> pumas_library::Result<Result<LlamaCppRuntimeForLaunch, String>> {
    let Some(version_manager) = super::get_version_manager(state, "llama-cpp").await else {
        return Ok(Err(
            "llama.cpp runtime versions are not available".to_string()
        ));
    };
    // Taken before resolving and kept by the caller until the launched
    // process records its PID, so the version cannot be removed in between.
    let lease = version_manager.lifecycle_lease().await;
    match super::resolve_profile_runtime_version(
        state,
        &version_manager,
        &request.config.profile_id,
        None,
    )
    .await?
    {
        Ok((tag, version_dir)) => Ok(Ok(LlamaCppRuntimeForLaunch {
            tag,
            version_dir,
            _lease: lease,
        })),
        Err(super::ProfileRuntimeVersionRefusal::NoActiveVersion) => {
            warn!(
                model_id = %request.model_id,
                profile_id = %request.config.profile_id.as_str(),
                "No active llama.cpp runtime version is set"
            );
            Ok(Err(
                "No llama.cpp runtime version is active; install one and select it, or set the \
                 profile's runtime version"
                    .to_string(),
            ))
        }
        Err(super::ProfileRuntimeVersionRefusal::NotInstalled(reason)) => Ok(Err(reason)),
    }
}

/// The llama.cpp version a new process of a profile launches, with the
/// version manager's lifecycle lease held until the launch records its PID.
pub(super) struct LlamaCppRuntimeForLaunch {
    pub(super) tag: String,
    pub(super) version_dir: PathBuf,
    _lease: tokio::sync::OwnedMutexGuard<()>,
}

/// The version directory of the llama.cpp process a profile is already
/// running, from the version it recorded at launch.
pub(super) async fn running_llama_cpp_version_dir(
    state: &AppState,
    request: &ServeModelRequest,
) -> pumas_library::Result<Option<PathBuf>> {
    let Some(version) =
        super::running_profile_runtime_version(state, &request.config.profile_id).await?
    else {
        return Ok(None);
    };
    let Some(version_manager) = super::get_version_manager(state, "llama-cpp").await else {
        return Ok(None);
    };
    Ok(Some(version_manager.version_path(&version)?))
}

pub(super) fn llama_cpp_launch_overrides(
    request: &ServeModelRequest,
) -> RuntimeProfileLaunchOverrides {
    RuntimeProfileLaunchOverrides {
        device: Some(RuntimeDeviceSettings {
            mode: request.config.device_mode,
            device_id: request.config.device_id.clone(),
            gpu_layers: request.config.gpu_layers,
            tensor_split: request.config.tensor_split.clone(),
            cpu_moe_layers: request.config.cpu_moe_layers,
            fit_target_mib: None,
            fit_min_context: None,
            ubatch_size: None,
        }),
        context_size: request.config.context_size,
    }
}

pub(super) fn llama_cpp_runtime_support_error(
    version_dir: &Path,
    request: &ServeModelRequest,
) -> Option<ModelServeError> {
    if !llama_cpp_request_needs_gpu_runtime(request)
        || llama_cpp_runtime_has_gpu_backend(version_dir)
    {
        return None;
    }
    Some(serving_error(
        ModelServeErrorCode::DeviceUnavailable,
        "selected llama.cpp profile requires GPU offload, but the active llama.cpp runtime is CPU-only; install a GPU-capable llama.cpp runtime build such as the Vulkan or ROCm archive, or choose a CPU profile",
        request,
    ))
}

fn llama_cpp_request_needs_gpu_runtime(request: &ServeModelRequest) -> bool {
    matches!(
        request.config.device_mode,
        RuntimeDeviceMode::Gpu | RuntimeDeviceMode::Hybrid | RuntimeDeviceMode::SpecificDevice
    ) || request.config.gpu_layers.is_some_and(|layers| layers != 0)
        || request
            .config
            .tensor_split
            .as_ref()
            .is_some_and(|split| !split.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pumas_library::models::{
        ModelServingConfig, RuntimeDeviceMode, RuntimeProfileId, RuntimeProviderId,
    };

    #[test]
    fn provider_request_model_id_uses_provider_behavior_policy() {
        let request = ServeModelRequest {
            model_id: "llm/qwen/model-gguf".to_string(),
            config: ModelServingConfig {
                provider: RuntimeProviderId::LlamaCpp,
                profile_id: RuntimeProfileId::parse("llama-router").unwrap(),
                device_mode: RuntimeDeviceMode::Gpu,
                device_id: None,
                gpu_layers: None,
                tensor_split: None,
                cpu_moe_layers: None,
                context_size: Some(8192),
                parallel_requests: None,
                keep_loaded: true,
                model_alias: Some("qwen-gpu".to_string()),
            },
        };
        let registry = ProviderRegistry::builtin();

        assert_eq!(
            provider_request_model_id(&request, &registry),
            "llm/qwen/model-gguf"
        );
    }

    #[test]
    fn llama_cpp_runtime_support_error_rejects_gpu_profile_on_cpu_only_runtime() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        std::fs::write(temp_dir.path().join("libggml-cpu-alderlake.so"), b"cpu").unwrap();
        let request = ServeModelRequest {
            model_id: "models/example.gguf".to_string(),
            config: ModelServingConfig {
                provider: RuntimeProviderId::LlamaCpp,
                profile_id: RuntimeProfileId::parse("llama-gpu").unwrap(),
                device_mode: RuntimeDeviceMode::Gpu,
                device_id: None,
                gpu_layers: Some(-1),
                tensor_split: None,
                cpu_moe_layers: None,
                context_size: None,
                parallel_requests: None,
                keep_loaded: true,
                model_alias: None,
            },
        };

        let error = llama_cpp_runtime_support_error(temp_dir.path(), &request).unwrap();

        assert_eq!(error.code, ModelServeErrorCode::DeviceUnavailable);
        assert!(error.message.contains("CPU-only"));
    }

    #[test]
    fn llama_cpp_runtime_support_error_allows_cpu_profile_on_cpu_runtime() {
        let temp_dir = tempfile::TempDir::new().unwrap();
        std::fs::write(temp_dir.path().join("libggml-cpu-alderlake.so"), b"cpu").unwrap();
        let request = ServeModelRequest {
            model_id: "models/example.gguf".to_string(),
            config: ModelServingConfig {
                provider: RuntimeProviderId::LlamaCpp,
                profile_id: RuntimeProfileId::parse("llama-cpu").unwrap(),
                device_mode: RuntimeDeviceMode::Cpu,
                device_id: None,
                gpu_layers: Some(0),
                tensor_split: None,
                cpu_moe_layers: None,
                context_size: None,
                parallel_requests: None,
                keep_loaded: true,
                model_alias: None,
            },
        };

        assert!(llama_cpp_runtime_support_error(temp_dir.path(), &request).is_none());
    }
}
