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

        // And once more, from the new place.
        let again = "llm/review/renamed-again";
        std::fs::rename(
            library.library_root().join(moved),
            library.library_root().join(again),
        )
        .unwrap();
        library.rebuild_index().await.unwrap();
        assert_eq!(library.index.record_rows(again), before);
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

/// Take the model's folder away and let a scan notice.
async fn lose_the_files(library: &ModelLibrary, id: &str) {
    std::fs::remove_dir_all(library.library_root().join(id)).unwrap();
    library.rebuild_index().await.unwrap();
    assert!(library.index.get(id).unwrap().unwrap().files_missing());
}

fn with_hash(hash: &str) -> ModelMetadata {
    ModelMetadata {
        hashes: Some(crate::models::ModelHashes {
            sha256: Some(hash.into()),
            blake3: None,
        }),
        release_date: Some(hash.into()),
        ..Default::default()
    }
}

#[tokio::test]
async fn downloading_a_missing_model_again_renews_what_its_edits_apply_to() {
    for edited in [false, true] {
        let (_temp, library, tasks) = fixture().await;
        insert_model(&library, ID, with_hash("old"), true);
        if edited {
            library.index.give_person_records(ID);
        }
        lose_the_files(&library, ID).await;

        let partial = ModelMetadata {
            match_source: Some("download_partial".into()),
            ..with_hash("new")
        };
        insert_model(&library, ID, partial, false);
        // Every start takes a baseline for the models that have none.
        drop(ModelIndex::new(library.index.db_path()).unwrap());
        insert_model(&library, ID, with_hash("new"), true);

        let baseline = library.index.get_baseline_metadata_json(ID).unwrap();
        let baseline: Value = serde_json::from_str(&baseline.unwrap()).unwrap();
        assert_eq!(baseline["release_date"], "new", "edited: {edited}");
        assert_ne!(baseline["match_source"], "download_partial");
        let rows = library.index.record_rows(ID);
        let kept = rows
            .iter()
            .any(|row| row.starts_with("model_metadata_overlays") && row.ends_with("active"));
        assert_eq!(kept, edited);
        assert_eq!(library.index.holds_person_records(ID).unwrap(), edited);
        if edited {
            // The baseline the edits were made on stays in the history.
            let history = library.index.list_model_metadata_history(ID).unwrap();
            assert!(history
                .iter()
                .any(|row| row.reason.as_deref() == Some("new-files")
                    && row.old_value_json.as_deref().unwrap().contains("old")));
        }
        tasks.shutdown_owned().await.unwrap();
    }
}

/// A review also holds the values its other fields had at that time. They must
/// not come back over later changes when the files do.
#[tokio::test]
async fn returned_files_keep_what_changed_after_a_review() {
    let (temp, library, tasks) = fixture().await;
    let path = insert_model(&library, ID, with_hash("same"), true);
    // Every start takes a baseline for the models that have none.
    drop(ModelIndex::new(library.index.db_path()).unwrap());
    library
        .submit_model_review(ID, serde_json::json!({"notes": "reviewed"}), "person", None)
        .await
        .unwrap();
    library
        .update_metadata(&path, |metadata| {
            metadata.official_name = Some("Chosen later".into());
            metadata.tags = Some(vec!["fetched later".into()]);
        })
        .await
        .unwrap();
    library.rebuild_index().await.unwrap();
    let file = std::fs::read(path.join(METADATA_FILENAME)).unwrap();
    let rows = library.index.record_rows(ID);
    let away = temp.path().join("away");
    std::fs::rename(&path, &away).unwrap();
    library.rebuild_index().await.unwrap();
    std::fs::rename(&away, &path).unwrap();

    rebuild_every_way(&library).await;

    assert_eq!(std::fs::read(path.join(METADATA_FILENAME)).unwrap(), file);
    assert_eq!(library.index.record_rows(ID), rows);
    let shown = library.index.get(ID).unwrap().unwrap();
    assert_eq!(shown.official_name, "Chosen later");
    tasks.shutdown_owned().await.unwrap();
}

#[tokio::test]
async fn a_finished_download_does_not_take_a_baseline_that_was_not_there() {
    let (_temp, library, tasks) = fixture().await;
    let partial = ModelMetadata {
        match_source: Some("download_partial".into()),
        ..Default::default()
    };
    insert_model(&library, ID, partial, false);
    insert_model(&library, ID, ModelMetadata::default(), true);
    assert!(library
        .index
        .get_baseline_metadata_json(ID)
        .unwrap()
        .is_none());
    tasks.shutdown_owned().await.unwrap();
}

#[tokio::test]
async fn an_unfinished_download_moves_onto_the_missing_model_it_brings_back() {
    let (_temp, library, tasks) = fixture().await;
    let artifact = "owner--repo__q4_k_m";
    let target = library.build_artifact_model_id("llm", "owner", artifact);
    let source = library.build_artifact_model_id("unknown", "owner", artifact);
    let partial = || ModelMetadata {
        match_source: Some("download_partial".into()),
        selected_artifact_id: Some(artifact.into()),
        ..Default::default()
    };
    insert_model(&library, &target, ModelMetadata::default(), true);
    library.index.give_person_records(&target);
    lose_the_files(&library, &target).await;
    let before = library.index.record_rows(&target);
    let source_dir = insert_model(&library, &source, partial(), false);
    std::fs::write(source_dir.join("model.gguf.part"), b"part").unwrap();

    // Both hold a person's records: refused before anything moves.
    library
        .index
        .set_link_exclusion(&source, "comfyui", true)
        .unwrap();
    let refused = library
        .prepare_artifact_download_destination("llm", "owner", artifact)
        .unwrap_err();
    assert!(refused.to_string().contains(&target), "{refused}");
    assert!(source_dir.join("model.gguf.part").exists());

    library
        .index
        .set_link_exclusion(&source, "comfyui", false)
        .unwrap();
    let moved = library
        .prepare_artifact_download_destination("llm", "owner", artifact)
        .unwrap();
    assert!(moved.join("model.gguf.part").exists());
    assert!(library.index.get(&source).unwrap().is_none());
    assert_eq!(library.index.record_rows(&target), before);
    tasks.shutdown_owned().await.unwrap();
}

#[tokio::test]
async fn a_migration_move_never_mixes_two_models() {
    for target_edited in [false, true] {
        let (_temp, library, tasks) = fixture().await;
        let (source, target) = ("llm/llama/moving", "llm/unet/moving");
        insert_model(&library, target, ModelMetadata::default(), true);
        if target_edited {
            library.index.give_person_records(target);
        }
        lose_the_files(&library, target).await;
        let target_rows = library.index.record_rows(target);
        let metadata = ModelMetadata {
            schema_version: Some(2),
            architecture_family: Some("unet".into()),
            task_type_primary: Some("text-generation".into()),
            input_modalities: Some(vec!["text".into()]),
            output_modalities: Some(vec!["text".into()]),
            task_classification_source: Some("test-fixture".into()),
            task_classification_confidence: Some(1.0),
            model_type_resolution_source: Some("test-fixture".into()),
            model_type_resolution_confidence: Some(1.0),
            ..Default::default()
        };
        let source_dir = insert_model(&library, source, metadata, true);
        library.index.give_person_records(source);
        let source_rows = library.index.record_rows(source);

        let report = library.execute_migration_with_checkpoint().await.unwrap();

        if target_edited {
            assert!(source_dir.exists(), "{report:?}");
            assert_eq!(library.index.record_rows(source), source_rows);
            assert_eq!(library.index.record_rows(target), target_rows);
        } else {
            assert!(!source_dir.exists(), "{report:?}");
            assert_eq!(library.index.record_rows(target), source_rows);
            assert!(library.index.get(source).unwrap().is_none());
        }
        tasks.shutdown_owned().await.unwrap();
    }
}

#[tokio::test]
async fn a_folder_renamed_onto_a_missing_model_keeps_its_own_records() {
    let (_temp, library, tasks) = fixture().await;
    let other = "llm/review/other";
    insert_model(&library, other, ModelMetadata::default(), true);
    lose_the_files(&library, other).await;
    let path = insert_model(&library, ID, ModelMetadata::default(), true);
    library.index.give_person_records(ID);
    let before = library.index.record_rows(ID);

    std::fs::rename(&path, library.library_root().join(other)).unwrap();
    library.rebuild_index().await.unwrap();

    assert_eq!(library.index.record_rows(other), before);
    assert!(library.index.get(ID).unwrap().is_none());
    tasks.shutdown_owned().await.unwrap();
}

/// Both models have a person's records: nothing is joined, and deleting the
/// missing one frees its place without touching the other's files.
#[tokio::test]
async fn a_folder_renamed_onto_an_edited_missing_model_joins_nothing() {
    let (_temp, library, tasks) = fixture().await;
    let other = "llm/review/other";
    insert_model(&library, other, ModelMetadata::default(), true);
    library.index.give_person_records(other);
    lose_the_files(&library, other).await;
    let path = insert_model(&library, ID, ModelMetadata::default(), true);
    library.index.give_person_records(ID);
    library.rebuild_index().await.unwrap();
    let (rows, other_rows) = (
        library.index.record_rows(ID),
        library.index.record_rows(other),
    );
    let place = library.library_root().join(other);
    let file = std::fs::read(path.join(METADATA_FILENAME)).unwrap();
    std::fs::rename(&path, &place).unwrap();

    rebuild_every_way(&library).await;
    library.cleanup_duplicate_repo_entries().unwrap();

    assert_eq!(library.index.record_rows(ID), rows);
    assert_eq!(library.index.record_rows(other), other_rows);
    assert!(library.index.get(other).unwrap().unwrap().files_missing());
    assert_eq!(std::fs::read(place.join(METADATA_FILENAME)).unwrap(), file);

    library.delete_model(other, true).await.unwrap();
    assert!(place.join("model.onnx").exists());
    library.rebuild_index().await.unwrap();
    assert_eq!(library.index.record_rows(other), rows);
    assert!(library.index.get(ID).unwrap().is_none());
    tasks.shutdown_owned().await.unwrap();
}

/// Neither the category pass, an edit nor a delete may join two models, or
/// remove what tells them apart.
#[tokio::test]
async fn nothing_joins_a_folder_with_the_missing_model_it_replaced() {
    let (_temp, library, tasks) = fixture().await;
    let (moved, other) = ("llm/llama/moved", "llm/qwen/other");
    insert_model(&library, other, with_hash("other"), true);
    library.index.give_person_records(other);
    lose_the_files(&library, other).await;
    let path = insert_model(&library, moved, with_hash("moved"), true);
    library.index.give_person_records(moved);
    library.rebuild_index().await.unwrap();
    let rows = [moved, other].map(|id| library.index.record_rows(id));
    let place = library.library_root().join(other);
    std::fs::rename(&path, &place).unwrap();
    let file = std::fs::read(place.join(METADATA_FILENAME)).unwrap();

    let pass = library.reclassify_all_models().await.unwrap();
    assert_eq!(pass.errors.len(), 1, "{:?}", pass.errors);
    let note = |metadata: &mut ModelMetadata| metadata.notes = Some("mine".into());
    let edit = library.update_metadata(&place, note).await;
    assert!(edit.is_err());
    let patch = serde_json::json!({"notes": "mine"});
    let review = library.submit_model_review(other, patch, "person", None);
    assert!(review.await.is_err());
    let delete = library.delete_model(moved, true).await.unwrap_err();
    assert!(delete.to_string().contains(other), "{delete}");
    rebuild_every_way(&library).await;

    assert_eq!([moved, other].map(|id| library.index.record_rows(id)), rows);
    let now = std::fs::read(place.join(METADATA_FILENAME)).unwrap();
    assert_eq!(now, file);
    tasks.shutdown_owned().await.unwrap();
}

/// One folder replaces another between two scans, so nothing marked the model
/// that is gone. Without records the newcomer takes its place; with records
/// the model is listed as missing and keeps them.
#[tokio::test]
async fn a_folder_that_replaced_another_between_scans_is_noticed() {
    for recorded in [false, true] {
        for category_pass_first in [false, true] {
            let (_temp, library, tasks) = fixture().await;
            let (moved, gone) = ("llm/llama/moved", "llm/llama/gone");
            let place = insert_model(&library, gone, with_hash("gone"), true);
            let path = insert_model(&library, moved, with_hash("moved"), true);
            library.rebuild_index().await.unwrap();
            library.index.give_person_records(moved);
            if recorded {
                library.index.give_person_records(gone);
            }
            let rows = [moved, gone].map(|id| library.index.record_rows(id));
            std::fs::remove_dir_all(&place).unwrap();
            std::fs::rename(&path, &place).unwrap();

            if category_pass_first {
                library.reclassify_all_models().await.unwrap();
            }
            rebuild_every_way(&library).await;

            let shown = library.index.get(gone).unwrap().unwrap();
            let case = format!("recorded: {recorded}, category pass first: {category_pass_first}");
            assert_eq!(shown.files_missing(), recorded, "{case}");
            let left = library.index.get(moved).unwrap();
            assert_eq!(left.is_some(), recorded, "{case}");
            if recorded {
                assert_eq!([moved, gone].map(|id| library.index.record_rows(id)), rows);
            } else {
                assert_eq!(library.index.record_rows(gone), rows[0]);
            }
            tasks.shutdown_owned().await.unwrap();
        }
    }
}

/// The first pass after a hand move may be the category pass or an edit.
#[tokio::test]
async fn a_hand_moved_folder_keeps_its_records_whatever_sees_it_first() {
    for edit_first in [false, true] {
        let (_temp, library, tasks) = fixture().await;
        let (old, new) = ("llm/llama/before", "llm/qwen/after");
        let path = insert_model(&library, old, with_hash("same"), true);
        library.index.give_person_records(old);
        let place = library.library_root().join(new);
        std::fs::create_dir_all(place.parent().unwrap()).unwrap();
        std::fs::rename(&path, &place).unwrap();

        if edit_first {
            library
                .update_metadata(&place, |metadata| metadata.tags = Some(vec!["new".into()]))
                .await
                .unwrap();
        } else {
            let pass = library.reclassify_all_models().await.unwrap();
            assert!(pass.errors.is_empty(), "{:?}", pass.errors);
        }
        library.rebuild_index().await.unwrap();

        let models = library.list_models().await.unwrap();
        assert_eq!(models.len(), 1, "edit first: {edit_first}");
        assert!(!models[0].files_missing());
        assert!(library.index.holds_person_records(&models[0].id).unwrap());
        tasks.shutdown_owned().await.unwrap();
    }
}

/// A copied folder can still name the model it was copied from.
#[tokio::test]
async fn a_models_own_files_are_not_taken_for_another_models() {
    let (temp, library, tasks) = fixture().await;
    let first = insert_model(&library, "llm/review/first", with_hash("same"), true);
    let path = insert_model(&library, ID, with_hash("same"), true);
    std::fs::copy(first.join(METADATA_FILENAME), path.join(METADATA_FILENAME)).unwrap();
    library.index.give_person_records(ID);
    let away = temp.path().join("away");
    std::fs::rename(&path, &away).unwrap();
    lose_the_files(&library, "llm/review/first").await;
    std::fs::rename(&away, &path).unwrap();

    library.rebuild_index().await.unwrap();

    assert!(!library.index.get(ID).unwrap().unwrap().files_missing());
    assert!(library.index.holds_person_records(ID).unwrap());
    tasks.shutdown_owned().await.unwrap();
}

/// The moved folder is the copy that cleanup would remove.
#[tokio::test]
async fn duplicate_cleanup_keeps_a_hand_moved_copy_with_records() {
    let (_temp, library, tasks) = fixture().await;
    let metadata = ModelMetadata {
        repo_id: Some("example/duplicate".into()),
        ..Default::default()
    };
    insert_model(&library, "llm/review/canonical", metadata.clone(), true);
    let path = insert_model(&library, "unknown/review/copy", metadata, true);
    library.index.give_person_records("unknown/review/copy");
    let before = library.index.record_rows("unknown/review/copy");
    let moved = "unknown/review/moved";
    std::fs::rename(&path, library.library_root().join(moved)).unwrap();

    let report = library.cleanup_duplicate_repo_entries().unwrap();

    assert_eq!(report.unresolved_duplicate_dirs, 1);
    assert_eq!(library.index.record_rows(moved), before);
    tasks.shutdown_owned().await.unwrap();
}

#[tokio::test]
async fn duplicate_cleanup_does_not_hide_a_hand_move() {
    let (_temp, library, tasks) = fixture().await;
    let metadata = ModelMetadata {
        repo_id: Some("example/duplicate".into()),
        ..Default::default()
    };
    let path = insert_model(&library, ID, metadata.clone(), true);
    library.index.give_person_records(ID);
    let before = library.index.record_rows(ID);
    insert_model(&library, "unknown/review/copy", metadata, true);
    let moved = "llm/review/renamed";
    std::fs::rename(&path, library.library_root().join(moved)).unwrap();

    library.cleanup_duplicate_repo_entries().unwrap();
    library.rebuild_index().await.unwrap();

    assert_eq!(library.index.record_rows(moved), before);
    tasks.shutdown_owned().await.unwrap();
}

#[tokio::test]
async fn nothing_offers_work_on_a_missing_model() {
    let (_temp, library, tasks) = fixture().await;
    let metadata = ModelMetadata {
        metadata_needs_review: Some(true),
        ..with_hash("same")
    };
    insert_model(&library, "llm/review/a-gone", metadata.clone(), true);
    lose_the_files(&library, "llm/review/a-gone").await;
    insert_model(&library, "llm/review/b-present", metadata, true);

    let review = library.list_models_needing_review(None).await.unwrap();
    assert_eq!(review.len(), 1);
    assert_eq!(review[0].model_id, "llm/review/b-present");
    let held = library.index.find_by_hash("same").unwrap().unwrap();
    assert_eq!(held.id, "llm/review/b-present");
    for mode in [
        PumasArtifactLoadTargetResolutionMode::OwnerFresh,
        PumasArtifactLoadTargetResolutionMode::ReadOnlyIndexed,
    ] {
        let target = library
            .resolve_model_artifact_load_target(ResolveModelArtifactLoadTargetRequest {
                model_ref: crate::models::PumasModelRef {
                    model_id: "llm/review/a-gone".into(),
                    ..Default::default()
                },
                expected_artifact_kind: None,
                caller_observed_entry_path: None,
                caller_observed_package_facts_contract_version: None,
                resolution_mode: mode,
                consumer: crate::models::PumasArtifactConsumer {
                    consumer_name: "test".into(),
                    task_kind: None,
                    runtime_family: None,
                },
            })
            .await
            .unwrap();
        let answer = serde_json::to_string(&target).unwrap();
        assert!(answer.contains("missing_model"), "{answer}");
    }
    let report = library.check_consistency().await.unwrap();
    assert!(report.stale_index_rows.is_empty(), "{report:?}");
    tasks.shutdown_owned().await.unwrap();
}

/// A link may lead to a drive that is away, so nobody can tell.
#[cfg(unix)]
#[tokio::test]
async fn a_folder_with_a_link_to_its_weights_is_not_marked_missing() {
    let (_temp, library, tasks) = fixture().await;
    let path = insert_model(&library, ID, ModelMetadata::default(), false);
    std::os::unix::fs::symlink("/nonexistent/model.gguf", path.join("model.gguf")).unwrap();
    std::fs::remove_file(path.join(METADATA_FILENAME)).unwrap();
    library.rebuild_index().await.unwrap();
    assert!(!library.index.get(ID).unwrap().unwrap().files_missing());
    tasks.shutdown_owned().await.unwrap();
}
