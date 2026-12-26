//! The work on volumes with a process that is killed, and a drive that is
//! really unmounted, turns read-only or is full, at every step of it (ADR
//! 0019, phase 3).
//!
//! The process under test is this test program, started again for one test
//! that otherwise does nothing.
#![cfg(target_os = "linux")]

use super::volume_alone_tests::open_alone;
use super::volume_homes_tests::{both_agree, put_weight, tree};
use super::volume_test_fixture::*;
use super::*;
use crate::index::VolumeIndex;
use crate::model_library::volumes::alone::AloneVolume;
use crate::model_library::volumes::filesystem::FilesystemFacts;
use crate::model_library::volumes::LibraryVolumeIssueCode;
use std::process::{Command, Output};

const FILES: [&str; 2] = ["model.gguf", "sub/mmproj-model.gguf"];
const PLACE: &str = "PUMAS_TEST_VOLUME_PLACE";
const WORK: &str = "PUMAS_TEST_VOLUME_WORK";
const TROUBLE: &str = "PUMAS_TEST_VOLUME_TROUBLE";
const HERE: &str = "model_library::library::volume_moves::volume_interruption_tests";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Work {
    Complete,
    MoveOut,
    MoveBack,
    Edit,
    AddWeight,
    Delete,
    /// The volume is open by itself, for these three.
    EditAlone,
    AddAlone,
    DeleteAlone,
}

const ADDED_MODEL: &str = "llm/acme/added";
const ADDED: &str = "added.gguf";

const ALL: [Work; 9] = [
    Work::Complete,
    Work::MoveOut,
    Work::MoveBack,
    Work::Edit,
    Work::AddWeight,
    Work::Delete,
    Work::EditAlone,
    Work::AddAlone,
    Work::DeleteAlone,
];

impl Work {
    fn alone(self) -> bool {
        matches!(self, Self::EditAlone | Self::AddAlone | Self::DeleteAlone)
    }
}

/// The drive as it is, on a filesystem that keeps renamed folders.
fn facts(path: &Path) -> FilesystemFacts {
    FilesystemFacts {
        name: Some("ext4".into()),
        ..(FilesystemProbe::SYSTEM.facts)(path)
    }
}

/// Where a library and its drive are, for another process.
#[derive(Clone)]
struct Place {
    library: PathBuf,
    downloads: PathBuf,
    drive: PathBuf,
}

impl Place {
    fn below(top: &Path) -> Self {
        let place = Self {
            library: top.join("library"),
            downloads: top.join("downloads"),
            drive: top.join("drive"),
        };
        for folder in [&place.downloads, &place.drive] {
            std::fs::create_dir_all(folder).unwrap();
        }
        place
    }

    async fn open(&self) -> Fixture {
        let library = open_library(&self.library, &self.downloads).await;
        library.allow_same_filesystem_volumes_for_tests();
        library.set_filesystem_probe(FilesystemProbe {
            facts,
            ..FilesystemProbe::SYSTEM
        });
        Fixture {
            library_root: library.library_root().to_path_buf(),
            _temp: tempfile::tempdir().unwrap(),
            downloads: self.downloads.clone(),
            drive: self.drive.clone(),
            library,
        }
    }

    /// The library that `work` is done in.
    async fn open_for(&self, work: Work) -> Fixture {
        let mut fixture = self.open().await;
        if work.alone() {
            fixture.library = open_alone(&self.drive, &self.library.with_file_name("here")).await;
            fixture.library_root = fixture.library.library_root().to_path_buf();
        } else if work != Work::Complete {
            look(&fixture);
        }
        fixture
    }

    /// Pumas starts: what was left undone goes on, and the volumes are read.
    async fn start(&self) -> Fixture {
        let fixture = self.open().await;
        fixture.library.recover_volume_moves().await.unwrap();
        fixture
            .library
            .look_after_volumes_now(&Arc::default())
            .await
            .unwrap();
        fixture
    }
}

fn look(fixture: &Fixture) -> bool {
    fixture
        .library
        .look_after_volumes(&CopyControl::default())
        .unwrap()
}

fn volume_of(fixture: &Fixture) -> String {
    fixture.library.volumes.registry().load().unwrap()[0]
        .volume_id
        .clone()
}

/// A model with details a person entered, where `work` starts.
async fn prepare(place: &Place, work: Work) {
    let fixture = place.open().await;
    let volume = register(&fixture).await;
    let dir = add_model(&fixture.library, MODEL, &FILES).await;
    std::fs::write(dir.join("README.md"), "about it").unwrap();
    fixture
        .library
        .submit_model_review(MODEL, serde_json::json!({"notes": "before"}), "me", None)
        .await
        .unwrap();
    match work {
        Work::MoveOut => {}
        Work::Complete => {
            place_as_v0_9(&fixture, MODEL, &volume);
        }
        Work::MoveBack
        | Work::Edit
        | Work::AddWeight
        | Work::Delete
        | Work::EditAlone
        | Work::AddAlone
        | Work::DeleteAlone => {
            let status = move_and_wait(&fixture.library, MODEL, &volume).await;
            assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
        }
    }
    drop(fixture);
    if work != Work::Complete {
        place.start().await;
    }
}

/// Do the work. It may fail: that is what the tests are about.
async fn run(fixture: &Fixture, work: Work) {
    let library = &fixture.library;
    let moved = |target: String| async move {
        match library.move_model_to_volume(MODEL, &target).await.unwrap() {
            ModelMoveOutcome::Accepted { .. } => {
                wait_for_move(library, MODEL).await;
            }
            ModelMoveOutcome::Refused { reason, .. } => eprintln!("refused: {reason}"),
        }
    };
    match work {
        Work::Complete => {
            let _ = library.look_after_volumes(&CopyControl::default());
        }
        Work::MoveOut => moved(volume_of(fixture)).await,
        Work::MoveBack => moved(PRIMARY_VOLUME_ID.into()).await,
        Work::Edit | Work::EditAlone => {
            let _ = library
                .submit_model_review(MODEL, serde_json::json!({"notes": "after"}), "me", None)
                .await;
            let readme =
                std::fs::write(library.library_root().join(MODEL).join("README.md"), "new");
            assert!(work.alone() || readme.is_ok());
            let _ = library
                .index_model_dir(&library.library_root().join(MODEL))
                .await;
        }
        Work::AddWeight => {
            put_weight(&library.library_root().join(MODEL).join(ADDED), b"added");
            let _ = library.look_after_volumes(&CopyControl::default());
        }
        Work::AddAlone => {
            let _ = try_add_model(library, ADDED_MODEL, &[ADDED]).await;
        }
        Work::Delete | Work::DeleteAlone => {
            if let Err(error) = library.delete_model(MODEL, false).await {
                eprintln!("not deleted: {error}");
            }
        }
    }
}

/// The steps `work` goes through.
async fn steps_of(work: Work) -> Vec<String> {
    let top = tempfile::tempdir().unwrap();
    let place = Place::below(top.path());
    prepare(&place, work).await;
    let fixture = place.open_for(work).await;
    let steps = Arc::new(StdMutex::new(Vec::<String>::new()));
    let seen = steps.clone();
    *lock(&fixture.library.volumes.at_step) = Some(Arc::new(move |step: &str| {
        let mut seen = lock(&seen);
        if !seen.iter().any(|known| known == step) {
            seen.push(step.to_string());
        }
    }));
    run(&fixture, work).await;
    let steps = lock(&steps).clone();
    assert!(steps.len() >= 2, "{work:?}: {steps:?}");
    steps
}

/// Nothing is lost: the model is as it was, or as the work leaves it, and
/// both drives say the same.
async fn check(place: &Place, work: Work, before: &Everything, when: &str) {
    if work.alone() {
        // It can be opened by itself again, or go straight to its library.
        drop(place.open_for(work).await);
    }
    let fixture = place.start().await;
    let library = &fixture.library;
    let row = library.index().get(MODEL).unwrap();
    let deleted_alone = work == Work::DeleteAlone && !home_dir(&place.drive, MODEL).exists();
    if deleted_alone {
        // Its links lead nowhere now. A person removes the entry, after that
        // nothing is left to say.
        assert_eq!(copies_on(&place.drive), 0, "{when}");
        assert!(row.is_some(), "{when}");
        let report = library.list_library_volumes().await.unwrap();
        let codes: Vec<_> = report.issues.iter().map(|issue| issue.code).collect();
        assert_eq!(codes, [LibraryVolumeIssueCode::ModelGone], "{when}");
        library.delete_model(MODEL, false).await.unwrap();
        assert!(library.index().get(MODEL).unwrap().is_none(), "{when}");
    }
    let now = everything(library);
    match work {
        Work::Complete | Work::MoveOut | Work::MoveBack => now.expect(before, when),
        Work::Edit | Work::EditAlone => {
            let row = row.as_ref().unwrap();
            let notes = row.metadata["notes"].as_str().unwrap();
            assert!(["before", "after"].contains(&notes), "{when}: {notes}");
            let details: Value =
                crate::metadata::atomic_read_json(&place.library.join(MODEL).join("metadata.json"))
                    .unwrap()
                    .unwrap();
            assert_eq!(details["notes"], notes, "{when}");
            assert_eq!(details["reviewed_by"], "me", "{when}");
            assert!(details["reviewed_at"].is_string(), "{when}");
            for (path, content) in &before.files {
                if !["metadata.json", "metadata.json.bak", "README.md"]
                    .iter()
                    .any(|name| path.ends_with(name))
                {
                    assert_eq!(
                        now.files.get(path),
                        Some(content),
                        "{when}: {}",
                        path.display()
                    );
                }
            }
        }
        Work::AddWeight => {
            let added = place.library.join(MODEL).join(ADDED);
            assert_eq!(std::fs::read(&added).unwrap(), b"added", "{when}");
            assert!(is_link(&added), "{when}");
            for (path, content) in &before.files {
                assert_eq!(
                    now.files.get(path),
                    Some(content),
                    "{when}: {}",
                    path.display()
                );
            }
        }
        Work::AddAlone => {
            for (path, content) in &before.files {
                assert_eq!(now.files.get(path), Some(content), "{when}: {path:?}");
            }
            if library.index().get(ADDED_MODEL).unwrap().is_some() {
                both_agree(library, &place.drive.canonicalize().unwrap(), ADDED_MODEL);
                let added = place.library.join(ADDED_MODEL).join(ADDED);
                assert_eq!(std::fs::read(added).unwrap(), weights(ADDED), "{when}");
            }
        }
        Work::DeleteAlone if deleted_alone => {
            assert!(now.files.is_empty(), "{when}: {:?}", now.files.keys());
        }
        Work::DeleteAlone if when.contains("alone: committed") => {
            // The deletion a person asked for removed the records and not yet
            // the files, so the model is listed again from its metadata.json.
            // Only who reviewed it, and when, was in the records alone.
            let reviewed_by_nobody = |all: &Everything| {
                let mut files = all.files.clone();
                for (path, content) in &mut files {
                    if path.ends_with("metadata.json") {
                        let mut details: serde_json::Value = serde_json::from_str(content).unwrap();
                        details["reviewed_by"].take();
                        details["reviewed_at"].take();
                        *content = details.to_string();
                    }
                }
                files
            };
            assert_eq!(row.unwrap().metadata["notes"], "before", "{when}");
            assert_eq!(
                reviewed_by_nobody(&now),
                reviewed_by_nobody(before),
                "{when}"
            );
        }
        Work::DeleteAlone => now.expect(before, when),
        Work::Delete => {
            if row.is_none() {
                assert!(now.files.is_empty(), "{when}: {:?}", now.files.keys());
                assert_eq!(copies_on(&place.drive), 0, "{when}");
            } else {
                now.expect(before, when);
            }
        }
    }
    let root = place.drive.canonicalize().unwrap();
    match library.index().home_of(MODEL).unwrap() {
        Some(_) => both_agree(library, &root, MODEL),
        None => assert_eq!(copies_on(&root), 0, "{when}"),
    }
    assert!(
        library.volumes.journals.list().unwrap().is_empty(),
        "{when}"
    );
    let report = library.list_library_volumes().await.unwrap();
    assert!(report.issues.is_empty(), "{when}: {:?}", report.issues);
    assert!(report.moves.is_empty(), "{when}: {:?}", report.moves);
    // Starting again changes nothing.
    let after = (tree(&place.library.join("llm")), tree(&root));
    drop(fixture);
    place.start().await;
    assert_eq!(
        (tree(&place.library.join("llm")), tree(&root)),
        after,
        "{when}"
    );
}

fn child(name: &str, command: &mut Command) -> Output {
    command
        .args([
            "--exact",
            &format!("{HERE}::{name}"),
            "--ignored",
            "--nocapture",
        ])
        .output()
        .unwrap()
}

#[tokio::test]
#[ignore = "started by a_killed_process_loses_nothing_at_any_step"]
async fn work_until_killed() {
    let Some(top) = std::env::var_os(PLACE) else {
        return;
    };
    let work = std::env::var(WORK).unwrap();
    let work = ALL
        .into_iter()
        .find(|name| format!("{name:?}") == work)
        .unwrap();
    let fixture = Place::below(Path::new(&top)).open_for(work).await;
    run(&fixture, work).await;
}

#[tokio::test]
async fn a_killed_process_loses_nothing_at_any_step() {
    use std::os::unix::process::ExitStatusExt;
    for work in ALL {
        for step in steps_of(work).await {
            let when = format!("{work:?} killed at {step}");
            let top = tempfile::tempdir().unwrap();
            let place = Place::below(top.path());
            prepare(&place, work).await;
            let before = everything(&place.open().await.library);
            let output = child(
                "work_until_killed",
                Command::new(std::env::current_exe().unwrap())
                    .env(PLACE, top.path())
                    .env(WORK, format!("{work:?}"))
                    .env("PUMAS_TEST_KILL_AT", &step),
            );
            assert_eq!(
                output.status.signal(),
                Some(libc::SIGKILL),
                "{when}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            check(&place, work, &before, &when).await;
        }
    }
}

/// A drive leaves with work on it unfinished, and a model on it is edited
/// where the drive is opened by itself. The work then goes on without losing
/// the edit or a file.
#[tokio::test]
async fn an_edit_made_alone_while_work_is_unfinished_is_kept() {
    let mut edited = 0;
    for work in ALL.into_iter().filter(|work| !work.alone()) {
        for step in steps_of(work).await {
            let when = format!("{work:?} killed at {step}, then edited alone");
            let top = tempfile::tempdir().unwrap();
            let place = Place::below(top.path());
            prepare(&place, work).await;
            child(
                "work_until_killed",
                Command::new(std::env::current_exe().unwrap())
                    .env(PLACE, top.path())
                    .env(WORK, format!("{work:?}"))
                    .env("PUMAS_TEST_KILL_AT", &step),
            );
            let scratch = tempfile::tempdir().unwrap();
            let drive = place.drive.canonicalize().unwrap();
            if let Err(refusal) = AloneVolume::open(&drive, scratch.path()) {
                // Before the drive has a library of its own.
                eprintln!("{when}: {}", refusal.reason);
                assert!(
                    [Work::Complete, Work::MoveOut].contains(&work),
                    "{when}: {}",
                    refusal.reason
                );
                continue;
            }
            let alone = place.open_for(Work::EditAlone).await;
            if alone.library.index().get(MODEL).unwrap().is_none() {
                continue;
            }
            let edit = alone
                .library
                .submit_model_review(MODEL, serde_json::json!({"notes": "alone"}), "me", None)
                .await;
            drop(alone);
            // Its files may still be on their way there, or be gone already.
            let notes = if home_dir(&drive, MODEL).is_dir() {
                edit.unwrap();
                edited += 1;
                "alone"
            } else {
                edit.unwrap_err();
                "before"
            };

            let fixture = place.start().await;
            let library = &fixture.library;
            let row = library.index().get(MODEL).unwrap();
            let row = row.unwrap_or_else(|| panic!("{when}: the model is gone"));
            // The move had already chosen the library's records. The drive
            // keeps the edit until a person has looked at it, and says so.
            let kept_there = work == Work::MoveBack && row.metadata["notes"] != notes;
            if kept_there {
                let there = VolumeIndex::open_to_read(&volume_library(&drive)).unwrap();
                let records = format!("{:?}", there.records(MODEL).unwrap());
                assert!(records.contains(r#""notes": String("alone")"#), "{when}");
                let report = library.list_library_volumes().await.unwrap();
                let folder = home_dir(&drive, MODEL).display().to_string();
                let issue = report.issues.iter().find(|issue| {
                    issue.code == LibraryVolumeIssueCode::CleanupPending
                        && issue.reason.contains("differ")
                        && issue.reason.contains(&folder)
                });
                assert!(issue.is_some(), "{when}: {:?}", report.issues);
                assert!(report.placements[0].changes_refused.is_some(), "{when}");
            } else {
                assert_eq!(row.metadata["notes"], notes, "{when}");
            }
            for name in FILES {
                let path = place.library.join(MODEL).join(name);
                assert_eq!(std::fs::read(&path).unwrap(), weights(name), "{when}");
            }
            if !kept_there && library.index().home_of(MODEL).unwrap().is_some() {
                both_agree(library, &drive, MODEL);
            }
        }
    }
    assert!(edited > 10, "{edited}");
}

/// What happens to the drive at a step.
#[derive(Debug, Clone, Copy)]
enum Trouble {
    Unplugged,
    ReadOnly,
    Full,
}

fn mount(arguments: &[&str], paths: &[&Path]) {
    let output = Command::new(if arguments == ["-l"] {
        "umount"
    } else {
        "mount"
    })
    .args(arguments)
    .args(paths)
    .output()
    .unwrap();
    assert!(
        output.status.success(),
        "{arguments:?} {paths:?}: {output:?}"
    );
}

/// A drive of its own filesystem, which can be taken away and come back.
struct Drive {
    keep: PathBuf,
    at: PathBuf,
}

impl Drive {
    fn new(top: &Path, at: &Path) -> Self {
        let keep = top.join("keep");
        std::fs::create_dir(&keep).unwrap();
        mount(&["-t", "tmpfs", "-o", "size=32m", "none"], &[&keep]);
        mount(&["--bind"], &[&keep, at]);
        Self {
            keep,
            at: at.to_path_buf(),
        }
    }

    fn cause(&self, trouble: Trouble, database_open: bool) {
        match trouble {
            Trouble::Unplugged => mount(&["-l"], &[&self.at]),
            Trouble::ReadOnly => {
                if database_open {
                    // Linux makes no mount read-only that has a file open for
                    // writing, so another one takes its place.
                    mount(&["-l"], &[&self.at]);
                    mount(&["--bind"], &[&self.keep, &self.at]);
                }
                mount(&["-o", "remount,bind,ro"], &[&self.at]);
            }
            Trouble::Full => {
                let mut filler = std::fs::File::create(self.keep.join("filler")).unwrap();
                let block = vec![0_u8; 4096];
                while std::io::Write::write_all(&mut filler, &block).is_ok() {}
            }
        }
    }

    fn solve(&self, trouble: Trouble) {
        match trouble {
            Trouble::Unplugged => mount(&["--bind"], &[&self.keep, &self.at]),
            Trouble::ReadOnly => mount(&["-o", "remount,bind,rw"], &[&self.at]),
            Trouble::Full => std::fs::remove_file(self.keep.join("filler")).unwrap(),
        }
    }
}

impl Drop for Drive {
    fn drop(&mut self) {
        for path in [&self.at, &self.keep] {
            let _ = Command::new("umount").arg("-l").arg(path).output();
        }
    }
}

#[tokio::test]
#[ignore = "started by a_drive_in_trouble_loses_nothing_at_any_step, where it may mount"]
async fn work_in_trouble() {
    let Ok(trouble) = std::env::var(TROUBLE) else {
        return;
    };
    let trouble = [Trouble::Unplugged, Trouble::ReadOnly, Trouble::Full]
        .into_iter()
        .find(|name| format!("{name:?}") == trouble)
        .unwrap();
    for work in ALL {
        for step in steps_of(work).await {
            let when = format!("{work:?} with a drive {trouble:?} at {step}");
            eprintln!("{when}");
            let top = tempfile::tempdir().unwrap();
            let place = Place::below(top.path());
            let drive = Arc::new(Drive::new(top.path(), &place.drive));
            prepare(&place, work).await;
            let before = everything(&place.open().await.library);

            let fixture = place.open_for(work).await;
            let caused = Arc::new(AtomicBool::new(false));
            let (once, at, hit) = (caused.clone(), step.clone(), drive.clone());
            *lock(&fixture.library.volumes.at_step) = Some(Arc::new(move |now: &str| {
                if now == at && !once.swap(true, Ordering::AcqRel) {
                    hit.cause(trouble, work.alone());
                }
            }));
            run(&fixture, work).await;
            assert!(caused.load(Ordering::Acquire), "{when}");
            // The model is still listed, and Pumas goes on without the drive.
            // Alone, its own database is on the drive: it may have to roll a
            // change back there before it can be read again.
            let library = &fixture.library;
            let answers = [
                library
                    .look_after_volumes(&CopyControl::default())
                    .map(|_| ()),
                library.list_library_volumes().await.map(|_| ()),
                library.rebuild_index().await.map(|_| ()),
            ];
            for error in answers.into_iter().filter_map(Result::err) {
                assert!(work.alone(), "{when}: {error}");
                eprintln!("{when}: {error}");
            }
            if work != Work::Delete && !work.alone() {
                assert!(
                    fixture.library.index().get(MODEL).unwrap().is_some(),
                    "{when}"
                );
            }
            if matches!(trouble, Trouble::Unplugged) {
                let left: Vec<_> = std::fs::read_dir(&place.drive).unwrap().collect();
                assert!(
                    left.is_empty(),
                    "{when}: written without the drive: {left:?}"
                );
            }
            drive.solve(trouble);
            // Pumas kept running, and then starts again.
            *lock(&fixture.library.volumes.recovery_failures) = HashMap::new();
            look(&fixture);
            drop(fixture);
            check(&place, work, &before, &when).await;
        }
    }
}

#[tokio::test]
async fn a_drive_in_trouble_loses_nothing_at_any_step() {
    let allowed = Command::new("unshare")
        .args(["-Urm", "mount", "-t", "tmpfs", "none", "/mnt"])
        .output()
        .is_ok_and(|output| output.status.success());
    if !allowed {
        eprintln!("this system does not let a test mount a drive of its own; skipped");
        return;
    }
    for trouble in [Trouble::Unplugged, Trouble::ReadOnly, Trouble::Full] {
        let output = child(
            "work_in_trouble",
            Command::new("unshare")
                .arg("-Urm")
                .arg(std::env::current_exe().unwrap())
                .env(TROUBLE, format!("{trouble:?}")),
        );
        assert!(
            output.status.success(),
            "{trouble:?}: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
