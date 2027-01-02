//! A volume at a new drive letter or mount point (ADR 0019, question 11):
//! with drives stood in on every platform, and in CI with real ones on macOS
//! and Windows.

use super::volume_test_fixture::*;
use super::*;
use crate::model_library::volumes::filesystem::create_file_symlink;
use crate::model_library::volumes::mounts::{Mount, MountKind, MountSource};

const FILES: [&str; 2] = ["model.gguf", "sub/mmproj-model.gguf"];
/// The name of a drive's filesystem, at the top of a drive stood in.
const NAME: &str = "filesystem-name";

/// The filesystem holding `path`, by the file naming it.
fn named(path: &Path) -> Option<u64> {
    path.ancestors()
        .find_map(|folder| std::fs::read_to_string(folder.join(NAME)).ok())
        .map(|name| name.parse().unwrap())
}

/// Drives `places` are mounted now.
fn mount(fixture: &Fixture, places: &[&Path]) {
    let mounts = places
        .iter()
        .map(|place| Mount {
            point: place.to_path_buf(),
            kind: MountKind::Drive,
            token: place.display().to_string(),
        })
        .collect();
    fixture
        .library
        .set_mounted_drives(MountSource::Listed(Arc::new(StdMutex::new(mounts))));
}

/// A drive called 7 with a volume in its folder `pumas`. `None` where this
/// host makes no links, so nothing can be placed.
async fn on_a_drive() -> Option<(Fixture, PathBuf)> {
    let mut fixture = fixture().await;
    if !makes_links(&fixture) {
        return None;
    }
    fixture.library.set_filesystem_probe(FilesystemProbe {
        identity: named,
        ..FilesystemProbe::SYSTEM
    });
    let place = fixture.drive.canonicalize().unwrap();
    std::fs::write(place.join(NAME), "7").unwrap();
    fixture.drive = place.join("pumas");
    std::fs::create_dir(&fixture.drive).unwrap();
    mount(&fixture, &[&place]);
    Some((fixture, place))
}

/// The one additional volume, as the app shows it after Pumas looked at the
/// drives, as it does when one comes or goes.
async fn volume(library: &ModelLibrary) -> crate::model_library::LibraryVolume {
    library
        .look_after_volumes_now(&Arc::default())
        .await
        .unwrap();
    let report = library.list_library_volumes().await.unwrap();
    assert!(report.issues.is_empty(), "{:?}", report.issues);
    report
        .volumes
        .into_iter()
        .find(|volume| volume.volume_id != PRIMARY_VOLUME_ID)
        .unwrap()
}

fn assert_works(library: &ModelLibrary, root: &Path) {
    let dir = library.library_root().join(MODEL);
    for name in FILES {
        assert!(is_link(&dir.join(name)), "{name}");
        assert_eq!(std::fs::read(dir.join(name)).unwrap(), weights(name));
        let target = std::fs::read_link(dir.join(name)).unwrap();
        assert!(is_within(&target, root), "{target:?} -> {root:?}");
    }
}

#[tokio::test]
async fn a_volume_at_a_new_place_is_online_without_being_registered_again() {
    let Some((fixture, place)) = on_a_drive().await else {
        return;
    };
    let id = register(&fixture).await;
    add_model(&fixture.library, MODEL, &FILES).await;
    let status = move_and_wait(&fixture.library, MODEL, &id).await;
    assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");

    let elsewhere = place.with_file_name("elsewhere");
    std::fs::rename(&place, &elsewhere).unwrap();
    // A clone of the drive that never had the volume is asked first.
    let clone = place.with_file_name("clone");
    std::fs::create_dir(&clone).unwrap();
    std::fs::write(clone.join(NAME), "7").unwrap();
    mount(&fixture, &[&clone, &elsewhere]);

    let now = volume(&fixture.library).await;
    assert_eq!(now.volume_id, id);
    assert_eq!(now.state, LibraryVolumeState::Online, "{now:?}");
    assert_eq!(now.model_count, 1);
    assert_works(&fixture.library, &elsewhere.join("pumas"));
    let recorded = &fixture.library.volumes.registry().load().unwrap()[0];
    assert_eq!(recorded.root, elsewhere.join("pumas"));
}

/// v0.9.0 registered volumes on Windows and macOS by their path alone.
#[tokio::test]
async fn a_volume_registered_by_its_path_is_found_again_after_it_was_seen_once() {
    let Some((fixture, place)) = on_a_drive().await else {
        return;
    };
    register(&fixture).await;
    let registry = fixture
        .library_root
        .join(crate::model_library::volumes::LIBRARY_STATE_DIR)
        .join("volumes.json");
    let mut old: Value = serde_json::from_slice(&std::fs::read(&registry).unwrap()).unwrap();
    let entry = old["volumes"][0].as_object_mut().unwrap();
    assert!(entry.remove("volume_identity").is_some());
    assert!(entry.remove("mount_relative").is_some());
    std::fs::write(&registry, serde_json::to_vec(&old).unwrap()).unwrap();

    assert_eq!(
        volume(&fixture.library).await.state,
        LibraryVolumeState::Online
    );
    let elsewhere = place.with_file_name("elsewhere");
    std::fs::rename(&place, &elsewhere).unwrap();
    mount(&fixture, &[&elsewhere]);
    let now = volume(&fixture.library).await;
    assert_eq!(now.state, LibraryVolumeState::Online, "{now:?}");
}

/// Windows names a drive anew on another computer, or when it was installed
/// again. Where names are kept, another name is another drive.
#[tokio::test]
async fn a_drive_that_was_named_anew_is_known_by_its_marker() {
    let Some((fixture, place)) = on_a_drive().await else {
        return;
    };
    let id = register(&fixture).await;
    std::fs::write(place.join(NAME), "9").unwrap();
    let probe = |renames| FilesystemProbe {
        identity: named,
        renames,
        ..FilesystemProbe::SYSTEM
    };
    fixture.library.set_filesystem_probe(probe(false));
    let now = volume(&fixture.library).await;
    assert_eq!(now.state, LibraryVolumeState::Offline, "{now:?}");

    fixture.library.set_filesystem_probe(probe(true));
    let now = volume(&fixture.library).await;
    assert_eq!(now.volume_id, id);
    assert_eq!(now.state, LibraryVolumeState::Online, "{now:?}");
    // The new name is recorded, so the drive is found at another place too.
    let elsewhere = place.with_file_name("elsewhere");
    std::fs::rename(&place, &elsewhere).unwrap();
    mount(&fixture, &[&elsewhere]);
    let now = volume(&fixture.library).await;
    assert_eq!(now.state, LibraryVolumeState::Online, "{now:?}");

    // Without the marker the folder is not the volume.
    std::fs::remove_file(
        elsewhere
            .join("pumas")
            .join(VOLUME_STATE_DIR)
            .join("volume.json"),
    )
    .unwrap();
    std::fs::write(elsewhere.join(NAME), "10").unwrap();
    let now = volume(&fixture.library).await;
    assert_eq!(now.state, LibraryVolumeState::Offline, "{now:?}");
}

/// Seen only at another place since 0.9.0: a person adds the folder again.
#[tokio::test]
async fn a_volume_registered_by_its_path_can_be_added_where_it_is_now() {
    added_where_it_is_now(|registry, _| {
        let mut old: Value = serde_json::from_slice(&std::fs::read(registry).unwrap()).unwrap();
        let entry = old["volumes"][0].as_object_mut().unwrap();
        entry.remove("volume_identity");
        entry.remove("mount_relative");
        std::fs::write(registry, serde_json::to_vec(&old).unwrap()).unwrap();
    })
    .await;
}

/// Windows was installed again, and the drive has another letter there too.
#[tokio::test]
async fn a_drive_with_another_name_and_place_can_be_added_where_it_is_now() {
    added_where_it_is_now(|_, drive| std::fs::write(drive.join(NAME), "9").unwrap()).await;
}

/// `change` gets the registrations and the drive at its new place.
async fn added_where_it_is_now(change: fn(&Path, &Path)) {
    let Some((mut fixture, place)) = on_a_drive().await else {
        return;
    };
    let id = register(&fixture).await;
    add_model(&fixture.library, MODEL, &FILES).await;
    move_and_wait(&fixture.library, MODEL, &id).await;
    let registry = fixture
        .library_root
        .join(crate::model_library::volumes::LIBRARY_STATE_DIR)
        .join("volumes.json");
    let elsewhere = place.with_file_name("elsewhere");
    std::fs::rename(&place, &elsewhere).unwrap();
    change(&registry, &elsewhere);
    mount(&fixture, &[&elsewhere]);
    assert_eq!(
        volume(&fixture.library).await.state,
        LibraryVolumeState::Offline
    );

    fixture.drive = elsewhere.join("pumas");
    assert_eq!(register(&fixture).await, id);
    let now = volume(&fixture.library).await;
    assert_eq!(now.state, LibraryVolumeState::Online, "{now:?}");
    assert_eq!(now.model_count, 1);
    assert_works(&fixture.library, &fixture.drive);
    // It is in the list once, and adding it again is refused as before.
    assert!(matches!(
        try_register(&fixture).await,
        RegisterVolumeOutcome::Refused {
            code: VolumeRefusalCode::AlreadyRegistered,
            ..
        }
    ));
}

/// The volume was restored from a backup to another drive, and a person adds
/// the folder there. It has older records than this library knows, so nothing
/// is replaced until a person chooses.
#[tokio::test]
async fn an_older_copy_at_another_place_replaces_no_records_when_it_is_added() {
    let Some((mut fixture, place)) = on_a_drive().await else {
        return;
    };
    let id = register(&fixture).await;
    let dir = add_model(&fixture.library, MODEL, &FILES).await;
    move_and_wait(&fixture.library, MODEL, &id).await;
    let library = fixture.library.clone();
    let note = |text: &'static str| {
        let (library, dir) = (library.clone(), dir.clone());
        async move {
            library
                .update_metadata(&dir, move |metadata| metadata.notes = Some(text.into()))
                .await?;
            library.index_model_dir(&dir).await
        }
    };
    note("first").await.unwrap();
    let backup = place.with_file_name("backup");
    for entry in WalkDir::new(&place) {
        let entry = entry.unwrap();
        let to = backup.join(entry.path().strip_prefix(&place).unwrap());
        if entry.file_type().is_dir() {
            std::fs::create_dir(to).unwrap();
        } else {
            std::fs::copy(entry.path(), to).unwrap();
        }
    }
    std::fs::write(backup.join(NAME), "9").unwrap();
    note("second").await.unwrap();
    std::fs::rename(&place, place.with_file_name("lost")).unwrap();
    mount(&fixture, &[&backup]);

    fixture.drive = backup.join("pumas");
    assert_eq!(register(&fixture).await, id);
    let refused = {
        library
            .look_after_volumes_now(&Arc::default())
            .await
            .unwrap();
        let report = library.list_library_volumes().await.unwrap();
        report.volumes[1].changes_refused.clone().unwrap()
    };
    assert_eq!(refused.code, VolumeRefusalCode::RecordsDiverged);
    let row = library.index().get(MODEL).unwrap().unwrap();
    assert_eq!(row.metadata["notes"], "second");
    assert_works(&library, &fixture.drive);
    note("third").await.unwrap_err();
}

/// The drive died, and its files were restored to another one at its place:
/// that one is added, and nothing is forgotten. Without a marker, forgetting
/// leaves the links that work. Where the system names drives anew, that can be
/// the same drive.
#[tokio::test]
async fn a_restored_drive_is_not_forgotten() {
    use crate::model_library::volumes::ForgetVolumeOutcome;
    for renames in [false, true] {
        let Some((fixture, place)) = on_a_drive().await else {
            return;
        };
        fixture.library.set_filesystem_probe(FilesystemProbe {
            identity: named,
            renames,
            ..FilesystemProbe::SYSTEM
        });
        let id = register(&fixture).await;
        add_model(&fixture.library, MODEL, &FILES).await;
        move_and_wait(&fixture.library, MODEL, &id).await;
        std::fs::write(place.join(NAME), "8").unwrap();
        let marker = place
            .join("pumas")
            .join(VOLUME_STATE_DIR)
            .join("volume.json");
        for marked in [true, false] {
            if !marked {
                std::fs::remove_file(&marker).unwrap();
            }
            let asked = fixture.library.forget_library_volume(&id, None).await;
            match asked.unwrap() {
                ForgetVolumeOutcome::Refused { code, reason } if marked || renames => {
                    assert_eq!(code, VolumeRefusalCode::VolumeConnected, "{reason}");
                    let copy = reason.contains("on another drive");
                    assert_eq!(copy, !renames, "{reason}");
                }
                ForgetVolumeOutcome::NeedsConfirmation { confirmation, .. }
                    if !marked && !renames =>
                {
                    let outcome = fixture
                        .library
                        .forget_library_volume(&id, Some(confirmation))
                        .await
                        .unwrap();
                    let ForgetVolumeOutcome::Forgotten { removed, .. } = outcome else {
                        panic!("{outcome:?}");
                    };
                    assert!(removed.is_empty(), "{removed:?}");
                }
                other => panic!("{renames} {marked}: {other:?}"),
            }
            assert_works(&fixture.library, &place.join("pumas"));
        }
    }
}

/// The drive is connected at another place, where its marker cannot be read:
/// it is not gone, so it is not forgotten.
#[tokio::test]
async fn a_drive_that_is_unusable_at_a_new_place_is_not_forgotten() {
    use crate::model_library::volumes::ForgetVolumeOutcome;
    let Some((fixture, place)) = on_a_drive().await else {
        return;
    };
    let id = register(&fixture).await;
    let elsewhere = place.with_file_name("elsewhere");
    std::fs::rename(&place, &elsewhere).unwrap();
    mount(&fixture, &[&elsewhere]);
    let state = elsewhere.join("pumas").join(VOLUME_STATE_DIR);
    let marker = state.join("volume.json");
    let content = std::fs::read(&marker).unwrap();
    for change in [Some(b"not a marker".as_slice()), None] {
        std::fs::remove_file(&marker).unwrap();
        if let Some(change) = change {
            std::fs::write(&marker, change).unwrap();
        }
        match fixture
            .library
            .forget_library_volume(&id, None)
            .await
            .unwrap()
        {
            ForgetVolumeOutcome::Refused { code, reason } => {
                assert_eq!(code, VolumeRefusalCode::VolumeConnected, "{reason}");
            }
            other => panic!("{other:?}"),
        }
        std::fs::write(&marker, &content).unwrap();
    }
    // Unplugged, it can be.
    mount(&fixture, &[]);
    assert!(matches!(
        fixture.library.forget_library_volume(&id, None).await,
        Ok(ForgetVolumeOutcome::NeedsConfirmation { .. })
    ));
}

/// Pumas was killed, or the drive pulled, after the links were pointed to its
/// new place and before that was recorded. The drive is then back at the old one.
#[tokio::test]
async fn links_lead_back_when_following_a_drive_did_not_finish() {
    let Some((fixture, place)) = on_a_drive().await else {
        return;
    };
    let id = register(&fixture).await;
    add_model(&fixture.library, MODEL, &FILES).await;
    move_and_wait(&fixture.library, MODEL, &id).await;
    let library = &fixture.library;
    let registered = library.volumes.registry().load().unwrap();
    let links = library.links_into_volumes(&registered).unwrap();
    let elsewhere = place.with_file_name("elsewhere").join("pumas");
    assert_eq!(library.repoint_volume_links(links.iter(), &elsewhere), 0);
    lock(&library.volumes.followed).clear();

    library.recover_volume_moves().await.unwrap();
    assert_works(library, &place.join("pumas"));
}

/// Two drives that swapped letters, or of which one got the other's place
/// while that was away: each model's links follow its own drive.
#[tokio::test]
async fn drives_that_changed_places_keep_their_own_links() {
    const SECOND: &str = "llm/second/model";
    let Some((fixture, place)) = on_a_drive().await else {
        return;
    };
    let other = place.with_file_name("other");
    let folder = other.join("pumas");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(other.join(NAME), "8").unwrap();
    mount(&fixture, &[&place, &other]);
    let first = register(&fixture).await;
    let RegisterVolumeOutcome::Registered { volume: second } = fixture
        .library
        .register_library_volume(&folder, Some("Third drive".into()), false)
        .await
        .unwrap()
    else {
        panic!("the second volume was refused")
    };
    for (model, volume) in [(MODEL, &first), (SECOND, &second.volume_id)] {
        add_model(&fixture.library, model, &FILES).await;
        let status = move_and_wait(&fixture.library, model, volume).await;
        assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
    }
    let leads_to = |model: &str, drive: &Path| {
        for name in FILES {
            let link = fixture.library_root.join(model).join(name);
            let target = std::fs::read_link(&link).unwrap();
            assert!(is_within(&target, drive), "{model}: {target:?}");
            assert_eq!(std::fs::read(&link).unwrap(), weights(name));
        }
    };

    // They swap.
    let aside = place.with_file_name("aside");
    std::fs::rename(&place, &aside).unwrap();
    std::fs::rename(&other, &place).unwrap();
    std::fs::rename(&aside, &other).unwrap();
    fixture.library.recover_volume_moves().await.unwrap();
    leads_to(MODEL, &other);
    leads_to(SECOND, &place);

    // One is away while the other gets its place, and then comes back.
    std::fs::rename(&other, &aside).unwrap();
    std::fs::rename(&place, &other).unwrap();
    mount(&fixture, &[&other]);
    fixture.library.recover_volume_moves().await.unwrap();
    leads_to(SECOND, &other);
    std::fs::rename(&aside, &place).unwrap();
    mount(&fixture, &[&place, &other]);
    fixture.library.recover_volume_moves().await.unwrap();
    leads_to(MODEL, &place);
    leads_to(SECOND, &other);
}

/// Another drive that got the letter, or the place, of the volume's drive is
/// not taken for it, and the volume's own drive is found where it is now.
#[tokio::test]
async fn another_drive_at_the_old_place_is_not_the_volume() {
    let Some((fixture, place)) = on_a_drive().await else {
        return;
    };
    register(&fixture).await;
    let elsewhere = place.with_file_name("elsewhere");
    std::fs::rename(&place, &elsewhere).unwrap();
    std::fs::create_dir_all(place.join("pumas").join(VOLUME_STATE_DIR)).unwrap();
    std::fs::write(place.join(NAME), "8").unwrap();
    std::fs::copy(
        elsewhere
            .join("pumas")
            .join(VOLUME_STATE_DIR)
            .join("volume.json"),
        place
            .join("pumas")
            .join(VOLUME_STATE_DIR)
            .join("volume.json"),
    )
    .unwrap();
    mount(&fixture, &[&place, &elsewhere]);
    let now = volume(&fixture.library).await;
    assert_eq!(now.state, LibraryVolumeState::Online, "{now:?}");
    assert_eq!(
        fixture.library.volumes.registry().load().unwrap()[0].root,
        elsewhere.join("pumas")
    );
}

/// A drive made for the test, which can be given another place.
#[cfg(any(target_os = "macos", windows))]
mod real {
    use super::*;
    use std::process::Command;

    fn run(command: &mut Command) -> String {
        let output = command.output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(
            output.status.success(),
            "{command:?}: {text}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        text
    }

    struct Drive {
        image: PathBuf,
        at: PathBuf,
    }

    #[cfg(target_os = "macos")]
    impl Drive {
        fn new(top: &Path) -> Self {
            let image = top.join("drive.dmg");
            run(Command::new("hdiutil")
                .args(["create", "-size", "128m", "-fs", "APFS"])
                .args(["-volname", "PumasTest"])
                .arg(&image));
            let mut drive = Self {
                image,
                at: top.join("first"),
            };
            drive.attach();
            drive
        }

        fn attach(&mut self) {
            std::fs::create_dir_all(&self.at).unwrap();
            run(Command::new("hdiutil")
                .args(["attach", "-nobrowse", "-mountpoint"])
                .arg(&self.at)
                .arg(&self.image));
            self.at = self.at.canonicalize().unwrap();
        }

        fn detach(&self) {
            run(Command::new("hdiutil")
                .args(["detach", "-force"])
                .arg(&self.at));
        }

        fn change_place(&mut self) {
            self.detach();
            self.at = self.at.with_file_name("second");
            self.attach();
        }
    }

    #[cfg(target_os = "macos")]
    impl Drop for Drive {
        fn drop(&mut self) {
            let _ = Command::new("hdiutil")
                .args(["detach", "-force"])
                .arg(&self.at)
                .output();
        }
    }

    #[cfg(windows)]
    impl Drive {
        fn new(top: &Path) -> Self {
            let image = crate::platform::child_process_path(&top.join("drive.vhdx"));
            let at = free_letter(None);
            let drive = Self { image, at };
            drive.diskpart(&format!(
                "create vdisk file=\"{image}\" maximum=128 type=expandable\n\
                 select vdisk file=\"{image}\"\n\
                 attach vdisk\n\
                 create partition primary\n\
                 format fs=ntfs label=PumasTest quick\n\
                 assign letter={letter}\n",
                image = drive.image.display(),
                letter = drive.letter(),
            ));
            drive
        }

        fn letter(&self) -> String {
            self.at.display().to_string()[..1].to_string()
        }

        fn diskpart(&self, script: &str) {
            let file = self.image.with_extension("txt");
            std::fs::write(&file, script).unwrap();
            run(Command::new("diskpart").arg("/s").arg(&file));
        }

        fn change_place(&mut self) {
            let select = format!("select vdisk file=\"{}\"\n", self.image.display());
            self.diskpart(&format!("{select}detach vdisk\n"));
            assert!(!self.at.exists(), "the drive is gone");
            self.at = free_letter(Some(&self.at));
            self.diskpart(&format!(
                "{select}attach vdisk\nselect partition 1\nassign letter={}\n",
                self.letter()
            ));
            assert!(self.at.exists(), "the drive is at {}", self.at.display());
        }
    }

    #[cfg(windows)]
    fn free_letter(but: Option<&Path>) -> PathBuf {
        ('P'..='Y')
            .map(|letter| PathBuf::from(format!("{letter}:\\")))
            .find(|root| !root.exists() && but != Some(root.as_path()))
            .unwrap()
    }

    #[cfg(windows)]
    impl Drop for Drive {
        fn drop(&mut self) {
            let file = self.image.with_extension("txt");
            let _ = std::fs::write(
                &file,
                format!(
                    "select vdisk file=\"{}\"\ndetach vdisk\n",
                    self.image.display()
                ),
            );
            let _ = Command::new("diskpart").arg("/s").arg(&file).output();
        }
    }

    /// The done-when of ADR 0019's stable identity, on this platform: with a
    /// volume on the drive that gets a new place, and with a library on it.
    #[tokio::test]
    async fn a_real_drive_at_a_new_place_is_online_without_being_registered_again() {
        if std::env::var_os("CI").is_none() {
            eprintln!("skipped: attaches a drive, so it runs in CI only");
            return;
        }
        let top = tempfile::tempdir().unwrap();
        let top = top.path().canonicalize().unwrap();
        let mut drive = Drive::new(&top);
        let folder = drive.at.join("pumas");
        std::fs::create_dir(&folder).unwrap();
        let fixture = fixture_in(Some(&folder)).await;
        let id = register(&fixture).await;
        add_model(&fixture.library, MODEL, &FILES).await;
        let status = move_and_wait(&fixture.library, MODEL, &id).await;
        assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
        let recorded = fixture.library.volumes.registry().load().unwrap().remove(0);
        assert!(recorded.volume_identity.is_some(), "{recorded:?}");
        assert_eq!(recorded.mount_relative, Some(PathBuf::from("pumas")));

        // A library on the drive, with a volume on this computer's disk.
        let other = top.join("other");
        std::fs::create_dir_all(other.join("downloads")).unwrap();
        std::fs::create_dir_all(other.join("volume")).unwrap();
        let library = open_library(&drive.at.join("library"), &other.join("downloads")).await;
        match library
            .register_library_volume(&other.join("volume"), None, false)
            .await
            .unwrap()
        {
            RegisterVolumeOutcome::Registered { .. } => {}
            RegisterVolumeOutcome::Refused { code, reason } => panic!("{code:?}: {reason}"),
        }
        drop(library);

        let before = drive.at.clone();
        drive.change_place();
        assert_ne!(drive.at, before);

        let now = volume(&fixture.library).await;
        assert_eq!(now.volume_id, id);
        assert_eq!(now.state, LibraryVolumeState::Online, "{now:?}");
        let root = drive.at.join("pumas").canonicalize().unwrap();
        assert_works(&fixture.library, &root);

        let library = open_library(&drive.at.join("library"), &other.join("downloads")).await;
        let its = volume(&library).await;
        assert_eq!(its.state, LibraryVolumeState::Online, "{its:?}");
    }
}

thread_local! {
    /// The drives this thread asked, in order.
    static ASKED: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// [`named`], which notes who was asked, and waits as long as the drive hangs.
fn asked(root: &Path) -> Option<u64> {
    ASKED.with(|asked| asked.borrow_mut().push(root.to_path_buf()));
    while root.join("hangs").exists() {
        std::thread::sleep(Duration::from_millis(5));
    }
    named(root)
}

/// The answer, and the drives asked for it.
fn unavailable(library: &ModelLibrary, model_id: &str) -> (Option<String>, Vec<PathBuf>) {
    ASKED.with(|asked| asked.borrow_mut().clear());
    let reason = library.files_unavailable(model_id).unwrap();
    (reason, ASKED.with(|asked| asked.borrow_mut().split_off(0)))
}

/// The answer when all drives are asked first.
fn with_all_drives(library: &ModelLibrary, model_id: &str) -> Option<String> {
    let registry = library.volumes.registry();
    let registered = registry.load().unwrap();
    let resolutions: Vec<_> = registered.iter().map(|it| registry.resolve(it)).collect();
    let journals = library.volumes.journals.list().unwrap();
    let stopped = |it: &&MoveJournal| it.model_id == model_id && blocks_model(it);
    if let Some(journal) = journals.iter().find(stopped) {
        return Some(library.interruption_reason(journal, &registered, &resolutions));
    }
    let links = placed_links(&library.library_root().join(model_id));
    if links.is_empty() {
        return None;
    }
    let moves = HashMap::new();
    library
        .describe_placement(
            model_id,
            &links,
            &registered,
            &resolutions,
            &journals,
            &moves,
        )
        .reason
}

/// Three drives, with a volume each.
struct Drives {
    fixture: Fixture,
    roots: Vec<PathBuf>,
    ids: Vec<String>,
}

impl Drives {
    async fn new() -> Option<Self> {
        let mut fixture = fixture().await;
        if !makes_links(&fixture) {
            return None;
        }
        fixture.library.set_filesystem_probe(FilesystemProbe {
            identity: asked,
            ..FilesystemProbe::SYSTEM
        });
        let first = fixture.drive.canonicalize().unwrap();
        let (mut roots, mut ids) = (Vec::new(), Vec::new());
        for name in ["1", "2", "3"] {
            let root = first.with_file_name(format!("drive-{name}"));
            std::fs::create_dir(&root).unwrap();
            std::fs::write(root.join(NAME), name).unwrap();
            roots.push(root);
        }
        let places: Vec<_> = roots.iter().map(PathBuf::as_path).collect();
        mount(&fixture, &places);
        for root in &roots {
            fixture.drive = root.clone();
            ids.push(register(&fixture).await);
        }
        Some(Self {
            fixture,
            roots,
            ids,
        })
    }

    fn library(&self) -> &ModelLibrary {
        &self.fixture.library
    }

    /// A model with all its files on this drive.
    async fn place(&self, model_id: &str, drive: usize) {
        add_model(self.library(), model_id, &FILES).await;
        let status = move_and_wait(self.library(), model_id, &self.ids[drive]).await;
        assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
    }

    /// The answer, which is the one that all drives together give. No other
    /// drive than these was asked.
    fn asks(&self, model_id: &str, drives: &[usize]) -> Option<String> {
        let (reason, asked) = unavailable(self.library(), model_id);
        assert_eq!(reason, with_all_drives(self.library(), model_id));
        for root in asked {
            let is_one = |drive: &usize| root == self.roots[*drive];
            assert!(drives.iter().any(is_one), "{root:?} was asked");
        }
        reason
    }

    /// Change the list of registered volumes.
    fn register_as(&self, change: impl FnOnce(&mut Vec<serde_json::Value>)) {
        let state = self.library().volumes.registry().state_dir();
        let path = state.join(crate::model_library::volumes::REGISTRY_FILENAME);
        let mut file: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        change(file["volumes"].as_array_mut().unwrap());
        std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
    }
}

#[tokio::test]
async fn whether_its_files_are_there_is_asked_of_the_drives_of_the_model_alone() {
    let Some(drives) = Drives::new().await else {
        return;
    };
    let library = drives.library();
    let main = "llm/acme/main";
    add_model(library, main, &FILES).await;
    assert_eq!(drives.asks(main, &[]), None);
    drives.place(MODEL, 1).await;
    assert_eq!(unavailable(library, MODEL).1, [drives.roots[1].clone()]);
    assert_eq!(drives.asks(MODEL, &[1]), None);

    // One file on each of two drives.
    let (other, both) = ("llm/acme/other", "llm/acme/both");
    drives.place(other, 2).await;
    let dir = library.library_root().join(both);
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    for (model, name) in [(MODEL, FILES[0]), (other, FILES[1])] {
        let target = std::fs::read_link(library.library_root().join(model).join(name)).unwrap();
        create_file_symlink(&target, &dir.join(name)).unwrap();
    }
    assert_eq!(drives.asks(both, &[1, 2]), None);

    // Away, the third drive as well as its own.
    for away in [0, 1, 2] {
        let gone = drives.roots[away].with_extension("gone");
        std::fs::rename(&drives.roots[away], &gone).unwrap();
        // It is looked for at the other places of this computer, as before.
        let looked = [0, 1, 2];
        let reason = drives.asks(MODEL, if away == 1 { &looked } else { &[1] });
        assert_eq!(reason.is_some(), away == 1, "{reason:?}");
        let reason = drives.asks(both, if away == 0 { &[1, 2] } else { &looked });
        assert_eq!(reason.is_some(), away != 0, "{reason:?}");
        assert_eq!(drives.asks(main, &[]), None);
        std::fs::rename(&gone, &drives.roots[away]).unwrap();
    }
}

#[tokio::test]
async fn a_drive_that_is_not_registered_or_not_its_own_gets_the_same_answer() {
    let Some(drives) = Drives::new().await else {
        return;
    };
    drives.place(MODEL, 1).await;
    // Twice: the first one counts.
    let elsewhere = drives.roots[1].with_file_name("elsewhere");
    drives.register_as(|volumes| {
        let mut twice = volumes[1].clone();
        twice["root"] = serde_json::json!(elsewhere);
        twice["volume_identity"] = serde_json::json!(null);
        volumes.insert(0, twice);
    });
    let reason = drives.asks(MODEL, &[1]).unwrap();
    assert!(reason.contains("elsewhere"), "{reason}");
    drives.register_as(|volumes| volumes.rotate_left(1));
    assert_eq!(drives.asks(MODEL, &[1]), None);
    drives.register_as(|volumes| drop(volumes.pop()));

    // It belongs to another library.
    let marker = drives.roots[1]
        .join(crate::model_library::volumes::VOLUME_STATE_DIR)
        .join(crate::model_library::volumes::MARKER_FILENAME);
    let own = std::fs::read(&marker).unwrap();
    let mut other: serde_json::Value = serde_json::from_slice(&own).unwrap();
    other["library_root"] = serde_json::json!("/elsewhere/library");
    other["library_identity"] = serde_json::json!(null);
    std::fs::write(&marker, serde_json::to_vec(&other).unwrap()).unwrap();
    // Its own one is looked for at the other places of this computer, as before.
    let reason = drives.asks(MODEL, &[0, 1, 2]).unwrap();
    assert!(reason.contains("belongs to the library"), "{reason}");
    std::fs::write(&marker, own).unwrap();
    assert_eq!(drives.asks(MODEL, &[1]), None);

    drives.register_as(|volumes| drop(volumes.remove(1)));
    let reason = drives.asks(MODEL, &[]).unwrap();
    assert!(reason.contains("not a registered volume"), "{reason}");
}

#[tokio::test]
async fn a_move_that_stopped_asks_only_the_drive_it_was_for() {
    let Some(drives) = Drives::new().await else {
        return;
    };
    let library = drives.library();
    add_model(library, MODEL, &FILES).await;
    library.stop_volume_work_at(Some("move out: switch recorded"));
    let status = move_and_wait(library, MODEL, &drives.ids[1]).await;
    assert_eq!(status.phase, ModelMovePhase::Interrupted, "{status:?}");
    let reason = drives.asks(MODEL, &[1]).unwrap();
    assert!(reason.contains("stopped part way"), "{reason}");
    assert_eq!(unavailable(library, MODEL).1, [drives.roots[1].clone()]);
    let gone = drives.roots[1].with_extension("gone");
    std::fs::rename(&drives.roots[1], &gone).unwrap();
    let reason = drives.asks(MODEL, &[0, 1, 2]).unwrap();
    assert!(reason.contains("when its volume is back"), "{reason}");
}

#[tokio::test]
async fn a_drive_that_hangs_does_not_delay_a_model_elsewhere() {
    let Some(drives) = Drives::new().await else {
        return;
    };
    let library = drives.library();
    let (main, on_hanging) = ("llm/acme/main", "llm/acme/hangs");
    add_model(library, main, &FILES).await;
    drives.place(MODEL, 1).await;
    drives.place(on_hanging, 2).await;
    let hangs = drives.roots[2].join("hangs");
    std::fs::write(&hangs, "").unwrap();
    let ask = |model_id: &'static str| {
        let library = library.clone();
        tokio::task::spawn_blocking(move || library.files_unavailable(model_id).unwrap())
    };
    let waits = ask(on_hanging);
    for model_id in [main, MODEL] {
        let answer = tokio::time::timeout(Duration::from_secs(20), ask(model_id)).await;
        if answer.is_err() {
            // Or the test would never end.
            std::fs::remove_file(&hangs).unwrap();
        }
        assert_eq!(answer.expect("in time").unwrap(), None);
    }
    assert!(!waits.is_finished(), "its own drive is asked");
    std::fs::remove_file(&hangs).unwrap();
    assert_eq!(waits.await.unwrap(), None);
}
