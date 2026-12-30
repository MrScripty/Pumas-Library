//! `/scheduler`, on the local listener: the queue for apps that show it, the
//! end of a wait, what a request would take, and leases.

use super::plan::{plan, Planned};
use super::{
    driver, may_load, refusal_for, sees, who, Asked, RequestScheduler, ScheduleRefusal, NO_ANSWER,
};
use crate::access::{refusal, Caller};
use crate::contract::model_operations::ErrorCode;
use crate::contract::{NamedModel, PreviewRefusal, SchedulePreview, SchedulerStatus};
use crate::server::AppState;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use pumas_library::models::ServedModelLoadState;
use pumas_scheduler::{LeaseId, LoadPlan, RequestId, ServingKey};
use serde_json::json;
use std::sync::Arc;

/// `GET /scheduler/status`.
pub(crate) async fn handle_status(State(state): State<Arc<AppState>>, caller: Caller) -> Response {
    let scheduler = &state.request_scheduler;
    let policy = state.api.access_policy().ok();
    let queue = driver::view(scheduler, &state, |core, rules| {
        scheduler.queue(core, &rules, &caller, policy.as_ref())
    })
    .await;
    Json(SchedulerStatus {
        enabled: scheduler.is_on(),
        queue,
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

/// The model a caller named.
enum Meant {
    Loaded(ServingKey),
    /// A request for it would have it loaded so.
    Loadable(Box<LoadPlan>),
}

/// What a request with this name would run on.
async fn meant(
    state: &AppState,
    caller: &Caller,
    named: &NamedModel,
) -> pumas_library::Result<Result<Meant, ScheduleRefusal>> {
    let scheduler = &state.request_scheduler;
    let Some(settings) = scheduler.settings_in_use() else {
        return Ok(Err(ScheduleRefusal::new(
            ErrorCode::CapabilityUnavailable,
            "the owner of this Pumas has not turned on loading models on demand",
        )));
    };
    let policy = state.api.access_policy()?;
    let loaded = async || {
        let served = state.api.get_serving_status().await?.snapshot.served_models;
        let row = served.into_iter().find(|row| {
            (row.model_alias.as_deref() == Some(&named.model) || row.model_id == named.model)
                && (named.profile.as_deref())
                    .is_none_or(|profile| row.profile_id.as_str() == profile)
                && row.load_state == ServedModelLoadState::Loaded
                && !scheduler.unloads(&super::key_of(row))
                && caller.decide(&policy, &row.model_id, &[]).is_allowed()
        });
        pumas_library::Result::Ok(row.map(|row| Meant::Loaded(super::key_of(&row))))
    };
    if let Some(loaded) = loaded().await? {
        return Ok(Ok(loaded));
    }
    let asked = Asked {
        caller,
        operation: &[],
        model: &named.model,
        profile: named.profile.as_deref(),
        endpoint: None,
    };
    let plan = plan(scheduler, state, &settings, asked);
    let Ok(plan) = tokio::time::timeout(driver::SILENT_AFTER, plan).await else {
        let reason = format!("whether {} can be loaded gets no answer; {NO_ANSWER}", named.model);
        let code = ErrorCode::CapabilityUnavailable;
        return Ok(Err(ScheduleRefusal::new(code, reason)));
    };
    Ok(
        match plan?.planned {
            Planned::Load(load) => Ok(Meant::Loadable(Box::new(load.plan))),
            Planned::Refused(refusal) => Err(refusal),
            // It was loaded meanwhile, or its caller may not use it. Whether there
            // is such a model is for its owner to know.
            Planned::Served | Planned::NotOurs => loaded().await?.ok_or_else(|| {
                ScheduleRefusal::new(
                    ErrorCode::ModelNotFound,
                    "there is no model of this name that this caller may use",
                )
            }),
        },
    )
}

fn refused(path: &str, refused: &ScheduleRefusal) -> Response {
    let status = crate::handlers::status_for(refused.code);
    refusal(path, status, refused.code, &refused.reason)
}

/// The named model, or the response that says why there is none.
async fn resolve(
    path: &str,
    state: &AppState,
    caller: &Caller,
    named: Result<Json<NamedModel>, JsonRejection>,
) -> Result<(NamedModel, Result<Meant, ScheduleRefusal>), Response> {
    let Json(named) = named.map_err(|error| {
        let reason = error.body_text();
        refusal(path, error.status(), ErrorCode::InvalidRequest, &reason)
    })?;
    match meant(state, caller, &named).await {
        Ok(meant) => Ok((named, meant)),
        Err(error) => {
            tracing::warn!(%error, "What a request would run on cannot be found out");
            Err(refusal(
                path,
                StatusCode::INTERNAL_SERVER_ERROR,
                ErrorCode::ProviderFailure,
                "Pumas could not read its models",
            ))
        }
    }
}

/// `POST /scheduler/preview`: what a request for this model would take now.
/// Nothing is loaded or held for it.
pub(crate) async fn handle_preview(
    State(state): State<Arc<AppState>>,
    caller: Caller,
    named: Result<Json<NamedModel>, JsonRejection>,
) -> Response {
    let (_, meant) = match resolve("/scheduler/preview", &state, &caller, named).await {
        Ok(resolved) => resolved,
        Err(response) => return response,
    };
    let scheduler = &state.request_scheduler;
    let plan = match meant {
        Ok(Meant::Loadable(plan)) => plan,
        Ok(Meant::Loaded(key)) => {
            return Json(SchedulePreview {
                loaded: true,
                ..SchedulePreview::of(key)
            })
            .into_response()
        }
        Err(refusal) => return refused("/scheduler/preview", &refusal),
    };
    let (rules, waiting) = driver::view(scheduler, &state, |core, rules| {
        // How many others wait is for the owner to know.
        let its_own = |waiter: &&super::Waiter| {
            caller.is_owner() || who(&caller).as_ref() == Some(&waiter.who)
        };
        let waiting = core.waiters.values().filter(its_own).count();
        (rules, waiting as u32)
    })
    .await;
    let free = driver::free_memory(&state).await;
    let policy = state.api.access_policy().ok();
    let names = |keys: Vec<ServingKey>| {
        keys.into_iter()
            .map(|key| sees(&caller, policy.as_ref(), &key.model).then_some(key.model))
            .collect()
    };
    let preview = rules.preview(scheduler.now(), &plan, free);
    Json(SchedulePreview {
        loaded: preview.loaded,
        unloads: names(preview.unloads),
        waits_for: names(preview.waits_for),
        usual_load_ms: plan.usual_time,
        waiting,
        refusal: preview.refusal.map(|refusal| {
            let refusal = refusal_for(&caller, policy.as_ref(), refusal);
            PreviewRefusal {
                code: refusal.code,
                message: refusal.reason,
            }
        }),
        ..SchedulePreview::of(plan.key)
    })
    .into_response()
}

impl SchedulePreview {
    fn of(key: ServingKey) -> Self {
        Self {
            model_id: key.model,
            profile_id: key.profile,
            loaded: false,
            unloads: Vec::new(),
            waits_for: Vec::new(),
            usual_load_ms: None,
            waiting: 0,
            refusal: None,
        }
    }
}

/// `POST /scheduler/leases`: keep a loaded model loaded for a while. The same
/// app asking again renews its lease.
pub(crate) async fn handle_lease(
    State(state): State<Arc<AppState>>,
    caller: Caller,
    headers: HeaderMap,
    named: Result<Json<NamedModel>, JsonRejection>,
) -> Response {
    const PATH: &str = "/scheduler/leases";
    let (named, meant) = match resolve(PATH, &state, &caller, named).await {
        Ok(resolved) => resolved,
        Err(response) => return response,
    };
    let key = match meant {
        Ok(Meant::Loaded(key)) => key,
        Ok(Meant::Loadable(plan)) => plan.key,
        Err(refusal) => return refused(PATH, &refusal),
    };
    let scheduler: &RequestScheduler = &state.request_scheduler;
    let may = scheduler
        .settings_in_use()
        .is_some_and(|settings| may_load(&settings, &caller));
    let (Some(who), true) = (who(&caller), may) else {
        return refused(
            PATH,
            &ScheduleRefusal::new(
                ErrorCode::AccessDenied,
                "this endpoint key may not have models loaded, so it may not keep one loaded either. The owner of this Pumas can allow it",
            ),
        );
    };
    let app = crate::request_record::app_of(&headers);
    let caller_named = pumas_scheduler::Caller {
        who,
        app: app.map(|app| app.as_str().to_owned()),
    };
    let lease = driver::view(scheduler, &state, |core, rules| {
        scheduler.lease(core, &rules, caller_named, key, named.seconds)
    });
    match lease.await {
        Ok(lease) => Json(lease).into_response(),
        Err(refusal) => {
            let policy = state.api.access_policy().ok();
            refused(PATH, &refusal_for(&caller, policy.as_ref(), refusal))
        }
    }
}

/// `DELETE /scheduler/leases/{id}`.
pub(crate) async fn handle_release(
    State(state): State<Arc<AppState>>,
    caller: Caller,
    Path(id): Path<String>,
) -> Response {
    let released = id
        .parse()
        .is_ok_and(|id| state.request_scheduler.release(LeaseId(id), &caller));
    match released {
        true => Json(json!({"released": true})).into_response(),
        false => refusal(
            "/scheduler/leases",
            StatusCode::NOT_FOUND,
            ErrorCode::InvalidRequest,
            "this caller has no lease of this number; it may have ended",
        ),
    }
}
