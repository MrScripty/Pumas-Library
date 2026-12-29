//! A library volume opened by itself, without the main library it belongs to
//! (ADR 0019 §2, §4 and §8).
//!
//! The volume's own `library/` is then the library this Pumas works on. The
//! drive may come from anyone, so it is looked at first the way a found drive
//! is, and refused as a whole when anything on it could lead Pumas outside of
//! it. What belongs to this computer stays on this computer.

use super::drive_lock::{DriveLock, DriveLockError};
use super::filesystem::FilesystemProbe;
use super::homes::METADATA;
use super::journal::PAYLOAD_RECORD;
use super::look::{Deadline, Look, MAX_READ_WHOLE_BYTES, MAX_RECORD_BYTES};
use super::mounts::{MountList, MountSource};
use super::registry::{marker_path, read_marker, volume_label};
use super::types::{FoundVolumeCode, FoundVolumeKind, VolumeRefusal, VolumeRefusalCode};
use super::{INDEX_FILENAME, VOLUME_LIBRARY_DIR, VOLUME_STATE_DIR};
use crate::error::{PumasError, Result};
use crate::model_library::companion_files::{classify, CompanionKind};
use crate::platform::platform_display_path;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long reading a drive that is added may take before it is refused.
pub(super) const LOOK_LIMIT: Duration = Duration::from_secs(5 * 60);
/// The same for one that is opened: the app shows no window before that. Its
/// `LIBRARY_VOLUME_READINESS_TIMEOUT_MS` has to be longer than this and
/// [`PATIENCE`] together.
const OPEN_LIMIT: Duration = Duration::from_secs(60);
/// How long another Pumas may take to finish what it writes to the drive.
const PATIENCE: Duration = Duration::from_secs(15);

type Checked<T> = std::result::Result<T, VolumeRefusal>;

/// The volume this Pumas has open by itself. Until it is dropped no other
/// Pumas on this computer writes to it.
#[derive(Debug)]
pub(crate) struct AloneVolume {
    volume_id: String,
    label: String,
    /// The folder holding `.pumas-volume`.
    root: PathBuf,
    lock: DriveLock,
}

impl AloneVolume {
    /// Open the volume in `folder`, the one that holds `.pumas-volume`.
    /// `scratch` is a folder on this computer for a copy of its database.
    pub(crate) fn open(folder: &Path, scratch: &Path) -> Checked<Self> {
        let mounts = MountSource::System.list().map_err(|error| {
            VolumeRefusal::new(
                VolumeRefusalCode::NotFound,
                format!("the mounted drives could not be listed: {error}"),
            )
        })?;
        Self::open_with(folder, scratch, &mounts, FilesystemProbe::SYSTEM)
    }

    pub(crate) fn open_with(
        folder: &Path,
        scratch: &Path,
        mounts: &MountList,
        probe: FilesystemProbe,
    ) -> Checked<Self> {
        let refused = |code, reason: String| Err(VolumeRefusal::new(code, reason));
        let shown = platform_display_path(folder);
        if !folder.is_absolute() {
            return refused(
                VolumeRefusalCode::NotAbsolute,
                format!("{shown} is not an absolute path; give the full path of the folder"),
            );
        }
        let root = folder.canonicalize().map_err(|error| {
            VolumeRefusal::new(
                VolumeRefusalCode::NotFound,
                format!("{shown} cannot be read: {error}"),
            )
        })?;
        let facts = (probe.facts)(&root);
        if facts.network {
            return refused(
                VolumeRefusalCode::NetworkFilesystem,
                format!("{shown} is reached over a network. Only a drive of this computer can be opened by itself"),
            );
        }
        if facts.read_only {
            return refused(
                VolumeRefusalCode::NotWritable,
                format!("{shown} is mounted read-only, and a library that is open needs to write"),
            );
        }
        let volume_id = look_through(&root, &shown, scratch, mounts, OPEN_LIMIT)?;
        let state = root.join(VOLUME_STATE_DIR);
        let lock = DriveLock::alone(&state, PATIENCE).map_err(|error| match error {
            DriveLockError::Held => VolumeRefusal::new(
                VolumeRefusalCode::VolumeInUse,
                format!("another Pumas is using {shown}. Close it first"),
            ),
            error => VolumeRefusal::new(
                VolumeRefusalCode::NotWritable,
                format!("{shown} cannot be opened: {error}"),
            ),
        })?;
        // Another drive may be mounted there since it was looked at.
        let now = read_marker(&marker_path(&root));
        if !now.is_ok_and(|marker| marker.is_some_and(|marker| marker.volume_id == volume_id)) {
            return refused(
                VolumeRefusalCode::NotFound,
                format!("the drive in {shown} changed while it was opened. Try again"),
            );
        }
        Ok(Self {
            volume_id,
            label: volume_label(None, &root),
            root,
            lock,
        })
    }

    pub(crate) fn volume_id(&self) -> &str {
        &self.volume_id
    }

    pub(crate) fn label(&self) -> &str {
        &self.label
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    /// The library that is open.
    pub(crate) fn library(&self) -> PathBuf {
        self.root.join(VOLUME_STATE_DIR).join(VOLUME_LIBRARY_DIR)
    }

    /// Fail unless the drive is still where it was. A database that is open
    /// can still take writes after its folder is gone, and what is written
    /// then would say that every model is missing.
    pub(crate) fn require_in_place(&self) -> Result<()> {
        if self.lock.in_place(&self.root.join(VOLUME_STATE_DIR)) {
            return Ok(());
        }
        Err(PumasError::Validation {
            field: "library_volumes".into(),
            message: format!(
                "the drive in {} is not there any more. Nothing was changed",
                platform_display_path(&self.root)
            ),
        })
    }

    /// Why what needs the main library does not work now.
    pub(crate) fn refusal(&self) -> VolumeRefusal {
        VolumeRefusal::new(
            VolumeRefusalCode::OpenAlone,
            format!(
                "{} is open by itself. Open your own library to do this",
                self.label
            ),
        )
    }
}

/// Look at the whole volume without changing it, and return its ID. Asked
/// before a volume that this Pumas's library does not know is written to:
/// opened by itself, or added to that library.
pub(crate) fn look_through(
    root: &Path,
    shown: &str,
    scratch: &Path,
    mounts: &MountList,
    limit: Duration,
) -> Checked<String> {
    let refused = |code, reason: String| Err(VolumeRefusal::new(code, reason));
    let look = Look {
        mounts,
        scratch,
        asked: true,
        deadline: Deadline(Instant::now() + limit),
    };
    let Some(sighting) = look.at_folder(root) else {
        return refused(
            VolumeRefusalCode::NotFound,
            format!("{shown} is not a library volume: it holds no {VOLUME_STATE_DIR} folder that Pumas made"),
        );
    };
    let unusable = |reason: &str| {
        VolumeRefusal::new(
            VolumeRefusalCode::RecordsUnreadable,
            format!("{shown} cannot be used: {reason}"),
        )
    };
    let contents = sighting
        .contents
        .map_err(|refusal| unusable(&refusal.reason))?;
    let marker = sighting
        .marker
        .ok_or_else(|| unusable("it has no marker"))?;
    if marker.library_path.is_some() {
        return refused(
            VolumeRefusalCode::NotFound,
            format!(
                "{shown} is the drive of a whole library, not one volume of a library. Start \
                 Pumas with the folder of that library instead"
            ),
        );
    }
    let library = root.join(VOLUME_STATE_DIR).join(VOLUME_LIBRARY_DIR);
    if sighting.kind != Some(FoundVolumeKind::Library) {
        return Err(unusable(
            "only the library it belongs to has the details of its models. Open that library \
             once with this version of Pumas while the drive is connected",
        ));
    }
    // Every model is reached by its ID from here on.
    if let Some(left_out) = contents.left_out.iter().find(|left_out| {
        !matches!(
            left_out.code,
            FoundVolumeCode::Unreadable | FoundVolumeCode::Empty
        )
    }) {
        return Err(unusable(&format!("{}: {}", left_out.name, left_out.reason)));
    }
    require_nothing_leads_out(&library, mounts, look.deadline.0).map_err(|why| unusable(&why))?;
    Ok(marker.volume_id)
}

/// Files of a model that are read as a whole and are never large: Pumas's
/// records, and the settings that are read for each model at a start.
const SMALL: [&str; 12] = [
    METADATA,
    "metadata.json.bak",
    "overrides.json",
    PAYLOAD_RECORD,
    ".pumas_download",
    "config.json",
    "model_index.json",
    "generation_config.json",
    "preprocessor_config.json",
    "processor_config.json",
    "modules.json",
    "config_sentence_transformers.json",
];

/// How the names of other files end that are read as a whole.
const LARGER: [&str; 8] = [
    "config.json",
    "tokenizer.json",
    "vocab.json",
    "special_tokens_map.json",
    "added_tokens.json",
    ".index.json",
    "chat_template.json",
    ".jinja",
];

/// The most bytes a file of this name may have. Names differ in case on some
/// drives and lead to the same file.
fn size_limit(name: &std::ffi::OsStr) -> Option<u64> {
    let name = name.to_str()?.to_ascii_lowercase();
    if SMALL.contains(&name.as_str()) {
        return Some(MAX_RECORD_BYTES);
    }
    let read_whole = LARGER.iter().any(|end| name.ends_with(end))
        || matches!(
            classify(&name),
            CompanionKind::ModelCard | CompanionKind::License
        );
    read_whole.then_some(MAX_READ_WHOLE_BYTES)
}

/// A volume's library holds folders and files. A link, or another drive
/// mounted inside, is not Pumas's and would take its writes elsewhere. Reading
/// a pipe or a device never ends.
fn require_nothing_leads_out(
    library: &Path,
    mounts: &MountList,
    until: Instant,
) -> std::result::Result<(), String> {
    for name in ["", "-journal", "-wal", "-shm"] {
        let path = library.join(format!("{INDEX_FILENAME}{name}"));
        if std::fs::symlink_metadata(&path).is_ok_and(|metadata| !metadata.is_file()) {
            return Err(format!("{} is not a file", platform_display_path(&path)));
        }
    }
    for entry in walkdir::WalkDir::new(library).follow_links(false) {
        if Instant::now() >= until {
            return Err("looking through its files took too long".into());
        }
        let entry = entry.map_err(|error| format!("its files cannot be listed: {error}"))?;
        let path = platform_display_path(entry.path());
        if entry.path_is_symlink() {
            return Err(format!(
                "{path} is a link. Pumas makes none there, and does not follow one from another \
                 drive"
            ));
        }
        if mounts.is_mount_point(entry.path()) {
            return Err(format!("{path} is another drive"));
        }
        let kind = entry.file_type();
        if !kind.is_file() && !kind.is_dir() {
            return Err(format!("{path} is neither a file nor a folder"));
        }
        if let Some(limit) = size_limit(entry.file_name()).filter(|_| kind.is_file()) {
            let size = entry
                .metadata()
                .map_err(|error| format!("{path} cannot be read: {error}"))?
                .len();
            if size > limit {
                return Err(format!(
                    "{path} takes {}, more than Pumas reads of such a file ({})",
                    super::bytes_text(size),
                    super::bytes_text(limit)
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_read_whole_has_a_limit() {
        for (name, limit) in [
            ("metadata.json", Some(MAX_RECORD_BYTES)),
            ("Metadata.JSON", Some(MAX_RECORD_BYTES)),
            ("config.json", Some(MAX_RECORD_BYTES)),
            (".pumas_download", Some(MAX_RECORD_BYTES)),
            ("chat_template.json", Some(MAX_READ_WHOLE_BYTES)),
            ("tokenizer.json", Some(MAX_READ_WHOLE_BYTES)),
            ("model.safetensors.index.json", Some(MAX_READ_WHOLE_BYTES)),
            ("chat_template.jinja", Some(MAX_READ_WHOLE_BYTES)),
            ("README.md", Some(MAX_READ_WHOLE_BYTES)),
            ("LICENSE", Some(MAX_READ_WHOLE_BYTES)),
            ("training-log.json", None),
            ("notes.txt", None),
            ("model.gguf", None),
        ] {
            assert_eq!(size_limit(name.as_ref()), limit, "{name}");
        }
    }
}
