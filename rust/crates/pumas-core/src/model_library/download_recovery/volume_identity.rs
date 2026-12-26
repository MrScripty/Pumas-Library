//! A volume identity that survives reboots.
//!
//! Persisted custody (copied-import receipts, download admissions) records
//! which volume a file lives on. A Unix device number is not stable across
//! boots: block devices are numbered in probe order, so a library on one of
//! two NVMe drives moved from 259:6 to 259:8 after a reboot, and every receipt
//! written before it stopped matching.
//!
//! On Linux the volume is the filesystem UUID, found through the udev
//! `/dev/disk/by-uuid` links whose block device carries the file's device
//! number. On macOS it is the volume UUID the filesystem reports. Stable
//! volumes have [`STABLE_VOLUME`] set, which raw device numbers never use. A
//! filesystem without a UUID (tmpfs, overlay, multi-device btrfs) keeps its
//! device number, which was the behaviour before.
//!
//! Records written before this change hold raw device numbers; reading one
//! translates it through the same lookup, so records written during the
//! current boot keep matching after an upgrade.

#[cfg(unix)]
use std::collections::HashMap;
#[cfg(unix)]
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::{Mutex, OnceLock};

/// Set on every UUID-derived volume; Linux device numbers stay far below it.
pub(crate) const STABLE_VOLUME: u64 = 1 << 63;

/// The UUID naming a device's filesystem, and the path that proved it: the
/// udev link on Linux, the mount point on macOS.
#[cfg(unix)]
struct FilesystemName {
    uuid: String,
    proof: PathBuf,
}

/// What this process last knew about a device number.
#[cfg(unix)]
#[derive(Clone)]
struct KnownVolume {
    volume: u64,
    /// `None` when the filesystem had no UUID.
    proof: Option<PathBuf>,
}

/// Only Unix device numbers need a stable volume; Windows volume serial
/// numbers are already stable.
///
/// The stable volume for a device number, or the device number itself when
/// its filesystem has no UUID to name it by.
///
/// The answer is kept, because files are identified often. A name is checked
/// each time: a drive that is pulled out frees its device number for the next
/// one, which must not be taken for the first. A filesystem that had no name
/// is not asked again.
#[cfg(unix)]
pub(crate) fn stable_volume(device: u64) -> u64 {
    volume_of(device, true)
}

/// [`stable_volume`] of a number that was recorded, which no drive may have
/// now: that is not remembered, so a drive that gets it later has its name.
#[cfg(unix)]
pub(crate) fn recorded_volume(device: u64) -> u64 {
    volume_of(device, false)
}

#[cfg(unix)]
fn volume_of(device: u64, in_use: bool) -> u64 {
    if device & STABLE_VOLUME != 0 {
        return device;
    }
    static CACHE: OnceLock<KnownVolumes> = OnceLock::new();
    checked_volume(
        CACHE.get_or_init(Default::default),
        device,
        in_use,
        uuid_at,
        filesystem_name,
    )
}

#[cfg(unix)]
type KnownVolumes = Mutex<HashMap<u64, KnownVolume>>;

/// The volume of a device number, with `uuid_at` and `filesystem_name` to ask
/// the system. That it has no name is only remembered of one `in_use`.
#[cfg(unix)]
fn checked_volume(
    cache: &KnownVolumes,
    device: u64,
    in_use: bool,
    uuid_at: impl Fn(&Path, u64) -> Option<String>,
    filesystem_name: impl Fn(u64) -> Option<FilesystemName>,
) -> u64 {
    let known = cache
        .lock()
        .ok()
        .and_then(|cache| cache.get(&device).cloned());
    let found = match &known {
        Some(KnownVolume {
            volume,
            proof: Some(proof),
        }) if uuid_at(proof, device).is_some_and(|uuid| volume_from_uuid(&uuid) == *volume) => {
            return *volume;
        }
        Some(KnownVolume {
            volume,
            proof: None,
        }) => return *volume,
        _ => filesystem_name(device),
    };
    let now = match (found, known) {
        (Some(name), _) => KnownVolume {
            volume: volume_from_uuid(&name.uuid),
            proof: Some(name.proof),
        },
        // Files still held open on the drive that had the number keep their
        // identity. A new drive without a UUID cannot be told from it.
        (None, Some(known)) => return known.volume,
        (None, None) if !in_use => return device,
        (None, None) => KnownVolume {
            volume: device,
            proof: None,
        },
    };
    let volume = now.volume;
    if let Ok(mut cache) = cache.lock() {
        cache.insert(device, now);
    }
    volume
}

/// The stable volume of a device as it is now, or `None` when its filesystem
/// has no UUID. For drives that come and go: nothing is remembered.
#[cfg(unix)]
pub(crate) fn current_stable_volume(device: u64) -> Option<u64> {
    filesystem_name(device).map(|name| volume_from_uuid(&name.uuid))
}

/// FNV-1a over the UUID's case-folded text: deterministic across processes,
/// releases and platforms.
#[cfg(any(unix, windows))]
pub(crate) fn volume_from_uuid(uuid: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in uuid.trim().to_ascii_lowercase().bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash | STABLE_VOLUME
}

#[cfg(target_os = "linux")]
fn filesystem_name(device: u64) -> Option<FilesystemName> {
    // Read-only discovery of udev's naming links; nothing here is trusted
    // beyond naming the volume a held file already lives on.
    std::fs::read_dir("/dev/disk/by-uuid")
        .ok()?
        .flatten()
        .find_map(|entry| {
            let proof = entry.path();
            uuid_at(&proof, device).map(|uuid| FilesystemName { uuid, proof })
        })
}

/// The UUID the udev link `proof` gives `device`.
#[cfg(target_os = "linux")]
fn uuid_at(proof: &Path, device: u64) -> Option<String> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let metadata = std::fs::metadata(proof).ok()?;
    if !metadata.file_type().is_block_device() || metadata.rdev() != device {
        return None;
    }
    proof.file_name()?.to_str().map(str::to_string)
}

#[cfg(target_os = "macos")]
fn filesystem_name(device: u64) -> Option<FilesystemName> {
    // Only mounts on this computer's disks: a server that is gone must not
    // be asked.
    crate::model_library::volumes::mounts::MountSource::System
        .list()
        .ok()?
        .disks()
        .find_map(|mount| {
            uuid_at(&mount.point, device).map(|uuid| FilesystemName {
                uuid,
                proof: mount.point.clone(),
            })
        })
}

/// The UUID of the volume mounted at `proof`, when it is `device`.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn uuid_at(proof: &Path, device: u64) -> Option<String> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;

    /// What the kernel writes for the attributes asked for: the length of
    /// the whole answer, then the UUID.
    #[repr(C)]
    struct Answer {
        length: u32,
        uuid: [u8; 16],
    }

    if std::fs::metadata(proof).ok()?.dev() != device {
        return None;
    }
    let path = std::ffi::CString::new(proof.as_os_str().as_bytes()).ok()?;
    let mut wanted = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: 0,
        volattr: libc::ATTR_VOL_INFO | libc::ATTR_VOL_UUID,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    let mut answer = Answer {
        length: 0,
        uuid: [0; 16],
    };
    let size = std::mem::size_of::<Answer>();
    // SAFETY: `path` is NUL-terminated, `wanted` is an initialised attrlist,
    // and `answer` is writable and `size` long; all outlive the call, which
    // writes at most `size` bytes. Any bytes are a valid `Answer`.
    let read = unsafe {
        libc::getattrlist(
            path.as_ptr(),
            std::ptr::from_mut(&mut wanted).cast(),
            std::ptr::from_mut(&mut answer).cast(),
            size,
            0,
        )
    };
    // A filesystem that keeps no UUID answers without one, or with zeros.
    let uuid = uuid::Uuid::from_bytes(answer.uuid);
    (read == 0 && answer.length as usize == size && !uuid.is_nil()).then(|| uuid.to_string())
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn filesystem_name(_device: u64) -> Option<FilesystemName> {
    None
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn uuid_at(_proof: &Path, _device: u64) -> Option<String> {
    None
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn uuid_volumes_are_marked_deterministic_and_case_insensitive() {
        let volume = volume_from_uuid("b7b7341e-ec16-4335-96d1-54ecad0f4e2b");
        assert_ne!(volume & STABLE_VOLUME, 0);
        assert_eq!(
            volume,
            volume_from_uuid("B7B7341E-EC16-4335-96D1-54ECAD0F4E2B")
        );
        assert_ne!(
            volume,
            volume_from_uuid("17f18f18-5127-482b-bff5-89e3d250e03e")
        );
        // Pinned: a persisted volume must never change between releases.
        assert_eq!(volume, 0x9475_bba6_8cce_893d);
    }

    #[test]
    fn a_stable_volume_is_never_translated_again() {
        let volume = volume_from_uuid("18E2-6365");
        assert_eq!(stable_volume(volume), volume);
    }

    #[test]
    fn a_device_without_a_uuid_link_keeps_its_number() {
        // No block device carries this number.
        let device = (0xfff_u64 << 32) | 0xff_fff;
        assert_eq!(stable_volume(device), device);
    }

    #[test]
    fn a_device_number_that_another_drive_got_names_that_drive() {
        let cache = KnownVolumes::default();
        // The drives that have the number now, by the path that proves it.
        let ask_for = |in_use, drives: &[(&str, &str)]| {
            checked_volume(
                &cache,
                7,
                in_use,
                |proof, _| {
                    let drive = drives.iter().find(|(path, _)| Path::new(path) == proof);
                    drive.map(|(_, uuid)| uuid.to_string())
                },
                |_| {
                    drives.first().map(|(path, uuid)| FilesystemName {
                        uuid: uuid.to_string(),
                        proof: PathBuf::from(path),
                    })
                },
            )
        };
        let ask = |drives: &[(&str, &str)]| ask_for(true, drives);
        let (first, second) = (volume_from_uuid("first"), volume_from_uuid("second"));
        // A recorded number that no drive has says nothing about the next.
        assert_eq!(ask_for(false, &[]), 7);
        assert_eq!(ask(&[("/one", "first")]), first);
        // Unplugged: files still open on it keep their identity.
        assert_eq!(ask(&[]), first);
        // Another drive, at another path, then at the same one.
        assert_eq!(ask(&[("/two", "second")]), second);
        assert_eq!(ask(&[("/two", "first")]), first);
        // The same drive at another path is the same volume.
        assert_eq!(ask(&[("/three", "first")]), first);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_file_on_a_uuid_filesystem_gets_a_stable_volume() {
        use std::os::unix::fs::MetadataExt;
        let temp = tempfile::tempdir().unwrap();
        let device = std::fs::metadata(temp.path()).unwrap().dev();
        let volume = stable_volume(device);
        // Either the filesystem has a UUID link (stable) or it keeps its
        // device number; it is never some other device's identity.
        match filesystem_name(device) {
            Some(name) => assert_eq!(volume, volume_from_uuid(&name.uuid)),
            None => assert_eq!(volume, device),
        }
        assert_eq!(stable_volume(device), volume, "asked again");
        // Every Mac keeps its temporary folder on a volume with a UUID.
        #[cfg(target_os = "macos")]
        assert_ne!(volume & STABLE_VOLUME, 0);
    }
}
