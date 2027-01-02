//! Import of the cache files earlier builds kept in the client's cache
//! directory, into the one store:
//!
//! - repository trees, `hf_<owner>_<name>[@<commit>]_files.json`
//! - model details, `hf_<sha256>_metadata_v1.json`
//!
//! Files are read in batches; each batch is committed before its files are
//! deleted. Stopped anywhere, no file is gone whose record is not stored, and
//! the next run takes up the rest: importing a file again changes nothing. A
//! file this build cannot read, and anything else in the directory, is left
//! alone.

use super::metadata::{self, ReadRepoFileTree};
use super::HuggingFaceClient;
use crate::model_library::hf_cache::{ImportRecord, LearnedFrom, RepoFacts, RepoWrite, TreeWrite};
use crate::model_library::types::HfSeenWith;
use crate::model_library::HfSearchCache;
use crate::models::HuggingFaceModel;
use crate::{PumasError, Result};
use cap_std::fs::{Dir, Metadata, OpenOptions};
use chrono::{DateTime, Utc};
use std::io::Read;
use std::path::Path;

/// Files per transaction: few enough that a batch holds little in memory and
/// other users of the store wait only briefly.
const BATCH: usize = 256;

/// What an import did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Imported {
    pub(super) records: usize,
    /// Files with a cache name that could not be read; left in place.
    pub(super) left: usize,
}

enum Record {
    Tree {
        tree: Box<ReadRepoFileTree>,
        revision: String,
        json: String,
    },
    Detail {
        key: String,
        record: String,
        facts: Option<RepoFacts>,
        validated_at: Option<DateTime<Utc>>,
        seen_with: HfSeenWith,
    },
}

struct Legacy {
    name: String,
    identity: FileIdentity,
    observed_at: DateTime<Utc>,
    model: Option<HuggingFaceModel>,
    record: Record,
}

pub(super) fn import(cache_dir: &Path, store: &HfSearchCache) -> Result<Imported> {
    import_batches(cache_dir, store, usize::MAX)
}

/// Import at most `batches` batches. Tests stop an import part way with it.
fn import_batches(cache_dir: &Path, store: &HfSearchCache, batches: usize) -> Result<Imported> {
    let at = |error| PumasError::io_with_path(error, cache_dir);
    let root = match crate::platform::capability_fs::open_directory(cache_dir) {
        Ok(root) => root,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Imported::default())
        }
        Err(error) => return Err(at(error)),
    };
    let mut names = Vec::new();
    for entry in root.entries().map_err(at)? {
        if let Ok(name) = entry.map_err(at)?.file_name().into_string() {
            if is_tree_name(&name) || metadata::is_detail_file_name(&name) {
                names.push(name);
            }
        }
    }
    // No file larger than all that may be kept is worth reading.
    let largest = store.get_config()?.max_size_bytes;
    let mut done = Imported::default();
    for names in names.chunks(BATCH).take(batches) {
        let batch: Vec<Legacy> = names
            .iter()
            .filter_map(|name| {
                let read = read(&root, name, largest);
                if read.is_none() {
                    tracing::debug!(name, "Hugging Face cache file left: not readable here");
                    done.left += 1;
                }
                read
            })
            .collect();
        store.import(batch.iter().map(Legacy::as_import))?;
        done.records += batch.len();
        for legacy in &batch {
            // Rewritten meanwhile by an earlier build: a newer record, taken
            // up by the next run.
            // One that cannot be deleted must not keep the rest out.
            if let Err(error) = remove_if_unchanged(&root, &legacy.name, &legacy.identity) {
                tracing::warn!(
                    name = legacy.name,
                    %error,
                    "Imported Hugging Face cache file could not be deleted"
                );
                done.left += 1;
            }
        }
    }
    if done.records > 0 {
        tracing::info!(
            imported = done.records,
            left = done.left,
            "Imported earlier Hugging Face cache files"
        );
    }
    Ok(done)
}

fn is_tree_name(name: &str) -> bool {
    name.starts_with("hf_") && name.ends_with("_files.json")
}

/// The repository revision a tree file's name records: `main`, or a commit.
fn tree_revision(name: &str, repo_id: &str) -> Option<String> {
    let rest = name
        .strip_prefix("hf_")?
        .strip_suffix("_files.json")?
        .strip_prefix(&repo_id.replace('/', "_"))?;
    match rest.strip_prefix('@') {
        Some(commit) => {
            crate::model_library::artifact_identity::DownloadRevision::from_commit(commit)
                .ok()
                .map(|revision| revision.as_str().to_owned())
        }
        None if rest.is_empty() => Some("main".to_owned()),
        None => None,
    }
}

/// Read a file of at most `largest` bytes, or a detail's own limit.
fn read(root: &Dir, name: &str, largest: u64) -> Option<Legacy> {
    let mut options = OpenOptions::new();
    options
        .read(true)
        ._cap_fs_ext_follow(cap_primitives::fs::FollowSymlinks::No);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = root.open_with(name, &options).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() {
        return None;
    }
    let identity = FileIdentity::of(&metadata);
    let written = identity
        .modified
        .map_or(DateTime::UNIX_EPOCH, |time| time.into_std().into());
    let limit = if is_tree_name(name) {
        largest
    } else {
        largest.min(metadata::DETAIL_RECORD_LIMIT as u64)
    };
    if identity.bytes > limit {
        return None;
    }
    let mut text = String::new();
    // It may have grown since: one byte more is enough to tell.
    let read = file.take(limit.saturating_add(1)).read_to_string(&mut text);
    if read.ok()? as u64 > limit {
        return None;
    }
    if is_tree_name(name) {
        let tree: ReadRepoFileTree = serde_json::from_str(&text).ok()?;
        metadata::validate_hf_repo_id(&tree.tree.repo_id).ok()?;
        return Some(Legacy {
            name: name.to_owned(),
            identity,
            observed_at: DateTime::parse_from_rfc3339(&tree.tree.cached_at)
                .map_or(written, |time| time.with_timezone(&Utc)),
            model: Some(HuggingFaceClient::model_from_tree(&tree.tree)),
            record: Record::Tree {
                revision: tree_revision(name, &tree.tree.repo_id)?,
                json: serde_json::to_string(&tree.tree).ok()?,
                tree: Box::new(tree),
            },
        });
    }
    let key = name
        .strip_prefix("hf_")?
        .strip_suffix("_metadata_v1.json")?;
    let detail = metadata::admitted_detail(key, &text)?;
    let (model, facts) = detail.model.unzip();
    Some(Legacy {
        name: name.to_owned(),
        identity,
        observed_at: written,
        model,
        record: Record::Detail {
            key: key.to_owned(),
            record: detail.record,
            facts,
            validated_at: detail.validated_at,
            seen_with: detail.seen_with,
        },
    })
}

impl Legacy {
    fn as_import(&self) -> ImportRecord<'_> {
        match &self.record {
            Record::Tree {
                tree,
                revision,
                json,
            } => ImportRecord::Tree {
                tree: TreeWrite {
                    repo_id: &tree.tree.repo_id,
                    revision,
                    json,
                    etag: None,
                    seen_with: tree.seen_with,
                    cached_at: self.observed_at,
                },
                repo: self.model.as_ref().map(|model| RepoWrite {
                    model,
                    download_options: None,
                    seen_with: tree.seen_with,
                    facts: None,
                    learned_from: LearnedFrom::Tree,
                    observed_at: Some(self.observed_at),
                }),
            },
            Record::Detail {
                key,
                record,
                facts,
                validated_at,
                seen_with,
            } => ImportRecord::Detail {
                key,
                record,
                observed_at: self.observed_at,
                repo: self
                    .model
                    .as_ref()
                    .zip(facts.as_ref())
                    .map(|(model, facts)| RepoWrite {
                        model,
                        download_options: None,
                        seen_with: Some(*seen_with),
                        facts: Some(facts),
                        learned_from: LearnedFrom::Detail,
                        observed_at: *validated_at,
                    }),
            },
        }
    }
}

/// What tells a file apart from a later rewrite of it. Earlier builds write
/// by atomic rename, so a rewrite is a new inode on Unix; length and
/// modification time also catch it where the inode is not available.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FileIdentity {
    bytes: u64,
    modified: Option<cap_std::time::SystemTime>,
    inode: Option<(u64, u64)>,
}

impl FileIdentity {
    fn of(metadata: &Metadata) -> Self {
        #[cfg(unix)]
        let inode = {
            use cap_std::fs::MetadataExt;
            Some((metadata.dev(), metadata.ino()))
        };
        #[cfg(not(unix))]
        let inode = None;
        Self {
            bytes: metadata.len(),
            modified: metadata.modified().ok(),
            inode,
        }
    }
}

/// Remove `name` only if it is still the regular file that was read.
fn remove_if_unchanged(dir: &Dir, name: &str, identity: &FileIdentity) -> std::io::Result<bool> {
    let gone = |error: std::io::Error| match error.kind() {
        std::io::ErrorKind::NotFound => Ok(false),
        _ => Err(error),
    };
    let metadata = match dir.symlink_metadata(name) {
        Ok(metadata) => metadata,
        Err(error) => return gone(error),
    };
    if !metadata.is_file() || FileIdentity::of(&metadata) != *identity {
        return Ok(false);
    }
    dir.remove_file(name).map(|()| true).or_else(gone)
}

#[cfg(test)]
mod tests;
