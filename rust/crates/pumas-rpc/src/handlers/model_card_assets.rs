//! `GET /model-card-assets`: the stored images, video and audio of a library
//! model's card, for the desktop to display.
//!
//! The backend looks the asset up in the stored card on every request; the
//! route serves nothing else from the model's folder. Desktop-internal, like
//! the event routes: the desktop reaches it through its `pumas-card-asset:`
//! scheme.

use crate::server::AppState;
use axum::{
    body::{Body, Bytes},
    extract::{Query, State},
    http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use pumas_library::model_library::{CardAssetContent, OpenedCardAsset};
use pumas_library::models::{ModelCardAssetRefusal, ModelCardAssetRefusalCode};
use serde::Deserialize;
use std::io::SeekFrom;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeek, AsyncSeekExt};

pub(crate) const MODEL_CARD_ASSETS_PATH: &str = "/model-card-assets";

/// How much of the file is read into memory at a time.
const CHUNK_BYTES: usize = 256 * 1024;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CardAssetQuery {
    model_id: String,
    asset_id: String,
}

fn refusal(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({"error": {"code": code, "message": message}})),
    )
        .into_response()
}

fn refused(refused: ModelCardAssetRefusal) -> Response {
    let (status, code) = match refused.code {
        ModelCardAssetRefusalCode::ModelNotFound => (StatusCode::NOT_FOUND, "model_not_found"),
        ModelCardAssetRefusalCode::NotACardAsset => (StatusCode::NOT_FOUND, "not_a_card_asset"),
        ModelCardAssetRefusalCode::NotStored => (StatusCode::NOT_FOUND, "not_stored"),
        ModelCardAssetRefusalCode::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
    };
    refusal(status, code, &refused.message)
}

pub(crate) async fn handle_model_card_asset(
    State(state): State<Arc<AppState>>,
    query: Result<Query<CardAssetQuery>, axum::extract::rejection::QueryRejection>,
    headers: HeaderMap,
) -> Response {
    let Ok(Query(query)) = query else {
        return refusal(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "the query must be model_id and asset_id",
        );
    };
    match state
        .api
        .open_model_card_asset(&query.model_id, &query.asset_id)
        .await
    {
        Ok(Ok(asset)) => asset_response(asset, headers.get(header::RANGE)).await,
        Ok(Err(reason)) => refused(reason),
        Err(error) => {
            tracing::warn!(%error, "a model card asset could not be read");
            refusal(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "the model's stored card could not be read",
            )
        }
    }
}

/// The part of a file a `Range` header asks for.
#[derive(Debug, PartialEq, Eq)]
enum RequestedRange {
    /// No range, or one this route does not serve: the whole file.
    Whole,
    /// First byte and length.
    Part(u64, u64),
    Unsatisfiable,
}

/// Read one `bytes` range. Anything else, several ranges included, may be
/// answered with the whole file (RFC 9110, section 14.2).
fn requested_range(range: Option<&HeaderValue>, size: u64) -> RequestedRange {
    let Some((first, last)) = range
        .and_then(|range| range.to_str().ok())
        .and_then(|range| range.trim().strip_prefix("bytes="))
        .and_then(|range| range.split_once('-'))
    else {
        return RequestedRange::Whole;
    };
    let number = |text: &str| {
        (!text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| text.parse::<u64>().unwrap_or(u64::MAX))
    };
    let (first, end) = match (number(first), number(last)) {
        (Some(first), Some(last)) if first <= last => (first, last.saturating_add(1).min(size)),
        (Some(first), None) if last.is_empty() => (first, size),
        (None, Some(suffix)) if first.is_empty() => (size.saturating_sub(suffix), size),
        _ => return RequestedRange::Whole,
    };
    if first >= end {
        return RequestedRange::Unsatisfiable;
    }
    RequestedRange::Part(first, end - first)
}

async fn asset_response(asset: OpenedCardAsset, range: Option<&HeaderValue>) -> Response {
    let (size, media_type) = (asset.size_bytes, asset.media_type);
    match asset.content {
        CardAssetContent::File(file) => {
            content_response(tokio::fs::File::from_std(file), size, media_type, range).await
        }
        CardAssetContent::Embedded(bytes) => {
            content_response(std::io::Cursor::new(bytes), size, media_type, range).await
        }
    }
}

async fn content_response(
    mut file: impl AsyncRead + AsyncSeek + Unpin + Send + 'static,
    size: u64,
    media_type: &str,
    range: Option<&HeaderValue>,
) -> Response {
    let (status, first, length) = match requested_range(range, size) {
        RequestedRange::Whole => (StatusCode::OK, 0, size),
        RequestedRange::Part(first, length) => (StatusCode::PARTIAL_CONTENT, first, length),
        RequestedRange::Unsatisfiable => {
            let mut response = refusal(
                StatusCode::RANGE_NOT_SATISFIABLE,
                "range_not_satisfiable",
                "the file has no bytes in the requested range",
            );
            set(
                &mut response,
                header::CONTENT_RANGE,
                &format!("bytes */{size}"),
            );
            return response;
        }
    };
    if first > 0 {
        if let Err(error) = file.seek(SeekFrom::Start(first)).await {
            tracing::warn!(%error, "a model card asset could not be read");
            return refusal(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "the stored file could not be read",
            );
        }
    }
    let chunks = futures::stream::unfold(file.take(length), |mut file| async move {
        let mut buffer = vec![0_u8; CHUNK_BYTES];
        match file.read(&mut buffer).await {
            Ok(0) => None,
            Ok(read) => {
                buffer.truncate(read);
                Some((Ok::<_, std::io::Error>(Bytes::from(buffer)), file))
            }
            Err(error) => Some((Err(error), file)),
        }
    });
    let mut response = (status, Body::from_stream(chunks)).into_response();
    set(&mut response, header::CONTENT_TYPE, media_type);
    set(&mut response, header::CONTENT_LENGTH, &length.to_string());
    set(&mut response, header::ACCEPT_RANGES, "bytes");
    if status == StatusCode::PARTIAL_CONTENT {
        let last = first + length - 1;
        set(
            &mut response,
            header::CONTENT_RANGE,
            &format!("bytes {first}-{last}/{size}"),
        );
    }
    // The file came with a model: it is only ever an image, video or audio
    // source, and an SVG opened as a page runs and loads nothing.
    set(&mut response, header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    set(
        &mut response,
        header::CONTENT_SECURITY_POLICY,
        "default-src 'none'; style-src 'unsafe-inline'; sandbox",
    );
    set(&mut response, header::CACHE_CONTROL, "no-store");
    response
}

/// Set a header whose value this module made from digits and fixed text.
fn set(response: &mut Response, name: HeaderName, value: &str) {
    if let Ok(value) = HeaderValue::from_str(value) {
        response.headers_mut().insert(name, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn asset(bytes: &[u8]) -> OpenedCardAsset {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(bytes).unwrap();
        std::io::Seek::rewind(&mut file).unwrap();
        OpenedCardAsset {
            content: CardAssetContent::File(file),
            size_bytes: bytes.len() as u64,
            media_type: "image/svg+xml",
        }
    }

    async fn body(response: Response) -> Vec<u8> {
        axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec()
    }

    #[tokio::test]
    async fn an_asset_is_served_with_its_type_and_cannot_act_as_a_page() {
        let response = asset_response(asset(b"<svg/>"), None).await;
        assert_eq!(response.status(), StatusCode::OK);
        let header = |name: HeaderName| response.headers()[name].to_str().unwrap().to_owned();
        assert_eq!(header(header::CONTENT_TYPE), "image/svg+xml");
        assert_eq!(header(header::CONTENT_LENGTH), "6");
        assert_eq!(header(header::X_CONTENT_TYPE_OPTIONS), "nosniff");
        assert!(header(header::CONTENT_SECURITY_POLICY).ends_with("sandbox"));
        assert_eq!(body(response).await, b"<svg/>");
    }

    #[tokio::test]
    async fn a_player_can_seek() {
        for (range, status, expected, content_range) in [
            ("bytes=2-4", 206, &b"234"[..], "bytes 2-4/10"),
            ("bytes=7-", 206, b"789", "bytes 7-9/10"),
            ("bytes=-2", 206, b"89", "bytes 8-9/10"),
            ("bytes=8-99", 206, b"89", "bytes 8-9/10"),
        ] {
            let range = HeaderValue::from_static(range);
            let response = asset_response(asset(b"0123456789"), Some(&range)).await;
            assert_eq!(response.status().as_u16(), status);
            assert_eq!(response.headers()[header::CONTENT_RANGE], content_range);
            assert_eq!(
                response.headers()[header::CONTENT_LENGTH],
                expected.len().to_string().as_str()
            );
            assert_eq!(body(response).await, expected);
        }
        let past_the_end = HeaderValue::from_static("bytes=10-");
        let response = asset_response(asset(b"0123456789"), Some(&past_the_end)).await;
        assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(response.headers()[header::CONTENT_RANGE], "bytes */10");
    }

    #[test]
    fn other_ranges_get_the_whole_file() {
        for range in [
            "bytes=4-2",
            "bytes=0-1,3-4",
            "items=0-1",
            "bytes=a-b",
            "bytes=-",
        ] {
            assert_eq!(
                requested_range(Some(&HeaderValue::from_static(range)), 10),
                RequestedRange::Whole,
                "{range}"
            );
        }
        assert_eq!(requested_range(None, 0), RequestedRange::Whole);
        assert_eq!(
            requested_range(Some(&HeaderValue::from_static("bytes=-0")), 10),
            RequestedRange::Unsatisfiable
        );
    }
}
