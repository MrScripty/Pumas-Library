//! Prepared files: the per-model copies a runtime derives from a library
//! model's files and keeps outside the library (such as Strata's prepared
//! folders), as `get_model_prepared_files` and `remove_model_prepared_files`
//! report them.

use serde::{Deserialize, Serialize};

use super::RuntimeProviderId;

/// What a preparation was made for, as far as its runtime records it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct PreparedFilesPlan {
    /// The runtime's name for the build it prepared, when it names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
    /// The context length the preparation planned memory for, when one was
    /// asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_size: Option<u32>,
}

/// One set of prepared files of a model: one runtime's copy for one device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct PreparedFileSet {
    /// The set's id within its runtime, passed back to remove it.
    pub set_id: String,
    pub provider: RuntimeProviderId,
    /// The runtime's own name, such as `Strata`.
    pub runtime_name: String,
    /// The device the set was prepared for, as the runtime numbers it;
    /// absent when the runtime chose the device itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// Bytes the set takes on disk.
    pub size_bytes: u64,
    /// Whether the runtime finished preparing the set. An unfinished set is
    /// what a preparation left when it failed or was stopped.
    pub finished: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<PreparedFilesPlan>,
    /// Why the set cannot be removed now, when it cannot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_use_reason: Option<String>,
}

/// `get_model_prepared_files`: every set of prepared files a runtime keeps
/// for one library model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ModelPreparedFilesResponse {
    pub model_id: String,
    pub sets: Vec<PreparedFileSet>,
    /// The sum of the sets' sizes.
    pub total_bytes: u64,
}

/// Why a set of prepared files was not removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PreparedFilesRefusalCode {
    /// The model has no set with that id.
    NotFound,
    /// A running or loading instance serves the model from the set.
    InUse,
    /// The runtime is preparing or loading the set now.
    Preparing,
}

/// A refusal and its reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct PreparedFilesRefusal {
    pub code: PreparedFilesRefusalCode,
    pub message: String,
}

/// `remove_model_prepared_files`: whether the set was removed, the bytes it
/// freed, or why it was not removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct RemovePreparedFilesResponse {
    pub model_id: String,
    pub set_id: String,
    pub removed: bool,
    /// Bytes the removal freed; 0 when nothing was removed.
    pub freed_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<PreparedFilesRefusal>,
}
