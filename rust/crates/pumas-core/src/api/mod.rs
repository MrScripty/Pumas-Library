//! API implementation submodules.
//!
//! Each submodule contains `impl PumasApi` blocks that extend the public API
//! with domain-specific methods. The struct definitions remain in `lib.rs`.

mod builder;
pub(crate) mod card_media;
pub(crate) mod catalog;
mod companion_files;
pub use catalog::{
    CatalogOwnerCheckpoint, CatalogQueryRequest, CatalogQueryResponse, InstanceProfile,
};
mod components;
mod conversion;
mod declarations;
mod github_token;
pub use github_token::GitHubTokenStatus;
mod hf;
mod import_source;
pub(crate) mod instance_shutdown;
mod source_lookup;
#[cfg(test)]
pub(crate) use hf::tests::recovery_api_fixture as intent_acquisition_test_fixture;
pub(crate) use hf::PreparedIntentDownload;
mod links;
mod local_ollama;
mod migration;
mod models;
mod network;
mod prepared_files;
mod process;
mod reconciliation;
mod resource_responses;
#[cfg(test)]
mod resume_busy_tests;
mod runtime_profiles;
mod runtime_tasks;
#[cfg(feature = "s3")]
mod s3_inspection;
#[cfg(feature = "s3")]
mod s3_leftovers;
#[cfg(feature = "s3")]
mod s3_models;
#[cfg(feature = "s3")]
mod s3_sources;
#[cfg(test)]
mod volume_download_tests;
#[cfg(feature = "s3")]
pub use s3_inspection::{
    S3PersistedImport, S3PersistedImports, S3PersistedPhase, S3RecordedModelBinding,
    S3RecordedPublicationState,
};
#[cfg(feature = "s3")]
pub(crate) use s3_leftovers::S3Operations;
#[cfg(feature = "s3")]
pub use s3_leftovers::{
    S3DiscardOutcome, S3DiscardRefusal, S3DiscardRefusalReason, S3ImportLeftover, S3LeftoverState,
};
#[cfg(feature = "s3")]
pub use s3_sources::{
    S3KeychainStatus, S3SavedSource, S3SecretUpdate, S3SourceAddressing, S3SourceConfig,
    S3SourceCredentialMode, S3SourceSecret,
};
mod serving;
mod serving_capacity;
mod serving_plans;
mod serving_slots;
#[cfg(feature = "s3")]
pub use s3_models::{
    derived_s3_retry_policy, S3ConditionalBundleModelImportRequest,
    S3ConditionalModelImportRequest, S3ModelBundleProgress, S3ModelImportControl,
    S3ModelImportError, S3ModelImportPhase, S3ModelImportProgress, S3ModelImportRequest,
    S3PrefixModelImportRequest,
};
mod state;
mod state_hf;
mod state_process;
mod state_runtime;
mod state_runtime_profiles;
mod status_telemetry;
mod system;

pub use builder::PumasApiBuilder;
pub use card_media::CardMediaSettings;
pub use declarations::DeclarationResolution;
pub(crate) use reconciliation::{
    reconcile_on_demand, reconcile_required_model_index, start_index_upkeep,
    start_intent_reconciliation, start_model_library_watcher, ReconcileScope,
    ReconciliationCoordinator, WatcherWriteSuppressor, WATCHER_WRITE_SUPPRESSION_TTL,
};
pub(crate) use runtime_tasks::{panic_message, RuntimeTaskContext, RuntimeTasks};
pub(crate) use state::PrimaryState;

#[cfg(feature = "test-support")]
pub(crate) use reconciliation::model_library_change_callback;
