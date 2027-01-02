//! The request scheduler's JSON-RPC methods (ADR 0021), for the desktop.

use super::shared::parse_params;
use crate::access::Caller;
use crate::contract::{
    CancelWaitingRequestParams, EndModelLeaseParams, ForgetModelRunParams, RequestSchedulerOutcome,
    SetKeyMayBeInteractiveParams, SetKeyMayLoadParams, SetModelPinnedParams,
    SetRequestSchedulerParams,
};
use crate::server::AppState;
use pumas_scheduler::{LeaseId, RequestId};
use serde_json::Value;

/// The state after a change, and why it was refused.
async fn outcome(state: &AppState, changed: Result<(), String>) -> pumas_library::Result<Value> {
    let usage = state.api.usage_ledger().map(drop).map_err(|error| {
        format!("requests are not scheduled, because their records cannot be kept: {error}")
    });
    let scheduler = &state.request_scheduler;
    let queue = crate::request_scheduler::view(scheduler, state, |core, rules| {
        scheduler.queue(core, &rules, &Caller::owner(), None)
    })
    .await;
    let mut scheduler = scheduler.state(queue, usage);
    if let Some(loading) = &mut scheduler.queue.loading {
        let loads = state.api.get_serving_status().await?.snapshot.loads;
        loading.can_be_stopped = loads.iter().any(|load| {
            load.can_be_stopped
                && load.model_id == loading.model_id
                && load.profile_id.as_str() == loading.profile_id
        });
    }
    Ok(serde_json::to_value(RequestSchedulerOutcome {
        success: changed.is_ok(),
        reason: changed.err(),
        scheduler,
    })?)
}

pub(crate) async fn get_request_scheduler(
    state: &AppState,
    _params: &Value,
) -> pumas_library::Result<Value> {
    outcome(state, Ok(())).await
}

pub(crate) async fn set_request_scheduler(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let SetRequestSchedulerParams { enabled, settings } =
        parse_params("set_request_scheduler", params)?;
    outcome(state, state.request_scheduler.set(enabled, settings)).await
}

pub(crate) async fn set_key_may_load(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let SetKeyMayLoadParams { key_id, may_load } = parse_params("set_key_may_load", params)?;
    let changed = match is_key(state, &key_id)? {
        true => state.request_scheduler.set_key_may_load(key_id, may_load),
        false => Err(NO_SUCH_KEY.to_owned()),
    };
    outcome(state, changed).await
}

pub(crate) async fn set_key_may_be_interactive(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let SetKeyMayBeInteractiveParams {
        key_id,
        may_be_interactive,
    } = parse_params("set_key_may_be_interactive", params)?;
    let scheduler = &state.request_scheduler;
    let changed = match is_key(state, &key_id)? {
        true => scheduler.set_key_may_be_interactive(key_id, may_be_interactive),
        false => Err(NO_SUCH_KEY.to_owned()),
    };
    outcome(state, changed).await
}

const NO_SUCH_KEY: &str = "there is no such endpoint key";

fn is_key(state: &AppState, id: &str) -> pumas_library::Result<bool> {
    let keys = state.api.access_policy()?.snapshot().keys;
    Ok(keys.iter().any(|key| key.id == id))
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
    outcome(state, changed).await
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
    .await
}

pub(crate) async fn set_model_pinned(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let SetModelPinnedParams { model_id, pinned } = parse_params("set_model_pinned", params)?;
    // One that was deleted since can still be taken off the list.
    let known = !pinned
        || state
            .api
            .model_library()
            .get_model(&model_id)
            .await?
            .is_some();
    let changed = match known {
        true => state.request_scheduler.set_model_pinned(model_id, pinned),
        false => Err("there is no such model in the library".to_owned()),
    };
    outcome(state, changed).await
}

pub(crate) async fn end_model_lease(
    state: &AppState,
    params: &Value,
) -> pumas_library::Result<Value> {
    let EndModelLeaseParams { id } = parse_params("end_model_lease", params)?;
    let ended = state
        .request_scheduler
        .release(LeaseId(id), &Caller::owner());
    let changed = match ended {
        true => Ok(()),
        false => Err("the lease has ended already".to_owned()),
    };
    outcome(state, changed).await
}
