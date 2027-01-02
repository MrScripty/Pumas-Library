//! Binding an older copy to the commit that published its weights, after the
//! publisher replaced them.

use super::*;
use crate::model_library::{CompanionBackfillTarget, CompanionPlanOutcome, LocalWeight};
use serde_json::{json, Value};

const REPO: &str = "ibm-granite/granite-speech-4.1-2b-plus";
const NEWEST: &str = "e69efe37f97b6283c61f5a8dadda2b3eb67765d6";
const JUNE: &str = "1454e6e1e33845ca9280ff65f52cf1141ba6e6e2";
/// The first commit but two, with the first version of the weights.
const FIRST_WEIGHTS: &str = "a6b40326d8f7b2f4e62e3b14c91081f399391baa";

/// Serve a repository's commit list, newest first.
pub(super) fn publish_commits(hub: &Hub, repo: &str, commits: &[&str]) {
    let listed = commits
        .iter()
        .enumerate()
        .map(|(age, id)| json!({"id": id, "title": "commit", "date": format!("2026-{:02}-01T00:00:00.000Z", 12 - age % 12)}))
        .collect::<Vec<_>>();
    route_commits(hub, repo, commits[0], &json!(listed), commits.len());
}

fn route_commits(hub: &Hub, repo: &str, newest: &str, listed: &Value, total: usize) {
    let path = format!("/api/models/{repo}/commits/{newest}?limit=1000&p=0");
    hub.headers.lock().unwrap().insert(
        path.clone(),
        vec![("x-total-count".into(), total.to_string())],
    );
    hub.route(path, 200, listed.to_string());
    hub.route(
        format!("/api/models/{repo}/revision/main"),
        200,
        json!({"modelId": repo, "sha": newest}).to_string(),
    );
}

/// Serve the weights of one commit, each with the commit that introduced it.
pub(super) fn publish_weights(
    hub: &Hub,
    repo: &str,
    commit: &str,
    weights: &[(&str, &[u8], &str)],
) {
    let entries = weights
        .iter()
        .map(|(path, body, introduced)| {
            json!({
                "type": "file", "oid": "1".repeat(40), "size": body.len(), "path": path,
                "lfs": {"oid": sha256_hex(body), "size": body.len(), "pointerSize": 134},
                "lastCommit": {"id": introduced, "title": "commit", "date": "2026-01-01T00:00:00.000Z"},
            })
        })
        .collect::<Vec<_>>();
    hub.route(
        format!("/api/models/{repo}/paths-info/{commit}"),
        200,
        json!(entries).to_string(),
    );
}

fn history_requests(hub: &Hub) -> Vec<String> {
    hub.requests()
        .into_iter()
        .filter_map(|path| {
            let (_, rest) = path
                .split_once("/paths-info/")
                .or_else(|| path.split_once("/commits/"))?;
            Some(rest.to_string())
        })
        .collect()
}

/// The recorded answers of the Hub for the model of the issue.
async fn recorded_hub() -> (Hub, Value) {
    let recorded: Value =
        serde_json::from_str(include_str!("fixtures/granite_speech_history.json")).unwrap();
    let hub = Hub::start().await;
    route_commits(&hub, REPO, NEWEST, &recorded["commits"], 25);
    for (commit, files) in recorded["paths_info"].as_object().unwrap() {
        hub.route(
            format!("/api/models/{REPO}/paths-info/{commit}"),
            200,
            files.to_string(),
        );
    }
    for (commit, files) in recorded["trees"].as_object().unwrap() {
        hub.route(
            format!("/api/models/{REPO}/tree/{commit}?recursive=true"),
            200,
            files.to_string(),
        );
    }
    (hub, recorded)
}

/// A copy of the weights at `commit`, without `processor_config.json`.
fn copy_of(recorded: &Value, commit: &str) -> CompanionBackfillTarget {
    let files = recorded["trees"][commit].as_array().unwrap();
    CompanionBackfillTarget {
        repo_id: REPO.into(),
        recorded_revision: None,
        whole_repository: true,
        weights: files
            .iter()
            .filter(|file| file["lfs"].is_object())
            .map(|file| LocalWeight {
                path: file["path"].as_str().unwrap().into(),
                size: file["size"].as_u64().unwrap(),
                sha256: Some(file["lfs"]["oid"].as_str().unwrap().into()),
            })
            .collect(),
        model_dir: PathBuf::from("/nonexistent"),
        present: files
            .iter()
            .map(|file| file["path"].as_str().unwrap().to_string())
            .filter(|path| path != "processor_config.json")
            .collect(),
    }
}

#[tokio::test]
async fn an_older_copy_binds_to_the_newest_commit_with_its_weights() {
    let (hub, recorded) = recorded_hub().await;
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.base.clone())).await;
    let client = api.primary().hf_client.clone().unwrap();

    let CompanionPlanOutcome::Ready(plan) = client
        .plan_companion_backfill(&copy_of(&recorded, JUNE))
        .await
        .unwrap()
    else {
        panic!("the June copy must be planned");
    };
    assert_eq!(plan.revision.as_str(), JUNE);
    assert_eq!(plan.binding, CompanionRevisionBinding::MatchedWeightDigest);
    let files = plan
        .files
        .iter()
        .map(|file| (file.path.as_str(), file.size))
        .collect::<Vec<_>>();
    // 415 bytes in June; the newest commit has another one of 529.
    assert_eq!(files, [("processor_config.json", 415)]);
    assert_eq!(
        history_requests(&hub),
        [
            format!("{NEWEST}?limit=1000&p=0"),
            NEWEST.into(),
            JUNE.into()
        ]
    );

    // Three versions of the first shard have one size and differ in SHA-256.
    // The 12 commits that left the weights alone are skipped.
    hub.clear_requests();
    let CompanionPlanOutcome::Ready(plan) = client
        .plan_companion_backfill(&copy_of(&recorded, FIRST_WEIGHTS))
        .await
        .unwrap()
    else {
        panic!("the first copy must be planned");
    };
    assert_eq!(plan.revision.as_str(), FIRST_WEIGHTS);
    assert_eq!(history_requests(&hub).len(), 5);
}

#[tokio::test]
async fn weights_no_commit_publishes_say_how_far_pumas_looked() {
    let (hub, recorded) = recorded_hub().await;
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.base.clone())).await;
    let client = api.primary().hf_client.clone().unwrap();
    let mut target = copy_of(&recorded, JUNE);
    // Every size is right, and two of the three digests.
    target.weights[0].sha256 = Some("0".repeat(64));

    let CompanionPlanOutcome::Skipped {
        reason, message, ..
    } = client.plan_companion_backfill(&target).await.unwrap()
    else {
        panic!("weights that no commit publishes must not be bound");
    };
    assert_eq!(reason, CompanionBackfillReason::RevisionUnbound);
    assert!(
        message.contains("whole history")
            && message.contains("25 commits, back to 8c4367e714 of 2026-04-16"),
        "{message}"
    );
    assert!(history_requests(&hub).len() <= 7);
}

#[tokio::test]
async fn the_search_through_the_history_is_bounded() {
    let hub = Hub::start().await;
    standard_repo(&hub, "acme/model", LATEST);
    // The publisher renamed the weights long ago: no commit says since when.
    hub.publish(
        "acme/model",
        LATEST,
        &[],
        &[("renamed.safetensors", WEIGHTS)],
    );
    let commits = std::iter::once(LATEST.to_string())
        .chain((1..200).map(|index| format!("{index:040x}")))
        .collect::<Vec<_>>();
    let commits = commits.iter().map(String::as_str).collect::<Vec<_>>();
    publish_commits(&hub, "acme/model", &commits);
    for commit in &commits {
        publish_weights(&hub, "acme/model", commit, &[]);
    }
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.base.clone())).await;
    install_model(
        &api,
        "llm/acme/old",
        Some("acme/model"),
        None,
        Some(sha256_hex(WEIGHTS)),
    )
    .await;

    let report = api
        .backfill_model_companion_files("llm/acme/old", true)
        .await
        .unwrap();
    let model = &report.models[0];
    assert_eq!(model.reason, Some(CompanionBackfillReason::RevisionUnbound));
    let message = model.message.as_deref().unwrap();
    assert!(
        message.contains("stopped after 50 requests") && message.contains("49 of 200 commits"),
        "{message}"
    );
    assert_eq!(history_requests(&hub).len(), 50);
}

/// The Hub lists commits in pages. Weights replaced on the second page rule out
/// all of the first one with a single look.
#[tokio::test]
async fn a_long_stretch_of_unrelated_commits_is_skipped_across_pages() {
    let hub = Hub::start().await;
    let id = |index: usize| format!("{index:040x}");
    let pages = [
        vec![LATEST.to_string(), id(1), id(2), id(3)],
        vec![id(4), COMMIT.to_string(), id(6)],
    ];
    for (page, commits) in pages.iter().enumerate() {
        let path = format!("/api/models/acme/model/commits/{LATEST}?limit=1000&p={page}");
        hub.headers
            .lock()
            .unwrap()
            .insert(path.clone(), vec![("x-total-count".into(), "7".into())]);
        let listed = commits
            .iter()
            .map(|id| json!({"id": id, "title": "commit", "date": "2026-01-01T00:00:00.000Z"}))
            .collect::<Vec<_>>();
        hub.route(path, 200, json!(listed).to_string());
    }
    hub.route(
        "/api/models/acme/model/revision/main",
        200,
        json!({"modelId": "acme/model", "sha": LATEST}).to_string(),
    );
    let replaced: &[u8] = b"retrained";
    hub.publish(
        "acme/model",
        LATEST,
        &[],
        &[("model.safetensors", replaced)],
    );
    hub.publish("acme/model", COMMIT, &[], &[("model.safetensors", WEIGHTS)]);
    for commit in [LATEST, &id(4)] {
        publish_weights(
            &hub,
            "acme/model",
            commit,
            &[("model.safetensors", replaced, &id(4))],
        );
    }
    publish_weights(
        &hub,
        "acme/model",
        COMMIT,
        &[("model.safetensors", WEIGHTS, &id(6))],
    );
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.base.clone())).await;
    let client = api.primary().hf_client.clone().unwrap();
    let target = CompanionBackfillTarget {
        repo_id: "acme/model".into(),
        recorded_revision: None,
        whole_repository: true,
        weights: vec![LocalWeight {
            path: "model.safetensors".into(),
            size: WEIGHTS.len() as u64,
            sha256: Some(sha256_hex(WEIGHTS)),
        }],
        model_dir: PathBuf::from("/nonexistent"),
        present: std::iter::once("model.safetensors".to_string()).collect(),
    };

    let CompanionPlanOutcome::Ready(plan) = client.plan_companion_backfill(&target).await.unwrap()
    else {
        panic!("the commit on the second page must be found");
    };
    assert_eq!(plan.revision.as_str(), COMMIT);
    assert_eq!(
        history_requests(&hub),
        [
            format!("{LATEST}?limit=1000&p=0"),
            LATEST.into(),
            format!("{LATEST}?limit=1000&p=1"),
            id(4),
            COMMIT.into(),
        ]
    );
}

#[tokio::test]
async fn a_rate_limit_ends_the_search_and_can_be_retried() {
    let hub = Hub::start().await;
    hub.publish(
        "acme/model",
        LATEST,
        &[],
        &[("model.safetensors", b"retrained")],
    );
    publish_commits(&hub, "acme/model", &[LATEST, COMMIT]);
    hub.refuse(
        format!("/api/models/acme/model/paths-info/{LATEST}"),
        429,
        &[("ratelimit", r#""api";r=0;t=33"#)],
    );
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.base.clone())).await;
    install_model(
        &api,
        "llm/acme/old",
        Some("acme/model"),
        None,
        Some(sha256_hex(WEIGHTS)),
    )
    .await;
    let report = api
        .backfill_model_companion_files("llm/acme/old", true)
        .await
        .unwrap();
    assert_eq!(
        (report.models[0].outcome, report.models[0].reason),
        (
            CompanionBackfillOutcome::Failed,
            Some(CompanionBackfillReason::HubUnavailable)
        )
    );
}

/// A copy of two shards of which only the larger one's digest is recorded.
/// A later commit replaced the smaller one with a file of the same size.
#[tokio::test]
async fn a_shard_without_a_recorded_digest_is_read_before_it_counts_as_matching() {
    const MIDDLE: &str = "456789abcdef0123456789abcdef0123456789ab";
    const SMALL: &[u8] = b"small shard, v1";
    const SMALL_REPLACED: &[u8] = b"small shard, v2";
    let hub = Hub::start().await;
    let weights =
        |small: &'static [u8]| [("model.safetensors", WEIGHTS), ("small.safetensors", small)];
    hub.publish(
        "acme/model",
        LATEST,
        &[("LICENSE", b"License of the replaced shard\n")],
        &weights(SMALL_REPLACED),
    );
    hub.publish(
        "acme/model",
        MIDDLE,
        &[("LICENSE", b"Apache License 2.0\n")],
        &weights(SMALL),
    );
    publish_commits(&hub, "acme/model", &[LATEST, MIDDLE, COMMIT]);
    publish_weights(
        &hub,
        "acme/model",
        LATEST,
        &[
            ("model.safetensors", WEIGHTS, COMMIT),
            ("small.safetensors", SMALL_REPLACED, LATEST),
        ],
    );
    publish_weights(
        &hub,
        "acme/model",
        MIDDLE,
        &[
            ("model.safetensors", WEIGHTS, COMMIT),
            ("small.safetensors", SMALL, COMMIT),
        ],
    );
    let root = tempfile::TempDir::new().unwrap();
    let api = recovery_api_fixture(root.path(), Some(hub.base.clone())).await;
    let model_dir = install_model(
        &api,
        "llm/acme/old",
        Some("acme/model"),
        None,
        Some(sha256_hex(WEIGHTS)),
    )
    .await;
    std::fs::write(model_dir.join("small.safetensors"), SMALL).unwrap();
    edit_document(&model_dir, |document| {
        document.insert(
            "selected_artifact_files".into(),
            json!(["config.json", "model.safetensors", "small.safetensors"]),
        );
    });

    let report = api
        .backfill_model_companion_files("llm/acme/old", false)
        .await
        .unwrap();
    let model = &report.models[0];
    assert_eq!(
        model.outcome,
        CompanionBackfillOutcome::Fetched,
        "{model:?}"
    );
    assert_eq!(model.revision.as_deref(), Some(MIDDLE));
    assert_eq!(
        std::fs::read(model_dir.join("LICENSE")).unwrap(),
        b"Apache License 2.0\n"
    );
    // The matched commit is recorded with the file, as a recorded one is.
    let license = &read_document(&model_dir)["license_artifact"]["source_url"];
    assert_eq!(
        license.as_str(),
        Some(format!("https://huggingface.co/acme/model/blob/{MIDDLE}/LICENSE").as_str())
    );
}
