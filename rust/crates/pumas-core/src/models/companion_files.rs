//! Wire types for a model's stored companion files: its model card, license
//! and notice files, and code. Pumas stores companion code for inspection and
//! provenance only; it never executes it.

use serde::{Deserialize, Serialize};

/// What happened, or would happen, to one model in a companion backfill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CompanionBackfillOutcome {
    /// Dry run: these files would be fetched.
    Planned,
    /// The files were fetched, verified and stored.
    Fetched,
    /// Every in-scope companion file is already stored.
    UpToDate,
    /// The model cannot be backfilled; `reason` says why.
    Skipped,
    /// The backfill was attempted and failed; `message` says why.
    Failed,
}

/// Why a model was skipped or failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CompanionBackfillReason {
    /// The model has no recorded Hugging Face repository (a local import).
    NoRepoId,
    /// The model's files live outside the library.
    NotLibraryOwned,
    /// The recorded revision does not exist in the repository upstream, or
    /// the Hub reported a missing resource without saying whether the
    /// repository or the revision is gone.
    RevisionUnavailable,
    /// The model records no immutable revision, and no upstream commit that
    /// Pumas looked at publishes the size and SHA-256 of all its weights. The
    /// message says how far back it looked.
    RevisionUnbound,
    /// No weight files could be identified to scope the backfill.
    NoSelectedWeights,
    /// A download or another mutation currently holds the model directory.
    ModelBusy,
    /// The Hub could not be reached, timed out, rate-limited the request or
    /// answered with a server error. Retrying later may succeed.
    HubUnavailable,
    /// A fetched file did not match the Hub's published hash.
    IntegrityMismatch,
    /// The model metadata could not be read or written.
    MetadataUnavailable,
    /// The recorded repository was renamed or moved, and the model's identity
    /// (its pinned commit, or its weight digests) cannot be confirmed in the
    /// repository it moved to. `moved_to` names that repository. When the
    /// identity is confirmed, the backfill proceeds, `moved_to` is set, and
    /// the record follows the move: `repo_id` names the new repository and
    /// the old ID is kept in `repo_id_aliases`.
    RepositoryMoved,
    /// The recorded repository does not exist on the Hub, or it is private
    /// and not visible with the configured token.
    RepositoryNotFound,
    /// The Hub refused access: the repository is gated (its terms must be
    /// accepted first) or private, or the configured token is invalid or
    /// lacks access.
    Unauthorized,
    /// Pumas failed locally while planning or placing the files, for example
    /// because its Hub cache or the model directory could not be read or
    /// written.
    LocalFailure,
}

/// How the backfill chose the revision it fetched from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CompanionRevisionBinding {
    /// The model records this immutable commit.
    RecordedCommit,
    /// The model records no commit, and this is the newest upstream commit
    /// that publishes the stored weights, by size and SHA-256. It is an older
    /// one when the publisher has replaced the weights since.
    MatchedWeightDigest,
}

/// One companion file in a backfill plan or result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct CompanionBackfillFile {
    /// Path relative to the model directory.
    pub path: String,
    /// `model_card`, `license`, `code` or `metadata`.
    pub kind: String,
    pub size_bytes: u64,
}

/// One model's backfill result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct CompanionBackfillModelReport {
    pub model_id: String,
    pub outcome: CompanionBackfillOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<CompanionBackfillReason>,
    /// Human-readable explanation for a skip or failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
    /// The commit the files were (or would be) fetched from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision_binding: Option<CompanionRevisionBinding>,
    #[serde(default)]
    pub files: Vec<CompanionBackfillFile>,
    /// The repository's current id when the recorded one was renamed or
    /// moved upstream. Files are fetched from it only after the model's
    /// identity is confirmed there; the recorded `repo_id` is not changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved_to: Option<String>,
    /// The changes to the model's `metadata.json` that recording its
    /// companion files makes (`fetched`) or would make (`planned`, dry run).
    /// A dry run reports exactly what the real run applies, provided neither
    /// the model nor its metadata changes in between.
    #[serde(default)]
    pub metadata_changes: Vec<CompanionMetadataChange>,
    /// How long placement waited for another library change (a reconcile,
    /// an import) to release the library before it could place the files.
    /// Absent when it did not wait. A `model_busy` skip reports the wait it
    /// gave up after.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_wait_ms: Option<u64>,
    /// The images, video and audio the model's card embeds. Independent of
    /// `outcome`: a model with nothing else to fetch can still miss them.
    /// Absent when the model's files live outside the library.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card_media: Option<CardMediaReport>,
}

/// What was, or in a dry run would be, saved of the media a card embeds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct CardMediaReport {
    /// Files fetched, or that a real run would fetch.
    pub files: Vec<CardMediaFile>,
    /// Their size, as far as it is known.
    pub total_bytes: u64,
    /// Files whose server gave a dry run no size.
    pub unknown_size_files: usize,
    /// Files the card embeds that were already with the model.
    pub stored_files: usize,
    /// Files that cannot be saved, each with the reason.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<CardMediaSkip>,
    /// Why nothing was saved, when the whole step stopped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct CardMediaFile {
    /// The address as the card gives it.
    pub reference: String,
    /// Where the file is fetched from.
    pub url: String,
    /// Absent when a dry run's server does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    /// Read from the file's first bytes.
    pub media_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct CardMediaSkip {
    pub reference: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub code: ModelCardAssetMissingCode,
    pub message: String,
}

/// How one top-level `metadata.json` field changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CompanionMetadataChangeKind {
    /// The field is absent (or null) and gets a value.
    Fill,
    /// The field's value is replaced.
    Change,
    /// The field is removed. A field that model metadata no longer defines
    /// is dropped whenever `metadata.json` is rewritten.
    Remove,
}

/// One top-level `metadata.json` field that a companion backfill changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct CompanionMetadataChange {
    /// The top-level key in `metadata.json`.
    pub field: String,
    pub kind: CompanionMetadataChangeKind,
    /// The stored value; absent for `fill`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<serde_json::Value>,
    /// The value written; absent for `remove`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<serde_json::Value>,
}

/// Result of backfilling one model or the whole library.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct CompanionBackfillReport {
    pub dry_run: bool,
    pub generated_at: String,
    pub models: Vec<CompanionBackfillModelReport>,
    /// Files planned (dry run) or fetched.
    pub file_count: usize,
    /// Bytes planned (dry run) or fetched.
    pub total_bytes: u64,
    pub skipped_models: usize,
    pub failed_models: usize,
    /// Library backfill only: staged transfers removed because no current
    /// plan can resume or reuse them (the model's revision or missing files
    /// changed, or the model is gone).
    #[serde(default)]
    pub stale_stages_removed: usize,
    /// Stale stages that could not be removed, with the reason. They are
    /// tried again on the next library backfill.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stale_stage_errors: Vec<String>,
    /// Files that model cards embed, planned (dry run) or saved. Not part of
    /// `file_count`.
    #[serde(default)]
    pub card_media_files: usize,
    /// Their size, as far as it is known.
    #[serde(default)]
    pub card_media_bytes: u64,
    /// Planned files whose server gave no size.
    #[serde(default)]
    pub card_media_unknown_size_files: usize,
    /// Files that cannot be saved; each model's report has the reasons.
    #[serde(default)]
    pub card_media_skipped: usize,
}

impl CompanionBackfillReport {
    pub fn from_models(dry_run: bool, models: Vec<CompanionBackfillModelReport>) -> Self {
        let counted = models.iter().filter(|model| {
            matches!(
                model.outcome,
                CompanionBackfillOutcome::Planned | CompanionBackfillOutcome::Fetched
            )
        });
        let (file_count, total_bytes) = counted.fold((0, 0_u64), |(count, bytes), model| {
            (
                count + model.files.len(),
                model
                    .files
                    .iter()
                    .fold(bytes, |total, file| total.saturating_add(file.size_bytes)),
            )
        });
        let media = || models.iter().filter_map(|model| model.card_media.as_ref());
        Self {
            dry_run,
            card_media_files: media().map(|media| media.files.len()).sum(),
            card_media_bytes: media().fold(0, |total, media| {
                u64::saturating_add(total, media.total_bytes)
            }),
            card_media_unknown_size_files: media().map(|media| media.unknown_size_files).sum(),
            card_media_skipped: media().map(|media| media.skipped.len()).sum(),
            generated_at: chrono::Utc::now().to_rfc3339(),
            file_count,
            total_bytes,
            skipped_models: models
                .iter()
                .filter(|model| model.outcome == CompanionBackfillOutcome::Skipped)
                .count(),
            failed_models: models
                .iter()
                .filter(|model| model.outcome == CompanionBackfillOutcome::Failed)
                .count(),
            models,
            stale_stages_removed: 0,
            stale_stage_errors: Vec::new(),
        }
    }
}

/// One stored text document (model card or license) for display.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ModelDocument {
    /// Path relative to the model directory.
    pub path: String,
    pub size_bytes: u64,
    /// SHA-256 recorded in metadata for this file, when it is the recorded artifact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// Where the file came from upstream, when recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    /// File text, decoded as UTF-8 with invalid bytes replaced.
    pub content: String,
    /// How the text is written. A `text` document is shown as it is.
    #[serde(default)]
    pub format: ModelDocumentFormat,
    /// Markdown documents only: the text to render, which is `content`
    /// without its front matter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// The document's YAML front matter as a JSON object. Absent when it has
    /// none, or when `front_matter_error` says it could not be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub front_matter: Option<serde_json::Map<String, serde_json::Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub front_matter_error: Option<String>,
    /// The images, video and audio the body embeds, and the files it links
    /// to by a relative address, each with where it is.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assets: Vec<ModelCardAsset>,
}

/// How a stored document is written.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ModelDocumentFormat {
    #[default]
    Text,
    Markdown,
}

/// What a document uses an asset for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ModelCardAssetUse {
    Image,
    Video,
    Audio,
    /// A link to a file by a relative address.
    Link,
}

/// Where a document's asset is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ModelCardAssetKind {
    /// The file is in the model's folder, or the document itself contains it.
    Stored,
    /// A file of the model's repository that is not in its folder.
    Repository,
    /// A file somewhere else that is not in the model's folder.
    Remote,
}

/// Why an asset cannot be shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ModelCardAssetMissingCode {
    /// The file is not saved with the model.
    NotStored,
    /// The address is not one Pumas follows.
    UnsupportedAddress,
    /// The file is not an image, video or audio type Pumas shows.
    UnsupportedType,
    /// The model records no repository to fetch the file from.
    NoSource,
    /// The address is on this computer or a private network.
    BlockedAddress,
    /// The file is no longer at its address.
    NotFound,
    /// The server asks for access Pumas does not have.
    AccessRefused,
    /// The server could not be reached, or did not answer with the file.
    Unreachable,
    /// Saving the file would pass the card media setting.
    OverLimit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ModelCardAssetMissing {
    pub code: ModelCardAssetMissingCode,
    /// The reason, for a person.
    pub message: String,
}

/// A file that a model card embeds or links to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ModelCardAsset {
    /// Names the asset in the read-only asset route.
    pub id: String,
    /// The address as the document gives it.
    pub reference: String,
    pub used_as: ModelCardAssetUse,
    pub kind: ModelCardAssetKind,
    /// The stored file, relative to the model's folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The file on the web; a repository file at the recorded revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    /// The stored file's type, read from its bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    /// Why an embedded file cannot be shown, or why a link leads nowhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missing: Option<ModelCardAssetMissing>,
}

/// Why the asset route refused a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelCardAssetRefusalCode {
    ModelNotFound,
    /// The model's card embeds nothing under this id.
    NotACardAsset,
    /// The card embeds it, but no file Pumas can show is stored.
    NotStored,
    /// The model or the file could not be read.
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCardAssetRefusal {
    pub code: ModelCardAssetRefusalCode,
    pub message: String,
}

/// A stored code file. Pumas lists it for inspection and never executes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ModelCodeFile {
    pub path: String,
    pub size_bytes: u64,
}

/// The model card, license documents and code stored with a library model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ModelDocumentsResponse {
    pub model_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_card: Option<ModelDocument>,
    /// License, notice and usage-policy documents, primary license first.
    #[serde(default)]
    pub licenses: Vec<ModelDocument>,
    #[serde(default)]
    pub code_files: Vec<ModelCodeFile>,
    /// The model's `auto_map` names code that a transformers loader would
    /// have to execute. Pumas never executes it.
    pub requires_custom_code: bool,
    /// Code named by `auto_map` (or recorded for the model) that Pumas keeps
    /// for inspection only.
    #[serde(default)]
    pub custom_code_sources: Vec<String>,
    /// The model records a Hugging Face repository, so missing companion
    /// files can be backfilled.
    pub backfill_available: bool,
    /// The card embeds media that is not saved with the model, which a
    /// backfill would try to fetch. It can also be true for a model without a
    /// recorded repository.
    #[serde(default)]
    pub card_media_missing: bool,
}
