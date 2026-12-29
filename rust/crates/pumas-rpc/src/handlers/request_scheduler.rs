//! The request scheduler's JSON-RPC methods (ADR 0021), for the desktop.

use super::shared::parse_params;
use crate::access::Caller;
use crate::contract::{
    CancelWaitingRequestParams, ForgetModelRunParams, RequestSchedulerOutcome, SetKeyMayLoadParams,
    SetRequestSchedulerParams,
};
use crate::server::AppState;
use pumas_scheduler::RequestId;
use serde_json::Value;

/// The state after a change, and why it was refused.
fn outcome(state: &AppState, changed: Result<(), String>) -> pumas_library::Result<Value> {
    let usage = state.api.usage_ledger().map(drop).map_err(|error| {
        format!("requests are not scheduled, because their records cannot be kept: {error}")
    });
    Ok(serde_json::to_value(RequestSchedulerOutcome {
        success: changed.is_ok(),
        reason: changed.err(),
        scheduler: state.request_scheduler.state(usage),
    })?)
}

pub(crate) async fn get_request_scheduler(
    state: &AppState,
    _params: &Value,
) -> pumas_library::Result<Value> {
    outcome(state, Ok(()))
}

pub(crate) async fn set_request_scheduler(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let SetRequestSchedulerParams { enabled, settings } =
        parse_params("set_request_scheduler", params)?;
    outcome(state, state.request_scheduler.set(enabled, settings))
}

pub(crate) async fn set_key_may_load(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let SetKeyMayLoadParams { key_id, may_load } = parse_params("set_key_may_load", params)?;
    let keys = state.api.access_policy()?.snapshot().keys;
    let changed = match keys.iter().any(|key| key.id == key_id) {
        true => state.request_scheduler.set_key_may_load(key_id, may_load),
        false => Err("there is no such endpoint key".to_owned()),
    };
    outcome(state, changed)
}

pub(crate) async fn cancel_waiting_request(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let CancelWaitingRequestParams { id } = parse_params("cancel_waiting_request", params)?;
    let cancelled = state
        .request_scheduler
        .cancel(RequestId(id), &Caller::owner());
    let changed = match cancelled {
        true => Ok(()),
        false => Err("the request does not wait any more".to_owned()),
    };
    outcome(state, changed)
}

pub(crate) async fn forget_model_run(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let ForgetModelRunParams {
        model_id,
        profile_id,
    } = parse_params("forget_model_run", params)?;
    outcome(
        state,
        state.request_scheduler.forget_run(&model_id, &profile_id),
    )
}
