//! Runtime provider behavior contracts and built-in provider registry.

use std::{collections::HashMap, path::Path};

use serde::{Deserialize, Serialize};

pub mod openai_server;
pub mod output_parsers;
pub mod preset_options;

use crate::models::{
    RuntimeDeviceMode, RuntimeManagementMode, RuntimeProviderId, RuntimeProviderMode,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ExecutableArtifactFormat {
    Safetensors,
    Gguf,
    Onnx,
    Basalt,
}

impl ExecutableArtifactFormat {
    pub fn from_extension(extension: &str) -> Option<Self> {
        match extension.to_ascii_lowercase().as_str() {
            "safetensors" => Some(Self::Safetensors),
            "gguf" => Some(Self::Gguf),
            "onnx" => Some(Self::Onnx),
            "basalt" => Some(Self::Basalt),
            _ => None,
        }
    }

    pub fn from_path(path: &Path) -> Option<Self> {
        path.extension()
            .and_then(|extension| extension.to_str())
            .and_then(Self::from_extension)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ServingTask {
    ImageGeneration,
    ImageToText,
    Chat,
    Completion,
    Embedding,
    Reranking,
    /// Native decision models (llama.cpp `/v1/systemone`).
    Decision,
    /// Image-to-3D generation into the artifact store (ADR 0010).
    MeshGeneration,
    /// Text- or image-to-video generation into the artifact store (ADR 0010).
    VideoGeneration,
    /// Speech synthesis (`speech_generation`).
    SpeechGeneration,
    /// Speech recognition (`audio_transcription`).
    SpeechRecognition,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenAiGatewayEndpoint {
    ImagesGenerations,
    Models,
    ChatCompletions,
    Completions,
    Embeddings,
    /// llama.cpp's TypeSafe-compatible decision API, `/v1/systemone`.
    SystemOne,
    /// Jina/Cohere-style document reranking, `/v1/rerank`.
    Rerank,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderLaunchKind {
    BinaryProcess,
    InProcessRuntime,
    ExternalOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderBinaryLaunchTarget {
    TorchServe,
    OllamaServe,
    LlamaCppRouter,
    LlamaCppDedicated,
    /// The ONNX host process (`pumas-rpc --onnx-host`) of an ONNX Runtime profile.
    OnnxHost,
    BasaltServe,
    /// trellis.cpp's `trellis-server` for one model's weights.
    TrellisServe,
    /// stable-diffusion.cpp's `sd-server` for one model's components.
    SdServe,
    /// Strata's API server and engine for one model.
    StrataServe,
    /// An upstream OpenAI-compatible Python server for one model, run from
    /// its managed environment as its plugin's manifest declares (Tier 1:
    /// vLLM, SGLang).
    OpenAiServer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderInProcessRuntimeTarget {
    OnnxRuntime,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "value")]
pub enum ProviderManagedLaunchTarget {
    BinaryProcess(ProviderBinaryLaunchTarget),
    InProcessRuntime(ProviderInProcessRuntimeTarget),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ProviderManagedLaunchStrategy {
    pub provider_mode: RuntimeProviderMode,
    pub target: ProviderManagedLaunchTarget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderModelIdPolicy {
    GatewayAlias,
    LibraryModelId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderGatewayAliasPolicy {
    OllamaModelName,
    LibraryModelId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderServingAdapterKind {
    TorchRuntime,
    OllamaProviderApi,
    LlamaCppRuntime,
    OnnxRuntime,
    BasaltRuntime,
    TrellisCppRuntime,
    SdCppRuntime,
    StrataRuntime,
    /// The generic Tier 1 adapter: an upstream OpenAI-compatible server
    /// launched, probed and routed from its manifest's declaration.
    OpenAiCompatible,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderServingPlacementPolicy {
    ProfileOnly,
    LlamaCppRuntime,
    BasaltDedicated,
    /// The profile's placement, plus a per-model context size that the
    /// runtime itself checks (Strata).
    ContextOnly,
}

/// A field of a serve request that may differ from the selected runtime
/// profile. Fields not listed for a mode must be left unset (or Auto for the
/// device mode); serving validation refuses them with `unsupported_placement`.
/// Ordered by declaration, the canonical order descriptors list them in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ServingRequestControl {
    DeviceMode,
    DeviceId,
    GpuLayers,
    TensorSplit,
    ContextSize,
    /// Layers whose mixture-of-experts expert weights stay in system memory.
    CpuMoeLayers,
    /// Requests the runtime serves at once for the model (its slots).
    ParallelRequests,
}

impl ProviderServingPlacementPolicy {
    /// Request fields a serve request may set for a profile in `provider_mode`.
    /// `serving::placement` enforces the same table.
    pub fn request_controls(
        self,
        provider_mode: RuntimeProviderMode,
    ) -> Vec<ServingRequestControl> {
        match (self, provider_mode) {
            (Self::LlamaCppRuntime, RuntimeProviderMode::LlamaCppDedicated) => vec![
                ServingRequestControl::DeviceMode,
                ServingRequestControl::DeviceId,
                ServingRequestControl::GpuLayers,
                ServingRequestControl::TensorSplit,
                ServingRequestControl::ContextSize,
                ServingRequestControl::CpuMoeLayers,
                ServingRequestControl::ParallelRequests,
            ],
            (Self::LlamaCppRuntime, _) => vec![ServingRequestControl::ContextSize],
            // Basalt serves one model per process; only the context size may
            // differ from the profile (serving::placement checks its range).
            (Self::BasaltDedicated, _) => vec![ServingRequestControl::ContextSize],
            (Self::ContextOnly, _) => vec![ServingRequestControl::ContextSize],
            (Self::ProfileOnly, _) => Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderUnloadBehavior {
    TorchSlot,
    ProviderApi,
    RouterPreset,
    SessionManager,
    /// Unloading stops the profile's dedicated process.
    DedicatedProcess,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ProviderBehavior {
    pub provider: RuntimeProviderId,
    /// The runtime's own name as people know it, such as `llama.cpp` or
    /// `ONNX Runtime`; the gateway reports it as the engine behind a model.
    /// Empty when a behaviour does not declare one.
    #[serde(default)]
    pub display_name: String,
    pub provider_modes: Vec<RuntimeProviderMode>,
    pub device_modes: Vec<RuntimeDeviceMode>,
    pub local_artifact_formats: Vec<ExecutableArtifactFormat>,
    pub serving_tasks: Vec<ServingTask>,
    pub openai_endpoints: Vec<OpenAiGatewayEndpoint>,
    pub launch_kinds: Vec<ProviderLaunchKind>,
    pub managed_launch_strategies: Vec<ProviderManagedLaunchStrategy>,
    pub managed_runtime_app_id: String,
    pub managed_runtime_uninitialized_message: String,
    pub managed_runtime_no_active_version_message: String,
    pub managed_runtime_path_segment: String,
    pub managed_runtime_base_port: u16,
    pub provider_model_id_policy: ProviderModelIdPolicy,
    pub gateway_alias_policy: ProviderGatewayAliasPolicy,
    pub serving_adapter_kind: ProviderServingAdapterKind,
    pub serving_placement_policy: ProviderServingPlacementPolicy,
    pub unload_behavior: ProviderUnloadBehavior,
    pub supports_managed_profiles: bool,
    pub supports_external_profiles: bool,
    pub supports_model_catalog: bool,
    pub supports_dedicated_model_processes: bool,
    pub supports_launch_on_serve: bool,
    pub supports_default_profile_fallback: bool,
    /// The runtime keeps prepared copies of a model's files outside the
    /// library (its manifest's `prepared_files` adapter part), which
    /// `get_model_prepared_files` lists and `remove_model_prepared_files`
    /// removes.
    #[serde(default)]
    pub keeps_prepared_files: bool,
    /// Launch options the runtime's manifest declares for its managed
    /// presets (`placement.presetOptions`). Only manifests declare them; the
    /// hand-written constructors declare none.
    #[serde(default)]
    pub preset_options: Vec<preset_options::PresetOption>,
    /// The upstream Python server a Tier 1 plugin runs, its launch and its
    /// install builds (`worker.launch` and `release.builds`). Only
    /// manifests declare it.
    #[serde(default)]
    pub openai_server: Option<openai_server::OpenAiServerSpec>,
}

impl ProviderBehavior {
    pub fn ollama() -> Self {
        Self {
            provider: RuntimeProviderId::Ollama,
            display_name: "Ollama".to_string(),
            provider_modes: vec![RuntimeProviderMode::OllamaServe],
            device_modes: vec![
                RuntimeDeviceMode::Auto,
                RuntimeDeviceMode::Cpu,
                RuntimeDeviceMode::Gpu,
                RuntimeDeviceMode::Hybrid,
            ],
            local_artifact_formats: vec![ExecutableArtifactFormat::Gguf],
            serving_tasks: vec![
                ServingTask::Chat,
                ServingTask::Completion,
                ServingTask::Embedding,
            ],
            openai_endpoints: vec![
                OpenAiGatewayEndpoint::Models,
                OpenAiGatewayEndpoint::ChatCompletions,
                OpenAiGatewayEndpoint::Completions,
                OpenAiGatewayEndpoint::Embeddings,
            ],
            launch_kinds: vec![
                ProviderLaunchKind::BinaryProcess,
                ProviderLaunchKind::ExternalOnly,
            ],
            managed_launch_strategies: vec![ProviderManagedLaunchStrategy {
                provider_mode: RuntimeProviderMode::OllamaServe,
                target: ProviderManagedLaunchTarget::BinaryProcess(
                    ProviderBinaryLaunchTarget::OllamaServe,
                ),
            }],
            managed_runtime_app_id: "ollama".to_string(),
            managed_runtime_uninitialized_message: "Version manager not initialized for ollama"
                .to_string(),
            managed_runtime_no_active_version_message: "No active Ollama version set".to_string(),
            managed_runtime_path_segment: "ollama".to_string(),
            managed_runtime_base_port: 11_434,
            provider_model_id_policy: ProviderModelIdPolicy::GatewayAlias,
            gateway_alias_policy: ProviderGatewayAliasPolicy::OllamaModelName,
            serving_adapter_kind: ProviderServingAdapterKind::OllamaProviderApi,
            serving_placement_policy: ProviderServingPlacementPolicy::ProfileOnly,
            unload_behavior: ProviderUnloadBehavior::ProviderApi,
            supports_managed_profiles: true,
            supports_external_profiles: true,
            supports_model_catalog: false,
            supports_dedicated_model_processes: false,
            supports_launch_on_serve: false,
            supports_default_profile_fallback: true,
            keeps_prepared_files: false,
            preset_options: Vec::new(),
            openai_server: None,
        }
    }

    pub fn llama_cpp() -> Self {
        Self {
            provider: RuntimeProviderId::LlamaCpp,
            display_name: "llama.cpp".to_string(),
            provider_modes: vec![
                RuntimeProviderMode::LlamaCppRouter,
                RuntimeProviderMode::LlamaCppDedicated,
            ],
            device_modes: vec![
                RuntimeDeviceMode::Auto,
                RuntimeDeviceMode::Cpu,
                RuntimeDeviceMode::Gpu,
                RuntimeDeviceMode::SpecificDevice,
            ],
            local_artifact_formats: vec![ExecutableArtifactFormat::Gguf],
            serving_tasks: vec![
                ServingTask::Chat,
                ServingTask::Completion,
                ServingTask::Embedding,
                ServingTask::Reranking,
                ServingTask::ImageToText,
                ServingTask::Decision,
                ServingTask::SpeechGeneration,
                ServingTask::SpeechRecognition,
            ],
            openai_endpoints: vec![
                OpenAiGatewayEndpoint::Models,
                OpenAiGatewayEndpoint::ChatCompletions,
                OpenAiGatewayEndpoint::Completions,
                OpenAiGatewayEndpoint::Embeddings,
                OpenAiGatewayEndpoint::SystemOne,
                OpenAiGatewayEndpoint::Rerank,
            ],
            launch_kinds: vec![
                ProviderLaunchKind::BinaryProcess,
                ProviderLaunchKind::ExternalOnly,
            ],
            managed_launch_strategies: vec![
                ProviderManagedLaunchStrategy {
                    provider_mode: RuntimeProviderMode::LlamaCppRouter,
                    target: ProviderManagedLaunchTarget::BinaryProcess(
                        ProviderBinaryLaunchTarget::LlamaCppRouter,
                    ),
                },
                ProviderManagedLaunchStrategy {
                    provider_mode: RuntimeProviderMode::LlamaCppDedicated,
                    target: ProviderManagedLaunchTarget::BinaryProcess(
                        ProviderBinaryLaunchTarget::LlamaCppDedicated,
                    ),
                },
            ],
            managed_runtime_app_id: "llama-cpp".to_string(),
            managed_runtime_uninitialized_message:
                "Version manager not initialized for llama.cpp".to_string(),
            managed_runtime_no_active_version_message: "No active llama.cpp version set. Open the llama.cpp app page, install a runtime version, and set it active.".to_string(),
            managed_runtime_path_segment: "llama-cpp".to_string(),
            managed_runtime_base_port: 18_080,
            provider_model_id_policy: ProviderModelIdPolicy::LibraryModelId,
            gateway_alias_policy: ProviderGatewayAliasPolicy::LibraryModelId,
            serving_adapter_kind: ProviderServingAdapterKind::LlamaCppRuntime,
            serving_placement_policy: ProviderServingPlacementPolicy::LlamaCppRuntime,
            unload_behavior: ProviderUnloadBehavior::RouterPreset,
            supports_managed_profiles: true,
            supports_external_profiles: true,
            supports_model_catalog: true,
            supports_dedicated_model_processes: true,
            supports_launch_on_serve: true,
            supports_default_profile_fallback: true,
            keeps_prepared_files: false,
            preset_options: Vec::new(),
            openai_server: None,
        }
    }

    pub fn onnx_runtime() -> Self {
        Self {
            provider: RuntimeProviderId::OnnxRuntime,
            display_name: "ONNX Runtime".to_string(),
            provider_modes: vec![RuntimeProviderMode::OnnxServe],
            device_modes: vec![
                RuntimeDeviceMode::Auto,
                RuntimeDeviceMode::Cpu,
                RuntimeDeviceMode::Gpu,
            ],
            local_artifact_formats: vec![ExecutableArtifactFormat::Onnx],
            serving_tasks: vec![ServingTask::Embedding, ServingTask::Reranking],
            openai_endpoints: vec![
                OpenAiGatewayEndpoint::Models,
                OpenAiGatewayEndpoint::Embeddings,
                OpenAiGatewayEndpoint::Rerank,
            ],
            launch_kinds: vec![ProviderLaunchKind::BinaryProcess],
            managed_launch_strategies: vec![ProviderManagedLaunchStrategy {
                provider_mode: RuntimeProviderMode::OnnxServe,
                target: ProviderManagedLaunchTarget::BinaryProcess(
                    ProviderBinaryLaunchTarget::OnnxHost,
                ),
            }],
            managed_runtime_app_id: "onnx-runtime".to_string(),
            managed_runtime_uninitialized_message:
                "Version manager not initialized for ONNX Runtime".to_string(),
            managed_runtime_no_active_version_message:
                "No ONNX Runtime version is installed and active; install one from the ONNX Runtime versions".to_string(),
            managed_runtime_path_segment: "onnx-runtime".to_string(),
            managed_runtime_base_port: 19_080,
            provider_model_id_policy: ProviderModelIdPolicy::LibraryModelId,
            gateway_alias_policy: ProviderGatewayAliasPolicy::LibraryModelId,
            serving_adapter_kind: ProviderServingAdapterKind::OnnxRuntime,
            serving_placement_policy: ProviderServingPlacementPolicy::ProfileOnly,
            unload_behavior: ProviderUnloadBehavior::SessionManager,
            supports_managed_profiles: true,
            supports_external_profiles: false,
            supports_model_catalog: true,
            supports_dedicated_model_processes: false,
            supports_launch_on_serve: false,
            supports_default_profile_fallback: false,
            keeps_prepared_files: false,
            preset_options: Vec::new(),
            openai_server: None,
        }
    }

    pub fn basalt() -> Self {
        let app = crate::config::AppId::Basalt;
        Self {
            provider: RuntimeProviderId::Basalt,
            display_name: "Basalt".to_string(),
            provider_modes: vec![RuntimeProviderMode::BasaltServe],
            device_modes: vec![
                RuntimeDeviceMode::Auto,
                RuntimeDeviceMode::Gpu,
                RuntimeDeviceMode::SpecificDevice,
            ],
            local_artifact_formats: vec![ExecutableArtifactFormat::Basalt],
            serving_tasks: vec![ServingTask::Chat, ServingTask::ImageToText],
            openai_endpoints: vec![
                OpenAiGatewayEndpoint::Models,
                OpenAiGatewayEndpoint::ChatCompletions,
            ],
            launch_kinds: vec![ProviderLaunchKind::BinaryProcess],
            managed_launch_strategies: vec![ProviderManagedLaunchStrategy {
                provider_mode: RuntimeProviderMode::BasaltServe,
                target: ProviderManagedLaunchTarget::BinaryProcess(
                    ProviderBinaryLaunchTarget::BasaltServe,
                ),
            }],
            managed_runtime_app_id: app.as_str().into(),
            managed_runtime_uninitialized_message: "Basalt version manager is unavailable".into(),
            managed_runtime_no_active_version_message:
                "Install and activate a Basalt version first".into(),
            managed_runtime_path_segment: app.as_str().into(),
            managed_runtime_base_port: app.default_port(),
            provider_model_id_policy: ProviderModelIdPolicy::LibraryModelId,
            gateway_alias_policy: ProviderGatewayAliasPolicy::LibraryModelId,
            serving_adapter_kind: ProviderServingAdapterKind::BasaltRuntime,
            serving_placement_policy: ProviderServingPlacementPolicy::BasaltDedicated,
            unload_behavior: ProviderUnloadBehavior::DedicatedProcess,
            supports_managed_profiles: true,
            supports_external_profiles: false,
            supports_model_catalog: true,
            supports_dedicated_model_processes: true,
            supports_launch_on_serve: true,
            supports_default_profile_fallback: false,
            keeps_prepared_files: false,
            preset_options: Vec::new(),
            openai_server: None,
        }
    }

    pub fn torch() -> Self {
        Self {
            provider: RuntimeProviderId::Torch,
            display_name: "Torch".to_string(),
            provider_modes: vec![RuntimeProviderMode::TorchServe],
            // Every Torch build runs on the CPU. The RPC narrows this to what
            // the installed builds run, so a CPU-only build offers the CPU.
            device_modes: vec![
                RuntimeDeviceMode::Gpu,
                RuntimeDeviceMode::Hybrid,
                RuntimeDeviceMode::Cpu,
            ],
            local_artifact_formats: vec![ExecutableArtifactFormat::Safetensors],
            serving_tasks: vec![
                ServingTask::ImageGeneration,
                ServingTask::Embedding,
                ServingTask::Reranking,
                ServingTask::VideoGeneration,
                ServingTask::SpeechGeneration,
                ServingTask::SpeechRecognition,
            ],
            openai_endpoints: vec![
                OpenAiGatewayEndpoint::Models,
                OpenAiGatewayEndpoint::ImagesGenerations,
                OpenAiGatewayEndpoint::Embeddings,
                OpenAiGatewayEndpoint::Rerank,
            ],
            launch_kinds: vec![ProviderLaunchKind::BinaryProcess],
            managed_launch_strategies: vec![ProviderManagedLaunchStrategy {
                provider_mode: RuntimeProviderMode::TorchServe,
                target: ProviderManagedLaunchTarget::BinaryProcess(
                    ProviderBinaryLaunchTarget::TorchServe,
                ),
            }],
            managed_runtime_app_id: "torch".to_string(),
            managed_runtime_uninitialized_message: "Torch runtime manager is not initialized"
                .to_string(),
            managed_runtime_no_active_version_message:
                "Install and activate a qualified Torch runtime first".to_string(),
            managed_runtime_path_segment: "torch".to_string(),
            managed_runtime_base_port: 8400,
            provider_model_id_policy: ProviderModelIdPolicy::LibraryModelId,
            gateway_alias_policy: ProviderGatewayAliasPolicy::LibraryModelId,
            serving_adapter_kind: ProviderServingAdapterKind::TorchRuntime,
            serving_placement_policy: ProviderServingPlacementPolicy::ProfileOnly,
            unload_behavior: ProviderUnloadBehavior::TorchSlot,
            supports_managed_profiles: true,
            supports_external_profiles: false,
            supports_model_catalog: true,
            supports_dedicated_model_processes: false,
            supports_launch_on_serve: true,
            supports_default_profile_fallback: false,
            keeps_prepared_files: false,
            preset_options: Vec::new(),
            openai_server: None,
        }
    }

    /// trellis.cpp: one managed `trellis-server` per image-to-3D model,
    /// launched from an installed trellis.cpp release on the GPU.
    pub fn trellis_cpp() -> Self {
        Self {
            provider: RuntimeProviderId::TrellisCpp,
            display_name: "trellis.cpp".to_string(),
            provider_modes: vec![RuntimeProviderMode::TrellisServe],
            // The CPU path is not a supported serving mode: the server is
            // launched with `--require-gpu`.
            device_modes: vec![RuntimeDeviceMode::Gpu, RuntimeDeviceMode::SpecificDevice],
            local_artifact_formats: vec![ExecutableArtifactFormat::Gguf],
            serving_tasks: vec![ServingTask::MeshGeneration],
            openai_endpoints: vec![],
            launch_kinds: vec![ProviderLaunchKind::BinaryProcess],
            managed_launch_strategies: vec![ProviderManagedLaunchStrategy {
                provider_mode: RuntimeProviderMode::TrellisServe,
                target: ProviderManagedLaunchTarget::BinaryProcess(
                    ProviderBinaryLaunchTarget::TrellisServe,
                ),
            }],
            managed_runtime_app_id: "trellis-cpp".to_string(),
            managed_runtime_uninitialized_message:
                "Version manager not initialized for trellis.cpp".to_string(),
            managed_runtime_no_active_version_message:
                "No trellis.cpp version is installed and active; install one from the trellis.cpp versions".to_string(),
            managed_runtime_path_segment: "trellis-cpp".to_string(),
            managed_runtime_base_port: 20_080,
            provider_model_id_policy: ProviderModelIdPolicy::LibraryModelId,
            gateway_alias_policy: ProviderGatewayAliasPolicy::LibraryModelId,
            serving_adapter_kind: ProviderServingAdapterKind::TrellisCppRuntime,
            serving_placement_policy: ProviderServingPlacementPolicy::ProfileOnly,
            unload_behavior: ProviderUnloadBehavior::DedicatedProcess,
            supports_managed_profiles: true,
            supports_external_profiles: false,
            supports_model_catalog: false,
            supports_dedicated_model_processes: true,
            supports_launch_on_serve: true,
            supports_default_profile_fallback: false,
            keeps_prepared_files: false,
            preset_options: Vec::new(),
            openai_server: None,
        }
    }

    /// stable-diffusion.cpp: one managed `sd-server` per image or video model,
    /// launched from an installed release with the files the model declares
    /// for each of its runtime's component slots (ADR 0011).
    pub fn sd_cpp() -> Self {
        Self {
            provider: RuntimeProviderId::SdCpp,
            display_name: "stable-diffusion.cpp".to_string(),
            provider_modes: vec![RuntimeProviderMode::SdServe],
            device_modes: vec![
                RuntimeDeviceMode::Gpu,
                RuntimeDeviceMode::SpecificDevice,
                RuntimeDeviceMode::Cpu,
            ],
            local_artifact_formats: vec![
                ExecutableArtifactFormat::Gguf,
                ExecutableArtifactFormat::Safetensors,
            ],
            serving_tasks: vec![ServingTask::ImageGeneration, ServingTask::VideoGeneration],
            openai_endpoints: vec![],
            launch_kinds: vec![ProviderLaunchKind::BinaryProcess],
            managed_launch_strategies: vec![ProviderManagedLaunchStrategy {
                provider_mode: RuntimeProviderMode::SdServe,
                target: ProviderManagedLaunchTarget::BinaryProcess(
                    ProviderBinaryLaunchTarget::SdServe,
                ),
            }],
            managed_runtime_app_id: "sd-cpp".to_string(),
            managed_runtime_uninitialized_message:
                "Version manager not initialized for stable-diffusion.cpp".to_string(),
            managed_runtime_no_active_version_message:
                "No stable-diffusion.cpp version is installed and active; install one from the stable-diffusion.cpp versions".to_string(),
            managed_runtime_path_segment: "sd-cpp".to_string(),
            managed_runtime_base_port: 20_180,
            provider_model_id_policy: ProviderModelIdPolicy::LibraryModelId,
            gateway_alias_policy: ProviderGatewayAliasPolicy::LibraryModelId,
            serving_adapter_kind: ProviderServingAdapterKind::SdCppRuntime,
            serving_placement_policy: ProviderServingPlacementPolicy::ProfileOnly,
            unload_behavior: ProviderUnloadBehavior::DedicatedProcess,
            supports_managed_profiles: true,
            supports_external_profiles: false,
            supports_model_catalog: false,
            supports_dedicated_model_processes: true,
            supports_launch_on_serve: true,
            supports_default_profile_fallback: false,
            keeps_prepared_files: false,
            preset_options: Vec::new(),
            openai_server: None,
        }
    }

    /// Strata: one managed API server and engine per model, from an
    /// installed official release. The engine streams the experts it cannot
    /// keep in VRAM or RAM from the model files (ADR 0012).
    pub fn strata() -> Self {
        Self {
            provider: RuntimeProviderId::Strata,
            display_name: "Strata".to_string(),
            provider_modes: vec![RuntimeProviderMode::StrataServe],
            device_modes: vec![RuntimeDeviceMode::Gpu, RuntimeDeviceMode::SpecificDevice],
            local_artifact_formats: vec![ExecutableArtifactFormat::Gguf],
            serving_tasks: vec![ServingTask::Chat],
            openai_endpoints: vec![
                OpenAiGatewayEndpoint::Models,
                OpenAiGatewayEndpoint::ChatCompletions,
            ],
            launch_kinds: vec![ProviderLaunchKind::BinaryProcess],
            managed_launch_strategies: vec![ProviderManagedLaunchStrategy {
                provider_mode: RuntimeProviderMode::StrataServe,
                target: ProviderManagedLaunchTarget::BinaryProcess(
                    ProviderBinaryLaunchTarget::StrataServe,
                ),
            }],
            managed_runtime_app_id: "strata".to_string(),
            managed_runtime_uninitialized_message: "Version manager not initialized for Strata"
                .to_string(),
            managed_runtime_no_active_version_message:
                "No Strata version is installed and active; install one from the Strata versions"
                    .to_string(),
            managed_runtime_path_segment: "strata".to_string(),
            managed_runtime_base_port: 20_280,
            provider_model_id_policy: ProviderModelIdPolicy::LibraryModelId,
            gateway_alias_policy: ProviderGatewayAliasPolicy::LibraryModelId,
            serving_adapter_kind: ProviderServingAdapterKind::StrataRuntime,
            serving_placement_policy: ProviderServingPlacementPolicy::ContextOnly,
            unload_behavior: ProviderUnloadBehavior::DedicatedProcess,
            supports_managed_profiles: true,
            supports_external_profiles: false,
            supports_model_catalog: false,
            supports_dedicated_model_processes: true,
            supports_launch_on_serve: true,
            supports_default_profile_fallback: false,
            keeps_prepared_files: true,
            preset_options: Vec::new(),
            openai_server: None,
        }
    }

    pub fn supports_mode(&self, mode: RuntimeProviderMode) -> bool {
        self.provider_modes.contains(&mode)
    }

    pub fn supports_openai_endpoint(&self, endpoint: OpenAiGatewayEndpoint) -> bool {
        self.openai_endpoints.contains(&endpoint)
    }

    pub fn supports_artifact_format(&self, format: ExecutableArtifactFormat) -> bool {
        self.local_artifact_formats.contains(&format)
    }

    pub fn supports_serving_task(&self, task: ServingTask) -> bool {
        self.serving_tasks.contains(&task)
    }

    pub fn supports_launch_kind(&self, launch_kind: ProviderLaunchKind) -> bool {
        self.launch_kinds.contains(&launch_kind)
    }

    pub fn supports_management_mode(&self, management_mode: RuntimeManagementMode) -> bool {
        match management_mode {
            RuntimeManagementMode::Managed => {
                self.supports_launch_kind(ProviderLaunchKind::BinaryProcess)
                    || self.supports_launch_kind(ProviderLaunchKind::InProcessRuntime)
            }
            RuntimeManagementMode::External => {
                self.supports_launch_kind(ProviderLaunchKind::ExternalOnly)
            }
        }
    }

    pub fn managed_launch_target(
        &self,
        provider_mode: RuntimeProviderMode,
    ) -> Option<ProviderManagedLaunchTarget> {
        self.managed_launch_strategies
            .iter()
            .find(|strategy| strategy.provider_mode == provider_mode)
            .map(|strategy| strategy.target)
    }

    pub fn supports_launch_on_serve(&self, provider_mode: RuntimeProviderMode) -> bool {
        self.supports_launch_on_serve && self.supports_mode(provider_mode)
    }

    pub fn provider_request_model_id(
        &self,
        library_model_id: &str,
        gateway_alias: Option<&str>,
    ) -> String {
        match self.provider_model_id_policy {
            ProviderModelIdPolicy::GatewayAlias => gateway_alias
                .map(str::to_string)
                .unwrap_or_else(|| library_model_id.to_string()),
            ProviderModelIdPolicy::LibraryModelId => library_model_id.to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProviderRegistry {
    providers: HashMap<RuntimeProviderId, ProviderBehavior>,
    remote_provider_ids: Vec<String>,
}

impl ProviderRegistry {
    /// The providers the hand-written constructors describe.
    ///
    /// Deprecated (ADR 0014): the composition root projects its providers
    /// from the plugin registry (`plugins::ProviderProjection`); the shipped
    /// manifests are tested to project exactly these values. Kept as the
    /// default for library consumers until phase 5.
    pub fn builtin() -> Self {
        let mut behaviors = vec![
            ProviderBehavior::ollama(),
            ProviderBehavior::llama_cpp(),
            ProviderBehavior::onnx_runtime(),
            ProviderBehavior::torch(),
            ProviderBehavior::trellis_cpp(),
            ProviderBehavior::sd_cpp(),
            ProviderBehavior::strata(),
        ];
        if crate::basalt_distribution::available() {
            behaviors.push(ProviderBehavior::basalt());
        }
        Self::from_behaviors(behaviors)
    }

    pub fn from_behaviors(behaviors: impl IntoIterator<Item = ProviderBehavior>) -> Self {
        let providers = behaviors
            .into_iter()
            .map(|behavior| (behavior.provider, behavior))
            .collect();
        Self {
            providers,
            remote_provider_ids: Vec::new(),
        }
    }

    /// Reserves the ids of the remote providers (ADR 0018): the model ids
    /// that begin with one and `:` are theirs.
    pub fn with_remote_provider_ids(mut self, ids: impl IntoIterator<Item = String>) -> Self {
        self.remote_provider_ids = ids.into_iter().collect();
        self
    }

    /// The remote provider whose model ids `alias` looks like one of.
    pub fn remote_provider_of(&self, alias: &str) -> Option<&str> {
        let (provider, _) = alias.split_once(':')?;
        self.remote_provider_ids
            .iter()
            .map(String::as_str)
            .find(|id| id.eq_ignore_ascii_case(provider))
    }

    pub fn get(&self, provider: RuntimeProviderId) -> Option<&ProviderBehavior> {
        self.providers.get(&provider)
    }

    pub fn contains(&self, provider: RuntimeProviderId) -> bool {
        self.providers.contains_key(&provider)
    }

    pub fn providers(&self) -> Vec<&ProviderBehavior> {
        let mut providers = Vec::new();
        for provider in [
            RuntimeProviderId::Ollama,
            RuntimeProviderId::LlamaCpp,
            RuntimeProviderId::OnnxRuntime,
            RuntimeProviderId::Torch,
            RuntimeProviderId::TrellisCpp,
            RuntimeProviderId::SdCpp,
            RuntimeProviderId::Strata,
            RuntimeProviderId::Basalt,
            RuntimeProviderId::Vllm,
            RuntimeProviderId::Sglang,
        ] {
            if let Some(behavior) = self.providers.get(&provider) {
                providers.push(behavior);
            }
        }
        providers
    }
}

impl Default for ProviderRegistry {
    fn default() -> Self {
        Self::builtin()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_provider_behaviour_names_its_runtime() {
        let names: Vec<_> = [
            ProviderBehavior::ollama(),
            ProviderBehavior::llama_cpp(),
            ProviderBehavior::onnx_runtime(),
            ProviderBehavior::basalt(),
            ProviderBehavior::torch(),
            ProviderBehavior::trellis_cpp(),
            ProviderBehavior::strata(),
        ]
        .into_iter()
        .map(|behavior| behavior.display_name)
        .collect();
        assert_eq!(
            names,
            [
                "Ollama",
                "llama.cpp",
                "ONNX Runtime",
                "Basalt",
                "Torch",
                "trellis.cpp",
                "Strata"
            ]
        );
    }

    #[test]
    fn generation_work_is_declared_by_the_runtimes_that_execute_it() {
        use ServingTask::{SpeechGeneration, SpeechRecognition, VideoGeneration};
        let declares = |behavior: ProviderBehavior| {
            [VideoGeneration, SpeechGeneration, SpeechRecognition]
                .into_iter()
                .filter(|task| behavior.supports_serving_task(*task))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            declares(ProviderBehavior::torch()),
            [VideoGeneration, SpeechGeneration, SpeechRecognition]
        );
        assert_eq!(
            declares(ProviderBehavior::llama_cpp()),
            [SpeechGeneration, SpeechRecognition]
        );
        for behavior in [
            ProviderBehavior::ollama(),
            ProviderBehavior::onnx_runtime(),
            ProviderBehavior::basalt(),
            ProviderBehavior::trellis_cpp(),
            ProviderBehavior::strata(),
        ] {
            assert!(
                declares(behavior.clone()).is_empty(),
                "{:?}",
                behavior.provider
            );
        }
        // The names are additive, snake_case like the rest.
        assert_eq!(
            serde_json::to_value([VideoGeneration, SpeechGeneration, SpeechRecognition]).unwrap(),
            serde_json::json!([
                "video_generation",
                "speech_generation",
                "speech_recognition"
            ])
        );
    }

    #[test]
    fn builtin_registry_contains_existing_runtime_providers() {
        let registry = ProviderRegistry::builtin();

        assert!(registry.contains(RuntimeProviderId::Ollama));
        assert!(registry.contains(RuntimeProviderId::LlamaCpp));
        assert!(registry.contains(RuntimeProviderId::OnnxRuntime));
        assert!(registry.contains(RuntimeProviderId::Torch));
        assert!(registry.contains(RuntimeProviderId::TrellisCpp));
        assert!(registry.contains(RuntimeProviderId::SdCpp));
        assert!(registry.contains(RuntimeProviderId::Strata));
        assert_eq!(
            registry.contains(RuntimeProviderId::Basalt),
            crate::basalt_distribution::available()
        );
        assert_eq!(
            registry.providers().len(),
            7 + usize::from(crate::basalt_distribution::available())
        );
    }

    #[test]
    fn strata_behavior_is_a_managed_dedicated_chat_process_for_gguf_models() {
        let behavior = ProviderBehavior::strata();
        assert!(behavior.supports_mode(RuntimeProviderMode::StrataServe));
        assert!(behavior.supports_serving_task(ServingTask::Chat));
        assert!(behavior.supports_artifact_format(ExecutableArtifactFormat::Gguf));
        assert!(behavior.supports_openai_endpoint(OpenAiGatewayEndpoint::ChatCompletions));
        assert!(behavior.supports_launch_on_serve(RuntimeProviderMode::StrataServe));
        assert_eq!(behavior.managed_runtime_app_id, "strata");
        assert_eq!(
            behavior.unload_behavior,
            ProviderUnloadBehavior::DedicatedProcess
        );
    }

    #[test]
    fn sd_cpp_behavior_is_a_managed_dedicated_process_for_image_and_video() {
        let behavior = ProviderBehavior::sd_cpp();
        assert!(behavior.supports_mode(RuntimeProviderMode::SdServe));
        assert!(behavior.supports_serving_task(ServingTask::ImageGeneration));
        assert!(behavior.supports_serving_task(ServingTask::VideoGeneration));
        assert!(behavior.supports_artifact_format(ExecutableArtifactFormat::Gguf));
        assert!(behavior.supports_artifact_format(ExecutableArtifactFormat::Safetensors));
        assert!(behavior.openai_endpoints.is_empty());
        assert!(behavior.supports_launch_on_serve(RuntimeProviderMode::SdServe));
        assert_eq!(behavior.managed_runtime_app_id, "sd-cpp");
    }

    #[test]
    fn trellis_cpp_behavior_is_a_managed_dedicated_process_for_mesh_generation() {
        let behavior = ProviderBehavior::trellis_cpp();
        assert!(behavior.supports_mode(RuntimeProviderMode::TrellisServe));
        assert!(behavior.supports_serving_task(ServingTask::MeshGeneration));
        assert!(behavior.supports_artifact_format(ExecutableArtifactFormat::Gguf));
        assert!(behavior.openai_endpoints.is_empty());
        assert_eq!(
            behavior.managed_launch_target(RuntimeProviderMode::TrellisServe),
            Some(ProviderManagedLaunchTarget::BinaryProcess(
                ProviderBinaryLaunchTarget::TrellisServe
            ))
        );
        assert!(behavior.supports_management_mode(RuntimeManagementMode::Managed));
        assert!(!behavior.supports_management_mode(RuntimeManagementMode::External));
        assert!(behavior.supports_launch_on_serve(RuntimeProviderMode::TrellisServe));
        assert_eq!(behavior.managed_runtime_app_id, "trellis-cpp");
    }

    #[test]
    fn ollama_behavior_matches_existing_profile_surface() {
        let registry = ProviderRegistry::builtin();
        let behavior = registry.get(RuntimeProviderId::Ollama).unwrap();

        assert!(behavior.supports_mode(RuntimeProviderMode::OllamaServe));
        assert!(behavior.supports_openai_endpoint(OpenAiGatewayEndpoint::Models));
        assert!(behavior.supports_openai_endpoint(OpenAiGatewayEndpoint::ChatCompletions));
        assert!(behavior.supports_openai_endpoint(OpenAiGatewayEndpoint::Completions));
        assert!(behavior.supports_openai_endpoint(OpenAiGatewayEndpoint::Embeddings));
        assert_eq!(
            behavior.provider_model_id_policy,
            ProviderModelIdPolicy::GatewayAlias
        );
        assert_eq!(
            behavior.gateway_alias_policy,
            ProviderGatewayAliasPolicy::OllamaModelName
        );
        assert_eq!(
            behavior.serving_adapter_kind,
            ProviderServingAdapterKind::OllamaProviderApi
        );
        assert_eq!(
            behavior.serving_placement_policy,
            ProviderServingPlacementPolicy::ProfileOnly
        );
        assert_eq!(behavior.managed_runtime_app_id, "ollama");
        assert_eq!(
            behavior.managed_runtime_uninitialized_message,
            "Version manager not initialized for ollama"
        );
        assert_eq!(
            behavior.managed_runtime_no_active_version_message,
            "No active Ollama version set"
        );
        assert_eq!(behavior.managed_runtime_path_segment, "ollama");
        assert_eq!(behavior.managed_runtime_base_port, 11_434);
        assert!(behavior.supports_artifact_format(ExecutableArtifactFormat::Gguf));
        assert!(behavior.supports_managed_profiles);
        assert!(behavior.supports_external_profiles);
        assert!(!behavior.supports_launch_on_serve(RuntimeProviderMode::OllamaServe));
    }

    #[test]
    fn llama_cpp_behavior_matches_existing_profile_surface() {
        let registry = ProviderRegistry::builtin();
        let behavior = registry.get(RuntimeProviderId::LlamaCpp).unwrap();

        assert!(behavior.supports_mode(RuntimeProviderMode::LlamaCppRouter));
        assert!(behavior.supports_mode(RuntimeProviderMode::LlamaCppDedicated));
        assert!(behavior.supports_artifact_format(ExecutableArtifactFormat::Gguf));
        assert!(behavior.supports_serving_task(ServingTask::Embedding));
        assert!(behavior.supports_serving_task(ServingTask::Reranking));
        assert_eq!(
            behavior.provider_model_id_policy,
            ProviderModelIdPolicy::LibraryModelId
        );
        assert_eq!(
            behavior.gateway_alias_policy,
            ProviderGatewayAliasPolicy::LibraryModelId
        );
        assert_eq!(
            behavior.serving_adapter_kind,
            ProviderServingAdapterKind::LlamaCppRuntime
        );
        assert_eq!(
            behavior.serving_placement_policy,
            ProviderServingPlacementPolicy::LlamaCppRuntime
        );
        assert_eq!(
            behavior.unload_behavior,
            ProviderUnloadBehavior::RouterPreset
        );
        assert_eq!(behavior.managed_runtime_app_id, "llama-cpp");
        assert_eq!(
            behavior.managed_runtime_uninitialized_message,
            "Version manager not initialized for llama.cpp"
        );
        assert_eq!(
            behavior.managed_runtime_no_active_version_message,
            "No active llama.cpp version set. Open the llama.cpp app page, install a runtime version, and set it active."
        );
        assert_eq!(behavior.managed_runtime_path_segment, "llama-cpp");
        assert_eq!(behavior.managed_runtime_base_port, 18_080);
        assert!(behavior.supports_model_catalog);
        assert!(behavior.supports_dedicated_model_processes);
        assert!(behavior.supports_launch_on_serve(RuntimeProviderMode::LlamaCppRouter));
        assert!(behavior.supports_launch_on_serve(RuntimeProviderMode::LlamaCppDedicated));
        assert!(!behavior.supports_launch_on_serve(RuntimeProviderMode::OllamaServe));
    }

    #[test]
    fn onnx_runtime_behavior_declares_an_embedding_host_process_surface() {
        let registry = ProviderRegistry::builtin();
        let behavior = registry.get(RuntimeProviderId::OnnxRuntime).unwrap();

        assert!(behavior.supports_mode(RuntimeProviderMode::OnnxServe));
        assert!(behavior.supports_artifact_format(ExecutableArtifactFormat::Onnx));
        assert!(behavior.supports_serving_task(ServingTask::Embedding));
        assert!(behavior.supports_openai_endpoint(OpenAiGatewayEndpoint::Models));
        assert!(behavior.supports_openai_endpoint(OpenAiGatewayEndpoint::Embeddings));
        assert!(!behavior.supports_openai_endpoint(OpenAiGatewayEndpoint::ChatCompletions));
        assert!(behavior.supports_launch_kind(ProviderLaunchKind::BinaryProcess));
        assert!(!behavior.supports_launch_kind(ProviderLaunchKind::InProcessRuntime));
        assert_eq!(
            behavior.managed_launch_target(RuntimeProviderMode::OnnxServe),
            Some(ProviderManagedLaunchTarget::BinaryProcess(
                ProviderBinaryLaunchTarget::OnnxHost
            ))
        );
        assert!(behavior.device_modes.contains(&RuntimeDeviceMode::Gpu));
        assert_eq!(
            behavior.serving_adapter_kind,
            ProviderServingAdapterKind::OnnxRuntime
        );
        assert_eq!(
            behavior.unload_behavior,
            ProviderUnloadBehavior::SessionManager
        );
        assert!(behavior.supports_management_mode(RuntimeManagementMode::Managed));
        assert!(!behavior.supports_management_mode(RuntimeManagementMode::External));
        assert!(!behavior.supports_default_profile_fallback);
    }

    #[test]
    fn provider_behavior_serializes_contract_enums_as_snake_case() {
        let behavior = ProviderBehavior::llama_cpp();
        let serialized = serde_json::to_value(behavior).unwrap();

        assert_eq!(serialized["provider"], "llama_cpp");
        assert_eq!(serialized["provider_modes"][0], "llama_cpp_router");
        assert_eq!(serialized["local_artifact_formats"][0], "gguf");
        assert_eq!(serialized["openai_endpoints"][3], "embeddings");
        assert_eq!(serialized["launch_kinds"][0], "binary_process");
        assert_eq!(
            serialized["managed_launch_strategies"][0]["provider_mode"],
            "llama_cpp_router"
        );
        assert_eq!(
            serialized["managed_launch_strategies"][0]["target"]["kind"],
            "binary_process"
        );
        assert_eq!(
            serialized["managed_launch_strategies"][0]["target"]["value"],
            "llama_cpp_router"
        );
        assert_eq!(serialized["managed_runtime_app_id"], "llama-cpp");
        assert_eq!(
            serialized["managed_runtime_uninitialized_message"],
            "Version manager not initialized for llama.cpp"
        );
        assert_eq!(
            serialized["managed_runtime_no_active_version_message"],
            "No active llama.cpp version set. Open the llama.cpp app page, install a runtime version, and set it active."
        );
        assert_eq!(serialized["managed_runtime_path_segment"], "llama-cpp");
        assert_eq!(serialized["managed_runtime_base_port"], 18_080);
        assert_eq!(serialized["provider_model_id_policy"], "library_model_id");
        assert_eq!(serialized["gateway_alias_policy"], "library_model_id");
        assert_eq!(serialized["serving_adapter_kind"], "llama_cpp_runtime");
        assert_eq!(serialized["serving_placement_policy"], "llama_cpp_runtime");
        assert_eq!(serialized["unload_behavior"], "router_preset");
        assert_eq!(serialized["supports_launch_on_serve"], true);
        assert_eq!(serialized["supports_default_profile_fallback"], true);
    }

    #[test]
    fn provider_request_model_id_uses_declared_model_id_policy() {
        let ollama = ProviderBehavior::ollama();
        assert_eq!(
            ollama.provider_request_model_id("library/model.gguf", Some("gateway-alias")),
            "gateway-alias"
        );
        assert_eq!(
            ollama.provider_request_model_id("library/model.gguf", None),
            "library/model.gguf"
        );

        let llama_cpp = ProviderBehavior::llama_cpp();
        assert_eq!(
            llama_cpp.provider_request_model_id("library/model.gguf", Some("gateway-alias")),
            "library/model.gguf"
        );
    }

    #[test]
    fn executable_artifact_format_parses_supported_paths_once() {
        assert_eq!(
            ExecutableArtifactFormat::from_path(Path::new("/models/example.GGUF")),
            Some(ExecutableArtifactFormat::Gguf)
        );
        assert_eq!(
            ExecutableArtifactFormat::from_path(Path::new("/models/example.onnx")),
            Some(ExecutableArtifactFormat::Onnx)
        );
        assert_eq!(
            ExecutableArtifactFormat::from_path(Path::new("/models")),
            None
        );
    }

    #[test]
    fn provider_management_modes_derive_from_launch_kinds() {
        let mut behavior = ProviderBehavior::ollama();
        behavior.launch_kinds = vec![ProviderLaunchKind::ExternalOnly];

        assert!(!behavior.supports_management_mode(RuntimeManagementMode::Managed));
        assert!(behavior.supports_management_mode(RuntimeManagementMode::External));

        behavior.launch_kinds = vec![ProviderLaunchKind::InProcessRuntime];

        assert!(behavior.supports_management_mode(RuntimeManagementMode::Managed));
        assert!(!behavior.supports_management_mode(RuntimeManagementMode::External));
    }

    #[test]
    fn provider_managed_launch_target_maps_existing_modes() {
        let ollama = ProviderBehavior::ollama();
        assert_eq!(
            ollama.managed_launch_target(RuntimeProviderMode::OllamaServe),
            Some(ProviderManagedLaunchTarget::BinaryProcess(
                ProviderBinaryLaunchTarget::OllamaServe
            ))
        );

        let llama_cpp = ProviderBehavior::llama_cpp();
        assert_eq!(
            llama_cpp.managed_launch_target(RuntimeProviderMode::LlamaCppRouter),
            Some(ProviderManagedLaunchTarget::BinaryProcess(
                ProviderBinaryLaunchTarget::LlamaCppRouter
            ))
        );
        assert_eq!(
            llama_cpp.managed_launch_target(RuntimeProviderMode::LlamaCppDedicated),
            Some(ProviderManagedLaunchTarget::BinaryProcess(
                ProviderBinaryLaunchTarget::LlamaCppDedicated
            ))
        );
        assert_eq!(
            llama_cpp.managed_launch_target(RuntimeProviderMode::OllamaServe),
            None
        );
    }
}
