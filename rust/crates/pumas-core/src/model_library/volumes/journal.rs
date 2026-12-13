//! Move journals, payload manifests and verified copies.
//!
//! A journal is written (atomically, synced) before each phase of a move, so
//! recovery always knows which side is authoritative:
//!
//! | phase       | authoritative copy                 | recovery          |
//! |-------------|------------------------------------|-------------------|
//! | `copying`   | source; staging is private         | discard staging   |
//! | `verified`  | source; target verified, unlinked  | discard target    |
//! | `switching` | target (complete and verified)     | roll forward      |
//! | `cleaning`  | target; the old copy is unreachable | remove old copy  |

use super::types::ModelMoveDirection;
use super::{LIBRARY_STATE_DIR, MOVES_DIR, PAYLOADS_DIR};
use crate::error::{PumasError, Result};
use crate::metadata::{atomic_read_json, atomic_write_json};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const JOURNAL_VERSION: u32 = 1;
const MANIFEST_VERSION: u32 = 1;
const COPY_BUFFER: usize = 1 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum JournalPhase {
    Copying,
    Verified,
    Switching,
    Cleaning,
}

/// What a journal records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum JournalKind {
    ToVolume,
    ToPrimary,
    /// The model was deleted; its archived payload is removed.
    DeletePayload,
}

impl JournalKind {
    pub(crate) fn direction(self) -> Option<ModelMoveDirection> {
        match self {
            Self::ToVolume => Some(ModelMoveDirection::ToVolume),
            Self::ToPrimary => Some(ModelMoveDirection::ToPrimary),
            Self::DeletePayload => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ManifestFile {
    pub relative: PathBuf,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MoveJournal {
    pub version: u32,
    pub move_id: String,
    pub kind: JournalKind,
    pub model_id: String,
    /// The model directory when the journal was written.
    pub model_dir: PathBuf,
    pub volume_id: String,
    /// The volume root when the journal was written.
    pub volume_root: PathBuf,
    pub payload_id: String,
    pub phase: JournalPhase,
    /// Files and their verified hashes; empty until the copy is verified.
    #[serde(default)]
    pub files: Vec<ManifestFile>,
    pub bytes_total: u64,
    pub started_at: String,
}

/// What an archived payload holds, kept on the primary volume so it is
/// readable while the archive volume is away.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PayloadManifest {
    pub version: u32,
    pub payload_id: String,
    pub volume_id: String,
    /// The model the payload was archived for (it may since have been renamed).
    pub model_id: String,
    pub files: Vec<ManifestFile>,
    pub created_at: String,
}

impl PayloadManifest {
    pub(crate) fn new(journal: &MoveJournal) -> Self {
        Self {
            version: MANIFEST_VERSION,
            payload_id: journal.payload_id.clone(),
            volume_id: journal.volume_id.clone(),
            model_id: journal.model_id.clone(),
            files: journal.files.clone(),
            created_at: chrono::Utc::now().to_rfc3339(),
        }
    }

    pub(crate) fn file(&self, relative: &Path) -> Option<&ManifestFile> {
        self.files.iter().find(|file| file.relative == relative)
    }
}

/// Journals and manifests under `<library root>/.pumas-volumes/`.
#[derive(Debug, Clone)]
pub(crate) struct JournalStore {
    state_dir: PathBuf,
}

impl JournalStore {
    pub(crate) fn new(library_root: &Path) -> Self {
        Self {
            state_dir: library_root.join(LIBRARY_STATE_DIR),
        }
    }

    fn moves_dir(&self) -> PathBuf {
        self.state_dir.join(MOVES_DIR)
    }

    fn journal_path(&self, move_id: &str) -> PathBuf {
        self.moves_dir().join(format!("{move_id}.json"))
    }

    pub(crate) fn manifest_path(&self, payload_id: &str) -> PathBuf {
        self.state_dir
            .join(PAYLOADS_DIR)
            .join(format!("{payload_id}.json"))
    }

    /// Staging for copies back to the primary volume.
    pub(crate) fn primary_staging(&self, move_id: &str) -> PathBuf {
        self.state_dir.join(super::STAGING_DIR).join(move_id)
    }

    pub(crate) fn write(&self, journal: &MoveJournal) -> Result<()> {
        atomic_write_json(&self.journal_path(&journal.move_id), journal, false)
    }

    pub(crate) fn remove(&self, move_id: &str) -> Result<()> {
        remove_file_if_present(&self.journal_path(move_id))?;
        sync_dir(&self.moves_dir())
    }

    pub(crate) fn list(&self) -> Result<Vec<MoveJournal>> {
        let entries = match std::fs::read_dir(self.moves_dir()) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(PumasError::io_with_path(error, self.moves_dir())),
        };
        let mut journals = Vec::new();
        for entry in entries {
            let path = entry
                .map_err(|error| PumasError::io_with_path(error, self.moves_dir()))?
                .path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            match atomic_read_json::<MoveJournal>(&path) {
                Ok(Some(journal)) if journal.version == JOURNAL_VERSION => journals.push(journal),
                Ok(Some(journal)) => tracing::warn!(
                    path = %path.display(),
                    version = journal.version,
                    "Skipping a library move journal of an unknown version"
                ),
                Ok(None) => {}
                // An unreadable journal is kept for a person to inspect; its
                // move is never guessed at.
                Err(error) => tracing::warn!(
                    path = %path.display(),
                    %error,
                    "Skipping an unreadable library move journal"
                ),
            }
        }
        journals.sort_by(|left, right| left.started_at.cmp(&right.started_at));
        Ok(journals)
    }

    pub(crate) fn write_manifest(&self, manifest: &PayloadManifest) -> Result<()> {
        atomic_write_json(&self.manifest_path(&manifest.payload_id), manifest, false)
    }

    pub(crate) fn read_manifest(&self, payload_id: &str) -> Result<Option<PayloadManifest>> {
        let path = self.manifest_path(payload_id);
        if !path.exists() {
            return Ok(None);
        }
        atomic_read_json(&path)
    }

    pub(crate) fn remove_manifest(&self, payload_id: &str) -> Result<()> {
        remove_file_if_present(&self.manifest_path(payload_id))
    }
}

pub(crate) fn new_journal(
    kind: JournalKind,
    model_id: &str,
    model_dir: &Path,
    volume_id: &str,
    volume_root: &Path,
    payload_id: &str,
    bytes_total: u64,
) -> MoveJournal {
    MoveJournal {
        version: JOURNAL_VERSION,
        move_id: uuid::Uuid::new_v4().to_string(),
        kind,
        model_id: model_id.to_string(),
        model_dir: model_dir.to_path_buf(),
        volume_id: volume_id.to_string(),
        volume_root: volume_root.to_path_buf(),
        payload_id: payload_id.to_string(),
        phase: JournalPhase::Copying,
        files: Vec::new(),
        bytes_total,
        started_at: chrono::Utc::now().to_rfc3339(),
    }
}

/// Shared by a running copy and its observers.
#[derive(Debug, Default)]
pub(crate) struct CopyControl {
    pub cancel: AtomicBool,
    pub bytes_done: AtomicU64,
}

impl CopyControl {
    pub(crate) fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }
}

/// Why a verified copy did not finish.
#[derive(Debug)]
pub(crate) enum CopyError {
    Cancelled,
    /// The source changed while it was copied.
    SourceChanged(String),
    /// The copy read back differently from what was written, or from what
    /// the manifest expected.
    Mismatch(String),
    Io(PumasError),
}

impl From<PumasError> for CopyError {
    fn from(error: PumasError) -> Self {
        Self::Io(error)
    }
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> CopyError + '_ {
    move |error| CopyError::Io(PumasError::io_with_path(error, path))
}

/// Copy `source` to the new file `target`, hashing what is read, then sync
/// the copy and read it back. The copy is accepted only when it hashes the
/// same as the source and (when given) as `expected`, and the source kept its
/// size and modification time throughout.
pub(crate) fn copy_verified(
    source: &Path,
    target: &Path,
    expected: Option<&ManifestFile>,
    control: &CopyControl,
) -> std::result::Result<ManifestFile, CopyError> {
    let before = std::fs::metadata(source).map_err(io(source))?;
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(io(parent))?;
    }
    let mut input = File::open(source).map_err(io(source))?;
    let mut output = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)
        .map_err(io(target))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; COPY_BUFFER];
    let mut copied = 0_u64;
    loop {
        if control.cancelled() {
            return Err(CopyError::Cancelled);
        }
        let read = input.read(&mut buffer).map_err(io(source))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        output.write_all(&buffer[..read]).map_err(io(target))?;
        copied += read as u64;
        control.bytes_done.fetch_add(read as u64, Ordering::AcqRel);
    }
    output.sync_all().map_err(io(target))?;
    drop(output);
    let source_hash = hex::encode(hasher.finalize());

    let after = std::fs::metadata(source).map_err(io(source))?;
    if after.len() != before.len()
        || after.len() != copied
        || after.modified().ok() != before.modified().ok()
    {
        return Err(CopyError::SourceChanged(format!(
            "{} changed while it was copied",
            source.display()
        )));
    }
    if let Some(expected) = expected {
        if expected.size != copied || expected.sha256 != source_hash {
            return Err(CopyError::Mismatch(format!(
                "{} does not match the hash recorded when it was archived",
                source.display()
            )));
        }
    }
    let target_hash = hash_file(target, control)?;
    if target_hash != source_hash {
        return Err(CopyError::Mismatch(format!(
            "the copy at {} reads back differently from {}",
            target.display(),
            source.display()
        )));
    }
    Ok(ManifestFile {
        relative: PathBuf::new(),
        size: copied,
        sha256: source_hash,
    })
}

fn hash_file(path: &Path, control: &CopyControl) -> std::result::Result<String, CopyError> {
    let mut file = File::open(path).map_err(io(path))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; COPY_BUFFER];
    loop {
        if control.cancelled() {
            return Err(CopyError::Cancelled);
        }
        let read = file.read(&mut buffer).map_err(io(path))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Make the entries of `dir` durable.
pub(crate) fn sync_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        match File::open(dir) {
            Ok(handle) => handle
                .sync_all()
                .map_err(|error| PumasError::io_with_path(error, dir)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(PumasError::io_with_path(error, dir)),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

/// Sync every directory under `root` (inclusive), deepest first.
pub(crate) fn sync_tree(root: &Path) -> Result<()> {
    let mut dirs: Vec<PathBuf> = walkdir::WalkDir::new(root)
        .into_iter()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_dir())
        .map(|entry| entry.into_path())
        .collect();
    dirs.sort_by_key(|dir| std::cmp::Reverse(dir.components().count()));
    for dir in dirs {
        sync_dir(&dir)?;
    }
    Ok(())
}

pub(crate) fn remove_file_if_present(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(PumasError::io_with_path(error, path)),
    }
}

pub(crate) fn remove_dir_if_present(path: &Path) -> Result<()> {
    match std::fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(PumasError::io_with_path(error, path)),
    }
}

/// The hidden sibling a link is built at before it replaces `path`. Hidden
/// names are skipped by every library walker.
pub(crate) fn switch_temp_path(path: &Path, move_id: &str) -> PathBuf {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    path.with_file_name(format!(".{name}.pumas-move-{move_id}"))
}

/// Replace `path` (a file or link) with a symlink to `target` in one rename.
#[cfg(unix)]
pub(crate) fn replace_with_symlink(path: &Path, target: &Path, move_id: &str) -> Result<()> {
    let temp = switch_temp_path(path, move_id);
    remove_file_if_present(&temp)?;
    std::os::unix::fs::symlink(target, &temp)
        .map_err(|error| PumasError::io_with_path(error, &temp))?;
    std::fs::rename(&temp, path).map_err(|error| PumasError::io_with_path(error, path))?;
    if let Some(parent) = path.parent() {
        sync_dir(parent)?;
    }
    Ok(())
}

#[cfg(not(unix))]
pub(crate) fn replace_with_symlink(path: &Path, _target: &Path, _move_id: &str) -> Result<()> {
    Err(PumasError::Validation {
        field: "library_volumes".into(),
        message: format!(
            "{}: library volumes need symbolic links, which this platform build does not create",
            path.display()
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verified_copies_detect_changed_sources_and_bad_manifests() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source.gguf");
        std::fs::write(&source, b"weights").unwrap();
        let control = CopyControl::default();

        let copied = copy_verified(&source, &temp.path().join("a/copy"), None, &control).unwrap();
        assert_eq!(copied.size, 7);
        assert_eq!(
            std::fs::read(temp.path().join("a/copy")).unwrap(),
            b"weights"
        );
        assert_eq!(control.bytes_done.load(Ordering::Acquire), 7);

        let wrong = ManifestFile {
            relative: PathBuf::from("source.gguf"),
            size: 7,
            sha256: "0".repeat(64),
        };
        assert!(matches!(
            copy_verified(&source, &temp.path().join("b"), Some(&wrong), &control),
            Err(CopyError::Mismatch(_))
        ));

        // An existing target is never overwritten.
        assert!(matches!(
            copy_verified(&source, &temp.path().join("a/copy"), None, &control),
            Err(CopyError::Io(_))
        ));

        control.cancel.store(true, Ordering::Release);
        assert!(matches!(
            copy_verified(&source, &temp.path().join("c"), None, &control),
            Err(CopyError::Cancelled)
        ));
    }

    #[test]
    fn journals_round_trip_and_unreadable_ones_are_kept() {
        let temp = tempfile::tempdir().unwrap();
        let store = JournalStore::new(temp.path());
        let journal = new_journal(
            JournalKind::ToVolume,
            "llm/a/b",
            &temp.path().join("llm/a/b"),
            "vol",
            Path::new("/archive"),
            &uuid::Uuid::new_v4().to_string(),
            7,
        );
        store.write(&journal).unwrap();
        std::fs::write(
            temp.path()
                .join(LIBRARY_STATE_DIR)
                .join(MOVES_DIR)
                .join("bad.json"),
            b"{",
        )
        .unwrap();
        assert_eq!(store.list().unwrap(), vec![journal.clone()]);
        assert!(temp
            .path()
            .join(LIBRARY_STATE_DIR)
            .join(MOVES_DIR)
            .join("bad.json")
            .exists());
        store.remove(&journal.move_id).unwrap();
        assert!(store.list().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn links_replace_files_in_one_rename() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("model.gguf");
        std::fs::write(&file, b"x").unwrap();
        replace_with_symlink(&file, Path::new("/elsewhere/model.gguf"), "m").unwrap();
        assert_eq!(
            std::fs::read_link(&file).unwrap(),
            PathBuf::from("/elsewhere/model.gguf")
        );
        assert!(!switch_temp_path(&file, "m").exists());
    }
}
