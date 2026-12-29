//! The one task that carries out what the rules decide. While nobody waits it
//! does nothing but sleep.

use super::plan::takes_whole_profile;
use super::{key_of, outcome_unknown, Answer, Core, RequestScheduler, QUITTING};
use crate::server::AppState;
use pumas_library::models::{
    ModelServeErrorCode, RouterCatalogState, RuntimeLifecycleState, RuntimeProfileStatus,
    ServeModelRequest, ServeModelResponse, ServedModelLoadState,
};
use pumas_scheduler::{Decision, LoadOutcome, LoadedModel, Memory, Observation};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinSet;

/// Run the scheduler until Pumas quits. Then nobody waits, and the load that
/// ran is given up; what it started belongs to its runtime profile, which is
/// stopped with the others.
pub(crate) async fn drive(state: Arc<AppState>) {
    let scheduler = state.request_scheduler.clone();
    let shutdown = state.shutdown_request.clone().requested();
    tokio::pin!(shutdown);
    let mut served = state.api.subscribe_serving_status_updates();
    let mut loads = JoinSet::new();
    loop {
        let busy = scheduler.is_busy();
        let wake = match busy {
            true => {
                // Only changes after what is read next are news.
                served = served.resubscribe();
                decide(&scheduler, &state, &mut loads).await;
                scheduler.core().rules.wake_at()
            }
            false => None,
        };
        let deadline = async {
            match wake {
                Some(at) => {
                    let at = scheduler.0.began + Duration::from_millis(at);
                    tokio::time::sleep_until(at).await
                }
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = &mut shutdown => break,
            () = scheduler.0.changed.notified() => {}
            // Lagging behind also says that something changed. It cannot close
            // while the state is held.
            _ = served.recv(), if busy => {}
            Some(ended) = loads.join_next() => {
                let outcome = ended.unwrap_or_else(|error| {
                    LoadOutcome::Unknown(format!("the load broke off: {error}"))
                });
                // The rules hear what is served before how the load ended.
                observe(&scheduler, &state).await;
                let decisions = {
                    let mut core = scheduler.core();
                    let loaded = core.loading.take();
                    if let (LoadOutcome::Unknown(_), Some(key)) = (&outcome, loaded) {
                        let process = core.processes.get(&key.profile).copied();
                        process.map(|process| core.left_unknown.insert(key.profile, process));
                    }
                    core.rules.load_ended(outcome)
                };
                scheduler.carry_out(decisions);
            }
            () = deadline => {}
        }
    }
    scheduler.cancel_all(QUITTING, true);
    loads.shutdown().await;
}

async fn decide(
    scheduler: &RequestScheduler,
    state: &Arc<AppState>,
    loads: &mut JoinSet<LoadOutcome>,
) {
    if !observe(scheduler, state).await {
        return;
    }
    loop {
        let decisions = {
            let now = scheduler.now();
            scheduler.core().rules.decide(now)
        };
        let sample = decisions.contains(&Decision::SampleMemory);
        if let Some(start) = scheduler.carry_out(decisions) {
            let state = state.clone();
            loads.spawn(async move { load(&state, start).await });
        }
        if !sample {
            return;
        }
        let free = match state.api.sample_free_memory().await {
            Ok(free) => Memory {
                gpu: free.vram_free_bytes,
                system: free.ram_free_bytes,
            },
            // Not known, so the runtime decides whether the model fits.
            Err(error) => {
                tracing::warn!(%error, "The free memory cannot be read");
                Memory::default()
            }
        };
        scheduler.core().rules.memory_sampled(free);
    }
}

/// Tell the rules what is served now. Whether that could be read.
async fn observe(scheduler: &RequestScheduler, state: &AppState) -> bool {
    let served = async {
        let served = state.api.get_serving_status().await?.snapshot;
        let profiles = state.api.get_runtime_profiles_snapshot().await?.snapshot;
        pumas_library::Result::Ok((served, profiles))
    };
    let (served, profiles) = match served.await {
        Ok(read) => read,
        Err(error) => {
            tracing::warn!(%error, "What is served cannot be read; requests wait");
            return false;
        }
    };
    let mut observed = Observation {
        stopped: scheduler.core().stopped(&profiles.statuses),
        ..Observation::default()
    };
    for model in &served.served_models {
        let key = key_of(model);
        let uncertain = served.router_profiles.iter().any(|router| {
            router.profile_id == model.profile_id
                && router.catalog_state == RouterCatalogState::Uncertain
        });
        match model.load_state {
            _ if uncertain || outcome_unknown(model) => {
                // Stopping the profile settled it.
                if !observed.stopped.contains(&key.profile) {
                    observed.uncertain.push(key);
                }
            }
            ServedModelLoadState::Loaded => observed.loaded.push(LoadedModel {
                takes_whole_profile: takes_whole_profile(
                    &state.provider_registry,
                    &profiles,
                    model.provider,
                    &model.profile_id,
                ),
                key,
            }),
            ServedModelLoadState::Requested
            | ServedModelLoadState::Loading
            | ServedModelLoadState::Unloading => observed.loading.push(key),
            ServedModelLoadState::Unloaded | ServedModelLoadState::Failed => {}
        }
    }
    scheduler.core().rules.observe(observed);
    true
}

/// Start the model the way the Run panel does. Its errors are read, not
/// retried.
async fn load(state: &AppState, request: ServeModelRequest) -> LoadOutcome {
    let (model_id, profile_id) = (request.model_id.clone(), request.config.profile_id.clone());
    let params = json!({"request": &request});
    let response = crate::handlers::serve_model(state, &params)
        .await
        .and_then(|value| Ok(serde_json::from_value::<ServeModelResponse>(value)?));
    // What is served is asked last: somebody else may have started the model
    // meanwhile, and an error can leave an outcome nobody knows.
    let row = state
        .api
        .get_serving_status()
        .await
        .ok()
        .and_then(|status| {
            let mut served = status.snapshot.served_models.into_iter();
            served.find(|model| model.model_id == model_id && model.profile_id == profile_id)
        });
    let reason = match &response {
        Ok(ServeModelResponse {
            load_error: Some(error),
            ..
        }) => error.message.clone(),
        Ok(response) => response
            .error
            .clone()
            .unwrap_or_else(|| "the runtime gave no reason".to_owned()),
        Err(error) => error.to_string(),
    };
    let known = !response
        .ok()
        .and_then(|response| response.load_error)
        .is_some_and(|error| error.code == ModelServeErrorCode::Unknown);
    match row {
        Some(row) if row.load_state == ServedModelLoadState::Loaded => LoadOutcome::Loaded,
        Some(row) if outcome_unknown(&row) => LoadOutcome::Unknown(reason),
        _ if known
            && crate::handlers::failed_load_is_over(state, &request)
                .await
                .unwrap_or(false) =>
        {
            LoadOutcome::Failed(reason)
        }
        _ => LoadOutcome::Unknown(reason),
    }
}

impl Core {
    /// The profiles that do not run, or were stopped and started again since a
    /// load there ended with an unknown outcome.
    pub(super) fn stopped(&mut self, statuses: &[RuntimeProfileStatus]) -> Vec<String> {
        use RuntimeLifecycleState::{Failed, Stopped};
        self.processes = statuses
            .iter()
            .filter_map(|status| Some((status.profile_id.as_str().to_owned(), status.pid?)))
            .collect();
        let processes = &self.processes;
        let mut stopped: Vec<_> = self
            .left_unknown
            .extract_if(|profile, process| processes.get(profile) != Some(process))
            .map(|(profile, _)| profile)
            .collect();
        stopped.extend(
            statuses
                .iter()
                .filter(|status| matches!(status.state, Stopped | Failed))
                .map(|status| status.profile_id.as_str().to_owned()),
        );
        stopped
    }
}

impl RequestScheduler {
    /// Whether there is anything to decide.
    fn is_busy(&self) -> bool {
        !self.core().waiters.is_empty()
    }

    /// Answer the requests that are decided. How to start the model that is to
    /// be loaded, when one is.
    fn carry_out(&self, decisions: Vec<Decision>) -> Option<ServeModelRequest> {
        let mut core = self.core();
        let mut start = None;
        for decision in decisions {
            match decision {
                // An answer nobody takes is of a request that ends now.
                Decision::Admit(id) => {
                    if let Some(waiter) = core.waiters.remove(&id) {
                        let loaded = waiter.loaded;
                        let _ = waiter.answer.send(Answer::Admitted { loaded });
                    }
                }
                Decision::Refuse(id, refusal) => {
                    if let Some(waiter) = core.waiters.remove(&id) {
                        let _ = waiter.answer.send(Answer::Refused(refusal));
                    }
                }
                Decision::Load(plan) => {
                    // It is decided for a request that waits.
                    for waiter in core.waiters.values_mut() {
                        if waiter.key == plan.key {
                            waiter.loaded = true;
                            start = Some(waiter.start.clone());
                        }
                    }
                    core.loading = Some(plan.key);
                }
                Decision::SampleMemory => {}
            }
        }
        start
    }
}
