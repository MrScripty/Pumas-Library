//! The index file stays about as large as its contents.
use super::space::IndexSpaceOutcome;
use super::*;
use tempfile::TempDir;

fn record(id: &str) -> ModelRecord {
    ModelRecord {
        id: id.into(),
        path: id.into(),
        cleaned_name: id.into(),
        official_name: id.into(),
        model_type: "llm".into(),
        tags: vec![],
        hashes: HashMap::new(),
        metadata: serde_json::json!({"model_id": id}),
        updated_at: "2026-01-01T00:00:00Z".into(),
    }
}

fn binding(attached_by: &str, at: &str) -> ModelDependencyBindingRecord {
    ModelDependencyBindingRecord {
        binding_id: "binding".into(),
        model_id: "model".into(),
        profile_id: "profile".into(),
        profile_version: 1,
        binding_kind: "required_core".into(),
        backend_key: None,
        platform_selector: None,
        status: "active".into(),
        priority: 100,
        attached_by: Some(attached_by.into()),
        attached_at: at.into(),
        profile_hash: None,
        environment_kind: None,
        spec_json: None,
    }
}

fn index_with_profile() -> (ModelIndex, TempDir) {
    let temp = TempDir::new().unwrap();
    let index = ModelIndex::new(temp.path().join("models.db")).unwrap();
    index.upsert(&record("model")).unwrap();
    index
        .upsert_dependency_profile(&DependencyProfileRecord {
            profile_id: "profile".into(),
            profile_version: 1,
            profile_hash: None,
            environment_kind: "python-venv".into(),
            spec_json: r#"{"python_packages":[{"name":"torch","version":"==2.13.0"}]}"#.into(),
            created_at: "2026-01-01T00:00:00Z".into(),
        })
        .unwrap();
    (index, temp)
}

/// The history a release before 0654367e left: one row per scan, each only a
/// new `attached_at`, then the deletion that emptied most of the file.
fn bloat(index: &ModelIndex, rows: usize, keep_rows: bool) {
    index
        .upsert_model_dependency_binding(&binding(AUTOMATIC_BINDING_ACTOR, "t0"))
        .unwrap();
    index
        .execute_for_test(&format!(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {rows})
             INSERT INTO dependency_binding_history
               (binding_id, model_id, actor, action, old_value_json, new_value_json)
             SELECT 'binding', 'model', '{AUTOMATIC_BINDING_ACTOR}', 'binding_updated',
                    printf('{{\"attached_at\":\"%0400d\"}}', i), printf('{{\"n\":%d}}', i) FROM n"
        ))
        .unwrap();
    if !keep_rows {
        index
            .execute_for_test("DELETE FROM dependency_binding_history WHERE event_id > 1")
            .unwrap();
    }
    index.checkpoint_wal().unwrap();
}

#[test]
fn attaching_the_same_binding_again_changes_nothing() {
    let (index, _temp) = index_with_profile();
    let first = binding(AUTOMATIC_BINDING_ACTOR, "2026-03-08T00:00:00Z");
    assert!(index.upsert_model_dependency_binding(&first).unwrap());
    let cursor = index.current_model_library_update_cursor().unwrap();

    let again = binding(AUTOMATIC_BINDING_ACTOR, "2026-03-09T00:00:00Z");
    assert!(!index.upsert_model_dependency_binding(&again).unwrap());

    assert_eq!(index.count_dependency_binding_history("model").unwrap(), 1);
    assert_eq!(index.current_model_library_update_cursor().unwrap(), cursor);
    let kept = index.get_model_dependency_binding("binding").unwrap();
    assert_eq!(kept.unwrap().attached_at, first.attached_at);
}

#[test]
fn automatic_binding_history_keeps_one_update_and_every_row_of_a_person() {
    let (index, _temp) = index_with_profile();
    let mut change = binding(AUTOMATIC_BINDING_ACTOR, "t");
    index.upsert_model_dependency_binding(&change).unwrap();
    for (actor, updates) in [("person", 3), (AUTOMATIC_BINDING_ACTOR, 5), ("person", 2)] {
        for _ in 0..updates {
            change.priority += 1;
            change.attached_by = Some(actor.into());
            assert!(index.upsert_model_dependency_binding(&change).unwrap());
        }
    }

    let history = index.list_dependency_binding_history("model").unwrap();
    let rows = |actor: &str, action: &str| {
        history
            .iter()
            .filter(|row| row.actor == actor && row.action == action)
            .count()
    };
    assert_eq!(rows("person", "binding_updated"), 5);
    assert_eq!(rows(AUTOMATIC_BINDING_ACTOR, "binding_updated"), 1);
    assert_eq!(rows(AUTOMATIC_BINDING_ACTOR, "binding_created"), 1);
}

#[test]
fn a_time_alone_is_not_a_model_change() {
    let (index, _temp) = index_with_profile();
    let mut later = record("model");
    later.updated_at = "2027-01-01T00:00:00Z".into();
    later.metadata["updated_date"] = "2027-01-01T00:00:00Z".into();
    let cursor = index.current_model_library_update_cursor().unwrap();
    assert!(!index.upsert(&later).unwrap());
    assert_eq!(index.current_model_library_update_cursor().unwrap(), cursor);
    // Scans compare this time with the files' own.
    assert_eq!(
        index.get("model").unwrap().unwrap().updated_at,
        later.updated_at
    );
    later.metadata["family"] = "changed".into();
    assert!(index.upsert(&later).unwrap());
    assert_ne!(index.current_model_library_update_cursor().unwrap(), cursor);
}

/// Every consumer, however old its cursor, still gets the latest event of each
/// change, and one that cannot be answered is told to read the library again.
#[test]
fn the_update_feed_stays_small_and_loses_no_change() {
    let (index, _temp) = index_with_profile();
    let start = index.current_model_library_update_cursor().unwrap();
    let mut cursors = vec![start];
    let mut model = record("model");
    for round in 0..500 {
        model.metadata["round"] = round.into();
        index.upsert(&model).unwrap();
        cursors.push(index.current_model_library_update_cursor().unwrap());
    }
    index.upsert(&record("other")).unwrap();
    let newest = index.current_model_library_update_cursor().unwrap();

    let rows: i64 = {
        let conn = index.conn.lock().unwrap();
        conn.query_row(
            "SELECT COUNT(*) FROM model_library_update_events",
            [],
            |row| row.get(0),
        )
        .unwrap()
    };
    assert!(rows <= 4, "{rows} events are kept");
    for (seen, cursor) in cursors.iter().enumerate() {
        let feed = index
            .list_model_library_updates_since(Some(cursor), 100)
            .unwrap();
        assert!(!feed.stale_cursor && !feed.snapshot_required, "{cursor}");
        assert_eq!(feed.cursor, newest);
        let changed: Vec<_> = feed.events.iter().map(|e| e.model_id.as_str()).collect();
        let expected: &[&str] = if seen < 500 {
            &["model", "other"]
        } else {
            &["other"]
        };
        assert_eq!(changed, expected, "{cursor}");
    }

    let ahead = "model-library-updates:999999";
    let feed = index
        .list_model_library_updates_since(Some(ahead), 100)
        .unwrap();
    assert!(feed.stale_cursor && feed.snapshot_required);
    // Rows that went for another reason still make an older cursor stale.
    index
        .execute_for_test(
            "DELETE FROM model_library_update_events
             WHERE event_id < (SELECT MAX(event_id) FROM model_library_update_events)",
        )
        .unwrap();
    let feed = index
        .list_model_library_updates_since(Some(&cursors[3]), 100)
        .unwrap();
    assert!(feed.stale_cursor && feed.snapshot_required);
}

#[test]
fn a_bloated_index_shrinks_and_keeps_every_row() {
    for rows_are_still_there in [false, true] {
        let (index, _temp) = index_with_profile();
        index.give_person_records("model");
        bloat(&index, 20_000, rows_are_still_there);
        let records = |index: &ModelIndex| {
            let mut rows = index.record_rows("model");
            rows.dedup();
            rows
        };
        let before = records(&index);
        let size = std::fs::metadata(index.db_path()).unwrap().len();
        assert!(size > 8 * 1024 * 1024, "{size}");

        let outcome = index.maintain_space(|| false).unwrap();

        let IndexSpaceOutcome::Shrunk {
            superseded_rows,
            grew,
            ..
        } = outcome
        else {
            panic!("{outcome:?}");
        };
        assert_eq!(superseded_rows > 0, rows_are_still_there);
        assert!(grew.starts_with("dependency_binding_history"), "{grew}");
        assert!(std::fs::metadata(index.db_path()).unwrap().len() < 1024 * 1024);
        assert_eq!(records(&index), before);
        assert_eq!(
            index
                .search("model", None, None, 10, 0)
                .unwrap()
                .total_count,
            1
        );
        assert_eq!(
            index.maintain_space(|| false).unwrap(),
            IndexSpaceOutcome::NothingToDo
        );
        // The open connection keeps working on the rewritten file.
        index.upsert(&record("later")).unwrap();
        assert_eq!(index.count().unwrap(), 2);
    }
}

/// Reviews, bindings and scans go on while the file shrinks, and none of them
/// is refused.
#[tokio::test(flavor = "multi_thread")]
async fn work_on_the_index_goes_on_while_it_shrinks() {
    let (index, _temp) = index_with_profile();
    index.give_person_records("model");
    bloat(&index, 60_000, true);
    let shrinking = tokio::task::spawn_blocking({
        let index = index.clone();
        move || index.keep_file_small(|| false)
    });
    let mut change = binding("person", "t");
    let mut round = 0;
    while round < 20 || !shrinking.is_finished() {
        round += 1;
        change.priority = 1_000 + round;
        assert!(index.upsert_model_dependency_binding(&change).unwrap());
        let mut model = record("model");
        model.metadata["round"] = round.into();
        assert!(index.upsert(&model).unwrap());
        index
            .apply_metadata_overlay_pending_projection(
                "model",
                &format!("overlay-{round}"),
                &serde_json::json!({"notes": round}),
                "person",
                None,
            )
            .unwrap();
        tokio::task::yield_now().await;
    }
    shrinking.await.unwrap();
    // A round that wrote while rows were removed is kept.
    let shown = index.get("model").unwrap().unwrap();
    assert_eq!(shown.metadata["round"], round);
    // Whatever was written after the check stays small as well.
    index.keep_file_small(|| false);
    index.checkpoint_wal().unwrap();
    let space = index.space().unwrap();
    assert!(space.file_bytes < 8 * 1024 * 1024, "{space:?}");
}

/// A row can be written between any two steps, and the instance can shut down.
#[test]
fn rows_written_between_two_steps_are_kept_and_a_shutdown_ends_the_work() {
    let (index, _temp) = index_with_profile();
    bloat(&index, 20_000, true);
    let size = index.space().unwrap().file_bytes;
    assert_eq!(
        index.maintain_space(|| true).unwrap(),
        IndexSpaceOutcome::Stopped
    );
    assert_eq!(index.space().unwrap().file_bytes, size);

    let start = index.current_model_library_update_cursor().unwrap();
    let round = std::cell::Cell::new(0);
    let outcome = index
        .maintain_space(|| {
            round.set(round.get() + 1);
            index
                .upsert(&record(&format!("new-{}", round.get())))
                .unwrap();
            // This write removes the rows it replaces, so the first steps go
            // without it.
            if round.get() >= 3 {
                let mut change = binding(AUTOMATIC_BINDING_ACTOR, "t");
                change.priority = 1_000 + round.get();
                assert!(index.upsert_model_dependency_binding(&change).unwrap());
            }
            false
        })
        .unwrap();

    assert!(matches!(outcome, IndexSpaceOutcome::Shrunk { .. }));
    assert!(round.get() >= 3, "{}", round.get());
    let feed = index
        .list_model_library_updates_since(Some(&start), 1_000)
        .unwrap();
    assert!(!feed.stale_cursor);
    for number in 1..=round.get() {
        let id = format!("new-{number}");
        assert!(feed.events.iter().any(|event| event.model_id == id), "{id}");
    }
    let history = index.list_dependency_binding_history("model").unwrap();
    let newest = history.iter().max_by_key(|row| row.event_id).unwrap();
    assert!(newest
        .new_value_json
        .as_deref()
        .unwrap()
        .contains(&(1_000 + round.get()).to_string()));
}

#[test]
fn an_index_that_cannot_be_shrunk_now_says_why() {
    let (index, _temp) = index_with_profile();
    bloat(&index, 20_000, false);
    let room = index.space().unwrap();
    let folder = std::path::Path::new(".");
    let (reason, detail) = room
        .no_room_to_shrink(folder, |_| Ok(room.content_bytes))
        .unwrap();
    assert!(reason.contains("free disk space"), "{reason}");
    assert!(detail.contains(&room.content_bytes.to_string()), "{detail}");
    assert!(room.no_room_to_shrink(folder, |_| Ok(u64::MAX)).is_none());
}

/// Opening an unchanged index writes nothing, not even a row number.
#[test]
fn opening_the_index_again_writes_nothing() {
    let (index, temp) = index_with_profile();
    index.give_person_records("model");
    let path = index.db_path().to_path_buf();
    drop(ModelIndex::new(&path).unwrap());
    let observer = Connection::open(&path).unwrap();
    let version = |conn: &Connection| -> i64 {
        conn.query_row("PRAGMA data_version", [], |row| row.get(0))
            .unwrap()
    };
    let before = version(&observer);
    for _ in 0..5 {
        drop(ModelIndex::new(&path).unwrap());
    }
    assert_eq!(version(&observer), before);
    drop(temp);
}

const SHRINK_PATH: &str = "PUMAS_TEST_SHRINK_INDEX";

/// Runs only as the child process of the test below. It reports when it starts,
/// so that the parent can stop it at a chosen moment.
#[test]
fn shrink_child() {
    let Ok(path) = std::env::var(SHRINK_PATH) else {
        return;
    };
    let index = ModelIndex::new(path).unwrap();
    println!("shrinking");
    let started = std::time::Instant::now();
    let outcome = index.maintain_space(|| false).unwrap();
    println!("{outcome:?} in {:?}", started.elapsed());
    assert!(matches!(outcome, IndexSpaceOutcome::Shrunk { .. }));
}

/// Every row of every table, in a form two files can be compared by.
fn contents(path: &Path) -> Vec<String> {
    let conn = Connection::open(path).unwrap();
    let integrity: String = conn
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .unwrap();
    assert_eq!(integrity, "ok");
    let mut tables = conn
        .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name")
        .unwrap();
    let tables: Vec<String> = tables
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(|name| name.unwrap())
        .collect();
    let mut all = Vec::new();
    for table in tables {
        let mut rows = conn.prepare(&format!("SELECT * FROM \"{table}\"")).unwrap();
        let columns = rows.column_count();
        let start = all.len();
        all.extend(
            rows.query_map([], |row| {
                let values: rusqlite::Result<Vec<rusqlite::types::Value>> =
                    (0..columns).map(|column| row.get(column)).collect();
                Ok(format!("{table}: {:?}", values?))
            })
            .unwrap()
            .map(|row| row.unwrap()),
        );
        all[start..].sort();
    }
    all
}

#[test]
fn a_kill_at_any_moment_of_shrinking_leaves_every_row() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let (index, temp) = index_with_profile();
    index.give_person_records("model");
    // Contents large enough that rewriting them takes a while.
    for number in 0..600 {
        let mut model = record(&format!("model-{number}"));
        model.metadata["notes"] = "n".repeat(5_000).into();
        index.upsert(&model).unwrap();
    }
    bloat(&index, 60_000, false);
    let original = index.db_path().to_path_buf();
    drop(index);
    // An open gives every model its baseline; the children then add nothing.
    drop(ModelIndex::new(&original).unwrap());
    let expected = contents(&original);

    let shrink = |stop_after: Option<Duration>| {
        let copy = temp.path().join("copy.db");
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", copy.display()));
        }
        std::fs::copy(&original, &copy).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "index::model_index::space_tests::shrink_child"])
            .arg("--nocapture")
            .env(SHRINK_PATH, &copy)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
        assert!(output.any(|line| line.unwrap().ends_with("shrinking")));
        let started = Instant::now();
        match stop_after {
            Some(delay) => {
                std::thread::sleep(delay);
                let _ = child.kill();
                child.wait().unwrap();
            }
            None => assert!(child.wait().unwrap().success()),
        }
        let took = started.elapsed();
        assert_eq!(contents(&copy), expected, "stopped after {stop_after:?}");
        // Whatever was left behind, the next start finishes the job.
        let index = ModelIndex::new(&copy).unwrap();
        index.maintain_space(|| false).unwrap();
        drop(index);
        assert_eq!(contents(&copy), expected);
        let size = std::fs::metadata(&copy).unwrap().len();
        assert!(
            size < std::fs::metadata(&original).unwrap().len() / 2,
            "{size}"
        );
        took
    };

    let whole = shrink(None);
    for part in 0..10 {
        shrink(Some(whole * part / 10));
    }
}
