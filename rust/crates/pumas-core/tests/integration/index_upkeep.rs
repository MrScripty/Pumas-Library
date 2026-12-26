//! A started instance gives the empty space of its index back to the disk.
use pumas_library::{registry::LibraryRegistry, PumasApi};
use std::{path::Path, time::Duration};

async fn start(root: &Path) -> PumasApi {
    PumasApi::builder(root)
        .with_registry(LibraryRegistry::open_at(&root.join("registry.db")).unwrap())
        .auto_create_dirs(true)
        .with_hf_client(false)
        .with_process_manager(false)
        .build()
        .await
        .unwrap()
}

/// What releases before 0.10 left: one row per scan, each only a new time.
fn add_history(index: &Path) {
    let conn = rusqlite::Connection::open(index).unwrap();
    conn.execute_batch(
        "PRAGMA foreign_keys = OFF;
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 60000)
         INSERT INTO dependency_binding_history
           (binding_id, model_id, actor, action, old_value_json, new_value_json)
         SELECT 'binding', 'model', 'model-runtime-autobind', 'binding_updated',
                printf('{\"attached_at\":\"%0400d\"}', i), printf('{\"n\":%d}', i) FROM n;",
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_started_instance_shrinks_its_index_and_shutdown_waits_for_it() {
    let root = tempfile::TempDir::new().unwrap();
    let index = root.path().join("shared-resources/models/models.db");
    let api = start(root.path()).await;
    api.shutdown_instance().await.unwrap();
    drop(api);
    add_history(&index);
    let size = || std::fs::metadata(&index).unwrap().len();
    let bloated = size();
    assert!(bloated > 20 * 1024 * 1024, "{bloated}");

    // The shrink that this start began is still under way or done; either way
    // nothing of it is left when the shutdown returns.
    let api = start(root.path()).await;
    api.shutdown_instance().await.unwrap();
    drop(api);

    let api = start(root.path()).await;
    for _ in 0..1_200 {
        if size() < 2 * 1024 * 1024 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(size() < 2 * 1024 * 1024, "{}", size());
    api.shutdown_instance().await.unwrap();
    let conn = rusqlite::Connection::open(&index).unwrap();
    let left: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM dependency_binding_history",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(left, 1);
}
