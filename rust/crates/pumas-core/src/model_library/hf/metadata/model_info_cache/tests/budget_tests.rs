//! Test the public live/cache result and the retained files: detail records
//! have no limit of their own (they share the HF cache size bound).
use super::super::budget;
use super::*;
use chrono::Timelike;

fn observation(client: &HuggingFaceClient, repo: &str, age: i64) -> Observation {
    Observation {
        version: 1,
        url: format!("{}/models/{repo}", client.api_base_url()),
        body: Some(RawValue::from_string(body(repo, 'a', 1)).unwrap()),
        etag: Some("\"owned\"".into()),
        last_modified: None,
        validated_at: Some(
            Utc::now().with_nanosecond(0).unwrap() - chrono::TimeDelta::seconds(age),
        ),
        ttl_seconds: REPO_CACHE_TTL_SECS,
        blocked_until: None,
        seen_with: None,
    }
}

fn seed(client: &HuggingFaceClient, observation: &Observation) -> PathBuf {
    let path = cache_path(client, &observation.url);
    atomic_write_json(&path, observation, false).unwrap();
    path
}

#[tokio::test]
async fn detail_records_have_no_count_limit_of_their_own_and_reopen() {
    let fixture = Fixture::new(vec![("200 OK", "", body("acme/new", 'b', 2))]).await;
    let root = tempfile::tempdir().unwrap();
    let client = fixture.client(root.path()).await;
    let mut seeded = Vec::new();
    // More than the former 256-record limit.
    for index in 0..300 {
        seeded.push(seed(
            &client,
            &observation(&client, &format!("acme/seed{index}"), 1000 - index as i64),
        ));
    }
    let foreign = root.path().join("hf_acme_model_files.json");
    std::fs::write(&foreign, b"owned foreign tree sentinel").unwrap();
    assert_eq!(
        client
            .get_model_info_cached("acme/new")
            .await
            .unwrap()
            .downloads,
        Some(2)
    );
    assert!(seeded.iter().all(|path| path.exists()));
    assert_eq!(
        std::fs::read(&foreign).unwrap(),
        b"owned foreign tree sentinel"
    );
    let (records, bytes) = client.model_detail_cache_usage().await.unwrap();
    assert_eq!(records, 301);
    drop(client);
    let reopened = fixture.client(root.path()).await;
    assert_eq!(
        reopened
            .get_model_info_cached("acme/new")
            .await
            .unwrap()
            .downloads,
        Some(2)
    );
    assert_eq!(fixture.count(), 1);
    assert_eq!(
        reopened.model_detail_cache_usage().await.unwrap(),
        (records, bytes)
    );
}

#[tokio::test]
async fn replacing_a_record_keeps_one_file_and_an_active_cooldown_target_is_protected() {
    let root = tempfile::tempdir().unwrap();
    let client = HuggingFaceClient::new(root.path()).unwrap();
    let mut record = observation(&client, "acme/aaa", 30);
    let path = seed(&client, &record);
    record.etag = None;
    budget::publish(&path, &record).unwrap();
    assert_eq!(
        std::fs::read(&path).unwrap(),
        serde_json::to_vec_pretty(&record).unwrap()
    );
    assert_eq!(client.model_detail_cache_usage().await.unwrap().0, 1);
    let mut active = observation(&client, "acme/active", 100);
    active.blocked_until = Some(Utc::now() + chrono::TimeDelta::minutes(5));
    let active_path = seed(&client, &active);
    let before = std::fs::read(&active_path).unwrap();
    let replacement = observation(&client, "acme/active", 0);
    assert!(budget::publish(&active_path, &replacement).is_err());
    assert_eq!(std::fs::read(&active_path).unwrap(), before);
}

#[tokio::test]
async fn successful_live_lookup_preserves_an_inadmissible_existing_target() {
    for fault in [
        "json",
        "version",
        "etag",
        "last-modified",
        "last-modified-size",
        "future",
        "body-size",
        "source",
    ] {
        let fixture = Fixture::new(vec![("200 OK", "", body("acme/model", 'b', 2))]).await;
        let root = tempfile::tempdir().unwrap();
        let client = fixture.client(root.path()).await;
        let mut old = observation(&client, "acme/model", 60);
        match fault {
            "version" => old.version = 2,
            "etag" => old.etag = Some("invalid-unquoted-validator".into()),
            "last-modified" => old.last_modified = Some("invalid-date".into()),
            "last-modified-size" => {
                old.last_modified = Some(format!(
                    "Wed, 01 Jan 2025 00:00:00 +0000{}",
                    " ".repeat(1100)
                ))
            }
            "future" => old.validated_at = Some(Utc::now() + chrono::TimeDelta::days(1)),
            "body-size" => {
                old.body = Some(
                    RawValue::from_string(format!(
                        "{{\"modelId\":\"acme/model\",\"owned_padding\":\"{}\"}}",
                        "x".repeat(BODY_LIMIT)
                    ))
                    .unwrap(),
                )
            }
            "source" => old.url = "https://other.invalid/models/acme/model".into(),
            _ => {}
        }
        let path = fixture.path(&client, "acme/model");
        atomic_write_json(&path, &old, false).unwrap();
        if fault == "json" {
            std::fs::write(&path, b"owned corrupt record").unwrap();
        }
        let before = std::fs::read(&path).unwrap();
        assert_eq!(
            client.get_model_info("acme/model").await.unwrap().downloads,
            Some(2),
            "{fault}"
        );
        assert_eq!(std::fs::read(path).unwrap(), before, "{fault}");
        assert_eq!(fixture.count(), 1);
    }
}

#[tokio::test]
async fn many_other_files_neither_block_persistence_nor_are_touched() {
    let fixture = Fixture::new(vec![("200 OK", "", body("acme/new", 'a', 1))]).await;
    let root = tempfile::tempdir().unwrap();
    let client = fixture.client(root.path()).await;
    for index in 0..4097 {
        std::fs::write(root.path().join(format!("foreign-{index}")), b"x").unwrap();
    }
    assert_eq!(client.model_detail_cache_usage().await.unwrap().0, 0);
    assert_eq!(
        client
            .get_model_info_cached("acme/new")
            .await
            .unwrap()
            .downloads,
        Some(1)
    );
    assert!(fixture.path(&client, "acme/new").exists());
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 4098);
}

#[tokio::test]
async fn no_store_invalidates_the_exact_known_target_among_many_other_files() {
    let fixture = Fixture::new(vec![(
        "200 OK",
        "Cache-Control: no-store\r\n",
        body("acme/model", 'b', 2),
    )])
    .await;
    let root = tempfile::tempdir().unwrap();
    let client = fixture.client(root.path()).await;
    let target = seed(&client, &observation(&client, "acme/model", 100));
    for index in 0..4097 {
        std::fs::write(root.path().join(format!("foreign-{index}")), b"unchanged").unwrap();
    }
    assert_eq!(client.model_detail_cache_usage().await.unwrap().0, 1);
    assert_eq!(
        client.get_model_info("acme/model").await.unwrap().downloads,
        Some(2)
    );
    assert!(!target.exists());
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 4097);
    assert_eq!(
        std::fs::read(root.path().join("foreign-0")).unwrap(),
        b"unchanged"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn nonregular_namespace_members_never_block_or_touch_external_targets() {
    for kind in ["symlink", "fifo", "directory"] {
        let fixture = Fixture::new(vec![("200 OK", "", body("acme/new", 'a', 1))]).await;
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let external = outside.path().join("owned-sentinel");
        std::fs::write(&external, b"external unchanged").unwrap();
        let client = fixture.client(root.path()).await;
        let path = cache_path(&client, &observation(&client, "acme/nonregular", 0).url);
        match kind {
            "symlink" => std::os::unix::fs::symlink(&external, &path).unwrap(),
            "fifo" => nix::unistd::mkfifo(
                &path,
                nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
            )
            .unwrap(),
            _ => std::fs::create_dir(&path).unwrap(),
        }
        assert!(
            tokio::time::timeout(Duration::from_secs(3), client.model_detail_cache_usage())
                .await
                .unwrap()
                .is_err()
        );
        assert_eq!(
            client
                .get_model_info_cached("acme/new")
                .await
                .unwrap()
                .downloads,
            Some(1)
        );
        assert!(std::fs::symlink_metadata(&path).is_ok());
        assert_eq!(std::fs::read(external).unwrap(), b"external unchanged");
        // Publishing checks only its own target; the bound skips the entry.
        assert!(fixture.path(&client, "acme/new").exists());
    }
}

#[tokio::test]
async fn concurrent_public_misses_share_the_directory_budget() {
    let fixture = Fixture::new(vec![
        ("200 OK", "", body("acme/one", 'a', 1)),
        ("200 OK", "", body("acme/two", 'b', 2)),
    ])
    .await;
    let root = tempfile::tempdir().unwrap();
    let client = Arc::new(fixture.client(root.path()).await);
    for index in 0..255 {
        seed(
            &client,
            &observation(&client, &format!("acme/seed{index}"), 1000 - index as i64),
        );
    }
    // Deterministic request order, overlapping owned persistence via an actual effect gate.
    let gate = client.hold_metadata_fixture_effect("acme/one");
    let first = {
        let client = client.clone();
        tokio::spawn(async move { client.get_model_info_cached("acme/one").await })
    };
    tokio::time::timeout(Duration::from_secs(3), gate.entered())
        .await
        .unwrap();
    let second = {
        let client = client.clone();
        tokio::spawn(async move { client.get_model_info_cached("acme/two").await })
    };
    tokio::time::timeout(Duration::from_secs(3), async {
        while fixture.count() < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    gate.release();
    assert!(tokio::time::timeout(Duration::from_secs(3), first)
        .await
        .unwrap()
        .unwrap()
        .is_ok());
    assert!(tokio::time::timeout(Duration::from_secs(3), second)
        .await
        .unwrap()
        .unwrap()
        .is_ok());
    assert_eq!(client.model_detail_cache_usage().await.unwrap().0, 257);
    assert!(fixture.path(&client, "acme/one").exists());
    assert!(fixture.path(&client, "acme/two").exists());
}

#[tokio::test]
async fn canceled_writer_retains_directory_admission_until_actual_effect_settles() {
    let fixture = Fixture::new(vec![("200 OK", "", body("acme/one", 'a', 1))]).await;
    let root = tempfile::tempdir().unwrap();
    let client = Arc::new(fixture.client(root.path()).await);
    let gate = client.hold_metadata_fixture_effect("acme/one");
    let writer = {
        let client = client.clone();
        tokio::spawn(async move { client.get_model_info_cached("acme/one").await })
    };
    tokio::time::timeout(Duration::from_secs(3), gate.entered())
        .await
        .unwrap();
    let mut inventory = {
        let client = client.clone();
        tokio::spawn(async move { client.model_detail_cache_usage().await })
    };
    writer.abort();
    assert!(writer.await.unwrap_err().is_cancelled());
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut inventory)
            .await
            .is_err()
    );
    assert!(!fixture.path(&client, "acme/one").exists());
    gate.release();
    let usage = tokio::time::timeout(Duration::from_secs(3), inventory)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(usage.0, 1);
    assert_eq!(
        usage.1,
        std::fs::metadata(fixture.path(&client, "acme/one"))
            .unwrap()
            .len()
    );
    assert_eq!(fixture.count(), 1);
}
