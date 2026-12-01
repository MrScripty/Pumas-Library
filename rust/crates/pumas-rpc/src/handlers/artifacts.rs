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

/// `GET /v1/artifacts`: every published artifact, newest first.
pub async fn handle_list_artifacts(State(state): State<Arc<AppState>>) -> Response {
    match store(&state).list().await {
        Ok(artifacts) => {
            let total: u64 = artifacts.iter().map(|record| record.bytes).sum();
            Json(json!({"artifacts": artifacts, "total_bytes": total})).into_response()
        }
        Err(error) => unavailable(error),
    }
}

/// `GET /v1/artifacts/{id}`: the artifact's bytes with its media type.
pub async fn handle_get_artifact(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let (record, path) = match store(&state).open(&id).await {
        Ok(Some(found)) => found,
        Ok(None) => return not_found(&id),
        Err(error) => return unavailable(error),
    };
    let file = match tokio::fs::File::open(&path).await {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return not_found(&id),
        Err(error) => return unavailable(error),
    };
    let chunks = futures::stream::unfold(file, |mut file| async move {
        let mut buffer = vec![0u8; 256 * 1024];
        match file.read(&mut buffer).await {
            Ok(0) => None,
            Ok(read) => {
                buffer.truncate(read);
                Some((
                    Ok::<_, std::io::Error>(axum::body::Bytes::from(buffer)),
                    file,
                ))
            }
            Err(error) => Some((Err(error), file)),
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
