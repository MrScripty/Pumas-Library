use super::*;
use crate::model_library::hf::metadata::seed_test_detail_record;
use crate::model_library::types::RepoFileTree;
use std::collections::BTreeSet;
use std::path::PathBuf;

const COMMIT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn tree(repo: &str, cached_at: &str) -> serde_json::Value {
    serde_json::json!({
        "repo_id": repo,
        "lfs_files": [
            {"filename": "Tiny-Q4_K_M.gguf", "size": 24, "sha256": "c".repeat(64)},
        ],
        "regular_files": ["config.json"],
        "cached_at": cached_at,
        "last_modified": null,
        "cache_version": 2,
    })
}

struct Legacy {
    root: tempfile::TempDir,
}

impl Legacy {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("hf")).unwrap();
        Self { root }
    }
    fn dir(&self) -> PathBuf {
        self.root.path().join("hf")
    }
    fn write(&self, name: &str, content: &str) {
        std::fs::write(self.dir().join(name), content).unwrap();
    }
    fn store(&self) -> HfSearchCache {
        HfSearchCache::new(self.root.path().join("search.sqlite")).unwrap()
    }
    fn files(&self) -> BTreeSet<String> {
        std::fs::read_dir(self.dir())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }
}

#[tokio::test]
async fn earlier_files_become_records_once_and_what_cannot_be_read_stays() {
    let legacy = Legacy::new();
    let at = "2026-09-03T00:00:00+00:00";
    legacy.write(
        "hf_acme_tiny_files.json",
        &tree("acme/tiny", at).to_string(),
    );
    let mut pinned = tree("acme/tiny", at);
    pinned["seen_with"] = "token".into();
    legacy.write(
        &format!("hf_acme_tiny@{COMMIT}_files.json"),
        &pinned.to_string(),
    );
    // A detail file, as an earlier build wrote it.
    let client = HuggingFaceClient::new(legacy.root.path().join("seed")).unwrap();
    let key = seed_test_detail_record(&client, "acme/described").await;
    let detail = client.test_store().read_detail(&key).unwrap().unwrap();
    legacy.write(&format!("hf_{key}_metadata_v1.json"), &detail);
    // Left alone: unreadable, another repository's name, another version, and
    // files that are not cache records.
    legacy.write("hf_acme_broken_files.json", "{not json");
    legacy.write(
        "hf_acme_other_files.json",
        &tree("acme/wrong", at).to_string(),
    );
    let unknown = format!("hf_{}_metadata_v1.json", "e".repeat(64));
    legacy.write(&unknown, r#"{"version":999}"#);
    legacy.write("download-record.json", "{}");
    #[cfg(unix)]
    {
        let outside = legacy.root.path().join("outside");
        std::fs::write(&outside, tree("acme/linked", at).to_string()).unwrap();
        std::os::unix::fs::symlink(&outside, legacy.dir().join("hf_acme_linked_files.json"))
            .unwrap();
        nix::unistd::mkfifo(
            &legacy.dir().join("hf_acme_pipe_files.json"),
            nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
        )
        .unwrap();
    }

    let store = legacy.store();
    let done = import(&legacy.dir(), &store).unwrap();
    assert_eq!(done.records, 3);
    let left: BTreeSet<String> = [
        "hf_acme_broken_files.json",
        "hf_acme_other_files.json",
        &unknown,
        "download-record.json",
        #[cfg(unix)]
        "hf_acme_linked_files.json",
        #[cfg(unix)]
        "hf_acme_pipe_files.json",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(legacy.files(), left);
    assert_eq!(done.left, left.len() - 1);

    let main = store.read_tree("acme/tiny", "main").unwrap().unwrap();
    assert_eq!(main.seen_with, None);
    let kept: serde_json::Value = serde_json::from_str(&main.json).unwrap();
    assert_eq!(kept["cached_at"], at);
    assert_eq!(kept["lfs_files"], tree("acme/tiny", at)["lfs_files"]);
    let pinned = store.read_tree("acme/tiny", COMMIT).unwrap().unwrap();
    assert_eq!(pinned.seen_with, Some(HfSeenWith::Token));
    assert_eq!(store.read_detail(&key).unwrap().as_deref(), Some(&*detail));
    // The repositories join the catalog; a tree says formats, quants, size.
    let tiny = store.repo_row("acme/tiny").unwrap().unwrap();
    assert_eq!(tiny.learned_from, Some(LearnedFrom::Tree));
    assert_eq!(tiny.details.quants, ["Q4_K_M"]);
    assert_eq!(tiny.details.formats, ["gguf"]);
    assert_eq!(tiny.details.total_size_bytes, Some(24));
    let described = store.repo_row("acme/described").unwrap().unwrap();
    assert_eq!(described.details.kind, "text-generation");
    assert_eq!(described.learned_from, Some(LearnedFrom::Detail));

    // Again: nothing to do, nothing changes.
    let rows = store.bound_records().unwrap().len();
    assert_eq!(import(&legacy.dir(), &store).unwrap().records, 0);
    assert_eq!(store.bound_records().unwrap().len(), rows);
    assert_eq!(legacy.files(), left);
}

#[test]
fn a_newer_stored_record_is_kept_and_its_older_file_still_goes() {
    let legacy = Legacy::new();
    let store = legacy.store();
    let newer = "2026-10-01T00:00:00+00:00";
    legacy.write(
        "hf_acme_tiny_files.json",
        &tree("acme/tiny", newer).to_string(),
    );
    import(&legacy.dir(), &store).unwrap();
    // An earlier build, run again since, left an older copy.
    legacy.write(
        "hf_acme_tiny_files.json",
        &tree("acme/tiny", "2026-09-01T00:00:00+00:00").to_string(),
    );
    import(&legacy.dir(), &store).unwrap();
    let kept = store.read_tree("acme/tiny", "main").unwrap().unwrap();
    assert!(kept.json.contains(newer), "{}", kept.json);
    assert!(legacy.files().is_empty());
}

#[tokio::test]
async fn a_file_too_large_to_keep_is_not_read_and_the_import_ends_within_the_bound() {
    let legacy = Legacy::new();
    // Larger than any detail record; sparse, so it takes no space.
    let detail = format!("hf_{}_metadata_v1.json", "a".repeat(64));
    let huge = std::fs::File::create(legacy.dir().join(&detail)).unwrap();
    huge.set_len(metadata::DETAIL_RECORD_LIMIT as u64 + 1)
        .unwrap();
    for index in 0..40 {
        let repo = format!("acme/m{index}");
        legacy.write(
            &format!("hf_acme_m{index}_files.json"),
            &tree(&repo, &format!("2026-09-03T00:00:{index:02}+00:00")).to_string(),
        );
    }
    let store = std::sync::Arc::new(legacy.store());
    // Room for a few of them besides the empty database, which counts too.
    let bound = store.usage().unwrap().total() + 8 * 1024;
    store.set_max_size_bytes(bound).unwrap();
    let mut client = HuggingFaceClient::new(legacy.dir()).unwrap();
    client.set_search_cache(store.clone());
    client.store().await.unwrap();
    assert_eq!(legacy.files(), BTreeSet::from([detail]));
    assert!(store.usage().unwrap().total() <= bound);
    // The newest are what is kept.
    assert!(store.read_tree("acme/m39", "main").unwrap().is_some());
    assert!(store.read_tree("acme/m0", "main").unwrap().is_none());
}

#[cfg(unix)]
#[test]
fn files_that_cannot_be_deleted_do_not_keep_the_rest_out() {
    use std::os::unix::fs::PermissionsExt;
    let legacy = Legacy::new();
    let total = BATCH + 1;
    for index in 0..total {
        let repo = format!("acme/m{index}");
        legacy.write(
            &format!("hf_acme_m{index}_files.json"),
            &tree(&repo, "2026-09-03T00:00:00+00:00").to_string(),
        );
    }
    let allow = |mode| {
        std::fs::set_permissions(legacy.dir(), std::fs::Permissions::from_mode(mode)).unwrap();
    };
    allow(0o500);
    let store = legacy.store();
    let done = import(&legacy.dir(), &store);
    allow(0o700);
    assert_eq!(done.unwrap().records, total);
    for index in 0..total {
        let repo = format!("acme/m{index}");
        assert!(store.read_tree(&repo, "main").unwrap().is_some());
    }
}

#[test]
fn an_import_stopped_part_way_loses_nothing_and_the_next_run_finishes() {
    let legacy = Legacy::new();
    let total = 2 * BATCH + 7;
    let at = "2026-09-03T00:00:00+00:00";
    for index in 0..total {
        let repo = format!("acme/m{index}");
        legacy.write(
            &format!("hf_acme_m{index}_files.json"),
            &tree(&repo, at).to_string(),
        );
    }
    let trees = |store: &HfSearchCache| store.bound_records().unwrap().len() / 2;
    let store = legacy.store();
    import_batches(&legacy.dir(), &store, 1).unwrap();
    assert_eq!(trees(&store), BATCH);
    assert_eq!(legacy.files().len(), total - BATCH);
    // Stopped between the commit and the deletions: files whose records are
    // already stored.
    for index in 0..total {
        let repo = format!("acme/m{index}");
        if store.read_tree(&repo, "main").unwrap().is_some() {
            legacy.write(
                &format!("hf_acme_m{index}_files.json"),
                &tree(&repo, at).to_string(),
            );
        }
    }
    drop(store);
    let store = legacy.store();
    import(&legacy.dir(), &store).unwrap();
    assert_eq!(trees(&store), total);
    assert!(legacy.files().is_empty());
}

#[test]
fn a_file_rewritten_while_it_was_imported_stays_for_the_next_run() {
    let legacy = Legacy::new();
    let name = "hf_acme_tiny_files.json";
    let write = |at: &str| legacy.write(name, &tree("acme/tiny", at).to_string());
    write("2026-09-01T00:00:00+00:00");
    let root = crate::platform::capability_fs::open_directory(&legacy.dir()).unwrap();
    let old = read(&root, name, u64::MAX).unwrap();
    // Replaced by rename, as earlier builds write, with the same length.
    std::fs::remove_file(legacy.dir().join(name)).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    write("2026-10-01T00:00:00+00:00");
    assert!(!remove_if_unchanged(&root, name, &old.identity).unwrap());
    assert_eq!(legacy.files().len(), 1);
    let new = read(&root, name, u64::MAX).unwrap();
    assert!(remove_if_unchanged(&root, name, &new.identity).unwrap());
    assert!(!remove_if_unchanged(&root, name, &new.identity).unwrap());
}

/// A real cache, copied: `PUMAS_HF_CACHE_COPY` names a directory holding
/// `search.sqlite` and `hf/`. The test works on further copies in a temporary
/// directory. Run with `--ignored --nocapture`; it prints the figures.
#[test]
#[ignore = "needs a copied cache in PUMAS_HF_CACHE_COPY"]
fn a_copied_cache_migrates_whole_interrupted_and_again() {
    let source = PathBuf::from(std::env::var("PUMAS_HF_CACHE_COPY").unwrap());
    let legacy = Legacy::new();
    for entry in std::fs::read_dir(source.join("hf")).unwrap() {
        let entry = entry.unwrap();
        std::fs::copy(entry.path(), legacy.dir().join(entry.file_name())).unwrap();
    }
    let db = legacy.root.path().join("search.sqlite");
    std::fs::copy(source.join("search.sqlite"), &db).unwrap();
    let rows = |sql: &str| -> Vec<String> {
        rusqlite::Connection::open(&db)
            .unwrap()
            .prepare(sql)
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap()
    };
    // The newest row per search: earlier builds stored a search without a kind
    // again each time, and never read the older rows.
    let searches =
        "SELECT query_normalized || result_limit || result_repo_ids || MAX(searched_at) \
                    FROM search_cache \
                    GROUP BY query_normalized, kind, result_limit, result_offset ORDER BY 1";
    let repos = "SELECT repo_id || kind || quants || download_options || cached_at \
                 FROM repo_details ORDER BY repo_id";
    let (searches_before, repos_before) = (rows(searches), rows(repos));
    let files = legacy.files();
    let trees: Vec<(String, serde_json::Value, String)> = files
        .iter()
        .filter(|name| is_tree_name(name))
        .map(|name| {
            let text = std::fs::read_to_string(legacy.dir().join(name)).unwrap();
            let tree: RepoFileTree = serde_json::from_str(&text).unwrap();
            let revision = tree_revision(name, &tree.repo_id).unwrap();
            (revision, serde_json::to_value(&tree).unwrap(), tree.repo_id)
        })
        .collect();

    let started = std::time::Instant::now();
    let store = HfSearchCache::new(&db).unwrap();
    println!(
        "schema upgrade: {:?} for {} repositories and {} searches",
        started.elapsed(),
        repos_before.len(),
        searches_before.len()
    );
    // Stopped after two batches.
    import_batches(&legacy.dir(), &store, 2).unwrap();
    println!("interrupted with {} files left", legacy.files().len());
    drop(store);
    let store = HfSearchCache::new(&db).unwrap();
    let started = std::time::Instant::now();
    let done = import(&legacy.dir(), &store).unwrap();
    println!("resumed import: {:?}, {done:?}", started.elapsed());
    let started = std::time::Instant::now();
    assert_eq!(import(&legacy.dir(), &store).unwrap().records, 0);
    println!("second run: {:?}", started.elapsed());

    assert_eq!(rows(searches), searches_before);
    let repos_after: BTreeSet<String> = rows(repos).into_iter().collect();
    assert!(repos_before.iter().all(|row| repos_after.contains(row)));
    for (revision, tree, repo) in trees {
        let stored = store.read_tree(&repo, &revision).unwrap().unwrap();
        let stored: RepoFileTree = serde_json::from_str(&stored.json).unwrap();
        assert_eq!(
            serde_json::to_value(&stored).unwrap(),
            tree,
            "{repo}@{revision}"
        );
    }
    let left = legacy.files();
    println!(
        "{} files before, {} left; {} repositories known, {} records",
        files.len(),
        left.len(),
        repos_after.len(),
        store.bound_records().unwrap().len()
    );
    println!(
        "database {} bytes; counted {} bytes",
        std::fs::metadata(&db).unwrap().len(),
        store.usage().unwrap().total()
    );
    for (query, kind) in [
        ("qwen", None),
        ("qwen3-8b gguf", None),
        ("q", None),
        ("flux", Some("text-to-image")),
        ("no such model", None),
        ("", None),
    ] {
        let mut times: Vec<_> = (0..50)
            .map(|_| {
                let started = std::time::Instant::now();
                store.search_catalog(query, kind, 25, 0).unwrap();
                started.elapsed()
            })
            .collect();
        times.sort();
        let found = store
            .search_catalog(query, kind, usize::MAX, 0)
            .unwrap()
            .len();
        println!(
            "search {query:?} {kind:?}: median {:?}, slowest {:?}, {found} match",
            times[25], times[49]
        );
    }
}
