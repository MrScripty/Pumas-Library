//! `/v1/artifacts`: list, read and delete generated artifacts (ADR 0010).
use crate::access::Caller;
use crate::artifacts::{valid_id, ArtifactStore};
use crate::contract::generated_artifacts::{
    ArtifactDeleted, ArtifactListing, ArtifactRecord, ArtifactRefusal, ArtifactRefusalCode,
    DeleteGeneratedArtifactParams, DeleteGeneratedArtifactReply, GeneratedArtifactsReply,
};
use crate::server::AppState;
use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use std::sync::Arc;
use tokio::io::AsyncReadExt;

pub(crate) fn store(state: &AppState) -> ArtifactStore {
    ArtifactStore::for_launcher_data(&state.api.launcher_data_dir())
}

fn refusal(status: StatusCode, refusal: ArtifactRefusal) -> Response {
    (status, Json(refusal)).into_response()
}

fn not_found_refusal(id: &str) -> ArtifactRefusal {
    let message = if valid_id(id) {
        format!("no generated artifact has id {id}")
    } else {
        "an artifact id is 32 lowercase hexadecimal characters".to_owned()
    };
    ArtifactRefusal::new(ArtifactRefusalCode::ArtifactNotFound, message)
}

fn not_found(id: &str) -> Response {
    refusal(StatusCode::NOT_FOUND, not_found_refusal(id))
}

fn store_unavailable(error: &std::io::Error, action: &str) -> ArtifactRefusal {
    tracing::warn!(%error, "generated artifact store failed");
    ArtifactRefusal::new(
        ArtifactRefusalCode::ArtifactStoreUnavailable,
        format!(
            "the generated-artifact store could not be {action}: {}",
            error.kind()
        ),
    )
}

fn unavailable(error: std::io::Error) -> Response {
    refusal(
        StatusCode::SERVICE_UNAVAILABLE,
        store_unavailable(&error, "read"),
    )
}

/// `GET /v1/artifacts`: every published artifact, newest first, with the
/// retention limits in force and the most recent evictions, newest first. An
/// endpoint key sees only what it made.
pub async fn handle_list_artifacts(State(state): State<Arc<AppState>>, caller: Caller) -> Response {
    list_response(&store(&state), &caller).await
}

/// Whether `caller` may read and delete the artifact `record`. The owner may
/// use every one; anyone else, only what it made.
fn may_use(caller: &Caller, record: &ArtifactRecord) -> bool {
    caller.is_owner() || record.principal.as_deref() == Some(&caller.principal().to_string())
}

async fn list_response(store: &ArtifactStore, caller: &Caller) -> Response {
    match listing(store).await {
        Ok(mut listing) => {
            if !caller.is_owner() {
                listing.artifacts.retain(|record| may_use(caller, record));
                listing.total_bytes = listing.artifacts.iter().map(|record| record.bytes).sum();
                // An eviction does not say whose artifact it removed.
                listing.recent_evictions.clear();
            }
            Json(listing).into_response()
        }
        Err(error) => unavailable(error),
    }
}

/// The listing body shared by `GET /v1/artifacts` and the
/// `list_generated_artifacts` JSON-RPC method.
async fn listing(store: &ArtifactStore) -> std::io::Result<ArtifactListing> {
    let artifacts = store.list().await?;
    let (policy, recent_evictions) = store.retention().await?;
    let total_bytes = artifacts.iter().map(|record| record.bytes).sum();
    Ok(ArtifactListing {
        artifacts,
        total_bytes,
        retention: policy.view(),
        recent_evictions,
    })
}

/// `list_generated_artifacts` (JSON-RPC, for the desktop): the
/// `GET /v1/artifacts` body, or `{"error": {code, message}}`.
pub(crate) async fn rpc_list(state: &AppState) -> GeneratedArtifactsReply {
    rpc_list_in(&store(state)).await
}

async fn rpc_list_in(store: &ArtifactStore) -> GeneratedArtifactsReply {
    match listing(store).await {
        Ok(listing) => GeneratedArtifactsReply::Listing(listing),
        Err(error) => GeneratedArtifactsReply::Refused(store_unavailable(&error, "read")),
    }
}

/// `delete_generated_artifact` (JSON-RPC, for the desktop): `{"id"}` ->
/// `{"deleted": true}`, or `{"error": {code, message}}` with the reason.
pub(crate) async fn rpc_delete(
    state: &AppState,
    params: &serde_json::Value,
) -> DeleteGeneratedArtifactReply {
    rpc_delete_in(&store(state), params).await
}

async fn rpc_delete_in(
    store: &ArtifactStore,
    params: &serde_json::Value,
) -> DeleteGeneratedArtifactReply {
    let Ok(DeleteGeneratedArtifactParams { id }) = serde_json::from_value(params.clone()) else {
        return DeleteGeneratedArtifactReply::Refused(ArtifactRefusal::new(
            ArtifactRefusalCode::InvalidRequest,
            "params must be {\"id\"}",
        ));
    };
    match store.delete(&id).await {
        Ok(true) => DeleteGeneratedArtifactReply::Deleted(ArtifactDeleted { deleted: true }),
        Ok(false) => DeleteGeneratedArtifactReply::Refused(not_found_refusal(&id)),
        Err(error) => DeleteGeneratedArtifactReply::Refused(store_unavailable(&error, "changed")),
    }
}

/// `GET /v1/artifacts/{id}`: the artifact's bytes with its media type.
pub async fn handle_get_artifact(
    State(state): State<Arc<AppState>>,
    caller: Caller,
    Path(id): Path<String>,
) -> Response {
    artifact_response(&store(&state), &caller, &id).await
}

/// The response body owns a read lease on the artifact, so eviction keeps
/// it until the body is finished or dropped.
async fn artifact_response(store: &ArtifactStore, caller: &Caller, id: &str) -> Response {
    let (record, path, lease) = match store.open_for_reading(id).await {
        Ok(Some(found)) if may_use(caller, &found.0) => found,
        Ok(_) => return not_found(id),
        Err(error) => return unavailable(error),
    };
    let file = match tokio::fs::File::open(&path).await {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return not_found(id),
        Err(error) => return unavailable(error),
    };
    let chunks = futures::stream::unfold((file, lease), |(mut file, lease)| async move {
        let mut buffer = vec![0u8; 256 * 1024];
        match file.read(&mut buffer).await {
            Ok(0) => None,
            Ok(read) => {
                buffer.truncate(read);
                Some((
                    Ok::<_, std::io::Error>(axum::body::Bytes::from(buffer)),
                    (file, lease),
                ))
            }
            Err(error) => Some((Err(error), (file, lease))),
        }
    });
    (
        [
            (header::CONTENT_TYPE, record.media_type.clone()),
            (header::CONTENT_LENGTH, record.bytes.to_string()),
            (
                header::HeaderName::from_static("x-pumas-artifact-sha256"),
                record.sha256.clone(),
            ),
        ],
        Body::from_stream(chunks),
    )
        .into_response()
}

/// `DELETE /v1/artifacts/{id}`.
pub async fn handle_delete_artifact(
    State(state): State<Arc<AppState>>,
    caller: Caller,
    Path(id): Path<String>,
) -> Response {
    let store = store(&state);
    if !caller.is_owner() {
        match store.open(&id).await {
            Ok(Some((record, _))) if may_use(&caller, &record) => {}
            Ok(_) => return not_found(&id),
            Err(error) => return unavailable(error),
        }
    }
    match store.delete(&id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => not_found(&id),
        Err(error) => unavailable(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artifacts::RetentionSettings;
    use serde_json::json;

    const WEBM: &[u8] = &[0x1a, 0x45, 0xdf, 0xa3, 0xa3, 0x42, 0x86, 0x81, 0x01];
    const PUBLISHED: u64 = 1_000;

    async fn store_with_one(root: &std::path::Path) -> (ArtifactStore, String) {
        let store = ArtifactStore::with_settings(
            root.join("generated-artifacts"),
            RetentionSettings {
                max_bytes: None,
                max_age_seconds: Some("60".into()),
            },
        );
        let (id, directory) = store.stage().await.unwrap();
        std::fs::write(directory.join("video.webm"), WEBM).unwrap();
        store
            .publish_at(&id, "video.webm", "video/webm", json!({}), PUBLISHED)
            .await
            .unwrap();
        (store, id)
    }

    fn as_json(reply: impl serde::Serialize) -> serde_json::Value {
        serde_json::to_value(reply).unwrap()
    }

    async fn json_body(response: Response) -> serde_json::Value {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn a_streamed_artifact_is_kept_until_its_response_body_ends() {
        let root = tempfile::tempdir().unwrap();
        let (store, id) = store_with_one(root.path()).await;
        let response = artifact_response(&store, &Caller::owner(), &id).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(store.is_leased(&id));
        let pass = store.evict_at(PUBLISHED + 600).await.unwrap();
        assert_eq!(pass.kept_while_leased, std::slice::from_ref(&id));
        // Read to the end: the lease ends with the body.
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(bytes.as_ref(), WEBM);
        assert!(!store.is_leased(&id));

        // A dropped (disconnected) body releases it too.
        let response = artifact_response(&store, &Caller::owner(), &id).await;
        assert!(store.is_leased(&id));
        drop(response);
        assert!(!store.is_leased(&id));
        assert_eq!(
            store.evict_at(PUBLISHED + 600).await.unwrap().evicted.len(),
            1
        );
    }

    #[tokio::test]
    async fn the_listing_reports_retention_and_recent_evictions() {
        let root = tempfile::tempdir().unwrap();
        let (store, id) = store_with_one(root.path()).await;
        let listing = json_body(list_response(&store, &Caller::owner()).await).await;
        assert_eq!(listing["artifacts"][0]["id"], json!(id));
        assert_eq!(listing["total_bytes"], json!(WEBM.len()));
        assert_eq!(listing["retention"]["max_age_seconds"], json!(60));
        assert_eq!(listing["retention"]["max_age_source"], json!("setting"));
        assert_eq!(listing["retention"]["max_bytes_source"], json!("default"));
        assert!(listing["retention"]["max_bytes"].as_u64().unwrap() > 0);
        assert_eq!(listing["recent_evictions"], json!([]));

        let now = PUBLISHED + 61;
        assert_eq!(store.evict_at(now).await.unwrap().evicted.len(), 1);
        let listing = json_body(list_response(&store, &Caller::owner()).await).await;
        assert_eq!(listing["artifacts"], json!([]));
        assert_eq!(
            listing["recent_evictions"],
            json!([{
                "id": id, "media_type": "video/webm", "bytes": WEBM.len(),
                "created_unix": PUBLISHED, "evicted_unix": now, "reason": "age"
            }])
        );
        // Reading or deleting an evicted artifact by id is a 404.
        assert_eq!(
            artifact_response(&store, &Caller::owner(), &id)
                .await
                .status(),
            StatusCode::NOT_FOUND
        );
        assert!(!store.delete(&id).await.unwrap());
    }

    #[tokio::test]
    async fn the_rpc_methods_list_and_delete_with_reasons() {
        let root = tempfile::tempdir().unwrap();
        let (store, id) = store_with_one(root.path()).await;
        let listing = as_json(rpc_list_in(&store).await);
        assert_eq!(listing["artifacts"][0]["id"], json!(id));
        assert_eq!(listing["total_bytes"], json!(WEBM.len()));
        assert!(listing["retention"].is_object());

        for bad in [
            json!({}),
            json!({"id": 1}),
            json!({"id": id, "extra": true}),
        ] {
            assert_eq!(
                as_json(rpc_delete_in(&store, &bad).await)["error"]["code"],
                json!("invalid_request")
            );
        }
        assert_eq!(
            as_json(rpc_delete_in(&store, &json!({"id": "nope"})).await)["error"]["message"],
            json!("an artifact id is 32 lowercase hexadecimal characters")
        );
        assert_eq!(
            as_json(rpc_delete_in(&store, &json!({"id": id})).await),
            json!({"deleted": true})
        );
        let missing = as_json(rpc_delete_in(&store, &json!({"id": id})).await);
        assert_eq!(missing["error"]["code"], json!("artifact_not_found"));
        assert_eq!(as_json(rpc_list_in(&store).await)["artifacts"], json!([]));
    }

    #[tokio::test]
    async fn a_refused_setting_is_reported_in_the_listing() {
        let root = tempfile::tempdir().unwrap();
        let store = ArtifactStore::with_settings(
            root.path().join("generated-artifacts"),
            RetentionSettings {
                max_bytes: Some("ten gigabytes".into()),
                max_age_seconds: None,
            },
        );
        let listing = json_body(list_response(&store, &Caller::owner()).await).await;
        let retention = &listing["retention"];
        assert_eq!(retention["max_bytes"], json!(null));
        assert_eq!(retention["max_bytes_source"], json!(null));
        assert!(retention["max_bytes_unavailable_reason"]
            .as_str()
            .unwrap()
            .contains("PUMAS_GENERATED_ARTIFACTS_MAX_BYTES"));
        assert_eq!(retention["max_age_source"], json!("default"));
    }
}
