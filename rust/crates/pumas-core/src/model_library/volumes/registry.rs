//! Volume registration, identity and online state.
//!
//! Registrations live in `<library root>/.pumas-volumes/volumes.json` on the
//! primary volume. Each registered directory carries a marker,
//! `.pumas-volume/volume.json`, naming its volume ID. A volume is online only
//! when its directory exists, holds the expected filesystem (by the
//! filesystem UUID on Linux, the volume UUID on macOS and the volume GUID on
//! Windows, where it has one) and carries the marker: an unmounted mount
//! point left on the root filesystem is never written to. The same name finds
//! the volume when it is mounted somewhere else or has another drive letter.

use super::drive_lock::{DriveLock, DriveLockError};
use super::filesystem::{admit_volume, FilesystemProbe};
use super::look::{read_small_file, MAX_MARKER_BYTES};
use super::main_drive::MARKER_PATIENCE;
use super::mounts::{MountList, MountSource};
use super::placement::same_path;
use super::types::{
    LibraryVolume, LibraryVolumeKind, LibraryVolumeState, VolumeOfflineCode, VolumeRefusal,
    VolumeRefusalCode,
};
use super::{LIBRARY_STATE_DIR, MARKER_FILENAME, REGISTRY_FILENAME, VOLUME_STATE_DIR};
use crate::error::{PumasError, Result};
use crate::metadata::{atomic_read_json, atomic_write_json};
use crate::model_library::download_recovery::{is_root_id_file, remove_empty_root};
use crate::platform::platform_display_path;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

const REGISTRY_VERSION: u32 = 1;

/// Serialises every change to the registry (and to markers) in this
/// process. A second process cannot write it: the library's instance
/// registry and root lock admit one primary.
static REGISTRY_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Held while the registry is read, checked and changed as one step.
pub(crate) struct RegistryGuard {
    _guard: std::sync::MutexGuard<'static, ()>,
}

pub(crate) fn lock_registry() -> RegistryGuard {
    RegistryGuard {
        _guard: match REGISTRY_LOCK.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        },
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RegisteredVolume {
    pub volume_id: String,
    pub label: String,
    /// The canonical directory as last seen.
    pub root: PathBuf,
    /// The filesystem's stable identity (see [`stable_identity`]), when it has
    /// one. A volume registered without it gets it when it is next online.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_identity: Option<u64>,
    /// `root` relative to its mount point, used to find the volume again
    /// when it is mounted somewhere else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mount_relative: Option<PathBuf>,
    pub registered_at: String,
}

/// A found drive a person does not want offered (ADR 0019 §7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DismissedOffer {
    /// The volume ID in the drive's marker. A drive whose marker gives none
    /// is known by its folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_id: Option<String>,
    /// The folder it was found in.
    pub root: PathBuf,
    pub dismissed_at: String,
}

impl DismissedOffer {
    pub(crate) fn covers(&self, volume_id: Option<&str>, root: &Path) -> bool {
        match (self.volume_id.as_deref(), volume_id) {
            (Some(dismissed), Some(found)) => dismissed == found,
            (None, None) => self.root == root,
            _ => false,
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct RegistryFile {
    version: u32,
    volumes: Vec<RegisteredVolume>,
    /// Added in v0.10.0. v0.9.0 ignores it, and loses it when it next saves.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    dismissed: Vec<DismissedOffer>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct VolumeMarker {
    pub(crate) volume_id: String,
    /// Where the owning library was when it last wrote the marker (shown in
    /// reasons; ownership is decided by `library_identity` where known).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) library_root: Option<PathBuf>,
    /// The owning library's root directory by filesystem and inode. A copy
    /// of the library has another inode; a remount at a new path keeps both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) library_identity: Option<LibraryIdentity>,
    /// The ID of the main library (its `.pumas-library-id.json`), in markers
    /// at the top of its drive written from v0.10.0 on, and in those of its
    /// other volumes written from v0.10.1 on. v0.10.0 reads it there, and
    /// leaves it out when it writes the marker again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) set_id: Option<String>,
    /// In a marker at the top of a drive that points to a library or volume
    /// in a deeper folder: where, relative to the folder the marker is in,
    /// with `/` between names (`.` for that folder itself). See
    /// [`super::main_drive`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) library_path: Option<String>,
}

/// A library root directory: its filesystem's stable identity and its file
/// number there. On Windows the filesystem is known by its serial number,
/// which it keeps when Windows is installed again; a volume GUID is not kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LibraryIdentity {
    volume: u64,
    inode: u64,
}

#[cfg(unix)]
pub(crate) fn library_identity(root: &Path) -> Option<LibraryIdentity> {
    use std::os::unix::fs::MetadataExt;
    let inode = std::fs::metadata(root).ok()?.ino();
    Some(LibraryIdentity {
        volume: stable_identity(root)?,
        inode,
    })
}

#[cfg(windows)]
pub(crate) fn library_identity(root: &Path) -> Option<LibraryIdentity> {
    let (volume, inode) = super::filesystem::windows_file_number(root).ok()?;
    // A filesystem that keeps no such number answers zero.
    (volume != 0 && inode != 0).then_some(LibraryIdentity { volume, inode })
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn library_identity(_root: &Path) -> Option<LibraryIdentity> {
    None
}

/// Whether the folder at `path` has the file number of `identity`. Linux names
/// only one drive of an original and its copy, so the filesystem's name does not
/// show that both are there.
fn is_numbered(path: &Path, identity: LibraryIdentity) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path).is_ok_and(|folder| folder.ino() == identity.inode)
    }
    #[cfg(not(unix))]
    {
        library_identity(path) == Some(identity)
    }
}

/// Whether two paths lead to one folder now, also when a copy of its drive is
/// connected, on which it has the same [`LibraryIdentity`].
fn same_folder(left: &Path, right: &Path) -> bool {
    #[cfg(unix)]
    let now = |path: &Path| {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path).ok().map(|it| (it.dev(), it.ino()))
    };
    #[cfg(not(unix))]
    let now = |path: &Path| Some((stable_identity(path)?, library_identity(path)?));
    now(left).is_some_and(|folder| now(right) == Some(folder))
}

/// A folder that was registered as a volume.
#[derive(Debug, Clone)]
pub(crate) struct AddedVolume {
    pub(crate) volume: RegisteredVolume,
    /// This library has it in its list already, so it knows what the last
    /// change on it was. The folder may be an older copy of the volume.
    pub(crate) continues: bool,
}

/// Where a registered volume is now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum VolumeResolution {
    Online {
        root: PathBuf,
    },
    Offline {
        code: VolumeOfflineCode,
        reason: String,
    },
}

impl VolumeResolution {
    pub(crate) fn online_root(&self) -> Option<&Path> {
        match self {
            Self::Online { root } => Some(root),
            Self::Offline { .. } => None,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct VolumeRegistry {
    library_root: PathBuf,
    identity: Option<LibraryIdentity>,
    /// Tests run both roots on one filesystem; production never does.
    allow_same_filesystem: bool,
    /// How registration reads filesystem facts and proves links work.
    probe: FilesystemProbe,
    /// Where a volume that is not at its recorded folder is looked for.
    mounts: MountSource,
}

/// Whether a volume's `library` has records or a model.
fn holds_models(library: &Path) -> bool {
    library.join(super::INDEX_FILENAME).exists()
        || (library.exists()
            && !super::homes::folders(library).is_ok_and(|folders| folders.is_empty()))
}

fn being_marked(root: &Path) -> VolumeRefusal {
    super::look::drive_in_use(root, &platform_display_path(root))
}

/// What can be proven about the library a marker names, seen from another
/// library.
enum OwnerStatus {
    /// It exists at its recorded directory and still registers the volume.
    Live(PathBuf),
    /// It provably no longer uses the volume.
    Gone,
    /// It cannot be checked now; the reason says why.
    Unknown(String),
}

impl VolumeRegistry {
    pub(crate) fn new(library_root: &Path, allow_same_filesystem: bool) -> Self {
        Self::with_identity(
            library_root,
            allow_same_filesystem,
            library_identity(library_root),
        )
    }

    pub(crate) fn with_identity(
        library_root: &Path,
        allow_same_filesystem: bool,
        identity: Option<LibraryIdentity>,
    ) -> Self {
        Self {
            library_root: library_root.to_path_buf(),
            identity,
            allow_same_filesystem,
            probe: FilesystemProbe::SYSTEM,
            mounts: MountSource::System,
        }
    }

    pub(crate) fn with_probe(mut self, probe: FilesystemProbe) -> Self {
        self.probe = probe;
        self
    }

    pub(crate) fn with_mounts(mut self, mounts: MountSource) -> Self {
        self.mounts = mounts;
        self
    }

    fn identity_of(&self, path: &Path) -> Option<u64> {
        (self.probe.identity)(path)
    }

    fn mounted(&self) -> MountList {
        self.mounts.list().unwrap_or_else(|error| {
            tracing::debug!(%error, "Could not list the mounted filesystems");
            MountList::default()
        })
    }

    /// Prove, before the folder is marked, that model files can be placed
    /// there: it is local, takes writes, and the library's drive can hold a
    /// link into it. The link is made in the library's state directory, on
    /// the same filesystem as every model directory.
    fn admit(&self, root: &Path, label: Option<&str>) -> Option<VolumeRefusal> {
        let state = self.state_dir();
        if let Err(error) = std::fs::create_dir_all(&state) {
            return Some(VolumeRefusal::new(
                VolumeRefusalCode::NotWritable,
                format!(
                    "the library's state directory {} cannot be created: {error}",
                    state.display()
                ),
            ));
        }
        // Probe where Pumas writes on a volume: its state directory (on
        // Windows, creating folders and files are separate rights). One
        // made only for the probe is removed when the folder is refused.
        let label = volume_label(label, root);
        if (self.probe.facts)(root).network {
            // Refused before anything is written to the share.
            return admit_volume(&self.probe, root, &state, &label).err();
        }
        let volume_state = root.join(VOLUME_STATE_DIR);
        let created = match std::fs::create_dir(&volume_state) {
            Ok(()) => true,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => false,
            Err(error) => {
                return Some(VolumeRefusal::new(
                    super::filesystem::write_failure_code(&error)
                        .unwrap_or(VolumeRefusalCode::NotWritable),
                    format!(
                        "{label} cannot be written ({error}); it may be mounted read-only, \
                         full or failing"
                    ),
                ));
            }
        };
        let refused = admit_volume(&self.probe, &volume_state, &state, &label).err();
        if refused.is_some() && created {
            let _ = std::fs::remove_dir(&volume_state);
        }
        refused
    }

    /// Whether this library owns the volume `marker` belongs to. A marker
    /// written before owners were recorded belongs to whoever holds it.
    pub(crate) fn owns(&self, marker: &VolumeMarker) -> bool {
        self.owns_registered(marker) && !self.only_has_its_number(marker)
    }

    /// The same for the marker of a volume that is, or was until now,
    /// registered here. Its ID does not matter then.
    fn owns_registered(&self, marker: &VolumeMarker) -> bool {
        match (marker.library_identity, self.identity) {
            (Some(owner), Some(here)) => owner == here && !self.is_a_copy(marker),
            _ => marker
                .library_root
                .as_deref()
                .is_none_or(|owner| owner == self.library_root),
        }
    }

    /// Whether this library's folder got the number of a deleted library, which
    /// `marker` names. ext4, for one, gives a number out again. A library that
    /// has the volume in its records is the one that `marker` means, whatever
    /// became of its ID.
    fn only_has_its_number(&self, marker: &VolumeMarker) -> bool {
        let (Some(owner), Some(_), Some(_)) = (
            marker.set_id.as_deref(),
            marker.library_identity,
            self.identity,
        ) else {
            return false;
        };
        self.library_id().as_deref() != Some(owner)
            && self.find(&marker.volume_id).is_ok_and(|it| it.is_none())
            && !self.knows_volume(&marker.volume_id)
    }

    /// The ID this library has now. One that is new may have none yet.
    fn library_id(&self) -> Option<String> {
        crate::model_library::library_id_at(&self.library_root).map(|id| id.to_string())
    }

    /// Whether the library that `marker` names is still where it was, and this
    /// one is on a copy of its drive. A library that is only at another place
    /// is not there any more.
    fn is_a_copy(&self, marker: &VolumeMarker) -> bool {
        let Some(owner) = marker.library_root.as_deref() else {
            return false;
        };
        if owner == self.library_root
            || !marker
                .library_identity
                .is_some_and(|identity| is_numbered(owner, identity))
            || same_folder(owner, &self.library_root)
        {
            return false;
        }
        // Another folder there can have the number: the tops of two drives do.
        let id = crate::model_library::library_id_at;
        match (id(owner), id(&self.library_root)) {
            (Some(there), Some(here)) => there == here,
            _ => owner.join(super::INDEX_FILENAME).is_file(),
        }
    }

    /// Whether the other library that owns `marker`'s volume still uses it.
    /// Anything that cannot be proven is `Unknown`, never `Gone`: a library
    /// on a drive that is away for this boot still links to the volume.
    fn owner_status(&self, marker: &VolumeMarker) -> OwnerStatus {
        let Some(owner) = marker.library_root.as_deref() else {
            return OwnerStatus::Unknown("the marker does not say where that library is".into());
        };
        if owner == self.library_root {
            // This library now stands where the owner stood: it replaced it.
            return OwnerStatus::Gone;
        }
        match std::fs::metadata(owner) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return OwnerStatus::Unknown(format!("{} is not a directory", owner.display()))
            }
            Err(error) => {
                return OwnerStatus::Unknown(format!(
                "{} cannot be reached ({error}); its drive may be unplugged or mounted elsewhere",
                owner.display()
            ))
            }
        }
        if marker
            .library_identity
            .is_some_and(|identity| !is_numbered(owner, identity))
        {
            return OwnerStatus::Unknown(format!(
                "{} is now another directory than the library that owns the volume",
                owner.display()
            ));
        }
        // Linux may name only a copy of its drive, and then this cannot be told
        // from another folder with the same number.
        let certain = marker
            .library_identity
            .is_none_or(|identity| library_identity(owner) == Some(identity));
        let other = VolumeRegistry::new(owner, self.allow_same_filesystem);
        match other.load() {
            Ok(volumes) if volumes.iter().any(|v| v.volume_id == marker.volume_id) => {
                OwnerStatus::Live(owner.to_path_buf())
            }
            Ok(_) if !certain => OwnerStatus::Unknown(format!(
                "{} may be another directory than the library that owns the volume",
                owner.display()
            )),
            // Its registry may be lost while its models still link to the
            // volume: its payload records say so. Unreadable records prove
            // nothing either way.
            Ok(_) => match other.records_name_volume(&marker.volume_id) {
                Ok(false) => OwnerStatus::Gone,
                Ok(true) => OwnerStatus::Unknown(
                    "it does not register the volume, but its records still name models with \
                     files on it (its volume registry may have been lost)"
                        .into(),
                ),
                Err(why) => OwnerStatus::Unknown(why),
            },
            Err(error) => {
                OwnerStatus::Unknown(format!("its volume records cannot be read: {error}"))
            }
        }
    }

    /// Bring an online volume's marker up to date: record this library's
    /// identity and ID where an older marker has none, and its current root
    /// path.
    pub(crate) fn refresh_marker(&self, volume: &RegisteredVolume, root: &Path) {
        // Never downgrade a marker: without this library's identity, ownership
        // could not be recorded, only guessed by path.
        if self.identity.is_none() {
            return;
        }
        let Ok(Some(marker)) = read_marker(&marker_path(root)) else {
            return;
        };
        // A marker with no recorded owner is claimed only by a library whose
        // payload records name the volume, or by registering the folder again.
        let recorded_owner = marker.library_root.is_some() || marker.library_identity.is_some();
        if marker.volume_id != volume.volume_id
            || !self.owns(&marker)
            || (!recorded_owner && !self.knows_volume(&volume.volume_id))
        {
            return;
        }
        let current = marker.library_identity == self.identity
            && marker.library_root.as_deref() == Some(self.library_root.as_path());
        if current && self.library_id().is_none_or(|id| marker.set_id == Some(id)) {
            return;
        }
        let _guard = lock_registry();
        // Another Pumas is at it: the next report does this.
        let Ok(_lock) = DriveLock::alone(&root.join(VOLUME_STATE_DIR), Duration::ZERO) else {
            return;
        };
        if !matches!(read_marker(&marker_path(root)), Ok(Some(now)) if now == marker) {
            return;
        }
        match write_marker(root, &volume.volume_id, self) {
            Ok(()) => {}
            // A drive that takes no writes works without the ID.
            Err(error) if current => {
                tracing::debug!(%error, root = %root.display(), "A library volume marker stays without the ID of its library");
            }
            Err(error) => {
                tracing::warn!(%error, root = %root.display(), "Could not update a library volume marker");
            }
        }
    }

    pub(crate) fn state_dir(&self) -> PathBuf {
        self.library_root.join(LIBRARY_STATE_DIR)
    }

    fn registry_path(&self) -> PathBuf {
        self.state_dir().join(REGISTRY_FILENAME)
    }

    pub(crate) fn load(&self) -> Result<Vec<RegisteredVolume>> {
        Ok(self.load_file()?.volumes)
    }

    /// The offers of found drives a person dismissed.
    pub(crate) fn dismissed(&self) -> Result<Vec<DismissedOffer>> {
        Ok(self.load_file()?.dismissed)
    }

    /// Remember, or forget, that the offer of a found drive was dismissed.
    pub(crate) fn set_dismissed(
        &self,
        volume_id: Option<&str>,
        root: &Path,
        dismissed: bool,
    ) -> Result<()> {
        let _guard = lock_registry();
        let mut file = self.load_file()?;
        let covered = file
            .dismissed
            .iter()
            .any(|offer| offer.covers(volume_id, root));
        if covered == dismissed {
            return Ok(());
        }
        file.dismissed
            .retain(|offer| !offer.covers(volume_id, root));
        if dismissed {
            file.dismissed.push(DismissedOffer {
                volume_id: volume_id.map(str::to_string),
                root: root.to_path_buf(),
                dismissed_at: chrono::Utc::now().to_rfc3339(),
            });
        }
        self.save_file(&file)
    }

    fn load_file(&self) -> Result<RegistryFile> {
        let path = self.registry_path();
        if !path.exists() {
            return Ok(RegistryFile {
                version: REGISTRY_VERSION,
                ..RegistryFile::default()
            });
        }
        let file: RegistryFile = atomic_read_json(&path)?.unwrap_or_default();
        if file.version != REGISTRY_VERSION {
            return Err(PumasError::Validation {
                field: "library_volumes".into(),
                message: format!(
                    "{} has version {}, this Pumas reads version {REGISTRY_VERSION}",
                    path.display(),
                    file.version
                ),
            });
        }
        Ok(file)
    }

    /// Record the volumes, keeping everything else the file holds.
    fn save(&self, volumes: &[RegisteredVolume]) -> Result<()> {
        let mut file = self.load_file()?;
        file.volumes = volumes.to_vec();
        self.save_file(&file)
    }

    fn save_file(&self, file: &RegistryFile) -> Result<()> {
        std::fs::create_dir_all(self.state_dir())
            .map_err(|error| PumasError::io_with_path(error, self.state_dir()))?;
        atomic_write_json(
            &self.registry_path(),
            file,
            // A lost registry is also recoverable: registering the directory
            // again adopts its marker.
            true,
        )
    }

    pub(crate) fn find(&self, volume_id: &str) -> Result<Option<RegisteredVolume>> {
        Ok(self
            .load()?
            .into_iter()
            .find(|volume| volume.volume_id == volume_id))
    }

    #[cfg(test)]
    pub(crate) fn register(
        &self,
        path: &Path,
        label: Option<&str>,
        take_over: bool,
    ) -> Result<std::result::Result<RegisteredVolume, VolumeRefusal>> {
        let added = self.add(path, label, take_over)?;
        Ok(added.map(|added| added.volume))
    }

    /// Register `path` as a library volume, or refuse with a reason.
    pub(crate) fn add(
        &self,
        path: &Path,
        label: Option<&str>,
        take_over: bool,
    ) -> Result<std::result::Result<AddedVolume, VolumeRefusal>> {
        let refuse = |code, reason: String| Ok(Err(VolumeRefusal::new(code, reason)));
        let shown = path.display();
        if !path.is_absolute() {
            return refuse(
                VolumeRefusalCode::NotAbsolute,
                format!("{shown} is not an absolute path; give the full path of the folder"),
            );
        }
        let metadata = match std::fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return refuse(
                    VolumeRefusalCode::NotFound,
                    format!("{shown} does not exist"),
                );
            }
            Err(error) => {
                return refuse(
                    VolumeRefusalCode::NotFound,
                    format!("{shown} cannot be read: {error}"),
                );
            }
        };
        if !metadata.is_dir() {
            return refuse(
                VolumeRefusalCode::NotADirectory,
                format!("{shown} is not a directory"),
            );
        }
        let root = path
            .canonicalize()
            .map_err(|error| PumasError::io_with_path(error, path))?;
        if root.starts_with(&self.library_root) || self.library_root.starts_with(&root) {
            return refuse(
                VolumeRefusalCode::InsideLibrary,
                format!(
                    "{} overlaps the library at {}; choose a directory outside it",
                    root.display(),
                    self.library_root.display()
                ),
            );
        }
        if !self.allow_same_filesystem && same_filesystem(&root, &self.library_root)? {
            return refuse(
                VolumeRefusalCode::SameVolumeAsPrimary,
                format!(
                    "{} is on the same filesystem as the library; a volume must be another filesystem",
                    root.display()
                ),
            );
        }
        // A drive that this library has never seen is looked through first,
        // which can take a while.
        let mut looked_through = None;
        if let Ok(Some(marker)) = read_marker(&marker_path(&root)) {
            let volumes = self.load()?;
            // One without a library of its own is only told apart below.
            let library = root.join(VOLUME_STATE_DIR).join(super::VOLUME_LIBRARY_DIR);
            if marker.library_path.is_none()
                && library.join(super::INDEX_FILENAME).is_file()
                && self.is_a_strangers(&marker, &volumes)
            {
                let refusal =
                    self.not_ours(&marker, &volumes, &root, take_over, Some(&marker.volume_id));
                if let Some(refusal) = refusal {
                    return Ok(Err(refusal));
                }
                match self.look_through(&root) {
                    Ok(volume_id) => looked_through = Some(volume_id),
                    Err(refusal) => return Ok(Err(refusal)),
                }
            }
        }
        let looked_through = looked_through.as_deref();
        let _guard = lock_registry();
        let mut volumes = self.load()?;
        let state = root.join(VOLUME_STATE_DIR);
        let read = || {
            read_marker(&marker_path(&root)).map_err(|error| {
                VolumeRefusal::new(
                    VolumeRefusalCode::NotWritable,
                    format!("{} cannot be read: {error}", marker_path(&root).display()),
                )
            })
        };
        // Nothing is written, and that includes a lock, to a folder that is
        // refused for what it is.
        let marker = match read() {
            Ok(marker) => marker,
            Err(refusal) => return Ok(Err(refusal)),
        };
        if let Some(marker) = &marker {
            if let Some(volume) = self.follow_to(marker, &mut volumes, &root)? {
                return Ok(Ok(AddedVolume {
                    volume,
                    continues: true,
                }));
            }
            if let Some(refusal) = self.not_ours(marker, &volumes, &root, take_over, looked_through)
            {
                return Ok(Err(refusal));
            }
        } else {
            if let Some(existing) = volumes.iter().find(|volume| volume.root == root) {
                return refuse(
                    VolumeRefusalCode::AlreadyRegistered,
                    format!(
                        "{} is already registered as \"{}\"",
                        root.display(),
                        existing.label
                    ),
                );
            }
            if let Some(refusal) = self.admit(&root, label) {
                return Ok(Err(refusal));
            }
            if let Err(error) = std::fs::create_dir_all(&state) {
                return refuse(
                    VolumeRefusalCode::NotWritable,
                    format!("{} is not writable: {error}", root.display()),
                );
            }
        }
        // Held from here until the marker is written.
        let lock = match DriveLock::alone(&state, MARKER_PATIENCE) {
            Ok(lock) => lock,
            Err(DriveLockError::Io(error)) => {
                return refuse(
                    VolumeRefusalCode::NotWritable,
                    format!("{} cannot be locked: {error}", state.display()),
                )
            }
            Err(DriveLockError::Held | DriveLockError::Gone) => {
                return Ok(Err(being_marked(&root)))
            }
        };
        match read() {
            Ok(now) if now == marker => {}
            Ok(_) => return Ok(Err(being_marked(&root))),
            Err(refusal) => return Ok(Err(refusal)),
        }
        if let Some(marker) = marker {
            // The owner may have come back while this waited for the lock.
            if let Some(refusal) =
                self.not_ours(&marker, &volumes, &root, take_over, looked_through)
            {
                return Ok(Err(refusal));
            }
            let existing = volumes
                .iter()
                .position(|volume| volume.volume_id == marker.volume_id);
            // A volume of this library: its registration was lost, or the
            // library moved or was restored and the library that owned it is
            // gone. Adopt it under its own ID, so the links into it and the
            // payload records stay valid. It already holds model files, so
            // it is adopted even where new files could not be placed now
            // (network, no links): its models must be able to move home.
            // Each move to it is checked on its own. Adopting still rewrites
            // the marker, so a read-only volume cannot be adopted.
            let adopted = self.adopt(&mut volumes, existing, &root, &marker.volume_id, label)?;
            return Ok(adopted.map(|volume| AddedVolume {
                volume,
                continues: existing.is_some(),
            }));
        }
        let volume_id = uuid::Uuid::new_v4().to_string();
        if let Err(error) = write_marker(&root, &volume_id, self) {
            return refuse(
                VolumeRefusalCode::NotWritable,
                format!("{} is not writable: {error}", root.display()),
            );
        }
        let label = volume_label(label, &root);
        let volume = RegisteredVolume {
            volume_id,
            label,
            volume_identity: self.identity_of(&root),
            mount_relative: mount_relative(&self.mounted(), &root),
            root,
            registered_at: chrono::Utc::now().to_rfc3339(),
        };
        volumes.push(volume.clone());
        if let Err(error) = self.save(&volumes) {
            // Leave no marker for a registration that was not recorded.
            let _ = std::fs::remove_file(marker_path(&volume.root));
            lock.remove_empty_folder(&state);
            return Err(error);
        }
        Ok(Ok(AddedVolume {
            volume,
            continues: false,
        }))
    }

    /// The registered volume that `marker` names, when it is not found where
    /// it was: v0.9.0 registered it by its path, or its filesystem has another
    /// name now (Windows installed again, restored to another drive). From here
    /// on it is known by the name it has. The links into it are pointed to
    /// `root` the next time the volumes are looked at.
    fn follow_to(
        &self,
        marker: &VolumeMarker,
        volumes: &mut [RegisteredVolume],
        root: &Path,
    ) -> Result<Option<RegisteredVolume>> {
        let recorded_owner = marker.library_root.is_some() || marker.library_identity.is_some();
        let known = volumes
            .iter()
            .position(|volume| volume.volume_id == marker.volume_id);
        let Some(index) = known.filter(|_| recorded_owner && self.owns(marker)) else {
            return Ok(None);
        };
        if self.resolve(&volumes[index]).online_root().is_some() {
            return Ok(None);
        }
        let place = mount_relative(&self.mounted(), root);
        let (Some(identity), Some(relative)) = (self.identity_of(root), place) else {
            return Ok(None);
        };
        volumes[index].volume_identity = Some(identity);
        volumes[index].mount_relative = Some(relative);
        self.save(volumes)?;
        Ok(Some(volumes[index].clone()))
    }

    /// Whether this library has never had the volume that `marker` names.
    fn is_a_strangers(&self, marker: &VolumeMarker, volumes: &[RegisteredVolume]) -> bool {
        let recorded_owner = marker.library_root.is_some() || marker.library_identity.is_some();
        !volumes
            .iter()
            .any(|volume| volume.volume_id == marker.volume_id)
            && !(recorded_owner && self.owns(marker))
            && !self.knows_volume(&marker.volume_id)
    }

    /// Look through the volume of another library at `root` before it is
    /// added to this one (ADR 0019 §8), and return its ID.
    fn look_through(&self, root: &Path) -> std::result::Result<String, VolumeRefusal> {
        let mounts = self.mounts.list().map_err(|error| {
            VolumeRefusal::new(
                VolumeRefusalCode::NotFound,
                format!("the mounted drives could not be listed: {error}"),
            )
        })?;
        let shown = platform_display_path(root);
        let scratch = self.state_dir();
        let volume_id =
            super::alone::look_through(root, &shown, &scratch, &mounts, super::alone::LOOK_LIMIT)?;
        let payloads = root.join(VOLUME_STATE_DIR).join(super::PAYLOADS_DIR);
        // A folder without a record is a download that is not finished. It
        // stays there, and no model of that library needs it.
        let unfinished = |entry: &std::fs::DirEntry| {
            let record = entry.path().join(super::journal::PAYLOAD_RECORD);
            is_root_id_file(entry)
                || std::fs::symlink_metadata(record)
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        };
        let left = std::fs::read_dir(&payloads).is_ok_and(|mut entries| {
            entries.any(|entry| !entry.is_ok_and(|entry| unfinished(&entry)))
        });
        if left {
            return Err(VolumeRefusal::new(
                VolumeRefusalCode::MarkerConflict,
                format!(
                    "{shown} still holds files of models whose details are only with the library \
                     it belongs to. Open that library once with this version of Pumas while the \
                     drive is connected"
                ),
            ));
        }
        Ok(volume_id)
    }

    /// Why this library may not have the volume at `root` that `marker` names.
    /// `looked_through` is the volume that [`Self::look_through`] found usable.
    fn not_ours(
        &self,
        marker: &VolumeMarker,
        volumes: &[RegisteredVolume],
        root: &Path,
        take_over: bool,
        looked_through: Option<&str>,
    ) -> Option<VolumeRefusal> {
        let refused = |code, reason: String| Some(VolumeRefusal::new(code, reason));
        if marker.library_path.is_some() {
            // The top of another library's main drive (ADR 0019 §7): its
            // marker is how that library is found, so it stays.
            return refused(
                VolumeRefusalCode::MarkerConflict,
                format!(
                    "{} is marked as the drive of the Pumas library in {}. Choose or make \
                     another folder on this drive",
                    root.display(),
                    marker.library_root.as_deref().map_or_else(
                        || "one of its folders".to_string(),
                        |owner| owner.display().to_string()
                    )
                ),
            );
        }
        let existing = volumes
            .iter()
            .position(|volume| volume.volume_id == marker.volume_id);
        // A marker that records no owner is treated as this library's
        // only when this library knows the volume.
        let recorded_owner = marker.library_root.is_some() || marker.library_identity.is_some();
        let owned_here = recorded_owner && self.owns(marker);
        if let (Some(index), true) = (existing, owned_here) {
            return refused(
                VolumeRefusalCode::AlreadyRegistered,
                format!(
                    "{} is already registered as \"{}\"",
                    root.display(),
                    volumes[index].label
                ),
            );
        }
        let strangers = self.is_a_strangers(marker, volumes);
        if strangers && looked_through != Some(marker.volume_id.as_str()) {
            return refused(
                VolumeRefusalCode::MarkerConflict,
                format!(
                    "{} is library volume {} of another Pumas library, and this library has no \
                     record of it. Its {} folder holds model files of that library; \
                     deleting it deletes those models' weights",
                    root.display(),
                    marker.volume_id,
                    root.join(VOLUME_STATE_DIR).display()
                ),
            );
        }
        if !owned_here && recorded_owner {
            // Taking a volume from a library that still links to it would
            // let this library remove model files that library still uses.
            match self.owner_status(marker) {
                OwnerStatus::Live(owner) => {
                    return refused(
                        VolumeRefusalCode::MarkerConflict,
                        format!(
                            "{} belongs to the library at {}, which still uses it. Use that \
                             library, or remove the volume there first; a second library \
                             must not take over a volume another library's models link to",
                            root.display(),
                            owner.display()
                        ),
                    );
                }
                // A volume with its own records keeps them (ADR 0019 §4).
                OwnerStatus::Unknown(why) if strangers && !take_over => {
                    return refused(
                        VolumeRefusalCode::OwnerUnconfirmed,
                        format!(
                            "{} belongs to the library at {}, which cannot be checked: {why}. \
                             Its models can be used in one library at a time. In that library \
                             they are unavailable until the drive is added there again",
                            root.display(),
                            marker.library_root.as_deref().map_or_else(
                                || "another path".to_string(),
                                |owner| owner.display().to_string()
                            )
                        ),
                    );
                }
                OwnerStatus::Unknown(why) if !take_over => {
                    return refused(
                        VolumeRefusalCode::OwnerUnconfirmed,
                        format!(
                            "{} belongs to the library at {}, which cannot be checked: {why}. \
                             Connect that library's drive so Pumas can check it. Take the \
                             volume over only if that library no longer exists: if it does, \
                             this library could remove files its models link to",
                            root.display(),
                            marker.library_root.as_deref().map_or_else(
                                || "another path".to_string(),
                                |owner| owner.display().to_string()
                            )
                        ),
                    );
                }
                OwnerStatus::Unknown(why) => {
                    tracing::warn!(root = %root.display(), %why, "Taking over a library volume whose owner cannot be checked");
                }
                OwnerStatus::Gone => {}
            }
        }
        None
    }

    /// Whether this library's payload records name `volume_id`; an error
    /// when they cannot all be read.
    fn records_name_volume(&self, volume_id: &str) -> std::result::Result<bool, String> {
        let dir = self.state_dir().join(super::PAYLOADS_DIR);
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(format!("{} cannot be read: {error}", dir.display())),
        };
        for entry in entries {
            let path = entry
                .map_err(|error| format!("{} cannot be read: {error}", dir.display()))?
                .path();
            let value = std::fs::read(&path)
                .map_err(|error| error.to_string())
                .and_then(|bytes| {
                    serde_json::from_slice::<serde_json::Value>(&bytes)
                        .map_err(|error| error.to_string())
                })
                .map_err(|error| format!("{} cannot be read: {error}", path.display()))?;
            if value.get("volume_id").and_then(|id| id.as_str()) == Some(volume_id) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn knows_volume(&self, volume_id: &str) -> bool {
        let Ok(entries) = std::fs::read_dir(self.state_dir().join(super::PAYLOADS_DIR)) else {
            return false;
        };
        entries.filter_map(|entry| entry.ok()).any(|entry| {
            std::fs::read(entry.path())
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .and_then(|value| value.get("volume_id")?.as_str().map(str::to_string))
                .is_some_and(|id| id == volume_id)
        })
    }

    fn adopt(
        &self,
        volumes: &mut Vec<RegisteredVolume>,
        existing: Option<usize>,
        root: &Path,
        volume_id: &str,
        label: Option<&str>,
    ) -> Result<std::result::Result<RegisteredVolume, VolumeRefusal>> {
        if let Err(error) = write_marker(root, volume_id, self) {
            return Ok(Err(VolumeRefusal::new(
                VolumeRefusalCode::NotWritable,
                format!("{} is not writable: {error}", root.display()),
            )));
        }
        let volume = match existing {
            Some(index) => {
                let volume = &mut volumes[index];
                volume.root = root.to_path_buf();
                volume.volume_identity = self.identity_of(root);
                volume.mount_relative = mount_relative(&self.mounted(), root);
                if label.is_some_and(|label| !label.trim().is_empty()) {
                    volume.label = volume_label(label, root);
                }
                volume.clone()
            }
            None => {
                let volume = RegisteredVolume {
                    volume_id: volume_id.to_string(),
                    label: volume_label(label, root),
                    volume_identity: self.identity_of(root),
                    mount_relative: mount_relative(&self.mounted(), root),
                    root: root.to_path_buf(),
                    registered_at: chrono::Utc::now().to_rfc3339(),
                };
                volumes.push(volume.clone());
                volume
            }
        };
        self.save(volumes)?;
        tracing::info!(
            volume_id,
            root = %root.display(),
            "Adopted a library volume of this library"
        );
        Ok(Ok(volume))
    }

    /// Remove a registration, and touch nothing on the volume. The caller has
    /// proven under `_guard` that no model or move uses it.
    pub(crate) fn forget(
        &self,
        _guard: &RegistryGuard,
        volume_id: &str,
    ) -> Result<Option<RegisteredVolume>> {
        let mut volumes = self.load()?;
        let Some(position) = volumes
            .iter()
            .position(|volume| volume.volume_id == volume_id)
        else {
            return Ok(None);
        };
        let volume = volumes.remove(position);
        self.save(&volumes)?;
        Ok(Some(volume))
    }

    /// Whether the marker at `root` names `volume_id`, whatever drive that is.
    pub(crate) fn is_marked(root: &Path, volume_id: &str) -> bool {
        read_marker(&marker_path(root))
            .is_ok_and(|marker| marker.is_some_and(|marker| marker.volume_id == volume_id))
    }

    /// Remove a registration and its marker. The caller holds `guard` and
    /// has proven under it that no model or move uses the volume.
    pub(crate) fn unregister(
        &self,
        guard: &RegistryGuard,
        volume_id: &str,
    ) -> Result<Option<RegisteredVolume>> {
        let Some(volume) = self.forget(guard, volume_id)? else {
            return Ok(None);
        };
        if let VolumeResolution::Online { root } = self.resolve(&volume) {
            let state = root.join(VOLUME_STATE_DIR);
            // It may have another owner by now: another library that saw that
            // this one no longer uses it. Whoever holds the lock writes the
            // marker, and then it is theirs. A marker that stays is this
            // library's own when the volume is added again.
            let ours = |marker: &VolumeMarker| {
                marker.volume_id == volume_id && self.owns_registered(marker)
            };
            let kept = |why: &dyn std::fmt::Display| {
                tracing::warn!(
                    root = %root.display(),
                    %why,
                    "The marker of a removed library volume stays on its drive"
                );
            };
            match DriveLock::alone(&state, MARKER_PATIENCE) {
                Ok(lock) => match read_marker(&marker_path(&root)) {
                    // Whoever had it open by itself meanwhile added a model.
                    Ok(Some(_)) if holds_models(&state.join(super::VOLUME_LIBRARY_DIR)) => {
                        kept(&"it holds a library");
                    }
                    Ok(Some(marker)) if ours(&marker) => {
                        // Only Pumas's own, now empty, directories are removed.
                        if let Err(error) = std::fs::remove_file(marker_path(&root)) {
                            kept(&error);
                        }
                        remove_empty_root(&state.join(super::PAYLOADS_DIR));
                        let _ = std::fs::remove_dir(state.join(super::STAGING_DIR));
                        lock.remove_empty_folder(&state);
                    }
                    Ok(Some(_)) => kept(&"it is another library's now"),
                    Ok(None) => {}
                    Err(error) => kept(&error),
                },
                Err(DriveLockError::Gone) => {}
                Err(error) => kept(&error),
            }
        }
        Ok(Some(volume))
    }

    /// Whether what is recorded about finding `volume` again is out of date,
    /// now that it is online at `root`: a new mount point, a registration
    /// made before its platform had a stable identity, or a Windows that was
    /// installed again and named the volume anew.
    pub(crate) fn place_is_outdated(&self, volume: &RegisteredVolume, root: &Path) -> bool {
        !same_path(&volume.root, root)
            || self.identity_of(root).is_some_and(|identity| {
                volume.volume_identity != Some(identity)
                    || (volume.mount_relative.is_none()
                        && mount_relative(&self.mounted(), root).is_some())
            })
    }

    /// Record where a volume was found online, and how to find it again.
    pub(crate) fn record_place(&self, volume_id: &str, root: &Path) -> Result<()> {
        let _guard = lock_registry();
        let mut volumes = self.load()?;
        let Some(volume) = volumes
            .iter_mut()
            .find(|volume| volume.volume_id == volume_id)
        else {
            return Ok(());
        };
        // The drive may have been changed for another one since it was found.
        // Only the name of the one that has the marker is recorded.
        let identity = self.identity_of(root);
        let relative = mount_relative(&self.mounted(), root);
        let still_there = check_root(volume, root, self).online_root().is_some()
            && self.identity_of(root) == identity;
        let another = match (volume.volume_identity, identity) {
            (Some(recorded), Some(found)) => self.is_another_filesystem(recorded, found),
            _ => false,
        };
        if !still_there || another {
            return Err(PumasError::Other(format!(
                "the drive at {} changed while it was looked at",
                root.display()
            )));
        }
        volume.root = root.to_path_buf();
        // What cannot be read now stays as it was recorded.
        if identity.is_some() {
            volume.volume_identity = identity;
            volume.mount_relative = relative.or(volume.mount_relative.take());
        }
        self.save(&volumes)
    }

    /// Where `volume` is reachable now, or why it is not.
    pub(crate) fn resolve(&self, volume: &RegisteredVolume) -> VolumeResolution {
        let at_registered = check_root(volume, &volume.root, self);
        if at_registered.online_root().is_some() {
            return at_registered;
        }
        // One filesystem can be mounted at several places, and a copy of a
        // drive has its name: the marker decides.
        self.found_by_identity(volume)
            .into_iter()
            .map(|root| check_root(volume, &root, self))
            .find(|found| found.online_root().is_some())
            .unwrap_or(at_registered)
    }

    /// What each place of the volume's filesystem says, its own first.
    pub(crate) fn resolve_everywhere(
        &self,
        volume: &RegisteredVolume,
    ) -> Vec<(PathBuf, VolumeResolution)> {
        std::iter::once(volume.root.clone())
            .chain(self.found_by_identity(volume))
            .map(|root| {
                let found = check_root(volume, &root, self);
                (root, found)
            })
            .collect()
    }

    /// The other places the volume's filesystem is mounted at now.
    fn found_by_identity(&self, volume: &RegisteredVolume) -> Vec<PathBuf> {
        let (Some(identity), Some(relative)) = (volume.volume_identity, &volume.mount_relative)
        else {
            return Vec::new();
        };
        self.mounted()
            .disks()
            .filter(|mount| self.identity_of_mount(mount) == Some(identity))
            .map(|mount| {
                let found = mount.point.join(relative);
                // In the form registered roots and links have.
                found.canonicalize().unwrap_or(found)
            })
            .filter(|found| *found != volume.root)
            .collect()
    }

    /// Whether `found`, the identity of the filesystem at a registered root,
    /// proves that it is not the volume's.
    fn is_another_filesystem(&self, expected: u64, found: u64) -> bool {
        // A name that a renaming system no longer uses says nothing; the
        // marker then decides alone. Without the list nobody can say that.
        found != expected
            && (!self.probe.renames
                || self.mounts.list().map_or(true, |mounts| {
                    mounts
                        .disks()
                        .any(|mount| self.identity_of_mount(mount) == Some(expected))
                }))
    }

    /// The name of a mounted filesystem, without opening its drive where the
    /// list of mounts has it.
    fn identity_of_mount(&self, mount: &super::mounts::Mount) -> Option<u64> {
        guid_of(mount).or_else(|| self.identity_of(&mount.point))
    }

    /// The report row for a registered volume.
    pub(crate) fn describe(
        &self,
        volume: &RegisteredVolume,
        resolution: &VolumeResolution,
        model_count: u32,
        payload_bytes: u64,
    ) -> LibraryVolume {
        let (state, root, offline_code, offline_reason) = match resolution {
            VolumeResolution::Online { root } => {
                (LibraryVolumeState::Online, root.clone(), None, None)
            }
            VolumeResolution::Offline { code, reason } => (
                LibraryVolumeState::Offline,
                volume.root.clone(),
                Some(*code),
                Some(reason.clone()),
            ),
        };
        let (total_bytes, available_bytes) = match state {
            LibraryVolumeState::Online => space(&root),
            LibraryVolumeState::Offline => (None, None),
        };
        LibraryVolume {
            volume_id: volume.volume_id.clone(),
            kind: LibraryVolumeKind::Additional,
            label: volume.label.clone(),
            root: platform_display_path(&root),
            state,
            offline_category: offline_code.map(VolumeOfflineCode::category),
            offline_code,
            offline_reason,
            total_bytes,
            available_bytes,
            model_count,
            payload_bytes,
            changes_refused: None,
            completing: None,
        }
    }
}

pub(crate) fn space(root: &Path) -> (Option<u64>, Option<u64>) {
    (fs2::total_space(root).ok(), fs2::available_space(root).ok())
}

pub(super) fn marker_path(root: &Path) -> PathBuf {
    root.join(VOLUME_STATE_DIR).join(MARKER_FILENAME)
}

pub(super) fn read_marker(path: &Path) -> std::io::Result<Option<VolumeMarker>> {
    read_small_file(path, MAX_MARKER_BYTES)
        .map_err(|refusal| std::io::Error::other(refusal.reason))?
        .map(|bytes| serde_json::from_slice(&bytes).map_err(std::io::Error::other))
        .transpose()
}

fn write_marker(root: &Path, volume_id: &str, owner: &VolumeRegistry) -> Result<()> {
    let state = root.join(VOLUME_STATE_DIR);
    std::fs::create_dir_all(&state).map_err(|error| PumasError::io_with_path(error, &state))?;
    atomic_write_json(
        &state.join(MARKER_FILENAME),
        &VolumeMarker {
            volume_id: volume_id.to_string(),
            library_root: Some(owner.library_root.clone()),
            library_identity: owner.identity,
            set_id: owner.library_id(),
            library_path: None,
        },
        false,
    )?;
    super::journal::sync_dir(root)
}

pub(super) fn volume_label(label: Option<&str>, root: &Path) -> String {
    label
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .map(str::to_string)
        .or_else(|| {
            root.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| root.display().to_string())
}

fn check_root(
    volume: &RegisteredVolume,
    root: &Path,
    registry: &VolumeRegistry,
) -> VolumeResolution {
    let offline = |code, reason: String| VolumeResolution::Offline { code, reason };
    match std::fs::metadata(root) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => {
            return offline(
                VolumeOfflineCode::RootMissing,
                format!("{} is not a directory", root.display()),
            )
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return offline(
                VolumeOfflineCode::RootMissing,
                format!(
                    "{} is not there; the drive may be unplugged or unmounted",
                    root.display()
                ),
            )
        }
        Err(error) => {
            return offline(
                VolumeOfflineCode::Unreadable,
                format!("{} cannot be read: {error}", root.display()),
            )
        }
    }
    if let (Some(expected), Some(actual)) = (volume.volume_identity, registry.identity_of(root)) {
        if registry.is_another_filesystem(expected, actual) {
            return offline(
                VolumeOfflineCode::DifferentFilesystem,
                format!(
                    "{} holds a different filesystem than the registered volume; it is probably not mounted",
                    root.display()
                ),
            );
        }
    }
    match read_marker(&marker_path(root)) {
        Ok(Some(marker))
            if marker.volume_id == volume.volume_id && !registry.owns_registered(&marker) =>
        {
            offline(
                VolumeOfflineCode::LibraryMismatch,
                format!(
                    "{} belongs to the library at {}. If this library is a copy, use the \
                     original. If this library replaced that one (restored from a backup, or \
                     moved to another drive), add the folder again here; that is refused while \
                     the other library still uses it",
                    root.display(),
                    marker.library_root.as_deref().map_or_else(
                        || "another path".to_string(),
                        |owner| owner.display().to_string()
                    )
                ),
            )
        }
        Ok(Some(marker)) if marker.volume_id == volume.volume_id => VolumeResolution::Online {
            root: root.to_path_buf(),
        },
        Ok(Some(marker)) => offline(
            VolumeOfflineCode::MarkerMismatch,
            format!(
                "{} is marked as volume {}, not {}",
                root.display(),
                marker.volume_id,
                volume.volume_id
            ),
        ),
        Ok(None) => offline(
            VolumeOfflineCode::MarkerMissing,
            format!(
                "{} has no Pumas volume marker; it is probably not the registered volume",
                root.display()
            ),
        ),
        Err(error) => offline(
            VolumeOfflineCode::Unreadable,
            format!(
                "the volume marker in {} cannot be read: {error}",
                root.display()
            ),
        ),
    }
}

#[cfg(unix)]
fn device(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|metadata| metadata.dev())
}

/// The identity of `path`'s filesystem that it keeps wherever it is mounted:
/// its UUID (Linux, macOS) or volume GUID (Windows). `None` when it has none
/// (its device number may change).
#[cfg(unix)]
pub(super) fn stable_identity(path: &Path) -> Option<u64> {
    crate::model_library::current_stable_volume(device(path)?)
}

#[cfg(windows)]
pub(super) fn stable_identity(path: &Path) -> Option<u64> {
    let path = path.canonicalize().ok()?;
    let (mount, _) = MountSource::System.list().ok()?.drive_of(&path)?;
    guid_of(&mount)
}

/// The volume GUID in the name Windows has for a mount: `\\?\Volume{GUID}\`.
#[cfg(windows)]
fn guid_of(mount: &super::mounts::Mount) -> Option<u64> {
    let (_, guid) = mount.token.split_once("Volume{")?;
    let (guid, _) = guid.split_once('}')?;
    Some(crate::model_library::volume_from_uuid(guid))
}

/// Only Windows names a mount by its filesystem.
#[cfg(not(windows))]
fn guid_of(_mount: &super::mounts::Mount) -> Option<u64> {
    None
}

#[cfg(not(any(unix, windows)))]
pub(super) fn stable_identity(_path: &Path) -> Option<u64> {
    None
}

/// Whether two paths are on one filesystem: the same device number, or
/// (Linux) mounts of the same source, which catches btrfs subvolumes and
/// bind mounts that report their own device numbers.
#[cfg(unix)]
fn same_filesystem(left: &Path, right: &Path) -> Result<bool> {
    let left_device = device(left).ok_or_else(|| PumasError::FileNotFound(left.to_path_buf()))?;
    let right_device =
        device(right).ok_or_else(|| PumasError::FileNotFound(right.to_path_buf()))?;
    if left_device == right_device {
        return Ok(true);
    }
    Ok(matches!(
        (mount_source(left), mount_source(right)),
        (Some(left), Some(right)) if left == right
    ))
}

/// The device a path's filesystem is mounted from, from
/// `/proc/self/mountinfo` (the longest mount point containing it).
#[cfg(target_os = "linux")]
fn mount_source(path: &Path) -> Option<String> {
    mount_entry(path)
        .map(|entry| entry.source)
        .filter(|source| source.starts_with('/'))
}

/// The mount holding a path, as `/proc/self/mountinfo` lists it.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MountEntry {
    /// The filesystem type, with a FUSE subtype (`fuse.sshfs`).
    pub fstype: String,
    /// What is mounted: a device, or for network filesystems `host:/path`.
    pub source: String,
    /// Where the path lies inside the mount (empty at its mount point).
    /// gvfs and kio-fuse name the share's backend here, not in `source`.
    pub inner: PathBuf,
}

/// The mount holding `path`: the longest mount point containing it.
#[cfg(target_os = "linux")]
pub(super) fn mount_entry(path: &Path) -> Option<MountEntry> {
    let path = path.canonicalize().ok()?;
    let table = std::fs::read("/proc/self/mountinfo").ok()?;
    table
        .split(|byte| *byte == b'\n')
        .filter_map(|line| {
            let mut fields = line.split(|byte| *byte == b' ');
            let point = PathBuf::from(unescape_mountinfo(fields.nth(4)?));
            let mut after = fields.skip_while(|field| *field != b"-").skip(1);
            let mut text = || {
                let field = unescape_mountinfo(after.next()?);
                Some(field.to_string_lossy().into_owned())
            };
            Some((point, text()?, text()?))
        })
        .filter(|(point, _, _)| path.starts_with(point))
        .max_by_key(|(point, _, _)| point.as_os_str().len())
        .map(|(point, fstype, source)| MountEntry {
            inner: path
                .strip_prefix(&point)
                .unwrap_or(Path::new(""))
                .to_path_buf(),
            fstype,
            source,
        })
}

#[cfg(all(unix, not(target_os = "linux")))]
fn mount_source(_path: &Path) -> Option<String> {
    None
}

/// Windows: one volume exactly when both paths have the same volume root, so
/// a second disk mounted into a folder of `C:` is another volume.
#[cfg(windows)]
fn same_filesystem(left: &Path, right: &Path) -> Result<bool> {
    use super::filesystem::windows_volume_root;
    match (windows_volume_root(left), windows_volume_root(right)) {
        (Some(left), Some(right)) => Ok(left == right),
        _ => Ok(left.components().next() == right.components().next()),
    }
}

#[cfg(not(any(unix, windows)))]
fn same_filesystem(left: &Path, right: &Path) -> Result<bool> {
    Ok(left.components().next() == right.components().next())
}

/// mountinfo escapes space, tab, newline and backslash as `\ooo`; every
/// other byte of a name is as it is, valid Unicode or not.
#[cfg(any(target_os = "linux", test))]
pub(super) fn unescape_mountinfo(bytes: &[u8]) -> std::ffi::OsString {
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' && index + 4 <= bytes.len() {
            let digits = &bytes[index + 1..index + 4];
            let octal = std::str::from_utf8(digits)
                .ok()
                .filter(|digits| digits.bytes().all(|digit| (b'0'..=b'7').contains(&digit)));
            if let Some(value) = octal.and_then(|digits| u8::from_str_radix(digits, 8).ok()) {
                out.push(value);
                index += 4;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    #[cfg(unix)]
    let name = std::os::unix::ffi::OsStringExt::from_vec(out);
    #[cfg(not(unix))]
    let name = String::from_utf8_lossy(&out).into_owned().into();
    name
}

/// Where `root` lies on its filesystem's mount.
#[cfg(target_os = "linux")]
fn mount_relative(mounted: &MountList, root: &Path) -> Option<PathBuf> {
    // Several filesystems can be mounted on one path, or one below another
    // that hides it; only one of them holds `root`.
    let root_device = device(root)?;
    mounted
        .disks()
        .filter_map(|mount| Some((mount, root.strip_prefix(&mount.point).ok()?)))
        .filter(|(mount, _)| device(&mount.point) == Some(root_device))
        .min_by_key(|(_, relative)| relative.components().count())
        .map(|(_, relative)| relative.to_path_buf())
}

#[cfg(not(target_os = "linux"))]
fn mount_relative(mounted: &MountList, root: &Path) -> Option<PathBuf> {
    mounted.drive_of(root).map(|(_, relative)| relative)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry(temp: &Path) -> (VolumeRegistry, PathBuf) {
        let library = temp.join("library");
        std::fs::create_dir_all(&library).unwrap();
        let library = library.canonicalize().unwrap();
        (VolumeRegistry::new(&library, true), library)
    }

    /// Windows: folders on one volume are one filesystem (compared by the
    /// volume root, so a disk mounted into a folder would be another).
    #[cfg(windows)]
    #[test]
    fn windows_folders_on_one_volume_are_one_filesystem() {
        let temp = tempfile::tempdir().unwrap();
        let left = temp.path().join("left");
        let right = temp.path().join("right");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        assert!(same_filesystem(&left, &right).unwrap());
        assert!(same_filesystem(&left.canonicalize().unwrap(), &right).unwrap());
    }

    #[test]
    fn registration_marks_the_directory_and_refuses_with_reasons() {
        let temp = tempfile::tempdir().unwrap();
        let (registry, library) = registry(temp.path());
        let drive = temp.path().join("drive");
        std::fs::create_dir_all(&drive).unwrap();

        let volume = registry
            .register(&drive, Some("Old models"), false)
            .unwrap()
            .unwrap();
        assert_eq!(volume.label, "Old models");
        assert!(drive.join(VOLUME_STATE_DIR).join(MARKER_FILENAME).is_file());
        assert_eq!(registry.load().unwrap(), vec![volume.clone()]);
        assert_eq!(
            registry.resolve(&volume),
            VolumeResolution::Online {
                root: drive.canonicalize().unwrap()
            }
        );

        let code = |path: &Path| {
            registry
                .register(path, None, false)
                .unwrap()
                .unwrap_err()
                .code
        };
        assert_eq!(code(&drive), VolumeRefusalCode::AlreadyRegistered);
        assert_eq!(
            code(&temp.path().join("absent")),
            VolumeRefusalCode::NotFound
        );
        assert_eq!(
            code(&library.join("..").join("library")),
            VolumeRefusalCode::InsideLibrary
        );
        std::fs::write(temp.path().join("file"), b"x").unwrap();
        assert_eq!(
            code(&temp.path().join("file")),
            VolumeRefusalCode::NotADirectory
        );

        // Another library's marker is never adopted.
        let foreign = temp.path().join("foreign");
        write_marker(
            &foreign_dir(&foreign),
            "someone-else",
            &VolumeRegistry::new(Path::new("/elsewhere/library"), true),
        )
        .unwrap();
        let refused = registry
            .register(&foreign, None, false)
            .unwrap()
            .unwrap_err();
        assert_eq!(refused.code, VolumeRefusalCode::MarkerConflict);
        assert!(
            refused.reason.contains("deleting it deletes"),
            "{}",
            refused.reason
        );
        assert!(foreign
            .join(VOLUME_STATE_DIR)
            .join(MARKER_FILENAME)
            .is_file());

        // A relative path is refused rather than resolved against the
        // process's working directory.
        assert_eq!(
            code(Path::new("relative/drive")),
            VolumeRefusalCode::NotAbsolute
        );

        // Production refuses the primary's own filesystem.
        let strict = VolumeRegistry::new(&library, false);
        let other = temp.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        assert_eq!(
            strict
                .register(&other, None, false)
                .unwrap()
                .unwrap_err()
                .code,
            VolumeRefusalCode::SameVolumeAsPrimary
        );
    }

    fn foreign_dir(path: &Path) -> PathBuf {
        std::fs::create_dir_all(path).unwrap();
        path.to_path_buf()
    }

    /// A copy of the library's drive has its identity too. While the library
    /// is where it was, the one on the copy must not use its volumes.
    #[test]
    fn a_library_on_a_copy_of_the_drive_does_not_own_the_volumes() {
        let temp = tempfile::tempdir().unwrap();
        let (registry, library) = registry(temp.path());
        let drive = temp.path().join("drive");
        std::fs::create_dir_all(&drive).unwrap();
        registry.register(&drive, None, false).unwrap().unwrap();
        let marker = read_marker(&marker_path(&drive)).unwrap().unwrap();
        if marker.library_identity.is_none() {
            // This temporary folder is on a filesystem without a name.
            return;
        }
        std::fs::write(library.join(super::super::INDEX_FILENAME), "").unwrap();
        let copy = temp.path().join("copy");
        std::fs::create_dir_all(&copy).unwrap();
        let on_copy = VolumeRegistry::with_identity(&copy, true, registry.identity);
        assert!(!on_copy.owns(&marker));
        assert!(registry.owns(&marker));
        // Linux gives only one of the two drives its name, so the original's
        // folder has none while the copy has it.
        #[cfg(unix)]
        {
            let mut renamed = marker.clone();
            let named = renamed.library_identity.as_mut().unwrap();
            named.volume ^= 1;
            let on_copy = VolumeRegistry::with_identity(&copy, true, renamed.library_identity);
            assert!(!on_copy.owns(&renamed));
            assert!(matches!(
                on_copy.owner_status(&renamed),
                OwnerStatus::Live(owner) if owner == library
            ));
            // Another folder with the number that is no library.
            let other = temp.path().join("other");
            std::fs::create_dir(&other).unwrap();
            renamed.library_root = Some(other.canonicalize().unwrap());
            renamed.library_identity = library_identity(&other);
            let moved = VolumeRegistry::with_identity(&copy, true, renamed.library_identity);
            assert!(moved.owns(&renamed));
            renamed.library_identity.as_mut().unwrap().volume ^= 1;
            assert!(matches!(
                on_copy.owner_status(&renamed),
                OwnerStatus::Unknown(_)
            ));
        }
        // The library itself at another place has left the old one.
        std::fs::rename(&library, temp.path().join("moved")).unwrap();
        assert!(on_copy.owns(&marker));
    }

    fn give_id(library: &Path) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        std::fs::write(
            library.join(".pumas-library-id.json"),
            serde_json::json!({ "schema_version": 1, "library_id": id }).to_string(),
        )
        .unwrap();
        id
    }

    /// A filesystem can give a new library the number of a deleted one. Its
    /// drives are another library's then, for the new library as for any other.
    #[test]
    fn a_library_with_the_number_of_a_deleted_one_does_not_own_its_volumes() {
        for new_has_an_id in [true, false] {
            for same_place in [true, false] {
                let temp = tempfile::tempdir().unwrap();
                let (registry, library) = registry(temp.path());
                let Some(identity) = registry.identity else {
                    eprintln!("the temp filesystem has no stable identity; skipping");
                    return;
                };
                give_id(&library);
                let drive = temp.path().join("drive");
                std::fs::create_dir(&drive).unwrap();
                registry.register(&drive, None, false).unwrap().unwrap();
                let marker = read_marker(&marker_path(&drive)).unwrap().unwrap();
                assert!(registry.owns(&marker));
                std::fs::remove_dir_all(&library).unwrap();

                let place = if same_place { "library" } else { "new" };
                let place = temp.path().join(place);
                std::fs::create_dir(&place).unwrap();
                let place = place.canonicalize().unwrap();
                // The number that ext4 mostly gives it by itself.
                let new = VolumeRegistry::with_identity(&place, true, Some(identity));
                if new_has_an_id {
                    give_id(&place);
                }
                let case = format!("with an ID: {new_has_an_id}, same place: {same_place}");
                assert!(!new.owns(&marker), "{case}");
                let refused = new.register(&drive, None, false).unwrap().unwrap_err();
                assert_eq!(refused.code, VolumeRefusalCode::MarkerConflict, "{case}");
                // Nothing of the drive was changed.
                let now = read_marker(&marker_path(&drive)).unwrap().unwrap();
                assert_eq!(now, marker, "{case}");
            }
        }
    }

    /// Only a library that has no record of a volume is told from its owner by
    /// the ID. One that lost its ID, and then got another, keeps its volumes,
    /// and so does one whose marker was written before it held an ID.
    #[test]
    fn a_library_keeps_its_volumes_whatever_became_of_its_id() {
        let temp = tempfile::tempdir().unwrap();
        let (registry, library) = registry(temp.path());
        if registry.identity.is_none() {
            eprintln!("the temp filesystem has no stable identity; skipping");
            return;
        }
        let drive = temp.path().join("drive");
        std::fs::create_dir(&drive).unwrap();
        let drive = drive.canonicalize().unwrap();
        let marker = || read_marker(&marker_path(&drive)).unwrap().unwrap();
        let online = |volume: &RegisteredVolume| registry.resolve(volume).online_root().is_some();
        // As v0.10.0 writes it.
        let volume = registry.register(&drive, None, false).unwrap().unwrap();
        assert_eq!(marker().set_id, None);
        assert!(online(&volume));
        let first = give_id(&library);
        assert!(online(&volume));
        registry.refresh_marker(&volume, &drive);
        assert_eq!(marker().set_id, Some(first.clone()));
        assert!(online(&volume));

        std::fs::remove_file(library.join(".pumas-library-id.json")).unwrap();
        assert!(online(&volume));
        registry.refresh_marker(&volume, &drive);
        assert_eq!(marker().set_id, Some(first));
        let second = give_id(&library);
        assert!(online(&volume));
        // Its list was lost, but it still records a model there.
        let list = std::fs::read(registry.registry_path()).unwrap();
        std::fs::remove_file(registry.registry_path()).unwrap();
        assert!(!registry.owns(&marker()));
        let payloads = registry.state_dir().join(super::super::PAYLOADS_DIR);
        std::fs::create_dir_all(&payloads).unwrap();
        std::fs::write(
            payloads.join("p.json"),
            serde_json::json!({ "volume_id": volume.volume_id }).to_string(),
        )
        .unwrap();
        assert!(registry.owns(&marker()));
        std::fs::write(registry.registry_path(), list).unwrap();
        registry.refresh_marker(&volume, &drive);
        assert_eq!(marker().set_id, Some(second));
        assert!(online(&volume));
    }

    /// The marker goes with a volume that is removed, also when it still has an
    /// ID that the library lost since. So the volume can be added again.
    #[test]
    fn a_volume_is_removed_whatever_became_of_the_id_of_its_library() {
        let temp = tempfile::tempdir().unwrap();
        let (registry, library) = registry(temp.path());
        let drive = temp.path().join("drive");
        std::fs::create_dir(&drive).unwrap();
        let drive = drive.canonicalize().unwrap();
        give_id(&library);
        let volume = registry.register(&drive, None, false).unwrap().unwrap();
        give_id(&library);
        registry
            .unregister(&lock_registry(), &volume.volume_id)
            .unwrap()
            .unwrap();
        assert!(!marker_path(&drive).exists());
        registry.register(&drive, None, false).unwrap().unwrap();
    }

    /// Drives can be changed between finding a volume and recording where.
    #[test]
    fn only_a_place_that_still_has_the_volume_is_recorded() {
        fn named(path: &Path) -> Option<u64> {
            let name = path
                .ancestors()
                .find_map(|folder| std::fs::read_to_string(folder.join("name")).ok())?;
            name.parse().ok()
        }
        let temp = tempfile::tempdir().unwrap();
        let (registry, _) = registry(temp.path());
        let registry = registry.with_probe(FilesystemProbe {
            identity: named,
            renames: false,
            ..FilesystemProbe::SYSTEM
        });
        let drive = temp.path().join("drive");
        std::fs::create_dir_all(&drive).unwrap();
        std::fs::write(drive.join("name"), "7").unwrap();
        let volume = registry.register(&drive, None, false).unwrap().unwrap();
        let id = &volume.volume_id;
        let recorded = || registry.find(id).unwrap().unwrap();
        assert_eq!(recorded().volume_identity, Some(7));

        // Another drive with a copy of the marker.
        std::fs::write(drive.join("name"), "8").unwrap();
        registry.record_place(id, &drive).unwrap_err();
        assert_eq!(recorded().volume_identity, Some(7));
        // No marker.
        let empty = foreign_dir(&temp.path().join("empty"));
        registry.record_place(id, &empty).unwrap_err();
        assert_eq!(recorded().root, volume.root);
        // The name cannot be read now: the one that is known stays.
        std::fs::remove_file(drive.join("name")).unwrap();
        registry.record_place(id, &drive).unwrap();
        assert_eq!(recorded().volume_identity, Some(7));
    }

    #[test]
    fn an_unmounted_volume_is_offline_with_a_reason_and_never_written() {
        let temp = tempfile::tempdir().unwrap();
        let (registry, _) = registry(temp.path());
        let drive = temp.path().join("drive");
        std::fs::create_dir_all(&drive).unwrap();
        let volume = registry.register(&drive, None, false).unwrap().unwrap();

        // Unmounted: the mount point directory is left behind, empty.
        std::fs::remove_dir_all(&drive).unwrap();
        std::fs::create_dir_all(&drive).unwrap();
        assert!(matches!(
            registry.resolve(&volume),
            VolumeResolution::Offline {
                code: VolumeOfflineCode::MarkerMissing,
                ..
            }
        ));

        std::fs::remove_dir_all(&drive).unwrap();
        assert!(matches!(
            registry.resolve(&volume),
            VolumeResolution::Offline {
                code: VolumeOfflineCode::RootMissing,
                ..
            }
        ));

        // The volume returns: the same marker brings it back online.
        write_marker(&foreign_dir(&drive), &volume.volume_id, &registry).unwrap();
        assert!(registry.resolve(&volume).online_root().is_some());
    }

    /// A lost registry, a copied library and a moved library: the volume is
    /// adopted under its own ID by registering it again, and only one library
    /// sees it online at a time.
    #[test]
    fn a_volume_of_this_library_is_adopted_again_under_its_own_id() {
        let temp = tempfile::tempdir().unwrap();
        let (registry, library) = registry(temp.path());
        let drive = temp.path().join("drive");
        std::fs::create_dir_all(&drive).unwrap();
        let volume = registry
            .register(&drive, Some("Second drive"), false)
            .unwrap()
            .unwrap();
        // The library records a payload on it.
        let payloads = registry.state_dir().join(super::super::PAYLOADS_DIR);
        std::fs::create_dir_all(&payloads).unwrap();
        std::fs::write(
            payloads.join("p.json"),
            serde_json::json!({ "volume_id": volume.volume_id }).to_string(),
        )
        .unwrap();

        // The registry is lost; registering the folder again restores it,
        // even where new files could not be placed now (here: reached over
        // a network): its models must be able to move home.
        std::fs::remove_file(registry.registry_path()).unwrap();
        let unplaceable = registry.clone().with_probe(FilesystemProbe {
            facts: |_| super::super::filesystem::FilesystemFacts {
                network: true,
                ..Default::default()
            },
            ..FilesystemProbe::SYSTEM
        });
        let added = unplaceable.add(&drive, None, false).unwrap().unwrap();
        assert!(!added.continues);
        let adopted = added.volume;
        assert_eq!(adopted.volume_id, volume.volume_id);
        assert!(registry.resolve(&adopted).online_root().is_some());

        // A copy of the library sees the volume offline, with a reason, and
        // adopting it there takes it away from the original.
        let copy_root = temp.path().join("copy");
        std::fs::create_dir_all(&copy_root).unwrap();
        let copy = VolumeRegistry::new(&copy_root.canonicalize().unwrap(), true);
        std::fs::create_dir_all(copy.state_dir()).unwrap();
        std::fs::copy(registry.registry_path(), copy.registry_path()).unwrap();
        match copy.resolve(&adopted) {
            VolumeResolution::Offline { code, reason } => {
                assert_eq!(code, VolumeOfflineCode::LibraryMismatch);
                assert!(reason.contains(&library.display().to_string()), "{reason}");
            }
            online => panic!("a copied library must not use the volume: {online:?}"),
        }
        // While the original still uses the volume, the copy cannot take it:
        // it could then remove model files the original links to.
        let refused = copy.register(&drive, None, false).unwrap().unwrap_err();
        assert_eq!(refused.code, VolumeRefusalCode::MarkerConflict);
        assert!(
            refused.reason.contains("still uses it"),
            "{}",
            refused.reason
        );
        assert!(registry.resolve(&adopted).online_root().is_some());

        // While the original cannot be checked (its drive away), the copy
        // is refused with a reason; it is never assumed gone.
        let away = temp.path().join("library-away");
        std::fs::rename(&library, &away).unwrap();
        let refused = copy.register(&drive, None, false).unwrap().unwrap_err();
        assert_eq!(refused.code, VolumeRefusalCode::OwnerUnconfirmed);
        assert!(
            refused.reason.contains("cannot be checked"),
            "{}",
            refused.reason
        );
        std::fs::rename(&away, &library).unwrap();

        // An original that lost its registry but still records models
        // placed on the volume is not assumed gone.
        let records = registry
            .state_dir()
            .join(crate::model_library::volumes::PAYLOADS_DIR);
        std::fs::create_dir_all(&records).unwrap();
        std::fs::write(
            records.join("payload.json"),
            serde_json::json!({ "volume_id": volume.volume_id }).to_string(),
        )
        .unwrap();
        std::fs::remove_file(registry.registry_path()).unwrap();
        let refused = copy.register(&drive, None, false).unwrap().unwrap_err();
        assert_eq!(refused.code, VolumeRefusalCode::OwnerUnconfirmed);
        assert!(
            refused.reason.contains("may have been lost"),
            "{}",
            refused.reason
        );

        // Once the original library is gone, the copy that replaced it adopts
        // the volume, and the original's leftover registry cannot use it.
        std::fs::remove_dir_all(&records).unwrap();
        let added = copy.add(&drive, None, false).unwrap().unwrap();
        // The copy had it in its list: an older folder is asked about.
        assert!(added.continues);
        let taken = added.volume;
        assert_eq!(taken.volume_id, volume.volume_id);
        assert!(copy.resolve(&taken).online_root().is_some());
        assert!(matches!(
            registry.resolve(&adopted),
            VolumeResolution::Offline {
                code: VolumeOfflineCode::LibraryMismatch,
                ..
            }
        ));
    }

    /// The owner is the library root directory itself, not its path: the same
    /// library reached by another path (a remount at a new mount point) still
    /// owns its volume. A marker naming this library is adopted even with no
    /// other record of it.
    #[cfg(unix)]
    #[test]
    fn a_library_reached_by_another_path_still_owns_its_volume() {
        let temp = tempfile::tempdir().unwrap();
        let (registry, library) = registry(temp.path());
        if registry.identity.is_none() {
            eprintln!("the temp filesystem has no stable identity; skipping");
            return;
        }
        let drive = temp.path().join("drive");
        std::fs::create_dir_all(&drive).unwrap();
        let volume = registry.register(&drive, None, false).unwrap().unwrap();
        let elsewhere = temp.path().join("remounted");
        std::os::unix::fs::symlink(&library, &elsewhere).unwrap();
        let remounted = VolumeRegistry::new(&elsewhere, true);
        assert!(remounted.resolve(&volume).online_root().is_some());

        // No registry and no payload record: the marker still names this
        // library, so registering adopts rather than calling it foreign.
        std::fs::remove_file(registry.registry_path()).unwrap();
        let adopted = registry.register(&drive, None, false).unwrap().unwrap();
        assert_eq!(adopted.volume_id, volume.volume_id);
    }

    #[test]
    fn a_marker_that_changed_while_another_pumas_held_it_is_never_replaced() {
        let temp = tempfile::tempdir().unwrap();
        let (registry, _) = registry(temp.path());
        let volume = temp.path().join("volume");
        std::fs::create_dir(&volume).unwrap();
        let volume = volume.canonicalize().unwrap();
        let state = volume.join(VOLUME_STATE_DIR);
        let other = VolumeRegistry::new(&foreign_dir(&temp.path().join("other")), true);
        let lock = || DriveLock::alone(&state, Duration::ZERO).unwrap();
        let marker = || read_marker(&marker_path(&volume)).unwrap();
        // What `work` waits for ends with the marker of another library.
        let meanwhile = |work: &(dyn Fn() + Sync)| {
            std::fs::create_dir_all(&state).unwrap();
            let held = lock();
            let before = marker();
            std::thread::scope(|scope| {
                scope.spawn(work);
                std::thread::sleep(Duration::from_millis(300));
                assert_eq!(marker(), before, "changed without the lock");
                write_marker(&volume, &uuid::Uuid::new_v4().to_string(), &other).unwrap();
                drop(held);
            });
            let left = marker().unwrap();
            assert!(!registry.owns(&left), "{left:?}");
            std::fs::remove_file(marker_path(&volume)).unwrap();
        };
        meanwhile(&|| {
            registry
                .register(&volume, None, false)
                .unwrap()
                .unwrap_err();
        });

        let added = registry.register(&volume, None, false).unwrap().unwrap();
        meanwhile(&|| {
            let guard = lock_registry();
            registry.unregister(&guard, &added.volume_id).unwrap();
        });

        // Left as it is while another Pumas is at it.
        let added = registry.register(&volume, None, false).unwrap().unwrap();
        let mut older = marker().unwrap();
        older.library_identity = None;
        std::fs::write(marker_path(&volume), serde_json::to_vec(&older).unwrap()).unwrap();
        let held = lock();
        registry.refresh_marker(&added, &volume);
        assert_eq!(marker().unwrap(), older);
        drop(held);
        registry.refresh_marker(&added, &volume);
        assert_eq!(marker().unwrap().library_identity, registry.identity);
    }

    /// A folder that is refused for what its marker says is only read.
    #[test]
    fn a_volume_of_another_library_is_refused_without_a_trace() {
        let temp = tempfile::tempdir().unwrap();
        let (registry, _) = registry(temp.path());
        let volume = temp.path().join("volume");
        std::fs::create_dir(&volume).unwrap();
        let volume = volume.canonicalize().unwrap();
        let other = VolumeRegistry::new(&foreign_dir(&temp.path().join("other")), true);
        std::fs::create_dir(volume.join(VOLUME_STATE_DIR)).unwrap();
        write_marker(&volume, &uuid::Uuid::new_v4().to_string(), &other).unwrap();
        let files = || {
            walkdir::WalkDir::new(&volume)
                .into_iter()
                .map(|entry| entry.unwrap().into_path())
                .collect::<std::collections::BTreeSet<_>>()
        };
        // Not even a lock is waited for.
        let _held = DriveLock::alone(&volume.join(VOLUME_STATE_DIR), Duration::ZERO).unwrap();
        let held = files();
        let refusal = registry
            .register(&volume, None, false)
            .unwrap()
            .unwrap_err();
        assert_eq!(refusal.code, VolumeRefusalCode::MarkerConflict);
        assert_eq!(files(), held);
    }

    /// A library that replaced an owner which cannot be checked takes the
    /// volume over only when asked to.
    #[test]
    fn an_unconfirmed_owner_is_taken_over_only_on_request() {
        let temp = tempfile::tempdir().unwrap();
        let (registry, library) = registry(temp.path());
        let drive = temp.path().join("drive");
        std::fs::create_dir_all(&drive).unwrap();
        let volume = registry.register(&drive, None, false).unwrap().unwrap();

        // The library moved to another drive: the old one is not there.
        let moved_root = temp.path().join("moved");
        std::fs::create_dir_all(&moved_root).unwrap();
        let moved = VolumeRegistry::new(&moved_root.canonicalize().unwrap(), true);
        std::fs::create_dir_all(moved.state_dir()).unwrap();
        std::fs::copy(registry.registry_path(), moved.registry_path()).unwrap();
        std::fs::remove_dir_all(&library).unwrap();

        let refused = moved.register(&drive, None, false).unwrap().unwrap_err();
        assert_eq!(refused.code, VolumeRefusalCode::OwnerUnconfirmed);
        let taken = moved.register(&drive, None, true).unwrap().unwrap();
        assert_eq!(taken.volume_id, volume.volume_id);
        assert!(moved.resolve(&taken).online_root().is_some());
    }

    /// The drive with the recorded name is connected elsewhere, so the one at
    /// the root is another, whatever its marker says.
    #[test]
    fn a_different_filesystem_at_the_root_is_offline() {
        use crate::model_library::volumes::mounts::{Mount, MountKind};
        fn named(path: &Path) -> Option<u64> {
            path.ancestors()
                .find_map(|folder| std::fs::read_to_string(folder.join("name")).ok())
                .map(|name| name.parse().unwrap())
        }
        let temp = tempfile::tempdir().unwrap();
        let (registry, _) = registry(temp.path());
        let drive = temp.path().join("drive");
        let other = temp.path().join("other");
        let mounts = [(&drive, "7"), (&other, "8")].map(|(point, name)| {
            std::fs::create_dir_all(point).unwrap();
            std::fs::write(point.join("name"), name).unwrap();
            Mount {
                point: point.canonicalize().unwrap(),
                kind: MountKind::Drive,
                token: name.to_string(),
            }
        });
        for renames in [false, true] {
            let registry = registry
                .clone()
                .with_probe(FilesystemProbe {
                    identity: named,
                    renames,
                    ..FilesystemProbe::SYSTEM
                })
                .with_mounts(MountSource::Listed(std::sync::Arc::new(
                    std::sync::Mutex::new(mounts.to_vec()),
                )));
            let mut volume = registry.register(&drive, None, false).unwrap().unwrap();
            assert!(registry.resolve(&volume).online_root().is_some());
            volume.volume_identity = Some(8);
            assert!(
                matches!(
                    registry.resolve(&volume),
                    VolumeResolution::Offline {
                        code: VolumeOfflineCode::DifferentFilesystem,
                        ..
                    }
                ),
                "renames: {renames}"
            );
            registry
                .unregister(&lock_registry(), &volume.volume_id)
                .unwrap();
        }
    }

    /// Read-only: set `PUMAS_TEST_READONLY_VOLUME` to a mounted filesystem
    /// (for example a real second drive). Nothing is written to it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_real_mounted_volume_has_a_stable_identity_read_only() {
        let Some(path) = std::env::var_os("PUMAS_TEST_READONLY_VOLUME").map(PathBuf::from) else {
            eprintln!("PUMAS_TEST_READONLY_VOLUME is not set; skipping");
            return;
        };
        let identity =
            stable_identity(&path).expect("a UUID-backed filesystem has a stable identity");
        assert_ne!(identity & crate::model_library::STABLE_VOLUME, 0);
        assert_eq!(
            stable_identity(&path),
            Some(identity),
            "the identity is deterministic"
        );
        assert_eq!(
            mount_relative(&MountSource::System.list().unwrap(), &path),
            Some(PathBuf::new()),
            "a mount point is its own mount"
        );
        let temp = tempfile::tempdir().unwrap();
        assert_ne!(stable_identity(temp.path()), Some(identity));
        assert!(!same_filesystem(&path, temp.path()).unwrap());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn mountinfo_escapes_decode() {
        assert_eq!(unescape_mountinfo(b"/media/a\\040b"), "/media/a b");
        assert_eq!(unescape_mountinfo(b"/plain"), "/plain");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_directory_of_the_same_mount_is_the_same_filesystem() {
        let temp = tempfile::tempdir().unwrap();
        let inner = temp.path().join("inner");
        std::fs::create_dir_all(&inner).unwrap();
        assert!(same_filesystem(temp.path(), &inner).unwrap());
        assert_eq!(mount_source(temp.path()), mount_source(&inner));
    }
}
