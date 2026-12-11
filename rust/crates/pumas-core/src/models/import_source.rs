//! Reverse identification of local model files and the import plan built on it.
//!
//! A local import is a download whose bytes are already on disk. These types
//! carry the backend's answer to "which repository, revision and files did
//! these bytes come from" and the download a user would have made to get
//! them. Frontends render them; they never compute them.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Outcome of a reverse search from local files to their source repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum SourceIdentificationStatus {
    /// Every local weight file equals a published file of one repository at
    /// a resolved revision (SHA-256). Strongest evidence selects one source.
    Confirmed,
    /// Several repositories publish the same bytes and no stronger evidence
    /// chooses between them. Any of them is byte-exact; the caller chooses.
    Ambiguous,
    /// Only weaker evidence (names, partial or truncated files) points at a
    /// repository. Never applied without the caller's confirmation.
    NeedsConfirmation,
    /// No candidate repository publishes these bytes.
    Unidentified,
    /// The reverse search could not run (offline, Hub errors). The import
    /// keeps `pending_online_lookup` until it can.
    Unavailable,
}

/// Where a candidate repository came from. Ordered from strongest to weakest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum SourceCandidateOrigin {
    /// The caller named the repository.
    Claimed,
    /// A GGUF file names the repository it was published from
    /// (`general.repo_url`, `general.source.*`).
    EmbeddedRepoUrl,
    /// A GGUF file names the repository it was converted from
    /// (`general.base_model.*`), or a quantized sibling of that repository.
    EmbeddedBaseModel,
    /// Hugging Face search by an original file name or embedded model name.
    Search,
}

/// How well a candidate repository's published files match the local files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum SourceMatchKind {
    /// Every local weight file equals a published LFS file by SHA-256.
    AllFilesMatch,
    /// Some local weight files equal published files; others are truncated
    /// copies of published files with the same name.
    Truncated,
    /// Some, but not all, local weight files equal published files.
    SomeFilesMatch,
    /// Only file names correspond; the bytes differ or were not compared.
    NameOnly,
    /// Nothing corresponds.
    NoMatch,
    /// The candidate could not be checked; see its reasons.
    Unchecked,
}

/// One local file considered by the reverse search.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct LocalSourceFile {
    pub path: String,
    /// The file name it was published or copied under. For library records
    /// this is the recorded original name, not the library's renamed file.
    pub original_name: String,
    pub size: u64,
    /// Computed only when a candidate publishes a file of the same size.
    #[serde(default)]
    pub sha256: Option<String>,
    /// Whether the file is weight data. Only weight files decide a match;
    /// configs and tokenizers come from the repository.
    pub weight: bool,
}

/// A local file that equals a published repository file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct SourceFileMatch {
    pub local_path: String,
    pub repo_path: String,
    pub size: u64,
    /// SHA-256 of the bytes. For an LFS file it is the published digest; for
    /// a file published outside LFS it is computed from the local bytes after
    /// they matched the published Git blob id.
    pub sha256: String,
    /// Published Git blob id that matched, for files published outside LFS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_oid: Option<String>,
}

/// A local file that is a shorter copy of a published file of the same name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct SourceFileShortfall {
    pub local_path: String,
    pub repo_path: String,
    pub local_size: u64,
    pub published_size: u64,
}

/// One repository considered as the source of the local files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct SourceCandidate {
    pub repo_id: String,
    /// Immutable commit the comparison was made against.
    #[serde(default)]
    pub revision: Option<String>,
    pub origins: Vec<SourceCandidateOrigin>,
    pub match_kind: SourceMatchKind,
    #[serde(default)]
    pub matched_files: Vec<SourceFileMatch>,
    #[serde(default)]
    pub truncated_files: Vec<SourceFileShortfall>,
    /// Local weight files this repository does not publish.
    #[serde(default)]
    pub unmatched_files: Vec<String>,
    /// Always true unless this candidate is the confirmed source.
    pub requires_confirmation: bool,
    #[serde(default)]
    pub reasons: Vec<String>,
}

/// The backend's answer to "where did these files come from".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct SourceIdentification {
    pub status: SourceIdentificationStatus,
    /// The confirmed source. Present only when `status` is `confirmed`.
    #[serde(default)]
    pub source: Option<SourceCandidate>,
    /// Every candidate considered, strongest first.
    #[serde(default)]
    pub candidates: Vec<SourceCandidate>,
    pub local_files: Vec<LocalSourceFile>,
    /// GGUF `general.*` keys that named candidates.
    #[serde(default)]
    pub embedded_metadata: BTreeMap<String, String>,
    #[serde(default)]
    pub reasons: Vec<String>,
    /// A search or a candidate check failed for a transient reason, so a
    /// negative or weak answer may change once the Hub is reachable again.
    #[serde(default)]
    pub incomplete: bool,
}

/// State of one file of the planned package relative to the local files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum PlannedPackageFileState {
    /// Local bytes equal the published file; they are ingested, not fetched.
    Local,
    /// A local file is a truncated copy; the file is fetched.
    Truncated,
    /// No local copy; the file is fetched.
    Missing,
}

/// How a local copy of a package file was verified against the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum PlannedFileVerification {
    /// SHA-256 equals the published LFS digest.
    LfsSha256,
    /// Size and Git blob id equal the published ones (files outside LFS).
    GitBlobOid,
}

/// One file of the package a download of the confirmed source selects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct PlannedPackageFile {
    pub repo_path: String,
    #[serde(default)]
    pub size: Option<u64>,
    /// Published SHA-256 for LFS files; for a verified local copy of a file
    /// published outside LFS, the SHA-256 of those (identical) bytes.
    #[serde(default)]
    pub sha256: Option<String>,
    pub state: PlannedPackageFileState,
    #[serde(default)]
    pub local_path: Option<String>,
    /// How the local copy was verified, when `state` is `local`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<PlannedFileVerification>,
    /// Bytes of this file on disk the import reuses: the whole file when
    /// `local`, the prefix it resumes from when `truncated`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reused_bytes: Option<u64>,
    /// Bytes the import fetches for this file: the rest of a `truncated`
    /// file, the whole of a `missing` one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetch_bytes: Option<u64>,
}

/// The download a user would have made to obtain the local files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ImportPackagePlan {
    pub repo_id: String,
    pub revision: String,
    /// Exact files the download request names.
    pub requested_files: Vec<String>,
    pub model_id: String,
    pub selected_artifact_id: String,
    pub model_type: String,
    #[serde(default)]
    pub pipeline_tag: Option<String>,
    pub destination: String,
    pub files: Vec<PlannedPackageFile>,
    /// Files that must be fetched (missing companions, truncated files).
    pub missing_files: Vec<String>,
    /// Bytes to fetch, when every missing file's size is published.
    #[serde(default)]
    pub missing_bytes: Option<u64>,
    /// The model this plan produces already exists in the library.
    #[serde(default)]
    pub existing_model_id: Option<String>,
}

/// How a planned import will be ingested.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum ImportIngestMode {
    /// Through the download pipeline at the confirmed source's revision.
    /// Requires consent when `missing_files` is not empty.
    Download,
    /// A copied import without a confirmed source; the record keeps
    /// `pending_online_lookup` until it is identified.
    Copy,
}

/// Backend plan for importing one local path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ModelImportPlan {
    pub path: String,
    pub identification: SourceIdentification,
    #[serde(default)]
    pub package: Option<ImportPackagePlan>,
    pub ingest: ImportIngestMode,
    /// Whether ingesting requires consent to fetch `missing_files`.
    pub requires_fetch_consent: bool,
    /// Why the plan is not a download ingest, or what blocks it.
    #[serde(default)]
    pub reasons: Vec<String>,
}

/// One path to plan, with an optional caller-claimed source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ModelImportPlanItem {
    /// A file or a directory. With `paths`, the name the plan is reported under.
    pub path: String,
    #[serde(default)]
    pub repo_id: Option<String>,
    /// Loose files that form one model (a shard set). When present they are
    /// planned together instead of `path` alone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
}

/// Start ingesting a local path through the download pipeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct SourceImportRequest {
    pub path: String,
    /// The source the caller accepted from `plan_model_import`.
    pub repo_id: String,
    /// The revision the plan was made against. Refused if the source moved.
    #[serde(default)]
    pub revision: Option<String>,
    /// Consent to fetch files the local copy lacks (companions, truncated
    /// files) through download custody. Without it a plan with missing files
    /// is refused with their names.
    #[serde(default)]
    pub fetch_missing: bool,
    /// Loose files that form one model, as in [`ModelImportPlanItem::paths`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
}

/// A started source import. Completion is observed like any download.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct SourceImportStarted {
    pub path: String,
    pub download_id: String,
    pub model_id: String,
    pub repo_id: String,
    pub revision: String,
    pub ingested_files: Vec<String>,
    pub fetched_files: Vec<String>,
}

/// The answer a reverse lookup reached for one library record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum SourceLookupState {
    /// A byte-confirmed source was applied to the record.
    Applied,
    /// No candidate publishes these bytes. Not retried automatically; a
    /// manual re-identification can retry it.
    LookupNotFound,
    /// Only ambiguous or weaker matches exist; the user must choose. Never
    /// applied automatically.
    NeedsConfirmation,
}

/// Persisted outcome of a reverse lookup (`ModelMetadata::source_lookup`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct SourceLookupRecord {
    pub state: SourceLookupState,
    /// When the lookup reached this answer (RFC 3339).
    pub at: String,
    /// Why, in words.
    pub reason: String,
    /// Repositories the user can choose from (`needs_confirmation`), or the
    /// applied source (`applied`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<String>,
    /// Whether the background lookup (rather than a user request) recorded it.
    pub automatic: bool,
}

/// The lookup answer a library record holds (`ModelMetadata::source_lookup`),
/// with the record it belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct RecordedSourceLookup {
    pub model_id: String,
    pub lookup: SourceLookupRecord,
}

/// One existing record considered for re-identification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ReidentificationItem {
    pub model_id: String,
    pub identification: SourceIdentification,
    /// The lookup outcome recorded (or, in a dry run, that would be).
    /// Absent when the lookup could not run (offline): nothing is recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lookup: Option<SourceLookupRecord>,
    /// Field-level changes the confirmed source implies (`field`: [old, new]).
    #[serde(default)]
    pub changes: BTreeMap<String, [Option<String>; 2]>,
    /// Whether the changes were written (never in a dry run).
    pub applied: bool,
    #[serde(default)]
    pub reasons: Vec<String>,
}

/// Report of a re-identification pass over existing records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ReidentificationReport {
    pub dry_run: bool,
    pub items: Vec<ReidentificationItem>,
}

/// Where one record stands in the automatic background lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub enum BackgroundLookupState {
    Queued,
    Running,
    Applied,
    LookupNotFound,
    NeedsConfirmation,
    /// Offline, rate-limited or the record was busy; retried later.
    Deferred,
    /// Failed for a reason that is not transient; retried on the next pass.
    Failed,
}

/// One record's progress in the background lookup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct BackgroundLookupModel {
    pub model_id: String,
    pub state: BackgroundLookupState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// When a deferred record is retried (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_at: Option<String>,
    pub updated_at: String,
}

/// Counts per state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct BackgroundLookupCounts {
    pub queued: usize,
    pub running: usize,
    pub applied: usize,
    pub lookup_not_found: usize,
    pub needs_confirmation: usize,
    pub deferred: usize,
    pub failed: usize,
}

/// Snapshot of the automatic background source lookup.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct BackgroundLookupStatus {
    /// The background lookup runs in this instance.
    pub enabled: bool,
    /// Records looked up at once.
    pub concurrency: usize,
    pub counts: BackgroundLookupCounts,
    /// Records this instance has queued or looked up since it started.
    pub models: Vec<BackgroundLookupModel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_pass_at: Option<String>,
}
