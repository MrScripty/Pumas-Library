//! A volume opened by itself, and one that is added to another library (ADR
//! 0019 §4 and §8), on every platform: two folders stand for two drives, and
//! two libraries for two computers.

use super::volume_test_fixture::*;
use super::*;
use crate::api::RuntimeTasks;
use crate::index::VolumeIndex;
use crate::model_library::volumes::alone::AloneVolume;
use crate::model_library::volumes::filesystem::create_file_symlink;
use crate::model_library::volumes::homes::METADATA;
use crate::model_library::volumes::registry::library_identity;
use crate::model_library::volumes::{LibraryVolumeIssueCode, INDEX_FILENAME};
use std::collections::BTreeMap;

const FILES: [&str; 2] = ["model.gguf", "sub/mmproj-model.gguf"];
const OTHER: &str = "llm/acme/other";
const ADDED: &str = "llm/acme/added";

/// A Windows account without Developer Mode cannot make links, and a model
/// needs them to be on another volume. CI hosts must allow them.
fn host_links(dir: &Path) -> bool {
    let link = dir.join("host-link");
    let made = create_file_symlink(&dir.join("nothing"), &link);
    let _ = std::fs::remove_file(&link);
    assert!(
        made.is_ok() || std::env::var_os("CI").is_none(),
        "CI hosts must allow symbolic links: {made:?}"
    );
    made.is_ok()
}

/// A library with two models at home on its drive.
async fn two_models() -> Option<(Fixture, String)> {
    let fixture = fixture().await;
    if !host_links(&fixture.library_root) {
        return None;
    }
    let volume = register(&fixture).await;
    for (model, files) in [(MODEL, &FILES[..]), (OTHER, &["other.gguf"][..])] {
        add_model(&fixture.library, model, files).await;
        let status = move_and_wait(&fixture.library, model, &volume).await;
        assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
    }
    Some((fixture, volume))
}

/// The library of another computer. Make it before the folder of the first one
/// is removed: a filesystem can give a new folder the number of one that is
/// gone, and Pumas knows a library by that number.
async fn second_library() -> Fixture {
    fixture().await
}

fn root(fixture: &Fixture) -> PathBuf {
    fixture.drive.canonicalize().unwrap()
}

/// Open the drive by itself, on a computer whose own folder is `here`.
pub(super) async fn open_alone(drive: &Path, here: &Path) -> ModelLibrary {
    let scratch = here.join("library-volumes");
    std::fs::create_dir_all(&scratch).unwrap();
    let volume = AloneVolume::open(&drive.canonicalize().unwrap(), &scratch).unwrap();
    let own = scratch.join(volume.volume_id());
    let library = ModelLibrary::open_volume_alone(volume, own, Default::default())
        .await
        .unwrap();
    let downloads = here.join("downloads");
    std::fs::create_dir_all(&downloads).unwrap();
    library
        .install_mutation_authority(
            RuntimeTasks::new(),
            crate::model_library::DownloadDestinationRoot::open(library.library_root()).unwrap(),
            Arc::new(crate::model_library::DownloadPersistence::new(&downloads)),
        )
        .unwrap();
    library
}

fn cannot_open(drive: &Path) -> VolumeRefusal {
    let scratch = tempfile::tempdir().unwrap();
    AloneVolume::open(&drive.canonicalize().unwrap(), scratch.path()).unwrap_err()
}

async fn note(library: &ModelLibrary, model_id: &str, text: &str) {
    library
        .submit_model_review(model_id, serde_json::json!({"notes": text}), "person", None)
        .await
        .unwrap();
}

fn notes(library: &ModelLibrary, model_id: &str) -> String {
    let record = library.index().get(model_id).unwrap().unwrap();
    record.metadata["notes"].as_str().unwrap_or("").to_string()
}

/// Every file below `root` with its bytes, or where a link leads.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    WalkDir::new(root)
        .into_iter()
        .map(|entry| entry.unwrap())
        .filter(|entry| !entry.file_type().is_dir())
        // On Windows it stays beside the marker.
        .filter(|entry| entry.file_name() != "volume.lock")
        .map(|entry| {
            let content = if entry.file_type().is_symlink() {
                let target = std::fs::read_link(entry.path()).unwrap();
                target.display().to_string().into_bytes()
            } else if !entry.file_type().is_file() {
                b"neither a file nor a folder".to_vec()
            } else {
                std::fs::read(entry.path()).unwrap()
            };
            (entry.path().to_path_buf(), content)
        })
        .collect()
}

fn same(left: &BTreeMap<PathBuf, Vec<u8>>, right: &BTreeMap<PathBuf, Vec<u8>>) {
    let changed: Vec<_> = left
        .keys()
        .chain(right.keys())
        .filter(|path| left.get(*path) != right.get(*path))
        .collect();
    assert!(changed.is_empty(), "changed: {changed:#?}");
}

fn both_agree(library: &ModelLibrary, root: &Path, model_id: &str) {
    let theirs = VolumeIndex::open_to_read(&volume_library(root))
        .unwrap()
        .records(model_id)
        .unwrap();
    let ours = library.index().records(model_id).unwrap();
    assert!(theirs.present(), "{model_id} is recorded on its volume");
    assert!(theirs.same(&ours), "{theirs:#?}\n{ours:#?}");
    for name in [METADATA, "config.json"] {
        let read = |folder: PathBuf| -> Value {
            serde_json::from_slice(&std::fs::read(folder.join(name)).unwrap()).unwrap()
        };
        assert_eq!(
            read(library.library_root().join(model_id)),
            read(home_dir(root, model_id)),
            "{name} of {model_id}"
        );
    }
}

async fn issues(library: &ModelLibrary) -> Vec<(LibraryVolumeIssueCode, Option<String>)> {
    let report = library.list_library_volumes().await.unwrap();
    report
        .issues
        .into_iter()
        .map(|issue| (issue.code, issue.model_id))
        .collect()
}

/// The done-when of phase 4: an edit, an addition and a deletion.
#[tokio::test]
async fn what_was_changed_on_a_volume_open_alone_reaches_its_library() {
    let Some((mut fixture, volume)) = two_models().await else {
        return;
    };
    let away = tempfile::tempdir().unwrap();
    let main_before = snapshot(&fixture.library_root);
    let alone = open_alone(&fixture.drive, away.path()).await;
    assert_eq!(alone.index().list_all().unwrap().len(), 2);
    let report = alone.list_library_volumes().await.unwrap();
    assert_eq!(report.opened_alone.as_deref(), Some(volume.as_str()));
    // Every file is there, not a link to it.
    for name in FILES {
        let path = alone.library_root().join(MODEL).join(name);
        assert!(is_regular(&path));
        assert_eq!(std::fs::read(path).unwrap(), weights(name));
    }
    note(&alone, MODEL, "written alone").await;
    std::fs::write(
        alone.library_root().join(MODEL).join("config.json"),
        r#"{"architectures":["Changed"]}"#,
    )
    .unwrap();
    add_model(&alone, ADDED, &["added.gguf"]).await;
    alone.delete_model(OTHER, false).await.unwrap();
    assert!(!home_dir(&root(&fixture), OTHER).exists());
    drop(alone);
    same(&main_before, &snapshot(&fixture.library_root));

    restart(&mut fixture).await;
    let library = &fixture.library;
    assert_eq!(notes(library, MODEL), "written alone");
    both_agree(library, &root(&fixture), MODEL);
    both_agree(library, &root(&fixture), ADDED);
    let added = fixture.library_root.join(ADDED).join("added.gguf");
    assert!(is_link(&added));
    assert_eq!(std::fs::read(&added).unwrap(), weights("added.gguf"));
    assert_eq!(
        issues(library).await,
        [(LibraryVolumeIssueCode::ModelGone, Some(OTHER.to_string()))]
    );
    // Its entry and the details on the main drive stay until a person
    // removes them.
    assert!(library.index().get(OTHER).unwrap().is_some());
    assert!(fixture.library_root.join(OTHER).join(METADATA).is_file());
    library.delete_model(OTHER, false).await.unwrap();
    assert!(issues(library).await.is_empty());
    for name in FILES {
        let path = fixture.library_root.join(MODEL).join(name);
        assert_eq!(std::fs::read(path).unwrap(), weights(name));
    }
}

/// Reading it a second time finds nothing to do on either drive.
#[tokio::test]
async fn joining_again_changes_nothing() {
    let Some((mut fixture, volume)) = two_models().await else {
        return;
    };
    let away = tempfile::tempdir().unwrap();
    let alone = open_alone(&fixture.drive, away.path()).await;
    note(&alone, MODEL, "written alone").await;
    add_model(&alone, ADDED, &["added.gguf"]).await;
    alone.delete_model(OTHER, false).await.unwrap();
    drop(alone);
    restart(&mut fixture).await;
    let records = |fixture: &Fixture| -> Vec<String> {
        [MODEL, OTHER, ADDED]
            .iter()
            .map(|id| format!("{:?}", fixture.library.index().records(id).unwrap()))
            .chain([format!("{:?}", fixture.library.index().homes().unwrap())])
            .chain(fixture.library.index().last_seen_change(&volume).unwrap())
            .collect()
    };
    let changes = |fixture: &Fixture| {
        VolumeIndex::open_to_read(&volume_library(&root(fixture)))
            .unwrap()
            .last_change()
            .unwrap()
    };
    let files = |fixture: &Fixture| {
        let mut files = snapshot(&fixture.library_root);
        // SQLite's own files change when it is opened.
        files.retain(|path, _| {
            !path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("models.db"))
        });
        files
    };
    let (main, drive) = (files(&fixture), snapshot(&fixture.drive));
    let (known, last) = (records(&fixture), changes(&fixture));
    for _ in 0..2 {
        restart(&mut fixture).await;
        fixture.library.read_volumes(true).unwrap();
        same(&main, &files(&fixture));
        same(&drive, &snapshot(&fixture.drive));
        assert_eq!(known, records(&fixture));
        assert_eq!(last, changes(&fixture));
    }
}

/// A drive that is added to another library, and comes back.
#[tokio::test]
async fn a_volume_of_another_library_is_added_with_its_records() {
    let Some((mut fixture, volume)) = two_models().await else {
        return;
    };
    let mut second = second_library().await;
    let add = |library: ModelLibrary, take_over| {
        let drive = fixture.drive.clone();
        async move {
            library
                .register_library_volume(&drive, None, take_over)
                .await
                .unwrap()
        }
    };
    // Its library is on this computer and still uses it.
    let before = snapshot(&fixture.drive);
    match add(second.library.clone(), true).await {
        RegisterVolumeOutcome::Refused { code, reason } => {
            assert_eq!(code, VolumeRefusalCode::MarkerConflict, "{reason}");
        }
        added => panic!("{added:?}"),
    }
    // On another computer, a person confirms it.
    let hidden = fixture.library_root.with_file_name("library-elsewhere");
    let downloads = fixture.downloads.clone();
    close(std::mem::replace(
        &mut fixture.library,
        second.library.clone(),
    ))
    .await;
    std::fs::rename(&fixture.library_root, &hidden).unwrap();
    match add(second.library.clone(), false).await {
        RegisterVolumeOutcome::Refused { code, reason } => {
            assert_eq!(code, VolumeRefusalCode::OwnerUnconfirmed, "{reason}");
        }
        added => panic!("{added:?}"),
    }
    same(&before, &snapshot(&fixture.drive));
    let added = add(second.library.clone(), true).await;
    assert!(
        matches!(&added, RegisterVolumeOutcome::Registered { volume: added } if added.volume_id == volume),
        "{added:?}"
    );
    for model in [MODEL, OTHER] {
        both_agree(&second.library, &root(&fixture), model);
    }
    assert!(issues(&second.library).await.is_empty());
    for name in FILES {
        let path = second.library_root.join(MODEL).join(name);
        assert!(is_link(&path));
        assert_eq!(std::fs::read(path).unwrap(), weights(name));
    }
    // A second time there is nothing to add.
    let once = snapshot(&fixture.drive);
    match add(second.library.clone(), true).await {
        RegisterVolumeOutcome::Refused { code, .. } => {
            assert_eq!(code, VolumeRefusalCode::AlreadyRegistered);
        }
        added => panic!("{added:?}"),
    }
    same(&once, &snapshot(&fixture.drive));
    note(&second.library, MODEL, "written in the second library").await;

    // Back at the first one it is another library's, and nothing is taken
    // from it or written to it.
    std::fs::rename(&hidden, &fixture.library_root).unwrap();
    let first = open_library(&fixture.library_root, &downloads).await;
    first.allow_same_filesystem_volumes_for_tests();
    first.recover_volume_moves().await.unwrap();
    first.read_volumes(true).unwrap();
    let once = snapshot(&fixture.drive);
    let report = first.list_library_volumes().await.unwrap();
    let shown = report
        .volumes
        .iter()
        .find(|shown| shown.volume_id == volume)
        .unwrap();
    assert_eq!(
        shown.offline_code,
        Some(crate::model_library::volumes::VolumeOfflineCode::LibraryMismatch),
        "{shown:?}"
    );
    assert_eq!(notes(&first, MODEL), "");
    same(&once, &snapshot(&fixture.drive));
    // Added again there, it brings its records.
    let refused = add(first.clone(), true).await;
    assert!(
        matches!(&refused, RegisterVolumeOutcome::Refused { code, .. } if *code == VolumeRefusalCode::MarkerConflict),
        "the second library still uses it: {refused:?}"
    );
    fixture.library = first.clone();
    close(std::mem::replace(&mut second.library, first.clone())).await;
    std::fs::rename(
        &second.library_root,
        second.library_root.with_file_name("gone"),
    )
    .unwrap();
    let added = add(first.clone(), true).await;
    assert!(
        matches!(added, RegisterVolumeOutcome::Registered { .. }),
        "{added:?}"
    );
    assert_eq!(notes(&first, MODEL), "written in the second library");
    both_agree(&first, &root(&fixture), MODEL);
}

/// Another Pumas cannot write to a volume that is open alone, and the other
/// way round.
#[tokio::test]
async fn a_volume_open_alone_is_kept_from_its_library() {
    let Some((fixture, _)) = two_models().await else {
        return;
    };
    let away = tempfile::tempdir().unwrap();
    let alone = open_alone(&fixture.drive, away.path()).await;
    let before = snapshot(&fixture.drive);
    let error = fixture
        .library
        .submit_model_review(MODEL, serde_json::json!({"notes": "x"}), "me", None)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("open"), "{error}");
    fixture
        .library
        .delete_model(MODEL, false)
        .await
        .unwrap_err();
    same(&before, &snapshot(&fixture.drive));
    assert_eq!(
        cannot_open(&fixture.drive).code,
        VolumeRefusalCode::VolumeInUse
    );
    // What needs the other volumes waits, with the reason.
    let refused = alone.move_model_to_volume(MODEL, PRIMARY_VOLUME_ID).await;
    assert!(
        matches!(
            refused,
            Ok(ModelMoveOutcome::Refused { code, .. }) if code == VolumeRefusalCode::OpenAlone
        ),
        "{refused:?}"
    );
    drop(alone);
    // It looks again by itself after half a minute.
    fixture.library.read_volumes(true).unwrap();
    note(&fixture.library, MODEL, "again").await;
    both_agree(&fixture.library, &root(&fixture), MODEL);
}

/// Nothing of Pumas keeps an empty drive from another library.
#[tokio::test]
async fn an_empty_volume_leaves_no_mark() {
    let Some((fixture, volume)) = two_models().await else {
        return;
    };
    for model in [MODEL, OTHER] {
        fixture.library.delete_model(model, false).await.unwrap();
    }
    // Of a download that stopped before its folder got its name.
    std::fs::create_dir_all(volume_library(&root(&fixture)).join("llm/stopped")).unwrap();
    let removed = fixture.library.unregister_library_volume(&volume).await;
    assert!(
        matches!(removed, Ok(UnregisterVolumeOutcome::Unregistered { .. })),
        "{removed:?}"
    );
    assert!(!root(&fixture).join(".pumas-volume").exists());
}

/// Removing a volume from the list leaves the database that is open elsewhere.
#[tokio::test]
async fn an_empty_volume_that_is_open_alone_keeps_its_database() {
    let Some((fixture, volume)) = two_models().await else {
        return;
    };
    for model in [MODEL, OTHER] {
        fixture.library.delete_model(model, false).await.unwrap();
    }
    let away = tempfile::tempdir().unwrap();
    let alone = open_alone(&fixture.drive, away.path()).await;
    // It is closed while the removal waits for the drive.
    let use_it = async {
        tokio::time::sleep(Duration::from_secs(3)).await;
        add_model(&alone, ADDED, &["added.gguf"]).await;
        drop(alone);
    };
    let (removed, ()) = tokio::join!(fixture.library.unregister_library_volume(&volume), use_it);
    assert!(
        matches!(removed, Ok(UnregisterVolumeOutcome::Unregistered { .. })),
        "{removed:?}"
    );
    let marker = root(&fixture).join(".pumas-volume").join("volume.json");
    assert!(marker.is_file());
    let theirs = VolumeIndex::open_to_read(&volume_library(&root(&fixture))).unwrap();
    assert!(theirs.records(ADDED).unwrap().present());
}

/// Work that stopped does not go on while someone else has the drive open.
#[tokio::test]
async fn unfinished_work_waits_for_a_volume_open_alone() {
    let steps = [
        ("move out: folder renamed", false),
        ("move out: home entered", false),
        ("home renamed out", true),
        ("home removed", true),
    ];
    for (step, back) in steps {
        let mut fixture = fixture().await;
        if !host_links(&fixture.library_root) {
            return;
        }
        let volume = register(&fixture).await;
        add_model(&fixture.library, OTHER, &["other.gguf"]).await;
        move_and_wait(&fixture.library, OTHER, &volume).await;
        add_model(&fixture.library, MODEL, &FILES).await;
        if back {
            move_and_wait(&fixture.library, MODEL, &volume).await;
        }
        *super::lock(&fixture.library.volumes.stop_at) = Some(step.into());
        let target = if back { PRIMARY_VOLUME_ID } else { &volume };
        let status = move_and_wait(&fixture.library, MODEL, target).await;
        assert_eq!(status.phase, ModelMovePhase::Interrupted, "{step}");
        *super::lock(&fixture.library.volumes.stop_at) = None;

        let away = tempfile::tempdir().unwrap();
        let alone = open_alone(&fixture.drive, away.path()).await;
        let before = snapshot(&fixture.drive);
        restart(&mut fixture).await;
        fixture.library.recover_volume_moves().await.unwrap();
        same(&before, &snapshot(&fixture.drive));
        assert_eq!(
            fixture.library.volumes.journals.list().unwrap().len(),
            1,
            "{step}"
        );
        drop(alone);
        restart(&mut fixture).await;
        fixture.library.read_volumes(true).unwrap();
        assert!(
            fixture.library.volumes.journals.list().unwrap().is_empty(),
            "{step}"
        );
        for name in FILES {
            let file = fixture.library_root.join(MODEL).join(name);
            assert_eq!(std::fs::read(file).unwrap(), weights(name), "{step}");
        }
    }
}

/// A deletion that the drive's database does not take changes nothing.
#[tokio::test]
async fn a_model_that_cannot_be_deleted_alone_stays_as_it_was() {
    let Some((fixture, _)) = two_models().await else {
        return;
    };
    let away = tempfile::tempdir().unwrap();
    let alone = open_alone(&fixture.drive, away.path()).await;
    note(&alone, MODEL, "kept").await;
    let models = volume_library(&root(&fixture)).join("llm");
    let before = snapshot(&models);
    *super::lock(&alone.volumes.stop_at) = Some("alone: before the commit".into());
    alone.delete_model(MODEL, false).await.unwrap_err();
    *super::lock(&alone.volumes.stop_at) = None;
    same(&before, &snapshot(&models));
    assert_eq!(notes(&alone, MODEL), "kept");
    alone.delete_model(MODEL, false).await.unwrap();
    assert!(!models.join("acme").join("model").exists());
    let staging = root(&fixture).join(VOLUME_STATE_DIR).join(STAGING_DIR);
    assert_eq!(std::fs::read_dir(staging).unwrap().count(), 0);
}

/// Names in the records of a stranger's model do not lead out of its folder.
#[test]
fn recorded_names_stay_in_the_folder() {
    use crate::model_library::volumes::look::recorded_file;
    let folder = Path::new("models");
    assert_eq!(
        recorded_file(folder, "sub/model.gguf"),
        Some(folder.join("sub").join("model.gguf"))
    );
    assert_eq!(
        recorded_file(folder, "sub\\model.gguf"),
        Some(folder.join("sub").join("model.gguf"))
    );
    for name in [
        "",
        "..",
        "../secret",
        "sub/../../secret",
        "..\\secret",
        "/etc/secret",
        "\\\\server\\share\\secret",
        "//server/share/secret",
    ] {
        assert_eq!(recorded_file(folder, name), None, "{name}");
    }
    if cfg!(windows) {
        for name in ["C:\\secret", "C:secret", "C:/secret", "model.gguf:stream"] {
            assert_eq!(recorded_file(folder, name), None, "{name}");
        }
    }
}

/// A drive does not fill the main drive with what it calls small files.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn small_files_that_do_not_fit_are_not_copied() {
    let Some((fixture, _)) = two_models().await else {
        return;
    };
    let huge = volume_library(&root(&fixture))
        .join(MODEL)
        .join("notes.txt");
    let free = fs2::available_space(&fixture.library_root).unwrap();
    std::fs::File::create(&huge)
        .unwrap()
        .set_len(free * 2)
        .unwrap();
    let second = second_library().await;
    close(fixture.library).await;
    std::fs::remove_dir_all(&fixture.library_root).unwrap();
    second
        .library
        .register_library_volume(&fixture.drive, None, true)
        .await
        .unwrap();
    second.library.read_volumes(true).unwrap();
    assert!(!second.library_root.join(MODEL).exists());
    assert!(second.library_root.join(OTHER).is_dir());
    let report = second.library.list_library_volumes().await.unwrap();
    let told = report
        .issues
        .iter()
        .any(|issue| issue.reason.contains("a copy of") && issue.reason.contains("is free"));
    assert!(told, "{:?}", report.issues);
}

/// Nothing of this computer is on the drive afterwards, and nothing of the
/// drive's own settings is used.
#[tokio::test]
async fn an_open_volume_brings_no_settings_and_takes_none() {
    let Some((fixture, _)) = two_models().await else {
        return;
    };
    let library = volume_library(&root(&fixture));
    let planted = library.join(crate::model_library::volumes::LIBRARY_STATE_DIR);
    std::fs::create_dir(&planted).unwrap();
    std::fs::write(planted.join("volumes.json"), "not one of ours").unwrap();
    std::fs::write(library.join("link_registry.json"), "not one of ours").unwrap();
    let before = snapshot(&planted);
    let away = tempfile::tempdir().unwrap();
    let alone = open_alone(&fixture.drive, away.path()).await;
    let report = alone.list_library_volumes().await.unwrap();
    assert_eq!(report.volumes.len(), 1);
    note(&alone, MODEL, "alone").await;
    let own = alone.library_root().to_path_buf();
    drop(alone);
    same(&before, &snapshot(&planted));
    assert_eq!(
        std::fs::read_to_string(library.join("link_registry.json")).unwrap(),
        "not one of ours"
    );
    // The records name nothing of this computer.
    let conn = rusqlite::Connection::open(own.join(INDEX_FILENAME)).unwrap();
    let mut rows = conn
        .prepare("SELECT path || ' ' || metadata_json FROM models")
        .unwrap();
    for row in rows.query_map([], |row| row.get::<_, String>(0)).unwrap() {
        let row = row.unwrap();
        let folder = fixture.drive.display().to_string();
        assert!(!row.contains(&folder), "{row}");
        assert!(!row.contains(&away.path().display().to_string()), "{row}");
    }
}

/// A drive from someone else is refused as a whole, for either use, when
/// anything on it leads elsewhere.
#[tokio::test]
async fn a_strangers_drive_that_leads_elsewhere_is_refused() {
    type Plant = fn(&Path, &Path);
    let plants: &[(&str, Plant)] = &[
        ("a link to a file", |library, outside| {
            create_file_symlink(outside, &library.join(MODEL).join("notes.txt")).unwrap();
        }),
        ("a link in place of the details", |library, outside| {
            let details = library.join(MODEL).join(METADATA);
            std::fs::remove_file(&details).unwrap();
            create_file_symlink(outside, &details).unwrap();
        }),
        #[cfg(unix)]
        ("a pipe", |library, _| {
            let pipe = library.join(MODEL).join("README.md");
            let _ = std::fs::remove_file(&pipe);
            let made = std::process::Command::new("mkfifo").arg(&pipe).status();
            assert!(made.unwrap().success());
        }),
        ("details without an end", |library, _| {
            std::fs::File::options()
                .write(true)
                .open(library.join(MODEL).join(METADATA))
                .unwrap()
                .set_len(crate::model_library::volumes::look::MAX_RECORD_BYTES + 1)
                .unwrap();
        }),
        ("settings without an end", |library, _| {
            std::fs::File::create(library.join(MODEL).join("Config.json"))
                .unwrap()
                .set_len(crate::model_library::volumes::look::MAX_RECORD_BYTES + 1)
                .unwrap();
        }),
        ("an ID that leads out", |library, _| {
            let conn = rusqlite::Connection::open(library.join(INDEX_FILENAME)).unwrap();
            conn.execute(
                "UPDATE models SET id = '../../../outside' WHERE id = ?1",
                [OTHER],
            )
            .unwrap();
        }),
        ("a trigger", |library, _| {
            let conn = rusqlite::Connection::open(library.join(INDEX_FILENAME)).unwrap();
            conn.execute_batch(
                "CREATE TRIGGER planted AFTER UPDATE ON models BEGIN DELETE FROM models; END",
            )
            .unwrap();
        }),
        ("something that is no database", |library, _| {
            std::fs::write(library.join(INDEX_FILENAME), "not a database").unwrap();
        }),
    ];
    for (what, plant) in plants {
        let Some((fixture, _)) = two_models().await else {
            return;
        };
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret");
        std::fs::write(&secret, "private").unwrap();
        plant(&volume_library(&root(&fixture)), &secret);
        let before = snapshot(&fixture.drive);
        let refusal = cannot_open(&fixture.drive);
        assert_eq!(
            refusal.code,
            VolumeRefusalCode::RecordsUnreadable,
            "{what}: {}",
            refusal.reason
        );
        // Its library is not on this computer.
        let second = second_library().await;
        close(fixture.library).await;
        std::fs::remove_dir_all(&fixture.library_root).unwrap();
        let outcome = second
            .library
            .register_library_volume(&fixture.drive, None, true)
            .await
            .unwrap();
        assert!(
            matches!(&outcome, RegisterVolumeOutcome::Refused { code, .. } if *code == VolumeRefusalCode::RecordsUnreadable),
            "{what}: {outcome:?}"
        );
        assert!(second.library.index().list_all().unwrap().is_empty());
        same(&before, &snapshot(&fixture.drive));
        assert_eq!(std::fs::read_to_string(&secret).unwrap(), "private");
    }
}

/// A new library can get the folder number of a deleted one. The drive of the
/// deleted one is another library's for it: it asks, and looks through the
/// drive first.
#[tokio::test]
async fn a_new_library_does_not_own_the_drive_of_a_deleted_one() {
    let Some((fixture, _)) = two_models().await else {
        return;
    };
    let number = library_identity(&fixture.library_root);
    let drive = root(&fixture);
    close(fixture.library).await;
    std::fs::remove_dir_all(&fixture.library_root).unwrap();
    let parent = fixture._temp.path();
    let Some(new) = (0..32)
        .map(|n| parent.join(format!("new-{n}")))
        .find(|new| {
            std::fs::create_dir(new).unwrap();
            number.is_some() && library_identity(new) == number
        })
    else {
        eprintln!("this filesystem did not give the number out again; skipping");
        return;
    };
    let downloads = tempfile::tempdir().unwrap();
    let library = open_library(&new, downloads.path()).await;
    library.allow_same_filesystem_volumes_for_tests();
    let planted = volume_library(&drive).join(MODEL).join("notes.txt");
    create_file_symlink(&downloads.path().join("secret"), &planted).unwrap();
    let before = snapshot(&drive);
    let add = async |take_over| {
        library
            .register_library_volume(&drive, None, take_over)
            .await
            .unwrap()
    };
    for (take_over, expected) in [
        (false, VolumeRefusalCode::OwnerUnconfirmed),
        (true, VolumeRefusalCode::RecordsUnreadable),
    ] {
        let outcome = add(take_over).await;
        assert!(
            matches!(&outcome, RegisterVolumeOutcome::Refused { code, .. } if *code == expected),
            "{outcome:?}"
        );
    }
    same(&before, &snapshot(&drive));
    std::fs::remove_file(&planted).unwrap();
    let outcome = add(true).await;
    assert!(
        matches!(outcome, RegisterVolumeOutcome::Registered { .. }),
        "{outcome:?}"
    );
    library.read_volumes(true).unwrap();
    assert_eq!(library.index().list_all().unwrap().len(), 2);
}

/// A download to the drive that is not finished stands in nobody's way, and
/// stays.
#[tokio::test]
async fn an_unfinished_download_on_the_drive_is_kept() {
    let Some((fixture, _)) = two_models().await else {
        return;
    };
    let unfinished = crate::model_library::volumes::placement::payloads_root(&root(&fixture))
        .join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(&unfinished).unwrap();
    std::fs::write(unfinished.join("model.gguf.part"), "half").unwrap();
    let here = tempfile::tempdir().unwrap();
    let alone = open_alone(&fixture.drive, here.path()).await;
    note(&alone, MODEL, "alone").await;
    drop(alone);

    let second = second_library().await;
    close(fixture.library).await;
    std::fs::remove_dir_all(&fixture.library_root).unwrap();
    let outcome = second
        .library
        .register_library_volume(&fixture.drive, None, true)
        .await
        .unwrap();
    assert!(
        matches!(outcome, RegisterVolumeOutcome::Registered { .. }),
        "{outcome:?}"
    );
    second.library.read_volumes(true).unwrap();
    assert!(second.library.index().get(MODEL).unwrap().is_some());
    second.library.recover_volume_moves().await.unwrap();
    assert_eq!(
        std::fs::read_to_string(unfinished.join("model.gguf.part")).unwrap(),
        "half"
    );
}

/// The path of an imported file on a stranger's computer means nothing here.
#[tokio::test]
async fn paths_of_another_computer_are_not_used() {
    let Some((fixture, _)) = two_models().await else {
        return;
    };
    let outside = tempfile::tempdir().unwrap();
    let secret = outside.path().join("secret.gguf");
    std::fs::write(&secret, "private").unwrap();
    let library = volume_library(&root(&fixture));
    let conn = rusqlite::Connection::open(library.join(INDEX_FILENAME)).unwrap();
    let planted = serde_json::to_string(&secret.display().to_string()).unwrap();
    conn.execute(
        "UPDATE models SET path = ?1, metadata_json = json_set(metadata_json, \
         '$.source_path', json(?2), '$.entry_path', json(?2)) WHERE id = ?3",
        rusqlite::params![secret.display().to_string(), planted, MODEL],
    )
    .unwrap();
    drop(conn);
    let away = tempfile::tempdir().unwrap();
    let alone = open_alone(&fixture.drive, away.path()).await;
    let record = alone.index().get(MODEL).unwrap().unwrap();
    let folder = alone.library_root().join(MODEL).display().to_string();
    assert!(record.path.starts_with(&folder), "{}", record.path);
    let told = record.metadata.to_string();
    assert!(!told.contains("secret.gguf"), "{told}");
    alone.delete_model(MODEL, false).await.unwrap();
    assert_eq!(std::fs::read_to_string(&secret).unwrap(), "private");
}
