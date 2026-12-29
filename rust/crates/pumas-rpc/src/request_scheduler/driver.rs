//! The one task that carries out what the rules decide. While nobody waits it
//! does nothing but sleep.

use super::plan::{self, takes_whole_profile, without_leave};
use super::{key_of, outcome_unknown, Answer, Core, RequestScheduler, QUITTING};
use crate::access::Caller;
use crate::handlers::RouterWord;
use crate::provider_clients::LlamaModelState;
use crate::server::AppState;
use pumas_library::access::{AccessPolicy, Principal};
use pumas_library::models::{
    ModelServeErrorCode, RouterCatalogState, RuntimeLifecycleState, RuntimeProfileStatus,
    ServeModelRequest, ServeModelResponse, ServedModelLoadState, ServedModelStatus,
};
use pumas_scheduler::{Decision, LoadOutcome, LoadedModel, Memory, Observation, Who};
use serde_json::json;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinSet;

/// How long to wait for what is served, or the free memory. Both are read in a
/// moment.
const READ_LIMIT: Duration = Duration::from_secs(10);

/// Run the scheduler until Pumas quits. Then nobody waits, and the load that
/// ran is given up; what it started belongs to its runtime profile, which is
/// stopped with the others.
pub(crate) async fn drive(state: Arc<AppState>) {
    let scheduler = state.request_scheduler.clone();
    let shutdown = state.shutdown_request.clone().requested();
    tokio::pin!(shutdown);
    let mut served = state.api.subscribe_serving_status_updates();
    let mut permissions = state
        .api
        .access_policy()
        .ok()
        .map(|policy| policy.subscribe());
    let mut loads = JoinSet::new();
    loop {
        let busy = scheduler.is_busy();
        let wake = match busy {
            true => {
                // Only changes after what is read next are news.
                served = served.resubscribe();
                if let Some(permissions) = &mut permissions {
                    permissions.mark_unchanged();
                }
                let seen = tokio::select! {
                    () = &mut shutdown => break,
                    seen = decide(&scheduler, &state, &mut loads) => seen,
                };
                let wake = scheduler.core().rules.wake_at();
                match seen {
                    true => wake,
                    // Look again soon.
                    false => wake.map(|at| at.min(scheduler.now() + 1000)),
                }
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
        let permission_changed = async {
            match &mut permissions {
                Some(permissions) => permissions.changed().await.is_ok(),
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = &mut shutdown => break,
            true = permission_changed, if busy => {}
            () = scheduler.0.changed.notified() => {}
            // Lagging behind also says that something changed. It cannot close
            // while the state is held.
            _ = served.recv(), if busy => {}
            Some(ended) = loads.join_next() => {
                let outcome = ended.unwrap_or_else(|error| {
                    LoadOutcome::Unknown(format!("the load broke off: {error}"))
                });
                // The rules hear what is served before how the load ended.
                tokio::select! {
                    () = &mut shutdown => break,
                    _ = observe(&scheduler, &state) => {}
                }
                {
                    let mut core = scheduler.core();
                    let loaded = core.loading.take();
                    if let (LoadOutcome::Unknown(_), Some(key)) = (&outcome, loaded) {
                        let process = core.processes.get(&key.profile).copied();
                        process.map(|process| core.left_unknown.insert(key.profile, process));
                    }
                    let decisions = core.rules.load_ended(outcome);
                    core.carry_out(decisions);
                }
            }
            () = deadline => {}
        }
    }
    scheduler.cancel_all(QUITTING, true);
    loads.shutdown().await;
}

/// Decide, and do it. Whether what is served could be read.
async fn decide(
    scheduler: &RequestScheduler,
    state: &Arc<AppState>,
    loads: &mut JoinSet<LoadOutcome>,
) -> bool {
    let policy = state.api.access_policy().ok();
    loop {
        // Each time: reading the memory takes a moment, in which somebody may
        // have started a model.
        let seen = observe(scheduler, state).await;
        plan_again(scheduler, state).await;
        let (sample, start) = {
            // Decided and done at once. A request that leaves in between would
            // take along how to start the model that was decided on.
            let mut core = scheduler.core();
            if let Some(policy) = &policy {
                core.refuse_who_lost_it(policy);
            }
            let now = scheduler.now();
            let decisions = match seen {
                true => core.rules.decide(now),
                false => core.rules.expire(now),
            };
            let sample = decisions.contains(&Decision::SampleMemory);
            (sample, core.carry_out(decisions))
        };
        if let Some(start) = start {
            let state = state.clone();
            loads.spawn(async move { load(&state, start).await });
        }
        if !sample {
            return seen;
        }
        let free = in_time("the free memory", state.api.sample_free_memory()).await;
        // Not known, so the runtime decides whether the model fits.
        let free = free.map_or_else(Memory::default, |free| Memory {
            gpu: free.vram_free_bytes,
            system: free.ram_free_bytes,
        });
        scheduler.core().rules.memory_sampled(free);
    }
}

/// What was read, if it could be. A graphics driver or a drive that hangs must
/// not keep the requests waiting that nothing else would end.
pub(super) async fn in_time<T>(
    what: &str,
    reads: impl Future<Output = pumas_library::Result<T>>,
) -> Option<T> {
    match tokio::time::timeout(READ_LIMIT, reads).await {
        Ok(Ok(read)) => Some(read),
        Ok(Err(error)) => {
            tracing::warn!(%error, "The scheduler cannot read {what}");
            None
        }
        Err(_) => {
            tracing::warn!("The scheduler got no answer about {what}");
            None
        }
    }
}

/// Plan the requests anew whose runtime profile was taken by another model since
/// they arrived, where Pumas chose that profile.
async fn plan_again(scheduler: &RequestScheduler, state: &AppState) {
    let crowded_out: Vec<_> = {
        let core = scheduler.core();
        let waiters = core.rules.crowded_out().into_iter();
        waiters
            .filter_map(|id| Some((id, core.waiters.get(&id)?)))
            .filter(|(_, waiter)| waiter.profile_is_free)
            .map(|(id, waiter)| (id, waiter.key.model.clone(), waiter.endpoint))
            .collect()
    };
    for (id, model, endpoint) in crowded_out {
        let plan = plan::elsewhere(scheduler, state, &model, endpoint);
        if let Some(Some((plan, start))) = in_time("another way to load a model", plan).await {
            let mut core = scheduler.core();
            if let Some(waiter) = core.waiters.get_mut(&id) {
                waiter.key = plan.key.clone();
                waiter.start = start;
                core.rules.plan_again(id, plan);
            }
        }
    }
}

/// Tell the rules what is served now. Whether that could be read.
async fn observe(scheduler: &RequestScheduler, state: &AppState) -> bool {
    let served = async {
        let served = state.api.get_serving_status().await?.snapshot;
        let profiles = state.api.get_runtime_profiles_snapshot().await?.snapshot;
        pumas_library::Result::Ok((served, profiles))
    };
    let Some((served, profiles)) = in_time("what is served", served).await else {
        return false;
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
            ServedModelLoadState::Requested | ServedModelLoadState::Loading => {
                observed.loading.push(key)
            }
            ServedModelLoadState::Unloading => observed.unloading.push(key),
            ServedModelLoadState::Failed => {
                let error = model.last_error.as_ref();
                (observed.failed).extend(error.map(|error| (key, error.message.clone())));
            }
            ServedModelLoadState::Unloaded => {}
        }
    }
    scheduler.core().rules.observe(observed);
    true
}

/// Start the model the way the Run panel does. Its errors are read, not
/// retried.
async fn load(state: &AppState, request: ServeModelRequest) -> LoadOutcome {
    let (model_id, profile_id) = (request.model_id.clone(), request.config.profile_id.clone());
    let of_unknown_outcome = |row: &ServedModelStatus| {
        row.model_id == model_id && row.profile_id == profile_id && outcome_unknown(row)
    };
    let status = state.api.get_serving_status().await.ok();
    if status.is_some_and(|now| now.snapshot.served_models.iter().any(of_unknown_outcome)) {
        // This goes on with a load that the router still had when it was asked.
        // One that ended since is over for all who waited for it.
        let word = crate::handlers::ask_router(state, &request, false).await;
        if let Ok(RouterWord::Gone | RouterWord::Model(LlamaModelState::Unloaded)) = word {
            return LoadOutcome::Failed("the llama.cpp router ended the load".into());
        }
    }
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
            && matches!(
                crate::handlers::ask_router(state, &request, false).await,
                Ok(RouterWord::NoRouter
                    | RouterWord::Gone
                    | RouterWord::Model(LlamaModelState::Unloaded))
            ) =>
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
}

impl Core {
    /// End the wait of those whose key may no longer use the model, or may no
    /// longer have models loaded, before anything is decided for them.
    fn refuse_who_lost_it(&mut self, policy: &AccessPolicy) {
        let may_load = &self.may_load;
        let lost = self.waiters.iter().filter_map(|(id, waiter)| {
            let Who::Key(key) = &waiter.who else {
                return None;
            };
            let caller = Caller::from(Principal::EndpointKey(key.clone()));
            let model = &waiter.key.model;
            let denied = caller.decide(policy, model, &waiter.operation).denied();
            let reason = match denied {
                Some(denial) => caller.told(denial).reason,
                None if may_load.as_ref().is_some_and(|keys| keys.contains(key)) => return None,
                None => without_leave(model),
            };
            Some((*id, reason))
        });
        for (id, reason) in lost.collect::<Vec<_>>() {
            self.rules.leave(id);
            if let Some(waiter) = self.waiters.remove(&id) {
                let _ = waiter.answer.send(Answer::Denied(reason));
            }
        }
    }

    /// Answer the requests that are decided. How to start the model that is to
    /// be loaded, when one is.
    pub(super) fn carry_out(&mut self, decisions: Vec<Decision>) -> Option<ServeModelRequest> {
        let mut start = None;
        for decision in decisions {
            match decision {
                // An answer nobody takes is of a request that ends now.
                Decision::Admit(id, serving) => {
                    if let Some(waiter) = self.waiters.remove(&id) {
                        let loaded = waiter.loaded && waiter.key == serving;
                        let _ = waiter.answer.send(Answer::Admitted { loaded, serving });
                    }
                }
                Decision::Refuse(id, refusal) => {
                    if let Some(waiter) = self.waiters.remove(&id) {
                        let _ = waiter.answer.send(Answer::Refused(refusal));
                    }
                }
                Decision::Load(plan) => {
                    // It is decided for a request that waits.
                    for waiter in self.waiters.values_mut() {
                        if waiter.key == plan.key {
                            waiter.loaded = true;
                            start = Some(waiter.start.clone());
                        }
                    }
                    match start {
                        Some(_) => self.loading = Some(plan.key),
                        // Nothing would ever end it.
                        None => self.rules.load_not_begun(),
                    }
                }
                Decision::SampleMemory => {}
            }
        }
        start
    }
}
