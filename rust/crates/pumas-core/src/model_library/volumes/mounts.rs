//! The computer's mounted filesystems, and which of them Pumas may look at
//! for library drives (ADR 0019 §7).
//!
//! The list is read from the operating system's own records, never by asking
//! a filesystem: a network share whose server is gone, or an automount point,
//! must not be touched to find out what it is. Only a filesystem the
//! operating system says is on a disk of this computer is looked at. One
//! Pumas cannot tell about is left alone.

use std::path::{Path, PathBuf};

/// What Pumas may do with a mount.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum MountKind {
    /// A filesystem on a disk of this computer.
    Drive,
    /// Holds no library, but paths may lead through it (`/run` in
    /// `/run/media/me/Drive`). Windows lists no such mounts.
    #[cfg_attr(windows, allow(dead_code))]
    PassThrough,
    /// A network filesystem, an automount point, or a filesystem Pumas
    /// cannot tell about: neither it nor anything below it is touched.
    Untouchable,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Mount {
    pub point: PathBuf,
    pub kind: MountKind,
    /// The operating system's name for this mount. A drive that was away and
    /// came back is another mount where the system tells them apart.
    pub token: String,
}

/// Every mount of this computer, as one reading of the system's list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct MountList(Vec<Mount>);

impl MountList {
    pub(crate) fn new(mounts: Vec<Mount>) -> Self {
        Self(mounts)
    }

    /// The mounts Pumas looks at: drives with nothing untouchable at the
    /// same path or above it, because opening a path walks through every
    /// mount above it.
    pub(crate) fn drives(&self) -> Vec<Mount> {
        let mut drives: Vec<Mount> = self
            .0
            .iter()
            .filter(|mount| mount.kind == MountKind::Drive && self.reachable(&mount.point))
            .cloned()
            .collect();
        drives.sort();
        // Mounts stacked on one path are one place to look, and so is one
        // mount with several paths (Windows).
        let mut seen = std::collections::HashSet::new();
        drives.dedup_by(|later, earlier| later.point == earlier.point);
        drives.retain(|drive| seen.insert(drive.token.clone()));
        drives
    }

    /// `path` as [`Self::drives`] reaches it, when its drive has several
    /// paths.
    pub(crate) fn as_searched(&self, path: &Path) -> PathBuf {
        self.drive_holding(path)
            .and_then(|(mount, relative)| {
                let drive = self
                    .drives()
                    .into_iter()
                    .find(|drive| drive.token == mount.token)?;
                (drive.point != mount.point).then(|| drive.point.join(relative))
            })
            .unwrap_or_else(|| path.to_path_buf())
    }

    /// Every filesystem on a disk of this computer, wherever it is mounted.
    /// The system lists one only while it is mounted, so asking what it is
    /// waits for no server and starts no automount.
    pub(crate) fn disks(&self) -> impl Iterator<Item = &Mount> {
        self.0.iter().filter(|mount| mount.kind == MountKind::Drive)
    }

    fn reachable(&self, path: &Path) -> bool {
        !self
            .0
            .iter()
            .any(|mount| mount.kind == MountKind::Untouchable && path.starts_with(&mount.point))
    }

    pub(crate) fn is_mount_point(&self, path: &Path) -> bool {
        self.0.iter().any(|mount| mount.point == path)
    }

    /// The drive holding `path` and where `path` lies on it, or `None` when
    /// it is on anything else. `path` is canonical.
    pub(crate) fn drive_of(&self, path: &Path) -> Option<(Mount, PathBuf)> {
        #[cfg(target_os = "macos")]
        if let Some(found) = self.drive_behind_firmlink(path) {
            return Some(found);
        }
        self.drive_holding(path)
    }

    /// macOS shows the folders of its data volume (`/Users`, `/private`) at
    /// the top of the system volume. A path there is on the data volume,
    /// whose own mount point is elsewhere (`/System/Volumes/Data`).
    #[cfg(target_os = "macos")]
    fn drive_behind_firmlink(&self, path: &Path) -> Option<(Mount, PathBuf)> {
        use std::os::unix::fs::MetadataExt;
        let point = platform::mount_point_of(path)?;
        if path.starts_with(&point) {
            return None;
        }
        let mount = self.drives().into_iter().find(|m| m.point == point)?;
        let relative = path.strip_prefix("/").ok()?.to_path_buf();
        let same = |left: &Path, right: &Path| -> std::io::Result<bool> {
            let (left, right) = (std::fs::metadata(left)?, std::fs::metadata(right)?);
            Ok((left.dev(), left.ino()) == (right.dev(), right.ino()))
        };
        same(&point.join(&relative), path)
            .unwrap_or(false)
            .then_some((mount, relative))
    }

    fn drive_holding(&self, path: &Path) -> Option<(Mount, PathBuf)> {
        let (mount, relative) = self
            .0
            .iter()
            .filter_map(|mount| Some((mount, inside(path, &mount.point)?)))
            .min_by_key(|(_, relative)| relative.components().count())?;
        (mount.kind == MountKind::Drive && self.reachable(&mount.point))
            .then(|| (mount.clone(), relative))
    }
}

/// `path` relative to `point`, when it is at or below it.
#[cfg(not(windows))]
fn inside(path: &Path, point: &Path) -> Option<PathBuf> {
    path.strip_prefix(point).ok().map(Path::to_path_buf)
}

/// Windows names one folder in several ways (`\\?\C:\x`, `c:\X`), so the
/// verbatim prefix is dropped and case is ignored.
#[cfg(windows)]
fn inside(path: &Path, point: &Path) -> Option<PathBuf> {
    let path = crate::platform::child_process_path(path);
    let point = crate::platform::child_process_path(point);
    let mut rest = path.components();
    for expected in point.components() {
        let found = rest.next()?;
        if found.as_os_str().to_string_lossy().to_lowercase()
            != expected.as_os_str().to_string_lossy().to_lowercase()
        {
            return None;
        }
    }
    Some(rest.as_path().to_path_buf())
}

/// Where the mount list comes from.
#[derive(Debug, Clone)]
pub enum MountSource {
    /// This computer's own list.
    System,
    /// Only these folders, each standing for a drive while it exists. For
    /// tests and trials: nothing else on the computer is looked at.
    Folders(Vec<PathBuf>),
    #[cfg(test)]
    #[allow(private_interfaces)]
    Listed(std::sync::Arc<std::sync::Mutex<Vec<Mount>>>),
}

impl MountSource {
    pub(crate) fn list(&self) -> std::io::Result<MountList> {
        match self {
            Self::System => platform::list().map(MountList::new),
            Self::Folders(folders) => Ok(MountList::new(
                folders
                    .iter()
                    .filter_map(|folder| {
                        let point = folder.canonicalize().ok()?;
                        point.is_dir().then(|| Mount {
                            token: point.display().to_string(),
                            point,
                            kind: MountKind::Drive,
                        })
                    })
                    .collect(),
            )),
            #[cfg(test)]
            Self::Listed(mounts) => Ok(MountList::new(mounts.lock().unwrap().clone())),
        }
    }
}

#[cfg(any(target_os = "linux", test))]
mod linux {
    use super::{Mount, MountKind};
    use std::collections::HashMap;

    /// Filesystems without a disk of their own that paths to a drive lead
    /// through: memory filesystems (`/run`) and a container's root.
    const PASS_THROUGH: &[&str] = &["tmpfs", "ramfs", "devtmpfs", "rootfs", "overlay", "aufs"];
    /// ZFS manages its own disks, so the kernel lists it as having none.
    const OWN_DISKS: &[&str] = &["zfs"];

    /// Which filesystem types the kernel says are kept on a block device,
    /// from `/proc/filesystems` (`nodev` marks those that are not).
    pub(super) fn on_disk_types(text: &str) -> HashMap<&str, bool> {
        text.lines()
            .filter_map(|line| {
                let (flag, name) = line.split_once('\t')?;
                Some((name.trim(), flag.trim() != "nodev"))
            })
            .collect()
    }

    /// The names in `mountinfo` are bytes, not always valid Unicode.
    pub(super) fn parse(mountinfo: &[u8], filesystems: &str) -> Vec<Mount> {
        use super::super::registry::unescape_mountinfo;
        let types = on_disk_types(filesystems);
        mountinfo
            .split(|byte| *byte == b'\n')
            .filter_map(|line| {
                let mut fields = line.split(|byte| *byte == b' ');
                let id = String::from_utf8_lossy(fields.next()?);
                let point = unescape_mountinfo(fields.nth(3)?).into();
                let mut after = fields.skip_while(|field| *field != b"-").skip(1);
                let fstype = unescape_mountinfo(after.next()?);
                let fstype = fstype.to_string_lossy();
                let source = String::from_utf8_lossy(after.next().unwrap_or_default());
                Some(Mount {
                    kind: kind(&fstype, &types),
                    token: format!("{id} {fstype} {source}"),
                    point,
                })
            })
            .collect()
    }

    /// A FUSE filesystem is `fuse.<subtype>` and has no block device, except
    /// those on one (`fuseblk`, such as NTFS-3G).
    fn kind(fstype: &str, types: &HashMap<&str, bool>) -> MountKind {
        let family = fstype.split('.').next().unwrap_or(fstype);
        if OWN_DISKS.contains(&family) || types.get(family) == Some(&true) {
            MountKind::Drive
        } else if PASS_THROUGH.contains(&family) {
            MountKind::PassThrough
        } else {
            MountKind::Untouchable
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    pub(super) fn list() -> std::io::Result<Vec<super::Mount>> {
        Ok(super::linux::parse(
            &std::fs::read("/proc/self/mountinfo")?,
            &std::fs::read_to_string("/proc/filesystems")?,
        ))
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::{Mount, MountKind};
    use std::ffi::{CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;

    #[allow(unsafe_code)]
    pub(super) fn list() -> std::io::Result<Vec<Mount>> {
        // `MNT_NOWAIT` answers from the kernel's records without asking any
        // filesystem, so a server that is gone cannot hang it.
        // SAFETY: a null buffer of size 0 asks only for the count.
        let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
        let count = usize::try_from(count).map_err(|_| std::io::Error::last_os_error())?;
        // Room for mounts made between the two calls.
        let mut mounts: Vec<libc::statfs> = Vec::with_capacity(count + 16);
        let bytes = mounts.capacity() * std::mem::size_of::<libc::statfs>();
        let bytes = libc::c_int::try_from(bytes).map_err(std::io::Error::other)?;
        // SAFETY: the buffer is writable and `bytes` long, and outlives the call.
        let found = unsafe { libc::getfsstat(mounts.as_mut_ptr(), bytes, libc::MNT_NOWAIT) };
        let found = usize::try_from(found).map_err(|_| std::io::Error::last_os_error())?;
        // SAFETY: the kernel initialised `found` entries, at most the capacity.
        unsafe { mounts.set_len(found.min(mounts.capacity())) };
        Ok(mounts.iter().map(mount).collect())
    }

    fn mount(entry: &libc::statfs) -> Mount {
        let fstype = text(&entry.f_fstypename);
        let flags = entry.f_flags;
        let has = |flag: libc::c_int| flags & (flag as u32) != 0;
        let kind = if fstype.to_bytes() == b"devfs" {
            MountKind::PassThrough
        } else if fstype.to_bytes() != b"autofs"
            && has(libc::MNT_LOCAL)
            && !has(libc::MNT_AUTOMOUNTED)
        {
            MountKind::Drive
        } else {
            MountKind::Untouchable
        };
        Mount {
            point: OsStr::from_bytes(text(&entry.f_mntonname).to_bytes()).into(),
            kind,
            token: format!(
                "{} {}",
                fstype.to_string_lossy(),
                text(&entry.f_mntfromname).to_string_lossy()
            ),
        }
    }

    /// Where the filesystem holding `path` is mounted.
    pub(super) fn mount_point_of(path: &std::path::Path) -> Option<std::path::PathBuf> {
        let stat = rustix::fs::statfs(path).ok()?;
        Some(OsStr::from_bytes(text(&stat.f_mntonname).to_bytes()).into())
    }

    /// The kernel terminates these fixed-size names with a NUL.
    #[allow(unsafe_code)]
    fn text(name: &[libc::c_char]) -> &CStr {
        // SAFETY: `c_char` and `u8` have one layout; the length is the slice's.
        let bytes = unsafe { std::slice::from_raw_parts(name.as_ptr().cast::<u8>(), name.len()) };
        CStr::from_bytes_until_nul(bytes).unwrap_or_default()
    }
}

#[cfg(windows)]
mod platform {
    use super::{Mount, MountKind};
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::{
        GetLastError, ERROR_MORE_DATA, ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, GetDriveTypeW,
        GetVolumePathNamesForVolumeNameW,
    };

    /// `\\?\Volume{GUID}\` and its terminator fit in 50 units; the API asks
    /// for a buffer of at least that.
    const VOLUME_NAME_UNITS: usize = 260;
    /// `GetDriveTypeW` answers.
    const DRIVE_UNKNOWN: u32 = 0;
    const DRIVE_NO_ROOT_DIR: u32 = 1;
    const DRIVE_REMOTE: u32 = 4;

    /// The volumes of this computer's own disks, at every letter and folder
    /// they are mounted on. The volume manager lists no network drive, so
    /// none is ever asked about.
    #[allow(unsafe_code)]
    pub(super) fn list() -> std::io::Result<Vec<Mount>> {
        let mut name = [0_u16; VOLUME_NAME_UNITS];
        // SAFETY: `name` is writable and of the length passed.
        let find = unsafe { FindFirstVolumeW(name.as_mut_ptr(), name.len() as u32) };
        if find == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        let mut mounts = Vec::new();
        let result = loop {
            mounts.extend(mounts_of(&name));
            // SAFETY: `find` is the open search and `name` as above.
            if unsafe { FindNextVolumeW(find, name.as_mut_ptr(), name.len() as u32) } == 0 {
                // SAFETY: reads this thread's error code.
                let code = unsafe { GetLastError() };
                break if code == ERROR_NO_MORE_FILES {
                    Ok(mounts)
                } else {
                    Err(std::io::Error::from_raw_os_error(code as i32))
                };
            }
        };
        // SAFETY: closes the search opened above, once.
        unsafe { FindVolumeClose(find) };
        result
    }

    /// Each path the volume `name` (NUL-terminated) is mounted on.
    #[allow(unsafe_code)]
    fn mounts_of(name: &[u16]) -> Vec<Mount> {
        // SAFETY: `name` is NUL-terminated and outlives the call.
        let kind = match unsafe { GetDriveTypeW(name.as_ptr()) } {
            DRIVE_UNKNOWN | DRIVE_NO_ROOT_DIR | DRIVE_REMOTE => MountKind::Untouchable,
            _ => MountKind::Drive,
        };
        let token = string(name).to_string_lossy().into_owned();
        let mut paths = vec![0_u16; VOLUME_NAME_UNITS];
        loop {
            let mut needed = 0_u32;
            // SAFETY: `name` is NUL-terminated, `paths` is writable and of the
            // length passed, and `needed` is writable.
            let read = unsafe {
                GetVolumePathNamesForVolumeNameW(
                    name.as_ptr(),
                    paths.as_mut_ptr(),
                    paths.len() as u32,
                    &mut needed,
                )
            };
            if read != 0 {
                break;
            }
            // SAFETY: reads this thread's error code.
            let grow = unsafe { GetLastError() } == ERROR_MORE_DATA;
            if !grow || needed as usize <= paths.len() {
                return Vec::new();
            }
            paths.resize(needed as usize, 0);
        }
        // A list of NUL-terminated paths, ended by an empty one.
        paths
            .split(|unit| *unit == 0)
            .take_while(|path| !path.is_empty())
            .map(|path| Mount {
                point: OsString::from_wide(path).into(),
                kind,
                token: token.clone(),
            })
            .collect()
    }

    fn string(units: &[u16]) -> OsString {
        let length = units
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(units.len());
        OsString::from_wide(&units[..length])
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod platform {
    pub(super) fn list() -> std::io::Result<Vec<super::Mount>> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILESYSTEMS: &str = "nodev\tsysfs\nnodev\ttmpfs\nnodev\tautofs\nnodev\tnfs4\n\
        nodev\tcifs\nnodev\tfuse\nnodev\tzfs\nnodev\toverlay\n\text4\n\tvfat\n\tfuseblk\n\tbtrfs\n";

    fn mounts(lines: &[&str]) -> MountList {
        MountList::new(linux::parse(lines.join("\n").as_bytes(), FILESYSTEMS))
    }

    fn points(list: &MountList) -> Vec<String> {
        list.drives()
            .iter()
            .map(|mount| mount.point.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn only_filesystems_on_this_computers_disks_are_looked_at() {
        let list = mounts(&[
            "28 34 0:25 / /sys rw shared:7 - sysfs sysfs rw",
            "32 34 0:28 / /run rw shared:5 - tmpfs tmpfs rw",
            "34 2 259:8 / / rw shared:1 - ext4 /dev/nvme1n1p5 rw",
            "49 32 8:1 / /run/media/me/Second\\040Drive rw - ext4 /dev/sda1 rw",
            "96 34 259:2 / /media/me/Windows rw - fuseblk /dev/nvme0n1p2 rw",
            "97 34 0:70 / /tank rw - zfs tank rw",
            "98 34 0:71 / /mnt/nas rw - nfs4 nas:/models rw",
            "99 34 0:72 / /mnt/share rw - cifs //nas/models rw",
            "100 32 0:67 / /run/user/1000/gvfs rw - fuse.gvfsd-fuse gvfsd-fuse rw",
            "101 34 0:73 / /mnt/ssh rw - fuse.sshfs me@nas:/models rw",
            "102 34 0:74 / /mnt/odd rw - unheardof something rw",
        ]);
        assert_eq!(
            points(&list),
            [
                "/",
                "/media/me/Windows",
                "/run/media/me/Second Drive",
                "/tank"
            ]
        );
    }

    /// One such name must not hide the others, nor turn a share into a
    /// folder of the drive above it.
    #[cfg(unix)]
    #[test]
    fn names_that_are_not_unicode_are_kept_as_they_are() {
        use std::os::unix::ffi::OsStrExt;
        let mut text =
            b"34 2 259:8 / / rw - ext4 /dev/sda1 rw\n98 34 0:71 / /mnt/n\xe9 rw - nfs4 nas:/ rw\n"
                .to_vec();
        text.extend_from_slice(b"41 34 8:17 / /mnt/usb rw - ext4 /dev/sdb1 rw");
        let list = MountList::new(linux::parse(&text, FILESYSTEMS));
        assert_eq!(points(&list), ["/", "/mnt/usb"]);
        let share = Path::new(std::ffi::OsStr::from_bytes(b"/mnt/n\xe9"));
        assert!(list.is_mount_point(share));
        assert_eq!(list.drive_of(&share.join("models")), None);
    }

    /// Windows can show one volume at a letter and in a folder.
    #[test]
    fn a_drive_with_two_paths_is_looked_at_once() {
        let at = |point: &str, token: &str| Mount {
            point: point.into(),
            kind: MountKind::Drive,
            token: token.into(),
        };
        let list = MountList::new(vec![
            at("/", "one"),
            at("/z", "two"),
            at("/folder/drive", "two"),
        ]);
        assert_eq!(points(&list), ["/", "/folder/drive"]);
        assert_eq!(
            list.as_searched(Path::new("/z/models")),
            Path::new("/folder/drive/models")
        );
        for same in ["/folder/drive/models", "/home/models"] {
            assert_eq!(list.as_searched(Path::new(same)), Path::new(same));
        }
    }

    #[test]
    fn nothing_at_or_below_an_automount_point_or_a_share_is_looked_at() {
        let list = mounts(&[
            "34 2 259:8 / / rw - ext4 /dev/sda1 rw",
            "40 34 0:40 / /mnt/auto rw - autofs systemd-1 rw",
            "41 40 8:17 / /mnt/auto rw - ext4 /dev/sdb1 rw",
            "42 34 0:41 / /net rw - nfs4 nas:/ rw",
            "43 42 8:33 / /net/local rw - ext4 /dev/sdc1 rw",
        ]);
        assert_eq!(points(&list), ["/"]);
        // A child folder that is a mount point is known by name alone.
        assert!(list.is_mount_point(Path::new("/net")));
        assert!(list.drive_holding(Path::new("/net/local/lib")).is_none());
        assert!(list.drive_holding(Path::new("/mnt/auto/lib")).is_none());
    }

    #[test]
    fn a_path_is_on_the_innermost_drive_holding_it() {
        let list = mounts(&[
            "34 2 259:8 / / rw - ext4 /dev/sda1 rw",
            "49 34 8:1 / /media/me/Drive rw - ext4 /dev/sdb1 rw",
            "50 34 0:41 / /mnt/nas rw - nfs4 nas:/ rw",
        ]);
        let (mount, relative) = list
            .drive_holding(Path::new("/media/me/Drive/pumas/models"))
            .unwrap();
        assert_eq!(mount.point, Path::new("/media/me/Drive"));
        assert_eq!(relative, Path::new("pumas/models"));
        let (mount, relative) = list
            .drive_holding(Path::new("/media/me/Drive2/lib"))
            .unwrap();
        assert_eq!(mount.point, Path::new("/"));
        assert_eq!(relative, Path::new("media/me/Drive2/lib"));
        assert!(list.drive_holding(Path::new("/mnt/nas/lib")).is_none());
    }

    #[test]
    fn a_drive_that_was_away_and_came_back_is_another_mount() {
        let before = mounts(&["49 34 8:1 / /media/me/Drive rw - ext4 /dev/sdb1 rw"]);
        let after = mounts(&["63 34 8:1 / /media/me/Drive rw - ext4 /dev/sdb1 rw"]);
        assert_ne!(before.drives(), after.drives());
    }

    /// CI's real mount list on each platform; off by default so that a local
    /// run never reads the developer's. Reads the list only, no drive.
    #[test]
    fn the_systems_own_list_holds_the_drive_of_the_test_folder() {
        if std::env::var_os("CI").is_none() {
            eprintln!("skipped: reads the real mount list, so it runs in CI only");
            return;
        }
        let list = MountSource::System.list().unwrap();
        let here = tempfile::tempdir().unwrap();
        let here = here.path().canonicalize().unwrap();
        eprintln!("{list:#?}");
        let (mount, relative) = list
            .drive_of(&here)
            .expect("the temporary folder is on a drive");
        assert!(mount.point.join(relative).is_dir());
    }
}
