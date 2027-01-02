//! Forgetting a drive that is not coming back (ADR 0019 §3), on every
//! platform: what it asks, what goes and what stays, unfinished work that
//! waited for the drive, and being stopped at every step.

use super::volume_test_fixture::*;
use super::*;
use crate::index::VolumeIndex;
use crate::model_library::volumes::homes::exists;
use crate::model_library::volumes::{ForgetVolumeOutcome, KeptModel};

const FILES: [&str; 2] = ["model.gguf", "sub/mmproj-model.gguf"];
const OTHER: &str = "llm/acme/other";

/// A drive with [`MODEL`], reviewed by a person, that is connected.
struct Lost {
    fixture: Fixture,
    volume: String,
    dir: PathBuf,
}

impl Lost {
    /// `None` where this host makes no links.
    async fn new() -> Option<Self> {
        let fixture = fixture().await;
        if !makes_links(&fixture) {
            return None;
        }
        let volume = register(&fixture).await;
        let dir = add_model(&fixture.library, MODEL, &FILES).await;
        review(&fixture.library).await;
        Some(Self {
            fixture,
            volume,
            dir,
        })
    }

    async fn homed() -> Option<Self> {
        let lost = Self::new().await?;
        let status = move_and_wait(lost.library(), MODEL, &lost.volume).await;
        assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
        Some(lost)
    }

    fn library(&self) -> &ModelLibrary {
        &self.fixture.library
    }

    fn away(&self) -> PathBuf {
        self.fixture.drive.with_file_name("drive-away")
    }

    async fn unplug(&mut self) {
        std::fs::rename(&self.fixture.drive, self.away()).unwrap();
        restart(&mut self.fixture).await;
    }

    async fn plug_in(&mut self) {
        std::fs::rename(self.away(), &self.fixture.drive).unwrap();
        restart(&mut self.fixture).await;
    }

    async fn forget(&self, confirmation: Option<&str>) -> Result<ForgetVolumeOutcome> {
        self.library()
            .forget_library_volume(&self.volume, confirmation.map(str::to_string))
            .await
    }

    /// The question: what goes, what stays, and the confirmation.
    async fn ask(&self) -> (Vec<String>, Vec<KeptModel>, String) {
        match self.forget(None).await.unwrap() {
            ForgetVolumeOutcome::NeedsConfirmation {
                removed,
                kept,
                confirmation,
                warning,
                ..
            } => {
                assert!(warning.contains("Second drive"), "{warning}");
                (removed, kept, confirmation)
            }
            other => panic!("{other:?}"),
        }
    }

    async fn confirmed(&self) -> (Vec<String>, Vec<KeptModel>, Option<PathBuf>) {
        let (.., confirmation) = self.ask().await;
        match self.forget(Some(&confirmation)).await.unwrap() {
            ForgetVolumeOutcome::Forgotten {
                removed,
                kept,
                saved_to,
                ..
            } => (removed, kept, saved_to.map(PathBuf::from)),
            other => panic!("{other:?}"),
        }
    }

    /// Nothing of the drive is left here, and nothing waits for it.
    async fn assert_forgotten(&self) {
        let library = self.library();
        assert!(library.volumes.registry().load().unwrap().is_empty());
        assert!(library.index().homes().unwrap().is_empty());
        assert!(library.volumes.journals.list().unwrap().is_empty());
        let report = library.list_library_volumes().await.unwrap();
        assert_eq!(report.volumes.len(), 1);
        assert!(report.issues.is_empty(), "{:?}", report.issues);
        assert!(report.placements.is_empty(), "{:?}", report.placements);
    }
}

async fn review(library: &ModelLibrary) {
    library
        .submit_model_review(
            MODEL,
            serde_json::json!({"notes": "chosen by hand"}),
            "me",
            None,
        )
        .await
        .unwrap();
}

fn files_below(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    WalkDir::new(root)
        .into_iter()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| {
            (
                entry.path().strip_prefix(root).unwrap().to_path_buf(),
                std::fs::read(entry.path()).unwrap(),
            )
        })
        .collect()
}

/// Whether `text` names `path`. On Windows a model's folder is joined with
/// `/`, and people are shown `\`.
fn names(text: &str, path: &Path) -> bool {
    let plain = |text: &str| text.replace('\\', "/");
    plain(text).contains(&plain(&crate::platform::platform_display_path(path)))
}

fn only_folder(dir: &Path) -> PathBuf {
    let folders: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    let [folder] = &folders[..] else {
        panic!("{folders:?}");
    };
    folder.clone()
}

fn whole(dir: &Path) {
    for name in FILES {
        assert!(is_regular(&dir.join(name)), "{name}");
        assert_eq!(std::fs::read(dir.join(name)).unwrap(), weights(name));
    }
}

#[tokio::test]
async fn a_lost_drive_is_forgotten_after_a_warning_and_can_come_back() {
    let Some(mut lost) = Lost::homed().await else {
        return;
    };
    add_model(lost.library(), OTHER, &["other.gguf"]).await;
    std::fs::write(lost.dir.join("README.md"), "about it").unwrap();
    lost.library().read_volumes(true).unwrap();
    lost.unplug().await;
    let on_the_drive = files_below(&lost.away());
    let details = std::fs::read(lost.dir.join("metadata.json")).unwrap();
    let records = lost.library().index().records(MODEL).unwrap();

    let (removed, kept, confirmation) = lost.ask().await;
    assert_eq!(removed, [MODEL]);
    assert!(kept.is_empty(), "{kept:?}");
    // Asking changes nothing, nor does another answer.
    let (.., again) = lost.ask().await;
    assert_eq!(again, confirmation);
    assert!(matches!(
        lost.forget(Some("yes")).await.unwrap(),
        ForgetVolumeOutcome::NeedsConfirmation { .. }
    ));
    assert!(lost.library().index().get(MODEL).unwrap().is_some());
    assert!(lost.dir.is_dir());

    let (removed, _, saved) = lost.confirmed().await;
    assert_eq!(removed, [MODEL]);
    lost.assert_forgotten().await;
    assert!(!lost.dir.exists());
    assert!(lost.library().index().get(MODEL).unwrap().is_none());
    assert!(lost.library().index().get(OTHER).unwrap().is_some());

    // What a person recorded is saved, laid out as on a volume, in the only
    // folder of the one that was told.
    let saved = only_folder(&saved.unwrap());
    let there = VolumeIndex::open_to_read(&volume_library(&saved)).unwrap();
    assert!(there.records(MODEL).unwrap().same(&records));
    drop(there);
    let folder = home_dir(&saved, MODEL);
    assert_eq!(
        std::fs::read(folder.join("metadata.json")).unwrap(),
        details
    );
    assert_eq!(
        std::fs::read(folder.join("README.md")).unwrap(),
        b"about it"
    );

    // Forgetting it again finds nothing to forget.
    assert!(matches!(
        lost.forget(None).await.unwrap(),
        ForgetVolumeOutcome::Refused {
            code: VolumeRefusalCode::VolumeNotFound,
            ..
        }
    ));

    // Nothing on the drive was touched. Added again, it brings all back.
    assert_eq!(files_below(&lost.away()), on_the_drive);
    lost.plug_in().await;
    assert_eq!(register(&lost.fixture).await, lost.volume);
    lost.library().read_volumes(true).unwrap();
    let row = lost.library().index().get(MODEL).unwrap().unwrap();
    assert_eq!(row.metadata["notes"], "chosen by hand");
    for name in FILES {
        assert_eq!(std::fs::read(lost.dir.join(name)).unwrap(), weights(name));
    }
}

#[tokio::test]
async fn a_connected_drive_is_not_forgotten() {
    let Some(mut lost) = Lost::homed().await else {
        return;
    };
    let refused = async |lost: &Lost, confirmation: Option<&str>| match lost
        .forget(confirmation)
        .await
        .unwrap()
    {
        ForgetVolumeOutcome::Refused { code, reason } => (code, reason),
        other => panic!("{other:?}"),
    };
    let (code, reason) = refused(&lost, None).await;
    assert_eq!(code, VolumeRefusalCode::VolumeConnected);
    assert!(reason.contains("Second drive is connected"), "{reason}");

    // The drive came back after the question.
    lost.unplug().await;
    let (.., confirmation) = lost.ask().await;
    lost.plug_in().await;
    let (code, _) = refused(&lost, Some(&confirmation)).await;
    assert_eq!(code, VolumeRefusalCode::VolumeConnected);

    // It holds another model since: the question is asked again.
    add_model(lost.library(), OTHER, &["other.gguf"]).await;
    move_and_wait(lost.library(), OTHER, &lost.volume).await;
    lost.unplug().await;
    match lost.forget(Some(&confirmation)).await.unwrap() {
        ForgetVolumeOutcome::NeedsConfirmation { removed, .. } => {
            assert_eq!(removed, [OTHER, MODEL]);
        }
        other => panic!("{other:?}"),
    }
    assert!(lost.library().index().get(MODEL).unwrap().is_some());

    // The drive is there and only its marker is lost, or cannot be read.
    lost.plug_in().await;
    let marker = lost
        .fixture
        .drive
        .join(VOLUME_STATE_DIR)
        .join("volume.json");
    let content = std::fs::read(&marker).unwrap();
    for change in [None, Some(b"not a marker".as_slice())] {
        std::fs::remove_file(&marker).unwrap();
        if let Some(change) = change {
            std::fs::write(&marker, change).unwrap();
        }
        let (code, reason) = refused(&lost, None).await;
        assert_eq!(code, VolumeRefusalCode::VolumeConnected, "{reason}");
        std::fs::write(&marker, &content).unwrap();
    }
    restart(&mut lost.fixture).await;
    let report = lost.library().list_library_volumes().await.unwrap();
    assert!(report.issues.is_empty(), "{:?}", report.issues);
}

/// Files that are only on the main drive stay, with their model.
#[tokio::test]
async fn a_model_with_a_file_elsewhere_stays_with_it() {
    let Some(mut lost) = Lost::homed().await else {
        return;
    };
    lost.unplug().await;
    std::fs::write(lost.dir.join("added.gguf"), b"added while away").unwrap();
    let (removed, kept, _) = lost.ask().await;
    assert!(removed.is_empty(), "{removed:?}");
    assert_eq!(kept[0].model_id, MODEL);
    assert!(kept[0].reason.contains("Main volume"), "{kept:?}");
    let (removed, kept, saved) = lost.confirmed().await;
    assert_eq!((removed.len(), kept.len(), saved), (0, 1, None));
    lost.assert_forgotten().await;
    assert_eq!(
        std::fs::read(lost.dir.join("added.gguf")).unwrap(),
        b"added while away"
    );
    for name in FILES {
        assert!(std::fs::symlink_metadata(lost.dir.join(name)).is_err());
    }
    // It can be changed and deleted again.
    let row = lost.library().index().get(MODEL).unwrap().unwrap();
    assert_eq!(row.metadata["notes"], "chosen by hand");
    lost.library().require_changeable(MODEL).await.unwrap();
    lost.library().delete_model(MODEL, false).await.unwrap();
    assert!(!lost.dir.exists());
}

/// What v0.9.0 placed goes too, and its files on the drive stay.
#[tokio::test]
async fn a_model_placed_by_v0_9_is_forgotten() {
    let Some(lost) = Lost::new().await else {
        return;
    };
    place_as_v0_9(&lost.fixture, MODEL, &lost.volume);
    // Another model uses the same files.
    let shared = add_model(lost.library(), OTHER, &[]).await;
    crate::model_library::volumes::filesystem::create_file_symlink(
        &std::fs::read_link(lost.dir.join(FILES[0])).unwrap(),
        &shared.join(FILES[0]),
    )
    .unwrap();
    let drive = files_below(&lost.fixture.drive);
    std::fs::rename(&lost.fixture.drive, lost.away()).unwrap();
    let (removed, ..) = lost.confirmed().await;
    assert_eq!(removed, [OTHER, MODEL]);
    lost.assert_forgotten().await;
    assert_eq!(files_below(&lost.away()), drive);
}

/// A move that waits for the drive holds a model for ever without this.
#[tokio::test]
async fn unfinished_work_that_waited_for_the_drive_is_settled() {
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Side {
        Out,
        Back,
    }
    let stops = [
        (Side::Out, JournalPhase::Verified, 0),
        (Side::Out, JournalPhase::Switching, 0),
        (Side::Out, JournalPhase::Switching, 1),
        (Side::Back, JournalPhase::Verified, 0),
        (Side::Back, JournalPhase::Switching, 0),
        (Side::Back, JournalPhase::Switching, 1),
        (Side::Back, JournalPhase::Cleaning, 0),
    ];
    for (side, phase, files) in stops {
        for v0_9 in [false, true] {
            if v0_9 && side == Side::Out {
                continue;
            }
            // The drive is lost while Pumas is off, or Pumas starts without
            // it first.
            for started in [false, true] {
                let when = format!("{side:?} {phase:?} {files} {v0_9} {started}");
                let Some(mut lost) = Lost::new().await else {
                    return;
                };
                if v0_9 {
                    place_as_v0_9(&lost.fixture, MODEL, &lost.volume);
                } else if side == Side::Back {
                    move_and_wait(lost.library(), MODEL, &lost.volume).await;
                }
                lost.library().set_volume_crash_point(Some((phase, files)));
                let to = match side {
                    Side::Out => lost.volume.clone(),
                    Side::Back => PRIMARY_VOLUME_ID.into(),
                };
                let status = move_and_wait(lost.library(), MODEL, &to).await;
                assert_eq!(status.phase, ModelMovePhase::Interrupted, "{when}");
                let drive = files_below(&lost.fixture.drive);
                if started {
                    lost.unplug().await;
                } else {
                    std::fs::rename(&lost.fixture.drive, lost.away()).unwrap();
                    lost.fixture.library =
                        open_library(&lost.fixture.library_root, &lost.fixture.downloads).await;
                    lost.library().allow_same_filesystem_volumes_for_tests();
                }
                let here: BTreeMap<_, _> = files_below(&lost.dir)
                    .into_iter()
                    .filter(|(name, _)| name.extension().is_some_and(|kind| kind == "gguf"))
                    .collect();
                let (removed, kept, _) = lost.confirmed().await;
                assert!(removed.is_empty(), "{when}: {removed:?}");
                assert_eq!(kept.len(), 1, "{when}");
                lost.assert_forgotten().await;
                // Every whole file that was on the main drive is the model's.
                for (name, content) in &here {
                    let now = std::fs::read(lost.dir.join(name)).unwrap();
                    assert_eq!(&now, content, "{when}: {}", name.display());
                }
                if side == Side::Back || files == 0 {
                    whole(&lost.dir);
                }
                assert!(
                    !lost.library().volume_move_holds(MODEL, &lost.dir),
                    "{when}"
                );
                lost.library().require_changeable(MODEL).await.unwrap();
                assert_eq!(files_below(&lost.away()), drive, "{when}");
                // Nothing is left in the library's staging.
                let staging = lost
                    .fixture
                    .library_root
                    .join(".pumas-volumes")
                    .join(STAGING_DIR);
                assert!(files_below_or_none(&staging).is_empty(), "{when}");
            }
        }
    }
}

fn files_below_or_none(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    if root.exists() {
        files_below(root)
    } else {
        BTreeMap::new()
    }
}

/// A copy that came back finds another file in its place: both stay.
#[tokio::test]
async fn a_finished_copy_whose_place_is_taken_is_kept_beside_the_model() {
    let Some(mut lost) = Lost::homed().await else {
        return;
    };
    lost.library()
        .set_volume_crash_point(Some((JournalPhase::Verified, 0)));
    move_and_wait(lost.library(), MODEL, PRIMARY_VOLUME_ID).await;
    lost.unplug().await;
    let place = lost.dir.join(FILES[1]);
    std::fs::remove_file(&place).unwrap();
    std::fs::write(&place, b"another version").unwrap();
    lost.confirmed().await;
    lost.assert_forgotten().await;
    assert_eq!(std::fs::read(&place).unwrap(), b"another version");
    let aside =
        crate::model_library::volumes::homes::replaced_dir(lost.library().library_root(), MODEL);
    assert_eq!(
        std::fs::read(aside.join(FILES[1])).unwrap(),
        weights(FILES[1])
    );
    assert_eq!(
        std::fs::read(lost.dir.join(FILES[0])).unwrap(),
        weights(FILES[0])
    );
}

/// A person linked another file in the place of one that came back: the link
/// stays, and the copy is kept beside the model.
#[tokio::test]
async fn a_link_that_a_person_changed_is_not_replaced_by_an_older_copy() {
    let Some(mut lost) = Lost::homed().await else {
        return;
    };
    let third = lost.fixture.drive.with_file_name("third");
    std::fs::create_dir(&third).unwrap();
    lost.library()
        .register_library_volume(&third, Some("Third drive".into()), false)
        .await
        .unwrap();
    lost.library()
        .set_volume_crash_point(Some((JournalPhase::Verified, 0)));
    move_and_wait(lost.library(), MODEL, PRIMARY_VOLUME_ID).await;
    lost.unplug().await;
    let chosen = home_dir(&third, MODEL).join(FILES[0]);
    std::fs::create_dir_all(chosen.parent().unwrap()).unwrap();
    std::fs::write(&chosen, b"the version of a person").unwrap();
    let place = lost.dir.join(FILES[0]);
    std::fs::remove_file(&place).unwrap();
    crate::model_library::volumes::filesystem::create_file_symlink(&chosen, &place).unwrap();
    let (removed, kept, _) = lost.confirmed().await;
    assert!(removed.is_empty(), "{removed:?}");
    let aside = homes::replaced_dir(lost.library().library_root(), MODEL);
    assert!(names(&kept[0].reason, &aside.join(FILES[0])), "{kept:?}");
    let registry = lost.library().volumes.registry();
    assert!(registry.find(&lost.volume).unwrap().is_none());
    assert!(is_link(&place));
    assert_eq!(std::fs::read(&place).unwrap(), b"the version of a person");
    for (name, folder) in [(FILES[0], &aside), (FILES[1], &lost.dir)] {
        assert_eq!(std::fs::read(folder.join(name)).unwrap(), weights(name));
    }
}

/// The drive was there for a moment while it was forgotten, and a move back
/// began and stopped: what it copied can be the last of it.
#[tokio::test]
async fn a_move_that_began_while_its_drive_is_forgotten_keeps_its_copies() {
    let Some(mut lost) = Lost::homed().await else {
        return;
    };
    lost.library()
        .set_volume_crash_point(Some((JournalPhase::Copying, 1)));
    move_and_wait(lost.library(), MODEL, PRIMARY_VOLUME_ID).await;
    let journals = &lost.library().volumes.journals;
    let journal = journals.list().unwrap().remove(0);
    let name = journal.files[0].relative.clone();
    let staging = journals.primary_staging(&journal.move_id);
    let copied = staging.join(&name);
    let content = std::fs::read(&copied).unwrap();
    // It comes after the moves were settled.
    let later = lost.fixture.drive.with_file_name("later");
    std::fs::rename(&staging, &later).unwrap();
    journals.remove(&journal.move_id).unwrap();
    std::fs::write(lost.dir.join("more.gguf"), b"more").unwrap();
    lost.unplug().await;
    let library = lost.library().clone();
    let begins = std::sync::Once::new();
    *lock(&lost.library().volumes.at_step) = Some(Arc::new(move |now: &str| {
        if now == "forget: homes left" {
            begins.call_once(|| {
                std::fs::rename(&later, &staging).unwrap();
                library.volumes.journals.write(&journal).unwrap();
            });
        }
    }));
    let (.., confirmation) = lost.ask().await;
    let outcome = lost.forget(Some(&confirmation)).await.unwrap();
    // It holds the library.
    *lock(&lost.library().volumes.at_step) = None;
    assert!(
        matches!(&outcome, ForgetVolumeOutcome::Refused { code, reason }
            if *code == VolumeRefusalCode::VolumeInUse && reason.contains("unfinished move")),
        "{outcome:?}"
    );
    assert_eq!(std::fs::read(&copied).unwrap(), content);
    // Asked again, the copy gets its place.
    lost.confirmed().await;
    lost.assert_forgotten().await;
    assert_eq!(std::fs::read(lost.dir.join(&name)).unwrap(), content);
}

/// A move back that stopped while copying, and then the drive is gone for
/// good: what was copied can be the last of it.
#[tokio::test]
async fn files_copied_back_before_the_drive_was_lost_are_kept() {
    // How the journal of the stopped move is: as it was left, or of a build
    // that did not list finished copies.
    for (listed, known) in [(true, true), (false, true), (false, false)] {
        let when = format!("listed: {listed}, known: {known}");
        let Some(mut lost) = Lost::homed().await else {
            return;
        };
        lost.library()
            .set_volume_crash_point(Some((JournalPhase::Copying, 1)));
        let status = move_and_wait(lost.library(), MODEL, PRIMARY_VOLUME_ID).await;
        assert_eq!(status.phase, ModelMovePhase::Interrupted, "{when}");
        let journals = &lost.library().volumes.journals;
        let mut journal = journals.list().unwrap().remove(0);
        assert_eq!(journal.phase, JournalPhase::Copying);
        assert_eq!(journal.files.len(), 1, "{when}");
        let copied = journal.files[0].relative.clone();
        let name = copied.to_str().unwrap().replace('\\', "/");
        let cut_off = FILES.iter().find(|file| **file != name).unwrap();
        let staging = journals.primary_staging(&journal.move_id);
        if known {
            // The other one was cut off.
            let part = staging.join(cut_off);
            std::fs::create_dir_all(part.parent().unwrap()).unwrap();
            std::fs::write(part, &weights(cut_off)[..3]).unwrap();
        } else {
            journals.remove_manifest(&journal.payload_id).unwrap();
        }
        if !listed {
            journal.files.clear();
            journals.write(&journal).unwrap();
        }
        // Starting without the drive, again and again, removes nothing.
        lost.unplug().await;
        restart(&mut lost.fixture).await;
        lost.library().recover_volume_moves().await.unwrap();
        assert_eq!(
            std::fs::read(staging.join(&copied)).unwrap(),
            weights(&name),
            "{when}"
        );
        let report = lost.library().list_library_volumes().await.unwrap();
        assert!(
            report
                .issues
                .iter()
                .any(|issue| names(&issue.reason, &staging)),
            "{when}: {:?}",
            report.issues
        );

        let (removed, kept, _) = lost.confirmed().await;
        assert!(removed.is_empty(), "{when}: {removed:?}");
        let place = if known {
            lost.dir.join(&copied)
        } else {
            // Nothing says whether it is whole.
            crate::model_library::volumes::homes::replaced_dir(lost.library().library_root(), MODEL)
                .join(&copied)
        };
        let told = if known { &lost.dir } else { &place };
        assert!(names(&kept[0].reason, told), "{when}: {kept:?}");
        assert_eq!(std::fs::read(&place).unwrap(), weights(&name), "{when}");
        assert!(!exists(&lost.dir.join(cut_off)), "{when}");
        lost.assert_forgotten().await;
        assert!(!staging.exists(), "{when}");
    }
}

/// The same move, when the drive does come back: it is undone, and the drive
/// has everything.
#[tokio::test]
async fn files_copied_back_before_the_drive_left_are_removed_when_it_is_back() {
    let Some(mut lost) = Lost::homed().await else {
        return;
    };
    lost.library()
        .set_volume_crash_point(Some((JournalPhase::Copying, 1)));
    move_and_wait(lost.library(), MODEL, PRIMARY_VOLUME_ID).await;
    lost.unplug().await;
    assert_eq!(lost.library().volumes.journals.list().unwrap().len(), 1);
    lost.plug_in().await;
    assert!(lost.library().volumes.journals.list().unwrap().is_empty());
    for name in FILES {
        assert!(is_link(&lost.dir.join(name)), "{name}");
        assert_eq!(std::fs::read(lost.dir.join(name)).unwrap(), weights(name));
    }
    let report = lost.library().list_library_volumes().await.unwrap();
    assert!(report.issues.is_empty(), "{:?}", report.issues);
}

const STEPS: [&str; 6] = [
    "forget: move settled",
    "forget: model saved",
    "forget: model removed",
    "forget: model kept",
    "forget: homes left",
    "",
];

/// Two models that go, one that stays, and a move that waits.
async fn with_everything() -> Option<Lost> {
    let mut lost = Lost::homed().await?;
    for (model_id, files) in [
        (OTHER, vec!["other.gguf"]),
        ("llm/acme/kept", vec!["kept.gguf"]),
        ("llm/acme/moving", vec!["moving.gguf"]),
    ] {
        add_model(lost.library(), model_id, &files).await;
        move_and_wait(lost.library(), model_id, &lost.volume).await;
    }
    lost.library()
        .set_volume_crash_point(Some((JournalPhase::Cleaning, 0)));
    move_and_wait(lost.library(), "llm/acme/moving", PRIMARY_VOLUME_ID).await;
    lost.unplug().await;
    std::fs::write(
        lost.fixture.library_root.join("llm/acme/kept/more.gguf"),
        b"more",
    )
    .unwrap();
    Some(lost)
}

/// Stopped anywhere, forgetting can be done again, or the drive comes back
/// with every model, file and record.
#[tokio::test]
async fn a_stopped_forgetting_is_repeated_or_undone_by_the_drive() {
    for step in STEPS.iter().filter(|step| !step.is_empty()) {
        for comes_back in [false, true] {
            let when = format!("{step}, comes back: {comes_back}");
            let Some(mut lost) = with_everything().await else {
                return;
            };
            let (removed, kept, confirmation) = lost.ask().await;
            assert_eq!((removed.len(), kept.len()), (2, 2), "{when}");
            *lock(&lost.library().volumes.stop_at) = Some(step.to_string());
            // After the first model left, the answer says so.
            let stopped = lost.forget(Some(&confirmation)).await;
            match *step {
                "forget: model kept" | "forget: homes left" => assert!(
                    matches!(&stopped, Ok(ForgetVolumeOutcome::Refused { reason, .. })
                        if reason.contains("2 model(s) already left")),
                    "{when}: {stopped:?}"
                ),
                _ => assert!(stopped.is_err(), "{when}: {stopped:?}"),
            }
            if comes_back {
                lost.plug_in().await;
                let names = [
                    (MODEL, FILES[0]),
                    (MODEL, FILES[1]),
                    (OTHER, "other.gguf"),
                    ("llm/acme/kept", "kept.gguf"),
                    ("llm/acme/kept", "more.gguf"),
                    ("llm/acme/moving", "moving.gguf"),
                ];
                for (model_id, name) in names {
                    let file = lost.fixture.library_root.join(model_id).join(name);
                    let reads = std::fs::read(&file);
                    assert!(reads.is_ok(), "{when}: {}", file.display());
                }
                let row = lost.library().index().get(MODEL).unwrap().unwrap();
                assert_eq!(row.metadata["notes"], "chosen by hand", "{when}");
            } else {
                restart(&mut lost.fixture).await;
                lost.confirmed().await;
                lost.assert_forgotten().await;
                let left: Vec<_> = lost
                    .library()
                    .index()
                    .list_all()
                    .unwrap()
                    .into_iter()
                    .map(|record| record.id)
                    .collect();
                assert_eq!(left, ["llm/acme/kept", "llm/acme/moving"], "{when}");
            }
        }
    }
}

/// The drive is connected again between two steps of forgetting: it stops,
/// the volume stays, and nothing is lost. What had left is added again.
#[tokio::test]
async fn a_drive_that_returns_while_it_is_forgotten_stops_it() {
    // From the second time of the third step, only letting go is to come.
    for (step, time) in [(0, 1), (1, 1), (2, 1), (2, 2), (3, 1), (3, 2), (4, 1)] {
        let step = &STEPS[step];
        let Some(mut lost) = with_everything().await else {
            return;
        };
        let (.., confirmation) = lost.ask().await;
        let (away, drive) = (lost.away(), lost.fixture.drive.clone());
        let times = std::sync::atomic::AtomicUsize::new(0);
        let at = *step;
        *lock(&lost.library().volumes.at_step) = Some(Arc::new(move |now: &str| {
            if now == at && times.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1 == time {
                std::fs::rename(&away, &drive).unwrap();
            }
        }));
        match lost.forget(Some(&confirmation)).await.unwrap() {
            ForgetVolumeOutcome::Refused { code, reason } => {
                let told = [
                    VolumeRefusalCode::VolumeConnected,
                    VolumeRefusalCode::VolumeInUse,
                ];
                assert!(told.contains(&code), "{step}: {code:?}: {reason}");
                assert!(reason.contains("is connected"), "{step}: {reason}");
                if *step == "forget: model removed" {
                    assert!(reason.contains("already left"), "{step}: {reason}");
                    assert!(reason.contains("forgotten"), "{step}: {reason}");
                }
            }
            other => panic!("{step}: {other:?}"),
        }
        // The model that stays has its link and its home as before.
        let link = lost.fixture.library_root.join("llm/acme/kept/kept.gguf");
        assert!(is_link(&link), "{step} {time}");
        let home = lost.library().index().home_of("llm/acme/kept").unwrap();
        assert_eq!(home.unwrap().volume_id, lost.volume, "{step} {time}");
        restart(&mut lost.fixture).await;
        lost.library().read_volumes(true).unwrap();
        for (model_id, name) in [
            (MODEL, FILES[0]),
            (OTHER, "other.gguf"),
            ("llm/acme/kept", "kept.gguf"),
            ("llm/acme/kept", "more.gguf"),
            ("llm/acme/moving", "moving.gguf"),
        ] {
            let file = lost.fixture.library_root.join(model_id).join(name);
            assert!(std::fs::read(&file).is_ok(), "{step}: {}", file.display());
        }
        let row = lost.library().index().get(MODEL).unwrap().unwrap();
        assert_eq!(row.metadata["notes"], "chosen by hand", "{step}");
    }
}

/// A move to another volume stopped, the model went to this one, and this one
/// is lost: what the first move had copied may be the last of it.
#[tokio::test]
async fn a_copy_that_a_stopped_move_left_on_another_volume_is_kept() {
    for (phase, copied) in [(JournalPhase::Verified, 0), (JournalPhase::Copying, 1)] {
        let when = format!("{phase:?}");
        let Some(mut lost) = Lost::new().await else {
            return;
        };
        let third = lost.fixture.drive.with_file_name("third");
        std::fs::create_dir(&third).unwrap();
        let RegisterVolumeOutcome::Registered { volume } = lost
            .library()
            .register_library_volume(&third, Some("Third drive".into()), false)
            .await
            .unwrap()
        else {
            panic!("the third drive was refused");
        };
        lost.library().set_volume_crash_point(Some((phase, copied)));
        move_and_wait(lost.library(), MODEL, &volume.volume_id).await;
        lost.library().set_volume_crash_point(None);
        let third_away = third.with_file_name("third-away");
        std::fs::rename(&third, &third_away).unwrap();
        restart(&mut lost.fixture).await;
        let status = move_and_wait(lost.library(), MODEL, &lost.volume).await;
        assert_eq!(
            status.phase,
            ModelMovePhase::Completed,
            "{when}: {status:?}"
        );
        let copy = files_below(&third_away.join(VOLUME_STATE_DIR).join(STAGING_DIR));
        assert!(!copy.is_empty(), "{when}");

        // The other drive returns while the model's is away: its copy stays.
        lost.unplug().await;
        std::fs::rename(&third_away, &third).unwrap();
        restart(&mut lost.fixture).await;
        lost.library().recover_volume_moves().await.unwrap();
        let staging = third.join(VOLUME_STATE_DIR).join(STAGING_DIR);
        assert_eq!(files_below(&staging), copy, "{when}");

        let (removed, kept, confirmation) = lost.ask().await;
        assert!(removed.is_empty(), "{when}: {removed:?}");
        assert!(kept[0].reason.contains("Third drive"), "{when}: {kept:?}");
        let outcome = lost.forget(Some(&confirmation)).await.unwrap();
        assert!(
            matches!(outcome, ForgetVolumeOutcome::Forgotten { .. }),
            "{when}: {outcome:?}"
        );
        restart(&mut lost.fixture).await;
        lost.library().recover_volume_moves().await.unwrap();
        assert_eq!(files_below(&staging), copy, "{when}");
        assert!(lost.library().index().get(MODEL).unwrap().is_some());
        let report = lost.library().list_library_volumes().await.unwrap();
        assert!(!report.issues.is_empty(), "{when}");
    }
}

/// A note that is added after the question is saved too.
#[tokio::test]
async fn a_file_that_was_added_just_before_a_model_goes_is_saved() {
    let Some(mut lost) = Lost::homed().await else {
        return;
    };
    add_model(lost.library(), OTHER, &["other.gguf"]).await;
    move_and_wait(lost.library(), OTHER, &lost.volume).await;
    lost.unplug().await;
    let (removed, _, confirmation) = lost.ask().await;
    assert_eq!(removed, [OTHER, MODEL]);
    let note = lost.dir.join("note.txt");
    let added = std::sync::Once::new();
    *lock(&lost.library().volumes.at_step) = Some(Arc::new(move |now: &str| {
        if now == "forget: model removed" {
            added.call_once(|| std::fs::write(&note, "late").unwrap());
        }
    }));
    let outcome = lost.forget(Some(&confirmation)).await.unwrap();
    let ForgetVolumeOutcome::Forgotten { saved_to, .. } = outcome else {
        panic!("{outcome:?}");
    };
    let saved = only_folder(Path::new(&saved_to.unwrap()));
    let note = home_dir(&saved, MODEL).join("note.txt");
    assert_eq!(std::fs::read(note).unwrap(), b"late");
}

/// A cut-off copy goes when the drive has the file, also when nothing here
/// says how long that is.
#[tokio::test]
async fn a_cut_off_copy_of_a_home_without_hashes_is_removed() {
    let Some(mut lost) = Lost::homed().await else {
        return;
    };
    lost.library()
        .set_volume_crash_point(Some((JournalPhase::Copying, 1)));
    move_and_wait(lost.library(), MODEL, PRIMARY_VOLUME_ID).await;
    let journals = &lost.library().volumes.journals;
    let mut journal = journals.list().unwrap().remove(0);
    let name = journal.files[0].relative.clone();
    let staging = journals.primary_staging(&journal.move_id);
    let copy = std::fs::read(staging.join(&name)).unwrap();
    std::fs::write(staging.join(&name), &copy[..copy.len() - 1]).unwrap();
    let mut manifest = journals
        .read_manifest(&journal.payload_id)
        .unwrap()
        .unwrap();
    manifest.files.clear();
    journals.write_manifest(&manifest).unwrap();
    journal.files.clear();
    journals.write(&journal).unwrap();
    restart(&mut lost.fixture).await;
    lost.library().recover_volume_moves().await.unwrap();
    assert!(lost.library().volumes.journals.list().unwrap().is_empty());
    assert!(!staging.exists());
    for name in FILES {
        assert!(is_link(&lost.dir.join(name)), "{name}");
        assert_eq!(std::fs::read(lost.dir.join(name)).unwrap(), weights(name));
    }
}

/// A copy that was stopped, or that reads back with other content, goes by
/// itself while the file it was made from is the same.
#[tokio::test]
async fn a_copy_that_was_being_made_is_removed_while_its_source_is_the_same() {
    for same in [true, false] {
        let Some(mut lost) = Lost::homed().await else {
            return;
        };
        lost.library()
            .set_volume_crash_point(Some((JournalPhase::Copying, 1)));
        move_and_wait(lost.library(), MODEL, PRIMARY_VOLUME_ID).await;
        let journals = &lost.library().volumes.journals;
        let mut journal = journals.list().unwrap().remove(0);
        assert_eq!(journal.copying, None);
        let name = journal.files.remove(0).relative;
        let on_drive = home_dir(&lost.fixture.drive, MODEL).join(&name);
        journal.copying = Some(Copying {
            relative: name.clone(),
            there: name.clone(),
            before: homes::seen(&on_drive).unwrap(),
        });
        // The drive has another device number after each connection.
        if let Some((_, Some(identity))) = journal.copying.as_mut().map(|now| &mut now.before) {
            identity.dev += 1;
        }
        journals.write(&journal).unwrap();
        let staging = journals.primary_staging(&journal.move_id);
        let old = std::fs::read(&on_drive).unwrap();
        std::fs::write(staging.join(&name), vec![0; old.len()]).unwrap();
        if !same {
            std::fs::write(&on_drive, [&old[..], b"new"].concat()).unwrap();
        }
        restart(&mut lost.fixture).await;
        lost.library().recover_volume_moves().await.unwrap();
        assert_eq!(staging.exists(), !same);
        assert!(std::fs::read(lost.dir.join(&name)).is_ok());
    }
}

/// A move back writes down which file it copies, before it does.
#[tokio::test]
async fn a_move_back_records_the_file_it_is_copying() {
    let Some(lost) = Lost::homed().await else {
        return;
    };
    let home = home_dir(&lost.fixture.drive, MODEL);
    let recorded = Arc::new(StdMutex::new(Vec::new()));
    let (seen, library) = (Arc::clone(&recorded), lost.library().clone());
    *lock(&lost.library().volumes.at_step) = Some(Arc::new(move |now: &str| {
        if now == "move back: copying" {
            let journal = library.volumes.journals.list().unwrap().remove(0);
            let copying = journal.copying.unwrap();
            let is_source = homes::is_still(&home.join(&copying.there), &copying.before);
            lock(&seen).push((copying.relative, is_source));
        }
    }));
    let status = move_and_wait(lost.library(), MODEL, PRIMARY_VOLUME_ID).await;
    assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
    // It holds the library.
    *lock(&lost.library().volumes.at_step) = None;
    let mut recorded = std::mem::take(&mut *lock(&recorded));
    recorded.sort();
    assert_eq!(recorded, FILES.map(|name| (PathBuf::from(name), true)));
}

/// The drive has another version of a file, longer and with an older time than
/// the move: what was copied of the old version is the last of it.
#[tokio::test]
async fn an_unlisted_copy_of_another_version_is_kept() {
    let Some(mut lost) = Lost::homed().await else {
        return;
    };
    lost.library()
        .set_volume_crash_point(Some((JournalPhase::Copying, 1)));
    move_and_wait(lost.library(), MODEL, PRIMARY_VOLUME_ID).await;
    let journals = &lost.library().volumes.journals;
    let mut journal = journals.list().unwrap().remove(0);
    let name = journal.files.remove(0).relative;
    journals.write(&journal).unwrap();
    let copy = journals.primary_staging(&journal.move_id).join(&name);
    let old = std::fs::read(&copy).unwrap();
    let on_drive = home_dir(&lost.fixture.drive, MODEL).join(&name);
    std::fs::write(&on_drive, [b"new", old.as_slice()].concat()).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&on_drive)
        .unwrap()
        .set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000))
        .unwrap();
    restart(&mut lost.fixture).await;
    lost.library().recover_volume_moves().await.unwrap();
    assert_eq!(std::fs::read(&copy).unwrap(), old);
}

/// A move back from another drive stopped, the model got another version and
/// went to the drive that is lost: what came back of the old one stays.
#[tokio::test]
async fn a_copy_on_its_way_back_from_another_volume_is_kept() {
    let Some(mut lost) = Lost::homed().await else {
        return;
    };
    let library = lost.library();
    let mut journal = new_journal(
        JournalKind::ToPrimary,
        MODEL,
        &lost.dir,
        "a-volume-that-was-removed",
        &lost.fixture.drive.with_file_name("other"),
        "payload",
        1,
    );
    let staging = library.volumes.journals.primary_staging(&journal.move_id);
    std::fs::create_dir_all(&staging).unwrap();
    std::fs::write(staging.join(FILES[0]), b"an older version").unwrap();
    journal.phase = JournalPhase::Verified;
    journal.files = vec![not_verified(FILES[0].into(), 16)];
    library.volumes.journals.write(&journal).unwrap();
    lost.unplug().await;
    let (removed, kept, _) = lost.ask().await;
    assert!(removed.is_empty(), "{removed:?}");
    assert!(names(&kept[0].reason, &staging), "{kept:?}");
    let copy = std::fs::read(staging.join(FILES[0])).unwrap();
    assert_eq!(copy, b"an older version");
}

#[cfg(target_os = "linux")]
mod killed {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    const PLACE: &str = "PUMAS_TEST_FORGET_PLACE";
    const VOLUME: &str = "PUMAS_TEST_FORGET_VOLUME";
    const HERE: &str =
        "model_library::library::volume_moves::volume_forget_tests::killed::forget_until_killed";

    #[tokio::test]
    #[ignore = "started by a_killed_forgetting_is_repeated"]
    async fn forget_until_killed() {
        let (Some(top), Ok(volume)) = (std::env::var_os(PLACE), std::env::var(VOLUME)) else {
            return;
        };
        let top = PathBuf::from(top);
        let library = open_library(&top.join("library"), &top.join("downloads")).await;
        library.allow_same_filesystem_volumes_for_tests();
        let asked = library.forget_library_volume(&volume, None).await.unwrap();
        let ForgetVolumeOutcome::NeedsConfirmation { confirmation, .. } = asked else {
            panic!("{asked:?}");
        };
        library
            .forget_library_volume(&volume, Some(confirmation))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_killed_forgetting_is_repeated() {
        let runs = STEPS.iter().map(|step| (*step, false));
        for (step, comes_back) in runs.chain([("forget: model kept", true)]) {
            let mut lost = with_everything().await.unwrap();
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .args(["--exact", HERE, "--ignored", "--nocapture"])
                .env(PLACE, lost.fixture._temp.path())
                .env(VOLUME, &lost.volume);
            if !step.is_empty() {
                command.env("PUMAS_TEST_KILL_AT", step);
            }
            let output = command.output().unwrap();
            let error = String::from_utf8_lossy(&output.stderr);
            if step.is_empty() {
                assert!(output.status.success(), "{error}");
                restart(&mut lost.fixture).await;
            } else {
                assert_eq!(output.status.signal(), Some(9), "{step}: {error}");
                if comes_back {
                    lost.plug_in().await;
                    lost.library().read_volumes(true).unwrap();
                    let kept = lost.fixture.library_root.join("llm/acme/kept");
                    assert!(is_link(&kept.join("kept.gguf")));
                    assert!(std::fs::read(kept.join("kept.gguf")).is_ok());
                    continue;
                }
                restart(&mut lost.fixture).await;
                let report = lost.library().list_library_volumes().await.unwrap();
                for home in lost.library().index().homes().unwrap() {
                    let told = report.placements.iter().any(|placement| {
                        placement.model_id == home.model_id
                            && placement.changes_refused.is_some()
                            && placement.deletion_refused.is_some()
                    });
                    let refused = lost.library().require_changeable(&home.model_id).await;
                    assert!(refused.is_err(), "{step}: {}", home.model_id);
                    assert!(told, "{step}: {} is not in the report", home.model_id);
                }
                lost.confirmed().await;
            }
            lost.assert_forgotten().await;
            for (model_id, name) in [
                ("llm/acme/kept", "more.gguf"),
                ("llm/acme/moving", "moving.gguf"),
            ] {
                let file = lost.fixture.library_root.join(model_id).join(name);
                assert!(is_regular(&file), "{step}: {name}");
            }
        }
    }
}
