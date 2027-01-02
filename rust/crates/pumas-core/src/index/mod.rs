//! SQLite model index with FTS5 full-text search.
//!
//! This module provides:
//! - Model metadata storage in SQLite
//! - FTS5 full-text search capabilities
//! - Query building and search execution

mod fts5;
mod model_index;
mod query;
mod savepoint;

pub use fts5::{FTS5Config, FTS5Manager};
pub(crate) use model_index::found_index;
pub(crate) use model_index::{
    classify_package_facts_cache_record, same_files, same_model, ProjectionCommit,
    AUTOMATIC_BINDING_ACTOR,
};
pub(crate) use model_index::{
    is_volume_index, located_path, portable_metadata, volume_index_problem, HomeVolumes, ModelHome,
    ModelRecords, VolumeIndex,
};
pub(crate) use model_index::{
    BoundTarget, BoundUpstream, IntentDeclarationRecord, IntentDeclarationRelease,
    IntentDeletionClaimResult,
};
pub use model_index::{
    DependencyBindingHistoryRecord, DependencyProfileRecord, ForeignKeyViolation, IndexSpace,
    IndexTableSpace, ModelDependencyBindingRecord, ModelIndex, ModelPackageFactsCacheRecord,
    ModelPackageFactsCacheRowState, ModelPackageFactsCacheScope, ModelRecord, ModelTypeArchRule,
    ModelTypeConfigRule, SearchResult, TaskSignatureMapping,
};
pub use query::{build_fts5_query, escape_fts5_term};
