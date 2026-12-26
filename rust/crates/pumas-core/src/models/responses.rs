//! API response types matching the frontend TypeScript interfaces.

use super::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Base response with success flag.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct BaseResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl BaseResponse {
    /// Create a successful base response with no error.
    pub fn success() -> Self {
        Self {
            success: true,
            error: None,
        }
    }

    /// Create a failed base response with the given error message.
    pub fn error(message: impl Into<String>) -> Self {
        Self {
            success: false,
            error: Some(message.into()),
        }
    }
}

/// Disk space response.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct DiskSpaceResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub total: u64,
    pub used: u64,
    pub free: u64,
    pub percent: f32,
}

/// CPU resources.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct CpuResources {
    pub usage: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temp: Option<f32>,
}

/// GPU resources.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct GpuResources {
    pub usage: f32,
    pub memory: u64,
    pub memory_total: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temp: Option<f32>,
}

/// RAM resources.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct RamResources {
    pub usage: f32,
    pub total: u64,
}

/// Disk resources.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct DiskResources {
    pub usage: f32,
    pub total: u64,
    pub free: u64,
}

/// System resources container.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct SystemResources {
    pub cpu: CpuResources,
    pub gpu: GpuResources,
    pub ram: RamResources,
    pub disk: DiskResources,
}

/// System resources response.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct SystemResourcesResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub resources: SystemResources,
}

/// App-specific resource usage.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct AppResourceUsage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_memory: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ram_memory: Option<u64>,
}

/// App resources container.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct AppResources {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ollama: Option<AppResourceUsage>,
}

/// Status response.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct StatusResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub version: String,
    pub message: String,
    pub ollama_running: bool,
    pub torch_running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_launch_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_launch_log: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_resources: Option<AppResources>,
    /// Degraded-subsystem reasons the user should see, for example disabled
    /// downloads. The app is usable; these explain what is unavailable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notices: Vec<String>,
}

/// Models response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelsResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub models: HashMap<String, ModelData>,
}

/// Search HF models response.
///
/// Note: Not FFI-compatible due to HuggingFaceModel containing HashMap.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHfModelsResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub models: Vec<HuggingFaceModel>,
}

/// Model download response.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ModelDownloadResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_path: Option<String>,
}

/// FTS search response.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FtsSearchResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub models: Vec<FtsSearchModel>,
    pub total_count: u32,
    pub query_time_ms: u64,
    pub query: String,
}

/// Import batch response.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ImportBatchResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub imported: u32,
    pub failed: u32,
    pub results: Vec<ModelImportResult>,
}

/// Embedded metadata payload for model detail surfaces.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub struct EmbeddedMetadataResponse {
    pub file_type: String,
    pub metadata: serde_json::Value,
}

/// Detailed metadata response for a single library model.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub struct LibraryModelMetadataResponse {
    pub success: bool,
    pub model_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stored_metadata: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_metadata: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub embedded_metadata: Option<EmbeddedMetadataResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub primary_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub component_manifest: Option<Vec<BundleComponentManifestEntry>>,
}

/// Response after updating model notes.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct UpdateModelNotesResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub model_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

/// Network status response.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub struct NetworkStatusResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub total_requests: u64,
    pub successful_requests: u64,
    pub failed_requests: u64,
    pub circuit_breaker_rejections: u64,
    pub retries: u64,
    pub success_rate: f64,
    pub circuit_states: HashMap<String, String>,
    pub is_offline: bool,
}

/// Library status response.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct LibraryStatusResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub indexing: bool,
    pub deep_scan_in_progress: bool,
    pub model_count: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_lookups: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deep_scan_progress: Option<DeepScanProgress>,
}

/// Backend-owned status/resource telemetry snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub struct StatusTelemetrySnapshot {
    pub cursor: String,
    pub revision: u64,
    pub sampled_at: String,
    pub source_state: String,
    pub status: StatusResponse,
    pub resources: SystemResources,
    pub network: NetworkStatusResponse,
    pub library: LibraryStatusResponse,
    pub model_library_loaded: bool,
}

/// Status/resource telemetry notification delivered to local GUI clients.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub struct StatusTelemetryUpdateNotification {
    pub cursor: String,
    pub snapshot: StatusTelemetrySnapshot,
    pub stale_cursor: bool,
    pub snapshot_required: bool,
}

/// File type validation response.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct FileTypeValidationResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub valid: bool,
    pub detected_type: String,
}

/// Deep scan progress.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct DeepScanProgress {
    pub current: u32,
    pub total: u32,
    pub stage: String,
}

/// Link health status.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum HealthStatus {
    Healthy,
    Warnings,
    Errors,
}

/// Link type.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum LinkType {
    Symlink,
    Hardlink,
    Copy,
}

/// Broken link information.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct BrokenLinkInfo {
    pub link_id: i64,
    pub target_path: String,
    pub expected_source: String,
    pub model_id: String,
    pub reason: String,
}

/// Link health response.
///
/// Note: Not FFI-compatible due to `usize` fields. Use wrapper types in pumas-uniffi.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct LinkHealthResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub status: String,
    pub total_links: usize,
    pub healthy_links: usize,
    pub broken_links: Vec<String>,
    pub orphaned_links: Vec<String>,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
}

/// Clean broken links response.
///
/// Note: Not FFI-compatible due to `usize` fields.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub struct CleanBrokenLinksResponse {
    pub success: bool,
    /// Links that are gone.
    pub cleaned: usize,
    /// Links whose file could not be removed. They stay listed as broken.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left: Vec<LinkLeftInPlace>,
}

/// A broken link that a cleanup could not remove, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct LinkLeftInPlace {
    pub path: String,
    pub reason: String,
}

/// Link information for a model.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct LinkInfo {
    pub source: String,
    pub target: String,
    pub link_type: String,
    pub app_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_version: Option<String>,
    pub created_at: String,
}

/// Links for model response.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct LinksForModelResponse {
    pub success: bool,
    pub links: Vec<LinkInfo>,
}

/// Delete model response.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct DeleteModelResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Response for getting excluded model IDs.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub struct LinkExclusionsResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub excluded_model_ids: Vec<String>,
}

/// Shortcut state.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ShortcutState {
    pub menu: bool,
    pub desktop: bool,
    pub tag: String,
}

/// Launcher version response.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct LauncherVersionResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub version: String,
    pub branch: String,
    pub is_git_repo: bool,
}

/// Check launcher updates response.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct CheckLauncherUpdatesResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub has_update: bool,
    pub current_commit: String,
    pub latest_commit: String,
    pub commits_behind: u32,
    pub commits: Vec<CommitInfo>,
}

/// Commit information.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct CommitInfo {
    pub hash: String,
    pub message: String,
    pub author: String,
    pub date: String,
}

/// Launch response.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct LaunchResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ready: Option<bool>,
}

/// Sandbox type.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum SandboxType {
    Flatpak,
    Snap,
    Docker,
    Appimage,
    None,
    Unknown,
}

/// Sandbox info response.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct SandboxInfoResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub is_sandboxed: bool,
    pub sandbox_type: SandboxType,
    pub limitations: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_base_response() {
        let success = BaseResponse::success();
        assert!(success.success);
        assert!(success.error.is_none());

        let error = BaseResponse::error("Something went wrong");
        assert!(!error.success);
        assert_eq!(error.error, Some("Something went wrong".into()));
    }

    #[test]
    fn test_status_response_serialization() {
        let response = StatusResponse {
            success: true,
            error: None,
            version: "v1.0.0".into(),
            message: "Ready".into(),
            ollama_running: false,
            torch_running: false,
            last_launch_error: None,
            last_launch_log: None,
            app_resources: None,
            notices: Vec::new(),
        };

        let json = serde_json::to_string(&response).unwrap();
        assert!(json.contains("\"success\":true"));
        assert!(json.contains("\"message\":\"Ready\""));
    }
}
