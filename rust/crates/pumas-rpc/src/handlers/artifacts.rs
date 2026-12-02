//! `/v1/artifacts`: list, read and delete generated artifacts (ADR 0010).
use crate::artifacts::{valid_id, ArtifactStore};
use crate::server::AppState;
use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;
use std::sync::Arc;
use tokio::io::AsyncReadExt;

pub(crate) fn store(state: &AppState) -> ArtifactStore {
    ArtifactStore::for_launcher_data(&state.api.launcher_data_dir())
}

fn refusal(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    (
        status,
        Json(json!({"error": {"code": code, "message": message.into()}})),
    )
        .into_response()
}

fn not_found(id: &str) -> Response {
    let message = if valid_id(id) {
        format!("no generated artifact has id {id}")
    } else {
        "an artifact id is 32 lowercase hexadecimal characters".to_owned()
    };
    refusal(StatusCode::NOT_FOUND, "artifact_not_found", message)
}

fn unavailable(error: std::io::Error) -> Response {
    tracing::warn!(%error, "generated artifact store failed");
    refusal(
        StatusCode::SERVICE_UNAVAILABLE,
        "artifact_store_unavailable",
        format!(
            "the generated-artifact store could not be read: {}",
            error.kind()
        ),
    )
}

/// `GET /v1/artifacts`: every published artifact, newest first, with the
/// retention limits in force and the most recent evictions, newest first.
pub async fn handle_list_artifacts(State(state): State<Arc<AppState>>) -> Response {
    list_response(&store(&state)).await
}

async fn list_response(store: &ArtifactStore) -> Response {
    match listing(store).await {
        Ok(listing) => Json(listing).into_response(),
        Err(error) => unavailable(error),
    }
}

/// The listing body shared by `GET /v1/artifacts` and the
/// `list_generated_artifacts` JSON-RPC method.
async fn listing(store: &ArtifactStore) -> std::io::Result<serde_json::Value> {
    let artifacts = store.list().await?;
    let (policy, recent_evictions) = store.retention().await?;
    let total: u64 = artifacts.iter().map(|record| record.bytes).sum();
    Ok(json!({
        "artifacts": artifacts,
        "total_bytes": total,
        "retention": policy.view(),
        "recent_evictions": recent_evictions,
    }))
}

fn rpc_refusal(code: &str, message: impl Into<String>) -> serde_json::Value {
    json!({"error": {"code": code, "message": message.into()}})
}

/// `list_generated_artifacts` (JSON-RPC, for the desktop): the
/// `GET /v1/artifacts` body, or `{"error": {code, message}}`.
pub(crate) async fn rpc_list(state: &AppState) -> serde_json::Value {
    rpc_list_in(&store(state)).await
}

async fn rpc_list_in(store: &ArtifactStore) -> serde_json::Value {
    match listing(store).await {
        Ok(listing) => listing,
        Err(error) => {
            tracing::warn!(%error, "generated artifact store failed");
            rpc_refusal(
                "artifact_store_unavailable",
                format!(
                    "the generated-artifact store could not be read: {}",
                    error.kind()
                ),
            )
        }
    }
}

/// `delete_generated_artifact` (JSON-RPC, for the desktop): `{"id"}` ->
/// `{"deleted": true}`, or `{"error": {code, message}}` with the reason.
pub(crate) async fn rpc_delete(state: &AppState, params: &serde_json::Value) -> serde_json::Value {
    rpc_delete_in(&store(state), params).await
}

async fn rpc_delete_in(store: &ArtifactStore, params: &serde_json::Value) -> serde_json::Value {
    let id = match params
        .as_object()
        .map(|object| (object.len(), object.get("id")))
    {
        Some((1, Some(serde_json::Value::String(id)))) => id.as_str(),
        _ => return rpc_refusal("invalid_request", "params must be {\"id\"}"),
    };
    match store.delete(id).await {
        Ok(true) => json!({"deleted": true}),
        Ok(false) => {
            let message = if valid_id(id) {
                format!("no generated artifact has id {id}")
            } else {
                "an artifact id is 32 lowercase hexadecimal characters".to_owned()
            };
            rpc_refusal("artifact_not_found", message)
        }
        Err(error) => {
            tracing::warn!(%error, "generated artifact store failed");
            rpc_refusal(
                "artifact_store_unavailable",
                format!(
                    "the generated-artifact store could not be changed: {}",
                    error.kind()
                ),
            )
        }
    }
}

/// `GET /v1/artifacts/{id}`: the artifact's bytes with its media type.
pub async fn handle_get_artifact(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    artifact_response(&store(&state), &id).await
}

/// The response body owns a read lease on the artifact, so eviction keeps
/// it until the body is finished or dropped.
async fn artifact_response(store: &ArtifactStore, id: &str) -> Response {
    let (record, path, lease) = match store.open_for_reading(id).await {
        Ok(Some(found)) => found,
        Ok(None) => return not_found(id),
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
    Path(id): Path<String>,
) -> Response {
    match store(&state).delete(&id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => not_found(&id),
        Err(error) => unavailable(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artifacts::RetentionSettings;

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
        let response = artifact_response(&store, &id).await;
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
        let response = artifact_response(&store, &id).await;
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
        let listing = json_body(list_response(&store).await).await;
        assert_eq!(listing["artifacts"][0]["id"], json!(id));
        assert_eq!(listing["total_bytes"], json!(WEBM.len()));
        assert_eq!(listing["retention"]["max_age_seconds"], json!(60));
        assert_eq!(listing["retention"]["max_age_source"], json!("setting"));
        assert_eq!(listing["retention"]["max_bytes_source"], json!("default"));
        assert!(listing["retention"]["max_bytes"].as_u64().unwrap() > 0);
        assert_eq!(listing["recent_evictions"], json!([]));

        let now = PUBLISHED + 61;
        assert_eq!(store.evict_at(now).await.unwrap().evicted.len(), 1);
        let listing = json_body(list_response(&store).await).await;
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
            artifact_response(&store, &id).await.status(),
            StatusCode::NOT_FOUND
        );
        assert!(!store.delete(&id).await.unwrap());
    }

    #[tokio::test]
    async fn the_rpc_methods_list_and_delete_with_reasons() {
        let root = tempfile::tempdir().unwrap();
        let (store, id) = store_with_one(root.path()).await;
        let listing = rpc_list_in(&store).await;
        assert_eq!(listing["artifacts"][0]["id"], json!(id));
        assert_eq!(listing["total_bytes"], json!(WEBM.len()));
        assert!(listing["retention"].is_object());

        for bad in [
            json!({}),
            json!({"id": 1}),
            json!({"id": id, "extra": true}),
        ] {
            assert_eq!(
                rpc_delete_in(&store, &bad).await["error"]["code"],
                json!("invalid_request")
            );
        }
        assert_eq!(
            rpc_delete_in(&store, &json!({"id": "nope"})).await["error"]["message"],
            json!("an artifact id is 32 lowercase hexadecimal characters")
        );
        assert_eq!(
            rpc_delete_in(&store, &json!({"id": id})).await,
            json!({"deleted": true})
        );
        let missing = rpc_delete_in(&store, &json!({"id": id})).await;
        assert_eq!(missing["error"]["code"], json!("artifact_not_found"));
        assert_eq!(rpc_list_in(&store).await["artifacts"], json!([]));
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
        let listing = json_body(list_response(&store).await).await;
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
