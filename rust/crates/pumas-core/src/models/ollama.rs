//! Ollama model listings, as Ollama reports them and as Pumas relays them.
//!
//! The app manager's Ollama client deserializes these from Ollama's HTTP API;
//! the RPC server serializes the same values to its callers.

use serde::{Deserialize, Serialize};

/// A model registered in Ollama, as returned by `GET /api/tags`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct OllamaModel {
    pub name: String,
    pub size: u64,
    pub digest: String,
    pub modified_at: String,
}

/// A model currently loaded in Ollama memory, as returned by `GET /api/ps`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct OllamaRunningModel {
    pub name: String,
    pub size: u64,
    pub digest: String,
    #[serde(default)]
    pub size_vram: u64,
    pub expires_at: String,
}
