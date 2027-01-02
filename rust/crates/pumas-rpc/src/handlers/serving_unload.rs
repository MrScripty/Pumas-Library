//! The owner's unload of a model.
//!
//! From the moment the owner asks for it the model takes no new requests. Those
//! that run on it finish, and then it is unloaded for certain: a runtime of Pumas
//! that does not let go of its model is ended, unless other models would end with
//! it. With `force`, which can also come later, nobody waits for the running
//! requests, and the other models in the runtime do not save it.

use super::serving::{current_serving_snapshot, unless_llama_cpp, unserve};
use crate::request_scheduler::{OwnerUnload, OwnerUnloads};
use crate::server::AppState;
use pumas_library::models::{
    RuntimeProfileId, RuntimeProviderId, ServedModelLoadState, ServedModelStatus,
    UnserveModelRequest, UnserveModelResponse,
};
use pumas_library::serving::ServingUnload;
use pumas_scheduler::ServingKey;
use serde_json::Value;
use std::future::Future;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use tokio::time::Instant;

/// How long requests that were told to end may take.
const REQUESTS_END_WITHIN: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 5 });
/// How long a runtime may take to let go of its model once the owner does not want
/// to wait. A llama.cpp router ends the process of a model after 10 seconds.
const LETS_GO_WITHIN: Duration = Duration::from_secs(if cfg!(test) { 8 } else { 15 });
/// How long a load or restart on the same profile may keep a forced unload waiting.
const PROFILE_IS_FREE_WITHIN: Duration = Duration::from_secs(1);
const LOOKS_AGAIN: Duration = Duration::from_millis(250);

pub(super) async fn unserve_for_owner(
    state: &AppState,
    request: UnserveModelRequest,
) -> pumas_library::Result<Value> {
    loop {
        let Some(model) = loaded(state, &request).await? else {
            // It may still be loading, or be restarted.
            let mut is_loaded = false;
            let unserved = unserve(state, request.clone(), true, async || {
                is_loaded = true;
                false
            });
            let unserved = unserved.await?;
            if is_loaded {
                continue;
            }
            return Ok(unserved.told);
        };
        let key = ServingKey::new(&model.model_id, model.profile_id.as_str());
        match state.request_scheduler.unload_by_owner(key, request.force) {
            OwnerUnloads::Begun(unload) => {
                let told = carry_out(state, &request, &model, &unload).await?;
                let told = serde_json::to_value(told)?;
                unload.ended(told.clone());
                return Ok(told);
            }
            OwnerUnloads::Joined(joined) => {
                if let Some(told) = joined.ended().await {
                    return Ok(told);
                }
            }
        }
    }
}

/// The loaded model that is meant, also while its runtime does not say how it is.
async fn loaded(
    state: &AppState,
    request: &UnserveModelRequest,
) -> pumas_library::Result<Option<ServedModelStatus>> {
    let UnserveModelRequest {
        model_id,
        provider,
        profile_id,
        ..
    } = request;
    let current = (state.api).find_served_model(model_id, *provider, profile_id.as_ref());
    if let Some(model) = current.await? {
        return Ok(Some(model));
    }
    let served = state.api.get_serving_status().await?.snapshot.served_models;
    Ok(served.into_iter().find(|row| {
        use ServedModelLoadState::{Loaded, Unloading};
        row.model_id == *model_id
            && provider.is_none_or(|provider| row.provider == provider)
            && profile_id.as_ref().is_none_or(|id| row.profile_id == *id)
            && matches!(row.load_state, Loaded | Unloading)
    }))
}

async fn carry_out(
    state: &AppState,
    request: &UnserveModelRequest,
    model: &ServedModelStatus,
    unload: &OwnerUnload,
) -> pumas_library::Result<UnserveModelResponse> {
    // Before the requests are counted, so that none comes unseen.
    let marker = (state.api).begin_serving_unload(&model.model_id, &model.profile_id);
    let ends = async {
        requests_end(state, model, unload, &marker).await?;
        let waits_for = AtomicU32::new(0);
        let goes = async {
            match let_go(state, request, model, unload, &waits_for).await? {
                None => Ok(told(None)),
                Some(reason) => end_runtime(state, model, unload, reason).await,
            }
        };
        while_shown(state, model, unload, &marker, &waits_for, goes).await
    };
    let answer = match ends.await {
        Ok(answer) => answer,
        Err(error) => {
            marker.failed(&shown(&error), &[]);
            return Err(error);
        }
    };
    match &answer.error {
        Some(reason) => marker.failed(reason, &answer.force_also_stops),
        None => drop(marker),
    }
    Ok(UnserveModelResponse {
        snapshot: Some(current_serving_snapshot(state).await?),
        ..answer
    })
}

/// Show how the unload stands until this is done: whether it is forced, and what
/// else the runtime holds, which can change at any time.
async fn while_shown<T>(
    state: &AppState,
    model: &ServedModelStatus,
    unload: &OwnerUnload,
    marker: &ServingUnload,
    waits_for: &AtomicU32,
    goes: impl Future<Output = T>,
) -> T {
    let mut goes = std::pin::pin!(goes);
    loop {
        let forced = unload.is_forced();
        if let Ok(others) = also_stops(state, model).await {
            marker.tell(waits_for.load(Ordering::Relaxed), others, forced);
        }
        tokio::select! {
            biased;
            done = &mut goes => return done,
            () = unload.forced(), if !forced => {}
            () = tokio::time::sleep(LOOKS_AGAIN) => {}
        }
    }
}

fn shown(error: &pumas_library::PumasError) -> String {
    crate::public_text::public_reason_within(&error.to_string(), 512)
}

/// The answer, without what is served now. Without a reason it is unloaded.
fn told(reason: Option<String>) -> UnserveModelResponse {
    UnserveModelResponse {
        success: true,
        unloaded: reason.is_none(),
        error: reason,
        force_also_stops: Vec::new(),
        snapshot: None,
    }
}

/// Wait for the requests that run on the model, or end them.
async fn requests_end(
    state: &AppState,
    model: &ServedModelStatus,
    unload: &OwnerUnload,
    marker: &ServingUnload,
) -> pumas_library::Result<()> {
    let mut ends_by = None;
    loop {
        let one_ends = unload.a_request_ends();
        let forced = unload.is_forced();
        if forced {
            ends_by.get_or_insert(Instant::now() + REQUESTS_END_WITHIN);
            unload.stop_requests();
        }
        let mut running = u32::try_from(unload.running()).unwrap_or(u32::MAX);
        if running == 0 && !forced {
            running = others_requests(state, model).await;
        }
        marker.tell(running, also_stops(state, model).await?, forced);
        if running == 0 || ends_by.is_some_and(|ends_by| ends_by <= Instant::now()) {
            return Ok(());
        }
        tokio::select! {
            () = one_ends => {}
            () = unload.forced(), if !forced => {}
            () = tokio::time::sleep(LOOKS_AGAIN) => {}
            () = state.shutdown_request.clone().requested() => return Ok(()),
        }
    }
}

/// How many requests the runtime works on, when it says: those that Pumas did not
/// send it are not counted here.
async fn others_requests(state: &AppState, model: &ServedModelStatus) -> u32 {
    let asked = state
        .api
        .served_request_capacity(std::slice::from_ref(model));
    let Ok(Ok(capacity)) = tokio::time::timeout(Duration::from_secs(3), asked).await else {
        return 0;
    };
    let busy = capacity.iter().filter_map(|capacity| capacity.busy);
    busy.max().unwrap_or(0)
}

/// The other models that the process of this one's runtime holds. None when it is
/// not a process of Pumas, which never ends another.
async fn also_stops(
    state: &AppState,
    model: &ServedModelStatus,
) -> pumas_library::Result<Vec<String>> {
    if !is_ours(state, model)? {
        return Ok(Vec::new());
    }
    let served = state.api.get_serving_status().await?.snapshot;
    Ok(served.others_in_runtime(&model.model_id, &model.profile_id))
}

fn is_ours(state: &AppState, model: &ServedModelStatus) -> pumas_library::Result<bool> {
    let owned = state.api.observe_owned_runtime_profile(&model.profile_id)?;
    Ok(owned.is_some_and(|owned| owned.pid.is_some()))
}

fn holds_memory(row: &ServedModelStatus) -> bool {
    use ServedModelLoadState::{Loaded, Loading, Requested, Unloading};
    matches!(row.load_state, Requested | Loading | Loaded | Unloading)
}

async fn is_there(state: &AppState, model: &ServedModelStatus) -> pumas_library::Result<bool> {
    let served = state.api.get_serving_status().await?.snapshot.served_models;
    Ok(served.iter().any(|row| {
        row.model_id == model.model_id && row.profile_id == model.profile_id && holds_memory(row)
    }))
}

/// It is not there, and does not come back: trellis.cpp is started again by
/// itself, with the same model.
async fn is_gone(state: &AppState, model: &ServedModelStatus) -> pumas_library::Result<bool> {
    let restarts = state.trellis_runtimes.restarts_of(&model.model_id);
    let comes_back = restarts.running && restarts.profile.as_ref() == Some(&model.profile_id);
    Ok(!comes_back && !is_there(state, model).await?)
}

/// Have the runtime let go of the model, as often as it is busy with something
/// else. Why it did not, if it did not.
async fn let_go(
    state: &AppState,
    request: &UnserveModelRequest,
    model: &ServedModelStatus,
    unload: &OwnerUnload,
    waits_for: &AtomicU32,
) -> pumas_library::Result<Option<String>> {
    let request = UnserveModelRequest {
        model_id: model.model_id.clone(),
        provider: Some(model.provider),
        profile_id: Some(model.profile_id.clone()),
        model_alias: (request.model_alias.clone()).or_else(|| model.model_alias.clone()),
        force: false,
    };
    let heard_by = Instant::now() + LETS_GO_WITHIN;
    let asks = async {
        loop {
            let unserved = unserve(state, request.clone(), true, async || true).await?;
            if !unserved.busy {
                let told: UnserveModelResponse = serde_json::from_value(unserved.told)?;
                // It was not found, because its runtime has not said how it is.
                if !told.unloaded
                    && told.error.is_none()
                    && Instant::now() < heard_by
                    && is_there(state, model).await?
                {
                    tokio::time::sleep(LOOKS_AGAIN).await;
                    continue;
                }
                return pumas_library::Result::Ok(match told.unloaded {
                    true => None,
                    false => Some(
                        told.error
                            .unwrap_or_else(|| "the runtime did not unload the model".into()),
                    ),
                });
            }
            // It works for another model, which is waited for too.
            waits_for.store(1, Ordering::Relaxed);
            tokio::time::sleep(LOOKS_AGAIN).await;
        }
    };
    let overdue = async {
        unload.forced().await;
        tokio::time::sleep(LETS_GO_WITHIN).await;
    };
    tokio::select! {
        biased;
        told = asks => match told {
            Err(error) if is_ours(state, model)? => Ok(Some(error.to_string())),
            told => told,
        },
        () = overdue => Ok(Some("the runtime does not react".into())),
        () = state.shutdown_request.clone().requested() => Ok(Some("Pumas is quitting".into())),
    }
}

/// Wait until nothing else happens on the profile, and keep it so. None when it
/// takes longer than the owner wants to wait.
async fn profile_is_free(
    state: &AppState,
    profile_id: &RuntimeProfileId,
    unload: &OwnerUnload,
) -> pumas_library::Result<Option<Option<tokio::sync::OwnedMutexGuard<()>>>> {
    tokio::select! {
        biased;
        lifecycle = unless_llama_cpp(state, profile_id) => lifecycle.map(Some),
        () = async {
            unload.forced().await;
            tokio::time::sleep(PROFILE_IS_FREE_WITHIN).await;
        } => Ok(None),
    }
}

/// The runtime did not let go of the model. Pumas ends its own, and with that the
/// model, unless others are in it and the owner did not say that they may end too.
async fn end_runtime(
    state: &AppState,
    model: &ServedModelStatus,
    unload: &OwnerUnload,
    reason: String,
) -> pumas_library::Result<UnserveModelResponse> {
    let profile_id = &model.profile_id;
    let mut gives_up = None;
    loop {
        if state.shutdown_request.is_requested() {
            return Ok(told(Some(reason)));
        }
        if is_gone(state, model).await? {
            return Ok(told(None));
        }
        if !is_ours(state, model)? && is_there(state, model).await? {
            return Ok(told(Some(reason)));
        }
        // What else happens on the profile comes first: a load, which can bring
        // another model, or a restart, which brings this one back. An owner who
        // does not want to wait ends it with the runtime.
        let lifecycle = tokio::select! {
            lifecycle = profile_is_free(state, profile_id, unload) => lifecycle?,
            () = state.shutdown_request.clone().requested() => continue,
        };
        let is_last = lifecycle.is_some();
        if !is_last {
            let by = *gives_up.get_or_insert_with(|| Instant::now() + LETS_GO_WITHIN);
            if by <= Instant::now() {
                return Ok(told(Some(reason)));
            }
        }
        // It can have ended meanwhile, and the runtime be another's.
        if is_gone(state, model).await? {
            return Ok(told(None));
        }
        let owned = state.api.observe_owned_runtime_profile(profile_id)?;
        let Some(owned) = owned.filter(|owned| owned.pid.is_some()) else {
            if is_last {
                return Ok(told(Some(reason)));
            }
            // It is being started again.
            tokio::time::sleep(LOOKS_AGAIN).await;
            continue;
        };
        let others = also_stops(state, model).await?;
        if !unload.is_forced() && !others.is_empty() {
            return Ok(UnserveModelResponse {
                force_also_stops: others,
                ..told(Some(reason))
            });
        }
        tracing::warn!(
            model_id = %model.model_id,
            profile_id = %profile_id.as_str(),
            %reason,
            "A runtime did not let go of its model, so it is ended"
        );
        let stopped = (state.api)
            .stop_runtime_profile_if_generation(profile_id.clone(), owned.generation)
            .await;
        if let Err(error) = stopped {
            let error = shown(&error);
            return Ok(told(Some(format!(
                "{reason}, and it could not be ended: {error}"
            ))));
        }
        if model.provider == RuntimeProviderId::SdCpp {
            state.sd_cpp_runtimes.forget(profile_id);
        }
        if is_last {
            return Ok(told(None));
        }
        // Whatever had the profile fails now, or began anew.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pumas_library::models::{RuntimeProfileConfig, RuntimeProviderMode};

    /// A long load on the same runtime does not keep a forced unload waiting.
    #[tokio::test]
    async fn only_a_forced_unload_goes_on_while_its_profile_is_busy() {
        let root = tempfile::tempdir().unwrap();
        let state = crate::handlers::test_support::build_test_app_state(root.path()).await;
        let id = RuntimeProfileId::parse("busy-torch").unwrap();
        let profile = RuntimeProfileConfig::managed(
            id.clone(),
            RuntimeProviderId::Torch,
            RuntimeProviderMode::TorchServe,
            "Busy Torch",
        );
        state.api.upsert_runtime_profile(profile).await.unwrap();
        let key = ServingKey::new("llm/acme/alpha", id.as_str());
        let begin = |force| (state.request_scheduler).unload_by_owner(key.clone(), force);
        let OwnerUnloads::Begun(unload) = begin(false) else {
            panic!("nobody else unloads it");
        };
        let load = state.trellis_runtimes.lifecycle(&id).await;
        let free = profile_is_free(&state, &id, &unload);
        let mut free = std::pin::pin!(free);
        let soon = PROFILE_IS_FREE_WITHIN + Duration::from_millis(500);
        assert!(tokio::time::timeout(soon, &mut free).await.is_err());
        assert!(matches!(begin(true), OwnerUnloads::Joined(_)));
        let got = tokio::time::timeout(soon * 4, free).await.unwrap();
        assert!(got.unwrap().is_none());
        drop(load);
        let got = profile_is_free(&state, &id, &unload).await.unwrap();
        assert!(got.is_some_and(|lifecycle| lifecycle.is_some()));
    }
}
