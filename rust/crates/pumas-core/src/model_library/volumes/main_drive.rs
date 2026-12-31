//! The marker at the top of the library's own drive (ADR 0019 §7).
//!
//! The library stays at its path, deeper in the drive than Pumas looks. A
//! small `.pumas-volume/volume.json` at the top of the drive says where it
//! is, so another computer finds it there. Pumas writes only this file, and
//! only when it may: it never asks for more rights, and never replaces a
//! marker that is another library's.

use super::drive_lock::{DriveLock, DriveLockError};
use super::journal::sync_dir;
use super::look::{read_small_file, same_device, shown, MAX_MARKER_BYTES};
use super::mounts::MountList;
use super::registry::{library_identity, marker_path, VolumeMarker};
use super::types::{MainDriveMarker, MainDriveMarkerState};
use super::{INDEX_FILENAME, VOLUME_STATE_DIR};
use crate::platform::platform_display_path;
use std::io::Write;
use std::path::{Component, Path};
use std::time::{Duration, Instant};

/// Mark the top of the drive holding `library_root`, or say why it is not.
pub(crate) fn mark_main_drive(mounts: &MountList, library_root: &Path) -> MainDriveMarker {
    let Some((drive, relative)) = mounts.drive_of(library_root) else {
        return MainDriveMarker {
            state: MainDriveMarkerState::Unavailable,
            drive: None,
            reason: Some(
                "the library is not on a drive of this computer that Pumas looks at".into(),
            ),
        };
    };
    let outcome = if same_device(&drive.point, library_root) {
        mark(&drive.point, &relative, library_root)
    } else {
        Err((
            MainDriveMarkerState::Unavailable,
            "the library is in a subvolume of its own on this drive, which a marker at the top \
             cannot lead to"
                .into(),
        ))
    };
    let (state, reason) = match outcome {
        Ok(()) => (MainDriveMarkerState::Marked, None),
        Err((state, reason)) => (state, Some(shown(&reason))),
    };
    MainDriveMarker {
        state,
        drive: Some(platform_display_path(&drive.point)),
        reason,
    }
}

type NotMarked = (MainDriveMarkerState, String);

fn mark(top: &Path, relative: &Path, library_root: &Path) -> Result<(), NotMarked> {
    let unavailable = |reason: String| (MainDriveMarkerState::Unavailable, reason);
    let library_path = portable(relative).ok_or_else(|| {
        unavailable("the path of the library has a name that a marker cannot hold".into())
    })?;
    let set_id = crate::model_library::library_id_at(library_root)
        .ok_or_else(|| unavailable("the library has no ID yet".into()))?
        .to_string();
    // A drive marked already is not written to, not even to lock it.
    if Existing::at(top, &set_id, &library_path, None)?.is_none() {
        return Ok(());
    }
    // Another Pumas may mark the same drive for its library now. The lock is
    // held from reading the marker there to placing the new one, so whoever
    // comes second finds the first one's. A drive without locks has the same
    // answer from `put`, for two at a time.
    for _ in 0..MARK_ATTEMPTS {
        if mark_once(top, library_root, &set_id, &library_path)? {
            return Ok(());
        }
    }
    Err(unavailable(
        "another program keeps changing the marker of this drive".into(),
    ))
}

const MARK_ATTEMPTS: usize = 5;
/// How long another Pumas may hold a drive's marker. It can wait as long as
/// [`RESERVED_FOR`] itself.
pub(super) const MARKER_PATIENCE: Duration = Duration::from_secs(15);

/// What a new marker takes the place of.
struct Existing {
    marker: Option<VolumeMarker>,
    /// This library was moved on its drive: the drive stays the same.
    volume_id: Option<String>,
}

impl Existing {
    /// `None` when the marker says all already. Without the lock of the drive
    /// nothing is removed.
    fn at(
        top: &Path,
        set_id: &str,
        library_path: &str,
        lock: Option<&DriveLock>,
    ) -> Result<Option<Self>, NotMarked> {
        let Some(marker) = existing_marker(top, &marker_path(top), lock)? else {
            return Ok(Some(Self {
                marker: None,
                volume_id: None,
            }));
        };
        let ours = marker.set_id.as_deref() == Some(set_id);
        if ours && marker.library_path.as_deref() == Some(library_path) {
            return Ok(None);
        }
        let Some(other) = &marker.library_path else {
            return Err((
                MainDriveMarkerState::OtherLibrary,
                format!(
                    "{} is a volume of another Pumas library",
                    platform_display_path(top)
                ),
            ));
        };
        // The marker and what it points to are on one drive, so an empty
        // place proves that library gone or moved.
        if !holds_nothing(top, other, ours) {
            return Err((
                MainDriveMarkerState::OtherLibrary,
                format!(
                    "the marker at the top of {} points to another Pumas library ({other})",
                    platform_display_path(top)
                ),
            ));
        }
        Ok(Some(Self {
            volume_id: ours.then(|| marker.volume_id.clone()),
            marker: Some(marker),
        }))
    }
}

/// `false` when another program changed the marker, or its folder, meanwhile.
fn mark_once(
    top: &Path,
    library_root: &Path,
    set_id: &str,
    library_path: &str,
) -> Result<bool, NotMarked> {
    let state = top.join(VOLUME_STATE_DIR);
    let created = match std::fs::create_dir(&state) {
        Ok(()) => true,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => false,
        Err(error) => return Err(not_written(top, &error.to_string())),
    };
    let lock = match DriveLock::alone(&state, MARKER_PATIENCE) {
        Ok(lock) => lock,
        Err(DriveLockError::Gone) => return Ok(false),
        Err(DriveLockError::Held) => {
            return Err((
                MainDriveMarkerState::Unavailable,
                format!(
                    "another Pumas is using the marker of {}",
                    platform_display_path(top)
                ),
            ))
        }
        Err(DriveLockError::Io(error)) => {
            if created {
                let _ = std::fs::remove_dir(&state);
            }
            return Err(not_written(top, &error.to_string()));
        }
    };
    let marked = mark_locked(&lock, top, &state, library_root, set_id, library_path);
    if marked.is_err() && created {
        lock.remove_empty_folder(&state);
    }
    marked
}

fn mark_locked(
    lock: &DriveLock,
    top: &Path,
    state: &Path,
    library_root: &Path,
    set_id: &str,
    library_path: &str,
) -> Result<bool, NotMarked> {
    let Some(existing) = Existing::at(top, set_id, library_path, Some(lock))? else {
        return Ok(true);
    };
    let marker = VolumeMarker {
        volume_id: existing
            .volume_id
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
        library_root: Some(library_root.to_path_buf()),
        library_identity: library_identity(library_root),
        set_id: Some(set_id.to_string()),
        library_path: Some(library_path.to_string()),
    };
    let placed = put(state, &marker_path(top), &marker, existing.marker.as_ref())
        .map_err(|error| not_written(top, &error.to_string()))?;
    if placed {
        for folder in [state, top] {
            if let Err(error) = sync_dir(folder) {
                tracing::debug!(%error, "The marker of the main drive may not survive a power loss");
            }
        }
    }
    Ok(placed)
}

/// Put `marker` at `path` in place of `stale`, or of nothing. `false` when
/// something else is there now; it stays.
fn put(
    state: &Path,
    path: &Path,
    marker: &VolumeMarker,
    stale: Option<&VolumeMarker>,
) -> std::io::Result<bool> {
    let bytes = serde_json::to_vec_pretty(marker)?;
    let Some(stale) = stale else {
        return place(state, path, &bytes);
    };
    // Moved aside, not replaced: a move takes whatever is there, so what it
    // took is compared, and put back when it is not the stale marker.
    let aside = tempfile::Builder::new().prefix(".old-").tempdir_in(state)?;
    let old = aside.path().join("volume.json");
    match std::fs::rename(path, &old) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    }
    let put_back = |aside: tempfile::TempDir| {
        let taken = match std::fs::read(&old) {
            Ok(taken) => taken,
            // Windows moves the file that was at `path` when the move began,
            // so another program doing the same can take it from here. It
            // then decides what becomes of it.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => {
                let _ = aside.keep();
                return Err(error);
            }
        };
        let back = place(state, path, &taken);
        if back.is_err() {
            // Never lose it: the folder it was moved to stays.
            let _ = aside.keep();
        }
        back
    };
    let taken = read_small_file(&old, MAX_MARKER_BYTES).ok().flatten();
    let taken = taken.and_then(|bytes| serde_json::from_slice::<VolumeMarker>(&bytes).ok());
    if taken.as_ref() != Some(stale) {
        put_back(aside)?;
        return Ok(false);
    }
    let placed = place(state, path, &bytes);
    if placed.is_err() {
        let _ = put_back(aside);
    }
    placed
}

/// Put a marker of `bytes` at `path`. `false` when something is there; it
/// stays.
fn place(state: &Path, path: &Path, bytes: &[u8]) -> std::io::Result<bool> {
    match written(state, bytes)?.persist_noclobber(path) {
        Ok(()) => Ok(true),
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) if cannot_refuse(&error.error) => reserve(path, error.path),
        Err(error) => Err(error.error),
    }
}

/// A complete file beside the marker, with its rights.
fn written(state: &Path, bytes: &[u8]) -> std::io::Result<tempfile::TempPath> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(".volume.json-");
    // Other computers and users read it.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o644));
    }
    let mut file = builder.tempfile_in(state)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    Ok(file.into_temp_path())
}

/// Whether the filesystem has no rename that refuses to replace: exFAT and
/// FAT on macOS, whose code for it Rust does not call unsupported.
fn cannot_refuse(error: &std::io::Error) -> bool {
    #[cfg(unix)]
    if error.raw_os_error() == Some(libc::ENOTSUP) {
        return true;
    }
    error.kind() == std::io::ErrorKind::Unsupported
}

/// Like [`place`], where the filesystem has no such rename: take the name
/// with an empty file, then put the complete one over it.
fn reserve(path: &Path, complete: tempfile::TempPath) -> std::io::Result<bool> {
    match std::fs::File::create_new(path) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
        Err(error) => return Err(error),
    }
    complete.persist(path).map(|()| true).map_err(|error| {
        let _ = std::fs::remove_file(path);
        error.error
    })
}

/// How long an empty marker may be another Pumas's [`reserve`], which only
/// renames a complete file meanwhile. After that it is what an interrupted
/// one left, and holds nothing.
const RESERVED_FOR: Duration = Duration::from_secs(10);
const RESERVED_CHECK: Duration = Duration::from_millis(200);

/// The bytes at `path` once nobody is putting a marker there. An empty one
/// that was left behind is removed, by the one who holds the lock: another
/// Pumas could have put its own there since. Without the lock it is no marker
/// yet.
fn finished_marker(path: &Path, lock: Option<&DriveLock>) -> Result<Option<Vec<u8>>, NotMarked> {
    let unavailable = |reason: String| (MainDriveMarkerState::Unavailable, reason);
    let started = Instant::now();
    loop {
        let bytes = read_small_file(path, MAX_MARKER_BYTES).map_err(|refusal| {
            unavailable(format!("{}, so it is left as it is", refusal.reason))
        })?;
        if bytes.as_ref().is_none_or(|bytes| !bytes.is_empty()) {
            return Ok(bytes);
        }
        if lock.is_none() {
            return Ok(None);
        }
        // Its own time may be wrong, so the wait has an end of its own.
        let old = std::fs::symlink_metadata(path)
            .and_then(|metadata| metadata.modified())
            .is_ok_and(|at| at.elapsed().is_ok_and(|age| age >= RESERVED_FOR));
        if old || started.elapsed() >= RESERVED_FOR {
            return match std::fs::remove_file(path) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    Err(unavailable(format!(
                        "{} is empty and cannot be removed: {error}",
                        platform_display_path(path)
                    )))
                }
                _ => Ok(None),
            };
        }
        std::thread::sleep(RESERVED_CHECK);
    }
}

fn existing_marker(
    top: &Path,
    path: &Path,
    lock: Option<&DriveLock>,
) -> Result<Option<VolumeMarker>, NotMarked> {
    let state = top.join(VOLUME_STATE_DIR);
    let unavailable = |reason: String| (MainDriveMarkerState::Unavailable, reason);
    for (place, folder) in [(state.as_path(), true), (path, false)] {
        match std::fs::symlink_metadata(place) {
            Ok(metadata) if folder && metadata.is_dir() => {}
            Ok(metadata) if !folder && metadata.is_file() => {}
            Ok(_) => {
                return Err(unavailable(format!(
                    "{} is not one Pumas made",
                    platform_display_path(place)
                )))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(unavailable(format!(
                    "{} cannot be read: {error}",
                    platform_display_path(place)
                )))
            }
        }
    }
    let unread = |error: String| {
        unavailable(format!(
            "{} cannot be read, so it is left as it is: {error}",
            platform_display_path(path)
        ))
    };
    let Some(bytes) = finished_marker(path, lock)? else {
        return Ok(None);
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|error| unread(error.to_string()))
}

/// Whether the place a marker points to certainly has no library or, for
/// another library's marker, volume.
fn holds_nothing(top: &Path, library_path: &str, ours: bool) -> bool {
    let plain = library_path
        .split('/')
        .all(|step| !step.is_empty() && step != "..");
    let gone = |path: &Path| {
        std::fs::symlink_metadata(path)
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    };
    let root = top.join(library_path);
    // A path Pumas would not have written proves nothing.
    plain && gone(&root.join(INDEX_FILENAME)) && (ours || gone(&marker_path(&root)))
}

/// `relative` with `/` between names on every platform; `.` for the drive's
/// top. `None` when a name has a character that means something else there.
fn portable(relative: &Path) -> Option<String> {
    let mut steps = Vec::new();
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return None;
        };
        let name = name.to_str()?;
        if name.contains(['/', '\\']) || name.chars().any(char::is_control) {
            return None;
        }
        steps.push(name);
    }
    Some(if steps.is_empty() {
        ".".into()
    } else {
        steps.join("/")
    })
}

fn not_written(top: &Path, error: &str) -> NotMarked {
    (
        MainDriveMarkerState::NotWritable,
        format!(
            "Pumas may not write at the top of {}: {error}",
            platform_display_path(top)
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::super::mounts::{Mount, MountKind};
    use super::*;
    use std::path::PathBuf;

    /// What marking leaves in the folder.
    #[cfg(not(windows))]
    const IN_STATE: [&str; 1] = ["volume.json"];
    #[cfg(windows)]
    const IN_STATE: [&str; 2] = ["volume.json", super::super::drive_lock::LOCK_FILENAME];

    fn drive() -> (tempfile::TempDir, PathBuf, MountList) {
        let temp = tempfile::tempdir().unwrap();
        let top = temp.path().canonicalize().unwrap();
        let mounts = MountList::new(vec![Mount {
            point: top.clone(),
            kind: MountKind::Drive,
            token: "drive".into(),
        }]);
        (temp, top, mounts)
    }

    fn library(top: &Path, path: &str) -> PathBuf {
        let root = top.join(path);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join(INDEX_FILENAME), b"index").unwrap();
        std::fs::write(
            root.join(".pumas-library-id.json"),
            format!(
                r#"{{"schema_version":1,"library_id":"{}"}}"#,
                uuid::Uuid::new_v4()
            ),
        )
        .unwrap();
        root
    }

    fn read(top: &Path) -> VolumeMarker {
        serde_json::from_slice(&std::fs::read(marker_path(top)).unwrap()).unwrap()
    }

    #[test]
    fn the_top_of_the_drive_points_to_the_library_and_nothing_else_changes() {
        let (_temp, top, mounts) = drive();
        let root = library(&top, "My Software/pumas/shared-resources/models");
        let before = std::fs::read(root.join(INDEX_FILENAME)).unwrap();

        let marker = mark_main_drive(&mounts, &root);

        assert_eq!(marker.state, MainDriveMarkerState::Marked);
        assert_eq!(marker.reason, None);
        let written = read(&top);
        assert_eq!(
            written.library_path.as_deref(),
            Some("My Software/pumas/shared-resources/models")
        );
        assert_eq!(
            written.set_id,
            crate::model_library::library_id_at(&root).map(|id| id.to_string())
        );
        let names = |dir: &Path| -> Vec<_> {
            let mut names: Vec<_> = std::fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };
        assert_eq!(names(&top), [".pumas-volume", "My Software"]);
        assert_eq!(names(&top.join(VOLUME_STATE_DIR)), IN_STATE);
        assert_eq!(std::fs::read(root.join(INDEX_FILENAME)).unwrap(), before);

        // A second start writes nothing.
        let first = std::fs::metadata(marker_path(&top)).unwrap().modified();
        assert_eq!(
            mark_main_drive(&mounts, &root).state,
            MainDriveMarkerState::Marked
        );
        assert_eq!(read(&top), written);
        assert_eq!(
            std::fs::metadata(marker_path(&top))
                .unwrap()
                .modified()
                .unwrap(),
            first.unwrap()
        );
    }

    #[test]
    fn a_library_moved_on_its_drive_is_followed_and_a_live_one_is_never_replaced() {
        let (_temp, top, mounts) = drive();
        let root = library(&top, "old/models");
        assert_eq!(
            mark_main_drive(&mounts, &root).state,
            MainDriveMarkerState::Marked
        );
        let first = read(&top);

        let other = library(&top, "other/models");
        let refused = mark_main_drive(&mounts, &other);
        assert_eq!(refused.state, MainDriveMarkerState::OtherLibrary);
        assert!(refused.reason.unwrap().contains("old/models"));
        assert_eq!(read(&top), first);

        let moved = top.join("new-models");
        std::fs::rename(&root, &moved).unwrap();
        assert_eq!(
            mark_main_drive(&mounts, &moved).state,
            MainDriveMarkerState::Marked
        );
        let second = read(&top);
        assert_eq!(second.library_path.as_deref(), Some("new-models"));
        assert_eq!(second.volume_id, first.volume_id);

        std::fs::remove_dir_all(&moved).unwrap();
        assert_eq!(
            mark_main_drive(&mounts, &other).state,
            MainDriveMarkerState::Marked
        );
        assert_ne!(read(&top).volume_id, first.volume_id);
    }

    #[test]
    fn a_volume_marker_and_a_damaged_one_stay_as_they_are() {
        let (_temp, top, mounts) = drive();
        let root = library(&top, "pumas/models");
        std::fs::create_dir(top.join(VOLUME_STATE_DIR)).unwrap();
        for (text, state) in [
            (
                r#"{"volume_id":"816c25f1-85f6-4eca-9200-aabbd4cb16bb","library_root":"/other"}"#,
                MainDriveMarkerState::OtherLibrary,
            ),
            ("{", MainDriveMarkerState::Unavailable),
        ] {
            std::fs::write(marker_path(&top), text).unwrap();
            assert_eq!(mark_main_drive(&mounts, &root).state, state);
            assert_eq!(std::fs::read_to_string(marker_path(&top)).unwrap(), text);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_top_that_may_not_be_written_is_reported_and_left_alone() {
        use std::os::unix::fs::PermissionsExt;
        let (_temp, top, mounts) = drive();
        let root = library(&top, "pumas/models");
        std::fs::set_permissions(&top, std::fs::Permissions::from_mode(0o555)).unwrap();
        if std::fs::write(top.join("probe"), b"").is_ok() {
            eprintln!("skipped: the administrator may write anywhere");
            return;
        }

        let marker = mark_main_drive(&mounts, &root);

        std::fs::set_permissions(&top, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(marker.state, MainDriveMarkerState::NotWritable);
        assert!(marker.reason.unwrap().contains("may not write"));
        assert!(!top.join(VOLUME_STATE_DIR).exists());
    }

    #[test]
    fn a_library_on_a_network_share_is_not_marked() {
        let (_temp, top, _) = drive();
        let root = library(&top, "pumas/models");
        let mounts = MountList::new(vec![Mount {
            point: top.clone(),
            kind: MountKind::Untouchable,
            token: "share".into(),
        }]);
        assert_eq!(
            mark_main_drive(&mounts, &root).state,
            MainDriveMarkerState::Unavailable
        );
        assert!(!top.join(VOLUME_STATE_DIR).exists());
    }

    /// Several Pumas start at once, each with its own library on one drive.
    #[test]
    fn of_libraries_marking_one_drive_at_once_one_wins_and_the_others_are_told() {
        const PATHS: [&str; 3] = ["a/models", "b/models", "c/models"];
        for (count, stale) in [(2, false), (2, true), (3, false), (3, true)] {
            for _ in 0..20 {
                let (_temp, top, mounts) = drive();
                let roots = PATHS[..count].iter().map(|path| library(&top, path));
                let roots: Vec<_> = roots.collect();
                if stale {
                    let gone = library(&top, "gone/models");
                    mark_main_drive(&mounts, &gone);
                    std::fs::remove_dir_all(&gone).unwrap();
                }
                let barrier = std::sync::Barrier::new(count);
                let states: Vec<_> = std::thread::scope(|scope| {
                    let marking: Vec<_> = roots
                        .iter()
                        .map(|root| {
                            let (barrier, mounts) = (&barrier, &mounts);
                            scope.spawn(move || {
                                barrier.wait();
                                mark_main_drive(mounts, root)
                            })
                        })
                        .collect();
                    marking
                        .into_iter()
                        .map(|thread| thread.join().unwrap())
                        .collect()
                });
                let marked = read(&top).library_path.unwrap();
                for (path, answer) in PATHS.iter().zip(&states) {
                    let expected = if marked == *path {
                        MainDriveMarkerState::Marked
                    } else {
                        MainDriveMarkerState::OtherLibrary
                    };
                    assert_eq!(answer.state, expected, "{count}, {stale}: {states:?}");
                }
                assert!(PATHS[..count].contains(&marked.as_str()), "{marked}");
                let mut left: Vec<_> = std::fs::read_dir(top.join(VOLUME_STATE_DIR))
                    .unwrap()
                    .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                    .collect();
                left.sort();
                assert_eq!(left, IN_STATE, "{count}, stale: {stale}");
            }
        }
    }

    /// The lock covers the whole way from reading a marker to replacing it:
    /// what is there when it is taken decides, not what was there before.
    #[test]
    fn a_marker_that_another_library_holds_is_read_again() {
        let (_temp, top, mounts) = drive();
        let gone = library(&top, "gone/models");
        mark_main_drive(&mounts, &gone);
        std::fs::remove_dir_all(&gone).unwrap();
        let (root, other) = (library(&top, "a/models"), library(&top, "b/models"));
        let state = top.join(VOLUME_STATE_DIR);
        let held = DriveLock::alone(&state, Duration::ZERO).unwrap();
        let marker = std::thread::scope(|scope| {
            let marking = scope.spawn(|| mark_main_drive(&mounts, &root));
            std::thread::sleep(Duration::from_millis(200));
            assert_eq!(read(&top).library_path.as_deref(), Some("gone/models"));
            let live = VolumeMarker {
                volume_id: uuid::Uuid::new_v4().to_string(),
                library_path: Some("b/models".into()),
                set_id: crate::model_library::library_id_at(&other).map(|id| id.to_string()),
                ..read(&top)
            };
            std::fs::write(marker_path(&top), serde_json::to_vec(&live).unwrap()).unwrap();
            drop(held);
            marking.join().unwrap()
        });
        assert_eq!(marker.state, MainDriveMarkerState::OtherLibrary);
        assert_eq!(read(&top).library_path.as_deref(), Some("b/models"));
    }

    #[test]
    fn a_marker_too_large_to_be_one_is_not_read_and_stays() {
        let (_temp, top, mounts) = drive();
        let root = library(&top, "pumas/models");
        std::fs::create_dir(top.join(VOLUME_STATE_DIR)).unwrap();
        let file = std::fs::File::create(marker_path(&top)).unwrap();
        file.set_len(1 << 20).unwrap();
        let marker = mark_main_drive(&mounts, &root);
        assert_eq!(marker.state, MainDriveMarkerState::Unavailable);
        assert_eq!(std::fs::metadata(marker_path(&top)).unwrap().len(), 1 << 20);
    }

    #[test]
    fn a_marker_is_made_whole_and_never_over_another_on_any_filesystem() {
        let temp = tempfile::tempdir().unwrap();
        for (name, put) in [
            ("renamed", place as fn(&Path, &Path, &[u8]) -> _),
            ("reserved", |state, path, bytes| {
                reserve(path, written(state, bytes)?)
            }),
        ] {
            let path = temp.path().join(name);
            assert!(put(temp.path(), &path, b"first").unwrap());
            assert!(!put(temp.path(), &path, b"second").unwrap());
            assert_eq!(std::fs::read(&path).unwrap(), b"first");
        }
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 2);
        assert!(cannot_refuse(&std::io::ErrorKind::Unsupported.into()));
        #[cfg(unix)]
        assert!(cannot_refuse(&std::io::Error::from_raw_os_error(
            libc::ENOTSUP
        )));
        assert!(!cannot_refuse(&std::io::ErrorKind::PermissionDenied.into()));
    }

    /// What an interrupted marking leaves is empty, and is made again.
    #[test]
    fn an_empty_marker_left_behind_is_made_again() {
        let (_temp, top, mounts) = drive();
        let root = library(&top, "pumas/models");
        std::fs::create_dir(top.join(VOLUME_STATE_DIR)).unwrap();
        let empty = std::fs::File::create(marker_path(&top)).unwrap();
        empty
            .set_modified(std::time::SystemTime::now() - 2 * RESERVED_FOR)
            .unwrap();
        drop(empty);
        assert_eq!(
            mark_main_drive(&mounts, &root).state,
            MainDriveMarkerState::Marked
        );
        assert_eq!(read(&top).library_path.as_deref(), Some("pumas/models"));
    }

    /// An empty marker made just now is another Pumas's: its library is seen
    /// once the marker is whole. Windows always has the rename that refuses,
    /// so no Pumas makes an empty marker there first. It would also not let
    /// one be replaced in the moment in which it is read.
    #[cfg(not(windows))]
    #[test]
    fn an_empty_marker_made_just_now_is_waited_for() {
        let (_temp, top, mounts) = drive();
        let root = library(&top, "pumas/models");
        library(&top, "other/models");
        let state = top.join(VOLUME_STATE_DIR);
        std::fs::create_dir(&state).unwrap();
        let path = marker_path(&top);
        std::fs::File::create(&path).unwrap();
        let other = VolumeMarker {
            library_path: Some("other/models".into()),
            set_id: Some(uuid::Uuid::new_v4().to_string()),
            ..super::super::found_test_fixture::marker(&uuid::Uuid::new_v4().to_string())
        };
        let bytes = serde_json::to_vec(&other).unwrap();
        let whole = written(&state, &bytes).unwrap();
        let finish = std::thread::spawn(move || {
            std::thread::sleep(2 * RESERVED_CHECK);
            whole.persist(path).unwrap();
        });
        let marker = mark_main_drive(&mounts, &root);
        finish.join().unwrap();
        assert_eq!(marker.state, MainDriveMarkerState::OtherLibrary);
        assert_eq!(read(&top), other);
    }
}
