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

use super::placement::PlacedCopy;
use super::types::ModelMoveDirection;
use super::{LIBRARY_STATE_DIR, MOVES_DIR, PAYLOADS_DIR, STAGING_DIR, VOLUME_STATE_DIR};
use crate::error::{PumasError, Result};
use crate::metadata::{atomic_read_json, atomic_write_json};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const JOURNAL_VERSION: u32 = 1;
pub(crate) const MANIFEST_VERSION: u32 = 1;

/// A copy of the payload record, kept inside each payload directory so an
/// additional volume can be mapped back to its models without the primary
/// volume.
pub(crate) const PAYLOAD_RECORD: &str = ".pumas-payload.json";
pub(super) const COPY_BUFFER: usize = 1 << 20;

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
    /// The model was deleted; its placed payload is removed.
    DeletePayload,
    /// The small files and records of a model that v0.9.0 placed join its
    /// weights, and `payloads/<payload id>` becomes `library/<model id>`
    /// (ADR 0019 §9).
    Complete,
}

impl JournalKind {
    pub(crate) fn direction(self) -> Option<ModelMoveDirection> {
        match self {
            Self::ToVolume => Some(ModelMoveDirection::ToVolume),
            Self::ToPrimary => Some(ModelMoveDirection::ToPrimary),
            Self::DeletePayload | Self::Complete => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ManifestFile {
    pub relative: PathBuf,
    pub size: u64,
    pub sha256: String,
    /// The identity of the file that was copied, so recovery replaces only
    /// that very file (unix; absent elsewhere and in older records). In the
    /// journal of a deletion, of the file in the folder that is removed; its
    /// content is not read then, so `sha256` is empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<FileIdentity>,
    /// Its name in the copy, when the library has it under another one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copied_from: Option<PathBuf>,
}

impl ManifestFile {
    /// Its place in the copy on the volume.
    pub(crate) fn there(&self) -> &Path {
        self.copied_from.as_deref().unwrap_or(&self.relative)
    }
}

/// Device, inode and change time of a file. The change time cannot be set
/// by tools that preserve modification times (`cp -p`, rsync), so a file
/// replaced or rewritten in place has a different identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FileIdentity {
    pub dev: u64,
    pub ino: u64,
    pub ctime: i64,
    pub ctime_nsec: i64,
}

impl FileIdentity {
    /// Whether both are the same file of one volume, which the caller knows
    /// is the same. The device number is another one after each connection.
    pub(crate) fn same_on_volume(&self, other: &Self) -> bool {
        Self {
            dev: other.dev,
            ..*self
        } == *other
    }
}

/// The identity of the file `metadata` describes, where the platform has one.
pub(crate) fn file_identity(metadata: &std::fs::Metadata) -> Option<FileIdentity> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(FileIdentity {
            dev: metadata.dev(),
            ino: metadata.ino(),
            ctime: metadata.ctime(),
            ctime_nsec: metadata.ctime_nsec(),
        })
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        None
    }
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
    /// The copy on the volume is the model's home there, `library/<model
    /// id>/` (ADR 0019 §6). Absent in the journals of v0.9.0, whose copies
    /// are in `payloads/`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub home: bool,
    /// The model was deleted since, so what the move left goes with it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub model_deleted: bool,
    /// The fingerprint of the records that were copied to the volume. What is
    /// there under another one was changed elsewhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub records: Option<String>,
    pub phase: JournalPhase,
    /// Files and their verified hashes. A move back lists each one when its
    /// copy is finished; others are empty until the whole copy is verified.
    #[serde(default)]
    pub files: Vec<ManifestFile>,
    /// The file that a move back is copying now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copying: Option<Copying>,
    pub bytes_total: u64,
    pub started_at: String,
}

/// A file as it was when its copy began. While it still is, the copy holds
/// nothing else, however far it came.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Copying {
    pub relative: PathBuf,
    /// Its name in the copy on the volume.
    pub there: PathBuf,
    pub before: super::homes::Seen,
}

impl MoveJournal {
    pub(crate) fn copy(&self) -> PlacedCopy {
        if self.home {
            PlacedCopy::Home(self.model_id.clone())
        } else {
            PlacedCopy::Payload(self.payload_id.clone())
        }
    }

    /// The folder of the copy on the volume.
    pub(crate) fn copy_dir(&self) -> PathBuf {
        self.copy().dir(&self.volume_root)
    }

    /// Where this journal's work on the volume is private to it.
    pub(crate) fn volume_staging(&self) -> PathBuf {
        self.volume_root
            .join(VOLUME_STATE_DIR)
            .join(STAGING_DIR)
            .join(&self.move_id)
    }
}

/// What a placed payload holds, kept on the primary volume so it is
/// readable while the payload's volume is away.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PayloadManifest {
    pub version: u32,
    pub payload_id: String,
    pub volume_id: String,
    /// The model the payload was placed for (it may since have been renamed).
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

/// A journal that cannot be read, and why.
pub(crate) type UnreadableJournal = (PathBuf, String);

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
        self.state_dir.join(STAGING_DIR).join(move_id)
    }

    pub(crate) fn write(&self, journal: &MoveJournal) -> Result<()> {
        atomic_write_json(&self.journal_path(&journal.move_id), journal, false)
    }

    /// When the file at `path` was written, compared with `journal`. `None`
    /// when that cannot be told. Copies keep no older time, so a file that the
    /// move put in place is older than the journal's last step.
    ///
    /// File times move in steps, of some milliseconds on Linux, so `Equal`
    /// does not tell which one was first.
    pub(crate) fn written(&self, journal: &MoveJournal, path: &Path) -> Option<cmp::Ordering> {
        let written = |path: &Path| std::fs::metadata(path).and_then(|now| now.modified());
        let journal = written(&self.journal_path(&journal.move_id)).ok()?;
        Some(written(path).ok()?.cmp(&journal))
    }

    /// When the file at `path` was written, or put there, compared with
    /// `journal`, as [`Self::written`] tells it. A file that was copied there
    /// with its time of writing is told by its time of change, which only Unix
    /// has.
    pub(crate) fn changed(&self, journal: &MoveJournal, path: &Path) -> Option<cmp::Ordering> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let journal = std::fs::metadata(self.journal_path(&journal.move_id)).ok()?;
            let now = std::fs::symlink_metadata(path).ok()?;
            let last = (now.mtime(), now.mtime_nsec()).max((now.ctime(), now.ctime_nsec()));
            Some(last.cmp(&(journal.mtime(), journal.mtime_nsec())))
        }
        #[cfg(not(unix))]
        self.written(journal, path)
    }

    /// Whether nobody can have put another file at `path`, on the drive of
    /// the journals, since `journal` was written. A file that was moved there
    /// keeps an older time of writing; only Unix tells when that happened. A
    /// folder that was moved there says so itself, and its files do not. An
    /// equal time proves nothing, as [`Self::written`] says.
    pub(crate) fn untouched_since(&self, journal: &MoveJournal, path: &Path) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let Ok(journal) = std::fs::metadata(self.journal_path(&journal.move_id)) else {
                return false;
            };
            let written = (journal.mtime(), journal.mtime_nsec());
            let library = self.state_dir.parent();
            path.ancestors()
                .take_while(|step| Some(*step) != library)
                .all(|step| {
                    std::fs::symlink_metadata(step).is_ok_and(|now| {
                        (now.ctime(), now.ctime_nsec()) < written
                            && (now.mtime(), now.mtime_nsec()) < written
                    })
                })
        }
        #[cfg(not(unix))]
        {
            let _ = (journal, path);
            false
        }
    }

    pub(crate) fn remove(&self, move_id: &str) -> Result<()> {
        remove_file_if_present(&self.journal_path(move_id))?;
        sync_dir(&self.moves_dir())
    }

    pub(crate) fn list(&self) -> Result<Vec<MoveJournal>> {
        Ok(self.list_checked()?.0)
    }

    /// Readable journals, and the journals that cannot be read with why.
    /// Unreadable ones are kept for a person to inspect; their move is never
    /// guessed at.
    pub(crate) fn list_checked(&self) -> Result<(Vec<MoveJournal>, Vec<UnreadableJournal>)> {
        let entries = match std::fs::read_dir(self.moves_dir()) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok((Vec::new(), Vec::new()))
            }
            Err(error) => return Err(PumasError::io_with_path(error, self.moves_dir())),
        };
        let mut journals = Vec::new();
        let mut unreadable = Vec::new();
        for entry in entries {
            let path = entry
                .map_err(|error| PumasError::io_with_path(error, self.moves_dir()))?
                .path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            match atomic_read_json::<MoveJournal>(&path) {
                Ok(Some(journal)) if journal.version == JOURNAL_VERSION => journals.push(journal),
                Ok(Some(journal)) => {
                    tracing::warn!(
                        path = %path.display(),
                        version = journal.version,
                        "Skipping a library move journal of an unknown version"
                    );
                    unreadable.push((
                        path,
                        format!(
                            "it has version {}, and this Pumas reads version {JOURNAL_VERSION}",
                            journal.version
                        ),
                    ));
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(
                        path = %path.display(),
                        %error,
                        "Skipping an unreadable library move journal"
                    );
                    unreadable.push((path, error.to_string()));
                }
            }
        }
        journals.sort_by(|left, right| left.started_at.cmp(&right.started_at));
        Ok((journals, unreadable))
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
        home: false,
        model_deleted: false,
        records: None,
        phase: JournalPhase::Copying,
        files: Vec::new(),
        copying: None,
        bytes_total,
        started_at: chrono::Utc::now().to_rfc3339(),
    }
}

/// Shared by a running copy and its observers.
#[derive(Debug, Default)]
pub(crate) struct CopyControl {
    pub cancel: AtomicBool,
    /// Read no more than half of the time, so that others can use the drive.
    pub gentle: bool,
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

/// Copy `source` to the new file `target` inside the existing directory
/// `base`, hashing what is read, then sync the copy, drop it from the page
/// cache and read it back. The copy is accepted only when it hashes the same
/// as the source and (when given) as `expected`, and the source kept its
/// size, modification time and identity throughout.
///
/// Directories are created only below `base`, never above it: when `base` is
/// gone (its drive was unmounted), the copy fails instead of writing onto
/// whatever filesystem is left at that path.
pub(crate) fn copy_verified(
    source: &Path,
    target: &Path,
    base: &Path,
    expected: Option<&ManifestFile>,
    control: &CopyControl,
) -> std::result::Result<ManifestFile, CopyError> {
    let before = std::fs::metadata(source).map_err(io(source))?;
    if !std::fs::symlink_metadata(base).is_ok_and(|metadata| metadata.is_dir()) {
        return Err(CopyError::Io(PumasError::Other(format!(
            "{} is gone; its drive may have been disconnected",
            base.display()
        ))));
    }
    if let Some(parent) = target.parent() {
        if !parent.starts_with(base) {
            return Err(CopyError::Io(PumasError::Other(format!(
                "{} is outside {}",
                target.display(),
                base.display()
            ))));
        }
        if parent != base {
            std::fs::create_dir_all(parent).map_err(io(parent))?;
        }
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
    drop_cached_pages(&output);
    drop(output);
    let source_hash = hex::encode(hasher.finalize());

    let after = std::fs::metadata(source).map_err(io(source))?;
    if after.len() != before.len()
        || after.len() != copied
        || after.modified().ok() != before.modified().ok()
        || file_identity(&after) != file_identity(&before)
    {
        return Err(CopyError::SourceChanged(format!(
            "{} changed while it was copied",
            source.display()
        )));
    }
    if let Some(expected) = expected {
        if expected.size != copied || expected.sha256 != source_hash {
            return Err(CopyError::Mismatch(format!(
                "{} does not match the hash recorded when it was moved to its volume",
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
        source: file_identity(&before),
        copied_from: None,
    })
}

/// Ask the kernel to forget the cached pages of a synced file, so reading it
/// back reads the drive rather than memory.
fn drop_cached_pages(file: &File) {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::io::AsRawFd;
        #[allow(unsafe_code)]
        // SAFETY: the descriptor is open for the duration of the call, and
        // POSIX_FADV_DONTNEED only drops clean cached pages.
        let result =
            unsafe { libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
        if result != 0 {
            tracing::debug!(result, "Could not drop the cached pages of a verified copy");
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = file;
    }
}

pub(crate) fn hash_file(
    path: &Path,
    control: &CopyControl,
) -> std::result::Result<String, CopyError> {
    let mut file = File::open(path).map_err(io(path))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; COPY_BUFFER];
    loop {
        if control.cancelled() {
            return Err(CopyError::Cancelled);
        }
        let started = std::time::Instant::now();
        let read = file.read(&mut buffer).map_err(io(path))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        if control.gentle {
            std::thread::sleep(started.elapsed());
        }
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
///
/// On Windows the link is a file symbolic link, and the rename moves the
/// link itself (the standard library opens it without following it). Moves
/// prove beforehand that links can be made here ([`super::filesystem`]), so
/// a missing privilege refuses a move before its copy, not at this switch.
pub(crate) fn replace_with_symlink(path: &Path, target: &Path, move_id: &str) -> Result<()> {
    let temp = switch_temp_path(path, move_id);
    remove_file_if_present(&temp)?;
    super::filesystem::create_file_symlink(target, &temp)
        .map_err(|error| PumasError::io_with_path(error, &temp))?;
    if let Err(error) = std::fs::rename(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        return Err(PumasError::io_with_path(error, path));
    }
    if let Some(parent) = path.parent() {
        sync_dir(parent)?;
    }
    Ok(())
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

        let base = temp.path();
        let copied =
            copy_verified(&source, &temp.path().join("a/copy"), base, None, &control).unwrap();
        // The source identity is recorded where the platform has one (unix)
        // and is absent elsewhere, as `ManifestFile::source` documents.
        assert_eq!(copied.source.is_some(), cfg!(unix));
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
            source: None,
            copied_from: None,
        };
        assert!(matches!(
            copy_verified(
                &source,
                &temp.path().join("b"),
                base,
                Some(&wrong),
                &control
            ),
            Err(CopyError::Mismatch(_))
        ));

        // An existing target is never overwritten.
        assert!(matches!(
            copy_verified(&source, &temp.path().join("a/copy"), base, None, &control),
            Err(CopyError::Io(_))
        ));

        // A base that is gone (an unmounted drive) is never recreated, and
        // nothing is written outside the base.
        let gone = temp.path().join("unmounted/staging");
        assert!(matches!(
            copy_verified(&source, &gone.join("x/copy"), &gone, None, &control),
            Err(CopyError::Io(_))
        ));
        assert!(!temp.path().join("unmounted").exists());
        assert!(matches!(
            copy_verified(
                &source,
                &temp.path().join("outside"),
                &base.join("a"),
                None,
                &control
            ),
            Err(CopyError::Io(_))
        ));

        control.cancel.store(true, Ordering::Release);
        assert!(matches!(
            copy_verified(&source, &temp.path().join("c"), base, None, &control),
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
            Path::new("/second-drive"),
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
        let (_, unreadable) = store.list_checked().unwrap();
        assert_eq!(unreadable.len(), 1, "an unreadable journal is reported");
        assert!(temp
            .path()
            .join(LIBRARY_STATE_DIR)
            .join(MOVES_DIR)
            .join("bad.json")
            .exists());
        store.remove(&journal.move_id).unwrap();
        assert!(store.list().unwrap().is_empty());
    }

    /// Runs on every platform: on Windows the link is a file symbolic link,
    /// which needs Developer Mode or the symbolic-link privilege (CI runners
    /// have it). The placed target is absolute and follows the convention, so
    /// walkers recognise the result as a placed payload.
    #[test]
    fn links_replace_files_in_one_rename() {
        let temp = tempfile::tempdir().unwrap();
        let model = temp.path().join("model");
        std::fs::create_dir(&model).unwrap();
        let file = model.join("model.gguf");
        std::fs::write(&file, b"x").unwrap();
        let payload = temp
            .path()
            .join("drive")
            .join(super::super::VOLUME_STATE_DIR)
            .join(PAYLOADS_DIR)
            .join("6a1f9a7e-1c1e-4c39-9d3f-1b1e2c3d4e5f");
        std::fs::create_dir_all(&payload).unwrap();
        let target = payload.join("model.gguf");
        std::fs::write(&target, b"placed").unwrap();
        // A Windows account without Developer Mode cannot link (CI can).
        let check = temp.path().join("can-link");
        if let Err(error) = super::super::filesystem::create_file_symlink(&target, &check) {
            assert!(
                std::env::var_os("CI").is_none(),
                "CI hosts must allow symbolic links: {error}"
            );
            return;
        }
        std::fs::remove_file(&check).unwrap();

        replace_with_symlink(&file, &target, "m").unwrap();
        let metadata = std::fs::symlink_metadata(&file).unwrap();
        assert!(metadata.file_type().is_symlink());
        assert_eq!(std::fs::read(&file).unwrap(), b"placed");
        assert!(!switch_temp_path(&file, "m").exists());
        let placed = super::super::placement::placed_payload(&file).unwrap();
        assert_eq!(placed.relative, PathBuf::from("model.gguf"));
        assert!(super::super::placement::is_payload_file(
            &file,
            metadata.file_type()
        ));

        // Replacing the link again (re-pointing it) keeps one link.
        replace_with_symlink(&file, &target, "again").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"placed");
        assert_eq!(std::fs::read_dir(&model).unwrap().count(), 1);

        // Moving back renames a regular file over the link.
        let staged = temp.path().join("staged.gguf");
        std::fs::write(&staged, b"home").unwrap();
        std::fs::rename(&staged, &file).unwrap();
        assert!(std::fs::symlink_metadata(&file).unwrap().is_file());
        assert_eq!(std::fs::read(&target).unwrap(), b"placed");
    }
}
