//! The work on volumes with a process that is killed, and a drive that is
//! really unmounted, turns read-only or is full, at every step of it (ADR
//! 0019, phase 3).
//!
//! The process under test is this test program, started again for one test
//! that otherwise does nothing.
#![cfg(target_os = "linux")]

use super::volume_homes_tests::{both_agree, put_weight, tree};
use super::volume_test_fixture::*;
use super::*;
use crate::model_library::volumes::filesystem::FilesystemFacts;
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
}

const ADDED: &str = "added.gguf";

const ALL: [Work; 6] = [
    Work::Complete,
    Work::MoveOut,
    Work::MoveBack,
    Work::Edit,
    Work::AddWeight,
    Work::Delete,
];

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
        Work::MoveBack | Work::Edit | Work::AddWeight | Work::Delete => {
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
        Work::Edit => {
            let _ = library
                .submit_model_review(MODEL, serde_json::json!({"notes": "after"}), "me", None)
                .await;
            std::fs::write(library.library_root().join(MODEL).join("README.md"), "new").unwrap();
            let _ = library
                .index_model_dir(&library.library_root().join(MODEL))
                .await;
        }
        Work::AddWeight => {
            put_weight(&library.library_root().join(MODEL).join(ADDED), b"added");
            let _ = library.look_after_volumes(&CopyControl::default());
        }
        Work::Delete => {
            let _ = library.delete_model(MODEL, false).await;
        }
    }
}

/// The steps `work` goes through.
async fn steps_of(work: Work) -> Vec<String> {
    let top = tempfile::tempdir().unwrap();
    let place = Place::below(top.path());
    prepare(&place, work).await;
    let fixture = place.open().await;
    if work != Work::Complete {
        look(&fixture);
    }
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
    let fixture = place.start().await;
    let library = &fixture.library;
    let now = everything(library);
    let row = library.index().get(MODEL).unwrap();
    match work {
        Work::Complete | Work::MoveOut | Work::MoveBack => now.expect(before, when),
        Work::Edit => {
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
    let fixture = Place::below(Path::new(&top)).open().await;
    if work != Work::Complete {
        look(&fixture);
    }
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

    fn cause(&self, trouble: Trouble) {
        match trouble {
            Trouble::Unplugged => mount(&["-l"], &[&self.at]),
            Trouble::ReadOnly => mount(&["-o", "remount,bind,ro"], &[&self.at]),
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

            let fixture = place.open().await;
            if work != Work::Complete {
                look(&fixture);
            }
            let caused = Arc::new(AtomicBool::new(false));
            let (once, at, hit) = (caused.clone(), step.clone(), drive.clone());
            *lock(&fixture.library.volumes.at_step) = Some(Arc::new(move |now: &str| {
                if now == at && !once.swap(true, Ordering::AcqRel) {
                    hit.cause(trouble);
                }
            }));
            run(&fixture, work).await;
            assert!(caused.load(Ordering::Acquire), "{when}");
            // The model is still listed, and Pumas goes on without the drive.
            look(&fixture);
            fixture.library.list_library_volumes().await.unwrap();
            fixture.library.rebuild_index().await.unwrap();
            if work != Work::Delete {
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
