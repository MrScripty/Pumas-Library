#![allow(clippy::await_holding_lock)]

use pumas_library::intent::{
    AcquisitionPolicy, ArtifactRequirement, EnsureModelOutcome, EnsureModelRequest,
    GetEnsureStatusOutcome, ListModelDeclarationsOutcome, ModelDeclaration, ModelRequirement,
    ModelSelector, ObservedModelState, ReleaseModelOutcome,
};
use pumas_library::models::{DeleteModelResponse, PumasModelRef};
use pumas_library::PumasApi;
use std::path::Path;
use std::time::{Duration, Instant};
use tempfile::TempDir;

use crate::support::RegistryOverride;

fn registry_guard(root: &Path) -> RegistryOverride {
    RegistryOverride::set(root.join("registry.db"))
}

async fn open(root: &Path) -> PumasApi {
    PumasApi::builder(root)
        .auto_create_dirs(true)
        .with_hf_client(false)
        .with_process_manager(false)
        .build()
        .await
        .unwrap()
}

fn request(consumer: &str, model_id: &str) -> EnsureModelRequest {
    EnsureModelRequest {
        consumer_key: consumer.to_owned(),
        requirement: ModelRequirement {
            selector: ModelSelector::LocalModel {
                model_ref: PumasModelRef {
                    model_id: model_id.to_owned(),
                    ..Default::default()
                },
            },
            artifact: ArtifactRequirement::default(),
            acquisition_policy: AcquisitionPolicy::LocalOnly,
        },
    }
}

async fn ensure(api: &PumasApi, request: &EnsureModelRequest) -> ModelDeclaration {
    match api.intent().ensure_model(request).await.unwrap() {
        EnsureModelOutcome::Accepted { declaration, .. } => declaration,
        other => panic!("expected durable acceptance: {other:?}"),
    }
}

/// A library model with its metadata, as an earlier import left it.
fn write_adopted_model(dir: &Path, model_id: &str) {
    std::fs::create_dir_all(dir).unwrap();
    let weights = dir.join("weights.gguf");
    std::fs::write(&weights, b"retained artifact").unwrap();
    std::fs::write(
        dir.join("metadata.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "model_id": model_id,
            "family": "intent",
            "model_type": "llm",
            "official_name": "retained",
            "cleaned_name": "retained",
            "entry_path": weights.display().to_string(),
            "storage_kind": "library_owned",
            "files": [{"name": "weights.gguf"}]
        }))
        .unwrap(),
    )
    .unwrap();
}

/// The administrator's delete, made again while the library is busy: work that
/// starts with the owner (the pass over retained intents, the file watcher) may
/// hold the library root for a moment, and a delete that meets it is refused. A
/// root that stays held still fails the test.
async fn delete_when_free(
    api: &PumasApi,
    model_id: &str,
) -> pumas_library::Result<DeleteModelResponse> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match api.delete_model_with_cascade(model_id).await {
            Err(pumas_library::PumasError::DownloadRootBusy) if Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            answer => return answer,
        }
    }
}

/// A delete refused because a consumer still retains the model, not for any
/// other reason.
fn assert_retained<T: std::fmt::Debug>(result: pumas_library::Result<T>) {
    match result {
        Err(pumas_library::PumasError::Validation { message, .. })
            if message.contains("retained by local intent") => {}
        other => panic!("expected the retention refusal: {other:?}"),
    }
}

#[tokio::test]
async fn duplicate_ensure_and_orderly_restart_preserve_identity_without_claiming_availability() {
    let root = TempDir::new().unwrap();
    let _registry = registry_guard(root.path());
    let api = open(root.path()).await;
    let req = request("consumer-a", "llm/intent/missing");
    let first = ensure(&api, &req).await;
    let duplicate = ensure(&api, &req).await;
    assert_eq!(first.reference, duplicate.reference);
    let status = api
        .intent()
        .get_ensure_status(&first.reference)
        .await
        .unwrap();
    assert!(
        matches!(
            status,
            GetEnsureStatusOutcome::Found {
                state: ObservedModelState::Missing { .. },
                ..
            }
        ),
        "{status:?}"
    );
    api.shutdown_instance().await.unwrap();
    drop(api);
    let reopened = open(root.path()).await;
    let status = reopened
        .intent()
        .get_ensure_status(&first.reference)
        .await
        .unwrap();
    let GetEnsureStatusOutcome::Found { declaration, state } = status else {
        panic!("lost durable declaration")
    };
    assert_eq!(declaration.reference, first.reference);
    assert!(!matches!(state, ObservedModelState::Available { .. }));
    reopened.shutdown_instance().await.unwrap();
}

#[tokio::test]
async fn two_consumers_retain_files_until_both_release_and_administrator_deletes() {
    let root = TempDir::new().unwrap();
    let _registry = registry_guard(root.path());
    // An adopted model is in the library before the owner starts. A folder
    // without metadata is adopted in place by background work (the startup
    // orphan scan, or the file watcher when it appears later), which is not
    // what this test is about.
    let model_id = "llm/intent/retained";
    let dir = root.path().join("shared-resources/models").join(model_id);
    write_adopted_model(&dir, model_id);
    let api = open(root.path()).await;
    let first = ensure(&api, &request("consumer-a", model_id)).await;
    let second = ensure(&api, &request("consumer-b", model_id)).await;
    assert_ne!(
        first.reference.declaration_id,
        second.reference.declaration_id
    );
    assert_retained(delete_when_free(&api, model_id).await);
    assert!(dir.join("weights.gguf").is_file());
    assert!(matches!(
        api.intent().release_model(&first.reference).await.unwrap(),
        ReleaseModelOutcome::Released { .. }
    ));
    assert_retained(delete_when_free(&api, model_id).await);
    assert!(matches!(
        api.intent().release_model(&second.reference).await.unwrap(),
        ReleaseModelOutcome::Released { .. }
    ));
    assert!(
        dir.join("weights.gguf").is_file(),
        "release must never delete bytes"
    );
    delete_when_free(&api, model_id).await.unwrap();
    assert!(!dir.exists());
    api.shutdown_intent().await.unwrap();
}

#[tokio::test]
async fn old_generation_and_wrong_consumer_cannot_release_after_orderly_restart() {
    let root = TempDir::new().unwrap();
    let _registry = registry_guard(root.path());
    let api = open(root.path()).await;
    let req = request("consumer-a", "llm/intent/generation");
    let first = ensure(&api, &req).await;
    let mut wrong = first.reference.clone();
    wrong.consumer_key = "consumer-b".to_owned();
    assert!(matches!(
        api.intent().release_model(&wrong).await.unwrap(),
        ReleaseModelOutcome::Conflict { .. }
    ));
    api.intent().release_model(&first.reference).await.unwrap();
    assert!(matches!(
        api.intent().release_model(&first.reference).await.unwrap(),
        ReleaseModelOutcome::AlreadyAbsent { .. }
    ));
    api.shutdown_instance().await.unwrap();
    drop(api);
    let api = open(root.path()).await;
    let replacement = ensure(&api, &req).await;
    assert_eq!(
        first.reference.declaration_id,
        replacement.reference.declaration_id
    );
    assert_ne!(first.reference.generation, replacement.reference.generation);
    let mut wrong_replacement = replacement.reference.clone();
    wrong_replacement.consumer_key = "consumer-b".to_owned();
    assert!(matches!(
        api.intent()
            .release_model(&wrong_replacement)
            .await
            .unwrap(),
        ReleaseModelOutcome::Conflict { .. }
    ));
    assert!(matches!(
        api.intent().release_model(&first.reference).await.unwrap(),
        ReleaseModelOutcome::Conflict { .. }
    ));
    assert!(matches!(
        api.intent()
            .get_ensure_status(&first.reference)
            .await
            .unwrap(),
        GetEnsureStatusOutcome::Conflict
    ));
    assert!(matches!(
        api.intent()
            .get_ensure_status(&replacement.reference)
            .await
            .unwrap(),
        GetEnsureStatusOutcome::Found { .. }
    ));
    api.shutdown_instance().await.unwrap();
}

#[tokio::test]
async fn unavailable_upstream_is_durable_but_invalid_request_is_not() {
    let root = TempDir::new().unwrap();
    let _registry = registry_guard(root.path());
    let api = open(root.path()).await;
    let invalid = request("invalid consumer", "llm/intent/invalid");
    assert!(matches!(
        api.intent().ensure_model(&invalid).await.unwrap(),
        EnsureModelOutcome::InvalidRequirement { .. }
    ));
    let mut req = request("consumer-a", "llm/intent/upstream");
    req.requirement.selector = ModelSelector::UpstreamRepository {
        repository_id: "example/weights".into(),
        revision: None,
    };
    req.requirement.acquisition_policy = AcquisitionPolicy::AllowUpstream;
    let declaration = ensure(&api, &req).await;
    assert!(declaration.resolved_requirement.is_none());
    let status = api
        .intent()
        .get_ensure_status(&declaration.reference)
        .await
        .unwrap();
    assert!(
        matches!(
            status,
            GetEnsureStatusOutcome::Found {
                state: ObservedModelState::Unavailable { .. },
                ..
            }
        ),
        "{status:?}"
    );
    let ListModelDeclarationsOutcome::Declarations { declarations } =
        api.intent().list_declarations().await.unwrap()
    else {
        panic!("unexpected declaration list outcome")
    };
    assert_eq!(declarations.len(), 1);
    api.shutdown_intent().await.unwrap();
}

#[tokio::test]
async fn shutdown_closes_mutations_and_remains_repeatable() {
    let root = TempDir::new().unwrap();
    let _registry = registry_guard(root.path());
    let api = open(root.path()).await;
    let declaration = ensure(&api, &request("consumer-a", "llm/intent/shutdown")).await;
    api.shutdown_intent().await.unwrap();
    api.shutdown_intent().await.unwrap();
    assert!(api
        .intent()
        .ensure_model(&request("consumer-b", "llm/intent/closed"))
        .await
        .is_err());
    assert!(api
        .intent()
        .release_model(&declaration.reference)
        .await
        .is_err());
    assert!(matches!(
        api.intent()
            .get_ensure_status(&declaration.reference)
            .await
            .unwrap(),
        GetEnsureStatusOutcome::Found { .. }
    ));
}
