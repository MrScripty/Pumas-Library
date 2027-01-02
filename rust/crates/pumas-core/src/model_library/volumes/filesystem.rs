//! What a volume's filesystem can hold, and the probe a volume passes before
//! anything is copied onto it.
//!
//! Placing a model's files on a volume needs four things the registry cannot
//! see from a path: the volume accepts writes, the library's drive can hold a
//! symbolic link into it, every file fits the volume's largest file, and a
//! read through the link fails fast when the volume goes away. The first two
//! are proven by doing them once ([`admit_volume`]); the others are read from
//! the operating system ([`FilesystemFacts`]). Each refusal carries a code and
//! a reason, so a move never copies tens of gigabytes before failing.
//!
//! The facts and the symbolic-link call are reached through a
//! [`FilesystemProbe`], so tests can stand in a FAT volume, a network share
//! or a platform without symbolic links.
//!
//! Windows owns synchronous FFI calls here: local, NUL-terminated buffers
//! stay alive for the whole call, and no pointer or handle escapes it.

#![deny(unsafe_code)]

use super::bytes_text;
use super::placement::same_path;
use super::types::{VolumeRefusal, VolumeRefusalCode};
use std::io::Write;
use std::path::Path;

/// FAT stores a file's size in 32 bits, so its largest file is one byte
/// short of 4 GiB.
pub(crate) const FAT_MAX_FILE_BYTES: u64 = u32::MAX as u64;

/// What the operating system reports about the filesystem holding a path.
/// Unknown facts stay unknown: they never refuse anything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct FilesystemFacts {
    /// The filesystem type as the operating system names it, when known.
    pub name: Option<String>,
    /// The largest single file it holds, when it has a known limit.
    pub max_file_bytes: Option<u64>,
    /// Mounted read-only.
    pub read_only: bool,
    /// Reached over a network.
    pub network: bool,
}

/// How volume checks reach the filesystem; tests replace any part.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FilesystemProbe {
    pub facts: fn(&Path) -> FilesystemFacts,
    /// Create a symbolic link at `link` (second) pointing to the file
    /// `target` (first).
    pub symlink: fn(&Path, &Path) -> std::io::Result<()>,
    /// Which filesystem holds a path, by a name it keeps when it is mounted
    /// somewhere else; `None` when it has none.
    pub identity: fn(&Path) -> Option<u64>,
    /// Whether the system can give a filesystem another name later. Windows
    /// names its volumes itself, and anew when it is installed again.
    pub renames: bool,
}

impl FilesystemProbe {
    pub(crate) const SYSTEM: Self = Self {
        facts: discover_facts,
        symlink: create_file_symlink,
        identity: super::registry::stable_identity,
        renames: cfg!(windows),
    };
}

impl Default for FilesystemProbe {
    fn default() -> Self {
        Self::SYSTEM
    }
}

/// Create a symbolic link to a file. On Windows this needs Developer Mode or
/// the "Create symbolic links" privilege; the standard library asks for
/// unprivileged creation, which Developer Mode grants.
pub(crate) fn create_file_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_file(target, link)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (target, link);
        Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
    }
}

/// Prove that model files can be placed on a volume, before any is copied:
///
/// - the volume is not a network filesystem and not mounted read-only;
/// - a file can be created, written and synced in `volume_dir`;
/// - a symbolic link can be made in `link_dir` (on the primary volume, next
///   to where the model's links will live) pointing to that file, and reads
///   through it.
///
/// Both probe entries are removed again. Returns the volume's facts, for the
/// per-file size check.
pub(crate) fn admit_volume(
    probe: &FilesystemProbe,
    volume_dir: &Path,
    link_dir: &Path,
    label: &str,
) -> Result<FilesystemFacts, VolumeRefusal> {
    let facts = (probe.facts)(volume_dir);
    if facts.network {
        return Err(network_refusal(label, &facts));
    }
    let probe_name = probe_name();
    let target = volume_dir.join(&probe_name);
    write_probe_file(&facts, &target, label)?;
    let link = link_dir.join(&probe_name);
    let linked = (probe.symlink)(&target, &link)
        .map_err(|error| symlink_refusal(link_dir, label, &error))
        .and_then(|()| {
            let read_back = std::fs::read_link(&link).and_then(|read| {
                let bytes = std::fs::read(&link)?;
                Ok(same_path(&read, &target) && bytes == PROBE_BYTES)
            });
            let problem = match read_back {
                Ok(true) => return Ok(()),
                Ok(false) => "it leads elsewhere".to_string(),
                Err(error) => format!("reading through it failed: {error}"),
            };
            Err(VolumeRefusal::new(
                VolumeRefusalCode::SymlinksUnavailable,
                format!(
                    "a symbolic link made in {} does not lead to the files on {label} \
                     ({problem}); library volumes reach moved files through symbolic links",
                    link_dir.display()
                ),
            ))
        });
    remove_probe(&link);
    remove_probe(&target);
    linked.map(|()| facts)
}

/// Filesystems known to write a folder's rename to a journal, or to make it
/// one atomic change, so that pulling the drive leaves the old name or the
/// new one. FAT and exFAT do neither.
const SAFE_RENAME: &[&str] = &[
    "ext3", "ext4", "xfs", "btrfs", "bcachefs", "zfs", "f2fs", "jfs", "nilfs2", "ntfs", "ntfs3",
    "refs", "apfs", "hfs",
];

/// Whether a folder on this filesystem keeps its old or gets its new name
/// when the drive is pulled during a rename. Unknown counts as no.
pub(crate) fn keeps_renamed_folders(facts: &FilesystemFacts) -> bool {
    facts
        .name
        .as_deref()
        .is_some_and(|name| SAFE_RENAME.contains(&name.to_ascii_lowercase().as_str()))
}

/// Prove that `dir` accepts a new file now: a volume that turned read-only,
/// is full or is failing refuses with `not_writable` before a copy starts.
pub(crate) fn admit_writes(
    probe: &FilesystemProbe,
    dir: &Path,
    label: &str,
) -> Result<FilesystemFacts, VolumeRefusal> {
    let facts = (probe.facts)(dir);
    let target = dir.join(probe_name());
    write_probe_file(&facts, &target, label)?;
    remove_probe(&target);
    Ok(facts)
}

const PROBE_BYTES: &[u8] = b"pumas library volume probe";

/// A hidden name walkers skip, with an extension the library watcher does
/// not treat as a model change, so a probe never triggers a rescan.
fn probe_name() -> String {
    format!(".pumas-probe-{}.tmp", uuid::Uuid::new_v4())
}

fn write_probe_file(
    facts: &FilesystemFacts,
    target: &Path,
    label: &str,
) -> Result<(), VolumeRefusal> {
    if facts.read_only {
        return Err(VolumeRefusal::new(
            VolumeRefusalCode::NotWritable,
            format!("{label} is mounted read-only; model files cannot be written to it"),
        ));
    }
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)
        .and_then(|mut file| {
            file.write_all(PROBE_BYTES)?;
            file.sync_all()
        });
    written.map_err(|error| {
        remove_probe(target);
        let code = write_failure_code(&error).unwrap_or(VolumeRefusalCode::NotWritable);
        VolumeRefusal::new(
            code,
            format!(
                "{label} cannot be written ({error}); it may be mounted read-only, full or \
                 failing. Nothing was copied"
            ),
        )
    })
}

fn remove_probe(path: &Path) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "Could not remove a library volume probe")
        }
    }
}

fn network_refusal(label: &str, facts: &FilesystemFacts) -> VolumeRefusal {
    let kind = facts.name.as_deref().map_or_else(
        || "a network filesystem".to_string(),
        |name| format!("a network filesystem ({name})"),
    );
    VolumeRefusal::new(
        VolumeRefusalCode::NetworkFilesystem,
        format!(
            "{label} is {kind}. Pumas does not place model files on network storage: when the \
             connection drops, listing the library and every app or runtime reading those files \
             can hang or crash. Use a drive attached to this computer"
        ),
    )
}

/// Windows refuses unprivileged symbolic links without Developer Mode.
#[cfg(windows)]
const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;

/// Windows' answer for a folder the process may not create files in.
#[cfg(windows)]
const ERROR_ACCESS_DENIED: i32 = 5;

/// The error Windows gives when Pumas may not create symbolic links
/// (Developer Mode off, no privilege). Never on other platforms.
pub(crate) fn symlink_privilege_missing(error: &std::io::Error) -> bool {
    #[cfg(windows)]
    {
        error.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD)
    }
    #[cfg(not(windows))]
    {
        let _ = error;
        false
    }
}

/// Whether `path` carries the Windows read-only attribute, which stops a
/// rename over it. Unix permissions never stop replacing a file.
pub(crate) fn read_only_file(path: &Path) -> bool {
    cfg!(windows)
        && std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.permissions().readonly())
}

/// Why a write on the library's own drive failed, when the drive is the
/// cause (full, read-only, or the directory not writable) rather than
/// symbolic links: `None` for any other error.
pub(crate) fn library_drive_failure(
    dir: &Path,
    error: &std::io::Error,
) -> Option<(VolumeRefusalCode, String)> {
    let shown = dir.display();
    let code = write_failure_code(error)
        .or_else(|| access_denied(error).then_some(VolumeRefusalCode::NotWritable))?;
    let reason = match code {
        VolumeRefusalCode::InsufficientSpace => format!(
            "the library's drive is full: {shown} cannot take a link ({error}); free some \
             space on it and try again"
        ),
        VolumeRefusalCode::NotWritable => format!(
            "{shown} on the library's drive cannot be written ({error}); it may be read-only \
             or not writable for Pumas"
        ),
        _ => format!("{shown} cannot be written ({error})"),
    };
    Some((code, reason))
}

/// Whether a Unix write failed on directory permissions (`EACCES`). Not
/// `EPERM`, which Rust also reports as `PermissionDenied`: Linux gives that
/// for `symlink(2)` on a filesystem without symbolic links (FAT, exFAT),
/// which is a missing feature of the drive, not a permission.
fn access_denied(error: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        error.raw_os_error() == Some(libc::EACCES)
    }
    #[cfg(not(unix))]
    {
        let _ = error;
        false
    }
}

fn symlink_refusal(link_dir: &Path, label: &str, error: &std::io::Error) -> VolumeRefusal {
    if let Some((code, reason)) = library_drive_failure(link_dir, error) {
        return VolumeRefusal::new(code, reason);
    }
    // A missing link privilege is its own error (1314), so access denied
    // while making the probe link is the folder Pumas may not write. Not
    // in `library_drive_failure`: at the switch, access denied can also be
    // a rename over a file a program has mapped.
    #[cfg(windows)]
    if error.raw_os_error() == Some(ERROR_ACCESS_DENIED) {
        return VolumeRefusal::new(
            VolumeRefusalCode::NotWritable,
            format!(
                "{} on the library's drive cannot be written ({error}); Pumas may not create \
                 files there",
                link_dir.display()
            ),
        );
    }
    #[cfg(windows)]
    if symlink_privilege_missing(error) {
        return VolumeRefusal::new(
            VolumeRefusalCode::SymlinksUnavailable,
            format!(
                "Windows did not let Pumas create a symbolic link ({error}). Library volumes \
                 reach moved model files through symbolic links. Turn on Developer Mode \
                 (Settings > System > For developers), or run Pumas with the \"Create symbolic \
                 links\" privilege, then try again"
            ),
        );
    }
    VolumeRefusal::new(
        VolumeRefusalCode::SymlinksUnavailable,
        format!(
            "a symbolic link to {label} cannot be made in {} ({error}). Library volumes reach \
             moved model files through symbolic links, so the drive holding the library must \
             support them",
            link_dir.display()
        ),
    )
}

/// The refusal for files larger than the volume's filesystem holds, naming
/// them; `None` when every file fits or the limit is unknown.
pub(crate) fn files_too_large<'a>(
    facts: &FilesystemFacts,
    files: impl IntoIterator<Item = (&'a Path, u64)>,
    label: &str,
) -> Option<VolumeRefusal> {
    let limit = facts.max_file_bytes?;
    let too_large: Vec<String> = files
        .into_iter()
        .filter(|(_, size)| *size > limit)
        .map(|(path, size)| format!("{} ({})", path.display(), bytes_text(size)))
        .collect();
    if too_large.is_empty() {
        return None;
    }
    let kind = facts.name.as_deref().map_or_else(
        || "Its filesystem".to_string(),
        |name| format!("Its filesystem ({name})"),
    );
    Some(VolumeRefusal::new(
        VolumeRefusalCode::FileTooLargeForVolume,
        format!(
            "{} cannot be stored on {label}. {kind} holds only files smaller than {}. \
             Nothing was copied",
            too_large.join(", "),
            bytes_text(limit.saturating_add(1))
        ),
    ))
}

/// The refusal code for a write that failed because of the target
/// filesystem, rather than as a plain I/O error.
pub(crate) fn write_failure_code(error: &std::io::Error) -> Option<VolumeRefusalCode> {
    use std::io::ErrorKind;
    match error.kind() {
        ErrorKind::ReadOnlyFilesystem => Some(VolumeRefusalCode::NotWritable),
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded => {
            Some(VolumeRefusalCode::InsufficientSpace)
        }
        ErrorKind::FileTooLarge => Some(VolumeRefusalCode::FileTooLargeForVolume),
        _ => None,
    }
}

/// Whether `path` can be replaced now. On Windows a file another program
/// holds open without delete sharing (as C runtimes and Python open files)
/// cannot be renamed over: opening it for deletion with full sharing fails
/// exactly then. A file only mapped (its handle closed, as llama.cpp keeps
/// loaded weights) passes this check; the switch then fails on its first
/// file with nothing changed. Elsewhere a rename never waits on other
/// programs.
pub(crate) fn replaceable(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const DELETE: u32 = 0x0001_0000;
        const SHARE_ALL: u32 = 0x1 | 0x2 | 0x4;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        std::fs::OpenOptions::new()
            .access_mode(DELETE)
            .share_mode(SHARE_ALL)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .map(drop)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Ok(())
    }
}

/// Why an original cannot be replaced now, from a failed [`replaceable`]
/// check: another program holding it (sharing violation) is `file_in_use`;
/// anything else, such as no right to delete it, is `not_movable`.
pub(crate) fn replace_blocked(relative: &Path, error: &std::io::Error) -> VolumeRefusal {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    let file = relative.display();
    if cfg!(windows) && error.raw_os_error() == Some(ERROR_SHARING_VIOLATION) {
        return VolumeRefusal::new(
            VolumeRefusalCode::FileInUse,
            format!(
                "{file} is open in another program (an app or a runtime using the model) \
                 ({error}); close it and try again. The model was not changed"
            ),
        );
    }
    VolumeRefusal::new(
        VolumeRefusalCode::NotMovable,
        format!(
            "{file} cannot be replaced by a link ({error}); check that Pumas may delete it. \
             The model was not changed"
        ),
    )
}

/// Words for a replace that failed because another program has the file
/// open (Windows sharing violation or access denied); `None` otherwise.
pub(crate) fn in_use_hint(error: &std::io::Error) -> Option<&'static str> {
    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    /// A mapped view of the file is open (a runtime mapped the weights).
    const ERROR_USER_MAPPED_FILE: i32 = 1224;
    (cfg!(windows)
        && matches!(
            error.raw_os_error(),
            Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION | ERROR_USER_MAPPED_FILE)
        ))
    .then_some("it may be open in another program (an app or a runtime using the model), or Pumas has no right to change it; close that program")
}

/// Shared libraries are loaded as code, not read as data, so they never move:
/// a volume may be mounted `noexec`, where loading them fails. ONNX custom-op
/// libraries next to a model are the case this covers.
pub(crate) fn is_native_library(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let extension = Path::new(&lower)
        .extension()
        .and_then(|extension| extension.to_str());
    if matches!(extension, Some("so" | "dll" | "dylib" | "pyd")) {
        return true;
    }
    // Versioned shared objects: libfoo.so.1, libfoo.so.1.2.3.
    lower.split_once(".so.").is_some_and(|(stem, version)| {
        !stem.is_empty()
            && !version.is_empty()
            && version
                .split('.')
                .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
    })
}

/// How many directory entries name the file at `path` (hard links). On
/// Windows the standard library does not report it, so it is read from the
/// file's handle.
pub(crate) fn hard_link_count(path: &Path, metadata: &std::fs::Metadata) -> std::io::Result<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = path;
        Ok(metadata.nlink())
    }
    #[cfg(windows)]
    {
        let _ = metadata;
        windows_hard_link_count(path)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (path, metadata);
        Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
    }
}

#[cfg(windows)]
fn windows_hard_link_count(path: &Path) -> std::io::Result<u64> {
    Ok(u64::from(windows_file_information(path)?.nNumberOfLinks))
}

/// The serial number of the volume a file or folder is on, which the volume
/// itself keeps, and the file's number there.
#[cfg(windows)]
pub(crate) fn windows_file_number(path: &Path) -> std::io::Result<(u64, u64)> {
    let information = windows_file_information(path)?;
    Ok((
        u64::from(information.dwVolumeSerialNumber),
        u64::from(information.nFileIndexHigh) << 32 | u64::from(information.nFileIndexLow),
    ))
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn windows_file_information(
    path: &Path,
) -> std::io::Result<windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };

    // Attributes only, with full sharing (and directory-capable): a file
    // another program holds or that denies reading still has a count.
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    const SHARE_ALL: u32 = 0x1 | 0x2 | 0x4;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    let file = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(SHARE_ALL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let mut information = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::zeroed();
    // SAFETY: `file` owns an open handle for the whole call, and
    // `information` is a writable, correctly sized and aligned
    // BY_HANDLE_FILE_INFORMATION that the call fills on success.
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), information.as_mut_ptr()) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: the call succeeded, so it initialised every field (and the
    // structure was zeroed before, so it was never read uninitialised).
    Ok(unsafe { information.assume_init() })
}

/// The root of the Windows volume holding `path`: the drive (`C:\`) or the
/// folder a disk is mounted on. Two paths are on one volume exactly when
/// their roots are equal (compared without case).
#[cfg(windows)]
pub(crate) fn windows_volume_root(path: &Path) -> Option<String> {
    let root = platform::volume_path_name(path)?;
    let length = root.len().saturating_sub(1);
    Some(String::from_utf16_lossy(&root[..length]).to_lowercase())
}

/// Read the facts of the filesystem holding `path` from the operating
/// system. Whatever cannot be read stays unknown.
pub(crate) fn discover_facts(path: &Path) -> FilesystemFacts {
    platform::discover(path)
}

#[cfg(target_os = "linux")]
mod platform {
    use super::{FilesystemFacts, FAT_MAX_FILE_BYTES};
    use std::path::Path;

    // Filesystem magic numbers from <linux/magic.h>, as `statfs` reports
    // them in `f_type`.
    const MSDOS_SUPER_MAGIC: u64 = 0x4d44;
    const FUSE_SUPER_MAGIC: u64 = 0x6573_5546;
    /// Kernel filesystems that reach their files over a network. 9P is left
    /// out: it is how WSL2 mounts this computer's Windows drives and how VMs
    /// share host folders, so it stays unknown (treated as local).
    const NETWORK_MAGICS: &[(u64, &str)] = &[
        (0x6969, "NFS"),
        (0x517b, "SMB"),
        (0xff53_4d42, "CIFS"),
        (0xfe53_4d42, "SMB2"),
        (0x00c3_6400, "Ceph"),
        (0x5346_414f, "AFS"),
        (0x6b41_4653, "AFS"),
        (0x7375_7245, "Coda"),
        (0x564c, "NCP"),
        (0x0bd0_0bd0, "Lustre"),
    ];
    /// FUSE filesystems that only ever reach their files over a network, by
    /// subtype, when their mount source does not already say so
    /// (`host:/path`).
    const NETWORK_FUSE_SUBTYPES: &[&str] = &[
        "sshfs",
        "s3fs",
        "gcsfuse",
        "goofys",
        "blobfuse",
        "blobfuse2",
        "smbnetfs",
        "curlftpfs",
        "httpdirfs",
        "davfs",
        "glusterfs",
    ];
    /// FUSE filesystems whose mount source is a configured remote's name
    /// (`crypt:`, `pool:/models`), chosen by the user, not a host, and which
    /// also serve local storage (rclone crypt, union and alias remotes).
    /// Pumas cannot tell which from the mount, so it treats them as local.
    const NAMED_REMOTE_FUSE_SUBTYPES: &[&str] = &["rclone"];
    /// gvfs (GNOME Files) mounts every share it opens below one FUSE mount,
    /// each in a folder named after its backend (`smb-share:server=nas,…`).
    /// These backends reach another computer; `mtp:`, `gphoto2:`, `afc:`
    /// (devices on this computer) and the rest are local.
    const GVFS_NETWORK_BACKENDS: &[&str] = &[
        "smb-share",
        "smb-server",
        "sftp",
        "ftp",
        "ftps",
        "dav",
        "davs",
        "dav+sd",
        "davs+sd",
        "afp-volume",
        "afp-server",
        "nfs",
        "google-drive",
        "onedrive",
        "network",
    ];
    /// kio-fuse (KDE) mounts each share below its mount as
    /// `<protocol>/<host>/…`; these protocols reach another computer.
    const KIO_NETWORK_PROTOCOLS: &[&str] = &[
        "smb", "sftp", "fish", "ftp", "ftps", "webdav", "webdavs", "nfs", "gdrive",
    ];

    pub(super) fn discover(path: &Path) -> FilesystemFacts {
        let mut facts = FilesystemFacts::default();
        if let Ok(stat) = rustix::fs::statvfs(path) {
            facts.read_only = stat.f_flag.contains(rustix::fs::StatVfsMountFlags::RDONLY);
        }
        let entry = super::super::registry::mount_entry(path);
        facts.name = entry.as_ref().map(|entry| entry.fstype.clone());
        let Ok(stat) = rustix::fs::statfs(path) else {
            return facts;
        };
        // `f_type` is a signed word on most targets; magic numbers are
        // 32-bit values.
        #[allow(clippy::unnecessary_cast)]
        let magic = (stat.f_type as i64 as u64) & 0xffff_ffff;
        if magic == MSDOS_SUPER_MAGIC {
            facts.max_file_bytes = Some(FAT_MAX_FILE_BYTES);
            facts.name.get_or_insert_with(|| "FAT".to_string());
        } else if let Some((_, name)) = NETWORK_MAGICS.iter().find(|(known, _)| *known == magic) {
            facts.network = true;
            facts.name.get_or_insert_with(|| (*name).to_string());
        } else if magic == FUSE_SUPER_MAGIC {
            facts.network =
                entry.is_some_and(|entry| remote_fuse(&entry.fstype, &entry.source, &entry.inner));
        }
        facts
    }

    pub(super) fn remote_fuse(fstype: &str, source: &str, inner: &Path) -> bool {
        let subtype = fstype.strip_prefix("fuse.").unwrap_or(fstype);
        if NAMED_REMOTE_FUSE_SUBTYPES.contains(&subtype) {
            return false;
        }
        // The first folder inside the mount names the share's backend.
        let first = inner
            .components()
            .next()
            .map(|part| part.as_os_str().to_string_lossy().into_owned());
        match subtype {
            "gvfsd-fuse" => {
                return first.is_some_and(|folder| {
                    let backend = folder.split(':').next().unwrap_or_default();
                    GVFS_NETWORK_BACKENDS.contains(&backend)
                });
            }
            "kio-fuse" => {
                return first.is_some_and(|protocol| KIO_NETWORK_PROTOCOLS.contains(&&*protocol));
            }
            _ => {}
        }
        // `host:/path` names a remote host; a local pool such as mergerfs
        // names its branches (`1:2`, `/mnt/a:/mnt/b`) and is not one.
        // VMware's shared folders (`.host:/`) are this computer's own
        // folders, like 9P and virtiofs shares.
        let host_path = source
            .split_once(":/")
            .is_some_and(|(host, _)| !host.is_empty() && !host.contains('/') && host != ".host");
        NETWORK_FUSE_SUBTYPES.contains(&subtype) || source.starts_with("//") || host_path
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::{FilesystemFacts, FAT_MAX_FILE_BYTES};
    use std::path::Path;

    /// macOS's network filesystem clients, as `f_fstypename` names them.
    const NETWORK_TYPES: &[&str] = &["nfs", "smbfs", "afpfs", "webdav", "cifs", "ftp"];

    pub(super) fn discover(path: &Path) -> FilesystemFacts {
        let mut facts = FilesystemFacts::default();
        let Ok(stat) = rustix::fs::statfs(path) else {
            return facts;
        };
        let name: Vec<u8> = stat
            .f_fstypename
            .iter()
            .take_while(|byte| **byte != 0)
            .map(|byte| *byte as u8)
            .collect();
        let name = String::from_utf8_lossy(&name).into_owned();
        // `msdos` is macOS's FAT12/16/32 driver; exFAT is `exfat`.
        if name == "msdos" {
            facts.max_file_bytes = Some(FAT_MAX_FILE_BYTES);
        }
        facts.read_only = stat.f_flags & (libc::MNT_RDONLY as u32) != 0;
        // A network filesystem is not MNT_LOCAL and is one of macOS's
        // network clients. macFUSE disks also lack MNT_LOCAL unless mounted
        // `-o local`, so a non-local filesystem of another type stays
        // unknown (treated as local).
        facts.network =
            stat.f_flags & (libc::MNT_LOCAL as u32) == 0 && NETWORK_TYPES.contains(&name.as_str());
        facts.name = (!name.is_empty()).then_some(name);
        facts
    }
}

#[cfg(windows)]
mod platform {
    use super::{FilesystemFacts, FAT_MAX_FILE_BYTES};
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    /// `GetDriveTypeW`: the drive is a remote (network) drive.
    const DRIVE_REMOTE: u32 = 4;
    /// `GetVolumeInformationW` flags: the volume is read-only.
    const FILE_READ_ONLY_VOLUME: u32 = 0x0008_0000;
    /// Large enough for any volume path, including long verbatim ones.
    const VOLUME_PATH_UNITS: usize = 32_768;

    /// The NUL-terminated root of the volume holding `path` (`C:\`, or the
    /// folder a disk is mounted on), from `GetVolumePathNameW`, without a
    /// verbatim prefix so every form of a path gives the same root. A path
    /// longer than `MAX_PATH` is only accepted in verbatim form, so that
    /// form is asked when the plain one is refused.
    pub(super) fn volume_path_name(path: &Path) -> Option<Vec<u16>> {
        let plain = crate::platform::child_process_path(path);
        let root = query_volume_path(&plain)
            .or_else(|| verbatim_form(&plain).and_then(|long| query_volume_path(&long)))?;
        let root = crate::platform::child_process_path(Path::new(&root));
        let mut wide: Vec<u16> = root.as_os_str().encode_wide().collect();
        wide.push(0);
        Some(wide)
    }

    /// `\\?\C:\…` or `\\?\UNC\server\…` for an absolute form of `plain`.
    fn verbatim_form(plain: &Path) -> Option<std::path::PathBuf> {
        let absolute = std::path::absolute(plain).ok()?;
        let text = absolute.to_str()?;
        Some(std::path::PathBuf::from(
            if let Some(share) = text.strip_prefix(r"\\") {
                format!(r"\\?\UNC\{share}")
            } else {
                format!(r"\\?\{text}")
            },
        ))
    }

    #[allow(unsafe_code)]
    fn query_volume_path(path: &Path) -> Option<std::ffi::OsString> {
        use std::os::windows::ffi::OsStringExt;
        use windows_sys::Win32::Storage::FileSystem::GetVolumePathNameW;

        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        if wide.contains(&0) {
            return None;
        }
        wide.push(0);
        let mut root = vec![0_u16; VOLUME_PATH_UNITS];
        // SAFETY: `wide` is NUL-terminated and `root` is a writable buffer of
        // the length passed; both outlive the call.
        let found =
            unsafe { GetVolumePathNameW(wide.as_ptr(), root.as_mut_ptr(), root.len() as u32) };
        if found == 0 {
            return None;
        }
        let length = root
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(root.len());
        Some(std::ffi::OsString::from_wide(&root[..length]))
    }

    #[allow(unsafe_code)]
    pub(super) fn discover(path: &Path) -> FilesystemFacts {
        use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetVolumeInformationW};

        let mut facts = FilesystemFacts::default();
        let Some(root) = volume_path_name(path) else {
            return facts;
        };
        let mut name = [0_u16; 64];
        let mut flags = 0_u32;
        // SAFETY: `root` holds the NUL-terminated volume path just written;
        // the optional outputs are null with zero sizes, `flags` and `name`
        // are writable and sized as passed, and all outlive the call.
        let read = unsafe {
            GetVolumeInformationW(
                root.as_ptr(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut flags,
                name.as_mut_ptr(),
                name.len() as u32,
            )
        };
        if read != 0 {
            let length = name
                .iter()
                .position(|unit| *unit == 0)
                .unwrap_or(name.len());
            let name = String::from_utf16_lossy(&name[..length]);
            // "FAT", "FAT32" (exFAT reports "exFAT" and has no 4 GiB limit).
            if name.to_ascii_uppercase().starts_with("FAT") {
                facts.max_file_bytes = Some(FAT_MAX_FILE_BYTES);
            }
            facts.read_only = flags & FILE_READ_ONLY_VOLUME != 0;
            facts.name = (!name.is_empty()).then_some(name);
        }
        // SAFETY: `root` is the NUL-terminated volume path and outlives the call.
        facts.network = unsafe { GetDriveTypeW(root.as_ptr()) } == DRIVE_REMOTE;
        facts
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod platform {
    use super::FilesystemFacts;
    use std::path::Path;

    pub(super) fn discover(_path: &Path) -> FilesystemFacts {
        FilesystemFacts::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn local(_path: &Path) -> FilesystemFacts {
        FilesystemFacts::default()
    }

    fn fat(_path: &Path) -> FilesystemFacts {
        FilesystemFacts {
            name: Some("vfat".into()),
            max_file_bytes: Some(FAT_MAX_FILE_BYTES),
            ..FilesystemFacts::default()
        }
    }

    fn share(_path: &Path) -> FilesystemFacts {
        FilesystemFacts {
            name: Some("nfs4".into()),
            network: true,
            ..FilesystemFacts::default()
        }
    }

    fn read_only(_path: &Path) -> FilesystemFacts {
        FilesystemFacts {
            read_only: true,
            ..FilesystemFacts::default()
        }
    }

    fn no_symlinks(_target: &Path, _link: &Path) -> std::io::Result<()> {
        Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
    }

    fn dirs() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let volume = temp.path().join("volume");
        let library = temp.path().join("library");
        std::fs::create_dir_all(&volume).unwrap();
        std::fs::create_dir_all(&library).unwrap();
        (temp, volume, library)
    }

    fn entries(dir: &Path) -> usize {
        std::fs::read_dir(dir).unwrap().count()
    }

    /// The symbolic-link path the probe uses, or why this host cannot make
    /// one (a Windows account without Developer Mode).
    fn host_symlinks(dir: &Path) -> Result<(), std::io::Error> {
        let target = dir.join("host-target");
        std::fs::write(&target, b"x").unwrap();
        let link = dir.join("host-link");
        let made = create_file_symlink(&target, &link);
        let _ = std::fs::remove_file(&link);
        std::fs::remove_file(&target).unwrap();
        made
    }

    #[test]
    fn a_volume_is_admitted_after_a_real_link_and_leaves_nothing_behind() {
        let (_temp, volume, library) = dirs();
        let probe = FilesystemProbe {
            facts: local,
            ..FilesystemProbe::SYSTEM
        };
        match host_symlinks(&library) {
            Ok(()) => {
                assert!(admit_volume(&probe, &volume, &library, "Second drive").is_ok());
            }
            Err(error) => {
                // A host that cannot link refuses with the reason, before
                // any copy, rather than failing at the switch.
                let refusal = admit_volume(&probe, &volume, &library, "Second drive").unwrap_err();
                assert_eq!(
                    refusal.code,
                    VolumeRefusalCode::SymlinksUnavailable,
                    "{error}"
                );
            }
        }
        assert_eq!(entries(&volume), 0);
        assert_eq!(entries(&library), 0);
    }

    #[test]
    fn a_library_drive_without_symbolic_links_is_refused_with_a_reason() {
        let (_temp, volume, library) = dirs();
        let probe = FilesystemProbe {
            facts: local,
            symlink: no_symlinks,
            ..FilesystemProbe::SYSTEM
        };
        let refusal = admit_volume(&probe, &volume, &library, "Second drive").unwrap_err();
        assert_eq!(refusal.code, VolumeRefusalCode::SymlinksUnavailable);
        assert!(
            refusal.reason.contains("symbolic link"),
            "{}",
            refusal.reason
        );
        assert_eq!(entries(&volume), 0, "the probe file is removed");
        assert_eq!(entries(&library), 0);
    }

    /// A link that cannot be made because the library's drive is full or
    /// read-only says so; it is not blamed on symbolic links.
    #[test]
    fn a_full_or_read_only_library_drive_is_not_a_symlink_refusal() {
        fn full(_target: &Path, _link: &Path) -> std::io::Result<()> {
            Err(std::io::Error::from(std::io::ErrorKind::StorageFull))
        }
        fn read_only(_target: &Path, _link: &Path) -> std::io::Result<()> {
            Err(std::io::Error::from(std::io::ErrorKind::ReadOnlyFilesystem))
        }
        let (_temp, volume, library) = dirs();
        let refused = |symlink| {
            admit_volume(
                &FilesystemProbe {
                    facts: local,
                    symlink,
                    ..FilesystemProbe::SYSTEM
                },
                &volume,
                &library,
                "Drive",
            )
            .unwrap_err()
        };
        let refusal = refused(full);
        assert_eq!(refusal.code, VolumeRefusalCode::InsufficientSpace);
        assert!(
            refusal.reason.contains("library's drive is full"),
            "{}",
            refusal.reason
        );
        assert_eq!(refused(read_only).code, VolumeRefusalCode::NotWritable);
        assert_eq!(entries(&volume), 0, "the probe file is removed");
    }

    /// Linux refuses `symlink(2)` on FAT and exFAT with `EPERM`, which is a
    /// drive without symbolic links; `EACCES` is a directory Pumas may not
    /// write.
    #[cfg(unix)]
    #[test]
    fn eperm_means_no_symbolic_links_and_eacces_means_not_writable() {
        let library = Path::new("/library");
        let eperm = std::io::Error::from_raw_os_error(libc::EPERM);
        let refusal = symlink_refusal(library, "Drive", &eperm);
        assert_eq!(refusal.code, VolumeRefusalCode::SymlinksUnavailable);
        assert!(library_drive_failure(library, &eperm).is_none());
        let eacces = std::io::Error::from_raw_os_error(libc::EACCES);
        assert_eq!(
            symlink_refusal(library, "Drive", &eacces).code,
            VolumeRefusalCode::NotWritable
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_access_denied_on_the_probe_link_is_not_writable() {
        let error = std::io::Error::from_raw_os_error(ERROR_ACCESS_DENIED);
        let refusal = symlink_refusal(Path::new(r"C:\library"), "Second drive", &error);
        assert_eq!(refusal.code, VolumeRefusalCode::NotWritable);
        assert!(
            refusal.reason.contains("cannot be written"),
            "{}",
            refusal.reason
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_without_developer_mode_names_what_to_turn_on() {
        let error = std::io::Error::from_raw_os_error(ERROR_PRIVILEGE_NOT_HELD);
        let refusal = symlink_refusal(Path::new(r"C:\library"), "Second drive", &error);
        assert_eq!(refusal.code, VolumeRefusalCode::SymlinksUnavailable);
        assert!(
            refusal.reason.contains("Developer Mode"),
            "{}",
            refusal.reason
        );
    }

    #[test]
    fn network_and_read_only_volumes_are_refused_before_any_write() {
        let (_temp, volume, library) = dirs();
        let network = FilesystemProbe {
            facts: share,
            ..FilesystemProbe::SYSTEM
        };
        let refusal = admit_volume(&network, &volume, &library, "NAS").unwrap_err();
        assert_eq!(refusal.code, VolumeRefusalCode::NetworkFilesystem);
        assert!(refusal.reason.contains("nfs4"), "{}", refusal.reason);

        let frozen = FilesystemProbe {
            facts: read_only,
            ..FilesystemProbe::SYSTEM
        };
        let refusal = admit_volume(&frozen, &volume, &library, "Old drive").unwrap_err();
        assert_eq!(refusal.code, VolumeRefusalCode::NotWritable);
        assert_eq!(
            admit_writes(&frozen, &volume, "Old drive")
                .unwrap_err()
                .code,
            VolumeRefusalCode::NotWritable
        );
        assert_eq!(entries(&volume), 0);
        assert_eq!(entries(&library), 0);
    }

    #[test]
    fn a_volume_that_cannot_be_written_is_not_writable_not_an_io_error() {
        let (_temp, volume, library) = dirs();
        let probe = FilesystemProbe {
            facts: local,
            ..FilesystemProbe::SYSTEM
        };
        // A directory that is gone behaves as a drive that stopped
        // accepting writes: the probe file cannot be created.
        let gone = volume.join("gone");
        let refusal = admit_volume(&probe, &gone, &library, "Second drive").unwrap_err();
        assert_eq!(refusal.code, VolumeRefusalCode::NotWritable);
        assert!(
            refusal.reason.contains("Nothing was copied"),
            "{}",
            refusal.reason
        );
        assert_eq!(
            admit_writes(&probe, &gone, "Second drive")
                .unwrap_err()
                .code,
            VolumeRefusalCode::NotWritable
        );
    }

    /// A real directory Pumas may not write (mode 0555) is `not_writable`
    /// at registration and at a move's start, and nothing is left in it.
    #[cfg(unix)]
    #[test]
    fn a_directory_without_write_permission_is_not_writable() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let (_temp, volume, library) = dirs();
        if std::fs::metadata(&volume).unwrap().uid() == 0 {
            eprintln!("skipped: root writes into any directory");
            return;
        }
        let probe = FilesystemProbe {
            facts: local,
            ..FilesystemProbe::SYSTEM
        };
        std::fs::set_permissions(&volume, std::fs::Permissions::from_mode(0o555)).unwrap();
        let refusal = admit_volume(&probe, &volume, &library, "Second drive").unwrap_err();
        let moved_home = admit_writes(&probe, &volume, "Second drive").unwrap_err();
        std::fs::set_permissions(&volume, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            refusal.code,
            VolumeRefusalCode::NotWritable,
            "{}",
            refusal.reason
        );
        assert_eq!(moved_home.code, VolumeRefusalCode::NotWritable);
        assert_eq!(entries(&volume), 0);
        assert_eq!(entries(&library), 0);
    }

    #[test]
    fn files_over_the_volume_limit_are_named() {
        let facts = fat(Path::new("/"));
        let big = PathBuf::from("model-00001.gguf");
        let small = PathBuf::from("model-00002.gguf");
        let refusal = files_too_large(
            &facts,
            [
                (big.as_path(), FAT_MAX_FILE_BYTES + 1),
                (small.as_path(), FAT_MAX_FILE_BYTES),
            ],
            "USB stick",
        )
        .unwrap();
        assert_eq!(refusal.code, VolumeRefusalCode::FileTooLargeForVolume);
        assert!(
            refusal.reason.contains("model-00001.gguf"),
            "{}",
            refusal.reason
        );
        assert!(
            !refusal.reason.contains("model-00002.gguf"),
            "{}",
            refusal.reason
        );
        assert!(refusal.reason.contains("vfat"), "{}", refusal.reason);

        assert!(files_too_large(&facts, [(small.as_path(), 10)], "USB stick").is_none());
        // No known limit never refuses.
        assert!(files_too_large(
            &FilesystemFacts::default(),
            [(big.as_path(), u64::MAX)],
            "Second drive"
        )
        .is_none());
    }

    #[test]
    fn write_failures_map_to_reasoned_codes() {
        use std::io::{Error, ErrorKind};
        assert_eq!(
            write_failure_code(&Error::from(ErrorKind::ReadOnlyFilesystem)),
            Some(VolumeRefusalCode::NotWritable)
        );
        assert_eq!(
            write_failure_code(&Error::from(ErrorKind::StorageFull)),
            Some(VolumeRefusalCode::InsufficientSpace)
        );
        assert_eq!(
            write_failure_code(&Error::from(ErrorKind::FileTooLarge)),
            Some(VolumeRefusalCode::FileTooLargeForVolume)
        );
        assert_eq!(write_failure_code(&Error::from(ErrorKind::Other)), None);
    }

    /// A file nobody holds can be replaced; on Windows one held open
    /// without delete sharing cannot, and the reason says it is in use.
    #[test]
    fn files_held_open_elsewhere_are_found_before_a_switch() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("model.gguf");
        std::fs::write(&file, b"weights").unwrap();
        replaceable(&file).unwrap();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // Read and write sharing only, as C runtimes open files.
            let held = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0x1 | 0x2)
                .open(&file)
                .unwrap();
            let error = replaceable(&file).unwrap_err();
            assert!(in_use_hint(&error).is_some(), "{error}");
            drop(held);
            replaceable(&file).unwrap();
        }
        assert!(in_use_hint(&std::io::Error::from(std::io::ErrorKind::Other)).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn windows_volume_roots_name_the_drive_or_mount_folder() {
        let temp = tempfile::tempdir().unwrap();
        let root = windows_volume_root(temp.path()).unwrap();
        assert!(root.ends_with('\\'), "{root}");
        assert!(!root.starts_with(r"\\?\"), "{root}");
        assert_eq!(
            windows_volume_root(&temp.path().join("not-yet")),
            Some(root.clone())
        );
        // A path past MAX_PATH, plain or verbatim, still finds its volume.
        let long = temp.path().join("d".repeat(120)).join("e".repeat(120));
        std::fs::create_dir_all(&long).unwrap();
        assert_eq!(windows_volume_root(&long), Some(root.clone()));
        let verbatim = std::path::PathBuf::from(format!(r"\\?\{}", long.display()));
        assert_eq!(windows_volume_root(&verbatim), Some(root));
    }

    #[test]
    fn native_libraries_are_recognised_by_name() {
        for name in [
            "libcustom_ops.so",
            "custom_ops.dll",
            "libops.dylib",
            "ext.cp312-win_amd64.pyd",
            "libonnxruntime.so.1",
            "libops.so.1.20.0",
            "LIBOPS.SO",
        ] {
            assert!(is_native_library(name), "{name}");
        }
        for name in [
            "model.onnx",
            "model.onnx_data",
            "weights.bin",
            "notes.so.txt",
            ".so.1",
            "a.so.",
        ] {
            assert!(!is_native_library(name), "{name}");
        }
    }

    #[test]
    fn hard_links_are_counted_on_every_platform() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("model.gguf");
        std::fs::write(&file, b"weights").unwrap();
        let count = |path: &Path| hard_link_count(path, &std::fs::metadata(path).unwrap()).unwrap();
        assert_eq!(count(&file), 1);
        std::fs::hard_link(&file, temp.path().join("app-link.gguf")).unwrap();
        assert_eq!(count(&file), 2);
    }

    #[test]
    fn the_library_filesystem_facts_are_readable() {
        // Whatever this host's temp filesystem is, it is local and writable.
        let temp = tempfile::tempdir().unwrap();
        let facts = discover_facts(temp.path());
        assert!(!facts.network, "{facts:?}");
        assert!(!facts.read_only, "{facts:?}");
        // Discovery read the filesystem, rather than falling back to
        // unknown facts (which would also be local and writable).
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        assert!(
            facts.name.as_deref().is_some_and(|name| !name.is_empty()),
            "{facts:?}"
        );
        #[cfg(windows)]
        assert!(windows_volume_root(temp.path()).is_some());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn fuse_mounts_are_network_only_when_they_reach_a_host() {
        assert!(platform::remote_fuse(
            "fuse.sshfs",
            "me@host:/srv",
            Path::new("")
        ));
        // rclone sources name a remote the user configured, not a host, and
        // can be local storage: never refused on that guess.
        assert!(!platform::remote_fuse(
            "fuse.rclone",
            "crypt:",
            Path::new("")
        ));
        assert!(!platform::remote_fuse(
            "fuse.rclone",
            "crypt:/",
            Path::new("")
        ));
        assert!(!platform::remote_fuse(
            "fuse.rclone",
            "pool:/models",
            Path::new("")
        ));
        // gvfs and kio-fuse name each share's backend in its folder.
        let gvfs = |folder: &str| {
            platform::remote_fuse("fuse.gvfsd-fuse", "gvfsd-fuse", Path::new(folder))
        };
        assert!(gvfs("smb-share:server=nas,share=models/llm"));
        assert!(gvfs("sftp:host=box,user=me"));
        assert!(gvfs("davs:host=cloud,ssl=true"));
        assert!(!gvfs("mtp:host=Phone_1234/Internal"));
        assert!(!gvfs("gphoto2:host=Camera"));
        assert!(!gvfs(""), "the gvfs mount point itself holds no share");
        let kio =
            |folder: &str| platform::remote_fuse("fuse.kio-fuse", "kio-fuse", Path::new(folder));
        assert!(kio("smb/nas/models"));
        assert!(kio("sftp/me@box/srv"));
        assert!(!kio("mtp/Phone"));
        assert!(platform::remote_fuse("fuse.s3fs", "s3fs", Path::new("")));
        assert!(!platform::remote_fuse(
            "fuseblk",
            "/dev/sdb1",
            Path::new("")
        ));
        assert!(!platform::remote_fuse(
            "fuse.exfat",
            "/dev/sdc1",
            Path::new("")
        ));
        // A mergerfs pool of local drives names its branches.
        assert!(!platform::remote_fuse(
            "fuse.mergerfs",
            "1:2",
            Path::new("")
        ));
        assert!(!platform::remote_fuse(
            "fuse.mergerfs",
            "/mnt/a:/mnt/b",
            Path::new("")
        ));
        // VMware shares the host's own folders.
        assert!(!platform::remote_fuse(
            "fuse.vmhgfs-fuse",
            ".host:/",
            Path::new("")
        ));
    }
}
