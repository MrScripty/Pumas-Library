//! Test the public live/cache result and the retained records: they have no
//! limit of their own (they share the HF cache size bound).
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

fn seed(client: &HuggingFaceClient, observation: &Observation) -> Stored {
    let record = stored(client, &observation.url, HfSeenWith::Anonymous);
    record.put(observation);
    record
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
    assert!(seeded.iter().all(Stored::exists));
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
async fn replacing_a_record_keeps_one_and_an_active_cooldown_target_is_protected() {
    let root = tempfile::tempdir().unwrap();
    let client = HuggingFaceClient::new(root.path()).unwrap();
    let mut old = observation(&client, "acme/aaa", 30);
    let record = seed(&client, &old);
    let publish = |record: &Stored, observation: &Observation| {
        let text = admission::encode(&record.key, observation).unwrap();
        record
            .store()
            .store_detail(&record.key, &text, None, |stored| {
                admission::may_replace(&record.key, stored)
            })
    };
    old.etag = None;
    publish(&record, &old).unwrap();
    assert_eq!(record.read(), serde_json::to_string(&old).unwrap());
    assert_eq!(client.model_detail_cache_usage().await.unwrap().0, 1);
    let mut active = observation(&client, "acme/active", 100);
    active.blocked_until = Some(Utc::now() + chrono::TimeDelta::minutes(5));
    let protected = seed(&client, &active);
    let before = protected.read();
    let replacement = observation(&client, "acme/active", 0);
    assert!(publish(&protected, &replacement).is_err());
    assert_eq!(protected.read(), before);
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
        let record = fixture.record(&client, "acme/model");
        record.put(&old);
        if fault == "json" {
            record.write("owned corrupt record");
        }
        let before = record.read();
        assert_eq!(
            client.get_model_info("acme/model").await.unwrap().downloads,
            Some(2),
            "{fault}"
        );
        assert_eq!(record.read(), before, "{fault}");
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
    assert!(fixture.record(&client, "acme/new").exists());
    // The other files, and the store.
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
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 4098);
    assert_eq!(
        std::fs::read(root.path().join("foreign-0")).unwrap(),
        b"unchanged"
    );
}

#[tokio::test]
async fn concurrent_public_misses_are_all_stored() {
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
    assert!(fixture.record(&client, "acme/one").exists());
    assert!(fixture.record(&client, "acme/two").exists());
}

#[tokio::test]
async fn a_canceled_writer_still_settles_its_record() {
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
    writer.abort();
    assert!(writer.await.unwrap_err().is_cancelled());
    assert_eq!(client.model_detail_cache_usage().await.unwrap().0, 0);
    gate.release();
    tokio::time::timeout(Duration::from_secs(3), async {
        while client.model_detail_cache_usage().await.unwrap().0 == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let record = fixture.record(&client, "acme/one").read();
    assert_eq!(
        client.model_detail_cache_usage().await.unwrap(),
        (1, record.len() as u64)
    );
    assert_eq!(fixture.count(), 1);
}
