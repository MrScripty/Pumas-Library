use super::selection::{download_request, select_artifact, SelectedUpstreamArtifact};
use super::types::*;
use crate::index::BoundUpstream;
use crate::model_library::artifact_identity::DownloadRevision;
use crate::model_library::{HuggingFaceClient, ModelLibrary, SelectedArtifactIdentity};
use crate::models::{DownloadStatus, PackageArtifactKind, PumasModelRef};
use crate::{PumasApi, PumasError, Result};
use std::sync::Arc;

/// Select and plan a requirement's artifact. The format is the one the
/// downloaded artifact has; a plan for several files does not carry it.
pub(crate) async fn prepare_intent_upstream_download(
    library: Arc<ModelLibrary>,
    client: Arc<HuggingFaceClient>,
    requirement: &ModelRequirement,
) -> Result<
    std::result::Result<
        (crate::api::PreparedIntentDownload, PackageArtifactKind),
        ObservedModelState,
    >,
> {
    let (selected, revision) =
        match select_intent_upstream_artifact(client.clone(), requirement).await? {
            Ok(selected) => selected,
            Err(observed) => return Ok(Err(observed)),
        };
    let format = selected.kind;
    Ok(
        prepare_selected_intent_download(library, client, selected, revision)
            .await?
            .map(|prepared| (prepared, format)),
    )
}

async fn select_intent_upstream_artifact(
    client: Arc<HuggingFaceClient>,
    requirement: &ModelRequirement,
) -> Result<std::result::Result<(SelectedUpstreamArtifact, DownloadRevision), ObservedModelState>> {
    let ModelSelector::UpstreamRepository {
        repository_id,
        revision: selector,
    } = &requirement.selector
    else {
        return Ok(Err(ObservedModelState::Unsupported {
            diagnostics: vec![diagnostic(
                IntentDiagnosticCode::UpstreamAcquisitionUnavailable,
                "selector",
                "upstream acquisition requires an upstream repository selector",
            )],
        }));
    };
    let repository_id = repository_id.clone();
    let selector = selector.clone();
    let artifact = requirement.artifact.clone();
    let invocation_client = client.clone();
    let selected_invocation = client
        .run_download_invocation(move |context| async move {
            let result = async {
                let resolve_client = invocation_client.clone();
                let resolve_repo = repository_id.clone();
                let revision = context
                    .run_fallible_async_named(
                        "resolve intent download revision",
                        move || async move {
                            observe_upstream_result(
                                resolve_client
                                    .resolve_download_revision(&resolve_repo, selector.as_deref())
                                    .await,
                            )
                        },
                    )
                    .await
                    .map_err(|error| {
                        tracing::warn!(%error, "intent revision resolution owner failed");
                        unavailable(
                            IntentDiagnosticCode::UpstreamResolutionFailed,
                            "selector.revision",
                            "immutable upstream revision resolution was interrupted",
                        )
                    })?
                    .and_then(|observed| observed)
                    .map_err(|error| {
                        tracing::warn!(%error, "intent revision resolution failed");
                        unavailable(
                            IntentDiagnosticCode::UpstreamResolutionFailed,
                            "selector.revision",
                            "failed to resolve an immutable upstream revision",
                        )
                    })?;
                let tree_client = invocation_client.clone();
                let tree_repo = repository_id.clone();
                let tree_revision = revision.clone();
                let tree = context
                    .run_fallible_async_named(
                        "inspect pinned intent repository",
                        move || async move {
                            observe_upstream_result(
                                tree_client
                                    .get_repo_files_at_revision(&tree_repo, &tree_revision)
                                    .await,
                            )
                        },
                    )
                    .await
                    .map_err(|error| {
                        tracing::warn!(%error, "intent repository inspection owner failed");
                        unavailable(
                            IntentDiagnosticCode::UpstreamResolutionFailed,
                            "selector.repository_id",
                            "pinned upstream repository inspection was interrupted",
                        )
                    })?
                    .and_then(|observed| observed)
                    .map_err(|error| {
                        tracing::warn!(%error, "intent repository inspection failed");
                        unavailable(
                            IntentDiagnosticCode::UpstreamResolutionFailed,
                            "selector.repository_id",
                            "failed to inspect the pinned upstream repository",
                        )
                    })?;
                let selected = select_artifact(&repository_id, &artifact, &tree, &revision)
                    .map_err(|observed| *observed)?;
                Ok((selected, revision))
            }
            .await;
            Ok(result)
        })
        .await;
    let selected = match observe_upstream_result(selected_invocation)? {
        Ok(selected) => selected,
        Err(error) => return Ok(Err(classify_admission_error(error))),
    };
    Ok(selected)
}

async fn prepare_selected_intent_download(
    library: Arc<ModelLibrary>,
    client: Arc<HuggingFaceClient>,
    selected: SelectedUpstreamArtifact,
    revision: DownloadRevision,
) -> Result<std::result::Result<crate::api::PreparedIntentDownload, ObservedModelState>> {
    let expected_id = selected.identity.artifact_id.clone();
    let expected_files = (
        selected.request.filename.clone(),
        selected.request.filenames.clone(),
    );
    let expected_repository = selected.request.repo_id.clone();
    let expected_revision = revision.as_str().to_string();
    let prepared = match observe_upstream_result(
        PumasApi::prepare_hf_download_owned_at_revision(
            library,
            client,
            &selected.request,
            revision,
        )
        .await,
    )? {
        Ok(prepared) => prepared,
        Err(error) => return Ok(Err(classify_admission_error(error))),
    };
    if prepared.repository_id() != expected_repository
        || prepared.revision() != expected_revision
        || prepared.selected_artifact_id() != expected_id
        || prepared.selected_files() != (expected_files.0.as_deref(), expected_files.1.as_deref())
    {
        return Err(PumasError::Validation {
            field: "intent.prepared_download".to_string(),
            message: "canonical download planning changed the selected immutable artifact"
                .to_string(),
        });
    }
    Ok(Ok(prepared))
}

pub(crate) async fn prepare_bound_intent_download(
    library: Arc<ModelLibrary>,
    client: Arc<HuggingFaceClient>,
    bound: BoundUpstream<'_>,
) -> Result<std::result::Result<crate::api::PreparedIntentDownload, ObservedModelState>> {
    let BoundUpstream {
        model_ref: expected_model_ref,
        repository_id,
        commit,
        files,
        format,
    } = bound;
    let revision = DownloadRevision::from_commit(commit)?;
    if repository_id.split_once('/').is_none() {
        return Ok(Err(ObservedModelState::InvalidRequirement {
            diagnostics: vec![diagnostic(
                IntentDiagnosticCode::InvalidRepositoryId,
                "declaration.bound_target.repository_id",
                "durable bound target repository identity is invalid",
            )],
        }));
    }
    let request = download_request(repository_id, format, files);
    let expected_identity =
        SelectedArtifactIdentity::from_download_request_at_revision(&request, None, &revision);
    if expected_model_ref.revision.as_deref() != Some(revision.as_str())
        || expected_model_ref.selected_artifact_id.as_deref()
            != Some(expected_identity.artifact_id.as_str())
        || expected_model_ref.selected_artifact_path.is_some()
    {
        return Ok(Err(ObservedModelState::InvalidRequirement {
            diagnostics: vec![diagnostic(
                IntentDiagnosticCode::ContradictoryArtifactIdentity,
                "declaration.bound_target",
                "durable bound target contradicts its immutable artifact identity",
            )],
        }));
    }
    // The replay keeps the category its bound model ID was recorded under,
    // even where classification evidence has since improved (for example a
    // GGUF decision head now read before download).
    let recorded_category = expected_model_ref
        .model_id
        .split('/')
        .next()
        .filter(|category| !category.is_empty())
        .map(str::to_owned);
    let prepared = match observe_upstream_result(
        PumasApi::prepare_hf_download_owned_keeping_category(
            library,
            client,
            &request,
            revision,
            recorded_category,
        )
        .await,
    )? {
        Ok(prepared) => prepared,
        Err(error) => return Ok(Err(classify_admission_error(error))),
    };
    if prepared.repository_id() != repository_id
        || prepared.revision() != commit
        || prepared.selected_files() != (request.filename.as_deref(), request.filenames.as_deref())
        || prepared.selected_artifact_id() != expected_identity.artifact_id
        || prepared.model_ref().model_id != expected_model_ref.model_id
    {
        return Ok(Err(ObservedModelState::Blocked {
            resolved_requirement: None,
            diagnostics: vec![diagnostic(
                IntentDiagnosticCode::AcquisitionBlocked,
                "declaration.bound_target",
                "pinned replay plan does not match its durable bound target",
            )],
        }));
    }
    Ok(Ok(prepared))
}

pub(crate) async fn acquire_upstream(
    library: Arc<ModelLibrary>,
    client: Arc<HuggingFaceClient>,
    resolver: &super::resolver::IntentResolver,
    requirement: &ModelRequirement,
    admit_if_absent: bool,
) -> Result<Option<ObservedModelState>> {
    let (selected, revision) =
        match select_intent_upstream_artifact(client.clone(), requirement).await? {
            Ok(selected) => selected,
            Err(observed) => return Ok(Some(observed)),
        };
    let pinned_selection = pinned_upstream_requirement(&selected, &revision, requirement);
    let local = resolver.resolve_local(&pinned_selection).await?;
    if matches!(local, ObservedModelState::Available { .. }) {
        return Ok(Some(local));
    }
    let selected_artifact_id = selected.identity.artifact_id.clone();
    let selected_repository = selected.request.repo_id.clone();
    let selected_revision = revision.as_str().to_string();
    let owner_snapshot = client.intent_download_snapshot().await;
    let matching = owner_snapshot
        .downloads
        .into_iter()
        .filter(|item| {
            item.repo_id == selected_repository
                && item.model_ref.as_ref().is_some_and(|actual| {
                    actual.revision.as_deref() == Some(selected_revision.as_str())
                        && actual.selected_artifact_id.as_deref()
                            == Some(selected_artifact_id.as_str())
                })
        })
        .collect::<Vec<_>>();
    match matching.len() {
        1 => {
            let observation = matching.into_iter().next().unwrap();
            return match project_download(observation, &requirement.artifact) {
                Some(observed) => Ok(Some(observed)),
                None => resolver.resolve_local(&pinned_selection).await.map(Some),
            };
        }
        0 => {}
        _ => {
            return Ok(Some(unavailable(
                IntentDiagnosticCode::DownloadCustodyUnavailable,
                "acquisition",
                "multiple owned downloads claim the same resolved requirement",
            )))
        }
    }
    if owner_snapshot.owner_closed {
        return Ok(Some(ObservedModelState::Blocked {
            resolved_requirement: None,
            diagnostics: vec![diagnostic(
                IntentDiagnosticCode::AcquisitionBlocked,
                "acquisition",
                "download ownership is closed",
            )],
        }));
    }
    if !admit_if_absent
        || !matches!(
            local,
            ObservedModelState::Missing { .. } | ObservedModelState::Unsatisfied { .. }
        )
    {
        return Ok(Some(local));
    }
    let prepared =
        match prepare_selected_intent_download(library.clone(), client.clone(), selected, revision)
            .await?
        {
            Ok(prepared) => prepared,
            Err(observed) => return Ok(Some(observed)),
        };
    let expected = prepared.model_ref().clone();
    let pinned_requirement = resolved_requirement(expected.clone(), &requirement.artifact);
    let owner_snapshot = client.intent_download_snapshot().await;
    let matching = owner_snapshot
        .downloads
        .into_iter()
        .filter(|item| {
            item.repo_id == prepared.repository_id()
                && item
                    .model_ref
                    .as_ref()
                    .is_some_and(|actual| model_ref_matches(&expected, actual))
        })
        .collect::<Vec<_>>();
    match matching.len() {
        1 => {
            let observation = matching.into_iter().next().unwrap();
            return match project_download(observation, &requirement.artifact) {
                Some(observed) => Ok(Some(observed)),
                None => resolver.resolve_local(&pinned_requirement).await.map(Some),
            };
        }
        0 => {}
        _ => {
            return Ok(Some(unavailable(
                IntentDiagnosticCode::DownloadCustodyUnavailable,
                "acquisition",
                "multiple owned downloads claim the same resolved requirement",
            )))
        }
    }
    if owner_snapshot.owner_closed {
        return Ok(Some(ObservedModelState::Blocked {
            resolved_requirement: Some(pinned_requirement),
            diagnostics: vec![diagnostic(
                IntentDiagnosticCode::AcquisitionBlocked,
                "acquisition",
                "download ownership is closed",
            )],
        }));
    }
    let local = resolver.resolve_local(&pinned_requirement).await?;
    if !matches!(
        local,
        ObservedModelState::Missing { .. } | ObservedModelState::Unsatisfied { .. }
    ) {
        return Ok(Some(local));
    }
    let download_id = match PumasApi::start_prepared_hf_download_owned(
        library,
        client.clone(),
        prepared,
        Some(&expected),
    )
    .await
    {
        Ok(download_id) => download_id,
        Err(error) => return Ok(Some(classify_admission_error(error))),
    };
    let snapshot = client.intent_download_snapshot().await;
    let Some(observation) = snapshot
        .downloads
        .into_iter()
        .find(|item| item.download_id == download_id)
    else {
        return Ok(Some(unavailable(
            IntentDiagnosticCode::DownloadCustodyUnavailable,
            "acquisition",
            "managed acquisition was admitted but its owned state is not observable",
        )));
    };
    match project_download(observation, &requirement.artifact) {
        Some(observed) => Ok(Some(observed)),
        None => resolver.resolve_local(&pinned_requirement).await.map(Some),
    }
}

// Expected upstream refusals are observed results. Filesystem/cache publication
// failures must still reach the task owner as failed effects; panics are retained
// by run_fallible_async_named independently of this result classification.
fn observe_upstream_result<T>(observed: Result<T>) -> Result<Result<T>> {
    match observed {
        Ok(value) => Ok(Ok(value)),
        Err(
            error @ (crate::PumasError::Network { .. }
            | crate::PumasError::DownloadLifecycleClosed
            | crate::PumasError::Timeout(_)
            | crate::PumasError::RateLimited { .. }
            | crate::PumasError::CircuitBreakerOpen { .. }
            | crate::PumasError::Validation { .. }
            | crate::PumasError::Json { .. }),
        ) => Ok(Err(error)),
        Err(error) => Err(error),
    }
}

pub(crate) async fn observe_acquisition(
    client: &HuggingFaceClient,
    requirement: &ModelRequirement,
) -> Result<Option<ObservedModelState>> {
    let ModelSelector::LocalModel { model_ref } = &requirement.selector else {
        return Ok(None);
    };
    let snapshot = client.intent_download_snapshot().await;
    let matching = snapshot
        .downloads
        .into_iter()
        .filter(|item| {
            item.model_ref.as_ref().is_some_and(|actual| {
                model_ref_matches(model_ref, actual)
                    && requirement
                        .artifact
                        .selected_artifact_id
                        .as_deref()
                        .is_none_or(|required| {
                            actual.selected_artifact_id.as_deref() == Some(required)
                        })
            })
        })
        .collect::<Vec<_>>();
    match matching.len() {
        0 => Ok(None),
        1 => Ok(project_download(
            matching.into_iter().next().unwrap(),
            &requirement.artifact,
        )),
        _ => Ok(Some(ObservedModelState::Unavailable {
            diagnostics: vec![diagnostic(
                IntentDiagnosticCode::DownloadCustodyUnavailable,
                "acquisition",
                "multiple owned downloads claim the same resolved requirement",
            )],
        })),
    }
}

fn model_ref_matches(required: &PumasModelRef, actual: &PumasModelRef) -> bool {
    required.model_id == actual.model_id
        && required
            .revision
            .as_deref()
            .is_none_or(|value| actual.revision.as_deref() == Some(value))
        && required
            .selected_artifact_id
            .as_deref()
            .is_none_or(|value| actual.selected_artifact_id.as_deref() == Some(value))
        && required
            .selected_artifact_path
            .as_deref()
            .is_none_or(|value| actual.selected_artifact_path.as_deref() == Some(value))
}

fn project_download(
    observation: crate::model_library::IntentDownloadObservation,
    artifact: &ArtifactRequirement,
) -> Option<ObservedModelState> {
    let resolved_requirement = observation
        .model_ref
        .map(|model_ref| resolved_requirement(model_ref, artifact));
    let progress = ModelAcquisitionProgress {
        stage: if observation.blocked {
            AcquisitionStage::Paused
        } else {
            match observation.status {
                DownloadStatus::Queued => AcquisitionStage::Queued,
                DownloadStatus::Downloading | DownloadStatus::Pausing => {
                    AcquisitionStage::Transferring
                }
                DownloadStatus::Paused => AcquisitionStage::Paused,
                DownloadStatus::Completed => AcquisitionStage::Verifying,
                DownloadStatus::Cancelling | DownloadStatus::Cancelled | DownloadStatus::Error => {
                    AcquisitionStage::Paused
                }
            }
        },
        downloaded_bytes: Some(observation.downloaded_bytes),
        total_bytes: observation.total_bytes,
        retry_attempt: None,
        retry_limit: None,
    };
    let hint = Some(AcquisitionHint {
        download_id: observation.download_id,
    });
    let Some(resolved_requirement) = resolved_requirement else {
        return Some(unavailable(
            IntentDiagnosticCode::DownloadCustodyUnavailable,
            "acquisition",
            "owned download state does not expose a stable resolved model identity",
        ));
    };
    if observation.blocked {
        return Some(ObservedModelState::Blocked {
            resolved_requirement: Some(resolved_requirement),
            diagnostics: vec![diagnostic(
                IntentDiagnosticCode::AcquisitionBlocked,
                "acquisition",
                "managed acquisition custody requires explicit lifecycle recovery",
            )],
        });
    }
    match observation.status {
        DownloadStatus::Queued | DownloadStatus::Downloading | DownloadStatus::Pausing => {
            Some(ObservedModelState::Acquiring {
                resolved_requirement,
                download_hint: hint,
                progress: Some(progress),
            })
        }
        DownloadStatus::Paused | DownloadStatus::Cancelling => Some(ObservedModelState::Blocked {
            resolved_requirement: Some(resolved_requirement),
            diagnostics: vec![diagnostic(
                IntentDiagnosticCode::AcquisitionBlocked,
                "acquisition",
                "managed acquisition requires lifecycle recovery or resume",
            )],
        }),
        DownloadStatus::Error | DownloadStatus::Cancelled => Some(failed(
            IntentDiagnosticCode::AcquisitionFailed,
            "acquisition",
            "managed acquisition failed",
            Some(resolved_requirement),
        )),
        // Completion is an acquisition observation, not an availability proof.
        // Resolve current indexed package facts through the local contract.
        DownloadStatus::Completed => None,
    }
}

fn resolved_requirement(
    model_ref: PumasModelRef,
    artifact: &ArtifactRequirement,
) -> ModelRequirement {
    let mut artifact = artifact.clone();
    artifact.selected_artifact_id = model_ref.selected_artifact_id.clone();
    ModelRequirement {
        artifact,
        selector: ModelSelector::LocalModel { model_ref },
        acquisition_policy: AcquisitionPolicy::LocalOnly,
    }
}

fn pinned_upstream_requirement(
    selected: &SelectedUpstreamArtifact,
    revision: &DownloadRevision,
    original: &ModelRequirement,
) -> ModelRequirement {
    let mut artifact = original.artifact.clone();
    artifact.selected_artifact_id = Some(selected.identity.artifact_id.clone());
    ModelRequirement {
        selector: ModelSelector::UpstreamRepository {
            repository_id: selected.request.repo_id.clone(),
            revision: Some(revision.as_str().to_string()),
        },
        artifact,
        acquisition_policy: AcquisitionPolicy::LocalOnly,
    }
}

fn unavailable(code: IntentDiagnosticCode, field: &str, message: &str) -> ObservedModelState {
    ObservedModelState::Unavailable {
        diagnostics: vec![diagnostic(code, field, message)],
    }
}

fn failed(
    code: IntentDiagnosticCode,
    field: &str,
    message: &str,
    resolved_requirement: Option<ModelRequirement>,
) -> ObservedModelState {
    ObservedModelState::Failed {
        resolved_requirement,
        diagnostics: vec![diagnostic(code, field, message)],
    }
}

pub(super) fn classify_admission_error(error: crate::PumasError) -> ObservedModelState {
    tracing::warn!(%error, "intent acquisition admission failed");
    match error {
        crate::PumasError::DownloadLifecycleClosed
        | crate::PumasError::DownloadRootBusy
        | crate::PumasError::DownloadPaused => ObservedModelState::Blocked {
            resolved_requirement: None,
            diagnostics: vec![diagnostic(
                IntentDiagnosticCode::AcquisitionBlocked,
                "acquisition",
                "managed acquisition is blocked by its lifecycle owner",
            )],
        },
        crate::PumasError::Validation { ref field, .. } if field.starts_with("download_") => {
            ObservedModelState::Blocked {
                resolved_requirement: None,
                diagnostics: vec![diagnostic(
                    IntentDiagnosticCode::DownloadCustodyUnavailable,
                    "acquisition",
                    "managed acquisition custody could not be established",
                )],
            }
        }
        crate::PumasError::Network { .. }
        | crate::PumasError::Timeout(_)
        | crate::PumasError::RateLimited { .. }
        | crate::PumasError::CircuitBreakerOpen { .. } => unavailable(
            IntentDiagnosticCode::UpstreamResolutionFailed,
            "acquisition",
            "upstream became unavailable before admission",
        ),
        _ => failed(
            IntentDiagnosticCode::AcquisitionFailed,
            "acquisition",
            "managed acquisition was not admitted",
            None,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn upstream_refusals_are_observations_but_cache_io_failures_remain_failed_effects() {
        let refused = observe_upstream_result::<()>(Err(crate::PumasError::Network {
            message: "HTTP 403".to_string(),
            cause: None,
        }));
        assert!(matches!(
            refused,
            Ok(Err(crate::PumasError::Network { .. }))
        ));
        let cache_failure = crate::PumasError::io_with_path(
            std::io::Error::other("cache publication failed"),
            std::path::Path::new("cache.json"),
        );
        assert!(matches!(
            observe_upstream_result::<()>(Err(cache_failure)),
            Err(crate::PumasError::Io { .. })
        ));
    }

    #[test]
    fn completed_download_defers_to_local_availability_resolution() {
        let observation = crate::model_library::IntentDownloadObservation {
            download_id: "completed".to_string(),
            model_ref: Some(PumasModelRef {
                model_ref_contract_version: crate::models::PUMAS_MODEL_REF_CONTRACT_VERSION,
                model_id: "llm/example/model".to_string(),
                revision: Some(COMMIT.to_string()),
                selected_artifact_id: Some("artifact".to_string()),
                selected_artifact_path: None,
                migration_diagnostics: Vec::new(),
            }),
            repo_id: "example/model".to_string(),
            status: DownloadStatus::Completed,
            downloaded_bytes: 1,
            total_bytes: Some(1),
            blocked: false,
        };
        assert!(project_download(observation, &ArtifactRequirement::default()).is_none());
    }
}
