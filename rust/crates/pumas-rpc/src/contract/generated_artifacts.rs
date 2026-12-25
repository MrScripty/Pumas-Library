//! Generated artifacts as the desktop and `/v1/artifacts` report them
//! (ADR 0010).
//!
//! The store (`crate::artifacts`) sits behind `inference-plugins`; its wire
//! types live here, ungated, so the desktop contract export sees them.

use serde::{Deserialize, Serialize};

/// A published artifact as recorded in its manifest.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ArtifactRecord {
    pub id: String,
    pub media_type: String,
    pub bytes: u64,
    /// Lowercase hexadecimal SHA-256 of the bytes.
    pub sha256: String,
    /// The file name inside the artifact directory.
    pub file: String,
    /// Seconds since the Unix epoch when Pumas published it.
    pub created_unix: u64,
    /// What produced it (capability, model, generation facts).
    pub facts: serde_json::Value,
    /// Who made it, when it was not the owner: `endpoint_key:<key id>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<String>,
}

/// Where an active limit came from.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitSource {
    Setting,
    Default,
}

/// The limits as `GET /v1/artifacts` reports them. A limit that is not in
/// force has a null value and source and says why.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RetentionView {
    pub max_bytes: Option<u64>,
    pub max_bytes_source: Option<LimitSource>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_bytes_unavailable_reason: Option<String>,
    pub max_age_seconds: Option<u64>,
    pub max_age_source: Option<LimitSource>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_age_unavailable_reason: Option<String>,
}

/// Which limit removed an artifact.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvictionReason {
    Age,
    Size,
}

/// One eviction, as logged and recorded.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Eviction {
    pub id: String,
    pub media_type: String,
    pub bytes: u64,
    pub created_unix: u64,
    pub evicted_unix: u64,
    pub reason: EvictionReason,
}

/// Why a generated-artifact request was refused.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactRefusalCode {
    InvalidRequest,
    ArtifactNotFound,
    ArtifactStoreUnavailable,
}

/// A refusal and its reason.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
pub struct ArtifactRefusalError {
    pub code: ArtifactRefusalCode,
    pub message: String,
}

/// `{"error": {code, message}}`: the body of a refused `/v1/artifacts`
/// request and of a refused `list_generated_artifacts` or
/// `delete_generated_artifact` call.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
pub struct ArtifactRefusal {
    pub error: ArtifactRefusalError,
}

impl ArtifactRefusal {
    pub fn new(code: ArtifactRefusalCode, message: impl Into<String>) -> Self {
        Self {
            error: ArtifactRefusalError {
                code,
                message: message.into(),
            },
        }
    }
}

/// `GET /v1/artifacts`: every published artifact, newest first, with the
/// retention limits in force and the most recent evictions, newest first.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
pub struct ArtifactListing {
    pub artifacts: Vec<ArtifactRecord>,
    pub total_bytes: u64,
    pub retention: RetentionView,
    pub recent_evictions: Vec<Eviction>,
}

/// `list_generated_artifacts` (JSON-RPC, for the desktop): the listing, or
/// the refusal when the store cannot be read.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum GeneratedArtifactsReply {
    Listing(ArtifactListing),
    Refused(ArtifactRefusal),
}

/// `delete_generated_artifact` request.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteGeneratedArtifactParams {
    pub id: String,
}

/// `{"deleted": true}`: the artifact is gone.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
pub struct ArtifactDeleted {
    pub deleted: bool,
}

/// `delete_generated_artifact` (JSON-RPC, for the desktop) reply.
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum DeleteGeneratedArtifactReply {
    Deleted(ArtifactDeleted),
    Refused(ArtifactRefusal),
}
