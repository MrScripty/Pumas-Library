//! No scan, rebuild or cleanup may lose what a person recorded about a model.
use super::review_tests::{fixture, insert_model, pending_metadata};
use super::*;

const ID: &str = "llm/review/edited";

fn no_progress() -> Option<fn(DeepScanProgress)> {
    None
}

/// Every way a whole-library pass re-derives the index.
async fn rebuild_every_way(library: &ModelLibrary) {
    library.rebuild_index().await.unwrap();
    library
        .deep_scan_rebuild(false, no_progress())
        .await
        .unwrap();
    library.rebuild_index().await.unwrap();
}

#[tokio::test]
async fn deep_scan_keeps_the_records_of_a_model_that_is_present() {
    let (_temp, library, tasks) = fixture().await;
    insert_model(&library, ID, ModelMetadata::default(), true);
    library.index.give_person_records(ID);
    let before = library.index.record_rows(ID);

    library
        .deep_scan_rebuild(false, no_progress())
        .await
        .unwrap();

    assert_eq!(library.index.record_rows(ID), before);
    tasks.shutdown_owned().await.unwrap();
}

#[tokio::test]
async fn a_rebuild_keeps_a_model_whose_folder_is_away_and_its_records() {
    let (temp, library, tasks) = fixture().await;
    let path = insert_model(&library, ID, ModelMetadata::default(), true);
    let plain = "llm/review/never-edited";
    let plain_path = insert_model(&library, plain, ModelMetadata::default(), true);
    library.index.give_person_records(ID);
    let before = library.index.record_rows(ID);
    let away = temp.path().join("away");
    let plain_away = temp.path().join("plain-away");
    std::fs::rename(&path, &away).unwrap();
    std::fs::rename(&plain_path, &plain_away).unwrap();

    rebuild_every_way(&library).await;

    assert_eq!(library.index.record_rows(ID), before);
    assert!(library.index.get(plain).unwrap().is_some());

    std::fs::rename(&away, &path).unwrap();
    std::fs::rename(&plain_away, &plain_path).unwrap();
    rebuild_every_way(&library).await;
    assert_eq!(library.index.record_rows(ID), before);
    tasks.shutdown_owned().await.unwrap();
}

#[tokio::test]
async fn a_rebuild_keeps_a_model_whose_metadata_cannot_be_read() {
    let (_temp, library, tasks) = fixture().await;
    let path = insert_model(&library, ID, ModelMetadata::default(), true);
    library.index.give_person_records(ID);
    let before = library.index.record_rows(ID);
    std::fs::write(path.join(METADATA_FILENAME), b"{ damaged").unwrap();

    rebuild_every_way(&library).await;

    assert_eq!(library.index.record_rows(ID), before);
    tasks.shutdown_owned().await.unwrap();
}

#[tokio::test]
async fn duplicate_cleanup_keeps_a_copy_that_holds_a_persons_records() {
    let (_temp, library, tasks) = fixture().await;
    let metadata = ModelMetadata {
        repo_id: Some("example/duplicate".into()),
        ..Default::default()
    };
    insert_model(&library, "llm/review/canonical", metadata.clone(), true);
    let copy = insert_model(&library, "unknown/review/copy", metadata, true);
    library.index.give_person_records("unknown/review/copy");
    let before = library.index.record_rows("unknown/review/copy");

    let report = library.cleanup_duplicate_repo_entries().unwrap();

    assert_eq!(library.index.record_rows("unknown/review/copy"), before);
    assert!(copy.exists());
    assert_eq!(report.unresolved_duplicate_dirs, 1);
    tasks.shutdown_owned().await.unwrap();
}

#[tokio::test]
async fn clearing_the_index_keeps_a_persons_records() {
    let (_temp, library, tasks) = fixture().await;
    insert_model(&library, ID, ModelMetadata::default(), true);
    let plain = "llm/review/never-edited";
    insert_model(&library, plain, ModelMetadata::default(), true);
    library.index.give_person_records(ID);
    let before = library.index.record_rows(ID);

    library.index.clear().unwrap();

    assert_eq!(library.index.record_rows(ID), before);
    assert!(library.index.get(plain).unwrap().is_none());
    tasks.shutdown_owned().await.unwrap();
}

#[tokio::test]
async fn a_missing_model_is_marked_once_and_unmarked_when_it_returns() {
    let (temp, library, tasks) = fixture().await;
    let path = insert_model(&library, ID, ModelMetadata::default(), true);
    library.rebuild_index().await.unwrap();
    let away = temp.path().join("away");
    std::fs::rename(&path, &away).unwrap();

    library.rebuild_index().await.unwrap();
    let missing = library.index.get(ID).unwrap().unwrap();
    assert!(missing.files_missing());
    let reason = missing.metadata["validation_errors"][0]["message"]
        .as_str()
        .unwrap();
    assert!(reason.contains("its folder is not there"), "{reason}");
    // The mark is about the row; the model's own metadata stays unmarked.
    let effective = library.index.get_effective_metadata_json(ID).unwrap();
    assert!(!effective.unwrap().contains("model_files_missing"));

    // Marking again writes nothing.
    let cursor = library.index.current_model_library_update_cursor().unwrap();
    rebuild_every_way(&library).await;
    assert_eq!(
        library.index.current_model_library_update_cursor().unwrap(),
        cursor
    );

    std::fs::rename(&away, &path).unwrap();
    library.rebuild_index().await.unwrap();
    assert!(!library.index.get(ID).unwrap().unwrap().files_missing());
    tasks.shutdown_owned().await.unwrap();
}

#[tokio::test]
async fn a_folder_moved_by_hand_takes_its_records_along() {
    for deep in [false, true] {
        let (_temp, library, tasks) = fixture().await;
        let path = insert_model(&library, ID, ModelMetadata::default(), true);
        library.index.give_person_records(ID);
        let before = library.index.record_rows(ID);
        let moved = "llm/review/renamed";
        std::fs::rename(&path, library.library_root().join(moved)).unwrap();

        if deep {
            library
                .deep_scan_rebuild(false, no_progress())
                .await
                .unwrap();
        } else {
            library.rebuild_index().await.unwrap();
        }

        assert_eq!(library.index.record_rows(moved), before);
        assert!(library.index.get(ID).unwrap().is_none());
        tasks.shutdown_owned().await.unwrap();
    }
}

#[tokio::test]
async fn a_copied_folder_leaves_the_original_and_its_records_alone() {
    let (_temp, library, tasks) = fixture().await;
    let path = insert_model(&library, ID, ModelMetadata::default(), true);
    library.index.give_person_records(ID);
    let before = library.index.record_rows(ID);
    let copy = library.library_root().join("llm/review/copy");
    std::fs::create_dir_all(&copy).unwrap();
    for entry in std::fs::read_dir(&path).unwrap() {
        let entry = entry.unwrap();
        std::fs::copy(entry.path(), copy.join(entry.file_name())).unwrap();
    }

    rebuild_every_way(&library).await;

    assert_eq!(library.index.record_rows(ID), before);
    assert!(!library
        .index
        .holds_person_records("llm/review/copy")
        .unwrap());
    tasks.shutdown_owned().await.unwrap();
}

#[tokio::test]
async fn a_persons_delete_removes_a_model_and_its_records() {
    for missing in [false, true] {
        let (_temp, library, tasks) = fixture().await;
        let path = insert_model(&library, ID, ModelMetadata::default(), true);
        library.index.give_person_records(ID);
        if missing {
            std::fs::remove_dir_all(&path).unwrap();
            library.rebuild_index().await.unwrap();
        }

        library.delete_model(ID, true).await.unwrap();

        assert!(library.index.get(ID).unwrap().is_none());
        assert_eq!(library.index.record_rows(ID), Vec::<String>::new());
        assert!(!path.exists());
        assert!(matches!(
            library.delete_model(ID, true).await,
            Err(PumasError::ModelNotFound { .. })
        ));
        tasks.shutdown_owned().await.unwrap();
    }
}

#[tokio::test]
async fn no_other_statement_can_delete_a_row_with_a_persons_records() {
    let (_temp, library, tasks) = fixture().await;
    insert_model(&library, ID, ModelMetadata::default(), true);
    library.index.give_person_records(ID);
    let before = library.index.record_rows(ID);

    let refused = library.index.delete(ID).unwrap_err().to_string();
    assert!(refused.contains("a person's records"), "{refused}");
    assert!(library
        .index
        .execute_for_test("DELETE FROM models")
        .is_err());

    assert_eq!(library.index.record_rows(ID), before);
    // A delete a person did not finish authorises nothing afterwards.
    library
        .index
        .delete_with_records("llm/review/none")
        .unwrap();
    assert!(library.index.delete(ID).is_err());
    tasks.shutdown_owned().await.unwrap();
}

#[tokio::test]
async fn a_missing_model_does_not_block_its_own_return_as_an_import_or_a_download() {
    let (_temp, library, tasks) = fixture().await;
    let metadata = ModelMetadata {
        repo_id: Some("example/model".into()),
        expected_files: Some(vec!["model-Q4_K_M.gguf".into()]),
        ..Default::default()
    };
    let path = insert_model(&library, ID, metadata, true);
    std::fs::remove_dir_all(&path).unwrap();
    library.rebuild_index().await.unwrap();

    assert!(!library.index.holds_model(ID).unwrap());
    let held = library
        .complete_models_from_repos(vec!["example/model".into()])
        .await
        .unwrap();
    assert!(held.is_empty());
    // It stays listed, and nothing treats it as work to do.
    assert_eq!(library.list_models().await.unwrap().len(), 1);
    assert!(library.get_pending_lookups().await.unwrap().is_empty());

    // A copied import may take the identity; it is a new publication.
    let imported = metadata_to_record(ID, &path, &pending_metadata());
    let expected = library.index.get(ID).unwrap();
    assert_eq!(
        library
            .index
            .upsert_projection_if_unchanged(&imported, expected.as_ref())
            .unwrap(),
        crate::index::ProjectionCommit::Changed
    );
    tasks.shutdown_owned().await.unwrap();
}
