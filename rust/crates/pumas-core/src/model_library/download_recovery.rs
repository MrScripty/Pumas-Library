#![deny(unsafe_code)]

mod import_custody;
mod import_permissions;
mod volume_identity;
pub(crate) use import_custody::{
    require_import_document_size, ImportFileIdentity, ImportPayloadIdentity,
    IMPORT_DOCUMENT_MAX_BYTES, IMPORT_METADATA_BACKUP, IMPORT_MUTABLE_DOCUMENTS, IMPORT_RECEIPT,
};
pub(crate) use import_permissions::ImportDirectoryPermissions;
#[cfg(windows)]
pub(crate) use volume_identity::volume_from_uuid;
pub(crate) use volume_identity::STABLE_VOLUME;
#[cfg(unix)]
pub(crate) use volume_identity::{current_stable_volume, recorded_volume, stable_volume};

use super::artifact_identity::DownloadRevision;
use crate::platform::capability_fs::{open_directory, sync_directory};
use crate::{ModelRecord, PumasError, Result};
#[cfg(unix)]
use cap_std::fs::OpenOptionsExt;
use cap_std::fs::{Dir, Metadata, OpenOptions};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

const TOKEN_DOMAIN: &[u8] = b"pumas-download-recovery\0v1";
const TOKEN_PREFIX: &str = "v1:";
const TOKEN_HEX_BYTES: usize = 64;
const MAX_IDENTIFIER_BYTES: usize = 4 * 1024;
const MAX_COLLECTION_ITEMS: usize = 512;
const MAX_HF_REPO_ID_BYTES: usize = 96;
const MAX_PORTABLE_PATH_COMPONENT_BYTES: usize = 255;
const LIBRARY_ID_MARKER: &str = ".pumas-library-id.json";
const LIBRARY_ID_LOCK: &str = ".pumas-library-id.lock";

/// Whether `entry` is a file that gives the folder it is in, one that
/// downloads are written to, its ID.
pub(crate) fn is_root_id_file(entry: &std::fs::DirEntry) -> bool {
    let name = entry.file_name();
    let name = name.to_string_lossy();
    (name == LIBRARY_ID_MARKER
        || name == LIBRARY_ID_LOCK
        || crate::metadata::is_durable_staging_name(LIBRARY_ID_MARKER, &name))
        && entry.file_type().is_ok_and(|kind| kind.is_file())
}

/// Remove `folder` when it holds nothing but the files of its ID.
pub(crate) fn remove_empty_root(folder: &Path) {
    let Ok(entries) = std::fs::read_dir(folder).and_then(Iterator::collect::<io::Result<Vec<_>>>)
    else {
        return;
    };
    if entries.iter().all(is_root_id_file) {
        for entry in entries {
            let _ = std::fs::remove_file(entry.path());
        }
        let _ = std::fs::remove_dir(folder);
    }
}
const MAX_LIBRARY_ID_BYTES: u64 = 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LibraryIdDocument {
    schema_version: u32,
    library_id: String,
}

pub(super) fn nofollow_options(options: &mut OpenOptions) {
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    #[cfg(windows)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
}

fn read_library_id(root: &Dir) -> io::Result<Option<uuid::Uuid>> {
    let metadata = match root.symlink_metadata(LIBRARY_ID_MARKER) {
        Ok(metadata) if metadata.is_file() && !metadata.is_symlink() => metadata,
        Ok(_) => return Err(invalid_library_id()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if metadata.len() > MAX_LIBRARY_ID_BYTES {
        return Err(invalid_library_id());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    nofollow_options(&mut options);
    let file = root.open_with(LIBRARY_ID_MARKER, &options)?.into_std();
    if !file.metadata()?.is_file() {
        return Err(invalid_library_id());
    }
    let mut bytes = Vec::new();
    file.take(MAX_LIBRARY_ID_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_LIBRARY_ID_BYTES {
        return Err(invalid_library_id());
    }
    let document: LibraryIdDocument =
        serde_json::from_slice(&bytes).map_err(|_| invalid_library_id())?;
    let id = uuid::Uuid::parse_str(&document.library_id).map_err(|_| invalid_library_id())?;
    if document.schema_version != 1 || id.is_nil() {
        return Err(invalid_library_id());
    }
    Ok(Some(id))
}

/// The id a library at `root` records, when it has a valid one. Nothing is
/// written: a library that has none yet stays without.
pub(crate) fn library_id_at(root: &std::path::Path) -> Option<uuid::Uuid> {
    let root = open_directory(root).ok()?;
    read_library_id(&root).ok().flatten()
}

fn invalid_library_id() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Library identity marker is missing, changed, or invalid",
    )
}

/// A file's identity: its volume and its file number on that volume. On Unix
/// the volume is reboot-stable (see [`volume_identity`]), so persisted
/// custody keeps matching after the kernel renumbers a block device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub(super) struct FilesystemIdentity {
    volume: u64,
    file: u64,
}

impl<'de> Deserialize<'de> for FilesystemIdentity {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Recorded {
            volume: u64,
            file: u64,
        }
        let recorded = Recorded::deserialize(deserializer)?;
        // A record written before stable volumes holds a raw device number;
        // translate it the way a fresh observation of that device would be.
        #[cfg(unix)]
        let volume = volume_identity::recorded_volume(recorded.volume);
        #[cfg(not(unix))]
        let volume = recorded.volume;
        Ok(Self {
            volume,
            file: recorded.file,
        })
    }
}

#[cfg(unix)]
fn filesystem_identity(metadata: &Metadata) -> Option<FilesystemIdentity> {
    use cap_std::fs::MetadataExt;
    Some(FilesystemIdentity {
        volume: volume_identity::stable_volume(metadata.dev()),
        file: metadata.ino(),
    })
}

#[cfg(windows)]
fn filesystem_identity(metadata: &Metadata) -> Option<FilesystemIdentity> {
    use cap_primitives::fs::_WindowsByHandle;
    Some(FilesystemIdentity {
        volume: metadata.volume_serial_number()? as u64,
        file: metadata.file_index()?,
    })
}

#[cfg(not(any(unix, windows)))]
fn filesystem_identity(_metadata: &Metadata) -> Option<FilesystemIdentity> {
    None
}

/// Opaque collision-resistant fingerprint of one recovery-relevant model state.
///
/// This is a stale-state precondition, not an authentication credential. The
/// recovery target and repository are always re-resolved by the core.
#[derive(Clone, PartialEq, Eq)]
pub struct DownloadRecoveryToken(String);

impl DownloadRecoveryToken {
    pub fn parse(value: &str) -> Option<Self> {
        let digest = value.strip_prefix(TOKEN_PREFIX)?;
        (digest.len() == TOKEN_HEX_BYTES
            && digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
        .then(|| Self(value.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Validated platform-neutral model ID accepted by the recovery action.
#[derive(Clone, PartialEq, Eq)]
pub struct DownloadRecoveryModelId(String);

impl DownloadRecoveryModelId {
    pub fn parse(value: &str) -> Option<Self> {
        is_portable_relative_path(value).then(|| Self(value.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Producer-issued display/action precondition for one partial model.
#[derive(Clone)]
pub struct DownloadRecoveryTicket {
    token: DownloadRecoveryToken,
    repo_id: String,
    selected_artifact_id: Option<String>,
    selected_artifact_files: Vec<String>,
    selected_artifact_quant: Option<String>,
}

impl DownloadRecoveryTicket {
    pub fn token(&self) -> &str {
        self.token.as_str()
    }

    pub fn repo_id(&self) -> &str {
        &self.repo_id
    }

    pub fn selected_artifact_id(&self) -> Option<&str> {
        self.selected_artifact_id.as_deref()
    }

    pub fn selected_artifact_files(&self) -> &[String] {
        &self.selected_artifact_files
    }

    pub fn selected_artifact_quant(&self) -> Option<&str> {
        self.selected_artifact_quant.as_deref()
    }
}

#[derive(Clone)]
pub(crate) struct VerifiedDownloadRecovery {
    pub(crate) destination: DownloadRecoveryDestination,
    pub(crate) repo_id: String,
    /// The recorded revision the partial files were fetched from.
    pub(crate) revision: DownloadRevision,
    pub(crate) files: Vec<String>,
}

/// Held library-root authority for one verified recovery destination.
///
/// Recovery file operations remain relative to this capability instead of
/// regaining ambient authority from the displayed absolute path.
#[derive(Clone)]
pub(crate) struct DownloadRecoveryDestination {
    authority: Arc<RecoveryRoot>,
    /// The model it is for, when it is on another volume, where its folder
    /// has a name of its own.
    volume: Option<super::download_store::DownloadVolume>,
    model_relative: PathBuf,
    display_path: PathBuf,
    held: Arc<OnceLock<HeldDestination>>,
    creation_anchor: Arc<CreationAnchor>,
    file_parents: Arc<Mutex<BTreeMap<PathBuf, Arc<HeldDestination>>>>,
    // A released import cannot silently repopulate its cache from new paths.
    import_released: Arc<Mutex<bool>>,
    import_payload: Arc<OnceLock<ImportPayloadIdentity>>,
    #[cfg(test)]
    import_document_uncertainty: Arc<Mutex<Option<String>>>,
    #[cfg(all(test, unix))]
    import_permission_failure: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(test)]
    cleanup_parent_sync: Option<Arc<CleanupParentSync>>,
}

#[cfg(test)]
type CleanupParentSync = dyn Fn(&Dir) -> io::Result<()> + Send + Sync;

struct CreationAnchor {
    directory: Dir,
    relative: PathBuf,
    tail: PathBuf,
    identity: FilesystemIdentity,
}

impl CreationAnchor {
    fn capture(root: &Dir, target: &Path) -> io::Result<Self> {
        for prefix in target.ancestors() {
            match open_directory_chain(root, prefix, false) {
                Ok(directory) => {
                    return Ok(Self {
                        identity: directory_identity(&directory)?,
                        directory,
                        relative: prefix.to_path_buf(),
                        tail: target
                            .strip_prefix(prefix)
                            .map_err(|_| invalid_capability_path())?
                            .to_path_buf(),
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Err(invalid_capability_path())
    }
}

struct HeldDestination {
    directory: Dir,
    identity: FilesystemIdentity,
}

/// Equality information only. Effect authority lives in the held capability.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct DestinationIdentity {
    root: FilesystemIdentity,
    relative: String,
}

impl DestinationIdentity {
    /// A destination on a library volume, by the id its root has wherever the
    /// drive is.
    fn on_volume(root: uuid::Uuid, relative: String) -> Self {
        let (volume, file) = root.as_u64_pair();
        Self {
            root: FilesystemIdentity { volume, file },
            relative,
        }
    }

    /// The same for a recorded destination, while its volume may be away.
    pub(crate) fn of_recorded(
        recorded: &super::download_store::PersistedDestinationIdentity,
    ) -> Result<Self> {
        let id = recorded
            .library_root
            .strip_prefix("uuid:")
            .and_then(|id| uuid::Uuid::parse_str(id).ok())
            .ok_or_else(invalid_library_id)?;
        Ok(Self::on_volume(id, recorded.relative_target.clone()))
    }
}

/// Equality key for one configured physical root; it grants no filesystem access.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct DestinationRootIdentity(FilesystemIdentity);

/// One configured root opened by the composition owner after directory setup.
#[derive(Clone)]
pub(crate) struct DownloadDestinationRoot(Arc<RecoveryRoot>);

/// Native exclusion retained by active download mutation, not configured roots.
pub(crate) struct RootExecutionGrant {
    file: std::fs::File,
    authority: DownloadDestinationRoot,
}

impl Drop for RootExecutionGrant {
    fn drop(&mut self) {
        // Cleared before the unlock, so a holder that takes the root next
        // never has its mark removed by this one.
        mark_root_held(self.authority.0.root_identity, false);
        // Closing our descriptor alone can leave flock held by a concurrent
        // fork until the child execs. Custody ends with this grant, so release
        // the lock explicitly on its shared open file description.
        let _ = fs2::FileExt::unlock(&self.file);
        signal_root_release(self.authority.0.root_identity);
    }
}

/// Physical roots whose execution grant a holder in this process has. The
/// grant is exclusive, so at most one holder per root is ever marked. A busy
/// root that is not marked is most likely held by another process: a holder
/// here can be between locking and marking (or unmarking and unlocking), and
/// on Windows the library-ID initialisation locks without marking. A user's
/// resume rechecks once before blaming another process (`user_resume`).
static ROOTS_HELD_HERE: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashSet<FilesystemIdentity>>,
> = std::sync::LazyLock::new(Default::default);

fn mark_root_held(identity: FilesystemIdentity, held: bool) {
    let mut roots = ROOTS_HELD_HERE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if held {
        roots.insert(identity);
    } else {
        roots.remove(&identity);
    }
}

/// Per physical root, a counter bumped whenever an execution grant on it is
/// released in this process. Every opened [`DownloadDestinationRoot`] for the
/// same root shares it, so work deferred by a busy root can wait for release
/// whichever handle held the grant.
static ROOT_RELEASES: std::sync::LazyLock<
    std::sync::Mutex<
        std::collections::HashMap<FilesystemIdentity, Arc<tokio::sync::watch::Sender<u64>>>,
    >,
> = std::sync::LazyLock::new(Default::default);

fn root_release_sender(identity: FilesystemIdentity) -> Arc<tokio::sync::watch::Sender<u64>> {
    let mut releases = ROOT_RELEASES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    releases
        .entry(identity)
        .or_insert_with(|| Arc::new(tokio::sync::watch::Sender::new(0)))
        .clone()
}

fn signal_root_release(identity: FilesystemIdentity) {
    let sender = ROOT_RELEASES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&identity)
        .cloned();
    if let Some(sender) = sender {
        sender.send_modify(|released| *released = released.wrapping_add(1));
    }
}

impl RootExecutionGrant {
    fn matches_lock_identity(&self, root: &DownloadDestinationRoot) -> Result<bool> {
        #[cfg(unix)]
        let expected = Some(root.0.root_identity);
        #[cfg(windows)]
        let expected = filesystem_identity(&root.0.root.symlink_metadata(LIBRARY_ID_LOCK)?);
        Ok(filesystem_identity(&Metadata::from_file(&self.file)?) == expected)
    }

    pub(crate) fn validate_root(&self, root: &DownloadDestinationRoot) -> Result<()> {
        self.authority.0.require_current()?;
        root.0.require_current()?;
        if !self.authority.same_physical_root(root)
            || !self.matches_lock_identity(root)?
            || self.authority.0.library_id != root.0.library_id
        {
            return Err(invalid_capability_path().into());
        }
        Ok(())
    }
}

impl DownloadDestinationRoot {
    /// Equality identity for the configured physical root. This is only a key
    /// for shared in-process grant bookkeeping; the held capability remains
    /// the authority for every filesystem effect.
    pub(crate) fn grant_identity(&self) -> DestinationRootIdentity {
        DestinationRootIdentity(self.0.root_identity)
    }

    pub(crate) fn same_physical_root(&self, other: &Self) -> bool {
        self.0.root_identity == other.0.root_identity
    }

    /// Changes each time an execution grant on this physical root is
    /// released in this process. Subscribe before checking whether the root
    /// is free, so a release in between is not missed.
    pub(crate) fn release_signal(&self) -> tokio::sync::watch::Receiver<u64> {
        root_release_sender(self.0.root_identity).subscribe()
    }

    pub(crate) fn try_acquire_execution_grant(&self) -> Result<RootExecutionGrant> {
        self.0.require_current()?;
        // A fresh readable open has independent lock ownership. A cloned handle
        // shares ownership; an open_dir handle may not support native locking.
        #[cfg(unix)]
        let file = self.0.root.open(".")?.into_std();
        #[cfg(windows)]
        let file = {
            use cap_std::fs::OpenOptionsExt;
            let mut options = OpenOptions::new();
            // Prevent replacement of the lock-file inode while a grant is held.
            options
                .read(true)
                .write(true)
                .share_mode(
                    windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ
                        | windows_sys::Win32::Storage::FileSystem::FILE_SHARE_WRITE,
                )
                .custom_flags(
                    windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
                );
            let file = self.0.root.open_with(LIBRARY_ID_LOCK, &options)?.into_std();
            if !file.metadata()?.is_file() || file.metadata()?.file_type().is_symlink() {
                return Err(invalid_capability_path().into());
            }
            file
        };
        fs2::FileExt::try_lock_exclusive(&file).map_err(|error| {
            if error.kind() == io::ErrorKind::WouldBlock
                || error.raw_os_error() == fs2::lock_contended_error().raw_os_error()
            {
                PumasError::DownloadRootBusy
            } else {
                error.into()
            }
        })?;
        mark_root_held(self.0.root_identity, true);
        let grant = RootExecutionGrant {
            file,
            authority: self.clone(),
        };
        grant.validate_root(self)?;
        Ok(grant)
    }

    /// The physical root, for per-root bookkeeping in this process.
    pub(super) fn root_identity(&self) -> FilesystemIdentity {
        self.0.root_identity
    }

    /// Whether a holder in this process has this root's execution grant. A
    /// root that refuses a grant while this is false is most likely held by
    /// another process, which gives no release signal here (see
    /// `ROOTS_HELD_HERE` for the brief windows where it is not).
    pub(crate) fn held_in_this_process(&self) -> bool {
        ROOTS_HELD_HERE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&self.0.root_identity)
    }

    pub(crate) fn open(path: &Path) -> Result<Self> {
        #[cfg(not(any(unix, windows)))]
        {
            let _ = path;
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Download destination authority requires Unix",
            )
            .into());
        }
        #[cfg(any(unix, windows))]
        {
            let mut root = RecoveryRoot::open(path)?.ok_or_else(invalid_capability_path)?;
            root.initialize_library_id()?;
            Ok(Self(Arc::new(root)))
        }
    }

    /// Open the folder on a library volume that downloads are written to, and
    /// keep `drive`, the lock on that volume, for as long as it is open.
    pub(crate) fn open_on_volume(
        path: &Path,
        drive: Option<super::volumes::drive_lock::DriveLock>,
    ) -> Result<Self> {
        let mut root = RecoveryRoot::open(path)?.ok_or_else(invalid_capability_path)?;
        root.on_volume = true;
        root.drive = drive.map(Arc::new);
        root.initialize_library_id()?;
        Ok(Self(Arc::new(root)))
    }

    /// The folder `name` in this root on a volume, for a download.
    pub(crate) fn resolve_on_volume(
        &self,
        name: &str,
        volume: super::download_store::DownloadVolume,
    ) -> io::Result<DownloadRecoveryDestination> {
        let mut destination = self.resolve(Path::new(name))?;
        destination.volume = Some(volume);
        Ok(destination)
    }

    /// Open the private stage `TEMP_IMPORT_PREFIX + name`, creating it with
    /// the same owner-only permissions as [`Self::create_import_stage`] when
    /// `create` is set. A named stage is found again by a later attempt of
    /// the same work, so an interrupted transfer can resume in it. `None`
    /// when it does not exist and `create` is not set.
    pub(crate) fn open_named_import_stage(
        &self,
        name: &str,
        create: bool,
    ) -> Result<Option<DownloadRecoveryDestination>> {
        self.0.require_current()?;
        if name.is_empty() || name.contains(['/', '\\']) || name.starts_with('.') {
            return Err(invalid_capability_path().into());
        }
        let name = format!("{}{name}", super::importer::TEMP_IMPORT_PREFIX);
        let builder = cap_std::fs::DirBuilder::new();
        #[cfg(unix)]
        let builder = {
            use cap_std::fs::DirBuilderExt;
            let mut builder = builder;
            builder.mode(0o700);
            builder
        };
        if !create {
            match self.0.root.symlink_metadata(&name) {
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error.into()),
            }
        } else {
            match self.0.root.create_dir_with(&name, &builder) {
                Ok(()) => sync_directory(&self.0.root)?,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
        }
        let destination = self.resolve(Path::new(&name))?;
        destination.directory(false)?;
        Ok(Some(destination))
    }

    /// Exclusively create a private copied-import workspace under this held root.
    /// A failed bind after mkdir retains the workspace; it must never be recovered
    /// by scanning names or reacquiring pathname authority.
    pub(crate) fn create_import_stage(&self) -> Result<DownloadRecoveryDestination> {
        self.0.require_current()?;
        let name = format!(
            "{}{}",
            super::importer::TEMP_IMPORT_PREFIX,
            uuid::Uuid::new_v4()
        );
        let destination = self.resolve(Path::new(&name))?;
        let builder = cap_std::fs::DirBuilder::new();
        #[cfg(unix)]
        let builder = {
            use cap_std::fs::DirBuilderExt;
            let mut builder = builder;
            builder.mode(0o700);
            builder
        };
        self.0.root.create_dir_with(&name, &builder)?;
        if let Err(error) = destination
            .directory(false)
            .and_then(|_| sync_directory(&self.0.root))
        {
            return Err(PumasError::ImportFailed {
                message: format!(
                    "Created import workspace {} but could not establish durable custody: {error}; workspace retained, no automatic cleanup retry",
                    destination.display_path.display()
                ),
            });
        }
        Ok(destination)
    }

    pub(crate) fn resolve(&self, path: &Path) -> io::Result<DownloadRecoveryDestination> {
        self.0.require_current()?;
        // Find a prefix which is the configured root itself. Missing descendants
        // never determine identity, and symlinks below this prefix are rejected.
        let mut relative = (!path.is_absolute()).then(|| path.to_path_buf());
        for ancestor in path.ancestors().skip(1).filter(|_| path.is_absolute()) {
            if let Ok(metadata) = open_directory(ancestor).and_then(|dir| dir.dir_metadata()) {
                if filesystem_identity(&metadata) == Some(self.0.root_identity) {
                    relative = path.strip_prefix(ancestor).ok().map(Path::to_path_buf);
                    break;
                }
            }
        }
        let relative = relative.ok_or_else(invalid_capability_path)?;
        let text = relative.to_str().ok_or_else(invalid_capability_path)?;
        let text = if cfg!(windows) {
            text.replace('\\', "/")
        } else {
            text.to_string()
        };
        if !is_portable_relative_path(&text) {
            return Err(invalid_capability_path());
        }
        let destination = DownloadRecoveryDestination {
            authority: self.0.clone(),
            volume: None,
            display_path: self.0.root_canonical_path.join(&relative),
            creation_anchor: Arc::new(CreationAnchor::capture(&self.0.root, &relative)?),
            model_relative: relative,
            held: Arc::new(OnceLock::new()),
            file_parents: Arc::new(Mutex::new(BTreeMap::new())),
            import_released: Arc::new(Mutex::new(false)),
            import_payload: Arc::new(OnceLock::new()),
            #[cfg(test)]
            import_document_uncertainty: Arc::new(Mutex::new(None)),
            #[cfg(all(test, unix))]
            import_permission_failure: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            #[cfg(test)]
            cleanup_parent_sync: None,
        };
        match destination.directory(false) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                destination.require_directory_chain(&destination.model_relative, true)?;
            }
            Err(error) => return Err(error),
        }
        self.0.require_current()?;
        Ok(destination)
    }
}

struct RecoveryRoot {
    /// The folder for downloads on another volume of the library. The drive
    /// can come back elsewhere with other file numbers, so its destinations
    /// are known by the root's own id.
    on_volume: bool,
    /// Keeps that drive from being opened by itself while this is open.
    drive: Option<Arc<super::volumes::drive_lock::DriveLock>>,
    root: Dir,
    root_source_path: PathBuf,
    root_canonical_path: PathBuf,
    root_identity: FilesystemIdentity,
    library_id: Option<uuid::Uuid>,
}

impl RecoveryRoot {
    fn open(library_root: &Path) -> Result<Option<Self>> {
        let root = open_directory(library_root).map_err(PumasError::from)?;
        let held_metadata = root.dir_metadata()?;
        let Some(root_identity) = filesystem_identity(&held_metadata) else {
            return Ok(None);
        };
        let root_canonical_path = std::fs::canonicalize(library_root).map_err(PumasError::from)?;
        let authority = Self {
            on_volume: false,
            drive: None,
            library_id: read_library_id(&root)?,
            root,
            root_source_path: library_root.to_path_buf(),
            root_canonical_path,
            root_identity,
        };
        if authority.require_physical_current().is_err() {
            return Ok(None);
        }
        Ok(Some(authority))
    }

    /// The record's managed model folder, or why recovery cannot use it.
    fn assess_destination(
        self: &Arc<Self>,
        record: &ModelRecord,
    ) -> std::result::Result<DownloadRecoveryDestination, DownloadRecoveryUnavailable> {
        use DownloadRecoveryUnavailable::{DestinationNotManaged, LibraryNotConfirmed};
        if !is_portable_relative_path(&record.id) {
            return Err(DestinationNotManaged);
        }
        self.require_current().map_err(|_| LibraryNotConfirmed)?;
        let model_relative = PathBuf::from(&record.id);
        let display_path = self.root_canonical_path.join(&model_relative);
        if Path::new(&record.path) != display_path {
            return Err(DestinationNotManaged);
        }
        let model_metadata = self
            .root
            .symlink_metadata(&model_relative)
            .map_err(|error| self.destination_error(&model_relative, &error))?;
        if !model_metadata.is_dir() || model_metadata.is_symlink() {
            return Err(DestinationNotManaged);
        }
        let canonical = self
            .root
            .canonicalize(&model_relative)
            .map_err(|error| self.destination_error(&model_relative, &error))?;
        if canonical != model_relative {
            return Err(DestinationNotManaged);
        }
        self.require_current().map_err(|_| LibraryNotConfirmed)?;
        let creation_anchor = CreationAnchor::capture(&self.root, &model_relative)
            .map_err(|error| self.destination_error(&model_relative, &error))?;
        Ok(DownloadRecoveryDestination {
            authority: self.clone(),
            volume: None,
            creation_anchor: Arc::new(creation_anchor),
            model_relative,
            display_path,
            held: Arc::new(OnceLock::new()),
            file_parents: Arc::new(Mutex::new(BTreeMap::new())),
            import_released: Arc::new(Mutex::new(false)),
            import_payload: Arc::new(OnceLock::new()),
            #[cfg(test)]
            import_document_uncertainty: Arc::new(Mutex::new(None)),
            #[cfg(all(test, unix))]
            import_permission_failure: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            #[cfg(test)]
            cleanup_parent_sync: None,
        })
    }

    /// Why the model folder could not be used: the library itself changed,
    /// the folder is missing, a link or the wrong kind of file, or the
    /// filesystem could not answer (for example, a permission error).
    fn destination_error(
        &self,
        model_relative: &Path,
        error: &io::Error,
    ) -> DownloadRecoveryUnavailable {
        if self.require_current().is_err() {
            DownloadRecoveryUnavailable::LibraryNotConfirmed
        } else if error.kind() == io::ErrorKind::NotFound
            || is_link_or_kind_refusal(error)
            || self.has_linked_ancestor(model_relative)
        {
            DownloadRecoveryUnavailable::DestinationNotManaged
        } else {
            DownloadRecoveryUnavailable::DestinationUnreadable
        }
    }

    /// Whether the model folder or a folder above it (inside the library) is
    /// a link. Resolving through such a link is refused as an escape, which
    /// would otherwise read as a permission error.
    fn has_linked_ancestor(&self, model_relative: &Path) -> bool {
        model_relative
            .ancestors()
            .filter(|prefix| !prefix.as_os_str().is_empty())
            .any(|prefix| {
                self.root
                    .symlink_metadata(prefix)
                    .is_ok_and(|metadata| metadata.is_symlink())
            })
    }

    /// Why the download's files could not be checked: the library itself
    /// changed, a file is a link or not a regular file, or the filesystem
    /// could not answer.
    fn file_error(&self, error: &io::Error) -> DownloadRecoveryUnavailable {
        if self.require_current().is_err() {
            DownloadRecoveryUnavailable::LibraryNotConfirmed
        } else if is_link_or_kind_refusal(error) {
            DownloadRecoveryUnavailable::DestinationUnsafe
        } else {
            DownloadRecoveryUnavailable::DestinationUnreadable
        }
    }

    fn require_current(&self) -> io::Result<()> {
        self.require_physical_current()?;
        if read_library_id(&self.root)? != self.library_id {
            return Err(invalid_library_id());
        }
        Ok(())
    }

    fn require_physical_current(&self) -> io::Result<()> {
        let canonical = std::fs::canonicalize(&self.root_source_path)?;
        if canonical != self.root_canonical_path {
            return Err(invalid_capability_path());
        }
        let current = open_directory(&canonical)?.dir_metadata()?;
        if filesystem_identity(&current) != Some(self.root_identity) {
            return Err(invalid_capability_path());
        }
        let held = self.root.dir_metadata()?;
        if filesystem_identity(&held) != Some(self.root_identity) {
            return Err(invalid_capability_path());
        }
        Ok(())
    }

    fn initialize_library_id(&mut self) -> Result<()> {
        self.require_physical_current()?;
        #[cfg(not(windows))]
        if self.library_id.is_some() {
            return self.reconfirm_library_id();
        }
        let mut options = OpenOptions::new();
        options.read(true).write(true).create_new(true);
        nofollow_options(&mut options);
        // Concurrent non-exclusive creation can return ENOENT on macOS. Elect
        // one creator atomically, then open the winner's stable lock file.
        let lock = match self.root.open_with(LIBRARY_ID_LOCK, &options) {
            Ok(lock) => lock,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                options.create_new(false);
                self.root.open_with(LIBRARY_ID_LOCK, &options)?
            }
            Err(error) => return Err(error.into()),
        }
        .into_std();
        if !lock.metadata()?.is_file() {
            return Err(invalid_library_id().into());
        }
        // A copied library may contain its UUID marker without the lock file.
        // Ensure the Windows execution lock exists, but do not wait for an
        // active execution grant when the library identity is already known.
        #[cfg(windows)]
        if self.library_id.is_some() {
            return self.reconfirm_library_id();
        }
        fs2::FileExt::lock_exclusive(&lock)?;
        self.require_physical_current()?;
        // Another configured opener may have initialized it while we waited.
        if let Some(id) = read_library_id(&self.root)? {
            self.library_id = Some(id);
            return self.reconfirm_library_id();
        }
        let validator = Self {
            on_volume: self.on_volume,
            drive: None,
            root: self.root.try_clone()?,
            root_source_path: self.root_source_path.clone(),
            root_canonical_path: self.root_canonical_path.clone(),
            root_identity: self.root_identity,
            library_id: None,
        };
        let target = crate::metadata::AtomicJsonTarget::from_capability(
            self.root.try_clone()?,
            std::ffi::OsStr::new(LIBRARY_ID_MARKER),
            self.root_canonical_path.join(LIBRARY_ID_MARKER),
            move || {
                validator
                    .require_physical_current()
                    .map(|()| true)
                    .map_err(Into::into)
            },
        )?;
        let id = uuid::Uuid::new_v4();
        match target.publish_json(&LibraryIdDocument {
            schema_version: 1,
            library_id: id.to_string(),
        }) {
            Ok(crate::metadata::AtomicPublication::Durable) => {}
            Ok(crate::metadata::AtomicPublication::PublishedDurabilityUnknown { error }) => {
                return Err(error)
            }
            Ok(crate::metadata::AtomicPublication::VisibilityUnknown { error, cleanup }) => {
                return Err(crate::metadata::AtomicPublishFailure {
                    stage: crate::metadata::AtomicPublishStage::Rename,
                    kind: crate::metadata::AtomicPublishFailureKind::Filesystem,
                    error,
                    cleanup,
                }
                .into_error());
            }
            Err(failure) => return Err(failure.into_error()),
        }
        self.library_id = Some(id);
        self.require_current()?;
        Ok(())
    }

    fn reconfirm_library_id(&self) -> Result<()> {
        self.require_current()?;
        let mut options = OpenOptions::new();
        options.read(true).write(cfg!(windows));
        nofollow_options(&mut options);
        let marker = self.root.open_with(LIBRARY_ID_MARKER, &options)?.into_std();
        if !marker.metadata()?.is_file() {
            return Err(invalid_library_id().into());
        }
        marker.sync_all()?;
        self.require_current()?;
        sync_directory(&self.root)?;
        self.require_current()?;
        Ok(())
    }
}

impl DownloadRecoveryDestination {
    /// Observe durable destructive custody while the caller holds this root's
    /// execution grant. An absent index is allowed for standalone download roots;
    /// an existing index must be readable and authoritative.
    pub(crate) fn assert_no_intent_deletion_claim(&self) -> Result<()> {
        self.authority.require_current()?;
        let database = self.authority.root_canonical_path.join("models.db");
        let before = match self.authority.root.symlink_metadata("models.db") {
            Ok(metadata) if metadata.is_file() => metadata,
            Ok(_) => return Err(invalid_capability_path().into()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.authority.require_current()?;
                return Ok(());
            }
            Err(error) => return Err(error.into()),
        };
        let index = crate::index::ModelIndex::open_read_only(&database)?;
        let claims = index.list_intent_model_deletion_claims()?;
        let after = self.authority.root.symlink_metadata("models.db")?;
        self.authority.require_current()?;
        if !after.is_file() || filesystem_identity(&before) != filesystem_identity(&after) {
            return Err(invalid_capability_path().into());
        }
        if claims
            .iter()
            .any(|claim| claim.model_id == self.library_model_id())
        {
            return Err(PumasError::Config {
                message: crate::model_library::mutation_authority::left_claim_reason(
                    &self.library_model_id(),
                ),
            });
        }
        Ok(())
    }

    /// Observed catalog identity, not authority to perform filesystem effects.
    pub(crate) fn library_model_id(&self) -> String {
        if let Some(volume) = &self.volume {
            return volume.model_id.clone();
        }
        self.model_relative
            .components()
            .map(|component| component.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/")
    }

    pub(crate) fn execution_root(&self) -> DownloadDestinationRoot {
        DownloadDestinationRoot(self.authority.clone())
    }

    /// Logical library identity survives remounts and clones; it grants no
    /// filesystem authority. Physical identity still governs every effect.
    pub(crate) fn persisted_identity(
        &self,
    ) -> Result<super::download_store::PersistedDestinationIdentity> {
        self.authority.require_current()?;
        let id = self.authority.library_id.ok_or_else(invalid_library_id)?;
        Ok(super::download_store::PersistedDestinationIdentity {
            library_root: format!("uuid:{id}"),
            relative_target: portable_native_path(&self.model_relative),
        })
    }

    /// Transfer already-held directory authority into the neutral workspace.
    /// The model root and destination chain remain revalidated on every effect.
    pub(crate) fn acquisition_workspace(
        &self,
        execution_lease: Arc<dyn Send + Sync>,
    ) -> Result<crate::acquisition::AcquisitionWorkspace> {
        let directory = self.directory(false)?;
        let destination = self.clone();
        let expected = directory_identity(&directory)?;
        let locator = self.persisted_identity()?;
        crate::acquisition::AcquisitionWorkspace::from_capability(
            directory,
            crate::acquisition::WorkspaceIdentity {
                root_identity: locator.library_root,
                relative_target: locator.relative_target,
            },
            execution_lease,
            move || {
                if directory_identity(&destination.directory(false)?)? != expected {
                    return Err(invalid_capability_path().into());
                }
                Ok(())
            },
        )
    }

    /// The lock on its volume, to keep that when the folder is closed.
    pub(crate) fn drive(&self) -> Option<Arc<super::volumes::drive_lock::DriveLock>> {
        self.authority.drive.clone()
    }

    pub(crate) fn volume(&self) -> Option<&super::download_store::DownloadVolume> {
        self.volume.as_ref()
    }

    pub(crate) fn identity(&self) -> DestinationIdentity {
        let relative = portable_native_path(&self.model_relative);
        match self.authority.library_id {
            Some(id) if self.authority.on_volume => DestinationIdentity::on_volume(id, relative),
            _ => DestinationIdentity {
                root: self.authority.root_identity,
                relative,
            },
        }
    }

    fn directory(&self, create: bool) -> io::Result<Dir> {
        self.directory_if_present(create)?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "Download destination does not exist",
            )
        })
    }

    /// Absence is legitimate only before this capability has held a target.
    /// Root and creation-anchor failures never become successful empty cleanup.
    fn directory_if_present(&self, create: bool) -> io::Result<Option<Dir>> {
        self.authority.require_current()?;
        let anchor = &self.creation_anchor;
        if directory_identity(&open_directory_chain(
            &self.authority.root,
            &anchor.relative,
            false,
        )?)? != anchor.identity
        {
            return Err(invalid_capability_path());
        }
        let directory = match open_directory_chain(
            &anchor.directory,
            &anchor.tail,
            create && self.held.get().is_none(),
        ) {
            Ok(directory) => directory,
            Err(error)
                if !create
                    && self.held.get().is_none()
                    && error.kind() == io::ErrorKind::NotFound =>
            {
                self.authority.require_current()?;
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let identity = directory_identity(&directory)?;
        if let Some(held) = self.held.get() {
            if held.identity != identity {
                return Err(invalid_capability_path());
            }
        } else {
            let _ = self.held.set(HeldDestination {
                directory: directory.try_clone()?,
                identity,
            });
        }
        let held = self.held.get().ok_or_else(invalid_capability_path)?;
        if held.identity != identity {
            return Err(invalid_capability_path());
        }
        self.authority.require_current()?;
        held.directory.try_clone().map(Some)
    }

    pub(crate) fn import_receipt_claimed(&self) -> io::Result<bool> {
        let Some(directory) = self.directory_if_present(false)? else {
            return Ok(false);
        };
        let claimed = match directory.symlink_metadata(IMPORT_RECEIPT) {
            Ok(_) => true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(error),
        };
        self.directory(false)?;
        Ok(claimed)
    }

    pub(crate) fn model_directory_exists(&self) -> io::Result<bool> {
        Ok(self.directory_if_present(false)?.is_some())
    }

    pub(crate) fn prepare(&self) -> io::Result<()> {
        self.directory(true).map(|_| ())
    }

    pub(crate) fn read_model_metadata(&self) -> Result<Option<crate::models::ModelMetadata>> {
        let Some(directory) = self.directory_if_present(false)? else {
            return Ok(None);
        };
        let metadata = Self::read_provenance_file(&directory, "metadata.json")?
            .map(serde_json::from_value)
            .transpose()?;
        self.directory(false)?;
        Ok(metadata)
    }

    pub(crate) fn read_model_metadata_value(&self) -> Result<Option<Value>> {
        let Some(directory) = self.directory_if_present(false)? else {
            return Ok(None);
        };
        let metadata = Self::read_provenance_file(&directory, "metadata.json")?;
        self.directory(false)?;
        Ok(metadata)
    }

    pub(crate) fn write_model_metadata(
        &self,
        metadata: &crate::models::ModelMetadata,
    ) -> Result<()> {
        self.write_model_metadata_value(&serde_json::to_value(metadata)?)
    }

    /// Only the copied producer uses this publication primitive to establish
    /// its initial Pending identity. Ordinary typed/raw edits preserve gates.
    pub(crate) fn write_copied_import_metadata(
        &self,
        metadata: &crate::models::ModelMetadata,
    ) -> Result<()> {
        require_import_document_size(metadata)?;
        self.publish_model_metadata_value(&serde_json::to_value(metadata)?)
    }

    /// Raw re-publication is used by the HF completion owner. It cannot erase
    /// or alter a copied producer's gates, including malformed raw identity.
    pub(crate) fn write_model_metadata_value(&self, metadata: &Value) -> Result<()> {
        require_import_document_size(metadata)?;
        let existing = self.read_model_metadata_value()?;
        let previous = existing
            .as_ref()
            .and_then(|value| value.get("import_publication"));
        let next = metadata.get("import_publication");
        if self.import_receipt_claimed()? && previous.is_none_or(|value| value.is_null())
            || previous.filter(|value| !value.is_null()) != next.filter(|value| !value.is_null())
            || previous.is_some_and(|value| !value.is_null())
                && ["import_state", "validation_state"].iter().any(|field| {
                    existing.as_ref().and_then(|value| value.get(*field)) != metadata.get(*field)
                })
        {
            return Err(PumasError::Validation {
                field: "import_publication".into(),
                message: "Metadata publication cannot replace copied-import identity or readiness"
                    .into(),
            });
        }
        self.publish_model_metadata_value(metadata)
    }

    fn publish_model_metadata_value(&self, metadata: &Value) -> Result<()> {
        let directory = self.directory(false)?;
        let expected = directory_identity(&directory)?;
        let destination = self.clone();
        let target = crate::metadata::AtomicJsonTarget::from_capability(
            directory,
            std::ffi::OsStr::new("metadata.json"),
            self.display_path.join("metadata.json"),
            move || Ok(directory_identity(&destination.directory(false)?)? == expected),
        )?;
        match target.publish_json(metadata) {
            Ok(crate::metadata::AtomicPublication::Durable) => Ok(()),
            Ok(crate::metadata::AtomicPublication::PublishedDurabilityUnknown { error }) => {
                Err(error)
            }
            Ok(crate::metadata::AtomicPublication::VisibilityUnknown { error, cleanup }) => {
                Err(crate::metadata::AtomicPublishFailure {
                    stage: crate::metadata::AtomicPublishStage::Rename,
                    kind: crate::metadata::AtomicPublishFailureKind::Filesystem,
                    error,
                    cleanup,
                }
                .into_error())
            }
            Err(failure) => Err(failure.into_error()),
        }
    }

    /// Exclusive output creation also detects filesystem-equivalent names.
    /// The returned descriptor owns all writes and permission restoration.
    pub(crate) fn create_import_file(&self, filename: &str) -> io::Result<std::fs::File> {
        let (parent, name) = self.file_parent(filename, true)?;
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        nofollow_options(&mut options);
        #[cfg(unix)]
        options.mode(0o600);
        let file = parent.open_with(name, &options)?.into_std();
        if !file.metadata()?.is_file() {
            return Err(invalid_capability_path());
        }
        Ok(file)
    }

    pub(crate) fn open_import_file(&self, filename: &str) -> io::Result<std::fs::File> {
        let (parent, name) = self.file_parent(filename, false)?;
        let mut options = OpenOptions::new();
        options.read(true);
        nofollow_options(&mut options);
        let file = parent.open_with(name, &options)?.into_std();
        if !file.metadata()?.is_file() || file.metadata()?.file_type().is_symlink() {
            return Err(invalid_capability_path());
        }
        Ok(file)
    }

    /// Preserve copied bundle directories, including empty components, without
    /// merging filesystem-equivalent source names into an existing directory.
    pub(crate) fn create_import_directory(&self, relative: &str) -> io::Result<()> {
        let (parent, name) = self.file_parent(relative, true)?;
        parent.create_dir(&name)?;
        let directory = self
            .payload_directory_if_present(Path::new(relative), false)?
            .ok_or_else(invalid_capability_path)?;
        sync_directory(&directory)?;
        sync_directory(&parent)
    }

    pub(crate) fn import_component_exists(&self, relative: &str) -> io::Result<bool> {
        let Some((parent, name)) = self.file_parent_if_present(relative, false)? else {
            return Ok(false);
        };
        match parent.symlink_metadata(&name) {
            Ok(metadata) if metadata.is_dir() && !metadata.is_symlink() => Ok(self
                .payload_directory_if_present(Path::new(relative), false)?
                .is_some()),
            Ok(metadata) if metadata.is_file() && !metadata.is_symlink() => {
                self.open_import_file(relative).map(|_| true)
            }
            Ok(_) => Err(invalid_capability_path()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Publication and cleanup must not adopt replacement or newly introduced
    /// child directories. Validate every observed binding and the complete tree.
    /// The root grant excludes cooperating writers throughout this
    /// check/use interval; arbitrary hostile equal-authority mutation is not
    /// excluded by a preflight check and is not claimed here.
    pub(crate) fn validate_import_stage_bindings(&self) -> Result<()> {
        self.require_import_bound()?;
        let root = self.directory(false)?;
        let known = self
            .file_parents
            .lock()
            .map_err(|_| io::Error::other("Import descendant authority lock poisoned"))?
            .clone();
        for (relative, held) in &known {
            if directory_identity(&open_directory_chain(&root, relative, false)?)? != held.identity
            {
                return Err(invalid_capability_path().into());
            }
        }
        let identities = known
            .into_values()
            .map(|held| (held.identity, held))
            .collect();
        Ok(validate_import_descendants(&root, &identities)?)
    }

    /// Validate the complete import tree before deleting any payload.
    pub(crate) fn remove_import_stage_all(&self) -> Result<()> {
        self.validate_import_stage_bindings()?;
        if let Some(expected) = self.import_payload.get() {
            self.verify_import_bindings(expected)?;
        }
        self.remove_model_directory_all()
    }

    pub(crate) fn read_import_json(&self, filename: &str) -> Result<Option<Value>> {
        match self.open_import_file(filename) {
            Ok(file) => match serde_json::from_reader(file) {
                Ok(value) => Ok(Some(value)),
                Err(error) if error.is_io() => Err(error.into()),
                // Optional runtime-hint JSON historically treats invalid data
                // as no hint. Filesystem failures must still reach the owner.
                Err(_) => Ok(None),
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub(crate) fn sync_import_payload(&self, filenames: &[String]) -> io::Result<()> {
        for filename in filenames {
            let (parent, _) = self.file_parent(filename, false)?;
            sync_directory(&parent)?;
        }
        sync_directory(&self.directory(false)?)
    }

    /// Remove only the bound model directory, using held directory-relative
    /// operations. Symlinks inside the payload are unlinked, never traversed.
    /// The caller retains native exclusion and either a durable deletion claim
    /// or exclusive custody of an unpublished import workspace.
    pub(crate) fn remove_model_directory_all(&self) -> Result<()> {
        let directory = self.directory(false)?;
        let parent_relative = self
            .model_relative
            .parent()
            .ok_or_else(invalid_capability_path)?;
        let name = self
            .model_relative
            .file_name()
            .ok_or_else(invalid_capability_path)?;
        let parent = open_directory_chain(&self.authority.root, parent_relative, false)?;
        let expected = directory_identity(&directory)?;
        if directory_identity(&open_directory_chain(&parent, Path::new(name), false)?)? != expected
        {
            return Err(invalid_capability_path().into());
        }
        remove_held_directory_contents(&directory)?;
        self.authority.require_current()?;
        if directory_identity(&open_directory_chain(&parent, Path::new(name), false)?)? != expected
        {
            return Err(invalid_capability_path().into());
        }
        parent.remove_dir(name)?;
        sync_directory(&parent)?;
        self.authority.require_current()?;
        Ok(())
    }

    /// Remove the bound directory when its whole tree holds no file: empty
    /// subdirectories go with it. Any file (or symlink, or unreadable entry)
    /// refuses with `DirectoryNotEmpty` before the bound directory is removed;
    /// empty subdirectories already visited may have been removed by then,
    /// which loses nothing.
    pub(crate) fn remove_empty_directory_tree(&self) -> Result<()> {
        fn remove_empty_children(directory: &Dir) -> io::Result<()> {
            for entry in directory.entries()? {
                let name = entry?.file_name();
                if !directory.symlink_metadata(&name)?.is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::DirectoryNotEmpty,
                        "the directory holds a file",
                    ));
                }
                let child = open_directory_chain(directory, Path::new(&name), false)?;
                remove_empty_children(&child)?;
                directory.remove_dir(&name)?;
            }
            Ok(())
        }
        let directory = self.directory(false)?;
        let parent_relative = self
            .model_relative
            .parent()
            .ok_or_else(invalid_capability_path)?;
        let name = self
            .model_relative
            .file_name()
            .ok_or_else(invalid_capability_path)?;
        let parent = open_directory_chain(&self.authority.root, parent_relative, false)?;
        let expected = directory_identity(&directory)?;
        remove_empty_children(&directory)?;
        self.authority.require_current()?;
        if directory_identity(&open_directory_chain(&parent, Path::new(name), false)?)? != expected
        {
            return Err(invalid_capability_path().into());
        }
        parent.remove_dir(name)?;
        sync_directory(&parent)?;
        Ok(())
    }

    /// After this model directory was moved away, remove the parent
    /// directories it leaves empty, up to but not including the storage
    /// bucket (the first path segment). Removal is a held-directory `rmdir`,
    /// which refuses a directory that is not empty, so a family directory that
    /// still holds another model, or gained one meanwhile, stays. Returns the
    /// root-relative directories removed.
    pub(crate) fn remove_empty_parents(&self) -> Result<Vec<PathBuf>> {
        self.authority.require_current()?;
        let mut removed = Vec::new();
        let mut current = self.model_relative.parent();
        while let Some(directory) = current {
            if directory.components().count() < 2 {
                break;
            }
            let parent_relative = directory.parent().ok_or_else(invalid_capability_path)?;
            let name = directory.file_name().ok_or_else(invalid_capability_path)?;
            let parent = open_directory_chain(&self.authority.root, parent_relative, false)?;
            match parent.remove_dir(name) {
                Ok(()) => {
                    sync_directory(&parent)?;
                    removed.push(directory.to_path_buf());
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::DirectoryNotEmpty
                            | io::ErrorKind::AlreadyExists
                            | io::ErrorKind::NotFound
                    ) =>
                {
                    break;
                }
                Err(error) => return Err(error.into()),
            }
            current = directory.parent();
        }
        self.authority.require_current()?;
        Ok(removed)
    }

    /// Relocate a bound directory between held roots without replacing a
    /// destination. The caller retains grants for both roots; cross-filesystem
    /// copying is not authorized by this capability.
    pub(crate) fn rename_model_directory_noreplace(&self, target: &Self) -> Result<()> {
        match self.publish_model_directory_noreplace(target)? {
            crate::metadata::AtomicPublication::Durable => Ok(()),
            crate::metadata::AtomicPublication::PublishedDurabilityUnknown { error }
            | crate::metadata::AtomicPublication::VisibilityUnknown { error, .. } => Err(error),
        }
    }

    /// After a failed move to `target`: whether the disk is as before it. The
    /// folder moves as a whole, so that is so while the held folder is still in
    /// its place with its `record`, and nothing is at `target`. In doubt, no.
    pub(crate) fn move_changed_nothing(&self, target: &Self, record: &Value) -> bool {
        matches!(target.directory_if_present(false), Ok(None))
            && matches!(
                self.read_model_metadata(),
                Ok(Some(held)) if serde_json::to_value(&held).is_ok_and(|held| held == *record)
            )
    }

    /// An Err guarantees rename was not observed successful. Once the syscall
    /// succeeds, every later failure is a published outcome, never rollback authority.
    pub(crate) fn publish_model_directory_noreplace(
        &self,
        target: &Self,
    ) -> Result<crate::metadata::AtomicPublication> {
        #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
        {
            let _ = target;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Held model relocation requires an atomic no-replace rename",
            )
            .into())
        }
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        {
            self.authority.require_current()?;
            target.authority.require_current()?;
            let source = self.directory(false)?;
            let expected = directory_identity(&source)?;
            if target.directory_if_present(false)?.is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "Model relocation destination already exists",
                )
                .into());
            }
            let source_parent = open_directory_chain(
                &self.authority.root,
                self.model_relative
                    .parent()
                    .ok_or_else(invalid_capability_path)?,
                false,
            )?;
            let target_parent = open_directory_chain(
                &target.authority.root,
                target
                    .model_relative
                    .parent()
                    .ok_or_else(invalid_capability_path)?,
                true,
            )?;
            let source_name = self
                .model_relative
                .file_name()
                .ok_or_else(invalid_capability_path)?;
            let target_name = target
                .model_relative
                .file_name()
                .ok_or_else(invalid_capability_path)?;
            if directory_identity(&open_directory_chain(
                &source_parent,
                Path::new(source_name),
                false,
            )?)? != expected
            {
                return Err(invalid_capability_path().into());
            }
            #[cfg(windows)]
            {
                crate::platform::capability_fs::rename_at(
                    &source_parent,
                    source_name,
                    &target_parent,
                    target_name,
                    false,
                )?;
            }
            #[cfg(unix)]
            {
                use std::os::unix::ffi::OsStrExt;
                let source_c = std::ffi::CString::new(source_name.as_bytes())
                    .map_err(|_| invalid_capability_path())?;
                let target_c = std::ffi::CString::new(target_name.as_bytes())
                    .map_err(|_| invalid_capability_path())?;
                // A capability directory may use O_PATH, which supports renameat2
                // but rejects fsync. Open "." relative to each held parent to get
                // readable directory descriptors usable for both operations.
                let source_parent = source_parent.open(".")?.into_std();
                let target_parent = target_parent.open(".")?.into_std();
                self.authority.require_current()?;
                target.authority.require_current()?;
                rename_held_directories_noreplace(
                    &source_parent,
                    &source_c,
                    &target_parent,
                    &target_c,
                )?;
            }
            // Publication is already visible. Do not turn fsync or identity
            // confirmation failures into a pre-publication error.
            let durability = (|| -> Result<()> {
                #[cfg(test)]
                if let Some(sync) = &self.cleanup_parent_sync {
                    sync(&source_parent)?;
                }
                sync_directory(&source_parent)?;
                sync_directory(&target_parent)?;
                Ok(())
            })();
            if let Err(error) = durability {
                return Ok(
                    crate::metadata::AtomicPublication::PublishedDurabilityUnknown { error },
                );
            }
            let confirmation = (|| -> Result<()> {
                self.authority.require_current()?;
                target.authority.require_current()?;
                if directory_identity(&target.directory(false)?)? != expected {
                    return Err(invalid_capability_path().into());
                }
                Ok(())
            })();
            Ok(match confirmation {
                Ok(()) => crate::metadata::AtomicPublication::Durable,
                Err(error) => crate::metadata::AtomicPublication::VisibilityUnknown {
                    error,
                    cleanup: crate::metadata::StagingCleanup::NotRequired,
                },
            })
        }
    }

    /// Observe existing download provenance through the held destination.
    /// The caller owns revision policy and must repeat this observation under
    /// its destination reservation before admitting effects.
    pub(crate) fn read_download_provenance(&self) -> Result<(Option<Value>, Option<Value>)> {
        let Some(directory) = self.directory_if_present(false)? else {
            return Ok((None, None));
        };
        let metadata = Self::read_provenance_file(&directory, "metadata.json")?;
        let marker = Self::read_provenance_file(&directory, ".pumas_download")?;
        // A replaced directory/root is a refusal, never an empty observation.
        self.directory(false)?;
        Ok((metadata, marker))
    }

    fn read_provenance_file(directory: &Dir, name: &str) -> Result<Option<Value>> {
        let mut options = OpenOptions::new();
        options.read(true);
        nofollow_options(&mut options);
        let file = match directory.open_with(name, &options) {
            Ok(file) => file.into_std(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if !file.metadata()?.is_file() {
            return Err(invalid_capability_path().into());
        }
        let mut bytes = Vec::new();
        file.take(IMPORT_DOCUMENT_MAX_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > IMPORT_DOCUMENT_MAX_BYTES {
            return Err(PumasError::Validation {
                field: "import_publication.evidence_size".into(),
                message: "Held metadata/provenance exceeds its bounded observation limit".into(),
            });
        }
        let value: Value = serde_json::from_slice(&bytes).map_err(|source| PumasError::Json {
            message: "Download provenance is not valid JSON".to_string(),
            source: Some(source),
        })?;
        if !value.is_object() {
            return Err(PumasError::Validation {
                field: "download.provenance".to_string(),
                message: "Download provenance must be a JSON object".to_string(),
            });
        }
        Ok(Some(value))
    }

    fn file_parent(&self, file: &str, create: bool) -> io::Result<(Dir, String)> {
        self.file_parent_if_present(file, create)?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "Download file parent does not exist",
            )
        })
    }

    fn file_parent_if_present(
        &self,
        file: &str,
        create: bool,
    ) -> io::Result<Option<(Dir, String)>> {
        if !is_portable_relative_path(file) {
            return Err(invalid_capability_path());
        }
        let path = Path::new(file);
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(invalid_capability_path)?;
        Ok(self
            .payload_directory_if_present(path.parent().unwrap_or(Path::new("")), create)?
            .map(|directory| (directory, name.to_owned())))
    }

    fn payload_directory_if_present(&self, path: &Path, create: bool) -> io::Result<Option<Dir>> {
        self.require_import_bound()?;
        let Some(mut directory) = self.directory_if_present(false)? else {
            return Ok(None);
        };
        let mut relative = PathBuf::new();
        for component in path.components() {
            let Component::Normal(component) = component else {
                return Err(invalid_capability_path());
            };
            relative.push(component);
            let known = {
                self.file_parents
                    .lock()
                    .map_err(|_| io::Error::other("Download parent authority lock poisoned"))?
                    .get(&relative)
                    .cloned()
            };
            let next = match open_directory_chain(
                &directory,
                Path::new(component),
                create && known.is_none(),
            ) {
                Ok(directory) => directory,
                Err(error)
                    if !create && known.is_none() && error.kind() == io::ErrorKind::NotFound =>
                {
                    return Ok(None);
                }
                Err(error) => return Err(error),
            };
            let identity = directory_identity(&next)?;
            let candidate = Arc::new(HeldDestination {
                directory: next,
                identity,
            });
            let held = {
                let mut parents = self
                    .file_parents
                    .lock()
                    .map_err(|_| io::Error::other("Download parent authority lock poisoned"))?;
                parents.entry(relative.clone()).or_insert(candidate).clone()
            };
            if held.identity != identity {
                return Err(invalid_capability_path());
            }
            directory = held.directory.try_clone()?;
        }
        Ok(Some(directory))
    }

    /// Publish the unchanged object schema through held directory authority.
    pub(crate) fn write_marker(&self, marker: &Value) -> crate::metadata::AtomicPublishResult {
        if !marker.is_object() {
            return Err(Box::new(crate::metadata::AtomicPublishFailure {
                stage: crate::metadata::AtomicPublishStage::Serialization,
                kind: crate::metadata::AtomicPublishFailureKind::InvalidData,
                error: PumasError::Other("Download marker must be a JSON object".into()),
                cleanup: crate::metadata::StagingCleanup::NotRequired,
            }));
        }
        let admitted = (|| -> Result<crate::metadata::AtomicJsonTarget> {
            let parent = self.directory(false)?;
            let expected = directory_identity(&parent)?;
            let destination = self.clone();
            crate::metadata::AtomicJsonTarget::from_capability(
                parent,
                std::ffi::OsStr::new(".pumas_download"),
                self.display_path.join(".pumas_download"),
                move || Ok(directory_identity(&destination.directory(false)?)? == expected),
            )
        })();
        match admitted {
            Ok(target) => target.publish_json(marker),
            Err(error) => Err(Box::new(crate::metadata::AtomicPublishFailure {
                stage: crate::metadata::AtomicPublishStage::TargetAdmission,
                kind: crate::metadata::AtomicPublishFailureKind::TargetUnavailable,
                error,
                cleanup: crate::metadata::StagingCleanup::NotRequired,
            })),
        }
    }
    pub(crate) fn display_path(&self) -> &Path {
        &self.display_path
    }

    #[cfg(test)]
    pub(crate) fn authority_strong_count(&self) -> usize {
        Arc::strong_count(&self.authority)
    }

    /// Why the download's files cannot be written, or `None` when they can.
    pub(crate) fn preflight_reason(&self, files: &[String]) -> Option<DownloadRecoveryUnavailable> {
        // The model folder itself is judged as a destination: if it changed
        // since it was assessed (removed or replaced by a link), it is not
        // managed, and removal is not offered for it.
        if let Err(error) = self
            .authority
            .require_current()
            .and_then(|()| self.require_directory_chain(&self.model_relative, false))
        {
            return Some(
                self.authority
                    .destination_error(&self.model_relative, &error),
            );
        }
        self.preflight(files)
            .err()
            .map(|error| self.authority.file_error(&error))
    }

    pub(crate) fn preflight(&self, files: &[String]) -> io::Result<()> {
        self.authority.require_current()?;
        self.require_directory_chain(&self.model_relative, false)?;
        for file in files {
            let file = Path::new(file);
            let relative = self.model_relative.join(file);
            if let Some(parent) = relative.parent() {
                self.require_directory_chain(parent, true)?;
            }
            self.require_regular_or_missing(&relative)?;
            self.require_regular_or_missing(&self.part_relative(file))?;
        }
        self.authority.require_current()?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn create_parent(&self, file: &str) -> io::Result<()> {
        self.file_parent(file, true).map(|_| ())
    }

    pub(crate) fn file_len(&self, file: &str) -> io::Result<Option<u64>> {
        self.regular_file_len(&self.model_relative.join(file))
    }

    /// Metadata-only observation through the held, no-follow parent capability.
    /// Never opens or hashes the selected payload.
    pub(crate) fn observe_retained_file(&self, file: &str) -> io::Result<Option<Value>> {
        self.authority.require_current()?;
        let Some((parent, name)) = self.file_parent_if_present(file, false)? else {
            return Ok(None);
        };
        let metadata = match parent.symlink_metadata(name) {
            Ok(metadata) if metadata.is_file() && !metadata.is_symlink() => metadata,
            Ok(_) => return Err(invalid_capability_path()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let identity = filesystem_identity(&metadata).ok_or_else(invalid_capability_path)?;
        let modified = metadata
            .modified()?
            .into_std()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| invalid_capability_path())?;
        self.authority.require_current()?;
        Ok(Some(
            serde_json::json!({"identity":identity,"size":metadata.len(),
            "modified_seconds":modified.as_secs(),"modified_nanoseconds":modified.subsec_nanos()}),
        ))
    }

    pub(crate) fn part_len(&self, file: &str) -> io::Result<Option<u64>> {
        self.regular_file_len(&self.part_relative(Path::new(file)))
    }

    /// Verify an admitted file through its held directory authority.
    /// Missing size/hash evidence remains unknown; it is never inferred here.
    /// The caller retains the execution reservation and owns this blocking read.
    pub(crate) fn verify_download_file(
        &self,
        filename: &str,
        is_partial: bool,
        expected_size: Option<u64>,
        expected_sha256: Option<&str>,
    ) -> Result<()> {
        if expected_sha256.is_some_and(|value| {
            value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit())
        }) {
            return Err(invalid_download_integrity(
                "Expected SHA256 is not a complete hexadecimal digest",
            ));
        }
        let (parent, name) = self.file_parent(filename, false)?;
        let name = if is_partial {
            format!(
                "{name}{}",
                crate::config::NetworkConfig::DOWNLOAD_TEMP_SUFFIX
            )
        } else {
            name
        };
        let mut options = OpenOptions::new();
        options.read(true);
        nofollow_options(&mut options);
        let mut file = parent.open_with(&name, &options)?.into_std();
        let before = Metadata::from_file(&file)?;
        if !before.is_file() {
            return Err(invalid_capability_path().into());
        }
        if expected_size.is_some_and(|expected| expected != before.len()) {
            return Err(invalid_download_integrity(
                "Downloaded file size does not match expected size",
            ));
        }
        let actual_sha256 = if expected_sha256.is_some() {
            let mut hasher = Sha256::new();
            let mut buffer = [0_u8; 64 * 1024];
            loop {
                let count = file.read(&mut buffer)?;
                if count == 0 {
                    break;
                }
                hasher.update(&buffer[..count]);
            }
            Some(hex::encode(hasher.finalize()))
        } else {
            None
        };
        let after = Metadata::from_file(&file)?;
        let (current_parent, _) = self.file_parent(filename, false)?;
        let current = current_parent.open_with(&name, &options)?.into_std();
        let current_metadata = Metadata::from_file(&current)?;
        if !current_metadata.is_file()
            || filesystem_identity(&before) != filesystem_identity(&current_metadata)
            || before.len() != after.len()
            || before.modified()? != after.modified()?
            || after.len() != current_metadata.len()
            || after.modified()? != current_metadata.modified()?
        {
            return Err(invalid_download_integrity(
                "Downloaded file changed during verification",
            ));
        }
        if let (Some(expected), Some(actual)) = (expected_sha256, actual_sha256) {
            if !actual.eq_ignore_ascii_case(expected) {
                return Err(PumasError::HashMismatch {
                    expected: expected.to_ascii_lowercase(),
                    actual,
                });
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn open_part(&self, file: &str, append: bool) -> io::Result<std::fs::File> {
        let (parent, name) = self.file_parent(file, true)?;
        let name = format!(
            "{name}{}",
            crate::config::NetworkConfig::DOWNLOAD_TEMP_SUFFIX
        );
        let mut options = OpenOptions::new();
        nofollow_options(&mut options);
        if append {
            options.append(true);
        } else {
            options.write(true).create(true);
        }
        let file = parent.open_with(name, &options)?.into_std();
        // Windows can open a reparse point itself, unlike O_NOFOLLOW. Check
        // the held object before truncation so no link or non-file is changed.
        if !file.metadata()?.is_file() {
            return Err(invalid_capability_path());
        }
        if !append {
            file.set_len(0)?;
        }
        Ok(file)
    }

    pub(crate) fn remove_part(&self, file: &str) -> io::Result<()> {
        let Some((parent, name)) = self.file_parent_if_present(file, false)? else {
            return Ok(());
        };
        let name = format!(
            "{name}{}",
            crate::config::NetworkConfig::DOWNLOAD_TEMP_SUFFIX
        );
        self.remove_file_durable(&parent, &name)
    }

    #[cfg(test)]
    pub(crate) fn rename_part_to_file(&self, file: &str) -> io::Result<()> {
        let (parent, name) = self.file_parent(file, false)?;
        let part = format!(
            "{name}{}",
            crate::config::NetworkConfig::DOWNLOAD_TEMP_SUFFIX
        );
        parent.rename(part, &parent, name)
    }

    pub(crate) fn remove_marker(&self) -> io::Result<()> {
        let Some(directory) = self.directory_if_present(false)? else {
            return Ok(());
        };
        self.remove_file_durable(&directory, ".pumas_download")
    }

    fn remove_file_durable(&self, parent: &Dir, name: &str) -> io::Result<()> {
        match parent.remove_file(name) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        // An earlier unlink may have succeeded before its directory sync failed.
        // Absence alone is not durable cleanup proof, so retries sync again.
        #[cfg(test)]
        if let Some(sync) = &self.cleanup_parent_sync {
            return sync(parent);
        }
        sync_directory(parent)
    }

    fn regular_file_len(&self, relative: &Path) -> io::Result<Option<u64>> {
        let file = relative
            .strip_prefix(&self.model_relative)
            .map_err(|_| invalid_capability_path())?;
        let file = portable_native_path(file);
        let Some((parent, name)) = self.file_parent_if_present(&file, false)? else {
            return Ok(None);
        };
        match parent.symlink_metadata(name) {
            Ok(metadata) if metadata.is_file() => Ok(Some(metadata.len())),
            Ok(_) => Err(invalid_capability_path()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn require_regular_or_missing(&self, relative: &Path) -> io::Result<()> {
        self.regular_file_len(relative).map(|_| ())
    }

    fn require_directory_chain(&self, relative: &Path, allow_missing_tail: bool) -> io::Result<()> {
        let mut current = PathBuf::new();
        let mut missing = false;
        for component in relative.components() {
            let Component::Normal(component) = component else {
                return Err(invalid_capability_path());
            };
            current.push(component);
            if missing {
                continue;
            }
            match self.authority.root.symlink_metadata(&current) {
                Ok(metadata) if metadata.is_dir() => {}
                Ok(_) => return Err(invalid_capability_path()),
                Err(error) if allow_missing_tail && error.kind() == io::ErrorKind::NotFound => {
                    missing = true;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn part_relative(&self, file: &Path) -> PathBuf {
        let mut relative = self.model_relative.join(file).into_os_string();
        relative.push(crate::config::NetworkConfig::DOWNLOAD_TEMP_SUFFIX);
        PathBuf::from(relative)
    }
}

pub(super) fn directory_identity(directory: &Dir) -> io::Result<FilesystemIdentity> {
    filesystem_identity(&directory.dir_metadata()?).ok_or_else(invalid_capability_path)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(unsafe_code)]
fn rename_held_directories_noreplace(
    source_parent: &std::fs::File,
    source_name: &std::ffi::CStr,
    target_parent: &std::fs::File,
    target_name: &std::ffi::CStr,
) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: the borrowed files keep both directory descriptors open for the
    // entire synchronous syscall; the borrowed CStr arguments are valid,
    // NUL-terminated names for that same lifetime. The caller supplies one
    // validated basename per held no-follow parent. Neither syscall retains
    // these pointers; the exclusive flag forbids replacement of any target.
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            source_parent.as_raw_fd(),
            source_name.as_ptr(),
            target_parent.as_raw_fd(),
            target_name.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    // SAFETY: same descriptor and basename lifetime guarantees as above.
    #[cfg(target_os = "macos")]
    let result = unsafe {
        libc::renameatx_np(
            source_parent.as_raw_fd(),
            source_name.as_ptr(),
            target_parent.as_raw_fd(),
            target_name.as_ptr(),
            libc::RENAME_EXCL,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn validate_import_descendants(
    directory: &Dir,
    known: &BTreeMap<FilesystemIdentity, Arc<HeldDestination>>,
) -> io::Result<()> {
    for entry in directory.entries()? {
        let name = entry?.file_name();
        if directory.symlink_metadata(&name)?.is_dir() {
            let identity =
                directory_identity(&open_directory_chain(directory, Path::new(&name), false)?)?;
            // Readdir spelling can differ on a Unicode-normalizing filesystem.
            // The observed bindings were checked above; match their held
            // physical identities rather than guessing filename equivalence.
            let held = known.get(&identity).ok_or_else(invalid_capability_path)?;
            validate_import_descendants(&held.directory, known)?;
        }
    }
    Ok(())
}

fn remove_held_directory_contents(directory: &Dir) -> io::Result<()> {
    for entry in directory.entries()? {
        let name = entry?.file_name();
        if directory.symlink_metadata(&name)?.is_dir() {
            let child = open_directory_chain(directory, Path::new(&name), false)?;
            let expected = directory_identity(&child)?;
            remove_held_directory_contents(&child)?;
            if directory_identity(&open_directory_chain(directory, Path::new(&name), false)?)?
                != expected
            {
                return Err(invalid_capability_path());
            }
            directory.remove_dir(&name)?;
        } else {
            directory.remove_file(&name)?;
        }
    }
    sync_directory(directory)
}

fn invalid_download_integrity(message: &str) -> PumasError {
    PumasError::Validation {
        field: "download.integrity".to_string(),
        message: message.to_string(),
    }
}

/// Walk one component at a time without following symlinks. Each next operation
/// is anchored to the held preceding directory, including missing-tail creation.
pub(super) fn open_directory_chain(root: &Dir, relative: &Path, create: bool) -> io::Result<Dir> {
    #[cfg(windows)]
    {
        let mut directory = root.try_clone()?;
        for component in relative.components() {
            let Component::Normal(name) = component else {
                return Err(invalid_capability_path());
            };
            let child =
                match crate::platform::capability_fs::open_directory_nofollow(&directory, name) {
                    Ok(file) => file,
                    Err(error) if create && error.kind() == io::ErrorKind::NotFound => {
                        match directory.create_dir(name) {
                            Ok(()) => {}
                            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                            Err(error) => return Err(error),
                        }
                        crate::platform::capability_fs::open_directory_nofollow(&directory, name)?
                    }
                    Err(error) => return Err(error),
                };
            if create {
                sync_directory(&child)?;
                sync_directory(&directory)?;
            }
            directory = child;
        }
        Ok(directory)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (root, relative, create);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "No-follow directory authority unavailable",
        ))
    }
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        let mut directory = root.try_clone()?;
        for component in relative.components() {
            let Component::Normal(name) = component else {
                return Err(invalid_capability_path());
            };
            let mut options = OpenOptions::new();
            options
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY);
            let file = match directory.open_with(name, &options) {
                Ok(file) => file,
                Err(error) if create && error.kind() == io::ErrorKind::NotFound => {
                    match directory.create_dir(name) {
                        Ok(()) => {}
                        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                        Err(error) => return Err(error),
                    }
                    directory.open_with(name, &options)?
                }
                Err(error) => return Err(error),
            };
            if create {
                // Also sync existing entries: they may come from a previous
                // attempt whose directory-link durability was uncertain.
                file.sync_all()?;
                sync_directory(&directory)?;
            }
            directory = Dir::from_std_file(file.into_std());
        }
        Ok(directory)
    }
}

pub(crate) enum DownloadRecoveryVerification {
    Complete,
    Unavailable(DownloadRecoveryUnavailable),
    Stale,
    Verified(Box<VerifiedDownloadRecovery>),
}

/// What the library knows about resuming one model's download. Cases may
/// be added; a consumer that does not know a case treats the download as
/// having no recovery facts.
#[non_exhaustive]
pub enum DownloadRecoveryAssessment {
    /// The model is not a partial download, so there is nothing to resume.
    NotPartial,
    /// The partial download can be resumed with this ticket.
    Available(DownloadRecoveryTicket),
    /// The partial download cannot be resumed, for this reason.
    Unavailable(DownloadRecoveryUnavailable),
}

/// Why a partial download cannot be resumed.
///
/// Each reason has a stable machine code, a message for the user that says
/// what is wrong and what they can do, and whether the library offers to
/// remove the partial model. Removal is offered only when the model folder
/// is a plain folder at its place in the library, so removing it deletes
/// that folder and nothing it links to outside the library (payloads the
/// library itself placed on a registered library drive are removed with the
/// model, as for any model). Reasons may be added, so the enum
/// is non-exhaustive; consumers project a reason through `code`,
/// `message`, `offers_removal` and `offers_retry` rather than matching on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DownloadRecoveryUnavailable {
    /// The model does not record the repository it was downloaded from.
    SourceNotRecorded,
    /// The model does not record which files the download needs.
    FilesNotRecorded,
    /// The recorded source revision is neither `main` nor a full commit.
    RevisionNotRecognized,
    /// The upstream repository no longer publishes the recorded files, with
    /// their sizes, at the recorded revision. Found only when resuming.
    FilesNotPublished,
    /// Some of the download's files were moved to another library drive
    /// (ADR 0013); a download is only resumed with its files in its folder.
    FilesOnAnotherDrive,
    /// Another tracked download (a different source, version or file set)
    /// owns the model folder. Found only when resuming.
    DownloadTrackedElsewhere,
    /// Another download operation is using the model folder right now.
    /// Found only when resuming.
    DownloadFolderBusy,
    /// The source did not find the repository or the recorded revision: it
    /// was removed, or the current sign-in cannot see it. Found only when
    /// resuming.
    SourceUnreachable,
    /// The library folder could not be confirmed as the same folder.
    LibraryNotConfirmed,
    /// The library folder or its identity file could not be read.
    LibraryUnreadable,
    /// The model folder is missing, a link, or not at its place in the library.
    DestinationNotManaged,
    /// A file the download would write is a link or not a regular file.
    DestinationUnsafe,
    /// The filesystem could not answer for the model folder or its files
    /// (for example, a permission error).
    DestinationUnreadable,
}

impl DownloadRecoveryUnavailable {
    /// Every reason, in a stable order.
    pub const ALL: &'static [Self] = &[
        Self::SourceNotRecorded,
        Self::FilesNotRecorded,
        Self::RevisionNotRecognized,
        Self::FilesNotPublished,
        Self::FilesOnAnotherDrive,
        Self::DownloadTrackedElsewhere,
        Self::DownloadFolderBusy,
        Self::SourceUnreachable,
        Self::LibraryNotConfirmed,
        Self::LibraryUnreadable,
        Self::DestinationNotManaged,
        Self::DestinationUnsafe,
        Self::DestinationUnreadable,
    ];

    /// Stable snake_case code for machine consumers.
    pub fn code(self) -> &'static str {
        match self {
            Self::SourceNotRecorded => "source_not_recorded",
            Self::FilesNotRecorded => "files_not_recorded",
            Self::RevisionNotRecognized => "revision_not_recognized",
            Self::FilesNotPublished => "files_not_published",
            Self::FilesOnAnotherDrive => "files_on_another_drive",
            Self::DownloadTrackedElsewhere => "download_tracked_elsewhere",
            Self::DownloadFolderBusy => "download_folder_busy",
            Self::SourceUnreachable => "source_unreachable",
            Self::LibraryNotConfirmed => "library_not_confirmed",
            Self::LibraryUnreadable => "library_unreadable",
            Self::DestinationNotManaged => "destination_not_managed",
            Self::DestinationUnsafe => "destination_unsafe",
            Self::DestinationUnreadable => "destination_unreadable",
        }
    }

    /// Whether the library offers to remove the partial model. Only reasons
    /// found after the model folder was confirmed as a plain folder at its
    /// place in the library offer removal; a transient or unreadable state
    /// does not push the user towards deleting data they may still resume.
    pub fn offers_removal(self) -> bool {
        match self {
            Self::SourceNotRecorded
            | Self::FilesNotRecorded
            | Self::RevisionNotRecognized
            | Self::FilesNotPublished
            | Self::FilesOnAnotherDrive
            | Self::DestinationUnsafe => true,
            Self::DownloadTrackedElsewhere
            | Self::DownloadFolderBusy
            | Self::SourceUnreachable
            | Self::LibraryNotConfirmed
            | Self::LibraryUnreadable
            | Self::DestinationNotManaged
            | Self::DestinationUnreadable => false,
        }
    }

    /// Whether checking again can find the download resumable once the
    /// user fixes what the message names or the condition passes: the library
    /// folder, the model folder's place or permissions, another download for
    /// the folder, or the source's answer. A consumer checks again by listing
    /// the models again, which assesses every partial download afresh.
    pub fn offers_retry(self) -> bool {
        !self.offers_removal()
    }

    /// What is wrong and what the user can do about it.
    pub fn message(self) -> &'static str {
        match self {
            Self::SourceNotRecorded => {
                "This download does not record the repository it came from, so it \
                 cannot be resumed. Remove it and download the model again."
            }
            Self::FilesNotRecorded => {
                "This download does not record which files it needs, so it cannot be \
                 resumed. Remove it and download the model again."
            }
            Self::RevisionNotRecognized => {
                "This download records a source version Pumas cannot use, so it cannot \
                 be resumed. Remove it and download the model again."
            }
            Self::FilesNotPublished => {
                "The model's source no longer publishes the files this download needs at \
                 its recorded version, so it cannot be resumed. Remove it and download the \
                 model again."
            }
            Self::FilesOnAnotherDrive => {
                "Some of this download's files were moved to another library drive, and an \
                 unfinished download can neither be moved back nor resumed there. Remove the \
                 download, then download the model again."
            }
            Self::DownloadTrackedElsewhere => {
                "Another download is tracked for this model's folder, so Pumas will not \
                 start a second one there. Resume, finish or cancel that download in \
                 Downloads, then check again."
            }
            Self::DownloadFolderBusy => {
                "Another download operation is using this model's folder right now, so \
                 Pumas will not start one there. Wait for it to finish, then check again."
            }
            Self::SourceUnreachable => {
                "The model's source did not find its repository or the recorded version. \
                 It may have been taken down, or your Hugging Face sign-in may not have \
                 access to it. Check your sign-in, then check again."
            }
            Self::LibraryNotConfirmed => {
                "Pumas could not confirm the library folder, so this download cannot be \
                 resumed right now. Check that the library drive is connected, then \
                 check again."
            }
            Self::LibraryUnreadable => {
                "Pumas could not read the library folder or its identity file \
                 (.pumas-library-id.json), or that file is damaged, so this download cannot \
                 be resumed. Check that the folder and that file can be read, then check \
                 again."
            }
            Self::DestinationNotManaged => {
                "The model folder is missing, is a link, or is not where the library \
                 expects it, so Pumas will not resume it. Put the folder back \
                 in its place in the library, then check again."
            }
            Self::DestinationUnsafe => {
                "Some of this download's files are links or not regular files, so Pumas \
                 will not write over them. Remove the download and download the model \
                 again."
            }
            Self::DestinationUnreadable => {
                "Pumas could not read this download's folder or files, so it cannot be \
                 resumed right now. Check that the folder can be read and written, then \
                 check again."
            }
        }
    }
}

/// Atomic result of admitting one producer-verified recovery action.
pub(crate) enum RecoveryDownloadAdmission {
    Recovered {
        download_id: String,
    },
    Resumed {
        download_id: String,
    },
    Attached {
        download_id: String,
        status: crate::models::DownloadStatus,
    },
    AlreadyCompleted {
        download_id: String,
    },
    AlreadyCancelled {
        download_id: String,
    },
    ContextMismatch,
    /// Another tracked download for a different source, version or file set
    /// owns the destination; a fresh ticket would meet it again.
    TrackedElsewhere,
    /// The source answered that the repository or revision does not exist
    /// (removed, or not visible to the current sign-in).
    SourceNotFound,
    BoundFilesUnavailable,
    /// The destination failed its admission preflight for this reason.
    CapabilityUnavailable(DownloadRecoveryUnavailable),
}

#[derive(Clone)]
struct RecoverySnapshot {
    model_id: String,
    canonical_model_dir: String,
    root_identity: FilesystemIdentity,
    destination: DownloadRecoveryDestination,
    repo_id: String,
    revision: DownloadRevision,
    selected_artifact_id: Option<String>,
    selected_artifact_files: Vec<String>,
    selected_artifact_quant: Option<String>,
}

impl RecoverySnapshot {
    fn token(&self) -> DownloadRecoveryToken {
        let mut hasher = blake3::Hasher::new();
        hasher.update(TOKEN_DOMAIN);
        hash_text(&mut hasher, &self.model_id);
        hash_text(&mut hasher, &self.canonical_model_dir);
        hasher.update(&self.root_identity.volume.to_be_bytes());
        hasher.update(&self.root_identity.file.to_be_bytes());
        hash_text(&mut hasher, &self.repo_id);
        // The revision is bound so a ticket for one upstream version cannot
        // admit another. Adding it changed every token, `main` ones included;
        // tokens are never persisted, so an outstanding ticket only reads as
        // stale and the next catalog read issues a current one.
        hash_optional_text(&mut hasher, self.revision.as_persisted());
        hash_optional_text(&mut hasher, self.selected_artifact_id.as_deref());
        hash_optional_text(&mut hasher, self.selected_artifact_quant.as_deref());
        hasher.update(&(self.selected_artifact_files.len() as u64).to_be_bytes());
        for file in &self.selected_artifact_files {
            hash_text(&mut hasher, file);
        }
        DownloadRecoveryToken(format!("{TOKEN_PREFIX}{}", hasher.finalize().to_hex()))
    }

    fn into_ticket(self) -> DownloadRecoveryTicket {
        let token = self.token();
        DownloadRecoveryTicket {
            token,
            repo_id: self.repo_id,
            selected_artifact_id: self.selected_artifact_id,
            selected_artifact_files: self.selected_artifact_files,
            selected_artifact_quant: self.selected_artifact_quant,
        }
    }
}

fn hash_text(hasher: &mut blake3::Hasher, value: &str) {
    hasher.update(&(value.len() as u64).to_be_bytes());
    hasher.update(value.as_bytes());
}

fn hash_optional_text(hasher: &mut blake3::Hasher, value: Option<&str>) {
    match value {
        Some(value) => {
            hasher.update(&[1]);
            hash_text(hasher, value);
        }
        None => {
            hasher.update(&[0]);
        }
    }
}

/// Issue a recovery ticket from one core-owned projected model record.
///
/// Filesystem-ineligible partial records remain displayable and return no
/// ticket. Malformed recovery metadata is rejected when recovery is present.
/// [`assess_download_recovery`] also says why a partial record has no ticket.
pub fn issue_download_recovery_ticket(
    library_root: &Path,
    record: &ModelRecord,
) -> Result<Option<DownloadRecoveryTicket>> {
    Ok(match assess_download_recovery(library_root, record)? {
        DownloadRecoveryAssessment::Available(ticket) => Some(ticket),
        DownloadRecoveryAssessment::NotPartial | DownloadRecoveryAssessment::Unavailable(_) => None,
    })
}

/// Assess whether one core-owned projected model record can be resumed.
///
/// A partial record gets either a ticket or the reason it cannot be resumed.
/// Malformed recovery metadata is an error, as for
/// [`issue_download_recovery_ticket`].
pub fn assess_download_recovery(
    library_root: &Path,
    record: &ModelRecord,
) -> Result<DownloadRecoveryAssessment> {
    Ok(match recovery_snapshot(library_root, record)? {
        RecoverySnapshotOutcome::NotPartial => DownloadRecoveryAssessment::NotPartial,
        RecoverySnapshotOutcome::Unavailable(reason) => {
            DownloadRecoveryAssessment::Unavailable(reason)
        }
        RecoverySnapshotOutcome::Available(snapshot) => {
            DownloadRecoveryAssessment::Available((*snapshot).into_ticket())
        }
    })
}

pub(crate) fn verify_download_recovery_ticket(
    library_root: &Path,
    record: &ModelRecord,
    token: &DownloadRecoveryToken,
) -> Result<DownloadRecoveryVerification> {
    let incomplete = record
        .metadata
        .as_object()
        .and_then(|metadata| metadata.get("download_incomplete"))
        .and_then(Value::as_bool)
        .ok_or_else(invalid_recovery_metadata)?;
    if !incomplete {
        return Ok(DownloadRecoveryVerification::Complete);
    }
    let snapshot = match recovery_snapshot(library_root, record)? {
        RecoverySnapshotOutcome::Available(snapshot) => *snapshot,
        RecoverySnapshotOutcome::NotPartial => return Ok(DownloadRecoveryVerification::Complete),
        RecoverySnapshotOutcome::Unavailable(reason) => {
            return Ok(DownloadRecoveryVerification::Unavailable(reason));
        }
    };
    if snapshot.token() != *token {
        return Ok(DownloadRecoveryVerification::Stale);
    }
    Ok(DownloadRecoveryVerification::Verified(Box::new(
        VerifiedDownloadRecovery {
            destination: snapshot.destination,
            repo_id: snapshot.repo_id,
            revision: snapshot.revision,
            files: snapshot.selected_artifact_files,
        },
    )))
}

enum RecoverySnapshotOutcome {
    NotPartial,
    Unavailable(DownloadRecoveryUnavailable),
    Available(Box<RecoverySnapshot>),
}

/// The revision a partial download resumes under: its recorded commit, or
/// `main` when it records `main` or nothing. Resuming under any other
/// revision would mix two upstream versions in one folder.
fn recorded_recovery_revision(
    metadata: &Map<String, Value>,
) -> Result<std::result::Result<DownloadRevision, DownloadRecoveryUnavailable>> {
    Ok(match optional_text(metadata, "upstream_revision")? {
        None => Ok(DownloadRevision::legacy_main()),
        Some(revision) if revision == "main" => Ok(DownloadRevision::legacy_main()),
        Some(revision) => DownloadRevision::from_commit(&revision)
            .map_err(|_| DownloadRecoveryUnavailable::RevisionNotRecognized),
    })
}

/// The source facts a partial download's record names for its recovery.
struct RecordedRecoverySource {
    revision: DownloadRevision,
    repo_id: String,
    selected_artifact_id: Option<String>,
    selected_artifact_quant: Option<String>,
    files: Vec<String>,
}

/// Read the recorded source of a partial download: a reason when a fact is
/// missing, or an error when the record names one in a form the library
/// cannot use.
fn recorded_recovery_source(
    metadata: &Map<String, Value>,
) -> Result<std::result::Result<RecordedRecoverySource, DownloadRecoveryUnavailable>> {
    // A pinned download resumes under its recorded commit, never `main`.
    let revision = match recorded_recovery_revision(metadata)? {
        Ok(revision) => revision,
        Err(reason) => return Ok(Err(reason)),
    };

    let Some(repo_id) = optional_text(metadata, "repo_id")? else {
        return Ok(Err(DownloadRecoveryUnavailable::SourceNotRecorded));
    };
    validate_repo_id(&repo_id)?;

    let selected_artifact_id = optional_text(metadata, "selected_artifact_id")?;
    let selected_artifact_quant = optional_text(metadata, "selected_artifact_quant")?;
    let selected_files = optional_file_set(metadata, "selected_artifact_files")?;
    let expected_files = optional_file_set(metadata, "expected_files")?;
    let files = if selected_files.is_empty() {
        expected_files
    } else {
        selected_files
    };
    if files.is_empty() {
        return Ok(Err(DownloadRecoveryUnavailable::FilesNotRecorded));
    }
    Ok(Ok(RecordedRecoverySource {
        revision,
        repo_id,
        selected_artifact_id,
        selected_artifact_quant,
        files,
    }))
}

fn recovery_snapshot(library_root: &Path, record: &ModelRecord) -> Result<RecoverySnapshotOutcome> {
    use RecoverySnapshotOutcome::Unavailable;
    let metadata = record
        .metadata
        .as_object()
        .ok_or_else(invalid_recovery_metadata)?;
    let incomplete = metadata
        .get("download_incomplete")
        .and_then(Value::as_bool)
        .ok_or_else(invalid_recovery_metadata)?;
    if !incomplete {
        return Ok(RecoverySnapshotOutcome::NotPartial);
    }

    // Confirm the model folder first: every later reason offers removal,
    // which is only safe for a plain folder at its place in the library. A
    // library whose identity marker cannot be read is unconfirmed: the row
    // stays listed with that reason instead of failing the whole record.
    let authority = match RecoveryRoot::open(library_root) {
        Ok(Some(authority)) => authority,
        Ok(None) => {
            return Ok(Unavailable(
                DownloadRecoveryUnavailable::LibraryNotConfirmed,
            ));
        }
        Err(error) => {
            tracing::warn!(
                "Could not open the library at {} to assess the partial download {}: {error}",
                library_root.display(),
                record.id
            );
            return Ok(Unavailable(DownloadRecoveryUnavailable::LibraryUnreadable));
        }
    };
    let authority = Arc::new(authority);
    let destination = match authority.assess_destination(record) {
        Ok(destination) => destination,
        Err(reason) => return Ok(Unavailable(reason)),
    };
    let Some(canonical_model_dir) = destination.display_path.to_str().map(str::to_string) else {
        return Ok(Unavailable(
            DownloadRecoveryUnavailable::DestinationNotManaged,
        ));
    };

    // A record that names its source or files in a form the library cannot
    // use is an error: the catalog leaves it out with that reason.
    let source = match recorded_recovery_source(metadata)? {
        Ok(source) => source,
        Err(reason) => return Ok(Unavailable(reason)),
    };
    let RecordedRecoverySource {
        revision,
        repo_id,
        selected_artifact_id,
        selected_artifact_quant,
        files,
    } = source;

    // A file moved to another library drive is a placed payload link: the
    // library's own data, not an unsafe destination.
    if files.iter().any(|file| {
        crate::model_library::volumes::placement::placed_payload(
            &destination.display_path.join(file),
        )
        .is_some()
    }) {
        return Ok(Unavailable(
            DownloadRecoveryUnavailable::FilesOnAnotherDrive,
        ));
    }

    if let Some(reason) = destination.preflight_reason(&files) {
        return Ok(Unavailable(reason));
    }

    Ok(RecoverySnapshotOutcome::Available(Box::new(
        RecoverySnapshot {
            model_id: record.id.clone(),
            canonical_model_dir,
            root_identity: authority.root_identity,
            destination,
            repo_id,
            revision,
            selected_artifact_id,
            selected_artifact_files: files,
            selected_artifact_quant,
        },
    )))
}

/// The canonical model folder of a record, or why it cannot be resumed:
/// a folder that is missing, a link, or not at its place in the library is
/// not managed, and one the filesystem cannot answer for is unreadable.
pub(crate) fn canonical_managed_model_dir(
    library_root: &Path,
    record: &ModelRecord,
) -> std::result::Result<PathBuf, DownloadRecoveryUnavailable> {
    use DownloadRecoveryUnavailable::{DestinationNotManaged, DestinationUnreadable};
    fn io_reason(error: &std::io::Error) -> DownloadRecoveryUnavailable {
        if error.kind() == std::io::ErrorKind::NotFound || is_link_or_kind_refusal(error) {
            DestinationNotManaged
        } else {
            DestinationUnreadable
        }
    }
    if !is_portable_relative_path(&record.id) {
        return Err(DestinationNotManaged);
    }
    let canonical_root = std::fs::canonicalize(library_root)
        .map_err(|_| DownloadRecoveryUnavailable::LibraryUnreadable)?;
    let indexed_path = Path::new(&record.path);
    let indexed_metadata =
        std::fs::symlink_metadata(indexed_path).map_err(|error| io_reason(&error))?;
    if !indexed_metadata.is_dir() || indexed_metadata.file_type().is_symlink() {
        return Err(DestinationNotManaged);
    }
    let canonical_model_dir =
        std::fs::canonicalize(indexed_path).map_err(|error| io_reason(&error))?;
    let Ok(relative) = canonical_model_dir.strip_prefix(&canonical_root) else {
        return Err(DestinationNotManaged);
    };
    let relative_id = relative
        .components()
        .map(|component| match component {
            Component::Normal(value) => value.to_str(),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()
        .map(|components| components.join("/"));
    if relative_id.as_deref() != Some(record.id.as_str()) {
        return Err(DestinationNotManaged);
    }
    Ok(canonical_model_dir)
}

fn optional_text(metadata: &Map<String, Value>, field: &str) -> Result<Option<String>> {
    match metadata.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => {
            let value = value.trim();
            if value.is_empty() || value.len() > MAX_IDENTIFIER_BYTES {
                Err(invalid_recovery_metadata())
            } else {
                Ok(Some(value.to_string()))
            }
        }
        Some(_) => Err(invalid_recovery_metadata()),
    }
}

fn optional_file_set(metadata: &Map<String, Value>, field: &str) -> Result<Vec<String>> {
    let values = match metadata.get(field) {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(values)) if values.len() <= MAX_COLLECTION_ITEMS => values,
        Some(Value::Array(_)) | Some(_) => return Err(invalid_recovery_metadata()),
    };
    let mut files = BTreeSet::new();
    for value in values {
        let value = value.as_str().ok_or_else(invalid_recovery_metadata)?;
        if !is_portable_relative_path(value) {
            return Err(invalid_recovery_metadata());
        }
        files.insert(value.to_string());
    }
    Ok(files.into_iter().collect())
}

fn validate_repo_id(value: &str) -> Result<()> {
    let mut segments = value.split('/');
    let owner = segments.next().unwrap_or_default();
    let name = segments.next().unwrap_or_default();
    let exact_shape = !owner.is_empty() && !name.is_empty() && segments.next().is_none();
    let valid_components = [owner, name].into_iter().all(|segment| {
        segment.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        }) && segment
            .chars()
            .next()
            .is_some_and(|character| character.is_ascii_alphanumeric() || character == '_')
            && segment
                .chars()
                .last()
                .is_some_and(|character| character.is_ascii_alphanumeric() || character == '_')
    });
    let forbidden = value.contains("--")
        || value.contains("..")
        || value.to_ascii_lowercase().ends_with(".git");
    if exact_shape && value.len() <= MAX_HF_REPO_ID_BYTES && valid_components && !forbidden {
        Ok(())
    } else {
        Err(invalid_recovery_metadata())
    }
}

pub(crate) fn is_portable_relative_path(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_IDENTIFIER_BYTES
        && !value.chars().any(|character| {
            character.is_control()
                || matches!(character, '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        })
        && value.split('/').all(is_portable_path_component)
}

fn is_portable_path_component(component: &str) -> bool {
    if component.is_empty()
        || component.len() > MAX_PORTABLE_PATH_COMPONENT_BYTES
        || matches!(component, "." | "..")
        || component.ends_with(['.', ' '])
    {
        return false;
    }
    let stem = component.split('.').next().unwrap_or_default();
    let upper = stem.to_ascii_uppercase();
    !matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) && !numbered_windows_device(&upper, "COM")
        && !numbered_windows_device(&upper, "LPT")
}

fn numbered_windows_device(value: &str, prefix: &str) -> bool {
    value
        .strip_prefix(prefix)
        .is_some_and(|suffix| matches!(suffix, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9"))
}

fn invalid_recovery_metadata() -> PumasError {
    PumasError::Other("Model download recovery metadata is invalid".to_string())
}

fn portable_native_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text.into_owned()
    }
}

/// The no-follow capability checks refused a path: it is a link, not the
/// kind of file expected, or outside the held root. Carried inside an
/// `io::Error` so a refusal can be told apart from an error the filesystem
/// reported (such as a permission error).
#[derive(Debug)]
struct OutsideCapabilityAuthority;

impl std::fmt::Display for OutsideCapabilityAuthority {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("download recovery path is outside its verified filesystem authority")
    }
}

impl std::error::Error for OutsideCapabilityAuthority {}

fn invalid_capability_path() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, OutsideCapabilityAuthority)
}

/// Whether a capability check refused the path as a link or as the wrong
/// kind of file, rather than the filesystem failing to answer. A no-follow
/// open of a link fails with `ELOOP` or `ENOTDIR` on Unix and with
/// `LinkOrKindRefused` on Windows.
pub(super) fn is_link_or_kind_refusal(error: &io::Error) -> bool {
    if error.get_ref().is_some_and(|inner| {
        inner.is::<OutsideCapabilityAuthority>()
            || inner.is::<crate::platform::capability_fs::LinkOrKindRefused>()
    }) || error.kind() == io::ErrorKind::NotADirectory
    {
        return true;
    }
    #[cfg(unix)]
    if error.raw_os_error() == Some(libc::ELOOP) {
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[test]
    fn a_legacy_device_number_record_matches_a_fresh_observation() {
        use std::os::unix::fs::MetadataExt;
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("payload.bin");
        std::fs::write(&path, b"payload").unwrap();
        let raw = std::fs::metadata(&path).unwrap();
        let file = std::fs::File::open(&path).unwrap();
        let fresh =
            super::filesystem_identity(&super::Metadata::from_file(&file).unwrap()).unwrap();
        // Written before stable volumes: the raw device number.
        let legacy: super::FilesystemIdentity = serde_json::from_value(serde_json::json!({
            "volume": raw.dev(),
            "file": raw.ino(),
        }))
        .unwrap();
        assert_eq!(legacy, fresh);
        // Current records round-trip unchanged.
        let current: super::FilesystemIdentity =
            serde_json::from_value(serde_json::to_value(fresh).unwrap()).unwrap();
        assert_eq!(current, fresh);
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[test]
    fn copied_import_publication_retains_output_after_parent_sync_failure() {
        use std::io::Write;
        let temp = tempfile::tempdir().unwrap();
        let root = super::DownloadDestinationRoot::open(temp.path()).unwrap();
        let _grant = root.try_acquire_execution_grant().unwrap();
        let mut stage = root.create_import_stage().unwrap();
        stage
            .create_import_file("weights")
            .unwrap()
            .write_all(b"published bytes")
            .unwrap();
        stage.cleanup_parent_sync = Some(std::sync::Arc::new(|_| {
            Err(std::io::Error::other("injected publication fsync failure"))
        }));
        let target = root
            .resolve(std::path::Path::new("vision/family/model"))
            .unwrap();
        let outcome = stage.publish_model_directory_noreplace(&target).unwrap();
        assert!(
            matches!(outcome, crate::metadata::AtomicPublication::PublishedDurabilityUnknown { error } if error.to_string().contains("injected publication fsync failure"))
        );
        assert!(!stage.display_path().exists());
        assert!(stage.remove_model_directory_all().is_err());
        assert_eq!(
            std::fs::read(target.display_path().join("weights")).unwrap(),
            b"published bytes"
        );
    }

    #[cfg(unix)]
    #[test]
    fn copied_import_exclusive_creation_is_private_under_permissive_umask() {
        let root = tempfile::tempdir().unwrap();
        let output = std::process::Command::new("sh")
            .args(["-c", "umask 000; exec \"$@\"", "sh"])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "model_library::download_recovery::tests::copied_import_private_creation_child",
                "--ignored",
                "--nocapture",
            ])
            .env("PUMAS_IMPORT_MODE_FIXTURE_ROOT", root.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(std::fs::read_dir(root.path()).unwrap().any(|entry| entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(super::super::importer::TEMP_IMPORT_PREFIX)));
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "invoked by the permissive-umask subprocess test"]
    fn copied_import_private_creation_child() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        let path =
            std::path::PathBuf::from(std::env::var_os("PUMAS_IMPORT_MODE_FIXTURE_ROOT").unwrap());
        let root = super::DownloadDestinationRoot::open(&path).unwrap();
        let _grant = root.try_acquire_execution_grant().unwrap();
        let stage = root.create_import_stage().unwrap();
        assert_eq!(
            std::fs::metadata(stage.display_path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        let mut file = stage.create_import_file("output").unwrap();
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        file.write_all(b"original").unwrap();
        assert!(stage.create_import_file("output").is_err());
        assert_eq!(
            std::fs::read(stage.display_path().join("output")).unwrap(),
            b"original"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_root_grant_excludes_competitors_and_pins_lock_file() {
        let temp = tempfile::tempdir().unwrap();
        let root = super::DownloadDestinationRoot::open(temp.path()).unwrap();
        let grant = root.try_acquire_execution_grant().unwrap();
        let contender = super::DownloadDestinationRoot::open(temp.path()).unwrap();
        assert!(matches!(
            contender.try_acquire_execution_grant(),
            Err(crate::PumasError::DownloadRootBusy)
        ));
        assert!(std::fs::remove_file(temp.path().join(super::LIBRARY_ID_LOCK)).is_err());
        drop(grant);
        contender.try_acquire_execution_grant().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn held_model_metadata_preserves_substituted_destination() {
        let temp = tempfile::TempDir::new().unwrap();
        let library = temp.path().join("library");
        let victim = temp.path().join("victim");
        std::fs::create_dir_all(library.join("model")).unwrap();
        std::fs::create_dir_all(&victim).unwrap();
        std::fs::write(victim.join("metadata.json"), b"external metadata").unwrap();
        let root = super::DownloadDestinationRoot::open(&library).unwrap();
        let destination = root.resolve(std::path::Path::new("model")).unwrap();
        let _grant = root.try_acquire_execution_grant().unwrap();
        let metadata = crate::models::ModelMetadata {
            model_id: Some("model".into()),
            ..Default::default()
        };
        destination.write_model_metadata(&metadata).unwrap();
        assert_eq!(
            destination.read_model_metadata().unwrap().unwrap().model_id,
            metadata.model_id
        );
        let original_bytes = std::fs::read(library.join("model/metadata.json")).unwrap();
        std::fs::rename(library.join("model"), library.join("original")).unwrap();
        std::os::unix::fs::symlink(&victim, library.join("model")).unwrap();
        assert!(destination.read_model_metadata().is_err());
        assert!(destination.write_model_metadata(&metadata).is_err());
        assert_eq!(
            std::fs::read(victim.join("metadata.json")).unwrap(),
            b"external metadata"
        );
        assert_eq!(
            std::fs::read(library.join("original/metadata.json")).unwrap(),
            original_bytes
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn held_rename_syscall_rejects_destination_created_after_preflight() {
        let temp = tempfile::TempDir::new().unwrap();
        let parent = std::fs::File::open(temp.path()).unwrap();
        std::fs::create_dir(temp.path().join("source")).unwrap();
        std::fs::write(temp.path().join("source/weights"), b"original").unwrap();
        assert!(!temp.path().join("target").exists());
        // An empty directory could be replaced by ordinary rename. Create it
        // after preflight and exercise the syscall's exclusive flag directly.
        std::fs::create_dir(temp.path().join("target")).unwrap();
        let error =
            super::rename_held_directories_noreplace(&parent, c"source", &parent, c"target")
                .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(
            std::fs::read(temp.path().join("source/weights")).unwrap(),
            b"original"
        );
        assert!(temp.path().join("target").is_dir());
        assert!(!temp.path().join("target/weights").exists());
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[test]
    fn held_model_relocation_moves_between_roots_and_never_overwrites() {
        let temp = tempfile::TempDir::new().unwrap();
        let source_path = temp.path().join("source");
        let target_path = temp.path().join("target");
        std::fs::create_dir_all(source_path.join("model")).unwrap();
        std::fs::create_dir_all(&target_path).unwrap();
        std::fs::write(source_path.join("model/weights"), b"original").unwrap();
        let source_root = super::DownloadDestinationRoot::open(&source_path).unwrap();
        let target_root = super::DownloadDestinationRoot::open(&target_path).unwrap();
        let _source_grant = source_root.try_acquire_execution_grant().unwrap();
        let _target_grant = target_root.try_acquire_execution_grant().unwrap();
        let source = source_root.resolve(std::path::Path::new("model")).unwrap();
        let target = target_root
            .resolve(std::path::Path::new("family/model"))
            .unwrap();
        source.rename_model_directory_noreplace(&target).unwrap();
        assert!(!source_path.join("model").exists());
        assert_eq!(
            std::fs::read(target_path.join("family/model/weights")).unwrap(),
            b"original"
        );

        std::fs::create_dir_all(source_path.join("replacement")).unwrap();
        std::fs::write(source_path.join("replacement/weights"), b"replacement").unwrap();
        let replacement = source_root
            .resolve(std::path::Path::new("replacement"))
            .unwrap();
        assert!(replacement
            .rename_model_directory_noreplace(&target)
            .is_err());
        assert_eq!(
            std::fs::read(source_path.join("replacement/weights")).unwrap(),
            b"replacement"
        );
        assert_eq!(
            std::fs::read(target_path.join("family/model/weights")).unwrap(),
            b"original"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_move_changed_nothing_only_if_the_disk_says_so() {
        let record = serde_json::to_value(crate::models::ModelMetadata {
            model_id: Some("old/model".into()),
            ..Default::default()
        })
        .unwrap();
        let unchanged = |change: &dyn Fn(&std::path::Path)| {
            let temp = tempfile::TempDir::new().unwrap();
            let folder = temp.path().join("old/model");
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("metadata.json"), record.to_string()).unwrap();
            let root = super::DownloadDestinationRoot::open(temp.path()).unwrap();
            let source = root.resolve(std::path::Path::new("old/model")).unwrap();
            let target = root.resolve(std::path::Path::new("new/model")).unwrap();
            source.read_model_metadata().unwrap().unwrap();
            change(temp.path());
            source.move_changed_nothing(&target, &record)
        };
        let copy = |root: &std::path::Path| {
            std::fs::create_dir_all(root.join("copy")).unwrap();
            std::fs::copy(
                root.join("old/model/metadata.json"),
                root.join("copy/metadata.json"),
            )
            .unwrap();
        };
        assert!(unchanged(&|_| {}));
        // The move makes the folder above the new place first.
        assert!(unchanged(
            &|root| std::fs::create_dir(root.join("new")).unwrap()
        ));
        // Moved.
        assert!(!unchanged(&|root| {
            std::fs::create_dir(root.join("new")).unwrap();
            std::fs::rename(root.join("old/model"), root.join("new/model")).unwrap();
        }));
        // Something is at the new place, although the model is in the old one.
        assert!(!unchanged(&|root| {
            std::fs::create_dir_all(root.join("new/model")).unwrap()
        }));
        // Gone from the old place.
        assert!(!unchanged(&|root| {
            std::fs::remove_dir_all(root.join("old/model")).unwrap()
        }));
        // Another folder with the same record.
        assert!(!unchanged(&|root| {
            copy(root);
            std::fs::remove_dir_all(root.join("old/model")).unwrap();
            std::fs::rename(root.join("copy"), root.join("old/model")).unwrap();
        }));
        // Another record.
        assert!(!unchanged(&|root| {
            std::fs::write(root.join("old/model/metadata.json"), "{}").unwrap()
        }));
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn held_model_relocation_rejects_a_substituted_destination_parent() {
        let temp = tempfile::TempDir::new().unwrap();
        let library = temp.path().join("library");
        let victim = temp.path().join("victim");
        std::fs::create_dir_all(library.join("source")).unwrap();
        std::fs::create_dir_all(library.join("family")).unwrap();
        std::fs::create_dir_all(&victim).unwrap();
        std::fs::write(library.join("source/weights"), b"original").unwrap();
        std::fs::write(victim.join("keep"), b"victim").unwrap();
        let root = super::DownloadDestinationRoot::open(&library).unwrap();
        let _grant = root.try_acquire_execution_grant().unwrap();
        let source = root.resolve(std::path::Path::new("source")).unwrap();
        let target = root.resolve(std::path::Path::new("family/model")).unwrap();
        std::fs::rename(library.join("family"), library.join("original-family")).unwrap();
        std::os::unix::fs::symlink(&victim, library.join("family")).unwrap();
        assert!(source.rename_model_directory_noreplace(&target).is_err());
        assert_eq!(
            std::fs::read(library.join("source/weights")).unwrap(),
            b"original"
        );
        assert_eq!(std::fs::read(victim.join("keep")).unwrap(), b"victim");
        assert!(!victim.join("model").exists());
    }

    #[cfg(unix)]
    #[test]
    fn held_model_deletion_unlinks_payload_symlinks_without_following_them() {
        let temp = tempfile::TempDir::new().unwrap();
        let library = temp.path().join("library");
        let victim = temp.path().join("victim");
        std::fs::create_dir_all(library.join("model/nested")).unwrap();
        std::fs::create_dir_all(&victim).unwrap();
        std::fs::write(victim.join("keep"), b"external").unwrap();
        std::fs::write(library.join("model/nested/weights"), b"owned").unwrap();
        std::os::unix::fs::symlink(&victim, library.join("model/link")).unwrap();
        let root = super::DownloadDestinationRoot::open(&library).unwrap();
        let destination = root.resolve(std::path::Path::new("model")).unwrap();
        let _grant = root.try_acquire_execution_grant().unwrap();
        destination.remove_model_directory_all().unwrap();
        assert!(!library.join("model").exists());
        assert_eq!(std::fs::read(victim.join("keep")).unwrap(), b"external");
    }

    #[cfg(unix)]
    #[test]
    fn held_model_deletion_rejects_substituted_destination_and_root() {
        for replace_root in [false, true] {
            let temp = tempfile::TempDir::new().unwrap();
            let library = temp.path().join("library");
            let victim = temp.path().join("victim");
            std::fs::create_dir_all(library.join("model")).unwrap();
            std::fs::create_dir_all(victim.join("model")).unwrap();
            std::fs::write(library.join("model/keep"), b"original").unwrap();
            std::fs::write(victim.join("model/keep"), b"victim").unwrap();
            let root = super::DownloadDestinationRoot::open(&library).unwrap();
            let destination = root.resolve(std::path::Path::new("model")).unwrap();
            let _grant = root.try_acquire_execution_grant().unwrap();
            let original = if replace_root {
                std::fs::rename(&library, temp.path().join("original")).unwrap();
                std::os::unix::fs::symlink(&victim, &library).unwrap();
                temp.path().join("original/model/keep")
            } else {
                std::fs::rename(library.join("model"), library.join("original")).unwrap();
                std::os::unix::fs::symlink(victim.join("model"), library.join("model")).unwrap();
                library.join("original/keep")
            };
            assert!(destination.remove_model_directory_all().is_err());
            assert_eq!(std::fs::read(original).unwrap(), b"original");
            assert_eq!(std::fs::read(victim.join("model/keep")).unwrap(), b"victim");
        }
    }

    #[cfg(unix)]
    #[test]
    fn intent_deletion_custody_check_is_read_only_and_survives_reopen() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = super::DownloadDestinationRoot::open(temp.path()).unwrap();
        let destination = root.resolve(std::path::Path::new("model")).unwrap();
        let _grant = root.try_acquire_execution_grant().unwrap();
        let database = temp.path().join("models.db");
        destination.assert_no_intent_deletion_claim().unwrap();
        assert!(!database.exists());

        let token = uuid::Uuid::new_v4();
        {
            let index = crate::index::ModelIndex::new(&database).unwrap();
            index.claim_intent_model_deletion("model", token).unwrap();
        }
        assert!(destination.assert_no_intent_deletion_claim().is_err());
        let index = crate::index::ModelIndex::open_read_only(&database).unwrap();
        let claims = index.list_intent_model_deletion_claims().unwrap();
        assert_eq!(claims.len(), 1);
        assert_eq!(claims[0].claim_token, token);
        drop(index);
        let index = crate::index::ModelIndex::new(&database).unwrap();
        assert!(index.release_intent_model_deletion("model", token).unwrap());
        destination.assert_no_intent_deletion_claim().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn malformed_intent_database_is_not_absent_download_custody() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = super::DownloadDestinationRoot::open(temp.path()).unwrap();
        let destination = root.resolve(std::path::Path::new("model")).unwrap();
        let _grant = root.try_acquire_execution_grant().unwrap();
        let database = temp.path().join("models.db");
        std::fs::write(&database, b"broken authoritative database").unwrap();
        assert!(destination.assert_no_intent_deletion_claim().is_err());
        assert_eq!(
            std::fs::read(&database).unwrap(),
            b"broken authoritative database"
        );
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn bound_download_integrity_verifies_final_and_partial_without_mutating_bytes() {
        const ABC_SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let temp = tempfile::TempDir::new().unwrap();
        let root = super::DownloadDestinationRoot::open(temp.path()).unwrap();
        let destination = root.resolve(std::path::Path::new("model")).unwrap();
        std::fs::create_dir_all(temp.path().join("model/nested")).unwrap();
        for is_partial in [false, true] {
            let name = if is_partial {
                "weights.gguf.part"
            } else {
                "weights.gguf"
            };
            let path = temp.path().join("model/nested").join(name);
            std::fs::write(&path, b"abc").unwrap();
            destination
                .verify_download_file("nested/weights.gguf", is_partial, Some(3), Some(ABC_SHA256))
                .unwrap();
            assert!(matches!(
                destination.verify_download_file("nested/weights.gguf", is_partial, Some(4), Some(ABC_SHA256)),
                Err(crate::PumasError::Validation { field, .. }) if field == "download.integrity"
            ));
            assert!(matches!(
                destination.verify_download_file("nested/weights.gguf", is_partial, Some(3), Some("invalid")),
                Err(crate::PumasError::Validation { field, .. }) if field == "download.integrity"
            ));
            std::fs::write(&path, b"abd").unwrap();
            assert!(matches!(
                destination.verify_download_file(
                    "nested/weights.gguf",
                    is_partial,
                    Some(3),
                    Some(ABC_SHA256)
                ),
                Err(crate::PumasError::HashMismatch { .. })
            ));
            assert_eq!(std::fs::read(&path).unwrap(), b"abd");
            // Missing evidence permits only the regular-file observation.
            destination
                .verify_download_file("nested/weights.gguf", is_partial, None, None)
                .unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn bound_download_integrity_refuses_missing_symlink_directory_and_replaced_parent() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = super::DownloadDestinationRoot::open(temp.path()).unwrap();
        let destination = root.resolve(std::path::Path::new("model")).unwrap();
        std::fs::create_dir_all(temp.path().join("model/nested")).unwrap();
        assert!(destination
            .verify_download_file("missing.gguf", false, None, None)
            .is_err());
        assert!(destination
            .verify_download_file("nested", false, None, None)
            .is_err());
        std::fs::write(temp.path().join("outside.gguf"), b"abc").unwrap();
        std::os::unix::fs::symlink("../outside.gguf", temp.path().join("model/linked.gguf"))
            .unwrap();
        assert!(destination
            .verify_download_file("linked.gguf", false, Some(3), None)
            .is_err());
        std::fs::write(temp.path().join("model/nested/weights.gguf"), b"abc").unwrap();
        destination
            .verify_download_file("nested/weights.gguf", false, Some(3), None)
            .unwrap();
        std::fs::rename(
            temp.path().join("model/nested"),
            temp.path().join("model/original"),
        )
        .unwrap();
        std::fs::create_dir(temp.path().join("model/nested")).unwrap();
        std::fs::write(temp.path().join("model/nested/weights.gguf"), b"abc").unwrap();
        assert!(destination
            .verify_download_file("nested/weights.gguf", false, Some(3), None)
            .is_err());
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn download_provenance_is_read_only_and_preserves_marker_only_pins() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = super::DownloadDestinationRoot::open(temp.path()).unwrap();
        let destination = root.resolve(std::path::Path::new("model")).unwrap();
        assert_eq!(
            destination.read_download_provenance().unwrap(),
            (None, None)
        );
        assert!(!temp.path().join("model").exists());
        destination.prepare().unwrap();
        let marker = serde_json::json!({
            "selected_artifact": { "revision": "a".repeat(40) }
        });
        std::fs::write(
            temp.path().join("model/.pumas_download"),
            serde_json::to_vec(&marker).unwrap(),
        )
        .unwrap();
        assert_eq!(
            destination.read_download_provenance().unwrap(),
            (None, Some(marker))
        );
        assert!(!temp.path().join("model/metadata.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn download_provenance_refuses_symlinks_malformed_json_and_replaced_destination() {
        for name in ["metadata.json", ".pumas_download"] {
            let temp = tempfile::TempDir::new().unwrap();
            let root = super::DownloadDestinationRoot::open(temp.path()).unwrap();
            let destination = root.resolve(std::path::Path::new("model")).unwrap();
            destination.prepare().unwrap();
            let path = temp.path().join("model").join(name);
            std::fs::write(temp.path().join("elsewhere.json"), b"{}").unwrap();
            std::os::unix::fs::symlink("../elsewhere.json", &path).unwrap();
            assert!(destination.read_download_provenance().is_err());
            std::fs::remove_file(&path).unwrap();
            std::fs::write(&path, b"{").unwrap();
            assert!(destination.read_download_provenance().is_err());
            std::fs::write(&path, b"null").unwrap();
            assert!(destination.read_download_provenance().is_err());
            std::fs::write(&path, b"{}").unwrap();
            assert!(destination.read_download_provenance().is_ok());
            std::fs::rename(temp.path().join("model"), temp.path().join("original")).unwrap();
            std::fs::create_dir(temp.path().join("model")).unwrap();
            assert!(destination.read_download_provenance().is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn root_execution_grants_contend_across_aliases_and_release_on_close() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("library root");
        std::fs::create_dir(&path).unwrap();
        let alias = temp.path().join("alias");
        std::os::unix::fs::symlink(&path, &alias).unwrap();
        let root = super::DownloadDestinationRoot::open(&path).unwrap();
        let contender = super::DownloadDestinationRoot::open(&alias).unwrap();
        let grant = root.try_acquire_execution_grant().unwrap();
        grant.validate_root(&contender).unwrap();
        let copied_path = temp.path().join("copied library");
        std::fs::create_dir(&copied_path).unwrap();
        std::fs::copy(
            path.join(super::LIBRARY_ID_MARKER),
            copied_path.join(super::LIBRARY_ID_MARKER),
        )
        .unwrap();
        let copied_root = super::DownloadDestinationRoot::open(&copied_path).unwrap();
        assert!(matches!(grant.validate_root(&copied_root),
            Err(crate::PumasError::Io { source: Some(ref error), .. })
                if error.kind() == std::io::ErrorKind::PermissionDenied));
        copied_root.try_acquire_execution_grant().unwrap();
        assert!(matches!(
            contender.try_acquire_execution_grant(),
            Err(crate::PumasError::DownloadRootBusy)
        ));
        drop(grant);
        contender.try_acquire_execution_grant().unwrap();
        assert_eq!(
            std::fs::read_dir(&path).unwrap().count(),
            2,
            "execution must not add a sidecar beyond existing identity files"
        );
    }

    #[cfg(unix)]
    #[test]
    fn root_execution_grant_release_is_not_delayed_by_inherited_handles() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = super::DownloadDestinationRoot::open(temp.path()).unwrap();
        let grant = root.try_acquire_execution_grant().unwrap();
        // A duplicate shares the open file description, just as a concurrent
        // fork does before the child exec closes CLOEXEC descriptors.
        let inherited = grant.file.try_clone().unwrap();
        assert!(matches!(
            root.try_acquire_execution_grant(),
            Err(crate::PumasError::DownloadRootBusy)
        ));
        drop(grant);
        let next = root
            .try_acquire_execution_grant()
            .expect("grant drop must release custody even while an inherited descriptor is open");
        drop(inherited);
        assert!(matches!(
            root.try_acquire_execution_grant(),
            Err(crate::PumasError::DownloadRootBusy)
        ));
        drop(next);
        root.try_acquire_execution_grant().unwrap();
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn root_execution_grants_reject_replaced_root_and_changed_uuid() {
        for replace_root in [false, true] {
            let temp = tempfile::TempDir::new().unwrap();
            let path = temp.path().join("library");
            std::fs::create_dir(&path).unwrap();
            let root = super::DownloadDestinationRoot::open(&path).unwrap();
            let grant = root.try_acquire_execution_grant().unwrap();
            if replace_root {
                let moved = temp.path().join("old");
                let renamed = std::fs::rename(&path, &moved);
                #[cfg(windows)]
                {
                    // The pinned lock file also prevents renaming its ancestor
                    // on Windows. After release, replacement must still invalidate
                    // the old directory authority.
                    assert!(matches!(renamed.unwrap_err().raw_os_error(), Some(5 | 32)));
                    grant.validate_root(&root).unwrap();
                    drop(grant);
                    std::fs::rename(&path, &moved).unwrap();
                    std::fs::create_dir(&path).unwrap();
                    assert!(root.try_acquire_execution_grant().is_err());
                    continue;
                }
                #[cfg(not(windows))]
                {
                    renamed.unwrap();
                    std::fs::create_dir(&path).unwrap();
                }
            } else {
                std::fs::write(
                    path.join(super::LIBRARY_ID_MARKER),
                    serde_json::to_vec(&serde_json::json!({
                        "schema_version": 1, "library_id": uuid::Uuid::new_v4().to_string()
                    }))
                    .unwrap(),
                )
                .unwrap();
            }
            let current = super::DownloadDestinationRoot::open(&path).unwrap();
            for result in [
                grant.validate_root(&root),
                grant.validate_root(&current),
                root.try_acquire_execution_grant().map(|_| ()),
            ] {
                assert!(
                    matches!(result, Err(crate::PumasError::Io { source: Some(ref error), .. })
                    if error.kind() == if replace_root { std::io::ErrorKind::PermissionDenied }
                        else { std::io::ErrorKind::InvalidData })
                );
            }
        }
    }

    #[cfg(any(unix, windows))]
    #[test]
    #[ignore = "subprocess helper invoked by root_execution_grant_releases_after_process_death"]
    fn root_execution_grant_child_holder() {
        use std::io::Write;
        let Some(path) = std::env::var_os("PUMAS_ROOT_GRANT_CHILD_DIR") else {
            return;
        };
        let root = super::DownloadDestinationRoot::open(std::path::Path::new(&path)).unwrap();
        let _grant = root.try_acquire_execution_grant().unwrap();
        println!("PUMAS_ROOT_GRANT_ACQUIRED");
        std::io::stdout().flush().unwrap();
        std::io::stdin().read_line(&mut String::new()).unwrap();
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn root_execution_grant_releases_after_process_death() {
        use std::io::BufRead;
        use std::process::{Command, Stdio};
        let temp = tempfile::TempDir::new().unwrap();
        let root = super::DownloadDestinationRoot::open(temp.path()).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "model_library::download_recovery::tests::root_execution_grant_child_holder",
                "--nocapture",
            ])
            .env("PUMAS_ROOT_GRANT_CHILD_DIR", temp.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = child.stdout.take().unwrap();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            for line in std::io::BufReader::new(output).lines() {
                if line.unwrap().contains("PUMAS_ROOT_GRANT_ACQUIRED") {
                    let _ = ready_tx.send(());
                    break;
                }
            }
        });
        let ready = ready_rx.recv_timeout(std::time::Duration::from_secs(5));
        let contended = ready.is_ok()
            && matches!(
                root.try_acquire_execution_grant(),
                Err(crate::PumasError::DownloadRootBusy)
            );
        child.kill().unwrap();
        child.wait().unwrap();
        reader.join().unwrap();
        ready.unwrap();
        assert!(contended, "independent process must hold native exclusion");
        root.try_acquire_execution_grant().unwrap();
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn readonly_recovery_inspection_does_not_initialize_library_identity() {
        let temp = tempfile::TempDir::new().unwrap();
        let record = partial_record(temp.path(), vec!["weights.gguf"]);
        assert!(super::issue_download_recovery_ticket(temp.path(), &record)
            .unwrap()
            .is_some());
        let root = std::sync::Arc::new(super::RecoveryRoot::open(temp.path()).unwrap().unwrap());
        let destination = root.assess_destination(&record).unwrap();
        assert!(destination.persisted_identity().is_err());
        assert!(!temp.path().join(super::LIBRARY_ID_MARKER).exists());
        assert!(!temp.path().join(super::LIBRARY_ID_LOCK).exists());
        super::DownloadDestinationRoot::open(temp.path()).unwrap();
        assert!(
            root.require_current().is_err(),
            "an old markerless holder must not adopt a new ID"
        );
    }

    #[cfg(unix)]
    #[test]
    fn held_library_identity_rejects_missing_changed_or_invalid_marker() {
        for replacement in [
            "missing",
            "changed",
            "corrupt",
            "symlink",
            "directory",
            "oversized",
        ] {
            let temp = tempfile::TempDir::new().unwrap();
            let root = super::DownloadDestinationRoot::open(temp.path()).unwrap();
            let destination = root.resolve(std::path::Path::new("model")).unwrap();
            let marker = temp.path().join(super::LIBRARY_ID_MARKER);
            std::fs::remove_file(&marker).unwrap();
            match replacement {
                "missing" => {},
                "changed" => std::fs::write(&marker, serde_json::to_vec(&serde_json::json!({"schema_version":1,"library_id":uuid::Uuid::new_v4().to_string()})).unwrap()).unwrap(),
                "corrupt" => std::fs::write(&marker, b"not-json").unwrap(),
                "symlink" => std::os::unix::fs::symlink("missing-target", &marker).unwrap(),
                "directory" => std::fs::create_dir(&marker).unwrap(),
                _ => std::fs::write(&marker, vec![b' '; 1025]).unwrap(),
            }
            assert!(
                destination.persisted_identity().is_err(),
                "accepted {replacement}"
            );
            assert!(
                destination.prepare().is_err(),
                "effects survived {replacement}"
            );
        }
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn concurrent_configured_roots_initialize_one_durable_library_identity() {
        for _ in 0..16 {
            let temp = tempfile::TempDir::new().unwrap();
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
            let handles = (0..8)
                .map(|_| {
                    let barrier = barrier.clone();
                    let path = temp.path().to_path_buf();
                    std::thread::spawn(move || {
                        barrier.wait();
                        super::DownloadDestinationRoot::open(&path)
                            .unwrap()
                            .resolve(std::path::Path::new("model"))
                            .unwrap()
                            .persisted_identity()
                            .unwrap()
                    })
                })
                .collect::<Vec<_>>();
            // Join every worker before propagating a panic so the temporary root
            // remains alive and does not turn one failure into unrelated ENOENTs.
            let results = handles
                .into_iter()
                .map(|handle| handle.join())
                .collect::<Vec<_>>();
            let identities = results
                .into_iter()
                .map(|result| result.unwrap())
                .collect::<Vec<_>>();
            assert!(identities.iter().all(|id| id == &identities[0]));
            let reopened = super::DownloadDestinationRoot::open(temp.path())
                .unwrap()
                .resolve(std::path::Path::new("model"))
                .unwrap();
            assert_eq!(reopened.persisted_identity().unwrap(), identities[0]);
        }
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn persisted_library_identity_survives_a_change_of_physical_root() {
        let temp = tempfile::TempDir::new().unwrap();
        let original = temp.path().join("original");
        let moved = temp.path().join("moved");
        std::fs::create_dir(&original).unwrap();
        std::fs::create_dir(&moved).unwrap();
        let first = super::DownloadDestinationRoot::open(&original)
            .unwrap()
            .resolve(std::path::Path::new("model"))
            .unwrap();
        // A clone retains logical library identity, not filesystem authority.
        std::fs::copy(
            original.join(".pumas-library-id.json"),
            moved.join(".pumas-library-id.json"),
        )
        .unwrap();
        let copied_root = super::DownloadDestinationRoot::open(&moved).unwrap();
        let _grant = copied_root.try_acquire_execution_grant().unwrap();
        let second = copied_root.resolve(std::path::Path::new("model")).unwrap();
        assert_ne!(first.identity(), second.identity());
        assert_eq!(
            first.persisted_identity().unwrap(),
            second.persisted_identity().unwrap()
        );
    }

    #[cfg(unix)]
    #[test]
    fn destination_identity_survives_aliases_missing_tail_and_creation() {
        let temp = tempfile::TempDir::new().unwrap();
        let root_path = temp.path().join("library");
        std::fs::create_dir(&root_path).unwrap();
        let alias = temp.path().join("alias");
        std::os::unix::fs::symlink(&root_path, &alias).unwrap();
        let root = super::DownloadDestinationRoot::open(&root_path).unwrap();
        let destination = root.resolve(std::path::Path::new("llm/model")).unwrap();
        let identity = destination.identity();
        assert_eq!(
            identity,
            root.resolve(&alias.join("llm/model")).unwrap().identity()
        );
        destination.prepare().unwrap();
        assert_eq!(
            identity,
            root.resolve(&root_path.join("llm/model"))
                .unwrap()
                .identity()
        );
        assert_eq!(
            destination.persisted_identity().unwrap().relative_target,
            "llm/model"
        );
        let marker = serde_json::json!({"repo_id":"author/model", "files":["model.gguf"]});
        assert!(matches!(
            destination.write_marker(&marker).unwrap(),
            crate::metadata::AtomicPublication::Durable
        ));
        let actual: serde_json::Value = serde_json::from_slice(
            &std::fs::read(root_path.join("llm/model/.pumas_download")).unwrap(),
        )
        .unwrap();
        assert_eq!(actual, marker);
    }

    #[cfg(unix)]
    #[test]
    fn destination_rejects_nested_symlinks_and_escape() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = super::DownloadDestinationRoot::open(temp.path()).unwrap();
        std::fs::create_dir(temp.path().join("real")).unwrap();
        std::os::unix::fs::symlink("real", temp.path().join("alias")).unwrap();
        assert!(root.resolve(std::path::Path::new("alias/model")).is_err());
        assert!(root.resolve(std::path::Path::new("../escape")).is_err());
        assert!(root.resolve(std::path::Path::new(".")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn destination_rejects_replaced_model_and_missing_target_parent() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = super::DownloadDestinationRoot::open(temp.path()).unwrap();
        std::fs::create_dir(temp.path().join("parent")).unwrap();
        let missing = root
            .resolve(std::path::Path::new("parent/missing"))
            .unwrap();
        std::fs::rename(temp.path().join("parent"), temp.path().join("old-parent")).unwrap();
        std::fs::create_dir(temp.path().join("parent")).unwrap();
        assert!(missing.prepare().is_err());
        assert!(!temp.path().join("parent/missing").exists());
        let destination = root.resolve(std::path::Path::new("model")).unwrap();
        destination.prepare().unwrap();
        std::fs::rename(temp.path().join("model"), temp.path().join("old-model")).unwrap();
        std::fs::create_dir(temp.path().join("model")).unwrap();
        assert!(destination.open_part("weights.gguf", false).is_err());
        assert!(destination
            .write_marker(&serde_json::json!({"files":[]}))
            .is_err());
        assert!(!temp.path().join("model/.pumas_download").exists());
    }

    #[cfg(unix)]
    #[test]
    fn destination_root_replacement_refuses_all_new_effects() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("root");
        std::fs::create_dir(&path).unwrap();
        let root = super::DownloadDestinationRoot::open(&path).unwrap();
        let destination = root.resolve(std::path::Path::new("missing")).unwrap();
        std::fs::rename(&path, temp.path().join("old-root")).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(destination.prepare().is_err());
        assert!(root.resolve(std::path::Path::new("missing")).is_err());
        assert!(!path.join("missing").exists());
    }

    #[cfg(unix)]
    #[test]
    fn file_probes_distinguish_uncreated_paths_from_lost_authority() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = super::DownloadDestinationRoot::open(temp.path()).unwrap();
        let destination = root.resolve(std::path::Path::new("model")).unwrap();
        assert_eq!(destination.file_len("weights.gguf").unwrap(), None);
        assert_eq!(destination.part_len("weights.gguf").unwrap(), None);

        destination.prepare().unwrap();
        assert_eq!(destination.file_len("nested/weights.gguf").unwrap(), None);
        assert_eq!(destination.part_len("nested/weights.gguf").unwrap(), None);
        destination.create_parent("nested/weights.gguf").unwrap();
        std::fs::rename(
            temp.path().join("model/nested"),
            temp.path().join("model/old-nested"),
        )
        .unwrap();
        assert!(destination.file_len("nested/weights.gguf").is_err());
        assert!(destination.part_len("nested/weights.gguf").is_err());

        std::fs::rename(temp.path().join("model"), temp.path().join("old-model")).unwrap();
        assert!(destination.file_len("weights.gguf").is_err());
        assert!(destination.part_len("weights.gguf").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn partial_cleanup_requires_exact_parent_sync_even_on_absent_retry() {
        assert_cleanup_parent_sync(Some("nested/weights.gguf"));
    }

    #[cfg(unix)]
    #[test]
    fn marker_cleanup_requires_exact_parent_sync_even_on_absent_retry() {
        assert_cleanup_parent_sync(None);
    }

    #[cfg(unix)]
    fn assert_cleanup_parent_sync(partial: Option<&str>) {
        use std::os::unix::fs::MetadataExt;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let temp = tempfile::TempDir::new().unwrap();
        let root = super::DownloadDestinationRoot::open(temp.path()).unwrap();
        let mut destination = root.resolve(std::path::Path::new("model")).unwrap();
        destination.prepare().unwrap();
        let relative = match partial {
            Some(filename) => {
                destination.create_parent(filename).unwrap();
                format!("{filename}.part")
            }
            None => ".pumas_download".into(),
        };
        let path = temp.path().join("model").join(&relative);
        std::fs::write(&path, b"old download state").unwrap();
        let expected_parent = std::fs::metadata(path.parent().unwrap()).unwrap();
        let leaf = path.file_name().unwrap().to_owned();
        let sync_calls = std::sync::Arc::new(AtomicUsize::new(0));
        destination.cleanup_parent_sync = Some(std::sync::Arc::new({
            let sync_calls = sync_calls.clone();
            move |parent| {
                let actual = parent.open(".")?.into_std().metadata()?;
                assert_eq!(
                    (actual.dev(), actual.ino()),
                    (expected_parent.dev(), expected_parent.ino())
                );
                assert!(matches!(parent.symlink_metadata(&leaf), Err(error)
                    if error.kind() == std::io::ErrorKind::NotFound));
                sync_calls.fetch_add(1, Ordering::SeqCst);
                Err(std::io::Error::from_raw_os_error(libc::EIO))
            }
        }));
        let remove = |destination: &super::DownloadRecoveryDestination| match partial {
            Some(filename) => destination.remove_part(filename),
            None => destination.remove_marker(),
        };
        let error =
            remove(&destination).expect_err("a real unlink must propagate parent sync failure");
        assert_eq!(error.raw_os_error(), Some(libc::EIO));
        assert!(!path.exists());
        let retry = remove(&destination)
            .expect_err("absent-file retry must still establish directory durability");
        assert_eq!(retry.raw_os_error(), Some(libc::EIO));
        assert_eq!(sync_calls.load(Ordering::SeqCst), 2);
        destination.cleanup_parent_sync = None;
        remove(&destination).unwrap();
        assert!(!path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn failed_cleanup_unlink_preserves_target_and_does_not_claim_parent_sync() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let temp = tempfile::TempDir::new().unwrap();
        let root = super::DownloadDestinationRoot::open(temp.path()).unwrap();
        let mut destination = root.resolve(std::path::Path::new("model")).unwrap();
        destination.prepare().unwrap();
        destination.create_parent("nested/weights.gguf").unwrap();
        let partial = temp.path().join("model/nested/weights.gguf.part");
        let marker = temp.path().join("model/.pumas_download");
        for path in [&partial, &marker] {
            std::fs::create_dir(path).unwrap();
            std::fs::write(path.join("retained"), b"not a download file").unwrap();
        }
        let sync_calls = std::sync::Arc::new(AtomicUsize::new(0));
        destination.cleanup_parent_sync = Some(std::sync::Arc::new({
            let sync_calls = sync_calls.clone();
            move |_| {
                sync_calls.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        }));
        let partial_error = std::fs::remove_file(&partial).unwrap_err().raw_os_error();
        let marker_error = std::fs::remove_file(&marker).unwrap_err().raw_os_error();
        assert!(partial_error.is_some());
        assert!(marker_error.is_some());
        assert_eq!(
            destination
                .remove_part("nested/weights.gguf")
                .unwrap_err()
                .raw_os_error(),
            partial_error
        );
        assert_eq!(
            destination.remove_marker().unwrap_err().raw_os_error(),
            marker_error
        );
        assert_eq!(sync_calls.load(Ordering::SeqCst), 0);
        for path in [&partial, &marker] {
            assert_eq!(
                std::fs::read(path.join("retained")).unwrap(),
                b"not a download file"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_accepts_uncreated_target_but_refuses_lost_authority() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = super::DownloadDestinationRoot::open(temp.path()).unwrap();
        let destination = root.resolve(std::path::Path::new("model")).unwrap();
        destination.remove_part("weights.gguf").unwrap();
        destination.remove_marker().unwrap();
        assert!(destination.remove_part("../escape").is_err());
        assert!(!temp.path().join("model").exists());

        destination.prepare().unwrap();
        std::fs::remove_dir(temp.path().join("model")).unwrap();
        assert!(destination.remove_part("weights.gguf").is_err());
        assert!(destination.remove_marker().is_err());

        std::fs::create_dir(temp.path().join("parent")).unwrap();
        let anchored = root.resolve(std::path::Path::new("parent/model")).unwrap();
        std::fs::rename(temp.path().join("parent"), temp.path().join("old-parent")).unwrap();
        std::fs::create_dir(temp.path().join("parent")).unwrap();
        assert!(anchored.remove_part("weights.gguf").is_err());
        assert!(anchored.remove_marker().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_distinguishes_uncreated_nested_parent_from_lost_parent() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = super::DownloadDestinationRoot::open(temp.path()).unwrap();
        let destination = root.resolve(std::path::Path::new("model")).unwrap();
        destination.prepare().unwrap();
        destination.remove_part("nested/weights.gguf").unwrap();
        assert!(!temp.path().join("model/nested").exists());

        destination.create_parent("nested/weights.gguf").unwrap();
        std::fs::remove_dir(temp.path().join("model/nested")).unwrap();
        assert!(destination.remove_part("nested/weights.gguf").is_err());
        assert!(!temp.path().join("model/nested").exists());
    }

    #[cfg(unix)]
    #[test]
    fn ordinary_and_recovery_destinations_have_one_identity() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("library");
        let record = partial_record(&path, vec!["weights.gguf"]);
        let root = super::DownloadDestinationRoot::open(&path).unwrap();
        let ordinary = root.resolve(std::path::Path::new(&record.path)).unwrap();
        let recovery = std::sync::Arc::new(super::RecoveryRoot::open(&path).unwrap().unwrap())
            .assess_destination(&record)
            .unwrap();
        assert_eq!(ordinary.identity(), recovery.identity());
        assert_eq!(ordinary.library_model_id(), record.id);
        assert_eq!(recovery.library_model_id(), record.id);
        assert_eq!(
            ordinary.persisted_identity().unwrap(),
            recovery.persisted_identity().unwrap()
        );
    }

    #[cfg(unix)]
    #[test]
    fn destination_rejects_nested_parent_replacement_between_file_effects() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = super::DownloadDestinationRoot::open(temp.path()).unwrap();
        let destination = root.resolve(std::path::Path::new("model")).unwrap();
        destination.prepare().unwrap();
        let _part = destination.open_part("nested/model.bin", false).unwrap();
        let nested = temp.path().join("model/nested");
        std::fs::rename(&nested, temp.path().join("model/old-nested")).unwrap();
        std::fs::create_dir(&nested).unwrap();
        let replacement = nested.join("model.bin.part");
        std::fs::write(&replacement, b"replacement").unwrap();
        assert!(destination.rename_part_to_file("nested/model.bin").is_err());
        assert!(destination.remove_part("nested/model.bin").is_err());
        assert_eq!(std::fs::read(replacement).unwrap(), b"replacement");
        assert!(!nested.join("model.bin").exists());
    }
    use crate::ModelRecord;
    use serde_json::{json, Value};
    use std::collections::HashMap;
    use std::sync::Arc;
    use tempfile::TempDir;

    use super::{
        assess_download_recovery, issue_download_recovery_ticket, verify_download_recovery_ticket,
        DownloadRecoveryAssessment, DownloadRecoveryModelId, DownloadRecoveryToken,
        DownloadRecoveryUnavailable, DownloadRecoveryVerification, DownloadRevision, RecoveryRoot,
    };
    use std::path::Path;

    fn partial_record(root: &std::path::Path, files: Vec<&str>) -> ModelRecord {
        let model_dir = root.join("llm/acme/model");
        std::fs::create_dir_all(&model_dir).unwrap();
        let model_dir = std::fs::canonicalize(model_dir).unwrap();
        ModelRecord {
            id: "llm/acme/model".to_string(),
            path: model_dir.display().to_string(),
            cleaned_name: "model".to_string(),
            official_name: "Model".to_string(),
            model_type: "llm".to_string(),
            tags: Vec::new(),
            hashes: HashMap::new(),
            metadata: json!({
                "download_incomplete": true,
                "repo_id": "acme/model",
                "selected_artifact_id": "acme/model::Q4_K_M",
                "selected_artifact_files": files,
                "selected_artifact_quant": "Q4_K_M"
            }),
            updated_at: "2026-09-03T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn recovery_fingerprint_is_canonical_and_stales_on_semantic_change() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let original = partial_record(root, vec!["weights-2.gguf", "weights-1.gguf"]);
        let ticket = issue_download_recovery_ticket(root, &original)
            .unwrap()
            .unwrap();

        assert_eq!(ticket.token().len(), 67);
        assert!(ticket.token().starts_with("v1:"));
        assert!(ticket.token()[3..]
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit()));
        assert_eq!(
            ticket.selected_artifact_files(),
            &["weights-1.gguf".to_string(), "weights-2.gguf".to_string()]
        );

        let reordered = partial_record(root, vec!["weights-1.gguf", "weights-2.gguf"]);
        assert_eq!(
            issue_download_recovery_ticket(root, &reordered)
                .unwrap()
                .unwrap()
                .token(),
            ticket.token(),
            "file order is not semantic"
        );
        let duplicated = partial_record(
            root,
            vec!["weights-2.gguf", "weights-1.gguf", "weights-1.gguf"],
        );
        assert_eq!(
            issue_download_recovery_ticket(root, &duplicated)
                .unwrap()
                .unwrap()
                .token(),
            ticket.token(),
            "duplicate metadata entries normalize to the same set"
        );

        for changed in [
            partial_record(root, vec!["weights-1.gguf"]),
            partial_record(root, vec!["weights-1.gguf", "weights-3.gguf"]),
        ] {
            assert_ne!(
                issue_download_recovery_ticket(root, &changed)
                    .unwrap()
                    .unwrap()
                    .token(),
                ticket.token()
            );
        }

        for (field, value) in [
            ("repo_id", json!("Acme/model")),
            ("repo_id", json!("acme/other")),
            ("selected_artifact_id", json!("acme/model::Q5_K_M")),
            ("selected_artifact_quant", json!("Q5_K_M")),
        ] {
            let mut changed = original.clone();
            changed.metadata[field] = value;
            assert_ne!(
                issue_download_recovery_ticket(root, &changed)
                    .unwrap()
                    .unwrap()
                    .token(),
                ticket.token()
            );
        }

        let moved_dir = root.join("llm/acme/moved");
        std::fs::create_dir_all(&moved_dir).unwrap();
        let mut moved = original.clone();
        moved.id = "llm/acme/moved".to_string();
        moved.path = std::fs::canonicalize(moved_dir)
            .unwrap()
            .display()
            .to_string();
        assert_ne!(
            issue_download_recovery_ticket(root, &moved)
                .unwrap()
                .unwrap()
                .token(),
            ticket.token()
        );

        let mut complete = original;
        complete.metadata["download_incomplete"] = json!(false);
        assert!(issue_download_recovery_ticket(root, &complete)
            .unwrap()
            .is_none());
    }

    #[test]
    fn recovery_action_identifiers_have_exact_portable_grammars() {
        assert!(DownloadRecoveryModelId::parse("llm/acme/model").is_some());
        for invalid in [
            "",
            "/llm/acme/model",
            "../model",
            "llm\\acme\\model",
            "C:/models/model",
            "llm//model",
            "llm/CON/model",
        ] {
            assert!(
                DownloadRecoveryModelId::parse(invalid).is_none(),
                "{invalid}"
            );
        }

        let valid = format!("v1:{}", "a".repeat(64));
        assert!(DownloadRecoveryToken::parse(&valid).is_some());
        for invalid in [
            "",
            "v1:abc",
            &format!("v2:{}", "a".repeat(64)),
            &format!("v1:{}", "A".repeat(64)),
            &format!("v1:{}", "g".repeat(64)),
            &format!("v1:{}", "a".repeat(65)),
        ] {
            assert!(DownloadRecoveryToken::parse(invalid).is_none(), "{invalid}");
        }
    }

    #[test]
    fn recovery_ticket_requires_managed_owned_path_and_provenance() {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("library");
        std::fs::create_dir_all(&root).unwrap();
        let managed = partial_record(&root, vec!["weights.gguf"]);
        assert!(issue_download_recovery_ticket(&root, &managed)
            .unwrap()
            .is_some());

        let outside_root = temp.path().join("outside/llm/acme/model");
        std::fs::create_dir_all(&outside_root).unwrap();
        let mut outside = managed.clone();
        outside.path = outside_root.display().to_string();
        assert!(issue_download_recovery_ticket(&root, &outside)
            .unwrap()
            .is_none());

        let mut alias = managed.clone();
        alias.id = "llm/acme/alias".to_string();
        assert!(issue_download_recovery_ticket(&root, &alias)
            .unwrap()
            .is_none());

        let mut missing = managed.clone();
        missing.path = root.join("llm/acme/missing").display().to_string();
        assert!(issue_download_recovery_ticket(&root, &missing)
            .unwrap()
            .is_none());

        let mut no_provenance = managed.clone();
        no_provenance.metadata["repo_id"] = Value::Null;
        assert!(issue_download_recovery_ticket(&root, &no_provenance)
            .unwrap()
            .is_none());

        let ticket = issue_download_recovery_ticket(&root, &managed)
            .unwrap()
            .unwrap();
        let stale = DownloadRecoveryToken::parse(&format!("v1:{}", "b".repeat(64))).unwrap();
        assert!(matches!(
            verify_download_recovery_ticket(&root, &managed, &stale).unwrap(),
            DownloadRecoveryVerification::Stale
        ));
        let current = DownloadRecoveryToken::parse(ticket.token()).unwrap();
        assert!(matches!(
            verify_download_recovery_ticket(&root, &managed, &current).unwrap(),
            DownloadRecoveryVerification::Verified(_)
        ));
    }

    #[test]
    fn recovery_ticket_binds_the_recorded_revision_without_mutation() {
        const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
        let temp = TempDir::new().unwrap();
        let mut record = partial_record(temp.path(), vec!["weights.gguf"]);
        let main_ticket = issue_download_recovery_ticket(temp.path(), &record)
            .unwrap()
            .unwrap();
        let main_token = DownloadRecoveryToken::parse(main_ticket.token()).unwrap();

        // A pinned partial resumes under its own commit. A ticket observed
        // for `main` does not authorize it.
        record.metadata["upstream_revision"] = json!(COMMIT);
        let pinned_ticket = issue_download_recovery_ticket(temp.path(), &record)
            .unwrap()
            .unwrap();
        assert_ne!(pinned_ticket.token(), main_ticket.token());
        assert!(matches!(
            verify_download_recovery_ticket(temp.path(), &record, &main_token).unwrap(),
            DownloadRecoveryVerification::Stale
        ));
        let pinned_token = DownloadRecoveryToken::parse(pinned_ticket.token()).unwrap();
        match verify_download_recovery_ticket(temp.path(), &record, &pinned_token).unwrap() {
            DownloadRecoveryVerification::Verified(verified) => assert_eq!(
                verified.revision,
                DownloadRevision::from_commit(COMMIT).unwrap()
            ),
            _ => panic!("pinned recovery must verify under its own commit"),
        }

        // A revision that is neither `main` nor a full commit says so.
        record.metadata["upstream_revision"] = json!("release-tag");
        assert!(matches!(
            assess_download_recovery(temp.path(), &record).unwrap(),
            DownloadRecoveryAssessment::Unavailable(
                DownloadRecoveryUnavailable::RevisionNotRecognized
            )
        ));
        assert!(matches!(
            verify_download_recovery_ticket(temp.path(), &record, &pinned_token).unwrap(),
            DownloadRecoveryVerification::Unavailable(
                DownloadRecoveryUnavailable::RevisionNotRecognized
            )
        ));
        assert!(!temp.path().join(super::LIBRARY_ID_MARKER).exists());

        record.metadata["upstream_revision"] = json!("main");
        assert_eq!(
            issue_download_recovery_ticket(temp.path(), &record)
                .unwrap()
                .unwrap()
                .token(),
            main_ticket.token()
        );
    }

    fn unavailable_reason(root: &Path, record: &ModelRecord) -> DownloadRecoveryUnavailable {
        match assess_download_recovery(root, record).unwrap() {
            DownloadRecoveryAssessment::Unavailable(reason) => reason,
            DownloadRecoveryAssessment::Available(_) => panic!("unexpected ticket"),
            DownloadRecoveryAssessment::NotPartial => panic!("record is partial"),
        }
    }

    /// Every partial record without a ticket says why, with a stable code.
    #[test]
    fn partial_records_without_a_ticket_report_their_reason() {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("library");
        std::fs::create_dir_all(&root).unwrap();
        let managed = partial_record(&root, vec!["weights.gguf"]);

        let mut no_source = managed.clone();
        no_source.metadata["repo_id"] = Value::Null;
        assert_eq!(
            unavailable_reason(&root, &no_source),
            DownloadRecoveryUnavailable::SourceNotRecorded
        );

        let mut no_files = managed.clone();
        no_files.metadata["selected_artifact_files"] = json!([]);
        assert_eq!(
            unavailable_reason(&root, &no_files),
            DownloadRecoveryUnavailable::FilesNotRecorded
        );

        let mut unknown_revision = managed.clone();
        unknown_revision.metadata["upstream_revision"] = json!("v1.0");
        assert_eq!(
            unavailable_reason(&root, &unknown_revision),
            DownloadRecoveryUnavailable::RevisionNotRecognized
        );

        // A record that names its source or files in an unusable form is an
        // error, which the catalog reports by leaving the record out.
        for (field, value) in [
            ("repo_id", json!("not a repository")),
            ("upstream_revision", json!(7)),
            ("selected_artifact_files", json!(["../outside.gguf"])),
        ] {
            let mut damaged = managed.clone();
            damaged.metadata[field] = value;
            assert!(
                assess_download_recovery(&root, &damaged).is_err(),
                "{field}"
            );
        }

        // A record whose path is not its place in the library is not managed,
        // even when it also lacks a source: removal is never offered for it.
        let mut moved = no_source.clone();
        moved.path = root.join("llm/acme/missing").display().to_string();
        assert_eq!(
            unavailable_reason(&root, &moved),
            DownloadRecoveryUnavailable::DestinationNotManaged
        );

        let mut missing = managed.clone();
        missing.id = "llm/acme/gone".to_string();
        missing.path = std::fs::canonicalize(&root)
            .unwrap()
            .join("llm/acme/gone")
            .display()
            .to_string();
        assert_eq!(
            unavailable_reason(&root, &missing),
            DownloadRecoveryUnavailable::DestinationNotManaged
        );

        std::fs::create_dir_all(Path::new(&managed.path).join("weights.gguf")).unwrap();
        assert_eq!(
            unavailable_reason(&root, &managed),
            DownloadRecoveryUnavailable::DestinationUnsafe
        );

        let mut complete = managed.clone();
        complete.metadata["download_incomplete"] = json!(false);
        assert!(matches!(
            assess_download_recovery(&root, &complete).unwrap(),
            DownloadRecoveryAssessment::NotPartial
        ));
    }

    /// Codes are unique, removal is offered only once the folder is a plain
    /// managed folder, and each message tells the user what to do.
    #[test]
    fn recovery_unavailable_reasons_offer_removal_only_for_managed_folders() {
        use DownloadRecoveryUnavailable::*;
        let codes = DownloadRecoveryUnavailable::ALL
            .iter()
            .map(|reason| reason.code())
            .collect::<Vec<_>>();
        assert_eq!(
            codes
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            DownloadRecoveryUnavailable::ALL.len()
        );
        let removable = DownloadRecoveryUnavailable::ALL
            .iter()
            .copied()
            .filter(|reason| reason.offers_removal())
            .collect::<Vec<_>>();
        assert_eq!(
            removable,
            [
                SourceNotRecorded,
                FilesNotRecorded,
                RevisionNotRecognized,
                FilesNotPublished,
                FilesOnAnotherDrive,
                DestinationUnsafe
            ]
        );
        for reason in DownloadRecoveryUnavailable::ALL {
            let message = reason.message();
            assert_eq!(
                message.contains("Remove"),
                reason.offers_removal(),
                "{message}"
            );
            // Every reason offers exactly one way forward, and a reason
            // that offers checking again says so.
            assert_ne!(reason.offers_removal(), reason.offers_retry());
            assert_eq!(
                message.contains("check again"),
                reason.offers_retry(),
                "{message}"
            );
        }
    }

    /// A library whose identity changed after it was opened is reported as
    /// unconfirmed, not as a folder problem the user should delete.
    #[test]
    fn a_changed_library_identity_reports_library_not_confirmed() {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("library");
        std::fs::create_dir_all(&root).unwrap();
        let record = partial_record(&root, vec!["weights.gguf"]);
        let authority = Arc::new(RecoveryRoot::open(&root).unwrap().unwrap());
        assert!(authority.assess_destination(&record).is_ok());

        std::fs::write(
            root.join(super::LIBRARY_ID_MARKER),
            format!(
                "{{\"schema_version\":1,\"library_id\":\"{}\"}}",
                uuid::Uuid::new_v4()
            ),
        )
        .unwrap();
        assert_eq!(
            authority.assess_destination(&record).err(),
            Some(DownloadRecoveryUnavailable::LibraryNotConfirmed)
        );

        std::fs::remove_file(root.join(super::LIBRARY_ID_MARKER)).unwrap();
        let destination = Arc::new(RecoveryRoot::open(&root).unwrap().unwrap())
            .assess_destination(&record)
            .ok()
            .unwrap();
        std::fs::write(
            root.join(super::LIBRARY_ID_MARKER),
            format!(
                "{{\"schema_version\":1,\"library_id\":\"{}\"}}",
                uuid::Uuid::new_v4()
            ),
        )
        .unwrap();
        let error = destination.preflight(&["weights.gguf".into()]).unwrap_err();
        assert_eq!(
            destination.authority.file_error(&error),
            DownloadRecoveryUnavailable::LibraryNotConfirmed
        );

        // An unreadable marker keeps the row listed with a reason instead of
        // failing the record.
        std::fs::write(root.join(super::LIBRARY_ID_MARKER), b"not a marker").unwrap();
        assert!(RecoveryRoot::open(&root).is_err());
        assert!(matches!(
            assess_download_recovery(&root, &record).unwrap(),
            DownloadRecoveryAssessment::Unavailable(DownloadRecoveryUnavailable::LibraryUnreadable)
        ));
    }

    /// A model folder linked elsewhere is not managed, and a download whose
    /// files sit behind a link is unsafe: neither is reported as unreadable.
    #[cfg(unix)]
    #[test]
    fn linked_folders_and_files_report_their_reason() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().unwrap();
        let root = temp.path().join("library");
        let outside = temp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();

        let nested = partial_record(&root, vec!["nested/weights.gguf"]);
        symlink(&outside, root.join("llm/acme/model/nested")).unwrap();
        assert_eq!(
            unavailable_reason(&root, &nested),
            DownloadRecoveryUnavailable::DestinationUnsafe
        );

        let target = root.join("llm/acme/target");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::remove_dir_all(root.join("llm/acme/model")).unwrap();
        symlink(&target, root.join("llm/acme/model")).unwrap();
        let mut linked = nested.clone();
        linked.metadata["repo_id"] = Value::Null;
        assert_eq!(
            unavailable_reason(&root, &linked),
            DownloadRecoveryUnavailable::DestinationNotManaged
        );

        // A folder above the model that links out of the library is not
        // managed either, rather than unreadable.
        let elsewhere = temp.path().join("elsewhere");
        std::fs::create_dir_all(elsewhere.join("model")).unwrap();
        std::fs::remove_dir_all(root.join("llm/acme")).unwrap();
        symlink(&elsewhere, root.join("llm/acme")).unwrap();
        assert_eq!(
            unavailable_reason(&root, &linked),
            DownloadRecoveryUnavailable::DestinationNotManaged
        );
    }

    /// A file moved to another library drive is the library's own data, not
    /// an unsafe link. An unfinished download cannot be moved back, so the
    /// way forward is removing it with those files.
    #[cfg(unix)]
    #[test]
    fn files_on_another_library_drive_are_not_called_unsafe() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().unwrap();
        let root = temp.path().join("library");
        let payload = temp
            .path()
            .join("drive")
            .join(crate::model_library::volumes::VOLUME_STATE_DIR)
            .join(crate::model_library::volumes::PAYLOADS_DIR)
            .join("1f0e6c1e-6b1e-4c43-9d2a-1d3c5b7e9a01")
            .join("weights.gguf");
        std::fs::create_dir_all(payload.parent().unwrap()).unwrap();
        std::fs::write(&payload, b"weights").unwrap();

        let record = partial_record(&root, vec!["weights.gguf", "tokenizer.json"]);
        symlink(&payload, root.join("llm/acme/model/weights.gguf")).unwrap();
        let reason = unavailable_reason(&root, &record);
        assert_eq!(reason, DownloadRecoveryUnavailable::FilesOnAnotherDrive);
        assert!(reason.offers_removal());
    }

    /// A folder the filesystem will not let Pumas read is reported as
    /// unreadable (fix permissions), not unsafe (remove it).
    #[cfg(unix)]
    #[test]
    fn unreadable_download_files_report_destination_unreadable() {
        use std::os::unix::fs::PermissionsExt;

        let temp = TempDir::new().unwrap();
        let root = temp.path().join("library");
        let record = partial_record(&root, vec!["locked/weights.gguf"]);
        let locked = Path::new(&record.path).join("locked");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        // A privileged runner reads through any mode; nothing to observe then.
        let enforced = std::fs::read_dir(&locked).is_err();
        let reason = assess_download_recovery(&root, &record).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        if enforced {
            assert!(matches!(
                reason,
                DownloadRecoveryAssessment::Unavailable(
                    DownloadRecoveryUnavailable::DestinationUnreadable
                )
            ));
        }
    }

    #[cfg(unix)]
    #[test]
    fn recovery_ticket_rejects_model_directory_symlinks() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().unwrap();
        let root = temp.path().join("library");
        let target = root.join("llm/acme/target");
        let link = root.join("llm/acme/model");
        std::fs::create_dir_all(&target).unwrap();
        symlink(&target, &link).unwrap();
        let record = partial_record(&root, vec!["weights.gguf"]);
        assert!(issue_download_recovery_ticket(&root, &record)
            .unwrap()
            .is_none());
    }

    #[cfg(unix)]
    #[test]
    fn recovery_ticket_omits_authority_for_nested_and_partial_file_symlinks() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().unwrap();
        let root = temp.path().join("library");
        let outside = temp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();

        let nested = partial_record(&root, vec!["nested/weights.gguf"]);
        symlink(&outside, root.join("llm/acme/model/nested")).unwrap();
        assert!(issue_download_recovery_ticket(&root, &nested)
            .unwrap()
            .is_none());

        std::fs::remove_file(root.join("llm/acme/model/nested")).unwrap();
        let partial = partial_record(&root, vec!["weights.gguf"]);
        symlink(
            outside.join("escaped.part"),
            root.join("llm/acme/model/weights.gguf.part"),
        )
        .unwrap();
        assert!(issue_download_recovery_ticket(&root, &partial)
            .unwrap()
            .is_none());
        assert!(!outside.join("escaped.part").exists());
    }

    #[cfg(unix)]
    #[test]
    fn verified_authority_rejects_target_replacement_without_outside_mutation() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().unwrap();
        let root = temp.path().join("library");
        let outside = temp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let record = partial_record(&root, vec!["weights.gguf"]);
        let ticket = issue_download_recovery_ticket(&root, &record)
            .unwrap()
            .unwrap();
        let token = DownloadRecoveryToken::parse(ticket.token()).unwrap();
        let DownloadRecoveryVerification::Verified(verified) =
            verify_download_recovery_ticket(&root, &record, &token).unwrap()
        else {
            panic!("recovery fixture must verify");
        };

        let original = root.join("llm/acme/model");
        let part = original.join("weights.gguf.part");
        symlink(outside.join("escaped.part"), &part).unwrap();
        assert!(verified
            .destination
            .open_part("weights.gguf", false)
            .is_err());
        assert!(!outside.join("escaped.part").exists());
        std::fs::remove_file(part).unwrap();

        std::fs::rename(&original, root.join("llm/acme/replaced-model")).unwrap();
        symlink(&outside, &original).unwrap();

        assert!(verified.destination.preflight(&verified.files).is_err());
        assert!(verified
            .destination
            .open_part("weights.gguf", false)
            .is_err());
        assert!(!outside.join("weights.gguf.part").exists());
    }

    #[test]
    fn recovery_token_rejects_library_root_replacement_with_same_display_path() {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("library");
        let record = partial_record(&root, vec!["weights.gguf"]);
        std::fs::write(root.join("old-root-sentinel"), b"old").unwrap();
        let ticket = issue_download_recovery_ticket(&root, &record)
            .unwrap()
            .unwrap();
        let token = DownloadRecoveryToken::parse(ticket.token()).unwrap();

        let original_root = temp.path().join("original-library");
        std::fs::rename(&root, &original_root).unwrap();
        let replacement = partial_record(&root, vec!["weights.gguf"]);
        std::fs::write(root.join("replacement-root-sentinel"), b"replacement").unwrap();

        assert!(matches!(
            verify_download_recovery_ticket(&root, &replacement, &token).unwrap(),
            DownloadRecoveryVerification::Stale | DownloadRecoveryVerification::Unavailable(_)
        ));
        assert_eq!(
            std::fs::read(original_root.join("old-root-sentinel")).unwrap(),
            b"old"
        );
        assert_eq!(
            std::fs::read(root.join("replacement-root-sentinel")).unwrap(),
            b"replacement"
        );
    }

    #[test]
    fn held_root_rejects_replacement_before_model_validation() {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("library");
        let record = partial_record(&root, vec!["weights.gguf"]);
        std::fs::write(root.join("held-root-sentinel"), b"held").unwrap();
        let authority = Arc::new(RecoveryRoot::open(&root).unwrap().unwrap());

        let original_root = temp.path().join("original-library");
        std::fs::rename(&root, &original_root).unwrap();
        let replacement = partial_record(&root, vec!["weights.gguf"]);
        std::fs::write(root.join("replacement-root-sentinel"), b"replacement").unwrap();

        assert!(authority.assess_destination(&replacement).is_err());
        assert_eq!(
            std::fs::read(original_root.join("held-root-sentinel")).unwrap(),
            b"held"
        );
        assert_eq!(record.path, replacement.path);
    }
}
