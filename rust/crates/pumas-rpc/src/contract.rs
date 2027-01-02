//! Transport-independent public RPC error projection.
//!
//! Internal errors may contain credentials, filesystem paths, URLs, process
//! details, or upstream response text. Transports must project them through
//! [`PublicError`] instead of serializing `Display` or `Debug` output.

use pumas_library::intent::{
    EnsureModelOutcome, EnsureModelRequest, GetEnsureStatusOutcome, ListModelDeclarationsOutcome,
    ModelEnsureRef, ModelRequirement, ObservedModelState, QueryModelsOutcome, ReleaseModelOutcome,
};
use pumas_library::model_library::VolumeRefusalCode;
use pumas_library::{
    conversion::{
        BackendStatus, ConversionDirection, ConversionProgress, ConversionRequest,
        ConversionSetupSnapshot, ConversionSetupStatus, ConversionStatus, QuantBackend,
        QuantOption,
    },
    model_library::{
        assess_download_recovery, DownloadLocationReport, DownloadRecoveryAssessment,
        DownloadRecoveryModelId, DownloadRecoveryTicket, DownloadRecoveryToken,
        DownloadRecoveryUnavailable, DownloadResolutionRequest,
    },
    models::{
        BaseResponse, CleanBrokenLinksResponse, DeleteModelResponse, DiskSpaceResponse,
        DownloadStatus, LibraryStatusResponse, LinkExclusionsResponse, LinkHealthResponse,
        LinkLeftInPlace, LinksForModelResponse, ModelDownloadProgress, NetworkStatusResponse,
        PartialDownloadAction, StatusResponse, StatusTelemetrySnapshot, SystemResourcesResponse,
    },
    DownloadRequest, HfAuthStatus, ModelRecord, PumasError, SystemCheckResult, UpdateApplyResult,
    UpdateCheckResult,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::Path;

// The closed wire remains available to report unsupported builds.
#[cfg_attr(not(feature = "s3"), allow(dead_code))]
mod s3;
pub(crate) use s3::*;
mod model_import;
pub(crate) use model_import::*;
// Wire types of plugin-gated handlers, ungated for the contract export.
#[cfg(any(feature = "inference-plugins", feature = "export-contract"))]
#[cfg_attr(not(feature = "inference-plugins"), allow(dead_code))]
mod desktop_runtime;
#[cfg(any(feature = "inference-plugins", feature = "export-contract"))]
pub(crate) use desktop_runtime::*;
#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
mod connectors;
#[cfg(any(feature = "inference-plugins", feature = "export-contract"))]
#[cfg_attr(not(feature = "inference-plugins"), allow(dead_code))]
pub(crate) mod generated_artifacts;
#[cfg(any(feature = "inference-plugins", feature = "export-contract"))]
#[cfg_attr(not(feature = "inference-plugins"), allow(dead_code))]
pub(crate) mod model_operations;
#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
pub(crate) use connectors::*;
#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
mod usage;
#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
pub(crate) use usage::*;
#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
mod access;
#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
pub(crate) use access::*;
#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
mod network_endpoint;
#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
pub(crate) use network_endpoint::*;
#[cfg(any(feature = "inference-plugins", feature = "export-contract"))]
mod request_scheduler;
#[cfg(any(feature = "inference-plugins", feature = "export-contract"))]
#[allow(unused_imports)]
pub(crate) use request_scheduler::*;
#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
mod connector_status;
#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[allow(unused_imports)]
pub(crate) use connector_status::*;
#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
mod remote_providers;
#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[allow(unused_imports)]
pub(crate) use remote_providers::*;
#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
mod runtime_installs;
#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
mod runtime_providers;
#[cfg_attr(not(feature = "s3"), allow(dead_code))]
mod s3_discovery;
mod s3_persisted;
#[cfg_attr(not(feature = "s3"), allow(dead_code))]
mod s3_prefix;
#[cfg_attr(not(feature = "s3"), allow(dead_code))]
mod s3_sources;
#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
mod torch_runtime;
#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
mod version_repair;
#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
pub(crate) use runtime_installs::*;
#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
pub(crate) use runtime_providers::*;
pub(crate) use s3_discovery::*;
pub(crate) use s3_persisted::*;
pub(crate) use s3_prefix::*;
pub(crate) use s3_sources::*;
#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
pub(crate) use torch_runtime::*;
#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
pub(crate) use version_repair::*;
mod model_library;
pub(crate) use model_library::*;
mod library_volumes;
pub(crate) use library_volumes::*;

const MAX_METHOD_BYTES: usize = 128;
const MAX_IDENTIFIER_BYTES: usize = 4 * 1024;
const MAX_CREDENTIAL_BYTES: usize = 4 * 1024;
const MAX_COLLECTION_ITEMS: usize = 512;
const MAX_METADATA_JSON_BYTES: usize = 1024 * 1024;
const MAX_JS_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

#[cfg(feature = "export-contract")]
mod export;
#[cfg(feature = "export-contract")]
pub(crate) use export::{desktop_contract_fixtures, desktop_contract_schema};

/// Stable public failure categories shared by RPC transports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) enum PublicErrorClass {
    InvalidRequest,
    NotFound,
    Conflict,
    Cancelled,
    Unavailable,
    OperationFailed,
    Internal,
}

impl PublicErrorClass {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid_request",
            Self::NotFound => "not_found",
            Self::Conflict => "conflict",
            Self::Cancelled => "cancelled",
            Self::Unavailable => "unavailable",
            Self::OperationFailed => "operation_failed",
            Self::Internal => "internal",
        }
    }
}

/// Error representation that leaves the process.
///
/// `code` and `class` are stable and are what callers branch on. `message`
/// explains the failure to a person: for library errors it is the actual
/// reason, prepared by [`crate::public_text::public_reason`] (credentials
/// redacted, home directory abbreviated, bounded); protocol errors keep a
/// fixed sentence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct PublicError {
    pub(crate) code: i32,
    pub(crate) class: PublicErrorClass,
    pub(crate) message: Cow<'static, str>,
}

impl PublicError {
    pub(crate) const fn parse_error() -> Self {
        Self {
            code: -32700,
            class: PublicErrorClass::InvalidRequest,
            message: Cow::Borrowed("The request body is not valid JSON."),
        }
    }

    pub(crate) const fn invalid_request() -> Self {
        Self {
            code: -32600,
            class: PublicErrorClass::InvalidRequest,
            message: Cow::Borrowed("The JSON-RPC request is invalid."),
        }
    }

    pub(crate) const fn method_not_found() -> Self {
        Self {
            code: -32601,
            class: PublicErrorClass::NotFound,
            message: Cow::Borrowed("The requested method is not supported."),
        }
    }

    pub(crate) const fn invalid_params() -> Self {
        Self {
            code: -32602,
            class: PublicErrorClass::InvalidRequest,
            message: Cow::Borrowed("Request parameters are invalid."),
        }
    }

    /// [`Self::invalid_params`] whose message says which parameter is wrong
    /// and why. `detail` passes through [`crate::public_text::public_reason`].
    pub(crate) fn invalid_params_because(detail: impl AsRef<str>) -> Self {
        Self {
            message: Cow::Owned(crate::public_text::public_reason(&format!(
                "Request parameters are invalid: {}",
                detail.as_ref()
            ))),
            ..Self::invalid_params()
        }
    }

    /// Typed-parameter decoding failure. Serde names the unknown, missing or
    /// mistyped field; caller-supplied string values are not echoed.
    pub(crate) fn invalid_params_from_serde(error: &serde_json::Error) -> Self {
        Self::invalid_params_because(without_string_values(&error.to_string()))
    }

    pub(crate) const fn internal() -> Self {
        Self {
            code: -32603,
            class: PublicErrorClass::Internal,
            message: Cow::Borrowed("The request could not be completed due to an internal error."),
        }
    }

    pub(crate) const fn unavailable() -> Self {
        Self {
            code: -32000,
            class: PublicErrorClass::Unavailable,
            message: Cow::Borrowed("A required operation is currently unavailable."),
        }
    }

    /// [`Self::unavailable`] whose message says what is unavailable and why.
    pub(crate) fn unavailable_because(reason: impl Into<Cow<'static, str>>) -> Self {
        Self {
            message: reason.into(),
            ..Self::unavailable()
        }
    }

    pub(crate) fn from_pumas(error: &PumasError) -> Self {
        let public = Self::classify_pumas(error);
        if matches!(error, PumasError::DownloadRootBusy) {
            return public;
        }
        let reason = crate::public_text::public_reason(&error.to_string());
        if reason.trim().is_empty() {
            public
        } else {
            Self {
                message: Cow::Owned(reason),
                ..public
            }
        }
    }

    /// Stable code and class (with a fallback sentence) for a library error.
    fn classify_pumas(error: &PumasError) -> Self {
        if matches!(error, PumasError::DownloadRootBusy) {
            return Self {
                code: error.to_rpc_error_code(),
                class: PublicErrorClass::Conflict,
                message: Cow::Borrowed("A download or another operation is using this model library. Finish or cancel it, then try again."),
            };
        }
        if matches!(
            error,
            PumasError::Config { .. } | PumasError::DownloadLifecycleClosed
        ) {
            return Self::unavailable();
        }
        if matches!(error, PumasError::DownloadShutdownFailed { .. }) {
            return Self::internal();
        }

        match error.to_rpc_error_code() {
            -32602 | -32005 => Self {
                code: error.to_rpc_error_code(),
                class: PublicErrorClass::InvalidRequest,
                message: Cow::Borrowed("Request parameters are invalid."),
            },
            -32001 | -32002 | -32009 => Self {
                code: error.to_rpc_error_code(),
                class: PublicErrorClass::NotFound,
                message: Cow::Borrowed("The requested resource was not found."),
            },
            -32004 => Self {
                code: error.to_rpc_error_code(),
                class: PublicErrorClass::Cancelled,
                message: Cow::Borrowed("The requested operation did not complete."),
            },
            -32011 => Self {
                code: error.to_rpc_error_code(),
                class: PublicErrorClass::Conflict,
                message: Cow::Borrowed("The request conflicts with the current library state."),
            },
            -32000 | -32006 | -32007 | -32010 | -32012 => Self {
                code: error.to_rpc_error_code(),
                class: PublicErrorClass::Unavailable,
                message: Cow::Borrowed("A required operation is currently unavailable."),
            },
            -32003 | -32008 => Self {
                code: error.to_rpc_error_code(),
                class: PublicErrorClass::OperationFailed,
                message: Cow::Borrowed("The requested operation failed."),
            },
            _ => Self::internal(),
        }
    }
}

/// A JSON-RPC request admitted at the producer boundary.
///
/// This type intentionally does not implement `Debug`: one command contains a
/// credential. Callers can log [`RpcCommand::method`] instead.
pub(crate) struct AdmittedRpcRequest {
    pub(crate) id: Option<Value>,
    pub(crate) command: RpcCommand,
}

/// Stable public admission failure with the request ID when it was safe to
/// recover from a structurally valid envelope.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RpcAdmissionError {
    pub(crate) id: Option<Value>,
    pub(crate) error: PublicError,
}

/// Closed typed commands migrated into the desktop producer contract.
///
/// `Legacy` is an explicit migration state, not a supported extension point.
/// Its method is still resolved by the producer dispatcher, where unknown
/// names become method-not-found without reaching a domain handler.
pub(crate) enum RpcCommand {
    InspectPersistedS3Imports,
    GetS3TransferRetry {
        operation_id: Option<String>,
    },
    RetryS3ModelTransfer {
        request: S3TransferRetryParams,
    },
    StartS3PrefixDiscovery {
        request: S3DiscoveryParams,
    },
    StartS3PrefixImport {
        request: Box<S3PrefixImportParams>,
    },
    ListS3Sources,
    CreateS3Source {
        request: Box<S3SourceSaveParams>,
    },
    UpdateS3Source {
        request: Box<S3SourceUpdateParams>,
    },
    DeleteS3Source {
        id: String,
    },
    StartS3SourceImport {
        request: Box<S3SourceImportParams>,
    },
    StartAuthenticatedS3PrefixDiscovery {
        request: S3AuthenticatedDiscoveryParams,
    },
    GetS3PrefixDiscovery {
        operation_id: Option<String>,
    },
    CancelS3PrefixDiscovery {
        operation_id: String,
    },
    StartS3ModelBundleImport {
        request: S3BundleImportParams,
    },
    StartAuthenticatedS3ModelBundleImport {
        request: S3AuthenticatedBundleImportParams,
    },
    GetS3ModelBundleImport {
        operation_id: Option<String>,
    },
    StartAuthenticatedS3ModelImport {
        request: S3AuthenticatedImportParams,
    },
    StartS3ModelImport {
        request: S3ImportParams,
    },
    GetS3ModelImport {
        operation_id: Option<String>,
    },
    CancelS3ModelImport {
        operation_id: String,
    },
    #[cfg(feature = "inference-plugins")]
    IsTorchRunning,
    #[cfg(feature = "inference-plugins")]
    StopTorch,
    #[cfg(feature = "inference-plugins")]
    LaunchTorch,
    #[cfg(feature = "inference-plugins")]
    SwitchVersion {
        app_id: String,
        tag: String,
    },
    #[cfg(feature = "inference-plugins")]
    CheckVersionDependencies {
        app_id: String,
        tag: String,
    },
    #[cfg(feature = "inference-plugins")]
    GetReleaseDependencies {
        app_id: String,
        tag: String,
    },
    #[cfg(feature = "inference-plugins")]
    InstallVersionDependencies {
        app_id: String,
        tag: String,
    },
    #[cfg(feature = "inference-plugins")]
    InstallVersion {
        app_id: String,
        tag: String,
        preview_id: Option<String>,
    },
    #[cfg(feature = "inference-plugins")]
    GetRuntimeProviders,
    #[cfg(feature = "inference-plugins")]
    ListRuntimeInstalls,
    #[cfg(feature = "inference-plugins")]
    DismissRuntimeInstallFailure {
        app_id: String,
        started_at: String,
    },
    #[cfg(feature = "inference-plugins")]
    GetModelRunOptions {
        model_id: String,
        draft: pumas_library::serving::RunOptionsDraft,
    },
    #[cfg(feature = "inference-plugins")]
    GetTorchRuntimeOptions,
    #[cfg(feature = "inference-plugins")]
    GetTorchReleaseOptions {
        tag: String,
    },
    #[cfg(feature = "inference-plugins")]
    PreviewTorchRuntime {
        tag: String,
        build: String,
        python: String,
        adapter: String,
        verified_versions: bool,
    },
    #[cfg(feature = "inference-plugins")]
    GetTorchRuntimeProbe {
        tag: String,
    },
    #[cfg(feature = "inference-plugins")]
    TrialTorchRuntime {
        tag: String,
        profile_id: pumas_library::models::RuntimeProfileId,
    },
    #[cfg(feature = "inference-plugins")]
    FindTorchAlternatives {
        tag: String,
        build: String,
        python: String,
    },
    #[cfg(feature = "inference-plugins")]
    StopRuntimeProfileIfGeneration {
        profile_id: pumas_library::models::RuntimeProfileId,
        generation: u64,
    },
    #[cfg(feature = "inference-plugins")]
    SetDefaultVersion {
        app_id: String,
        tag: Option<String>,
    },
    HealthCheck,
    Shutdown,
    GetStatus,
    GetDiskSpace,
    GetSystemResources,
    GetStatusTelemetrySnapshot,
    GetLauncherVersion,
    CheckLauncherUpdates {
        force_refresh: bool,
    },
    ApplyLauncherUpdate,
    RestartLauncher,
    GetSandboxInfo,
    CheckGit,
    GetNetworkStatus,
    GetLibraryStatus,
    #[cfg(feature = "inference-plugins")]
    GetAppStatus {
        app_id: String,
    },
    SetHfToken {
        token: SecretToken,
    },
    ClearHfToken,
    GetHfAuthStatus,
    SetGitHubToken {
        token: SecretToken,
    },
    ClearGitHubToken,
    GetGitHubTokenStatus,
    GetLinkHealth {
        version_tag: Option<String>,
    },
    CleanBrokenLinks,
    RemoveOrphanedLinks {
        version_tag: String,
    },
    GetLinksForModel {
        model_id: String,
    },
    DeleteModelWithCascade {
        model_id: String,
    },
    ResolveModelDeclarations {
        model_id: String,
        repo_id: Option<String>,
    },
    SetModelComponents {
        model_id: String,
        // Boxed, as the other large payloads: the size of this enum is
        // stack in every request's dispatch frame.
        components: Box<pumas_library::model_library::components::ModelComponents>,
    },
    ClearModelComponents {
        model_id: String,
    },
    GetModelComponents {
        model_id: String,
    },
    GetModelParts {
        model_id: String,
        runtime: Option<String>,
        recipe: Option<String>,
        profile_id: Option<String>,
        candidates: bool,
    },
    FinishRetainedImport {
        model_id: String,
    },
    GetFileLinkCount {
        file_path: String,
    },
    CheckFilesWritable {
        file_paths: Vec<String>,
    },
    SetModelLinkExclusion {
        model_id: String,
        app_id: String,
        excluded: bool,
    },
    GetLinkExclusions {
        app_id: String,
    },
    StartModelConversion {
        request: ConversionRequest,
    },
    GetConversionProgress {
        conversion_id: String,
    },
    CancelModelConversion {
        conversion_id: String,
    },
    ListModelConversions,
    CheckConversionEnvironment,
    SetupConversionEnvironment,
    StartConversionSetup {
        expected_previous_operation_id: Option<String>,
    },
    GetConversionSetup,
    StartBackendSetup {
        backend: QuantBackend,
        expected_previous_operation_id: Option<String>,
    },
    GetBackendSetup {
        backend: QuantBackend,
    },
    GetSupportedQuantTypes,
    GetBackendStatus,
    SetupQuantizationBackend {
        backend: QuantBackend,
    },
    OpenPath {
        path: String,
    },
    OpenUrl {
        url: String,
    },
    DownloadModelFromHf {
        request: DownloadRequest,
        volume_id: Option<String>,
    },
    StartModelDownloadFromHf {
        request: DownloadRequest,
        volume_id: Option<String>,
    },
    GetModelDownloadStatus {
        download_id: String,
    },
    CancelModelDownload {
        download_id: String,
    },
    PauseModelDownload {
        download_id: String,
    },
    ResumeModelDownload {
        download_id: String,
    },
    InspectRetainedDownload {
        download_id: String,
    },
    ResolveRetainedDownload {
        request: DownloadResolutionRequest,
    },
    ListModelDownloads,
    ResumePartialDownload {
        model_id: DownloadRecoveryModelId,
        recovery_token: DownloadRecoveryToken,
    },
    GetModels,
    LookupModel {
        model_id: String,
    },
    GetHfDownloadDetails {
        repo_id: String,
        quants: Vec<String>,
    },
    UpdateInferenceSettings {
        model_id: String,
        settings: Vec<pumas_library::models::InferenceParamSchema>,
    },
    UpdateModelNotes {
        model_id: String,
        notes: Option<String>,
    },
    /// Record (`Some`) or clear (`None`) a person's choice of category.
    SetModelCategory {
        model_id: String,
        category: Option<pumas_library::model_library::ModelType>,
    },
    SearchCatalog {
        query: String,
        limit: usize,
        offset: usize,
    },
    RefreshModelIndex,
    /// Report where placement and records disagree; changes nothing.
    CheckLibraryConsistency,
    /// Repair what the check reports, or with `dry_run` only plan it.
    RepairLibraryConsistency {
        dry_run: bool,
    },
    /// Volumes, where each model's payload is, and moves (ADR 0013).
    ListLibraryVolumes,
    RegisterLibraryVolume {
        path: String,
        label: Option<String>,
        take_over: bool,
    },
    UnregisterLibraryVolume {
        volume_id: String,
    },
    CheckLibraryVolume {
        path: String,
    },
    MoveModelToVolume {
        model_id: String,
        volume_id: String,
    },
    CancelModelMove {
        model_id: String,
    },
    /// Look whether a change that did not finish is over, and release it then.
    CheckUnfinishedChange {
        model_id: String,
    },
    /// Forget a volume whose drive is not coming back.
    ForgetLibraryVolume {
        volume_id: String,
        confirmation: Option<String>,
    },
    /// Settle which records stay on a volume that went another way.
    ChooseLibraryVolumeRecords {
        volume_id: String,
        keep: pumas_library::model_library::VolumeRecordsChoice,
    },
    /// Library drives this library does not use (ADR 0019).
    FindLibraryVolumes,
    OpenFoundLibraryVolume {
        found_id: String,
    },
    DismissFoundLibraryVolume {
        found_id: String,
        dismissed: bool,
    },
    IntentQueryModels {
        requirement: ModelRequirement,
    },
    IntentGetModel {
        requirement: ModelRequirement,
    },
    IntentGetModelStatus {
        requirement: ModelRequirement,
    },
    IntentEnsureModel {
        request: EnsureModelRequest,
    },
    IntentReleaseModel {
        reference: ModelEnsureRef,
    },
    IntentGetEnsureStatus {
        reference: ModelEnsureRef,
    },
    IntentListDeclarations,
    Legacy {
        method: String,
        params: Value,
    },
}

impl RpcCommand {
    pub(crate) fn method(&self) -> &str {
        match self {
            Self::StartS3PrefixDiscovery { .. } => "start_s3_prefix_discovery",
            Self::StartS3PrefixImport { .. } => "start_s3_prefix_import",
            Self::ListS3Sources => "list_s3_sources",
            Self::CreateS3Source { .. } => "create_s3_source",
            Self::UpdateS3Source { .. } => "update_s3_source",
            Self::DeleteS3Source { .. } => "delete_s3_source",
            Self::StartS3SourceImport { .. } => "start_s3_source_import",
            Self::InspectPersistedS3Imports => "inspect_persisted_s3_imports",
            Self::GetS3TransferRetry { .. } => "get_s3_transfer_retry",
            Self::RetryS3ModelTransfer { .. } => "retry_s3_model_transfer",
            Self::StartAuthenticatedS3PrefixDiscovery { .. } => {
                "start_authenticated_s3_prefix_discovery"
            }
            Self::GetS3PrefixDiscovery { .. } => "get_s3_prefix_discovery",
            Self::CancelS3PrefixDiscovery { .. } => "cancel_s3_prefix_discovery",
            Self::StartS3ModelBundleImport { .. } => "start_s3_model_bundle_import",
            Self::StartAuthenticatedS3ModelBundleImport { .. } => {
                "start_authenticated_s3_model_bundle_import"
            }
            Self::GetS3ModelBundleImport { .. } => "get_s3_model_bundle_import",
            Self::StartAuthenticatedS3ModelImport { .. } => "start_authenticated_s3_model_import",
            Self::StartS3ModelImport { .. } => "start_s3_model_import",
            Self::GetS3ModelImport { .. } => "get_s3_model_import",
            Self::CancelS3ModelImport { .. } => "cancel_s3_model_import",
            #[cfg(feature = "inference-plugins")]
            Self::IsTorchRunning => "is_torch_running",
            #[cfg(feature = "inference-plugins")]
            Self::StopTorch => "stop_torch",
            #[cfg(feature = "inference-plugins")]
            Self::LaunchTorch => "launch_torch",
            #[cfg(feature = "inference-plugins")]
            Self::SwitchVersion { .. } => "switch_version",
            #[cfg(feature = "inference-plugins")]
            Self::SetDefaultVersion { .. } => "set_default_version",
            #[cfg(feature = "inference-plugins")]
            Self::InstallVersion { .. } => "install_version",
            #[cfg(feature = "inference-plugins")]
            Self::GetRuntimeProviders => "get_runtime_providers",
            #[cfg(feature = "inference-plugins")]
            Self::ListRuntimeInstalls => "list_runtime_installs",
            #[cfg(feature = "inference-plugins")]
            Self::DismissRuntimeInstallFailure { .. } => "dismiss_runtime_install_failure",
            #[cfg(feature = "inference-plugins")]
            Self::GetModelRunOptions { .. } => "get_model_run_options",
            #[cfg(feature = "inference-plugins")]
            Self::GetTorchRuntimeOptions => "get_torch_runtime_options",
            #[cfg(feature = "inference-plugins")]
            Self::GetTorchReleaseOptions { .. } => "get_torch_release_options",
            #[cfg(feature = "inference-plugins")]
            Self::PreviewTorchRuntime { .. } => "preview_torch_runtime",
            #[cfg(feature = "inference-plugins")]
            Self::GetTorchRuntimeProbe { .. } => "get_torch_runtime_probe",
            #[cfg(feature = "inference-plugins")]
            Self::TrialTorchRuntime { .. } => "trial_torch_runtime",
            #[cfg(feature = "inference-plugins")]
            Self::FindTorchAlternatives { .. } => "find_torch_alternatives",
            #[cfg(feature = "inference-plugins")]
            Self::StopRuntimeProfileIfGeneration { .. } => "stop_runtime_profile_if_generation",
            #[cfg(feature = "inference-plugins")]
            Self::CheckVersionDependencies { .. } => "check_version_dependencies",
            #[cfg(feature = "inference-plugins")]
            Self::GetReleaseDependencies { .. } => "get_release_dependencies",
            #[cfg(feature = "inference-plugins")]
            Self::InstallVersionDependencies { .. } => "install_version_dependencies",
            Self::HealthCheck => "health_check",
            Self::Shutdown => "shutdown",
            Self::GetStatus => "get_status",
            Self::GetDiskSpace => "get_disk_space",
            Self::GetSystemResources => "get_system_resources",
            Self::GetStatusTelemetrySnapshot => "get_status_telemetry_snapshot",
            Self::GetLauncherVersion => "get_launcher_version",
            Self::CheckLauncherUpdates { .. } => "check_launcher_updates",
            Self::ApplyLauncherUpdate => "apply_launcher_update",
            Self::RestartLauncher => "restart_launcher",
            Self::GetSandboxInfo => "get_sandbox_info",
            Self::CheckGit => "check_git",
            Self::GetNetworkStatus => "get_network_status",
            Self::GetLibraryStatus => "get_library_status",
            #[cfg(feature = "inference-plugins")]
            Self::GetAppStatus { .. } => "get_app_status",
            Self::SetHfToken { .. } => "set_hf_token",
            Self::ClearHfToken => "clear_hf_token",
            Self::GetHfAuthStatus => "get_hf_auth_status",
            Self::SetGitHubToken { .. } => "set_github_token",
            Self::ClearGitHubToken => "clear_github_token",
            Self::GetGitHubTokenStatus => "get_github_token_status",
            Self::GetLinkHealth { .. } => "get_link_health",
            Self::CleanBrokenLinks => "clean_broken_links",
            Self::RemoveOrphanedLinks { .. } => "remove_orphaned_links",
            Self::GetLinksForModel { .. } => "get_links_for_model",
            Self::DeleteModelWithCascade { .. } => "delete_model_with_cascade",
            Self::ResolveModelDeclarations { .. } => "resolve_model_declarations",
            Self::SetModelComponents { .. } => "set_model_components",
            Self::ClearModelComponents { .. } => "clear_model_components",
            Self::GetModelComponents { .. } => "get_model_components",
            Self::GetModelParts { .. } => "get_model_parts",
            Self::FinishRetainedImport { .. } => "finish_retained_import",
            Self::GetFileLinkCount { .. } => "get_file_link_count",
            Self::CheckFilesWritable { .. } => "check_files_writable",
            Self::SetModelLinkExclusion { .. } => "set_model_link_exclusion",
            Self::GetLinkExclusions { .. } => "get_link_exclusions",
            Self::StartModelConversion { .. } => "start_model_conversion",
            Self::GetConversionProgress { .. } => "get_conversion_progress",
            Self::CancelModelConversion { .. } => "cancel_model_conversion",
            Self::ListModelConversions => "list_model_conversions",
            Self::CheckConversionEnvironment => "check_conversion_environment",
            Self::SetupConversionEnvironment => "setup_conversion_environment",
            Self::StartConversionSetup { .. } => "start_conversion_setup",
            Self::GetConversionSetup => "get_conversion_setup",
            Self::StartBackendSetup { .. } => "start_backend_setup",
            Self::GetBackendSetup { .. } => "get_backend_setup",
            Self::GetSupportedQuantTypes => "get_supported_quant_types",
            Self::GetBackendStatus => "get_backend_status",
            Self::SetupQuantizationBackend { .. } => "setup_quantization_backend",
            Self::OpenPath { .. } => "open_path",
            Self::OpenUrl { .. } => "open_url",
            Self::DownloadModelFromHf { .. } => "download_model_from_hf",
            Self::StartModelDownloadFromHf { .. } => "start_model_download_from_hf",
            Self::GetModelDownloadStatus { .. } => "get_model_download_status",
            Self::CancelModelDownload { .. } => "cancel_model_download",
            Self::PauseModelDownload { .. } => "pause_model_download",
            Self::ResumeModelDownload { .. } => "resume_model_download",
            Self::InspectRetainedDownload { .. } => "inspect_retained_download",
            Self::ResolveRetainedDownload { .. } => "resolve_retained_download",
            Self::ListModelDownloads => "list_model_downloads",
            Self::ResumePartialDownload { .. } => "resume_partial_download",
            Self::GetModels => "get_models",
            Self::LookupModel { .. } => "lookup_model",
            Self::SearchCatalog { .. } => "search_models_fts",
            Self::GetHfDownloadDetails { .. } => "get_hf_download_details",
            Self::UpdateInferenceSettings { .. } => "update_inference_settings",
            Self::UpdateModelNotes { .. } => "update_model_notes",
            Self::SetModelCategory { .. } => "set_model_category",
            Self::RefreshModelIndex => "refresh_model_index",
            Self::CheckLibraryConsistency => "check_library_consistency",
            Self::RepairLibraryConsistency { .. } => "repair_library_consistency",
            Self::ListLibraryVolumes => "list_library_volumes",
            Self::RegisterLibraryVolume { .. } => "register_library_volume",
            Self::UnregisterLibraryVolume { .. } => "unregister_library_volume",
            Self::CheckLibraryVolume { .. } => "check_library_volume",
            Self::MoveModelToVolume { .. } => "move_model_to_volume",
            Self::CancelModelMove { .. } => "cancel_model_move",
            Self::CheckUnfinishedChange { .. } => "check_unfinished_change",
            Self::ForgetLibraryVolume { .. } => "forget_library_volume",
            Self::ChooseLibraryVolumeRecords { .. } => "choose_library_volume_records",
            Self::FindLibraryVolumes => "find_library_volumes",
            Self::OpenFoundLibraryVolume { .. } => "open_found_library_volume",
            Self::DismissFoundLibraryVolume { .. } => "dismiss_found_library_volume",
            Self::IntentQueryModels { .. } => "intent_query_models",
            Self::IntentGetModel { .. } => "intent_get_model",
            Self::IntentGetModelStatus { .. } => "intent_get_model_status",
            Self::IntentEnsureModel { .. } => "intent_ensure_model",
            Self::IntentReleaseModel { .. } => "intent_release_model",
            Self::IntentGetEnsureStatus { .. } => "intent_get_ensure_status",
            Self::IntentListDeclarations => "intent_list_declarations",
            Self::Legacy { method, .. } => method,
        }
    }
}

/// Credential value that cannot be formatted through `Debug` or `Display`.
pub(crate) struct SecretToken(String);

impl SecretToken {
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

/// Closed outcomes for commands migrated into the producer contract.
///
/// Only the temporary `Legacy` branch may carry arbitrary JSON. It is removed
/// one domain group at a time as typed commands move into this module.
pub(crate) enum RpcOutcome {
    S3PersistedImports(S3PersistedImportsWire),
    S3TransferRetry(S3TransferRetryState),
    S3Discovery(S3DiscoveryOutcome),
    S3Import(S3ImportOutcome),
    S3BundleImport(S3BundleImportObservation),
    S3ImportCancel(S3ImportCancelOutcome),
    S3Sources(S3SourcesOutcome),
    Health(HealthOutcome),
    Shutdown(ShutdownOutcome),
    Status(Box<StatusResponse>),
    DiskSpace(Box<DiskSpaceResponse>),
    SystemResources(Box<SystemResourcesResponse>),
    StatusTelemetry(Box<StatusTelemetrySnapshot>),
    LauncherVersion(Box<LauncherVersionOutcome>),
    LauncherUpdateCheck(Box<UpdateCheckResult>),
    LauncherUpdateApply(Box<UpdateApplyResult>),
    OperationStatus(OperationStatusOutcome),
    Sandbox(SandboxOutcome),
    Git(Box<SystemCheckResult>),
    Network(Box<NetworkStatusResponse>),
    Library(Box<LibraryStatusResponse>),
    #[cfg(feature = "inference-plugins")]
    AppStatus(AppStatusOutcome),
    #[cfg(feature = "inference-plugins")]
    AvailableVersions(AvailableVersionsOutcome),
    #[cfg(feature = "inference-plugins")]
    GithubCacheStatus(GithubCacheStatusOutcome),
    #[cfg(feature = "inference-plugins")]
    InstalledVersions(InstalledVersionsOutcome),
    #[cfg(feature = "inference-plugins")]
    SelectedVersion(SelectedVersionOutcome),
    #[cfg(feature = "inference-plugins")]
    VersionStatus(VersionStatusOutcome),
    #[cfg(feature = "inference-plugins")]
    VersionInfo(VersionInfoOutcome),
    #[cfg(feature = "inference-plugins")]
    ValidateInstallations(ValidateInstallationsOutcome),
    #[cfg(feature = "inference-plugins")]
    InstallationProgress(Box<InstallationProgressOutcome>),
    #[cfg(feature = "inference-plugins")]
    CancelInstallation(CancelInstallationOutcome),
    #[cfg(feature = "inference-plugins")]
    RemoveVersion(RemoveVersionOutcome),
    #[cfg(feature = "inference-plugins")]
    SwitchVersion(SwitchVersionOutcome),
    #[cfg(feature = "inference-plugins")]
    RuntimeLaunch(RuntimeLaunchOutcome),
    #[cfg(feature = "inference-plugins")]
    RuntimeStop(RuntimeStopOutcome),
    #[cfg(feature = "inference-plugins")]
    RuntimeRunning(RuntimeRunningOutcome),
    #[cfg(feature = "inference-plugins")]
    SetDefaultVersion(SetDefaultVersionOutcome),
    #[cfg(feature = "inference-plugins")]
    InstallVersion(InstallVersionOutcome),
    #[cfg(feature = "inference-plugins")]
    RuntimeProviders(RuntimeProvidersOutcome),
    #[cfg(feature = "inference-plugins")]
    RuntimeInstalls(RuntimeInstallsOutcome),
    #[cfg(feature = "inference-plugins")]
    RuntimeInstallFailureDismissed(DismissRuntimeInstallFailureOutcome),
    #[cfg(feature = "inference-plugins")]
    ModelRunOptions(Box<ModelRunOptionsOutcome>),
    #[cfg(feature = "inference-plugins")]
    TorchRuntimeOptions(TorchRuntimeOptionsOutcome),
    #[cfg(feature = "inference-plugins")]
    TorchReleaseOptions(TorchReleaseOptionsOutcome),
    #[cfg(feature = "inference-plugins")]
    TorchRuntimePreview(TorchRuntimePreviewOutcome),
    #[cfg(feature = "inference-plugins")]
    TorchRuntimeProbe(TorchRuntimeProbeOutcome),
    #[cfg(feature = "inference-plugins")]
    TorchRuntimeTrial(TrialTorchRuntimeOutcome),
    #[cfg(feature = "inference-plugins")]
    TorchAlternatives(TorchAlternativesOutcome),
    #[cfg(feature = "inference-plugins")]
    RuntimeProfileGenerationStop(StopRuntimeProfileGenerationOutcome),
    #[cfg(feature = "inference-plugins")]
    CheckVersionDependencies(CheckVersionDependenciesOutcome),
    #[cfg(feature = "inference-plugins")]
    GetReleaseDependencies(GetReleaseDependenciesOutcome),
    #[cfg(feature = "inference-plugins")]
    InstallVersionDependencies(InstallVersionDependenciesOutcome),
    HfTokenMutation(SuccessOutcome),
    HfAuth(Box<HfAuthOutcome>),
    GitHubTokenMutation(SuccessOutcome),
    GitHubToken(GitHubTokenOutcome),
    LinkHealth(Box<LinkHealthOutcome>),
    CleanBrokenLinks(CleanBrokenLinksResponse),
    RemoveOrphanedLinks(RemoveOrphanedLinksOutcome),
    LinksForModel(Box<LinksForModelResponse>),
    DeleteModel(DeleteModelResponse),
    ModelDeclarations(ModelDeclarationsOutcome),
    ModelComponents(Box<ModelComponentsOutcome>),
    ClearedModelComponents(ClearedModelComponentsOutcome),
    ModelParts(Box<ModelPartsOutcome>),
    FinishRetainedImport(FinishRetainedImportOutcome),
    FileLinkCount(FileLinkCountOutcome),
    FilesWritable(Box<FilesWritableOutcome>),
    LinkExclusionMutation(BaseResponse),
    LinkExclusions(Box<LinkExclusionsResponse>),
    ConversionStarted(ConversionStartedOutcome),
    ConversionProgress(Box<ConversionProgressResponse>),
    ConversionCancelled(ConversionCancelledOutcome),
    ConversionList(Box<ConversionListOutcome>),
    ConversionEnvironment(ConversionEnvironmentOutcome),
    ConversionMutation(SuccessOutcome),
    ConversionSetupStarted(ConversionSetupStartedOutcome),
    ConversionSetupStatus(ConversionSetupStatusOutcome),
    SupportedQuantTypes(Box<SupportedQuantTypesOutcome>),
    BackendStatus(Box<BackendStatusOutcome>),
    DownloadStarted(DownloadStartedOutcome),
    DownloadStatus(Box<DownloadStatusOutcome>),
    DownloadMutation(DownloadMutationOutcome),
    DownloadLocation(Box<DownloadLocationReport>),
    DownloadList(Box<DownloadListOutcome>),
    PartialDownload(Box<PartialDownloadOutcome>),
    Models(Box<ModelsOutcome>),
    ModelLookup(ModelLookupOutcome),
    CatalogSearch(Box<CatalogSearchOutcome>),
    HfDownloadDetails(Box<HfDownloadDetailsOutcome>),
    InferenceSettings(Box<InferenceSettingsOutcome>),
    UpdateInferenceSettings(UpdateInferenceSettingsOutcome),
    UpdateModelNotes(UpdateModelNotesOutcome),
    ModelCategory(ModelCategoryOutcome),
    LibraryModelMetadata(Box<LibraryModelMetadataOutcome>),
    ModelIndexRefresh(ModelIndexRefreshOutcome),
    LibraryConsistency(Box<pumas_library::model_library::LibraryConsistencyReport>),
    LibraryVolumes(Box<LibraryVolumesOutcome>),
    RegisterLibraryVolume(Box<RegisterLibraryVolumeOutcome>),
    UnregisterLibraryVolume(UnregisterLibraryVolumeOutcome),
    CheckLibraryVolume(CheckLibraryVolumeOutcome),
    OpenFoundLibraryVolume(Box<OpenFoundLibraryVolumeOutcome>),
    DismissFoundLibraryVolume(Box<DismissFoundLibraryVolumeOutcome>),
    ForgetLibraryVolume(ForgetLibraryVolumeOutcome),
    ChooseLibraryVolumeRecords(ChooseLibraryVolumeRecordsOutcome),
    ModelMove(Box<ModelMoveRequestOutcome>),
    CheckUnfinishedChange(CheckUnfinishedChangeOutcome),
    IntentQueryModels(Box<QueryModelsOutcome>),
    IntentGetModel(Box<ObservedModelState>),
    IntentGetModelStatus(Box<ObservedModelState>),
    IntentEnsureModel(Box<EnsureModelOutcome>),
    IntentReleaseModel(ReleaseModelOutcome),
    IntentGetEnsureStatus(Box<GetEnsureStatusOutcome>),
    IntentListDeclarations(Box<ListModelDeclarationsOutcome>),
    Legacy(Value),
}

impl RpcOutcome {
    pub(crate) const fn uses_response_wrapper(&self) -> bool {
        matches!(self, Self::Legacy(_))
    }

    pub(crate) fn into_value(self) -> Result<Value, PublicError> {
        let result = match self {
            Self::S3Discovery(value) => serde_json::to_value(value),
            Self::S3PersistedImports(value) => serde_json::to_value(value),
            Self::S3TransferRetry(value) => serde_json::to_value(value),
            Self::S3Import(value) => serde_json::to_value(value),
            Self::S3BundleImport(value) => serde_json::to_value(value),
            Self::S3ImportCancel(value) => serde_json::to_value(value),
            Self::S3Sources(value) => serde_json::to_value(value),
            Self::Health(value) => serde_json::to_value(value),
            Self::Shutdown(value) => serde_json::to_value(value),
            Self::Status(value) => serde_json::to_value(value),
            Self::DiskSpace(value) => serde_json::to_value(value),
            Self::SystemResources(value) => serde_json::to_value(value),
            Self::StatusTelemetry(value) => serde_json::to_value(value),
            Self::LauncherVersion(value) => serde_json::to_value(value),
            Self::LauncherUpdateCheck(value) => serde_json::to_value(value),
            Self::LauncherUpdateApply(value) => serde_json::to_value(value),
            Self::OperationStatus(value) => serde_json::to_value(value),
            Self::Sandbox(value) => serde_json::to_value(value),
            Self::Git(value) => serde_json::to_value(value),
            Self::Network(value) => serde_json::to_value(value),
            Self::Library(value) => serde_json::to_value(value),
            #[cfg(feature = "inference-plugins")]
            Self::AppStatus(value) => serde_json::to_value(value),
            #[cfg(feature = "inference-plugins")]
            Self::AvailableVersions(value) => serde_json::to_value(value),
            #[cfg(feature = "inference-plugins")]
            Self::GithubCacheStatus(value) => serde_json::to_value(value),
            #[cfg(feature = "inference-plugins")]
            Self::InstalledVersions(value) => serde_json::to_value(value),
            #[cfg(feature = "inference-plugins")]
            Self::SelectedVersion(value) => serde_json::to_value(value),
            #[cfg(feature = "inference-plugins")]
            Self::VersionStatus(value) => serde_json::to_value(value),
            #[cfg(feature = "inference-plugins")]
            Self::VersionInfo(value) => serde_json::to_value(value),
            #[cfg(feature = "inference-plugins")]
            Self::ValidateInstallations(value) => serde_json::to_value(value),
            #[cfg(feature = "inference-plugins")]
            Self::InstallationProgress(value) => serde_json::to_value(value),
            #[cfg(feature = "inference-plugins")]
            Self::CancelInstallation(value) => serde_json::to_value(value),
            #[cfg(feature = "inference-plugins")]
            Self::RemoveVersion(value) => serde_json::to_value(value),
            #[cfg(feature = "inference-plugins")]
            Self::SwitchVersion(value) => serde_json::to_value(value),
            #[cfg(feature = "inference-plugins")]
            Self::RuntimeLaunch(value) => serde_json::to_value(value),
            #[cfg(feature = "inference-plugins")]
            Self::RuntimeStop(value) => serde_json::to_value(value),
            #[cfg(feature = "inference-plugins")]
            Self::RuntimeRunning(value) => serde_json::to_value(value),
            #[cfg(feature = "inference-plugins")]
            Self::SetDefaultVersion(value) => serde_json::to_value(value),
            #[cfg(feature = "inference-plugins")]
            Self::InstallVersion(value) => serde_json::to_value(value),
            #[cfg(feature = "inference-plugins")]
            Self::RuntimeProviders(value) => serde_json::to_value(value),
            #[cfg(feature = "inference-plugins")]
            Self::RuntimeInstalls(value) => serde_json::to_value(value),
            #[cfg(feature = "inference-plugins")]
            Self::RuntimeInstallFailureDismissed(value) => serde_json::to_value(value),
            #[cfg(feature = "inference-plugins")]
            Self::ModelRunOptions(value) => serde_json::to_value(value),
            #[cfg(feature = "inference-plugins")]
            Self::TorchRuntimeOptions(value) => serde_json::to_value(value),
            #[cfg(feature = "inference-plugins")]
            Self::TorchRuntimeProbe(value) => serde_json::to_value(value),
            #[cfg(feature = "inference-plugins")]
            Self::TorchAlternatives(value) => serde_json::to_value(value),
            #[cfg(feature = "inference-plugins")]
            Self::TorchReleaseOptions(value) => serde_json::to_value(value),
            #[cfg(feature = "inference-plugins")]
            Self::TorchRuntimePreview(value) => serde_json::to_value(value),
            #[cfg(feature = "inference-plugins")]
            Self::TorchRuntimeTrial(value) => serde_json::to_value(value),
            #[cfg(feature = "inference-plugins")]
            Self::RuntimeProfileGenerationStop(value) => serde_json::to_value(value),
            #[cfg(feature = "inference-plugins")]
            Self::CheckVersionDependencies(value) => serde_json::to_value(value),
            #[cfg(feature = "inference-plugins")]
            Self::GetReleaseDependencies(value) => serde_json::to_value(value),
            #[cfg(feature = "inference-plugins")]
            Self::InstallVersionDependencies(value) => serde_json::to_value(value),
            Self::HfTokenMutation(value) => serde_json::to_value(value),
            Self::HfAuth(value) => serde_json::to_value(value),
            Self::GitHubTokenMutation(value) => serde_json::to_value(value),
            Self::GitHubToken(value) => serde_json::to_value(value),
            Self::LinkHealth(value) => serde_json::to_value(value),
            Self::CleanBrokenLinks(value) => serde_json::to_value(value),
            Self::RemoveOrphanedLinks(value) => serde_json::to_value(value),
            Self::LinksForModel(value) => serde_json::to_value(value),
            Self::DeleteModel(value) => serde_json::to_value(value),
            Self::ModelDeclarations(value) => serde_json::to_value(value),
            Self::ModelComponents(value) => serde_json::to_value(value),
            Self::ClearedModelComponents(value) => serde_json::to_value(value),
            Self::ModelParts(value) => serde_json::to_value(value),
            Self::FinishRetainedImport(value) => serde_json::to_value(value),
            Self::FileLinkCount(value) => serde_json::to_value(value),
            Self::FilesWritable(value) => serde_json::to_value(value),
            Self::LinkExclusionMutation(value) => serde_json::to_value(value),
            Self::LinkExclusions(value) => serde_json::to_value(value),
            Self::ConversionStarted(value) => serde_json::to_value(value),
            Self::ConversionProgress(value) => serde_json::to_value(value),
            Self::ConversionCancelled(value) => serde_json::to_value(value),
            Self::ConversionList(value) => serde_json::to_value(value),
            Self::ConversionEnvironment(value) => serde_json::to_value(value),
            Self::ConversionMutation(value) => serde_json::to_value(value),
            Self::ConversionSetupStarted(value) => serde_json::to_value(value),
            Self::ConversionSetupStatus(value) => serde_json::to_value(value),
            Self::SupportedQuantTypes(value) => serde_json::to_value(value),
            Self::BackendStatus(value) => serde_json::to_value(value),
            Self::DownloadStarted(value) => serde_json::to_value(value),
            Self::DownloadStatus(value) => serde_json::to_value(value),
            Self::DownloadMutation(value) => serde_json::to_value(value),
            Self::DownloadLocation(value) => serde_json::to_value(value),
            Self::DownloadList(value) => serde_json::to_value(value),
            Self::PartialDownload(value) => serde_json::to_value(value),
            Self::Models(value) => serde_json::to_value(value),
            Self::ModelLookup(value) => serde_json::to_value(value),
            Self::CatalogSearch(value) => serde_json::to_value(value),
            Self::HfDownloadDetails(value) => serde_json::to_value(value),
            Self::InferenceSettings(value) => serde_json::to_value(value),
            Self::UpdateInferenceSettings(value) => serde_json::to_value(value),
            Self::UpdateModelNotes(value) => serde_json::to_value(value),
            Self::ModelCategory(value) => serde_json::to_value(value),
            Self::LibraryModelMetadata(value) => serde_json::to_value(value),
            Self::ModelIndexRefresh(value) => serde_json::to_value(value),
            Self::LibraryConsistency(value) => serde_json::to_value(value),
            Self::LibraryVolumes(value) => serde_json::to_value(value),
            Self::RegisterLibraryVolume(value) => serde_json::to_value(value),
            Self::UnregisterLibraryVolume(value) => serde_json::to_value(value),
            Self::CheckLibraryVolume(value) => serde_json::to_value(value),
            Self::OpenFoundLibraryVolume(value) => serde_json::to_value(value),
            Self::DismissFoundLibraryVolume(value) => serde_json::to_value(value),
            Self::ForgetLibraryVolume(value) => serde_json::to_value(value),
            Self::ChooseLibraryVolumeRecords(value) => serde_json::to_value(value),
            Self::ModelMove(value) => serde_json::to_value(value),
            Self::CheckUnfinishedChange(value) => serde_json::to_value(value),
            Self::IntentQueryModels(value) => serde_json::to_value(value),
            Self::IntentGetModel(value) => serde_json::to_value(value),
            Self::IntentGetModelStatus(value) => serde_json::to_value(value),
            Self::IntentEnsureModel(value) => serde_json::to_value(value),
            Self::IntentReleaseModel(value) => serde_json::to_value(value),
            Self::IntentGetEnsureStatus(value) => serde_json::to_value(value),
            Self::IntentListDeclarations(value) => serde_json::to_value(value),
            Self::Legacy(value) => return Ok(value),
        };
        result.map_err(|_| PublicError::internal())
    }
}

#[derive(Serialize)]
pub(crate) struct HealthOutcome {
    status: &'static str,
    /// Echo of `PUMAS_RPC_LAUNCH_NONCE`, so a parent can tell its own child
    /// from another process on the same port. Absent when none was supplied.
    #[serde(skip_serializing_if = "Option::is_none")]
    launch_nonce: Option<&'static str>,
}

impl HealthOutcome {
    pub(crate) fn ok() -> Self {
        Self::with_nonce(crate::launch::nonce())
    }

    pub(crate) const fn with_nonce(launch_nonce: Option<&'static str>) -> Self {
        Self {
            status: "ok",
            launch_nonce,
        }
    }
}

#[cfg(test)]
mod health_outcome_tests {
    #[test]
    fn health_echoes_the_launch_nonce_only_when_one_was_supplied() {
        assert_eq!(
            serde_json::to_value(super::HealthOutcome::with_nonce(None)).unwrap(),
            serde_json::json!({"status": "ok"})
        );
        assert_eq!(
            serde_json::to_value(super::HealthOutcome::with_nonce(Some("n0nce"))).unwrap(),
            serde_json::json!({"status": "ok", "launch_nonce": "n0nce"})
        );
    }
}

#[derive(Serialize)]
pub(crate) struct ShutdownOutcome {
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    managed_profiles_processed: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    managed_processes_stopped: Option<usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    errors: Vec<&'static str>,
}

impl ShutdownOutcome {
    /// Acknowledges admission only; successful process exit is the final receipt.
    pub(crate) const fn acknowledged() -> Self {
        Self {
            status: "shutting_down",
            managed_profiles_processed: None,
            managed_processes_stopped: None,
            errors: Vec::new(),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct LauncherVersionOutcome {
    success: bool,
    version: String,
    current_commit: String,
    branch: String,
    is_git_repo: bool,
}

impl LauncherVersionOutcome {
    pub(crate) fn decode(value: Value) -> pumas_library::Result<Self> {
        Ok(serde_json::from_value(value)?)
    }
}

/// The outcome of an operation with no result value (`open_path`,
/// `open_url`, `open_active_install`, `restart_launcher`): success, or the
/// reason it failed.
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct OperationStatusOutcome {
    success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<Cow<'static, str>>,
}

impl OperationStatusOutcome {
    pub(crate) const fn success() -> Self {
        Self {
            success: true,
            error: None,
        }
    }

    pub(crate) const fn failed() -> Self {
        Self {
            success: false,
            error: Some(Cow::Borrowed("The requested operation failed.")),
        }
    }

    /// Failed, with the public reason.
    #[cfg_attr(not(feature = "inference-plugins"), allow(dead_code))]
    pub(crate) fn failed_because(reason: impl Into<Cow<'static, str>>) -> Self {
        Self {
            success: false,
            error: Some(reason.into()),
        }
    }
}

#[derive(Serialize)]
pub(crate) struct SandboxOutcome {
    success: bool,
    is_sandboxed: bool,
    sandbox_type: &'static str,
    limitations: Vec<&'static str>,
}

impl SandboxOutcome {
    pub(crate) fn new(
        is_sandboxed: bool,
        sandbox_type: &'static str,
        limitations: Vec<&'static str>,
    ) -> Self {
        Self {
            success: true,
            is_sandboxed,
            sandbox_type,
            limitations,
        }
    }
}

#[cfg(feature = "inference-plugins")]
#[derive(Serialize)]
pub(crate) struct AppStatusOutcome {
    success: bool,
    running: bool,
}

#[cfg(feature = "inference-plugins")]
impl AppStatusOutcome {
    pub(crate) const fn new(running: bool) -> Self {
        Self {
            success: true,
            running,
        }
    }
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct SuccessOutcome {
    success: bool,
}

impl SuccessOutcome {
    pub(crate) const fn new() -> Self {
        Self { success: true }
    }
}

/// The one size bound over the Hugging Face caches and what each store holds.
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct HfCacheSettingsWire {
    /// The bound over all stores together, in bytes.
    max_bytes: u64,
    /// The bound a new install starts with.
    default_max_bytes: u64,
    /// What all stores hold together, in bytes.
    used_bytes: u64,
    search_cache_bytes: u64,
    repo_tree_bytes: u64,
    model_detail_bytes: u64,
    /// Records this call evicted to fit the bound.
    evicted_records: u64,
    /// Whether the bound can be changed.
    max_bytes_settable: bool,
    /// Why the bound cannot be changed, when it cannot.
    #[serde(skip_serializing_if = "Option::is_none")]
    max_bytes_unsettable_reason: Option<String>,
    /// A new bound was saved but the records over it could not be removed
    /// yet; the next write tries again.
    #[serde(skip_serializing_if = "Option::is_none")]
    eviction_error: Option<String>,
}

/// `get_hf_cache_settings` and `set_hf_cache_settings` result. A refused or
/// failed call has no `settings` and names the public reason.
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct HfCacheSettingsOutcome {
    success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    settings: Option<HfCacheSettingsWire>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-contract", schemars(with = "String"))]
    error: Option<String>,
}

impl HfCacheSettingsOutcome {
    pub(crate) fn from_result(
        result: pumas_library::Result<pumas_library::model_library::HfCacheBound>,
    ) -> Self {
        match result {
            Ok(bound) => Self {
                success: true,
                settings: Some(HfCacheSettingsWire {
                    max_bytes: bound.max_bytes,
                    default_max_bytes: bound.default_max_bytes,
                    used_bytes: bound.used_bytes,
                    search_cache_bytes: bound.search_cache_bytes,
                    repo_tree_bytes: bound.repo_tree_bytes,
                    model_detail_bytes: bound.model_detail_bytes,
                    evicted_records: u64::try_from(bound.evicted_records).unwrap_or(u64::MAX),
                    max_bytes_settable: bound.max_bytes_settable,
                    max_bytes_unsettable_reason: bound.max_bytes_unsettable_reason,
                    eviction_error: bound.eviction_error,
                }),
                error: None,
            },
            Err(error) => Self {
                success: false,
                settings: None,
                error: Some(PublicError::from(&error).message.into_owned()),
            },
        }
    }
}

/// How much card media each model may store.
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct CardMediaSettingsWire {
    /// Bytes per model. 0 means card media is not saved.
    max_bytes: u64,
    max_files: u32,
    /// The limits a new install starts with.
    default_max_bytes: u64,
    default_max_files: u32,
}

/// `get_card_media_settings` and `set_card_media_settings` result. A failed
/// call has no `settings` and names the public reason.
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct CardMediaSettingsOutcome {
    success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    settings: Option<CardMediaSettingsWire>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-contract", schemars(with = "String"))]
    error: Option<String>,
}

impl CardMediaSettingsOutcome {
    pub(crate) fn from_result(
        result: pumas_library::Result<pumas_library::CardMediaSettings>,
    ) -> Self {
        match result {
            Ok(pumas_library::CardMediaSettings { limits, defaults }) => Self {
                success: true,
                settings: Some(CardMediaSettingsWire {
                    max_bytes: limits.max_bytes,
                    max_files: limits.max_files,
                    default_max_bytes: defaults.max_bytes,
                    default_max_files: defaults.max_files,
                }),
                error: None,
            },
            Err(error) => Self {
                success: false,
                settings: None,
                error: Some(PublicError::from(&error).message.into_owned()),
            },
        }
    }
}

/// `search_hf_models` result. A failed search keeps `models` empty and names
/// the public reason. Each model says whether it is cached and when Hugging
/// Face was last seen listing it.
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct HfModelSearchOutcome {
    success: bool,
    models: Vec<pumas_library::models::HuggingFaceModel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-contract", schemars(with = "String"))]
    error: Option<String>,
    /// Hugging Face just now, its earlier answer to the same search, or the
    /// models Pumas has seen.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(
        feature = "export-contract",
        schemars(with = "pumas_library::model_library::HfAnswerSource")
    )]
    answered_from: Option<pumas_library::model_library::HfAnswerSource>,
    /// When Hugging Face gave this answer (RFC 3339); absent for the models
    /// Pumas has seen, which each have their own time.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-contract", schemars(with = "String"))]
    observed_at: Option<String>,
    /// Why Hugging Face did not answer, when it was asked.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(
        feature = "export-contract",
        schemars(with = "pumas_library::model_library::HfSearchNotice")
    )]
    notice: Option<pumas_library::model_library::HfSearchNotice>,
    /// A later search of the same `session` took this one's place.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(feature = "export-contract", schemars(default))]
    superseded: bool,
}

impl HfModelSearchOutcome {
    /// `asked_for_local` says the caller knows of local answers. Others are
    /// told of a search that found nothing because Hugging Face did not
    /// answer as the failure it always was, without word of known models.
    pub(crate) fn answered(
        answer: pumas_library::model_library::HfSearchAnswer,
        asked_for_local: bool,
    ) -> Self {
        let unanswered = answer
            .notice
            .as_ref()
            .filter(|_| !asked_for_local && answer.models.is_empty())
            .map(|notice| {
                use pumas_library::model_library::HfSearchNoticeCode as Code;
                match notice.code {
                    Code::Offline => "Hugging Face could not be reached.",
                    Code::RateLimited => "Hugging Face is limiting requests for now.",
                    Code::Unavailable => "Hugging Face gave no usable answer.",
                }
                .to_owned()
            });
        Self {
            success: unanswered.is_none(),
            models: answer.models,
            error: unanswered,
            answered_from: Some(answer.answered_from),
            observed_at: answer.observed_at,
            notice: answer.notice,
            superseded: answer.superseded,
        }
    }

    pub(crate) fn failed(error: &pumas_library::PumasError) -> Self {
        Self {
            success: false,
            models: Vec::new(),
            error: Some(PublicError::from(error).message.into_owned()),
            answered_from: None,
            observed_at: None,
            notice: None,
            superseded: false,
        }
    }
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct HfAuthOutcome {
    #[cfg_attr(feature = "export-contract", schemars(extend("const" = true)))]
    success: bool,
    authenticated: bool,
    username: Option<String>,
    /// `pumas_keychain`, `env_var`, `hf_cache`, or `pumas_config` (a
    /// plain-text file of an earlier Pumas that could not be migrated).
    token_source: Option<String>,
    /// Whether a token can be saved on this host; null without an HF client.
    token_store: Option<SecretStoreStatusWire>,
    /// A plain-text token file of an earlier Pumas still on disk, and why.
    legacy_token_file: Option<LegacyTokenFileWire>,
    /// Whether Pumas keeps a token that signing out removes, whether or not
    /// Hugging Face accepts it.
    pumas_token_saved: bool,
}

impl From<HfAuthStatus> for HfAuthOutcome {
    fn from(status: HfAuthStatus) -> Self {
        Self {
            success: true,
            authenticated: status.authenticated,
            username: status.username,
            token_source: status.token_source,
            token_store: status.token_store.map(SecretStoreStatusWire::from),
            legacy_token_file: status.legacy_token_file.map(|file| LegacyTokenFileWire {
                path: file.path,
                reason: file.reason,
            }),
            pumas_token_saved: status.pumas_token_saved,
        }
    }
}

/// Whether secrets can be saved in the OS keychain, with the reason when not.
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum SecretStoreStatusWire {
    Available,
    Unavailable { reason: String },
}

impl From<pumas_library::secret_store::SecretStoreStatus> for SecretStoreStatusWire {
    fn from(status: pumas_library::secret_store::SecretStoreStatus) -> Self {
        match status {
            pumas_library::secret_store::SecretStoreStatus::Available => Self::Available,
            pumas_library::secret_store::SecretStoreStatus::Unavailable { reason } => {
                Self::Unavailable { reason }
            }
        }
    }
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct LegacyTokenFileWire {
    path: String,
    reason: String,
}

/// Where the GitHub API token comes from, and whether one can be saved.
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct GitHubTokenOutcome {
    #[cfg_attr(feature = "export-contract", schemars(extend("const" = true)))]
    success: bool,
    /// `env_var` (`PUMAS_GITHUB_TOKEN`), `env_var_unusable` (set but not a
    /// usable token: requests are anonymous), `pumas_keychain`, or none.
    token_source: Option<String>,
    saved_token: bool,
    token_store: SecretStoreStatusWire,
}

impl From<pumas_library::GitHubTokenStatus> for GitHubTokenOutcome {
    fn from(status: pumas_library::GitHubTokenStatus) -> Self {
        Self {
            success: true,
            token_source: status.token_source,
            saved_token: status.saved_token,
            token_store: status.token_store.into(),
        }
    }
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RemoveOrphanedLinksOutcome {
    success: bool,
    removed: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(feature = "export-contract", schemars(default))]
    left: Vec<LinkLeftInPlace>,
}

/// Validated desktop projection retaining the standalone core report shape.
#[derive(Serialize)]
#[serde(transparent)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct LinkHealthOutcome(LinkHealthResponse);

impl TryFrom<LinkHealthResponse> for LinkHealthOutcome {
    type Error = PumasError;

    fn try_from(report: LinkHealthResponse) -> Result<Self, Self::Error> {
        let expected_status = if report.broken_links.is_empty() {
            "healthy"
        } else {
            "degraded"
        };
        if !report.success
            || report.error.is_some()
            || report.status != expected_status
            || report.total_links as u128 > MAX_JS_SAFE_INTEGER as u128
            || report.healthy_links as u128 > MAX_JS_SAFE_INTEGER as u128
            || report.healthy_links.checked_add(report.broken_links.len())
                != Some(report.total_links)
        {
            return Err(invalid_domain_outcome("link health report"));
        }
        Ok(Self(report))
    }
}

impl RemoveOrphanedLinksOutcome {
    pub(crate) const fn new(removed: usize, left: Vec<LinkLeftInPlace>) -> Self {
        Self {
            success: true,
            removed,
            left,
        }
    }
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct FileLinkCountOutcome {
    success: bool,
    count: u64,
}

impl FileLinkCountOutcome {
    pub(crate) const fn new(count: u64) -> Self {
        Self {
            success: true,
            count,
        }
    }
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct FilesWritableOutcome {
    success: bool,
    results: Vec<FileWritableOutcome>,
}

impl FilesWritableOutcome {
    pub(crate) fn new(results: Vec<FileWritableOutcome>) -> Self {
        Self {
            success: true,
            results,
        }
    }
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct FileWritableOutcome {
    path: String,
    writable: bool,
}

impl FileWritableOutcome {
    pub(crate) fn new(path: String, writable: bool) -> Self {
        Self { path, writable }
    }
}

/// `finish_retained_import`: whether the index now acknowledges the Ready
/// publication, or already did.
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct FinishRetainedImportOutcome {
    success: bool,
    outcome: FinishedRetainedImport,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub(crate) enum FinishedRetainedImport {
    Acknowledged,
    AlreadyReady,
}

impl FinishRetainedImportOutcome {
    pub(crate) fn new(outcome: pumas_library::model_library::RetainedImportOutcome) -> Self {
        use pumas_library::model_library::RetainedImportOutcome as Outcome;
        Self {
            success: true,
            outcome: match outcome {
                Outcome::Acknowledged => FinishedRetainedImport::Acknowledged,
                Outcome::AlreadyReady => FinishedRetainedImport::AlreadyReady,
            },
        }
    }
}

#[derive(Serialize)]
pub(crate) struct ModelDeclarationsOutcome {
    success: bool,
    resolution: pumas_library::DeclarationResolution,
}

impl ModelDeclarationsOutcome {
    pub(crate) fn new(resolution: pumas_library::DeclarationResolution) -> Self {
        Self {
            success: true,
            resolution,
        }
    }
}

/// The parts a model's runtimes need, what is connected and which library
/// files could fill each one.
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ModelPartsOutcome {
    success: bool,
    parts: pumas_library::model_library::parts::ModelParts,
}

impl ModelPartsOutcome {
    pub(crate) fn new(parts: pumas_library::model_library::parts::ModelParts) -> Self {
        Self {
            success: true,
            parts,
        }
    }
}

/// A model's component declaration (ADR 0011, ADR 0012), absent when it has none.
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ModelComponentsOutcome {
    success: bool,
    components: Option<pumas_library::model_library::components::ModelComponents>,
}

impl ModelComponentsOutcome {
    pub(crate) fn new(
        components: Option<pumas_library::model_library::components::ModelComponents>,
    ) -> Self {
        Self {
            success: true,
            components,
        }
    }
}

/// Whether clearing removed a component declaration.
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ClearedModelComponentsOutcome {
    success: bool,
    cleared: bool,
}

impl ClearedModelComponentsOutcome {
    pub(crate) fn new(cleared: bool) -> Self {
        Self {
            success: true,
            cleared,
        }
    }
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConversionStartedOutcome {
    success: bool,
    conversion_id: String,
}

impl ConversionStartedOutcome {
    pub(crate) fn new(conversion_id: String) -> Result<Self, PumasError> {
        if conversion_id.trim().is_empty() || conversion_id.len() > MAX_IDENTIFIER_BYTES {
            return Err(invalid_domain_outcome("started conversion ID"));
        }
        Ok(Self {
            success: true,
            conversion_id,
        })
    }
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConversionProgressResponse {
    success: bool,
    progress: Option<ConversionProgressOutcome>,
}

// Lexical projection of the core's canonical hyphenated UUID identity. No UUID
// version or provenance is inferred here; operation ownership stays in core.
fn canonical_setup_id(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
            }
        })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
struct ConversionSetupSnapshotOutcome {
    operation_id: String,
    status: ConversionSetupStatus,
    error: Option<Cow<'static, str>>,
}

impl TryFrom<ConversionSetupSnapshot> for ConversionSetupSnapshotOutcome {
    type Error = PumasError;

    fn try_from(snapshot: ConversionSetupSnapshot) -> Result<Self, Self::Error> {
        if !canonical_setup_id(&snapshot.operation_id)
            || (snapshot.status == ConversionSetupStatus::Failed) != snapshot.error.is_some()
        {
            return Err(invalid_domain_outcome("conversion setup snapshot"));
        }
        Ok(Self {
            operation_id: snapshot.operation_id,
            status: snapshot.status,
            error: snapshot
                .error
                .map(|error| Cow::Owned(crate::public_text::public_reason(&error.to_string()))),
        })
    }
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConversionSetupStartedOutcome {
    success: bool,
    setup: ConversionSetupSnapshotOutcome,
}

impl ConversionSetupStartedOutcome {
    pub(crate) fn new(setup: ConversionSetupSnapshot) -> Result<Self, PumasError> {
        Ok(Self {
            success: true,
            setup: setup.try_into()?,
        })
    }
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConversionSetupStatusOutcome {
    success: bool,
    setup: Option<ConversionSetupSnapshotOutcome>,
}

impl ConversionSetupStatusOutcome {
    pub(crate) fn new(setup: Option<ConversionSetupSnapshot>) -> Result<Self, PumasError> {
        Ok(Self {
            success: true,
            setup: setup
                .map(ConversionSetupSnapshotOutcome::try_from)
                .transpose()?,
        })
    }
}

impl ConversionProgressResponse {
    pub(crate) fn new(progress: Option<ConversionProgress>) -> Result<Self, PumasError> {
        Ok(Self {
            success: true,
            progress: progress
                .map(ConversionProgressOutcome::try_from)
                .transpose()?,
        })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
struct ConversionProgressOutcome {
    conversion_id: String,
    source_model_id: String,
    direction: ConversionDirection,
    status: ConversionStatus,
    progress: Option<f32>,
    current_tensor: Option<String>,
    tensors_completed: Option<u32>,
    tensors_total: Option<u32>,
    bytes_written: Option<u64>,
    estimated_output_size: Option<u64>,
    target_quant: Option<String>,
    error: Option<Cow<'static, str>>,
    output_model_id: Option<String>,
    pipeline_step: Option<u32>,
    pipeline_steps_total: Option<u32>,
    pipeline_step_label: Option<String>,
}

impl TryFrom<ConversionProgress> for ConversionProgressOutcome {
    type Error = PumasError;

    fn try_from(progress: ConversionProgress) -> Result<Self, Self::Error> {
        if progress
            .progress
            .is_some_and(|value| !value.is_finite() || !(0.0..=1.0).contains(&value))
            || [progress.bytes_written, progress.estimated_output_size]
                .into_iter()
                .flatten()
                .any(|value| value > MAX_JS_SAFE_INTEGER)
        {
            return Err(invalid_domain_outcome(
                "conversion progress numeric evidence",
            ));
        }
        Ok(Self {
            conversion_id: progress.conversion_id,
            source_model_id: progress.source_model_id,
            direction: progress.direction,
            status: progress.status,
            progress: progress.progress,
            current_tensor: progress.current_tensor,
            tensors_completed: progress.tensors_completed,
            tensors_total: progress.tensors_total,
            bytes_written: progress.bytes_written,
            estimated_output_size: progress.estimated_output_size,
            target_quant: progress.target_quant,
            error: progress
                .error
                .map(|error| Cow::Owned(crate::public_text::public_reason(&error))),
            output_model_id: progress.output_model_id,
            pipeline_step: progress.pipeline_step,
            pipeline_steps_total: progress.pipeline_steps_total,
            pipeline_step_label: progress.pipeline_step_label,
        })
    }
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConversionCancelledOutcome {
    success: bool,
    cancelled: bool,
}

impl ConversionCancelledOutcome {
    pub(crate) const fn new(cancelled: bool) -> Self {
        Self {
            success: true,
            cancelled,
        }
    }
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConversionListOutcome {
    success: bool,
    conversions: Vec<ConversionProgressOutcome>,
}

impl ConversionListOutcome {
    pub(crate) fn new(conversions: Vec<ConversionProgress>) -> Result<Self, PumasError> {
        Ok(Self {
            success: true,
            conversions: conversions
                .into_iter()
                .map(ConversionProgressOutcome::try_from)
                .collect::<Result<_, _>>()?,
        })
    }
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConversionEnvironmentOutcome {
    success: bool,
    ready: bool,
}

impl ConversionEnvironmentOutcome {
    pub(crate) const fn new(ready: bool) -> Self {
        Self {
            success: true,
            ready,
        }
    }
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct SupportedQuantTypesOutcome {
    success: bool,
    quant_types: Vec<QuantOption>,
}

impl SupportedQuantTypesOutcome {
    pub(crate) fn new(quant_types: Vec<QuantOption>) -> Result<Self, PumasError> {
        if quant_types
            .iter()
            .any(|option| !option.bits_per_weight.is_finite() || option.bits_per_weight < 0.0)
        {
            return Err(invalid_domain_outcome("quantization bits per weight"));
        }
        Ok(Self {
            success: true,
            quant_types,
        })
    }
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct BackendStatusOutcome {
    success: bool,
    backends: Vec<BackendStatus>,
}

impl BackendStatusOutcome {
    pub(crate) const fn new(backends: Vec<BackendStatus>) -> Self {
        Self {
            success: true,
            backends,
        }
    }
}

#[derive(Serialize)]
#[serde(untagged)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) enum DownloadStartedOutcome {
    Started(DownloadStartedSuccess),
    Failed(DownloadStartedFailure),
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct DownloadStartedSuccess {
    success: bool,
    download_id: String,
    #[serde(rename = "selectedArtifactId")]
    selected_artifact_id: Option<String>,
    #[serde(rename = "artifactId")]
    artifact_id: Option<String>,
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct DownloadStartedFailure {
    success: bool,
    error: Cow<'static, str>,
    /// Why the chosen library volume was refused, when that is the reason.
    #[serde(skip_serializing_if = "Option::is_none")]
    volume_refusal: Option<VolumeRefusalCode>,
}

impl DownloadStartedOutcome {
    pub(crate) fn started(download_id: String, selected_artifact_id: Option<String>) -> Self {
        Self::Started(DownloadStartedSuccess {
            success: true,
            download_id,
            selected_artifact_id: selected_artifact_id.clone(),
            artifact_id: selected_artifact_id,
        })
    }

    pub(crate) fn failed(error: &PumasError) -> Self {
        Self::Failed(DownloadStartedFailure {
            success: false,
            error: PublicError::from(error).message,
            volume_refusal: match error {
                PumasError::VolumeRefused { code, .. } => Some(*code),
                _ => None,
            },
        })
    }
}

#[derive(Serialize)]
#[serde(untagged)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) enum DownloadStatusOutcome {
    Found(Box<DownloadStatusFoundOutcome>),
    Missing(DownloadStatusMissingOutcome),
}

impl DownloadStatusOutcome {
    #[cfg(any(feature = "export-contract", test))]
    pub(crate) fn new(progress: Option<ModelDownloadProgress>) -> Result<Self, PumasError> {
        Self::new_diagnosed(progress).map_err(DownloadProgressFailure::into_domain)
    }

    pub(crate) fn new_diagnosed(
        progress: Option<ModelDownloadProgress>,
    ) -> Result<Self, DownloadProgressFailure> {
        Ok(match progress {
            Some(progress) => Self::Found(Box::new(DownloadStatusFoundOutcome {
                success: true,
                progress: DownloadProgressOutcome::try_diagnosed(progress)?,
            })),
            None => Self::Missing(DownloadStatusMissingOutcome {
                success: false,
                error: Cow::Borrowed("Download not found"),
            }),
        })
    }
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct DownloadStatusFoundOutcome {
    success: bool,
    #[serde(flatten)]
    progress: DownloadProgressOutcome,
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct DownloadStatusMissingOutcome {
    success: bool,
    error: Cow<'static, str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
struct DownloadProgressOutcome {
    download_id: String,
    library_model_id: Option<String>,
    repo_id: Option<String>,
    selected_artifact_id: Option<String>,
    model_name: Option<String>,
    model_type: Option<String>,
    status: DownloadStatus,
    progress: Option<f32>,
    downloaded_bytes: Option<u64>,
    total_bytes: Option<u64>,
    speed: Option<f64>,
    eta_seconds: Option<f64>,
    retry_attempt: Option<u32>,
    retry_limit: Option<u32>,
    retrying: Option<bool>,
    next_retry_delay_seconds: Option<f64>,
    error: Option<Cow<'static, str>>,
    /// Non-fatal events, oldest first; never a failure (`error` is).
    notices: Vec<String>,
    /// The library volume its files go to. Absent for the main drive.
    #[serde(skip_serializing_if = "Option::is_none")]
    volume_id: Option<String>,
    /// Why it waits for that volume; it goes on by itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    waiting_for_volume: Option<String>,
}

/// Private, closed diagnostics; no domain values or messages reach logs or wire.
pub(crate) enum DownloadProgressFailure {
    LibraryModelId,
    NumericEvidence,
}

impl DownloadProgressFailure {
    pub(crate) const fn category(&self) -> &'static str {
        match self {
            Self::LibraryModelId => "library_model_id",
            Self::NumericEvidence => "numeric_evidence",
        }
    }

    pub(crate) fn into_domain(self) -> PumasError {
        invalid_domain_outcome(match self {
            Self::LibraryModelId => "download library model ID",
            Self::NumericEvidence => "download progress numeric evidence",
        })
    }
}

impl DownloadProgressOutcome {
    fn try_diagnosed(progress: ModelDownloadProgress) -> Result<Self, DownloadProgressFailure> {
        if progress
            .library_model_id
            .as_deref()
            .is_some_and(|model_id| DownloadRecoveryModelId::parse(model_id).is_none())
        {
            return Err(DownloadProgressFailure::LibraryModelId);
        }
        if [progress.downloaded_bytes, progress.total_bytes]
            .into_iter()
            .flatten()
            .any(|value| value > MAX_JS_SAFE_INTEGER)
            || progress
                .progress
                .is_some_and(|value| !value.is_finite() || !(0.0..=1.0).contains(&value))
            || [
                progress.speed,
                progress.eta_seconds,
                progress.next_retry_delay_seconds,
            ]
            .into_iter()
            .flatten()
            .any(|value| !value.is_finite() || value < 0.0)
        {
            return Err(DownloadProgressFailure::NumericEvidence);
        }
        Ok(Self {
            download_id: progress.download_id,
            library_model_id: progress.library_model_id,
            repo_id: progress.repo_id,
            selected_artifact_id: progress.selected_artifact_id,
            model_name: progress.model_name,
            model_type: progress.model_type,
            status: progress.status,
            progress: progress.progress,
            downloaded_bytes: progress.downloaded_bytes,
            total_bytes: progress.total_bytes,
            speed: progress.speed,
            eta_seconds: progress.eta_seconds,
            retry_attempt: progress.retry_attempt,
            retry_limit: progress.retry_limit,
            retrying: progress.retrying,
            next_retry_delay_seconds: progress.next_retry_delay_seconds,
            error: progress
                .error
                .map(|error| Cow::Owned(crate::public_text::public_reason(&error))),
            notices: progress
                .notices
                .iter()
                .map(|notice| crate::public_text::public_reason(notice))
                .collect(),
            volume_id: progress.volume_id,
            waiting_for_volume: progress
                .waiting_for_volume
                .map(|reason| crate::public_text::public_reason(&reason)),
        })
    }
}

impl TryFrom<ModelDownloadProgress> for DownloadProgressOutcome {
    type Error = PumasError;

    fn try_from(progress: ModelDownloadProgress) -> Result<Self, Self::Error> {
        Self::try_diagnosed(progress).map_err(DownloadProgressFailure::into_domain)
    }
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct DownloadMutationOutcome {
    success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-contract", schemars(with = "String"))]
    error: Option<Cow<'static, str>>,
    /// Why a resume found nothing to resume, beside its `error` sentence:
    /// `download_not_found`, `download_pausing`, `download_active`,
    /// `download_completed`, `download_cancelled` or `download_not_resumable`.
    /// Consumers ignore codes they do not know.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-contract", schemars(with = "String"))]
    reason_code: Option<&'static str>,
}

impl DownloadMutationOutcome {
    pub(crate) const fn completed(success: bool) -> Self {
        Self {
            success,
            error: if success {
                None
            } else {
                Some(Cow::Borrowed("Download not found"))
            },
            reason_code: None,
        }
    }

    /// A resume that found nothing to resume, when the download's state
    /// could not be read to say why.
    pub(crate) const fn not_resumed_unread() -> Self {
        Self {
            success: false,
            error: Some(Cow::Borrowed(
                "The download could not be resumed in its current state.",
            )),
            reason_code: Some("download_not_resumable"),
        }
    }

    /// A resume that found nothing to resume, saying why from the
    /// download's state when it answered.
    pub(crate) fn not_resumed(progress: Option<&ModelDownloadProgress>) -> Self {
        let Some(progress) = progress else {
            return Self {
                success: false,
                error: Some(Cow::Borrowed("Download not found")),
                reason_code: Some("download_not_found"),
            };
        };
        let name = [progress.model_name.as_deref(), progress.repo_id.as_deref()]
            .into_iter()
            .flatten()
            .map(str::trim)
            .find(|name| !name.is_empty())
            .unwrap_or("The download");
        let name = crate::public_text::public_reason(name);
        let (reason_code, error) = match progress.status {
            DownloadStatus::Pausing => (
                "download_pausing",
                format!("{name} is still pausing. Resume it once it shows as paused."),
            ),
            DownloadStatus::Queued => (
                "download_active",
                format!("{name} is already queued to download."),
            ),
            DownloadStatus::Downloading => {
                ("download_active", format!("{name} is already downloading."))
            }
            DownloadStatus::Completed => (
                "download_completed",
                format!("{name} has already finished downloading."),
            ),
            DownloadStatus::Cancelling => (
                "download_cancelled",
                format!("{name} is being cancelled. Start the download again to fetch it."),
            ),
            DownloadStatus::Cancelled => (
                "download_cancelled",
                format!("{name} was cancelled. Start the download again to fetch it."),
            ),
            DownloadStatus::Paused | DownloadStatus::Error => (
                "download_not_resumable",
                format!("{name} could not be resumed in its current state."),
            ),
        };
        Self {
            success: false,
            error: Some(Cow::Owned(error)),
            reason_code: Some(reason_code),
        }
    }
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct DownloadListOutcome {
    success: bool,
    downloads: Vec<DownloadProgressOutcome>,
}

/// Pushed download state (`/events/model-download-updates`).
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ModelDownloadUpdateOutcome {
    cursor: String,
    snapshot: ModelDownloadSnapshotOutcome,
    stale_cursor: bool,
    snapshot_required: bool,
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ModelDownloadSnapshotOutcome {
    cursor: String,
    revision: u64,
    downloads: Vec<DownloadProgressOutcome>,
}

/// Push delivery uses the same validated and redacted progress as polling.
pub(crate) fn project_download_notification(
    notification: &pumas_library::models::ModelDownloadUpdateNotification,
) -> Result<ModelDownloadUpdateOutcome, PumasError> {
    let downloads = DownloadListOutcome::new(notification.snapshot.downloads.clone())?;
    Ok(ModelDownloadUpdateOutcome {
        cursor: notification.cursor.clone(),
        snapshot: ModelDownloadSnapshotOutcome {
            cursor: notification.snapshot.cursor.clone(),
            revision: notification.snapshot.revision,
            downloads: downloads.downloads,
        },
        stale_cursor: notification.stale_cursor,
        snapshot_required: notification.snapshot_required,
    })
}

impl DownloadListOutcome {
    pub(crate) fn new(downloads: Vec<ModelDownloadProgress>) -> Result<Self, PumasError> {
        Ok(Self {
            success: true,
            downloads: downloads
                .into_iter()
                .map(DownloadProgressOutcome::try_from)
                .collect::<Result<_, _>>()?,
        })
    }
}

/// Additive Full-profile lookup. Migration is only an observation from this read.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ModelLookupParams {
    model_id: String,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) enum ModelLookupResolutionWire {
    Found,
    Reclassified { replacement_model_id: String },
    Missing,
}

#[derive(Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ModelLookupOutcome {
    contract_version: u32,
    requested_model_id: String,
    resolution: ModelLookupResolutionWire,
}

impl From<pumas_library::models::ModelLookupReport> for ModelLookupOutcome {
    fn from(report: pumas_library::models::ModelLookupReport) -> Self {
        use pumas_library::models::ModelLookupResolution;
        Self {
            contract_version: report.contract_version,
            requested_model_id: report.requested_model_id,
            resolution: match report.resolution {
                ModelLookupResolution::Found => ModelLookupResolutionWire::Found,
                ModelLookupResolution::Missing => ModelLookupResolutionWire::Missing,
                ModelLookupResolution::Reclassified {
                    replacement_model_id,
                } => ModelLookupResolutionWire::Reclassified {
                    replacement_model_id,
                },
            },
        }
    }
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ModelsOutcome {
    success: bool,
    models: BTreeMap<String, CatalogModel>,
    /// Records the catalog could not project, each with its reason. One bad
    /// record never hides the rest of the library.
    unavailable_records: Vec<UnavailableCatalogRecord>,
}

/// A library record left out of a catalog projection, and why.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct UnavailableCatalogRecord {
    model_id: String,
    reason: String,
    /// The library's own diagnosis code when it recorded one (for example
    /// `import_publication_finalization_pending`).
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<String>,
    /// The operation that can repair the record, when one exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    recovery: Option<CatalogRecordRecovery>,
}

/// A supported repair for a record the catalog left out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub(crate) enum CatalogRecordRecovery {
    /// `finish_retained_import`: Ready on disk, final index commit never
    /// acknowledged.
    FinishRetainedImport,
}

/// The copied-publication diagnosis the library recorded for a record, as
/// `(code, message)`. Those gates are what leave a record unprojectable;
/// other validation errors describe projectable models.
fn recorded_diagnosis(metadata: &Value) -> Option<(String, String)> {
    let error = metadata.get("validation_errors")?.as_array()?.first()?;
    let code = error.get("code")?.as_str()?;
    code.starts_with("import_publication").then(|| {
        Some((
            code.to_string(),
            error.get("message")?.as_str()?.to_string(),
        ))
    })?
}

impl UnavailableCatalogRecord {
    /// The library's recorded diagnosis outranks the projection error it
    /// causes: a retained publication is reported as such, not as the
    /// missing projection field it leaves behind.
    fn new(model_id: &str, diagnosis: Option<(String, String)>, error: &PumasError) -> Self {
        let recovery = diagnosis
            .as_ref()
            .filter(|(code, _)| code == "import_publication_finalization_pending")
            .map(|_| CatalogRecordRecovery::FinishRetainedImport);
        let (code, reason) = match diagnosis {
            Some((code, message)) => (Some(bounded_report_text(&code)), message),
            None => (None, error.to_string()),
        };
        Self {
            model_id: bounded_report_text(model_id),
            reason: bounded_report_text(&reason),
            code,
            recovery,
        }
    }
}

/// Report text that fits the catalog's identifier bound, cut on a character
/// boundary.
fn bounded_report_text(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.len() <= MAX_IDENTIFIER_BYTES {
        return trimmed.to_string();
    }
    let mut end = MAX_IDENTIFIER_BYTES;
    while !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    trimmed[..end].to_string()
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct VersionStatusOutcome {
    success: bool,
    status: RuntimeVersionStatus,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RuntimeVersionStatus {
    pub(crate) installed_count: usize,
    pub(crate) active_version: Option<String>,
    pub(crate) default_version: Option<String>,
    pub(crate) versions: BTreeMap<String, RuntimeVersionEntry>,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RuntimeVersionEntry {
    pub(crate) is_active: bool,
    pub(crate) dependencies: RuntimeVersionDependencies,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize, Default)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RuntimeVersionDependencies {
    pub(crate) installed: Vec<String>,
    pub(crate) missing: Vec<String>,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
impl VersionStatusOutcome {
    pub(crate) fn new(status: RuntimeVersionStatus) -> pumas_library::Result<Self> {
        if status.installed_count as u128 > MAX_JS_SAFE_INTEGER as u128 {
            return Err(invalid_domain_outcome("runtime version status"));
        }
        Ok(Self {
            success: true,
            status,
        })
    }
}

#[cfg(any(feature = "export-contract", test))]
fn version_status_fixture() -> RuntimeVersionStatus {
    RuntimeVersionStatus {
        installed_count: 2,
        active_version: Some(" vλ.1 ".into()),
        default_version: Some("v2".into()),
        versions: BTreeMap::from([
            (
                " vλ.1 ".into(),
                RuntimeVersionEntry {
                    is_active: true,
                    dependencies: RuntimeVersionDependencies {
                        installed: vec![
                            " exact dependency λ ".into(),
                            "torch".into(),
                            "torch".into(),
                        ],
                        missing: vec!["missing>=1".into()],
                    },
                },
            ),
            (
                "v2".into(),
                RuntimeVersionEntry {
                    is_active: false,
                    dependencies: RuntimeVersionDependencies::default(),
                },
            ),
        ]),
    }
}

#[cfg(test)]
mod version_status_tests {
    use super::*;

    #[test]
    fn version_status_matches_previous_wrapper_and_preserves_nulls() {
        let previous_populated = serde_json::json!({
            "installedCount": 2,
            "activeVersion": " vλ.1 ",
            "defaultVersion": "v2",
            "versions": {
                " vλ.1 ": {"isActive": true, "dependencies": {
                    "installed": [" exact dependency λ ", "torch", "torch"],
                    "missing": ["missing>=1"]
                }},
                "v2": {"isActive": false, "dependencies": {"installed": [], "missing": []}}
            }
        });
        let previous_empty = serde_json::json!({
            "installedCount": 0, "activeVersion": null, "defaultVersion": null, "versions": {}
        });
        for (status, previous_raw) in [
            (version_status_fixture(), previous_populated),
            (RuntimeVersionStatus::default(), previous_empty),
        ] {
            assert_eq!(serde_json::to_value(&status).unwrap(), previous_raw);
            let previous = crate::wrapper::wrap_response("get_version_status", previous_raw);
            let outcome = VersionStatusOutcome::new(status).unwrap();
            assert_eq!(serde_json::to_value(&outcome).unwrap(), previous);
            #[cfg(feature = "inference-plugins")]
            {
                let rpc = RpcOutcome::VersionStatus(outcome);
                assert!(!rpc.uses_response_wrapper());
                assert_eq!(rpc.into_value().unwrap(), previous);
            }
        }
    }

    #[test]
    fn version_status_rejects_unrepresentable_count() {
        if let Ok(installed_count) = usize::try_from(MAX_JS_SAFE_INTEGER + 1) {
            assert!(VersionStatusOutcome::new(RuntimeVersionStatus {
                installed_count,
                ..RuntimeVersionStatus::default()
            })
            .is_err());
        }
    }
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct VersionInfoOutcome {
    success: bool,
    info: RuntimeVersionInfo,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RuntimeVersionInfo {
    tag: String,
    installed: bool,
    size: (),
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
impl VersionInfoOutcome {
    pub(crate) fn new(tag: String, installed: bool) -> Self {
        Self {
            success: true,
            info: RuntimeVersionInfo {
                tag,
                installed,
                size: (),
            },
        }
    }
}

#[cfg(test)]
mod version_info_tests {
    use super::*;

    #[test]
    fn version_info_matches_previous_wrapper_and_preserves_exact_facts() {
        for (tag, installed) in [(" vλ.1 ", true), ("", false)] {
            let raw = serde_json::json!({"tag": tag, "installed": installed, "size": null});
            let previous = crate::wrapper::wrap_response("get_version_info", raw);
            let outcome = VersionInfoOutcome::new(tag.into(), installed);
            assert_eq!(serde_json::to_value(&outcome).unwrap(), previous);
            #[cfg(feature = "inference-plugins")]
            {
                let rpc = RpcOutcome::VersionInfo(outcome);
                assert!(!rpc.uses_response_wrapper());
                assert_eq!(rpc.into_value().unwrap(), previous);
            }
        }
    }
}

/// Raw nullable progress snapshot, retaining the core producer's camelCase wire.
#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[serde(transparent)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct InstallationProgressOutcome(Option<RuntimeInstallationProgress>);

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RuntimeInstallationProgress {
    tag: String,
    started_at: String,
    stage: RuntimeInstallationStage,
    stage_progress: Option<f32>,
    overall_progress: Option<f32>,
    current_item: Option<String>,
    download_source_url: Option<String>,
    download_active: bool,
    download_measurement_available: Option<bool>,
    download_speed: Option<f64>,
    eta_seconds: Option<f64>,
    total_size: Option<u64>,
    downloaded_bytes: u64,
    dependency_count: Option<u32>,
    completed_dependencies: u32,
    completed_items: Vec<RuntimeInstallationProgressItem>,
    error: Option<String>,
    completed_at: Option<String>,
    success: Option<bool>,
    log_path: Option<String>,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
enum RuntimeInstallationStage {
    Resolving,
    Download,
    Extract,
    Venv,
    Dependencies,
    Setup,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
struct RuntimeInstallationProgressItem {
    name: String,
    #[serde(rename = "type")]
    item_type: String,
    size: Option<u64>,
    completed_at: String,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
impl InstallationProgressOutcome {
    pub(crate) fn new(
        value: Option<pumas_library::models::InstallationProgress>,
    ) -> pumas_library::Result<Self> {
        let Some(value) = value else {
            return Ok(Self(None));
        };
        if value
            .total_size
            .into_iter()
            .chain(value.downloaded_bytes)
            .chain(
                value
                    .completed_items
                    .iter()
                    .flatten()
                    .filter_map(|item| item.size),
            )
            .any(|size| size > MAX_JS_SAFE_INTEGER)
        {
            return Err(invalid_domain_outcome("installation progress"));
        }
        use pumas_library::models::InstallationStage;
        // The runtime tracker always populates these fields for an existing snapshot.
        let missing = || invalid_domain_outcome("installation progress");
        Ok(Self(Some(RuntimeInstallationProgress {
            tag: value.tag.ok_or_else(missing)?,
            started_at: value.started_at.ok_or_else(missing)?,
            stage: match value.stage.ok_or_else(missing)? {
                InstallationStage::Resolving => RuntimeInstallationStage::Resolving,
                InstallationStage::Download => RuntimeInstallationStage::Download,
                InstallationStage::Extract => RuntimeInstallationStage::Extract,
                InstallationStage::Venv => RuntimeInstallationStage::Venv,
                InstallationStage::Dependencies => RuntimeInstallationStage::Dependencies,
                InstallationStage::Setup => RuntimeInstallationStage::Setup,
            },
            // serde_json historically represents nonfinite optional floats as null.
            stage_progress: value.stage_progress.filter(|value| value.is_finite()),
            overall_progress: value.overall_progress.filter(|value| value.is_finite()),
            current_item: value.current_item,
            download_source_url: value.download_source_url,
            download_active: value.download_active,
            download_measurement_available: value.download_measurement_available,
            download_speed: value.download_speed.filter(|value| value.is_finite()),
            eta_seconds: value.eta_seconds.filter(|value| value.is_finite()),
            total_size: value.total_size,
            downloaded_bytes: value.downloaded_bytes.ok_or_else(missing)?,
            dependency_count: value.dependency_count,
            completed_dependencies: value.completed_dependencies.ok_or_else(missing)?,
            completed_items: value
                .completed_items
                .ok_or_else(missing)?
                .into_iter()
                .map(|item| RuntimeInstallationProgressItem {
                    name: item.name,
                    item_type: item.item_type,
                    size: item.size,
                    completed_at: item.completed_at,
                })
                .collect(),
            error: value.error,
            completed_at: value.completed_at,
            success: value.success,
            log_path: value.log_path,
        })))
    }
}

#[cfg(any(feature = "export-contract", test))]
fn installation_progress_fixture() -> pumas_library::models::InstallationProgress {
    use pumas_library::models::{
        InstallationProgress, InstallationProgressItem, InstallationStage,
    };
    InstallationProgress {
        tag: Some(" vλ.1 ".into()),
        started_at: Some("started".into()),
        stage: Some(InstallationStage::Dependencies),
        stage_progress: Some(125.5),
        overall_progress: Some(107.25),
        current_item: Some("torch".into()),
        download_source_url: Some("https://download.pytorch.org/whl/cu134/torch-2.14.0.whl".into()),
        download_active: true,
        download_measurement_available: Some(true),
        download_speed: Some(42.5),
        eta_seconds: Some(0.5),
        total_size: Some(1024),
        downloaded_bytes: Some(512),
        dependency_count: Some(2),
        completed_dependencies: Some(1),
        completed_items: Some(vec![InstallationProgressItem {
            name: "torch".into(),
            item_type: "package".into(),
            size: None,
            completed_at: "item done".into(),
        }]),
        error: None,
        completed_at: None,
        success: None,
        log_path: Some("runtime/install.log".into()),
    }
}

#[cfg(test)]
mod installation_progress_contract_tests {
    use super::*;

    #[test]
    fn installation_progress_rejects_missing_tracker_fields() {
        for field in 0..6 {
            let mut value = installation_progress_fixture();
            match field {
                0 => value.tag = None,
                1 => value.started_at = None,
                2 => value.stage = None,
                3 => value.downloaded_bytes = None,
                4 => value.completed_dependencies = None,
                _ => value.completed_items = None,
            }
            assert!(
                InstallationProgressOutcome::new(Some(value)).is_err(),
                "field {field}"
            );
        }
    }

    #[test]
    fn installation_progress_preserves_literal_wire_and_null() {
        let value = installation_progress_fixture();
        let expected = serde_json::json!({"tag":" vλ.1 ","startedAt":"started","stage":"dependencies","stageProgress":125.5,"overallProgress":107.25,"currentItem":"torch","downloadSourceUrl":"https://download.pytorch.org/whl/cu134/torch-2.14.0.whl","downloadActive":true,"downloadMeasurementAvailable":true,"downloadSpeed":42.5,"etaSeconds":0.5,"totalSize":1024,"downloadedBytes":512,"dependencyCount":2,"completedDependencies":1,"completedItems":[{"name":"torch","type":"package","size":null,"completedAt":"item done"}],"error":null,"completedAt":null,"success":null,"logPath":"runtime/install.log"});
        assert_eq!(serde_json::to_value(&value).unwrap(), expected);
        let outcome = InstallationProgressOutcome::new(Some(value)).unwrap();
        assert_eq!(serde_json::to_value(&outcome).unwrap(), expected);
        #[cfg(feature = "inference-plugins")]
        {
            let rpc = RpcOutcome::InstallationProgress(Box::new(outcome));
            assert!(!rpc.uses_response_wrapper());
            assert_eq!(rpc.into_value().unwrap(), expected);
        }
        assert_eq!(
            serde_json::to_value(InstallationProgressOutcome::new(None).unwrap()).unwrap(),
            Value::Null
        );
    }

    #[test]
    fn resolving_progress_stage_has_an_explicit_wire_value() {
        use pumas_library::models::InstallationStage;
        let mut value = installation_progress_fixture();
        value.stage = Some(InstallationStage::Resolving);
        let encoded =
            serde_json::to_value(InstallationProgressOutcome::new(Some(value)).unwrap()).unwrap();
        assert_eq!(encoded["stage"], "resolving");
        #[cfg(feature = "export-contract")]
        {
            let schema = desktop_contract_schema().unwrap();
            assert!(
                schema["schemas"]["InstallationProgressOutcome"]["definitions"]
                    ["RuntimeInstallationStage"]["enum"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|stage| stage == "resolving")
            );
        }
    }

    #[test]
    fn installation_progress_preserves_terminal_and_nonfinite_wire() {
        for success in [false, true] {
            let mut value = installation_progress_fixture();
            value.completed_at = Some("done".into());
            value.success = Some(success);
            value.error = (!success).then(|| "failed".into());
            value.stage_progress = Some(f32::NAN);
            value.overall_progress = Some(f32::INFINITY);
            value.download_speed = Some(f64::NEG_INFINITY);
            value.eta_seconds = Some(f64::NAN);
            let previous = serde_json::to_value(&value).unwrap();
            assert!(previous["stageProgress"].is_null());
            assert_eq!(
                serde_json::to_value(InstallationProgressOutcome::new(Some(value)).unwrap())
                    .unwrap(),
                previous
            );
        }
    }

    #[test]
    fn installation_progress_checks_nested_safe_integer_boundaries() {
        for size in [0, MAX_JS_SAFE_INTEGER, MAX_JS_SAFE_INTEGER + 1, u64::MAX] {
            for field in 0..3 {
                let mut value = installation_progress_fixture();
                match field {
                    0 => value.total_size = Some(size),
                    1 => value.downloaded_bytes = Some(size),
                    _ => value.completed_items.as_mut().unwrap()[0].size = Some(size),
                }
                assert_eq!(
                    InstallationProgressOutcome::new(Some(value)).is_ok(),
                    size <= MAX_JS_SAFE_INTEGER
                );
            }
        }
    }
}

/// Raw validation result: validation can remove stale registry entries.
#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ValidateInstallationsOutcome {
    removed_tags: Vec<String>,
    orphaned_dirs: Vec<std::path::PathBuf>,
    valid_count: usize,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
impl ValidateInstallationsOutcome {
    pub(crate) fn new(
        removed_tags: Vec<String>,
        orphaned_dirs: Vec<std::path::PathBuf>,
        valid_count: usize,
    ) -> pumas_library::Result<Self> {
        if valid_count as u128 > MAX_JS_SAFE_INTEGER as u128 {
            return Err(invalid_domain_outcome("installation validation"));
        }
        Ok(Self {
            removed_tags,
            orphaned_dirs,
            valid_count,
        })
    }
}

#[cfg(any(feature = "export-contract", test))]
fn validate_installations_fixture() -> ValidateInstallationsOutcome {
    ValidateInstallationsOutcome::new(
        vec![" vλ.1 ".into(), "v2".into(), "v2".into(), String::new()],
        vec![
            " runtime λ/old ".into(),
            "relative/../orphan".into(),
            "relative/../orphan".into(),
        ],
        2,
    )
    .unwrap()
}

#[cfg(test)]
mod validate_installations_tests {
    use super::*;

    #[test]
    fn validate_installations_matches_previous_raw_wire() {
        for (outcome, previous_raw) in [
            (
                validate_installations_fixture(),
                serde_json::json!({
                    "removed_tags": [" vλ.1 ", "v2", "v2", ""],
                    "orphaned_dirs": [" runtime λ/old ", "relative/../orphan", "relative/../orphan"],
                    "valid_count": 2,
                }),
            ),
            (
                ValidateInstallationsOutcome::new(vec![], vec![], 0).unwrap(),
                serde_json::json!({"removed_tags": [], "orphaned_dirs": [], "valid_count": 0}),
            ),
        ] {
            #[cfg(feature = "inference-plugins")]
            {
                let producer = pumas_app_manager::version_manager::ValidationResult {
                    removed_tags: outcome.removed_tags.clone(),
                    orphaned_dirs: outcome.orphaned_dirs.clone(),
                    valid_count: outcome.valid_count,
                };
                assert_eq!(serde_json::to_value(producer).unwrap(), previous_raw);
            }
            assert_eq!(serde_json::to_value(&outcome).unwrap(), previous_raw);
            let previous = crate::wrapper::wrap_response("validate_installations", previous_raw);
            assert_eq!(serde_json::to_value(&outcome).unwrap(), previous);
            #[cfg(feature = "inference-plugins")]
            {
                let rpc = RpcOutcome::ValidateInstallations(outcome);
                assert!(!rpc.uses_response_wrapper());
                assert_eq!(rpc.into_value().unwrap(), previous);
            }
        }
    }

    #[test]
    fn validate_installations_enforces_safe_count() {
        if let Ok(count) = usize::try_from(MAX_JS_SAFE_INTEGER) {
            let outcome = ValidateInstallationsOutcome::new(vec![], vec![], count).unwrap();
            assert_eq!(
                serde_json::to_value(outcome).unwrap()["valid_count"],
                MAX_JS_SAFE_INTEGER
            );
        }
        if let Ok(count) = usize::try_from(MAX_JS_SAFE_INTEGER + 1) {
            assert!(ValidateInstallationsOutcome::new(vec![], vec![], count).is_err());
        }
    }
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct CancelInstallationOutcome {
    success: bool,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
impl CancelInstallationOutcome {
    /// Preserve whether the manager accepted a cancellation request.
    pub(crate) const fn new(success: bool) -> Self {
        Self { success }
    }
}

#[cfg(test)]
mod cancel_installation_tests {
    use super::*;

    #[test]
    fn cancel_installation_preserves_literal_boolean_outcomes_and_wrapper() {
        for (success, expected) in [
            (true, serde_json::json!({"success": true})),
            (false, serde_json::json!({"success": false})),
        ] {
            let outcome = CancelInstallationOutcome::new(success);
            assert_eq!(serde_json::to_value(&outcome).unwrap(), expected);
            assert_eq!(
                crate::wrapper::wrap_response("cancel_installation", success.into()),
                expected
            );
            #[cfg(feature = "inference-plugins")]
            {
                let rpc = RpcOutcome::CancelInstallation(outcome);
                assert!(!rpc.uses_response_wrapper());
                assert_eq!(rpc.into_value().unwrap(), expected);
            }
        }
    }
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RemoveVersionOutcome {
    success: bool,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
impl RemoveVersionOutcome {
    /// Preserve the manager's removal result without strengthening its guarantees.
    pub(crate) const fn new(success: bool) -> Self {
        Self { success }
    }
}

#[cfg(test)]
mod remove_version_tests {
    use super::*;

    #[test]
    fn remove_version_preserves_literal_boolean_outcomes_and_wrapper() {
        for (success, expected) in [
            (true, serde_json::json!({"success": true})),
            (false, serde_json::json!({"success": false})),
        ] {
            let outcome = RemoveVersionOutcome::new(success);
            assert_eq!(serde_json::to_value(&outcome).unwrap(), expected);
            assert_eq!(
                crate::wrapper::wrap_response("remove_version", success.into()),
                expected
            );
            #[cfg(feature = "inference-plugins")]
            {
                let rpc = RpcOutcome::RemoveVersion(outcome);
                assert!(!rpc.uses_response_wrapper());
                assert_eq!(rpc.into_value().unwrap(), expected);
            }
        }
    }
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct SwitchVersionOutcome {
    success: bool,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
impl SwitchVersionOutcome {
    /// Preserve the manager's active-selection result, not runtime readiness.
    pub(crate) const fn new(success: bool) -> Self {
        Self { success }
    }
}

#[cfg(test)]
mod switch_version_tests {
    use super::*;

    #[test]
    fn switch_version_preserves_literal_boolean_outcomes_and_wrapper() {
        for (success, expected) in [
            (true, serde_json::json!({"success": true})),
            (false, serde_json::json!({"success": false})),
        ] {
            let outcome = SwitchVersionOutcome::new(success);
            assert_eq!(serde_json::to_value(&outcome).unwrap(), expected);
            assert_eq!(
                crate::wrapper::wrap_response("switch_version", success.into()),
                expected
            );
            #[cfg(feature = "inference-plugins")]
            {
                let rpc = RpcOutcome::SwitchVersion(outcome);
                assert!(!rpc.uses_response_wrapper());
                assert_eq!(rpc.into_value().unwrap(), expected);
            }
        }
    }
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct SelectedVersionOutcome {
    success: bool,
    version: String,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
impl SelectedVersionOutcome {
    pub(crate) fn new(version: Option<String>) -> Self {
        Self {
            success: true,
            version: version.unwrap_or_default(),
        }
    }
}

#[cfg(test)]
mod selected_version_tests {
    use super::*;
    #[test]
    fn selected_version_preserves_both_previous_read_wrappers() {
        for method in ["get_active_version", "get_default_version"] {
            for version in [None, Some(String::new()), Some(" vλ.1 ".into())] {
                let previous =
                    crate::wrapper::wrap_response(method, serde_json::to_value(&version).unwrap());
                let outcome = SelectedVersionOutcome::new(version);
                assert_eq!(serde_json::to_value(&outcome).unwrap(), previous);
                #[cfg(feature = "inference-plugins")]
                {
                    let rpc = RpcOutcome::SelectedVersion(outcome);
                    assert!(!rpc.uses_response_wrapper());
                    assert_eq!(rpc.into_value().unwrap(), previous);
                }
            }
        }
    }
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct InstalledVersionsOutcome {
    success: bool,
    versions: Vec<String>,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
impl InstalledVersionsOutcome {
    pub(crate) fn new(versions: Vec<String>) -> Self {
        Self {
            success: true,
            versions,
        }
    }
}

#[cfg(test)]
mod installed_versions_tests {
    use super::*;
    #[test]
    fn installed_versions_preserves_exact_list_and_matches_previous_wrapper() {
        for versions in [
            vec![" vλ.1 ".into(), "v2".into(), "v2".into(), String::new()],
            vec![],
        ] {
            let previous = crate::wrapper::wrap_response(
                "get_installed_versions",
                serde_json::to_value(&versions).unwrap(),
            );
            let outcome = InstalledVersionsOutcome::new(versions);
            assert_eq!(serde_json::to_value(&outcome).unwrap(), previous);
            #[cfg(feature = "inference-plugins")]
            {
                let rpc = RpcOutcome::InstalledVersions(outcome);
                assert!(!rpc.uses_response_wrapper());
                assert_eq!(rpc.into_value().unwrap(), previous);
            }
        }
    }
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[serde(untagged)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) enum GithubCacheStatusOutcome {
    Snapshot(GithubCacheStatusSnapshot),
    NoManager(GithubCacheStatusNoManager),
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct GithubCacheStatusSnapshot {
    has_cache: bool,
    is_valid: bool,
    is_fetching: bool,
    age_seconds: Option<u64>,
    last_fetched: Option<String>,
    releases_count: Option<u32>,
    /// Why the latest refresh from GitHub failed; null while another refresh
    /// runs and once one succeeds.
    /// A listing after a failed refresh is the cached one, with this reason.
    refresh_error: Option<String>,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct GithubCacheStatusNoManager {
    has_cache: bool,
    is_valid: bool,
    is_fetching: bool,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
impl GithubCacheStatusOutcome {
    pub(crate) fn snapshot(status: pumas_library::models::CacheStatus) -> Result<Self, PumasError> {
        if status
            .age_seconds
            .is_some_and(|age| age > MAX_JS_SAFE_INTEGER)
        {
            return Err(invalid_domain_outcome("GitHub cache status"));
        }
        Ok(Self::Snapshot(GithubCacheStatusSnapshot {
            has_cache: status.has_cache,
            is_valid: status.is_valid,
            is_fetching: status.is_fetching,
            age_seconds: status.age_seconds,
            last_fetched: status.last_fetched,
            releases_count: status.releases_count,
            refresh_error: status.refresh_error,
        }))
    }
    pub(crate) fn no_manager() -> Self {
        Self::NoManager(GithubCacheStatusNoManager {
            has_cache: false,
            is_valid: false,
            is_fetching: false,
        })
    }
}

#[cfg(test)]
mod github_cache_status_tests {
    use super::*;
    #[test]
    fn github_cache_status_preserves_full_nulls_and_compact_omission() {
        for populated in [false, true] {
            let snapshot = pumas_library::models::CacheStatus {
                has_cache: populated,
                is_valid: !populated,
                is_fetching: true,
                age_seconds: populated.then_some(MAX_JS_SAFE_INTEGER),
                last_fetched: populated.then(|| " Exact timestamp λ ".into()),
                releases_count: populated.then_some(u32::MAX),
                refresh_error: populated.then(|| " Exact reason λ ".into()),
            };
            assert_eq!(
                serde_json::to_value(GithubCacheStatusOutcome::snapshot(snapshot).unwrap())
                    .unwrap(),
                serde_json::json!({
                    "has_cache":populated,"is_valid":!populated,"is_fetching":true,
                    "age_seconds":populated.then_some(MAX_JS_SAFE_INTEGER),"last_fetched":populated.then_some(" Exact timestamp λ "),"releases_count":populated.then_some(u32::MAX),
                    "refresh_error":populated.then_some(" Exact reason λ "),
                })
            );
        }
        assert_eq!(
            serde_json::to_value(GithubCacheStatusOutcome::no_manager()).unwrap(),
            serde_json::json!({"has_cache":false,"is_valid":false,"is_fetching":false})
        );
    }
    #[test]
    fn github_cache_status_rejects_unsafe_age() {
        assert!(
            GithubCacheStatusOutcome::snapshot(pumas_library::models::CacheStatus {
                has_cache: true,
                is_valid: true,
                is_fetching: false,
                age_seconds: Some(MAX_JS_SAFE_INTEGER + 1),
                last_fetched: None,
                releases_count: Some(0),
                refresh_error: None,
            })
            .is_err()
        );
    }
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[serde(untagged)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) enum AvailableVersionsOutcome {
    Available(AvailableVersionsSuccess),
    RateLimited(AvailableVersionsRateLimited),
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct AvailableVersionsSuccess {
    success: bool,
    versions: Vec<pumas_library::models::VersionReleaseInfo>,
    /// Some listed build is still `checking` whether it installs. List the
    /// versions again for the result; each listing waits for running checks
    /// for a while before it answers.
    availability_pending: bool,
    /// Set when refreshing the listing from GitHub failed: `versions` is
    /// then the cached listing. Null when the listing is current.
    refresh_failure: Option<AvailableVersionsRefreshFailure>,
    /// `versions` is an expired cached listing that is being refreshed from
    /// GitHub in the background. `get_github_cache_status` reports when the
    /// refresh ends: `is_valid` once it succeeded, or `refresh_error` with
    /// the reason it failed. List the versions again then.
    refresh_pending: bool,
}

/// Why a version listing is the cached one.
#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct AvailableVersionsRefreshFailure {
    /// Why refreshing from GitHub failed.
    reason: String,
    /// When the cached listing was fetched (RFC 3339), if known.
    cached_at: Option<String>,
    /// GitHub refused the refresh because of its rate limit.
    rate_limited: bool,
    /// Seconds until GitHub's rate limit lifts, when GitHub said.
    retry_after_secs: Option<u64>,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct AvailableVersionsRateLimited {
    success: bool,
    error: Cow<'static, str>,
    rate_limited: bool,
    retry_after_secs: Option<u64>,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
impl AvailableVersionsOutcome {
    pub(crate) fn available(
        versions: Vec<pumas_library::models::VersionReleaseInfo>,
    ) -> Result<Self, PumasError> {
        Self::listing(versions, None, false)
    }
    /// A listing, why it is the cached one when its refresh failed, and
    /// whether it is an expired cache being refreshed in the background.
    pub(crate) fn listing(
        versions: Vec<pumas_library::models::VersionReleaseInfo>,
        refresh_failure: Option<pumas_library::network::ReleaseRefreshFailure>,
        refresh_pending: bool,
    ) -> Result<Self, PumasError> {
        if refresh_failure
            .as_ref()
            .and_then(|failure| failure.retry_after_secs)
            .is_some_and(|seconds| seconds > MAX_JS_SAFE_INTEGER)
        {
            return Err(invalid_domain_outcome("available versions rate limit"));
        }
        if versions.iter().any(|version| {
            [
                version.total_size,
                version.archive_size,
                version.dependencies_size,
            ]
            .into_iter()
            .flatten()
            .any(|size| size > MAX_JS_SAFE_INTEGER)
                || version
                    .assets
                    .iter()
                    .any(|asset| asset.size > MAX_JS_SAFE_INTEGER)
        }) {
            return Err(invalid_domain_outcome("available versions"));
        }
        let availability_pending = versions.iter().any(|version| {
            version.install_availability
                == Some(pumas_library::models::InstallAvailability::Checking)
        });
        Ok(Self::Available(AvailableVersionsSuccess {
            success: true,
            versions,
            availability_pending,
            refresh_failure: refresh_failure.map(|failure| AvailableVersionsRefreshFailure {
                reason: failure.reason,
                cached_at: failure.cached_at,
                rate_limited: failure.rate_limited,
                retry_after_secs: failure.retry_after_secs,
            }),
            refresh_pending,
        }))
    }
    pub(crate) fn rate_limited(retry_after_secs: Option<u64>) -> Result<Self, PumasError> {
        if retry_after_secs.is_some_and(|seconds| seconds > MAX_JS_SAFE_INTEGER) {
            return Err(invalid_domain_outcome("available versions rate limit"));
        }
        Ok(Self::RateLimited(AvailableVersionsRateLimited {
            success: false,
            error: Cow::Borrowed("A required operation is currently unavailable."),
            rate_limited: true,
            retry_after_secs,
        }))
    }
}

#[cfg(any(test, feature = "export-contract"))]
fn available_versions_fixture() -> Vec<pumas_library::models::VersionReleaseInfo> {
    use pumas_library::models::{VersionReleaseAsset, VersionReleaseInfo};
    vec![
        VersionReleaseInfo {
            tag_name: " vλ.1 ".into(),
            name: " Exact runtime λ ".into(),
            published_at: "2026-09-08T00:00:00Z".into(),
            prerelease: false,
            body: Some(" # Exact notes\nλ ".into()),
            html_url: "https://example.invalid/releases/v1".into(),
            assets: vec![VersionReleaseAsset {
                name: " Runtime λ.zip ".into(),
                size: MAX_JS_SAFE_INTEGER,
                download_url: "https://example.invalid/runtime.zip".into(),
            }],
            total_size: Some(MAX_JS_SAFE_INTEGER),
            archive_size: Some(0),
            dependencies_size: Some(42),
            installing: Some(false),
            unavailable_reason: None,
            install_availability: None,
            offer: pumas_library::models::ReleaseOffer::Offered,
            latest_stable: true,
            newer_than_installed: true,
        },
        VersionReleaseInfo {
            tag_name: "v2".into(),
            name: "Second".into(),
            published_at: "".into(),
            prerelease: true,
            body: None,
            html_url: "".into(),
            assets: vec![],
            total_size: None,
            archive_size: None,
            dependencies_size: None,
            installing: None,
            unavailable_reason: Some(
                "No CUDA 12 metadata. Builds that install instead: v1.29.0+cuda12 installs.".into(),
            ),
            install_availability: Some(pumas_library::models::InstallAvailability::Unavailable),
            offer: pumas_library::models::ReleaseOffer::Prerelease,
            latest_stable: false,
            newer_than_installed: false,
        },
    ]
}

#[cfg(test)]
mod available_versions_tests {
    use super::*;
    #[test]
    fn available_versions_preserve_core_fields_nulls_and_rate_limit_shape() {
        let versions = available_versions_fixture();
        let expected = serde_json::json!({"success":true,"versions":versions,"availability_pending":false,"refresh_failure":null,"refresh_pending":false});
        assert_eq!(
            serde_json::to_value(AvailableVersionsOutcome::available(versions).unwrap()).unwrap(),
            expected
        );
        assert_eq!(
            serde_json::to_value(AvailableVersionsOutcome::available(vec![]).unwrap()).unwrap(),
            serde_json::json!({"success":true,"versions":[],"availability_pending":false,"refresh_failure":null,"refresh_pending":false})
        );
        let cached = AvailableVersionsOutcome::listing(
            vec![],
            Some(pumas_library::network::ReleaseRefreshFailure {
                reason: " Exact reason λ ".into(),
                cached_at: Some("2026-09-08T00:00:00Z".into()),
                rate_limited: false,
                retry_after_secs: None,
            }),
            false,
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(cached).unwrap()["refresh_failure"],
            serde_json::json!({"reason":" Exact reason λ ","cached_at":"2026-09-08T00:00:00Z","rate_limited":false,"retry_after_secs":null})
        );
        // A refresh GitHub rate-limited keeps the structured retry-after.
        let rate_limited = AvailableVersionsOutcome::listing(
            vec![],
            Some(pumas_library::network::ReleaseRefreshFailure {
                reason: "Rate limited by GitHub, retry after 60 seconds".into(),
                cached_at: None,
                rate_limited: true,
                retry_after_secs: Some(60),
            }),
            false,
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(rate_limited).unwrap()["refresh_failure"],
            serde_json::json!({"reason":"Rate limited by GitHub, retry after 60 seconds","cached_at":null,"rate_limited":true,"retry_after_secs":60})
        );
        assert!(AvailableVersionsOutcome::listing(
            vec![],
            Some(pumas_library::network::ReleaseRefreshFailure {
                reason: String::new(),
                cached_at: None,
                rate_limited: true,
                retry_after_secs: Some(MAX_JS_SAFE_INTEGER + 1),
            }),
            false,
        )
        .is_err());
        let refreshing = AvailableVersionsOutcome::listing(vec![], None, true).unwrap();
        let refreshing = serde_json::to_value(refreshing).unwrap();
        assert_eq!(refreshing["refresh_pending"], true);
        assert_eq!(refreshing["refresh_failure"], serde_json::Value::Null);
        for retry in [None, Some(0), Some(MAX_JS_SAFE_INTEGER)] {
            assert_eq!(
                serde_json::to_value(AvailableVersionsOutcome::rate_limited(retry).unwrap())
                    .unwrap(),
                serde_json::json!({"success":false,"rate_limited":true,"error":"A required operation is currently unavailable.","retry_after_secs":retry})
            );
        }
    }
    #[test]
    fn a_build_still_being_checked_makes_the_listing_pending() {
        use pumas_library::models::InstallAvailability;
        let mut versions = available_versions_fixture();
        versions[0].install_availability = Some(InstallAvailability::Checking);
        let value =
            serde_json::to_value(AvailableVersionsOutcome::available(versions).unwrap()).unwrap();
        assert_eq!(value["availability_pending"], true);
        assert_eq!(value["versions"][0]["installAvailability"], "checking");
        assert_eq!(value["versions"][1]["installAvailability"], "unavailable");
        for settled in [
            InstallAvailability::Available,
            InstallAvailability::Unavailable,
            InstallAvailability::Unknown,
        ] {
            let mut versions = available_versions_fixture();
            versions[0].install_availability = Some(settled);
            let value =
                serde_json::to_value(AvailableVersionsOutcome::available(versions).unwrap())
                    .unwrap();
            assert_eq!(value["availability_pending"], false, "{settled:?}");
        }
    }

    #[test]
    fn available_versions_reject_unsafe_sizes_and_retry_without_normalization() {
        for field in 0..4 {
            let mut versions = available_versions_fixture();
            match field {
                0 => versions[0].total_size = Some(MAX_JS_SAFE_INTEGER + 1),
                1 => versions[0].archive_size = Some(MAX_JS_SAFE_INTEGER + 1),
                2 => versions[0].dependencies_size = Some(MAX_JS_SAFE_INTEGER + 1),
                _ => versions[0].assets[0].size = MAX_JS_SAFE_INTEGER + 1,
            }
            assert!(AvailableVersionsOutcome::available(versions).is_err());
        }
        assert!(AvailableVersionsOutcome::rate_limited(Some(MAX_JS_SAFE_INTEGER + 1)).is_err());
    }
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct InferenceSettingsOutcome {
    success: bool,
    model_id: String,
    inference_settings: Vec<pumas_library::models::InferenceParamSchema>,
    /// True when Pumas applies these settings to the runtimes serving the
    /// model: the schema is fixed and each setting says how every runtime
    /// receives it. False when Pumas stores them for other apps without
    /// applying them: the schema may be extended.
    applied_by_pumas: bool,
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct UpdateInferenceSettingsOutcome {
    success: bool,
    model_id: String,
}

impl UpdateInferenceSettingsOutcome {
    pub(crate) fn new(requested_model_id: &str) -> Self {
        Self {
            success: true,
            model_id: requested_model_id.into(),
        }
    }
}

#[derive(Serialize)]
#[serde(untagged)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) enum UpdateModelNotesOutcome {
    Updated(UpdateModelNotesSuccess),
    Failed(UpdateModelNotesFailure),
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct UpdateModelNotesSuccess {
    success: bool,
    model_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    notes: Option<String>,
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct UpdateModelNotesFailure {
    success: bool,
    model_id: String,
    error: Cow<'static, str>,
}

impl UpdateModelNotesOutcome {
    pub(crate) fn new(
        requested_model_id: &str,
        response: pumas_library::models::UpdateModelNotesResponse,
    ) -> Result<Self, PumasError> {
        if response.model_id != requested_model_id {
            return Err(invalid_domain_outcome("updated model notes"));
        }
        match (response.success, response.error, response.notes) {
            (true, None, notes) => Ok(Self::Updated(UpdateModelNotesSuccess {
                success: true,
                model_id: response.model_id,
                notes,
            })),
            (false, Some(_), None) => Ok(Self::Failed(UpdateModelNotesFailure {
                success: false,
                model_id: response.model_id,
                error: Cow::Borrowed("The requested operation failed."),
            })),
            _ => Err(invalid_domain_outcome("updated model notes")),
        }
    }
}

#[cfg(test)]
mod metadata_mutation_outcome_tests {
    use super::*;
    fn response(
        success: bool,
        notes: Option<&str>,
        error: Option<&str>,
    ) -> pumas_library::models::UpdateModelNotesResponse {
        pumas_library::models::UpdateModelNotesResponse {
            success,
            model_id: " Exact model ".into(),
            notes: notes.map(str::to_owned),
            error: error.map(str::to_owned),
        }
    }
    #[test]
    fn mutation_outcomes_preserve_identity_text_and_omitted_clear_without_legacy_wrapper() {
        let settings = RpcOutcome::UpdateInferenceSettings(UpdateInferenceSettingsOutcome::new(
            " Exact model ",
        ));
        assert!(!settings.uses_response_wrapper());
        assert_eq!(
            settings.into_value().unwrap(),
            serde_json::json!({"success":true,"model_id":" Exact model "})
        );
        for notes in [None, Some("  # λ notes\n**exact**  ")] {
            let core = response(true, notes, None);
            let expected = serde_json::to_value(&core).unwrap();
            let notes = RpcOutcome::UpdateModelNotes(
                UpdateModelNotesOutcome::new(" Exact model ", core).unwrap(),
            );
            assert!(!notes.uses_response_wrapper());
            assert_eq!(notes.into_value().unwrap(), expected);
        }
    }
    #[test]
    fn notes_mutation_rejects_contradictory_outcomes_and_redacts_failure() {
        assert!(UpdateModelNotesOutcome::new("different", response(true, None, None)).is_err());
        for invalid in [
            response(true, None, Some("private")),
            response(false, None, None),
            response(false, Some("notes"), Some("private")),
        ] {
            assert!(UpdateModelNotesOutcome::new(" Exact model ", invalid).is_err());
        }
        let failure = UpdateModelNotesOutcome::new(
            " Exact model ",
            response(false, None, Some("private path /secret and credential")),
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(failure).unwrap(),
            serde_json::json!({"success":false,"model_id":" Exact model ","error":"The requested operation failed."})
        );
    }
}

impl InferenceSettingsOutcome {
    pub(crate) fn new(
        model_id: String,
        view: pumas_library::models::InferenceSettingsView,
    ) -> Result<Self, PumasError> {
        let pumas_library::models::InferenceSettingsView {
            settings: inference_settings,
            applied_by_pumas,
        } = view;
        for setting in &inference_settings {
            if !desktop_json_representable(&setting.default)
                || setting.constraints.as_ref().is_some_and(|constraints| {
                    [constraints.min, constraints.max]
                        .into_iter()
                        .flatten()
                        .any(|number| !number.is_finite())
                        || constraints.allowed_values.as_ref().is_some_and(|values| {
                            values
                                .iter()
                                .any(|value| !desktop_json_representable(value))
                        })
                })
            {
                return Err(invalid_domain_outcome("inference settings"));
            }
        }
        Ok(Self {
            success: true,
            model_id,
            inference_settings,
            applied_by_pumas,
        })
    }
}

fn desktop_json_representable(value: &Value) -> bool {
    match value {
        Value::Number(number) => number
            .as_f64()
            .is_some_and(|number| number.is_finite() && number.abs() <= MAX_JS_SAFE_INTEGER as f64),
        Value::Array(values) => values.iter().all(desktop_json_representable),
        Value::Object(values) => values.values().all(desktop_json_representable),
        Value::Null | Value::Bool(_) | Value::String(_) => true,
    }
}

#[derive(Serialize)]
#[serde(transparent)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct LibraryModelMetadataOutcome(pumas_library::LibraryModelMetadataResponse);

impl LibraryModelMetadataOutcome {
    pub(crate) fn new(
        requested_model_id: &str,
        response: pumas_library::LibraryModelMetadataResponse,
    ) -> Result<Self, PumasError> {
        if !response.success || response.model_id != requested_model_id {
            return Err(invalid_domain_outcome("library model metadata"));
        }
        for value in response
            .stored_metadata
            .iter()
            .chain(response.effective_metadata.iter())
            .chain(
                response
                    .embedded_metadata
                    .iter()
                    .map(|embedded| &embedded.metadata),
            )
        {
            if !value.is_object() || !desktop_json_representable(value) {
                return Err(invalid_domain_outcome("library model metadata"));
            }
        }
        Ok(Self(response))
    }
}

#[cfg(any(test, feature = "export-contract"))]
fn library_model_metadata_fixture() -> pumas_library::LibraryModelMetadataResponse {
    use pumas_library::models::{BundleComponentManifestEntry, BundleComponentState};
    pumas_library::LibraryModelMetadataResponse {
        success: true,
        model_id: "llm/Exact Model".into(),
        stored_metadata: Some(
            serde_json::json!({"notes":" Exact notes ","nested":[null,true,0.25,{"edge":MAX_JS_SAFE_INTEGER}]}),
        ),
        effective_metadata: Some(serde_json::json!({"override":false,"nested":{"list":["λ",-1]}})),
        embedded_metadata: Some(pumas_library::EmbeddedMetadataResponse {
            file_type: "safetensors".into(),
            metadata: serde_json::json!({"architecture":"exact","nested":[null,{"shape":[1,2]}]}),
        }),
        primary_file: Some("/Exact Library/λ/model.safetensors".into()),
        component_manifest: Some(
            [
                BundleComponentState::Present,
                BundleComponentState::Missing,
                BundleComponentState::Unreadable,
                BundleComponentState::PathEscape,
            ]
            .into_iter()
            .enumerate()
            .map(|(index, state)| BundleComponentManifestEntry {
                name: format!("component {index}"),
                relative_path: format!("Exact Parts/λ/{index}"),
                source_library: (index == 0).then(|| "diffusers".into()),
                class_name: (index == 0).then(|| "ExactClass".into()),
                state,
            })
            .collect(),
        ),
    }
}

#[cfg(test)]
mod library_model_metadata_tests {
    use super::*;

    #[test]
    fn library_model_metadata_preserves_emitted_values_and_omission() {
        let response = library_model_metadata_fixture();
        let expected = serde_json::to_value(&response).unwrap();
        let outcome = RpcOutcome::LibraryModelMetadata(Box::new(
            LibraryModelMetadataOutcome::new("llm/Exact Model", response).unwrap(),
        ));
        assert!(!outcome.uses_response_wrapper());
        assert_eq!(outcome.into_value().unwrap(), expected);
        let mut empty = library_model_metadata_fixture();
        empty.stored_metadata = None;
        empty.effective_metadata = None;
        empty.embedded_metadata = None;
        empty.primary_file = None;
        empty.component_manifest = None;
        assert_eq!(
            serde_json::to_value(
                LibraryModelMetadataOutcome::new("llm/Exact Model", empty).unwrap()
            )
            .unwrap(),
            serde_json::json!({"success":true,"model_id":"llm/Exact Model"})
        );
    }

    #[test]
    fn library_model_metadata_rejects_uncorrelated_failed_and_invalid_json_shapes() {
        assert!(
            LibraryModelMetadataOutcome::new("llm/other", library_model_metadata_fixture())
                .is_err()
        );
        let mut failed = library_model_metadata_fixture();
        failed.success = false;
        assert!(LibraryModelMetadataOutcome::new("llm/Exact Model", failed).is_err());
        for invalid in [
            Value::Null,
            serde_json::json!([]),
            serde_json::json!("text"),
            serde_json::json!(true),
            serde_json::json!(42),
            serde_json::json!({"nested":[MAX_JS_SAFE_INTEGER+1]}),
        ] {
            for field in 0..3 {
                let mut response = library_model_metadata_fixture();
                match field {
                    0 => response.stored_metadata = Some(invalid.clone()),
                    1 => response.effective_metadata = Some(invalid.clone()),
                    _ => response.embedded_metadata.as_mut().unwrap().metadata = invalid.clone(),
                }
                assert!(LibraryModelMetadataOutcome::new("llm/Exact Model", response).is_err());
            }
        }
    }
}

#[cfg(any(test, feature = "export-contract"))]
fn inference_settings_fixture() -> Vec<pumas_library::models::InferenceParamSchema> {
    use pumas_library::models::{InferenceParamSchema, ParamConstraints, ParamType};
    [
        ParamType::Number,
        ParamType::Integer,
        ParamType::String,
        ParamType::Boolean,
    ]
    .into_iter()
    .enumerate()
    .map(|(index, param_type)| InferenceParamSchema {
        key: format!(" Exact key {index} "),
        label: format!("Label {index} λ"),
        param_type,
        // Parameter-type/default correspondence belongs to the domain,
        // not this representation-only response projection.
        default: if index == 1 {
            serde_json::json!(4096)
        } else {
            serde_json::json!({"nested":[null,true," λ ",0.25,{"edge":MAX_JS_SAFE_INTEGER}]})
        },
        description: (index == 0).then(|| " Exact description ".into()),
        constraints: (index != 0).then(|| ParamConstraints {
            min: (index == 1).then_some(-0.5),
            max: (index == 1).then_some(1.5),
            allowed_values: (index == 2)
                .then(|| vec![Value::Null, serde_json::json!({"nested":[1,false]})]),
        }),
        blank_means: None,
        runtimes: None,
    })
    .collect()
}

#[cfg(any(test, feature = "export-contract"))]
fn inference_settings_view(
    settings: Vec<pumas_library::models::InferenceParamSchema>,
    applied_by_pumas: bool,
) -> pumas_library::models::InferenceSettingsView {
    pumas_library::models::InferenceSettingsView {
        settings,
        applied_by_pumas,
    }
}

/// Settings Pumas applies: a GGUF text model whose chat template toggles
/// thinking, with one saved value and one setting stored for other apps.
#[cfg(any(test, feature = "export-contract"))]
fn applied_inference_settings_fixture() -> Vec<pumas_library::models::InferenceParamSchema> {
    let surface = pumas_library::models::InferenceSurface::GgufText {
        thinking: pumas_library::models::ChatTemplateThinking::from_template("enable_thinking"),
    };
    let mut settings = surface.settings();
    settings[1].default = serde_json::json!(0.6);
    let stored = pumas_library::models::InferenceParamSchema {
        key: "gpu_layers".into(),
        ..settings[1].clone()
    };
    settings.extend(surface.stored_for_other_apps(Some(&[stored]), None));
    settings
}

#[cfg(test)]
mod inference_settings_tests {
    use super::*;

    #[test]
    fn applied_settings_declare_blank_meaning_and_each_runtime() {
        let value = serde_json::to_value(
            InferenceSettingsOutcome::new(
                "model".into(),
                inference_settings_view(applied_inference_settings_fixture(), true),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(value["applied_by_pumas"], true);
        let top_k = value["inference_settings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|setting| setting["key"] == "top_k")
            .unwrap();
        assert_eq!(top_k["blank_means"], "Model default");
        assert_eq!(
            top_k["runtimes"],
            serde_json::json!([
                {"provider": "llama_cpp", "applied": true},
                {"provider": "strata", "applied": true}
            ])
        );
    }

    #[test]
    fn settings_read_back_can_be_submitted_as_they_are() {
        let read = serde_json::to_value(
            InferenceSettingsOutcome::new(
                "model".into(),
                inference_settings_view(applied_inference_settings_fixture(), true),
            )
            .unwrap(),
        )
        .unwrap();
        let params = serde_json::json!({
            "model_id": "model",
            "settings": read["inference_settings"],
        });
        let parsed = parse_params::<UpdateInferenceSettingsParams>(Some(&params))
            .expect("descriptors read back are accepted");
        let settings = parsed
            .settings
            .into_iter()
            .map(InferenceSettingInput::into_core)
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(!settings.is_empty());
        // Derived on read, never stored from input.
        assert!(settings
            .iter()
            .all(|setting| setting.blank_means.is_none() && setting.runtimes.is_none()));
    }

    #[test]
    fn inference_settings_projection_preserves_emitted_fields_and_core_json() {
        let settings = inference_settings_fixture();
        let expected = serde_json::json!({"success":true,"model_id":" Exact model ","inference_settings":settings,"applied_by_pumas":false});
        let outcome = RpcOutcome::InferenceSettings(Box::new(
            InferenceSettingsOutcome::new(
                " Exact model ".into(),
                inference_settings_view(settings, false),
            )
            .unwrap(),
        ));
        assert!(!outcome.uses_response_wrapper());
        assert_eq!(outcome.into_value().unwrap(), expected);
        assert_eq!(
            serde_json::to_value(
                InferenceSettingsOutcome::new(
                    "empty".into(),
                    inference_settings_view(vec![], false)
                )
                .unwrap()
            )
            .unwrap(),
            serde_json::json!({"success":true,"model_id":"empty","inference_settings":[],"applied_by_pumas":false})
        );
    }

    #[test]
    fn inference_settings_projection_rejects_unrepresentable_nested_numbers() {
        for number in [
            serde_json::json!(MAX_JS_SAFE_INTEGER + 1),
            serde_json::json!(-(MAX_JS_SAFE_INTEGER as i64) - 1),
            serde_json::json!(1e30),
        ] {
            let mut settings = inference_settings_fixture();
            settings[0].default = serde_json::json!({"nested":[number.clone()]});
            assert!(InferenceSettingsOutcome::new(
                "model".into(),
                inference_settings_view(settings, false)
            )
            .is_err());
            let mut settings = inference_settings_fixture();
            settings[1].constraints.as_mut().unwrap().allowed_values =
                Some(vec![serde_json::json!([number])]);
            assert!(InferenceSettingsOutcome::new(
                "model".into(),
                inference_settings_view(settings, false)
            )
            .is_err());
        }
        let mut settings = inference_settings_fixture();
        settings[0].default =
            serde_json::json!([-(MAX_JS_SAFE_INTEGER as i64), MAX_JS_SAFE_INTEGER, 0.125]);
        InferenceSettingsOutcome::new("model".into(), inference_settings_view(settings, false))
            .unwrap();
    }

    #[test]
    fn inference_settings_projection_rejects_nonfinite_constraints_without_domain_range_rules() {
        for number in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            for minimum in [true, false] {
                let mut settings = inference_settings_fixture();
                let constraints = settings[1].constraints.as_mut().unwrap();
                if minimum {
                    constraints.min = Some(number);
                } else {
                    constraints.max = Some(number);
                }
                assert!(InferenceSettingsOutcome::new(
                    "model".into(),
                    inference_settings_view(settings, false)
                )
                .is_err());
            }
        }
        let mut settings = inference_settings_fixture();
        let constraints = settings[1].constraints.as_mut().unwrap();
        constraints.min = Some(f64::MAX);
        constraints.max = Some(-f64::MAX);
        InferenceSettingsOutcome::new("model".into(), inference_settings_view(settings, false))
            .unwrap();
    }
}

#[derive(Serialize)]
#[serde(untagged)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) enum HfDownloadDetailsOutcome {
    Found(HfDownloadDetailsSuccess),
    Failed(HfDownloadDetailsFailure),
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct HfDownloadDetailsSuccess {
    success: bool,
    details: pumas_library::models::HfDownloadDetails,
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct HfDownloadDetailsFailure {
    success: bool,
    error: Cow<'static, str>,
}

impl HfDownloadDetailsOutcome {
    pub(crate) fn found(
        requested_repo: &str,
        details: pumas_library::models::HfDownloadDetails,
    ) -> Result<Self, PumasError> {
        if details.repo_id != requested_repo
            || details
                .total_size_bytes
                .is_some_and(|size| size > MAX_JS_SAFE_INTEGER)
            || details.download_options.iter().any(|option| {
                option
                    .size_bytes
                    .is_some_and(|size| size > MAX_JS_SAFE_INTEGER)
            })
        {
            return Err(invalid_domain_outcome("Hugging Face download details"));
        }
        Ok(Self::Found(HfDownloadDetailsSuccess {
            success: true,
            details,
        }))
    }

    pub(crate) fn failed(error: &PumasError) -> Self {
        Self::Failed(HfDownloadDetailsFailure {
            success: false,
            error: PublicError::from(error).message,
        })
    }
}

#[cfg(test)]
mod hf_download_details_tests {
    use super::*;
    use pumas_library::models::{DownloadOption, FileGroup, HfDownloadDetails};

    #[test]
    fn hf_download_details_request_admission_preserves_exact_strings_and_rejects_ambiguity() {
        for (params, expected) in hf_download_details_requests() {
            let result = parse_command("get_hf_download_details", Some(&params));
            assert_eq!(result.is_ok(), expected, "{params}");
            if expected {
                let command = result.unwrap();
                assert_eq!(command.method(), "get_hf_download_details");
                let RpcCommand::GetHfDownloadDetails { repo_id, quants } = command else {
                    panic!("details admission must select a typed command");
                };
                let expected_repo = params
                    .get("repo_id")
                    .or_else(|| params.get("repoId"))
                    .unwrap()
                    .as_str()
                    .unwrap();
                assert_eq!(repo_id, expected_repo);
                let expected_quants: Option<Vec<String>> =
                    serde_json::from_value(params.get("quants").cloned().unwrap_or(Value::Null))
                        .unwrap();
                assert_eq!(quants, expected_quants.unwrap_or_default());
            } else {
                assert_eq!(result.err().unwrap().code, -32602);
            }
        }
        assert!(parse_command("get_hf_download_details", None).is_err());
    }

    fn details() -> HfDownloadDetails {
        HfDownloadDetails {
            repo_id: "Owner/Exact.Repo".into(),
            total_size_bytes: Some(MAX_JS_SAFE_INTEGER),
            download_options: vec![DownloadOption {
                quant: " Original precision ".into(),
                size_bytes: None,
                file_group: Some(FileGroup {
                    filenames: vec!["Nested/Model part.safetensors".into()],
                    // Catalog metadata is not a file-count equality assertion.
                    shard_count: 0,
                    label: " Exact label ".into(),
                }),
                companion_size_bytes: None,
                library_model_ids: None,
            }],
        }
    }

    #[test]
    fn details_projection_preserves_core_wire_values_and_optional_representation() {
        let value = details();
        let expected = serde_json::json!({"success":true,"details":value});
        let outcome = HfDownloadDetailsOutcome::found("Owner/Exact.Repo", value).unwrap();
        let rpc = RpcOutcome::HfDownloadDetails(Box::new(outcome));
        assert!(!rpc.uses_response_wrapper());
        assert_eq!(rpc.into_value().unwrap(), expected);

        let mut value = details();
        value.total_size_bytes = None;
        value.download_options[0].size_bytes = Some(MAX_JS_SAFE_INTEGER);
        value.download_options[0].file_group = None;
        let wire = serde_json::to_value(
            HfDownloadDetailsOutcome::found("Owner/Exact.Repo", value).unwrap(),
        )
        .unwrap();
        assert!(wire["details"]["totalSizeBytes"].is_null());
        assert_eq!(
            wire["details"]["downloadOptions"][0]["sizeBytes"],
            MAX_JS_SAFE_INTEGER
        );
        assert!(wire["details"]["downloadOptions"][0]
            .get("fileGroup")
            .is_none());
    }

    #[test]
    fn details_projection_rejects_uncorrelated_repo_and_unsafe_sizes() {
        assert!(HfDownloadDetailsOutcome::found("owner/exact.repo", details()).is_err());
        let mut total = details();
        total.total_size_bytes = Some(MAX_JS_SAFE_INTEGER + 1);
        assert!(HfDownloadDetailsOutcome::found("Owner/Exact.Repo", total).is_err());
        let mut option = details();
        option.download_options[0].size_bytes = Some(MAX_JS_SAFE_INTEGER + 1);
        assert!(HfDownloadDetailsOutcome::found("Owner/Exact.Repo", option).is_err());
    }

    #[test]
    fn details_failure_uses_closed_redacted_outcome() {
        let error = PumasError::DownloadFailed {
            url: "https://private.invalid/token".into(),
            message: "private credential and filesystem details".into(),
        };
        let outcome = HfDownloadDetailsOutcome::failed(&error);
        assert_eq!(
            serde_json::to_value(outcome).unwrap(),
            serde_json::json!({
                "success":false,"error":PublicError::from(&error).message,
            })
        );
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
struct CatalogModel {
    id: String,
    model_dir: String,
    display_name: String,
    /// What the model is used for (llm, vlm, decision, embedding, reranker,
    /// diffusion, video, audio, vision, unknown). New values may be added.
    model_type: String,
    /// Input kinds the model accepts (text, image, audio, video, ...); empty
    /// when unknown.
    input_modalities: Vec<String>,
    /// Output kinds the model produces (text, image, audio, video, embedding,
    /// decision, ...); empty when unknown.
    output_modalities: Vec<String>,
    /// The package adapts another model (LoRA/PEFT) rather than running alone.
    adapter: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-contract", schemars(with = "String"))]
    format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-contract", schemars(with = "String"))]
    quantization: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-contract", schemars(with = "u64"))]
    size_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-contract", schemars(with = "String"))]
    display_date: Option<String>,
    dependency_count: u32,
    related_available: bool,
    artifact: CatalogArtifactState,
    integrity: CatalogIntegrityState,
    /// Why the model's files are not in the library. The model stays listed,
    /// with what a person recorded about it, until its files return or it is
    /// deleted. Absent while the files are there.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-contract", schemars(with = "String"))]
    files_missing: Option<String>,
}

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
enum CatalogArtifactState {
    Complete,
    Partial {
        #[serde(
            rename = "downloadProgressFraction",
            skip_serializing_if = "Option::is_none"
        )]
        #[cfg_attr(feature = "export-contract", schemars(with = "f64"))]
        download_progress_fraction: Option<f64>,
        /// Bytes already on disk: the expected files and the `.part` files
        /// standing in for them, or the whole model folder's payload when
        /// no files are expected. Reported whether or not the total is
        /// known (`downloadProgressFraction` is absent when it is not), and
        /// absent only from a record written without the count.
        #[serde(rename = "downloadedBytes", skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "export-contract", schemars(with = "u64"))]
        downloaded_bytes: Option<u64>,
        reasons: Vec<CatalogPartialReason>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[cfg_attr(
            feature = "export-contract",
            schemars(with = "CatalogRecoveryIdentity")
        )]
        recovery: Option<CatalogRecoveryIdentity>,
        /// Present exactly when `recovery` is absent: why this partial
        /// download cannot be resumed and what the user can do instead.
        #[serde(
            rename = "recoveryUnavailable",
            skip_serializing_if = "Option::is_none"
        )]
        #[cfg_attr(
            feature = "export-contract",
            schemars(with = "CatalogRecoveryUnavailable")
        )]
        recovery_unavailable: Option<Box<CatalogRecoveryUnavailable>>,
    },
}

/// Why a partial download has no recovery ticket, with what can be done.
/// `reasonCode` and `actions` may gain values in later releases. The desktop
/// decoder is generated from these lists at build time and ships with the
/// backend, so it accepts exactly these values; other consumers should treat
/// an unknown reason as "cannot be resumed", show `message`, and ignore an
/// unknown action.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
struct CatalogRecoveryUnavailable {
    /// The library's own stable code (`DownloadRecoveryUnavailable::code`).
    #[cfg_attr(
        feature = "export-contract",
        schemars(with = "CatalogRecoveryUnavailableReason")
    )]
    reason_code: &'static str,
    /// What is wrong and what the user can do, for display.
    message: String,
    /// The actions the library offers for this partial download.
    actions: Vec<CatalogPartialAction>,
}

/// The wire vocabulary of `reasonCode`, for the exported schema. A test
/// keeps it equal to the library's `DownloadRecoveryUnavailable::ALL` codes.
/// Its values are only described, never built, outside that test.
#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[allow(dead_code)]
enum CatalogRecoveryUnavailableReason {
    SourceNotRecorded,
    FilesNotRecorded,
    RevisionNotRecognized,
    FilesNotPublished,
    FilesOnAnotherDrive,
    DownloadTrackedElsewhere,
    DownloadFolderBusy,
    SourceUnreachable,
    LibraryNotConfirmed,
    LibraryUnreadable,
    DestinationNotManaged,
    DestinationUnsafe,
    DestinationUnreadable,
}

#[cfg(test)]
impl CatalogRecoveryUnavailableReason {
    const ALL: [Self; 13] = [
        Self::SourceNotRecorded,
        Self::FilesNotRecorded,
        Self::RevisionNotRecognized,
        Self::FilesNotPublished,
        Self::FilesOnAnotherDrive,
        Self::DownloadTrackedElsewhere,
        Self::DownloadFolderBusy,
        Self::SourceUnreachable,
        Self::LibraryNotConfirmed,
        Self::LibraryUnreadable,
        Self::DestinationNotManaged,
        Self::DestinationUnsafe,
        Self::DestinationUnreadable,
    ];
}

/// An action the library offers for a partial download.
#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
enum CatalogPartialAction {
    /// Delete the partial model with `delete_model`.
    Remove,
    /// Fix what `message` names, then list the models again with
    /// `get_models`, which assesses the partial download afresh.
    Retry,
}

impl From<DownloadRecoveryUnavailable> for CatalogRecoveryUnavailable {
    fn from(reason: DownloadRecoveryUnavailable) -> Self {
        Self {
            reason_code: reason.code(),
            message: reason.message().to_string(),
            // Removal is offered only for a plain folder at its place in the
            // library; a state the user can fix offers checking again.
            actions: [
                reason
                    .offers_removal()
                    .then_some(CatalogPartialAction::Remove),
                reason.offers_retry().then_some(CatalogPartialAction::Retry),
            ]
            .into_iter()
            .flatten()
            .collect(),
        }
    }
}

/// The recovery half of a catalog row's artifact state.
enum CatalogRecovery {
    NotPartial,
    Available(CatalogRecoveryIdentity),
    Unavailable(CatalogRecoveryUnavailable),
}

impl From<DownloadRecoveryAssessment> for CatalogRecovery {
    fn from(assessment: DownloadRecoveryAssessment) -> Self {
        match assessment {
            DownloadRecoveryAssessment::NotPartial => Self::NotPartial,
            DownloadRecoveryAssessment::Available(ticket) => Self::Available(ticket.into()),
            DownloadRecoveryAssessment::Unavailable(reason) => Self::Unavailable(reason.into()),
            // A case this projection does not know carries no recovery facts;
            // a partial row then fails the catalog's one-of rule and is listed
            // as unavailable with that reason instead of a guessed state.
            _ => Self::NotPartial,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
struct CatalogRecoveryIdentity {
    recovery_token: String,
    repo_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-contract", schemars(with = "String"))]
    selected_artifact_id: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    selected_artifact_files: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-contract", schemars(with = "String"))]
    selected_artifact_quant: Option<String>,
}

impl From<DownloadRecoveryTicket> for CatalogRecoveryIdentity {
    fn from(ticket: DownloadRecoveryTicket) -> Self {
        Self {
            recovery_token: ticket.token().to_string(),
            repo_id: ticket.repo_id().to_string(),
            selected_artifact_id: ticket.selected_artifact_id().map(str::to_string),
            selected_artifact_files: ticket.selected_artifact_files().to_vec(),
            selected_artifact_quant: ticket.selected_artifact_quant().map(str::to_string),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
enum CatalogPartialReason {
    PartFilePresent,
    ExpectedFilesMissing,
}

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
enum CatalogIntegrityState {
    Clean,
    Duplicate {
        count: u32,
        #[serde(rename = "otherModelIds")]
        other_model_ids: Vec<String>,
    },
}

impl CatalogModel {
    fn from_record(
        record: ModelRecord,
        recovery: DownloadRecoveryAssessment,
    ) -> Result<Self, PumasError> {
        let model_id = required_record_text(&record.id, "id")?;
        let files_missing = record.files_missing_reason().map(str::to_string);
        if model_id != record.id {
            return Err(invalid_catalog_record(&model_id, "id is not canonical"));
        }
        let model_dir = required_record_text(&record.path, "path")?;
        let model_type = required_record_text(&record.model_type, "model_type")?;
        let display_name = if !record.official_name.trim().is_empty() {
            bounded_nonblank_text(&record.official_name).ok_or_else(|| {
                invalid_catalog_record(&model_id, "official_name is blank or oversized")
            })?
        } else if !record.cleaned_name.trim().is_empty() {
            bounded_nonblank_text(&record.cleaned_name).ok_or_else(|| {
                invalid_catalog_record(&model_id, "cleaned_name is blank or oversized")
            })?
        } else {
            model_id
                .rsplit('/')
                .find_map(bounded_nonblank_text)
                .ok_or_else(|| invalid_catalog_record(&model_id, "display name is missing"))?
        };
        let metadata = record
            .metadata
            .as_object()
            .ok_or_else(|| invalid_catalog_record(&model_id, "metadata is not an object"))?;

        let format = optional_metadata_text(metadata, "primary_format", &model_id)?
            .map(|value| value.to_ascii_lowercase());
        let quantization = optional_metadata_text(metadata, "quantization", &model_id)?
            .map(|value| value.to_ascii_uppercase());
        let size_bytes = optional_js_safe_u64(metadata, "size_bytes", &model_id)?;
        let display_date = optional_metadata_text(metadata, "added_date", &model_id)?;
        let dependency_count = dependency_count(metadata, &model_id)?;
        let related_available = match metadata.get("related_available") {
            // Core ModelMetadata owns this as Option<bool>, including JSON null.
            None | Some(Value::Null) => false,
            Some(value) => value.as_bool().ok_or_else(|| {
                invalid_catalog_record(&model_id, "related availability is not boolean")
            })?,
        };
        let artifact =
            catalog_artifact_state(metadata, &model_id, CatalogRecovery::from(recovery))?;
        let integrity = catalog_integrity_state(metadata, &model_id)?;
        let input_modalities = catalog_modalities(metadata, "input_modalities", &model_id)?;
        let output_modalities = catalog_modalities(metadata, "output_modalities", &model_id)?;
        let adapter = match metadata.get(ADAPTER_METADATA_KEY) {
            None | Some(Value::Null) => false,
            Some(value) => value
                .as_bool()
                .ok_or_else(|| invalid_catalog_record(&model_id, "adapter flag is not boolean"))?,
        };

        Ok(Self {
            id: model_id,
            model_dir,
            display_name,
            model_type,
            input_modalities,
            output_modalities,
            adapter,
            format,
            quantization,
            size_bytes,
            display_date,
            dependency_count,
            related_available,
            artifact,
            integrity,
            files_missing,
        })
    }
}

/// Index-projection key for the adapter flag (owned by pumas-core).
const ADAPTER_METADATA_KEY: &str = "is_adapter";

/// Declared modalities without the `unknown` placeholder. Core normalizes
/// them to a fixed vocabulary, and duplicates are dropped, so the list is
/// bounded by that vocabulary.
fn catalog_modalities(
    metadata: &Map<String, Value>,
    field: &str,
    model_id: &str,
) -> Result<Vec<String>, PumasError> {
    let values = match metadata.get(field) {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(values)) => values,
        Some(_) => {
            return Err(invalid_catalog_record(
                model_id,
                &format!("{field} is not a list"),
            ))
        }
    };
    let mut modalities = Vec::new();
    for value in values {
        let modality = value
            .as_str()
            .and_then(bounded_nonblank_text)
            .ok_or_else(|| invalid_catalog_record(model_id, &format!("{field} has a blank entry")))?
            .to_ascii_lowercase();
        if modality != "unknown" && !modalities.contains(&modality) {
            modalities.push(modality);
        }
    }
    Ok(modalities)
}

fn required_record_text(value: &str, field: &str) -> Result<String, PumasError> {
    bounded_nonblank_text(value)
        .ok_or_else(|| invalid_catalog_record("unknown", &format!("{field} is blank or oversized")))
}

fn bounded_nonblank_text(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty() && trimmed.len() <= MAX_IDENTIFIER_BYTES).then(|| trimmed.to_string())
}

fn optional_metadata_text(
    metadata: &Map<String, Value>,
    field: &str,
    model_id: &str,
) -> Result<Option<String>, PumasError> {
    match metadata.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => bounded_nonblank_text(value).map(Some).ok_or_else(|| {
            invalid_catalog_record(model_id, &format!("{field} is blank or oversized"))
        }),
        Some(_) => Err(invalid_catalog_record(
            model_id,
            &format!("{field} has the wrong type"),
        )),
    }
}

fn optional_js_safe_u64(
    metadata: &Map<String, Value>,
    field: &str,
    model_id: &str,
) -> Result<Option<u64>, PumasError> {
    match metadata.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(value)) => value
            .as_u64()
            .filter(|value| *value <= MAX_JS_SAFE_INTEGER)
            .map(Some)
            .ok_or_else(|| {
                invalid_catalog_record(model_id, &format!("{field} is not a JS-safe integer"))
            }),
        Some(_) => Err(invalid_catalog_record(
            model_id,
            &format!("{field} has the wrong type"),
        )),
    }
}

fn required_metadata_bool(
    metadata: &Map<String, Value>,
    field: &str,
    model_id: &str,
) -> Result<bool, PumasError> {
    metadata
        .get(field)
        .and_then(Value::as_bool)
        .ok_or_else(|| invalid_catalog_record(model_id, &format!("{field} is not a boolean")))
}

fn required_metadata_u32(
    metadata: &Map<String, Value>,
    field: &str,
    model_id: &str,
) -> Result<u32, PumasError> {
    metadata
        .get(field)
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| invalid_catalog_record(model_id, &format!("{field} is not a valid u32")))
}

fn optional_progress_fraction(
    metadata: &Map<String, Value>,
    model_id: &str,
) -> Result<Option<f64>, PumasError> {
    match metadata.get("download_progress") {
        Some(Value::Null) => Ok(None),
        Some(Value::Number(value)) => value
            .as_f64()
            .filter(|value| value.is_finite() && (0.0..=1.0).contains(value))
            .map(Some)
            .ok_or_else(|| {
                invalid_catalog_record(model_id, "download_progress is outside 0.0..=1.0")
            }),
        Some(_) => Err(invalid_catalog_record(
            model_id,
            "download_progress has the wrong type",
        )),
        None => Err(invalid_catalog_record(
            model_id,
            "download_progress is missing",
        )),
    }
}

fn dependency_count(metadata: &Map<String, Value>, model_id: &str) -> Result<u32, PumasError> {
    let bindings = metadata
        .get("dependency_bindings")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            invalid_catalog_record(model_id, "dependency_bindings is missing or not an array")
        })?;
    if bindings.len() > MAX_COLLECTION_ITEMS {
        return Err(invalid_catalog_record(
            model_id,
            "dependency_bindings is too large",
        ));
    }
    if bindings.iter().any(|binding| !binding.is_object()) {
        return Err(invalid_catalog_record(
            model_id,
            "dependency_bindings contains a non-object",
        ));
    }
    u32::try_from(bindings.len())
        .map_err(|_| invalid_catalog_record(model_id, "dependency_bindings is too large"))
}

fn catalog_artifact_state(
    metadata: &Map<String, Value>,
    model_id: &str,
    recovery: CatalogRecovery,
) -> Result<CatalogArtifactState, PumasError> {
    let incomplete = required_metadata_bool(metadata, "download_incomplete", model_id)?;
    let has_part_files = required_metadata_bool(metadata, "download_has_part_files", model_id)?;
    let missing_expected_files =
        required_metadata_u32(metadata, "download_missing_expected_files", model_id)?;
    let progress = optional_progress_fraction(metadata, model_id)?;

    if incomplete {
        // A record without the count is listed with the count omitted; a
        // malformed count is refused like any other malformed field.
        let downloaded_bytes = optional_js_safe_u64(metadata, "downloaded_size_bytes", model_id)?;
        if progress.is_some_and(|value| value >= 1.0) {
            return Err(invalid_catalog_record(
                model_id,
                "partial artifact progress must be below 1.0",
            ));
        }
        let mut reasons = Vec::new();
        if has_part_files {
            reasons.push(CatalogPartialReason::PartFilePresent);
        }
        if missing_expected_files > 0 {
            reasons.push(CatalogPartialReason::ExpectedFilesMissing);
        }
        if reasons.is_empty() {
            return Err(invalid_catalog_record(
                model_id,
                "partial artifact has no partial reason",
            ));
        }
        let (recovery, recovery_unavailable) = match recovery {
            CatalogRecovery::Available(identity) => (Some(identity), None),
            CatalogRecovery::Unavailable(unavailable) => (None, Some(Box::new(unavailable))),
            CatalogRecovery::NotPartial => {
                return Err(invalid_catalog_record(
                    model_id,
                    "partial artifact has no recovery assessment",
                ));
            }
        };
        Ok(CatalogArtifactState::Partial {
            download_progress_fraction: progress,
            downloaded_bytes,
            reasons,
            recovery,
            recovery_unavailable,
        })
    } else {
        Ok(CatalogArtifactState::Complete)
    }
}

fn catalog_integrity_state(
    metadata: &Map<String, Value>,
    model_id: &str,
) -> Result<CatalogIntegrityState, PumasError> {
    let duplicate = match metadata.get("integrity_issue_duplicate_repo_id") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => {
            return Err(invalid_catalog_record(
                model_id,
                "duplicate integrity flag has the wrong type",
            ));
        }
    };
    let count_value = metadata.get("integrity_issue_duplicate_repo_id_count");
    let others_value = metadata.get("integrity_issue_duplicate_repo_id_others");
    if !duplicate {
        if count_value.is_some_and(|value| !value.is_null())
            || others_value.is_some_and(|value| !value.is_null())
        {
            return Err(invalid_catalog_record(
                model_id,
                "clean integrity state contains duplicate details",
            ));
        }
        return Ok(CatalogIntegrityState::Clean);
    }

    let count = required_metadata_u32(
        metadata,
        "integrity_issue_duplicate_repo_id_count",
        model_id,
    )?;
    if count < 2 {
        return Err(invalid_catalog_record(
            model_id,
            "duplicate integrity count is below two",
        ));
    }
    let values = others_value
        .and_then(Value::as_array)
        .ok_or_else(|| invalid_catalog_record(model_id, "duplicate integrity peers are missing"))?;
    if values.len() > MAX_COLLECTION_ITEMS {
        return Err(invalid_catalog_record(
            model_id,
            "duplicate integrity peers are too large",
        ));
    }
    let mut other_model_ids = Vec::with_capacity(values.len());
    for value in values {
        let other_id = value
            .as_str()
            .and_then(bounded_nonblank_text)
            .ok_or_else(|| {
                invalid_catalog_record(model_id, "duplicate integrity peers are malformed")
            })?;
        if other_id == model_id {
            return Err(invalid_catalog_record(
                model_id,
                "duplicate integrity peers contain the model itself",
            ));
        }
        other_model_ids.push(other_id);
    }
    other_model_ids.sort();
    if other_model_ids.windows(2).any(|pair| pair[0] == pair[1])
        || other_model_ids.len().saturating_add(1) != count as usize
    {
        return Err(invalid_catalog_record(
            model_id,
            "duplicate integrity details disagree",
        ));
    }
    Ok(CatalogIntegrityState::Duplicate {
        count,
        other_model_ids,
    })
}

fn invalid_catalog_record(model_id: &str, reason: &str) -> PumasError {
    PumasError::Other(format!("Invalid model catalog record {model_id}: {reason}"))
}

impl ModelsOutcome {
    /// Project every valid record. A record that cannot be projected, or that
    /// repeats an earlier record's ID, is left out and reported with its
    /// reason, so one bad record never hides the rest of the library.
    pub(crate) fn from_records(
        records: Vec<ModelRecord>,
        library_root: &Path,
    ) -> Result<Self, PumasError> {
        let mut models = BTreeMap::new();
        let mut unavailable_records = Vec::new();
        for record in records {
            let model_id = record.id.clone();
            let diagnosis = recorded_diagnosis(&record.metadata);
            let projected = assess_download_recovery(library_root, &record)
                .and_then(|recovery| CatalogModel::from_record(record, recovery))
                .and_then(|catalog_model| {
                    if catalog_model.id != model_id {
                        return Err(invalid_catalog_record(
                            &model_id,
                            "map key does not match record id",
                        ));
                    }
                    if models.contains_key(&model_id) {
                        return Err(invalid_catalog_record(
                            &model_id,
                            "the catalog contains this ID more than once",
                        ));
                    }
                    Ok(catalog_model)
                });
            match projected {
                Ok(catalog_model) => {
                    models.insert(model_id, catalog_model);
                }
                Err(error) => {
                    tracing::warn!(
                        model_id = %model_id,
                        %error,
                        "Model catalog left out a record it could not project"
                    );
                    unavailable_records
                        .push(UnavailableCatalogRecord::new(&model_id, diagnosis, &error));
                }
            }
        }
        Ok(Self {
            success: true,
            models,
            unavailable_records,
        })
    }
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ModelIndexRefreshOutcome {
    success: bool,
    indexed_count: u32,
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct CatalogSearchOutcome {
    success: bool,
    models: Vec<CatalogModel>,
    total_count: u64,
    query_time_ms: f64,
    query: String,
    /// Matching records the catalog could not project, each with its reason.
    unavailable_records: Vec<UnavailableCatalogRecord>,
}

impl CatalogSearchOutcome {
    pub(crate) fn from_search(
        search: pumas_library::index::SearchResult,
        root: &Path,
    ) -> Result<Self, PumasError> {
        let total_count = u64::try_from(search.total_count)
            .map_err(|_| invalid_domain_outcome("catalog search count"))?;
        if total_count > MAX_JS_SAFE_INTEGER
            || search.total_count < search.models.len()
            || !search.query_time_ms.is_finite()
            || search.query_time_ms < 0.0
        {
            return Err(invalid_domain_outcome("catalog search result"));
        }
        let order = search
            .models
            .iter()
            .map(|record| record.id.clone())
            .collect::<Vec<_>>();
        let ModelsOutcome {
            models: mut projected,
            unavailable_records,
            ..
        } = ModelsOutcome::from_records(search.models, root)?;
        let reported = |id: &str| {
            unavailable_records
                .iter()
                .any(|record| record.model_id == id)
        };
        let mut models = Vec::with_capacity(order.len());
        for id in order {
            match projected.remove(&id) {
                Some(model) => models.push(model),
                None if reported(&id) => {}
                None => return Err(invalid_domain_outcome("catalog search identity")),
            }
        }
        Ok(Self {
            success: true,
            models,
            total_count,
            query_time_ms: search.query_time_ms,
            query: search.query,
            unavailable_records,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct SearchCatalogParams {
    query: String,
    limit: Option<u32>,
    offset: Option<u32>,
}

impl ModelIndexRefreshOutcome {
    pub(crate) const fn new(indexed_count: u32) -> Self {
        Self {
            success: true,
            indexed_count,
        }
    }
}

impl TryFrom<usize> for ModelIndexRefreshOutcome {
    type Error = PumasError;

    fn try_from(indexed_count: usize) -> Result<Self, Self::Error> {
        let indexed_count = u32::try_from(indexed_count).map_err(|_| {
            PumasError::Other("Model index count exceeds the RPC representation".to_string())
        })?;
        Ok(Self::new(indexed_count))
    }
}

#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct PartialDownloadOutcome {
    success: bool,
    action: PartialDownloadActionName,
    download_id: Option<String>,
    status: Option<DownloadStatus>,
    reason_code: Option<PartialDownloadReason>,
    error: Option<Cow<'static, str>>,
    /// Why a refused resume (`reason_code: recovery_unavailable`) cannot
    /// proceed and what can be done, as on a catalog row. Absent otherwise.
    /// Its message is this outcome's `error`. The object is the catalog row's
    /// `recoveryUnavailable` shape, so its keys are camelCase (`reasonCode`)
    /// while this outcome's own fields are snake_case.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-contract", schemars(default))]
    recovery_unavailable: Option<CatalogRecoveryUnavailable>,
}

impl TryFrom<PartialDownloadAction> for PartialDownloadOutcome {
    type Error = PumasError;

    fn try_from(action: PartialDownloadAction) -> Result<Self, Self::Error> {
        let (action_name, success) = match action.action.as_str() {
            "resume" => (PartialDownloadActionName::Resume, true),
            "recover" => (PartialDownloadActionName::Recover, true),
            "attach" => (PartialDownloadActionName::Attach, true),
            "none" => (PartialDownloadActionName::None, false),
            _ => return Err(invalid_domain_outcome("partial download action")),
        };
        let reason_code = action
            .reason_code
            .as_deref()
            .map(PartialDownloadReason::parse)
            .transpose()?;
        let download_id = action
            .download_id
            .map(|download_id| {
                if download_id.trim().is_empty() || download_id.len() > MAX_IDENTIFIER_BYTES {
                    Err(invalid_domain_outcome("partial download ID"))
                } else {
                    Ok(download_id)
                }
            })
            .transpose()?;
        let valid = match (
            &action_name,
            download_id.as_ref(),
            action.status,
            reason_code.as_ref(),
        ) {
            (
                PartialDownloadActionName::Resume | PartialDownloadActionName::Recover,
                Some(_),
                Some(DownloadStatus::Queued),
                None,
            ) => true,
            (
                PartialDownloadActionName::Attach,
                Some(_),
                Some(
                    DownloadStatus::Queued
                    | DownloadStatus::Downloading
                    | DownloadStatus::Pausing
                    | DownloadStatus::Cancelling,
                ),
                None,
            ) => true,
            (
                PartialDownloadActionName::None,
                Some(_),
                Some(DownloadStatus::Completed),
                Some(PartialDownloadReason::AlreadyCompleted),
            ) => true,
            (
                PartialDownloadActionName::None,
                Some(_),
                Some(DownloadStatus::Cancelled),
                Some(PartialDownloadReason::AlreadyCancelled),
            ) => true,
            (
                PartialDownloadActionName::None,
                Some(_),
                Some(DownloadStatus::Paused | DownloadStatus::Error),
                Some(PartialDownloadReason::ResumeRejected),
            ) => true,
            (PartialDownloadActionName::None, None, None, Some(reason)) => {
                reason.is_untracked_failure()
            }
            _ => false,
        };
        if !valid || success != !matches!(action_name, PartialDownloadActionName::None) {
            return Err(invalid_domain_outcome("partial download outcome"));
        }

        // Free-form detail can carry paths or upstream errors, so only the
        // library's own recovery reasons pass through to the caller. The
        // library sets exactly one of its fixed reason texts on such a
        // refusal, which identifies the reason.
        let reason = (!success
            && matches!(
                reason_code,
                Some(PartialDownloadReason::RecoveryUnavailable)
            ))
        .then(|| {
            DownloadRecoveryUnavailable::ALL
                .iter()
                .copied()
                .find(|reason| action.message.as_deref() == Some(reason.message()))
        })
        .flatten();
        let error = (!success).then(|| {
            Cow::Borrowed(reason.map_or(
                "The partial download could not be resumed.",
                DownloadRecoveryUnavailable::message,
            ))
        });
        Ok(Self {
            success,
            action: action_name,
            download_id,
            status: action.status,
            reason_code,
            error,
            recovery_unavailable: reason.map(CatalogRecoveryUnavailable::from),
        })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
enum PartialDownloadActionName {
    Resume,
    Recover,
    Attach,
    None,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
enum PartialDownloadReason {
    HfClientUnavailable,
    DownloadRootBusy,
    ModelNotFound,
    ModelNotPartial,
    RecoveryUnavailable,
    RecoveryContextStale,
    ResumeRejected,
    AlreadyCompleted,
    AlreadyCancelled,
    InvalidRepoId,
    RepoNotFound,
    RateLimited,
    PermissionDenied,
    NetworkError,
    RecoverFailed,
}

impl PartialDownloadReason {
    const fn is_untracked_failure(&self) -> bool {
        matches!(
            self,
            Self::HfClientUnavailable
                | Self::DownloadRootBusy
                | Self::ModelNotFound
                | Self::ModelNotPartial
                | Self::RecoveryUnavailable
                | Self::RecoveryContextStale
                | Self::InvalidRepoId
                | Self::RepoNotFound
                | Self::RateLimited
                | Self::PermissionDenied
                | Self::NetworkError
                | Self::RecoverFailed
        )
    }

    fn parse(value: &str) -> Result<Self, PumasError> {
        match value {
            "hf_client_unavailable" => Ok(Self::HfClientUnavailable),
            "download_root_busy" => Ok(Self::DownloadRootBusy),
            "model_not_found" => Ok(Self::ModelNotFound),
            "model_not_partial" => Ok(Self::ModelNotPartial),
            "recovery_unavailable" => Ok(Self::RecoveryUnavailable),
            "recovery_context_stale" => Ok(Self::RecoveryContextStale),
            "resume_rejected" => Ok(Self::ResumeRejected),
            "already_completed" => Ok(Self::AlreadyCompleted),
            "already_cancelled" => Ok(Self::AlreadyCancelled),
            "invalid_repo_id" => Ok(Self::InvalidRepoId),
            "repo_not_found" => Ok(Self::RepoNotFound),
            "rate_limited" => Ok(Self::RateLimited),
            "permission_denied" => Ok(Self::PermissionDenied),
            "network_error" => Ok(Self::NetworkError),
            "recover_failed" => Ok(Self::RecoverFailed),
            _ => Err(invalid_domain_outcome("partial download reason")),
        }
    }
}

fn invalid_domain_outcome(name: &str) -> PumasError {
    PumasError::Other(format!("invalid {name} returned by domain"))
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct InstallVersionParams {
    #[serde(alias = "appId")]
    app_id: String,
    tag: String,
    #[serde(default, alias = "previewId")]
    preview_id: Option<String>,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct GetTorchReleaseOptionsParams {
    tag: String,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct TorchReleaseOptionsOutcome {
    tag: String,
    status: TorchReleaseOptionsStatus,
    complete_scan: bool,
    checked_channels: Vec<String>,
    combinations: Vec<TorchReleaseCombination>,
    issues: Vec<String>,
    detected_gpu_vendors: Vec<TorchGpuVendor>,
    driver_status: TorchReleaseDriverStatus,
    recommended: Option<TorchReleaseRecommendation>,
    recommendation_note: Option<String>,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) enum TorchReleaseOptionsStatus {
    Matches,
    None,
    Inconclusive,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct TorchReleaseCombination {
    build: String,
    python: String,
    wheel_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) enum TorchGpuVendor {
    Nvidia,
    Amd,
    Intel,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct TorchReleaseDriverStatus {
    nvidia: TorchDriverAvailability,
    amd: TorchDriverAvailability,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) enum TorchDriverAvailability {
    Available,
    Unavailable,
    NotPresent,
    Unknown,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct TorchReleaseRecommendation {
    build: String,
    python: String,
}

#[cfg(feature = "inference-plugins")]
impl TryFrom<pumas_app_manager::version_manager::TorchReleaseOptionsDiscovery>
    for TorchReleaseOptionsOutcome
{
    type Error = PumasError;

    fn try_from(
        discovery: pumas_app_manager::version_manager::TorchReleaseOptionsDiscovery,
    ) -> Result<Self, Self::Error> {
        let mut value = serde_json::to_value(discovery)
            .map_err(|_| invalid_domain_outcome("Torch release options"))?;
        if value["recommendationNote"] == "" {
            value["recommendationNote"] = Value::Null;
        }
        serde_json::from_value(value).map_err(|_| invalid_domain_outcome("Torch release options"))
    }
}

#[cfg(test)]
mod torch_release_options_contract_tests {
    use super::*;

    #[cfg(feature = "inference-plugins")]
    #[test]
    fn parser_requires_a_tag_and_rejects_extra_fields() {
        let params = serde_json::json!({"tag": "v2.10.0"});
        assert!(matches!(
            parse_command("get_torch_release_options", Some(&params)),
            Ok(RpcCommand::GetTorchReleaseOptions { tag }) if tag == "v2.10.0"
        ));
        assert!(parse_command("get_torch_release_options", None).is_err());
        assert!(parse_command(
            "get_torch_release_options",
            Some(&serde_json::json!({"tag": "v2.10.0", "build": "cu130"}))
        )
        .is_err());
    }

    #[cfg(feature = "inference-plugins")]
    #[test]
    fn preview_parser_accepts_an_optional_verified_versions_flag() {
        let preview = |extra: serde_json::Value| {
            let mut params =
                serde_json::json!({"tag": "v2.10.0", "build": "cu130", "python": "python3.12"});
            params
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            parse_command("preview_torch_runtime", Some(&params))
        };
        assert!(matches!(
            preview(serde_json::json!({})),
            Ok(RpcCommand::PreviewTorchRuntime {
                verified_versions: false,
                ..
            })
        ));
        assert!(matches!(
            preview(serde_json::json!({"verified_versions": true})),
            Ok(RpcCommand::PreviewTorchRuntime {
                verified_versions: true,
                ..
            })
        ));
        assert!(preview(serde_json::json!({"verified_versions": "yes"})).is_err());
    }

    #[cfg(feature = "inference-plugins")]
    #[test]
    fn preview_extras_select_the_install_and_adapter_stays_accepted() {
        let adapter_of = |extra: serde_json::Value| {
            let mut params =
                serde_json::json!({"tag": "v2.9.1", "build": "cu130", "python": "python3.12"});
            params
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            parse_command("preview_torch_runtime", Some(&params)).map(|command| match command {
                RpcCommand::PreviewTorchRuntime { adapter, .. } => adapter,
                _ => unreachable!(),
            })
        };
        assert_eq!(adapter_of(serde_json::json!({})).unwrap(), "none");
        assert_eq!(
            adapter_of(serde_json::json!({"adapter": "flux2"})).unwrap(),
            "flux2"
        );
        assert_eq!(
            adapter_of(serde_json::json!({"extras": []})).unwrap(),
            "none"
        );
        assert_eq!(
            adapter_of(serde_json::json!({"extras": ["nunchaku"]})).unwrap(),
            "nunchaku"
        );
        assert_eq!(
            adapter_of(serde_json::json!({"adapter": "nunchaku", "extras": ["nunchaku"]})).unwrap(),
            "nunchaku"
        );
        for refused in [
            serde_json::json!({"extras": ["flux2"]}),
            serde_json::json!({"extras": ["nunchaku", "nunchaku"]}),
            serde_json::json!({"adapter": "nunchaku", "extras": []}),
            // A misspelled adapter is refused, not mapped to the general install.
            serde_json::json!({"adapter": "flux3", "extras": []}),
        ] {
            assert!(adapter_of(refused).is_err());
        }
    }

    #[test]
    fn typed_release_options_use_the_expected_wire_shape() {
        let outcome = TorchReleaseOptionsOutcome {
            tag: "v2.10.0".into(),
            status: TorchReleaseOptionsStatus::Matches,
            complete_scan: true,
            checked_channels: vec!["cu130".into()],
            combinations: vec![TorchReleaseCombination {
                build: "cu130".into(),
                python: "python3.12".into(),
                wheel_url: "https://download.pytorch.org/whl/cu130/torch.whl".into(),
                sha256: None,
            }],
            issues: Vec::new(),
            detected_gpu_vendors: vec![TorchGpuVendor::Nvidia],
            driver_status: TorchReleaseDriverStatus {
                nvidia: TorchDriverAvailability::Available,
                amd: TorchDriverAvailability::NotPresent,
            },
            recommended: Some(TorchReleaseRecommendation {
                build: "cu130".into(),
                python: "python3.12".into(),
            }),
            recommendation_note: None,
        };
        let value = serde_json::to_value(outcome).unwrap();
        assert_eq!(value["status"], "matches");
        assert_eq!(value["completeScan"], true);
        assert_eq!(value["checkedChannels"], serde_json::json!(["cu130"]));
        assert_eq!(
            value["combinations"][0]["wheelUrl"],
            "https://download.pytorch.org/whl/cu130/torch.whl"
        );
        assert!(value["combinations"][0].get("sha256").is_none());
        assert_eq!(value["detectedGpuVendors"], serde_json::json!(["nvidia"]));
        assert_eq!(
            value["driverStatus"],
            serde_json::json!({"nvidia":"available","amd":"not_present"})
        );
        assert_eq!(value["recommended"]["build"], "cu130");
        assert!(value["recommendationNote"].is_null());
        assert!(serde_json::from_value::<TorchReleaseOptionsOutcome>(value.clone()).is_ok());
        let mut invalid = value;
        invalid["detectedGpuVendors"] = serde_json::json!(["unrecognized"]);
        assert!(serde_json::from_value::<TorchReleaseOptionsOutcome>(invalid).is_err());
    }

    #[cfg(feature = "inference-plugins")]
    #[test]
    fn manager_discovery_projects_into_typed_release_options() {
        use pumas_app_manager::version_manager::{
            TorchReleaseDriverAvailability as Driver, TorchReleaseDriverStatus as Drivers,
            TorchReleaseOptionsDiscovery as Discovery, TorchReleaseOptionsStatus as Status,
        };

        let discovery = Discovery {
            tag: "v2.10.0".into(),
            status: Status::None,
            complete_scan: true,
            checked_channels: vec!["cpu".into()],
            combinations: Vec::new(),
            issues: Vec::new(),
            detected_gpu_vendors: vec!["intel".into()],
            driver_status: Drivers {
                nvidia: Driver::NotPresent,
                amd: Driver::NotPresent,
            },
            recommended: None,
            recommendation_note: String::new(),
        };
        let mut invalid = discovery.clone();
        invalid.detected_gpu_vendors = vec!["private vendor detail".into()];
        assert!(TorchReleaseOptionsOutcome::try_from(invalid).is_err());
        let projected: TorchReleaseOptionsOutcome = discovery.try_into().unwrap();
        let value = RpcOutcome::TorchReleaseOptions(projected)
            .into_value()
            .unwrap();
        assert_eq!(value["status"], "none");
        assert!(value["recommended"].is_null());
        assert!(value["recommendationNote"].is_null());
        assert_eq!(value["detectedGpuVendors"], serde_json::json!(["intel"]));
    }

    #[cfg(feature = "export-contract")]
    #[test]
    fn export_includes_release_option_schemas() {
        let schemas = desktop_contract_schema().unwrap();
        for name in [
            "GetTorchReleaseOptionsParams",
            "TorchReleaseOptionsOutcome",
            "TorchReleaseOptionsStatus",
            "TorchReleaseCombination",
            "TorchGpuVendor",
            "TorchReleaseDriverStatus",
            "TorchDriverAvailability",
            "TorchReleaseRecommendation",
        ] {
            assert!(schemas["schemas"][name].is_object(), "missing {name}");
        }
    }
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct PreviewTorchRuntimeParams {
    tag: String,
    build: String,
    python: String,
    /// Accepted for older callers. Every install now carries the general
    /// modalities, so `none`, `flux2` and `cohere-asr` select the same
    /// install; `nunchaku` selects that extra. Prefer `extras`.
    #[serde(default)]
    adapter: Option<String>,
    /// Optional extras to add to the general modalities. When present it
    /// decides the install; an `adapter` naming a different extra is refused.
    #[serde(default)]
    extras: Option<Vec<String>>,
    /// Constrain resolution to the package versions a verified combination
    /// recorded. The selection must then match that combination exactly.
    #[serde(default)]
    verified_versions: bool,
}

#[cfg(any(feature = "inference-plugins", test))]
impl PreviewTorchRuntimeParams {
    /// The one adapter value the manager selects by: `none` for the general
    /// install, or the name of its single extra.
    fn selection_adapter(&self) -> Result<String, PublicError> {
        let Some(extras) = &self.extras else {
            return Ok(self.adapter.clone().unwrap_or_else(|| "none".to_owned()));
        };
        let from_extras = match extras.as_slice() {
            [] => "none",
            [extra] if extra == "nunchaku" => "nunchaku",
            _ => {
                return Err(PublicError::invalid_params_because(
                    "extras may name at most one supported extra: nunchaku",
                ))
            }
        };
        let adapter_extra = match self.adapter.as_deref() {
            None => from_extras,
            Some("nunchaku") => "nunchaku",
            Some("none" | "flux2" | "cohere-asr") => "none",
            Some(_) => {
                return Err(PublicError::invalid_params_because(
                    "adapter must be none, flux2, cohere-asr or nunchaku; prefer extras",
                ))
            }
        };
        if adapter_extra != from_extras {
            return Err(PublicError::invalid_params_because(
                "adapter and extras select different installs; send extras only",
            ));
        }
        Ok(from_extras.to_owned())
    }
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) enum TorchRuntimePreviewOutcome {
    Ready {
        preview: TorchRuntimePreview,
    },
    Rejected {
        reason: TorchRuntimePreviewRejectionReason,
        message: Cow<'static, str>,
        /// Present when `reason` is `host_driver`: the driver the selection
        /// needs and where the user gets it. Pumas never installs it.
        #[serde(rename = "hostDriver", skip_serializing_if = "Option::is_none")]
        host_driver: Option<TorchRuntimeHostDriver>,
    },
}

/// The host GPU driver a refused Torch selection needs.
#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct TorchRuntimeHostDriver {
    vendor: TorchGpuVendor,
    state: TorchRuntimeHostDriverState,
    /// The selected build, such as `cu130`.
    build: String,
    /// The CUDA version the build needs from the driver.
    required_cuda: String,
    /// The newest CUDA version the installed driver reported, if any.
    driver_cuda: Option<String>,
    /// The official driver download page.
    download_url: String,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) enum TorchRuntimeHostDriverState {
    Missing,
    Unreported,
    TooOld,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) enum TorchRuntimePreviewRejectionReason {
    Unsupported,
    ValidationFailed,
    NetworkInconclusive,
    Inconclusive,
    /// The host GPU driver is missing or too old for the selected build.
    HostDriver,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
impl TorchRuntimePreviewRejectionReason {
    fn message(self) -> &'static str {
        match self {
            Self::Unsupported => {
                "No compatible official wheel and dependencies were found for this selection."
            }
            Self::ValidationFailed => "The resolved wheel report failed validation.",
            Self::NetworkInconclusive => "Network access prevented a conclusive wheel resolution.",
            Self::Inconclusive => "Wheel resolution did not complete conclusively.",
            Self::HostDriver => {
                "The host GPU driver is missing or too old for this build; Pumas does not install drivers."
            }
        }
    }
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct TorchRuntimePreview {
    preview_id: String,
    tag: String,
    build: String,
    python: String,
    /// The adapter value the selection was made with, for older callers.
    adapter: String,
    /// Optional extras the install adds to the general modalities.
    extras: Vec<String>,
    artifacts: Vec<TorchRuntimePreviewArtifact>,
    /// Deprecated: always `qualified`, meaning supported (offered for install
    /// and launch); it does not imply a verified record. Use `evidence`.
    qualification: TorchRuntimePreviewQualification,
    /// The verified record whose package versions this selection installs,
    /// present only for a `verified_versions` preview. Otherwise packages are
    /// resolved when installed and the field is omitted.
    #[serde(skip_serializing_if = "Option::is_none")]
    evidence: Option<Box<TorchRuntimeEvidence>>,
    expires_in_seconds: u64,
    /// For `build: "auto"`: the builds the install tries, and why only the
    /// CPU build when that is all it tries.
    #[serde(skip_serializing_if = "Option::is_none")]
    automatic: Option<TorchRuntimeAutomaticBuilds>,
}

/// The builds an automatic Torch selection tries, decided from the host.
#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct TorchRuntimeAutomaticBuilds {
    /// Up to four CUDA channels the host driver runs, newest first, then
    /// `cpu`; only `cpu` when no CUDA channel can run on this host.
    candidates: Vec<String>,
    /// Why no CUDA channel is tried, when only the CPU build is.
    cpu_only_reason: Option<String>,
    /// The NVIDIA driver state behind `cpuOnlyReason`, when the driver is it.
    driver_state: Option<TorchRuntimeHostDriverState>,
    /// The newest CUDA version the driver reported, as `major.minor`.
    driver_cuda: Option<String>,
    /// NVIDIA's driver download page, when the driver is the reason.
    download_url: Option<String>,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) enum TorchRuntimePreviewQualification {
    /// Supported: offered for install and launch. Every offered or installed
    /// version is sent as `qualified`; a verified record is `evidence`.
    Qualified,
    /// Deprecated and never sent. Kept so typed consumers that compare
    /// against it still compile; removed only with the `qualification`
    /// fields, in an announced breaking release.
    #[allow(
        dead_code,
        reason = "deprecated wire value kept in the exported enum, never sent"
    )]
    Unverified,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct TorchRuntimePreviewArtifact {
    name: String,
    version: String,
    url: String,
    sha256: String,
}

#[cfg(any(test, feature = "export-contract"))]
fn torch_runtime_preview_fixture() -> TorchRuntimePreview {
    TorchRuntimePreview {
        preview_id: "retained-preview-id".into(),
        tag: "v2.9.1".into(),
        build: "cu130".into(),
        python: "python3.12".into(),
        adapter: "bundled".into(),
        extras: vec!["nunchaku".into()],
        artifacts: vec![TorchRuntimePreviewArtifact {
            name: "torch".into(),
            version: "2.9.1+cu130".into(),
            url: "https://download.pytorch.org/whl/cu130/torch-fixture.whl".into(),
            sha256: "a".repeat(64),
        }],
        qualification: TorchRuntimePreviewQualification::Qualified,
        evidence: None,
        expires_in_seconds: 1800,
        automatic: None,
    }
}

/// A CUDA selection refused because the host has no NVIDIA driver.
#[cfg(any(test, feature = "export-contract"))]
fn torch_runtime_preview_host_driver_fixture() -> TorchRuntimePreviewOutcome {
    TorchRuntimePreviewOutcome::Rejected {
        reason: TorchRuntimePreviewRejectionReason::HostDriver,
        message: Cow::Borrowed(
            "The Torch cu130 build needs an NVIDIA driver that supports CUDA 13, but no NVIDIA driver is installed. The driver is part of the operating system and Pumas does not install it: install or update it from https://www.nvidia.com/en-us/drivers/, or choose the CPU build.",
        ),
        host_driver: Some(TorchRuntimeHostDriver {
            vendor: TorchGpuVendor::Nvidia,
            state: TorchRuntimeHostDriverState::Missing,
            build: "cu130".into(),
            required_cuda: "13".into(),
            driver_cuda: None,
            download_url: "https://www.nvidia.com/en-us/drivers/".into(),
        }),
    }
}

#[cfg(feature = "inference-plugins")]
impl TryFrom<pumas_app_manager::version_manager::TorchPreview> for TorchRuntimePreview {
    type Error = PumasError;

    fn try_from(
        preview: pumas_app_manager::version_manager::TorchPreview,
    ) -> Result<Self, Self::Error> {
        Ok(Self {
            preview_id: preview.preview_id,
            tag: preview.tag,
            build: preview.build,
            python: preview.python,
            adapter: preview.adapter,
            extras: preview.extras,
            artifacts: preview
                .artifacts
                .into_iter()
                .map(|artifact| TorchRuntimePreviewArtifact {
                    name: artifact.name,
                    version: artifact.version,
                    url: artifact.url,
                    sha256: artifact.sha256,
                })
                .collect(),
            // Every offered version is supported; whether the selection
            // installs a verified record's versions is `evidence`.
            qualification: TorchRuntimePreviewQualification::Qualified,
            evidence: preview
                .evidence
                .map(|record| Box::new(TorchRuntimeEvidence::from(*record))),
            expires_in_seconds: preview.expires_in_seconds,
            automatic: preview
                .automatic
                .map(|automatic| TorchRuntimeAutomaticBuilds {
                    candidates: automatic.candidates,
                    cpu_only_reason: automatic.cpu_only_reason,
                    driver_state: automatic.driver_state.map(|state| {
                        use pumas_app_manager::version_manager::TorchHostDriverState;
                        match state {
                            TorchHostDriverState::Missing => TorchRuntimeHostDriverState::Missing,
                            TorchHostDriverState::Unreported => {
                                TorchRuntimeHostDriverState::Unreported
                            }
                            TorchHostDriverState::TooOld => TorchRuntimeHostDriverState::TooOld,
                        }
                    }),
                    driver_cuda: automatic.driver_cuda,
                    download_url: automatic.download_url.map(str::to_owned),
                }),
        })
    }
}

#[cfg(feature = "inference-plugins")]
impl TryFrom<pumas_app_manager::version_manager::TorchPreviewOutcome>
    for TorchRuntimePreviewOutcome
{
    type Error = PumasError;

    fn try_from(
        outcome: pumas_app_manager::version_manager::TorchPreviewOutcome,
    ) -> Result<Self, Self::Error> {
        use pumas_app_manager::version_manager::{
            TorchPreviewOutcome, TorchPreviewRejectionReason,
        };
        Ok(match outcome {
            TorchPreviewOutcome::Ready { preview } => Self::Ready {
                preview: preview.try_into()?,
            },
            TorchPreviewOutcome::HostDriverRequired { issue } => {
                use pumas_app_manager::version_manager::TorchHostDriverState;
                if issue.vendor != "nvidia" {
                    return Err(invalid_domain_outcome("Torch host driver vendor"));
                }
                // Built from the build name, CUDA versions and the fixed
                // download page; it carries no path or private text.
                let message = issue.message();
                Self::Rejected {
                    reason: TorchRuntimePreviewRejectionReason::HostDriver,
                    message: Cow::Owned(message),
                    host_driver: Some(TorchRuntimeHostDriver {
                        vendor: TorchGpuVendor::Nvidia,
                        state: match issue.state {
                            TorchHostDriverState::Missing => TorchRuntimeHostDriverState::Missing,
                            TorchHostDriverState::Unreported => {
                                TorchRuntimeHostDriverState::Unreported
                            }
                            TorchHostDriverState::TooOld => TorchRuntimeHostDriverState::TooOld,
                        },
                        build: issue.build,
                        required_cuda: issue.required_cuda,
                        driver_cuda: issue.driver_cuda,
                        download_url: issue.download_url.to_owned(),
                    }),
                }
            }
            TorchPreviewOutcome::Rejected { reason, message } => {
                let reason = match reason {
                    TorchPreviewRejectionReason::Unsupported => {
                        TorchRuntimePreviewRejectionReason::Unsupported
                    }
                    TorchPreviewRejectionReason::ValidationFailed => {
                        TorchRuntimePreviewRejectionReason::ValidationFailed
                    }
                    TorchPreviewRejectionReason::NetworkInconclusive => {
                        TorchRuntimePreviewRejectionReason::NetworkInconclusive
                    }
                    TorchPreviewRejectionReason::Inconclusive => {
                        TorchRuntimePreviewRejectionReason::Inconclusive
                    }
                };
                // The manager's message is static but may still contain private text.
                // Only these known stage messages are safe to expose verbatim.
                let message = match reason {
                    TorchRuntimePreviewRejectionReason::Unsupported
                        if message
                            == "No compatible official Torch wheel was found for this version, build, and Python selection."
                            || message
                                == pumas_app_manager::version_manager::TORCH_MACOS_CUDA_REFUSAL =>
                    {
                        message
                    }
                    TorchRuntimePreviewRejectionReason::Inconclusive
                        if matches!(
                            message,
                            "The managed Python catalog exceeded the bounded candidate scan."
                                | "The managed Python catalog could not be verified."
                                | "Official wheel discovery did not complete conclusively."
                                | "No stable native CPython candidate is available from the managed provider."
                                | "The managed Python interpreter could not be provisioned."
                                | "Torch artifact checking timed out. Cached wheel downloads may be reused if you retry."
                                | "Pip could not complete dependency resolution. Wheel availability is inconclusive; check network or package-index access and retry."
                        ) =>
                    {
                        message
                    }
                    _ => reason.message(),
                };
                Self::Rejected {
                    reason,
                    message: Cow::Borrowed(message),
                    host_driver: None,
                }
            }
        })
    }
}

#[cfg(test)]
mod torch_preview_contract_tests {
    use super::*;

    #[test]
    fn typed_preview_outcomes_have_closed_wire_shapes() {
        let mut quick_selection = torch_runtime_preview_fixture();
        quick_selection.build = "auto".into();
        quick_selection.python = "auto".into();
        quick_selection.adapter = "none".into();
        quick_selection.artifacts.clear();
        let ready = serde_json::to_value(TorchRuntimePreviewOutcome::Ready {
            preview: quick_selection,
        })
        .unwrap();
        assert_eq!(ready["status"], "ready");
        assert_eq!(ready["preview"]["artifacts"], serde_json::json!([]));
        assert_eq!(ready["preview"]["qualification"], "qualified");
        assert!(ready["preview"].get("evidence").is_none());
        assert_eq!(ready["preview"]["build"], "auto");
        assert_eq!(ready.as_object().unwrap().len(), 2);

        for (reason, code) in [
            (
                TorchRuntimePreviewRejectionReason::Unsupported,
                "unsupported",
            ),
            (
                TorchRuntimePreviewRejectionReason::ValidationFailed,
                "validation_failed",
            ),
            (
                TorchRuntimePreviewRejectionReason::NetworkInconclusive,
                "network_inconclusive",
            ),
            (
                TorchRuntimePreviewRejectionReason::Inconclusive,
                "inconclusive",
            ),
        ] {
            let rejected = serde_json::to_value(TorchRuntimePreviewOutcome::Rejected {
                reason,
                message: Cow::Borrowed(reason.message()),
                host_driver: None,
            })
            .unwrap();
            assert_eq!(rejected["status"], "rejected");
            assert_eq!(rejected["reason"], code);
            assert_eq!(rejected["message"], reason.message());
            assert_eq!(rejected.as_object().unwrap().len(), 3);
        }
    }

    #[test]
    fn a_host_driver_refusal_carries_the_driver_and_its_download() {
        let value = serde_json::to_value(torch_runtime_preview_host_driver_fixture()).unwrap();
        assert_eq!(value["status"], "rejected");
        assert_eq!(value["reason"], "host_driver");
        assert_eq!(value["hostDriver"]["vendor"], "nvidia");
        assert_eq!(value["hostDriver"]["state"], "missing");
        assert_eq!(value["hostDriver"]["requiredCuda"], "13");
        assert_eq!(value["hostDriver"]["driverCuda"], serde_json::Value::Null);
        assert_eq!(
            value["hostDriver"]["downloadUrl"],
            "https://www.nvidia.com/en-us/drivers/"
        );
        assert!(value["message"]
            .as_str()
            .unwrap()
            .contains("Pumas does not install it"));
        assert_eq!(value.as_object().unwrap().len(), 4);
    }

    #[cfg(feature = "inference-plugins")]
    #[test]
    fn manager_host_driver_refusal_projects_its_reason_and_link() {
        use pumas_app_manager::version_manager::{
            TorchHostDriverIssue, TorchHostDriverState, TorchPreviewOutcome,
        };
        let issue = TorchHostDriverIssue {
            vendor: "nvidia",
            state: TorchHostDriverState::TooOld,
            build: "cu130".into(),
            required_cuda: "13".into(),
            driver_cuda: Some("12.8".into()),
            download_url: "https://www.nvidia.com/en-us/drivers/",
        };
        let message = issue.message();
        let value = serde_json::to_value(
            TorchRuntimePreviewOutcome::try_from(TorchPreviewOutcome::HostDriverRequired { issue })
                .unwrap(),
        )
        .unwrap();
        assert_eq!(value["reason"], "host_driver");
        assert_eq!(value["message"], message);
        assert_eq!(value["hostDriver"]["state"], "too_old");
        assert_eq!(value["hostDriver"]["driverCuda"], "12.8");
        let wrong_vendor = TorchHostDriverIssue {
            vendor: "amd",
            state: TorchHostDriverState::Missing,
            build: "cu130".into(),
            required_cuda: "13".into(),
            driver_cuda: None,
            download_url: "https://www.nvidia.com/en-us/drivers/",
        };
        assert!(
            TorchRuntimePreviewOutcome::try_from(TorchPreviewOutcome::HostDriverRequired {
                issue: wrong_vendor,
            })
            .is_err()
        );
    }

    #[cfg(feature = "inference-plugins")]
    #[test]
    fn an_automatic_selection_projects_its_builds_and_cpu_reason() {
        use pumas_app_manager::version_manager::{
            TorchAutomaticBuilds, TorchHostDriverState, TorchPreview, TorchPreviewOutcome,
        };
        let preview = TorchPreview {
            preview_id: "automatic".into(),
            tag: "v2.14.0".into(),
            build: "auto".into(),
            python: "auto".into(),
            adapter: "none".into(),
            extras: Vec::new(),
            artifacts: Vec::new(),
            evidence: None,
            expires_in_seconds: 1800,
            automatic: Some(TorchAutomaticBuilds {
                candidates: vec!["cpu".into()],
                cpu_only_reason: Some("Automatic selection uses the CPU build".into()),
                driver_state: Some(TorchHostDriverState::Missing),
                driver_cuda: None,
                download_url: Some("https://www.nvidia.com/en-us/drivers/"),
            }),
        };
        let value = serde_json::to_value(
            TorchRuntimePreviewOutcome::try_from(TorchPreviewOutcome::Ready { preview }).unwrap(),
        )
        .unwrap();
        let automatic = &value["preview"]["automatic"];
        assert_eq!(automatic["candidates"], serde_json::json!(["cpu"]));
        assert_eq!(automatic["driverState"], "missing");
        assert_eq!(
            automatic["downloadUrl"],
            "https://www.nvidia.com/en-us/drivers/"
        );
        assert_eq!(
            automatic["cpuOnlyReason"],
            "Automatic selection uses the CPU build"
        );
    }

    #[cfg(feature = "inference-plugins")]
    #[test]
    fn manager_ready_selection_keeps_empty_artifacts_and_is_qualified_without_evidence() {
        use pumas_app_manager::version_manager::{TorchPreview, TorchPreviewOutcome};

        let preview = TorchPreview {
            preview_id: "retained-selection".into(),
            tag: "v2.14.0".into(),
            build: "auto".into(),
            python: "auto".into(),
            adapter: "none".into(),
            extras: Vec::new(),
            artifacts: Vec::new(),
            evidence: None,
            expires_in_seconds: 1800,
            automatic: None,
        };
        let projected =
            TorchRuntimePreviewOutcome::try_from(TorchPreviewOutcome::Ready { preview }).unwrap();
        let value = serde_json::to_value(projected).unwrap();
        assert_eq!(value["status"], "ready");
        assert_eq!(value["preview"]["previewId"], "retained-selection");
        assert_eq!(value["preview"]["artifacts"], serde_json::json!([]));
        // Formerly `unverified`: packages resolved at install may match no
        // record, which is the absence of `evidence`, not a status label.
        assert_eq!(value["preview"]["qualification"], "qualified");
        assert!(value["preview"].get("evidence").is_none());
        assert!(!value.to_string().contains("unverified"));
    }

    #[cfg(feature = "inference-plugins")]
    #[test]
    fn manager_rejection_message_survives_rpc_boundary() {
        use pumas_app_manager::version_manager::{
            TorchPreviewOutcome, TorchPreviewRejectionReason,
        };

        for (reason, expected_reason, message) in [
            (
                TorchPreviewRejectionReason::Unsupported,
                "unsupported",
                "No compatible official Torch wheel was found for this version, build, and Python selection.",
            ),
            (
                TorchPreviewRejectionReason::Inconclusive,
                "inconclusive",
                "The managed Python catalog exceeded the bounded candidate scan.",
            ),
            (
                TorchPreviewRejectionReason::Inconclusive,
                "inconclusive",
                "The managed Python catalog could not be verified.",
            ),
            (
                TorchPreviewRejectionReason::Inconclusive,
                "inconclusive",
                "Official wheel discovery did not complete conclusively.",
            ),
            (
                TorchPreviewRejectionReason::Inconclusive,
                "inconclusive",
                "No stable native CPython candidate is available from the managed provider.",
            ),
            (
                TorchPreviewRejectionReason::Inconclusive,
                "inconclusive",
                "The managed Python interpreter could not be provisioned.",
            ),
            (
                TorchPreviewRejectionReason::Inconclusive,
                "inconclusive",
                "Wheel resolution did not complete conclusively.",
            ),
            (
                TorchPreviewRejectionReason::Inconclusive,
                "inconclusive",
                "Torch artifact checking timed out. Cached wheel downloads may be reused if you retry.",
            ),
            (
                TorchPreviewRejectionReason::Inconclusive,
                "inconclusive",
                "Pip could not complete dependency resolution. Wheel availability is inconclusive; check network or package-index access and retry.",
            ),
        ] {
            let outcome = TorchPreviewOutcome::Rejected { reason, message };
            let projected: TorchRuntimePreviewOutcome = outcome.try_into().unwrap();
            let value = RpcOutcome::TorchRuntimePreview(projected)
                .into_value()
                .unwrap();
            assert_eq!(value["reason"], expected_reason);
            assert_eq!(value["message"], message);
        }
    }

    #[cfg(feature = "inference-plugins")]
    #[test]
    fn manager_unknown_or_mismatched_rejection_message_is_redacted() {
        use pumas_app_manager::version_manager::{
            TorchPreviewOutcome, TorchPreviewRejectionReason,
        };

        for (reason, message, expected_reason, expected_message) in [
            (
                TorchPreviewRejectionReason::ValidationFailed,
                "private resolver stderr /secret/path",
                "validation_failed",
                TorchRuntimePreviewRejectionReason::ValidationFailed.message(),
            ),
            (
                TorchPreviewRejectionReason::Unsupported,
                "The managed Python catalog could not be verified.",
                "unsupported",
                TorchRuntimePreviewRejectionReason::Unsupported.message(),
            ),
        ] {
            let outcome = TorchPreviewOutcome::Rejected { reason, message };
            let projected: TorchRuntimePreviewOutcome = outcome.try_into().unwrap();
            let value = RpcOutcome::TorchRuntimePreview(projected)
                .into_value()
                .unwrap();
            assert_eq!(value["reason"], expected_reason);
            assert_eq!(value["message"], expected_message);
            assert!(!value.to_string().contains(message));
        }
    }

    #[cfg(feature = "inference-plugins")]
    #[test]
    fn a_verified_versions_preview_projects_its_record_as_evidence() {
        use pumas_app_manager::version_manager::{
            TorchPreview, TorchPreviewOutcome, TorchVerifiedPackage, TorchVerifiedRuntime,
        };
        let preview = TorchPreview {
            preview_id: "retained".into(),
            tag: "v2.9.1".into(),
            build: "cu130".into(),
            python: "python3.12".into(),
            adapter: "nunchaku".into(),
            extras: vec!["nunchaku".into()],
            artifacts: Vec::new(),
            evidence: Some(Box::new(TorchVerifiedRuntime {
                tag: "v2.9.1".into(),
                build: "cu130".into(),
                python: "python3.12".into(),
                adapters: vec!["nunchaku".into()],
                extras: vec!["nunchaku".into()],
                verified_on: "2026-09-23".into(),
                scope: "adapter imports".into(),
                source_commit: "5d373bf8".into(),
                packages: vec![TorchVerifiedPackage {
                    name: "nunchaku".into(),
                    version: "1.2.0+torch2.9".into(),
                }],
            })),
            expires_in_seconds: 1800,
            automatic: None,
        };
        let value = serde_json::to_value(
            TorchRuntimePreviewOutcome::try_from(TorchPreviewOutcome::Ready { preview }).unwrap(),
        )
        .unwrap();
        assert_eq!(value["preview"]["qualification"], "qualified");
        // The record's identity and what it verified; its package pins stay
        // with the install selection and the options' `verified` list.
        assert_eq!(
            value["preview"]["evidence"],
            serde_json::json!({
                "tag": "v2.9.1",
                "build": "cu130",
                "python": "python3.12",
                "extras": ["nunchaku"],
                "verifiedOn": "2026-09-23",
                "scope": "adapter imports",
            })
        );
    }

    #[cfg(feature = "export-contract")]
    #[test]
    fn export_includes_preview_outcome_and_fixtures() {
        let schema = desktop_contract_schema().unwrap();
        assert!(schema["schemas"]["TorchRuntimePreviewOutcome"].is_object());
        assert!(schema["schemas"]["TorchRuntimePreviewOutcome"]
            .to_string()
            .contains("\"ready\""));
        assert!(schema["schemas"]["TorchRuntimePreview"].is_object());
        assert!(schema["schemas"]["TorchRuntimePreviewArtifact"].is_object());
        assert!(schema["schemas"]["TorchRuntimePreviewQualification"].is_object());
        assert!(schema["schemas"]["TorchRuntimeEvidence"].is_object());
        assert!(schema["schemas"]["TorchRuntimePreviewRejectionReason"].is_object());
        let fixtures = desktop_contract_fixtures().unwrap();
        assert_eq!(fixtures["torch_runtime_preview_ready"]["status"], "ready");
        assert_eq!(
            fixtures["torch_runtime_preview_validation_failed"]["reason"],
            "validation_failed"
        );
    }
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct GetTorchRuntimeProbeParams {
    tag: String,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct TrialTorchRuntimeParams {
    tag: String,
    #[serde(alias = "profileId")]
    profile_id: String,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct FindTorchAlternativesParams {
    tag: String,
    build: String,
    python: String,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct StopRuntimeProfileGenerationParams {
    #[serde(alias = "profileId")]
    profile_id: String,
    generation: String,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct StopRuntimeProfileGenerationOutcome {
    pub(crate) success: bool,
    pub(crate) stopped: bool,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct TrialTorchRuntimeOutcome {
    pub(crate) success: bool,
    pub(crate) tag: String,
    pub(crate) profile_id: String,
    pub(crate) startup_status: TorchTrialStartupStatus,
    pub(crate) health_status: TorchTrialHealthStatus,
    pub(crate) protocol: Option<u32>,
    pub(crate) capabilities: Vec<String>,
    pub(crate) generation: Option<String>,
    pub(crate) started_by_trial: bool,
    /// Public reason the trial failed; null on success.
    pub(crate) error: Option<String>,
    pub(crate) cleanup: TorchTrialCleanup,
}

#[cfg(all(test, feature = "inference-plugins"))]
mod torch_trial_contract_tests {
    use super::*;

    #[test]
    fn trial_and_generation_stop_reject_untrusted_identity_inputs() {
        let trial = parse_command(
            "trial_torch_runtime",
            Some(&serde_json::json!({"tag":"v2.10.0","profileId":"torch.profile"})),
        )
        .unwrap();
        assert!(matches!(trial, RpcCommand::TrialTorchRuntime { tag, .. } if tag == "v2.10.0"));
        assert!(parse_command(
            "trial_torch_runtime",
            Some(&serde_json::json!({"tag":"v2.10.0","profileId":"../bad"}))
        )
        .is_err());
        assert!(parse_command(
            "stop_runtime_profile_if_generation",
            Some(&serde_json::json!({"profileId":"torch.profile","generation":"0"}))
        )
        .is_err());
        assert!(matches!(
            parse_command(
                "stop_runtime_profile_if_generation",
                Some(&serde_json::json!({"profileId":"torch.profile","generation":"42"}))
            ),
            Ok(RpcCommand::StopRuntimeProfileIfGeneration { generation: 42, .. })
        ));
    }

    #[test]
    fn trial_outcome_has_scoped_startup_and_cleanup_fields() {
        let outcome = TrialTorchRuntimeOutcome {
            success: false,
            tag: "v2.10.0".into(),
            profile_id: "torch.profile".into(),
            startup_status: TorchTrialStartupStatus::Passed,
            health_status: TorchTrialHealthStatus::Failed,
            protocol: Some(3),
            capabilities: vec!["image-generation".into()],
            generation: Some("42".into()),
            started_by_trial: true,
            error: Some("health check failed".into()),
            cleanup: TorchTrialCleanup::StoppedOwnedGeneration,
        };
        let wire = serde_json::to_value(outcome).unwrap();
        assert_eq!(wire["profileId"], "torch.profile");
        assert_eq!(wire["generation"], "42");
        assert_eq!(wire["cleanup"], "stopped_owned_generation");
        assert_eq!(wire["startedByTrial"], true);
    }
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct SwitchVersionParams {
    #[serde(alias = "appId")]
    app_id: String,
    tag: String,
}

/// Cached runtime liveness, preserving the producer's primitive boolean wire value.
#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[serde(transparent)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RuntimeRunningOutcome(bool);

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
impl RuntimeRunningOutcome {
    pub(crate) fn new(running: bool) -> Self {
        Self(running)
    }
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RuntimeStopOutcome {
    success: bool,
    /// Recorded processes the stop left running, each with a reason. Omitted
    /// when nothing was skipped, so the established `{success}` wire holds.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    skipped: Vec<RuntimeStopSkipped>,
}

/// A recorded runtime process a stop refused to signal, and why.
#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RuntimeStopSkipped {
    /// The recorded PID, when the PID file named one.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-contract", schemars(with = "u32"))]
    pid: Option<u32>,
    reason: String,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
impl RuntimeStopOutcome {
    #[cfg(any(feature = "export-contract", test))]
    pub(crate) fn new(success: bool) -> Self {
        Self {
            success,
            skipped: Vec::new(),
        }
    }

    /// The wire outcome of a core stop report. The PID file path stays
    /// server-side; the reason already names the process.
    pub(crate) fn from_report(report: pumas_library::process::RuntimeStopReport) -> Self {
        Self {
            success: report.stopped_any(),
            skipped: report
                .skipped
                .into_iter()
                .map(|skip| RuntimeStopSkipped {
                    pid: skip.pid,
                    reason: skip.reason,
                })
                .collect(),
        }
    }
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RuntimeLaunchOutcome {
    success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-contract", schemars(with = "String"))]
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-contract", schemars(with = "String"))]
    log_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "export-contract", schemars(with = "bool"))]
    ready: Option<bool>,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
impl From<pumas_library::models::LaunchResponse> for RuntimeLaunchOutcome {
    fn from(value: pumas_library::models::LaunchResponse) -> Self {
        Self {
            success: value.success,
            error: value.error,
            log_path: value.log_path,
            ready: value.ready,
        }
    }
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
impl RuntimeLaunchOutcome {
    pub(crate) fn failure(error: impl Into<String>) -> Self {
        Self {
            success: false,
            error: Some(error.into()),
            log_path: None,
            ready: None,
        }
    }
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct InstallVersionDependenciesParams {
    #[serde(alias = "appId")]
    app_id: String,
    tag: String,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct InstallVersionDependenciesOutcome {
    success: bool,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
impl InstallVersionDependenciesOutcome {
    pub(crate) fn new(success: bool) -> Self {
        Self { success }
    }
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct GetReleaseDependenciesParams {
    #[serde(alias = "appId")]
    app_id: String,
    tag: String,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct GetReleaseDependenciesOutcome {
    success: bool,
    dependencies: Vec<String>,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
impl GetReleaseDependenciesOutcome {
    pub(crate) fn new(dependencies: Vec<String>) -> Self {
        Self {
            success: true,
            dependencies,
        }
    }
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct CheckVersionDependenciesParams {
    #[serde(alias = "appId")]
    app_id: String,
    tag: String,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct CheckVersionDependenciesOutcome {
    success: bool,
    dependencies: CheckedVersionDependencies,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct CheckedVersionDependencies {
    installed: Vec<String>,
    missing: Vec<String>,
    requirements_file: Option<String>,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
impl CheckVersionDependenciesOutcome {
    pub(crate) fn new(status: pumas_library::models::DependencyStatus) -> Self {
        Self {
            success: true,
            dependencies: CheckedVersionDependencies {
                installed: status.installed,
                missing: status.missing,
                requirements_file: status.requirements_file,
            },
        }
    }
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[serde(untagged)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) enum InstallVersionOutcome {
    Started(InstallVersionStarted),
    Failed(InstallVersionFailed),
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct InstallVersionStarted {
    success: bool,
    message: String,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct InstallVersionFailed {
    success: bool,
    error: String,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
impl InstallVersionOutcome {
    pub(crate) fn started(tag: &str) -> Self {
        Self::Started(InstallVersionStarted {
            success: true,
            message: format!("Installation of {} started", tag),
        })
    }
    pub(crate) fn failed(error: &PumasError) -> Self {
        Self::Failed(InstallVersionFailed {
            success: false,
            error: PublicError::from(error).message.into(),
        })
    }
    pub(crate) fn missing_manager(app_id: &str) -> Self {
        Self::Failed(InstallVersionFailed {
            success: false,
            error: format!("Version manager not initialized for app: {}", app_id),
        })
    }
}

#[cfg(any(test, feature = "export-contract"))]
pub(crate) fn install_version_requests() -> Vec<(Value, bool)> {
    use serde_json::json;
    let mut cases = vec![];
    for key in ["app_id", "appId"] {
        for value in ["", " \n\t ", " runtime λ "] {
            cases.push((json!({key:value, "tag":value}), true));
        }
        for invalid in [Value::Null, json!(true), json!(42), json!([]), json!({})] {
            cases.push((json!({key:"runtime", "tag":invalid}), false));
            cases.push((json!({key:invalid, "tag":"v1"}), false));
        }
        cases.push((json!({key:"runtime"}), false));
        cases.push((json!({key:"runtime", "tag":"v1", "extra":true}), false));
    }
    cases.extend([
        (json!({}), false),
        (Value::Null, false),
        (json!([]), false),
        (json!(true), false),
        (json!(42), false),
        (json!("runtime"), false),
        (json!({"tag":"v1"}), false),
        (json!({"app_id":"a", "appId":"a", "tag":"v1"}), false),
        (json!({"app_id":"a", "appId":"b", "tag":"v1"}), false),
    ]);
    cases
}

#[cfg(test)]
mod switch_version_admission_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn switch_version_admission_preserves_exact_strings() {
        for (params, accepted) in install_version_requests() {
            let parsed = parse_params::<SwitchVersionParams>(Some(&params));
            assert_eq!(parsed.is_ok(), accepted, "{params}");
            if let Ok(parsed) = parsed {
                assert_eq!(
                    json!(parsed.app_id),
                    *params
                        .get("app_id")
                        .or_else(|| params.get("appId"))
                        .unwrap()
                );
                assert_eq!(json!(parsed.tag), params["tag"]);
            }
        }
        assert!(parse_params::<SwitchVersionParams>(None).is_err());
        assert!(parse_params::<SwitchVersionParams>(Some(
            &json!({"tag":"v1","app_id":"torch","top_n":2})
        ))
        .is_err());
    }
}

#[cfg(any(test, feature = "export-contract"))]
pub(crate) fn runtime_launch_requests() -> Vec<(Option<Value>, bool)> {
    use serde_json::json;
    vec![
        (None, true),
        (Some(json!({})), true),
        (Some(Value::Null), false),
        (Some(json!([])), false),
        (Some(json!(true)), false),
        (Some(json!(1)), false),
        (Some(json!("")), false),
        (Some(json!({"app_id":"torch"})), false),
        (Some(json!({"tag":"v1"})), false),
        (Some(json!({"extra":true})), false),
    ]
}

#[cfg(any(test, feature = "export-contract"))]
fn runtime_launch_responses() -> Vec<(&'static str, pumas_library::models::LaunchResponse)> {
    use pumas_library::models::LaunchResponse;
    vec![
        (
            "runtime_launch_omitted",
            LaunchResponse {
                success: true,
                error: None,
                log_path: None,
                ready: None,
            },
        ),
        (
            "runtime_launch_not_ready",
            LaunchResponse {
                success: true,
                error: None,
                log_path: Some(" fixture/λ.log ".into()),
                ready: Some(false),
            },
        ),
        (
            "runtime_launch_ready",
            LaunchResponse {
                success: true,
                error: None,
                log_path: Some("".into()),
                ready: Some(true),
            },
        ),
        (
            "runtime_launch_failed",
            LaunchResponse {
                success: false,
                error: Some(" exact λ error ".into()),
                log_path: Some(" failure.log ".into()),
                ready: Some(false),
            },
        ),
    ]
}

#[cfg(test)]
mod runtime_running_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn runtime_running_preserves_primitive_handler_and_wrapper_wire() {
        for raw in [true, false] {
            let expected = json!(raw);
            // The original handler serialized the core boolean directly.
            let handler_wire = serde_json::to_value(raw).unwrap();
            let method = "is_torch_running";
            assert_eq!(
                crate::wrapper::wrap_response(method, handler_wire.clone()),
                expected
            );
            let outcome = RuntimeRunningOutcome::new(raw);
            assert_eq!(serde_json::to_value(&outcome).unwrap(), expected);
            #[cfg(feature = "inference-plugins")]
            assert_eq!(
                RpcOutcome::RuntimeRunning(outcome).into_value().unwrap(),
                expected
            );
        }
    }
}

#[cfg(test)]
mod runtime_stop_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn runtime_stop_preserves_boolean_handler_and_wrapper_wire() {
        for (raw, expected) in [
            (true, json!({"success":true})),
            (false, json!({"success":false})),
        ] {
            // The old handler wrapped the core bool before the passthrough wrapper.
            let handler_wire = json!({"success":raw});
            assert_eq!(handler_wire, expected);
            let method = "stop_torch";
            assert_eq!(
                crate::wrapper::wrap_response(method, handler_wire.clone()),
                expected
            );
            let outcome = RuntimeStopOutcome::new(raw);
            assert_eq!(serde_json::to_value(&outcome).unwrap(), expected);
            #[cfg(feature = "inference-plugins")]
            assert_eq!(
                RpcOutcome::RuntimeStop(outcome).into_value().unwrap(),
                expected
            );
        }
    }

    #[test]
    fn runtime_stop_reports_skipped_processes_with_reasons() {
        use pumas_library::process::{RuntimeStopReport, RuntimeStopSkip};
        let report = RuntimeStopReport {
            stopped: vec![],
            skipped: vec![
                RuntimeStopSkip {
                    pid: Some(4242),
                    pid_file: "/private/torch-2.pid".into(),
                    reason: "skipped: not owned by Pumas".into(),
                },
                RuntimeStopSkip {
                    pid: None,
                    pid_file: "/private/torch.pid".into(),
                    reason: "the PID record is unreadable".into(),
                },
            ],
        };
        let wire = serde_json::to_value(RuntimeStopOutcome::from_report(report)).unwrap();
        assert_eq!(
            wire,
            json!({"success":false,"skipped":[
                {"pid":4242,"reason":"skipped: not owned by Pumas"},
                {"reason":"the PID record is unreadable"}
            ]})
        );
        // An empty report keeps the established boolean-only wire.
        let wire =
            serde_json::to_value(RuntimeStopOutcome::from_report(RuntimeStopReport::default()))
                .unwrap();
        assert_eq!(wire, json!({"success":false}));
    }
}

#[cfg(test)]
mod runtime_launch_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn runtime_launch_strict_empty_admission() {
        for (params, accepted) in runtime_launch_requests() {
            assert_eq!(
                parse_params::<RuntimeLaunchParams>(params.as_ref()).is_ok(),
                accepted,
                "{params:?}"
            );
        }
    }

    #[test]
    fn runtime_launch_preserves_core_serialization_and_wrapper() {
        let expected = [
            json!({"success":true}),
            json!({"success":true,"log_path":" fixture/λ.log ","ready":false}),
            json!({"success":true,"log_path":"","ready":true}),
            json!({"success":false,"error":" exact λ error ","log_path":" failure.log ","ready":false}),
        ];
        for ((_, response), expected) in runtime_launch_responses().into_iter().zip(expected) {
            let raw = serde_json::to_value(&response).unwrap();
            assert_eq!(raw, expected);
            let method = "launch_torch";
            assert_eq!(crate::wrapper::wrap_response(method, raw.clone()), expected);
            let outcome = RuntimeLaunchOutcome::from(response);
            assert_eq!(serde_json::to_value(&outcome).unwrap(), expected);
            #[cfg(feature = "inference-plugins")]
            assert_eq!(
                RpcOutcome::RuntimeLaunch(outcome).into_value().unwrap(),
                expected
            );
        }
        assert_eq!(
            serde_json::to_value(RuntimeLaunchOutcome::failure("No active Torch version set"))
                .unwrap(),
            json!({"success":false,"error":"No active Torch version set"})
        );
    }
}

#[cfg(test)]
mod install_version_dependencies_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn install_version_dependencies_admission_preserves_exact_strings() {
        for (params, accepted) in install_version_requests() {
            let parsed = parse_params::<InstallVersionDependenciesParams>(Some(&params));
            assert_eq!(parsed.is_ok(), accepted, "{params}");
            if let Ok(parsed) = parsed {
                assert_eq!(
                    json!(parsed.app_id),
                    *params
                        .get("app_id")
                        .or_else(|| params.get("appId"))
                        .unwrap()
                );
                assert_eq!(json!(parsed.tag), params["tag"]);
            }
        }
        assert!(parse_params::<InstallVersionDependenciesParams>(None).is_err());
        assert!(parse_params::<InstallVersionDependenciesParams>(Some(
            &json!({"tag":"v1","app_id":"torch","top_n":2})
        ))
        .is_err());
    }

    #[test]
    fn install_version_dependencies_preserves_raw_boolean_and_existing_wrapper() {
        for (result, expected) in [
            (true, json!({"success":true})),
            (false, json!({"success":false})),
        ] {
            let raw = serde_json::to_value(result).unwrap();
            assert_eq!(raw, json!(result));
            assert_eq!(
                crate::wrapper::wrap_response("install_version_dependencies", raw),
                expected
            );
            let outcome = InstallVersionDependenciesOutcome::new(result);
            assert_eq!(serde_json::to_value(&outcome).unwrap(), expected);
            #[cfg(feature = "inference-plugins")]
            assert_eq!(
                RpcOutcome::InstallVersionDependencies(outcome)
                    .into_value()
                    .unwrap(),
                expected
            );
        }
    }
}

#[cfg(test)]
mod get_release_dependencies_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn get_release_dependencies_admission_preserves_exact_strings() {
        for (params, accepted) in install_version_requests() {
            let parsed = parse_params::<GetReleaseDependenciesParams>(Some(&params));
            assert_eq!(parsed.is_ok(), accepted, "{params}");
            if let Ok(parsed) = parsed {
                assert_eq!(
                    json!(parsed.app_id),
                    *params
                        .get("app_id")
                        .or_else(|| params.get("appId"))
                        .unwrap()
                );
                assert_eq!(json!(parsed.tag), params["tag"]);
            }
        }
        assert!(parse_params::<GetReleaseDependenciesParams>(None).is_err());
        assert!(parse_params::<GetReleaseDependenciesParams>(Some(
            &json!({"tag":"v1","app_id":"torch","top_n":2})
        ))
        .is_err());
    }

    #[test]
    fn get_release_dependencies_matches_raw_array_and_existing_wrapper() {
        for (dependencies, expected) in [
            (vec![], json!({"success":true,"dependencies":[]})),
            (
                vec![
                    " torch λ ".to_string(),
                    "numpy".into(),
                    "numpy".into(),
                    "".into(),
                ],
                json!({"success":true,"dependencies":[" torch λ ","numpy","numpy",""]}),
            ),
        ] {
            let raw = serde_json::to_value(&dependencies).unwrap();
            assert_eq!(raw, expected["dependencies"]);
            assert_eq!(
                crate::wrapper::wrap_response("get_release_dependencies", raw),
                expected
            );
            let outcome = GetReleaseDependenciesOutcome::new(dependencies);
            assert_eq!(serde_json::to_value(&outcome).unwrap(), expected);
            #[cfg(feature = "inference-plugins")]
            assert_eq!(
                RpcOutcome::GetReleaseDependencies(outcome)
                    .into_value()
                    .unwrap(),
                expected
            );
        }
    }
}

#[cfg(test)]
mod check_version_dependencies_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn check_version_dependencies_admission_preserves_exact_strings() {
        for (params, accepted) in install_version_requests() {
            let parsed = parse_params::<CheckVersionDependenciesParams>(Some(&params));
            assert_eq!(parsed.is_ok(), accepted, "{params}");
            if let Ok(parsed) = parsed {
                assert_eq!(
                    json!(parsed.app_id),
                    params
                        .get("app_id")
                        .or_else(|| params.get("appId"))
                        .unwrap()
                        .clone()
                );
                assert_eq!(json!(parsed.tag), params["tag"]);
            }
        }
        assert!(parse_params::<CheckVersionDependenciesParams>(None).is_err());
    }

    #[test]
    fn check_version_dependencies_matches_actual_producer_and_wrapper() {
        for status in [
            pumas_library::models::DependencyStatus::default(),
            pumas_library::models::DependencyStatus {
                installed: vec![" torch λ ".into()],
                missing: vec!["numpy>=1".into()],
                requirements_file: Some(" fixture/requirements.txt ".into()),
            },
        ] {
            let raw = serde_json::to_value(&status).unwrap();
            assert!(raw.get("requirementsFile").is_some());
            let wrapped = crate::wrapper::wrap_response("check_version_dependencies", raw);
            let typed = serde_json::to_value(CheckVersionDependenciesOutcome::new(status)).unwrap();
            assert_eq!(typed, wrapped);
            #[cfg(feature = "inference-plugins")]
            assert_eq!(
                RpcOutcome::CheckVersionDependencies(CheckVersionDependenciesOutcome::new(
                    serde_json::from_value(typed["dependencies"].clone()).unwrap()
                ))
                .into_value()
                .unwrap(),
                typed
            );
        }
    }
}

#[cfg(test)]
mod install_version_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn install_version_request_corpus_preserves_exact_values() {
        for (params, accepted) in install_version_requests() {
            let parsed = parse_params::<InstallVersionParams>(Some(&params));
            assert_eq!(parsed.is_ok(), accepted, "{params}");
            if let Ok(parsed) = parsed {
                assert_eq!(
                    parsed.app_id,
                    params
                        .get("app_id")
                        .or_else(|| params.get("appId"))
                        .unwrap()
                        .as_str()
                        .unwrap()
                );
                assert_eq!(parsed.tag, params["tag"].as_str().unwrap());
            }
            let command = parse_command("install_version", Some(&params));
            #[cfg(feature = "inference-plugins")]
            assert_eq!(command.is_ok(), accepted, "{params}");
            #[cfg(not(feature = "inference-plugins"))]
            assert_eq!(command.err().unwrap().code, -32601);
        }
        assert!(parse_params::<InstallVersionParams>(None).is_err());
    }

    #[test]
    fn install_version_exact_serialization_and_wrapper_parity() {
        for (outcome, expected) in [
            (
                InstallVersionOutcome::started(" vλ "),
                json!({"success":true,"message":"Installation of  vλ  started"}),
            ),
            (
                InstallVersionOutcome::missing_manager(" λ "),
                json!({"success":false,"error":"Version manager not initialized for app:  λ "}),
            ),
            (
                InstallVersionOutcome::failed(&PumasError::Config {
                    message: "secret /private/path https://token@example.com".into(),
                }),
                json!({"success":false,"error":"Configuration error: secret /private/path https://[redacted]@example.com"}),
            ),
        ] {
            assert_eq!(serde_json::to_value(&outcome).unwrap(), expected);
            assert_eq!(
                crate::wrapper::wrap_response("install_version", expected.clone()),
                expected
            );
            #[cfg(feature = "inference-plugins")]
            assert_eq!(
                RpcOutcome::InstallVersion(outcome).into_value().unwrap(),
                expected
            );
        }
    }
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct SetDefaultVersionParams {
    #[serde(alias = "appId")]
    app_id: String,
    #[serde(default)]
    tag: Option<String>,
}

#[cfg(any(test, feature = "export-contract"))]
pub(crate) fn set_default_version_requests() -> Vec<(Value, bool)> {
    use serde_json::json;
    let mut cases = vec![];
    for key in ["app_id", "appId"] {
        for app in ["", " runtime λ "] {
            cases.push((json!({key: app}), true));
            for tag in [Value::Null, json!(""), json!(" \n\t "), json!(" vλ.1 ")] {
                cases.push((json!({key: app, "tag": tag}), true));
            }
        }
        for invalid in [json!(true), json!(42), json!([]), json!({})] {
            cases.push((json!({key:"runtime", "tag":invalid}), false));
            cases.push((json!({key:invalid}), false));
        }
        cases.push((json!({key:null}), false));
        cases.push((json!({key:"runtime", "extra":true}), false));
    }
    cases.extend([
        (json!({}), false),
        (Value::Null, false),
        (json!([]), false),
        (json!(true), false),
        (json!(42), false),
        (json!("runtime"), false),
        (json!({"tag":"v1"}), false),
        (json!({"app_id":"a", "appId":"a"}), false),
        (json!({"app_id":"a", "appId":"b"}), false),
    ]);
    cases
}

#[cfg(test)]
mod set_default_version_tests {
    use super::*;

    #[test]
    fn set_default_version_request_corpus_and_exact_values() {
        for (params, accepted) in set_default_version_requests() {
            let parsed = parse_params::<SetDefaultVersionParams>(Some(&params));
            assert_eq!(parsed.is_ok(), accepted, "{params}");
            if let Ok(parsed) = parsed {
                assert_eq!(
                    parsed.app_id,
                    params
                        .get("app_id")
                        .or_else(|| params.get("appId"))
                        .unwrap()
                        .as_str()
                        .unwrap()
                );
                assert_eq!(
                    parsed.tag,
                    serde_json::from_value::<Option<String>>(
                        params.get("tag").cloned().unwrap_or(Value::Null)
                    )
                    .unwrap()
                );
            }
            let command = parse_command("set_default_version", Some(&params));
            #[cfg(feature = "inference-plugins")]
            assert_eq!(command.is_ok(), accepted, "{params}");
            #[cfg(not(feature = "inference-plugins"))]
            assert_eq!(command.err().unwrap().code, -32601);
        }
        assert!(parse_params::<SetDefaultVersionParams>(None).is_err());
    }

    #[test]
    fn set_default_version_preserves_boolean_wrapper_parity() {
        for success in [true, false] {
            let outcome = SetDefaultVersionOutcome::new(success);
            let expected = crate::wrapper::wrap_response("set_default_version", success.into());
            assert_eq!(serde_json::to_value(&outcome).unwrap(), expected);
            #[cfg(feature = "inference-plugins")]
            {
                let rpc = RpcOutcome::SetDefaultVersion(outcome);
                assert!(!rpc.uses_response_wrapper());
                assert_eq!(rpc.into_value().unwrap(), expected);
            }
        }
    }
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct SetDefaultVersionOutcome {
    success: bool,
}

#[cfg(any(feature = "inference-plugins", feature = "export-contract", test))]
impl SetDefaultVersionOutcome {
    pub(crate) const fn new(success: bool) -> Self {
        Self { success }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct UpdateModelNotesParams {
    #[serde(alias = "modelId")]
    model_id: String,
    #[serde(default, alias = "model_notes")]
    notes: Option<String>,
}

/// `repair_library_consistency` parameters.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct RepairLibraryConsistencyParams {
    /// Required: `true` reports the plan only, `false` applies it.
    #[serde(default)]
    dry_run: Option<bool>,
}

/// `set_model_category` parameters: `category: null` clears the choice.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct SetModelCategoryParams {
    #[serde(alias = "modelId")]
    model_id: String,
    /// Required: a category name, or `null` to clear the choice. A missing
    /// field must never clear a choice by accident.
    #[serde(default, deserialize_with = "present_value")]
    #[cfg_attr(feature = "export-contract", schemars(with = "Option<String>"))]
    category: Option<Option<String>>,
}

/// Distinguish an explicit `null` (`Some(None)`) from a missing field (`None`).
fn present_value<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

/// Categories a person can choose: every category except `unknown`, which is
/// cleared instead.
pub(crate) const CHOOSABLE_MODEL_CATEGORIES: [pumas_library::model_library::ModelType; 9] = {
    let all = pumas_library::model_library::ModelType::ALL;
    [
        all[0], all[1], all[2], all[3], all[4], all[5], all[6], all[7], all[8],
    ]
};

/// A choosable category by its exact name. HF task tags are not accepted
/// here: the choice must be one of the categories the library shows.
fn parse_model_category(
    value: &str,
) -> Result<pumas_library::model_library::ModelType, PublicError> {
    CHOOSABLE_MODEL_CATEGORIES
        .iter()
        .copied()
        .find(|category| category.as_str() == value.trim())
        .ok_or_else(|| {
            let names: Vec<&str> = CHOOSABLE_MODEL_CATEGORIES
                .iter()
                .map(|category| category.as_str())
                .collect();
            PublicError::from(&PumasError::InvalidParams {
                message: format!(
                    "category must be one of {}, or null to re-detect it",
                    names.join(", ")
                ),
            })
        })
}

/// The category now recorded for a model after `set_model_category`.
#[derive(Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ModelCategoryOutcome {
    success: bool,
    model_id: String,
    category: String,
}

impl ModelCategoryOutcome {
    pub(crate) fn new(model_id: &str, category: pumas_library::model_library::ModelType) -> Self {
        Self {
            success: true,
            model_id: model_id.to_string(),
            category: category.as_str().to_string(),
        }
    }
}

#[cfg(any(test, feature = "export-contract"))]
fn update_model_notes_requests() -> Vec<(Value, bool)> {
    use serde_json::json;
    let mut cases = Vec::new();
    for model in ["model_id", "modelId"] {
        cases.push((json!({model:" Exact model "}), true));
        for notes in ["notes", "model_notes"] {
            for text in [
                Value::Null,
                json!(""),
                json!(" \n\t "),
                json!("  # λ notes\n**exact**  "),
            ] {
                cases.push((json!({model:" Exact model ",notes:text}), true));
            }
            for invalid in [json!(true), json!(42), json!([]), json!({})] {
                cases.push((json!({model:"model",notes:invalid}), false));
            }
        }
    }
    cases.extend([
        (json!({"model_id":""}), true),
        (json!({}), false),
        (Value::Null, false),
        (json!([]), false),
        (json!({"model_id":null}), false),
        (json!({"modelId":42}), false),
        (json!({"model_id":"m","modelId":"m"}), false),
        (
            json!({"model_id":"m","notes":null,"model_notes":null}),
            false,
        ),
        (json!({"modelId":"m","notes":"a","model_notes":"b"}), false),
        (json!({"model_id":"m","notes":"text","extra":true}), false),
    ]);
    cases
}

#[cfg(test)]
mod update_model_notes_tests {
    use super::*;
    #[test]
    fn update_model_notes_admission_preserves_text_and_explicit_clear_semantics() {
        assert!(parse_command("update_model_notes", None).is_err());
        for (params, expected) in update_model_notes_requests() {
            let parsed = parse_command("update_model_notes", Some(&params));
            assert_eq!(parsed.is_ok(), expected, "{params}");
            if expected {
                let command = parsed.unwrap();
                assert_eq!(command.method(), "update_model_notes");
                let RpcCommand::UpdateModelNotes { model_id, notes } = command else {
                    panic!("typed notes expected");
                };
                assert_eq!(
                    model_id,
                    params
                        .get("model_id")
                        .or_else(|| params.get("modelId"))
                        .unwrap()
                        .as_str()
                        .unwrap()
                );
                let expected: Option<String> = serde_json::from_value(
                    params
                        .get("notes")
                        .or_else(|| params.get("model_notes"))
                        .cloned()
                        .unwrap_or(Value::Null),
                )
                .unwrap();
                assert_eq!(notes, expected);
            } else {
                assert_eq!(parsed.err().unwrap().code, -32602);
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct UpdateInferenceSettingsParams {
    #[serde(alias = "modelId")]
    model_id: String,
    #[serde(
        alias = "inference_settings",
        alias = "inferenceSettings",
        deserialize_with = "inference_setting_objects"
    )]
    settings: Vec<InferenceSettingInput>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
struct InferenceSettingInput {
    key: String,
    label: String,
    param_type: pumas_library::models::ParamType,
    // Missing JSON Value fields otherwise deserialize as null. Mutation input
    // must distinguish an explicit null default from an omitted default.
    #[serde(deserialize_with = "required_json_value")]
    default: Value,
    #[serde(default)]
    description: Option<String>,
    #[serde(default, deserialize_with = "inference_constraints_object")]
    constraints: Option<InferenceConstraintsInput>,
    /// Read-only: derived from the model's surface on every read. Accepted
    /// so settings read back can be submitted as they are, then ignored.
    #[serde(default)]
    #[allow(dead_code)]
    blank_means: Option<String>,
    /// Read-only, like `blank_means`.
    #[serde(default)]
    #[allow(dead_code)]
    runtimes: Option<Vec<pumas_library::models::InferenceSettingRuntime>>,
}

fn inference_setting_objects<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<InferenceSettingInput>, D::Error> {
    // Derived structs also accept positional sequences. The desktop request
    // admits object entries only, independently of core persistence serde.
    Vec::<Map<String, Value>>::deserialize(deserializer)?
        .into_iter()
        .map(|object| {
            serde_json::from_value(Value::Object(object)).map_err(serde::de::Error::custom)
        })
        .collect()
}

fn inference_constraints_object<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<InferenceConstraintsInput>, D::Error> {
    Option::<Map<String, Value>>::deserialize(deserializer)?
        .map(|object| {
            serde_json::from_value(Value::Object(object)).map_err(serde::de::Error::custom)
        })
        .transpose()
}

fn required_json_value<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Value, D::Error> {
    Value::deserialize(deserializer)
}

#[cfg(any(test, feature = "export-contract"))]
fn update_inference_settings_requests() -> Vec<(Value, bool)> {
    use serde_json::json;
    let setting =
        json!({"key":" Exact λ ","label":" Exact label ","param_type":"Integer","default":null});
    let mut cases = Vec::new();
    for model_key in ["model_id", "modelId"] {
        for settings_key in ["settings", "inference_settings", "inferenceSettings"] {
            cases.push((
                json!({model_key:" Exact model ",settings_key:[setting.clone(),setting.clone()]}),
                true,
            ));
            cases.push((json!({model_key:"",settings_key:[]}), true));
        }
    }
    for invalid in [
        Value::Null,
        json!({}),
        json!("invalid"),
        json!([null]),
        json!([1]),
    ] {
        cases.push((json!({"model_id":"model","settings":invalid}), false));
    }
    cases.push((json!({"model_id":"model"}), false));
    cases.push((
        json!({"model_id":"model","settings":[["key","label","Integer",null]]}),
        false,
    ));
    cases.push((json!({"model_id":null,"settings":[]}), false));
    cases.push((json!({"modelId":42,"settings":[]}), false));
    cases.push((json!([]), false));
    cases.push((Value::Null, false));
    cases.push((json!({"settings":[]}), false));
    cases.push((
        json!({"model_id":"model","modelId":"model","settings":[]}),
        false,
    ));
    for (first, second) in [
        ("settings", "inference_settings"),
        ("settings", "inferenceSettings"),
        ("inference_settings", "inferenceSettings"),
    ] {
        cases.push((json!({"model_id":"model",first:[],second:[]}), false));
    }
    cases.push((
        json!({"model_id":"model","settings":[],"extra":true}),
        false,
    ));
    for key in ["key", "label", "param_type", "default"] {
        let mut invalid = setting.clone();
        invalid.as_object_mut().unwrap().remove(key);
        cases.push((json!({"model_id":"model","settings":[invalid]}), false));
    }
    for (key, value) in [
        ("extra", json!(true)),
        ("key", Value::Null),
        ("param_type", json!("integer")),
        ("description", json!(3)),
        ("constraints", json!([])),
        ("constraints", json!({"extra":true})),
        ("constraints", json!({"min":"1"})),
        ("constraints", json!({"allowed_values":false})),
        ("default", json!({"deep":[MAX_JS_SAFE_INTEGER+1]})),
        ("constraints", json!({"allowed_values":[{"deep":1e30}]})),
    ] {
        let mut invalid = setting.clone();
        invalid[key] = value;
        cases.push((json!({"model_id":"model","settings":[invalid]}), false));
    }
    for constraints in [
        Value::Null,
        json!({}),
        json!({"min":null,"max":null,"allowed_values":null}),
        json!({"min":4.5,"max":-2.0,"allowed_values":[null,{"arbitrary":[1,false]}]}),
    ] {
        let mut valid = setting.clone();
        valid["constraints"] = constraints;
        valid["description"] = Value::Null;
        valid["default"] = json!({"arbitrary":[true,-0.125,MAX_JS_SAFE_INTEGER]});
        cases.push((json!({"model_id":"model","settings":[valid]}), true));
    }
    cases
}

#[cfg(test)]
mod inference_update_admission_tests {
    use super::*;

    #[test]
    fn update_inference_settings_preserves_explicit_intent_and_rejects_invalid_inputs() {
        assert!(parse_command("update_inference_settings", None).is_err());
        for (params, expected) in update_inference_settings_requests() {
            let result = parse_command("update_inference_settings", Some(&params));
            assert_eq!(result.is_ok(), expected, "{params}");
            if expected {
                let command = result.unwrap();
                assert_eq!(command.method(), "update_inference_settings");
                let RpcCommand::UpdateInferenceSettings { model_id, settings } = command else {
                    panic!("typed update expected");
                };
                assert_eq!(
                    model_id,
                    params
                        .get("model_id")
                        .or_else(|| params.get("modelId"))
                        .unwrap()
                        .as_str()
                        .unwrap()
                );
                let selected = params
                    .get("settings")
                    .or_else(|| params.get("inference_settings"))
                    .or_else(|| params.get("inferenceSettings"))
                    .unwrap();
                let expected: Vec<pumas_library::models::InferenceParamSchema> =
                    serde_json::from_value(selected.clone()).unwrap();
                assert_eq!(
                    serde_json::to_value(settings).unwrap(),
                    serde_json::to_value(expected).unwrap()
                );
            } else {
                assert_eq!(result.err().unwrap().code, -32602);
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
struct InferenceConstraintsInput {
    #[serde(default)]
    min: Option<f64>,
    #[serde(default)]
    max: Option<f64>,
    #[serde(default)]
    allowed_values: Option<Vec<Value>>,
}

impl InferenceSettingInput {
    fn into_core(self) -> Result<pumas_library::models::InferenceParamSchema, PublicError> {
        if !desktop_json_representable(&self.default)
            || self.constraints.as_ref().is_some_and(|constraints| {
                [constraints.min, constraints.max]
                    .into_iter()
                    .flatten()
                    .any(|value| !value.is_finite())
                    || constraints.allowed_values.as_ref().is_some_and(|values| {
                        values
                            .iter()
                            .any(|value| !desktop_json_representable(value))
                    })
            })
        {
            return Err(PublicError::invalid_params_because(
                "`settings` contain a non-finite number or a value JSON cannot represent",
            ));
        }
        Ok(pumas_library::models::InferenceParamSchema {
            key: self.key,
            label: self.label,
            param_type: self.param_type,
            default: self.default,
            description: self.description,
            constraints: self.constraints.map(|constraints| {
                pumas_library::models::ParamConstraints {
                    min: constraints.min,
                    max: constraints.max,
                    allowed_values: constraints.allowed_values,
                }
            }),
            // Derived from the backend surface on read; never submitted.
            blank_means: None,
            runtimes: None,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct GetHfDownloadDetailsParams {
    #[serde(alias = "repoId")]
    repo_id: String,
    #[serde(default)]
    quants: Option<Vec<String>>,
}

#[cfg(any(test, feature = "export-contract"))]
fn hf_download_details_requests() -> Vec<(Value, bool)> {
    use serde_json::json;
    vec![
        (json!({"repo_id":"Owner/Exact.Repo"}), true),
        (json!({"repoId":"Owner/Exact.Repo","quants":null}), true),
        (json!({"repo_id":"","quants":[]}), true),
        (
            json!({"repoId":" 空 / Repo ","quants":[" Q4 ","", "量化", " Q4 "]}),
            true,
        ),
        (json!({"repo_id":"a/b","repoId":"a/b"}), false),
        (json!({"repo_id":"a/b","extra":true}), false),
        (json!({"repoId":"a/b","extra":true}), false),
        (json!({}), false),
        (json!({"repo_id":null}), false),
        (json!({"repoId":42}), false),
        (json!({"repo_id":"a/b","quants":"Q4"}), false),
        (json!({"repoId":"a/b","quants":["Q4",null]}), false),
        (json!({"repo_id":"a/b","quants":[1]}), false),
        (json!({"repo_id":"a/b","quants":{}}), false),
        (json!([]), false),
        (Value::Null, false),
    ]
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
struct RuntimeLaunchParams {}

/// `check_launcher_updates` request. `force_refresh` bypasses the cached check.
#[derive(Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct CheckLauncherUpdatesParams {
    #[serde(default, alias = "forceRefresh")]
    force_refresh: bool,
}

#[cfg(feature = "inference-plugins")]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GetAppStatusParams {
    #[serde(alias = "appId")]
    app_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
struct SetHfTokenParams {
    token: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
struct SetGitHubTokenParams {
    token: String,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct GetLinkHealthParams {
    #[serde(default, alias = "versionTag")]
    version_tag: Option<String>,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct VersionTagParams {
    #[serde(alias = "versionTag")]
    version_tag: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
struct ModelIdParams {
    #[serde(alias = "modelId")]
    model_id: String,
}

/// `get_model_run_options` request: the model, and optionally the run being
/// set up, so the answer covers its context and parallel requests. Every
/// draft field is optional; a request naming only the model is unchanged.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[cfg_attr(not(feature = "inference-plugins"), allow(dead_code))]
struct ModelRunOptionsParams {
    #[serde(alias = "modelId")]
    model_id: String,
    #[serde(default)]
    profile_id: Option<pumas_library::models::RuntimeProfileId>,
    #[serde(default)]
    device_mode: Option<pumas_library::models::RuntimeDeviceMode>,
    #[serde(default)]
    context_size: Option<u32>,
    #[serde(default)]
    parallel_requests: Option<u32>,
}

/// `get_model_parts` request: the model, and optionally one runtime and the
/// recipe of it to answer for.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
struct ModelPartsParams {
    #[serde(alias = "modelId")]
    model_id: String,
    #[serde(default)]
    runtime: Option<String>,
    #[serde(default)]
    recipe: Option<String>,
    /// The runtime profile the model is to run with: its runtime version's
    /// recipes are read. Without one, the active version's are.
    #[serde(default, alias = "profileId")]
    profile_id: Option<String>,
    /// Whether to look through the library for files that could fill the
    /// parts; true when absent.
    #[serde(default)]
    candidates: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
struct SetModelComponentsParams {
    #[serde(alias = "modelId")]
    model_id: String,
    /// Read strictly by `ModelComponents::from_request`.
    #[cfg_attr(
        feature = "export-contract",
        schemars(with = "pumas_library::model_library::components::ModelComponents")
    )]
    components: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResolveModelDeclarationsParams {
    #[serde(alias = "modelId")]
    model_id: String,
    #[serde(default, alias = "repoId")]
    repo_id: Option<String>,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct FilePathParams {
    #[serde(alias = "filePath")]
    file_path: String,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct FilePathsParams {
    #[serde(alias = "filePaths")]
    file_paths: Vec<String>,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct SetModelLinkExclusionParams {
    #[serde(alias = "modelId")]
    model_id: String,
    #[serde(alias = "appId")]
    app_id: String,
    #[serde(default = "default_true")]
    excluded: bool,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct AppIdParams {
    #[serde(alias = "appId")]
    app_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
struct StartModelConversionParams {
    #[serde(alias = "modelId")]
    model_id: String,
    direction: String,
    #[serde(default, alias = "targetQuant")]
    target_quant: Option<String>,
    #[serde(default, alias = "outputName")]
    output_name: Option<String>,
    #[serde(default, alias = "imatrixCalibrationFile")]
    imatrix_calibration_file: Option<String>,
    #[serde(default, alias = "forceImatrix")]
    force_imatrix: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
struct ConversionIdParams {
    #[serde(alias = "conversionId")]
    conversion_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
struct StartConversionSetupParams {
    #[serde(default)]
    expected_previous_operation_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
struct StartBackendSetupParams {
    backend: QuantBackend,
    #[serde(default)]
    expected_previous_operation_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
struct GetBackendSetupParams {
    backend: QuantBackend,
}

#[cfg(any(test, feature = "export-contract"))]
fn backend_setup_requests() -> Vec<(&'static str, Value, bool)> {
    let mut requests = Vec::new();
    for backend in ["python_conversion", "llama_cpp", "nvfp4", "sherry"] {
        requests.push((
            "get_backend_setup",
            serde_json::json!({"backend":backend}),
            true,
        ));
        requests.push((
            "start_backend_setup",
            serde_json::json!({"backend":backend}),
            true,
        ));
        requests.push((
            "start_backend_setup",
            serde_json::json!({"backend":backend,"expected_previous_operation_id":null}),
            true,
        ));
        requests.push(("start_backend_setup", serde_json::json!({"backend":backend,"expected_previous_operation_id":"00112233-4455-4677-8899-aabbccddeeff"}), true));
    }
    for method in ["start_backend_setup", "get_backend_setup"] {
        for params in [
            serde_json::json!({}),
            serde_json::json!(null),
            serde_json::json!([]),
            serde_json::json!({"backend":"LlamaCpp"}),
            serde_json::json!({"backend":"unknown"}),
            serde_json::json!({"backend":null}),
            serde_json::json!({"backend":7}),
            serde_json::json!({"backend":"llama_cpp","extra":true}),
        ] {
            requests.push((method, params, false));
        }
    }
    for token in [
        serde_json::json!("bad"),
        serde_json::json!("00112233-4455-4677-8899-AABBCCDDEEFF"),
        serde_json::json!(7),
        serde_json::json!({}),
    ] {
        requests.push((
            "start_backend_setup",
            serde_json::json!({"backend":"llama_cpp","expected_previous_operation_id":token}),
            false,
        ));
    }
    requests.push((
        "get_backend_setup",
        serde_json::json!({"backend":"llama_cpp","expected_previous_operation_id":null}),
        false,
    ));
    requests
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetupQuantizationBackendParams {
    backend: String,
}

/// `open_path` request: an existing local path to open in the file manager.
#[derive(Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct OpenPathParams {
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenUrlParams {
    url: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
struct DownloadModelFromHfParams {
    #[serde(alias = "repoId")]
    repo_id: String,
    family: String,
    #[serde(alias = "officialName")]
    official_name: String,
    #[serde(default, alias = "modelType")]
    model_type: Option<String>,
    #[serde(default)]
    quant: Option<String>,
    #[serde(default)]
    filename: Option<String>,
    #[serde(default)]
    filenames: Option<Vec<String>>,
    #[serde(default, alias = "pipelineTag")]
    pipeline_tag: Option<String>,
    #[serde(default)]
    subtype: Option<String>,
    #[serde(default, alias = "releaseDate")]
    release_date: Option<String>,
    #[serde(default, alias = "downloadUrl")]
    download_url: Option<String>,
    #[serde(default, alias = "modelCardJson")]
    model_card_json: Option<String>,
    #[serde(default, alias = "licenseStatus")]
    license_status: Option<String>,
    /// The library volume to download to. The main drive when absent.
    #[serde(default, alias = "volumeId")]
    volume_id: Option<String>,
}

impl DownloadModelFromHfParams {
    fn into_request(self) -> Result<(DownloadRequest, Option<String>), PublicError> {
        let volume_id = validate_optional_bounded("volume_id", self.volume_id)?;
        let request = DownloadRequest {
            repo_id: validate_bounded_non_empty("repo_id", self.repo_id, MAX_IDENTIFIER_BYTES)?,
            family: validate_bounded_non_empty("family", self.family, MAX_IDENTIFIER_BYTES)?,
            official_name: validate_bounded_non_empty(
                "official_name",
                self.official_name,
                MAX_IDENTIFIER_BYTES,
            )?,
            model_type: validate_optional_bounded("model_type", self.model_type)?,
            quant: validate_optional_bounded("quant", self.quant)?,
            filename: validate_optional_bounded("filename", self.filename)?,
            filenames: self
                .filenames
                .map(|filenames| validate_bounded_collection("filenames", filenames))
                .transpose()?,
            pipeline_tag: validate_optional_bounded(
                "pipeline_tag",
                self.pipeline_tag.or(self.subtype),
            )?,
            bundle_format: None,
            pipeline_class: None,
            release_date: validate_optional_bounded("release_date", self.release_date)?,
            download_url: validate_optional_bounded("download_url", self.download_url)?,
            model_card_json: validate_optional_bounded_with_limit(
                "model_card_json",
                self.model_card_json,
                MAX_METADATA_JSON_BYTES,
            )?,
            license_status: validate_optional_bounded("license_status", self.license_status)?,
        };
        Ok((request, volume_id))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
struct DownloadIdParams {
    #[serde(alias = "downloadId")]
    download_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
struct RecoverDownloadParams {
    #[serde(rename = "modelId")]
    model_id: String,
    #[serde(rename = "recoveryToken")]
    recovery_token: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IntentRequirementParams {
    requirement: ModelRequirement,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IntentEnsureParams {
    request: EnsureModelRequest,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IntentReferenceParams {
    reference: ModelEnsureRef,
}

const fn default_true() -> bool {
    true
}

impl AdmittedRpcRequest {
    pub(crate) fn decode(body: &[u8]) -> Result<Self, RpcAdmissionError> {
        // The body is decoded once, at the HTTP boundary, by axum's JSON
        // extractor; every later step admits fields from this value.
        let axum::Json(value) =
            axum::Json::<Value>::from_bytes(body).map_err(|_| RpcAdmissionError {
                id: None,
                error: PublicError::parse_error(),
            })?;
        let object = value.as_object().ok_or_else(invalid_request_without_id)?;
        let id = parse_request_id(object)?;

        if object
            .keys()
            .any(|key| !matches!(key.as_str(), "jsonrpc" | "method" | "params" | "id"))
        {
            return Err(RpcAdmissionError {
                id,
                error: PublicError::invalid_request(),
            });
        }

        if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Err(RpcAdmissionError {
                id,
                error: PublicError::invalid_request(),
            });
        }

        let method = object
            .get("method")
            .and_then(Value::as_str)
            .filter(|method| !method.is_empty() && method.len() <= MAX_METHOD_BYTES)
            .ok_or_else(|| RpcAdmissionError {
                id: id.clone(),
                error: PublicError::invalid_request(),
            })?;
        let params = object.get("params");
        let command = parse_command(method, params).map_err(|error| RpcAdmissionError {
            id: id.clone(),
            error,
        })?;

        Ok(Self { id, command })
    }
}

fn invalid_request_without_id() -> RpcAdmissionError {
    RpcAdmissionError {
        id: None,
        error: PublicError::invalid_request(),
    }
}

fn parse_request_id(object: &Map<String, Value>) -> Result<Option<Value>, RpcAdmissionError> {
    let Some(id) = object.get("id") else {
        return Ok(None);
    };
    let valid = match id {
        Value::Null => true,
        Value::String(value) => value.len() <= MAX_IDENTIFIER_BYTES,
        Value::Number(value) => value.as_i64().is_some() || value.as_u64().is_some(),
        Value::Bool(_) | Value::Array(_) | Value::Object(_) => false,
    };
    if valid {
        Ok((!id.is_null()).then(|| id.clone()))
    } else {
        Err(invalid_request_without_id())
    }
}

/// Every method that worked on the local Ollama Pumas ran until v0.9.0. They
/// answer with why they no longer do, not as unknown methods.
pub(crate) const LOCAL_OLLAMA_METHODS: [&str; 14] = [
    "is_ollama_running",
    "launch_ollama",
    "stop_ollama",
    "ollama_list_models",
    "ollama_list_models_for_profile",
    "ollama_create_model",
    "ollama_create_model_for_profile",
    "ollama_delete_model",
    "ollama_delete_model_for_profile",
    "ollama_load_model",
    "ollama_load_model_for_profile",
    "ollama_unload_model",
    "ollama_unload_model_for_profile",
    "ollama_list_running",
];

/// Whether a request is for the removed local Ollama: one of its methods, or
/// a runtime method for the app id it had. The methods that keep an app's
/// link exclusions take any app id and still read what was saved for it, and
/// its status is a plain "not running".
fn names_local_ollama(method: &str, params: Option<&Value>) -> bool {
    if LOCAL_OLLAMA_METHODS.contains(&method) {
        return true;
    }
    let app_id = params.and_then(|params| params.get("app_id").or_else(|| params.get("appId")));
    app_id.and_then(Value::as_str) == Some(pumas_library::local_ollama::APP_ID)
        && !matches!(
            method,
            "set_model_link_exclusion" | "get_link_exclusions" | "get_app_status"
        )
}

fn parse_command(method: &str, params: Option<&Value>) -> Result<RpcCommand, PublicError> {
    let empty = || parse_params::<RuntimeLaunchParams>(params).map(|_| ());
    let download_request = || {
        parse_params::<DownloadModelFromHfParams>(params)
            .and_then(DownloadModelFromHfParams::into_request)
    };
    if names_local_ollama(method, params) {
        return Err(PublicError::unavailable_because(
            pumas_library::local_ollama::REMOVED_REASON,
        ));
    }
    match method {
        "get_s3_transfer_retry" => {
            let request = parse_params::<S3ImportStatusParams>(params)?;
            if let Some(id) = &request.operation_id {
                validate_s3_id(id)?;
            }
            Ok(RpcCommand::GetS3TransferRetry {
                operation_id: request.operation_id,
            })
        }
        "retry_s3_model_transfer" => {
            let request = parse_params::<S3TransferRetryParams>(params)?;
            request.validate()?;
            Ok(RpcCommand::RetryS3ModelTransfer { request })
        }
        "inspect_persisted_s3_imports" => {
            empty()?;
            Ok(RpcCommand::InspectPersistedS3Imports)
        }
        "list_s3_sources" => {
            empty()?;
            Ok(RpcCommand::ListS3Sources)
        }
        "create_s3_source" => {
            let request = parse_params::<S3SourceSaveParams>(params)?;
            request.validate()?;
            Ok(RpcCommand::CreateS3Source {
                request: Box::new(request),
            })
        }
        "update_s3_source" => {
            let request = parse_params::<S3SourceUpdateParams>(params)?;
            request.validate()?;
            Ok(RpcCommand::UpdateS3Source {
                request: Box::new(request),
            })
        }
        "delete_s3_source" => {
            let request = parse_params::<S3SourceIdParams>(params)?;
            request.validate()?;
            Ok(RpcCommand::DeleteS3Source { id: request.id })
        }
        "start_s3_source_import" => {
            let request = parse_params::<S3SourceImportParams>(params)?;
            request.validate()?;
            Ok(RpcCommand::StartS3SourceImport {
                request: Box::new(request),
            })
        }
        "start_s3_prefix_import" => {
            let request = parse_params::<S3PrefixImportParams>(params)?;
            request.validate()?;
            Ok(RpcCommand::StartS3PrefixImport {
                request: Box::new(request),
            })
        }
        "start_s3_prefix_discovery" => {
            let request = parse_params::<S3DiscoveryParams>(params)?;
            request.validate()?;
            Ok(RpcCommand::StartS3PrefixDiscovery { request })
        }
        "start_authenticated_s3_prefix_discovery" => {
            let request = parse_params::<S3AuthenticatedDiscoveryParams>(params)?;
            request.validate()?;
            Ok(RpcCommand::StartAuthenticatedS3PrefixDiscovery { request })
        }
        "get_s3_prefix_discovery" => {
            let request = parse_params::<S3ImportStatusParams>(params)?;
            if let Some(id) = &request.operation_id {
                validate_s3_id(id)?;
            }
            Ok(RpcCommand::GetS3PrefixDiscovery {
                operation_id: request.operation_id,
            })
        }
        "cancel_s3_prefix_discovery" => {
            let request = parse_params::<S3ImportCancelParams>(params)?;
            validate_s3_id(&request.operation_id)?;
            Ok(RpcCommand::CancelS3PrefixDiscovery {
                operation_id: request.operation_id,
            })
        }
        "start_s3_model_bundle_import" => {
            let request = parse_params::<S3BundleImportParams>(params)?;
            request.validate()?;
            Ok(RpcCommand::StartS3ModelBundleImport { request })
        }
        "start_authenticated_s3_model_bundle_import" => {
            let request = parse_params::<S3AuthenticatedBundleImportParams>(params)?;
            request.validate()?;
            Ok(RpcCommand::StartAuthenticatedS3ModelBundleImport { request })
        }
        "get_s3_model_bundle_import" => {
            let request = parse_params::<S3ImportStatusParams>(params)?;
            if let Some(id) = &request.operation_id {
                validate_s3_id(id)?;
            }
            Ok(RpcCommand::GetS3ModelBundleImport {
                operation_id: request.operation_id,
            })
        }
        "start_authenticated_s3_model_import" => {
            let request = parse_params::<S3AuthenticatedImportParams>(params)?;
            request.validate()?;
            Ok(RpcCommand::StartAuthenticatedS3ModelImport { request })
        }
        "start_s3_model_import" => {
            let request = parse_params::<S3ImportParams>(params)?;
            request.validate()?;
            Ok(RpcCommand::StartS3ModelImport { request })
        }
        "get_s3_model_import" => {
            let request = parse_params::<S3ImportStatusParams>(params)?;
            if let Some(id) = &request.operation_id {
                validate_s3_id(id)?;
            }
            Ok(RpcCommand::GetS3ModelImport {
                operation_id: request.operation_id,
            })
        }
        "cancel_s3_model_import" => {
            let request = parse_params::<S3ImportCancelParams>(params)?;
            validate_s3_id(&request.operation_id)?;
            Ok(RpcCommand::CancelS3ModelImport {
                operation_id: request.operation_id,
            })
        }
        "health_check" => empty().map(|()| RpcCommand::HealthCheck),
        "shutdown" => empty().map(|()| RpcCommand::Shutdown),
        "get_status" => empty().map(|()| RpcCommand::GetStatus),
        "get_disk_space" => empty().map(|()| RpcCommand::GetDiskSpace),
        "get_system_resources" => empty().map(|()| RpcCommand::GetSystemResources),
        "get_status_telemetry_snapshot" => empty().map(|()| RpcCommand::GetStatusTelemetrySnapshot),
        "get_launcher_version" => empty().map(|()| RpcCommand::GetLauncherVersion),
        "check_launcher_updates" => {
            parse_params::<CheckLauncherUpdatesParams>(params).map(|params| {
                RpcCommand::CheckLauncherUpdates {
                    force_refresh: params.force_refresh,
                }
            })
        }
        "apply_launcher_update" => empty().map(|()| RpcCommand::ApplyLauncherUpdate),
        "restart_launcher" => empty().map(|()| RpcCommand::RestartLauncher),
        "get_sandbox_info" => empty().map(|()| RpcCommand::GetSandboxInfo),
        "check_git" => empty().map(|()| RpcCommand::CheckGit),
        "get_network_status" => empty().map(|()| RpcCommand::GetNetworkStatus),
        "get_library_status" => empty().map(|()| RpcCommand::GetLibraryStatus),
        #[cfg(feature = "inference-plugins")]
        "get_app_status" => parse_params::<GetAppStatusParams>(params).and_then(|params| {
            validate_bounded_non_empty("app_id", params.app_id, MAX_IDENTIFIER_BYTES)
                .map(|app_id| RpcCommand::GetAppStatus { app_id })
        }),
        "set_hf_token" => parse_params::<SetHfTokenParams>(params).and_then(|params| {
            validate_bounded_non_empty("token", params.token, MAX_CREDENTIAL_BYTES)
                .map(SecretToken)
                .map(|token| RpcCommand::SetHfToken { token })
        }),
        "clear_hf_token" => empty().map(|()| RpcCommand::ClearHfToken),
        "get_hf_auth_status" => empty().map(|()| RpcCommand::GetHfAuthStatus),
        "set_github_token" => parse_params::<SetGitHubTokenParams>(params).and_then(|params| {
            validate_bounded_non_empty("token", params.token, MAX_CREDENTIAL_BYTES)
                .map(SecretToken)
                .map(|token| RpcCommand::SetGitHubToken { token })
        }),
        "clear_github_token" => empty().map(|()| RpcCommand::ClearGitHubToken),
        "get_github_token_status" => empty().map(|()| RpcCommand::GetGitHubTokenStatus),
        "get_link_health" => parse_params::<GetLinkHealthParams>(params).and_then(|params| {
            params
                .version_tag
                .map(|value| validate_bounded_non_empty("version_tag", value, MAX_IDENTIFIER_BYTES))
                .transpose()
                .map(|version_tag| RpcCommand::GetLinkHealth { version_tag })
        }),
        "clean_broken_links" => empty().map(|()| RpcCommand::CleanBrokenLinks),
        "remove_orphaned_links" => parse_params::<VersionTagParams>(params).and_then(|params| {
            validate_bounded_non_empty("version_tag", params.version_tag, MAX_IDENTIFIER_BYTES)
                .map(|version_tag| RpcCommand::RemoveOrphanedLinks { version_tag })
        }),
        "get_links_for_model" => parse_params::<ModelIdParams>(params).and_then(|params| {
            validate_bounded_non_empty("model_id", params.model_id, MAX_IDENTIFIER_BYTES)
                .map(|model_id| RpcCommand::GetLinksForModel { model_id })
        }),
        "set_model_components" => {
            parse_params::<SetModelComponentsParams>(params).and_then(|params| {
                let model_id =
                    validate_bounded_non_empty("model_id", params.model_id, MAX_IDENTIFIER_BYTES)?;
                let components =
                    pumas_library::model_library::components::ModelComponents::from_request(
                        params.components,
                    )
                    .map_err(PublicError::invalid_params_because)?;
                components
                    .validate()
                    .map_err(PublicError::invalid_params_because)?;
                Ok(RpcCommand::SetModelComponents {
                    model_id,
                    components: Box::new(components),
                })
            })
        }
        "clear_model_components" => parse_params::<ModelIdParams>(params).and_then(|params| {
            validate_bounded_non_empty("model_id", params.model_id, MAX_IDENTIFIER_BYTES)
                .map(|model_id| RpcCommand::ClearModelComponents { model_id })
        }),
        "get_model_components" => parse_params::<ModelIdParams>(params).and_then(|params| {
            validate_bounded_non_empty("model_id", params.model_id, MAX_IDENTIFIER_BYTES)
                .map(|model_id| RpcCommand::GetModelComponents { model_id })
        }),
        "get_model_parts" => parse_params::<ModelPartsParams>(params).and_then(|params| {
            let optional = |field, value: Option<String>| {
                value
                    .map(|value| validate_bounded_non_empty(field, value, MAX_IDENTIFIER_BYTES))
                    .transpose()
            };
            Ok(RpcCommand::GetModelParts {
                model_id: validate_bounded_non_empty(
                    "model_id",
                    params.model_id,
                    MAX_IDENTIFIER_BYTES,
                )?,
                runtime: optional("runtime", params.runtime)?,
                recipe: optional("recipe", params.recipe)?,
                profile_id: optional("profile_id", params.profile_id)?,
                candidates: params.candidates.unwrap_or(true),
            })
        }),
        "resolve_model_declarations" => parse_params::<ResolveModelDeclarationsParams>(params)
            .and_then(|params| {
                let model_id =
                    validate_bounded_non_empty("model_id", params.model_id, MAX_IDENTIFIER_BYTES)?;
                let repo_id = params
                    .repo_id
                    .map(|repo| validate_bounded_non_empty("repo_id", repo, MAX_IDENTIFIER_BYTES))
                    .transpose()?;
                Ok(RpcCommand::ResolveModelDeclarations { model_id, repo_id })
            }),
        "finish_retained_import" => parse_params::<ModelIdParams>(params).and_then(|params| {
            validate_bounded_non_empty("model_id", params.model_id, MAX_IDENTIFIER_BYTES)
                .map(|model_id| RpcCommand::FinishRetainedImport { model_id })
        }),
        "delete_model_with_cascade" => parse_params::<ModelIdParams>(params).and_then(|params| {
            validate_bounded_non_empty("model_id", params.model_id, MAX_IDENTIFIER_BYTES)
                .map(|model_id| RpcCommand::DeleteModelWithCascade { model_id })
        }),
        "get_file_link_count" => parse_params::<FilePathParams>(params).and_then(|params| {
            validate_bounded_non_empty("file_path", params.file_path, MAX_IDENTIFIER_BYTES)
                .map(|file_path| RpcCommand::GetFileLinkCount { file_path })
        }),
        "check_files_writable" => parse_params::<FilePathsParams>(params).and_then(|params| {
            validate_bounded_collection("file_paths", params.file_paths)
                .map(|file_paths| RpcCommand::CheckFilesWritable { file_paths })
        }),
        "set_model_link_exclusion" => {
            parse_params::<SetModelLinkExclusionParams>(params).and_then(|params| {
                let model_id =
                    validate_bounded_non_empty("model_id", params.model_id, MAX_IDENTIFIER_BYTES)?;
                let app_id =
                    validate_bounded_non_empty("app_id", params.app_id, MAX_IDENTIFIER_BYTES)?;
                Ok(RpcCommand::SetModelLinkExclusion {
                    model_id,
                    app_id,
                    excluded: params.excluded,
                })
            })
        }
        "get_link_exclusions" => parse_params::<AppIdParams>(params).and_then(|params| {
            validate_bounded_non_empty("app_id", params.app_id, MAX_IDENTIFIER_BYTES)
                .map(|app_id| RpcCommand::GetLinkExclusions { app_id })
        }),
        "start_model_conversion" => {
            parse_params::<StartModelConversionParams>(params).and_then(|params| {
                let model_id =
                    validate_bounded_non_empty("model_id", params.model_id, MAX_IDENTIFIER_BYTES)?;
                let direction = parse_conversion_direction(&params.direction)?;
                let target_quant = validate_optional_bounded("target_quant", params.target_quant)?;
                let output_name = validate_optional_bounded("output_name", params.output_name)?;
                let imatrix_calibration_file = validate_optional_bounded(
                    "imatrix_calibration_file",
                    params.imatrix_calibration_file,
                )?;
                Ok(RpcCommand::StartModelConversion {
                    request: ConversionRequest {
                        model_id,
                        direction,
                        target_quant,
                        output_name,
                        imatrix_calibration_file,
                        force_imatrix: params.force_imatrix,
                    },
                })
            })
        }
        "get_conversion_progress" => {
            parse_params::<ConversionIdParams>(params).and_then(|params| {
                validate_bounded_non_empty(
                    "conversion_id",
                    params.conversion_id,
                    MAX_IDENTIFIER_BYTES,
                )
                .map(|conversion_id| RpcCommand::GetConversionProgress { conversion_id })
            })
        }
        "cancel_model_conversion" => {
            parse_params::<ConversionIdParams>(params).and_then(|params| {
                validate_bounded_non_empty(
                    "conversion_id",
                    params.conversion_id,
                    MAX_IDENTIFIER_BYTES,
                )
                .map(|conversion_id| RpcCommand::CancelModelConversion { conversion_id })
            })
        }
        "list_model_conversions" => empty().map(|()| RpcCommand::ListModelConversions),
        "check_conversion_environment" => empty().map(|()| RpcCommand::CheckConversionEnvironment),
        "setup_conversion_environment" => empty().map(|()| RpcCommand::SetupConversionEnvironment),
        "get_conversion_setup" => empty().map(|()| RpcCommand::GetConversionSetup),
        "get_backend_setup" => parse_params::<GetBackendSetupParams>(params).map(|params| {
            RpcCommand::GetBackendSetup {
                backend: params.backend,
            }
        }),
        "start_backend_setup" => {
            parse_params::<StartBackendSetupParams>(params).and_then(|params| {
                if params
                    .expected_previous_operation_id
                    .as_deref()
                    .is_some_and(|id| !canonical_setup_id(id))
                {
                    return Err(PublicError::invalid_params_because(
                        "`expected_previous_operation_id` is not a setup operation id",
                    ));
                }
                Ok(RpcCommand::StartBackendSetup {
                    backend: params.backend,
                    expected_previous_operation_id: params.expected_previous_operation_id,
                })
            })
        }
        "start_conversion_setup" => {
            parse_params::<StartConversionSetupParams>(params).and_then(|params| {
                if params
                    .expected_previous_operation_id
                    .as_deref()
                    .is_some_and(|id| !canonical_setup_id(id))
                {
                    return Err(PublicError::invalid_params_because(
                        "`expected_previous_operation_id` is not a setup operation id",
                    ));
                }
                Ok(RpcCommand::StartConversionSetup {
                    expected_previous_operation_id: params.expected_previous_operation_id,
                })
            })
        }
        "get_supported_quant_types" => empty().map(|()| RpcCommand::GetSupportedQuantTypes),
        "get_backend_status" => empty().map(|()| RpcCommand::GetBackendStatus),
        "setup_quantization_backend" => parse_params::<SetupQuantizationBackendParams>(params)
            .and_then(|params| {
                parse_quant_backend(&params.backend)
                    .map(|backend| RpcCommand::SetupQuantizationBackend { backend })
            }),
        "open_path" => parse_params::<OpenPathParams>(params).and_then(|params| {
            validate_bounded_non_empty("path", params.path, MAX_IDENTIFIER_BYTES)
                .map(|path| RpcCommand::OpenPath { path })
        }),
        "open_url" => parse_params::<OpenUrlParams>(params).and_then(|params| {
            validate_bounded_non_empty("url", params.url, MAX_IDENTIFIER_BYTES)
                .map(|url| RpcCommand::OpenUrl { url })
        }),
        "download_model_from_hf" => download_request()
            .map(|(request, volume_id)| RpcCommand::DownloadModelFromHf { request, volume_id }),
        "start_model_download_from_hf" => {
            download_request().map(
                |(request, volume_id)| RpcCommand::StartModelDownloadFromHf { request, volume_id },
            )
        }
        "get_model_download_status" => {
            parse_params::<DownloadIdParams>(params).and_then(|params| {
                validate_bounded_non_empty("download_id", params.download_id, MAX_IDENTIFIER_BYTES)
                    .map(|download_id| RpcCommand::GetModelDownloadStatus { download_id })
            })
        }
        "cancel_model_download" => parse_params::<DownloadIdParams>(params).and_then(|params| {
            validate_bounded_non_empty("download_id", params.download_id, MAX_IDENTIFIER_BYTES)
                .map(|download_id| RpcCommand::CancelModelDownload { download_id })
        }),
        "pause_model_download" => parse_params::<DownloadIdParams>(params).and_then(|params| {
            validate_bounded_non_empty("download_id", params.download_id, MAX_IDENTIFIER_BYTES)
                .map(|download_id| RpcCommand::PauseModelDownload { download_id })
        }),
        "resume_model_download" => parse_params::<DownloadIdParams>(params).and_then(|params| {
            validate_bounded_non_empty("download_id", params.download_id, MAX_IDENTIFIER_BYTES)
                .map(|download_id| RpcCommand::ResumeModelDownload { download_id })
        }),
        "inspect_retained_download" => {
            parse_params::<DownloadIdParams>(params).and_then(|params| {
                validate_bounded_non_empty("download_id", params.download_id, MAX_IDENTIFIER_BYTES)
                    .map(|download_id| RpcCommand::InspectRetainedDownload { download_id })
            })
        }
        "resolve_retained_download" => {
            parse_params::<DownloadResolutionRequest>(params).and_then(|request| {
                request
                    .validate()
                    .map_err(|error| PublicError::invalid_params_because(error.to_string()))?;
                Ok(RpcCommand::ResolveRetainedDownload { request })
            })
        }
        "list_model_downloads" => empty().map(|()| RpcCommand::ListModelDownloads),
        "list_interrupted_downloads" | "recover_download" => Err(PublicError::method_not_found()),
        "resume_partial_download" => {
            parse_params::<RecoverDownloadParams>(params).and_then(|params| {
                let model_id =
                    DownloadRecoveryModelId::parse(&params.model_id).ok_or_else(|| {
                        PublicError::invalid_params_because(
                            "`model_id` is not a recoverable download model id",
                        )
                    })?;
                let recovery_token = DownloadRecoveryToken::parse(&params.recovery_token)
                    .ok_or_else(|| {
                        PublicError::invalid_params_because(
                            "`recovery_token` is not a valid download recovery token",
                        )
                    })?;
                Ok(RpcCommand::ResumePartialDownload {
                    model_id,
                    recovery_token,
                })
            })
        }
        #[cfg(feature = "inference-plugins")]
        "is_torch_running" => empty().map(|()| RpcCommand::IsTorchRunning),
        #[cfg(not(feature = "inference-plugins"))]
        "is_torch_running" => Err(PublicError::method_not_found()),
        #[cfg(feature = "inference-plugins")]
        "stop_torch" => empty().map(|()| RpcCommand::StopTorch),
        #[cfg(not(feature = "inference-plugins"))]
        "stop_torch" => Err(PublicError::method_not_found()),
        #[cfg(feature = "inference-plugins")]
        "launch_torch" => empty().map(|()| RpcCommand::LaunchTorch),
        #[cfg(feature = "inference-plugins")]
        "switch_version" => {
            parse_params::<SwitchVersionParams>(params).map(|params| RpcCommand::SwitchVersion {
                app_id: params.app_id,
                tag: params.tag,
            })
        }
        #[cfg(not(feature = "inference-plugins"))]
        "launch_torch" | "switch_version" => Err(PublicError::method_not_found()),
        "lookup_model" => parse_params::<ModelLookupParams>(params).and_then(|params| {
            validate_lookup_model_id(params.model_id)
                .map(|model_id| RpcCommand::LookupModel { model_id })
        }),
        "get_models" => empty().map(|()| RpcCommand::GetModels),
        #[cfg(feature = "inference-plugins")]
        "check_version_dependencies" => {
            parse_params::<CheckVersionDependenciesParams>(params).map(|params| {
                RpcCommand::CheckVersionDependencies {
                    app_id: params.app_id,
                    tag: params.tag,
                }
            })
        }
        #[cfg(not(feature = "inference-plugins"))]
        "check_version_dependencies" => Err(PublicError::method_not_found()),
        #[cfg(feature = "inference-plugins")]
        "get_release_dependencies" => {
            parse_params::<GetReleaseDependenciesParams>(params).map(|params| {
                RpcCommand::GetReleaseDependencies {
                    app_id: params.app_id,
                    tag: params.tag,
                }
            })
        }
        #[cfg(not(feature = "inference-plugins"))]
        "get_release_dependencies" => Err(PublicError::method_not_found()),
        #[cfg(feature = "inference-plugins")]
        "install_version_dependencies" => parse_params::<InstallVersionDependenciesParams>(params)
            .map(|params| RpcCommand::InstallVersionDependencies {
                app_id: params.app_id,
                tag: params.tag,
            }),
        #[cfg(not(feature = "inference-plugins"))]
        "install_version_dependencies" => Err(PublicError::method_not_found()),
        #[cfg(feature = "inference-plugins")]
        "install_version" => {
            parse_params::<InstallVersionParams>(params).map(|params| RpcCommand::InstallVersion {
                app_id: params.app_id,
                tag: params.tag,
                preview_id: params.preview_id,
            })
        }
        #[cfg(feature = "inference-plugins")]
        "get_runtime_providers" => empty().map(|()| RpcCommand::GetRuntimeProviders),
        #[cfg(feature = "inference-plugins")]
        "list_runtime_installs" => empty().map(|()| RpcCommand::ListRuntimeInstalls),
        #[cfg(feature = "inference-plugins")]
        "dismiss_runtime_install_failure" => {
            parse_params::<DismissRuntimeInstallFailureParams>(params).and_then(|params| {
                let app_id =
                    validate_bounded_non_empty("app_id", params.app_id, MAX_IDENTIFIER_BYTES)?;
                validate_bounded_non_empty("started_at", params.started_at, MAX_IDENTIFIER_BYTES)
                    .map(|started_at| RpcCommand::DismissRuntimeInstallFailure {
                        app_id,
                        started_at,
                    })
            })
        }
        #[cfg(feature = "inference-plugins")]
        "get_model_run_options" => {
            parse_params::<ModelRunOptionsParams>(params).and_then(|params| {
                let draft = pumas_library::serving::RunOptionsDraft {
                    profile_id: params.profile_id,
                    device_mode: params.device_mode,
                    context_size: params.context_size,
                    parallel_requests: params.parallel_requests,
                };
                validate_bounded_non_empty("model_id", params.model_id, MAX_IDENTIFIER_BYTES)
                    .map(|model_id| RpcCommand::GetModelRunOptions { model_id, draft })
            })
        }
        #[cfg(feature = "inference-plugins")]
        "get_torch_runtime_options" => empty().map(|()| RpcCommand::GetTorchRuntimeOptions),
        #[cfg(feature = "inference-plugins")]
        "get_torch_release_options" => parse_params::<GetTorchReleaseOptionsParams>(params)
            .map(|params| RpcCommand::GetTorchReleaseOptions { tag: params.tag }),
        #[cfg(feature = "inference-plugins")]
        "preview_torch_runtime" => {
            parse_params::<PreviewTorchRuntimeParams>(params).and_then(|params| {
                Ok(RpcCommand::PreviewTorchRuntime {
                    adapter: params.selection_adapter()?,
                    tag: params.tag,
                    build: params.build,
                    python: params.python,
                    verified_versions: params.verified_versions,
                })
            })
        }
        #[cfg(feature = "inference-plugins")]
        "get_torch_runtime_probe" => parse_params::<GetTorchRuntimeProbeParams>(params)
            .map(|params| RpcCommand::GetTorchRuntimeProbe { tag: params.tag }),
        #[cfg(feature = "inference-plugins")]
        "trial_torch_runtime" => {
            parse_params::<TrialTorchRuntimeParams>(params).and_then(|params| {
                Ok(RpcCommand::TrialTorchRuntime {
                    tag: params.tag,
                    profile_id: pumas_library::models::RuntimeProfileId::parse(&params.profile_id)
                        .map_err(|error| {
                            PublicError::invalid_params_because(format!("`profile_id`: {error}"))
                        })?,
                })
            })
        }
        #[cfg(feature = "inference-plugins")]
        "find_torch_alternatives" => {
            parse_params::<FindTorchAlternativesParams>(params).map(|params| {
                RpcCommand::FindTorchAlternatives {
                    tag: params.tag,
                    build: params.build,
                    python: params.python,
                }
            })
        }
        #[cfg(feature = "inference-plugins")]
        "stop_runtime_profile_if_generation" => {
            parse_params::<StopRuntimeProfileGenerationParams>(params).and_then(|params| {
                Ok(RpcCommand::StopRuntimeProfileIfGeneration {
                    profile_id: pumas_library::models::RuntimeProfileId::parse(&params.profile_id)
                        .map_err(|error| {
                            PublicError::invalid_params_because(format!("`profile_id`: {error}"))
                        })?,
                    generation: params
                        .generation
                        .parse::<u64>()
                        .ok()
                        .filter(|generation| *generation > 0)
                        .ok_or_else(|| {
                            PublicError::invalid_params_because(
                                "`generation` must be a positive integer in a string",
                            )
                        })?,
                })
            })
        }
        #[cfg(not(feature = "inference-plugins"))]
        "install_version" => Err(PublicError::method_not_found()),
        #[cfg(feature = "inference-plugins")]
        "set_default_version" => parse_params::<SetDefaultVersionParams>(params).map(|params| {
            RpcCommand::SetDefaultVersion {
                app_id: params.app_id,
                tag: params.tag,
            }
        }),
        #[cfg(not(feature = "inference-plugins"))]
        "set_default_version" => Err(PublicError::method_not_found()),
        "set_model_category" => parse_params::<SetModelCategoryParams>(params).and_then(|params| {
            let model_id = validate_lookup_model_id(params.model_id)?;
            let Some(category) = params.category else {
                return Err(PublicError::from(&PumasError::InvalidParams {
                    message: "category is required: a category name, or null to re-detect it"
                        .into(),
                }));
            };
            let category = category.as_deref().map(parse_model_category).transpose()?;
            Ok(RpcCommand::SetModelCategory { model_id, category })
        }),
        "update_model_notes" => parse_params::<UpdateModelNotesParams>(params).map(|params| {
            RpcCommand::UpdateModelNotes {
                model_id: params.model_id,
                notes: params.notes,
            }
        }),
        "update_inference_settings" => parse_params::<UpdateInferenceSettingsParams>(params)
            .and_then(|params| {
                Ok(RpcCommand::UpdateInferenceSettings {
                    model_id: params.model_id,
                    settings: params
                        .settings
                        .into_iter()
                        .map(InferenceSettingInput::into_core)
                        .collect::<Result<_, _>>()?,
                })
            }),
        "get_hf_download_details" => {
            parse_params::<GetHfDownloadDetailsParams>(params).map(|params| {
                RpcCommand::GetHfDownloadDetails {
                    repo_id: params.repo_id,
                    quants: params.quants.unwrap_or_default(),
                }
            })
        }
        "search_models_fts" => parse_params::<SearchCatalogParams>(params).and_then(|params| {
            // An empty query is the core's supported paginated catalog listing.
            if params.query.len() > MAX_IDENTIFIER_BYTES {
                return Err(PublicError::invalid_params_because(format!(
                    "`query` is {} bytes; the limit is {MAX_IDENTIFIER_BYTES} bytes",
                    params.query.len()
                )));
            }
            let query = params.query;
            let limit = usize::try_from(params.limit.unwrap_or(100))
                .map_err(|_| PublicError::invalid_params_because("`limit` is out of range"))?;
            let offset = usize::try_from(params.offset.unwrap_or(0))
                .map_err(|_| PublicError::invalid_params_because("`offset` is out of range"))?;
            if limit == 0 || limit > MAX_COLLECTION_ITEMS {
                return Err(PublicError::invalid_params_because(format!(
                    "`limit` is {limit}; it must be 1 to {MAX_COLLECTION_ITEMS}"
                )));
            }
            Ok(RpcCommand::SearchCatalog {
                query,
                limit,
                offset,
            })
        }),
        "refresh_model_index" => empty().map(|()| RpcCommand::RefreshModelIndex),
        "check_library_consistency" => empty().map(|()| RpcCommand::CheckLibraryConsistency),
        "list_library_volumes" => empty().map(|()| RpcCommand::ListLibraryVolumes),
        "register_library_volume" => {
            parse_params::<RegisterLibraryVolumeParams>(params).and_then(|params| {
                let path = validate_bounded_non_empty("path", params.path, MAX_IDENTIFIER_BYTES)?;
                let label = params
                    .label
                    .filter(|label| !label.trim().is_empty())
                    .map(|label| validate_bounded_non_empty("label", label, MAX_IDENTIFIER_BYTES))
                    .transpose()?;
                Ok(RpcCommand::RegisterLibraryVolume {
                    path,
                    label,
                    take_over: params.take_over,
                })
            })
        }
        "check_library_volume" => {
            parse_params::<CheckLibraryVolumeParams>(params).and_then(|params| {
                validate_bounded_non_empty("path", params.path, MAX_IDENTIFIER_BYTES)
                    .map(|path| RpcCommand::CheckLibraryVolume { path })
            })
        }
        "unregister_library_volume" => {
            parse_params::<LibraryVolumeIdParams>(params).and_then(|params| {
                validate_bounded_non_empty("volume_id", params.volume_id, MAX_IDENTIFIER_BYTES)
                    .map(|volume_id| RpcCommand::UnregisterLibraryVolume { volume_id })
            })
        }
        "move_model_to_volume" => {
            parse_params::<MoveModelToVolumeParams>(params).and_then(|params| {
                let model_id =
                    validate_bounded_non_empty("model_id", params.model_id, MAX_IDENTIFIER_BYTES)?;
                let volume_id = validate_bounded_non_empty(
                    "volume_id",
                    params.volume_id,
                    MAX_IDENTIFIER_BYTES,
                )?;
                Ok(RpcCommand::MoveModelToVolume {
                    model_id,
                    volume_id,
                })
            })
        }
        "cancel_model_move" => parse_params::<CancelModelMoveParams>(params).and_then(|params| {
            validate_bounded_non_empty("model_id", params.model_id, MAX_IDENTIFIER_BYTES)
                .map(|model_id| RpcCommand::CancelModelMove { model_id })
        }),
        "check_unfinished_change" => {
            parse_params::<CheckUnfinishedChangeParams>(params).and_then(|params| {
                validate_bounded_non_empty("model_id", params.model_id, MAX_IDENTIFIER_BYTES)
                    .map(|model_id| RpcCommand::CheckUnfinishedChange { model_id })
            })
        }
        "forget_library_volume" => {
            parse_params::<ForgetLibraryVolumeParams>(params).and_then(|params| {
                let volume_id = validate_bounded_non_empty(
                    "volume_id",
                    params.volume_id,
                    MAX_IDENTIFIER_BYTES,
                )?;
                let confirmation = params
                    .confirmation
                    .map(|given| {
                        validate_bounded_non_empty("confirmation", given, MAX_IDENTIFIER_BYTES)
                    })
                    .transpose()?;
                Ok(RpcCommand::ForgetLibraryVolume {
                    volume_id,
                    confirmation,
                })
            })
        }
        "choose_library_volume_records" => parse_params::<ChooseLibraryVolumeRecordsParams>(params)
            .and_then(|params| {
                validate_bounded_non_empty("volume_id", params.volume_id, MAX_IDENTIFIER_BYTES).map(
                    |volume_id| RpcCommand::ChooseLibraryVolumeRecords {
                        volume_id,
                        keep: params.keep,
                    },
                )
            }),
        "find_library_volumes" => empty().map(|()| RpcCommand::FindLibraryVolumes),
        "open_found_library_volume" => parse_params::<OpenFoundLibraryVolumeParams>(params)
            .and_then(|params| {
                validate_bounded_non_empty("found_id", params.found_id, MAX_IDENTIFIER_BYTES)
                    .map(|found_id| RpcCommand::OpenFoundLibraryVolume { found_id })
            }),
        "dismiss_found_library_volume" => parse_params::<DismissFoundLibraryVolumeParams>(params)
            .and_then(|params| {
                validate_bounded_non_empty("found_id", params.found_id, MAX_IDENTIFIER_BYTES).map(
                    |found_id| RpcCommand::DismissFoundLibraryVolume {
                        found_id,
                        dismissed: params.dismissed,
                    },
                )
            }),
        "repair_library_consistency" => parse_params::<RepairLibraryConsistencyParams>(params)
            .and_then(|params| {
                // A repair moves models and changes their IDs: it is never
                // inferred from a missing field.
                let dry_run = params.dry_run.ok_or_else(|| {
                    PublicError::invalid_params_because(
                        "dry_run is required: true reports the repair plan and changes \
                         nothing, false applies it",
                    )
                })?;
                Ok(RpcCommand::RepairLibraryConsistency { dry_run })
            }),
        "intent_query_models" => {
            parse_intent_requirement_params(params).map(|params| RpcCommand::IntentQueryModels {
                requirement: params.requirement,
            })
        }
        "intent_get_model" => {
            parse_intent_requirement_params(params).map(|params| RpcCommand::IntentGetModel {
                requirement: params.requirement,
            })
        }
        "intent_get_model_status" => {
            parse_intent_requirement_params(params).map(|params| RpcCommand::IntentGetModelStatus {
                requirement: params.requirement,
            })
        }
        "intent_ensure_model" => {
            parse_intent_ensure_params(params).map(|params| RpcCommand::IntentEnsureModel {
                request: params.request,
            })
        }
        "intent_release_model" => {
            parse_intent_reference_params(params).map(|params| RpcCommand::IntentReleaseModel {
                reference: params.reference,
            })
        }
        "intent_get_ensure_status" => {
            parse_intent_reference_params(params).map(|params| RpcCommand::IntentGetEnsureStatus {
                reference: params.reference,
            })
        }
        "intent_list_declarations" => empty().map(|()| RpcCommand::IntentListDeclarations),
        _ => Ok(RpcCommand::Legacy {
            method: method.to_string(),
            params: params.cloned().unwrap_or_else(|| Value::Object(Map::new())),
        }),
    }
}

fn parse_intent_requirement_params(
    params: Option<&Value>,
) -> Result<IntentRequirementParams, PublicError> {
    let value = params.cloned().unwrap_or_else(|| Value::Object(Map::new()));
    validate_object_fields(&value, &["requirement"])?;
    let requirement = value
        .get("requirement")
        .ok_or_else(|| PublicError::invalid_params_because("`requirement` is required"))?;
    validate_intent_requirement_shape(requirement)?;
    serde_json::from_value(value).map_err(|error| PublicError::invalid_params_from_serde(&error))
}

fn parse_intent_ensure_params(params: Option<&Value>) -> Result<IntentEnsureParams, PublicError> {
    let value = params.cloned().unwrap_or_else(|| Value::Object(Map::new()));
    validate_object_fields(&value, &["request"])?;
    let request = value
        .get("request")
        .ok_or_else(|| PublicError::invalid_params_because("`request` is required"))?;
    validate_object_fields(request, &["consumer_key", "requirement"])?;
    let requirement = request
        .get("requirement")
        .ok_or_else(|| PublicError::invalid_params_because("`request.requirement` is required"))?;
    validate_intent_requirement_shape(requirement)?;
    serde_json::from_value(value).map_err(|error| PublicError::invalid_params_from_serde(&error))
}

fn parse_intent_reference_params(
    params: Option<&Value>,
) -> Result<IntentReferenceParams, PublicError> {
    let value = params.cloned().unwrap_or_else(|| Value::Object(Map::new()));
    validate_object_fields(&value, &["reference"])?;
    let reference = value
        .get("reference")
        .ok_or_else(|| PublicError::invalid_params_because("`reference` is required"))?;
    validate_object_fields(reference, &["consumer_key", "declaration_id", "generation"])?;
    serde_json::from_value(value).map_err(|error| PublicError::invalid_params_from_serde(&error))
}

fn validate_intent_requirement_shape(value: &Value) -> Result<(), PublicError> {
    validate_object_fields(value, &["selector", "artifact", "acquisition_policy"])?;
    let selector = value
        .get("selector")
        .ok_or_else(|| PublicError::invalid_params_because("`requirement.selector` is required"))?;
    let selector_object = validate_object_fields(
        selector,
        &["kind", "model_ref", "repository_id", "revision"],
    )?;
    match selector_object.get("kind").and_then(Value::as_str) {
        Some("local_model") => {
            if selector_object
                .keys()
                .any(|key| !matches!(key.as_str(), "kind" | "model_ref"))
            {
                return Err(PublicError::invalid_params_because(
                    "a `local_model` selector accepts only `kind` and `model_ref`",
                ));
            }
            let model_ref = selector_object.get("model_ref").ok_or_else(|| {
                PublicError::invalid_params_because(
                    "`selector.model_ref` is required for a `local_model` selector",
                )
            })?;
            let model_ref_object = validate_object_fields(
                model_ref,
                &[
                    "model_ref_contract_version",
                    "model_id",
                    "revision",
                    "selected_artifact_id",
                    "selected_artifact_path",
                    "migration_diagnostics",
                ],
            )?;
            if let Some(diagnostics) = model_ref_object.get("migration_diagnostics") {
                let diagnostics = diagnostics.as_array().ok_or_else(|| {
                    PublicError::invalid_params_because(
                        "`model_ref.migration_diagnostics` must be an array",
                    )
                })?;
                for diagnostic in diagnostics {
                    validate_object_fields(diagnostic, &["code", "message", "input"])?;
                }
            }
        }
        Some("upstream_repository")
            if selector_object
                .keys()
                .any(|key| !matches!(key.as_str(), "kind" | "repository_id" | "revision")) =>
        {
            return Err(PublicError::invalid_params_because("an `upstream_repository` selector accepts only `kind`, `repository_id` and `revision`"));
        }
        _ => {}
    }
    if let Some(artifact) = value.get("artifact") {
        validate_object_fields(
            artifact,
            &["format", "quantization", "selected_artifact_id"],
        )?;
    }
    Ok(())
}

fn validate_object_fields<'a>(
    value: &'a Value,
    allowed: &[&str],
) -> Result<&'a Map<String, Value>, PublicError> {
    let object = value
        .as_object()
        .ok_or_else(|| PublicError::invalid_params_because("expected a JSON object"))?;
    if let Some(unknown) = object
        .keys()
        .find(|key| !allowed.iter().any(|allowed| key == allowed))
    {
        return Err(PublicError::invalid_params_because(format!(
            "unknown field `{unknown}`, expected one of {}",
            allowed
                .iter()
                .map(|field| format!("`{field}`"))
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    Ok(object)
}

fn parse_params<T>(params: Option<&Value>) -> Result<T, PublicError>
where
    T: for<'de> Deserialize<'de>,
{
    let value = params.cloned().unwrap_or_else(|| Value::Object(Map::new()));
    if !value.is_object() {
        return Err(PublicError::invalid_params_because(
            "params must be a JSON object",
        ));
    }
    serde_json::from_value(value).map_err(|error| PublicError::invalid_params_from_serde(&error))
}

/// Replace serde's `string "value"` (a caller-supplied value, which may be a
/// credential) with `a string`, keeping field names and expected types.
fn without_string_values(message: &str) -> String {
    const MARKER: &str = "string \"";
    let mut output = String::with_capacity(message.len());
    let mut rest = message;
    while let Some(at) = rest.find(MARKER) {
        output.push_str(&rest[..at]);
        output.push_str("a string");
        let mut chars = rest[at + MARKER.len()..].char_indices();
        let mut end = None;
        while let Some((index, c)) = chars.next() {
            match c {
                '\\' => {
                    chars.next();
                }
                '"' => {
                    end = Some(at + MARKER.len() + index + 1);
                    break;
                }
                _ => {}
            }
        }
        match end {
            Some(end) => rest = &rest[end..],
            None => {
                rest = "";
            }
        }
    }
    output.push_str(rest);
    output
}

fn validate_lookup_model_id(value: String) -> Result<String, PublicError> {
    let bytes = value.as_bytes();
    if value.len() > MAX_IDENTIFIER_BYTES
        || value.contains('\\')
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
        || value.split('/').any(|part| {
            part.is_empty()
                || part == "."
                || part == ".."
                || part.chars().any(|ch| ch.is_whitespace() || ch.is_control())
        })
    {
        return Err(PublicError::invalid_params_because("`model_id` must be a relative library path of at most 1024 bytes, without empty, `.` or `..` segments, backslashes, drive letters or whitespace"));
    }
    Ok(value)
}

fn validate_bounded_non_empty(
    field: &str,
    value: String,
    max_bytes: usize,
) -> Result<String, PublicError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(PublicError::invalid_params_because(format!(
            "`{field}` must not be empty"
        )));
    }
    if trimmed.len() > max_bytes {
        return Err(PublicError::invalid_params_because(format!(
            "`{field}` is {} bytes; the limit is {max_bytes} bytes",
            trimmed.len()
        )));
    }
    Ok(trimmed.to_string())
}

fn validate_bounded_collection(
    field: &str,
    values: Vec<String>,
) -> Result<Vec<String>, PublicError> {
    if values.is_empty() || values.len() > MAX_COLLECTION_ITEMS {
        return Err(PublicError::invalid_params_because(format!(
            "`{field}` has {} items; it must have 1 to {MAX_COLLECTION_ITEMS}",
            values.len()
        )));
    }
    values
        .into_iter()
        .map(|value| validate_bounded_non_empty(field, value, MAX_IDENTIFIER_BYTES))
        .collect()
}

fn validate_optional_bounded(
    field: &str,
    value: Option<String>,
) -> Result<Option<String>, PublicError> {
    validate_optional_bounded_with_limit(field, value, MAX_IDENTIFIER_BYTES)
}

fn validate_optional_bounded_with_limit(
    field: &str,
    value: Option<String>,
    max_bytes: usize,
) -> Result<Option<String>, PublicError> {
    value
        .map(|value| validate_bounded_non_empty(field, value, max_bytes))
        .transpose()
}

fn parse_conversion_direction(value: &str) -> Result<ConversionDirection, PublicError> {
    match value {
        "gguf_to_safetensors" | "GgufToSafetensors" => Ok(ConversionDirection::GgufToSafetensors),
        "safetensors_to_gguf" | "SafetensorsToGguf" => Ok(ConversionDirection::SafetensorsToGguf),
        "safetensors_to_quantized_gguf" | "SafetensorsToQuantizedGguf" => {
            Ok(ConversionDirection::SafetensorsToQuantizedGguf)
        }
        "gguf_to_quantized_gguf" | "GgufToQuantizedGguf" => {
            Ok(ConversionDirection::GgufToQuantizedGguf)
        }
        "safetensors_to_nvfp4" | "SafetensorsToNvfp4" => {
            Ok(ConversionDirection::SafetensorsToNvfp4)
        }
        "safetensors_to_fp8" | "SafetensorsToFp8" => Ok(ConversionDirection::SafetensorsToFp8),
        "safetensors_to_sherry_qat" | "SafetensorsToSherryQat" => {
            Ok(ConversionDirection::SafetensorsToSherryQat)
        }
        "gguf_to_ranking_gguf" | "GgufToRankingGguf" => Ok(ConversionDirection::GgufToRankingGguf),
        _ => Err(PublicError::invalid_params_because(
            "`direction` is not a supported conversion direction",
        )),
    }
}

fn parse_quant_backend(value: &str) -> Result<QuantBackend, PublicError> {
    match value {
        "llama_cpp" | "LlamaCpp" => Ok(QuantBackend::LlamaCpp),
        "nvfp4" | "Nvfp4" => Ok(QuantBackend::Nvfp4),
        "fp8" | "Fp8" => Ok(QuantBackend::Fp8),
        "sherry" | "Sherry" => Ok(QuantBackend::Sherry),
        "python_conversion" | "PythonConversion" => Ok(QuantBackend::PythonConversion),
        _ => Err(PublicError::invalid_params_because(
            "`backend` is not a supported quantization backend",
        )),
    }
}

impl From<&PumasError> for PublicError {
    fn from(error: &PumasError) -> Self {
        Self::from_pumas(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    const SECRET: &str = "hf_test_rpc_secret_do_not_disclose";

    /// A volume that cannot take a download says why, with its code. Other
    /// failures have no code.
    #[test]
    fn a_refused_volume_download_has_its_code_and_reason() {
        let refused = PumasError::VolumeRefused {
            code: VolumeRefusalCode::InsufficientSpace,
            reason: "Second drive has 1 GB free, and 2 GB are needed".into(),
        };
        let answer = serde_json::to_value(DownloadStartedOutcome::failed(&refused)).unwrap();
        assert_eq!(answer["success"], false);
        assert_eq!(answer["volume_refusal"], "insufficient_space");
        let error = answer["error"].as_str().unwrap();
        assert!(error.contains("2 GB are needed"), "{error}");

        let other = PumasError::Other("network".into());
        let answer = serde_json::to_value(DownloadStartedOutcome::failed(&other)).unwrap();
        assert!(answer.get("volume_refusal").is_none(), "{answer}");
    }

    /// Invalid parameters keep their stable code and class and explain why.
    fn assert_invalid_params(error: &PublicError) {
        assert_eq!(error.code, -32602, "{error:?}");
        assert_eq!(error.class, PublicErrorClass::InvalidRequest, "{error:?}");
        assert!(
            error
                .message
                .starts_with("Request parameters are invalid: "),
            "the rejection must carry a reason: {error:?}"
        );
    }

    #[test]
    fn invalid_params_name_the_field_without_echoing_string_values() {
        let unknown = admission_error(&request(
            "get_link_exclusions",
            Some(json!({"app_id": "comfyui", "newer_optional_field": true})),
        ));
        assert_invalid_params(&unknown.error);
        assert!(
            unknown.error.message.contains("`newer_optional_field`"),
            "{:?}",
            unknown.error
        );
        let mistyped = admission_error(&request(
            "set_model_link_exclusion",
            Some(json!({"model_id": "m", "app_id": "a", "excluded": SECRET})),
        ));
        assert_invalid_params(&mistyped.error);
        assert!(mistyped.error.message.contains("expected a boolean"));
        assert!(!mistyped.error.message.contains(SECRET));
        assert_eq!(
            without_string_values(r#"invalid type: string "a\"b", expected u64"#),
            "invalid type: a string, expected u64"
        );
        let empty = admission_error(&request(
            "get_link_exclusions",
            Some(json!({"app_id": "  "})),
        ));
        assert!(empty.error.message.contains("`app_id` must not be empty"));
    }
    const PRIVATE_PATH: &str = "/private/rpc-sentinel/model.gguf";
    const PRIVATE_URL: &str = "https://example.invalid/private/rpc-sentinel/model.gguf";

    fn assert_projection_is_bounded(error: PumasError, expected_code: i32) {
        let projected = PublicError::from(&error);
        let encoded = serde_json::to_string(&projected).expect("public error must serialize");

        assert_eq!(projected.code, expected_code);
        // The reason is carried; credentials and URL queries/user info are not.
        assert!(!encoded.contains(SECRET));
        assert!(!projected.message.is_empty());
        assert!(
            projected.message.chars().count() <= crate::public_text::MAX_PUBLIC_REASON_CHARS,
            "public error must remain bounded"
        );
    }

    #[test]
    fn public_error_projection_explains_failures_without_secrets() {
        assert_projection_is_bounded(
            PumasError::Config {
                message: format!("credential {SECRET} is invalid"),
            },
            -32000,
        );
        assert_projection_is_bounded(
            PumasError::Io {
                message: format!("cannot read {PRIVATE_PATH}"),
                path: Some(PathBuf::from(PRIVATE_PATH)),
                source: None,
            },
            -32603,
        );
        assert_projection_is_bounded(
            PumasError::DownloadFailed {
                url: PRIVATE_URL.to_string(),
                message: format!("authorization {SECRET} failed"),
            },
            -32003,
        );
    }

    #[test]
    fn lookup_model_contract_is_additive_strict_and_reports_exact_replacement() {
        let admitted = AdmittedRpcRequest::decode(&request(
            "lookup_model",
            Some(serde_json::json!({"model_id":"llm/fixture/lookup"})),
        ))
        .unwrap();
        assert!(matches!(admitted.command, RpcCommand::LookupModel { .. }));
        assert_eq!(admitted.command.method(), "lookup_model");
        for params in [
            serde_json::json!({}),
            serde_json::json!({"model_id":""}),
            serde_json::json!({"model_id":"x","unexpected":true}),
            serde_json::json!({"modelId":"x"}),
        ] {
            assert!(AdmittedRpcRequest::decode(&request("lookup_model", Some(params))).is_err());
        }
        for model_id in [
            " llm/x/y", "llm/x/y ", "llm/x y", "C:/x/y", "a/../b", "a/./b", "a//b", "a/b/", "a\\b",
            "a\nb",
        ] {
            assert!(AdmittedRpcRequest::decode(&request(
                "lookup_model",
                Some(json!({"model_id":model_id}))
            ))
            .is_err());
        }
        assert!(AdmittedRpcRequest::decode(&request(
            "lookup_model",
            Some(json!({"model_id":"x".repeat(MAX_IDENTIFIER_BYTES + 1)}))
        ))
        .is_err());
        for resolution in [
            pumas_library::models::ModelLookupResolution::Found,
            pumas_library::models::ModelLookupResolution::Missing,
            pumas_library::models::ModelLookupResolution::Reclassified {
                replacement_model_id: "unknown/fixture/lookup".into(),
            },
        ] {
            let report = pumas_library::models::ModelLookupReport {
                contract_version: 1,
                requested_model_id: "llm/fixture/lookup".into(),
                resolution,
            };
            let expected = serde_json::to_value(&report).unwrap();
            assert_eq!(
                RpcOutcome::ModelLookup(report.into()).into_value().unwrap(),
                expected
            );
        }
    }

    #[test]
    fn public_error_projection_preserves_stable_failure_codes_and_classes() {
        let closed = PublicError::from(&PumasError::DownloadLifecycleClosed);
        assert_eq!(closed.code, -32000);
        assert_eq!(closed.class, PublicErrorClass::Unavailable);
        let shutdown = PublicError::from(&PumasError::DownloadShutdownFailed { failures: 17 });
        assert_eq!(shutdown.code, -32603);
        assert_eq!(shutdown.class, PublicErrorClass::Internal);
        assert!(shutdown.message.contains("17 failure"));
        let unavailable = PublicError::from(&PumasError::Config {
            message: format!("disabled credential {SECRET}"),
        });
        assert_eq!(unavailable.code, -32000);
        assert_eq!(unavailable.class, PublicErrorClass::Unavailable);

        let invalid = PublicError::from(&PumasError::InvalidParams {
            message: format!("missing path {PRIVATE_PATH}"),
        });
        assert_eq!(invalid.code, -32602);
        assert_eq!(invalid.class, PublicErrorClass::InvalidRequest);

        let missing = PublicError::from(&PumasError::ModelNotFound {
            model_id: SECRET.to_string(),
        });
        assert_eq!(missing.code, -32002);
        assert_eq!(missing.class, PublicErrorClass::NotFound);

        let in_progress = PublicError::from(&PumasError::ModelIndexRefreshInProgress);
        assert_eq!(in_progress.code, -32011);
        assert_eq!(in_progress.class, PublicErrorClass::Conflict);
        assert_eq!(
            in_progress.message,
            "Model index refresh is already in progress"
        );

        let held = PublicError::from(&PumasError::LibraryRootHeld {
            refused: "Could not resume FLUX.3".into(),
            holder: "a library scan".into(),
        });
        assert_eq!(held.code, -32011);
        assert_eq!(held.class, PublicErrorClass::Conflict);
        assert_eq!(
            held.message,
            "Could not resume FLUX.3: a library scan is still using the model library. Try again when it finishes."
        );

        let root_busy = PublicError::from(&PumasError::DownloadRootBusy);
        assert_eq!(root_busy.code, -32011);
        assert_eq!(root_busy.class, PublicErrorClass::Conflict);
        assert_eq!(
            root_busy.message,
            "A download or another operation is using this model library. Finish or cancel it, then try again."
        );
        assert_eq!(
            serde_json::to_value(root_busy).unwrap(),
            json!({
                "code": -32011,
                "class": "conflict",
                "message": "A download or another operation is using this model library. Finish or cancel it, then try again.",
            })
        );
    }

    fn request(method: &str, params: Option<Value>) -> Vec<u8> {
        let mut value = json!({
            "jsonrpc": "2.0",
            "method": method,
            "id": 7
        });
        if let Some(params) = params {
            value["params"] = params;
        }
        serde_json::to_vec(&value).unwrap()
    }

    fn catalog_record(id: &str, metadata: Value) -> ModelRecord {
        ModelRecord {
            id: id.to_string(),
            path: format!("/models/{id}"),
            cleaned_name: id.rsplit('/').next().unwrap().to_string(),
            official_name: format!("Model {id}"),
            model_type: "llm".to_string(),
            tags: vec!["not-projected".to_string()],
            hashes: [("sha256".to_string(), format!("hash-{id}"))]
                .into_iter()
                .collect(),
            metadata,
            updated_at: "2026-09-03T00:00:00Z".to_string(),
        }
    }

    /// The projection, failing on the first record it left out, so record
    /// validation tests see each rejection's reason.
    fn strict(outcome: ModelsOutcome) -> Result<ModelsOutcome, PumasError> {
        match outcome.unavailable_records.first() {
            Some(record) => Err(PumasError::Other(record.reason.clone())),
            None => Ok(outcome),
        }
    }

    fn models_outcome(records: Vec<ModelRecord>) -> Result<ModelsOutcome, PumasError> {
        ModelsOutcome::from_records(records, Path::new("/models")).and_then(strict)
    }

    fn managed_models_outcome(mut records: Vec<ModelRecord>) -> Result<ModelsOutcome, PumasError> {
        let temp = tempfile::TempDir::new().unwrap();
        for record in &mut records {
            if record.metadata["download_incomplete"].as_bool() == Some(true) {
                let model_dir = temp.path().join(&record.id);
                std::fs::create_dir_all(&model_dir).unwrap();
                record.path = model_dir.canonicalize().unwrap().display().to_string();
            }
        }
        ModelsOutcome::from_records(records, temp.path()).and_then(strict)
    }

    fn admission_error(body: &[u8]) -> RpcAdmissionError {
        match AdmittedRpcRequest::decode(body) {
            Ok(_) => panic!("request unexpectedly passed admission"),
            Err(error) => error,
        }
    }

    #[test]
    fn catalog_search_rejects_invalid_pagination_before_dispatch() {
        for params in [
            json!({"query":"llama", "limit":-1}),
            json!({"query":"llama", "offset":-1}),
            json!({"query":"llama", "limit":0}),
            json!({"query":"llama", "unexpected":true}),
        ] {
            assert_eq!(
                admission_error(&request("search_models_fts", Some(params)))
                    .error
                    .code,
                -32602
            );
        }
    }

    #[test]
    fn admission_distinguishes_syntax_envelope_method_and_param_failures() {
        let syntax = admission_error(br#"{"#);
        assert_eq!(syntax.error.code, -32700);

        let envelope = admission_error(br#"{"jsonrpc":"1.0","method":"get_status","id":7}"#);
        assert_eq!(envelope.error.code, -32600);
        assert_eq!(envelope.id, Some(json!(7)));

        let params = admission_error(&request("get_status", Some(Value::Null)));
        assert_eq!(params.error.code, -32602);
        assert_eq!(params.id, Some(json!(7)));

        let command =
            AdmittedRpcRequest::decode(&request("not_a_real_method", Some(json!({})))).unwrap();
        assert_eq!(command.command.method(), "not_a_real_method");
    }

    #[test]
    fn admission_rejects_unknown_fields_and_invalid_ids() {
        let extra = admission_error(
            br#"{"jsonrpc":"2.0","method":"get_status","params":{},"id":7,"extra":true}"#,
        );
        assert_eq!(extra.error.code, -32600);

        let invalid_id =
            admission_error(br#"{"jsonrpc":"2.0","method":"get_status","params":{},"id":{}}"#);
        assert_eq!(invalid_id.error.code, -32600);
        assert_eq!(invalid_id.id, None);
    }

    #[test]
    fn typed_params_enforce_aliases_types_bounds_and_exact_fields() {
        let admitted = AdmittedRpcRequest::decode(&request(
            "check_launcher_updates",
            Some(json!({"forceRefresh": true})),
        ))
        .unwrap();
        assert!(matches!(
            admitted.command,
            RpcCommand::CheckLauncherUpdates {
                force_refresh: true
            }
        ));

        for params in [
            json!({"force_refresh": null}),
            json!({"force_refresh": -1}),
            json!({"force_refresh": true, "extra": false}),
            json!({"force_refresh": true, "forceRefresh": false}),
        ] {
            let error = admission_error(&request("check_launcher_updates", Some(params)));
            assert_eq!(error.error.code, -32602);
        }
    }

    #[test]
    fn credential_admission_is_bounded_and_never_returns_secret_text() {
        let valid =
            AdmittedRpcRequest::decode(&request("set_hf_token", Some(json!({"token": SECRET}))))
                .unwrap();
        match valid.command {
            RpcCommand::SetHfToken { token } => assert_eq!(token.expose(), SECRET),
            _ => panic!("wrong admitted command"),
        }

        for params in [
            json!({}),
            json!({"token": null}),
            json!({"token": "  "}),
            json!({"token": SECRET, "extra": SECRET}),
            json!({"token": "x".repeat(MAX_CREDENTIAL_BYTES + 1)}),
        ] {
            let error = admission_error(&request("set_hf_token", Some(params)));
            let encoded = serde_json::to_string(&error.error).unwrap();
            assert_eq!(error.error.code, -32602);
            assert!(!encoded.contains(SECRET));
        }
    }

    #[test]
    fn typed_outcomes_serialize_exact_shapes_without_legacy_wrapper_defaults() {
        let health = RpcOutcome::Health(HealthOutcome::ok());
        assert!(!health.uses_response_wrapper());
        assert_eq!(health.into_value().unwrap(), json!({"status": "ok"}));

        let mutation = RpcOutcome::HfTokenMutation(SuccessOutcome::new());
        assert!(!mutation.uses_response_wrapper());
        assert_eq!(mutation.into_value().unwrap(), json!({"success": true}));

        let auth = RpcOutcome::HfAuth(Box::new(HfAuthOutcome::from(HfAuthStatus {
            authenticated: false,
            username: None,
            token_source: None,
            token_store: Some(
                pumas_library::secret_store::SecretStoreStatus::Unavailable {
                    reason: "no OS keychain".into(),
                },
            ),
            legacy_token_file: Some(pumas_library::model_library::HfLegacyTokenFile {
                path: "/home/user/.config/pumas/hf_token".into(),
                reason: "kept".into(),
            }),
            pumas_token_saved: true,
        })));
        assert_eq!(
            auth.into_value().unwrap(),
            json!({
                "success": true,
                "authenticated": false,
                "username": null,
                "token_source": null,
                "token_store": {"status": "unavailable", "reason": "no OS keychain"},
                "legacy_token_file": {
                    "path": "/home/user/.config/pumas/hf_token",
                    "reason": "kept",
                },
                "pumas_token_saved": true,
            })
        );

        let github =
            RpcOutcome::GitHubToken(GitHubTokenOutcome::from(pumas_library::GitHubTokenStatus {
                token_source: Some("pumas_keychain".into()),
                saved_token: true,
                token_store: pumas_library::secret_store::SecretStoreStatus::Available,
            }));
        assert_eq!(
            github.into_value().unwrap(),
            json!({
                "success": true,
                "token_source": "pumas_keychain",
                "saved_token": true,
                "token_store": {"status": "available"},
            })
        );

        let legacy = RpcOutcome::Legacy(Value::Null);
        assert!(legacy.uses_response_wrapper());
    }

    #[test]
    fn launcher_version_outcome_rejects_wrong_or_extra_result_fields() {
        let valid = LauncherVersionOutcome::decode(json!({
            "success": true,
            "version": "0.6.0",
            "currentCommit": "abc1234",
            "branch": "main",
            "isGitRepo": true,
        }))
        .unwrap();
        assert_eq!(
            RpcOutcome::LauncherVersion(Box::new(valid))
                .into_value()
                .unwrap(),
            json!({
                "success": true,
                "version": "0.6.0",
                "currentCommit": "abc1234",
                "branch": "main",
                "isGitRepo": true,
            })
        );

        assert!(LauncherVersionOutcome::decode(json!({})).is_err());
        assert!(LauncherVersionOutcome::decode(json!({
            "success": true,
            "version": "0.6.0",
            "currentCommit": "abc1234",
            "branch": "main",
            "isGitRepo": true,
            "unexpected": false,
        }))
        .is_err());
    }

    #[test]
    fn choosable_categories_are_every_category_except_unknown() {
        use pumas_library::model_library::ModelType;
        let expected: Vec<ModelType> = ModelType::ALL
            .into_iter()
            .filter(|category| *category != ModelType::Unknown)
            .collect();
        assert_eq!(CHOOSABLE_MODEL_CATEGORIES.to_vec(), expected);
    }

    #[test]
    fn set_model_category_admits_exact_categories_and_explains_refusals() {
        let chosen = AdmittedRpcRequest::decode(&request(
            "set_model_category",
            Some(json!({"modelId": "llm/qwen35/kev", "category": "decision"})),
        ))
        .unwrap();
        assert!(matches!(
            chosen.command,
            RpcCommand::SetModelCategory {
                category: Some(pumas_library::model_library::ModelType::Decision),
                ..
            }
        ));
        let cleared = AdmittedRpcRequest::decode(&request(
            "set_model_category",
            Some(json!({"model_id": "llm/qwen35/kev", "category": null})),
        ))
        .unwrap();
        assert!(matches!(
            cleared.command,
            RpcCommand::SetModelCategory { category: None, .. }
        ));

        // A task tag or `unknown` is not a choosable category, and the reason says so.
        for category in ["text-classification", "unknown", "VIDEO"] {
            let refusal = admission_error(&request(
                "set_model_category",
                Some(json!({"model_id": "llm/qwen35/kev", "category": category})),
            ));
            assert!(
                refusal
                    .error
                    .message
                    .contains("category must be one of llm"),
                "{category}: {}",
                refusal.error.message
            );
        }
        for params in [
            json!({"model_id": "llm/qwen35/kev"}),
            json!({"model_id": "../escape", "category": "llm"}),
            json!({"model_id": "llm/qwen35/kev", "category": "llm", "extra": 1}),
        ] {
            assert!(
                AdmittedRpcRequest::decode(&request("set_model_category", Some(params))).is_err()
            );
        }
    }

    #[test]
    fn link_commands_enforce_exact_bounded_params_before_dispatch() {
        let exclusion = AdmittedRpcRequest::decode(&request(
            "set_model_link_exclusion",
            Some(json!({"modelId": "llm/acme/model", "appId": "ollama"})),
        ))
        .unwrap();
        assert!(matches!(
            exclusion.command,
            RpcCommand::SetModelLinkExclusion { excluded: true, .. }
        ));

        let files = AdmittedRpcRequest::decode(&request(
            "check_files_writable",
            Some(json!({"filePaths": ["/tmp/model.gguf"]})),
        ))
        .unwrap();
        assert!(matches!(
            files.command,
            RpcCommand::CheckFilesWritable { file_paths } if file_paths.len() == 1
        ));

        for (method, params) in [
            ("get_links_for_model", json!({})),
            ("get_links_for_model", json!({"model_id": "  "})),
            (
                "get_links_for_model",
                json!({"model_id": "valid", "unexpected": true}),
            ),
            ("set_model_link_exclusion", json!({"model_id": "model"})),
            (
                "set_model_link_exclusion",
                json!({"model_id": "model", "app_id": "app", "excluded": 1}),
            ),
            ("check_files_writable", json!({"file_paths": []})),
            (
                "check_files_writable",
                json!({"file_paths": ["x".repeat(MAX_IDENTIFIER_BYTES + 1)]}),
            ),
            (
                "check_files_writable",
                json!({"file_paths": vec!["x"; MAX_COLLECTION_ITEMS + 1]}),
            ),
        ] {
            let error = admission_error(&request(method, Some(params)));
            assert_invalid_params(&error.error);
        }
    }

    #[test]
    fn link_outcomes_have_typed_non_defaulting_shapes() {
        let removed =
            RpcOutcome::RemoveOrphanedLinks(RemoveOrphanedLinksOutcome::new(3, Vec::new()));
        assert!(!removed.uses_response_wrapper());
        assert_eq!(
            removed.into_value().unwrap(),
            json!({"success": true, "removed": 3})
        );

        let writable = RpcOutcome::FilesWritable(Box::new(FilesWritableOutcome::new(vec![
            FileWritableOutcome::new("/tmp/model.gguf".to_string(), true),
        ])));
        assert_eq!(
            writable.into_value().unwrap(),
            json!({
                "success": true,
                "results": [{"path": "/tmp/model.gguf", "writable": true}],
            })
        );
    }

    #[test]
    fn conversion_commands_enforce_exact_bounded_params_before_dispatch() {
        let start = AdmittedRpcRequest::decode(&request(
            "start_model_conversion",
            Some(json!({
                "modelId": "llm/acme/model",
                "direction": "SafetensorsToQuantizedGguf",
                "targetQuant": "Q4_K_M",
                "outputName": "model-q4",
                "imatrixCalibrationFile": "/tmp/calibration.txt",
                "forceImatrix": true,
            })),
        ))
        .unwrap();
        match start.command {
            RpcCommand::StartModelConversion { request } => {
                assert_eq!(request.model_id, "llm/acme/model");
                assert_eq!(
                    request.direction,
                    ConversionDirection::SafetensorsToQuantizedGguf
                );
                assert_eq!(request.target_quant.as_deref(), Some("Q4_K_M"));
                assert_eq!(request.output_name.as_deref(), Some("model-q4"));
                assert_eq!(
                    request.imatrix_calibration_file.as_deref(),
                    Some("/tmp/calibration.txt")
                );
                assert_eq!(request.force_imatrix, Some(true));
            }
            _ => panic!("wrong admitted conversion command"),
        }

        let ranking = AdmittedRpcRequest::decode(&request(
            "start_model_conversion",
            Some(json!({
                "model_id": "reranker/acme/model-gguf",
                "direction": "gguf_to_ranking_gguf",
            })),
        ))
        .unwrap();
        match ranking.command {
            RpcCommand::StartModelConversion { request } => {
                assert_eq!(request.direction, ConversionDirection::GgufToRankingGguf);
            }
            _ => panic!("wrong admitted conversion command"),
        }

        let backend = AdmittedRpcRequest::decode(&request(
            "setup_quantization_backend",
            Some(json!({"backend": "llama_cpp"})),
        ))
        .unwrap();
        assert!(matches!(
            backend.command,
            RpcCommand::SetupQuantizationBackend {
                backend: QuantBackend::LlamaCpp
            }
        ));

        for (method, params) in [
            ("start_model_conversion", json!({})),
            (
                "start_model_conversion",
                json!({"model_id": "model", "direction": "unknown"}),
            ),
            (
                "start_model_conversion",
                json!({
                    "model_id": "model",
                    "direction": "gguf_to_safetensors",
                    "target_quant": " ",
                }),
            ),
            (
                "start_model_conversion",
                json!({
                    "model_id": "model",
                    "modelId": "duplicate",
                    "direction": "gguf_to_safetensors",
                }),
            ),
            (
                "start_model_conversion",
                json!({
                    "model_id": "model",
                    "direction": "gguf_to_safetensors",
                    "unexpected": true,
                }),
            ),
            (
                "start_model_conversion",
                json!({
                    "model_id": "model",
                    "direction": "gguf_to_ranking_gguf",
                    "scoring_contract_repo": "acme/model",
                }),
            ),
            ("resolve_model_declarations", json!({})),
            ("resolve_model_declarations", json!({"model_id": " "})),
            (
                "resolve_model_declarations",
                json!({"model_id": "m", "repo_id": " "}),
            ),
            (
                "resolve_model_declarations",
                json!({"model_id": "m", "unexpected": true}),
            ),
            ("get_conversion_progress", json!({"conversion_id": "  "})),
            (
                "get_conversion_progress",
                json!({"conversion_id": "one", "conversionId": "two"}),
            ),
            ("list_model_conversions", json!({"unexpected": true})),
            ("setup_quantization_backend", json!({"backend": "unknown"})),
        ] {
            let error = admission_error(&request(method, Some(params)));
            assert_invalid_params(&error.error);
        }
    }

    #[test]
    fn conversion_started_ids_and_quantization_evidence_are_validated() {
        for invalid in [
            String::new(),
            " \t\n\u{85}".into(),
            "x".repeat(MAX_IDENTIFIER_BYTES + 1),
        ] {
            assert!(ConversionStartedOutcome::new(invalid).is_err());
        }
        assert!(ConversionStartedOutcome::new("x".repeat(MAX_IDENTIFIER_BYTES)).is_ok());
        assert!(ConversionStartedOutcome::new(" conversion ".into()).is_ok());
        let option = |bits_per_weight| QuantOption {
            name: "fixture".into(),
            description: "quantization fixture".into(),
            bits_per_weight,
            recommended: false,
            backend: None,
            imatrix_recommended: true,
        };
        for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.1] {
            assert!(SupportedQuantTypesOutcome::new(vec![option(invalid)]).is_err());
        }
        for valid in [0.0, 16.0, f32::MAX] {
            let encoded =
                serde_json::to_value(SupportedQuantTypesOutcome::new(vec![option(valid)]).unwrap())
                    .unwrap();
            assert!(encoded["quant_types"][0]["backend"].is_null());
            assert_eq!(encoded["quant_types"][0]["imatrixRecommended"], true);
            assert!(encoded["quant_types"][0].get("bitsPerWeight").is_some());
            assert!(encoded["quant_types"][0].get("bits_per_weight").is_none());
        }
    }

    #[test]
    fn backend_setup_requests_preserve_selection_and_reject_undeclared_inputs() {
        for (method, params, expected) in backend_setup_requests() {
            assert_eq!(
                parse_command(method, Some(&params)).is_ok(),
                expected,
                "{method}: {params}"
            );
        }
        let id = "00112233-4455-4677-8899-aabbccddeeff";
        for (wire, backend) in [
            ("python_conversion", QuantBackend::PythonConversion),
            ("llama_cpp", QuantBackend::LlamaCpp),
            ("nvfp4", QuantBackend::Nvfp4),
            ("sherry", QuantBackend::Sherry),
        ] {
            let params = json!({"backend":wire,"expected_previous_operation_id":id});
            assert!(
                matches!(parse_command("start_backend_setup", Some(&params)).unwrap(), RpcCommand::StartBackendSetup { backend: selected, expected_previous_operation_id: Some(token) } if selected == backend && token == id)
            );
            assert!(
                matches!(parse_command("get_backend_setup", Some(&json!({"backend":wire}))).unwrap(), RpcCommand::GetBackendSetup { backend: selected } if selected == backend)
            );
        }
    }

    #[test]
    fn conversion_setup_projection_preserves_states_and_redacts_diagnostics() {
        let id = "2e038924-e0e3-4266-95ef-f7a02997b7b6";
        for status in [
            ConversionSetupStatus::InProgress,
            ConversionSetupStatus::Completed,
            ConversionSetupStatus::Failed,
            ConversionSetupStatus::Cancelled,
        ] {
            let snapshot = ConversionSetupSnapshot {
                operation_id: id.into(),
                status,
                error: (status == ConversionSetupStatus::Failed)
                    .then(|| "/private/installer/token".into()),
            };
            let value =
                serde_json::to_value(ConversionSetupStartedOutcome::new(snapshot.clone()).unwrap())
                    .unwrap();
            assert_eq!(value["setup"]["operationId"], id);
            assert_eq!(
                value["setup"]["status"],
                serde_json::to_value(status).unwrap()
            );
            // A failed setup reports its reason.
            assert_eq!(
                value["setup"]["error"],
                if status == ConversionSetupStatus::Failed {
                    json!("/private/installer/token")
                } else {
                    Value::Null
                }
            );
            let mut contradictory = snapshot;
            contradictory.error = if contradictory.error.is_some() {
                None
            } else {
                Some("unexpected".into())
            };
            assert!(ConversionSetupStartedOutcome::new(contradictory).is_err());
        }
        assert_eq!(
            serde_json::to_value(ConversionSetupStatusOutcome::new(None).unwrap()).unwrap(),
            json!({"success":true,"setup":null})
        );
        for operation_id in [
            "",
            "not-an-id",
            "2E038924-e0e3-4266-95ef-f7a02997b7b6",
            "2e038924-e0e3-4266-95ef-f7a02997b7b6\n",
        ] {
            assert!(ConversionSetupStartedOutcome::new(ConversionSetupSnapshot {
                operation_id: operation_id.into(),
                status: ConversionSetupStatus::InProgress,
                error: None,
            })
            .is_err());
        }
    }

    #[test]
    fn conversion_setup_admission_preserves_previous_id_and_rejects_unknown_params() {
        let id = "2e038924-e0e3-4266-95ef-f7a02997b7b6";
        for params in [json!({}), json!({"expected_previous_operation_id":null})] {
            assert!(matches!(
                parse_command("start_conversion_setup", Some(&params)).unwrap(),
                RpcCommand::StartConversionSetup {
                    expected_previous_operation_id: None
                }
            ));
        }
        let params = json!({"expected_previous_operation_id":id});
        assert!(
            matches!(parse_command("start_conversion_setup", Some(&params)).unwrap(),
            RpcCommand::StartConversionSetup { expected_previous_operation_id: Some(value) } if value == id)
        );
        for params in [
            json!({"expected_previous_operation_id":""}),
            json!({"expected_previous_operation_id":42}),
            json!({"expectedPreviousOperationId":id}),
            json!({"force":true}),
            json!({"expected_previous_operation_id":format!("{id}\n")}),
        ] {
            assert!(parse_command("start_conversion_setup", Some(&params)).is_err());
        }
        assert!(matches!(
            parse_command("get_conversion_setup", None).unwrap(),
            RpcCommand::GetConversionSetup
        ));
        assert!(parse_command("get_conversion_setup", Some(&json!({"force":true}))).is_err());
    }

    #[test]
    fn conversion_read_projection_rejects_invalid_numeric_evidence() {
        let valid = || {
            serde_json::from_value::<ConversionProgress>(json!({
                "conversionId":"fixture", "sourceModelId":"llm/example/model",
                "direction":"gguf_to_safetensors", "status":"converting",
            }))
            .unwrap()
        };
        for value in [f32::NAN, f32::INFINITY, -0.01, 1.01] {
            let mut progress = valid();
            progress.progress = Some(value);
            assert!(ConversionProgressResponse::new(Some(progress.clone())).is_err());
            assert!(ConversionListOutcome::new(vec![valid(), progress]).is_err());
        }
        for estimated in [false, true] {
            let mut progress = valid();
            if estimated {
                progress.estimated_output_size = Some(MAX_JS_SAFE_INTEGER + 1);
            } else {
                progress.bytes_written = Some(MAX_JS_SAFE_INTEGER + 1);
            }
            assert!(ConversionProgressResponse::new(Some(progress.clone())).is_err());
            assert!(ConversionListOutcome::new(vec![progress]).is_err());
        }
        let mut boundary = valid();
        boundary.progress = Some(1.0);
        boundary.bytes_written = Some(MAX_JS_SAFE_INTEGER);
        boundary.estimated_output_size = Some(MAX_JS_SAFE_INTEGER);
        assert!(ConversionProgressResponse::new(Some(boundary.clone())).is_ok());
        assert!(ConversionListOutcome::new(vec![boundary]).is_ok());
        assert_eq!(
            serde_json::to_value(ConversionProgressResponse::new(None).unwrap()).unwrap(),
            json!({"success":true,"progress":null})
        );
        let absent =
            serde_json::to_value(ConversionProgressResponse::new(Some(valid())).unwrap()).unwrap();
        for field in [
            "progress",
            "currentTensor",
            "bytesWritten",
            "error",
            "pipelineStep",
        ] {
            assert_eq!(absent["progress"].get(field), Some(&Value::Null));
        }
    }

    #[test]
    fn conversion_outcomes_are_typed_and_redact_internal_progress_errors() {
        let started = RpcOutcome::ConversionStarted(
            ConversionStartedOutcome::new("conversion-1".to_string()).unwrap(),
        );
        assert!(!started.uses_response_wrapper());
        assert_eq!(
            started.into_value().unwrap(),
            json!({"success": true, "conversion_id": "conversion-1"})
        );

        let progress = ConversionProgress {
            conversion_id: "conversion-1".to_string(),
            source_model_id: "llm/acme/model".to_string(),
            direction: ConversionDirection::GgufToSafetensors,
            status: ConversionStatus::Error,
            progress: Some(0.25),
            current_tensor: None,
            tensors_completed: Some(1),
            tensors_total: Some(4),
            bytes_written: None,
            estimated_output_size: None,
            target_quant: None,
            error: Some(format!("credential {SECRET} failed at {PRIVATE_PATH}")),
            output_model_id: None,
            pipeline_step: None,
            pipeline_steps_total: None,
            pipeline_step_label: None,
        };
        let encoded = RpcOutcome::ConversionProgress(Box::new(
            ConversionProgressResponse::new(Some(progress)).unwrap(),
        ))
        .into_value()
        .unwrap();
        assert_eq!(encoded.get("success").and_then(Value::as_bool), Some(true));
        assert_eq!(
            encoded
                .pointer("/progress/conversionId")
                .and_then(Value::as_str),
            Some("conversion-1")
        );
        assert_eq!(
            encoded.pointer("/progress/error").and_then(Value::as_str),
            Some("credential [redacted] failed at /private/rpc-sentinel/model.gguf")
        );
        assert!(!encoded.to_string().contains(SECRET));
    }

    #[test]
    fn os_open_commands_enforce_exact_bounded_params_before_dispatch() {
        let path = AdmittedRpcRequest::decode(&request(
            "open_path",
            Some(json!({"path": "/tmp/model.gguf"})),
        ))
        .unwrap();
        assert!(matches!(
            path.command,
            RpcCommand::OpenPath { path } if path == "/tmp/model.gguf"
        ));

        let url = AdmittedRpcRequest::decode(&request(
            "open_url",
            Some(json!({"url": "https://example.com/model"})),
        ))
        .unwrap();
        assert!(matches!(
            url.command,
            RpcCommand::OpenUrl { url } if url == "https://example.com/model"
        ));

        for (method, params) in [
            ("open_path", json!({})),
            ("open_path", json!({"path": null})),
            ("open_path", json!({"path": "  "})),
            ("open_path", json!({"path": "/tmp", "extra": true})),
            (
                "open_path",
                json!({"path": "x".repeat(MAX_IDENTIFIER_BYTES + 1)}),
            ),
            ("open_url", json!({})),
            ("open_url", json!({"url": false})),
            ("open_url", json!({"url": "  "})),
            (
                "open_url",
                json!({"url": "https://example.com", "extra": true}),
            ),
        ] {
            let error = admission_error(&request(method, Some(params)));
            assert_invalid_params(&error.error);
        }
    }

    #[test]
    fn operation_status_outcome_is_typed_and_non_defaulting() {
        let failure = RpcOutcome::OperationStatus(OperationStatusOutcome::failed());
        assert!(!failure.uses_response_wrapper());
        assert_eq!(
            failure.into_value().unwrap(),
            json!({
                "success": false,
                "error": "The requested operation failed.",
            })
        );
    }

    #[test]
    fn download_root_busy_partial_outcome_preserves_untracked_failure() {
        let action = PartialDownloadAction {
            action: "none".into(),
            download_id: None,
            status: None,
            reason_code: Some("download_root_busy".into()),
            message: Some(format!("private root {PRIVATE_PATH}")),
        };
        let outcome = RpcOutcome::PartialDownload(Box::new(action.clone().try_into().unwrap()))
            .into_value()
            .unwrap();
        assert_eq!(
            outcome,
            json!({
                "success": false,
                "action": "none",
                "download_id": null,
                "status": null,
                "reason_code": "download_root_busy",
                "error": "The partial download could not be resumed.",
            })
        );
        let tracked = PartialDownloadAction {
            download_id: Some("unexpected-admission".into()),
            status: Some(DownloadStatus::Queued),
            ..action
        };
        assert!(PartialDownloadOutcome::try_from(tracked).is_err());
    }

    /// The wire reason codes are exactly the library's, with its messages and
    /// removal offers.
    #[test]
    fn catalog_recovery_reasons_match_the_library_vocabulary() {
        let schema = CatalogRecoveryUnavailableReason::ALL
            .iter()
            .map(|reason| serde_json::to_value(reason).unwrap())
            .collect::<Vec<_>>();
        let library = DownloadRecoveryUnavailable::ALL
            .iter()
            .map(|reason| json!(reason.code()))
            .collect::<Vec<_>>();
        assert_eq!(schema, library);
        for reason in DownloadRecoveryUnavailable::ALL.iter().copied() {
            let value = serde_json::to_value(CatalogRecoveryUnavailable::from(reason)).unwrap();
            assert_eq!(value["reasonCode"], reason.code());
            assert_eq!(value["message"], reason.message());
            assert_eq!(
                value["actions"],
                if reason.offers_removal() {
                    json!(["remove"])
                } else {
                    json!(["retry"])
                }
            );
        }
    }

    /// A ticket refused because its download cannot be resumed carries the
    /// library's own reason; any other detail stays private.
    #[test]
    fn unavailable_recovery_outcome_carries_only_the_library_reason() {
        let outcome = |reason_code: &str, message: String| {
            RpcOutcome::PartialDownload(Box::new(
                PartialDownloadAction {
                    action: "none".into(),
                    download_id: None,
                    status: None,
                    reason_code: Some(reason_code.into()),
                    message: Some(message),
                }
                .try_into()
                .unwrap(),
            ))
            .into_value()
            .unwrap()
        };
        for reason in DownloadRecoveryUnavailable::ALL.iter().copied() {
            let value = outcome("recovery_unavailable", reason.message().to_string());
            assert_eq!(value["reason_code"], "recovery_unavailable");
            assert_eq!(value["error"], reason.message());
            // The refusal names its reason and actions, as a catalog row does.
            assert_eq!(
                value["recovery_unavailable"],
                serde_json::to_value(CatalogRecoveryUnavailable::from(reason)).unwrap()
            );
        }
        let generic = "The partial download could not be resumed.";
        let private = outcome(
            "recovery_unavailable",
            format!("directory not found: {PRIVATE_PATH}"),
        );
        assert_eq!(private["error"], generic);
        assert!(private.get("recovery_unavailable").is_none());
        let stale = outcome(
            "recovery_context_stale",
            DownloadRecoveryUnavailable::DestinationUnsafe
                .message()
                .to_string(),
        );
        assert_eq!(stale["error"], generic);
        assert!(stale.get("recovery_unavailable").is_none());
    }

    #[test]
    fn download_commands_enforce_exact_bounded_params_before_dispatch() {
        let unknown_field = admission_error(&request(
            "start_model_download_from_hf",
            Some(json!({
                "repoId": "acme/model",
                "family": "acme",
                "officialName": "Model",
                "modelType": "llm",
                "target_unused": null,
            })),
        ));
        assert_invalid_params(&unknown_field.error);
        assert!(
            unknown_field.error.message.contains("`target_unused`"),
            "unknown download fields must fail closed and be named: {:?}",
            unknown_field.error
        );

        let start = AdmittedRpcRequest::decode(&request(
            "start_model_download_from_hf",
            Some(json!({
                "repoId": "acme/model",
                "family": "acme",
                "officialName": "Model",
                "modelType": "llm",
                "filenames": ["model-00001-of-00002.safetensors", "model-00002-of-00002.safetensors"],
                "pipelineTag": "text-generation",
                "volumeId": "second-drive",
            })),
        ))
        .unwrap();
        match start.command {
            RpcCommand::StartModelDownloadFromHf { request, volume_id } => {
                assert_eq!(volume_id.as_deref(), Some("second-drive"));
                assert_eq!(request.repo_id, "acme/model");
                assert_eq!(request.model_type.as_deref(), Some("llm"));
                assert_eq!(request.pipeline_tag.as_deref(), Some("text-generation"));
                assert_eq!(request.filenames.as_ref().map(Vec::len), Some(2));
            }
            _ => panic!("wrong admitted download command"),
        }

        let recovery_token = format!("v1:{}", "a".repeat(64));
        let partial = AdmittedRpcRequest::decode(&request(
            "resume_partial_download",
            Some(json!({
                "modelId": "llm/acme/model",
                "recoveryToken": recovery_token,
            })),
        ))
        .unwrap();
        assert!(matches!(
            partial.command,
            RpcCommand::ResumePartialDownload { model_id, recovery_token }
                if model_id.as_str() == "llm/acme/model"
                    && recovery_token.as_str() == format!("v1:{}", "a".repeat(64))
        ));

        for (method, params) in [
            ("download_model_from_hf", json!({})),
            (
                "download_model_from_hf",
                json!({
                    "repo_id": "acme/model",
                    "repoId": "duplicate/model",
                    "family": "acme",
                    "official_name": "Model",
                }),
            ),
            (
                "download_model_from_hf",
                json!({
                    "repo_id": "acme/model",
                    "family": " ",
                    "official_name": "Model",
                }),
            ),
            (
                "download_model_from_hf",
                json!({
                    "repo_id": "acme/model",
                    "family": "acme",
                    "official_name": "Model",
                    "filenames": [],
                }),
            ),
            (
                "download_model_from_hf",
                json!({
                    "repo_id": "acme/model",
                    "family": "acme",
                    "official_name": "Model",
                    "filenames": vec!["model.safetensors"; MAX_COLLECTION_ITEMS + 1],
                }),
            ),
            (
                "download_model_from_hf",
                json!({
                    "repo_id": "acme/model",
                    "family": "acme",
                    "official_name": "Model",
                    "model_card_json": "x".repeat(MAX_METADATA_JSON_BYTES + 1),
                }),
            ),
            ("get_model_download_status", json!({"download_id": "  "})),
            (
                "cancel_model_download",
                json!({"download_id": "one", "downloadId": "two"}),
            ),
            ("list_model_downloads", json!({"unexpected": true})),
            (
                "resume_partial_download",
                json!({"repo_id": "acme/model", "dest_dir": "/tmp/model"}),
            ),
            (
                "resume_partial_download",
                json!({
                    "model_id": "llm/acme/model",
                    "recovery_token": format!("v1:{}", "a".repeat(64)),
                }),
            ),
            (
                "resume_partial_download",
                json!({
                    "model_id": "../outside",
                    "recovery_token": format!("v1:{}", "a".repeat(64)),
                }),
            ),
            (
                "resume_partial_download",
                json!({"model_id": "llm/acme/model", "recovery_token": "v1:short"}),
            ),
        ] {
            let error = admission_error(&request(method, Some(params)));
            assert_invalid_params(&error.error);
        }
    }

    #[test]
    fn download_outcomes_are_typed_and_carry_reasons_without_secrets() {
        let started = RpcOutcome::DownloadStarted(DownloadStartedOutcome::started(
            "download-1".to_string(),
            None,
        ));
        assert!(!started.uses_response_wrapper());
        assert_eq!(
            started.into_value().unwrap(),
            json!({
                "success": true,
                "download_id": "download-1",
                "selectedArtifactId": null,
                "artifactId": null,
            })
        );

        let unavailable =
            RpcOutcome::DownloadStarted(DownloadStartedOutcome::failed(&PumasError::Config {
                message: format!("credential {SECRET} is disabled"),
            }));
        let unavailable = unavailable.into_value().unwrap();
        assert_eq!(
            unavailable,
            json!({
                "success": false,
                "error": "Configuration error: credential [redacted] is disabled",
            })
        );
        assert!(!unavailable.to_string().contains(SECRET));

        let progress = ModelDownloadProgress {
            download_id: "download-1".to_string(),
            library_model_id: Some("llm/acme/model".to_string()),
            repo_id: Some("acme/model".to_string()),
            selected_artifact_id: None,
            model_name: Some("Model".to_string()),
            model_type: Some("llm".to_string()),
            status: DownloadStatus::Error,
            progress: Some(0.5),
            downloaded_bytes: Some(5),
            total_bytes: Some(10),
            speed: None,
            eta_seconds: None,
            retry_attempt: None,
            retry_limit: None,
            retrying: None,
            next_retry_delay_seconds: None,
            error: Some(format!("credential {SECRET} failed at {PRIVATE_PATH}")),
            notices: Vec::new(),
            volume_id: Some("second-drive".into()),
            waiting_for_volume: Some(format!("{PRIVATE_PATH} is not connected")),
        };
        let encoded = RpcOutcome::DownloadStatus(Box::new(
            DownloadStatusOutcome::new(Some(progress.clone())).unwrap(),
        ))
        .into_value()
        .unwrap();
        assert_eq!(encoded.get("success").and_then(Value::as_bool), Some(true));
        assert_eq!(
            encoded.get("downloadId").and_then(Value::as_str),
            Some("download-1")
        );
        assert_eq!(
            encoded.get("error").and_then(Value::as_str),
            Some("credential [redacted] failed at /private/rpc-sentinel/model.gguf")
        );
        assert!(!encoded.to_string().contains(SECRET));

        let mut refused = progress;
        refused.error = Some(ModelDownloadProgress::CONTINUATION_REFUSED_MESSAGE.into());
        let refused = RpcOutcome::DownloadStatus(Box::new(
            DownloadStatusOutcome::new(Some(refused)).unwrap(),
        ))
        .into_value()
        .unwrap();
        assert_eq!(refused.get("error").and_then(Value::as_str),
            Some("Download continuation was refused. Any partial download has been retained; retry when the source supports resume."));

        let partial = PartialDownloadAction {
            action: "none".to_string(),
            download_id: None,
            status: None,
            reason_code: Some("recover_failed".to_string()),
            message: Some(format!("credential {SECRET} failed at {PRIVATE_PATH}")),
        };
        let partial = RpcOutcome::PartialDownload(Box::new(partial.try_into().unwrap()))
            .into_value()
            .unwrap();
        assert_eq!(partial.get("success").and_then(Value::as_bool), Some(false));
        assert_eq!(
            partial.get("reason_code").and_then(Value::as_str),
            Some("recover_failed")
        );
        assert!(!partial.to_string().contains(SECRET));
        assert!(!partial.to_string().contains(PRIVATE_PATH));

        let disabled = PartialDownloadAction {
            action: "none".to_string(),
            download_id: None,
            status: None,
            reason_code: Some("hf_client_unavailable".to_string()),
            message: Some(format!("credential {SECRET} failed at {PRIVATE_PATH}")),
        };
        let disabled = RpcOutcome::PartialDownload(Box::new(disabled.try_into().unwrap()))
            .into_value()
            .unwrap();
        assert_eq!(
            disabled,
            json!({
                "success": false,
                "action": "none",
                "download_id": null,
                "status": null,
                "reason_code": "hf_client_unavailable",
                "error": "The partial download could not be resumed."
            })
        );
        assert!(!disabled.to_string().contains(SECRET));
        assert!(!disabled.to_string().contains(PRIVATE_PATH));

        let missing_mutation =
            RpcOutcome::DownloadMutation(DownloadMutationOutcome::completed(false))
                .into_value()
                .unwrap();
        assert_eq!(
            missing_mutation,
            json!({"success": false, "error": "Download not found"})
        );

        for invalid in [
            PartialDownloadAction {
                action: "invented".to_string(),
                download_id: None,
                status: None,
                reason_code: Some("recover_failed".to_string()),
                message: None,
            },
            PartialDownloadAction {
                action: "resume".to_string(),
                download_id: None,
                status: Some(DownloadStatus::Queued),
                reason_code: None,
                message: None,
            },
            PartialDownloadAction {
                action: "resume".to_string(),
                download_id: Some("download-1".to_string()),
                status: Some(DownloadStatus::Paused),
                reason_code: None,
                message: None,
            },
            PartialDownloadAction {
                action: "recover".to_string(),
                download_id: Some("download-1".to_string()),
                status: None,
                reason_code: None,
                message: None,
            },
            PartialDownloadAction {
                action: "attach".to_string(),
                download_id: Some("download-1".to_string()),
                status: Some(DownloadStatus::Completed),
                reason_code: None,
                message: None,
            },
            PartialDownloadAction {
                action: "none".to_string(),
                download_id: None,
                status: None,
                reason_code: Some("already_completed".to_string()),
                message: None,
            },
            PartialDownloadAction {
                action: "none".to_string(),
                download_id: Some("download-1".to_string()),
                status: Some(DownloadStatus::Downloading),
                reason_code: Some("already_completed".to_string()),
                message: None,
            },
            PartialDownloadAction {
                action: "none".to_string(),
                download_id: Some("download-1".to_string()),
                status: Some(DownloadStatus::Paused),
                reason_code: Some("recover_failed".to_string()),
                message: None,
            },
            PartialDownloadAction {
                action: "attach".to_string(),
                download_id: Some("   ".to_string()),
                status: Some(DownloadStatus::Downloading),
                reason_code: None,
                message: None,
            },
            PartialDownloadAction {
                action: "attach".to_string(),
                download_id: Some("x".repeat(MAX_IDENTIFIER_BYTES + 1)),
                status: Some(DownloadStatus::Downloading),
                reason_code: None,
                message: None,
            },
        ] {
            assert!(PartialDownloadOutcome::try_from(invalid).is_err());
        }
    }

    #[test]
    fn link_health_projection_preserves_public_shape_and_rejects_false_reports() {
        let valid = || LinkHealthResponse {
            success: true,
            error: None,
            status: "degraded".into(),
            total_links: 2,
            healthy_links: 1,
            broken_links: vec!["/fixture/missing".into()],
            orphaned_links: vec![],
            warnings: vec![],
            errors: vec![],
        };
        let report = valid();
        let expected = serde_json::to_value(&report).unwrap();
        assert_eq!(
            RpcOutcome::LinkHealth(Box::new(report.try_into().unwrap()))
                .into_value()
                .unwrap(),
            expected
        );
        for field in ["success", "error", "status", "total", "healthy", "overflow"] {
            let mut report = valid();
            match field {
                "success" => report.success = false,
                "error" => report.error = Some("private diagnostic".into()),
                "status" => report.status = "healthy".into(),
                "total" => report.total_links = 3,
                "healthy" => report.healthy_links = 2,
                "overflow" => report.healthy_links = usize::MAX,
                _ => unreachable!(),
            }
            let error = LinkHealthOutcome::try_from(report)
                .err()
                .expect("contradictory health must fail");
            let public = PublicError::from(&error);
            assert_eq!(public.class, PublicErrorClass::Internal);
            assert!(!public.message.contains("private diagnostic"));
        }
    }

    #[test]
    fn a_resume_with_nothing_to_resume_says_why_with_a_reason_code() {
        let progress = |status| {
            serde_json::from_value::<ModelDownloadProgress>(json!({
                "downloadId": "resume-fixture", "repoId": "acme/flux",
                "modelName": "FLUX.3", "status": status,
            }))
            .unwrap()
        };
        let encoded = |outcome: DownloadMutationOutcome| serde_json::to_value(outcome).unwrap();
        assert_eq!(
            encoded(DownloadMutationOutcome::not_resumed(None)),
            json!({"success": false, "error": "Download not found", "reason_code": "download_not_found"})
        );
        for (status, reason_code, error) in [
            (
                "pausing",
                "download_pausing",
                "FLUX.3 is still pausing. Resume it once it shows as paused.",
            ),
            (
                "downloading",
                "download_active",
                "FLUX.3 is already downloading.",
            ),
            (
                "queued",
                "download_active",
                "FLUX.3 is already queued to download.",
            ),
            (
                "completed",
                "download_completed",
                "FLUX.3 has already finished downloading.",
            ),
            (
                "cancelling",
                "download_cancelled",
                "FLUX.3 is being cancelled. Start the download again to fetch it.",
            ),
            (
                "cancelled",
                "download_cancelled",
                "FLUX.3 was cancelled. Start the download again to fetch it.",
            ),
            (
                "paused",
                "download_not_resumable",
                "FLUX.3 could not be resumed in its current state.",
            ),
        ] {
            assert_eq!(
                encoded(DownloadMutationOutcome::not_resumed(Some(&progress(
                    status
                )))),
                json!({"success": false, "error": error, "reason_code": reason_code}),
                "{status}"
            );
        }
        assert_eq!(
            encoded(DownloadMutationOutcome::not_resumed_unread()),
            json!({
                "success": false,
                "error": "The download could not be resumed in its current state.",
                "reason_code": "download_not_resumable",
            })
        );
        // The reason code is additive: success and the older refusal carry none.
        assert_eq!(
            encoded(DownloadMutationOutcome::completed(true)),
            json!({"success": true})
        );
        assert_eq!(
            encoded(DownloadMutationOutcome::completed(false)),
            json!({"success": false, "error": "Download not found"})
        );
    }

    #[test]
    fn download_progress_rejects_unrepresentable_numeric_evidence() {
        let valid = || {
            serde_json::from_value::<ModelDownloadProgress>(json!({
                "downloadId":"numeric-fixture", "status":"downloading", "progress":0.5,
                "downloadedBytes":5, "totalBytes":10
            }))
            .unwrap()
        };
        let mut invalid = valid();
        invalid.total_bytes = Some(MAX_JS_SAFE_INTEGER + 1);
        assert!(DownloadProgressOutcome::try_from(invalid).is_err());
        for progress in [f32::NAN, f32::INFINITY, -0.1, 1.1] {
            let mut invalid = valid();
            invalid.progress = Some(progress);
            assert!(DownloadProgressOutcome::try_from(invalid).is_err());
        }
        for value in [f64::NAN, f64::INFINITY, -1.0] {
            let mut invalid = valid();
            invalid.speed = Some(value);
            assert!(DownloadProgressOutcome::try_from(invalid).is_err());
        }
        let mut boundary = valid();
        boundary.total_bytes = Some(MAX_JS_SAFE_INTEGER);
        boundary.progress = Some(1.0);
        assert!(DownloadProgressOutcome::try_from(boundary).is_ok());
    }

    #[test]
    fn download_library_identity_is_exact_optional_and_validated_for_poll_and_push() {
        let progress = |model_id: Option<&str>| {
            serde_json::from_value::<ModelDownloadProgress>(json!({
                "downloadId": "identity-fixture", "status": "downloading",
                "libraryModelId": model_id, "error": "private diagnostic",
            }))
            .unwrap()
        };
        let notification = |progress| pumas_library::models::ModelDownloadUpdateNotification {
            cursor: "download:1".into(),
            snapshot: pumas_library::models::ModelDownloadSnapshot {
                cursor: "download:1".into(),
                revision: 1,
                downloads: vec![progress],
            },
            stale_cursor: false,
            snapshot_required: true,
        };
        for model_id in [None, Some("llm/acme/model-q4"), Some("llm/other/model-q8")] {
            let item = progress(model_id);
            let poll = serde_json::to_value(DownloadListOutcome::new(vec![item.clone()]).unwrap())
                .unwrap();
            let push =
                serde_json::to_value(project_download_notification(&notification(item)).unwrap())
                    .unwrap();
            assert_eq!(poll["downloads"], push["snapshot"]["downloads"]);
            assert_eq!(
                push["snapshot"]["downloads"][0]["libraryModelId"],
                json!(model_id)
            );
            // The download's own reason is carried to the desktop.
            assert!(push.to_string().contains("private diagnostic"));
        }
        for invalid in ["", "../model", "/llm/model", "llm\\model", "llm/CON/model"] {
            assert!(DownloadListOutcome::new(vec![progress(Some(invalid))]).is_err());
            assert!(project_download_notification(&notification(progress(Some(invalid)))).is_err());
        }
    }

    #[test]
    fn library_volume_commands_decode_exactly_and_refusals_stay_in_band() {
        let decode = |method: &str, params: Option<Value>| {
            AdmittedRpcRequest::decode(&request(method, params))
                .unwrap()
                .command
        };
        assert!(matches!(
            decode("list_library_volumes", None),
            RpcCommand::ListLibraryVolumes
        ));
        assert!(matches!(
            decode(
                "register_library_volume",
                Some(json!({"path": " /media/second-drive ", "label": "  "}))
            ),
            RpcCommand::RegisterLibraryVolume { path, label: None, take_over: false } if path == "/media/second-drive"
        ));
        assert!(matches!(
            decode(
                "move_model_to_volume",
                Some(json!({"model_id": "llm/a/b", "volume_id": "primary"}))
            ),
            RpcCommand::MoveModelToVolume { model_id, volume_id }
                if model_id == "llm/a/b" && volume_id == "primary"
        ));
        assert!(matches!(
            decode("cancel_model_move", Some(json!({"model_id": "llm/a/b"}))),
            RpcCommand::CancelModelMove { .. }
        ));
        assert!(matches!(
            decode("check_unfinished_change", Some(json!({"model_id": "llm/a/b"}))),
            RpcCommand::CheckUnfinishedChange { model_id } if model_id == "llm/a/b"
        ));
        assert!(matches!(
            decode("unregister_library_volume", Some(json!({"volume_id": "v"}))),
            RpcCommand::UnregisterLibraryVolume { .. }
        ));
        for (params, given) in [
            (json!({"volume_id": "v"}), None),
            (json!({"volume_id": "v", "confirmation": "c"}), Some("c")),
        ] {
            assert!(matches!(
                decode("forget_library_volume", Some(params)),
                RpcCommand::ForgetLibraryVolume { volume_id, confirmation }
                    if volume_id == "v" && confirmation.as_deref() == given
            ));
        }
        assert!(matches!(
            decode(
                "choose_library_volume_records",
                Some(json!({"volume_id": "v", "keep": "library"}))
            ),
            RpcCommand::ChooseLibraryVolumeRecords {
                keep: pumas_library::model_library::VolumeRecordsChoice::Library,
                ..
            }
        ));
        assert!(matches!(
            decode("find_library_volumes", None),
            RpcCommand::FindLibraryVolumes
        ));
        assert!(matches!(
            decode("open_found_library_volume", Some(json!({"found_id": "f"}))),
            RpcCommand::OpenFoundLibraryVolume { found_id } if found_id == "f"
        ));
        for (params, expected) in [
            (json!({"found_id": "f"}), true),
            (json!({"found_id": "f", "dismissed": false}), false),
        ] {
            assert!(matches!(
                decode("dismiss_found_library_volume", Some(params)),
                RpcCommand::DismissFoundLibraryVolume { dismissed, .. } if dismissed == expected
            ));
        }
        for (method, params) in [
            ("list_library_volumes", json!({"unexpected": true})),
            ("register_library_volume", json!({})),
            ("register_library_volume", json!({"path": "  "})),
            ("register_library_volume", json!({"path": "/a", "extra": 1})),
            ("unregister_library_volume", json!({"volume_id": ""})),
            ("check_library_volume", json!({"path": " "})),
            ("check_library_volume", json!({})),
            ("forget_library_volume", json!({"confirmation": "c"})),
            (
                "forget_library_volume",
                json!({"volume_id": "v", "confirmation": " "}),
            ),
            ("move_model_to_volume", json!({"model_id": "llm/a/b"})),
            (
                "move_model_to_volume",
                json!({"model_id": " ", "volume_id": "v"}),
            ),
            ("cancel_model_move", json!({})),
            ("check_unfinished_change", json!({"model_id": " "})),
            ("choose_library_volume_records", json!({"volume_id": "v"})),
            (
                "choose_library_volume_records",
                json!({"volume_id": "v", "keep": "newest"}),
            ),
            ("find_library_volumes", json!({"path": "/media"})),
            ("open_found_library_volume", json!({"found_id": " "})),
            ("open_found_library_volume", json!({"path": "/media/x"})),
            ("dismiss_found_library_volume", json!({"dismissed": true})),
        ] {
            let error = admission_error(&request(method, Some(params)));
            assert_invalid_params(&error.error);
        }

        use pumas_library::model_library::{ModelMoveOutcome, VolumeRefusalCode};
        let refused =
            serde_json::to_value(ModelMoveRequestOutcome::new(ModelMoveOutcome::Refused {
                code: VolumeRefusalCode::InsufficientSpace,
                reason: "Second drive has 1.0 GiB free, and 2.0 GiB is needed".into(),
            }))
            .unwrap();
        assert_eq!(
            refused,
            json!({
                "success": false,
                "result": {
                    "outcome": "refused",
                    "code": "insufficient_space",
                    "reason": "Second drive has 1.0 GiB free, and 2.0 GiB is needed"
                }
            })
        );
    }

    #[test]
    fn library_consistency_commands_require_an_explicit_dry_run_choice() {
        let check =
            AdmittedRpcRequest::decode(&request("check_library_consistency", None)).unwrap();
        assert!(matches!(check.command, RpcCommand::CheckLibraryConsistency));
        assert_eq!(check.command.method(), "check_library_consistency");
        for dry_run in [true, false] {
            let repair = AdmittedRpcRequest::decode(&request(
                "repair_library_consistency",
                Some(json!({"dry_run": dry_run})),
            ))
            .unwrap();
            assert!(matches!(
                repair.command,
                RpcCommand::RepairLibraryConsistency { dry_run: decoded } if decoded == dry_run
            ));
            assert_eq!(repair.command.method(), "repair_library_consistency");
        }
        for (method, params) in [
            ("check_library_consistency", json!({"unexpected": true})),
            ("repair_library_consistency", json!({})),
            ("repair_library_consistency", json!({"dry_run": null})),
            ("repair_library_consistency", json!({"dry_run": "false"})),
            (
                "repair_library_consistency",
                json!({"dry_run": true, "unexpected": 1}),
            ),
        ] {
            let error = admission_error(&request(method, Some(params)));
            assert_invalid_params(&error.error);
        }
        let missing = admission_error(&request("repair_library_consistency", Some(json!({}))));
        assert!(
            serde_json::to_string(&missing.error)
                .unwrap()
                .contains("dry_run is required"),
            "a refusal names what is missing"
        );
    }

    #[test]
    fn model_catalog_commands_and_outcomes_are_exact_and_non_defaulting() {
        let get_models = AdmittedRpcRequest::decode(&request("get_models", None)).unwrap();
        assert!(matches!(get_models.command, RpcCommand::GetModels));

        let refresh =
            AdmittedRpcRequest::decode(&request("refresh_model_index", Some(json!({})))).unwrap();
        assert!(matches!(refresh.command, RpcCommand::RefreshModelIndex));

        for (method, params) in [
            ("get_models", json!(null)),
            ("get_models", json!({"unexpected": true})),
            ("refresh_model_index", json!([])),
            ("refresh_model_index", json!({"unexpected": true})),
        ] {
            let error = admission_error(&request(method, Some(params)));
            assert_invalid_params(&error.error);
        }

        let model = pumas_library::ModelRecord {
            id: "llm/acme/model".to_string(),
            path: "/models/llm/acme/model".to_string(),
            cleaned_name: "model".to_string(),
            official_name: "Model".to_string(),
            model_type: "llm".to_string(),
            tags: vec!["text-generation".to_string()],
            hashes: Default::default(),
            metadata: json!({
                "family": "acme",
                "size_bytes": 4096,
                "added_date": "2026-09-02",
                "dependency_bindings": [{"profile_id": "llama-cpp-runtime"}],
                "related_available": true,
                "primary_format": "GGUF",
                "quantization": " q4_k_m ",
                "download_incomplete": true,
                "download_has_part_files": true,
                "download_missing_expected_files": 1,
                "download_progress": 0.42,
                "downloaded_size_bytes": 1720,
                "repo_id": "acme/model",
                "selected_artifact_id": "acme/model::Q4_K_M",
                "selected_artifact_files": ["weights-2.gguf", "weights-1.gguf"],
                "selected_artifact_quant": "Q4_K_M",
                "integrity_issue_duplicate_repo_id": true,
                "integrity_issue_duplicate_repo_id_count": 2,
                "integrity_issue_duplicate_repo_id_others": ["llm/acme/model-copy"],
                "input_modalities": ["text"],
                "output_modalities": ["text", "unknown", "TEXT"],
                "is_adapter": false
            }),
            updated_at: "2026-09-03T00:00:00Z".to_string(),
        };
        let temp = tempfile::TempDir::new().unwrap();
        let model_dir = temp.path().join(&model.id);
        std::fs::create_dir_all(&model_dir).unwrap();
        // Catalog paths are canonical, including when macOS aliases /var to
        // /private/var or the temporary root otherwise contains a symlink.
        let model_dir = model_dir.canonicalize().unwrap();
        let mut model = model;
        model.path = model_dir.display().to_string();
        let models = RpcOutcome::Models(Box::new(
            ModelsOutcome::from_records(vec![model.clone()], temp.path()).unwrap(),
        ))
        .into_value()
        .unwrap();
        let recovery_token = models["models"]["llm/acme/model"]["artifact"]["recovery"]
            ["recoveryToken"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(DownloadRecoveryToken::parse(&recovery_token).is_some());
        assert_eq!(
            models,
            json!({
                "success": true,
                "models": {
                    "llm/acme/model": {
                        "id": "llm/acme/model",
                        "modelDir": model_dir.display().to_string(),
                        "displayName": "Model",
                        "modelType": "llm",
                        "inputModalities": ["text"],
                        "outputModalities": ["text"],
                        "adapter": false,
                        "format": "gguf",
                        "quantization": "Q4_K_M",
                        "sizeBytes": 4096,
                        "displayDate": "2026-09-02",
                        "dependencyCount": 1,
                        "relatedAvailable": true,
                        "artifact": {
                            "state": "partial",
                            "downloadProgressFraction": 0.42,
                            "downloadedBytes": 1720,
                            "reasons": ["part_file_present", "expected_files_missing"],
                            "recovery": {
                                "recoveryToken": recovery_token,
                                "repoId": "acme/model",
                                "selectedArtifactId": "acme/model::Q4_K_M",
                                "selectedArtifactFiles": ["weights-1.gguf", "weights-2.gguf"],
                                "selectedArtifactQuant": "Q4_K_M"
                            }
                        },
                        "integrity": {
                            "state": "duplicate",
                            "count": 2,
                            "otherModelIds": ["llm/acme/model-copy"]
                        }
                    }
                },
                "unavailable_records": []
            })
        );
        let repeated =
            ModelsOutcome::from_records(vec![model.clone(), model], temp.path()).unwrap();
        assert_eq!(repeated.models.len(), 1);
        assert_eq!(
            repeated.unavailable_records,
            vec![UnavailableCatalogRecord {
                model_id: "llm/acme/model".into(),
                reason: "Invalid model catalog record llm/acme/model: the catalog contains this ID more than once".into(),
                code: None,
                recovery: None,
            }]
        );

        let refreshed = RpcOutcome::ModelIndexRefresh(ModelIndexRefreshOutcome::new(48))
            .into_value()
            .unwrap();
        assert_eq!(refreshed, json!({"success": true, "indexed_count": 48}));
    }

    #[test]
    fn a_model_whose_files_are_missing_is_listed_with_the_reason() {
        let metadata = json!({
            "dependency_bindings": [],
            "download_incomplete": false,
            "download_has_part_files": false,
            "download_missing_expected_files": 0,
            "download_progress": null
        });
        let mut missing = metadata.clone();
        missing["validation_state"] = json!("invalid");
        missing["validation_errors"] = json!([{
            "code": "model_files_missing", "message": "its folder is not there", "path": "x",
        }]);
        let outcome = strict(
            models_outcome(vec![
                catalog_record("llm/acme/here", metadata),
                catalog_record("llm/acme/gone", missing),
            ])
            .unwrap(),
        )
        .unwrap();
        let models = serde_json::to_value(outcome).unwrap()["models"].clone();
        assert_eq!(
            models["llm/acme/gone"]["filesMissing"],
            "its folder is not there"
        );
        assert!(models["llm/acme/here"].get("filesMissing").is_none());
    }

    #[test]
    fn catalog_related_availability_preserves_core_optional_boolean() {
        let valid_metadata = json!({
            "dependency_bindings": [],
            "download_incomplete": false,
            "download_has_part_files": false,
            "download_missing_expected_files": 0,
            "download_progress": null
        });
        for (flag, expected) in [
            (None, false),
            (Some(Value::Null), false),
            (Some(json!(false)), false),
            (Some(json!(true)), true),
        ] {
            let mut metadata = valid_metadata.clone();
            if let Some(flag) = flag {
                metadata["related_available"] = flag;
            }
            let outcome = models_outcome(vec![catalog_record("llm/acme/model", metadata)]).unwrap();
            assert_eq!(
                serde_json::to_value(outcome).unwrap()["models"]["llm/acme/model"]
                    ["relatedAvailable"],
                expected
            );
        }
        let mut invalid_metadata = valid_metadata;
        invalid_metadata["related_available"] = json!("yes");
        let error = models_outcome(vec![catalog_record("llm/acme/model", invalid_metadata)])
            .err()
            .expect("malformed related availability must be rejected");
        assert!(matches!(
            error,
            PumasError::Other(message)
                if message == "Invalid model catalog record llm/acme/model: related availability is not boolean"
        ));
    }

    #[test]
    fn a_retained_publication_is_reported_with_its_diagnosis_and_repair() {
        let metadata = json!({
            "dependency_bindings": null,
            "download_incomplete": false,
            "download_has_part_files": false,
            "download_missing_expected_files": 0,
            "download_progress": null,
            "validation_errors": [{
                "code": "import_publication_finalization_pending",
                "message": "The copied publication is Ready on disk, but its final index commit was never acknowledged",
                "path": "/models/audio/acme/retained"
            }]
        });
        let outcome = ModelsOutcome::from_records(
            vec![catalog_record("audio/acme/retained", metadata)],
            Path::new("/models"),
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(&outcome).unwrap()["unavailable_records"],
            json!([{
                "model_id": "audio/acme/retained",
                "reason": "The copied publication is Ready on disk, but its final index commit was never acknowledged",
                "code": "import_publication_finalization_pending",
                "recovery": "finish_retained_import"
            }])
        );
    }

    #[test]
    fn one_malformed_record_is_reported_without_hiding_the_rest_of_the_catalog() {
        let valid_metadata = json!({
            "dependency_bindings": [],
            "download_incomplete": false,
            "download_has_part_files": false,
            "download_missing_expected_files": 0,
            "download_progress": null
        });
        let mut malformed = valid_metadata.clone();
        malformed["dependency_bindings"] = Value::Null;
        let records = vec![
            catalog_record("llm/acme/first", valid_metadata.clone()),
            catalog_record("audio/acme/malformed", malformed),
            catalog_record("llm/acme/second", valid_metadata),
        ];
        let outcome = ModelsOutcome::from_records(records.clone(), Path::new("/models")).unwrap();
        let value = serde_json::to_value(&outcome).unwrap();
        assert_eq!(
            value["models"]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            ["llm/acme/first", "llm/acme/second"]
        );
        assert_eq!(
            value["unavailable_records"],
            json!([{
                "model_id": "audio/acme/malformed",
                "reason": "Invalid model catalog record audio/acme/malformed: dependency_bindings is missing or not an array"
            }])
        );

        let search = CatalogSearchOutcome::from_search(
            pumas_library::index::SearchResult {
                total_count: records.len(),
                models: records,
                query_time_ms: 0.5,
                query: "acme".into(),
            },
            Path::new("/models"),
        )
        .unwrap();
        let value = serde_json::to_value(search).unwrap();
        assert_eq!(
            value["models"]
                .as_array()
                .unwrap()
                .iter()
                .map(|model| model["id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["llm/acme/first", "llm/acme/second"]
        );
        assert_eq!(
            value["unavailable_records"][0]["model_id"],
            "audio/acme/malformed"
        );
        assert_eq!(value["total_count"], 3);
    }

    #[test]
    fn model_catalog_projection_rejects_malformed_or_inconsistent_records() {
        let valid_metadata = json!({
            "dependency_bindings": [],
            "download_incomplete": false,
            "download_has_part_files": false,
            "download_missing_expected_files": 0,
            "download_progress": null
        });
        let mut invalid_records = vec![catalog_record("llm/acme/non-object", json!(null))];

        for (suffix, field, value) in [
            ("missing-state", "download_incomplete", None),
            ("wrong-state", "download_incomplete", Some(json!("false"))),
            (
                "unsafe-size",
                "size_bytes",
                Some(json!(9_007_199_254_740_992_u64)),
            ),
            (
                "wrong-bindings",
                "dependency_bindings",
                Some(json!(["bad"])),
            ),
        ] {
            let mut metadata = valid_metadata.clone();
            match value {
                Some(value) => metadata[field] = value,
                None => {
                    metadata.as_object_mut().unwrap().remove(field);
                }
            }
            invalid_records.push(catalog_record(&format!("llm/acme/{suffix}"), metadata));
        }

        for (suffix, metadata) in [
            (
                "partial-no-reason",
                json!({
                    "dependency_bindings": [],
                    "download_incomplete": true,
                    "download_has_part_files": false,
                    "download_missing_expected_files": 0,
                    "download_progress": 0.5
                }),
            ),
            (
                "partial-complete-progress",
                json!({
                    "dependency_bindings": [],
                    "download_incomplete": true,
                    "download_has_part_files": true,
                    "download_missing_expected_files": 0,
                    "download_progress": 1.0
                }),
            ),
            (
                "progress-out-of-range",
                json!({
                    "dependency_bindings": [],
                    "download_incomplete": true,
                    "download_has_part_files": true,
                    "download_missing_expected_files": 0,
                    "download_progress": 1.1
                }),
            ),
            (
                "malformed-selected-files",
                json!({
                    "dependency_bindings": [],
                    "download_incomplete": true,
                    "download_has_part_files": true,
                    "download_missing_expected_files": 0,
                    "download_progress": 0.5,
                    "repo_id": "acme/model",
                    "selected_artifact_files": ["model.gguf", 7]
                }),
            ),
            (
                "partial-unsafe-downloaded-bytes",
                json!({
                    "dependency_bindings": [],
                    "download_incomplete": true,
                    "download_has_part_files": true,
                    "download_missing_expected_files": 0,
                    "download_progress": null,
                    "downloaded_size_bytes": 9_007_199_254_740_992_u64
                }),
            ),
            (
                "partial-wrong-downloaded-bytes",
                json!({
                    "dependency_bindings": [],
                    "download_incomplete": true,
                    "download_has_part_files": true,
                    "download_missing_expected_files": 0,
                    "download_progress": null,
                    "downloaded_size_bytes": "5"
                }),
            ),
            (
                "unsafe-selected-file",
                json!({
                    "dependency_bindings": [],
                    "download_incomplete": true,
                    "download_has_part_files": true,
                    "download_missing_expected_files": 0,
                    "download_progress": 0.5,
                    "repo_id": "acme/model",
                    "selected_artifact_files": ["../model.gguf"]
                }),
            ),
            (
                "invalid-integrity",
                json!({
                    "dependency_bindings": [],
                    "download_incomplete": false,
                    "download_has_part_files": false,
                    "download_missing_expected_files": 0,
                    "download_progress": null,
                    "integrity_issue_duplicate_repo_id": true,
                    "integrity_issue_duplicate_repo_id_count": 1,
                    "integrity_issue_duplicate_repo_id_others": []
                }),
            ),
        ] {
            invalid_records.push(catalog_record(&format!("llm/acme/{suffix}"), metadata));
        }

        for record in invalid_records {
            assert!(
                managed_models_outcome(vec![record]).is_err(),
                "invalid catalog record must be left out with its reason"
            );
        }
    }

    /// A partial download reports the bytes it has on disk whether or not its
    /// total is known; a record without the count leaves it out.
    #[test]
    fn model_catalog_reports_partial_bytes_with_or_without_a_known_total() {
        let partial = |id: &str, progress: Value, bytes: Option<u64>| {
            let mut metadata = json!({
                "dependency_bindings": [],
                "download_incomplete": true,
                "download_has_part_files": true,
                "download_missing_expected_files": 0,
                "download_progress": progress
            });
            if let Some(bytes) = bytes {
                metadata["downloaded_size_bytes"] = bytes.into();
            }
            catalog_record(id, metadata)
        };
        let outcome = managed_models_outcome(vec![
            partial("llm/acme/known-total", json!(0.25), Some(1024)),
            partial("llm/acme/unknown-total", Value::Null, Some(4_000_000_000)),
            partial("llm/acme/nothing-known", Value::Null, None),
        ])
        .unwrap();
        let value = RpcOutcome::Models(Box::new(outcome)).into_value().unwrap();
        let artifact = |id: &str| value["models"][id]["artifact"].clone();

        assert_eq!(
            artifact("llm/acme/known-total")["downloadProgressFraction"],
            0.25
        );
        assert_eq!(artifact("llm/acme/known-total")["downloadedBytes"], 1024);
        assert!(artifact("llm/acme/unknown-total")
            .get("downloadProgressFraction")
            .is_none());
        assert_eq!(
            artifact("llm/acme/unknown-total")["downloadedBytes"],
            4_000_000_000_u64
        );
        let nothing = artifact("llm/acme/nothing-known");
        assert_eq!(nothing["state"], "partial");
        assert!(nothing.get("downloadProgressFraction").is_none());
        assert!(nothing.get("downloadedBytes").is_none());
    }

    #[test]
    fn model_catalog_keeps_complete_variant_ready_when_another_quant_is_partial() {
        // This is the metadata shape produced by ModelLibrary when the selected
        // Q4 artifact is partial but a complete Q5 GGUF remains displayable.
        let model_id = "vlm/test/mixed-gguf-partial";
        let metadata = json!({
            "dependency_bindings": [],
            "primary_format": "gguf",
            "quantization": "Q5_K_M",
            "download_incomplete": false,
            "download_has_part_files": true,
            "download_missing_expected_files": 1,
            "download_progress": null,
            "repo_id": "owner/model",
            "selected_artifact_id": "owner/model::Q4_K_M",
            "selected_artifact_files": ["model-Q4_K_M.gguf"],
            "selected_artifact_quant": "Q4_K_M"
        });
        let mut record = catalog_record(model_id, metadata.clone());
        record.model_type = "vlm".to_string();

        let value = RpcOutcome::Models(Box::new(models_outcome(vec![record]).unwrap()))
            .into_value()
            .unwrap();

        assert_eq!(
            value["models"][model_id]["artifact"],
            json!({"state": "complete"})
        );
        assert_eq!(value["models"][model_id]["quantization"], "Q5_K_M");

        // Complete rows do not own a recovery action. Legacy subordinate
        // selection data therefore cannot invalidate an otherwise ready row.
        let legacy_model_id = "vlm/test/mixed-gguf-legacy-selection";
        let mut legacy_metadata = metadata;
        legacy_metadata["repo_id"] = json!(7);
        legacy_metadata["selected_artifact_files"] = json!(["../model-Q4_K_M.gguf"]);
        let mut legacy_record = catalog_record(legacy_model_id, legacy_metadata.clone());
        legacy_record.model_type = "vlm".to_string();
        let legacy_value =
            RpcOutcome::Models(Box::new(models_outcome(vec![legacy_record]).unwrap()))
                .into_value()
                .unwrap();
        assert_eq!(
            legacy_value["models"][legacy_model_id]["artifact"],
            json!({"state": "complete"})
        );

        // The same malformed recovery data remains invalid when the row is
        // genuinely partial and recovery becomes part of its closed state.
        legacy_metadata["download_incomplete"] = json!(true);
        assert!(managed_models_outcome(vec![catalog_record(
            "vlm/test/partial-malformed-recovery",
            legacy_metadata,
        )])
        .is_err());
    }

    #[test]
    fn model_catalog_explains_partial_rows_it_cannot_resume() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().join("library");
        let outside = temp.path().join("outside/llm/acme/model");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let mut record = catalog_record(
            "llm/acme/model",
            json!({
                "dependency_bindings": [],
                "download_incomplete": true,
                "download_has_part_files": true,
                "download_missing_expected_files": 1,
                "download_progress": 0.5,
                "repo_id": "acme/model",
                "selected_artifact_files": ["weights.gguf"]
            }),
        );
        record.path = outside.display().to_string();

        let value = RpcOutcome::Models(Box::new(
            ModelsOutcome::from_records(vec![record], &root).unwrap(),
        ))
        .into_value()
        .unwrap();
        assert_eq!(
            value["models"]["llm/acme/model"]["artifact"],
            json!({
                "state": "partial",
                "downloadProgressFraction": 0.5,
                "reasons": ["part_file_present", "expected_files_missing"],
                "recoveryUnavailable": {
                    "reasonCode": "destination_not_managed",
                    "message": DownloadRecoveryUnavailable::DestinationNotManaged.message(),
                    "actions": ["retry"]
                }
            })
        );

        let managed_dir = root.join("llm/acme/no-provenance");
        std::fs::create_dir_all(&managed_dir).unwrap();
        let mut no_provenance = catalog_record(
            "llm/acme/no-provenance",
            json!({
                "dependency_bindings": [],
                "download_incomplete": true,
                "download_has_part_files": true,
                "download_missing_expected_files": 1,
                "download_progress": 0.5,
                "selected_artifact_id": "acme/model::Q4",
                "selected_artifact_files": ["weights.gguf"]
            }),
        );
        no_provenance.path = std::fs::canonicalize(&managed_dir)
            .unwrap()
            .display()
            .to_string();
        let value = RpcOutcome::Models(Box::new(
            ModelsOutcome::from_records(vec![no_provenance], &root).unwrap(),
        ))
        .into_value()
        .unwrap();
        assert_eq!(
            value["models"]["llm/acme/no-provenance"]["artifact"],
            json!({
                "state": "partial",
                "downloadProgressFraction": 0.5,
                "reasons": ["part_file_present", "expected_files_missing"],
                "recoveryUnavailable": {
                    "reasonCode": "source_not_recorded",
                    "message": DownloadRecoveryUnavailable::SourceNotRecorded.message(),
                    "actions": ["remove"]
                }
            })
        );
    }

    /// A partial download pinned to a commit whose tracked download record
    /// is gone gets a ticket bound to that commit.
    #[test]
    fn model_catalog_offers_recovery_for_a_pinned_partial_without_a_tracked_download() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().join("library");
        let id = "vlm/acme/example__q4_k__revision_8da1bfa3";
        let model_dir = root.join(id);
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("LICENSE"), b"license").unwrap();
        std::fs::write(model_dir.join("README.md"), b"readme").unwrap();
        let mut record = catalog_record(
            id,
            json!({
                "dependency_bindings": [],
                "download_incomplete": true,
                "download_has_part_files": false,
                "download_missing_expected_files": 1,
                "download_progress": null,
                "repo_id": "Acme/Example-Chat-GGUF",
                "upstream_revision": "8da1bfa3bfd1a7c5f2533f4b758f2400047d980c",
                "expected_files": [
                    "LICENSE", "README.md", "Example-Chat-Q4_K.gguf"
                ],
                "selected_artifact_id": "example__q4_k__revision_8da1bfa3",
                "selected_artifact_files": [
                    "Example-Chat-Q4_K.gguf", "LICENSE", "README.md"
                ],
                "selected_artifact_quant": "q4_k",
                "files": null,
                "import_state": null,
                "validation_state": null
            }),
        );
        record.path = std::fs::canonicalize(&model_dir)
            .unwrap()
            .display()
            .to_string();
        let value = RpcOutcome::Models(Box::new(
            ModelsOutcome::from_records(vec![record], &root).unwrap(),
        ))
        .into_value()
        .unwrap();
        let artifact = &value["models"][id]["artifact"];
        assert_eq!(artifact["state"], "partial", "{value}");
        assert_eq!(artifact["reasons"], json!(["expected_files_missing"]));
        assert!(artifact.get("recoveryUnavailable").is_none());
        assert_eq!(artifact["recovery"]["repoId"], "Acme/Example-Chat-GGUF");
        assert!(DownloadRecoveryToken::parse(
            artifact["recovery"]["recoveryToken"].as_str().unwrap()
        )
        .is_some());
    }

    #[test]
    fn model_catalog_projection_rejects_oversized_record_fields_and_lists() {
        let complete = json!({
            "dependency_bindings": [],
            "download_incomplete": false,
            "download_has_part_files": false,
            "download_missing_expected_files": 0,
            "download_progress": null
        });
        let partial = json!({
            "dependency_bindings": [],
            "download_incomplete": true,
            "download_has_part_files": true,
            "download_missing_expected_files": 0,
            "download_progress": 0.5
        });
        let oversized = "x".repeat(MAX_IDENTIFIER_BYTES + 1);

        let oversized_id = catalog_record(&oversized, complete.clone());
        let mut oversized_path = catalog_record("llm/acme/path", complete.clone());
        oversized_path.path = oversized.clone();
        let mut oversized_display = catalog_record("llm/acme/display", complete.clone());
        oversized_display.official_name = oversized.clone();
        let mut oversized_type = catalog_record("llm/acme/type", complete.clone());
        oversized_type.model_type = oversized.clone();

        let mut oversized_optional = partial.clone();
        oversized_optional["repo_id"] = json!(oversized.clone());

        let mut too_many_files = partial.clone();
        too_many_files["repo_id"] = json!("acme/model");
        too_many_files["selected_artifact_files"] = Value::Array(
            (0..=MAX_COLLECTION_ITEMS)
                .map(|index| json!(format!("file-{index}.gguf")))
                .collect(),
        );

        let mut oversized_file = partial;
        oversized_file["repo_id"] = json!("acme/model");
        oversized_file["selected_artifact_files"] = json!([oversized.clone()]);

        let mut too_many_bindings = complete.clone();
        too_many_bindings["dependency_bindings"] =
            Value::Array((0..=MAX_COLLECTION_ITEMS).map(|_| json!({})).collect());

        for record in [
            oversized_id,
            oversized_path,
            oversized_display,
            oversized_type,
            catalog_record("llm/acme/optional", oversized_optional),
            catalog_record("llm/acme/files", too_many_files),
            catalog_record("llm/acme/file", oversized_file),
            catalog_record("llm/acme/bindings", too_many_bindings),
        ] {
            assert!(managed_models_outcome(vec![record]).is_err());
        }
    }

    #[test]
    fn model_catalog_recovery_repo_id_requires_exact_owner_and_name() {
        let base = json!({
            "dependency_bindings": [],
            "download_incomplete": true,
            "download_has_part_files": true,
            "download_missing_expected_files": 0,
            "download_progress": 0.5
        });

        for (index, repo_id) in [
            "owner",
            "/name",
            "owner/",
            "owner/name/extra",
            "owner/bad name",
            "owner/..",
            ".owner/name",
            "owner/name.",
            "owner/name--variant",
            "owner/name..variant",
            "owner/name.git",
            "owner/na!me",
        ]
        .into_iter()
        .enumerate()
        {
            let mut metadata = base.clone();
            metadata["repo_id"] = json!(repo_id);
            assert!(managed_models_outcome(vec![catalog_record(
                &format!("llm/acme/invalid-repo-{index}"),
                metadata,
            )])
            .is_err());
        }

        let mut oversized_repo = base.clone();
        oversized_repo["repo_id"] = json!(format!("a/{}", "b".repeat(95)));
        assert!(managed_models_outcome(vec![catalog_record(
            "llm/acme/oversized-repo",
            oversized_repo,
        )])
        .is_err());

        let mut valid = base;
        valid["repo_id"] = json!("Owner_1/model.name-2");
        assert!(
            managed_models_outcome(vec![catalog_record("llm/acme/valid-repo", valid,)]).is_ok()
        );
    }

    #[test]
    fn model_catalog_recovery_paths_are_platform_neutral() {
        let base = json!({
            "dependency_bindings": [],
            "download_incomplete": true,
            "download_has_part_files": true,
            "download_missing_expected_files": 0,
            "download_progress": 0.5,
            "repo_id": "owner/name"
        });

        for (index, path) in [
            r"C:\models\file.gguf",
            r"..\file.gguf",
            r"\\server\share\file.gguf",
            "C:/models/file.gguf",
            "folder//file.gguf",
            "folder/./file.gguf",
            "folder/CON.gguf",
            "folder/file.gguf.",
            "folder/file?.gguf",
        ]
        .into_iter()
        .enumerate()
        {
            let mut metadata = base.clone();
            metadata["selected_artifact_files"] = json!([path]);
            assert!(
                managed_models_outcome(vec![catalog_record(
                    &format!("llm/acme/invalid-path-{index}"),
                    metadata,
                )])
                .is_err(),
                "path must be rejected on every host: {path:?}"
            );
        }

        let mut oversized_component = base.clone();
        oversized_component["selected_artifact_files"] = json!(["a".repeat(256)]);
        assert!(managed_models_outcome(vec![catalog_record(
            "llm/acme/oversized-path-component",
            oversized_component,
        )])
        .is_err());

        let mut valid = base;
        valid["selected_artifact_files"] = json!(["weights/model.gguf"]);
        assert!(managed_models_outcome(vec![catalog_record("llm/acme/valid-path", valid)]).is_ok());
    }

    #[test]
    fn model_catalog_serialization_is_stable_and_omits_open_core_fields() {
        let metadata = json!({
            "dependency_bindings": [],
            "download_incomplete": false,
            "download_has_part_files": false,
            "download_missing_expected_files": 0,
            "download_progress": null,
            "unconsumed_open_value": {"must": "not leak"}
        });
        let first = catalog_record("llm/acme/a", metadata.clone());
        let second = catalog_record("llm/acme/b", metadata);

        let forward =
            serde_json::to_vec(&models_outcome(vec![first.clone(), second.clone()]).unwrap())
                .unwrap();
        let reverse = serde_json::to_vec(&models_outcome(vec![second, first]).unwrap()).unwrap();

        assert_eq!(forward, reverse);
        let encoded = String::from_utf8(forward).unwrap();
        for omitted in [
            "metadata",
            "hashes",
            "tags",
            "updatedAt",
            "unconsumed_open_value",
        ] {
            assert!(!encoded.contains(omitted));
        }
    }

    #[test]
    fn model_index_refresh_count_is_checked_to_u32() {
        assert!(ModelIndexRefreshOutcome::try_from(48_usize).is_ok());
        if usize::BITS > u32::BITS {
            assert!(ModelIndexRefreshOutcome::try_from(usize::MAX).is_err());
        }
    }

    #[test]
    fn intent_methods_decode_as_closed_typed_commands() {
        let requirement = json!({
            "selector": {"kind": "upstream_repository", "repository_id": "owner/model"},
            "artifact": {},
            "acquisition_policy": "local_only"
        });
        let reference = json!({
            "consumer_key": "desktop.test",
            "declaration_id": "a".repeat(64),
            "generation": "00000000-0000-4000-8000-000000000001"
        });
        let cases = [
            (
                "intent_query_models",
                json!({"requirement": requirement.clone()}),
            ),
            (
                "intent_get_model",
                json!({"requirement": requirement.clone()}),
            ),
            (
                "intent_get_model_status",
                json!({"requirement": requirement.clone()}),
            ),
            (
                "intent_ensure_model",
                json!({"request": {"consumer_key": "desktop.test", "requirement": requirement}}),
            ),
            (
                "intent_release_model",
                json!({"reference": reference.clone()}),
            ),
            ("intent_get_ensure_status", json!({"reference": reference})),
            ("intent_list_declarations", json!({})),
        ];

        for (method, params) in cases {
            let body = serde_json::to_vec(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": method,
                "params": params,
            }))
            .unwrap();
            let admitted = AdmittedRpcRequest::decode(&body).unwrap();
            assert_eq!(admitted.command.method(), method);
            assert!(!matches!(admitted.command, RpcCommand::Legacy { .. }));
        }
    }

    #[test]
    fn intent_methods_require_their_named_parameter_envelopes() {
        for method in [
            "intent_query_models",
            "intent_get_model",
            "intent_get_model_status",
            "intent_ensure_model",
            "intent_release_model",
            "intent_get_ensure_status",
        ] {
            let Err(error) = parse_command(method, Some(&json!({}))) else {
                panic!("{method} accepted an empty parameter object");
            };
            assert_invalid_params(&error);
        }
        let Err(error) = parse_command(
            "intent_list_declarations",
            Some(&json!({"unexpected": true})),
        ) else {
            panic!("intent_list_declarations accepted unknown parameters");
        };
        assert_invalid_params(&error);
    }

    #[test]
    fn intent_admission_rejects_unknown_nested_fields() {
        let requirement_with_typo = json!({
            "selector": {"kind": "upstream_repository", "repository_id": "owner/model"},
            "artifact": {"quantisation": "q4"},
            "acquisition_policy": "local_only"
        });
        let Err(error) = parse_command(
            "intent_query_models",
            Some(&json!({"requirement": requirement_with_typo})),
        ) else {
            panic!("unknown nested artifact field was accepted");
        };
        assert_invalid_params(&error);

        let Err(error) = parse_command(
            "intent_release_model",
            Some(&json!({
                "reference": {
                    "consumer_key": "desktop.test",
                    "declaration_id": "a".repeat(64),
                    "generation": "00000000-0000-4000-8000-000000000001",
                    "generaton": "typo"
                }
            })),
        ) else {
            panic!("unknown nested reference field was accepted");
        };
        assert_invalid_params(&error);
    }

    #[test]
    fn intent_admission_keeps_known_semantic_errors_for_the_domain() {
        let requirement = json!({
            "selector": {"kind": "upstream_repository", "repository_id": ""},
            "artifact": {"quantization": ""},
            "acquisition_policy": "local_only"
        });
        let command = parse_command(
            "intent_query_models",
            Some(&json!({"requirement": requirement})),
        )
        .expect("known fields must reach native semantic validation");
        assert!(matches!(command, RpcCommand::IntentQueryModels { .. }));
    }

    #[test]
    fn intent_outcomes_serialize_without_the_legacy_wrapper() {
        let outcome = RpcOutcome::IntentReleaseModel(ReleaseModelOutcome::AlreadyAbsent {
            reference: ModelEnsureRef {
                consumer_key: "desktop.test".into(),
                declaration_id: "a".repeat(64),
                generation: "00000000-0000-4000-8000-000000000001".into(),
            },
        });
        assert!(!outcome.uses_response_wrapper());
        assert_eq!(outcome.into_value().unwrap()["outcome"], "already_absent");
    }
}
