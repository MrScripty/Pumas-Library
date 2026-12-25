use super::*;
use rusqlite::Connection;
use std::path::PathBuf;

fn model(repo: &str, kind: &str, downloads: u64) -> HuggingFaceModel {
    let tree = crate::model_library::types::RepoFileTree {
        repo_id: repo.into(),
        lfs_files: Vec::new(),
        regular_files: vec!["m-Q4_K_M.gguf".into()],
        regular_file_details: None,
        cached_at: String::new(),
        last_modified: None,
        cache_version: 2,
    };
    HuggingFaceModel {
        kind: kind.into(),
        downloads: Some(downloads),
        ..crate::model_library::HuggingFaceClient::model_from_tree(&tree)
    }
}

struct Catalog {
    _root: tempfile::TempDir,
    db: PathBuf,
}

impl Catalog {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let db = root.path().join("search.sqlite");
        Self { _root: root, db }
    }
    fn open(&self) -> HfSearchCache {
        HfSearchCache::new(&self.db).unwrap()
    }
    fn sql(&self, sql: &str) {
        Connection::open(&self.db)
            .unwrap()
            .execute_batch(sql)
            .unwrap();
    }
}

fn found(store: &HfSearchCache, query: &str, kind: Option<&str>) -> Vec<String> {
    store
        .search_catalog(query, kind, 100, 0)
        .unwrap()
        .into_iter()
        .map(|row| row.details.repo_id)
        .collect()
}

/// `repo_details` and its indexes as v0.9.0 creates them.
const V0_9: &str = "
    CREATE TABLE search_cache (query_normalized TEXT NOT NULL, kind TEXT,
        result_limit INTEGER NOT NULL, result_offset INTEGER NOT NULL,
        result_repo_ids TEXT NOT NULL, searched_at TEXT NOT NULL, seen_with TEXT,
        PRIMARY KEY (query_normalized, kind, result_limit, result_offset));
    CREATE TABLE repo_details (repo_id TEXT PRIMARY KEY, last_modified TEXT, name TEXT NOT NULL,
        developer TEXT NOT NULL, kind TEXT NOT NULL, formats TEXT NOT NULL, quants TEXT NOT NULL,
        download_options TEXT, url TEXT NOT NULL, downloads INTEGER, total_size_bytes INTEGER,
        cached_at TEXT NOT NULL, last_accessed TEXT NOT NULL, data_size_bytes INTEGER NOT NULL);
    CREATE INDEX idx_repo_last_accessed ON repo_details(last_accessed);
    CREATE INDEX idx_repo_last_modified ON repo_details(last_modified);
    CREATE TABLE cache_config (key TEXT PRIMARY KEY, value TEXT NOT NULL);
    INSERT INTO cache_config VALUES ('download_option_extraction_version', '2');
    INSERT INTO search_cache VALUES
        ('qwen', NULL, 25, 0, '[\"acme/qwen\"]', '2026-10-01T00:00:00+00:00', 'token');";

fn older_row(repo: &str) -> String {
    format!(
        "INSERT OR REPLACE INTO repo_details (repo_id, last_modified, name, developer, kind, \
         formats, quants, download_options, url, downloads, total_size_bytes, cached_at, \
         last_accessed, data_size_bytes) VALUES ('{repo}', NULL, 'n', 'd', 'text-generation', \
         '[\"gguf\"]', '[\"Q4_K_M\"]', '[]', 'u', 7, 8, '2026-10-01T00:00:00+00:00', \
         '2026-10-01T00:00:00+00:00', 0);"
    )
}

#[test]
fn an_earlier_store_upgrades_whole_and_an_earlier_build_can_still_write_to_it() {
    let catalog = Catalog::new();
    catalog.sql(V0_9);
    catalog.sql(&older_row("acme/qwen"));
    let store = catalog.open();
    assert_eq!(found(&store, "qwen", None), ["acme/qwen"]);
    let row = store.repo_row("acme/qwen").unwrap().unwrap();
    assert_eq!(row.details.downloads, Some(7));
    assert_eq!(row.details.total_size_bytes, Some(8));
    let search = store.cached_search("qwen", None, 25, 0).unwrap().unwrap();
    assert_eq!(search.models.len(), 1);
    assert_eq!(search.seen_with, Some(HfSeenWith::Token));
    drop(store);
    // The earlier build replaces that row and adds one; opened again, the
    // index covers both.
    catalog.sql(&(older_row("acme/qwen") + &older_row("acme/llama")));
    let store = catalog.open();
    assert_eq!(found(&store, "qwen", None), ["acme/qwen"]);
    assert_eq!(found(&store, "llama", None), ["acme/llama"]);
    assert_eq!(found(&store, "", None).len(), 2);
}

#[test]
fn an_upgrade_stopped_part_way_leaves_the_earlier_store_and_runs_again() {
    let catalog = Catalog::new();
    catalog.sql(V0_9);
    catalog.sql(&older_row("acme/qwen"));
    {
        let mut conn = Connection::open(&catalog.db).unwrap();
        let tx = conn.transaction().unwrap();
        tx.execute_batch("ALTER TABLE repo_details ADD COLUMN seen_with TEXT")
            .unwrap();
        upgrade(&tx).unwrap();
        // Not committed: the process ended here.
    }
    let tables = |sql: &str| -> i64 {
        Connection::open(&catalog.db)
            .unwrap()
            .query_row(sql, [], |row| row.get(0))
            .unwrap()
    };
    assert_eq!(
        tables("SELECT COUNT(*) FROM sqlite_master WHERE name LIKE 'repo_catalog%'"),
        0
    );
    assert_eq!(tables("SELECT COUNT(*) FROM repo_details"), 1);
    assert_eq!(found(&catalog.open(), "qwen", None), ["acme/qwen"]);
}

#[test]
fn a_search_matches_every_word_and_ranks_names_then_downloads() {
    let catalog = Catalog::new();
    let store = catalog.open();
    for (repo, kind, downloads) in [
        ("acme/qwen3-8b", "text-generation", 5),
        ("acme/Qwen3-VL-8B", "image-text-to-text", 900),
        ("big/qwen3-8b-chat", "text-generation", 50),
        ("other/llama", "text-generation", 9000),
        ("o/x1", "text-generation", 1),
    ] {
        store
            .cache_repo_details(&model(repo, kind, downloads))
            .unwrap();
    }
    // As typed first, then all words in the name, each by downloads.
    assert_eq!(
        found(&store, "qwen3-8b", None),
        ["big/qwen3-8b-chat", "acme/qwen3-8b", "acme/Qwen3-VL-8B"]
    );
    assert_eq!(
        found(&store, "QWEN3 8b", Some("text-generation")),
        ["big/qwen3-8b-chat", "acme/qwen3-8b"]
    );
    // Quants and formats are searched too; names come first.
    assert_eq!(found(&store, "llama q4_k_m gguf", None), ["other/llama"]);
    // Two letters, below the index's reach.
    assert_eq!(found(&store, "x1", None), ["o/x1"]);
    assert_eq!(found(&store, "vl", None), ["acme/Qwen3-VL-8B"]);
    assert_eq!(found(&store, "", None)[0], "other/llama");
    assert_eq!(found(&store, "8b", None).len(), 3);
    assert!(found(&store, "qwen nothing", None).is_empty());
    // Text that means something to the index or to SQL is only text.
    for query in [
        "\"",
        "qwen\" OR \"llama",
        "a* NOT b",
        "%_%",
        "'; --",
        "NEAR(",
    ] {
        found(&store, query, None);
    }
    assert!(found(&store, "---", None).is_empty());
}

#[test]
fn the_index_follows_changes_evictions_and_compaction() {
    let catalog = Catalog::new();
    let store = catalog.open();
    for repo in ["acme/first", "acme/second", "acme/third"] {
        store
            .cache_repo_details(&model(repo, "text-generation", 1))
            .unwrap();
    }
    let mut changed = model("acme/second", "text-to-image", 2);
    changed.quants = vec!["Q8_0".into()];
    store.cache_repo_details(&changed).unwrap();
    assert_eq!(found(&store, "q8_0", None), ["acme/second"]);
    let first = store
        .bound_records()
        .unwrap()
        .into_iter()
        .map(|record| record.key)
        .find(|key| {
            matches!(key, crate::model_library::hf_cache::StoreKey::Repo { repo_id, .. }
                if repo_id == "acme/first")
        })
        .unwrap();
    assert_eq!(store.remove_bound_records(&[first]).unwrap(), 1);
    assert!(found(&store, "first", None).is_empty());
    // Compaction renumbers implicit row ids; the index must still agree.
    store.compact().unwrap();
    assert_eq!(found(&store, "third", None), ["acme/third"]);
    assert_eq!(
        found(&store, "second", Some("text-to-image")),
        ["acme/second"]
    );
}

#[test]
fn a_write_that_learned_less_keeps_what_is_known() {
    let catalog = Catalog::new();
    let store = catalog.open();
    let mut listed = model("acme/m", "text-generation", 1);
    listed.release_date = Some("2026-10-01T00:00:00Z".into());
    listed.license = Some("mit".into());
    listed.model_card = Some(HashMap::from([("license".into(), "mit".into())]));
    let options = [DownloadOption {
        quant: "Q4_K_M".into(),
        size_bytes: Some(4),
        file_group: None,
        companion_size_bytes: None,
        library_model_ids: None,
    }];
    let facts = RepoFacts {
        tags: vec!["license:mit".into()],
        visibility: "gated".into(),
        revision: Some("a".repeat(40)),
    };
    let write = |model: &HuggingFaceModel, facts, options, learned_from| {
        store
            .put_repo(&RepoWrite {
                model,
                download_options: options,
                seen_with: Some(HfSeenWith::Anonymous),
                facts,
                learned_from,
                observed_at: Some(Utc::now()),
            })
            .unwrap();
        store.repo_row("acme/m").unwrap().unwrap()
    };
    write(&listed, Some(&facts), Some(&options), LearnedFrom::Search);
    // A lookup says nothing about files: unchanged since, they stay.
    let row = write(&listed, Some(&facts), None, LearnedFrom::Detail);
    assert_eq!(row.details.download_options, options);
    // A write from this library's own data adds no facts and removes none.
    let mut bare = listed.clone();
    bare.license = None;
    bare.model_card = None;
    let row = write(&bare, None, Some(&options), LearnedFrom::Search);
    assert!(row.describes_model());
    assert_eq!(row.visibility.as_deref(), Some("gated"));
    assert_eq!(row.tags, ["license:mit"]);
    // Changed upstream: files and card known before are out of date.
    bare.release_date = Some("2026-11-01T00:00:00Z".into());
    let row = write(&bare, None, None, LearnedFrom::Search);
    assert!(row.details.download_options.is_empty() && !row.describes_model());
}

#[test]
fn a_row_stays_token_seen_while_the_tokens_files_are_on_it() {
    let catalog = Catalog::new();
    let store = catalog.open();
    let listed = model("acme/m", "text-generation", 1);
    let options = [DownloadOption {
        quant: "Q4_K_M".into(),
        size_bytes: Some(4),
        file_group: None,
        companion_size_bytes: None,
        library_model_ids: None,
    }];
    let facts = RepoFacts::default();
    let write = |options, seen_with, learned_from| {
        store
            .put_repo(&RepoWrite {
                model: &listed,
                download_options: options,
                seen_with: Some(seen_with),
                facts: Some(&facts),
                learned_from,
                observed_at: Some(Utc::now()),
            })
            .unwrap();
        let row = store.repo_row("acme/m").unwrap().unwrap();
        (row.details.seen_with, row.learned_from)
    };
    let (token, anonymous) = (HfSeenWith::Token, HfSeenWith::Anonymous);
    let searched = Some(LearnedFrom::Search);
    assert_eq!(
        write(Some(&options), token, LearnedFrom::Search),
        (Some(token), searched)
    );
    // An anonymous lookup keeps the files the token listed, so the tag too.
    assert_eq!(
        write(None, anonymous, LearnedFrom::Detail),
        (Some(token), searched)
    );
    // An anonymous search that replaces them replaces the tag.
    assert_eq!(
        write(Some(&[]), anonymous, LearnedFrom::Search),
        (Some(anonymous), searched)
    );
    // A lookup with the token then leaves the row to anonymous lookups.
    assert_eq!(
        write(None, token, LearnedFrom::Detail),
        (Some(anonymous), searched)
    );
}
