//! Pumas App Manager - Inference runtime version management.
//!
//! This crate provides functionality for managing inference runtime versions.
//! It is designed for use
//! with the Pumas Library frontend and is separate from the core library
//! functionality.
//!
//! # Modules
//!
//! - `version_manager` - Install, manage, and launch application versions

pub mod api_proxy;
pub mod ollama_client;
mod provider_http;
pub mod release_binary;
pub mod source_build;
pub mod torch_client;
pub mod version_manager;

// Re-export commonly used types
pub use api_proxy::PluginApiProxy;
pub use ollama_client::{
    derive_ollama_name, OllamaClient, OllamaHttpClients, OllamaModel, RunningModel,
};
pub use torch_client::{
    ComputeDevice, DeviceInfo, ModelSlot, SlotState, TorchClient, TorchCompatibilityError,
    TorchHandshake, TorchHandshakeFailure, TorchImageError, TorchImageRequest, TorchImageResult,
    TorchImageSampling, TorchServerConfig, TorchServerStatus, GENERATION_CONNECT_TIMEOUT,
    SUPPORTED_TORCH_PROTOCOL, TORCH_IMAGE_GENERATION_CAPABILITY, TORCH_IMAGE_SAMPLING_CAPABILITY,
};
pub use version_manager::{
    ProgressUpdate, ReleaseSize, SizeBreakdown, SizeCalculator, TorchIdentityFailure,
    VersionManager,
};

// Re-export pumas-core types that are commonly needed with app manager
pub use pumas_library::config::AppId;
pub use pumas_library::error::{PumasError, Result};
