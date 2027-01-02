//! Models at home on a volume (ADR 0019 §2 to §6), on two folders that stand
//! for two drives: where each change goes, what a volume that is away
//! refuses, what a returning volume brings, and moves stopped at each step.
#![cfg(unix)]

use super::volume_homes::*;
use super::volume_test_fixture::*;
use super::*;
use crate::index::VolumeIndex;
use crate::model_library::volumes::filesystem::FilesystemFacts;
use crate::model_library::volumes::homes::{ModelFiles, METADATA};
use crate::model_library::volumes::{
    LibraryVolumeIssueCode, VolumeRecordsChoice, VolumeRecordsOutcome, INDEX_FILENAME,
};
use std::collections::BTreeMap;

const FILES: [&str; 2] = ["model.gguf", "sub/mmproj-model.gguf"];

/// Every file below `root` with its content, links with their targets.
pub(super) fn tree(root: &Path) -> BTreeMap<PathBuf, String> {
    WalkDir::new(root)
        .into_iter()
        .map(|entry| entry.unwrap())
        .filter(|entry| !entry.file_type().is_dir())
        .map(|entry| {
            let content = if entry.file_type().is_symlink() {
                format!("-> {}", std::fs::read_link(entry.path()).unwrap().display())
            } else {
                hex::encode(sha2::Digest::finalize(sha2::Digest::chain_update(
                    <sha2::Sha256 as sha2::Digest>::new(),
                    std::fs::read(entry.path()).unwrap(),
                )))
            };
            (
                entry.path().strip_prefix(root).unwrap().to_path_buf(),
                content,
            )
        })
        .collect()
}

pub(super) struct Homed {
    pub(super) fixture: Fixture,
    pub(super) volume: String,
    pub(super) dir: PathBuf,
}

impl Homed {
    pub(super) async fn new() -> Self {
        let fixture = fixture().await;
        let volume = register(&fixture).await;
        let dir = add_model(&fixture.library, MODEL, &FILES).await;
        fixture
            .library
            .submit_model_review(
                MODEL,
                serde_json::json!({"notes": "chosen by hand"}),
                "tester",
                None,
            )
            .await
            .unwrap();
        fixture
            .library
            .index()
            .set_link_exclusion(MODEL, "comfyui", true)
            .unwrap();
        let status = move_and_wait(&fixture.library, MODEL, &volume).await;
        assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
        Self {
            fixture,
            volume,
            dir,
        }
    }

    pub(super) fn root(&self) -> PathBuf {
        self.fixture.drive.canonicalize().unwrap()
    }

    pub(super) fn home(&self) -> PathBuf {
        home_dir(&self.root(), MODEL)
    }

    fn library(&self) -> &ModelLibrary {
        &self.fixture.library
    }

    fn away(&self) -> PathBuf {
        self.fixture.drive.with_file_name("drive-away")
    }

    fn unplug(&self) {
        std::fs::rename(&self.fixture.drive, self.away()).unwrap();
    }

    fn plug_in(&self) {
        std::fs::rename(self.away(), &self.fixture.drive).unwrap();
    }

    async fn report(&self) -> LibraryVolumesReport {
        self.library().list_library_volumes().await.unwrap()
    }

    async fn codes(&self) -> Vec<LibraryVolumeIssueCode> {
        self.report()
            .await
            .issues
            .iter()
            .map(|issue| issue.code)
            .collect()
    }

    /// Both drives hold the same records and the same small files.
    fn agree(&self) {
        both_agree(self.library(), &self.root(), MODEL);
    }

    fn details(&self) -> ModelMetadata {
        crate::metadata::atomic_read_json(&self.dir.join(METADATA))
            .unwrap()
            .unwrap()
    }

    async fn note(&self, text: &str) -> Result<()> {
        let text = text.to_string();
        self.library()
            .update_metadata(&self.dir, move |metadata| metadata.notes = Some(text))
            .await?;
        self.library().index_model_dir(&self.dir).await
    }
}

pub(super) fn both_agree(library: &ModelLibrary, root: &Path, model_id: &str) {
    let there = VolumeIndex::open_to_read(&volume_library(root)).unwrap();
    let theirs = there.records(model_id).unwrap();
    let ours = library.index().records(model_id).unwrap();
    assert!(theirs.present(), "{model_id} is recorded on its volume");
    assert!(theirs.same(&ours), "{theirs:#?}\n{ours:#?}");
    let (main, home) = (
        library.library_root().join(model_id),
        home_dir(root, model_id),
    );
    let files = ModelFiles::read(&home).unwrap();
    assert!(files.placed.is_empty() && files.foreign.is_empty());
    for (relative, weight) in &files.regular {
        if *weight {
            assert_eq!(
                std::fs::read_link(main.join(relative)).unwrap(),
                home.join(relative)
            );
        } else {
            assert_eq!(
                std::fs::read(main.join(relative)).unwrap(),
                std::fs::read(home.join(relative)).unwrap(),
                "{}",
                relative.display()
            );
        }
    }
    let mut details: Value = crate::metadata::atomic_read_json(&main.join(METADATA))
        .unwrap()
        .unwrap();
    crate::index::portable_metadata(model_id, &mut details);
    let there: Value = crate::metadata::atomic_read_json(&home.join(METADATA))
        .unwrap()
        .unwrap();
    assert_eq!(details, there);
}

#[tokio::test]
async fn a_moved_model_is_complete_on_its_volume_and_every_edit_reaches_it() {
    let homed = Homed::new().await;
    homed.agree();
    for name in FILES {
        assert!(is_regular(&homed.home().join(name)), "{name}");
    }
    assert!(is_regular(&homed.home().join("config.json")));
    assert!(homed
        .fixture
        .library_root
        .join(".pumas-volumes")
        .join(INDEX_BACKUP)
        .is_file());

    homed.note("edited there").await.unwrap();
    homed.agree();
    assert_eq!(homed.details().notes.as_deref(), Some("edited there"));
    homed
        .library()
        .submit_model_review(MODEL, serde_json::json!({"family": "other"}), "me", None)
        .await
        .unwrap();
    homed.agree();
    homed
        .library()
        .reset_model_review(MODEL, "me", None)
        .await
        .unwrap();
    homed.agree();
    homed
        .library()
        .set_model_category(MODEL, Some(ModelType::Vlm))
        .await
        .unwrap();
    homed.agree();
    homed
        .library()
        .save_overrides(&homed.dir, &ModelOverrides::default())
        .await
        .unwrap();
    assert!(homed.home().join("overrides.json").is_file());
    // A file written into the library's folder goes along with the next look.
    std::fs::write(homed.dir.join("README.md"), "a card").unwrap();
    std::fs::write(homed.dir.join("config.json"), "{\"new\":1}").unwrap();
    homed.library().index_model_dir(&homed.dir).await.unwrap();
    assert_eq!(
        std::fs::read(homed.home().join("README.md")).unwrap(),
        b"a card"
    );
    homed.agree();

    // Nothing to do: nothing is written.
    let before = tree(&homed.root());
    homed.library().read_volumes(true).unwrap();
    homed.library().rebuild_index().await.unwrap();
    homed.library().read_volumes(true).unwrap();
    assert_eq!(tree(&homed.root()), before);
}

#[tokio::test]
async fn nothing_about_a_model_changes_while_its_volume_is_away_or_read_only() {
    let homed = Homed::new().await;
    let library = homed.library();
    let refuses = |library: ModelLibrary, dir: PathBuf, expected: &'static str| async move {
        let review = serde_json::json!({"notes": "x"});
        let errors = [
            library
                .update_metadata(&dir, |metadata| metadata.notes = Some("x".into()))
                .await
                .unwrap_err(),
            library
                .save_overrides(&dir, &ModelOverrides::default())
                .await
                .unwrap_err(),
            library
                .submit_model_review(MODEL, review, "me", None)
                .await
                .unwrap_err(),
            library
                .reset_model_review(MODEL, "me", None)
                .await
                .unwrap_err(),
            library
                .set_model_category(MODEL, Some(ModelType::Vlm))
                .await
                .unwrap_err(),
            library.delete_model(MODEL, true).await.unwrap_err(),
            library
                .index()
                .set_link_exclusion(MODEL, "krita", true)
                .unwrap_err(),
        ];
        for error in errors {
            assert!(is_volume_refusal(&error), "{error:?}");
            assert!(error.to_string().contains(expected), "{error}");
        }
    };
    let files = tree(&homed.fixture.library_root.join("llm"));
    let row = library.index().records(MODEL).unwrap();
    homed.unplug();
    refuses(library.clone(), homed.dir.clone(), "not available").await;
    let report = homed.report().await;
    let placement = &report.placements[0];
    for refusal in [&placement.changes_refused, &placement.deletion_refused] {
        assert_eq!(
            refusal.as_ref().unwrap().code,
            VolumeRefusalCode::VolumeOffline
        );
    }
    // Work nobody asked for passes over the model.
    library.index_model_dir(&homed.dir).await.unwrap();
    library.rebuild_index().await.unwrap();
    library.redetect_all_model_types().await.unwrap();
    library.cleanup_duplicate_repo_entries().unwrap();
    assert_eq!(tree(&homed.fixture.library_root.join("llm")), files);
    assert!(library.index().records(MODEL).unwrap().same(&row));

    homed.plug_in();
    library.set_filesystem_probe(FilesystemProbe {
        facts: |_| FilesystemFacts {
            read_only: true,
            ..FilesystemFacts::default()
        },
        ..FilesystemProbe::SYSTEM
    });
    let before = tree(&homed.root());
    refuses(library.clone(), homed.dir.clone(), "read-only").await;
    library.rebuild_index().await.unwrap();
    assert!(library.get_primary_model_file(MODEL).unwrap().exists());
    let report = homed.report().await;
    let refused = report.volumes[1].changes_refused.as_ref().unwrap();
    assert_eq!(refused.code, VolumeRefusalCode::NotWritable);
    assert_eq!(report.placements[0].changes_refused.as_ref(), Some(refused));
    // A migration of the library would give it another ID.
    assert!(library.volume_move_holds(MODEL, &homed.dir));
    assert_eq!(tree(&homed.root()), before);

    library.set_filesystem_probe(FilesystemProbe::SYSTEM);
    assert!(!library.volume_move_holds(MODEL, &homed.dir));
    library
        .set_link_exclusion(MODEL, "krita", true)
        .await
        .unwrap();
    homed.note("back").await.unwrap();
    homed.agree();
}

/// What another computer does with the drive: the drive's own library is
/// opened alone, and a change is made there.
fn edit_elsewhere(root: &Path, model_id: &str, notes: &str) {
    let index = crate::index::ModelIndex::new(volume_library(root).join(INDEX_FILENAME)).unwrap();
    let mut record = index.get(model_id).unwrap().unwrap();
    record.metadata["notes"] = notes.into();
    index.change_as_another_library(&record).unwrap();
}

/// The drive goes away after a model was moved back and before its home is
/// removed. What another computer changes there meanwhile is not lost.
#[tokio::test]
async fn a_home_that_waits_for_removal_is_read_again_first() {
    let stopped = || async {
        let homed = Homed::new().await;
        homed
            .library()
            .set_volume_crash_point(Some((JournalPhase::Cleaning, 0)));
        let status = move_and_wait(homed.library(), MODEL, PRIMARY_VOLUME_ID).await;
        assert_eq!(status.phase, ModelMovePhase::Interrupted, "{status:?}");
        homed
    };
    let mut homed = stopped().await;
    edit_elsewhere(&homed.root(), MODEL, "edited elsewhere");
    restart(&mut homed.fixture).await;
    let there = VolumeIndex::open_to_read(&volume_library(&homed.root())).unwrap();
    let kept = format!("{:?}", there.records(MODEL).unwrap());
    assert!(kept.contains("edited elsewhere"), "{kept}");
    let report = homed.report().await;
    let folder = homed.home();
    // An edit here would replace the one made there.
    homed.note("edited here").await.unwrap_err();
    let there = VolumeIndex::open_to_read(&volume_library(&homed.root())).unwrap();
    let kept = format!("{:?}", there.records(MODEL).unwrap());
    assert!(kept.contains("edited elsewhere"), "{kept}");
    assert!(
        report
            .issues
            .iter()
            .any(|issue| issue.reason.contains(folder.to_str().unwrap())),
        "{:?}",
        report.issues
    );
    std::fs::remove_dir_all(folder).unwrap();
    restart(&mut homed.fixture).await;
    assert!(homed.library().volumes.journals.list().unwrap().is_empty());

    // It can still be deleted, with what is left of its home.
    let mut homed = stopped().await;
    edit_elsewhere(&homed.root(), MODEL, "edited elsewhere");
    restart(&mut homed.fixture).await;
    homed.library().delete_model(MODEL, false).await.unwrap();
    assert!(!homed.home().exists());
    assert!(homed.library().volumes.journals.list().unwrap().is_empty());

    // Another choice made there is not in the library, and is told.
    let mut homed = stopped().await;
    let index =
        crate::index::ModelIndex::new(volume_library(&homed.root()).join(INDEX_FILENAME)).unwrap();
    index.set_link_exclusion(MODEL, "comfyui", false).unwrap();
    drop(index);
    restart(&mut homed.fixture).await;
    assert!(homed.home().exists());

    let mut homed = stopped().await;
    let weight = homed.home().join(FILES[0]);
    let retrained = vec![7; weights(FILES[0]).len()];
    std::fs::write(&weight, &retrained).unwrap();
    restart(&mut homed.fixture).await;
    assert_eq!(std::fs::read(&weight).unwrap(), retrained);
    assert_eq!(
        std::fs::read(homed.dir.join(FILES[0])).unwrap(),
        weights(FILES[0])
    );
}

/// A move back that stopped while switching leaves the records to its end.
/// Until then no write, not even one of background work that asks nobody
/// first, may replace what another computer changed on the drive meanwhile.
#[tokio::test]
async fn nothing_is_written_while_a_move_back_waits_in_the_middle_of_its_switch() {
    let mut homed = Homed::new().await;
    homed
        .library()
        .set_volume_crash_point(Some((JournalPhase::Switching, 1)));
    let status = move_and_wait(homed.library(), MODEL, PRIMARY_VOLUME_ID).await;
    assert_eq!(status.phase, ModelMovePhase::Interrupted, "{status:?}");
    let mut record = homed.library().index().get(MODEL).unwrap().unwrap();
    record.metadata["notes"] = "by background work".into();
    let refused = homed.library().index().upsert(&record).unwrap_err();
    assert!(refused.to_string().contains("being switched"), "{refused}");
    edit_elsewhere(&homed.root(), MODEL, "edited elsewhere");
    homed.library().read_volumes(true).unwrap();
    let refused = homed.library().index().upsert(&record).unwrap_err();
    assert!(refused.to_string().contains("not finished"), "{refused}");
    homed.note("by a person").await.unwrap_err();
    assert!(kept_there(&homed).contains("edited elsewhere"));

    let report = homed.report().await;
    let placement = &report.placements[0];
    assert!(placement.changes_refused.is_some(), "{placement:?}");
    restart(&mut homed.fixture).await;
    // The move back is over, and the volume keeps the edit until a person
    // looked at it.
    assert!(kept_there(&homed).contains("edited elsewhere"));
    let report = homed.report().await;
    assert_eq!(report.placements[0].volume_id, PRIMARY_VOLUME_ID);
    assert!(report.placements[0].changes_refused.is_some());
}

fn kept_there(homed: &Homed) -> String {
    let there = VolumeIndex::open_to_read(&volume_library(&homed.root())).unwrap();
    format!("{:?}", there.records(MODEL).unwrap())
}

/// A model that is on the main drive again, with its former copy waiting for
/// removal, says that it takes no edits before one is tried, and nobody is
/// told to move it to where it is.
#[tokio::test]
async fn a_model_moved_back_whose_former_copy_is_kept_says_what_is_refused() {
    let mut homed = Homed::new().await;
    homed
        .library()
        .set_volume_crash_point(Some((JournalPhase::Cleaning, 0)));
    move_and_wait(homed.library(), MODEL, PRIMARY_VOLUME_ID).await;
    edit_elsewhere(&homed.root(), MODEL, "edited elsewhere");
    restart(&mut homed.fixture).await;

    let report = homed.report().await;
    let [placement] = report.placements.as_slice() else {
        panic!("{:?}", report.placements);
    };
    assert_eq!(placement.volume_id, PRIMARY_VOLUME_ID);
    assert_eq!(placement.state, ModelPlacementState::Online);
    assert!(placement.deletion_refused.is_none());
    let said = &placement.changes_refused.as_ref().unwrap().reason;
    let refused = homed.note("edited here").await.unwrap_err().to_string();
    assert!(refused.contains(said.as_str()), "{refused} / {said}");

    for away in [false, true] {
        if away {
            homed.unplug();
            let report = homed.report().await;
            let refused = report.placements[0].deletion_refused.as_ref().unwrap();
            assert_eq!(refused.code, VolumeRefusalCode::VolumeOffline);
            let tried = homed.library().delete_model(MODEL, false).await;
            assert!(tried.is_err(), "{tried:?}");
        }
        let removed = homed
            .library()
            .unregister_library_volume(&homed.volume)
            .await
            .unwrap();
        let UnregisterVolumeOutcome::Refused { code, reason, .. } = removed else {
            panic!("{removed:?}");
        };
        assert_eq!(code, VolumeRefusalCode::VolumeInUse);
        assert!(reason.contains(MODEL), "{reason}");
        assert!(!reason.contains("move them to"), "{reason}");
    }
    homed.plug_in();
}

/// A move that stopped before the first file of the model became a link is
/// shown as stopped, not as a model on the main drive.
#[tokio::test]
async fn a_move_that_stopped_before_its_first_link_is_shown_as_stopped() {
    let homed = Homed::new().await;
    let other = "llm/acme/other";
    add_model(homed.library(), other, &["other.gguf"]).await;
    *lock(&homed.library().volumes.stop_at) = Some("move out: switch recorded".into());
    let status = move_and_wait(homed.library(), other, &homed.volume).await;
    assert_eq!(status.phase, ModelMovePhase::Interrupted, "{status:?}");
    homed.unplug();

    let report = homed.report().await;
    let placement = report
        .placements
        .iter()
        .find(|placement| placement.model_id == other)
        .unwrap();
    assert_eq!(placement.volume_id, PRIMARY_VOLUME_ID);
    assert_eq!(placement.state, ModelPlacementState::Interrupted);
    assert!(placement.reason.is_some());
    assert!(placement.changes_refused.is_some());
    assert!(placement.deletion_refused.is_some());
    homed
        .library()
        .delete_model(other, false)
        .await
        .unwrap_err();
    homed.plug_in();
}

#[tokio::test]
async fn a_returning_volume_replaces_adds_and_reports() {
    let homed = Homed::new().await;
    let other = "llm/acme/other";
    let other_dir = add_model(homed.library(), other, &["other.gguf"]).await;
    move_and_wait(homed.library(), other, &homed.volume).await;
    homed.unplug();
    // On another computer: one is edited, one removed, and one added.
    let away = homed.away();
    edit_elsewhere(&away, MODEL, "edited elsewhere");
    std::fs::write(home_dir(&away, MODEL).join("config.json"), "{\"there\":1}").unwrap();
    std::fs::remove_dir_all(home_dir(&away, other)).unwrap();
    homed.plug_in();

    let report = homed.report().await;
    assert_eq!(homed.details().notes.as_deref(), Some("edited elsewhere"));
    assert_eq!(
        homed
            .library()
            .index()
            .get(MODEL)
            .unwrap()
            .unwrap()
            .metadata["notes"],
        "edited elsewhere"
    );
    assert_eq!(
        std::fs::read_to_string(homed.dir.join("config.json")).unwrap(),
        "{\"there\":1}"
    );
    homed.agree();
    let gone = report
        .issues
        .iter()
        .find(|issue| issue.code == LibraryVolumeIssueCode::ModelGone)
        .unwrap();
    assert_eq!(gone.model_id.as_deref(), Some(other));
    // It stays listed until a person deletes it.
    assert!(homed.library().index().get(other).unwrap().is_some());
    homed.library().delete_model(other, false).await.unwrap();
    assert!(!other_dir.exists());
    homed.library().read_volumes(true).unwrap();
    assert!(homed.codes().await.is_empty());
    homed.agree();
}

#[tokio::test]
async fn an_older_copy_of_a_volume_changes_nothing_until_a_person_chooses() {
    for keep in [VolumeRecordsChoice::Volume, VolumeRecordsChoice::Library] {
        let homed = Homed::new().await;
        homed.note("first").await.unwrap();
        // A backup of the drive, restored after more edits.
        let backup = homed.fixture.drive.with_file_name("backup");
        let copied = std::process::Command::new("cp")
            .arg("-a")
            .arg(&homed.fixture.drive)
            .arg(&backup)
            .status()
            .unwrap();
        assert!(copied.success());
        homed.note("second").await.unwrap();
        homed.unplug();
        std::fs::rename(&backup, &homed.fixture.drive).unwrap();

        let report = homed.report().await;
        let refused = report.volumes[1].changes_refused.clone().unwrap();
        assert_eq!(refused.code, VolumeRefusalCode::RecordsDiverged);
        assert!(homed
            .codes()
            .await
            .contains(&LibraryVolumeIssueCode::RecordsDiverged));
        assert_eq!(homed.details().notes.as_deref(), Some("second"));
        assert!(homed
            .library()
            .get_primary_model_file(MODEL)
            .unwrap()
            .exists());
        let before = tree(&homed.root());
        let error = homed.note("third").await.unwrap_err();
        assert!(is_volume_refusal(&error), "{error}");
        assert_eq!(tree(&homed.root()), before);

        let chosen = homed
            .library()
            .choose_library_volume_records(&homed.volume, keep)
            .await
            .unwrap();
        assert!(
            matches!(chosen, VolumeRecordsOutcome::Chosen { .. }),
            "{chosen:?}"
        );
        let expected = match keep {
            VolumeRecordsChoice::Volume => "first",
            VolumeRecordsChoice::Library => "second",
        };
        assert_eq!(homed.details().notes.as_deref(), Some(expected));
        homed.agree();
        homed.note("third").await.unwrap();
        homed.agree();
        let again = homed
            .library()
            .choose_library_volume_records(&homed.volume, keep)
            .await
            .unwrap();
        assert!(matches!(
            again,
            VolumeRecordsOutcome::Refused {
                code: VolumeRefusalCode::RecordsNotDiverged,
                ..
            }
        ));
    }
}

#[tokio::test]
async fn a_volume_of_a_library_that_is_gone_brings_its_models_along() {
    let homed = Homed::new().await;
    let elsewhere = tempfile::tempdir().unwrap();
    let downloads = elsewhere.path().join("downloads");
    std::fs::create_dir(&downloads).unwrap();
    let library = open_library(&elsewhere.path().join("library"), &downloads).await;
    library.allow_same_filesystem_volumes_for_tests();
    // The same name here is another model.
    let same_name = "llm/acme/same";
    add_model(&library, same_name, &["same.gguf"]).await;
    add_model(homed.library(), same_name, &["same.gguf"]).await;
    move_and_wait(homed.library(), same_name, &homed.volume).await;
    let outcome = library
        .register_library_volume(&homed.fixture.drive, None, true)
        .await
        .unwrap();
    assert!(
        matches!(outcome, RegisterVolumeOutcome::Refused { .. }),
        "its own library still uses it: {outcome:?}"
    );
    let kept = tree(&homed.home());
    // Its library is gone. The other one is a copy from before the models
    // were added, which knows the volume.
    let state = library.library_root().join(".pumas-volumes");
    std::fs::create_dir_all(&state).unwrap();
    let copied = std::process::Command::new("cp")
        .arg("-a")
        .arg(homed.fixture.library_root.join(".pumas-volumes/payloads"))
        .arg(&state)
        .status()
        .unwrap();
    assert!(copied.success());
    std::fs::remove_dir_all(&homed.fixture.library_root).unwrap();
    let outcome = library
        .register_library_volume(&homed.fixture.drive, None, true)
        .await
        .unwrap();
    assert!(
        matches!(outcome, RegisterVolumeOutcome::Registered { .. }),
        "{outcome:?}"
    );
    both_agree(&library, &homed.root(), MODEL);
    let brought = library.index().get(MODEL).unwrap().unwrap();
    assert_eq!(brought.metadata["notes"], "chosen by hand");
    assert!(library.index().is_link_excluded(MODEL, "comfyui").unwrap());
    let mut now = tree(&homed.home());
    let mut before = kept;
    now.remove(Path::new(METADATA));
    before.remove(Path::new(METADATA));
    assert_eq!(now, before);
    // The model that was here stays the one in use.
    assert!(is_regular(
        &library.library_root().join(same_name).join("same.gguf")
    ));
    let report = library.list_library_volumes().await.unwrap();
    let double = report
        .issues
        .iter()
        .find(|issue| issue.code == LibraryVolumeIssueCode::ModelOnTwoVolumes)
        .unwrap();
    assert_eq!(double.model_id.as_deref(), Some(same_name));
    assert!(double.bytes.unwrap() > 0);
}

#[tokio::test]
async fn a_weight_of_another_size_is_reported_and_not_used() {
    let homed = Homed::new().await;
    homed.unplug();
    std::fs::write(home_dir(&homed.away(), MODEL).join("model.gguf"), b"other").unwrap();
    homed.report().await;
    homed.plug_in();
    assert!(homed
        .codes()
        .await
        .contains(&LibraryVolumeIssueCode::FilesDiffer));
    assert!(homed.library().get_primary_model_file(MODEL).is_none());
    let error = homed
        .library()
        .resolve_model_execution_descriptor(MODEL)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("were recorded"), "{error}");
    let report = homed.report().await;
    assert_eq!(report.placements[0].state, ModelPlacementState::Offline);
    assert!(report.placements[0]
        .reason
        .as_ref()
        .unwrap()
        .contains("bytes"));
    assert_eq!(
        std::fs::read(homed.home().join("model.gguf")).unwrap(),
        b"other",
        "nothing is changed"
    );
}

/// As on Windows while a program has one of its files open.
#[tokio::test]
async fn a_renamed_model_whose_folder_cannot_follow_yet_is_not_called_gone() {
    use std::os::unix::fs::PermissionsExt;

    let homed = Homed::new().await;
    let new_id = "llm/acme/renamed";
    let new_dir = homed.fixture.library_root.join(new_id);
    let parent = homed.home().parent().unwrap().to_path_buf();
    let allow = |mode| {
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    allow(0o555);
    if std::fs::write(parent.join("probe"), b"").is_ok() {
        return; // This user may write anywhere.
    }
    std::fs::rename(&homed.dir, &new_dir).unwrap();
    let _ = homed.library().index_model_dir(&new_dir).await;
    read_again(&homed);
    let codes = homed.codes().await;
    allow(0o755);
    assert!(
        !codes.contains(&LibraryVolumeIssueCode::ModelGone),
        "{codes:?}"
    );
    assert!(!codes.is_empty(), "it says what is wrong");
    reads_whole(&new_dir, "through the links");
    read_again(&homed);
    both_agree(homed.library(), &homed.root(), new_id);
    assert!(homed.codes().await.is_empty());
}

#[tokio::test]
async fn a_renamed_model_keeps_its_home_under_its_new_name() {
    let homed = Homed::new().await;
    let new_id = "llm/acme/renamed";
    let new_dir = homed.fixture.library_root.join(new_id);
    // Stopped between the records and the folder, too.
    std::fs::rename(&homed.dir, &new_dir).unwrap();
    homed.library().index_model_dir(&new_dir).await.unwrap();
    assert!(!homed.home().exists());
    both_agree(homed.library(), &homed.root(), new_id);
    assert!(homed.library().index().home_of(MODEL).unwrap().is_none());
    assert_eq!(
        homed
            .library()
            .index()
            .get(new_id)
            .unwrap()
            .unwrap()
            .metadata["notes"],
        "chosen by hand"
    );
    assert!(homed.codes().await.is_empty());
}

#[tokio::test]
async fn a_model_whose_files_another_uses_stays() {
    let homed = Homed::new().await;
    let copy = "llm/acme/copied";
    let copy_dir = add_model(homed.library(), copy, &["model.gguf"]).await;
    std::fs::remove_file(copy_dir.join("model.gguf")).unwrap();
    std::os::unix::fs::symlink(
        std::fs::read_link(homed.dir.join("model.gguf")).unwrap(),
        copy_dir.join("model.gguf"),
    )
    .unwrap();
    let error = homed
        .library()
        .delete_model(MODEL, false)
        .await
        .unwrap_err();
    assert!(error.to_string().contains(copy), "{error}");
    let (_, reason) = refused(homed.library(), MODEL, PRIMARY_VOLUME_ID).await;
    assert!(reason.contains(copy), "{reason}");
    // The other one can get its own copy, and then nothing is in the way.
    let status = move_and_wait(homed.library(), copy, PRIMARY_VOLUME_ID).await;
    assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
    homed.agree();
    homed.library().delete_model(MODEL, false).await.unwrap();
    assert!(!homed.home().exists());
    assert!(is_regular(&copy_dir.join("model.gguf")));
}

#[tokio::test]
async fn an_added_weight_and_an_unknown_file_go_along_and_come_back() {
    let homed = Homed::new().await;
    put_weight(&homed.dir.join("extra.safetensors"), &weights("extra"));
    std::fs::write(homed.dir.join("notes.zzz"), b"mine").unwrap();
    std::fs::create_dir_all(homed.dir.join(".hidden")).unwrap();
    std::fs::write(homed.dir.join(".hidden/keep"), b"hidden").unwrap();
    std::os::unix::fs::symlink("/etc/hostname", homed.dir.join("elsewhere")).unwrap();
    // Found as any change of the folder is, though the volume was read before.
    homed.library().index_model_dir(&homed.dir).await.unwrap();
    assert!(!look_after(&homed), "nothing waits");
    assert!(is_link(&homed.dir.join("extra.safetensors")));
    homed.agree();
    assert_eq!(
        std::fs::read(homed.home().join("extra.safetensors")).unwrap(),
        weights("extra")
    );
    assert!(homed.home().join(".hidden/keep").is_file());
    read_again(&homed);
    assert!(homed
        .codes()
        .await
        .contains(&LibraryVolumeIssueCode::NotOnVolume));
    // Files that are only on the volume come back with the model.
    std::fs::write(homed.home().join("only-there.txt"), b"there").unwrap();
    std::fs::write(homed.home().join("late.gguf"), weights("late")).unwrap();
    let status = move_and_wait(homed.library(), MODEL, PRIMARY_VOLUME_ID).await;
    assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
    for (name, content) in [
        ("extra.safetensors", weights("extra")),
        ("late.gguf", weights("late")),
        ("only-there.txt", b"there".to_vec()),
        ("notes.zzz", b"mine".to_vec()),
        (".hidden/keep", b"hidden".to_vec()),
    ] {
        assert!(is_regular(&homed.dir.join(name)), "{name}");
        assert_eq!(
            std::fs::read(homed.dir.join(name)).unwrap(),
            content,
            "{name}"
        );
    }
    assert!(!homed.home().exists());
    assert!(homed.library().index().home_of(MODEL).unwrap().is_none());
    homed.note("on the main drive").await.unwrap();
}

/// The steps that work on homes goes through, in order, as they are met.
async fn steps_of(work: impl AsyncFnOnce(&Fixture)) -> Vec<String> {
    let fixture = fixture().await;
    let steps = Arc::new(StdMutex::new(Vec::new()));
    let seen = steps.clone();
    *lock(&fixture.library.volumes.at_step) = Some(Arc::new(move |step: &str| {
        lock(&seen).push(step.to_string());
    }));
    work(&fixture).await;
    let steps = lock(&steps).clone();
    steps
}

fn reads_whole(dir: &Path, step: &str) {
    for name in FILES {
        assert_eq!(
            std::fs::read(dir.join(name)).unwrap(),
            weights(name),
            "{step}: {name}"
        );
    }
}

#[tokio::test]
async fn moves_stopped_at_every_step_lose_nothing() {
    let steps = steps_of(async |fixture: &Fixture| {
        let volume = register(fixture).await;
        add_model(&fixture.library, MODEL, &FILES).await;
        let marked = |name: &str| fixture.library.volumes.stops_at(name);
        move_and_wait(&fixture.library, MODEL, &volume).await;
        marked("and back");
        move_and_wait(&fixture.library, MODEL, PRIMARY_VOLUME_ID).await;
    })
    .await;
    assert!(steps.len() >= 20, "{steps:?}");
    let turn = steps.iter().position(|step| step == "and back").unwrap();
    for (index, step) in steps.iter().enumerate().filter(|(index, _)| *index != turn) {
        let back = index > turn;
        let mut fixture = fixture().await;
        let volume = register(&fixture).await;
        let dir = add_model(&fixture.library, MODEL, &FILES).await;
        fixture
            .library
            .submit_model_review(MODEL, serde_json::json!({"notes": "kept"}), "me", None)
            .await
            .unwrap();
        if back {
            move_and_wait(&fixture.library, MODEL, &volume).await;
        }
        *lock(&fixture.library.volumes.stop_at) = Some(step.clone());
        let target = if back { PRIMARY_VOLUME_ID } else { &volume };
        let status = move_and_wait(&fixture.library, MODEL, target).await;
        assert_eq!(
            status.phase,
            ModelMovePhase::Interrupted,
            "{step}: {status:?}"
        );
        reads_whole(&dir, step);

        restart(&mut fixture).await;
        reads_whole(&dir, step);
        let row = fixture.library.index().get(MODEL).unwrap().unwrap();
        assert_eq!(row.metadata["notes"], "kept", "{step}");
        let report = fixture.library.list_library_volumes().await.unwrap();
        assert!(report.issues.is_empty(), "{step}: {:?}", report.issues);
        assert!(report.moves.is_empty(), "{step}: {:?}", report.moves);
        let root = fixture.drive.canonicalize().unwrap();
        let homed = fixture.library.index().home_of(MODEL).unwrap().is_some();
        assert_eq!(homed, home_dir(&root, MODEL).is_dir(), "{step}");
        if homed {
            both_agree(&fixture.library, &root, MODEL);
        } else {
            assert!(is_regular(&dir.join("model.gguf")), "{step}");
        }
        // And nothing more to do.
        let (main, drive) = (tree(&fixture.library_root.join("llm")), tree(&root));
        restart(&mut fixture).await;
        assert_eq!(tree(&fixture.library_root.join("llm")), main, "{step}");
        assert_eq!(tree(&root), drive, "{step}");
        // The model can still be moved, whichever side it is on.
        let target = if homed { PRIMARY_VOLUME_ID } else { &volume };
        let status = move_and_wait(&fixture.library, MODEL, target).await;
        assert_eq!(
            status.phase,
            ModelMovePhase::Completed,
            "{step}: {status:?}"
        );
        reads_whole(&dir, step);
    }
}

/// A deletion that stopped goes on until the model is gone everywhere, and
/// never leaves a listed model without files.
#[tokio::test]
async fn a_deletion_stopped_at_every_step_is_finished() {
    let steps = steps_of(async |fixture: &Fixture| {
        let volume = register(fixture).await;
        add_model(&fixture.library, MODEL, &FILES).await;
        move_and_wait(&fixture.library, MODEL, &volume).await;
        lock(&fixture.library.volumes.at_step).as_ref().unwrap()("deletion");
        fixture.library.delete_model(MODEL, false).await.unwrap();
    })
    .await;
    let start = steps.iter().position(|step| step == "deletion").unwrap();
    let steps = &steps[start + 1..];
    assert!(!steps.is_empty());
    for step in steps {
        let mut homed = Homed::new().await;
        *lock(&homed.library().volumes.stop_at) = Some(step.clone());
        // Stopped before the main drive's records went, the person sees an
        // error, and the model is as it was or gone.
        let answered = homed.library().delete_model(MODEL, false).await;
        restart(&mut homed.fixture).await;
        if answered.is_err() && homed.library().index().get(MODEL).unwrap().is_some() {
            homed.agree();
            homed.library().delete_model(MODEL, false).await.unwrap();
        }
        assert!(!homed.dir.exists(), "{step}");
        assert!(!homed.home().exists(), "{step}");
        assert!(
            homed.library().index().get(MODEL).unwrap().is_none(),
            "{step}"
        );
        assert!(
            homed.library().index().homes().unwrap().is_empty(),
            "{step}"
        );
        assert!(homed.codes().await.is_empty(), "{step}");
        // The same name can be used again.
        add_model(homed.library(), MODEL, &FILES).await;
        let status = move_and_wait(homed.library(), MODEL, &homed.volume).await;
        assert_eq!(
            status.phase,
            ModelMovePhase::Completed,
            "{step}: {status:?}"
        );
    }
}

/// The drive is pulled out while a model is deleted, and another library lists
/// that model again. It stays, whatever this library has read since.
#[tokio::test]
async fn a_deleted_model_that_is_used_elsewhere_since_is_kept() {
    for reads_first in [false, true] {
        let mut homed = Homed::new().await;
        let database = |root: &Path| {
            crate::index::ModelIndex::new(volume_library(root).join(INDEX_FILENAME)).unwrap()
        };
        let mut record = database(&homed.root()).get(MODEL).unwrap().unwrap();
        let (drive, away) = (homed.fixture.drive.clone(), homed.away());
        *lock(&homed.library().volumes.at_step) = Some(Arc::new(move |step: &str| {
            if step == "edit: home committed" {
                std::fs::rename(&drive, &away).unwrap();
            }
        }));
        homed.library().delete_model(MODEL, false).await.unwrap();
        *lock(&homed.library().volumes.at_step) = None;
        assert!(homed.library().index().get(MODEL).unwrap().is_none());
        assert_eq!(homed.library().volumes.journals.list().unwrap().len(), 1);

        record.metadata["notes"] = "used elsewhere".into();
        database(&homed.away())
            .change_as_another_library(&record)
            .unwrap();
        homed.plug_in();
        if reads_first {
            homed
                .library()
                .index()
                .take_home_records(
                    &homed.volume,
                    &volume_library(&homed.root()),
                    &[],
                    |_, _| Ok(()),
                )
                .unwrap();
        }
        restart(&mut homed.fixture).await;
        homed.library().read_volumes(true).unwrap();
        assert!(homed.library().volumes.journals.list().unwrap().is_empty());
        reads_whole(&homed.home(), "at home");
        reads_whole(&homed.dir, "in the library");
        assert_eq!(homed.details().notes.as_deref(), Some("used elsewhere"));
        homed.agree();
    }
}

/// A move out stopped when the folder was at home, and the drive went to
/// another computer. What was edited there is not replaced by older records.
#[tokio::test]
async fn an_edit_elsewhere_of_a_model_half_moved_out_is_kept() {
    for forgets in [false, true] {
        let mut fixture = fixture().await;
        let volume = register(&fixture).await;
        let dir = add_model(&fixture.library, MODEL, &FILES).await;
        *lock(&fixture.library.volumes.stop_at) = Some("move out: folder renamed".into());
        let status = move_and_wait(&fixture.library, MODEL, &volume).await;
        assert_eq!(status.phase, ModelMovePhase::Interrupted, "{status:?}");
        let root = fixture.drive.canonicalize().unwrap();
        edit_elsewhere(&root, MODEL, "edited elsewhere");
        let index = fixture.library.index();
        if forgets {
            index.forget_volume_changes(&volume).unwrap();
        } else {
            index
                .take_home_records(&volume, &volume_library(&root), &[], |_, _| Ok(()))
                .unwrap();
        }
        restart(&mut fixture).await;
        fixture.library.read_volumes(true).unwrap();
        let row = fixture.library.index().get(MODEL).unwrap().unwrap();
        assert_eq!(row.metadata["notes"], "edited elsewhere");
        reads_whole(&dir, "after the restart");
        both_agree(&fixture.library, &root, MODEL);
    }
}

/// After a move back stopped before its home was removed, a person put another
/// version, with an older time, in place of the file on the main drive, or of
/// the whole folder.
#[tokio::test]
async fn a_home_stays_when_the_file_on_the_main_drive_is_another_version() {
    for whole_folder in [false, true] {
        let mut homed = Homed::new().await;
        // Made before the move, as the times of a restored backup are.
        let other = homed.fixture.library_root.with_file_name("other");
        let content = vec![7; weights(FILES[0]).len()];
        std::fs::create_dir_all(other.join("sub")).unwrap();
        std::fs::write(other.join(FILES[0]), &content).unwrap();
        std::fs::write(other.join(FILES[1]), weights(FILES[1])).unwrap();
        homed
            .library()
            .set_volume_crash_point(Some((JournalPhase::Cleaning, 0)));
        let status = move_and_wait(homed.library(), MODEL, PRIMARY_VOLUME_ID).await;
        assert_eq!(status.phase, ModelMovePhase::Interrupted, "{status:?}");
        let file = homed.dir.join(FILES[0]);
        if whole_folder {
            std::fs::copy(homed.dir.join(METADATA), other.join(METADATA)).unwrap();
            std::fs::remove_dir_all(&homed.dir).unwrap();
            std::fs::rename(&other, &homed.dir).unwrap();
        } else {
            std::fs::rename(other.join(FILES[0]), &file).unwrap();
        }
        restart(&mut homed.fixture).await;
        assert_eq!(std::fs::read(&file).unwrap(), content);
        let there = std::fs::read(homed.home().join(FILES[0])).unwrap();
        assert_eq!(there, weights(FILES[0]), "{whole_folder}");
    }
}

/// While a move back is finished, which can take long, a person puts another
/// weight into the home. It is not removed with it.
#[tokio::test]
async fn a_weight_put_into_the_home_while_a_move_back_ends_is_kept() {
    let mut homed = Homed::new().await;
    let added = homed.home().join("added.gguf");
    let place = added.clone();
    *lock(&homed.library().volumes.at_step) = Some(Arc::new(move |step: &str| {
        if step == "move back: home listed" {
            std::fs::write(&place, "added").unwrap();
        }
    }));
    move_and_wait(homed.library(), MODEL, PRIMARY_VOLUME_ID).await;
    *lock(&homed.library().volumes.at_step) = None;
    assert_eq!(std::fs::read(&added).unwrap(), b"added");
    reads_whole(&homed.dir, "moved back");
    // It goes along the next time.
    restart(&mut homed.fixture).await;
    let main = homed.dir.join("added.gguf");
    assert!(is_regular(&main));
    assert_eq!(std::fs::read(&main).unwrap(), b"added");
    assert!(!homed.home().exists());
}

/// While a move back is finished, which can take long, a person puts another
/// version in place of a weight that was read already, on either side. Both
/// versions are kept.
#[tokio::test]
async fn a_weight_replaced_on_either_side_while_a_move_back_ends_is_kept() {
    for at_home in [true, false] {
        let mut homed = Homed::new().await;
        let file = if at_home {
            homed.home().join(FILES[0])
        } else {
            homed.dir.join(FILES[0])
        };
        let content = vec![7; weights(FILES[0]).len()];
        let (place, other) = (file.clone(), content.clone());
        *lock(&homed.library().volumes.at_step) = Some(Arc::new(move |step: &str| {
            if step == "move back: home listed" {
                let was = look(&place);
                std::fs::remove_file(&place).unwrap();
                std::fs::write(&place, &other).unwrap();
                // These weights are so small that all of the move so far can
                // fit in one step of the clock of the file system.
                while look(&place) == was {
                    std::thread::sleep(Duration::from_millis(1));
                    std::fs::write(&place, &other).unwrap();
                }
            }
        }));
        move_and_wait(homed.library(), MODEL, PRIMARY_VOLUME_ID).await;
        *lock(&homed.library().volumes.at_step) = None;
        let kept = |homed: &Homed, when: &str| {
            let mut both = [
                std::fs::read(homed.home().join(FILES[0])).unwrap(),
                std::fs::read(homed.dir.join(FILES[0])).unwrap(),
            ];
            if !at_home {
                both.reverse();
            }
            assert_eq!(both[0], content, "{when}, at home: {at_home}");
            assert_eq!(both[1], weights(FILES[0]), "{when}, at home: {at_home}");
        };
        kept(&homed, "after the move");
        restart(&mut homed.fixture).await;
        kept(&homed, "after a restart");
    }
}

/// The newest time in what tells whether the file at `path` was put there.
fn newest_time(library: &ModelLibrary, path: &Path) -> std::time::SystemTime {
    use std::os::unix::fs::MetadataExt;
    let newest = path
        .ancestors()
        .take_while(|step| *step == path || step.starts_with(library.library_root()))
        .take_while(|step| *step != library.library_root())
        .map(|step| std::fs::symlink_metadata(step).unwrap())
        .map(|now| (now.mtime(), now.mtime_nsec()).max((now.ctime(), now.ctime_nsec())))
        .max()
        .unwrap();
    std::time::UNIX_EPOCH + Duration::new(newest.0 as u64, newest.1 as u32)
}

/// Make the only journal as old as the file at `path`, as when both were
/// written in one step of the clock of the file system.
fn write_journal_with(library: &ModelLibrary, path: &Path) {
    let journals = &library.volumes.journals;
    let journal = journals.list().unwrap().remove(0);
    let moves = library.library_root().join(".pumas-volumes/moves");
    std::fs::File::options()
        .write(true)
        .open(moves.join(format!("{}.json", journal.move_id)))
        .unwrap()
        .set_modified(newest_time(library, path))
        .unwrap();
    let last = journals.changed(&journal, path).unwrap();
    assert_ne!(last, cmp::Ordering::Greater);
}

/// As above, but the other version has the very time of the journal, so no
/// time tells it from the file that the move put there. This happens by itself
/// on a disk that does not wait for its writes.
#[tokio::test]
async fn a_weight_replaced_in_the_moment_of_the_journal_is_kept() {
    for at_home in [true, false] {
        let mut homed = Homed::new().await;
        homed
            .library()
            .set_volume_crash_point(Some((JournalPhase::Cleaning, 0)));
        let status = move_and_wait(homed.library(), MODEL, PRIMARY_VOLUME_ID).await;
        assert_eq!(status.phase, ModelMovePhase::Interrupted, "{status:?}");
        let (main, home) = (homed.dir.join(FILES[0]), homed.home().join(FILES[0]));
        let (replaced, other) = if at_home {
            (&home, &main)
        } else {
            (&main, &home)
        };
        let content = vec![7; weights(FILES[0]).len()];
        std::fs::remove_file(replaced).unwrap();
        std::fs::write(replaced, &content).unwrap();
        write_journal_with(homed.library(), replaced);
        restart(&mut homed.fixture).await;
        assert_eq!(std::fs::read(replaced).unwrap(), content, "{at_home}");
        assert_eq!(
            std::fs::read(other).unwrap(),
            weights(FILES[0]),
            "{at_home}"
        );
    }
}

/// The first version is still on the drive, and `content` on the main drive.
async fn both_versions_stay(homed: &mut Homed, content: &[u8], case: &str) {
    for when in ["after the move", "after a restart"] {
        let (main, home) = (homed.dir.join(FILES[0]), homed.home().join(FILES[0]));
        assert_eq!(std::fs::read(main).unwrap(), content, "{case}, {when}");
        let first = std::fs::read(home).ok();
        assert_eq!(first, Some(weights(FILES[0])), "{case}, {when}");
        restart(&mut homed.fixture).await;
    }
}

/// The same while the move still runs, before it has looked at the files. An
/// older file may be put there too, or a whole folder, which only the time of
/// the folder tells. The right file is not refused for its time.
#[tokio::test]
async fn a_running_move_back_reads_a_weight_that_may_be_another() {
    for case in ["the same", "another", "an older one", "an older folder"] {
        let mut homed = Homed::new().await;
        let (library, dir) = (homed.library().clone(), homed.dir.clone());
        let content = vec![7; weights(FILES[0]).len()];
        let older = homed.fixture.drive.with_file_name("older");
        std::fs::create_dir_all(older.join("sub")).unwrap();
        std::fs::copy(dir.join(METADATA), older.join(METADATA)).unwrap();
        put_weight(&older.join(FILES[0]), &content);
        put_weight(&older.join(FILES[1]), &weights(FILES[1]));
        let other = content.clone();
        *lock(&homed.library().volumes.at_step) = Some(Arc::new(move |step: &str| {
            let main = dir.join(FILES[0]);
            match case {
                _ if step != "move back: files switched" => {}
                "an older one" => put_weight(&main, &other),
                "an older folder" => {
                    std::fs::rename(&dir, older.with_file_name("first")).unwrap();
                    std::fs::rename(&older, &dir).unwrap();
                }
                _ => {
                    if case == "another" {
                        std::fs::remove_file(&main).unwrap();
                        std::fs::write(&main, &other).unwrap();
                    }
                    write_journal_with(&library, &main);
                }
            }
        }));
        let status = move_and_wait(homed.library(), MODEL, PRIMARY_VOLUME_ID).await;
        *lock(&homed.library().volumes.at_step) = None;
        if case == "the same" {
            assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
            assert!(!homed.home().exists());
        } else {
            both_versions_stay(&mut homed, &content, case).await;
        }
    }
}

/// A weight is replaced after the move put it in place, or after recovery read
/// it, and before the journal says that all are there. The journal is newer
/// than the other version then.
#[tokio::test]
async fn a_weight_replaced_before_the_journal_is_written_is_kept() {
    for recovered in [false, true] {
        let mut homed = Homed::new().await;
        let content = vec![7; weights(FILES[0]).len()];
        if recovered {
            homed
                .library()
                .set_volume_crash_point(Some((JournalPhase::Switching, 1)));
            let status = move_and_wait(homed.library(), MODEL, PRIMARY_VOLUME_ID).await;
            assert_eq!(status.phase, ModelMovePhase::Interrupted, "{status:?}");
        }
        let (main, other) = (homed.dir.join(FILES[0]), content.clone());
        let replaced = Arc::new(AtomicBool::new(false));
        let done = Arc::clone(&replaced);
        *lock(&homed.library().volumes.at_step) = Some(Arc::new(move |step: &str| {
            if step == "move back: files in place" && !done.swap(true, Ordering::AcqRel) {
                put_weight(&main, &other);
                // Or the journal has the same time, which is told apart.
                std::thread::sleep(Duration::from_millis(50));
            }
        }));
        if recovered {
            homed.library().recover_volume_moves().await.unwrap();
        } else {
            move_and_wait(homed.library(), MODEL, PRIMARY_VOLUME_ID).await;
        }
        *lock(&homed.library().volumes.at_step) = None;
        assert!(replaced.load(Ordering::Acquire));
        both_versions_stay(&mut homed, &content, &format!("recovered: {recovered}")).await;
    }
}

/// Pumas itself writes nothing into the folder of a model between the journal
/// and its look at the weights. It would read all of them again.
#[tokio::test]
async fn a_move_back_leaves_the_folder_alone_before_it_looks_at_the_weights() {
    let homed = Homed::new().await;
    let (library, dir) = (homed.library().clone(), homed.dir.clone());
    let times = Arc::new(StdMutex::new(Vec::new()));
    let seen = Arc::clone(&times);
    *lock(&homed.library().volumes.at_step) = Some(Arc::new(move |step: &str| {
        // Before and after that look.
        if ["move back: files switched", "move back: home listed"].contains(&step) {
            let journal = library.volumes.journals.list().unwrap().remove(0);
            let folders = dir
                .join("sub")
                .ancestors()
                .take_while(|folder| *folder != library.library_root())
                .map(|folder| library.volumes.journals.changed(&journal, folder).unwrap())
                .collect::<Vec<_>>();
            lock(&seen).push(folders);
        }
    }));
    let status = move_and_wait(homed.library(), MODEL, PRIMARY_VOLUME_ID).await;
    *lock(&homed.library().volumes.at_step) = None;
    assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
    let times = lock(&times);
    assert_eq!(times.len(), 2);
    let later = times.iter().flatten().any(|time| time.is_gt());
    assert!(!later, "{times:?}");
}

/// A file is put into the folder of a model in the moment in which its
/// deletion is recorded. It is kept. What Pumas had there goes, also when it
/// has that time.
#[tokio::test]
async fn a_file_as_old_as_the_deletion_is_kept() {
    for added in [false, true] {
        let homed = Homed::new().await;
        let (library, home) = (homed.library().clone(), homed.home());
        let mine = home.join("mine.txt");
        let place = mine.clone();
        *lock(&homed.library().volumes.at_step) = Some(Arc::new(move |step: &str| {
            if step == "edit: home committed" {
                if added {
                    std::fs::write(&place, "mine").unwrap();
                    write_journal_with(&library, &place);
                } else {
                    // Without the details of the model, which are not compared.
                    let there = ModelFiles::read(&home).unwrap().regular;
                    assert!(there.contains_key(Path::new(FILES[0])));
                    let last = there
                        .keys()
                        .map(|file| home.join(file))
                        .max_by_key(|file| newest_time(&library, file))
                        .unwrap();
                    write_journal_with(&library, &last);
                }
            }
        }));
        homed.library().delete_model(MODEL, false).await.unwrap();
        *lock(&homed.library().volumes.at_step) = None;
        assert_eq!(homed.home().exists(), added);
        assert_eq!(std::fs::read(&mine).is_ok(), added);
    }
}

/// A note in the home is edited after it was compared. The edit is kept.
#[tokio::test]
async fn a_note_edited_in_the_home_while_a_move_back_ends_is_kept() {
    let mut homed = Homed::new().await;
    let note = homed.home().join("notes.txt");
    std::fs::write(&note, "both").unwrap();
    std::fs::write(homed.dir.join("notes.txt"), "both").unwrap();
    let place = note.clone();
    *lock(&homed.library().volumes.at_step) = Some(Arc::new(move |step: &str| {
        if step == "move back: files settled" {
            std::fs::write(&place, "edited").unwrap();
        }
    }));
    move_and_wait(homed.library(), MODEL, PRIMARY_VOLUME_ID).await;
    *lock(&homed.library().volumes.at_step) = None;
    assert_eq!(std::fs::read(&note).unwrap(), b"edited");
    // The next time the main drive's stays in use, and this one is set aside.
    restart(&mut homed.fixture).await;
    assert!(!homed.home().exists());
    let aside =
        crate::model_library::volumes::homes::replaced_dir(&homed.fixture.library_root, MODEL);
    assert_eq!(std::fs::read(aside.join("notes.txt")).unwrap(), b"edited");
}

/// The drive's copy was changed, in the same size, before the originals were
/// replaced by links to it. They are the only ones of their version.
#[tokio::test]
async fn an_original_whose_copy_was_changed_stays() {
    let mut fixture = fixture().await;
    let volume = register(&fixture).await;
    let dir = add_model(&fixture.library, MODEL, &FILES).await;
    *lock(&fixture.library.volumes.stop_at) = Some("move out: home entered".into());
    let status = move_and_wait(&fixture.library, MODEL, &volume).await;
    assert_eq!(status.phase, ModelMovePhase::Interrupted, "{status:?}");
    let copy = home_dir(&fixture.drive.canonicalize().unwrap(), MODEL).join(FILES[0]);
    let retrained = vec![7; weights(FILES[0]).len()];
    std::fs::write(&copy, &retrained).unwrap();
    restart(&mut fixture).await;
    assert_eq!(std::fs::read(&copy).unwrap(), retrained);
    let original = std::fs::read(dir.join(FILES[0])).unwrap();
    assert_eq!(original, weights(FILES[0]));
    assert!(is_link(&dir.join(FILES[1])));
    let report = fixture.library.list_library_volumes().await.unwrap();
    assert!(
        report
            .issues
            .iter()
            .any(|issue| issue.code == LibraryVolumeIssueCode::FilesDiffer),
        "{:?}",
        report.issues
    );
}

#[tokio::test]
async fn an_unused_volume_can_be_removed_and_leaves_nothing_behind() {
    let homed = Homed::new().await;
    let refused = homed
        .library()
        .unregister_library_volume(&homed.volume)
        .await
        .unwrap();
    assert!(matches!(
        refused,
        UnregisterVolumeOutcome::Refused {
            code: VolumeRefusalCode::VolumeInUse,
            ..
        }
    ));
    move_and_wait(homed.library(), MODEL, PRIMARY_VOLUME_ID).await;
    let removed = homed
        .library()
        .unregister_library_volume(&homed.volume)
        .await
        .unwrap();
    assert!(matches!(
        removed,
        UnregisterVolumeOutcome::Unregistered { .. }
    ));
    assert_eq!(std::fs::read_dir(&homed.fixture.drive).unwrap().count(), 0);
}

/// A refusal is the person's answer. Counted as a failure of the work, it
/// would keep the library claimed at the next quit.
#[tokio::test]
async fn a_change_refused_for_an_absent_volume_does_not_fail_the_shutdown() {
    let homed = Homed::new().await;
    homed.unplug();
    let error = homed
        .library()
        .delete_model(MODEL, false)
        .await
        .unwrap_err();
    assert!(is_volume_refusal(&error), "{error}");
    assert!(homed.library().index().get(MODEL).unwrap().is_some());
    let tasks = homed.library().mutation_authority().unwrap().tasks();
    tasks.shutdown_owned().await.unwrap();
}

fn replaced(homed: &Homed) -> BTreeMap<PathBuf, String> {
    let dir =
        crate::model_library::volumes::homes::replaced_dir(&homed.fixture.library_root, MODEL);
    if dir.is_dir() {
        tree(&dir)
    } else {
        BTreeMap::new()
    }
}

/// A weight that was written long enough ago to be taken in.
pub(super) fn put_weight(path: &Path, content: &[u8]) {
    let _ = std::fs::remove_file(path);
    std::fs::write(path, content).unwrap();
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(std::time::SystemTime::now() - Duration::from_secs(3600))
        .unwrap();
}

fn look_after(homed: &Homed) -> bool {
    homed
        .library()
        .look_after_volumes(&CopyControl::default())
        .unwrap()
}

fn read_again(homed: &Homed) {
    homed.library().read_volumes(true).unwrap();
}

/// macOS drives do take these names for one, so the links cannot be made.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_name_the_drive_takes_for_another_replaces_nothing() {
    let homed = Homed::new().await;
    // On a drive that does not tell cases apart, `Model.gguf` leads to
    // `model.gguf`. A link stands in for that here.
    std::os::unix::fs::symlink(
        homed.home().join("model.gguf"),
        homed.home().join("Model.gguf"),
    )
    .unwrap();
    std::os::unix::fs::symlink(
        homed.home().join("config.json"),
        homed.home().join("Config.json"),
    )
    .unwrap();
    let before = tree(&homed.home());
    put_weight(&homed.dir.join("Model.gguf"), b"another model");
    std::fs::write(homed.dir.join("Config.json"), "{\"other\":1}").unwrap();
    read_again(&homed);
    assert_eq!(tree(&homed.home()), before);
    assert_eq!(
        std::fs::read(homed.dir.join("Model.gguf")).unwrap(),
        b"another model"
    );
    assert!(homed
        .codes()
        .await
        .contains(&LibraryVolumeIssueCode::FilesDiffer));
    let (code, reason) = refused(homed.library(), MODEL, PRIMARY_VOLUME_ID).await;
    assert_eq!(code, VolumeRefusalCode::FilesDiffer, "{reason}");
}

#[tokio::test]
async fn a_drive_changed_unseen_is_read_before_anything_is_copied() {
    let homed = Homed::new().await;
    let backup = homed.fixture.drive.with_file_name("backup");
    let copied = std::process::Command::new("cp")
        .arg("-r")
        .arg(&homed.fixture.drive)
        .arg(&backup)
        .status()
        .unwrap();
    assert!(copied.success());
    std::fs::write(homed.dir.join("config.json"), "{\"newer\":1}").unwrap();
    read_again(&homed);
    // Swapped for an older copy while the computer slept.
    homed.unplug();
    std::fs::rename(&backup, &homed.fixture.drive).unwrap();
    homed
        .library()
        .keep_home_up_to_date(&homed.dir)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(homed.dir.join("config.json")).unwrap(),
        "{\"newer\":1}"
    );
}

#[tokio::test]
async fn of_two_versions_of_a_small_file_the_one_not_used_is_kept() {
    let homed = Homed::new().await;
    let (here, there) = (
        homed.dir.join("config.json"),
        homed.home().join("config.json"),
    );
    let read = |path: &Path| std::fs::read_to_string(path).unwrap();
    // Written on one side only, that one is used and the other is not kept.
    std::fs::write(&here, "{\"here\":1}").unwrap();
    read_again(&homed);
    assert_eq!(read(&there), "{\"here\":1}");
    std::fs::write(&there, "{\"there\":12}").unwrap();
    read_again(&homed);
    assert_eq!(read(&here), "{\"there\":12}");
    assert!(replaced(&homed).is_empty());
    // On both.
    for round in 1..=2 {
        std::fs::write(&here, format!("{{\"here\":\"again {round}\"}}")).unwrap();
        std::fs::write(&there, format!("{{\"there\":\"once more {round}\"}}")).unwrap();
        read_again(&homed);
        assert_eq!(read(&here), format!("{{\"there\":\"once more {round}\"}}"));
        assert_eq!(replaced(&homed).len(), round);
    }
    homed.agree();
    assert_eq!(
        homed.codes().await,
        [LibraryVolumeIssueCode::FilesDiffer],
        "it says where the others are"
    );
    // A person deletes them.
    std::fs::remove_dir_all(crate::model_library::volumes::homes::replaced_dir(
        &homed.fixture.library_root,
        MODEL,
    ))
    .unwrap();
    read_again(&homed);
    assert!(homed.codes().await.is_empty());
}

#[tokio::test]
async fn an_older_copy_of_a_volume_is_told_by_its_small_files_too() {
    // Changed here, on the drive itself, or copied to the home by a run that
    // was killed right after it.
    let changed = [(true, false), (false, true), (true, true)];
    let choices = [VolumeRecordsChoice::Volume, VolumeRecordsChoice::Library];
    for ((here, there), keep) in changed
        .into_iter()
        .flat_map(|at| choices.map(|keep| (at, keep)))
    {
        let homed = Homed::new().await;
        let backup = homed.fixture.drive.with_file_name("backup");
        let copied = std::process::Command::new("cp")
            .arg("-r")
            .arg(&homed.fixture.drive)
            .arg(&backup)
            .status()
            .unwrap();
        assert!(copied.success());
        let old = std::fs::read_to_string(homed.dir.join("config.json")).unwrap();
        for (dir, _) in [(&homed.dir, here), (&homed.home(), there)]
            .into_iter()
            .filter(|(_, written)| *written)
        {
            std::fs::write(dir.join("config.json"), "{\"newer\":1}").unwrap();
        }
        read_again(&homed);
        homed.unplug();
        std::fs::rename(&backup, &homed.fixture.drive).unwrap();

        let refused = homed.report().await.volumes[1].changes_refused.clone();
        assert_eq!(refused.unwrap().code, VolumeRefusalCode::RecordsDiverged);
        let now = || std::fs::read_to_string(homed.dir.join("config.json")).unwrap();
        assert_eq!(now(), "{\"newer\":1}");
        homed
            .library()
            .choose_library_volume_records(&homed.volume, keep)
            .await
            .unwrap();
        assert_eq!(
            now(),
            match keep {
                VolumeRecordsChoice::Volume => old,
                VolumeRecordsChoice::Library => "{\"newer\":1}".to_string(),
            }
        );
        homed.agree();
    }
}

#[tokio::test]
async fn a_home_without_its_record_gets_one_and_follows_changes() {
    let homed = Homed::new().await;
    std::fs::remove_file(homed.home().join(PAYLOAD_RECORD)).unwrap();
    read_again(&homed);
    let home = homed.library().index().home_of(MODEL).unwrap().unwrap();
    assert_eq!(
        homed.library().payload_record(&homed.home()),
        home.payload_id
    );
    assert!(home.payload_id.is_some());
    std::fs::write(homed.dir.join("config.json"), "{\"edited\":1}").unwrap();
    read_again(&homed);
    assert_eq!(
        std::fs::read_to_string(homed.home().join("config.json")).unwrap(),
        "{\"edited\":1}"
    );
    assert!(homed.codes().await.is_empty());
    let status = move_and_wait(homed.library(), MODEL, PRIMARY_VOLUME_ID).await;
    assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
    assert!(homed.dir.join("config.json").is_file());
}

#[tokio::test]
async fn a_weight_that_is_still_written_is_left_alone() {
    let homed = Homed::new().await;
    std::fs::write(homed.dir.join("extra.gguf"), b"half of it").unwrap();
    read_again(&homed);
    assert!(look_after(&homed), "looked at again later");
    assert!(is_regular(&homed.dir.join("extra.gguf")));
    assert!(!homed.home().join("extra.gguf").exists());
    assert!(homed
        .codes()
        .await
        .contains(&LibraryVolumeIssueCode::NotOnVolume));
    put_weight(&homed.dir.join("extra.gguf"), b"all of it");
    // It changes while it is copied.
    change_at(
        homed.library(),
        "add: weight copied",
        homed.dir.join("extra.gguf"),
        b"and more",
    );
    assert!(look_after(&homed));
    assert_eq!(
        std::fs::read(homed.dir.join("extra.gguf")).unwrap(),
        b"and more"
    );
    assert!(!homed.home().join("extra.gguf").exists());
    *lock(&homed.library().volumes.at_step) = None;
    // It changes while the copy is recorded: both versions stay.
    put_weight(&homed.dir.join("other.gguf"), b"as copied");
    std::fs::remove_file(homed.dir.join("extra.gguf")).unwrap();
    change_at(
        homed.library(),
        "add: weight recorded",
        homed.dir.join("other.gguf"),
        b"rewritten",
    );
    assert!(look_after(&homed));
    *lock(&homed.library().volumes.at_step) = None;
    for _ in 0..2 {
        look_after(&homed);
        let there = [homed.dir.clone(), homed.home()]
            .map(|dir| std::fs::read(dir.join("other.gguf")).unwrap());
        assert_eq!(there, [b"rewritten".to_vec(), b"as copied".to_vec()]);
        assert!(homed
            .codes()
            .await
            .contains(&LibraryVolumeIssueCode::FilesDiffer));
    }
    // Known to differ, so indexing the model does not read them again.
    homed.library().index_model_dir(&homed.dir).await.unwrap();
    assert!(!look_after(&homed), "nothing waits");
    std::fs::remove_file(homed.dir.join("other.gguf")).unwrap();
    std::fs::remove_file(homed.home().join("other.gguf")).unwrap();
    read_again(&homed);

    put_weight(&homed.dir.join("extra.gguf"), b"all of it");
    // Pumas closes.
    let closing = CopyControl::default();
    closing.cancel.store(true, Ordering::Release);
    homed.library().take_in_added_weights(&closing).unwrap();
    assert!(is_regular(&homed.dir.join("extra.gguf")));
    look_after(&homed);
    assert!(homed.codes().await.is_empty());
    assert!(is_link(&homed.dir.join("extra.gguf")));
    assert_eq!(
        std::fs::read(homed.home().join("extra.gguf")).unwrap(),
        b"all of it"
    );
}

#[tokio::test]
async fn an_added_weight_that_was_not_linked_is_finished_later() {
    for step in ["add: weight at home", "add: weight recorded"] {
        let homed = Homed::new().await;
        put_weight(&homed.dir.join("extra.gguf"), b"all of it");
        *lock(&homed.library().volumes.stop_at) = Some(step.into());
        assert!(look_after(&homed), "{step}: tried again later");
        *lock(&homed.library().volumes.stop_at) = None;
        assert!(is_regular(&homed.dir.join("extra.gguf")), "{step}");
        assert!(homed.home().join("extra.gguf").is_file(), "{step}");
        for reading in lock(&homed.library().volumes.readings).values_mut() {
            assert!(reading.again_at.is_some(), "{step}");
            reading.again_at = Some(Instant::now());
        }
        look_after(&homed);
        assert!(is_link(&homed.dir.join("extra.gguf")), "{step}");
        assert!(homed.codes().await.is_empty(), "{step}");
        let home = homed.library().index().home_of(MODEL).unwrap().unwrap();
        let recorded = homed
            .library()
            .volumes
            .journals
            .read_manifest(home.payload_id.as_deref().unwrap())
            .unwrap()
            .unwrap();
        assert!(recorded.file(Path::new("extra.gguf")).is_some(), "{step}");
    }
}

/// Take `path` away when the work comes to `step`, as a virus scanner does.
fn take_away_at(library: &ModelLibrary, step: &'static str, path: PathBuf) {
    *lock(&library.volumes.at_step) = Some(Arc::new(move |now: &str| {
        if now == step && path.exists() {
            std::fs::remove_file(&path).unwrap();
        }
    }));
}

#[tokio::test]
async fn an_original_stays_when_its_copy_was_taken_away() {
    let fixture = fixture().await;
    let volume = register(&fixture).await;
    let dir = add_model(&fixture.library, MODEL, &FILES).await;
    let home = home_dir(&fixture.drive.canonicalize().unwrap(), MODEL);
    take_away_at(
        &fixture.library,
        "move out: home entered",
        home.join(FILES[0]),
    );
    let status = move_and_wait(&fixture.library, MODEL, &volume).await;
    assert_ne!(status.phase, ModelMovePhase::Completed, "{status:?}");
    reads_whole(&dir, "after the move");

    let homed = Homed::new().await;
    let added = homed.dir.join("extra.gguf");
    put_weight(&added, b"all of it");
    take_away_at(
        homed.library(),
        "add: weight recorded",
        homed.home().join("extra.gguf"),
    );
    look_after(&homed);
    *lock(&homed.library().volumes.at_step) = None;
    assert!(is_regular(&added));
    assert_eq!(std::fs::read(&added).unwrap(), b"all of it");
    look_after(&homed);
    assert!(is_link(&added), "copied again");
    assert_eq!(std::fs::read(&added).unwrap(), b"all of it");
}

/// Another version, of the same size, takes the place of the copy on the drive
/// after it was compared. The original is not replaced by a link to it.
#[tokio::test]
async fn an_original_stays_when_its_copy_was_replaced() {
    let content = vec![7; weights(FILES[0]).len()];
    let replace_at = |library: &ModelLibrary, step: &'static str, path: PathBuf| {
        let content = content.clone();
        *lock(&library.volumes.at_step) = Some(Arc::new(move |now: &str| {
            if now == step {
                std::fs::remove_file(&path).unwrap();
                std::fs::write(&path, &content).unwrap();
            }
        }));
    };
    // While a model moves out.
    let fixture = fixture().await;
    let volume = register(&fixture).await;
    let dir = add_model(&fixture.library, MODEL, &FILES).await;
    let copy = home_dir(&fixture.drive.canonicalize().unwrap(), MODEL).join(FILES[0]);
    replace_at(&fixture.library, "move out: home entered", copy.clone());
    move_and_wait(&fixture.library, MODEL, &volume).await;
    *lock(&fixture.library.volumes.at_step) = None;
    fixture.library.recover_volume_moves().await.unwrap();
    reads_whole(&dir, "after the move");
    assert!(is_regular(&dir.join(FILES[0])));
    assert_eq!(std::fs::read(&copy).unwrap(), content);

    // While both sides are compared.
    let homed = Homed::new().await;
    let original = homed.dir.join(FILES[0]);
    std::fs::remove_file(&original).unwrap();
    put_weight(&original, &weights(FILES[0]));
    let copy = homed.home().join(FILES[0]);
    replace_at(homed.library(), "edit: files compared", copy.clone());
    read_again(&homed);
    look_after(&homed);
    *lock(&homed.library().volumes.at_step) = None;
    look_after(&homed);
    assert!(is_regular(&original));
    assert_eq!(std::fs::read(&original).unwrap(), weights(FILES[0]));
    assert_eq!(std::fs::read(&copy).unwrap(), content);
}

/// A model is deleted while its drive is away, and a person puts a file into
/// its folder there without Pumas, with the older time that copying keeps.
/// The folder waits for a person.
#[tokio::test]
async fn a_file_put_into_the_folder_of_a_deleted_model_is_kept() {
    let mut homed = Homed::new().await;
    let (drive, away) = (homed.fixture.drive.clone(), homed.away());
    *lock(&homed.library().volumes.at_step) = Some(Arc::new(move |step: &str| {
        if step == "edit: home committed" {
            std::fs::rename(&drive, &away).unwrap();
        }
    }));
    homed.library().delete_model(MODEL, false).await.unwrap();
    *lock(&homed.library().volumes.at_step) = None;
    let mine = home_dir(&homed.away(), MODEL).join("mine.txt");
    put_weight(&mine, b"mine");
    // As Windows sees it, or Linux on exFAT: only the older time of writing.
    let journal = homed.library().volumes.journals.list().unwrap().remove(0);
    assert_eq!(
        homed.library().volumes.journals.written(&journal, &mine),
        Some(cmp::Ordering::Less)
    );
    homed.plug_in();
    restart(&mut homed.fixture).await;
    let mine = homed.home().join("mine.txt");
    assert_eq!(std::fs::read(&mine).unwrap(), b"mine");
    let report = homed.library().list_library_volumes().await.unwrap();
    assert!(format!("{report:?}").contains("mine.txt"), "{report:?}");
    std::fs::remove_file(&mine).unwrap();
    restart(&mut homed.fixture).await;
    assert!(!homed.home().exists());
    assert!(homed.codes().await.is_empty());
}

/// A deletion stopped before the folder on the drive was removed. What was in
/// it then goes when it is finished. Another version of a weight, with an older
/// time, stays, and so does a file that comes while the folder is looked at.
#[tokio::test]
async fn a_late_deletion_removes_only_what_was_there() {
    for (replaced, added) in [(false, false), (true, false), (false, true)] {
        let mut homed = Homed::new().await;
        // Put there by hand, and in no record.
        std::fs::write(homed.home().join("todo.txt"), "mine").unwrap();
        let (drive, away) = (homed.fixture.drive.clone(), homed.away());
        *lock(&homed.library().volumes.at_step) = Some(Arc::new(move |step: &str| {
            if step == "edit: home committed" {
                std::fs::rename(&drive, &away).unwrap();
            }
        }));
        homed.library().delete_model(MODEL, false).await.unwrap();
        *lock(&homed.library().volumes.at_step) = None;
        let other = vec![7; weights(FILES[0]).len()];
        if replaced {
            put_weight(&home_dir(&homed.away(), MODEL).join(FILES[0]), &other);
        }
        homed.plug_in();
        if added {
            let place = homed.home().join("late.txt");
            *lock(&homed.library().volumes.at_step) = Some(Arc::new(move |step: &str| {
                if step == "copy: files compared" {
                    std::fs::write(&place, "late").unwrap();
                }
            }));
            homed.library().recover_volume_moves().await.unwrap();
            *lock(&homed.library().volumes.at_step) = None;
            let late = homed.home().join("late.txt");
            assert_eq!(std::fs::read(&late).unwrap(), b"late");
            std::fs::remove_file(&late).unwrap();
        }
        restart(&mut homed.fixture).await;
        assert_eq!(homed.home().exists(), replaced);
        if replaced {
            let kept = std::fs::read(homed.home().join(FILES[0])).unwrap();
            assert_eq!(kept, other);
        }
    }
}

#[tokio::test]
async fn looking_after_volumes_does_not_hold_the_library_for_nothing() {
    let homed = Homed::new().await;
    let authority = homed.library().mutation_authority.get().unwrap();
    let _busy = authority.root().try_acquire_execution_grant().unwrap();
    // With nothing to recover, the pass does not even ask for the library.
    let passed = homed
        .library()
        .look_after_volumes_unless_busy(&CopyControl::default())
        .unwrap();
    assert!(passed.is_some());
}

/// Two links of a model were mixed up by hand. The home stays, because it has
/// the only copy of the file that no link leads to.
#[tokio::test]
async fn a_move_back_with_mixed_up_links_loses_no_weight() {
    let mut homed = Homed::new().await;
    std::fs::rename(homed.dir.join(FILES[0]), homed.dir.join(FILES[1])).unwrap();
    match homed
        .library()
        .move_model_to_volume(MODEL, PRIMARY_VOLUME_ID)
        .await
        .unwrap()
    {
        ModelMoveOutcome::Accepted { .. } => {
            wait_for_move(homed.library(), MODEL).await;
        }
        ModelMoveOutcome::Refused { .. } => {}
    }
    restart(&mut homed.fixture).await;
    let mut left = tree(&homed.dir);
    left.extend(tree(&homed.root()));
    for name in FILES {
        let whole = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(weights(name)));
        assert!(left.values().any(|hash| *hash == whole), "{name}");
    }
}

/// Write `content` in place of `name` when the work comes to `step`.
fn change_at(library: &ModelLibrary, step: &'static str, path: PathBuf, content: &'static [u8]) {
    let once = AtomicBool::new(false);
    *lock(&library.volumes.at_step) = Some(Arc::new(move |now: &str| {
        if now == step && !once.swap(true, Ordering::AcqRel) {
            let new = path.with_extension("new");
            std::fs::write(&new, content).unwrap();
            std::fs::rename(&new, &path).unwrap();
        }
    }));
}

#[tokio::test]
async fn a_weight_changed_during_the_switch_is_never_replaced() {
    // Before the first file is replaced, the move is undone.
    let fixture = fixture().await;
    let volume = register(&fixture).await;
    let dir = add_model(&fixture.library, MODEL, &FILES).await;
    let path = dir.join("model.gguf");
    change_at(
        &fixture.library,
        "move out: home entered",
        path.clone(),
        b"newer",
    );
    let status = move_and_wait(&fixture.library, MODEL, &volume).await;
    assert_eq!(status.phase, ModelMovePhase::Failed, "{status:?}");
    assert_eq!(
        status.reason_code,
        Some(VolumeRefusalCode::ChangedDuringMove)
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"newer");
    assert_eq!(copies_on(&fixture.drive), 0);
    assert!(fixture.library.index().home_of(MODEL).unwrap().is_none());
    // The finished copy is the last one of the old version now.
    let journal = fixture.library.volumes.journals.list().unwrap().remove(0);
    let old = journal.volume_staging();
    assert_eq!(
        std::fs::read(old.join("model.gguf")).unwrap(),
        weights("model.gguf")
    );

    // After that, both versions stay.
    let second = dir.join("sub/mmproj-model.gguf");
    change_at(
        &fixture.library,
        "Switching 1",
        second.clone(),
        b"newer too",
    );
    let status = move_and_wait(&fixture.library, MODEL, &volume).await;
    assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
    let root = fixture.drive.canonicalize().unwrap();
    assert_eq!(std::fs::read(&second).unwrap(), b"newer too");
    assert_eq!(
        std::fs::read(home_dir(&root, MODEL).join("sub/mmproj-model.gguf")).unwrap(),
        weights("sub/mmproj-model.gguf")
    );
    *lock(&fixture.library.volumes.at_step) = None;

    // The first copy waits for a person, and holds up nothing else.
    let recover = || async {
        fixture.library.recover_volume_moves().await.unwrap();
        fixture.library.read_volumes(false).unwrap();
    };
    recover().await;
    let report = fixture.library.list_library_volumes().await.unwrap();
    let named = old.to_str().unwrap();
    assert!(
        report
            .issues
            .iter()
            .any(|issue| issue.reason.contains(named)),
        "{:?}",
        report.issues
    );
    std::fs::remove_dir_all(&old).unwrap();
    recover().await;
    assert!(fixture.library.volumes.journals.list().unwrap().is_empty());

    // So the home is not given up before a person chooses one.
    let (code, reason) = refused(&fixture.library, MODEL, PRIMARY_VOLUME_ID).await;
    assert_eq!(code, VolumeRefusalCode::FilesDiffer, "{reason}");
    std::fs::remove_file(home_dir(&root, MODEL).join("sub/mmproj-model.gguf")).unwrap();

    // On the way back a file put in place of a link stays as well.
    change_at(&fixture.library, "Switching 0", path.clone(), b"by hand");
    let status = move_and_wait(&fixture.library, MODEL, PRIMARY_VOLUME_ID).await;
    assert_eq!(status.phase, ModelMovePhase::Failed, "{status:?}");
    assert_eq!(std::fs::read(&path).unwrap(), b"by hand");
    assert_eq!(
        std::fs::read(home_dir(&root, MODEL).join("model.gguf")).unwrap(),
        b"newer"
    );
}

#[tokio::test]
async fn a_folder_of_a_volume_that_is_a_link_is_not_followed() {
    let homed = Homed::new().await;
    let elsewhere = homed.fixture.drive.with_file_name("elsewhere");
    let library = volume_library(&homed.root());
    std::fs::rename(library.join("llm"), &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, library.join("llm")).unwrap();
    let before = tree(&elsewhere);
    read_again(&homed);
    assert!(homed
        .codes()
        .await
        .contains(&LibraryVolumeIssueCode::UnlistedModel));
    let _ = homed.library().delete_model(MODEL, false).await;
    assert_eq!(tree(&elsewhere), before);
}

#[tokio::test]
async fn files_named_like_our_records_further_down_go_along() {
    let fixture = fixture().await;
    let volume = register(&fixture).await;
    let dir = add_model(&fixture.library, MODEL, &FILES).await;
    std::fs::create_dir(dir.join("compiled")).unwrap();
    std::fs::write(dir.join("compiled/metadata.json"), "[1]").unwrap();
    let status = move_and_wait(&fixture.library, MODEL, &volume).await;
    assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
    let root = fixture.drive.canonicalize().unwrap();
    let there = home_dir(&root, MODEL).join("compiled/metadata.json");
    assert_eq!(std::fs::read_to_string(&there).unwrap(), "[1]");
    fixture.library.read_volumes(true).unwrap();
    let report = fixture.library.list_library_volumes().await.unwrap();
    assert!(report.issues.is_empty(), "{:?}", report.issues);
}

#[tokio::test]
async fn an_earlier_copy_of_the_database_is_never_replaced() {
    let homed = Homed::new().await;
    let state = homed.fixture.library_root.join(".pumas-volumes");
    let kept = std::fs::read(state.join(INDEX_BACKUP)).unwrap();
    // The database is lost, and Pumas makes a new one.
    let downloads = homed.fixture.downloads.clone();
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(
            homed
                .fixture
                .library_root
                .join(format!("models.db{suffix}")),
        );
    }
    let library = open_library(&homed.fixture.library_root, &downloads).await;
    library.allow_same_filesystem_volumes_for_tests();
    library.read_volumes(true).unwrap();
    assert_eq!(std::fs::read(state.join(INDEX_BACKUP)).unwrap(), kept);
    assert!(state.join(format!("{INDEX_BACKUP}.2")).is_file());
    both_agree(&library, &homed.root(), MODEL);
}

#[tokio::test]
async fn duplicate_cleanup_leaves_two_copies_on_two_volumes() {
    let homed = Homed::new().await;
    let twin = add_model(homed.library(), "llm/acme/twin", &FILES).await;
    for dir in [&homed.dir, &twin] {
        homed
            .library()
            .update_metadata(dir, |metadata| metadata.repo_id = Some("acme/tiny".into()))
            .await
            .unwrap();
        homed.library().index_model_dir(dir).await.unwrap();
    }
    homed.library().cleanup_duplicate_repo_entries().unwrap();
    assert!(is_regular(&twin.join("model.gguf")));
    assert!(is_link(&homed.dir.join("model.gguf")));
}

#[tokio::test]
async fn a_volume_that_could_not_be_read_is_tried_again() {
    let homed = Homed::new().await;
    let database = volume_library(&homed.root()).join(INDEX_FILENAME);
    let aside = database.with_extension("aside");
    std::fs::rename(&database, &aside).unwrap();
    read_again(&homed);
    let refused = homed.report().await.volumes[1].changes_refused.clone();
    assert_eq!(refused.unwrap().code, VolumeRefusalCode::RecordsUnreadable);
    assert!(look_after(&homed), "later");
    std::fs::rename(&aside, &database).unwrap();
    // Or when a person asks.
    homed.library().find_library_volumes().await.unwrap();
    assert!(homed.report().await.volumes[1].changes_refused.is_none());
    homed.note("again").await.unwrap();
}
