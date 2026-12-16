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
    assert_eq!(count(payloads_root(&fixture.drive)), 0, "no payload");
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
    assert_eq!(count(payloads_root(&fixture.drive)), 1, "the payload stays");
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
    assert_eq!(
        std::fs::read_dir(payloads_root(&fixture.drive)).map_or(0, |entries| entries.count()),
        0,
        "the placed copy is removed"
    );
}

#[tokio::test]
async fn registration_refuses_a_drive_that_cannot_hold_links_or_is_network_storage() {
    let fixture = fixture().await;
    fixture.library.set_filesystem_probe(FilesystemProbe {
        facts: local,
        symlink: no_symlinks,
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
    assert_eq!(count(payloads_root(&fixture.drive)), 0, "no payload");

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
