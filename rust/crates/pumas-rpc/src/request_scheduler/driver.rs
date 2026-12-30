//! The one task that carries out what the rules decide. While nobody waits it
//! does nothing but sleep.

use super::plan::{self, needs, request_of, takes_whole_profile, without_leave};
use super::{key_of, outcome_unknown, Answer, Core, RequestScheduler, QUITTING};
use crate::access::Caller;
use crate::handlers::RouterWord;
use crate::provider_clients::LlamaModelState;
use crate::server::AppState;
use pumas_library::access::{AccessPolicy, Principal};
use pumas_library::models::{
    ModelServeErrorCode, RouterCatalogState, RuntimeLifecycleState, RuntimeProfileStatus,
    ServeModelRequest, ServeModelResponse, ServedModelLoadState, ServedModelStatus,
    UnserveModelRequest, UnserveModelResponse,
};
use pumas_scheduler::{
    Decision, LoadOutcome, LoadedModel, Memory, Millis, Needs, Observation, Scheduler, ServingKey,
    UnloadOutcome, UnloadReason, Who,
};
use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinSet;

/// How long to wait for what is served, or the free memory. Both are read in a
/// moment.
const READ_LIMIT: Duration = Duration::from_secs(10);

/// How often to ask whether the models that requests wait for can still be
/// loaded. Nobody tells of a drive that goes away.
const CHECK_EVERY: Millis = 5_000;

/// Whether the models that requests wait for can still be loaded.
#[derive(Default)]
struct Checks {
    next: Millis,
    /// Those that were checked last.
    of: Vec<ServingKey>,
}

impl Checks {
    /// When to check these: at once if one is new, which can have been loaded
    /// until now.
    fn due(&self, still: &[ServingKey]) -> Option<Millis> {
        let is_new = still.iter().any(|key| !self.of.contains(key));
        (!still.is_empty()).then_some(if is_new { 0 } else { self.next })
    }
}

/// What the driver does beside deciding, one at a time.
pub(super) enum Task {
    Load(Box<ServeModelRequest>),
    /// With the start of the model that it makes room for.
    Unload(ServingKey, Option<Box<ServeModelRequest>>),
}

enum Ended {
    Load(LoadOutcome),
    Unload(UnloadOutcome),
}

/// Run the scheduler until Pumas quits. Then nobody waits, and the load that
/// ran is given up; what it started belongs to its runtime profile, which is
/// stopped with the others.
pub(crate) async fn drive(state: Arc<AppState>) {
    let scheduler = state.request_scheduler.clone();
    #[cfg(test)]
    {
        *super::lock(&scheduler.0.state) = Arc::downgrade(&state);
    }
    let shutdown = state.shutdown_request.clone().requested();
    tokio::pin!(shutdown);
    let mut served = state.api.subscribe_serving_status_updates();
    let mut permissions = state
        .api
        .access_policy()
        .ok()
        .map(|policy| policy.subscribe());
    let mut work = JoinSet::new();
    let mut checks = Checks::default();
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
                    seen = decide(&scheduler, &state, &mut work, &mut checks) => seen,
                };
                let wake = {
                    let core = scheduler.core();
                    let check_at = checks.due(&core.rules.still_to_load());
                    core.rules.wake_at().into_iter().chain(check_at).min()
                };
                match seen {
                    true => wake,
                    // Look again soon, not at once: what else is due stays due.
                    false => wake.map(|at| {
                        let now = scheduler.now();
                        at.clamp(now + 100, now + 1000)
                    }),
                }
            }
            false => None,
        };
        // A model that goes and comes back meanwhile is somebody else's, and a
        // key that loses its leave meanwhile has lost its leases.
        let watches = busy || scheduler.core().rules.holds_any();
        if watches && !busy {
            served = served.resubscribe();
            if let Some(permissions) = &mut permissions {
                permissions.mark_unchanged();
            }
            tokio::select! {
                () = &mut shutdown => break,
                _ = observe(&scheduler, &state) => {}
            }
            if let Ok(policy) = state.api.access_policy() {
                scheduler.core().end_lost_leases(&policy);
            }
        }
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
            true = permission_changed, if watches => {}
            () = scheduler.0.changed.notified() => {}
            // Lagging behind also says that something changed. It cannot close
            // while the state is held.
            _ = served.recv(), if watches => {}
            Some(ended) = work.join_next() => {
                let ended = ended.unwrap_or_else(|error| {
                    let reason = format!("it broke off: {error}");
                    match scheduler.core().loading {
                        Some(_) => Ended::Load(LoadOutcome::Unknown(reason)),
                        None => Ended::Unload(UnloadOutcome::Failed(reason)),
                    }
                });
                // The rules hear what is served before how it ended.
                let look = async {
                    observe(&scheduler, &state).await;
                    free_memory(&state).await
                };
                let free = tokio::select! {
                    () = &mut shutdown => break,
                    free = look => free,
                };
                let now = scheduler.now();
                let mut core = scheduler.core();
                let decisions = {
                    match ended {
                        Ended::Load(outcome) => {
                            if let (LoadOutcome::Unknown(_), Some(key)) = (&outcome, core.loading.clone()) {
                                let process = core.processes.get(&key.profile).copied();
                                process.map(|process| core.left_unknown.insert(key.profile, process));
                            }
                            core.load_ended(&outcome);
                            core.rules.load_ended(now, outcome, free)
                        }
                        Ended::Unload(outcome) => {
                            core.unload_ended(&outcome);
                            checks.of.clear();
                            core.rules.unload_ended(now, outcome)
                        }
                    }
                };
                core.carry_out(decisions);
                drop(core);
                scheduler.0.unload_ended.notify_waiters();
            }
            () = deadline => {}
        }
    }
    scheduler.cancel_all(QUITTING, true);
    scheduler.0.unload_ended.notify_waiters();
    work.shutdown().await;
}

/// Decide, and do it. Whether what is served could be read.
async fn decide(
    scheduler: &RequestScheduler,
    state: &Arc<AppState>,
    work: &mut JoinSet<Ended>,
    checks: &mut Checks,
) -> bool {
    let policy = state.api.access_policy().ok();
    loop {
        // Each time: reading the memory takes a moment, in which somebody may
        // have started a model.
        let seen = observe(scheduler, state).await;
        plan_again(scheduler, state).await;
        let still = scheduler.core().rules.still_to_load();
        let now = scheduler.now();
        checks.of.retain(|key| still.contains(key));
        if seen && checks.due(&still).is_some_and(|at| at <= now) {
            refuse_what_is_gone(scheduler, state).await;
            *checks = Checks {
                next: scheduler.now() + CHECK_EVERY,
                of: still,
            };
        }
        let (sample, task) = {
            // Decided and done at once. A request that leaves in between would
            // take along how to start the model that was decided on.
            let mut core = scheduler.core();
            let now = scheduler.now();
            if let Some(policy) = &policy {
                core.refuse_who_lost_it(now, policy);
            }
            let decisions = match seen {
                true => core.rules.decide(now),
                false => core.rules.expire(now),
            };
            let sample = decisions.contains(&Decision::SampleMemory);
            (sample, core.carry_out(decisions))
        };
        if let Some(task) = task {
            let state = state.clone();
            work.spawn(async move {
                match task {
                    Task::Load(start) => Ended::Load(load(&state, *start).await),
                    Task::Unload(key, next) => {
                        Ended::Unload(unload(&state, &key, next.as_deref()).await)
                    }
                }
            });
        }
        if !sample {
            return seen;
        }
        let free = free_memory(state).await;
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

/// Refuse the requests for models that cannot be loaded any more, such as those
/// whose drive went away since they arrived, before their turn or their time.
async fn refuse_what_is_gone(scheduler: &RequestScheduler, state: &AppState) {
    let starts: Vec<_> = {
        let core = scheduler.core();
        let keys = core.rules.still_to_load().into_iter();
        keys.filter_map(|key| {
            let mut waiters = core.waiters.values();
            let start = waiters.find(|waiter| waiter.key == key)?.start.clone();
            Some((key, start))
        })
        .collect()
    };
    for (key, start) in starts {
        let reason = plan::not_loadable(state, &start);
        if let Some(Some(reason)) = in_time("whether a model can be loaded", reason).await {
            let mut core = scheduler.core();
            let decisions = core.rules.cannot_load(&key, reason);
            core.carry_out(decisions);
        }
    }
}

/// The memory that is free at this moment.
pub(super) async fn free_memory(state: &AppState) -> Memory {
    #[cfg(test)]
    if let Some(memory) = super::lock(&state.request_scheduler.0.memory).as_ref() {
        return memory();
    }
    let free = in_time("the free memory", state.api.sample_free_memory()).await;
    // Not known, so the runtime decides whether a model fits.
    free.map_or_else(Memory::default, |free| Memory {
        gpu: free.vram_free_bytes,
        system: free.ram_free_bytes,
    })
}

/// Tell the rules what is served now. Whether that could be read.
///
/// Only the driver does, one look after the other, and it tells the end of a load
/// or unload itself. So no look can take back what is known since.
async fn observe(scheduler: &RequestScheduler, state: &AppState) -> bool {
    let Some(Look {
        observed,
        processes,
    }) = look(scheduler, state).await
    else {
        return false;
    };
    let now = scheduler.now();
    let mut core = scheduler.core();
    core.saw_processes(processes);
    core.rules.observe(now, observed);
    true
}

/// The rules with what is served now, to show or to ask, which changes nothing.
/// The driver looks only while it has something to decide.
pub(crate) async fn view<T>(
    scheduler: &RequestScheduler,
    state: &AppState,
    shows: impl FnOnce(&mut Core, Scheduler) -> T,
) -> T {
    loop {
        let ended = scheduler.core().ended;
        let look = look(scheduler, state).await;
        #[cfg(test)]
        scheduler.0.views.pass().await;
        let now = scheduler.now();
        let mut core = scheduler.core();
        // What was read may be from before a load or unload ended.
        if core.ended != ended {
            continue;
        }
        let mut rules = core.rules.clone();
        if let Some(look) = look {
            rules.observe(now, look.observed);
        }
        if let Ok(policy) = state.api.access_policy() {
            end_lost_leases(&mut rules, core.may_load.as_ref(), &policy);
        }
        return shows(&mut core, rules);
    }
}

/// What is served at one moment.
struct Look {
    observed: Observation,
    /// The process of each runtime profile.
    processes: HashMap<String, u32>,
}

async fn look(scheduler: &RequestScheduler, state: &AppState) -> Option<Look> {
    let began = scheduler.now();
    let restarts = state.trellis_runtimes.restarts();
    let served = async {
        let served = state.api.get_serving_status().await?.snapshot;
        let profiles = state.api.get_runtime_profiles_snapshot().await?.snapshot;
        pumas_library::Result::Ok((served, profiles))
    };
    let (served, profiles) = in_time("what is served", served).await?;
    let processes = processes(&profiles.statuses);
    let mut observed = Observation {
        began,
        stopped: scheduler.core().stopped(&profiles.statuses, &processes),
        ..Observation::default()
    };
    // Its row is gone while trellis.cpp restarts after a generation.
    for (model, now) in state.trellis_runtimes.restarts() {
        let before = restarts.get(&model).cloned().unwrap_or_default();
        if let Some(profile) = now.restarted_since(&before) {
            let key = ServingKey::new(&model, profile.as_str());
            if !served
                .served_models
                .iter()
                .any(|model| key_of(model) == key)
            {
                observed.loading.push(key);
            }
        }
    }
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
                // Of interest only for one that may be unloaded.
                holds: match scheduler.may_unload(&key) {
                    true => {
                        let request = request_of(model, None);
                        let holds = async { Ok(needs(state, &request).await) };
                        let holds = in_time("what a model holds", holds).await;
                        holds.unwrap_or_default()
                    }
                    false => Needs::default(),
                },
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
    Some(Look {
        observed,
        processes,
    })
}

/// Unload the model the way the Run panel does, unless its runtime works for
/// somebody who did not come through Pumas.
async fn unload(
    state: &AppState,
    key: &ServingKey,
    next: Option<&ServeModelRequest>,
) -> UnloadOutcome {
    // Its drive may have gone, or its files, while it waited.
    if let Some(next) = next {
        let reason = plan::not_loadable(state, next).await;
        if let Some(reason) = reason.unwrap_or_else(|error| Some(error.to_string())) {
            return UnloadOutcome::InVain(reason);
        }
    }
    let served = async || {
        let served = state.api.get_serving_status().await?.snapshot.served_models;
        pumas_library::Result::Ok(served.into_iter().find(|model| {
            key_of(model) == *key && model.load_state == ServedModelLoadState::Loaded
        }))
    };
    let restarts = state.trellis_runtimes.restarts_of(&key.model);
    let model = match served().await {
        Ok(Some(model)) => model,
        // It comes back after the restart of its runtime.
        Ok(None)
            if state
                .trellis_runtimes
                .restarts_of(&key.model)
                .restarted_since(&restarts)
                .is_some_and(|profile| profile.as_str() == key.profile) =>
        {
            return UnloadOutcome::InUse
        }
        Ok(None) => return UnloadOutcome::NotThere,
        Err(error) => return UnloadOutcome::Failed(error.to_string()),
    };
    // Only some runtimes say. Of the others, Pumas knows its own requests.
    let capacity = state
        .api
        .served_request_capacity(std::slice::from_ref(&model))
        .await;
    let capacity = match capacity {
        Ok(capacity) => capacity,
        Err(error) => {
            return UnloadOutcome::Failed(format!("whether it is in use is not known: {error}"))
        }
    };
    let works = |busy: Option<u32>| busy.is_some_and(|busy| busy > 0);
    if capacity.iter().any(|capacity| works(capacity.busy)) {
        return UnloadOutcome::InUse;
    }
    let request = UnserveModelRequest {
        model_id: model.model_id,
        provider: Some(model.provider),
        profile_id: Some(model.profile_id),
        model_alias: model.model_alias,
    };
    let mut right = None;
    // Asked when nothing else runs on the profile any more, such as a restart.
    let still_right = async || {
        let free = free_memory(state).await;
        let scheduler = &state.request_scheduler;
        let look = look(scheduler, state).await;
        let agrees = look.is_some_and(|look| {
            let now = scheduler.now();
            // Under the lock that every change takes, and the last thing before it.
            (scheduler.core().rules).confirm_unload(now, free, look.observed)
        });
        right = Some(agrees);
        agrees
    };
    #[cfg(test)]
    state.request_scheduler.0.unloads.pass().await;
    let answer = crate::handlers::unserve(state, request, false, still_right).await;
    match right {
        Some(true) => {}
        Some(false) => return UnloadOutcome::Withdrawn,
        None => return UnloadOutcome::NotThere,
    }
    if matches!(served().await, Ok(None)) {
        return UnloadOutcome::Unloaded;
    }
    if answer.as_ref().is_ok_and(|answer| answer.busy) {
        return UnloadOutcome::InUse;
    }
    let answer =
        answer.and_then(|answer| Ok(serde_json::from_value::<UnserveModelResponse>(answer.told)?));
    UnloadOutcome::Failed(match answer {
        Ok(answer) => answer
            .error
            .unwrap_or_else(|| "the runtime gave no reason".to_owned()),
        Err(error) => error.to_string(),
    })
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
    let response = crate::handlers::serve(state, request.clone())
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

pub(super) fn processes(statuses: &[RuntimeProfileStatus]) -> HashMap<String, u32> {
    statuses
        .iter()
        .filter_map(|status| Some((status.profile_id.as_str().to_owned(), status.pid?)))
        .collect()
}

impl Core {
    /// The profiles that do not run, or were stopped and started again since a
    /// load there ended with an unknown outcome.
    pub(super) fn stopped(
        &self,
        statuses: &[RuntimeProfileStatus],
        processes: &HashMap<String, u32>,
    ) -> Vec<String> {
        use RuntimeLifecycleState::{Failed, Stopped};
        let mut stopped: Vec<_> = self
            .left_unknown
            .iter()
            .filter(|(profile, process)| processes.get(*profile) != Some(process))
            .map(|(profile, _)| profile.clone())
            .collect();
        stopped.extend(
            statuses
                .iter()
                .filter(|status| matches!(status.state, Stopped | Failed))
                .map(|status| status.profile_id.as_str().to_owned()),
        );
        stopped
    }

    /// A profile that was started again is told of once: a later load there is
    /// another matter.
    pub(super) fn saw_processes(&mut self, processes: HashMap<String, u32>) {
        self.left_unknown
            .retain(|profile, process| processes.get(profile) == Some(process));
        self.processes = processes;
    }
}

impl RequestScheduler {
    /// Whether there is anything to decide.
    fn is_busy(&self) -> bool {
        let core = self.core();
        !core.waiters.is_empty() || core.rules.settings().unload_idle_after.is_some()
    }

    /// Whether the owner lets the scheduler unload this model, which somebody
    /// else may have started.
    fn may_unload(&self, key: &ServingKey) -> bool {
        let core = self.core();
        let settings = core.rules.settings();
        settings.unload_all && !settings.pinned.contains(&key.model)
    }
}

/// End the leases of keys that may no longer use the model, or may no longer
/// have models loaded.
fn end_lost_leases(
    rules: &mut Scheduler,
    may_load: Option<&BTreeSet<String>>,
    policy: &AccessPolicy,
) {
    rules.end_leases(|lease| match &lease.caller.who {
        Who::Owner => true,
        Who::Key(key) => {
            let caller = Caller::from(Principal::EndpointKey(key.clone()));
            may_load.is_some_and(|keys| keys.contains(key))
                && caller.decide(policy, &lease.key.model, &[]).is_allowed()
        }
    });
}

impl Core {
    fn end_lost_leases(&mut self, policy: &AccessPolicy) {
        end_lost_leases(&mut self.rules, self.may_load.as_ref(), policy);
    }

    /// End the wait of those whose key may no longer use the model, or may no
    /// longer have models loaded, before anything is decided for them, and the
    /// leases of such keys.
    fn refuse_who_lost_it(&mut self, now: Millis, policy: &AccessPolicy) {
        self.end_lost_leases(policy);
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
            self.rules.leave(now, id);
            if let Some(waiter) = self.waiters.remove(&id) {
                let _ = waiter.answer.send(Answer::Denied(reason));
            }
        }
    }

    /// Answer the requests that are decided. What is to be loaded or unloaded,
    /// when something is.
    pub(super) fn carry_out(&mut self, decisions: Vec<Decision>) -> Option<Task> {
        let mut task = None;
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
                            task = Some(Task::Load(Box::new(waiter.start.clone())));
                        }
                    }
                    match task {
                        Some(_) => self.loading = Some(plan.key),
                        // Nothing would ever end it.
                        None => self.rules.load_not_begun(),
                    }
                }
                Decision::Unload(key, reason) => {
                    let next = match &reason {
                        UnloadReason::MakesRoomFor(next) => {
                            let mut waiters = self.waiters.values();
                            waiters.find(|waiter| waiter.key == *next)
                        }
                        UnloadReason::Idle => None,
                    };
                    let next = next.map(|waiter| Box::new(waiter.start.clone()));
                    self.unloading = Some((key.clone(), reason));
                    task = Some(Task::Unload(key, next));
                }
                Decision::SampleMemory => {}
            }
        }
        task
    }
}
