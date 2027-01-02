//! The files a model card embeds from elsewhere, stored with the model.
//!
//! They are kept in `.pumas-card/` inside the model's folder, with a manifest
//! that says which reference each one answers, so card and media move
//! together. The names are Pumas's own: hidden paths are never taken from a
//! repository, so nothing here can meet or replace a repository file.
//!
//! The manifest can be rebuilt from the card. It is still read as untrusted:
//! it may have come with a folder from somewhere else.

use super::card_assets::{held, identify, locate, open_regular, Stored};
use super::model_card::{
    card_references, media_type, split_card, CardRepository, ReferenceTarget, ReferenceUse,
    MEDIA_TYPE_PREFIX,
};
use crate::models::ModelCardAssetMissingCode;
use crate::network::{FetchRefusal, PublicFetcher};
use crate::{PumasError, Result};
use cap_std::fs::{Dir, OpenOptions};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Seek, Write};
use std::path::Path;
use std::time::Duration;
use url::Url;

pub(crate) const CARD_MEDIA_DIR: &str = ".pumas-card";
/// More than a card can need; a larger file is not a manifest.
const MAX_MANIFEST_BYTES: u64 = 64 * 1024 * 1024;
const MANIFEST: &str = "assets.json";
const MANIFEST_VERSION: u32 = 1;

/// Whether a walk through a model's folder should look at `entry`: all of it
/// but the card media, which is not part of the model itself.
pub(crate) fn is_model_content(entry: &walkdir::DirEntry) -> bool {
    !(entry.depth() == 1 && entry.file_type().is_dir() && entry.file_name() == CARD_MEDIA_DIR)
}

/// What is known about each file the card embeds from elsewhere.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CardMediaManifest {
    version: u32,
    /// By source: see [`source_key`].
    assets: BTreeMap<String, CardMediaRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CardMediaRecord {
    pub source_url: String,
    /// The repository revision it was read at. Absent for other addresses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    pub fetched_at: String,
    #[serde(flatten)]
    pub state: CardMediaState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum CardMediaState {
    Stored {
        /// The file's name in `.pumas-card/`: its SHA-256 and an extension.
        file: String,
        size_bytes: u64,
        media_type: String,
    },
    Missing {
        code: ModelCardAssetMissingCode,
        message: String,
    },
}

impl CardMediaManifest {
    /// The record that answers `target`, unless it was read at another
    /// revision of the repository than the one the model records now.
    pub(crate) fn record(
        &self,
        target: &ReferenceTarget,
        repository: Option<&CardRepository>,
    ) -> Option<&CardMediaRecord> {
        let record = self.assets.get(&source_key(target)?)?;
        let same_revision = match (target, &record.revision, repository) {
            (ReferenceTarget::Repository { .. }, Some(read_at), Some(repository)) => {
                *read_at == repository.revision
            }
            _ => true,
        };
        same_revision.then_some(record)
    }
}

/// What a record is filed under: the repository path, or the address.
fn source_key(target: &ReferenceTarget) -> Option<String> {
    match target {
        ReferenceTarget::Repository { path, .. } => Some(format!("repository:{path}")),
        ReferenceTarget::Remote { url } => {
            let mut url = url.clone();
            url.set_fragment(None);
            Some(url.into())
        }
        ReferenceTarget::Embedded(_) | ReferenceTarget::Refused(_) => None,
    }
}

/// Whether a manifest entry names a file this module could have stored.
fn is_media_file_name(name: &str) -> bool {
    name.split_once('.').is_some_and(|(digest, extension)| {
        digest.len() == 64
            && digest
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
            && (2..=4).contains(&extension.len())
            && extension
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
    })
}

fn extension(media_type: &str) -> &'static str {
    match media_type {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/bmp" => "bmp",
        "image/avif" => "avif",
        "image/svg+xml" => "svg",
        "video/mp4" => "mp4",
        "video/quicktime" => "mov",
        "video/webm" => "webm",
        "video/ogg" => "ogv",
        "audio/ogg" => "ogg",
        "audio/wav" => "wav",
        "audio/mp4" => "m4a",
        "audio/flac" => "flac",
        "audio/mpeg" => "mp3",
        _ => "bin",
    }
}

/// The media folder, when it is a real folder of the model.
fn media_dir(model: &Dir) -> Option<Dir> {
    model
        .symlink_metadata(CARD_MEDIA_DIR)
        .ok()
        .filter(|metadata| metadata.is_dir())?;
    model.open_dir(CARD_MEDIA_DIR).ok()
}

/// The stored manifest. An unreadable one counts as none, as it can be
/// rebuilt; one written by a newer Pumas is an error, so it is not replaced.
pub(crate) fn read_manifest(model: &Dir) -> Result<CardMediaManifest> {
    let read = || {
        let (file, size) = open_regular(&media_dir(model)?, MANIFEST).ok()??;
        if size > MAX_MANIFEST_BYTES {
            return None;
        }
        let file = std::io::BufReader::new(file.take(size));
        serde_json::from_reader::<_, serde_json::Value>(file).ok()
    };
    let Some(document) = read() else {
        return Ok(CardMediaManifest::default());
    };
    if document
        .get("version")
        .and_then(serde_json::Value::as_u64)
        .is_some_and(|version| version > u64::from(MANIFEST_VERSION))
    {
        return Err(PumasError::Validation {
            field: "card_media.version".into(),
            message: "The model's card files were saved by a newer Pumas Library".into(),
        });
    }
    Ok(serde_json::from_value(document).unwrap_or_default())
}

/// Open the stored file of a record. `None` when it is missing or not the
/// file that was stored.
pub(crate) fn open_media(
    model: &Dir,
    record: &CardMediaRecord,
) -> std::io::Result<Option<(String, std::fs::File, u64)>> {
    let CardMediaState::Stored {
        file, size_bytes, ..
    } = &record.state
    else {
        return Ok(None);
    };
    if !is_media_file_name(file) {
        return Ok(None);
    }
    let Some(media) = media_dir(model) else {
        return Ok(None);
    };
    Ok(open_regular(&media, file)?
        .filter(|(_, size)| size == size_bytes)
        .map(|(opened, size)| (format!("{CARD_MEDIA_DIR}/{file}"), opened, size)))
}

/// How much card media one model may store. Files are taken in the order
/// the card shows them; one that does not fit is skipped with the reason and
/// smaller ones after it still are stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardMediaLimits {
    /// Bytes per model. 0 turns saving card media off.
    pub max_bytes: u64,
    /// Files per model.
    pub max_files: u32,
}

impl Default for CardMediaLimits {
    fn default() -> Self {
        Self {
            max_bytes: 200_000_000,
            max_files: 200,
        }
    }
}

impl CardMediaLimits {
    fn files_refusal(self) -> FetchRefusal {
        FetchRefusal::new(
            ModelCardAssetMissingCode::OverLimit,
            format!(
                "The card has more than {} files to save, the limit in the card media setting",
                self.max_files
            ),
        )
    }

    fn bytes_refusal(self) -> FetchRefusal {
        FetchRefusal::new(
            ModelCardAssetMissingCode::OverLimit,
            format!(
                "Saving this file would pass the {} MB per model in the card media setting",
                self.max_bytes / 1_000_000
            ),
        )
    }
}

/// One file to fetch.
#[derive(Debug, Clone)]
pub(crate) struct WantedMedia {
    key: String,
    /// The first reference that names it.
    pub reference: String,
    pub url: Url,
    pub own_repository: bool,
    revision: Option<String>,
}

/// A reference that cannot be fetched, and why.
#[derive(Debug, Clone)]
pub(crate) struct SkippedMedia {
    pub reference: String,
    pub url: Option<String>,
    pub refusal: FetchRefusal,
}

/// What a card needs fetched.
#[derive(Debug, Default)]
pub(crate) struct CardMediaPlan {
    pub wanted: Vec<WantedMedia>,
    pub skipped: Vec<SkippedMedia>,
    /// References whose file is already with the model.
    pub present: usize,
    /// The records of the media this card still uses, and their size.
    kept: BTreeMap<String, CardMediaRecord>,
    kept_bytes: u64,
    /// Whether media is recorded that this card does not show.
    pub outdated: bool,
}

/// The card a plan is made for.
pub(crate) struct CardSource<'a> {
    pub path: &'a str,
    pub content: &'a str,
    pub repository: Option<&'a CardRepository>,
    /// Repository files about to be stored next to the card.
    pub arriving: &'a BTreeSet<String>,
}

/// Whether the file was saved for the card, not part of the repository.
fn is_saved_media(stored: &Stored) -> bool {
    stored
        .path
        .as_ref()
        .is_some_and(|path| path.starts_with(CARD_MEDIA_DIR))
}

/// Work out what the card embeds and does not have. Blocking.
pub(crate) fn plan_card_media(model_dir: &Path, card: &CardSource<'_>) -> Result<CardMediaPlan> {
    let model = held(model_dir)?;
    let manifest = read_manifest(&model)?;
    let mut plan = CardMediaPlan::default();
    let mut seen = BTreeSet::new();
    for reference in card_references(split_card(card.content).body) {
        if reference.used_as == ReferenceUse::Link {
            continue;
        }
        let found = locate(&model, card.path, &reference, card.repository, &manifest);
        let Some(key) = source_key(&found.target) else {
            if let ReferenceTarget::Refused(reason) = found.target {
                plan.skipped.push(SkippedMedia {
                    reference: reference.reference,
                    url: None,
                    refusal: FetchRefusal::new(
                        ModelCardAssetMissingCode::UnsupportedAddress,
                        reason,
                    ),
                });
            }
            continue;
        };
        if !seen.insert(key.clone()) {
            continue;
        }
        let (url, own_path) = match found.target {
            ReferenceTarget::Repository { path, url } => (url, Some(path)),
            ReferenceTarget::Remote { url } => (Some(url), None),
            ReferenceTarget::Embedded(_) | ReferenceTarget::Refused(_) => continue,
        };
        let skip = |code, message: &str| SkippedMedia {
            reference: reference.reference.clone(),
            url: url.as_ref().map(Url::to_string),
            refusal: FetchRefusal::new(code, message),
        };
        match found.stored {
            Some(Ok(stored)) if stored.opened.is_ok() => {
                plan.present += 1;
                if is_saved_media(&stored) {
                    if let Some(record) = manifest.assets.get(&key) {
                        plan.kept_bytes = plan.kept_bytes.saturating_add(stored.size_bytes);
                        plan.kept.insert(key, record.clone());
                    }
                }
                continue;
            }
            Some(Ok(Stored {
                opened: Err(reason),
                path: Some(path),
                ..
            })) if !path.starts_with(CARD_MEDIA_DIR) => {
                plan.skipped
                    .push(skip(ModelCardAssetMissingCode::UnsupportedType, &reason));
                continue;
            }
            _ => {}
        }
        if own_path
            .as_ref()
            .is_some_and(|path| card.arriving.contains(path))
        {
            plan.present += 1;
            continue;
        }
        let Some(url) = url else {
            plan.skipped.push(skip(
                ModelCardAssetMissingCode::NoSource,
                super::card_assets::NO_SOURCE,
            ));
            continue;
        };
        plan.wanted.push(WantedMedia {
            key,
            reference: reference.reference,
            url,
            revision: own_path
                .is_some()
                .then(|| {
                    card.repository
                        .map(|repository| repository.revision.clone())
                })
                .flatten(),
            own_repository: own_path.is_some(),
        });
    }
    let used = plan
        .wanted
        .iter()
        .map(|wanted| &wanted.key)
        .chain(plan.kept.keys())
        .collect::<BTreeSet<_>>();
    plan.outdated = manifest.assets.keys().any(|key| !used.contains(key));
    Ok(plan)
}

/// What a probe learned about a wanted file.
#[derive(Debug)]
pub(crate) struct ProbedMedia {
    pub size_bytes: Option<u64>,
    pub media_type: &'static str,
}

fn unsupported() -> FetchRefusal {
    FetchRefusal::new(
        ModelCardAssetMissingCode::UnsupportedType,
        "The address does not lead to an image, video or audio type Pumas shows",
    )
}

/// How long one file may take, however steadily it trickles in.
const FILE_DEADLINE: Duration = Duration::from_secs(10 * 60);
/// How long the dry run waits for the start of one file.
const PROBE_DEADLINE: Duration = Duration::from_secs(60);
/// How long all files of one card may take: this, and what the bytes they may
/// hold need on a slow connection.
const CARD_DEADLINE: Duration = Duration::from_secs(10 * 60);
const SLOW_BYTES_PER_SECOND: u64 = 128 * 1024;

async fn within_deadline<T>(
    deadline: Duration,
    work: impl std::future::Future<Output = std::result::Result<T, FetchRefusal>>,
) -> std::result::Result<T, FetchRefusal> {
    tokio::time::timeout(deadline, work)
        .await
        .unwrap_or_else(|_| {
            Err(FetchRefusal::new(
                ModelCardAssetMissingCode::Unreachable,
                "The server sent the file too slowly",
            ))
        })
}

/// Ask for a file and read only its start: its type, and the size the server
/// gives. This is the dry run's look at it.
pub(crate) async fn probe_media(
    fetcher: &PublicFetcher,
    wanted: &WantedMedia,
    budget: MediaBudget,
) -> std::result::Result<ProbedMedia, FetchRefusal> {
    within_deadline(budget.attempt(PROBE_DEADLINE)?, async {
        let mut opened = fetcher.open(&wanted.url, wanted.own_repository).await?;
        let mut prefix = Vec::new();
        while prefix.len() < MEDIA_TYPE_PREFIX {
            match opened.next().await? {
                Some(chunk) => prefix.extend_from_slice(&chunk),
                None => break,
            }
            if media_type(&prefix).is_some() {
                break;
            }
        }
        prefix.truncate(MEDIA_TYPE_PREFIX);
        Ok(ProbedMedia {
            size_bytes: opened.declared_bytes,
            media_type: media_type(&prefix).ok_or_else(unsupported)?,
        })
    })
    .await
}

/// What a run may spend on files that are not stored in the end, besides as
/// much again as it may store.
const SPARE_BYTES: u64 = 10_000_000;
const SPARE_FILES: usize = 20;

/// The room a run has left under the limits.
#[derive(Debug, Clone, Copy)]
pub(crate) struct MediaBudget {
    limits: CardMediaLimits,
    bytes: u64,
    files: usize,
    /// What may still be spent on files that are not stored in the end.
    failed_bytes: u64,
    failed_files: usize,
    until: tokio::time::Instant,
}

impl MediaBudget {
    pub(crate) fn new(limits: CardMediaLimits, plan: &CardMediaPlan) -> Self {
        Self {
            limits,
            bytes: limits.max_bytes.saturating_sub(plan.kept_bytes),
            files: usize::try_from(limits.max_files)
                .unwrap_or(usize::MAX)
                .saturating_sub(plan.kept.len()),
            failed_bytes: limits.max_bytes.saturating_add(SPARE_BYTES),
            failed_files: usize::try_from(limits.max_files)
                .unwrap_or(usize::MAX)
                .saturating_add(SPARE_FILES),
            until: tokio::time::Instant::now()
                + CARD_DEADLINE
                + Duration::from_secs(
                    // A year, for a limit that is none.
                    (limits.max_bytes / SLOW_BYTES_PER_SECOND).min(365 * 24 * 60 * 60),
                ),
        }
    }

    /// Whether to ask a server for one more file, and how long it may take.
    fn attempt(&self, at_most: Duration) -> std::result::Result<Duration, FetchRefusal> {
        self.room_for(0)?;
        if self.failed_files == 0 || self.failed_bytes == 0 {
            return Err(FetchRefusal::new(
                ModelCardAssetMissingCode::OverLimit,
                "Too many other files of this card could not be saved, so this one was not \
                 asked for",
            ));
        }
        let left = self
            .until
            .saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return Err(FetchRefusal::new(
                ModelCardAssetMissingCode::Unreachable,
                "The servers of this card's files took too long, so this one was not asked for",
            ));
        }
        Ok(left.min(at_most))
    }

    /// Count a file that is not stored, after `bytes` of it were received.
    pub(crate) fn fail(&mut self, bytes: u64) {
        self.failed_files = self.failed_files.saturating_sub(1);
        self.failed_bytes = self.failed_bytes.saturating_sub(bytes);
    }

    /// Whether a file of `size_bytes` still fits.
    fn room_for(&self, size_bytes: u64) -> std::result::Result<(), FetchRefusal> {
        let mut left = *self;
        left.take(size_bytes)
    }

    /// Take room for a file of `size_bytes`, or say which limit it passes.
    pub(crate) fn take(&mut self, size_bytes: u64) -> std::result::Result<(), FetchRefusal> {
        if self.files == 0 {
            return Err(self.limits.files_refusal());
        }
        let Some(left) = self.bytes.checked_sub(size_bytes) else {
            return Err(self.limits.bytes_refusal());
        };
        self.bytes = left;
        self.files -= 1;
        Ok(())
    }
}

/// A file received into the stage.
#[derive(Debug, Clone)]
pub(crate) struct StagedMedia {
    pub file: String,
    pub size_bytes: u64,
    pub media_type: &'static str,
}

/// Receive one file into `stage` under its final name. It never takes more
/// than `budget` has left, whatever size the server gives, and what a refused
/// file took is counted too.
pub(crate) async fn receive_media(
    fetcher: &PublicFetcher,
    wanted: &WantedMedia,
    stage: &Path,
    budget: &mut MediaBudget,
) -> std::result::Result<StagedMedia, FetchRefusal> {
    let partial = stage.join("receiving");
    let deadline = budget.attempt(FILE_DEADLINE)?;
    let mut size_bytes = 0;
    let work = receive(fetcher, wanted, stage, &partial, *budget, &mut size_bytes);
    let received = within_deadline(deadline, work).await;
    if received.is_ok() {
        budget.take(size_bytes)?;
    } else {
        budget.fail(size_bytes);
        let _ = tokio::fs::remove_file(&partial).await;
    }
    received
}

async fn receive(
    fetcher: &PublicFetcher,
    wanted: &WantedMedia,
    stage: &Path,
    partial: &Path,
    budget: MediaBudget,
    size_bytes: &mut u64,
) -> std::result::Result<StagedMedia, FetchRefusal> {
    use tokio::io::AsyncWriteExt;
    let unsaved = |error: std::io::Error| {
        FetchRefusal::new(
            ModelCardAssetMissingCode::NotStored,
            format!("The file could not be saved: {error}"),
        )
    };
    let mut opened = fetcher.open(&wanted.url, wanted.own_repository).await?;
    if let Some(declared) = opened.declared_bytes {
        budget.room_for(declared)?;
    }
    let mut output = tokio::fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(partial)
        .await
        .map_err(unsaved)?;
    let mut digest = Sha256::new();
    let mut prefix = Vec::new();
    while let Some(chunk) = opened.next().await? {
        *size_bytes = size_bytes.saturating_add(chunk.len() as u64);
        budget.room_for(*size_bytes)?;
        if prefix.len() < MEDIA_TYPE_PREFIX {
            let wanted = MEDIA_TYPE_PREFIX - prefix.len();
            prefix.extend_from_slice(&chunk[..chunk.len().min(wanted)]);
            if prefix.len() == MEDIA_TYPE_PREFIX && media_type(&prefix).is_none() {
                return Err(unsupported());
            }
        }
        digest.update(&chunk);
        output.write_all(&chunk).await.map_err(unsaved)?;
    }
    output.flush().await.map_err(unsaved)?;
    output.sync_all().await.map_err(unsaved)?;
    if media_type(&prefix).is_none() {
        return Err(unsupported());
    }
    // What is saved is what the card will be shown with.
    let size_bytes = *size_bytes;
    let received = output.into_std().await;
    let media_type = tokio::task::spawn_blocking(move || {
        let mut file = received;
        file.rewind()?;
        identify(file, size_bytes)
    })
    .await
    .map_err(|error| unsaved(std::io::Error::other(error)))?
    .map_err(unsaved)?
    .map_err(|reason| FetchRefusal::new(ModelCardAssetMissingCode::UnsupportedType, reason))?
    .media_type;
    let file = format!(
        "{}.{}",
        hex::encode(digest.finalize()),
        extension(media_type)
    );
    tokio::fs::rename(partial, stage.join(&file))
        .await
        .map_err(unsaved)?;
    Ok(StagedMedia {
        file,
        size_bytes,
        media_type,
    })
}

/// Store the received files and record every outcome. Media the card no
/// longer uses goes with its record. The caller holds the model's guard.
/// Blocking.
pub(crate) fn place_card_media(
    model_dir: &Path,
    stage: &Path,
    plan: CardMediaPlan,
    outcomes: Vec<(WantedMedia, std::result::Result<StagedMedia, FetchRefusal>)>,
) -> Result<()> {
    let model = held(model_dir)?;
    // Checks that no newer Pumas wrote it.
    read_manifest(&model)?;
    match model.create_dir(CARD_MEDIA_DIR) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    let media = media_dir(&model).ok_or_else(|| PumasError::Validation {
        field: "card_media.folder".into(),
        message: format!("{CARD_MEDIA_DIR} in the model's folder is not a folder"),
    })?;
    let fetched_at = chrono::Utc::now().to_rfc3339();
    let mut assets = plan.kept;
    for (wanted, outcome) in outcomes {
        let state = match outcome {
            Ok(staged) => {
                place_file(&media, stage, &staged)?;
                CardMediaState::Stored {
                    file: staged.file,
                    size_bytes: staged.size_bytes,
                    media_type: staged.media_type.to_owned(),
                }
            }
            Err(refusal) => CardMediaState::Missing {
                code: refusal.code,
                message: refusal.message,
            },
        };
        assets.insert(
            wanted.key,
            CardMediaRecord {
                source_url: wanted.url.into(),
                revision: wanted.revision,
                fetched_at: fetched_at.clone(),
                state,
            },
        );
    }
    let manifest = CardMediaManifest {
        version: MANIFEST_VERSION,
        assets,
    };
    let document = serde_json::to_vec_pretty(&manifest)?;
    write_whole(&media, MANIFEST, &mut document.as_slice())?;
    // Only after the manifest stopped naming them.
    let used = stored_files(&manifest);
    for entry in media.entries()? {
        let name = entry?.file_name();
        let Some(file) = name.to_str() else { continue };
        if used.contains(file) || !(is_media_file_name(file) || is_temporary_name(file)) {
            continue;
        }
        if let Err(error) = media.remove_file(file) {
            tracing::warn!(%error, file, "A card file no longer in use could not be removed");
        }
    }
    Ok(())
}

fn stored_files(manifest: &CardMediaManifest) -> BTreeSet<&str> {
    manifest
        .assets
        .values()
        .filter_map(|record| match &record.state {
            CardMediaState::Stored { file, .. } if is_media_file_name(file) => Some(file.as_str()),
            _ => None,
        })
        .collect()
}

fn place_file(media: &Dir, stage: &Path, staged: &StagedMedia) -> Result<()> {
    // The name is the content's digest: a file of that name and size is it.
    if open_regular(media, &staged.file)?.is_some_and(|(_, size)| size == staged.size_bytes) {
        return Ok(());
    }
    let mut source = std::fs::File::open(stage.join(&staged.file))?;
    write_whole(media, &staged.file, &mut source)
}

fn temporary_name() -> String {
    format!(".{}.tmp", uuid::Uuid::new_v4())
}

/// Whether `write_whole` made the name; a crash can leave such a file.
fn is_temporary_name(name: &str) -> bool {
    name.strip_prefix('.')
        .and_then(|name| name.strip_suffix(".tmp"))
        .is_some_and(|id| uuid::Uuid::try_parse(id).is_ok())
}

/// Write a file completely before it appears under its name.
fn write_whole(media: &Dir, name: &str, source: &mut dyn Read) -> Result<()> {
    let temporary = temporary_name();
    let written = (|| -> std::io::Result<()> {
        let mut output =
            media.open_with(&temporary, OpenOptions::new().write(true).create_new(true))?;
        std::io::copy(source, &mut output)?;
        output.flush()?;
        output.sync_all()?;
        drop(output);
        media.rename(&temporary, media, name)
    })();
    if written.is_err() {
        let _ = media.remove_file(&temporary);
    }
    Ok(written?)
}

#[cfg(test)]
#[path = "card_media_tests.rs"]
mod tests;
