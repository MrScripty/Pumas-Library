//! Completing volumes of v0.9.0 (ADR 0019 §9): what is there afterwards, what
//! holds a model back, and that stopping at any step loses nothing.
#![cfg(unix)]

use super::volume_homes_tests::{both_agree, put_weight, tree};
use super::volume_test_fixture::*;
use super::*;
use crate::model_library::volumes::filesystem::FilesystemFacts;
use crate::model_library::volumes::{LibraryVolumeIssueCode, VolumeCompletion, INDEX_FILENAME};

const FILES: [&str; 2] = ["model.gguf", "sub/mmproj-model.gguf"];
const OTHER: &str = "vlm/acme/other";

pub(super) fn journaling(_path: &Path) -> FilesystemFacts {
    FilesystemFacts {
        name: Some("ext4".into()),
        ..FilesystemFacts::default()
    }
}

fn use_facts(library: &ModelLibrary, facts: fn(&Path) -> FilesystemFacts) {
    library.set_filesystem_probe(FilesystemProbe {
        facts,
        ..FilesystemProbe::SYSTEM
    });
}

/// A library with two models as v0.9.0 leaves them on a drive, and one that
/// stayed on the main drive.
struct Old {
    fixture: Fixture,
    volume: String,
    payload: String,
}

impl Old {
    async fn new() -> Self {
        let fixture = fixture().await;
        use_facts(&fixture.library, journaling);
        let volume = register(&fixture).await;
        let dir = add_model(&fixture.library, MODEL, &FILES).await;
        std::fs::write(dir.join("README.md"), "about it").unwrap();
        std::fs::create_dir(dir.join("tokenizer")).unwrap();
        std::fs::write(dir.join("tokenizer/vocab.txt"), "a b c").unwrap();
        add_model(&fixture.library, OTHER, &["other.safetensors"]).await;
        add_model(&fixture.library, "llm/acme/stays", &["stays.gguf"]).await;
        let library = &fixture.library;
        library
            .submit_model_review(MODEL, serde_json::json!({"notes": "by hand"}), "me", None)
            .await
            .unwrap();
        library
            .index()
            .set_link_exclusion(MODEL, "comfyui", true)
            .unwrap();
        let payload = place_as_v0_9(&fixture, MODEL, &volume);
        place_as_v0_9(&fixture, OTHER, &volume);
        let mut old = Self {
            fixture,
            volume,
            payload,
        };
        // As a start of Pumas leaves it.
        old.restart().await;
        old
    }

    async fn restart(&mut self) {
        let library = open_library(&self.fixture.library_root, &self.fixture.downloads).await;
        library.allow_same_filesystem_volumes_for_tests();
        use_facts(&library, journaling);
        library.recover_volume_moves().await.unwrap();
        self.fixture.library = library;
    }

    fn library(&self) -> &ModelLibrary {
        &self.fixture.library
    }

    fn root(&self) -> PathBuf {
        self.fixture.drive.canonicalize().unwrap()
    }

    fn payload_dir(&self) -> PathBuf {
        payloads_root(&self.root()).join(&self.payload)
    }

    fn pass(&self) -> bool {
        self.library()
            .look_after_volumes(&CopyControl::default())
            .unwrap()
    }

    fn progress(&self) -> VolumeCompletion {
        self.library().completion(&self.volume).unwrap()
    }

    /// The first model is held back with `code`, as it was, and usable.
    fn held(&self, code: VolumeRefusalCode) -> String {
        let before = tree(&self.payload_dir());
        let whole = everything(self.library());
        assert!(self.pass(), "tried again later");
        let progress = self.progress();
        let held = progress
            .held_back
            .iter()
            .find(|held| held.model_id == MODEL)
            .unwrap_or_else(|| panic!("{progress:?}"));
        assert_eq!(held.code, code, "{}", held.reason);
        assert_eq!(tree(&self.payload_dir()), before);
        everything(self.library()).expect(&whole, "held back");
        assert!(self.library().get_primary_model_file(MODEL).is_some());
        assert!(self.library().index().home_of(MODEL).unwrap().is_none());
        held.reason.clone()
    }

    fn done(&self, models: &[&str]) {
        for model_id in models {
            both_agree(self.library(), &self.root(), model_id);
        }
        assert_eq!(
            std::fs::read_dir(payloads_root(&self.root()))
                .unwrap()
                .count(),
            0
        );
    }
}

#[tokio::test]
async fn models_of_v0_9_get_their_home_once_and_nothing_changes_for_them() {
    let old = Old::new().await;
    let before = everything(old.library());
    let weights: Vec<u64> = FILES
        .iter()
        .map(|name| inode(&old.payload_dir().join(name)))
        .collect();

    assert!(!old.pass());
    everything(old.library()).expect(&before, "afterwards");
    old.done(&[MODEL, OTHER]);
    let home = home_dir(&old.root(), MODEL);
    let now: Vec<u64> = FILES.iter().map(|name| inode(&home.join(name))).collect();
    assert_eq!(now, weights, "the weights are the same files");
    assert_eq!(
        std::fs::read(home.join("tokenizer/vocab.txt")).unwrap(),
        b"a b c"
    );
    let progress = old.progress();
    assert_eq!((progress.completed, progress.remaining), (2, 0));
    assert!(progress.held_back.is_empty());
    let report = old.library().list_library_volumes().await.unwrap();
    assert!(report.issues.is_empty(), "{:?}", report.issues);
    assert!(report.moves.is_empty());
    assert_eq!(report.volumes[1].completing, Some(progress));

    // The backup is the database of before, as v0.9.0 can open it.
    let backup = old
        .fixture
        .library_root
        .join(".pumas-volumes")
        .join(super::volume_homes::INDEX_BACKUP);
    let backup = rusqlite::Connection::open(backup).unwrap();
    let models: u32 = backup
        .query_row("SELECT COUNT(*) FROM models", [], |row| row.get(0))
        .unwrap();
    assert_eq!(models, 3);
    let homes: u32 = backup
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name = 'model_homes'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(homes, 0);

    // The files are hashed afterwards, and then never again.
    let control = CopyControl::default();
    let mut hashed = 0;
    let mut unread = HashSet::new();
    // One that cannot be read keeps no other from it.
    let first = home_dir(&old.root(), MODEL).join("model.gguf");
    let away = first.with_extension("away");
    std::fs::rename(&first, &away).unwrap();
    while old.library().hash_next_file(&control, &mut unread).unwrap() {
        hashed += 1;
    }
    assert_eq!((hashed, unread.len()), (2, 1));
    std::fs::rename(&away, &first).unwrap();
    let mut unread = HashSet::new();
    assert!(old.library().hash_next_file(&control, &mut unread).unwrap());
    let (main, drive) = (
        tree(&old.fixture.library_root.join("llm")),
        tree(&old.root()),
    );
    assert!(!old.pass());
    assert!(!old.library().hash_next_file(&control, &mut unread).unwrap());
    assert_eq!(tree(&old.fixture.library_root.join("llm")), main);
    assert_eq!(tree(&old.root()), drive);
    assert!(old
        .library()
        .list_library_volumes()
        .await
        .unwrap()
        .issues
        .is_empty());

    // And the model can go back.
    let status = move_and_wait(old.library(), MODEL, PRIMARY_VOLUME_ID).await;
    assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
    everything(old.library()).expect(&before, "afterwards");
}

fn inode(path: &Path) -> u64 {
    std::os::unix::fs::MetadataExt::ino(&std::fs::symlink_metadata(path).unwrap())
}

#[tokio::test]
async fn completing_stopped_at_every_step_loses_nothing_and_goes_on() {
    let steps = Arc::new(StdMutex::new(Vec::<String>::new()));
    let old = Old::new().await;
    let seen = steps.clone();
    *lock(&old.library().volumes.at_step) = Some(Arc::new(move |step: &str| {
        lock(&seen).push(step.to_string())
    }));
    old.pass();
    let mut steps = lock(&steps).clone();
    let mut known = HashSet::new();
    steps.retain(|step| known.insert(step.clone()));
    assert!(steps.len() >= 9, "{steps:?}");

    for step in steps {
        let mut old = Old::new().await;
        let before = everything(old.library());
        let on_volume = tree(&old.root());
        *lock(&old.library().volumes.stop_at) = Some(step.clone());
        // Comparing the files once more is not part of completing the model.
        assert!(old.pass() || step.starts_with("edit: "), "{step}");
        // Every weight that was there is there, under one of its two names.
        let now = tree(&old.root());
        for (path, content) in &on_volume {
            let name = path.file_name().unwrap();
            assert!(
                now.iter()
                    .any(|(other, same)| other.file_name() == Some(name) && same == content),
                "{step}: {}",
                path.display()
            );
        }

        // Pumas starts again.
        old.restart().await;
        everything(old.library()).expect(&before, &step);
        assert!(!old.pass(), "{step}: {:?}", old.progress());
        everything(old.library()).expect(&before, &step);
        old.done(&[MODEL, OTHER]);
        assert!(old.library().volumes.journals.list().unwrap().is_empty());
        let report = old.library().list_library_volumes().await.unwrap();
        assert!(report.issues.is_empty(), "{step}: {:?}", report.issues);
    }
}

#[tokio::test]
async fn a_model_that_cannot_be_completed_works_as_before_and_says_why() {
    fn fat(_path: &Path) -> FilesystemFacts {
        FilesystemFacts {
            name: Some("exfat".into()),
            ..FilesystemFacts::default()
        }
    }
    fn unknown(_path: &Path) -> FilesystemFacts {
        FilesystemFacts::default()
    }
    fn read_only(path: &Path) -> FilesystemFacts {
        FilesystemFacts {
            read_only: true,
            ..journaling(path)
        }
    }
    let old = Old::new().await;
    let untouched = tree(&old.root());
    for (facts, code) in [
        (fat as fn(&Path) -> _, VolumeRefusalCode::UnsafeRename),
        (unknown, VolumeRefusalCode::UnsafeRename),
        (read_only, VolumeRefusalCode::NotWritable),
    ] {
        use_facts(old.library(), facts);
        old.held(code);
        assert_eq!(tree(&old.root()), untouched, "nothing is written there");
        assert!(!old.library().index().has_homes_schema().unwrap());
    }
    use_facts(old.library(), journaling);

    // A weight that is shorter, and one that is gone.
    let weight = old.payload_dir().join("sub/mmproj-model.gguf");
    let content = std::fs::read(&weight).unwrap();
    std::fs::write(&weight, b"short").unwrap();
    assert!(old.held(VolumeRefusalCode::FilesDiffer).contains("5 bytes"));
    assert_eq!(old.progress().completed, 1, "the other model goes on");
    std::fs::write(&weight, content).unwrap();

    // Another model with links into the same folder.
    let twin = "llm/acme/twin";
    let twin_dir = add_model(old.library(), twin, &["model.gguf"]).await;
    std::fs::remove_file(twin_dir.join("model.gguf")).unwrap();
    std::os::unix::fs::symlink(
        old.payload_dir().join("model.gguf"),
        twin_dir.join("model.gguf"),
    )
    .unwrap();
    assert!(old
        .held(VolumeRefusalCode::ModelExistsOnVolume)
        .contains(twin));
    std::fs::remove_dir_all(&twin_dir).unwrap();

    // The folder it would get is there already.
    let taken = home_dir(&old.root(), MODEL);
    std::fs::create_dir_all(&taken).unwrap();
    std::fs::write(taken.join("mine.txt"), "mine").unwrap();
    old.held(VolumeRefusalCode::ModelExistsOnVolume);
    assert_eq!(std::fs::read(taken.join("mine.txt")).unwrap(), b"mine");
    std::fs::remove_dir_all(&taken).unwrap();

    // Someone else's file beside the weights, under a name of the model's.
    let readme = old.payload_dir().join("README.md");
    std::fs::write(&readme, "not from Pumas").unwrap();
    old.held(VolumeRefusalCode::FilesDiffer);
    assert_eq!(std::fs::read(&readme).unwrap(), b"not from Pumas");
    std::fs::remove_file(&readme).unwrap();

    // One that no model file is called stays, and goes along.
    std::fs::write(old.payload_dir().join("todo.txt"), "keep").unwrap();
    assert!(!old.pass());
    old.done(&[MODEL, OTHER]);
    assert_eq!(std::fs::read(taken.join("todo.txt")).unwrap(), b"keep");
}

#[tokio::test]
async fn a_folder_that_became_a_link_is_left_alone() {
    let old = Old::new().await;
    let elsewhere = old.root().join("elsewhere");
    std::fs::rename(old.payload_dir(), &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, old.payload_dir()).unwrap();
    let before = tree(&elsewhere);
    let whole = everything(old.library());
    assert!(old.pass());
    assert_eq!(
        old.progress().held_back[0].code,
        VolumeRefusalCode::FilesDiffer
    );
    assert_eq!(tree(&elsewhere), before);
    everything(old.library()).expect(&whole, "afterwards");
}

#[tokio::test]
async fn a_volume_that_is_away_is_completed_when_it_returns() {
    let old = Old::new().await;
    let before = everything(old.library());
    let away = old.fixture.drive.with_file_name("away");
    // Pulled out right after the folder got its new name.
    let (from, to) = (old.fixture.drive.clone(), away.clone());
    *lock(&old.library().volumes.at_step) = Some(Arc::new(move |step: &str| {
        if step == "migrate: folder renamed" && from.exists() {
            std::fs::rename(&from, &to).unwrap();
        }
    }));
    old.pass();
    *lock(&old.library().volumes.at_step) = None;
    assert!(!old.pass(), "nothing to do for a drive that is away");
    let report = old.library().list_library_volumes().await.unwrap();
    assert_eq!(report.volumes[1].state, LibraryVolumeState::Offline);
    assert_eq!(report.volumes[1].completing, None);
    let refused = |model_id: &str| {
        let placement = report
            .placements
            .iter()
            .find(|placement| placement.model_id == model_id)
            .unwrap();
        [&placement.changes_refused, &placement.deletion_refused]
            .map(|refusal| refusal.as_ref().map(|refusal| refusal.code))
    };
    let switching = Some(VolumeRefusalCode::MoveInProgress);
    assert_eq!(refused(MODEL), [switching, switching]);
    // The records of this one are still here only.
    assert_eq!(
        refused(OTHER),
        [Some(VolumeRefusalCode::VolumeOffline), None]
    );
    let error = old
        .library()
        .set_link_exclusion(MODEL, "krita", true)
        .await
        .unwrap_err();
    assert!(is_volume_refusal(&error), "{error}");
    let error = old
        .library()
        .submit_model_review(MODEL, serde_json::json!({"notes": "x"}), "me", None)
        .await
        .unwrap_err();
    assert!(is_volume_refusal(&error), "{error}");

    std::fs::rename(&away, &old.fixture.drive).unwrap();
    assert!(!old.pass());
    everything(old.library()).expect(&before, "afterwards");
    old.done(&[MODEL, OTHER]);
}

#[tokio::test]
async fn a_file_with_other_content_is_found_afterwards_and_only_reported() {
    let old = Old::new().await;
    let weight = old.payload_dir().join("model.gguf");
    let mut content = std::fs::read(&weight).unwrap();
    content[0] ^= 0xff;
    std::fs::write(&weight, &content).unwrap();
    assert!(!old.pass());
    while old
        .library()
        .hash_next_file(&CopyControl::default(), &mut HashSet::new())
        .unwrap()
    {}
    let report = old.library().list_library_volumes().await.unwrap();
    let issue = report
        .issues
        .iter()
        .find(|issue| issue.code == LibraryVolumeIssueCode::ContentDiffers)
        .unwrap();
    assert_eq!(issue.model_id.as_deref(), Some(MODEL));
    let home = home_dir(&old.root(), MODEL);
    assert_eq!(std::fs::read(home.join("model.gguf")).unwrap(), content);
    assert!(old.library().get_primary_model_file(MODEL).is_some());
}

#[tokio::test]
async fn a_change_made_while_a_model_is_completed_reaches_its_home() {
    let old = Old::new().await;
    // Not through the library's lock: a link exclusion only changes a row.
    let library = old.library().clone();
    *lock(&old.library().volumes.at_step) = Some(Arc::new(move |step: &str| {
        if step == "migrate: records copied" {
            let excluded = library.index().is_link_excluded(MODEL, "krita").unwrap();
            library
                .index()
                .set_link_exclusion(MODEL, "krita", !excluded)
                .unwrap();
        }
    }));
    assert!(!old.pass());
    // Once for each of the two models.
    assert!(!old
        .library()
        .index()
        .is_link_excluded(MODEL, "krita")
        .unwrap());
    both_agree(old.library(), &old.root(), MODEL);
}

#[tokio::test]
async fn an_unfinished_move_of_v0_9_is_recovered_first() {
    let old = Old::new().await;
    // v0.9.0 stopped while it replaced the files with links.
    let dir = old.fixture.library_root.join(MODEL);
    let manifest = old
        .library()
        .volumes
        .journals
        .read_manifest(&old.payload)
        .unwrap()
        .unwrap();
    std::fs::remove_file(dir.join("model.gguf")).unwrap();
    std::fs::write(dir.join("model.gguf"), weights("model.gguf")).unwrap();
    let mut journal = new_journal(
        JournalKind::ToVolume,
        MODEL,
        &dir,
        &old.volume,
        &old.root(),
        &old.payload,
        0,
    );
    journal.phase = JournalPhase::Switching;
    journal.files = manifest.files;
    for file in &mut journal.files {
        file.source = None;
    }
    old.library().volumes.journals.write(&journal).unwrap();
    let before = everything(old.library());
    assert!(!old.pass());
    everything(old.library()).expect(&before, "afterwards");
    old.done(&[MODEL, OTHER]);
}

/// The drive holds everything: a folder that has the shape of the library,
/// with its own database.
#[tokio::test]
async fn a_completed_drive_opens_alone_with_the_same_models() {
    let old = Old::new().await;
    let before = everything(old.library());
    assert!(!old.pass());
    let library = volume_library(&old.root());
    let alone = crate::index::ModelIndex::open_read_only(library.join(INDEX_FILENAME)).unwrap();
    let mut ids: Vec<String> = alone
        .list_all()
        .unwrap()
        .into_iter()
        .map(|record| record.id)
        .collect();
    ids.sort();
    assert_eq!(ids, [MODEL, OTHER]);
    for (relative, content) in &before.files {
        if relative.starts_with("llm/acme/stays") || relative.ends_with("metadata.json")
            // Pumas makes this copy on each side when it needs one.
            || relative.ends_with("metadata.json.bak")
        {
            continue;
        }
        assert_eq!(
            std::fs::read_to_string(library.join(relative))
                .as_ref()
                .ok(),
            Some(content),
            "{}",
            relative.display()
        );
    }
}

#[tokio::test]
async fn a_folder_copied_with_its_links_holds_the_model_back_unlisted_or_not() {
    let old = Old::new().await;
    // With Pumas closed, a person copied the folder of the model.
    let copy = old.fixture.library_root.join("llm/acme/copy");
    let copied = std::process::Command::new("cp")
        .arg("-a")
        .arg(old.fixture.library_root.join(MODEL))
        .arg(&copy)
        .status()
        .unwrap();
    assert!(copied.success());
    let reason = old.held(VolumeRefusalCode::ModelExistsOnVolume);
    assert!(reason.contains("llm/acme/copy"), "{reason}");
    assert!(copy.join("model.gguf").exists());
    std::fs::remove_dir_all(&copy).unwrap();
    assert!(!old.pass());
    old.done(&[MODEL, OTHER]);
}

#[tokio::test]
async fn a_folder_another_program_takes_away_keeps_its_links_and_is_found_again() {
    let old = Old::new().await;
    let link = old.fixture.library_root.join(MODEL).join(FILES[0]);
    let before = std::fs::read_link(&link).unwrap();
    let aside = old.fixture.drive.with_file_name("aside");
    let (from, to) = (old.payload_dir(), aside.clone());
    *lock(&old.library().volumes.at_step) = Some(Arc::new(move |step: &str| {
        if step == "migrate: records copied" && from.exists() {
            std::fs::rename(&from, &to).unwrap();
        }
    }));
    assert!(old.pass(), "tried again later");
    *lock(&old.library().volumes.at_step) = None;
    assert_eq!(std::fs::read_link(&link).unwrap(), before);
    let held = &old.progress().held_back[0];
    assert_eq!(held.model_id, MODEL, "{}", held.reason);
    std::fs::rename(&aside, old.payload_dir()).unwrap();
    let mut old = old;
    old.restart().await;
    old.pass();
    old.done(&[MODEL, OTHER]);
}

#[tokio::test]
async fn a_weight_added_after_the_move_goes_along() {
    let old = Old::new().await;
    let added = old.fixture.library_root.join(MODEL).join("late.gguf");
    put_weight(&added, b"added later");
    assert!(!old.pass(), "nothing waits");
    assert!(is_link(&added));
    assert_eq!(
        std::fs::read(home_dir(&old.root(), MODEL).join("late.gguf")).unwrap(),
        b"added later"
    );
    old.done(&[MODEL, OTHER]);
}

/// A scan of v0.9.0 failed to move a model whose drive is away now. What is on
/// the drive cannot be seen, so its claims stay until the drive is back.
#[tokio::test]
async fn a_drive_that_is_away_keeps_the_claims_of_a_failed_move() {
    let old = Old::new().await;
    let library = old.library();
    let dir = old.fixture.library_root.join(MODEL);
    library
        .update_metadata(&dir, |metadata| metadata.family = Some("other".into()))
        .await
        .unwrap();
    let wanted = "llm/other/tiny";
    let claimed = || -> Vec<String> {
        let claims = library.index().list_intent_model_deletion_claims().unwrap();
        claims.into_iter().map(|claim| claim.model_id).collect()
    };
    for model_id in [MODEL, wanted] {
        library
            .index()
            .claim_intent_model_deletion(model_id, uuid::Uuid::new_v4())
            .unwrap();
    }
    let away = old.fixture.drive.with_file_name("drive-away");
    std::fs::rename(&old.fixture.drive, &away).unwrap();
    assert_eq!(library.reclassify_model(MODEL).await.unwrap(), None);
    assert_eq!(claimed(), [MODEL, wanted]);
    std::fs::rename(&away, &old.fixture.drive).unwrap();
    let moved = library.reclassify_model(MODEL).await.unwrap();
    assert_eq!(moved.as_deref(), Some(wanted));
    assert!(claimed().is_empty());
}
