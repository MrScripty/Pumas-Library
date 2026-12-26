//! Library volumes on every platform (Linux, macOS and Windows): a real move
//! there and back through the platform's symbolic links, and each refusal a
//! volume's filesystem can cause, proven before anything is copied. Other
//! filesystems (FAT, a network share, a drive without symbolic links, a
//! read-only mount) are stood in through the filesystem probe.

use super::volume_test_fixture::*;
use super::*;
use crate::model_library::volumes::filesystem::{
    create_file_symlink, FilesystemFacts, FilesystemProbe,
};

/// Whether this host lets the test process make symbolic links (a Windows
/// account without Developer Mode cannot). CI hosts must: there a host
/// without links fails instead of passing without exercising anything.
fn host_links(dir: &Path) -> bool {
    let target = dir.join("host-link-target");
    std::fs::write(&target, b"x").unwrap();
    let link = dir.join("host-link");
    let made = create_file_symlink(&target, &link);
    let _ = std::fs::remove_file(&link);
    std::fs::remove_file(&target).unwrap();
    if let Err(error) = &made {
        assert!(
            std::env::var_os("CI").is_none(),
            "CI hosts must allow symbolic links for the volume tests: {error}"
        );
    }
    made.is_ok()
}

fn local(_path: &Path) -> FilesystemFacts {
    FilesystemFacts::default()
}

/// A filesystem whose largest file is smaller than the fixture's weights,
/// standing in for FAT32's 4 GiB limit.
fn small_files(_path: &Path) -> FilesystemFacts {
    FilesystemFacts {
        name: Some("vfat".into()),
        max_file_bytes: Some(100),
        ..FilesystemFacts::default()
    }
}

fn share(_path: &Path) -> FilesystemFacts {
    FilesystemFacts {
        name: Some("cifs".into()),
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

fn with_facts(facts: fn(&Path) -> FilesystemFacts) -> FilesystemProbe {
    FilesystemProbe {
        facts,
        ..FilesystemProbe::SYSTEM
    }
}

/// Nothing was written for a refused move: no journal, no staging, no
/// payload, and the model's files are its own.
fn assert_untouched(fixture: &Fixture, dir: &Path, files: &[&str]) {
    let state = fixture
        .library_root
        .join(crate::model_library::volumes::LIBRARY_STATE_DIR);
    let count = |path: PathBuf| std::fs::read_dir(path).map_or(0, |entries| entries.count());
    assert_eq!(count(state.join("moves")), 0, "no journal");
    let volume_state = fixture.drive.join(VOLUME_STATE_DIR);
    assert_eq!(count(volume_state.join(STAGING_DIR)), 0, "no staging");
    assert_eq!(copies_on(&fixture.drive), 0, "no copy");
    for name in files {
        assert!(is_regular(&dir.join(name)), "{name} stays a file");
        assert_eq!(std::fs::read(dir.join(name)).unwrap(), weights(name));
    }
    let probes = |dir: &Path| {
        std::fs::read_dir(dir).map_or(0, |entries| {
            entries
                .filter_map(|entry| entry.ok())
                .filter(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with(".pumas-probe")
                })
                .count()
        })
    };
    assert_eq!(probes(dir), 0, "the link probe is removed");
    assert_eq!(probes(&volume_state), 0, "the volume probe is removed");
    assert_eq!(probes(&state), 0);
}

/// A refused move home left the placed model as it was: still links into
/// its one payload, and nothing written on the primary volume (no journal,
/// no staging, no probe).
fn assert_still_placed(fixture: &Fixture, dir: &Path, files: &[&str]) {
    let state = fixture
        .library_root
        .join(crate::model_library::volumes::LIBRARY_STATE_DIR);
    let count = |path: PathBuf| std::fs::read_dir(path).map_or(0, |entries| entries.count());
    assert_eq!(count(state.join("moves")), 0, "no journal");
    assert_eq!(count(state.join(STAGING_DIR)), 0, "no staging");
    assert_eq!(copies_on(&fixture.drive), 1, "the copy stays");
    for name in files {
        assert!(is_link(&dir.join(name)), "{name} stays placed");
        assert_eq!(std::fs::read(dir.join(name)).unwrap(), weights(name));
    }
    let probes = std::fs::read_dir(&state).map_or(0, |entries| {
        entries
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".pumas-probe")
            })
            .count()
    });
    assert_eq!(probes, 0, "the probe is removed");
}

#[tokio::test]
async fn a_model_moves_to_a_volume_and_back_through_this_platforms_links() {
    let fixture = fixture().await;
    let files = ["model.gguf", "sub/mmproj-model.gguf"];
    let dir = add_model(&fixture.library, MODEL, &files).await;
    if !host_links(&fixture.library_root) {
        // Refused at registration with the reason, never at a switch.
        match try_register(&fixture).await {
            RegisterVolumeOutcome::Refused { code, reason } => {
                assert_eq!(code, VolumeRefusalCode::SymlinksUnavailable, "{reason}");
            }
            other => panic!("{other:?}"),
        }
        return;
    }
    let volume = register(&fixture).await;

    let status = move_and_wait(&fixture.library, MODEL, &volume).await;
    assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
    for name in files {
        let path = dir.join(name);
        assert!(is_link(&path), "{name} is a placed link");
        assert!(
            placed_payload(&path).is_some(),
            "{name} follows the convention"
        );
        assert_eq!(std::fs::read(&path).unwrap(), weights(name));
    }
    assert!(is_regular(&dir.join("config.json")), "descriptors stay");
    assert!(fixture.library.get_primary_model_file(MODEL).is_some());

    let status = move_and_wait(&fixture.library, MODEL, PRIMARY_VOLUME_ID).await;
    assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
    for name in files {
        assert!(is_regular(&dir.join(name)), "{name} is back");
        assert_eq!(std::fs::read(dir.join(name)).unwrap(), weights(name));
    }
    assert_eq!(copies_on(&fixture.drive), 0, "the placed copy is removed");
}

#[tokio::test]
async fn registration_refuses_a_drive_that_cannot_hold_links_or_is_network_storage() {
    let fixture = fixture().await;
    fixture.library.set_filesystem_probe(FilesystemProbe {
        facts: local,
        symlink: no_symlinks,
        ..FilesystemProbe::SYSTEM
    });
    match try_register(&fixture).await {
        RegisterVolumeOutcome::Refused { code, reason } => {
            assert_eq!(code, VolumeRefusalCode::SymlinksUnavailable);
            assert!(reason.contains("symbolic link"), "{reason}");
        }
        other => panic!("{other:?}"),
    }
    fixture.library.set_filesystem_probe(with_facts(share));
    match try_register(&fixture).await {
        RegisterVolumeOutcome::Refused { code, reason } => {
            assert_eq!(code, VolumeRefusalCode::NetworkFilesystem);
            assert!(reason.contains("cifs"), "{reason}");
        }
        other => panic!("{other:?}"),
    }
    fixture.library.set_filesystem_probe(with_facts(read_only));
    match try_register(&fixture).await {
        RegisterVolumeOutcome::Refused { code, .. } => {
            assert_eq!(code, VolumeRefusalCode::NotWritable);
        }
        other => panic!("{other:?}"),
    }
    // A refused folder is left as it was: no marker, no probe.
    assert_eq!(std::fs::read_dir(&fixture.drive).unwrap().count(), 0);
}

#[tokio::test]
async fn a_move_is_refused_before_any_copy_by_what_the_volume_cannot_do() {
    let fixture = fixture().await;
    let files = ["model.gguf"];
    let dir = add_model(&fixture.library, MODEL, &files).await;
    if !host_links(&fixture.library_root) {
        return; // Covered by the registration refusal above.
    }
    let volume = register(&fixture).await;

    fixture.library.set_filesystem_probe(FilesystemProbe {
        facts: local,
        symlink: no_symlinks,
        ..FilesystemProbe::SYSTEM
    });
    let (code, reason) = refused(&fixture.library, MODEL, &volume).await;
    assert_eq!(code, VolumeRefusalCode::SymlinksUnavailable, "{reason}");
    assert_untouched(&fixture, &dir, &files);

    fixture
        .library
        .set_filesystem_probe(with_facts(small_files));
    let (code, reason) = refused(&fixture.library, MODEL, &volume).await;
    assert_eq!(code, VolumeRefusalCode::FileTooLargeForVolume);
    assert!(
        reason.contains("model.gguf") && reason.contains("vfat"),
        "{reason}"
    );
    assert_untouched(&fixture, &dir, &files);

    fixture.library.set_filesystem_probe(with_facts(share));
    let (code, _) = refused(&fixture.library, MODEL, &volume).await;
    assert_eq!(code, VolumeRefusalCode::NetworkFilesystem);
    assert_untouched(&fixture, &dir, &files);

    // A volume remounted read-only after registration (or full, or
    // failing) is refused as not writable, not as an I/O error mid-copy.
    fixture.library.set_filesystem_probe(with_facts(read_only));
    let (code, reason) = refused(&fixture.library, MODEL, &volume).await;
    assert_eq!(code, VolumeRefusalCode::NotWritable);
    assert!(reason.contains("read-only"), "{reason}");
    assert_untouched(&fixture, &dir, &files);

    // The way back checks the primary volume the same way.
    fixture
        .library
        .set_filesystem_probe(FilesystemProbe::SYSTEM);
    move_and_wait(&fixture.library, MODEL, &volume).await;
    fixture.library.set_filesystem_probe(with_facts(read_only));
    let (code, _) = refused(&fixture.library, MODEL, PRIMARY_VOLUME_ID).await;
    assert_eq!(code, VolumeRefusalCode::NotWritable);
    assert_still_placed(&fixture, &dir, &files);
    fixture
        .library
        .set_filesystem_probe(with_facts(small_files));
    let (code, reason) = refused(&fixture.library, MODEL, PRIMARY_VOLUME_ID).await;
    assert_eq!(code, VolumeRefusalCode::FileTooLargeForVolume);
    assert!(reason.contains(PRIMARY_VOLUME_LABEL), "{reason}");
    assert_still_placed(&fixture, &dir, &files);
    fixture
        .library
        .set_filesystem_probe(FilesystemProbe::SYSTEM);
    let status = move_and_wait(&fixture.library, MODEL, PRIMARY_VOLUME_ID).await;
    assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
}

#[tokio::test]
async fn native_libraries_next_to_an_onnx_model_stay_on_the_primary_volume() {
    let fixture = fixture().await;
    let files = [
        "onnx/model.onnx",
        "onnx/model.onnx_data",
        "onnx/libcustom_ops.so",
    ];
    let dir = add_model(&fixture.library, MODEL, &files).await;
    if !host_links(&fixture.library_root) {
        return;
    }
    let volume = register(&fixture).await;
    let status = move_and_wait(&fixture.library, MODEL, &volume).await;
    assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
    assert!(is_link(&dir.join("onnx/model.onnx")));
    assert!(
        is_link(&dir.join("onnx/model.onnx_data")),
        "external data moves with it"
    );
    assert!(
        is_regular(&dir.join("onnx/libcustom_ops.so")),
        "code is never placed on a volume that may be mounted noexec"
    );
}

#[tokio::test]
async fn copy_failures_keep_the_refusal_codes_a_move_starts_with() {
    let fixture = fixture().await;
    add_model(&fixture.library, MODEL, &["model.gguf"]).await;
    if !host_links(&fixture.library_root) {
        return;
    }
    let volume = register(&fixture).await;
    let journal = new_journal(
        JournalKind::ToVolume,
        MODEL,
        &fixture.library_root.join(MODEL),
        &volume,
        &fixture.drive.canonicalize().unwrap(),
        &uuid::Uuid::new_v4().to_string(),
        1,
    );
    let failure = |kind: std::io::ErrorKind| {
        fixture.library.copy_failure(
            &journal,
            &PumasError::io_with_path(std::io::Error::from(kind), "x"),
        )
    };
    let (code, reason) = failure(std::io::ErrorKind::StorageFull);
    assert_eq!(code, VolumeRefusalCode::InsufficientSpace);
    assert!(reason.contains("Second drive"), "{reason}");
    assert_eq!(
        failure(std::io::ErrorKind::ReadOnlyFilesystem).0,
        VolumeRefusalCode::NotWritable
    );
    assert_eq!(
        failure(std::io::ErrorKind::FileTooLarge).0,
        VolumeRefusalCode::FileTooLargeForVolume
    );
    assert_eq!(
        failure(std::io::ErrorKind::Other).0,
        VolumeRefusalCode::CopyFailed
    );

    // A volume that went away mid-copy is offline, whatever the error.
    let away = fixture.drive.with_file_name("drive-away");
    std::fs::rename(&fixture.drive, &away).unwrap();
    assert_eq!(
        failure(std::io::ErrorKind::Other).0,
        VolumeRefusalCode::VolumeOffline
    );
    std::fs::rename(&away, &fixture.drive).unwrap();
}

/// Windows: an original another program opens during the copy, or that is
/// marked read-only, is found before the switch; the move fails with its
/// code and nothing is left behind. Before the copy, the same checks refuse.
#[cfg(windows)]
#[tokio::test]
async fn windows_originals_held_or_read_only_fail_the_move_whole() {
    use std::os::windows::fs::OpenOptionsExt;
    use std::sync::Mutex;

    let fixture = fixture().await;
    let files = ["a.gguf", "b.gguf"];
    let dir = add_model(&fixture.library, MODEL, &files).await;
    assert!(host_links(&fixture.library_root));
    let volume = register(&fixture).await;
    let state = fixture
        .library_root
        .join(crate::model_library::volumes::LIBRARY_STATE_DIR);
    let count = |path: PathBuf| std::fs::read_dir(path).map_or(0, |entries| entries.count());

    // Held open (read and write sharing only, as C runtimes open files)
    // once the copy is done.
    let held: Arc<Mutex<Option<std::fs::File>>> = Arc::default();
    let (slot, path) = (held.clone(), dir.join("b.gguf"));
    fixture.library.set_before_switch(Box::new(move |_| {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0x1 | 0x2)
            .open(&path)
            .unwrap();
        *slot.lock().unwrap() = Some(file);
    }));
    let status = move_and_wait(&fixture.library, MODEL, &volume).await;
    assert_eq!(status.phase, ModelMovePhase::Failed, "{status:?}");
    assert_eq!(status.reason_code, Some(VolumeRefusalCode::FileInUse));
    for name in files {
        assert!(is_regular(&dir.join(name)), "{name} stays the original");
    }
    assert_eq!(count(state.join("moves")), 0, "no journal");
    assert_eq!(copies_on(&fixture.drive), 0, "no copy");

    // Still held when the next move is planned: refused before any copy.
    let (code, _) = refused(&fixture.library, MODEL, &volume).await;
    assert_eq!(code, VolumeRefusalCode::FileInUse);
    held.lock().unwrap().take();

    // The read-only attribute: refused before any copy, with its reason.
    let original = dir.join("a.gguf");
    let mut permissions = std::fs::metadata(&original).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&original, permissions.clone()).unwrap();
    let (code, reason) = refused(&fixture.library, MODEL, &volume).await;
    assert_eq!(code, VolumeRefusalCode::NotMovable);
    assert!(reason.contains("read-only"), "{reason}");
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    std::fs::set_permissions(&original, permissions).unwrap();

    let status = move_and_wait(&fixture.library, MODEL, &volume).await;
    assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
}

/// Every weight of the model reads as it was made.
fn reads_whole(dir: &Path, files: &[&str], when: &str) {
    for name in files {
        let read = std::fs::read(dir.join(name)).unwrap_or_else(|error| panic!("{when}: {error}"));
        assert_eq!(read, weights(name), "{when}: {name}");
    }
}

/// The hooks hold a file open as another program does when work on homes
/// comes to a step.
#[cfg(windows)]
mod windows_in_use {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;
    use std::sync::Mutex;

    pub(super) type Held = Arc<Mutex<Option<std::fs::File>>>;

    /// Read and write sharing only, as C runtimes open files.
    pub(super) fn open(path: &Path) -> std::fs::File {
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0x1 | 0x2)
            .open(path)
            .unwrap()
    }

    /// Open `name`, wherever it is on the drive, at `step`.
    pub(super) fn open_at(fixture: &Fixture, step: &'static str, name: &'static str) -> Held {
        let held = Held::default();
        let (slot, drive) = (held.clone(), fixture.drive.clone());
        *lock(&fixture.library.volumes.at_step) = Some(Arc::new(move |now: &str| {
            let mut slot = slot.lock().unwrap();
            if now == step && slot.is_none() {
                let file = WalkDir::new(&drive)
                    .into_iter()
                    .filter_map(|entry| entry.ok())
                    .find(|entry| entry.file_type().is_file() && entry.file_name() == name)
                    .unwrap_or_else(|| panic!("{name} is on the drive at {step}"));
                *slot = Some(open(file.path()));
            }
        }));
        held
    }

    pub(super) fn release(fixture: &Fixture, held: &Held) {
        *lock(&fixture.library.volumes.at_step) = None;
        assert!(held.lock().unwrap().take().is_some(), "the file was opened");
    }
}

/// Windows does not rename or remove a folder with an open file in it. A move
/// out, a move back and a deletion that meet one leave the model whole, say
/// why, and are finished once the file is closed.
#[cfg(windows)]
#[tokio::test]
async fn windows_a_home_with_an_open_file_is_never_left_half_moved() {
    use windows_in_use::{open, open_at, release};

    let files = ["a.gguf", "b.gguf"];
    let mut fixture = fixture().await;
    let dir = add_model(&fixture.library, MODEL, &files).await;
    assert!(host_links(&fixture.library_root));
    let volume = register(&fixture).await;

    // The new folder on the drive cannot get its name.
    let held = open_at(&fixture, "move out: records copied", "b.gguf");
    let status = move_and_wait(&fixture.library, MODEL, &volume).await;
    assert_eq!(status.phase, ModelMovePhase::Failed, "{status:?}");
    assert_eq!(
        status.reason_code,
        Some(VolumeRefusalCode::FileInUse),
        "{status:?}"
    );
    for name in files {
        assert!(is_regular(&dir.join(name)), "{name} stays the original");
    }
    reads_whole(&dir, &files, "after the move out");
    assert!(fixture.library.index().home_of(MODEL).unwrap().is_none());
    release(&fixture, &held);
    restart(&mut fixture).await;
    assert_eq!(copies_on(&fixture.drive), 0, "nothing stays behind");
    let status = move_and_wait(&fixture.library, MODEL, &volume).await;
    assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");

    // The folder on the drive cannot be taken away.
    let held = open_at(&fixture, "move back: files complete", "b.gguf");
    let status = move_and_wait(&fixture.library, MODEL, PRIMARY_VOLUME_ID).await;
    assert_eq!(status.phase, ModelMovePhase::Interrupted, "{status:?}");
    reads_whole(&dir, &files, "after the move back");
    release(&fixture, &held);
    restart(&mut fixture).await;
    reads_whole(&dir, &files, "after the restart");
    assert_eq!(copies_on(&fixture.drive), 0, "the copy is removed");
    assert!(fixture.library.index().home_of(MODEL).unwrap().is_none());

    let status = move_and_wait(&fixture.library, MODEL, &volume).await;
    assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
    let home = home_dir(&fixture.drive.canonicalize().unwrap(), MODEL);
    let held = open(&home.join("b.gguf"));
    let answered = fixture.library.delete_model(MODEL, false).await;
    let listed = fixture.library.index().get(MODEL).unwrap().is_some();
    if listed {
        assert!(answered.is_err(), "it is still there");
        reads_whole(&dir, &files, "a deletion that was refused");
    }
    drop(held);
    restart(&mut fixture).await;
    if listed {
        fixture.library.delete_model(MODEL, false).await.unwrap();
    }
    assert!(!dir.exists());
    assert_eq!(copies_on(&fixture.drive), 0, "the home is removed");
}

// Completing volumes of v0.9.0.

fn as_ntfs(_path: &Path) -> FilesystemFacts {
    FilesystemFacts {
        name: Some("NTFS".into()),
        ..FilesystemFacts::default()
    }
}

/// A model as v0.9.0 leaves it on a drive, after a start of Pumas.
async fn placed_by_v0_9(files: &[&str]) -> Option<(Fixture, PathBuf)> {
    let mut fixture = fixture().await;
    let dir = add_model(&fixture.library, MODEL, files).await;
    if !host_links(&fixture.library_root) {
        return None; // Covered by the registration refusal above.
    }
    let volume = register(&fixture).await;
    place_as_v0_9(&fixture, MODEL, &volume);
    restart(&mut fixture).await;
    fixture.library.set_filesystem_probe(with_facts(as_ntfs));
    Some((fixture, dir))
}

fn completed(fixture: &Fixture, dir: &Path, files: &[&str]) {
    let home = home_dir(&fixture.drive.canonicalize().unwrap(), MODEL);
    reads_whole(&home, files, "at home");
    reads_whole(dir, files, "through the links");
    for name in files {
        assert!(is_link(&dir.join(name)), "{name}");
        assert!(is_regular(&home.join(name)), "{name}");
    }
    assert!(home.join("config.json").is_file());
    assert!(home.join("metadata.json").is_file());
    assert!(fixture.library.index().home_of(MODEL).unwrap().is_some());
    let left = std::fs::read_dir(payloads_root(&fixture.drive)).unwrap();
    assert_eq!(left.count(), 0, "no payload of v0.9.0 is left");
}

#[tokio::test]
async fn a_volume_of_v0_9_is_completed_on_this_platform() {
    let files = ["model.gguf", "sub/mmproj-model.gguf"];
    let Some((fixture, dir)) = placed_by_v0_9(&files).await else {
        return;
    };
    let pass = || {
        fixture
            .library
            .look_after_volumes(&CopyControl::default())
            .unwrap()
    };
    assert!(!pass(), "nothing waits");
    completed(&fixture, &dir, &files);
    assert!(!pass(), "nothing to do");
}

/// Windows: a program that has a weight open holds the model back, whole and
/// with the reason. It is completed after the file was closed.
#[cfg(windows)]
#[tokio::test]
async fn windows_a_model_in_use_is_completed_after_it_was_closed() {
    use windows_in_use::{open_at, release};

    let files = ["a.gguf", "b.gguf"];
    let (mut fixture, dir) = placed_by_v0_9(&files).await.unwrap();
    let held = open_at(&fixture, "migrate: records copied", "b.gguf");
    let waits = fixture
        .library
        .look_after_volumes(&CopyControl::default())
        .unwrap();
    assert!(waits, "tried again later");
    let report = fixture.library.list_library_volumes().await.unwrap();
    let completion = report.volumes[1].completing.as_ref().unwrap();
    assert_eq!(completion.held_back.len(), 1, "{completion:?}");
    assert_eq!(
        completion.held_back[0].code,
        VolumeRefusalCode::FileInUse,
        "{completion:?}"
    );
    reads_whole(&dir, &files, "held back");
    assert!(fixture.library.index().home_of(MODEL).unwrap().is_none());
    release(&fixture, &held);
    restart(&mut fixture).await;
    fixture.library.set_filesystem_probe(with_facts(as_ntfs));
    fixture
        .library
        .look_after_volumes(&CopyControl::default())
        .unwrap();
    completed(&fixture, &dir, &files);
}
