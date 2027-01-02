//! Claims that a move which did not finish left on both of its places.

use super::volume_alone_tests::open_alone;
use super::volume_test_fixture::*;
use super::*;
use crate::model_library::volumes::filesystem::{FilesystemFacts, FilesystemProbe};
use crate::model_library::volumes::UnfinishedChangeOutcome;
use crate::models::ModelFileInfo;

/// Where a scan of an earlier version wanted `MODEL`.
const WANTED: &str = "llm/other/tiny";
const WEIGHTS: &str = "model.gguf";

fn claim(library: &ModelLibrary, model_ids: &[&str]) {
    for model_id in model_ids {
        library
            .index()
            .claim_intent_model_deletion(model_id, uuid::Uuid::new_v4())
            .unwrap();
    }
}

fn claimed(library: &ModelLibrary) -> Vec<String> {
    let claims = library.index().list_intent_model_deletion_claims().unwrap();
    claims.into_iter().map(|claim| claim.model_id).collect()
}

/// A model whose record lists its files, as an import writes it.
async fn add_listed_model(library: &ModelLibrary) -> PathBuf {
    let dir = add_model(library, MODEL, &[WEIGHTS]).await;
    let files = [WEIGHTS, "config.json"].map(|name| ModelFileInfo {
        name: name.into(),
        original_name: None,
        size: Some(std::fs::metadata(dir.join(name)).unwrap().len()),
        sha256: None,
        blake3: None,
    });
    library
        .update_metadata(&dir, move |metadata| metadata.files = Some(files.to_vec()))
        .await
        .unwrap();
    library.index_model_dir(&dir).await.unwrap();
    dir
}

/// As a person does, and then the scan that finds it.
async fn move_by_hand(library: &ModelLibrary) {
    let to = library.library_root().join(WANTED);
    std::fs::create_dir_all(to.parent().unwrap()).unwrap();
    std::fs::rename(library.library_root().join(MODEL), to).unwrap();
    library.rebuild_index().await.unwrap();
}

/// Write the record alone, without what follows when Pumas saves one.
fn change_record(dir: &Path, change: impl FnOnce(&mut Value)) {
    let path = dir.join(METADATA_FILENAME);
    let mut record = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    change(&mut record);
    std::fs::write(path, record.to_string()).unwrap();
}

async fn check(library: &ModelLibrary, model_id: &str) -> UnfinishedChangeOutcome {
    library.check_unfinished_change(model_id).await.unwrap()
}

async fn kept(library: &ModelLibrary, model_id: &str) -> String {
    match check(library, model_id).await {
        UnfinishedChangeOutcome::Kept { reason } => reason,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_model_that_was_moved_by_hand_can_be_changed_again() {
    let fixture = fixture().await;
    let library = &fixture.library;
    add_listed_model(library).await;
    claim(library, &[MODEL, WANTED]);
    move_by_hand(library).await;
    assert!(library.delete_model(WANTED, false).await.is_err());
    let report = library.list_library_volumes().await.unwrap();
    let listed: Vec<_> = report.unfinished_changes.iter().collect();
    assert_eq!(listed.len(), 2);
    assert!(listed.iter().all(|it| it.reason.contains("did not finish")));

    assert!(library.settle_unfinished_changes().unwrap().is_empty());
    assert!(claimed(library).is_empty());
    let weight = library.library_root().join(WANTED).join(WEIGHTS);
    assert_eq!(std::fs::read(weight).unwrap(), weights(WEIGHTS));
    let report = library.list_library_volumes().await.unwrap();
    assert!(report.unfinished_changes.is_empty());
    assert_eq!(
        check(library, WANTED).await,
        UnfinishedChangeOutcome::NoneLeft
    );
    library.delete_model(WANTED, false).await.unwrap();
}

/// A person can ask from either place, and hears what was found.
#[tokio::test]
async fn a_person_is_told_what_was_found() {
    for asked in [MODEL, WANTED] {
        let fixture = fixture().await;
        let library = &fixture.library;
        add_listed_model(library).await;
        claim(library, &[MODEL, WANTED]);
        move_by_hand(library).await;
        let UnfinishedChangeOutcome::Released { model_ids, found } = check(library, asked).await
        else {
            panic!("the model is whole");
        };
        assert_eq!(model_ids, [MODEL, WANTED]);
        assert_eq!(
            found,
            format!("{WANTED} is whole, and nothing is left at {MODEL}")
        );
        assert!(claimed(library).is_empty());
    }
}

/// The claims stay while another Pumas has the drive open, and go afterwards,
/// whether the model was moved there or not.
#[tokio::test]
async fn a_move_made_on_a_drive_open_by_itself_is_over_when_it_is_back() {
    for moved in [true, false] {
        let mut fixture = fixture().await;
        if !makes_links(&fixture) {
            return;
        }
        let volume = register(&fixture).await;
        add_listed_model(&fixture.library).await;
        let status = move_and_wait(&fixture.library, MODEL, &volume).await;
        assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
        claim(&fixture.library, &[MODEL, WANTED]);

        let away = tempfile::tempdir().unwrap();
        let alone = open_alone(&fixture.drive, away.path()).await;
        if moved {
            let dir = alone.library_root().join(MODEL);
            alone
                .update_metadata(&dir, |metadata| metadata.family = Some("other".into()))
                .await
                .unwrap();
            let now = alone.reclassify_model(MODEL).await.unwrap();
            assert_eq!(now.as_deref(), Some(WANTED));
        }
        let unfinished = fixture.library.settle_unfinished_changes().unwrap();
        assert_eq!(unfinished.len(), 2);
        let reason = kept(&fixture.library, MODEL).await;
        assert!(reason.contains("open by itself"), "{reason}");
        assert_eq!(claimed(&fixture.library), [MODEL, WANTED]);
        close(alone).await;

        restart(&mut fixture).await;
        let library = &fixture.library;
        let (whole, gone) = if moved {
            (WANTED, MODEL)
        } else {
            (MODEL, WANTED)
        };
        assert!(library.delete_model(whole, false).await.is_err());
        assert!(library.settle_unfinished_changes().unwrap().is_empty());
        assert!(claimed(library).is_empty());
        let weight = fixture.library_root.join(whole).join(WEIGHTS);
        assert_eq!(std::fs::read(&weight).unwrap(), weights(WEIGHTS));
        if moved {
            // Its entry under the old ID can be removed now.
            assert!(library.index().get(gone).unwrap().is_some());
            library.delete_model(gone, false).await.unwrap();
        }
        assert!(library.index().get(gone).unwrap().is_none());
        let status = move_and_wait(library, whole, PRIMARY_VOLUME_ID).await;
        assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
        assert!(is_regular(&weight));
        assert_eq!(std::fs::read(&weight).unwrap(), weights(WEIGHTS));
    }
}

/// An old claim has the ID of a model that came with a drive.
#[tokio::test]
async fn a_model_that_came_with_a_drive_is_not_held_by_an_old_claim() {
    let first = fixture().await;
    if !makes_links(&first) {
        return;
    }
    let second = fixture().await;
    let volume = register(&first).await;
    add_listed_model(&first.library).await;
    let status = move_and_wait(&first.library, MODEL, &volume).await;
    assert_eq!(status.phase, ModelMovePhase::Completed, "{status:?}");
    close(first.library).await;
    std::fs::remove_dir_all(&first.library_root).unwrap();

    let library = &second.library;
    claim(library, &[MODEL, WANTED]);
    // Nothing is at either place.
    kept(library, MODEL).await;
    let added = library
        .register_library_volume(&first.drive, None, true)
        .await
        .unwrap();
    assert!(matches!(added, RegisterVolumeOutcome::Registered { .. }));
    library.read_volumes(true).unwrap();
    assert!(library.settle_unfinished_changes().unwrap().is_empty());
    library.delete_model(MODEL, false).await.unwrap();
}

/// The move stopped after it wrote the new ID into the record. What a person
/// recorded is still with the old entry, which nobody can delete by mistake.
#[tokio::test]
async fn a_claim_stays_while_the_old_entry_has_a_persons_records() {
    let fixture = fixture().await;
    let library = &fixture.library;
    add_listed_model(library).await;
    library.index().give_person_records(MODEL);
    claim(library, &[MODEL, WANTED]);
    let to = library.library_root().join(WANTED);
    std::fs::create_dir_all(to.parent().unwrap()).unwrap();
    std::fs::rename(library.library_root().join(MODEL), &to).unwrap();
    change_record(&to, |record| record["model_id"] = WANTED.into());
    library.rebuild_index().await.unwrap();

    assert_eq!(library.settle_unfinished_changes().unwrap().len(), 2);
    for asked in [MODEL, WANTED] {
        let reason = kept(library, asked).await;
        assert!(reason.contains("what a person recorded"), "{reason}");
    }
    assert!(library.delete_model(MODEL, false).await.is_err());
    assert!(library.index().holds_person_records(MODEL).unwrap());
    assert_eq!(claimed(library), [MODEL, WANTED]);
}

/// Something of the model can be on a drive, under the ID that it left.
#[tokio::test]
async fn a_claim_stays_while_a_drive_has_something_of_the_model() {
    fn read_only(_: &Path) -> FilesystemFacts {
        FilesystemFacts {
            read_only: true,
            ..FilesystemFacts::default()
        }
    }
    let fixture = fixture().await;
    let library = &fixture.library;
    let volume = register(&fixture).await;
    add_listed_model(library).await;
    claim(library, &[MODEL, WANTED]);
    move_by_hand(library).await;
    let root = library.volumes.changeable_root(&volume).unwrap();

    let home = home_dir(&root, MODEL);
    std::fs::create_dir_all(&home).unwrap();
    assert_eq!(library.settle_unfinished_changes().unwrap().len(), 2);
    let reason = kept(library, WANTED).await;
    assert!(reason.contains("something of it is on"), "{reason}");
    std::fs::remove_dir(&home).unwrap();

    for model_id in [MODEL, WANTED] {
        let journal = new_journal(
            JournalKind::ToVolume,
            model_id,
            &library.library_root().join(model_id),
            &volume,
            &root,
            "0b0c9a52-3b2f-4b5e-9a55-0d6b0b0a7c11",
            0,
        );
        library.volumes.journals.write(&journal).unwrap();
        assert_eq!(library.settle_unfinished_changes().unwrap().len(), 2);
        let reason = kept(library, WANTED).await;
        assert!(reason.contains("another drive is not finished"), "{reason}");
        library.volumes.journals.remove(&journal.move_id).unwrap();
    }

    library.set_filesystem_probe(FilesystemProbe {
        facts: read_only,
        ..FilesystemProbe::SYSTEM
    });
    assert_eq!(library.settle_unfinished_changes().unwrap().len(), 2);
    let reason = kept(library, WANTED).await;
    assert!(reason.contains("cannot look whether"), "{reason}");
    library.set_filesystem_probe(FilesystemProbe::SYSTEM);

    assert_eq!(claimed(library), [MODEL, WANTED]);
    assert!(library.settle_unfinished_changes().unwrap().is_empty());
}

/// What is not proven to be over stays as it is.
#[tokio::test]
async fn every_other_claim_stays() {
    const BOTH: &[&str] = &[MODEL, WANTED];
    type Case = (
        &'static str,
        &'static [&'static str],
        fn(&ModelLibrary, &Path),
        &'static str,
    );
    let cases: &[Case] = &[
        ("a deletion", &[WANTED], |_, _| {}, "no other place"),
        (
            "three places",
            &[MODEL, WANTED, "audio/other/tiny"],
            |_, _| {},
            "more than two places",
        ),
        (
            "a file is missing",
            BOTH,
            |_, dir| std::fs::remove_file(dir.join(WEIGHTS)).unwrap(),
            "without a model file",
        ),
        (
            "a small file is missing",
            BOTH,
            |_, dir| std::fs::remove_file(dir.join("config.json")).unwrap(),
            "config.json is missing",
        ),
        (
            "a file is shorter",
            BOTH,
            |_, dir| std::fs::write(dir.join(WEIGHTS), "GGUF").unwrap(),
            "were recorded",
        ),
        (
            "a download goes on",
            BOTH,
            |_, dir| std::fs::write(dir.join("more.gguf.part"), "GGUF").unwrap(),
            "unfinished download",
        ),
        (
            "the record has no list of files",
            BOTH,
            |_, dir| change_record(dir, |record| record["files"] = Value::Null),
            "no list of its files",
        ),
        (
            "the record has no size of the weights",
            BOTH,
            |_, dir| change_record(dir, |record| record["files"][0]["size"] = Value::Null),
            "was not recorded",
        ),
        (
            "the record has the old ID",
            BOTH,
            |_, dir| change_record(dir, |record| record["model_id"] = MODEL.into()),
            "its record names",
        ),
        (
            "the record names a file elsewhere",
            BOTH,
            |_, dir| {
                change_record(dir, |record| {
                    record["files"][0]["name"] = "../elsewhere.gguf".into();
                })
            },
            "no file of it",
        ),
        (
            "the library does not list the model",
            BOTH,
            |library, _| {
                library.index().delete(WANTED).unwrap();
            },
            "does not list it",
        ),
        (
            "a folder is at the old place",
            BOTH,
            |library, _| std::fs::create_dir_all(library.library_root().join(MODEL)).unwrap(),
            "is there",
        ),
        (
            "a copy is at the old place",
            BOTH,
            |library, dir| {
                let old = library.library_root().join(MODEL);
                std::fs::create_dir_all(&old).unwrap();
                std::fs::copy(dir.join(WEIGHTS), old.join(WEIGHTS)).unwrap();
            },
            "no record",
        ),
    ];
    for (case, claims, change, expected) in cases {
        let fixture = fixture().await;
        let library = &fixture.library;
        add_listed_model(library).await;
        claim(library, claims);
        move_by_hand(library).await;
        change(library, &library.library_root().join(WANTED));
        let unfinished = library.settle_unfinished_changes().unwrap();
        assert_eq!(unfinished.len(), claims.len(), "{case}");
        let reason = kept(library, WANTED).await;
        assert!(reason.contains(expected), "{case}: {reason}");
        let mut claims = claims.to_vec();
        claims.sort();
        assert_eq!(claimed(library), claims, "{case}");
    }
}

/// The model can also be on a drive that is away, and a change that runs has
/// claims too.
#[tokio::test]
async fn a_claim_stays_while_a_drive_is_away_or_the_library_is_in_use() {
    let fixture = fixture().await;
    let library = &fixture.library;
    register(&fixture).await;
    add_listed_model(library).await;
    claim(library, &[MODEL, WANTED]);
    move_by_hand(library).await;
    let away = fixture.drive.with_file_name("drive-away");
    std::fs::rename(&fixture.drive, &away).unwrap();
    assert_eq!(library.settle_unfinished_changes().unwrap().len(), 2);
    let reason = kept(library, WANTED).await;
    assert!(reason.contains("Second drive is not available"), "{reason}");
    std::fs::rename(&away, &fixture.drive).unwrap();

    let other =
        crate::model_library::DownloadDestinationRoot::open(library.library_root()).unwrap();
    let running = other.try_acquire_execution_grant().unwrap();
    assert!(library.settle_unfinished_changes().unwrap().is_empty());
    assert!(matches!(
        library.check_unfinished_change(WANTED).await,
        Err(PumasError::DownloadRootBusy)
    ));
    assert_eq!(claimed(library), [MODEL, WANTED]);
    drop(running);

    let downloads = fixture.downloads.join("downloads.json");
    let state = std::fs::read(&downloads).ok();
    std::fs::write(&downloads, r#"{"schema_version":4,"downloads":{}}"#).unwrap();
    let reason = kept(library, WANTED).await;
    assert!(reason.contains("cannot be checked"), "{reason}");
    match state {
        Some(state) => std::fs::write(&downloads, state).unwrap(),
        None => std::fs::remove_file(&downloads).unwrap(),
    }
    assert!(library.settle_unfinished_changes().unwrap().is_empty());
    assert!(claimed(library).is_empty());
}
