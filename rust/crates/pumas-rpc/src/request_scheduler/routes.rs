//! `/scheduler`, on the local listener: the queue for apps that show it, and
//! the end of a wait.

use crate::access::{refusal, Caller};
use crate::contract::model_operations::ErrorCode;
use crate::contract::SchedulerStatus;
use crate::server::AppState;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use pumas_scheduler::RequestId;
use serde_json::json;
use std::sync::Arc;

/// `GET /scheduler/status`.
pub(crate) async fn handle_status(State(state): State<Arc<AppState>>, caller: Caller) -> Response {
    let scheduler = &state.request_scheduler;
    let policy = state.api.access_policy().ok();
    Json(SchedulerStatus {
        enabled: scheduler.is_on(),
        queue: scheduler.queue(&caller, policy.as_ref()),
    })
    .into_response()
}

/// `DELETE /scheduler/requests/{id}`: the request ends with `cancelled`.
pub(crate) async fn handle_cancel(
    State(state): State<Arc<AppState>>,
    caller: Caller,
    Path(id): Path<String>,
) -> Response {
    let cancelled = id
        .parse()
        .is_ok_and(|id| state.request_scheduler.cancel(RequestId(id), &caller));
    match cancelled {
        true => Json(json!({"cancelled": true})).into_response(),
        false => refusal(
            "/scheduler/requests",
            StatusCode::NOT_FOUND,
            ErrorCode::InvalidRequest,
            "no request of this caller waits under this number; it may have ended",
        ),
    }
}
